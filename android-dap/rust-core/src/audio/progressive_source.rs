//! Progressive HTTP Range cloud audio stager & blocking `Read + Seek` reader for Android DAP v3.0.
//!
//! Eliminates the 40-second full-file wait when cloud-streaming large lossless masters
//! (e.g. `250 MB` `.dsf` / `.flac` / `.m4a`):
//! - 512 MiB byte-bounded LRU playback cache directory with `statvfs` free-space guard.
//! - Cold-boot `*.part` orphan sweep (protects any actively downloading `.part` file).
//! - 4-worker concurrent SVIP HTTP Range downloader:
//!   - Prioritizes the initial contiguous `4 MiB` head (plus `256 KiB` tail ID3/moov/seek-table region
//!     when file size exceeds head + tail).
//!   - Signals readiness via `tokio::sync::Notify` (and `std::sync::Condvar` for synchronous readers)
//!     so playback begins in `< 1.5s` on a `250 MB` `.dsf`.
//!   - Supports instant seek-priority range hints (`request_seek_offset(byte_offset)`) with
//!     epoch-based stale-range preemption across all 4 workers.
//!   - Clean immediate cancellation on track switch.
//!   - Optional expired-URL refresh callback for HTTP `403` / `410` pre-signed CDN expiry.
//! - `ProgressiveFileReader`: thread-safe positional `std::io::Read + std::io::Seek` reader using
//!   `pread` (`FileExt::read_at` on Unix, `seek_read` on Windows) that blocks smoothly until the
//!   requested byte range arrives, returning clean EOF/Error on cancel or network failure.
//!
//! Strictly bit-exact: zero transcoding, zero resampling, zero audio mutation.

use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::future::Future;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, RwLock, Weak};
use std::time::{Duration, Instant, SystemTime};

use md5::{Digest, Md5};
use once_cell::sync::Lazy;
use reqwest::header::{CONTENT_LENGTH, CONTENT_RANGE, RANGE, USER_AGENT};
use reqwest::{Client, StatusCode};
use symphonia::core::io::MediaSource;
use tokio::sync::Notify;
use tokio::task::JoinHandle;
use tracing::{debug, info, warn};

use crate::baidu::oauth::BAIDU_SVIP_P2SP_UA;
use crate::error::{AppError, AppResult};

/// Default LRU disk cache budget for cloud playback staging (`512 MiB`).
pub const DEFAULT_CLOUD_CACHE_MAX_BYTES: u64 = 512 * 1024 * 1024;
/// Minimum free disk space reserve kept untouched when staging cloud playback files (`256 MiB`).
pub const DEFAULT_MIN_FREE_DISK_BYTES: u64 = 256 * 1024 * 1024;
/// Number of concurrent HTTP Range downloader workers for the active track.
pub const PROGRESSIVE_WORKER_COUNT: usize = 4;
/// Number of concurrent HTTP Range workers for bounded next-track pre-staging (`max 1` next track).
pub const PRESTAGE_WORKER_COUNT: usize = 2;
/// Exponential backoff schedule (`150ms -> 400ms -> 900ms`) for byte-exact HTTP 206 resume self-healing.
pub const RESUME_BACKOFF_MS: [u64; 3] = [150, 400, 900];
/// Logical tracking block size (`256 KiB`) for contiguous ready-byte bitmap & wakeup granularity.
pub const PROGRESSIVE_BLOCK_BYTES: u64 = 256 * 1024;
/// Initial contiguous head window prefetched at highest priority before signaling playable (`4 MiB`).
pub const PROGRESSIVE_HEAD_BYTES: u64 = 4 * 1024 * 1024;
/// Tail metadata / ID3 / MP4 `moov` seek-table region prefetched right after head (`256 KiB`).
pub const PROGRESSIVE_TAIL_BYTES: u64 = 256 * 1024;
/// Maximum blocks claimed in one steady-state background Range request (`4 * 256 KiB = 1 MiB`).
const BODY_CLAIM_BLOCKS: usize = 4;
/// Maximum blocks claimed in one head/seek priority Range request (`2 * 256 KiB = 512 KiB`).
const PRIORITY_CLAIM_BLOCKS: usize = 2;
/// Maximum retry attempts per chunk/block before marking the session failed.
const MAX_CHUNK_RETRIES: u32 = 4;

static PROGRESSIVE_STREAM_HTTP_CLIENT: Lazy<Client> = Lazy::new(|| {
    Client::builder()
        .http1_only()
        .no_proxy()
        .connect_timeout(Duration::from_secs(12))
        .read_timeout(Duration::from_secs(30))
        .tcp_nodelay(true)
        .tcp_keepalive(Duration::from_secs(30))
        .pool_max_idle_per_host(PROGRESSIVE_WORKER_COUNT + 2)
        .redirect(reqwest::redirect::Policy::limited(8))
        .build()
        .unwrap_or_else(|_| Client::new())
});
/// Reader Condvar wait slice so cancellation and state errors are observed promptly.
const READER_POLL_INTERVAL: Duration = Duration::from_millis(250);

/// Optional async callback invoked when a pre-signed CDN URL expires (HTTP `403` / `410`).
pub type UrlRefreshFn = Arc<
    dyn Fn() -> Pin<Box<dyn Future<Output = AppResult<(String, Option<String>)>> + Send>>
        + Send
        + Sync,
>;

/// Request parameters to start (or attach to) a progressive cloud track staging session.
#[derive(Clone)]
pub struct ProgressiveStageRequest {
    /// Stable logical key identifying the track (e.g. `"share_url:fs_id"` or cloud path).
    pub cache_key: String,
    /// Pre-signed CDN download URL (or initial URL).
    pub url: String,
    /// Optional filename/extension hint (used for cache filename extension, e.g. `"track.dsf"`).
    pub filename_hint: Option<String>,
    /// Optional HTTP `User-Agent` (defaults to `BAIDU_SVIP_P2SP_UA`).
    pub user_agent: Option<String>,
    /// Optional known file size in bytes (avoids relying solely on probe headers when provided).
    pub expected_total_bytes: Option<u64>,
    /// Contiguous head bytes required before signaling playable (defaults to `4 MiB`).
    pub head_prefetch_bytes: u64,
    /// Tail bytes prefetched for ID3/moov/seek-table (defaults to `256 KiB`; set `0` to disable).
    pub tail_prefetch_bytes: u64,
    /// Optional HTTP client override (defaults to `ProgressiveCloudStager`'s shared client).
    pub http_client: Option<Client>,
    /// Optional callback to refresh an expired CDN URL on HTTP `403` / `410`.
    pub url_refresher: Option<UrlRefreshFn>,
}

impl ProgressiveStageRequest {
    pub fn new(cache_key: impl Into<String>, url: impl Into<String>) -> Self {
        Self {
            cache_key: cache_key.into(),
            url: url.into(),
            filename_hint: None,
            user_agent: None,
            expected_total_bytes: None,
            head_prefetch_bytes: PROGRESSIVE_HEAD_BYTES,
            tail_prefetch_bytes: PROGRESSIVE_TAIL_BYTES,
            http_client: None,
            url_refresher: None,
        }
    }

    pub fn with_filename(mut self, filename: impl Into<String>) -> Self {
        self.filename_hint = Some(filename.into());
        self
    }

    pub fn with_user_agent(mut self, ua: impl Into<String>) -> Self {
        self.user_agent = Some(ua.into());
        self
    }

    pub fn with_expected_size(mut self, size: u64) -> Self {
        if size > 0 {
            self.expected_total_bytes = Some(size);
        }
        self
    }

    pub fn with_head_bytes(mut self, bytes: u64) -> Self {
        self.head_prefetch_bytes = bytes.max(PROGRESSIVE_BLOCK_BYTES);
        self
    }

    pub fn with_tail_bytes(mut self, bytes: u64) -> Self {
        self.tail_prefetch_bytes = bytes;
        self
    }

    pub fn with_http_client(mut self, client: Client) -> Self {
        self.http_client = Some(client);
        self
    }

    pub fn with_url_refresher(mut self, refresher: UrlRefreshFn) -> Self {
        self.url_refresher = Some(refresher);
        self
    }
}

/// Snapshot of a progressive session's current download state.
#[derive(Debug, Clone)]
pub struct ProgressiveSessionStats {
    pub cache_key: String,
    pub staged_path: PathBuf,
    pub ready_bytes: u64,
    pub downloaded_bytes: u64,
    pub total_bytes: u64,
    pub is_ready: bool,
    pub is_complete: bool,
    pub is_cancelled: bool,
    pub error: Option<String>,
}

#[derive(Debug, Clone)]
struct LruEntry {
    path: PathBuf,
    size_bytes: u64,
    access_seq: u64,
}

struct LruCacheState {
    entries: HashMap<String, LruEntry>,
    active_part_paths: HashSet<PathBuf>,
    active_external_part: Option<PathBuf>,
    active_external_final: Option<PathBuf>,
    oversized_external_path: Option<PathBuf>,
    total_bytes: u64,
    next_seq: u64,
}

impl LruCacheState {
    fn new() -> Self {
        Self {
            entries: HashMap::new(),
            active_part_paths: HashSet::new(),
            active_external_part: None,
            active_external_final: None,
            oversized_external_path: None,
            total_bytes: 0,
            next_seq: 1,
        }
    }

    fn is_path_protected(&self, path: &Path, active_session_path: Option<&Path>) -> bool {
        if active_session_path == Some(path) {
            return true;
        }
        if self.active_part_paths.contains(path) {
            return true;
        }
        if self.active_external_final.as_deref() == Some(path) {
            return true;
        }
        if self.active_external_part.as_deref() == Some(path) {
            return true;
        }
        false
    }

    fn evict_to_target(
        &mut self,
        target_max: u64,
        active_session_path: Option<&Path>,
    ) -> (u64, Vec<PathBuf>) {
        if self.total_bytes <= target_max {
            return (0, Vec::new());
        }
        let mut sorted: Vec<(String, u64, u64, PathBuf)> = self
            .entries
            .iter()
            .map(|(k, v)| (k.clone(), v.access_seq, v.size_bytes, v.path.clone()))
            .collect();
        sorted.sort_by_key(|(_, seq, _, _)| *seq);

        let mut to_delete = Vec::new();
        let mut freed = 0u64;
        for (key, _seq, size, path) in sorted {
            if self.total_bytes <= target_max {
                break;
            }
            if self.is_path_protected(&path, active_session_path) {
                continue;
            }
            self.entries.remove(&key);
            self.total_bytes = self.total_bytes.saturating_sub(size);
            freed = freed.saturating_add(size);
            to_delete.push(path);
        }
        (freed, to_delete)
    }

    fn touch(&mut self, hash_key: &str) {
        let seq = self.next_seq;
        self.next_seq = self.next_seq.saturating_add(1);
        if let Some(entry) = self.entries.get_mut(hash_key) {
            entry.access_seq = seq;
        }
    }

    fn record_complete(&mut self, hash_key: String, path: PathBuf, size_bytes: u64) {
        let seq = self.next_seq;
        self.next_seq = self.next_seq.saturating_add(1);
        if let Some(prev) = self.entries.remove(&hash_key) {
            self.total_bytes = self.total_bytes.saturating_sub(prev.size_bytes);
            if prev.path != path {
                let _ = fs::remove_file(&prev.path);
            }
        }
        self.total_bytes = self.total_bytes.saturating_add(size_bytes);
        self.entries.insert(
            hash_key,
            LruEntry {
                path,
                size_bytes,
                access_seq: seq,
            },
        );
    }

