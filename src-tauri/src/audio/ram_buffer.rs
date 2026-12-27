use std::collections::{HashMap, HashSet};
use std::fmt;
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime};

use tracing::warn;
use uuid::Uuid;

use crate::error::AppResult;

/// Default RAM preload memory budget in megabytes (512 MiB).
pub const DEFAULT_RAM_PRELOAD_MAX_MB: u32 = 512;

/// Hard upper limit for any single preloaded audio track (512 MiB).
pub const MAX_SINGLE_TRACK_BYTES: u64 = 512 * 1024 * 1024;

/// Tracks larger than 4 MiB stream progressively into RAM in the background so
/// `preload_file` returns in `< 1 ms` and never blocks initial playback start.
const PROGRESSIVE_PRELOAD_THRESHOLD_BYTES: u64 = 4 * 1024 * 1024;

/// Initial synchronous header prime size (64 KiB) for progressive RAM entries.
const PROGRESSIVE_INITIAL_PRIME_BYTES: usize = 64 * 1024;

/// Chunk size read per background progressive fill step (256 KiB).
const PROGRESSIVE_FILL_CHUNK_BYTES: usize = 256 * 1024;

/// Maximum sequential wait window before falling back to direct random-access disk read on far seeks.
const PROGRESSIVE_WAIT_AHEAD_BYTES: u64 = 2 * 1024 * 1024;

/// Maximum number of audio tracks simultaneously retained in RAM.
const MAX_CACHED_TRACKS: usize = 4;

/// Maximum number of concurrent background lookahead file reads.
const MAX_CONCURRENT_WARMS: usize = 4;

/// Upper bound for incoming loopback HTTP request headers.
const MAX_HTTP_HEADER_BYTES: usize = 16 * 1024;

/// Streaming chunk size for loopback HTTP body writes.
const HTTP_WRITE_CHUNK_BYTES: usize = 64 * 1024;

/// Normalize a user-configured RAM preload budget (in MiB) to supported discrete tiers:
/// - `0` => disabled (`0`)
/// - `1..=256` => `256`
/// - `257..=512` => `512`
/// - `>= 513` => `1024`
pub fn normalize_ram_preload_max_mb(max_mb: u32) -> u32 {
    match max_mb {
        0 => 0,
        1..=256 => 256,
        257..=512 => 512,
        _ => 1024,
    }
}

/// Handle returned when an audio track is resident in RAM and ready to stream over loopback HTTP.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RamPreloadHandle {
    pub url: String,
    pub token: String,
    pub bytes: u64,
}

struct ProgressiveFillState {
    buf: Vec<u8>,
    filled: usize,
    finished: bool,
    failed: bool,
}

struct ProgressiveTrackBuffer {
    source_path: PathBuf,
    total_len: u64,
    cancelled: AtomicBool,
    state: Mutex<ProgressiveFillState>,
    condvar: Condvar,
}

impl ProgressiveTrackBuffer {
    fn new(source_path: PathBuf, total_len: u64, initial_prefix: &[u8]) -> Arc<Self> {
        let cap = usize::try_from(total_len).unwrap_or(0);
        let mut buf = Vec::with_capacity(cap);
        buf.extend_from_slice(initial_prefix);
        let filled = buf.len();
        let finished = (filled as u64) >= total_len;

        Arc::new(Self {
            source_path,
            total_len,
            cancelled: AtomicBool::new(false),
            state: Mutex::new(ProgressiveFillState {
                buf,
                filled,
                finished,
                failed: false,
            }),
            condvar: Condvar::new(),
        })
    }

    fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
        self.condvar.notify_all();
    }

    fn copy_or_read_range(&self, start: u64, end_inclusive: u64, out: &mut Vec<u8>) -> io::Result<()> {
        out.clear();
        if start > end_inclusive || end_inclusive >= self.total_len {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid progressive byte range",
            ));
        }
        let want_len = usize::try_from(end_inclusive - start + 1)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "range overflow"))?;
        let end_excl = usize::try_from(end_inclusive + 1)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "range end overflow"))?;
        let start_usize = start as usize;

        {
            let mut guard = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            while guard.filled < end_excl && !guard.finished && !guard.failed {
                if self.cancelled.load(Ordering::Relaxed) {
                    return Err(io::Error::new(
                        io::ErrorKind::ConnectionAborted,
                        "progressive RAM entry evicted",
                    ));
                }
                // If caller seeks far ahead of the sequential background reader, serve immediately
                // via random-access read rather than waiting for intermediate megabytes to fill.
                if start > (guard.filled as u64).saturating_add(PROGRESSIVE_WAIT_AHEAD_BYTES) {
                    break;
                }
                let (next_guard, _) = self
                    .condvar
                    .wait_timeout(guard, Duration::from_millis(50))
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                guard = next_guard;
            }

            if guard.filled >= end_excl {
                out.extend_from_slice(&guard.buf[start_usize..end_excl]);
                return Ok(());
            }
        }

        // Fallback direct random-access disk read for far-ahead seeks while RAM fill is in flight.
        let mut f = File::open(&self.source_path)?;
        f.seek(SeekFrom::Start(start))?;
        out.resize(want_len, 0);
        f.read_exact(out)?;
        Ok(())
    }
}

fn run_progressive_fill_worker(
    mut file: File,
    prog: Arc<ProgressiveTrackBuffer>,
    shutdown: &AtomicBool,
) {
    let mut chunk = vec![0u8; PROGRESSIVE_FILL_CHUNK_BYTES];
    loop {
        if shutdown.load(Ordering::Relaxed) || prog.cancelled.load(Ordering::Relaxed) {
            let mut guard = prog
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.failed = true;
            prog.condvar.notify_all();
            return;
        }

        match file.read(&mut chunk) {
            Ok(0) => {
                let mut guard = prog
                    .state
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                guard.finished = true;
                prog.condvar.notify_all();
                return;
            }
            Ok(n) => {
                let mut guard = prog
                    .state
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                let remaining = (prog.total_len as usize).saturating_sub(guard.filled);
                let take = n.min(remaining);
                guard.buf.extend_from_slice(&chunk[..take]);
                guard.filled += take;
                if (guard.filled as u64) >= prog.total_len {
                    guard.finished = true;
                    prog.condvar.notify_all();
                    return;
                }
                prog.condvar.notify_all();
            }
            Err(ref e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => {
                let mut guard = prog
                    .state
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                guard.failed = true;
                prog.condvar.notify_all();
                return;
            }
        }
    }
}

#[derive(Clone)]
enum RamEntryPayload {
    Complete(Arc<Vec<u8>>),
    Progressive(Arc<ProgressiveTrackBuffer>),
}

impl RamEntryPayload {
    fn cancel(&self) {
        if let Self::Progressive(prog) = self {
            prog.cancel();
        }
    }
}

struct CachedRamEntry {
    token: String,
    source_path: PathBuf,
    filename: String,
    content_type: &'static str,
    payload: RamEntryPayload,
    file_len: u64,
    modified: Option<SystemTime>,
    last_used_tick: u64,
}

fn is_live_disk_signature_matching(
    path: &Path,
    expected_len: u64,
    expected_modified: Option<SystemTime>,
) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    meta.is_file() && meta.len() == expected_len && meta.modified().ok() == expected_modified
}

struct CacheState {
    max_mb: u32,
    max_bytes: u64,
    total_bytes: u64,
    entries: HashMap<String, CachedRamEntry>,
    token_to_key: HashMap<String, String>,
    pinned_token: Option<String>,
    in_flight_warming: HashSet<String>,
}

impl CacheState {
    fn new(max_mb: u32, max_bytes: u64) -> Self {
        Self {
            max_mb,
            max_bytes,
            total_bytes: 0,
            entries: HashMap::new(),
            token_to_key: HashMap::new(),
            pinned_token: None,
            in_flight_warming: HashSet::new(),
        }
    }

    fn effective_single_track_limit(&self) -> u64 {
        self.max_bytes.min(MAX_SINGLE_TRACK_BYTES)
    }

    fn pinned_entry_bytes(&self, exclude_key: Option<&str>) -> u64 {
        let Some(ref pinned_token) = self.pinned_token else {
            return 0;
        };
        let Some(key) = self.token_to_key.get(pinned_token) else {
            return 0;
        };
        if exclude_key == Some(key.as_str()) {
            return 0;
        }
        self.entries.get(key).map(|e| e.file_len).unwrap_or(0)
    }

