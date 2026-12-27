//! Bit-exact Red Book CD-DA HTTP/1.1 Range WAV loopback server with Single-Head
//! Progressive Memory-Play RAM engine (`<= 128 MiB`, 2 full tracks).
//!
//! Redline #0 & Anti-Jitter Architecture:
//! - 100% bit-exact 16-bit / 44.1 kHz Little-Endian PCM RIFF `.wav` output (zero DSP, zero EQ,
//!   zero resampling, zero gain scaling, zero sample modification).
//! - Strictly ONE sequential physical drive reader sweeps the active track linearly from
//!   `start_lba` to `end_lba` through a single persistent Win32 `HANDLE` (`OpticalDriveReadSession`)
//!   directly into a shared `ProgressiveTrackBuffer`. Live HTTP playback streams read straight out
//!   of that progressive RAM buffer as it fills at 16x-24x CD speed (~5-8s for a full track) —
//!   eliminating 100% of dual-thread laser seek thrashing and per-burst `CreateFileW`/`CloseHandle` churn.
//! - Track `N+1` lookahead prefetch begins ONLY after Track `N` is 100% resident in RAM.
//! - Exposes `is_drive_io_active()` so `OpticalService`'s 2s hotplug watcher stays completely
//!   hands-off `\\.\X:` during physical sector sweeps.

use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::io::{self, ErrorKind, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use tracing::{debug, warn};

use crate::error::{AppError, AppResult};
use crate::optical::win_ioctl::{
    read_cdda_sectors_raw, OpticalDriveReadSession, RawTocTrack, CDDA_SECTOR_BYTES,
};

/// Standard 44-byte RIFF `WAVE` PCM header size.
const CDDA_WAV_HEADER_BYTES: usize = 44;

/// Red Book Audio CD sample rate (44,100 Hz).
const CDDA_SAMPLE_RATE: u32 = 44_100;

/// Red Book Audio CD bit depth (16-bit signed little-endian PCM).
const CDDA_BITS_PER_SAMPLE: u16 = 16;

/// Number of 2352-byte CD-DA sectors per raw IOCTL transfer burst (`61,152` bytes, safely `< 64 KiB` USB-ATAPI CDB limit).
const CDDA_BURST_SECTORS: u32 = 26;

/// Maximum number of full Red Book tracks retained simultaneously in RAM (Active Track + Next Track).
const MAX_RAM_CACHED_TRACKS: usize = 2;

/// Hard memory ceiling (`128 MiB`) for the full-track CD-DA RAM cache.
const MAX_RAM_CACHE_BYTES: usize = 128 * 1024 * 1024;

/// Maximum distance ahead of progressive sequential write cursor (`768 KiB` ~ 4.4s of CD audio)
/// where an incoming HTTP Range request still attaches to the in-flight linear RAM sweep instead
/// of issuing a discrete seek read.
const PROGRESSIVE_ATTACH_AHEAD_BYTES: usize = 768 * 1024;

/// Quiet window (`2,500ms`) after any physical sector read during which background `CHECK_VERIFY2` polling yields.
const DRIVE_IO_QUIET_WINDOW_MS: u64 = 2_500;

/// Maximum accepted HTTP request header block size (`16 KiB`).
const MAX_HTTP_HEADER_BYTES: usize = 16 * 1024;

/// Socket write chunk size when serving PCM from RAM (`64 KiB`).
const HTTP_WRITE_CHUNK_BYTES: usize = 64 * 1024;

/// Custom or hardware sector reader function: `(drive_letter, start_lba, sector_count) -> PCM bytes`.
pub type SectorReaderFn =
    std::sync::Arc<dyn Fn(&str, u32, u32) -> AppResult<Vec<u8>> + Send + Sync>;

/// Registered Red Book Audio CD track metadata for virtual WAV byte-range serving.
#[derive(Debug, Clone)]
pub struct RegisteredCdTrack {
    pub disc_id: String,
    pub drive_letter: String,
    pub track_no: u8,
    pub start_lba: u32,
    pub sector_count: u32,
    pub channels: u16,
}

impl RegisteredCdTrack {
    #[inline]
    fn pcm_byte_len(&self) -> u64 {
        (self.sector_count as u64).saturating_mul(CDDA_SECTOR_BYTES as u64)
    }

    #[inline]
    fn total_wav_byte_len(&self) -> u64 {
        (CDDA_WAV_HEADER_BYTES as u64).saturating_add(self.pcm_byte_len())
    }
}

/// Construct a standard 44-byte Little-Endian RIFF `WAVE` PCM header for Red Book CD-DA audio.
pub fn build_cdda_wav_header(pcm_byte_len: u64, channels: u16) -> [u8; 44] {
    let ch: u16 = if channels == 0 { 2 } else { channels };
    let block_align: u16 = ch.saturating_mul(2);
    let byte_rate: u32 = CDDA_SAMPLE_RATE.saturating_mul(block_align as u32);
    let data_size: u32 = pcm_byte_len.min(u32::MAX as u64 - 36) as u32;
    let riff_size: u32 = data_size + 36;

    let mut hdr = [0u8; CDDA_WAV_HEADER_BYTES];
    hdr[0..4].copy_from_slice(b"RIFF");
    hdr[4..8].copy_from_slice(&riff_size.to_le_bytes());
    hdr[8..12].copy_from_slice(b"WAVE");
    hdr[12..16].copy_from_slice(b"fmt ");
    hdr[16..20].copy_from_slice(&16u32.to_le_bytes());
    hdr[20..22].copy_from_slice(&1u16.to_le_bytes());
    hdr[22..24].copy_from_slice(&ch.to_le_bytes());
    hdr[24..28].copy_from_slice(&CDDA_SAMPLE_RATE.to_le_bytes());
    hdr[28..32].copy_from_slice(&byte_rate.to_le_bytes());
    hdr[32..34].copy_from_slice(&block_align.to_le_bytes());
    hdr[34..36].copy_from_slice(&CDDA_BITS_PER_SAMPLE.to_le_bytes());
    hdr[36..40].copy_from_slice(b"data");
    hdr[40..44].copy_from_slice(&data_size.to_le_bytes());
    hdr
}

#[inline]
fn epoch_now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct TrackKey {
    disc_id: String,
    track_no: u8,
}

struct CachedPcmTrack {
    pcm_data: Arc<Vec<u8>>,
    last_used_tick: u64,
}

struct ProgressivePcmState {
    buf: Vec<u8>,
    valid_bytes: usize,
    complete: bool,
    aborted: bool,
    error: Option<String>,
}

/// Shared single-writer / multi-reader progressive PCM RAM buffer.
/// Allows `libmpv` to begin playback within `< 40ms` (first 26 sectors) while the single
/// physical drive reader sweeps the rest of the track linearly into RAM with zero seeks.
struct ProgressiveTrackBuffer {
    total_pcm_bytes: usize,
    state: Mutex<ProgressivePcmState>,
    cv: Condvar,
}

impl ProgressiveTrackBuffer {
    fn new(total_pcm_bytes: usize) -> Self {
        Self {
            total_pcm_bytes,
            state: Mutex::new(ProgressivePcmState {
                buf: vec![0u8; total_pcm_bytes],
                valid_bytes: 0,
                complete: total_pcm_bytes == 0,
                aborted: false,
                error: None,
            }),
            cv: Condvar::new(),
        }
    }

    fn current_valid_bytes(&self) -> usize {
        self.state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .valid_bytes
    }

    fn mark_aborted(&self, err_msg: Option<String>) {
        let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
        if !st.complete {
            st.aborted = true;
            if st.error.is_none() {
                st.error = err_msg;
            }
            self.cv.notify_all();
        }
    }

    /// Wait until at least `target_valid_bytes` have been swept into RAM (or sweep finishes/fails),
    /// then copy `[offset..end_excl)` into `dst` and return the number of bytes copied.
    fn read_available_chunk(
        &self,
        offset: usize,
        max_end_excl: usize,
        dst: &mut Vec<u8>,
        shutdown: &AtomicBool,
    ) -> Result<usize, String> {
        let capped_end = max_end_excl.min(self.total_pcm_bytes);
        if offset >= capped_end {
            return Ok(0);
        }
        let min_wanted = (offset + HTTP_WRITE_CHUNK_BYTES).min(capped_end);

        let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
        while st.valid_bytes < min_wanted && !st.complete && !st.aborted {
            if shutdown.load(Ordering::SeqCst) {
                return Err("Server shutting down".to_string());
            }
            let (guard, _) = self
                .cv
                .wait_timeout(st, Duration::from_millis(100))
                .unwrap_or_else(|p| p.into_inner());
            st = guard;
        }

        if st.valid_bytes <= offset {
            let msg = st
                .error
                .clone()
                .unwrap_or_else(|| "CD-DA progressive sweep aborted".to_string());
            return Err(msg);
        }

        let copy_end = st.valid_bytes.min(capped_end);
        dst.clear();
        dst.extend_from_slice(&st.buf[offset..copy_end]);
        Ok(copy_end - offset)
    }

    fn take_completed_arc(&self) -> Option<Arc<Vec<u8>>> {
        let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
        if st.complete && !st.aborted && st.valid_bytes == self.total_pcm_bytes {
            let finished_vec = std::mem::take(&mut st.buf);
            // Keep `complete = true` but Note: callers reading concurrently via `read_available_chunk`
            // need `st.buf` intact while connected! Clone into `Arc<Vec<u8>>` or wrap cleanly:
            // Actually, restoring or sharing via `Arc` avoids emptying `st.buf` under active readers!
            st.buf = finished_vec;
            Some(Arc::new(st.buf.clone()))
        } else {
            None
        }
    }
}

#[derive(Debug, Clone)]
struct PrefetchJob {
    generation: u64,
    disc_id: String,
    track_no: u8,
}

struct ServerState {
    active_disc_id: Option<String>,
    tracks: HashMap<TrackKey, RegisteredCdTrack>,
    ram_cache: HashMap<TrackKey, CachedPcmTrack>,
    total_cached_bytes: usize,
    pending_prefetches: VecDeque<PrefetchJob>,
    active_progressive: Option<(TrackKey, Arc<ProgressiveTrackBuffer>)>,
    priority_track: Option<TrackKey>,
    prefetch_worker_running: bool,
}

impl ServerState {
    fn new() -> Self {
        Self {
            active_disc_id: None,
            tracks: HashMap::new(),
            ram_cache: HashMap::new(),
            total_cached_bytes: 0,
            pending_prefetches: VecDeque::new(),
            active_progressive: None,
            priority_track: None,
            prefetch_worker_running: false,
        }
    }

    fn clear_all(&mut self) {
        self.active_disc_id = None;
        self.tracks.clear();
        self.ram_cache.clear();
        self.total_cached_bytes = 0;
        self.pending_prefetches.clear();
        if let Some((_, ref prog)) = self.active_progressive.take() {
            prog.mark_aborted(Some("Disc cleared".to_string()));
        }
        self.priority_track = None;
    }

    fn next_audio_track(&self, disc_id: &str, current_track_no: u8) -> Option<&RegisteredCdTrack> {
        self.tracks
            .values()
            .filter(|t| t.disc_id == disc_id && t.track_no > current_track_no)
            .min_by_key(|t| t.track_no)
    }

    fn insert_cached_pcm(&mut self, key: TrackKey, pcm_data: Arc<Vec<u8>>, tick: u64) {
        let incoming_bytes = pcm_data.len();
        if incoming_bytes > MAX_RAM_CACHE_BYTES {
            return;
        }

        if let Some(old) = self.ram_cache.remove(&key) {
            self.total_cached_bytes = self.total_cached_bytes.saturating_sub(old.pcm_data.len());
        }

        while self.ram_cache.len() >= MAX_RAM_CACHED_TRACKS
            || self.total_cached_bytes.saturating_add(incoming_bytes) > MAX_RAM_CACHE_BYTES
        {
            let Some(victim_key) = self
                .ram_cache
                .iter()
                .min_by_key(|(_, entry)| entry.last_used_tick)
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            if let Some(removed) = self.ram_cache.remove(&victim_key) {
                self.total_cached_bytes = self
                    .total_cached_bytes
                    .saturating_sub(removed.pcm_data.len());
            }
        }

        if self.ram_cache.len() < MAX_RAM_CACHED_TRACKS
            && self.total_cached_bytes.saturating_add(incoming_bytes) <= MAX_RAM_CACHE_BYTES
        {
            self.ram_cache.insert(
                key,
                CachedPcmTrack {
                    pcm_data,
                    last_used_tick: tick,
                },
            );
            self.total_cached_bytes = self.total_cached_bytes.saturating_add(incoming_bytes);
        }
    }
}

/// Serializes physical optical drive sector reads and provides a bounded idle-drain barrier
/// for `clear_disc()` prior to hardware Eject.
struct DriveIoGate {
    io_mutex: Mutex<()>,
    active_count: Mutex<usize>,
    idle_cv: Condvar,
}

struct DriveIoGuard<'a> {
    gate: &'a DriveIoGate,
    lock: Option<MutexGuard<'a, ()>>,
}