    fn remove(&mut self, hash_key: &str) -> Option<LruEntry> {
        let removed = self.entries.remove(hash_key)?;
        self.total_bytes = self.total_bytes.saturating_sub(removed.size_bytes);
        Some(removed)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BlockState {
    Pending = 0,
    InFlight = 1,
    Done = 2,
}

struct RangeTracker {
    total_bytes: u64,
    block_size: u64,
    blocks: Vec<BlockState>,
    done_blocks: usize,
    /// Cached contiguous ready byte prefix starting at offset `0`.
    contiguous_ready_bytes: u64,
    /// Exact total downloaded bytes across all ranges (handles final partial block).
    downloaded_bytes: u64,
    /// Number of contiguous head bytes required to mark playback ready.
    head_target_bytes: u64,
    /// Tail bytes start block index (if tail prefetch is enabled).
    tail_start_block: Option<usize>,
    /// Current seek-priority target block requested by reader/player.
    priority_block: Option<usize>,
    /// Forward scan cursor for background fill when no higher-priority work exists.
    background_cursor: usize,
    /// Bumped whenever `request_seek_offset` moves priority far from in-flight bulk workers.
    seek_epoch: u64,
}

impl RangeTracker {
    fn new(total_bytes: u64, block_size: u64, head_bytes: u64, tail_bytes: u64) -> Self {
        let block_size = block_size.max(1024);
        let num_blocks = if total_bytes == 0 {
            0
        } else {
            ((total_bytes + block_size - 1) / block_size) as usize
        };
        let head_target_bytes = head_bytes.min(total_bytes);
        let tail_start_block = if tail_bytes > 0 && total_bytes > head_target_bytes.saturating_add(tail_bytes) {
            let tail_start_byte = total_bytes.saturating_sub(tail_bytes);
            Some((tail_start_byte / block_size) as usize)
        } else {
            None
        };
        Self {
            total_bytes,
            block_size,
            blocks: vec![BlockState::Pending; num_blocks],
            done_blocks: 0,
            contiguous_ready_bytes: 0,
            downloaded_bytes: 0,
            head_target_bytes,
            tail_start_block,
            priority_block: None,
            background_cursor: 0,
            seek_epoch: 0,
        }
    }

    fn mark_all_done(total_bytes: u64, block_size: u64) -> Self {
        let block_size = block_size.max(1024);
        let num_blocks = if total_bytes == 0 {
            0
        } else {
            ((total_bytes + block_size - 1) / block_size) as usize
        };
        Self {
            total_bytes,
            block_size,
            blocks: vec![BlockState::Done; num_blocks],
            done_blocks: num_blocks,
            contiguous_ready_bytes: total_bytes,
            downloaded_bytes: total_bytes,
            head_target_bytes: total_bytes,
            tail_start_block: None,
            priority_block: None,
            background_cursor: num_blocks,
            seek_epoch: 0,
        }
    }

    #[inline]
    fn block_bounds(&self, idx: usize) -> (u64, u64) {
        let start = (idx as u64).saturating_mul(self.block_size);
        let end = start
            .saturating_add(self.block_size)
            .min(self.total_bytes);
        (start, end)
    }

    #[inline]
    fn block_len(&self, idx: usize) -> u64 {
        let (s, e) = self.block_bounds(idx);
        e.saturating_sub(s)
    }

    #[inline]
    fn head_blocks(&self) -> usize {
        if self.head_target_bytes == 0 || self.blocks.is_empty() {
            return 0;
        }
        (((self.head_target_bytes + self.block_size - 1) / self.block_size) as usize)
            .min(self.blocks.len())
    }

    #[inline]
    fn is_complete(&self) -> bool {
        self.total_bytes > 0 && self.done_blocks == self.blocks.len()
    }

    #[inline]
    fn is_head_ready(&self) -> bool {
        self.total_bytes > 0 && self.contiguous_ready_bytes >= self.head_target_bytes
    }

    /// Return the exact number of contiguous ready bytes starting at `offset` (0 if `offset` not yet done).
    fn contiguous_ready_from(&self, offset: u64) -> u64 {
        if offset >= self.total_bytes || self.blocks.is_empty() {
            return 0;
        }
        let start_idx = (offset / self.block_size) as usize;
        if start_idx >= self.blocks.len() || self.blocks[start_idx] != BlockState::Done {
            return 0;
        }
        let mut idx = start_idx + 1;
        while idx < self.blocks.len() && self.blocks[idx] == BlockState::Done {
            idx += 1;
        }
        let end_byte = ((idx as u64).saturating_mul(self.block_size)).min(self.total_bytes);
        end_byte.saturating_sub(offset)
    }

    fn set_priority_offset(&mut self, byte_offset: u64) -> bool {
        if self.blocks.is_empty() || byte_offset >= self.total_bytes {
            return false;
        }
        let idx = (byte_offset / self.block_size) as usize;
        if self.blocks[idx] == BlockState::Done {
            return false;
        }
        let changed = self.priority_block != Some(idx);
        self.priority_block = Some(idx);
        if changed {
            self.seek_epoch = self.seek_epoch.saturating_add(1);
        }
        true
    }

    /// Claim the next pending block range `(start_block, end_block_exclusive, is_priority)`.
    /// Priority order:
    /// 1. Explicit `priority_block` (seek hint) + forward window (`<= PRIORITY_CLAIM_BLOCKS`).
    /// 2. Initial contiguous `4 MiB` head blocks (`<= PRIORITY_CLAIM_BLOCKS`).
    /// 3. Tail ID3/moov/seek-table region (`<= PRIORITY_CLAIM_BLOCKS`).
    /// 4. Forward wrap scan from `background_cursor` (`<= BODY_CLAIM_BLOCKS`).
    fn claim_next_range(&mut self) -> Option<(usize, usize, bool)> {
        let total = self.blocks.len();
        if total == 0 || self.done_blocks == total {
            return None;
        }

        // 1. Seek priority window
        if let Some(p) = self.priority_block {
            let p_clamped = p.min(total - 1);
            let search_end = (p_clamped + self.head_blocks().max(4)).min(total);
            if let Some(start) = self.find_pending(p_clamped, search_end) {
                let end = self.claim_run(start, PRIORITY_CLAIM_BLOCKS.min(total - start));
                return Some((start, end, true));
            }
            if self.blocks[p_clamped] == BlockState::Done {
                self.priority_block = None;
            }
        }

        // 2. Initial contiguous head (4 MiB)
        let head_end = self.head_blocks();
        if self.contiguous_ready_bytes < self.head_target_bytes {
            if let Some(start) = self.find_pending(0, head_end) {
                let max_len = PRIORITY_CLAIM_BLOCKS.min(head_end.saturating_sub(start));
                let end = self.claim_run(start, max_len);
                return Some((start, end, true));
            }
        }

        // 3. Tail ID3 / moov / seek-table region (256 KiB)
        if let Some(tail_start) = self.tail_start_block {
            if let Some(start) = self.find_pending(tail_start, total) {
                let end = self.claim_run(start, PRIORITY_CLAIM_BLOCKS.min(total - start));
                return Some((start, end, true));
            }
        }

        // 4. Steady-state forward fill from background cursor
        if let Some(start) = self.find_pending(self.background_cursor, total) {
            let end = self.claim_run(start, BODY_CLAIM_BLOCKS.min(total - start));
            self.background_cursor = end;
            return Some((start, end, false));
        }
        if let Some(start) = self.find_pending(0, self.background_cursor.min(total)) {
            let end = self.claim_run(start, BODY_CLAIM_BLOCKS.min(total - start));
            self.background_cursor = end;
            return Some((start, end, false));
        }

        None
    }

    fn find_pending(&self, from: usize, to: usize) -> Option<usize> {
        let end = to.min(self.blocks.len());
        (from..end).find(|&i| self.blocks[i] == BlockState::Pending)
    }

    fn claim_run(&mut self, start: usize, max_len: usize) -> usize {
        let mut end = start;
        let limit = (start + max_len.max(1)).min(self.blocks.len());
        while end < limit && self.blocks[end] == BlockState::Pending {
            self.blocks[end] = BlockState::InFlight;
            end += 1;
        }
        end
    }

    fn mark_block_done(&mut self, idx: usize) {
        if idx >= self.blocks.len() {
            return;
        }
        if self.blocks[idx] != BlockState::Done {
            self.blocks[idx] = BlockState::Done;
            self.done_blocks = self.done_blocks.saturating_add(1);
            self.downloaded_bytes = self
                .downloaded_bytes
                .saturating_add(self.block_len(idx))
                .min(self.total_bytes);
            // Advance contiguous prefix starting from 0
            let mut prefix_idx = (self.contiguous_ready_bytes / self.block_size) as usize;
            while prefix_idx < self.blocks.len() && self.blocks[prefix_idx] == BlockState::Done {
                prefix_idx += 1;
            }
            self.contiguous_ready_bytes =
                ((prefix_idx as u64).saturating_mul(self.block_size)).min(self.total_bytes);
            if self.priority_block == Some(idx) {
                self.priority_block = None;
            }
        }
    }

    fn release_in_flight(&mut self, start: usize, end: usize) {
        let limit = end.min(self.blocks.len());
        for i in start..limit {
            if self.blocks[i] == BlockState::InFlight {
                self.blocks[i] = BlockState::Pending;
            }
        }
    }

    /// True if a non-priority bulk worker should preempt its current range to serve a new seek.
    fn should_preempt_for_seek(&self, my_epoch: u64, range_start: usize, range_end: usize) -> bool {
        if self.seek_epoch == my_epoch {
            return false;
        }
        if let Some(p) = self.priority_block {
            if p >= range_start && p < range_end {
                return false;
            }
            return self.blocks.get(p).copied() == Some(BlockState::Pending);
        }
        false
    }
}

struct SharedSyncState {
    tracker: RangeTracker,
    active_path: PathBuf,
    final_path: PathBuf,
    part_path: PathBuf,
    error: Option<String>,
    ready_notified: bool,
    finalizing: bool,
    completed: bool,
    cached_in_lru: bool,
    cancelled: bool,
}

struct StagingState {
    cache_key: String,
    http: Client,
    url: RwLock<String>,
    user_agent: RwLock<String>,
    url_refresher: Option<UrlRefreshFn>,
    url_refresh_lock: tokio::sync::Mutex<()>,

    sync_mu: Mutex<SharedSyncState>,
    sync_cv: Condvar,

    ready_notify: Notify,
    work_notify: Notify,
    cancel_notify: Notify,

    cancelled: AtomicBool,
    completed: AtomicBool,
    ready_flag: AtomicBool,
    total_bytes: AtomicU64,
    ready_bytes: AtomicU64,
    downloaded_bytes: AtomicU64,
    active_readers: AtomicUsize,

    max_cache_bytes: u64,
    lru_cache: Arc<Mutex<LruCacheState>>,
    worker_handles: Mutex<Vec<JoinHandle<()>>>,
}

impl StagingState {
    fn request_seek_offset(&self, byte_offset: u64) {
        let should_wake = {
            let mut g = self
                .sync_mu
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            if g.completed || g.finalizing || g.cancelled || g.error.is_some() {
                false
            } else {
                g.tracker.set_priority_offset(byte_offset)
            }
        };
        if should_wake {
            self.work_notify.notify_waiters();
        }
    }

    fn cancel(&self) {
        if self.cancelled.swap(true, Ordering::SeqCst) {
            return;
        }
        let part_to_remove = {
            let mut g = self
                .sync_mu
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            g.cancelled = true;
            let p = if !g.cached_in_lru {
                Some(g.part_path.clone())
            } else {
                None
            };
            self.sync_cv.notify_all();
            p
        };
        self.cancel_notify.notify_waiters();
        self.ready_notify.notify_waiters();
        self.work_notify.notify_waiters();

        if let Ok(mut handles) = self.worker_handles.lock() {
            for h in handles.drain(..) {
                h.abort();
            }
        }

        if let Some(part_path) = part_to_remove {
            if let Ok(mut lru) = self.lru_cache.lock() {
                lru.active_part_paths.remove(&part_path);
            }
            // Only remove immediately if no synchronous reader still holds it open (Windows safety).
            if self.active_readers.load(Ordering::SeqCst) == 0 {
                let _ = fs::remove_file(&part_path);
            }
        }
    }

    fn fail(&self, message: String) {
        let part_to_remove = {
            let mut g = self
                .sync_mu
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            if g.completed || g.finalizing || g.cancelled || g.error.is_some() {
                None
            } else {
                g.error = Some(message);
                self.sync_cv.notify_all();
                if !g.cached_in_lru {
                    Some(g.part_path.clone())
                } else {
                    None
                }
            }
        };
        self.ready_notify.notify_waiters();
        self.work_notify.notify_waiters();
        self.cancel_notify.notify_waiters();

        if let Ok(mut handles) = self.worker_handles.lock() {
            for h in handles.drain(..) {
                h.abort();
            }
        }

        if let Some(part_path) = part_to_remove {
            if let Ok(mut lru) = self.lru_cache.lock() {
                lru.active_part_paths.remove(&part_path);
            }
            // Only remove immediately if no synchronous reader still holds it open (Windows safety).
            if self.active_readers.load(Ordering::SeqCst) == 0 {
                let _ = fs::remove_file(&part_path);
            }
        }
    }

    fn publish_progress(&self, g: &mut SharedSyncState) {
        let ready = g.tracker.contiguous_ready_bytes;
        let dl = g.tracker.downloaded_bytes;
        self.ready_bytes.store(ready, Ordering::Release);
        self.downloaded_bytes.store(dl, Ordering::Release);

        if !g.ready_notified && (g.tracker.is_head_ready() || g.tracker.is_complete()) {
            g.ready_notified = true;
            self.ready_flag.store(true, Ordering::Release);
            self.ready_notify.notify_waiters();
        }
        self.sync_cv.notify_all();
    }

    fn finalize_if_complete(&self, write_file: &File) -> bool {
        let paths = {
            let mut g = self
                .sync_mu
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            if g.completed || g.finalizing || g.cancelled || !g.tracker.is_complete() {
                return false;
            }
            g.finalizing = true;
            (g.part_path.clone(), g.final_path.clone(), g.tracker.total_bytes)
        };

        let (part_path, final_path, total_bytes) = paths;
        let _ = write_file.sync_data();

        // Single files larger than `max_cache_bytes` (512 MiB) stay playable at `part_path`
        // while active, but are NOT promoted into `lru_cache` so they never overflow the budget.
        let is_oversized = total_bytes > self.max_cache_bytes;
        let (promoted_path, cached_in_lru) = if is_oversized {
            let to_delete = {
                let mut lru = self.lru_cache.lock().unwrap_or_else(|p| p.into_inner());
                let (_, evicted) = lru.evict_to_target(0, Some(&part_path));
                evicted
            };
            for path in to_delete {
                let _ = fs::remove_file(&path);
            }
            warn!(
                "Progressive cloud file exceeds cache budget ({} > {} bytes); keeping transient uncached at {:?}",
                total_bytes, self.max_cache_bytes, part_path
            );
            (part_path.clone(), false)
        } else {
            // Atomically promote `.part` -> final LRU cache path.
            let promoted = if part_path != final_path {
                #[cfg(windows)]
                if final_path.exists() {
                    let _ = fs::remove_file(&final_path);
                }
                match fs::rename(&part_path, &final_path) {
                    Ok(()) => final_path.clone(),
                    Err(err) => {
                        warn!("Failed renaming progressive .part {:?} -> {:?}: {err}", part_path, final_path);
                        part_path.clone()
                    }
                }
            } else {
                final_path.clone()
            };

            let to_delete = {
                let hash_key = cache_file_stem(&self.cache_key);
                let mut lru = self.lru_cache.lock().unwrap_or_else(|p| p.into_inner());
                lru.active_part_paths.remove(&part_path);
                lru.record_complete(hash_key, promoted.clone(), total_bytes);
                let (_, evicted) = lru.evict_to_target(self.max_cache_bytes, Some(&promoted));
                evicted
            };
            for path in to_delete {
                let _ = fs::remove_file(&path);
            }
            (promoted, true)
        };

        {
            let mut g = self
                .sync_mu
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            g.active_path = promoted_path;
            g.completed = true;
            g.finalizing = false;
            g.cached_in_lru = cached_in_lru;
            if !g.ready_notified {
                g.ready_notified = true;
                self.ready_flag.store(true, Ordering::Release);
            }
            self.completed.store(true, Ordering::Release);
            self.ready_bytes.store(total_bytes, Ordering::Release);
            self.downloaded_bytes.store(total_bytes, Ordering::Release);
            self.sync_cv.notify_all();
        }
        self.ready_notify.notify_waiters();
        self.work_notify.notify_waiters();
        info!(
            "Progressive cloud cache completed: key={} bytes={} cached_in_lru={}",
            self.cache_key, total_bytes, cached_in_lru
        );
        true
    }

    async fn try_refresh_url(&self, failed_url: &str) -> Option<(String, String)> {
        let refresher = self.url_refresher.as_ref()?;
        let _guard = self.url_refresh_lock.lock().await;
        // Another worker may already have refreshed the URL while we waited on the lock.
        {
            let cur = self.url.read().ok()?.clone();
            if cur != failed_url && !cur.is_empty() {
                let ua = self
                    .user_agent
                    .read()
                    .ok()
                    .map(|u| u.clone())
                    .unwrap_or_else(|| BAIDU_SVIP_P2SP_UA.to_string());
                return Some((cur, ua));
            }
        }
        match refresher().await {
            Ok((new_url, new_ua_opt)) if !new_url.trim().is_empty() => {
                let clean_url = new_url.trim().to_string();
                if let Ok(mut g) = self.url.write() {
                    *g = clean_url.clone();
                }
                let ua = if let Some(new_ua) = new_ua_opt.filter(|s| !s.trim().is_empty()) {
                    if let Ok(mut g) = self.user_agent.write() {
                        *g = new_ua.clone();
                    }
                    new_ua
                } else {
                    self.user_agent
                        .read()
                        .ok()
                        .map(|u| u.clone())
                        .unwrap_or_else(|| BAIDU_SVIP_P2SP_UA.to_string())
                };
                info!("Refreshed expired progressive CDN URL for key={}", self.cache_key);
                Some((clean_url, ua))
            }
            Ok(_) => None,
            Err(err) => {
                warn!("Progressive URL refresh failed for {}: {err}", self.cache_key);
                None
            }
        }
    }

    fn open_readable_file(&self) -> io::Result<File> {
        let (active, final_p, part_p) = {
            let g = self.sync_mu.lock().unwrap_or_else(|p| p.into_inner());
            (g.active_path.clone(), g.final_path.clone(), g.part_path.clone())
        };
        if let Ok(f) = File::open(&active) {
            return Ok(f);
        }
        if let Ok(f) = File::open(&final_p) {
            return Ok(f);
        }
        File::open(&part_p)
    }
}

impl Drop for StagingState {
    fn drop(&mut self) {
        let part_to_remove = {
            let g = self.sync_mu.lock().unwrap_or_else(|p| p.into_inner());
            if !g.cached_in_lru {
                Some(g.part_path.clone())
            } else {
                None
            }
        };
        if let Some(part_path) = part_to_remove {
            if let Ok(mut lru) = self.lru_cache.lock() {
                lru.active_part_paths.remove(&part_path);
            }
            let _ = fs::remove_file(&part_path);
        }
    }
}

/// Handle to an active (or cached-complete) progressive cloud playback staging session.
#[derive(Clone)]
pub struct ProgressiveCloudSession {
    state: Arc<StagingState>,
}

impl ProgressiveCloudSession {
    pub fn cache_key(&self) -> &str {
        &self.state.cache_key
    }

    /// Growing staged `.part` path while downloading, or final cached path once complete.
    pub fn staged_path(&self) -> PathBuf {
        self.state
            .sync_mu
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .active_path
            .clone()
    }

    /// Contiguous ready byte count starting at offset `0`.
    #[inline]
    pub fn ready_bytes(&self) -> u64 {
        self.state.ready_bytes.load(Ordering::Acquire)
    }

    /// Total downloaded bytes across all ranges (head + tail + seek regions).
    #[inline]
    pub fn downloaded_bytes(&self) -> u64 {
        self.state.downloaded_bytes.load(Ordering::Acquire)
    }

    /// Total file size in bytes.
    #[inline]
    pub fn total_bytes(&self) -> u64 {
        self.state.total_bytes.load(Ordering::Acquire)
    }

    #[inline]
    pub fn is_ready(&self) -> bool {
        self.state.ready_flag.load(Ordering::Acquire)
    }

    #[inline]
    pub fn is_complete(&self) -> bool {
        self.state.completed.load(Ordering::Acquire)
    }

    #[inline]
    pub fn is_cancelled(&self) -> bool {
        self.state.cancelled.load(Ordering::Acquire)
    }

    pub fn error(&self) -> Option<String> {
        self.state
            .sync_mu
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .error
            .clone()
    }

    pub fn stats(&self) -> ProgressiveSessionStats {
        let g = self
            .state
            .sync_mu
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        ProgressiveSessionStats {
            cache_key: self.state.cache_key.clone(),
            staged_path: g.active_path.clone(),
            ready_bytes: g.tracker.contiguous_ready_bytes,
            downloaded_bytes: g.tracker.downloaded_bytes,
            total_bytes: g.tracker.total_bytes,
            is_ready: g.ready_notified || g.completed,
            is_complete: g.completed,
            is_cancelled: g.cancelled,
            error: g.error.clone(),
        }
    }

    /// Hint the 4-worker scheduler to immediately prioritize downloading `byte_offset`.
    pub fn request_seek_offset(&self, byte_offset: u64) {
        self.state.request_seek_offset(byte_offset);
    }

    /// Cancel all in-flight HTTP Range workers immediately (e.g. on track switch).
    pub fn cancel(&self) {
        self.state.cancel();
    }

    /// Await initial contiguous head (`4 MiB`, or full file if smaller) readiness via `Notify`.
    pub async fn wait_ready(&self) -> AppResult<()> {
        loop {
            let notified = self.state.ready_notify.notified();
            if self.state.cancelled.load(Ordering::Acquire) {
                return Err(AppError::Cancelled);
            }
            if let Some(err) = self.error() {
                return Err(AppError::Network(err));
            }
            if self.state.ready_flag.load(Ordering::Acquire)
                || self.state.completed.load(Ordering::Acquire)
            {
                return Ok(());
            }
            // Guard against lost wakeups across Tokio patch versions where `notified()`
            // is not registered until first poll.
            tokio::select! {
                _ = notified => {}
                _ = tokio::time::sleep(Duration::from_millis(50)) => {}
            }
        }
    }

    /// Bounded async wait for initial playable readiness.
    pub async fn wait_ready_timeout(&self, timeout: Duration) -> AppResult<()> {
        match tokio::time::timeout(timeout, self.wait_ready()).await {
            Ok(res) => res,
            Err(_) => Err(AppError::Network(format!(
                "云端无损首包缓冲超时 ({}s)",
                timeout.as_secs()
            ))),
        }
    }

    /// Open an independent positional `std::io::Read + std::io::Seek` progressive reader.
    pub fn open_reader(&self) -> AppResult<ProgressiveFileReader> {
        let file = self.state.open_readable_file().map_err(|e| {
            AppError::Io(format!("打开云端渐进缓存文件失败: {e}"))
        })?;
        self.state.active_readers.fetch_add(1, Ordering::SeqCst);
        Ok(ProgressiveFileReader {
            state: Arc::clone(&self.state),
            file: Some(file),
            cursor: 0,
            last_seek_hint: None,
        })
    }
}

/// Blocking positional `std::io::Read + std::io::Seek` reader over a growing progressive file.
///
/// Waits smoothly on a `Condvar` until the requested byte range arrives, issuing seek-priority
/// hints automatically when reading or seeking past buffered bytes. Returns clean EOF (`Ok(0)`)
/// at end-of-file and `std::io::Error` on cancellation or unrecoverable network failure.
pub struct ProgressiveFileReader {
    state: Arc<StagingState>,
    file: Option<File>,
    cursor: u64,
    last_seek_hint: Option<u64>,
}

impl ProgressiveFileReader {
    pub fn total_bytes(&self) -> u64 {
        self.state.total_bytes.load(Ordering::Acquire)
    }

    pub fn ready_bytes(&self) -> u64 {
        self.state.ready_bytes.load(Ordering::Acquire)
    }

    pub fn is_complete(&self) -> bool {
        self.state.completed.load(Ordering::Acquire)
    }

    pub fn request_seek_offset(&self, byte_offset: u64) {
        self.state.request_seek_offset(byte_offset);
    }

    pub fn cancel(&self) {
        self.state.cancel();
    }

    fn ensure_file_handle(&mut self) -> io::Result<&File> {
        if self.file.is_none() {
            self.file = Some(self.state.open_readable_file()?);
        }
        self.file
            .as_ref()
            .ok_or_else(|| io::Error::new(io::ErrorKind::Other, "staging file handle unavailable"))
    }

    fn wait_for_available_bytes(&mut self, offset: u64) -> io::Result<u64> {
        loop {
            let mut g = self
                .state
                .sync_mu
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            let total = g.tracker.total_bytes;
            if total > 0 && offset >= total {
                return Ok(0);
            }
            if g.completed {
                return Ok(total.saturating_sub(offset));
            }
            let avail = g.tracker.contiguous_ready_from(offset);
            if avail > 0 {
                return Ok(avail);
            }
            if g.cancelled {
                return Err(io::Error::new(
                    io::ErrorKind::Interrupted,
                    "cloud progressive stream cancelled",
                ));
            }
            if let Some(ref err_msg) = g.error {
                return Err(io::Error::new(io::ErrorKind::Other, err_msg.clone()));
            }

            // Issue priority hint when blocking on a missing range.
            let target_block = offset / PROGRESSIVE_BLOCK_BYTES;
            if self.last_seek_hint != Some(target_block) {
                self.last_seek_hint = Some(target_block);
                let woke = g.tracker.set_priority_offset(offset);
                if woke {
                    self.state.work_notify.notify_waiters();
                }
            }

            let (_guard, _timeout) = self
                .state
                .sync_cv
                .wait_timeout(g, READER_POLL_INTERVAL)
                .unwrap_or_else(|p| p.into_inner());
        }
    }
}

impl Drop for ProgressiveFileReader {
    fn drop(&mut self) {
        self.file.take();
        let remaining = self
            .state
            .active_readers
            .fetch_sub(1, Ordering::SeqCst)
            .saturating_sub(1);
        if remaining == 0 {
            let part_to_remove = {
                let g = self
                    .state
                    .sync_mu
                    .lock()
                    .unwrap_or_else(|p| p.into_inner());
                if !g.cached_in_lru && (g.cancelled || g.error.is_some()) {
                    Some(g.part_path.clone())
                } else {
                    None
                }
            };
            if let Some(part) = part_to_remove {
                if let Ok(mut lru) = self.state.lru_cache.lock() {
                    lru.active_part_paths.remove(&part);
                }
                let _ = fs::remove_file(&part);
            }
        }
    }
}

impl Read for ProgressiveFileReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let avail = self.wait_for_available_bytes(self.cursor)?;
        if avail == 0 {
            return Ok(0);
        }

        let want = (buf.len() as u64).min(avail) as usize;
        let offset = self.cursor;

        // Re-open once on handle error (e.g. `.part` promoted to final path while idle).
        let read_res = {
            let f = self.ensure_file_handle()?;
            read_at_exact_or_short(f, &mut buf[..want], offset)
        };
        let n = match read_res {
            Ok(0) => {
                self.file = None;
                let f = self.ensure_file_handle()?;
                read_at_exact_or_short(f, &mut buf[..want], offset)?
            }
            Ok(n) => n,
            Err(_) => {
                self.file = None;
                let f = self.ensure_file_handle()?;
                read_at_exact_or_short(f, &mut buf[..want], offset)?
            }
        };

        self.cursor = self.cursor.saturating_add(n as u64);
        Ok(n)
    }
}