    fn insert_entry(&mut self, canonical_key: String, entry: CachedRamEntry) {
        self.remove_by_key(&canonical_key);
        let bytes = entry.file_len;
        let token = entry.token.clone();
        self.entries.insert(canonical_key.clone(), entry);
        self.token_to_key.insert(token, canonical_key);
        self.total_bytes = self.total_bytes.saturating_add(bytes);
    }

    fn remove_by_key(&mut self, canonical_key: &str) -> Option<CachedRamEntry> {
        let removed = self.entries.remove(canonical_key)?;
        removed.payload.cancel();
        self.token_to_key.remove(&removed.token);
        // Recompute exact sum across remaining entries to guarantee zero drift or u64 underflow.
        self.total_bytes = self
            .entries
            .values()
            .map(|e| e.file_len)
            .fold(0u64, u64::saturating_add);
        if self.pinned_token.as_deref() == Some(removed.token.as_str()) {
            self.pinned_token = None;
        }
        Some(removed)
    }

    fn clear_all(&mut self) {
        for entry in self.entries.values() {
            entry.payload.cancel();
        }
        self.entries.clear();
        self.token_to_key.clear();
        self.pinned_token = None;
        self.total_bytes = 0;
    }

    /// Evict least-recently-used entries until `total_bytes + incoming_bytes <= max_bytes`
    /// and (when `reserve_slot` is true) `entries.len() < MAX_CACHED_TRACKS`.
    ///
    /// Always prefers evicting unpinned entries first; only evicts the pinned active token
    /// when `allow_evict_pinned` is true and no unpinned entries remain.
    fn evict_for_space(&mut self, incoming_bytes: u64, reserve_slot: bool, allow_evict_pinned: bool) {
        let target_bytes = self.max_bytes.saturating_sub(incoming_bytes);
        let target_entries = if reserve_slot {
            MAX_CACHED_TRACKS.saturating_sub(1)
        } else {
            MAX_CACHED_TRACKS
        };

        while self.total_bytes > target_bytes || self.entries.len() > target_entries {
            let unpinned_victim = self
                .entries
                .iter()
                .filter(|(_, entry)| self.pinned_token.as_deref() != Some(entry.token.as_str()))
                .min_by_key(|(_, entry)| entry.last_used_tick)
                .map(|(k, _)| k.clone());

            let victim_key = match unpinned_victim {
                Some(k) => k,
                None if allow_evict_pinned => match self
                    .entries
                    .iter()
                    .min_by_key(|(_, entry)| entry.last_used_tick)
                    .map(|(k, _)| k.clone())
                {
                    Some(k) => k,
                    None => break,
                },
                None => break,
            };

            self.remove_by_key(&victim_key);
        }
    }
}

struct CacheShared {
    state: Mutex<CacheState>,
    tick: AtomicU64,
    shutdown: AtomicBool,
    workers: Mutex<Vec<JoinHandle<()>>>,
}

impl CacheShared {
    fn new(max_mb: u32, max_bytes: u64) -> Self {
        Self {
            state: Mutex::new(CacheState::new(max_mb, max_bytes)),
            tick: AtomicU64::new(1),
            shutdown: AtomicBool::new(false),
            workers: Mutex::new(Vec::new()),
        }
    }

    fn reap_finished_workers(&self) {
        let mut finished = Vec::new();
        {
            let mut guard = self
                .workers
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let mut i = 0usize;
            while i < guard.len() {
                if guard[i].is_finished() {
                    finished.push(guard.swap_remove(i));
                } else {
                    i += 1;
                }
            }
        }
        for done in finished {
            let _ = done.join();
        }
    }

    fn track_worker(&self, handle: JoinHandle<()>) {
        self.reap_finished_workers();
        let mut guard = self
            .workers
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.push(handle);
    }

    fn next_tick(&self) -> u64 {
        self.tick.fetch_add(1, Ordering::Relaxed)
    }

    fn lock_state(&self) -> MutexGuard<'_, CacheState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

struct RamTrackCacheInner {
    shared: Arc<CacheShared>,
    bind_addr: SocketAddr,
    server_thread: Mutex<Option<JoinHandle<()>>>,
}

impl Drop for RamTrackCacheInner {
    fn drop(&mut self) {
        self.shared.shutdown.store(true, Ordering::SeqCst);
        self.shared.lock_state().clear_all();
        // Poke the loopback listener so a blocking accept() wakes immediately.
        let _ = TcpStream::connect_timeout(&self.bind_addr, Duration::from_millis(100));
        let handle = self
            .server_thread
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        if let Some(handle) = handle {
            let _ = handle.join();
        }
        let workers = {
            let mut guard = self
                .shared
                .workers
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            std::mem::take(&mut *guard)
        };
        for w in workers {
            let _ = w.join();
        }
    }
}

/// Thread-safe, cloneable in-memory RAM audio preload cache backed by an in-process
/// loopback HTTP byte-range server (`127.0.0.1:<ephemeral>`).
///
/// Serves preloaded `Arc<Vec<u8>>` audio tracks directly from memory with zero disk I/O
/// during playback, bounded strictly by `max_mb * 1024 * 1024` bytes and `MAX_CACHED_TRACKS`.
#[derive(Clone)]
pub struct RamTrackCache {
    inner: Arc<RamTrackCacheInner>,
}

impl fmt::Debug for RamTrackCache {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let state = self.inner.shared.lock_state();
        f.debug_struct("RamTrackCache")
            .field("bind_addr", &self.inner.bind_addr)
            .field("max_mb", &state.max_mb)
            .field("active_bytes", &state.total_bytes)
            .field("cached_tracks", &state.entries.len())
            .finish()
    }
}

impl RamTrackCache {
    /// Create a new RAM track cache with the given memory budget (normalized via
    /// [`normalize_ram_preload_max_mb`]) and start its loopback HTTP byte-range server.
    pub fn new(max_mb: u32) -> AppResult<Self> {
        let normalized = normalize_ram_preload_max_mb(max_mb);
        let max_bytes = (normalized as u64) * 1024 * 1024;
        Self::with_raw_budget(normalized, max_bytes)
    }

    fn with_raw_budget(max_mb: u32, max_bytes: u64) -> AppResult<Self> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let bind_addr = listener.local_addr()?;
        let shared = Arc::new(CacheShared::new(max_mb, max_bytes));
        let server_shared = Arc::clone(&shared);

        let server_thread = thread::Builder::new()
            .name("ram-preload-http".to_string())
            .spawn(move || run_http_server(listener, server_shared))?;