impl DriveIoGate {
    fn new() -> Self {
        Self {
            io_mutex: Mutex::new(()),
            active_count: Mutex::new(0),
            idle_cv: Condvar::new(),
        }
    }

    fn acquire(&self) -> DriveIoGuard<'_> {
        {
            let mut count = self
                .active_count
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            *count = count.saturating_add(1);
        }
        let guard = self
            .io_mutex
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        DriveIoGuard {
            gate: self,
            lock: Some(guard),
        }
    }

    fn wait_idle_bounded(&self, timeout: Duration) {
        let count = self
            .active_count
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if *count == 0 {
            return;
        }
        let _ = self
            .idle_cv
            .wait_timeout_while(count, timeout, |active| *active > 0);
    }
}

impl Drop for DriveIoGuard<'_> {
    fn drop(&mut self) {
        drop(self.lock.take());
        let mut count = self
            .gate
            .active_count
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *count = count.saturating_sub(1);
        if *count == 0 {
            self.gate.idle_cv.notify_all();
        }
    }
}

/// Held for the ENTIRE duration of an uncached far-ahead seek stream so the background
/// prefetch worker stays 100% paused and NEVER seeks the laser head to another LBA.
struct ActiveDirectStreamGuard<'a> {
    counter: &'a AtomicUsize,
}

impl<'a> ActiveDirectStreamGuard<'a> {
    fn new(counter: &'a AtomicUsize) -> Self {
        counter.fetch_add(1, Ordering::AcqRel);
        Self { counter }
    }
}

impl Drop for ActiveDirectStreamGuard<'_> {
    fn drop(&mut self) {
        self.counter.fetch_sub(1, Ordering::AcqRel);
    }
}

struct ActiveDriveSweepGuard<'a> {
    counter: &'a AtomicUsize,
    last_io_ms: &'a AtomicU64,
}

impl<'a> ActiveDriveSweepGuard<'a> {
    fn new(counter: &'a AtomicUsize, last_io_ms: &'a AtomicU64) -> Self {
        counter.fetch_add(1, Ordering::AcqRel);
        last_io_ms.store(epoch_now_ms(), Ordering::Release);
        Self {
            counter,
            last_io_ms,
        }
    }
}

impl Drop for ActiveDriveSweepGuard<'_> {
    fn drop(&mut self) {
        self.last_io_ms.store(epoch_now_ms(), Ordering::Release);
        self.counter.fetch_sub(1, Ordering::AcqRel);
    }
}

struct ServerShared {
    reader: SectorReaderFn,
    use_persistent_win32_handle: bool,
    state: Mutex<ServerState>,
    drive_gate: DriveIoGate,
    generation: AtomicU64,
    tick: AtomicU64,
    active_direct_streams: AtomicUsize,
    active_drive_sweeps: AtomicUsize,
    last_drive_io_ms: AtomicU64,
    shutdown: AtomicBool,
}

impl ServerShared {
    fn new(reader: SectorReaderFn, use_persistent_win32_handle: bool) -> Self {
        Self {
            reader,
            use_persistent_win32_handle,
            state: Mutex::new(ServerState::new()),
            drive_gate: DriveIoGate::new(),
            generation: AtomicU64::new(1),
            tick: AtomicU64::new(1),
            active_direct_streams: AtomicUsize::new(0),
            active_drive_sweeps: AtomicUsize::new(0),
            last_drive_io_ms: AtomicU64::new(0),
            shutdown: AtomicBool::new(false),
        }
    }

    fn lock_state(&self) -> MutexGuard<'_, ServerState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn next_tick(&self) -> u64 {
        self.tick.fetch_add(1, Ordering::Relaxed)
    }

    fn is_drive_io_active(&self) -> bool {
        if self.active_drive_sweeps.load(Ordering::Acquire) > 0
            || self.active_direct_streams.load(Ordering::Acquire) > 0
        {
            return true;
        }
        let last = self.last_drive_io_ms.load(Ordering::Acquire);
        if last == 0 {
            return false;
        }
        epoch_now_ms().saturating_sub(last) < DRIVE_IO_QUIET_WINDOW_MS
    }

    fn read_sector_burst_into(
        &self,
        session: Option<&OpticalDriveReadSession>,
        drive_letter: &str,
        start_lba: u32,
        sector_count: u32,
        expected_gen: u64,
        dst: &mut [u8],
    ) -> AppResult<()> {
        if sector_count == 0 {
            return Ok(());
        }
        let expected_len = (sector_count as usize)
            .checked_mul(CDDA_SECTOR_BYTES)
            .ok_or_else(|| AppError::InvalidInput("CD-DA burst byte length overflow".into()))?;
        if dst.len() < expected_len {
            return Err(AppError::InvalidInput(
                "Destination slice smaller than CD-DA burst".into(),
            ));
        }

        let _io_guard = self.drive_gate.acquire();
        if self.shutdown.load(Ordering::SeqCst)
            || self.generation.load(Ordering::SeqCst) != expected_gen
        {
            return Err(AppError::Cancelled);
        }

        self.last_drive_io_ms
            .store(epoch_now_ms(), Ordering::Release);

        if let Some(sess) = session {
            sess.read_sectors_into(start_lba, sector_count, &mut dst[..expected_len])?;
        } else {
            let bytes = (self.reader)(drive_letter, start_lba, sector_count)?;
            if bytes.len() != expected_len {
                return Err(AppError::Io(format!(
                    "CD-DA sector read at LBA {} ({} sectors) returned {} bytes, expected {} bytes",
                    start_lba,
                    sector_count,
                    bytes.len(),
                    expected_len
                )));
            }
            dst[..expected_len].copy_from_slice(&bytes);
        }

        self.last_drive_io_ms
            .store(epoch_now_ms(), Ordering::Release);
        Ok(())
    }
}