impl Seek for ProgressiveFileReader {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        let total = self.state.total_bytes.load(Ordering::Acquire);
        let new_pos_i128 = match pos {
            SeekFrom::Start(off) => off as i128,
            SeekFrom::Current(delta) => (self.cursor as i128) + (delta as i128),
            SeekFrom::End(delta) => (total as i128) + (delta as i128),
        };
        if new_pos_i128 < 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "seek before start of progressive cloud file",
            ));
        }
        let new_pos = new_pos_i128.min(u64::MAX as i128) as u64;
        self.cursor = new_pos;

        if new_pos < total && !self.state.completed.load(Ordering::Acquire) {
            let need_hint = {
                let g = self
                    .state
                    .sync_mu
                    .lock()
                    .unwrap_or_else(|p| p.into_inner());
                g.tracker.contiguous_ready_from(new_pos) == 0
            };
            if need_hint {
                self.last_seek_hint = Some(new_pos / PROGRESSIVE_BLOCK_BYTES);
                self.state.request_seek_offset(new_pos);
            }
        }
        Ok(new_pos)
    }
}

static ACTIVE_PROGRESSIVE_READERS: Lazy<Mutex<HashMap<PathBuf, Weak<StagingState>>>> =
    Lazy::new(|| Mutex::new(HashMap::new()));