        Ok(Self {
            inner: Arc::new(RamTrackCacheInner {
                shared,
                bind_addr,
                server_thread: Mutex::new(Some(server_thread)),
            }),
        })
    }

    /// Update the RAM preload budget (normalized via [`normalize_ram_preload_max_mb`]).
    /// Immediately clears the cache if set to `0`, or evicts LRU entries if over the new budget.
    pub fn set_max_mb(&self, max_mb: u32) {
        let normalized = normalize_ram_preload_max_mb(max_mb);
        let max_bytes = (normalized as u64) * 1024 * 1024;
        let mut state = self.inner.shared.lock_state();
        state.max_mb = normalized;
        state.max_bytes = max_bytes;
        if normalized == 0 {
            state.clear_all();
        } else {
            state.evict_for_space(0, false, true);
        }
        drop(state);
        self.inner.shared.reap_finished_workers();
    }

    /// Return the current normalized RAM preload budget in MiB (`0`, `256`, `512`, or `1024`).
    pub fn max_mb(&self) -> u32 {
        self.inner.shared.lock_state().max_mb
    }

    /// Validate any cached entry for `path` against live `(file_size, mtime)` on disk,
    /// immediately evicting it and returning `true` if modified or deleted externally.
    pub fn invalidate_if_stale(&self, path: &Path) -> bool {
        let canonical_key = canonicalize_cache_key(path);
        let meta_opt = fs::metadata(path).ok();
        let mut state = self.inner.shared.lock_state();
        let is_stale = match (state.entries.get(&canonical_key), meta_opt) {
            (Some(entry), Some(meta)) => {
                !meta.is_file()
                    || meta.len() != entry.file_len
                    || meta.modified().ok() != entry.modified
            }
            (Some(_), None) => true,
            (None, _) => false,
        };
        if is_stale {
            state.remove_by_key(&canonical_key);
        }
        is_stale
    }

    /// Preload an audio file into RAM and pin it as the active playback entry.
    ///
    /// Returns `Ok(None)` cleanly when:
    /// - RAM preload is disabled (`max_mb == 0`)
    /// - The file does not exist or is not a regular file (evicting any stale cached copy)
    /// - The file is empty (`0` bytes) or exceeds `min(max_bytes, MAX_SINGLE_TRACK_BYTES)`
    ///
    /// Hits the cache in O(1) when `(file_size, mtime)` on disk still matches, and uses
    /// non-blocking progressive background filling for large tracks (`> 4 MiB`) so initial
    /// playback start is never blocked.
    pub fn preload_file(&self, path: &Path) -> AppResult<Option<RamPreloadHandle>> {
        let canonical_key = canonicalize_cache_key(path);
        let initial_limit = {
            let state = self.inner.shared.lock_state();
            if state.max_bytes == 0 {
                return Ok(None);
            }
            state.effective_single_track_limit()
        };

        let meta = match fs::metadata(path) {
            Ok(m) => m,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                self.inner.shared.lock_state().remove_by_key(&canonical_key);
                return Ok(None);
            }
            Err(e) => return Err(e.into()),
        };
        if !meta.is_file() {
            self.inner.shared.lock_state().remove_by_key(&canonical_key);
            return Ok(None);
        }

        let file_len = meta.len();
        if file_len == 0 || file_len > initial_limit {
            self.inner.shared.lock_state().remove_by_key(&canonical_key);
            return Ok(None);
        }
        let modified = meta.modified().ok();

        // O(1) resident cache hit check against live `(file_len, modified)` signature.
        {
            let mut state = self.inner.shared.lock_state();
            if state.max_bytes == 0 || file_len > state.effective_single_track_limit() {
                state.remove_by_key(&canonical_key);
                return Ok(None);
            }
            let mut stale = false;
            let hit = state.entries.get_mut(&canonical_key).and_then(|entry| {
                if entry.file_len == file_len && entry.modified == modified {
                    entry.last_used_tick = self.inner.shared.next_tick();
                    Some((entry.token.clone(), entry.filename.clone(), entry.file_len))
                } else {
                    stale = true;
                    None
                }
            });
            if let Some((token, filename, bytes)) = hit {
                state.pinned_token = Some(token.clone());
                return Ok(Some(self.build_handle(token, &filename, bytes)));
            }
            if stale {
                state.remove_by_key(&canonical_key);
            }
        }

        let safe_filename = sanitize_safe_filename(path);
        let content_type = content_type_for_path(path);

        // Large Hi-Res tracks (> 4 MiB): prime initial 64 KiB header and stream remaining bytes
        // into RAM asynchronously so playback starts instantaneously without blocking!
        if file_len > PROGRESSIVE_PRELOAD_THRESHOLD_BYTES {
            let mut open_file = match File::open(path) {
                Ok(f) => f,
                Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
                Err(e) => return Err(e.into()),
            };
            let prime_cap = (file_len as usize).min(PROGRESSIVE_INITIAL_PRIME_BYTES);
            let mut prime_buf = vec![0u8; prime_cap];
            let mut primed = 0usize;
            while primed < prime_cap {
                match open_file.read(&mut prime_buf[primed..prime_cap]) {
                    Ok(0) => break,
                    Ok(n) => primed += n,
                    Err(ref e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(e) => return Err(e.into()),
                }
            }
            if primed == 0 {
                return Ok(None);
            }

            let prog =
                ProgressiveTrackBuffer::new(path.to_path_buf(), file_len, &prime_buf[..primed]);
            let token = Uuid::new_v4().simple().to_string();

            {
                let mut state = self.inner.shared.lock_state();
                if state.max_bytes == 0 || file_len > state.effective_single_track_limit() {
                    return Ok(None);
                }
                state.remove_by_key(&canonical_key);
                state.evict_for_space(file_len, true, true);
                if state.total_bytes.saturating_add(file_len) > state.max_bytes
                    || state.entries.len() >= MAX_CACHED_TRACKS
                {
                    return Ok(None);
                }
                let tick = self.inner.shared.next_tick();
                state.insert_entry(
                    canonical_key,
                    CachedRamEntry {
                        token: token.clone(),
                        source_path: path.to_path_buf(),
                        filename: safe_filename.clone(),
                        content_type,
                        payload: RamEntryPayload::Progressive(Arc::clone(&prog)),
                        file_len,
                        modified,
                        last_used_tick: tick,
                    },
                );
                state.pinned_token = Some(token.clone());
            }

            if (primed as u64) < file_len {
                let worker_shared = Arc::clone(&self.inner.shared);
                if let Ok(worker) = thread::Builder::new()
                    .name("ram-progressive-fill".to_string())
                    .spawn(move || {
                        run_progressive_fill_worker(open_file, prog, &worker_shared.shutdown);
                    })
                {
                    self.inner.shared.track_worker(worker);
                }
            }

            return Ok(Some(self.build_handle(token, &safe_filename, file_len)));
        }

        // Compact tracks (<= 4 MiB): read directly outside lock.
        let raw_bytes = match fs::read(path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                self.inner.shared.lock_state().remove_by_key(&canonical_key);
                return Ok(None);
            }
            Err(e) => return Err(e.into()),
        };
        let actual_len = raw_bytes.len() as u64;
        if actual_len == 0 || actual_len > initial_limit {
            self.inner.shared.lock_state().remove_by_key(&canonical_key);
            return Ok(None);
        }

        let data = Arc::new(raw_bytes);

        let mut state = self.inner.shared.lock_state();
        if state.max_bytes == 0 || actual_len > state.effective_single_track_limit() {
            return Ok(None);
        }

        let concurrent_hit = state.entries.get_mut(&canonical_key).and_then(|entry| {
            if entry.file_len == actual_len && entry.modified == modified {
                entry.last_used_tick = self.inner.shared.next_tick();
                Some((entry.token.clone(), entry.filename.clone(), entry.file_len))
            } else {
                None
            }
        });
        if let Some((token, filename, bytes)) = concurrent_hit {
            state.pinned_token = Some(token.clone());
            return Ok(Some(self.build_handle(token, &filename, bytes)));
        }

        state.remove_by_key(&canonical_key);
        state.evict_for_space(actual_len, true, true);

        if state.total_bytes.saturating_add(actual_len) > state.max_bytes
            || state.entries.len() >= MAX_CACHED_TRACKS
        {
            return Ok(None);
        }

        let token = Uuid::new_v4().simple().to_string();
        let tick = self.inner.shared.next_tick();
        state.insert_entry(
            canonical_key,
            CachedRamEntry {
                token: token.clone(),
                source_path: path.to_path_buf(),
                filename: safe_filename.clone(),
                content_type,
                payload: RamEntryPayload::Complete(data),
                file_len: actual_len,
                modified,
                last_used_tick: tick,
            },
        );
        state.pinned_token = Some(token.clone());

        Ok(Some(self.build_handle(token, &safe_filename, actual_len)))
    }

    /// Spawn a lightweight background thread to pre-read the next track into RAM if
    /// RAM preload is enabled, the track is not already cached, and it fits within the
    /// remaining budget without evicting the currently pinned active track.
    ///
    /// Silently skips on any error or budget constraint.
    pub fn warm_lookahead_async(&self, path: PathBuf) {
        if self.inner.shared.shutdown.load(Ordering::Acquire) {
            return;
        }
        {
            let state = self.inner.shared.lock_state();
            if state.max_bytes == 0 || state.in_flight_warming.len() >= MAX_CONCURRENT_WARMS {
                return;
            }
        }

        let shared = Arc::clone(&self.inner.shared);
        if let Ok(worker) = thread::Builder::new()
            .name("ram-preload-warm".to_string())
            .spawn(move || warm_lookahead_worker(shared, path))
        {
            self.inner.shared.track_worker(worker);
        }
    }

    /// Return the total number of audio bytes currently resident in RAM.
    pub fn active_bytes(&self) -> u64 {
        self.inner.shared.lock_state().total_bytes
    }

    /// Evict all cached tracks from RAM immediately and reap finished worker handles.
    pub fn clear(&self) {
        self.inner.shared.lock_state().clear_all();
        self.inner.shared.reap_finished_workers();
    }

    fn build_handle(&self, token: String, filename: &str, bytes: u64) -> RamPreloadHandle {
        let url = format!("http://{}/ram/{}/{}", self.inner.bind_addr, token, filename);
        RamPreloadHandle { url, token, bytes }
    }
}