struct OpticalCddaLoopbackServerInner {
    listen_addr: SocketAddr,
    shared: Arc<ServerShared>,
    accept_thread: Mutex<Option<JoinHandle<()>>>,
}

impl Drop for OpticalCddaLoopbackServerInner {
    fn drop(&mut self) {
        self.shared.shutdown.store(true, Ordering::SeqCst);
        self.shared.generation.fetch_add(1, Ordering::SeqCst);
        {
            let mut st = self.shared.lock_state();
            st.clear_all();
        }
        let _ = TcpStream::connect_timeout(&self.listen_addr, Duration::from_millis(100));
        let handle = self
            .accept_thread
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        if let Some(handle) = handle {
            let _ = handle.join();
        }
    }
}

/// Localhost (`127.0.0.1:<ephemeral>`) HTTP/1.1 Range WAV loopback server for physical
/// Red Book Audio CD tracks, backed by a Single-Head Progressive Memory-Play RAM cache.
#[derive(Clone)]
pub struct OpticalCddaLoopbackServer {
    inner: Arc<OpticalCddaLoopbackServerInner>,
}

impl fmt::Debug for OpticalCddaLoopbackServer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let state = self.inner.shared.lock_state();
        f.debug_struct("OpticalCddaLoopbackServer")
            .field("listen_addr", &self.inner.listen_addr)
            .field("active_disc_id", &state.active_disc_id)
            .field("registered_tracks", &state.tracks.len())
            .field("ram_cached_tracks", &state.ram_cache.len())
            .field("ram_cached_bytes", &state.total_cached_bytes)
            .finish()
    }
}

impl OpticalCddaLoopbackServer {
    /// Start a loopback CD-DA HTTP/1.1 Range server backed by persistent Win32 `OpticalDriveReadSession`.
    pub fn start() -> AppResult<Self> {
        let reader: SectorReaderFn = Arc::new(|drive_letter, start_lba, sector_count| {
            read_cdda_sectors_raw(drive_letter, start_lba, sector_count)
        });
        Self::start_internal(reader, cfg!(windows))
    }

    /// Start a loopback CD-DA HTTP/1.1 Range server using a custom sector reader closure
    /// (ideal for deterministic offline unit tests).
    pub fn start_with_reader(reader: SectorReaderFn) -> AppResult<Self> {
        Self::start_internal(reader, false)
    }

    fn start_internal(
        reader: SectorReaderFn,
        use_persistent_win32_handle: bool,
    ) -> AppResult<Self> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let listen_addr = listener.local_addr()?;
        let shared = Arc::new(ServerShared::new(reader, use_persistent_win32_handle));
        let accept_shared = Arc::clone(&shared);

        let handle = thread::Builder::new()
            .name("optical-cdda-http".to_string())
            .spawn(move || run_accept_loop(listener, accept_shared))
            .map_err(|e| {
                AppError::Io(format!("Failed to spawn OpticalCddaLoopbackServer: {e}"))
            })?;

        debug!(
            "OpticalCddaLoopbackServer listening on http://{}",
            listen_addr
        );

        Ok(Self {
            inner: Arc::new(OpticalCddaLoopbackServerInner {
                listen_addr,
                shared,
                accept_thread: Mutex::new(Some(handle)),
            }),
        })
    }

    /// Ephemeral localhost TCP port bound by this loopback server.
    pub fn port(&self) -> u16 {
        self.inner.listen_addr.port()
    }

    /// Return `true` when physical sector reading is actively running or ran within the last 2.5s.
    pub fn is_drive_io_active(&self) -> bool {
        self.inner.shared.is_drive_io_active()
    }

    /// Register all `t.is_audio` tracks for `disc_id` on `drive_letter`.
    pub fn register_disc_tracks(
        &self,
        disc_id: &str,
        drive_letter: &str,
        tracks: &[RawTocTrack],
    ) {
        let mut state = self.inner.shared.lock_state();
        let disc_changed = state.active_disc_id.as_deref() != Some(disc_id);
        if disc_changed {
            self.inner.shared.generation.fetch_add(1, Ordering::SeqCst);
            state.clear_all();
            state.active_disc_id = Some(disc_id.to_string());
        } else {
            state.tracks.clear();
        }

        for t in tracks.iter().filter(|t| t.is_audio) {
            let channels = if t.channels == 0 { 2 } else { t.channels };
            let key = TrackKey {
                disc_id: disc_id.to_string(),
                track_no: t.track_no,
            };
            state.tracks.insert(
                key,
                RegisteredCdTrack {
                    disc_id: disc_id.to_string(),
                    drive_letter: drive_letter.to_string(),
                    track_no: t.track_no,
                    start_lba: t.start_lba,
                    sector_count: t.sector_count,
                    channels,
                },
            );
        }

        if !disc_changed {
            let valid_tracks = state.tracks.clone();
            let mut recomputed_bytes: usize = 0;
            state.ram_cache.retain(|k, v| {
                let keep = valid_tracks
                    .get(k)
                    .map(|reg| reg.pcm_byte_len() == v.pcm_data.len() as u64)
                    .unwrap_or(false);
                if keep {
                    recomputed_bytes = recomputed_bytes.saturating_add(v.pcm_data.len());
                }
                keep
            });
            state.total_cached_bytes = recomputed_bytes;
        }
    }

    /// Increment generation counter to abort any in-flight sequential sweep immediately,
    /// clear all cached PCM tracks and registered TOC entries, and drain active drive IO.
    pub fn clear_disc(&self) {
        {
            let mut state = self.inner.shared.lock_state();
            self.inner.shared.generation.fetch_add(1, Ordering::SeqCst);
            state.clear_all();
        }
        self.inner
            .shared
            .drive_gate
            .wait_idle_bounded(Duration::from_millis(85));
    }

    /// Build the virtual `.wav` HTTP loopback stream URL for `(disc_id, track_no)`.
    pub fn track_stream_url(&self, disc_id: &str, track_no: u8) -> String {
        format!(
            "http://127.0.0.1:{}/optical/{}/{:02}.wav",
            self.port(),
            urlencoding::encode(disc_id),
            track_no
        )
    }

    /// Enqueue a cancellable single-head sequential worker that sweeps `(disc_id, track_no)`
    /// linearly into the RAM PCM cache (`<= 2` tracks, `<= 128 MiB`).
    pub fn prefetch_track_async(&self, disc_id: &str, track_no: u8) {
        enqueue_prefetch_internal(&self.inner.shared, disc_id, track_no, false);
    }

    /// Return `true` when the entire PCM payload for `(disc_id, track_no)` is resident in RAM.
    pub fn is_track_cached_in_ram(&self, disc_id: &str, track_no: u8) -> bool {
        let state = self.inner.shared.lock_state();
        let key = TrackKey {
            disc_id: disc_id.to_string(),
            track_no,
        };
        state.ram_cache.contains_key(&key)
    }
}

fn ensure_worker_spawned(shared: &Arc<ServerShared>, state: &mut MutexGuard<'_, ServerState>) {
    if !state.prefetch_worker_running {
        state.prefetch_worker_running = true;
        let worker_shared = Arc::clone(shared);
        if let Err(err) = thread::Builder::new()
            .name("optical-cdda-reader".to_string())
            .spawn(move || run_prefetch_worker(worker_shared))
        {
            warn!("Failed to spawn CD-DA sequential Memory-Play reader: {}", err);
            state.prefetch_worker_running = false;
        }
    }
}

fn enqueue_prefetch_internal(
    shared: &Arc<ServerShared>,
    disc_id: &str,
    track_no: u8,
    high_priority: bool,
) {
    if shared.shutdown.load(Ordering::SeqCst) {
        return;
    }

    let mut state = shared.lock_state();
    if shared.shutdown.load(Ordering::SeqCst) {
        return;
    }

    let key = TrackKey {
        disc_id: disc_id.to_string(),
        track_no,
    };
    let Some(track) = state.tracks.get(&key) else {
        return;
    };
    if track.pcm_byte_len() > MAX_RAM_CACHE_BYTES as u64 {
        return;
    }

    if let Some(cached) = state.ram_cache.get_mut(&key) {
        if high_priority {
            cached.last_used_tick = shared.next_tick();
            if state.priority_track.as_ref() == Some(&key) {
                state.priority_track = None;
            }
        }
        return;
    }

    if high_priority {
        state.priority_track = Some(key.clone());
    }

    if state
        .active_progressive
        .as_ref()
        .is_some_and(|(active_k, _)| *active_k == key)
    {
        return;
    }

    state
        .pending_prefetches
        .retain(|j| !(j.disc_id == disc_id && j.track_no == track_no));

    let current_gen = shared.generation.load(Ordering::SeqCst);
    let job = PrefetchJob {
        generation: current_gen,
        disc_id: disc_id.to_string(),
        track_no,
    };

    if high_priority {
        state.pending_prefetches.push_front(job);
        while state.pending_prefetches.len() > MAX_RAM_CACHED_TRACKS {
            state.pending_prefetches.pop_back();
        }
    } else {
        while state.pending_prefetches.len() >= MAX_RAM_CACHED_TRACKS {
            if state.pending_prefetches.len() > 1 {
                state.pending_prefetches.pop_back();
            } else {
                state.pending_prefetches.pop_front();
            }
        }
        state.pending_prefetches.push_back(job);
    }

    ensure_worker_spawned(shared, &mut state);
}