struct WirelessTrackRegistryEntry {
    stager: Weak<ProgressiveCloudStager>,
    runtime: tokio::runtime::Handle,
    request: ProgressiveStageRequest,
}

static WIRELESS_TRACK_REGISTRY: Lazy<Mutex<HashMap<PathBuf, WirelessTrackRegistryEntry>>> =
    Lazy::new(|| Mutex::new(HashMap::new()));

const MAX_WIRELESS_TRACK_REGISTRY_ENTRIES: usize = 256;

/// Register a deterministic wireless track path so `AudioDecoder::open` (running strictly on
/// `hires-audio-loader`, NEVER on the `-19` real-time pull thread) can seamlessly open either a
/// pre-staged `< 1ms` reader or on-demand HTTP 206 stream if the user manually jumps ahead.
pub fn register_wireless_track_source(
    planned_path: PathBuf,
    stager: &Arc<ProgressiveCloudStager>,
    runtime: tokio::runtime::Handle,
    request: ProgressiveStageRequest,
) {
    let mut map = WIRELESS_TRACK_REGISTRY
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    map.retain(|_, v| v.stager.strong_count() > 0);
    if map.len() >= MAX_WIRELESS_TRACK_REGISTRY_ENTRIES {
        map.clear();
    }
    map.insert(
        planned_path,
        WirelessTrackRegistryEntry {
            stager: Arc::downgrade(stager),
            runtime,
            request,
        },
    );
}

/// Clear registered wireless track mappings (e.g. when starting a new wireless queue or stopping).
pub fn clear_wireless_track_sources() {
    if let Ok(mut map) = WIRELESS_TRACK_REGISTRY.lock() {
        map.clear();
    }
}

/// Returns `true` if `path` has an active/pre-staged progressive session whose initial head is ready
/// (so `PreloadedLookahead` can pre-decode 512 KiB in `< 2ms` without blocking on network I/O).
pub fn is_active_progressive_ready(path: &Path) -> bool {
    let map = ACTIVE_PROGRESSIVE_READERS
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    let Some(state) = map.get(path).and_then(|w| w.upgrade()) else {
        return false;
    };
    !state.cancelled.load(Ordering::Acquire)
        && (state.ready_flag.load(Ordering::Acquire) || state.completed.load(Ordering::Acquire))
}

/// Returns `true` if `path` is either actively staged/pre-staged or registered in the wireless queue.
pub fn is_active_or_registered_progressive_path(path: &Path) -> bool {
    if is_active_progressive_ready(path) {
        return true;
    }
    if let Ok(map) = ACTIVE_PROGRESSIVE_READERS.lock() {
        if let Some(state) = map.get(path).and_then(|w| w.upgrade()) {
            if !state.cancelled.load(Ordering::Acquire) {
                return true;
            }
        }
    }
    if let Ok(map) = WIRELESS_TRACK_REGISTRY.lock() {
        if let Some(entry) = map.get(path) {
            return entry.stager.strong_count() > 0;
        }
    }
    false
}

fn register_active_progressive_state(part_path: &Path, final_path: &Path, state: &Arc<StagingState>) {
    let mut map = ACTIVE_PROGRESSIVE_READERS
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    map.retain(|_, w| w.strong_count() > 0);
    map.insert(part_path.to_path_buf(), Arc::downgrade(state));
    map.insert(final_path.to_path_buf(), Arc::downgrade(state));
}

/// If `path` belongs to an active, pre-staged, or recently-promoted `ProgressiveCloudSession`, open a
/// seek-preempting `ProgressiveFileReader` for `< 1ms` zero-wait Symphonia/DSD playback (eliminating
/// any `.part` -> final rename TOCTOU race). If `path` is registered in `WIRELESS_TRACK_REGISTRY`
/// (e.g. user manually jumped to a later track in a wireless queue), stages it on-demand on the
/// background loader thread (NEVER invoked from the `-19` RT audio thread).
pub fn open_active_progressive_reader(path: &Path) -> Option<ProgressiveFileReader> {
    let active_state = {
        let mut map = ACTIVE_PROGRESSIVE_READERS
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        map.retain(|_, w| w.strong_count() > 0);
        map.get(path).and_then(|w| w.upgrade())
    };
    if let Some(state) = active_state {
        if !state.cancelled.load(Ordering::Acquire) {
            let session = ProgressiveCloudSession { state };
            if let Ok(reader) = session.open_reader() {
                return Some(reader);
            }
        }
    }

    // Fallback for un-prestaged tracks in an active wireless queue (manual jump/next):
    let reg = {
        let map = WIRELESS_TRACK_REGISTRY
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        map.get(path).and_then(|entry| {
            entry
                .stager
                .upgrade()
                .map(|stager| (stager, entry.runtime.clone(), entry.request.clone()))
        })
    }?;

    let (stager, runtime, req) = reg;
    let staged = runtime.block_on(async move {
        let session = stager.start_or_attach(req).await?;
        session.wait_ready_timeout(Duration::from_secs(15)).await?;
        Ok::<_, AppError>(session)
    });
    match staged {
        Ok(session) => session.open_reader().ok(),
        Err(err) => {
            warn!("On-demand wireless track open failed for {:?}: {err}", path);
            None
        }
    }
}

impl MediaSource for ProgressiveFileReader {
    fn is_seekable(&self) -> bool {
        true
    }

    fn byte_len(&self) -> Option<u64> {
        let len = self.total_bytes();
        (len > 0).then_some(len)
    }
}

/// Manages a **512 MiB byte-bounded LRU** cloud playback cache directory with `statvfs`
/// free-space guard, cold-boot `*.part` orphan sweeping, and 4-worker SVIP HTTP Range staging.
#[derive(Clone)]
pub struct ProgressiveCloudStager {
    cache_dir: PathBuf,
    max_cache_bytes: u64,
    min_free_bytes: u64,
    http: Client,
    lru_cache: Arc<Mutex<LruCacheState>>,
    active_session: Arc<Mutex<Option<ProgressiveCloudSession>>>,
    prestage_session: Arc<Mutex<Option<ProgressiveCloudSession>>>,
}

impl ProgressiveCloudStager {
    /// Create a stager backed by `cache_dir` with default `512 MiB` LRU cap and `256 MiB`
    /// free-space reserve, immediately sweeping any orphaned `*.part` files from prior crashes.
    pub fn new(cache_dir: impl Into<PathBuf>) -> AppResult<Self> {
        Self::with_limits(
            cache_dir,
            DEFAULT_CLOUD_CACHE_MAX_BYTES,
            DEFAULT_MIN_FREE_DISK_BYTES,
        )
    }

    /// Create a stager with custom LRU cache cap and `statvfs` free-space guard reserve.
    pub fn with_limits(
        cache_dir: impl Into<PathBuf>,
        max_cache_bytes: u64,
        min_free_bytes: u64,
    ) -> AppResult<Self> {
        let dir = cache_dir.into();
        fs::create_dir_all(&dir).map_err(|e| {
            AppError::Io(format!("创建云播缓存目录失败 ({}): {e}", dir.display()))
        })?;

        let http = PROGRESSIVE_STREAM_HTTP_CLIENT.clone();

        let lru = Self::rebuild_lru_from_disk(&dir);
        let stager = Self {
            cache_dir: dir,
            max_cache_bytes: max_cache_bytes.max(PROGRESSIVE_HEAD_BYTES),
            min_free_bytes,
            http,
            lru_cache: Arc::new(Mutex::new(lru)),
            active_session: Arc::new(Mutex::new(None)),
            prestage_session: Arc::new(Mutex::new(None)),
        };

        let swept = stager.sweep_orphan_parts();
        if swept > 0 {
            info!("ProgressiveCloudStager cold-boot swept {swept} orphan .part files");
        }
        let _ = stager.evict_lru_to_budget(0);
        Ok(stager)
    }

    pub fn cache_dir(&self) -> &Path {
        &self.cache_dir
    }

    pub fn max_cache_bytes(&self) -> u64 {
        self.max_cache_bytes
    }

    pub fn current_cache_bytes(&self) -> u64 {
        self.lru_cache
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .total_bytes
    }