struct InFlightGuard {
    shared: Arc<CacheShared>,
    key: String,
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        self.shared.lock_state().in_flight_warming.remove(&self.key);
    }
}

fn warm_lookahead_worker(shared: Arc<CacheShared>, path: PathBuf) {
    if shared.shutdown.load(Ordering::Acquire) {
        return;
    }

    let meta = match fs::metadata(&path) {
        Ok(m) if m.is_file() => m,
        _ => return,
    };
    let file_len = meta.len();
    if file_len == 0 {
        return;
    }
    let modified = meta.modified().ok();
    let canonical_key = canonicalize_cache_key(&path);

    {
        let mut state = shared.lock_state();
        if state.max_bytes == 0 || file_len > state.effective_single_track_limit() {
            return;
        }
        let st = &mut *state;
        if let Some(entry) = st.entries.get_mut(&canonical_key) {
            if entry.file_len == file_len && entry.modified == modified {
                entry.last_used_tick = shared.next_tick();
                return;
            }
            // Do not overwrite the currently pinned active track from a background warm.
            if st.pinned_token.as_deref() == Some(entry.token.as_str()) {
                return;
            }
        }
        if state.in_flight_warming.contains(&canonical_key)
            || state.in_flight_warming.len() >= MAX_CONCURRENT_WARMS
        {
            return;
        }

        // Ensure the lookahead track fits alongside the currently pinned active track.
        let pinned_bytes = state.pinned_entry_bytes(Some(&canonical_key));
        if pinned_bytes.saturating_add(file_len) > state.max_bytes {
            return;
        }

        state.in_flight_warming.insert(canonical_key.clone());
    }

    let _guard = InFlightGuard {
        shared: Arc::clone(&shared),
        key: canonical_key.clone(),
    };

    let raw_bytes = match fs::read(&path) {
        Ok(bytes) if !bytes.is_empty() => bytes,
        _ => return,
    };
    if shared.shutdown.load(Ordering::Acquire) {
        return;
    }

    let actual_len = raw_bytes.len() as u64;
    let data = Arc::new(raw_bytes);
    let safe_filename = sanitize_safe_filename(&path);
    let content_type = content_type_for_path(&path);

    {
        let mut state = shared.lock_state();
        if state.max_bytes == 0 || actual_len > state.effective_single_track_limit() {
            return;
        }
        if let Some(entry) = state.entries.get(&canonical_key) {
            if entry.file_len == actual_len && entry.modified == modified {
                return;
            }
            if state.pinned_token.as_deref() == Some(entry.token.as_str()) {
                return;
            }
        }

        let pinned_bytes = state.pinned_entry_bytes(Some(&canonical_key));
        if pinned_bytes.saturating_add(actual_len) > state.max_bytes {
            return;
        }

        state.remove_by_key(&canonical_key);
        // Never evict the currently pinned active track during background lookahead warming.
        state.evict_for_space(actual_len, true, false);

        if state.total_bytes.saturating_add(actual_len) > state.max_bytes
            || state.entries.len() >= MAX_CACHED_TRACKS
        {
            return;
        }

        let token = Uuid::new_v4().simple().to_string();
        let tick = shared.next_tick();
        state.insert_entry(
            canonical_key,
            CachedRamEntry {
                token,
                source_path: path,
                filename: safe_filename,
                content_type,
                payload: RamEntryPayload::Complete(data),
                file_len: actual_len,
                modified,
                last_used_tick: tick,
            },
        );
    }
}

fn canonicalize_cache_key(path: &Path) -> String {
    let resolved = fs::canonicalize(path).unwrap_or_else(|_| {
        if let (Some(parent), Some(name)) = (path.parent(), path.file_name()) {
            if let Ok(canon_parent) = fs::canonicalize(parent) {
                return canon_parent.join(name);
            }
        }
        path.to_path_buf()
    });
    let text = resolved.to_string_lossy();
    if cfg!(windows) {
        let normalized = text.replace('/', "\\");
        normalized
            .strip_prefix(r"\\?\")
            .unwrap_or(&normalized)
            .to_lowercase()
    } else {
        text.into_owned()
    }
}

fn sanitize_safe_filename(path: &Path) -> String {
    let raw_stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("track");

    let mut stem = String::with_capacity(raw_stem.len().min(64));
    let mut prev_underscore = false;
    for ch in raw_stem.chars() {
        if stem.len() >= 64 {
            break;
        }
        if ch.is_ascii_alphanumeric() || ch == '-' {
            stem.push(ch);
            prev_underscore = false;
        } else if !prev_underscore {
            stem.push('_');
            prev_underscore = true;
        }
    }
    let clean_stem = stem.trim_matches(['_', '-']);
    let final_stem = if clean_stem.is_empty() {
        "track"
    } else {
        clean_stem
    };

    let raw_ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| {
            s.chars()
                .filter(|c| c.is_ascii_alphanumeric())
                .take(12)
                .collect::<String>()
                .to_ascii_lowercase()
        })
        .unwrap_or_default();

    if raw_ext.is_empty() {
        final_stem.to_string()
    } else {
        format!("{final_stem}.{raw_ext}")
    }
}

fn content_type_for_path(path: &Path) -> &'static str {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase());
    match ext.as_deref() {
        Some("flac") => "audio/flac",
        Some("wav") => "audio/wav",
        Some("aiff") | Some("aif") => "audio/aiff",
        Some("dsf") => "audio/x-dsf",
        Some("dff") => "audio/x-dff",
        Some("m4a") => "audio/mp4",
        Some("mp3") => "audio/mpeg",
        Some("ogg") => "audio/ogg",
        Some("opus") => "audio/opus",
        Some("wv") => "audio/x-wavpack",
        Some("ape") => "audio/x-ape",
        _ => "application/octet-stream",
    }
}