/// Attach a live HTTP playback stream directly to the single sequential `ProgressiveTrackBuffer`
/// (creating or prioritizing it if needed), and queue `next_track` strictly behind it!
fn attach_progressive_for_live_stream(
    shared: &Arc<ServerShared>,
    track: &RegisteredCdTrack,
    next_track: Option<&RegisteredCdTrack>,
    pcm_start_offset: u64,
) -> Option<Arc<ProgressiveTrackBuffer>> {
    let total_pcm = track.pcm_byte_len();
    if total_pcm > MAX_RAM_CACHE_BYTES as u64 {
        return None;
    }

    let key = TrackKey {
        disc_id: track.disc_id.clone(),
        track_no: track.track_no,
    };

    let mut state = shared.lock_state();
    if shared.shutdown.load(Ordering::SeqCst) {
        return None;
    }

    // If an active progressive buffer already exists for this track and our start offset is at/behind
    // (or within 768 KiB ahead of) its sequential write cursor, attach straight to it!
    if let Some((ref active_key, ref prog)) = state.active_progressive {
        if *active_key == key {
            let valid = prog.current_valid_bytes() as u64;
            if pcm_start_offset <= valid.saturating_add(PROGRESSIVE_ATTACH_AHEAD_BYTES as u64) {
                let cloned = Arc::clone(prog);
                state.priority_track = Some(key);
                if let Some(next) = next_track {
                    if total_pcm.saturating_add(next.pcm_byte_len()) <= MAX_RAM_CACHE_BYTES as u64
                        && !state.ram_cache.contains_key(&TrackKey {
                            disc_id: next.disc_id.clone(),
                            track_no: next.track_no,
                        })
                    {
                        let gen_now = shared.generation.load(Ordering::SeqCst);
                        state
                            .pending_prefetches
                            .retain(|j| !(j.disc_id == next.disc_id && j.track_no == next.track_no));
                        if state.pending_prefetches.len() < MAX_RAM_CACHED_TRACKS {
                            state.pending_prefetches.push_back(PrefetchJob {
                                generation: gen_now,
                                disc_id: next.disc_id.clone(),
                                track_no: next.track_no,
                            });
                        }
                    }
                }
                return Some(cloned);
            }
            // Request is a far-ahead seek (`pcm_start_offset >> valid`): fall through to direct seek stream.
            return None;
        }
    }

    // If no progressive buffer is active for `key` yet, only attach to sequential sweep when starting near
    // the beginning of the track (`<= 768 KiB`), so `0:00` playback sweeps 100% of the track from LBA 0!
    if pcm_start_offset > PROGRESSIVE_ATTACH_AHEAD_BYTES as u64 {
        return None;
    }

    // Pre-create `ProgressiveTrackBuffer` right here so the HTTP thread and `run_prefetch_worker`
    // share the exact same buffer immediately with zero race window!
    let prog = Arc::new(ProgressiveTrackBuffer::new(total_pcm as usize));
    if let Some((ref old_key, ref old_prog)) = state.active_progressive {
        if *old_key != key {
            old_prog.mark_aborted(Some("Preempted by active playback track".to_string()));
        }
    }
    state.active_progressive = Some((key.clone(), Arc::clone(&prog)));
    state.priority_track = Some(key.clone());

    let gen_now = shared.generation.load(Ordering::SeqCst);
    state
        .pending_prefetches
        .retain(|j| !(j.disc_id == track.disc_id && j.track_no == track.track_no));
    state.pending_prefetches.push_front(PrefetchJob {
        generation: gen_now,
        disc_id: track.disc_id.clone(),
        track_no: track.track_no,
    });

    if let Some(next) = next_track {
        if total_pcm.saturating_add(next.pcm_byte_len()) <= MAX_RAM_CACHE_BYTES as u64
            && !state.ram_cache.contains_key(&TrackKey {
                disc_id: next.disc_id.clone(),
                track_no: next.track_no,
            })
        {
            state
                .pending_prefetches
                .retain(|j| !(j.disc_id == next.disc_id && j.track_no == next.track_no));
            state.pending_prefetches.push_back(PrefetchJob {
                generation: gen_now,
                disc_id: next.disc_id.clone(),
                track_no: next.track_no,
            });
        }
    }

    while state.pending_prefetches.len() > MAX_RAM_CACHED_TRACKS {
        state.pending_prefetches.pop_back();
    }

    ensure_worker_spawned(shared, &mut state);
    Some(prog)
}

fn schedule_next_track_only(
    shared: &Arc<ServerShared>,
    track: &RegisteredCdTrack,
    next_track: Option<&RegisteredCdTrack>,
) {
    if let Some(next) = next_track {
        let combined_pcm = track.pcm_byte_len().saturating_add(next.pcm_byte_len());
        if combined_pcm <= MAX_RAM_CACHE_BYTES as u64 {
            enqueue_prefetch_internal(shared, &next.disc_id, next.track_no, false);
        }
    }
}

fn run_prefetch_worker(shared: Arc<ServerShared>) {
    loop {
        let (job, key, track, prog_buf) = {
            let mut state = shared.lock_state();
            if shared.shutdown.load(Ordering::SeqCst) {
                if let Some((_, ref prog)) = state.active_progressive.take() {
                    prog.mark_aborted(Some("Server shutdown".to_string()));
                }
                state.prefetch_worker_running = false;
                return;
            }

            let Some(job) = state.pending_prefetches.pop_front() else {
                state.active_progressive = None;
                state.priority_track = None;
                state.prefetch_worker_running = false;
                return;
            };

            if job.generation != shared.generation.load(Ordering::SeqCst) {
                continue;
            }

            let key = TrackKey {
                disc_id: job.disc_id.clone(),
                track_no: job.track_no,
            };

            let tick = shared.next_tick();
            if let Some(existing) = state.ram_cache.get_mut(&key) {
                existing.last_used_tick = tick;
                if state.priority_track.as_ref() == Some(&key) {
                    state.priority_track = None;
                }
                continue;
            }

            let Some(track) = state.tracks.get(&key).cloned() else {
                if let Some((ref ak, ref ap)) = state.active_progressive {
                    if *ak == key {
                        ap.mark_aborted(Some("Track unregistered".to_string()));
                        state.active_progressive = None;
                    }
                }
                continue;
            };

            let total_pcm_bytes = track.pcm_byte_len();
            if total_pcm_bytes > MAX_RAM_CACHE_BYTES as u64 {
                continue;
            }

            let prog = match state.active_progressive {
                Some((ref ak, ref existing_prog)) if *ak == key => Arc::clone(existing_prog),
                _ => {
                    let fresh = Arc::new(ProgressiveTrackBuffer::new(total_pcm_bytes as usize));
                    state.active_progressive = Some((key.clone(), Arc::clone(&fresh)));
                    fresh
                }
            };

            (job, key, track, prog)
        };

        let _sweep_guard =
            ActiveDriveSweepGuard::new(&shared.active_drive_sweeps, &shared.last_drive_io_ms);

        // Open ONE persistent Win32 `HANDLE` for the entire track sweep on Windows production hardware
        // so 600 bursts never trigger per-burst `CreateFileW` / `CloseHandle` (`IRP_MJ_CLEANUP`) overhead!
        let persistent_session = if shared.use_persistent_win32_handle {
            match OpticalDriveReadSession::open(&track.drive_letter) {
                Ok(s) => Some(s),
                Err(err) => {
                    prog_buf.mark_aborted(Some(err.to_string()));
                    let mut st = shared.lock_state();
                    if st
                        .active_progressive
                        .as_ref()
                        .is_some_and(|(ak, _)| *ak == key)
                    {
                        st.active_progressive = None;
                    }
                    continue;
                }
            }
        } else {
            None
        };

        let total_sectors = track.sector_count;
        let total_pcm_bytes = (total_sectors as usize).saturating_mul(CDDA_SECTOR_BYTES);
        let mut scratch_burst = vec![0u8; (CDDA_BURST_SECTORS as usize) * CDDA_SECTOR_BYTES];
        let mut rel_sector: u32 = 0;
        let mut aborted_reason: Option<String> = None;

        while rel_sector < total_sectors {
            if shared.shutdown.load(Ordering::SeqCst)
                || shared.generation.load(Ordering::SeqCst) != job.generation
            {
                aborted_reason = Some("Cancelled by disc/generation change".to_string());
                break;
            }

            // If an explicit far-ahead seek stream is active on the drive, pause completely until it finishes
            // so the physical laser head NEVER ping-pongs between two LBAs!
            while shared.active_direct_streams.load(Ordering::Acquire) > 0 {
                thread::sleep(Duration::from_millis(8));
                if shared.shutdown.load(Ordering::SeqCst)
                    || shared.generation.load(Ordering::SeqCst) != job.generation
                {
                    break;
                }
            }

            // Check if the user skipped to a different high-priority track mid-sweep.
            {
                let st = shared.lock_state();
                if let Some(ref prio) = st.priority_track {
                    if *prio != key && !st.ram_cache.contains_key(prio) {
                        aborted_reason = Some("Preempted by newly selected track".to_string());
                        break;
                    }
                }
            }

            let count = (total_sectors - rel_sector).min(CDDA_BURST_SECTORS);
            let burst_byte_len = (count as usize) * CDDA_SECTOR_BYTES;
            let abs_lba = track.start_lba.saturating_add(rel_sector);

            match shared.read_sector_burst_into(
                persistent_session.as_ref(),
                &track.drive_letter,
                abs_lba,
                count,
                job.generation,
                &mut scratch_burst[..burst_byte_len],
            ) {
                Ok(()) => {
                    let dst_offset = (rel_sector as usize) * CDDA_SECTOR_BYTES;
                    {
                        let mut pst = prog_buf.state.lock().unwrap_or_else(|p| p.into_inner());
                        if pst.aborted {
                            aborted_reason = Some("Progressive buffer aborted".to_string());
                            break;
                        }
                        pst.buf[dst_offset..dst_offset + burst_byte_len]
                            .copy_from_slice(&scratch_burst[..burst_byte_len]);
                        pst.valid_bytes = dst_offset + burst_byte_len;
                        if pst.valid_bytes >= total_pcm_bytes {
                            pst.complete = true;
                        }
                        prog_buf.cv.notify_all();
                    }
                    rel_sector = rel_sector.saturating_add(count);
                }
                Err(AppError::Cancelled) => {
                    aborted_reason = Some("Cancelled".to_string());
                    break;
                }
                Err(err) => {
                    warn!(
                        "CD-DA sequential sweep aborted on {} track {:02} at LBA {}: {}",
                        track.drive_letter, track.track_no, abs_lba, err
                    );
                    aborted_reason = Some(err.to_string());
                    break;
                }
            }
        }

        // Explicitly drop persistent Win32 `HANDLE` right away as soon as the track sweep ends!
        drop(persistent_session);

        if let Some(reason) = aborted_reason {
            prog_buf.mark_aborted(Some(reason));
            let mut state = shared.lock_state();
            if state
                .active_progressive
                .as_ref()
                .is_some_and(|(ak, ap)| *ak == key && Arc::ptr_eq(ap, &prog_buf))
            {
                state.active_progressive = None;
            }
            continue;
        }

        let completed_arc = prog_buf.take_completed_arc();
        let tick = shared.next_tick();
        let mut state = shared.lock_state();
        if state.priority_track.as_ref() == Some(&key) {
            state.priority_track = None;
        }
        if state
            .active_progressive
            .as_ref()
            .is_some_and(|(ak, ap)| *ak == key && Arc::ptr_eq(ap, &prog_buf))
        {
            state.active_progressive = None;
        }

        if let Some(arc_pcm) = completed_arc {
            if !shared.shutdown.load(Ordering::SeqCst)
                && shared.generation.load(Ordering::SeqCst) == job.generation
                && arc_pcm.len() == total_pcm_bytes
                && state.tracks.contains_key(&key)
            {
                state.insert_cached_pcm(key, arc_pcm, tick);
            }
        }
    }
}