    /// Return a safe path inside `self.cache_dir` for an external cloud/web-audition stream
    /// and mark it active so neither LRU eviction nor orphan `.part` sweeping deletes it while
    /// downloading or playing.
    pub fn stage_external_stream_path(&self, file_name: &str) -> PathBuf {
        let _ = fs::create_dir_all(&self.cache_dir);
        let safe_name = sanitize_external_file_name(file_name);
        let path = self.cache_dir.join(&safe_name);
        let is_part = is_part_file_path(&path);

        let old_oversized = {
            let mut lru = self.lru_cache.lock().unwrap_or_else(|p| p.into_inner());
            if is_part {
                if let Some(prev_part) = lru.active_external_part.replace(path.clone()) {
                    if prev_part != path {
                        lru.active_part_paths.remove(&prev_part);
                    }
                }
                lru.active_part_paths.insert(path.clone());
                None
            } else {
                lru.active_external_final = Some(path.clone());
                if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
                    lru.touch(stem);
                }
                match lru.oversized_external_path.as_ref() {
                    Some(prev) if prev != &path => lru.oversized_external_path.take(),
                    _ => None,
                }
            }
        };
        if let Some(stale_big) = old_oversized {
            let _ = fs::remove_file(&stale_big);
        }
        path
    }

    /// Track a completed external stream/audition file in `lru_cache` and enforce the unified
    /// `max_cache_bytes` (`512 MiB`) LRU cap. Single files exceeding `max_cache_bytes` remain
    /// playable while active without overflowing `lru_cache`, and are removed once superseded.
    pub fn register_completed_external_file(&self, path: PathBuf) {
        let size = if path.is_file() {
            fs::metadata(&path).map(|m| m.len()).unwrap_or(0)
        } else {
            0
        };

        let sibling_part = PathBuf::from(format!("{}.part", path.display()));
        let key = path
            .file_stem()
            .and_then(|s| s.to_str())
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| cache_file_stem(&path.to_string_lossy()));

        let mut stale_files_to_remove: Vec<PathBuf> = Vec::new();
        let trigger_evict_needed: u64 = {
            let mut lru = self.lru_cache.lock().unwrap_or_else(|p| p.into_inner());
            lru.active_part_paths.remove(&sibling_part);
            if let Some(prev_part) = lru.active_external_part.take() {
                lru.active_part_paths.remove(&prev_part);
            }

            if size == 0 {
                if lru.active_external_final.as_ref() == Some(&path) {
                    lru.active_external_final = None;
                }
                lru.remove(&key);
                return;
            }

            lru.active_external_final = Some(path.clone());
            if let Some(prev_big) = lru.oversized_external_path.as_ref() {
                if prev_big != &path {
                    if let Some(old) = lru.oversized_external_path.take() {
                        stale_files_to_remove.push(old);
                    }
                }
            }

            if size > self.max_cache_bytes {
                if let Some(prev_entry) = lru.remove(&key) {
                    if prev_entry.path != path {
                        stale_files_to_remove.push(prev_entry.path);
                    }
                }
                lru.oversized_external_path = Some(path);
                self.max_cache_bytes
            } else {
                lru.record_complete(key, path, size);
                0
            }
        };

        for stale in stale_files_to_remove {
            let _ = fs::remove_file(&stale);
        }
        self.evict_lru_to_budget(trigger_evict_needed);
    }

    /// Cold-boot (and runtime-safe) sweep of orphaned `*.part` files not belonging to any active session.
    pub fn sweep_orphan_parts(&self) -> usize {
        let active: HashSet<PathBuf> = {
            let lru = self.lru_cache.lock().unwrap_or_else(|p| p.into_inner());
            let mut set = lru.active_part_paths.clone();
            if let Some(ref p) = lru.active_external_part {
                set.insert(p.clone());
            }
            if let Some(ref f) = lru.active_external_final {
                set.insert(PathBuf::from(format!("{}.part", f.display())));
            }
            set
        };

        let mut removed = 0usize;
        let Ok(entries) = fs::read_dir(&self.cache_dir) else {
            return 0;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            if is_part_file_path(&path) && !active.contains(&path) && fs::remove_file(&path).is_ok()
            {
                removed += 1;
            }
        }
        removed
    }

    /// Deterministic final cache path for `(cache_key, filename_hint)` so wireless queue tracks
    /// can be bound to `ACTIVE_PROGRESSIVE_READERS` before download completes (`< 1ms` open).
    pub fn planned_cache_path(&self, cache_key: &str, filename_hint: Option<&str>) -> PathBuf {
        let hash_stem = cache_file_stem(cache_key);
        let ext = sanitize_extension(filename_hint);
        self.cache_dir.join(format!("{hash_stem}.{ext}"))
    }

    pub fn prestage_session(&self) -> Option<ProgressiveCloudSession> {
        self.prestage_session
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    /// Cancel any bounded next-track pre-staging session immediately (e.g. on `onTrimMemory`,
    /// stop, clear queue, or manual skip).
    pub fn cancel_prestage(&self) {
        let prev = self
            .prestage_session
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take();
        if let Some(s) = prev {
            s.cancel();
        }
    }

    /// Promote the bounded `prestage_session` into `active_session` atomically if its `cache_key`
    /// matches `cache_key` and it is still healthy.
    pub fn promote_prestage_if_matches(&self, cache_key: &str) -> Option<ProgressiveCloudSession> {
        let promoted = {
            let mut slot = self
                .prestage_session
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            if let Some(ref pre) = *slot {
                if pre.cache_key() == cache_key && !pre.is_cancelled() && pre.error().is_none() {
                    slot.take()
                } else {
                    None
                }
            } else {
                None
            }
        }?;
        let old_active = {
            let mut active_slot = self
                .active_session
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            let prev = active_slot.take();
            *active_slot = Some(promoted.clone());
            prev
        };
        if let Some(prev) = old_active {
            if prev.cache_key() != promoted.cache_key() {
                prev.cancel();
            }
        }
        Some(promoted)
    }

    /// Evict least-recently-used completed cache files until `current_bytes + needed_bytes <= max_cache_bytes`.
    pub fn evict_lru_to_budget(&self, needed_bytes: u64) -> u64 {
        let target_max = self.max_cache_bytes.saturating_sub(needed_bytes);
        let active_session_path = self
            .active_session()
            .filter(|s| !s.is_cancelled())
            .map(|s| s.staged_path());
        let prestage_session_path = self
            .prestage_session()
            .filter(|s| !s.is_cancelled())
            .map(|s| s.staged_path());
        let (freed, to_delete) = {
            let mut lru = self.lru_cache.lock().unwrap_or_else(|p| p.into_inner());
            if let Some(ref p) = prestage_session_path {
                lru.active_part_paths.insert(p.clone());
            }
            let res = lru.evict_to_target(target_max, active_session_path.as_deref());
            if let Some(ref p) = prestage_session_path {
                if !is_part_file_path(p) {
                    lru.active_part_paths.remove(p);
                }
            }
            res
        };
        for path in to_delete {
            let _ = fs::remove_file(&path);
        }
        freed
    }

    /// Evict completed LRU entries if needed to satisfy the `statvfs` free-space guard for `needed_bytes`.
    pub fn ensure_free_space(&self, needed_bytes: u64) -> AppResult<()> {
        let required = needed_bytes.saturating_add(self.min_free_bytes);
        let mut avail = query_free_disk_space(&self.cache_dir)?;
        if avail >= required {
            return Ok(());
        }

        // Try freeing cached entries oldest-first before failing (preserving active streams).
        let deficit = required.saturating_sub(avail);
        let active_session_path = self
            .active_session()
            .filter(|s| !s.is_cancelled())
            .map(|s| s.staged_path());
        let mut to_delete: Vec<PathBuf> = Vec::new();
        let mut freed = 0u64;
        {
            let mut lru = self.lru_cache.lock().unwrap_or_else(|p| p.into_inner());
            let mut sorted: Vec<(String, u64, u64, PathBuf)> = lru
                .entries
                .iter()
                .map(|(k, v)| (k.clone(), v.access_seq, v.size_bytes, v.path.clone()))
                .collect();
            sorted.sort_by_key(|(_, seq, _, _)| *seq);

            for (key, _seq, size, path) in sorted {
                if freed >= deficit {
                    break;
                }
                if lru.is_path_protected(&path, active_session_path.as_deref()) {
                    continue;
                }
                lru.entries.remove(&key);
                lru.total_bytes = lru.total_bytes.saturating_sub(size);
                freed = freed.saturating_add(size);
                to_delete.push(path);
            }
        }
        for path in to_delete {
            let _ = fs::remove_file(&path);
        }

        avail = query_free_disk_space(&self.cache_dir)?;
        if avail < required {
            return Err(AppError::DiskSpaceInsufficient {
                required_bytes: required,
                available_bytes: avail,
            });
        }
        Ok(())
    }

    /// Return the completed cached file path if `cache_key` is already cached on disk.
    pub fn resolve_cached_path(&self, cache_key: &str, filename_hint: Option<&str>) -> Option<PathBuf> {
        let hash_key = cache_file_stem(cache_key);
        let ext = sanitize_extension(filename_hint);
        let candidate = self.cache_dir.join(format!("{hash_key}.{ext}"));

        let mut lru = self.lru_cache.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(entry) = lru.entries.get(&hash_key) {
            if entry.path.is_file() {
                let path = entry.path.clone();
                lru.touch(&hash_key);
                return Some(path);
            }
            lru.remove(&hash_key);
        }
        if candidate.is_file() {
            let size = fs::metadata(&candidate).map(|m| m.len()).unwrap_or(0);
            if size > 0 && size <= self.max_cache_bytes {
                lru.record_complete(hash_key, candidate.clone(), size);
                return Some(candidate);
            }
        }
        None
    }

    /// Remove a specific cached track entry by `cache_key`.
    pub fn remove_cached(&self, cache_key: &str) -> bool {
        let hash_key = cache_file_stem(cache_key);
        let removed = self
            .lru_cache
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(&hash_key);
        if let Some(entry) = removed {
            let _ = fs::remove_file(&entry.path);
            return true;
        }
        false
    }

    /// Remove all completed cached files (and orphaned `.part` files).
    pub fn clear_cache(&self) -> usize {
        let (mut paths, old_oversized): (Vec<PathBuf>, Option<PathBuf>) = {
            let mut lru = self.lru_cache.lock().unwrap_or_else(|p| p.into_inner());
            lru.total_bytes = 0;
            lru.active_external_final = None;
            if let Some(p) = lru.active_external_part.take() {
                lru.active_part_paths.remove(&p);
            }
            let big = lru.oversized_external_path.take();
            (lru.entries.drain().map(|(_, v)| v.path).collect(), big)
        };
        if let Some(big) = old_oversized {
            paths.push(big);
        }
        let mut count = 0usize;
        for p in paths {
            if fs::remove_file(&p).is_ok() {
                count += 1;
            }
        }
        count + self.sweep_orphan_parts()
    }

    pub fn active_session(&self) -> Option<ProgressiveCloudSession> {
        self.active_session
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    /// Cancel the currently active progressive staging session and any bounded next-track pre-stage.
    pub fn cancel_active(&self) {
        self.cancel_prestage();
        let prev = self
            .active_session
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take();
        if let Some(s) = prev {
            s.cancel();
        }
        let old_oversized = {
            let mut lru = self.lru_cache.lock().unwrap_or_else(|p| p.into_inner());
            lru.active_external_final = None;
            if let Some(p) = lru.active_external_part.take() {
                lru.active_part_paths.remove(&p);
            }
            lru.oversized_external_path.take()
        };
        if let Some(big) = old_oversized {
            let _ = fs::remove_file(&big);
        }
    }

    /// Forward seek-priority hint to the active session.
    pub fn request_seek_offset(&self, byte_offset: u64) {
        if let Some(s) = self.active_session() {
            s.request_seek_offset(byte_offset);
        }
    }

    /// Growing staged path of the active session (if any).
    pub fn staged_path(&self) -> Option<PathBuf> {
        self.active_session().map(|s| s.staged_path())
    }

    /// Contiguous ready bytes of the active session (0 if none).
    pub fn ready_bytes(&self) -> u64 {
        self.active_session().map(|s| s.ready_bytes()).unwrap_or(0)
    }

    /// Total bytes of the active session (0 if none).
    pub fn total_bytes(&self) -> u64 {
        self.active_session().map(|s| s.total_bytes()).unwrap_or(0)
    }

    /// Returns `true` when the active session has finished downloading all bytes.
    pub fn is_complete(&self) -> bool {
        self.active_session()
            .map(|s| s.is_complete())
            .unwrap_or(false)
    }

    /// Pre-stage the single next track in the background (`PRESTAGE_WORKER_COUNT = 2` workers,
    /// strictly bounded to **max 1** pre-staged track at any time) without interrupting the active
    /// playing session. Calling `start_or_attach` for the same `cache_key` later promotes this
    /// session atomically in `0ms`.
    pub async fn prestage_next(
        &self,
        req: ProgressiveStageRequest,
    ) -> AppResult<ProgressiveCloudSession> {
        if let Some(active) = self.active_session() {
            if active.cache_key() == req.cache_key
                && !active.is_cancelled()
                && active.error().is_none()
            {
                return Ok(active);
            }
        }
        if let Some(existing_pre) = self.prestage_session() {
            if existing_pre.cache_key() == req.cache_key
                && !existing_pre.is_cancelled()
                && existing_pre.error().is_none()
            {
                return Ok(existing_pre);
            }
        }
        // Strictly enforce max 1 pre-staged next track.
        self.cancel_prestage();

        let session = self.spawn_staging_session(req, PRESTAGE_WORKER_COUNT).await?;
        let replaced = {
            let mut slot = self
                .prestage_session
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            slot.replace(session.clone())
        };
        if let Some(old) = replaced {
            if old.cache_key() != session.cache_key() {
                old.cancel();
            }
        }
        Ok(session)
    }

    /// Start a new progressive 4-worker HTTP Range staging session (cancelling any previous
    /// session for a different track), or immediately promote a matching `prestage_session` /
    /// attach to a completed LRU cache hit.
    ///
    /// Note: returns as soon as probing completes and workers are spawned. Call
    /// `session.wait_ready().await` to block until the contiguous `4 MiB` head is on disk.
    pub async fn start_or_attach(
        &self,
        req: ProgressiveStageRequest,
    ) -> AppResult<ProgressiveCloudSession> {
        // 0. Instant 0ms promotion if this track was already pre-staged as next track!
        if let Some(promoted) = self.promote_prestage_if_matches(&req.cache_key) {
            return Ok(promoted);
        }

        // 1. Reuse active session if same cache_key and healthy; otherwise detach and cancel it
        //    before eviction so its cached file is no longer pinned as active.
        let prev_to_cancel = {
            let mut slot = self
                .active_session
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            if let Some(ref existing) = *slot {
                if existing.cache_key() == req.cache_key
                    && !existing.is_cancelled()
                    && existing.error().is_none()
                {
                    return Ok(existing.clone());
                }
            }
            slot.take()
        };
        if let Some(existing) = prev_to_cancel {
            existing.cancel();
        }

        // Switching to a progressive track supersedes any prior active external stream.
        let old_oversized_ext = {
            let mut lru = self.lru_cache.lock().unwrap_or_else(|p| p.into_inner());
            lru.active_external_final = None;
            lru.oversized_external_path.take()
        };
        if let Some(stale_big) = old_oversized_ext {
            let _ = fs::remove_file(&stale_big);
        }

        let session = self
            .spawn_staging_session(req, PROGRESSIVE_WORKER_COUNT)
            .await?;
        *self
            .active_session
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = Some(session.clone());
        Ok(session)
    }

    async fn spawn_staging_session(
        &self,
        req: ProgressiveStageRequest,
        max_workers: usize,
    ) -> AppResult<ProgressiveCloudSession> {
        let http = req.http_client.clone().unwrap_or_else(|| self.http.clone());
        let hash_stem = cache_file_stem(&req.cache_key);
        let ext = sanitize_extension(req.filename_hint.as_deref());
        let final_path = self.cache_dir.join(format!("{hash_stem}.{ext}"));
        let part_path = self.cache_dir.join(format!("{hash_stem}.{ext}.part"));

        // Fast 0ms LRU cache hit on completed file.
        if let Some(cached_path) =
            self.resolve_cached_path(&req.cache_key, req.filename_hint.as_deref())
        {
            let size = fs::metadata(&cached_path).map(|m| m.len()).unwrap_or(0);
            if size > 0 {
                let state = Arc::new(StagingState {
                    cache_key: req.cache_key.clone(),
                    http,
                    url: RwLock::new(req.url),
                    user_agent: RwLock::new(
                        req.user_agent
                            .unwrap_or_else(|| BAIDU_SVIP_P2SP_UA.to_string()),
                    ),
                    url_refresher: req.url_refresher,
                    url_refresh_lock: tokio::sync::Mutex::new(()),
                    sync_mu: Mutex::new(SharedSyncState {
                        tracker: RangeTracker::mark_all_done(size, PROGRESSIVE_BLOCK_BYTES),
                        active_path: cached_path.clone(),
                        final_path: cached_path.clone(),
                        part_path: part_path.clone(),
                        error: None,
                        ready_notified: true,
                        finalizing: false,
                        completed: true,
                        cached_in_lru: true,
                        cancelled: false,
                    }),
                    sync_cv: Condvar::new(),
                    ready_notify: Notify::new(),
                    work_notify: Notify::new(),
                    cancel_notify: Notify::new(),
                    cancelled: AtomicBool::new(false),
                    completed: AtomicBool::new(true),
                    ready_flag: AtomicBool::new(true),
                    total_bytes: AtomicU64::new(size),
                    ready_bytes: AtomicU64::new(size),
                    downloaded_bytes: AtomicU64::new(size),
                    active_readers: AtomicUsize::new(0),
                    max_cache_bytes: self.max_cache_bytes,
                    lru_cache: Arc::clone(&self.lru_cache),
                    worker_handles: Mutex::new(Vec::new()),
                });
                register_active_progressive_state(&part_path, &cached_path, &state);
                return Ok(ProgressiveCloudSession { state });
            }
        }

        // Probe remote size & Range support (refreshing URL once on HTTP 403/410).
        let mut active_url = req.url.trim().to_string();
        let mut active_ua = req
            .user_agent
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| BAIDU_SVIP_P2SP_UA.to_string());

        let probe = match probe_remote_source(&http, &active_url, &active_ua).await {
            Ok(p) => p,
            Err(ProbeError::ExpiredUrl(msg)) => {
                if let Some(ref refresher) = req.url_refresher {
                    let (new_url, new_ua) = refresher().await?;
                    active_url = new_url.trim().to_string();
                    if let Some(u) = new_ua.filter(|s| !s.trim().is_empty()) {
                        active_ua = u;
                    }
                    probe_remote_source(&http, &active_url, &active_ua)
                        .await
                        .map_err(|e| AppError::Network(e.into_message()))?
                } else {
                    return Err(AppError::Network(msg));
                }
            }
            Err(other) => return Err(AppError::Network(other.into_message())),
        };

        let total_bytes = probe
            .total_bytes
            .or(req.expected_total_bytes)
            .unwrap_or(0);
        if total_bytes == 0 {
            return Err(AppError::Network(
                "无法获取云端音频文件大小 (Content-Range / Content-Length 缺失)".to_string(),
            ));
        }

        // Enforce 512 MiB LRU budget + `statvfs` free-space guard before creating `.part`.
        self.evict_lru_to_budget(total_bytes);
        self.ensure_free_space(total_bytes)?;

        // Ensure no stale `.part` remains before opening fresh.
        let _ = fs::remove_file(&part_path);
        let write_file = OpenOptions::new()
            .create(true)
            .truncate(true)
            .read(true)
            .write(true)
            .open(&part_path)
            .map_err(|e| AppError::Io(format!("创建云播临时文件失败: {e}")))?;
        let write_file = Arc::new(write_file);

        {
            let mut lru = self.lru_cache.lock().unwrap_or_else(|p| p.into_inner());
            lru.active_part_paths.insert(part_path.clone());
        }

        let tracker = RangeTracker::new(
            total_bytes,
            PROGRESSIVE_BLOCK_BYTES,
            req.head_prefetch_bytes,
            req.tail_prefetch_bytes,
        );
        let worker_count = if probe.supports_range {
            max_workers.max(1)
        } else {
            1
        };
        let state = Arc::new(StagingState {
            cache_key: req.cache_key,
            http,
            url: RwLock::new(active_url),
            user_agent: RwLock::new(active_ua),
            url_refresher: req.url_refresher,
            url_refresh_lock: tokio::sync::Mutex::new(()),
            sync_mu: Mutex::new(SharedSyncState {
                tracker,
                active_path: part_path.clone(),
                final_path: final_path.clone(),
                part_path: part_path.clone(),
                error: None,
                ready_notified: false,
                finalizing: false,
                completed: false,
                cached_in_lru: false,
                cancelled: false,
            }),
            sync_cv: Condvar::new(),
            ready_notify: Notify::new(),
            work_notify: Notify::new(),
            cancel_notify: Notify::new(),
            cancelled: AtomicBool::new(false),
            completed: AtomicBool::new(false),
            ready_flag: AtomicBool::new(false),
            total_bytes: AtomicU64::new(total_bytes),
            ready_bytes: AtomicU64::new(0),
            downloaded_bytes: AtomicU64::new(0),
            active_readers: AtomicUsize::new(0),
            max_cache_bytes: self.max_cache_bytes,
            lru_cache: Arc::clone(&self.lru_cache),
            worker_handles: Mutex::new(Vec::with_capacity(worker_count)),
        });
        register_active_progressive_state(&part_path, &final_path, &state);

        let mut handles = Vec::with_capacity(worker_count);
        for worker_id in 0..worker_count {
            let st = Arc::clone(&state);
            let wf = Arc::clone(&write_file);
            let handle = if probe.supports_range {
                tokio::spawn(async move {
                    run_range_worker(worker_id, st, wf).await;
                })
            } else {
                tokio::spawn(async move {
                    run_sequential_fallback_worker(st, wf).await;
                })
            };
            handles.push(handle);
        }
        *state
            .worker_handles
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = handles;

        Ok(ProgressiveCloudSession { state })
    }

    fn rebuild_lru_from_disk(cache_dir: &Path) -> LruCacheState {
        let mut items: Vec<(SystemTime, String, PathBuf, u64)> = Vec::new();
        if let Ok(read_dir) = fs::read_dir(cache_dir) {
            for entry in read_dir.flatten() {
                let path = entry.path();
                if !path.is_file() {
                    continue;
                }
                let is_part = path
                    .extension()
                    .and_then(|e| e.to_str())
                    .map(|e| e.eq_ignore_ascii_case("part"))
                    .unwrap_or(false);
                if is_part {
                    continue;
                }
                let Ok(meta) = entry.metadata() else {
                    continue;
                };
                let size = meta.len();
                if size == 0 {
                    let _ = fs::remove_file(&path);
                    continue;
                }
                let mtime = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
                let stem = path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or_default()
                    .to_string();
                if !stem.is_empty() {
                    items.push((mtime, stem, path, size));
                }
            }
        }
        // Oldest mtime gets lowest access_seq so LRU evicts oldest first.
        items.sort_by_key(|(mtime, _, _, _)| *mtime);
        let mut state = LruCacheState::new();
        for (_mtime, key, path, size) in items {
            state.record_complete(key, path, size);
        }
        state
    }
}