fn run_http_server(listener: TcpListener, shared: Arc<CacheShared>) {
    loop {
        if shared.shutdown.load(Ordering::Acquire) {
            break;
        }
        match listener.accept() {
            Ok((stream, _peer)) => {
                if shared.shutdown.load(Ordering::Acquire) {
                    drop(stream);
                    break;
                }
                let conn_shared = Arc::clone(&shared);
                match thread::Builder::new()
                    .name("ram-http-conn".to_string())
                    .spawn(move || handle_http_connection(stream, conn_shared))
                {
                    Ok(worker) => shared.track_worker(worker),
                    Err(err) => warn!("Failed to spawn RAM preload HTTP handler thread: {}", err),
                }
            }
            Err(ref e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(ref e) if e.kind() == io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(5));
            }
            Err(err) => {
                if shared.shutdown.load(Ordering::Acquire) {
                    break;
                }
                warn!("RAM preload HTTP accept error: {}", err);
                thread::sleep(Duration::from_millis(10));
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RangeParseResult {
    Satisfiable { start: u64, end: u64 },
    Unsatisfiable,
    Ignore,
}

fn parse_byte_range(header: &str, total: u64) -> RangeParseResult {
    let trimmed = header.trim();
    let Some((unit, spec_part)) = trimmed.split_once('=') else {
        return RangeParseResult::Ignore;
    };
    if !unit.trim().eq_ignore_ascii_case("bytes") {
        return RangeParseResult::Ignore;
    }

    let spec = spec_part.trim();
    if spec.is_empty() || spec.contains(',') {
        return RangeParseResult::Ignore;
    }

    let Some((start_str, end_str)) = spec.split_once('-') else {
        return RangeParseResult::Ignore;
    };
    let start_str = start_str.trim();
    let end_str = end_str.trim();

    if total == 0 {
        return RangeParseResult::Unsatisfiable;
    }

    match (start_str.is_empty(), end_str.is_empty()) {
        (true, true) => RangeParseResult::Ignore,
        // Suffix range: bytes=-N
        (true, false) => {
            let Ok(suffix) = end_str.parse::<u64>() else {
                return RangeParseResult::Ignore;
            };
            if suffix == 0 {
                return RangeParseResult::Unsatisfiable;
            }
            let start = total.saturating_sub(suffix);
            RangeParseResult::Satisfiable {
                start,
                end: total - 1,
            }
        }
        // Open-ended range: bytes=start-
        (false, true) => {
            let Ok(start) = start_str.parse::<u64>() else {
                return RangeParseResult::Ignore;
            };
            if start >= total {
                return RangeParseResult::Unsatisfiable;
            }
            RangeParseResult::Satisfiable {
                start,
                end: total - 1,
            }
        }
        // Closed range: bytes=start-end
        (false, false) => {
            let (Ok(start), Ok(end)) = (start_str.parse::<u64>(), end_str.parse::<u64>()) else {
                return RangeParseResult::Ignore;
            };
            if start >= total || start > end {
                return RangeParseResult::Unsatisfiable;
            }
            RangeParseResult::Satisfiable {
                start,
                end: end.min(total - 1),
            }
        }
    }
}

fn find_header_end(buf: &[u8]) -> Option<usize> {
    if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
        return Some(pos + 4);
    }
    buf.windows(2)
        .position(|w| w == b"\n\n")
        .map(|pos| pos + 2)
}

fn extract_ram_token(target: &str) -> Option<&str> {
    let path_with_query = if let Some(after_scheme) = target.strip_prefix("http://") {
        after_scheme
            .find('/')
            .map(|idx| &after_scheme[idx..])
            .unwrap_or("/")
    } else {
        target
    };
    let path = path_with_query
        .split(['?', '#'])
        .next()
        .unwrap_or(path_with_query);
    let rest = path.strip_prefix("/ram/")?;
    if rest.is_empty() {
        return None;
    }
    let mut segments = rest.split('/');
    let token = segments.next()?;
    if token.is_empty() {
        return None;
    }
    match segments.next() {
        None => Some(token),
        Some(filename) if !filename.is_empty() && segments.next().is_none() => Some(token),
        _ => None,
    }
}

fn write_simple_response(
    stream: &mut TcpStream,
    status: &str,
    extra_headers: &[(&str, &str)],
) -> io::Result<()> {
    let mut resp = format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n");
    for (name, value) in extra_headers {
        resp.push_str(name);
        resp.push_str(": ");
        resp.push_str(value);
        resp.push_str("\r\n");
    }
    resp.push_str("\r\n");
    stream.write_all(resp.as_bytes())?;
    let _ = stream.flush();
    Ok(())
}

fn write_body_chunked(
    stream: &mut TcpStream,
    data: &[u8],
    shutdown: &AtomicBool,
) -> io::Result<()> {
    for chunk in data.chunks(HTTP_WRITE_CHUNK_BYTES) {
        if shutdown.load(Ordering::Acquire) {
            return Ok(());
        }
        stream.write_all(chunk)?;
    }
    let _ = stream.flush();
    Ok(())
}

fn write_payload_range_chunked(
    stream: &mut TcpStream,
    payload: &RamEntryPayload,
    start: u64,
    end_inclusive: u64,
    shutdown: &AtomicBool,
) -> io::Result<()> {
    match payload {
        RamEntryPayload::Complete(data) => {
            let slice = &data[start as usize..=end_inclusive as usize];
            write_body_chunked(stream, slice, shutdown)
        }
        RamEntryPayload::Progressive(prog) => {
            let mut cursor = start;
            let mut scratch = Vec::with_capacity(HTTP_WRITE_CHUNK_BYTES);
            while cursor <= end_inclusive {
                if shutdown.load(Ordering::Acquire) || prog.cancelled.load(Ordering::Relaxed) {
                    return Ok(());
                }
                let chunk_end = cursor
                    .saturating_add((HTTP_WRITE_CHUNK_BYTES as u64) - 1)
                    .min(end_inclusive);
                prog.copy_or_read_range(cursor, chunk_end, &mut scratch)?;
                stream.write_all(&scratch)?;
                cursor = chunk_end + 1;
            }
            let _ = stream.flush();
            Ok(())
        }
    }
}

enum HeaderReadOutcome {
    Complete(Vec<u8>, usize),
    TooLarge,
    Aborted,
}

fn read_http_request_headers(stream: &mut TcpStream) -> HeaderReadOutcome {
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut buf = Vec::with_capacity(1024);
    let mut tmp = [0u8; 1024];
    loop {
        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            return HeaderReadOutcome::Aborted;
        };
        if remaining.is_zero() {
            return HeaderReadOutcome::Aborted;
        }
        let _ = stream.set_read_timeout(Some(remaining));
        match stream.read(&mut tmp) {
            Ok(0) => return HeaderReadOutcome::Aborted,
            Ok(n) => {
                let allowed = MAX_HTTP_HEADER_BYTES.saturating_sub(buf.len());
                let take = n.min(allowed);
                buf.extend_from_slice(&tmp[..take]);
                if let Some(end) = find_header_end(&buf) {
                    return HeaderReadOutcome::Complete(buf, end);
                }
                if buf.len() >= MAX_HTTP_HEADER_BYTES {
                    return HeaderReadOutcome::TooLarge;
                }
            }
            Err(ref e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => return HeaderReadOutcome::Aborted,
        }
    }
}

fn handle_http_connection(mut stream: TcpStream, shared: Arc<CacheShared>) {
    let _ = stream.set_nodelay(true);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(30)));

    let (buf, header_end) = match read_http_request_headers(&mut stream) {
        HeaderReadOutcome::Complete(buf, end) => (buf, end),
        HeaderReadOutcome::TooLarge => {
            let _ = write_simple_response(
                &mut stream,
                "431 Request Header Fields Too Large",
                &[],
            );
            return;
        }
        HeaderReadOutcome::Aborted => return,
    };

    let header_text = String::from_utf8_lossy(&buf[..header_end]);
    let mut lines = header_text.lines();
    let Some(request_line) = lines.next().map(|l| l.trim_end_matches('\r')) else {
        let _ = write_simple_response(&mut stream, "400 Bad Request", &[]);
        return;
    };

    let mut req_parts = request_line.split_whitespace();
    let (Some(method), Some(raw_target)) = (req_parts.next(), req_parts.next()) else {
        let _ = write_simple_response(&mut stream, "400 Bad Request", &[]);
        return;
    };

    let is_head = match method {
        "GET" => false,
        "HEAD" => true,
        _ => {
            let _ = write_simple_response(
                &mut stream,
                "405 Method Not Allowed",
                &[("Allow", "GET, HEAD")],
            );
            return;
        }
    };

    let mut range_header: Option<String> = None;
    for line in lines {
        let line = line.trim_end_matches('\r');
        if line.is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            if name.trim().eq_ignore_ascii_case("range") {
                range_header = Some(value.trim().to_string());
                break;
            }
        }
    }

    let Some(token) = extract_ram_token(raw_target) else {
        let _ = write_simple_response(&mut stream, "404 Not Found", &[]);
        return;
    };

    // Clone payload handle under lock and release immediately before live disk check & socket writes.
    let lookup = {
        let mut state = shared.lock_state();
        let key = state.token_to_key.get(token).cloned();
        key.and_then(|k| {
            state.entries.get_mut(&k).map(|entry| {
                entry.last_used_tick = shared.next_tick();
                (
                    k,
                    entry.token.clone(),
                    entry.source_path.clone(),
                    entry.file_len,
                    entry.modified,
                    entry.payload.clone(),
                    entry.content_type,
                )
            })
        })
    };

    let Some((
        canonical_key,
        entry_token,
        source_path,
        expected_len,
        expected_modified,
        payload,
        content_type,
    )) = lookup
    else {
        let _ = write_simple_response(&mut stream, "404 Not Found", &[]);
        return;
    };

    // Validate against live `(file_size, mtime)` on disk: if modified or deleted externally,
    // immediately invalidate the cached entry and refuse to serve stale RAM data!
    if !is_live_disk_signature_matching(&source_path, expected_len, expected_modified) {
        {
            let mut state = shared.lock_state();
            let same_token = state
                .entries
                .get(&canonical_key)
                .is_some_and(|e| e.token == entry_token);
            if same_token {
                state.remove_by_key(&canonical_key);
            }
        }
        let _ = write_simple_response(&mut stream, "404 Not Found", &[]);
        return;
    }

    let total = expected_len;

    if let Some(ref range_val) = range_header {
        match parse_byte_range(range_val, total) {
            RangeParseResult::Satisfiable { start, end } => {
                let content_len = (end - start) + 1;
                let headers = format!(
                    "HTTP/1.1 206 Partial Content\r\n\
                     Content-Type: {content_type}\r\n\
                     Accept-Ranges: bytes\r\n\
                     Content-Range: bytes {start}-{end}/{total}\r\n\
                     Content-Length: {content_len}\r\n\
                     Cache-Control: no-store\r\n\
                     Connection: close\r\n\r\n"
                );
                if stream.write_all(headers.as_bytes()).is_err() {
                    return;
                }
                if !is_head {
                    let _ = write_payload_range_chunked(
                        &mut stream,
                        &payload,
                        start,
                        end,
                        &shared.shutdown,
                    );
                } else {
                    let _ = stream.flush();
                }
                return;
            }
            RangeParseResult::Unsatisfiable => {
                let content_range = format!("bytes */{total}");
                let _ = write_simple_response(
                    &mut stream,
                    "416 Range Not Satisfiable",
                    &[
                        ("Accept-Ranges", "bytes"),
                        ("Content-Range", content_range.as_str()),
                    ],
                );
                return;
            }
            RangeParseResult::Ignore => {}
        }
    }

    let headers = format!(
        "HTTP/1.1 200 OK\r\n\
         Content-Type: {content_type}\r\n\
         Accept-Ranges: bytes\r\n\
         Content-Length: {total}\r\n\
         Cache-Control: no-store\r\n\
         Connection: close\r\n\r\n"
    );
    if stream.write_all(headers.as_bytes()).is_err() {
        return;
    }
    if !is_head && total > 0 {
        let _ = write_payload_range_chunked(&mut stream, &payload, 0, total - 1, &shared.shutdown);
    } else {
        let _ = stream.flush();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    struct RawHttpResponse {
        status_code: u16,
        headers: HashMap<String, String>,
        body: Vec<u8>,
    }

    fn send_http_request(url: &str, method: &str, extra_headers: &[(&str, &str)]) -> RawHttpResponse {
        let stripped = url.strip_prefix("http://").expect("http url");
        let (addr, path) = stripped.split_once('/').expect("host and path");
        let target = format!("/{path}");

        let mut stream = TcpStream::connect(addr).expect("connect loopback ram server");
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .expect("set read timeout");

        let mut req = format!("{method} {target} HTTP/1.1\r\nHost: {addr}\r\n");
        for (k, v) in extra_headers {
            req.push_str(k);
            req.push_str(": ");
            req.push_str(v);
            req.push_str("\r\n");
        }
        req.push_str("Connection: close\r\n\r\n");
        stream.write_all(req.as_bytes()).expect("write request");

        let mut raw = Vec::new();
        stream.read_to_end(&mut raw).expect("read response");

        let header_end = find_header_end(&raw).expect("valid http response header");
        let header_str = String::from_utf8_lossy(&raw[..header_end]);
        let mut lines = header_str.lines();
        let status_line = lines.next().expect("status line").trim_end_matches('\r');
        let status_code: u16 = status_line
            .split_whitespace()
            .nth(1)
            .expect("status code token")
            .parse()
            .expect("numeric status code");

        let mut headers = HashMap::new();
        for line in lines {
            let line = line.trim_end_matches('\r');
            if line.is_empty() {
                break;
            }
            if let Some((k, v)) = line.split_once(':') {
                headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
            }
        }

        RawHttpResponse {
            status_code,
            headers,
            body: raw[header_end..].to_vec(),
        }
    }

    fn make_pattern_bytes(len: usize, seed: u8) -> Vec<u8> {
        (0..len)
            .map(|i| ((i.wrapping_mul(31).wrapping_add(seed as usize)) % 251) as u8)
            .collect()
    }

    fn cache_with_test_byte_budget(max_bytes: u64) -> RamTrackCache {
        RamTrackCache::with_raw_budget(256, max_bytes).expect("create test ram cache")
    }

    fn assert_send_sync_clone<T: Send + Sync + Clone + 'static>() {}

    #[test]
    fn test_normalize_ram_preload_max_mb_and_traits() {
        assert_send_sync_clone::<RamTrackCache>();
        assert_eq!(DEFAULT_RAM_PRELOAD_MAX_MB, 512);
        assert_eq!(MAX_SINGLE_TRACK_BYTES, 512 * 1024 * 1024);

        assert_eq!(normalize_ram_preload_max_mb(0), 0);
        assert_eq!(normalize_ram_preload_max_mb(1), 256);
        assert_eq!(normalize_ram_preload_max_mb(128), 256);
        assert_eq!(normalize_ram_preload_max_mb(256), 256);
        assert_eq!(normalize_ram_preload_max_mb(257), 512);
        assert_eq!(normalize_ram_preload_max_mb(512), 512);
        assert_eq!(normalize_ram_preload_max_mb(513), 1024);
        assert_eq!(normalize_ram_preload_max_mb(2048), 1024);
        assert_eq!(normalize_ram_preload_max_mb(u32::MAX), 1024);
    }

    #[test]
    fn test_max_mb_zero_disables_preload_and_clears_existing_entries() {
        let dir = tempdir().unwrap();
        let track_path = dir.path().join("track01.flac");
        fs::write(&track_path, make_pattern_bytes(4096, 11)).unwrap();

        let cache = RamTrackCache::new(0).unwrap();
        assert_eq!(cache.max_mb(), 0);
        assert_eq!(cache.active_bytes(), 0);

        assert!(cache.preload_file(&track_path).unwrap().is_none());
        cache.warm_lookahead_async(track_path.clone());
        assert_eq!(cache.active_bytes(), 0);

        // Re-enable at 256 MiB -> preload works immediately over the bound loopback server.
        cache.set_max_mb(128);
        assert_eq!(cache.max_mb(), 256);
        let handle = cache
            .preload_file(&track_path)
            .unwrap()
            .expect("preload succeeds once enabled");
        assert_eq!(handle.bytes, 4096);
        assert_eq!(cache.active_bytes(), 4096);

        let ok_resp = send_http_request(&handle.url, "GET", &[]);
        assert_eq!(ok_resp.status_code, 200);
        assert_eq!(ok_resp.body.len(), 4096);

        // Setting max_mb back to 0 evicts immediately and invalidates the old URL.
        cache.set_max_mb(0);
        assert_eq!(cache.max_mb(), 0);
        assert_eq!(cache.active_bytes(), 0);

        let evicted_resp = send_http_request(&handle.url, "GET", &[]);
        assert_eq!(evicted_resp.status_code, 404);
    }

    #[test]
    fn test_preload_cache_hit_reuse_and_edge_cases() {
        let dir = tempdir().unwrap();
        let cache = cache_with_test_byte_budget(8192);

        // Missing file -> Ok(None)
        assert!(cache
            .preload_file(&dir.path().join("missing.flac"))
            .unwrap()
            .is_none());

        // Directory -> Ok(None)
        assert!(cache.preload_file(dir.path()).unwrap().is_none());

        // Empty file -> Ok(None)
        let empty_path = dir.path().join("empty.wav");
        fs::write(&empty_path, b"").unwrap();
        assert!(cache.preload_file(&empty_path).unwrap().is_none());

        // File exceeding budget -> Ok(None)
        let too_large_path = dir.path().join("huge.dsf");
        fs::write(&too_large_path, make_pattern_bytes(9000, 3)).unwrap();
        assert!(cache.preload_file(&too_large_path).unwrap().is_none());
        assert_eq!(cache.active_bytes(), 0);

        // Valid preload -> cache hit returns exact same handle (token & URL) via clone too.
        let track_path = dir.path().join("01 - 夜曲 (24bit-96kHz).flac");
        let payload_v1 = make_pattern_bytes(2048, 7);
        fs::write(&track_path, &payload_v1).unwrap();

        let h1 = cache
            .preload_file(&track_path)
            .unwrap()
            .expect("initial preload");
        assert!(h1.url.ends_with(".flac"));
        assert!(!h1.url.contains(' '));
        assert_eq!(h1.bytes, 2048);
        assert_eq!(cache.active_bytes(), 2048);

        let cloned_cache = cache.clone();
        let h2 = cloned_cache
            .preload_file(&track_path)
            .unwrap()
            .expect("cache hit");
        assert_eq!(h1, h2);
        assert_eq!(cache.active_bytes(), 2048);

        // Modifying the file invalidates the resident entry and serves the updated bytes.
        let payload_v2 = make_pattern_bytes(3072, 29);
        fs::write(&track_path, &payload_v2).unwrap();
        let h3 = cache
            .preload_file(&track_path)
            .unwrap()
            .expect("reload updated file");
        assert_ne!(h3.token, h1.token);
        assert_eq!(h3.bytes, 3072);
        assert_eq!(cache.active_bytes(), 3072);

        assert_eq!(send_http_request(&h1.url, "GET", &[]).status_code, 404);
        let r3 = send_http_request(&h3.url, "GET", &[]);
        assert_eq!(r3.status_code, 200);
        assert_eq!(r3.body, payload_v2);
    }

    #[test]
    fn test_http_200_206_head_range_mime_and_disconnect_safety() {
        let dir = tempdir().unwrap();
        let track_path = dir.path().join("master_take.flac");
        let payload = make_pattern_bytes(4096, 17);
        fs::write(&track_path, &payload).unwrap();

        let cache = RamTrackCache::new(512).unwrap();
        let handle = cache.preload_file(&track_path).unwrap().expect("preload");

        // Full 200 OK GET
        let full = send_http_request(&handle.url, "GET", &[]);
        assert_eq!(full.status_code, 200);
        assert_eq!(
            full.headers.get("content-type").map(String::as_str),
            Some("audio/flac")
        );
        assert_eq!(
            full.headers.get("accept-ranges").map(String::as_str),
            Some("bytes")
        );
        assert_eq!(
            full.headers.get("content-length").map(String::as_str),
            Some("4096")
        );
        assert_eq!(full.body, payload);

        // HEAD 200 OK (headers match, zero body bytes)
        let head = send_http_request(&handle.url, "HEAD", &[]);
        assert_eq!(head.status_code, 200);
        assert_eq!(
            head.headers.get("content-length").map(String::as_str),
            Some("4096")
        );
        assert!(head.body.is_empty());

        // 206 Partial Content: bytes=start-end
        let closed = send_http_request(&handle.url, "GET", &[("Range", "bytes=100-299")]);
        assert_eq!(closed.status_code, 206);
        assert_eq!(
            closed.headers.get("content-range").map(String::as_str),
            Some("bytes 100-299/4096")
        );
        assert_eq!(
            closed.headers.get("content-length").map(String::as_str),
            Some("200")
        );
        assert_eq!(closed.body.as_slice(), &payload[100..=299]);

        // 206 Partial Content: bytes=start- (open-ended)
        let open = send_http_request(&handle.url, "GET", &[("Range", "bytes=4000-")]);
        assert_eq!(open.status_code, 206);
        assert_eq!(
            open.headers.get("content-range").map(String::as_str),
            Some("bytes 4000-4095/4096")
        );
        assert_eq!(open.body.as_slice(), &payload[4000..=4095]);

        // 206 Partial Content: bytes=-suffix
        let suffix = send_http_request(&handle.url, "GET", &[("Range", "bytes=-64")]);
        assert_eq!(suffix.status_code, 206);
        assert_eq!(
            suffix.headers.get("content-range").map(String::as_str),
            Some("bytes 4032-4095/4096")
        );
        assert_eq!(suffix.body.as_slice(), &payload[4032..=4095]);

        // 206 Partial Content: end past EOF clamped to total - 1
        let clamped = send_http_request(&handle.url, "GET", &[("Range", "bytes=4050-99999")]);
        assert_eq!(clamped.status_code, 206);
        assert_eq!(
            clamped.headers.get("content-range").map(String::as_str),
            Some("bytes 4050-4095/4096")
        );
        assert_eq!(clamped.body.as_slice(), &payload[4050..=4095]);

        // HEAD with Range returns 206 + exact Content-Length and empty body
        let head_range = send_http_request(&handle.url, "HEAD", &[("Range", "bytes=0-15")]);
        assert_eq!(head_range.status_code, 206);
        assert_eq!(
            head_range.headers.get("content-range").map(String::as_str),
            Some("bytes 0-15/4096")
        );
        assert_eq!(
            head_range.headers.get("content-length").map(String::as_str),
            Some("16")
        );
        assert!(head_range.body.is_empty());

        // 416 Range Not Satisfiable
        let oob = send_http_request(&handle.url, "GET", &[("Range", "bytes=4096-")]);
        assert_eq!(oob.status_code, 416);
        assert_eq!(
            oob.headers.get("content-range").map(String::as_str),
            Some("bytes */4096")
        );

        // 404 Not Found for unknown token
        let unknown_url = format!("http://{}/ram/unknown_token/ghost.flac", cache.inner.bind_addr);
        assert_eq!(send_http_request(&unknown_url, "GET", &[]).status_code, 404);

        // 405 Method Not Allowed
        assert_eq!(send_http_request(&handle.url, "POST", &[]).status_code, 405);

        // Abrupt client disconnect before sending headers must not disrupt server
        let raw_conn = TcpStream::connect(cache.inner.bind_addr).expect("connect raw");
        drop(raw_conn);
        let after_drop = send_http_request(&handle.url, "GET", &[("Range", "bytes=0-31")]);
        assert_eq!(after_drop.status_code, 206);
        assert_eq!(after_drop.body.as_slice(), &payload[0..=31]);

        // MIME content-type coverage
        assert_eq!(content_type_for_path(Path::new("a.flac")), "audio/flac");
        assert_eq!(content_type_for_path(Path::new("a.WAV")), "audio/wav");
        assert_eq!(content_type_for_path(Path::new("a.aiff")), "audio/aiff");
        assert_eq!(content_type_for_path(Path::new("a.aif")), "audio/aiff");
        assert_eq!(content_type_for_path(Path::new("a.dsf")), "audio/x-dsf");
        assert_eq!(content_type_for_path(Path::new("a.dff")), "audio/x-dff");
        assert_eq!(content_type_for_path(Path::new("a.m4a")), "audio/mp4");
        assert_eq!(content_type_for_path(Path::new("a.mp3")), "audio/mpeg");
        assert_eq!(content_type_for_path(Path::new("a.ogg")), "audio/ogg");
        assert_eq!(content_type_for_path(Path::new("a.opus")), "audio/opus");
        assert_eq!(content_type_for_path(Path::new("a.wv")), "audio/x-wavpack");
        assert_eq!(content_type_for_path(Path::new("a.ape")), "audio/x-ape");
        assert_eq!(
            content_type_for_path(Path::new("a.bin")),
            "application/octet-stream"
        );
    }

    #[test]
    fn test_lru_budget_eviction_pinned_protection_and_lookahead() {
        let dir = tempdir().unwrap();
        let path_a = dir.path().join("a.flac");
        let path_b = dir.path().join("b.wav");
        let path_c = dir.path().join("c.dsf");
        let path_d = dir.path().join("d.dff");
        let path_e = dir.path().join("e.flac");

        let bytes_a = make_pattern_bytes(10_240, 1);
        let bytes_b = make_pattern_bytes(10_240, 2);
        let bytes_c = make_pattern_bytes(10_240, 3);
        let bytes_d = make_pattern_bytes(10_240, 4);
        let bytes_e = make_pattern_bytes(18_432, 5);

        fs::write(&path_a, &bytes_a).unwrap();
        fs::write(&path_b, &bytes_b).unwrap();
        fs::write(&path_c, &bytes_c).unwrap();
        fs::write(&path_d, &bytes_d).unwrap();
        fs::write(&path_e, &bytes_e).unwrap();

        // Budget = 24 KiB -> fits at most two 10 KiB tracks simultaneously.
        let cache = cache_with_test_byte_budget(24 * 1024);

        let ha = cache.preload_file(&path_a).unwrap().expect("preload A");
        let hb = cache.preload_file(&path_b).unwrap().expect("preload B");
        assert_eq!(cache.active_bytes(), 20_480);

        // Preloading C must evict LRU unpinned A, leaving B and C (C pinned).
        let hc = cache.preload_file(&path_c).unwrap().expect("preload C");
        assert_eq!(cache.active_bytes(), 20_480);
        assert_eq!(send_http_request(&ha.url, "GET", &[]).status_code, 404);
        // Touch C first then B so unpinned B has a newer LRU tick than pinned C.
        assert_eq!(send_http_request(&hc.url, "GET", &[]).body, bytes_c);
        assert_eq!(send_http_request(&hb.url, "GET", &[]).body, bytes_b);

        // Warm D asynchronously -> must evict unpinned B (even though B has newer tick)
        // while preserving pinned active track C.
        cache.warm_lookahead_async(path_d.clone());
        let key_d = canonicalize_cache_key(&path_d);
        let deadline = Instant::now() + Duration::from_secs(3);
        let warmed_token_d = loop {
            let token_opt = cache
                .inner
                .shared
                .lock_state()
                .entries
                .get(&key_d)
                .map(|e| e.token.clone());
            if let Some(tok) = token_opt {
                break tok;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for warm_lookahead_async(D)"
            );
            thread::sleep(Duration::from_millis(10));
        };

        assert_eq!(cache.active_bytes(), 20_480);
        assert_eq!(send_http_request(&hb.url, "GET", &[]).status_code, 404);
        assert_eq!(send_http_request(&hc.url, "GET", &[]).status_code, 200);

        // Preloading already-warmed D hits cache in O(1) (same token) and serves exact bytes.
        let hd = cache.preload_file(&path_d).unwrap().expect("hit warmed D");
        assert_eq!(hd.token, warmed_token_d);
        assert_eq!(send_http_request(&hd.url, "GET", &[]).body, bytes_d);

        // Track E (18 KiB) + pinned D (10 KiB) = 28 KiB > 24 KiB: lookahead must skip without evicting pinned D.
        cache.warm_lookahead_async(path_e.clone());
        thread::sleep(Duration::from_millis(80));
        let key_e = canonicalize_cache_key(&path_e);
        assert!(!cache.inner.shared.lock_state().entries.contains_key(&key_e));
        assert_eq!(send_http_request(&hd.url, "GET", &[]).status_code, 200);

        // Clear removes everything and invalidates URLs.
        cache.clear();
        assert_eq!(cache.active_bytes(), 0);
        assert_eq!(send_http_request(&hd.url, "GET", &[]).status_code, 404);
    }

    #[test]
    fn test_max_cached_tracks_entry_cap() {
        let dir = tempdir().unwrap();
        let cache = RamTrackCache::new(256).unwrap();

        let mut handles = Vec::new();
        for idx in 0..5u8 {
            let p = dir.path().join(format!("t{idx}.flac"));
            fs::write(&p, make_pattern_bytes(1024, idx)).unwrap();
            let h = cache.preload_file(&p).unwrap().expect("preload small track");
            handles.push(h);
        }

        assert_eq!(cache.active_bytes(), (MAX_CACHED_TRACKS as u64) * 1024);
        assert_eq!(send_http_request(&handles[0].url, "GET", &[]).status_code, 404);
        for h in &handles[1..] {
            assert_eq!(send_http_request(&h.url, "GET", &[]).status_code, 200);
        }
    }

    #[test]
    fn test_live_disk_modification_and_deletion_immediately_invalidate_cache() {
        let dir = tempdir().unwrap();
        let cache = RamTrackCache::new(256).unwrap();

        // 1. External file modification (size/mtime change) immediately invalidates stale HTTP token
        let track_path = dir.path().join("live_edit.flac");
        let v1 = make_pattern_bytes(4096, 11);
        fs::write(&track_path, &v1).unwrap();
        let h1 = cache.preload_file(&track_path).unwrap().expect("preload v1");
        assert_eq!(send_http_request(&h1.url, "GET", &[]).body, v1);

        let v2 = make_pattern_bytes(6144, 22);
        fs::write(&track_path, &v2).unwrap();
        // Old URL must detect disk signature mismatch and immediately evict & return 404!
        assert_eq!(send_http_request(&h1.url, "GET", &[]).status_code, 404);
        assert_eq!(cache.active_bytes(), 0);

        // Re-preloading loads v2 cleanly
        let h2 = cache.preload_file(&track_path).unwrap().expect("preload v2");
        assert_ne!(h1.token, h2.token);
        assert_eq!(send_http_request(&h2.url, "GET", &[]).body, v2);

        // 2. External file deletion immediately invalidates on preload_file / invalidate_if_stale / HTTP
        fs::remove_file(&track_path).unwrap();
        assert!(cache.invalidate_if_stale(&track_path));
        assert_eq!(cache.active_bytes(), 0);
        assert_eq!(send_http_request(&h2.url, "GET", &[]).status_code, 404);
        assert!(cache.preload_file(&track_path).unwrap().is_none());
    }

    #[test]
    fn test_progressive_non_blocking_preload_serves_full_and_far_range_seeks() {
        let dir = tempdir().unwrap();
        let cache = RamTrackCache::new(256).unwrap();

        // 5 MiB (> PROGRESSIVE_PRELOAD_THRESHOLD_BYTES = 4 MiB) exercises non-blocking progressive path.
        let big_path = dir.path().join("hires_5mb.wav");
        let big_bytes = make_pattern_bytes(5 * 1024 * 1024, 77);
        fs::write(&big_path, &big_bytes).unwrap();

        let h = cache
            .preload_file(&big_path)
            .unwrap()
            .expect("progressive preload");
        assert_eq!(h.bytes, big_bytes.len() as u64);

        // Immediate far-end Range seek (tail 1024 bytes) works without waiting or error.
        let tail_start = big_bytes.len() - 1024;
        let tail_end = big_bytes.len() - 1;
        let range_hdr = format!("bytes={tail_start}-{tail_end}");
        let range_resp = send_http_request(&h.url, "GET", &[("Range", &range_hdr)]);
        assert_eq!(range_resp.status_code, 206);
        assert_eq!(range_resp.body, &big_bytes[tail_start..=tail_end]);

        // Full GET returns all 5 MiB bit-identically.
        let full_resp = send_http_request(&h.url, "GET", &[]);
        assert_eq!(full_resp.status_code, 200);
        assert_eq!(full_resp.body, big_bytes);
    }

    #[test]
    fn ram_cache_clear_reaps_finished_worker_handles() {
        let dir = tempdir().unwrap();
        let track_a = dir.path().join("reap_a.flac");
        let track_b = dir.path().join("reap_b.flac");
        fs::write(&track_a, make_pattern_bytes(2048, 3)).unwrap();
        fs::write(&track_b, make_pattern_bytes(2048, 9)).unwrap();

        let cache = RamTrackCache::new(256).unwrap();
        let handle = cache
            .preload_file(&track_a)
            .unwrap()
            .expect("preload track_a");

        // Spawn a background warm worker whose JoinHandle is tracked synchronously in `workers`.
        cache.warm_lookahead_async(track_b);

        // Wait until the warm worker completes while its JoinHandle still sits in `workers`.
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let (count, all_finished) = {
                let guard = cache
                    .inner
                    .shared
                    .workers
                    .lock()
                    .unwrap_or_else(|p| p.into_inner());
                (
                    guard.len(),
                    !guard.is_empty() && guard.iter().all(|h| h.is_finished()),
                )
            };
            if count > 0 && all_finished {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for background worker to finish (count={count})"
            );
            thread::sleep(Duration::from_millis(10));
        }

        // Calling clear() must evict cached entries AND reap all finished worker JoinHandles.
        cache.clear();
        assert_eq!(cache.active_bytes(), 0);
        let remaining_workers = cache
            .inner
            .shared
            .workers
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .len();
        assert_eq!(
            remaining_workers, 0,
            "RamTrackCache::clear() must reap finished worker handles"
        );
        assert_eq!(send_http_request(&handle.url, "GET", &[]).status_code, 404);
    }
}