fn run_accept_loop(listener: TcpListener, shared: Arc<ServerShared>) {
    loop {
        if shared.shutdown.load(Ordering::SeqCst) {
            break;
        }
        match listener.accept() {
            Ok((stream, _peer)) => {
                if shared.shutdown.load(Ordering::SeqCst) {
                    drop(stream);
                    break;
                }
                let conn_shared = Arc::clone(&shared);
                if let Err(err) = thread::Builder::new()
                    .name("optical-cdda-conn".to_string())
                    .spawn(move || handle_http_connection(stream, conn_shared))
                {
                    warn!("Failed to spawn CD-DA HTTP connection handler: {}", err);
                }
            }
            Err(ref e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(ref e) if e.kind() == ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(5));
            }
            Err(err) => {
                if shared.shutdown.load(Ordering::SeqCst) {
                    break;
                }
                warn!("OpticalCddaLoopbackServer accept error: {}", err);
                thread::sleep(Duration::from_millis(10));
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HttpByteRange {
    Full,
    Partial { start: u64, end_inclusive: u64 },
    Unsatisfiable,
}

fn parse_http_range(header: Option<&str>, total_len: u64) -> HttpByteRange {
    let Some(raw) = header else {
        return HttpByteRange::Full;
    };
    if total_len == 0 {
        return HttpByteRange::Unsatisfiable;
    }

    let trimmed = raw.trim();
    let Some((unit, spec_part)) = trimmed.split_once('=') else {
        return HttpByteRange::Full;
    };
    if !unit.trim().eq_ignore_ascii_case("bytes") {
        return HttpByteRange::Full;
    }

    let spec = spec_part.trim();
    if spec.is_empty() || spec.contains(',') {
        return HttpByteRange::Unsatisfiable;
    }

    let Some((start_str, end_str)) = spec.split_once('-') else {
        return HttpByteRange::Unsatisfiable;
    };
    let start_str = start_str.trim();
    let end_str = end_str.trim();

    match (start_str.is_empty(), end_str.is_empty()) {
        (true, true) => HttpByteRange::Unsatisfiable,
        (true, false) => {
            let Ok(suffix) = end_str.parse::<u64>() else {
                return HttpByteRange::Unsatisfiable;
            };
            if suffix == 0 {
                return HttpByteRange::Unsatisfiable;
            }
            let start = total_len.saturating_sub(suffix);
            HttpByteRange::Partial {
                start,
                end_inclusive: total_len - 1,
            }
        }
        (false, true) => {
            let Ok(start) = start_str.parse::<u64>() else {
                return HttpByteRange::Unsatisfiable;
            };
            if start >= total_len {
                return HttpByteRange::Unsatisfiable;
            }
            HttpByteRange::Partial {
                start,
                end_inclusive: total_len - 1,
            }
        }
        (false, false) => {
            let (Ok(start), Ok(end)) = (start_str.parse::<u64>(), end_str.parse::<u64>()) else {
                return HttpByteRange::Unsatisfiable;
            };
            if start >= total_len || start > end {
                return HttpByteRange::Unsatisfiable;
            }
            HttpByteRange::Partial {
                start,
                end_inclusive: end.min(total_len - 1),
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

/// Parse `/optical/<url_encoded_disc_id>/<track_no>.wav`, accepting both `/01.wav` and `/1.wav`.
fn parse_optical_track_target(raw_target: &str) -> Option<(String, u8)> {
    let path_with_query = if let Some(after_scheme) = raw_target.strip_prefix("http://") {
        after_scheme
            .find('/')
            .and_then(|idx| after_scheme.get(idx..))
            .unwrap_or("/")
    } else {
        raw_target
    };
    let path = path_with_query
        .split(['?', '#'])
        .next()
        .unwrap_or(path_with_query);
    let rest = path.strip_prefix("/optical/")?;
    let mut segments = rest.split('/');
    let encoded_disc = segments.next()?;
    let track_segment = segments.next()?;
    if encoded_disc.is_empty() || track_segment.is_empty() || segments.next().is_some() {
        return None;
    }

    if track_segment.len() < 5 {
        return None;
    }
    let split_idx = track_segment.len().checked_sub(4)?;
    let stem = track_segment.get(..split_idx)?;
    let ext = track_segment.get(split_idx..)?;
    if !ext.eq_ignore_ascii_case(".wav")
        || stem.is_empty()
        || !stem.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }

    let track_no = stem.parse::<u8>().ok()?;
    let disc_id = urlencoding::decode(encoded_disc).ok()?.into_owned();
    if disc_id.is_empty() {
        return None;
    }
    Some((disc_id, track_no))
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

fn build_wav_response_headers(
    is_partial: bool,
    start: u64,
    end_inclusive: u64,
    total_len: u64,
) -> String {
    let content_len = (end_inclusive - start) + 1;
    if is_partial {
        format!(
            "HTTP/1.1 206 Partial Content\r\n\
             Content-Type: audio/wav\r\n\
             Accept-Ranges: bytes\r\n\
             Content-Range: bytes {start}-{end_inclusive}/{total_len}\r\n\
             Content-Length: {content_len}\r\n\
             Cache-Control: no-store\r\n\
             Connection: close\r\n\r\n"
        )
    } else {
        format!(
            "HTTP/1.1 200 OK\r\n\
             Content-Type: audio/wav\r\n\
             Accept-Ranges: bytes\r\n\
             Content-Length: {total_len}\r\n\
             Cache-Control: no-store\r\n\
             Connection: close\r\n\r\n"
        )
    }
}

fn write_cached_wav_slice(
    stream: &mut TcpStream,
    wav_header: &[u8; CDDA_WAV_HEADER_BYTES],
    pcm_data: &[u8],
    start: u64,
    end_inclusive: u64,
    shutdown: &AtomicBool,
) -> io::Result<()> {
    let header_len = CDDA_WAV_HEADER_BYTES as u64;
    if start < header_len {
        let hdr_start = start as usize;
        let hdr_end_excl = (end_inclusive + 1).min(header_len) as usize;
        stream.write_all(&wav_header[hdr_start..hdr_end_excl])?;
    }
    if end_inclusive >= header_len {
        let pcm_start = start.saturating_sub(header_len) as usize;
        let pcm_end_excl = (end_inclusive - header_len + 1) as usize;
        for chunk in pcm_data[pcm_start..pcm_end_excl].chunks(HTTP_WRITE_CHUNK_BYTES) {
            if shutdown.load(Ordering::SeqCst) {
                return Ok(());
            }
            stream.write_all(chunk)?;
        }
    }
    let _ = stream.flush();
    Ok(())
}

fn stream_from_progressive_buffer(
    stream: &mut TcpStream,
    prog: &ProgressiveTrackBuffer,
    wav_header: &[u8; CDDA_WAV_HEADER_BYTES],
    is_partial: bool,
    start: u64,
    end_inclusive: u64,
    total_wav_len: u64,
    shutdown: &AtomicBool,
) {
    let header_len_u64 = CDDA_WAV_HEADER_BYTES as u64;
    let pcm_start = start.saturating_sub(header_len_u64) as usize;
    let pcm_end_excl = (end_inclusive - header_len_u64 + 1) as usize;

    let mut chunk_buf = Vec::with_capacity(HTTP_WRITE_CHUNK_BYTES);
    // Wait for first chunk before sending 200/206 headers so any unreadable disc surfaces HTTP 500 cleanly.
    let first_read = match prog.read_available_chunk(pcm_start, pcm_end_excl, &mut chunk_buf, shutdown) {
        Ok(n) => n,
        Err(_) => {
            let _ = write_simple_response(stream, "500 Internal Server Error", &[]);
            return;
        }
    };

    let headers = build_wav_response_headers(is_partial, start, end_inclusive, total_wav_len);
    if stream.write_all(headers.as_bytes()).is_err() {
        return;
    }

    if start < header_len_u64 {
        let hdr_start = start as usize;
        let hdr_end_excl = (end_inclusive + 1).min(header_len_u64) as usize;
        if stream.write_all(&wav_header[hdr_start..hdr_end_excl]).is_err() {
            return;
        }
    }

    if first_read > 0 && stream.write_all(&chunk_buf).is_err() {
        return;
    }

    let mut cursor = pcm_start + first_read;
    while cursor < pcm_end_excl {
        if shutdown.load(Ordering::SeqCst) {
            return;
        }
        match prog.read_available_chunk(cursor, pcm_end_excl, &mut chunk_buf, shutdown) {
            Ok(0) => break,
            Ok(n) => {
                if stream.write_all(&chunk_buf).is_err() {
                    return;
                }
                cursor += n;
            }
            Err(_) => return,
        }
    }
    let _ = stream.flush();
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
            Err(ref e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(_) => return HeaderReadOutcome::Aborted,
        }
    }
}

fn handle_http_connection(mut stream: TcpStream, shared: Arc<ServerShared>) {
    let _ = stream.set_nodelay(true);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(60)));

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

    let Some((disc_id, track_no)) = parse_optical_track_target(raw_target) else {
        let _ = write_simple_response(&mut stream, "404 Not Found", &[]);
        return;
    };

    let key = TrackKey {
        disc_id: disc_id.clone(),
        track_no,
    };

    let (track, next_track, cached_pcm, expected_gen) = {
        let tick = shared.next_tick();
        let mut state = shared.lock_state();
        let Some(track) = state.tracks.get(&key).cloned() else {
            drop(state);
            let _ = write_simple_response(&mut stream, "404 Not Found", &[]);
            return;
        };
        let next_track = state.next_audio_track(&disc_id, track_no).cloned();
        let cached = state.ram_cache.get_mut(&key).and_then(|entry| {
            if entry.pcm_data.len() as u64 == track.pcm_byte_len() {
                entry.last_used_tick = tick;
                Some(Arc::clone(&entry.pcm_data))
            } else {
                None
            }
        });
        let gen_now = shared.generation.load(Ordering::SeqCst);
        (track, next_track, cached, gen_now)
    };

    let pcm_byte_len = track.pcm_byte_len();
    let total_wav_len = track.total_wav_byte_len();
    let wav_header = build_cdda_wav_header(pcm_byte_len, track.channels);

    let (is_partial, start, end_inclusive) =
        match parse_http_range(range_header.as_deref(), total_wav_len) {
            HttpByteRange::Full => (false, 0, total_wav_len - 1),
            HttpByteRange::Partial {
                start,
                end_inclusive,
            } => (true, start, end_inclusive),
            HttpByteRange::Unsatisfiable => {
                let content_range = format!("bytes */{total_wav_len}");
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
        };

    // Fast path 1: Full track is already resident in RAM — serve straight from memory in microseconds,
    // and ensure `next_track` is queued for background RAM sweep!
    if let Some(pcm_data) = cached_pcm {
        let headers = build_wav_response_headers(is_partial, start, end_inclusive, total_wav_len);
        if stream.write_all(headers.as_bytes()).is_err() {
            return;
        }
        if is_head {
            let _ = stream.flush();
            return;
        }
        let _ = write_cached_wav_slice(
            &mut stream,
            &wav_header,
            &pcm_data,
            start,
            end_inclusive,
            &shared.shutdown,
        );
        schedule_next_track_only(&shared, &track, next_track.as_ref());
        return;
    }

    // Fast path 2: HEAD or header-only byte range (`end_inclusive < 44`) needs zero physical sector IO.
    let header_len_u64 = CDDA_WAV_HEADER_BYTES as u64;
    if is_head || end_inclusive < header_len_u64 {
        let headers = build_wav_response_headers(is_partial, start, end_inclusive, total_wav_len);
        if stream.write_all(headers.as_bytes()).is_err() {
            return;
        }
        if !is_head {
            let hdr_start = start as usize;
            let hdr_end_excl = (end_inclusive + 1) as usize;
            let _ = stream.write_all(&wav_header[hdr_start..hdr_end_excl]);
        }
        let _ = stream.flush();
        if !is_head {
            enqueue_prefetch_internal(&shared, &track.disc_id, track.track_no, true);
            schedule_next_track_only(&shared, &track, next_track.as_ref());
        }
        return;
    }

    // Fast path 3 (Primary Memory-Play Path): Attach directly to the single sequential
    // `ProgressiveTrackBuffer` so only ONE linear sweep reads `\\.\X:` with zero seek thrashing!
    let pcm_start = start.saturating_sub(header_len_u64);
    if let Some(prog) =
        attach_progressive_for_live_stream(&shared, &track, next_track.as_ref(), pcm_start)
    {
        stream_from_progressive_buffer(
            &mut stream,
            &prog,
            &wav_header,
            is_partial,
            start,
            end_inclusive,
            total_wav_len,
            &shared.shutdown,
        );
        return;
    }

    // Fallback path 4 (Explicit far-ahead seek before the ~6s full-track sweep reached `pcm_start`):
    // Hold `ActiveDirectStreamGuard` for the entire stream so background prefetch pauses 100%
    // (zero competing laser seeks!), and stream sequentially via a single persistent Win32 handle.
    stream_direct_seek_pcm_range(
        &mut stream,
        &shared,
        &track,
        next_track.as_ref(),
        &key,
        &wav_header,
        is_partial,
        start,
        end_inclusive,
        total_wav_len,
        expected_gen,
    );
}

#[allow(clippy::too_many_arguments)]
fn stream_direct_seek_pcm_range(
    stream: &mut TcpStream,
    shared: &Arc<ServerShared>,
    track: &RegisteredCdTrack,
    next_track: Option<&RegisteredCdTrack>,
    key: &TrackKey,
    wav_header: &[u8; CDDA_WAV_HEADER_BYTES],
    is_partial: bool,
    start: u64,
    end_inclusive: u64,
    total_wav_len: u64,
    expected_gen: u64,
) {
    let _direct_guard = ActiveDirectStreamGuard::new(&shared.active_direct_streams);

    let header_len_u64 = CDDA_WAV_HEADER_BYTES as u64;
    let sector_bytes_u64 = CDDA_SECTOR_BYTES as u64;
    let pcm_start = start.saturating_sub(header_len_u64);
    let pcm_end_excl = (end_inclusive - header_len_u64) + 1;

    let first_rel_sector = (pcm_start / sector_bytes_u64) as u32;
    let last_rel_sector_excl = ((pcm_end_excl + sector_bytes_u64 - 1) / sector_bytes_u64) as u32;

    let persistent_session = if shared.use_persistent_win32_handle {
        match OpticalDriveReadSession::open(&track.drive_letter) {
            Ok(s) => Some(s),
            Err(_) => {
                let _ = write_simple_response(stream, "500 Internal Server Error", &[]);
                return;
            }
        }
    } else {
        None
    };

    let mut scratch_burst = vec![0u8; (CDDA_BURST_SECTORS as usize) * CDDA_SECTOR_BYTES];
    let burst0_sectors = (last_rel_sector_excl - first_rel_sector).min(CDDA_BURST_SECTORS);
    let burst0_byte_len = (burst0_sectors as usize) * CDDA_SECTOR_BYTES;
    let burst0_lba = track.start_lba.saturating_add(first_rel_sector);

    if shared
        .read_sector_burst_into(
            persistent_session.as_ref(),
            &track.drive_letter,
            burst0_lba,
            burst0_sectors,
            expected_gen,
            &mut scratch_burst[..burst0_byte_len],
        )
        .is_err()
    {
        let _ = write_simple_response(stream, "500 Internal Server Error", &[]);
        return;
    }

    let headers = build_wav_response_headers(is_partial, start, end_inclusive, total_wav_len);
    if stream.write_all(headers.as_bytes()).is_err() {
        return;
    }

    if start < header_len_u64 {
        let hdr_start = start as usize;
        let hdr_end_excl = (end_inclusive + 1).min(header_len_u64) as usize;
        if stream.write_all(&wav_header[hdr_start..hdr_end_excl]).is_err() {
            return;
        }
    }

    if write_burst_overlap(
        stream,
        &scratch_burst[..burst0_byte_len],
        first_rel_sector,
        burst0_sectors,
        pcm_start,
        pcm_end_excl,
    )
    .is_err()
    {
        return;
    }

    let mut rel_sector = first_rel_sector.saturating_add(burst0_sectors);
    while rel_sector < last_rel_sector_excl {
        if shared.shutdown.load(Ordering::SeqCst)
            || shared.generation.load(Ordering::SeqCst) != expected_gen
        {
            return;
        }

        let promoted_ram = {
            let tick = shared.next_tick();
            let mut state = shared.lock_state();
            state.ram_cache.get_mut(key).and_then(|entry| {
                if entry.pcm_data.len() as u64 == track.pcm_byte_len() {
                    entry.last_used_tick = tick;
                    Some(Arc::clone(&entry.pcm_data))
                } else {
                    None
                }
            })
        };
        if let Some(pcm_data) = promoted_ram {
            drop(persistent_session);
            let rem_pcm_start = ((rel_sector as u64) * sector_bytes_u64).max(pcm_start) as usize;
            let rem_pcm_end = pcm_end_excl as usize;
            for chunk in pcm_data[rem_pcm_start..rem_pcm_end].chunks(HTTP_WRITE_CHUNK_BYTES) {
                if shared.shutdown.load(Ordering::SeqCst) {
                    return;
                }
                if stream.write_all(chunk).is_err() {
                    return;
                }
            }
            let _ = stream.flush();
            return;
        }

        let burst_sectors = (last_rel_sector_excl - rel_sector).min(CDDA_BURST_SECTORS);
        let burst_byte_len = (burst_sectors as usize) * CDDA_SECTOR_BYTES;
        let burst_lba = track.start_lba.saturating_add(rel_sector);
        if shared
            .read_sector_burst_into(
                persistent_session.as_ref(),
                &track.drive_letter,
                burst_lba,
                burst_sectors,
                expected_gen,
                &mut scratch_burst[..burst_byte_len],
            )
            .is_err()
        {
            return;
        }

        if write_burst_overlap(
            stream,
            &scratch_burst[..burst_byte_len],
            rel_sector,
            burst_sectors,
            pcm_start,
            pcm_end_excl,
        )
        .is_err()
        {
            return;
        }

        rel_sector = rel_sector.saturating_add(burst_sectors);
    }

    drop(persistent_session);
    let _ = stream.flush();
    drop(_direct_guard);
    enqueue_prefetch_internal(shared, &track.disc_id, track.track_no, true);
    schedule_next_track_only(shared, track, next_track);
}

fn write_burst_overlap(
    stream: &mut TcpStream,
    burst_bytes: &[u8],
    burst_rel_sector: u32,
    burst_sector_count: u32,
    pcm_start: u64,
    pcm_end_excl: u64,
) -> io::Result<()> {
    let sector_bytes_u64 = CDDA_SECTOR_BYTES as u64;
    let burst_pcm_start = (burst_rel_sector as u64) * sector_bytes_u64;
    let burst_pcm_end = ((burst_rel_sector + burst_sector_count) as u64) * sector_bytes_u64;
    let slice_start = (pcm_start.max(burst_pcm_start) - burst_pcm_start) as usize;
    let slice_end = (pcm_end_excl.min(burst_pcm_end) - burst_pcm_start) as usize;
    stream.write_all(&burst_bytes[slice_start..slice_end])
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU32;

    struct RawHttpResponse {
        status_code: u16,
        headers: HashMap<String, String>,
        body: Vec<u8>,
    }

    fn deterministic_sector_bytes(lba: u32) -> [u8; CDDA_SECTOR_BYTES] {
        let mut sector = [0u8; CDDA_SECTOR_BYTES];
        for (frame_idx, chunk) in sector.chunks_exact_mut(4).enumerate() {
            let left =
                ((lba as u32).wrapping_mul(313) ^ (frame_idx as u32).wrapping_mul(17)) as i16;
            let right = left.wrapping_neg().wrapping_add((lba & 0x7F) as i16);
            chunk[0..2].copy_from_slice(&left.to_le_bytes());
            chunk[2..4].copy_from_slice(&right.to_le_bytes());
        }
        sector
    }

    fn expected_full_wav(start_lba: u32, sector_count: u32, channels: u16) -> Vec<u8> {
        let pcm_len = (sector_count as u64) * (CDDA_SECTOR_BYTES as u64);
        let hdr = build_cdda_wav_header(pcm_len, channels);
        let mut out = Vec::with_capacity(CDDA_WAV_HEADER_BYTES + pcm_len as usize);
        out.extend_from_slice(&hdr);
        for s in 0..sector_count {
            out.extend_from_slice(&deterministic_sector_bytes(start_lba + s));
        }
        out
    }

    fn sample_toc_track(
        track_no: u8,
        start_lba: u32,
        sector_count: u32,
        is_audio: bool,
    ) -> RawTocTrack {
        RawTocTrack {
            track_no,
            start_lba,
            sector_count,
            is_audio,
            has_preemphasis: false,
            channels: 2,
        }
    }

    fn send_raw_http(port: u16, method: &str, path: &str, range: Option<&str>) -> RawHttpResponse {
        let mut stream =
            TcpStream::connect(("127.0.0.1", port)).expect("connect CD-DA loopback server");
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .expect("set read timeout");

        let mut req = format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n");
        if let Some(r) = range {
            req.push_str(&format!("Range: {r}\r\n"));
        }
        req.push_str("Connection: close\r\n\r\n");
        stream.write_all(req.as_bytes()).expect("write request");

        let mut raw = Vec::new();
        stream.read_to_end(&mut raw).expect("read response");

        let hdr_end = find_header_end(&raw).expect("HTTP header terminator");
        let hdr_str = String::from_utf8_lossy(&raw[..hdr_end]);
        let mut lines = hdr_str.lines();
        let status_line = lines.next().expect("status line");
        let status_code = status_line
            .split_whitespace()
            .nth(1)
            .expect("status code token")
            .parse::<u16>()
            .expect("valid status code");

        let mut headers = HashMap::new();
        for line in lines {
            let trimmed = line.trim_end_matches('\r');
            if trimmed.is_empty() {
                break;
            }
            if let Some((k, v)) = line.split_once(':') {
                headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
            }
        }

        RawHttpResponse {
            status_code,
            headers,
            body: raw[hdr_end..].to_vec(),
        }
    }

    #[test]
    fn test_build_cdda_wav_header_bit_exact() {
        let pcm_len: u64 = 150 * (CDDA_SECTOR_BYTES as u64);
        let hdr = build_cdda_wav_header(pcm_len, 2);

        assert_eq!(&hdr[0..4], b"RIFF");
        assert_eq!(
            u32::from_le_bytes(hdr[4..8].try_into().unwrap()),
            (pcm_len as u32) + 36
        );
        assert_eq!(&hdr[8..12], b"WAVE");
        assert_eq!(&hdr[12..16], b"fmt ");
        assert_eq!(u32::from_le_bytes(hdr[16..20].try_into().unwrap()), 16);
        assert_eq!(u16::from_le_bytes(hdr[20..22].try_into().unwrap()), 1);
        assert_eq!(u16::from_le_bytes(hdr[22..24].try_into().unwrap()), 2);
        assert_eq!(u32::from_le_bytes(hdr[24..28].try_into().unwrap()), 44_100);
        assert_eq!(u32::from_le_bytes(hdr[28..32].try_into().unwrap()), 176_400);
        assert_eq!(u16::from_le_bytes(hdr[32..34].try_into().unwrap()), 4);
        assert_eq!(u16::from_le_bytes(hdr[34..36].try_into().unwrap()), 16);
        assert_eq!(&hdr[36..40], b"data");
        assert_eq!(
            u32::from_le_bytes(hdr[40..44].try_into().unwrap()),
            pcm_len as u32
        );

        let clamped = build_cdda_wav_header(u64::MAX, 0);
        assert_eq!(u16::from_le_bytes(clamped[22..24].try_into().unwrap()), 2);
        assert_eq!(
            u32::from_le_bytes(clamped[40..44].try_into().unwrap()),
            u32::MAX - 36
        );
        assert_eq!(
            u32::from_le_bytes(clamped[4..8].try_into().unwrap()),
            u32::MAX
        );
    }

    #[test]
    fn test_http_get_head_and_range_boundary_slicing() {
        let reader: SectorReaderFn = Arc::new(|_drive, start_lba, count| {
            let mut out = Vec::with_capacity((count as usize) * CDDA_SECTOR_BYTES);
            for i in 0..count {
                out.extend_from_slice(&deterministic_sector_bytes(start_lba + i));
            }
            Ok(out)
        });

        let server = OpticalCddaLoopbackServer::start_with_reader(reader).expect("start server");
        let disc_id = "mbid-test/disc 01";
        let tracks = vec![
            sample_toc_track(1, 150, 60, true),
            sample_toc_track(2, 210, 12, true),
            sample_toc_track(3, 11_622, 500, false),
        ];
        server.register_disc_tracks(disc_id, "G:", &tracks);

        let reference = expected_full_wav(150, 60, 2);
        let total_len = reference.len();
        assert_eq!(total_len, 44 + 60 * 2352);

        let url = server.track_stream_url(disc_id, 1);
        let path_01 = format!("/optical/{}/01.wav", urlencoding::encode(disc_id));
        assert_eq!(url, format!("http://127.0.0.1:{}{}", server.port(), path_01));

        let head_res = send_raw_http(server.port(), "HEAD", &path_01, None);
        assert_eq!(head_res.status_code, 200);
        assert_eq!(
            head_res.headers.get("content-length").map(String::as_str),
            Some(total_len.to_string().as_str())
        );
        assert_eq!(
            head_res.headers.get("accept-ranges").map(String::as_str),
            Some("bytes")
        );
        assert!(head_res.body.is_empty());

        let span_end = 44 + 27 * 2352 + 113;
        let range_spec = format!("bytes=18-{span_end}");
        let partial_res = send_raw_http(server.port(), "GET", &path_01, Some(&range_spec));
        assert_eq!(partial_res.status_code, 206);
        assert_eq!(
            partial_res.headers.get("content-type").map(String::as_str),
            Some("audio/wav")
        );
        assert_eq!(
            partial_res.headers.get("content-range").map(String::as_str),
            Some(format!("bytes 18-{span_end}/{total_len}").as_str())
        );
        assert_eq!(partial_res.body, &reference[18..=span_end]);

        let path_unpadded = format!("/optical/{}/1.wav", urlencoding::encode(disc_id));
        let tail_start = total_len - 5000;
        let open_res = send_raw_http(
            server.port(),
            "GET",
            &path_unpadded,
            Some(&format!("bytes={tail_start}-")),
        );
        assert_eq!(open_res.status_code, 206);
        assert_eq!(open_res.body, &reference[tail_start..]);

        let suffix_res =
            send_raw_http(server.port(), "GET", &path_unpadded, Some("bytes=-3000"));
        assert_eq!(suffix_res.status_code, 206);
        assert_eq!(suffix_res.body, &reference[total_len - 3000..]);

        let full_res = send_raw_http(server.port(), "GET", &path_01, None);
        assert_eq!(full_res.status_code, 200);
        assert_eq!(full_res.body, reference);

        let invalid_range = send_raw_http(
            server.port(),
            "GET",
            &path_01,
            Some(&format!("bytes={total_len}-{}", total_len + 10)),
        );
        assert_eq!(invalid_range.status_code, 416);

        let data_track_path = format!("/optical/{}/03.wav", urlencoding::encode(disc_id));
        let not_found = send_raw_http(server.port(), "GET", &data_track_path, None);
        assert_eq!(not_found.status_code, 404);
    }

    #[tokio::test]
    async fn test_ram_prefetch_cache_hit_and_clear_disc_cancellation() {
        let io_calls = Arc::new(AtomicU32::new(0));
        let delay_ms = Arc::new(AtomicU32::new(0));

        let reader_calls = Arc::clone(&io_calls);
        let reader_delay = Arc::clone(&delay_ms);
        let reader: SectorReaderFn = Arc::new(move |_drive, start_lba, count| {
            reader_calls.fetch_add(1, Ordering::SeqCst);
            let pause = reader_delay.load(Ordering::SeqCst);
            if pause > 0 {
                thread::sleep(Duration::from_millis(pause as u64));
            }
            let mut out = Vec::with_capacity((count as usize) * CDDA_SECTOR_BYTES);
            for i in 0..count {
                out.extend_from_slice(&deterministic_sector_bytes(start_lba + i));
            }
            Ok(out)
        });

        let server = OpticalCddaLoopbackServer::start_with_reader(reader).expect("start server");
        let disc_id = "disc-ram-test";
        let tracks = vec![
            sample_toc_track(1, 0, 30, true),
            sample_toc_track(2, 30, 30, true),
            sample_toc_track(3, 60, 130, true),
        ];
        server.register_disc_tracks(disc_id, "G:", &tracks);

        server.prefetch_track_async(disc_id, 1);
        server.prefetch_track_async(disc_id, 2);

        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            if server.is_track_cached_in_ram(disc_id, 1)
                && server.is_track_cached_in_ram(disc_id, 2)
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(server.is_track_cached_in_ram(disc_id, 1));
        assert!(server.is_track_cached_in_ram(disc_id, 2));

        io_calls.store(0, Ordering::SeqCst);
        let port = server.port();
        let res1 = tokio::task::spawn_blocking(move || {
            send_raw_http(
                port,
                "GET",
                "/optical/disc-ram-test/01.wav",
                Some("bytes=10-5000"),
            )
        })
        .await
        .expect("join blocking http");
        assert_eq!(res1.status_code, 206);
        assert_eq!(res1.body, &expected_full_wav(0, 30, 2)[10..=5000]);
        assert_eq!(io_calls.load(Ordering::SeqCst), 0);

        server.prefetch_track_async(disc_id, 3);
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline && !server.is_track_cached_in_ram(disc_id, 3) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(server.is_track_cached_in_ram(disc_id, 1));
        assert!(!server.is_track_cached_in_ram(disc_id, 2));
        assert!(server.is_track_cached_in_ram(disc_id, 3));

        server.clear_disc();
        assert!(!server.is_track_cached_in_ram(disc_id, 1));
        assert!(!server.is_track_cached_in_ram(disc_id, 3));

        delay_ms.store(15, Ordering::SeqCst);
        io_calls.store(0, Ordering::SeqCst);
        server.register_disc_tracks("disc-eject", "G:", &[sample_toc_track(1, 0, 260, true)]);
        server.prefetch_track_async("disc-eject", 1);

        let wait_start = Instant::now() + Duration::from_secs(1);
        while Instant::now() < wait_start && io_calls.load(Ordering::SeqCst) == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(server.is_drive_io_active());
        server.clear_disc();
        let calls_after_clear = io_calls.load(Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(60)).await;
        assert!(calls_after_clear < 10);
        assert!(!server.is_track_cached_in_ram("disc-eject", 1));
    }

    #[tokio::test]
    async fn test_live_stream_plus_prefetch_performs_strictly_monotonic_lba_sweep_zero_thrash() {
        let recorded_lbas: Arc<Mutex<Vec<u32>>> = Arc::new(Mutex::new(Vec::new()));
        let lbas_for_reader = Arc::clone(&recorded_lbas);

        let reader: SectorReaderFn = Arc::new(move |_drive, start_lba, count| {
            lbas_for_reader.lock().unwrap().push(start_lba);
            thread::sleep(Duration::from_millis(4));
            let mut out = Vec::with_capacity((count as usize) * CDDA_SECTOR_BYTES);
            for i in 0..count {
                out.extend_from_slice(&deterministic_sector_bytes(start_lba + i));
            }
            Ok(out)
        });

        let server = OpticalCddaLoopbackServer::start_with_reader(reader).expect("start server");
        let disc_id = "disc-no-thrash";
        let tracks = vec![
            sample_toc_track(1, 100, 104, true), // 4 bursts: LBAs 100, 126, 152, 178
            sample_toc_track(2, 204, 78, true),  // 3 bursts: LBAs 204, 230, 256
        ];
        server.register_disc_tracks(disc_id, "G:", &tracks);

        // Simulate `OpticalService::get_playable_tracks` queuing Track 1 & Track 2 prefetch
        // 1ms BEFORE `libmpv` opens its live HTTP stream on Track 1!
        server.prefetch_track_async(disc_id, 1);
        server.prefetch_track_async(disc_id, 2);

        let port = server.port();
        let live_res = tokio::task::spawn_blocking(move || {
            send_raw_http(port, "GET", "/optical/disc-no-thrash/01.wav", None)
        })
        .await
        .expect("live HTTP GET");

        assert_eq!(live_res.status_code, 200);
        assert_eq!(live_res.body, expected_full_wav(100, 104, 2));

        // Wait for Track 2 background lookahead sweep to finish as well.
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline && !server.is_track_cached_in_ram(disc_id, 2) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(server.is_track_cached_in_ram(disc_id, 1));
        assert!(server.is_track_cached_in_ram(disc_id, 2));

        // CRITICAL ANTI-JITTER PROOF:
        // Every single physical read LBA must be strictly monotonically increasing
        // (`[100, 126, 152, 178, 204, 230, 256]` — ZERO duplicate reads and ZERO backward laser seeks!).
        let lbas = recorded_lbas.lock().unwrap().clone();
        assert_eq!(lbas, vec![100, 126, 152, 178, 204, 230, 256]);
    }

    #[test]
    fn test_oversized_http_headers_rejected_with_431() {
        let reader: SectorReaderFn = Arc::new(|_drive, _start_lba, count| {
            Ok(vec![0u8; (count as usize) * CDDA_SECTOR_BYTES])
        });
        let server = OpticalCddaLoopbackServer::start_with_reader(reader).expect("start server");

        let mut stream =
            TcpStream::connect(("127.0.0.1", server.port())).expect("connect CD-DA loopback");
        stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .expect("set read timeout");

        let prefix = "GET /optical/disc/01.wav HTTP/1.1\r\nX-Pad: ";
        let mut oversized_req = String::with_capacity(MAX_HTTP_HEADER_BYTES);
        oversized_req.push_str(prefix);
        oversized_req.push_str(&"a".repeat(MAX_HTTP_HEADER_BYTES.saturating_sub(prefix.len())));
        let _ = stream.write_all(oversized_req.as_bytes());
        let _ = stream.flush();

        let mut raw = Vec::new();
        let mut chunk = [0u8; 512];
        while let Ok(n) = stream.read(&mut chunk) {
            if n == 0 {
                break;
            }
            raw.extend_from_slice(&chunk[..n]);
        }
        let resp_text = String::from_utf8_lossy(&raw);
        assert!(
            resp_text.starts_with("HTTP/1.1 431"),
            "expected HTTP 431 for oversized headers, got: {resp_text}"
        );
    }
}