// =============================================================================
// Remote Probe & 4-Worker Concurrent SVIP HTTP Range Engine
// =============================================================================

struct ProbeResult {
    total_bytes: Option<u64>,
    supports_range: bool,
}

enum ProbeError {
    ExpiredUrl(String),
    Other(String),
}

impl ProbeError {
    fn into_message(self) -> String {
        match self {
            ProbeError::ExpiredUrl(m) | ProbeError::Other(m) => m,
        }
    }
}

async fn probe_remote_source(http: &Client, url: &str, user_agent: &str) -> Result<ProbeResult, ProbeError> {
    let resp = http
        .get(url)
        .header(USER_AGENT, user_agent)
        .header(RANGE, "bytes=0-0")
        .send()
        .await
        .map_err(|e| ProbeError::Other(format!("探测云端音频直链失败: {e}")))?;

    let status = resp.status();
    if status == StatusCode::FORBIDDEN || status == StatusCode::GONE {
        return Err(ProbeError::ExpiredUrl(format!(
            "云端音频直链已过期 (HTTP {status})"
        )));
    }
    if status == StatusCode::PARTIAL_CONTENT {
        let total = resp
            .headers()
            .get(CONTENT_RANGE)
            .and_then(|v| v.to_str().ok())
            .and_then(parse_content_range_total);
        drop(resp);
        return Ok(ProbeResult {
            total_bytes: total,
            supports_range: true,
        });
    }
    if status.is_success() {
        let total = resp
            .headers()
            .get(CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.trim().parse::<u64>().ok())
            .filter(|&n| n > 0);
        drop(resp);
        return Ok(ProbeResult {
            total_bytes: total,
            supports_range: false,
        });
    }
    Err(ProbeError::Other(format!(
        "云端音频直链响应异常 (HTTP {status})"
    )))
}

async fn run_range_worker(worker_id: usize, state: Arc<StagingState>, write_file: Arc<File>) {
    loop {
        if state.cancelled.load(Ordering::Acquire) || state.completed.load(Ordering::Acquire) {
            return;
        }
        if state
            .sync_mu
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .error
            .is_some()
        {
            return;
        }

        let claim = {
            let mut g = state.sync_mu.lock().unwrap_or_else(|p| p.into_inner());
            if g.completed || g.finalizing || g.cancelled || g.error.is_some() {
                return;
            }
            g.tracker
                .claim_next_range()
                .map(|(s, e, is_prio)| (s, e, is_prio, g.tracker.seek_epoch))
        };

        let Some((start_blk, end_blk, is_prio, my_epoch)) = claim else {
            // Either finished or all remaining blocks are currently in-flight on peer workers.
            if state.completed.load(Ordering::Acquire) || state.cancelled.load(Ordering::Acquire) {
                return;
            }
            tokio::select! {
                _ = state.work_notify.notified() => {}
                _ = state.cancel_notify.notified() => return,
                _ = tokio::time::sleep(Duration::from_millis(80)) => {}
            }
            continue;
        };

        let res = fetch_block_range(
            worker_id,
            &state,
            &write_file,
            start_blk,
            end_blk,
            is_prio,
            my_epoch,
        )
        .await;

        match res {
            Ok(()) => {
                // Release any blocks that remained un-finished (e.g. preempted by seek).
                let mut g = state.sync_mu.lock().unwrap_or_else(|p| p.into_inner());
                g.tracker.release_in_flight(start_blk, end_blk);
                let is_done = g.tracker.is_complete();
                drop(g);
                if is_done {
                    state.finalize_if_complete(&write_file);
                    return;
                }
            }
            Err(err_msg) => {
                {
                    let mut g = state.sync_mu.lock().unwrap_or_else(|p| p.into_inner());
                    g.tracker.release_in_flight(start_blk, end_blk);
                }
                if state.cancelled.load(Ordering::Acquire) {
                    return;
                }
                warn!("Progressive worker {worker_id} failed [{start_blk}..{end_blk}]: {err_msg}");
                drop(write_file);
                state.fail(err_msg);
                return;
            }
        }
    }
}

async fn fetch_block_range(
    worker_id: usize,
    state: &Arc<StagingState>,
    write_file: &Arc<File>,
    start_blk: usize,
    end_blk: usize,
    is_prio: bool,
    my_epoch: u64,
) -> Result<(), String> {
    let mut cur_blk = start_blk;
    let mut retries = 0u32;
    // Preserve partial bytes of `cur_blk` across mid-block TCP resets for byte-exact HTTP 206 resume!
    let mut blk_buf: Vec<u8> = Vec::with_capacity(PROGRESSIVE_BLOCK_BYTES as usize);

    while cur_blk < end_blk {
        if state.cancelled.load(Ordering::Acquire) {
            return Ok(());
        }

        let (blk_start, req_end_excl) = {
            let g = state.sync_mu.lock().unwrap_or_else(|p| p.into_inner());
            let (s, _) = g.tracker.block_bounds(cur_blk);
            let (_, e) = g.tracker.block_bounds(end_blk - 1);
            (s, e)
        };
        let req_start = blk_start.saturating_add(blk_buf.len() as u64);
        if req_end_excl <= req_start {
            return Ok(());
        }
        let req_end_incl = req_end_excl - 1;
        let expected_len = req_end_excl - req_start;

        let cur_url = state
            .url
            .read()
            .map(|u| u.clone())
            .unwrap_or_default();
        let cur_ua = state
            .user_agent
            .read()
            .map(|u| u.clone())
            .unwrap_or_else(|_| BAIDU_SVIP_P2SP_UA.to_string());
        let range_hdr = format!("bytes={req_start}-{req_end_incl}");

        let send_fut = state
            .http
            .get(&cur_url)
            .header(USER_AGENT, &cur_ua)
            .header(RANGE, &range_hdr)
            .send();

        let resp = tokio::select! {
            r = send_fut => match r {
                Ok(resp) => resp,
                Err(e) => {
                    if retries >= RESUME_BACKOFF_MS.len() as u32 {
                        return Err(format!("云端分片请求失败: {e}"));
                    }
                    let delay_ms = RESUME_BACKOFF_MS[retries as usize];
                    retries += 1;
                    tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                    continue;
                }
            },
            _ = state.cancel_notify.notified() => return Ok(()),
        };

        let status = resp.status();
        if status == StatusCode::FORBIDDEN || status == StatusCode::GONE {
            if state.try_refresh_url(&cur_url).await.is_some() {
                retries += 1;
                if retries <= MAX_CHUNK_RETRIES + 1 {
                    continue;
                }
            }
            return Err(format!("云端直链已过期且刷新失败 (HTTP {status})"));
        }

        if status != StatusCode::PARTIAL_CONTENT {
            if retries >= RESUME_BACKOFF_MS.len() as u32 {
                return Err(format!(
                    "服务端未返回 HTTP 206 Partial Content (HTTP {status}, range={range_hdr})"
                ));
            }
            let delay_ms = RESUME_BACKOFF_MS[retries as usize];
            retries += 1;
            tokio::time::sleep(Duration::from_millis(delay_ms)).await;
            continue;
        }

        // Strict Content-Range validation to prevent silent offset corruption.
        let cr_ok = resp
            .headers()
            .get(CONTENT_RANGE)
            .and_then(|v| v.to_str().ok())
            .and_then(parse_content_range)
            .map(|(cs, ce, _)| cs == req_start && ce == req_end_incl)
            .unwrap_or(false);
        if !cr_ok {
            if retries >= RESUME_BACKOFF_MS.len() as u32 {
                return Err(format!(
                    "Content-Range 边界校验失败 (expected {req_start}-{req_end_incl})"
                ));
            }
            let delay_ms = RESUME_BACKOFF_MS[retries as usize];
            retries += 1;
            tokio::time::sleep(Duration::from_millis(delay_ms)).await;
            continue;
        }

        let mut resp = resp;
        let mut write_pos = blk_start;
        let mut received_total = 0u64;
        let mut stream_err: Option<String> = None;
        let mut preempted = false;

        loop {
            let chunk_res = tokio::select! {
                c = resp.chunk() => c,
                _ = state.cancel_notify.notified() => return Ok(()),
            };

            let chunk = match chunk_res {
                Ok(Some(bytes)) => bytes,
                Ok(None) => break,
                Err(e) => {
                    stream_err = Some(e.to_string());
                    break;
                }
            };

            let mut slice = &chunk[..];
            while !slice.is_empty() {
                if cur_blk >= end_blk {
                    break;
                }
                let blk_len = {
                    let g = state.sync_mu.lock().unwrap_or_else(|p| p.into_inner());
                    g.tracker.block_len(cur_blk) as usize
                };
                let need = blk_len.saturating_sub(blk_buf.len());
                let take = slice.len().min(need);
                blk_buf.extend_from_slice(&slice[..take]);
                slice = &slice[take..];
                received_total = received_total.saturating_add(take as u64);

                if blk_buf.len() == blk_len {
                    let offset = write_pos;
                    if let Err(e) = write_all_at(write_file, &blk_buf, offset) {
                        return Err(format!("写入云播缓存失败: {e}"));
                    }
                    blk_buf.clear();
                    write_pos = write_pos.saturating_add(blk_len as u64);

                    let should_preempt = {
                        let mut g = state.sync_mu.lock().unwrap_or_else(|p| p.into_inner());
                        g.tracker.mark_block_done(cur_blk);
                        state.publish_progress(&mut g);
                        !is_prio && g.tracker.should_preempt_for_seek(my_epoch, cur_blk + 1, end_blk)
                    };
                    cur_blk += 1;
                    retries = 0;

                    if should_preempt {
                        debug!("Progressive worker {worker_id} preempting bulk range for seek hint");
                        preempted = true;
                        break;
                    }
                }
            }

            if preempted {
                return Ok(());
            }
        }

        if let Some(err) = stream_err {
            if retries >= RESUME_BACKOFF_MS.len() as u32 {
                return Err(format!("读取云端分片流中断: {err}"));
            }
            let delay_ms = RESUME_BACKOFF_MS[retries as usize];
            retries += 1;
            debug!(
                "Progressive worker {worker_id} resuming HTTP 206 after mid-stream drop at blk={cur_blk} (+{}B), retry={retries}, backoff={delay_ms}ms",
                blk_buf.len()
            );
            tokio::time::sleep(Duration::from_millis(delay_ms)).await;
            continue;
        }

        if cur_blk < end_blk && received_total < expected_len {
            if retries >= RESUME_BACKOFF_MS.len() as u32 {
                return Err(format!(
                    "云端分片提前结束 (received={received_total}, expected={expected_len})"
                ));
            }
            let delay_ms = RESUME_BACKOFF_MS[retries as usize];
            retries += 1;
            debug!(
                "Progressive worker {worker_id} resuming HTTP 206 after truncated stream at blk={cur_blk} (+{}B), retry={retries}, backoff={delay_ms}ms",
                blk_buf.len()
            );
            tokio::time::sleep(Duration::from_millis(delay_ms)).await;
            continue;
        }
    }

    Ok(())
}

async fn run_sequential_fallback_worker(state: Arc<StagingState>, write_file: Arc<File>) {
    let started = Instant::now();
    let mut retries = 0u32;
    let mut cur_blk = 0usize;
    let mut write_pos = 0u64;
    let mut blk_buf: Vec<u8> = Vec::with_capacity(PROGRESSIVE_BLOCK_BYTES as usize);
    let total_blks = state
        .sync_mu
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .tracker
        .blocks
        .len();

    while retries <= RESUME_BACKOFF_MS.len() as u32 {
        if state.cancelled.load(Ordering::Acquire) {
            return;
        }
        let cur_url = state.url.read().map(|u| u.clone()).unwrap_or_default();
        let cur_ua = state
            .user_agent
            .read()
            .map(|u| u.clone())
            .unwrap_or_else(|_| BAIDU_SVIP_P2SP_UA.to_string());
        let already_written = write_pos.saturating_add(blk_buf.len() as u64);

        let mut req_builder = state.http.get(&cur_url).header(USER_AGENT, &cur_ua);
        if already_written > 0 {
            req_builder = req_builder.header(RANGE, format!("bytes={already_written}-"));
        }

        let resp = tokio::select! {
            r = req_builder.send() => match r {
                Ok(resp) => resp,
                Err(e) => {
                    if retries >= RESUME_BACKOFF_MS.len() as u32 {
                        drop(write_file);
                        state.fail(format!("云端顺序流请求失败: {e}"));
                        return;
                    }
                    let delay_ms = RESUME_BACKOFF_MS[retries as usize];
                    retries += 1;
                    tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                    continue;
                }
            },
            _ = state.cancel_notify.notified() => return,
        };

        let status = resp.status();
        if status == StatusCode::FORBIDDEN || status == StatusCode::GONE {
            if state.try_refresh_url(&cur_url).await.is_some() {
                retries += 1;
                continue;
            }
            drop(write_file);
            state.fail(format!("云端直链已过期 (HTTP {status})"));
            return;
        }
        if !status.is_success() {
            drop(write_file);
            state.fail(format!("云端顺序流响应异常 (HTTP {status})"));
            return;
        }

        // If we asked for `Range: bytes=already_written-`, honor 206 resume ONLY if Content-Range matches!
        let resumed_from_offset = status == StatusCode::PARTIAL_CONTENT
            && already_written > 0
            && resp
                .headers()
                .get(CONTENT_RANGE)
                .and_then(|v| v.to_str().ok())
                .and_then(parse_content_range)
                .is_some_and(|(cs, _, _)| cs == already_written);
        if !resumed_from_offset && already_written > 0 {
            // Server returned full 200 OK from byte 0; reset cursor cleanly to avoid offset skew.
            blk_buf.clear();
            write_pos = 0;
            cur_blk = 0;
        }

        let mut resp = resp;
        let mut failed_stream = false;
        loop {
            let chunk_res = tokio::select! {
                c = resp.chunk() => c,
                _ = state.cancel_notify.notified() => return,
            };
            match chunk_res {
                Ok(Some(bytes)) => {
                    let mut slice = &bytes[..];
                    while !slice.is_empty() && cur_blk < total_blks {
                        let blk_len = {
                            let g = state.sync_mu.lock().unwrap_or_else(|p| p.into_inner());
                            g.tracker.block_len(cur_blk) as usize
                        };
                        let take = slice.len().min(blk_len.saturating_sub(blk_buf.len()));
                        blk_buf.extend_from_slice(&slice[..take]);
                        slice = &slice[take..];

                        if blk_buf.len() == blk_len {
                            if let Err(e) = write_all_at(&write_file, &blk_buf, write_pos) {
                                drop(write_file);
                                state.fail(format!("写入云播缓存失败: {e}"));
                                return;
                            }
                            blk_buf.clear();
                            write_pos = write_pos.saturating_add(blk_len as u64);
                            let mut g = state.sync_mu.lock().unwrap_or_else(|p| p.into_inner());
                            g.tracker.mark_block_done(cur_blk);
                            state.publish_progress(&mut g);
                            cur_blk += 1;
                            retries = 0;
                        }
                    }
                }
                Ok(None) => break,
                Err(e) => {
                    warn!("Sequential fallback stream interrupted after {:?}: {e}", started.elapsed());
                    failed_stream = true;
                    break;
                }
            }
        }

        if !failed_stream && cur_blk == total_blks {
            state.finalize_if_complete(&write_file);
            return;
        }
        if retries >= RESUME_BACKOFF_MS.len() as u32 {
            break;
        }
        let delay_ms = RESUME_BACKOFF_MS[retries as usize];
        retries += 1;
        tokio::time::sleep(Duration::from_millis(delay_ms)).await;
    }

    drop(write_file);
    state.fail(format!(
        "云端顺序流未完整下载 (completed_blocks={cur_blk}/{total_blks})"
    ));
}

// =============================================================================
// Platform Helpers (`statvfs`, Positional Read/Write, Content-Range Parsing)
// =============================================================================

/// Parse HTTP `Content-Range: bytes START-END/TOTAL` (or `bytes START-END/*`).
pub fn parse_content_range(header_val: &str) -> Option<(u64, u64, Option<u64>)> {
    let rest = header_val.trim().strip_prefix("bytes ")?;
    let (range_part, total_part) = rest.split_once('/')?;
    let (start_s, end_s) = range_part.split_once('-')?;
    let start = start_s.trim().parse::<u64>().ok()?;
    let end = end_s.trim().parse::<u64>().ok()?;
    if end < start {
        return None;
    }
    let total = {
        let t = total_part.trim();
        if t == "*" {
            None
        } else {
            Some(t.parse::<u64>().ok()?)
        }
    };
    Some((start, end, total))
}

fn parse_content_range_total(header_val: &str) -> Option<u64> {
    parse_content_range(header_val).and_then(|(_, _, total)| total)
}

#[cfg(unix)]
fn write_all_at(file: &File, buf: &[u8], offset: u64) -> io::Result<()> {
    use std::os::unix::fs::FileExt;
    file.write_all_at(buf, offset)
}

#[cfg(windows)]
fn write_all_at(file: &File, mut buf: &[u8], mut offset: u64) -> io::Result<()> {
    use std::os::windows::fs::FileExt;
    while !buf.is_empty() {
        let written = file.seek_write(buf, offset)?;
        if written == 0 {
            return Err(io::Error::new(
                io::ErrorKind::WriteZero,
                "failed to write progressive chunk",
            ));
        }
        buf = &buf[written..];
        offset = offset.saturating_add(written as u64);
    }
    Ok(())
}

#[cfg(unix)]
fn read_at_exact_or_short(file: &File, buf: &mut [u8], offset: u64) -> io::Result<usize> {
    use std::os::unix::fs::FileExt;
    file.read_at(buf, offset)
}

#[cfg(windows)]
fn read_at_exact_or_short(file: &File, buf: &mut [u8], offset: u64) -> io::Result<usize> {
    use std::os::windows::fs::FileExt;
    file.seek_read(buf, offset)
}

/// Query free disk space available to the current user at `target_dir` using POSIX `statvfs`.
#[cfg(unix)]
pub fn query_free_disk_space(target_dir: &Path) -> AppResult<u64> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let mut probe = target_dir.to_path_buf();
    while !probe.exists() {
        match probe.parent() {
            Some(parent) if parent != probe => probe = parent.to_path_buf(),
            _ => break,
        }
    }
    if !probe.exists() {
        probe = PathBuf::from("/");
    }
    let c_path = CString::new(probe.as_os_str().as_bytes())
        .map_err(|e| AppError::InvalidInput(format!("缓存路径包含非法空字节: {e}")))?;

    let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
    let rc = unsafe { libc::statvfs(c_path.as_ptr(), &mut stat) };
    if rc != 0 {
        return Err(AppError::Io(io::Error::last_os_error().to_string()));
    }
    let block_size = if stat.f_frsize > 0 {
        stat.f_frsize as u64
    } else {
        stat.f_bsize as u64
    };
    Ok((stat.f_bavail as u64).saturating_mul(block_size))
}

#[cfg(not(unix))]
pub fn query_free_disk_space(_target_dir: &Path) -> AppResult<u64> {
    Ok(u64::MAX)
}

fn is_part_file_path(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| e.eq_ignore_ascii_case("part"))
        .unwrap_or(false)
}

fn sanitize_external_file_name(file_name: &str) -> String {
    let base = Path::new(file_name)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("stream.bin");
    let cleaned: String = base
        .chars()
        .filter(|c| !c.is_control() && *c != '/' && *c != '\\' && *c != ':')
        .collect();
    let trimmed = cleaned.trim_matches(['.', ' ']);
    if trimmed.is_empty() {
        "stream.bin".to_string()
    } else {
        trimmed.to_string()
    }
}

fn cache_file_stem(cache_key: &str) -> String {
    let mut hasher = Md5::new();
    hasher.update(cache_key.as_bytes());
    hex::encode(hasher.finalize())
}

fn sanitize_extension(filename_hint: Option<&str>) -> String {
    let raw = filename_hint
        .and_then(|s| s.rsplit_once('.').map(|(_, ext)| ext))
        .unwrap_or("bin");
    let clean: String = raw
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .take(8)
        .collect::<String>()
        .to_ascii_lowercase();
    if clean.is_empty() {
        "bin".to_string()
    } else {
        clean
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[test]
    fn content_range_and_tracker_priority_logic() {
        assert_eq!(
            parse_content_range("bytes 0-1023/4096"),
            Some((0, 1023, Some(4096)))
        );
        assert_eq!(
            parse_content_range("bytes 512-1023/*"),
            Some((512, 1023, None))
        );
        assert_eq!(parse_content_range("bytes 100-50/1000"), None);

        let total = 20 * 1024 * 1024;
        let mut tracker = RangeTracker::new(
            total,
            PROGRESSIVE_BLOCK_BYTES,
            PROGRESSIVE_HEAD_BYTES,
            PROGRESSIVE_TAIL_BYTES,
        );
        assert!(!tracker.is_head_ready());
        assert_eq!(tracker.tail_start_block, Some((total / PROGRESSIVE_BLOCK_BYTES) as usize - 1));

        // First claims prioritize the 4 MiB head (blocks 0..16).
        let (s0, e0, p0) = tracker.claim_next_range().unwrap();
        assert_eq!((s0, e0, p0), (0, 2, true));

        // Explicit seek hint preempts head/tail for immediate seek responsiveness.
        assert!(tracker.set_priority_offset(12 * 1024 * 1024));
        let (s1, _e1, p1) = tracker.claim_next_range().unwrap();
        assert_eq!(s1, 48);
        assert!(p1);

        // Contiguous ready bytes remain 0 until block 0 arrives.
        tracker.mark_block_done(48);
        assert_eq!(tracker.contiguous_ready_bytes, 0);
        assert_eq!(tracker.contiguous_ready_from(12 * 1024 * 1024), PROGRESSIVE_BLOCK_BYTES);

        for b in 0..16 {
            tracker.mark_block_done(b);
        }
        assert!(tracker.is_head_ready());
        assert_eq!(tracker.contiguous_ready_bytes, PROGRESSIVE_HEAD_BYTES);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn four_worker_progressive_staging_seek_and_lru_eviction() {
        let tmp = tempfile::tempdir().unwrap();
        // Plant an orphan `.part` file to verify cold-boot sweep removes it.
        let orphan = tmp.path().join("orphan_dead.dsf.part");
        fs::write(&orphan, b"stale partial data").unwrap();
        assert!(orphan.exists());

        // Build deterministic 6 MiB payload (24 blocks * 256 KiB).
        let payload_len = 6 * 1024 * 1024usize;
        let payload: Arc<Vec<u8>> = Arc::new(
            (0..payload_len)
                .map(|i| ((i.wrapping_mul(31) ^ (i >> 8)) & 0xFF) as u8)
                .collect(),
        );

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server_payload = Arc::clone(&payload);
        let server_task = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let data = Arc::clone(&server_payload);
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 4096];
                    let Ok(n) = sock.read(&mut buf).await else {
                        return;
                    };
                    if n == 0 {
                        return;
                    }
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let mut start = 0usize;
                    let mut end = data.len() - 1;
                    let mut has_range = false;
                    for line in req.lines() {
                        if let Some(rest) = line.strip_prefix("range:").or_else(|| line.strip_prefix("Range:")) {
                            if let Some(bytes_spec) = rest.trim().strip_prefix("bytes=") {
                                if let Some((s, e)) = bytes_spec.split_once('-') {
                                    start = s.trim().parse().unwrap_or(0);
                                    end = e.trim().parse().unwrap_or(data.len() - 1).min(data.len() - 1);
                                    has_range = true;
                                }
                            }
                        }
                    }
                    if has_range {
                        let body = &data[start..=end];
                        let hdr = format!(
                            "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {start}-{end}/{}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            data.len(),
                            body.len()
                        );
                        let _ = sock.write_all(hdr.as_bytes()).await;
                        let _ = sock.write_all(body).await;
                    } else {
                        let hdr = format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            data.len()
                        );
                        let _ = sock.write_all(hdr.as_bytes()).await;
                        let _ = sock.write_all(&data).await;
                    }
                });
            }
        });

        let stager = ProgressiveCloudStager::with_limits(tmp.path(), 8 * 1024 * 1024, 0).unwrap();
        assert!(!orphan.exists(), "cold-boot sweep must remove orphan .part");

        let url = format!("http://127.0.0.1:{port}/master.dsf");
        let session = stager
            .start_or_attach(
                ProgressiveStageRequest::new("track:dsf:1", url)
                    .with_filename("master.dsf"),
            )
            .await
            .unwrap();

        session.wait_ready_timeout(Duration::from_secs(5)).await.unwrap();
        assert!(session.ready_bytes() >= PROGRESSIVE_HEAD_BYTES);
        assert_eq!(session.total_bytes(), payload_len as u64);

        // Read sequentially & seek across tail via ProgressiveFileReader.
        let mut reader = session.open_reader().unwrap();
        let mut head_sample = vec![0u8; 4096];
        reader.read_exact(&mut head_sample).unwrap();
        assert_eq!(&head_sample[..], &payload[..4096]);

        let tail_off = payload_len - 1024;
        reader.seek(SeekFrom::Start(tail_off as u64)).unwrap();
        let mut tail_sample = vec![0u8; 1024];
        reader.read_exact(&mut tail_sample).unwrap();
        assert_eq!(&tail_sample[..], &payload[tail_off..]);

        // Wait for full background completion and verify byte-exact file contents.
        let deadline = Instant::now() + Duration::from_secs(5);
        while !session.is_complete() && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(session.is_complete());
        let on_disk = fs::read(session.staged_path()).unwrap();
        assert_eq!(on_disk, *payload);

        // Verify LRU eviction trims old entries under budget (insert oldest access_seq).
        let fake_old = tmp.path().join("old_track.flac");
        fs::write(&fake_old, vec![0u8; 4 * 1024 * 1024]).unwrap();
        {
            let mut lru = stager.lru_cache.lock().unwrap();
            let old_key = cache_file_stem("old:1");
            lru.total_bytes = lru.total_bytes.saturating_add(4 * 1024 * 1024);
            lru.entries.insert(
                old_key,
                LruEntry {
                    path: fake_old.clone(),
                    size_bytes: 4 * 1024 * 1024,
                    access_seq: 0,
                },
            );
        }
        assert!(stager.current_cache_bytes() > stager.max_cache_bytes());
        stager.evict_lru_to_budget(0);
        assert!(stager.current_cache_bytes() <= stager.max_cache_bytes());
        assert!(!fake_old.exists(), "LRU eviction must delete oldest entry first");

        server_task.abort();
    }

    #[test]
    fn external_stream_staging_protection_unified_cap_and_oversized_guard() {
        let tmp = tempfile::tempdir().unwrap();
        let cap = 8 * 1024 * 1024u64;
        let stager = ProgressiveCloudStager::with_limits(tmp.path(), cap, 0).unwrap();

        // 1. Staged external file and its .part are protected while active.
        let p1_part = stager.stage_external_stream_path("stream_1.flac.part");
        fs::write(&p1_part, vec![1u8; 1024]).unwrap();
        assert_eq!(stager.sweep_orphan_parts(), 0);
        assert!(p1_part.exists());

        let p1 = stager.stage_external_stream_path("stream_1.flac");
        fs::rename(&p1_part, &p1).unwrap();
        fs::write(&p1, vec![1u8; 6 * 1024 * 1024]).unwrap();
        stager.register_completed_external_file(p1.clone());
        assert_eq!(stager.current_cache_bytes(), 6 * 1024 * 1024);

        // Even forcing full-budget eviction while p1 is active must NOT delete p1.
        stager.evict_lru_to_budget(cap);
        assert!(p1.exists());

        // 2. Staging and registering p2 supersedes p1 and enforces unified 8 MiB cap.
        let p2 = stager.stage_external_stream_path("stream_2.flac");
        fs::write(&p2, vec![2u8; 6 * 1024 * 1024]).unwrap();
        stager.register_completed_external_file(p2.clone());
        assert!(stager.current_cache_bytes() <= cap);
        assert!(!p1.exists(), "superseded stream_1 should be evicted under unified cap");
        assert!(p2.exists());

        // 3. Single oversized file (> cap) must not overflow lru_cache and cleans up when superseded.
        let big = stager.stage_external_stream_path("oversized.dsf");
        fs::write(&big, vec![3u8; 9 * 1024 * 1024]).unwrap();
        stager.register_completed_external_file(big.clone());
        assert!(stager.current_cache_bytes() <= cap);
        assert_eq!(stager.current_cache_bytes(), 0);
        assert!(!p2.exists());
        assert!(big.exists());

        let _p3 = stager.stage_external_stream_path("stream_3.flac");
        assert!(!big.exists(), "superseded oversized external file must be removed");
    }

    #[test]
    fn fail_and_reader_drop_delete_partial_file() {
        let tmp = tempfile::tempdir().unwrap();
        let stager = ProgressiveCloudStager::with_limits(tmp.path(), 8 * 1024 * 1024, 0).unwrap();
        let part_path = tmp.path().join("failed_track.dsf.part");
        let final_path = tmp.path().join("failed_track.dsf");
        fs::write(&part_path, b"partial-data").unwrap();

        let state = Arc::new(StagingState {
            cache_key: "fail:1".to_string(),
            http: stager.http.clone(),
            url: RwLock::new("http://127.0.0.1/x".to_string()),
            user_agent: RwLock::new("test".to_string()),
            url_refresher: None,
            url_refresh_lock: tokio::sync::Mutex::new(()),
            sync_mu: Mutex::new(SharedSyncState {
                tracker: RangeTracker::new(4096, PROGRESSIVE_BLOCK_BYTES, 4096, 0),
                active_path: part_path.clone(),
                final_path,
                part_path: part_path.clone(),
                error: None,
                ready_notified: false,
                finalizing: false,
                completed: false,
                cached_in_lru: false,
                cancelled: false,
            }),
            sync_cv: Condvar::new(),
            ready_notify: Notify::new(),
            work_notify: Notify::new(),
            cancel_notify: Notify::new(),
            cancelled: AtomicBool::new(false),
            completed: AtomicBool::new(false),
            ready_flag: AtomicBool::new(false),
            total_bytes: AtomicU64::new(4096),
            ready_bytes: AtomicU64::new(0),
            downloaded_bytes: AtomicU64::new(0),
            active_readers: AtomicUsize::new(0),
            max_cache_bytes: stager.max_cache_bytes,
            lru_cache: Arc::clone(&stager.lru_cache),
            worker_handles: Mutex::new(Vec::new()),
        });
        stager
            .lru_cache
            .lock()
            .unwrap()
            .active_part_paths
            .insert(part_path.clone());

        let session = ProgressiveCloudSession {
            state: Arc::clone(&state),
        };
        // Hold reader open while failing -> deferred deletion until reader drops.
        let reader = session.open_reader().unwrap();
        state.fail("simulated network error".to_string());
        assert!(part_path.exists());
        drop(reader);
        assert!(
            !part_path.exists(),
            "ProgressiveFileReader::drop must remove part_path on failure"
        );

        // Fail with zero readers -> StagingState::fail deletes part_path immediately.
        let part_path2 = tmp.path().join("failed_track2.dsf.part");
        let final_path2 = tmp.path().join("failed_track2.dsf");
        fs::write(&part_path2, b"partial-data-2").unwrap();
        let state2 = Arc::new(StagingState {
            cache_key: "fail:2".to_string(),
            http: stager.http.clone(),
            url: RwLock::new("http://127.0.0.1/y".to_string()),
            user_agent: RwLock::new("test".to_string()),
            url_refresher: None,
            url_refresh_lock: tokio::sync::Mutex::new(()),
            sync_mu: Mutex::new(SharedSyncState {
                tracker: RangeTracker::new(4096, PROGRESSIVE_BLOCK_BYTES, 4096, 0),
                active_path: part_path2.clone(),
                final_path: final_path2,
                part_path: part_path2.clone(),
                error: None,
                ready_notified: false,
                finalizing: false,
                completed: false,
                cached_in_lru: false,
                cancelled: false,
            }),
            sync_cv: Condvar::new(),
            ready_notify: Notify::new(),
            work_notify: Notify::new(),
            cancel_notify: Notify::new(),
            cancelled: AtomicBool::new(false),
            completed: AtomicBool::new(false),
            ready_flag: AtomicBool::new(false),
            total_bytes: AtomicU64::new(4096),
            ready_bytes: AtomicU64::new(0),
            downloaded_bytes: AtomicU64::new(0),
            active_readers: AtomicUsize::new(0),
            max_cache_bytes: stager.max_cache_bytes,
            lru_cache: Arc::clone(&stager.lru_cache),
            worker_handles: Mutex::new(Vec::new()),
        });
        state2.fail("simulated immediate error".to_string());
        assert!(
            !part_path2.exists(),
            "StagingState::fail must delete part_path immediately when no readers exist"
        );
    }
}
