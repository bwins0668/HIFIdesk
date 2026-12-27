//! 64 MiB RAM Lock-Friendly Chunked SPSC Audio Ring Buffer for Android DAP (4GB RAM Budget).
//!
//! Design guarantees:
//! - REDLINE #0 (Zero EQ / Zero Coloration): Pure byte-level FIFO; never alters a single audio bit.
//! - REDLINE #2 (4GB RAM): Defaults to `64 MiB` with supported tiers `16 / 32 / 64 / 128 MiB`,
//!   zero TCP loopback overhead, lazy 1 MiB chunk growth so idle RAM is 0 bytes, and
//!   `on_trim_memory(level)` which preserves full 64 MiB + preload on screen-off
//!   `TRIM_MEMORY_UI_HIDDEN (20)` during active playback, and under real foreground memory pressure
//!   (`10..=15`) drops lookahead buffers (separate lock) and lowers the active ring cap to `16 MiB`
//!   atomically with ZERO unread audio data loss and without EVER blocking the real-time audio pull
//!   path.
//! - Supports exact byte-offset `RingSegmentBoundary` markers for 0-sample gapless track stitching
//!   and Red Book `.cue` `INDEX 00 -> INDEX 01` continuous metadata handoff without clearing the ring.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::Mutex;

/// Bytes in 1 MiB.
pub const BYTES_PER_MIB: usize = 1024 * 1024;

/// Default maximum ring buffer capacity in MiB (tuned for 4GB RAM Android DAP).
pub const DEFAULT_RING_CAPACITY_MB: u32 = 64;

/// Shrunk active ring buffer cap in MiB applied under Android memory pressure.
pub const TRIMMED_RING_CAPACITY_MB: u32 = 16;

/// Supported user-configurable ring buffer tiers in MiB.
pub const SUPPORTED_RING_TIERS_MB: [u32; 4] = [16, 32, 64, 128];

/// Fixed chunk granularity (1 MiB) eliminating monolithic reallocations and `16 MiB` memcpy pauses.
const CHUNK_SIZE: usize = BYTES_PER_MIB;

/// Sentinel stored in `pending_trim_cap` when no lazy shrink is pending.
const NO_PENDING_TRIM: usize = usize::MAX;

/// Max excess chunks retired to the stack per RT `pull` without allocating a temporary `Vec`.
const RT_DROP_STACK_SLOTS: usize = 8;

/// Android `ComponentCallbacks2` trim memory constants.
pub const TRIM_MEMORY_RUNNING_MODERATE: i32 = 5;
pub const TRIM_MEMORY_RUNNING_LOW: i32 = 10;
pub const TRIM_MEMORY_RUNNING_CRITICAL: i32 = 15;
pub const TRIM_MEMORY_UI_HIDDEN: i32 = 20;
pub const TRIM_MEMORY_BACKGROUND: i32 = 40;
pub const TRIM_MEMORY_MODERATE: i32 = 60;
pub const TRIM_MEMORY_COMPLETE: i32 = 80;

/// Normalize any requested ring buffer size (in MiB) to the nearest supported tier
/// (`16`, `32`, `64`, or `128 MiB`), defaulting to `64 MiB` when `mb == 0`.
pub fn normalize_ring_capacity_mb(mb: u32) -> u32 {
    if mb == 0 {
        return DEFAULT_RING_CAPACITY_MB;
    }
    if mb <= 24 {
        16
    } else if mb <= 48 {
        32
    } else if mb <= 96 {
        64
    } else {
        128
    }
}

/// Exact byte-offset transition marker embedded in the ring buffer timeline so the urgent
/// audio consumer thread can detect gapless track stitches or seamless `.cue` track handoffs
/// at the exact sample boundary without stopping or resetting the hardware DAC clock.
#[derive(Debug, Clone, PartialEq)]
pub struct RingSegmentBoundary {
    /// Absolute stream byte offset (`total_written` at insertion time) where the new segment begins.
    pub byte_offset: u64,
    /// Queue index of the new track.
    pub track_index: usize,
    /// Track ID of the new track.
    pub track_id: String,
    /// Output sample rate (Hz) of the segment.
    pub sample_rate: u32,
    /// Container bit depth (16 / 24 / 32).
    pub bit_depth: u16,
    /// Channel count.
    pub channels: u16,
    /// Bytes per interleaved output frame (`channels * bytes_per_sample`).
    pub bytes_per_frame: usize,
    /// Absolute stream position in seconds at `byte_offset` (e.g. `dec_pos` at Red Book `.cue` `INDEX 00` pre-gap start).
    pub start_secs: f64,
    /// Authoritative Red Book `.cue` `INDEX 01` track start offset in seconds (`track.start_secs.max(0.0)`),
    /// kept distinct from `start_secs` so seamless `INDEX 00 -> INDEX 01` pre-gap transitions never shift
    /// elapsed time or seek targets.
    pub cue_index01_secs: f64,
    /// Track end offset in seconds if bounded.
    pub end_secs: Option<f64>,
    /// True if this boundary is a Red Book `.cue` seamless metadata-only handoff.
    pub is_cue_seamless: bool,
}

/// Optional lookahead preload buffer for the upcoming track in RAM.
/// Automatically dropped under real memory pressure (`5..=15`, `>= 40`) or idle `UI_HIDDEN (20)`,
/// and preserved during active screen-off playback (`TRIM_MEMORY_UI_HIDDEN` while playing).
#[derive(Debug, Clone)]
pub struct PreloadedLookahead {
    pub track_id: String,
    pub file_path: String,
    pub bytes: Vec<u8>,
}

/// Snapshot telemetry for UI SignalPath display and memory diagnostics.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RingBufferStats {
    pub buffered_bytes: usize,
    pub allocated_bytes: usize,
    pub max_capacity_bytes: usize,
    pub preload_bytes: usize,
    pub total_written: u64,
    pub total_read: u64,
    pub trimmed: bool,
    pub underrun_count: u64,
}

/// Summary returned by `AudioRingBuffer::on_trim_memory`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RingTrimReport {
    pub level: i32,
    pub dropped_preload_bytes: usize,
    pub previous_allocated_bytes: usize,
    pub new_allocated_bytes: usize,
    pub new_max_capacity_bytes: usize,
    pub active_trimmed: bool,
}

/// Zero-heap `Copy` summary of the latest audible `RingSegmentBoundary` crossed during a `-19`
/// real-time audio pull so `AudioEngineCoordinator::pull_audio_bytes` updates lock-free segment
/// atomics without allocating a `Vec` or cloning/dropping `String` on the urgent audio thread.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RtCrossedBoundaryPod {
    pub byte_offset: u64,
    pub track_index: usize,
    pub sample_rate: u32,
    pub bit_depth: u16,
    pub channels: u16,
    pub bytes_per_frame: usize,
    pub start_secs: f64,
    pub cue_index01_secs: f64,
    pub end_secs: Option<f64>,
    pub is_cue_seamless: bool,
}

impl RtCrossedBoundaryPod {
    #[inline]
    pub fn from_boundary(b: &RingSegmentBoundary) -> Self {
        Self {
            byte_offset: b.byte_offset,
            track_index: b.track_index,
            sample_rate: b.sample_rate,
            bit_depth: b.bit_depth,
            channels: b.channels,
            bytes_per_frame: b.bytes_per_frame,
            start_secs: b.start_secs,
            cue_index01_secs: b.cue_index01_secs,
            end_secs: b.end_secs,
            is_cue_seamless: b.is_cue_seamless,
        }
    }
}

const INITIAL_CHUNKS_RING_CAP: usize = 128;
const INITIAL_BOUNDARY_QUEUE_CAP: usize = 32;
const INITIAL_RETIRED_CHUNKS_CAP: usize = 128;

struct RingInner {
    chunks: VecDeque<Box<[u8]>>,
    read_pos: usize,
    len: usize,
    max_capacity: usize,
    configured_capacity: usize,
    total_written: u64,
    total_read: u64,
    boundaries: VecDeque<RingSegmentBoundary>,
    committed_boundaries: VecDeque<RingSegmentBoundary>,
    retired_chunks: Vec<Box<[u8]>>,
}

#[inline]
fn alloc_chunk() -> Box<[u8]> {
    vec![0u8; CHUNK_SIZE].into_boxed_slice()
}

#[inline]
fn chunks_for_bytes(bytes: usize) -> usize {
    if bytes == 0 {
        0
    } else {
        (bytes + CHUNK_SIZE - 1) / CHUNK_SIZE
    }
}

impl RingInner {
    fn new(configured_capacity: usize) -> Self {
        Self {
            chunks: VecDeque::with_capacity(INITIAL_CHUNKS_RING_CAP),
            read_pos: 0,
            len: 0,
            max_capacity: configured_capacity,
            configured_capacity,
            total_written: 0,
            total_read: 0,
            boundaries: VecDeque::with_capacity(INITIAL_BOUNDARY_QUEUE_CAP),
            committed_boundaries: VecDeque::with_capacity(INITIAL_BOUNDARY_QUEUE_CAP),
            retired_chunks: Vec::with_capacity(INITIAL_RETIRED_CHUNKS_CAP),
        }
    }

    #[inline]
    fn allocated_bytes(&self) -> usize {
        self.chunks.len().saturating_mul(CHUNK_SIZE)
    }

    #[inline]
    fn write_pos(&self) -> usize {
        let cap = self.allocated_bytes();
        if cap == 0 {
            0
        } else {
            (self.read_pos + self.len) % cap
        }
    }

    /// Rotate `chunks` so the unread head starts inside `chunks[0]` (`read_pos < CHUNK_SIZE`).
    /// Pure pointer rotation in O(chunks), ZERO audio byte copy.
    #[inline]
    fn normalize_head_chunk(&mut self) {
        if self.chunks.is_empty() {
            self.read_pos = 0;
            self.len = 0;
            return;
        }
        if self.len == 0 {
            self.read_pos = 0;
            return;
        }
        let head_chunk = self.read_pos / CHUNK_SIZE;
        if head_chunk > 0 {
            self.chunks.rotate_left(head_chunk);
            self.read_pos %= CHUNK_SIZE;
        }
    }

    /// Non-destructively detach ONLY empty spare chunks above `max(target_cap, unread_needed)`
    /// WITHOUT EVER dropping or discarding a single unread decoded audio byte.
    /// Returns detached `Box<[u8]>` chunks so the caller drops them strictly OUTSIDE any lock.
    fn detach_spare_chunks_to(&mut self, target_cap: usize) -> Vec<Box<[u8]>> {
        if self.chunks.is_empty() {
            self.read_pos = 0;
            self.len = 0;
            return Vec::new();
        }
        // Normalize so oldest unread bytes begin in `chunks[0][read_pos..]` in O(chunks), ZERO byte copy.
        self.normalize_head_chunk();

        let target_chunks = target_cap / CHUNK_SIZE;
        let min_unread_chunks = if self.len == 0 {
            0
        } else {
            // Note: if `read_pos + len > allocated_bytes()` (wrapped back into `chunks[0][..w]`),
            // `chunks_for_bytes(read_pos + len)` exceeds `self.chunks.len()`, so ZERO chunks are
            // popped and wrapped unread bytes remain 100% intact.
            chunks_for_bytes(self.read_pos.saturating_add(self.len))
        };
        let keep_chunks = target_chunks.max(min_unread_chunks);
        if self.chunks.len() <= keep_chunks {
            return Vec::new();
        }

        let mut detached = Vec::with_capacity(self.chunks.len() - keep_chunks);
        while self.chunks.len() > keep_chunks {
            if let Some(ch) = self.chunks.pop_back() {
                detached.push(ch);
            }
        }
        if self.chunks.is_empty() {
            self.read_pos = 0;
            self.len = 0;
        }
        detached
    }

    /// Ensure at least enough chunks exist for `needed_total` bytes (bounded by `max_capacity`),
    /// drawing exclusively from caller pre-allocated `prealloc` (ZERO heap allocation under lock).
    /// Returns `true` if storage grew to cover `needed_total`, or `false` if more pre-allocated
    /// chunks are needed outside the lock.
    fn attach_chunks_for(
        &mut self,
        needed_total: usize,
        prealloc: &mut Vec<Box<[u8]>>,
    ) -> bool {
        let target_bytes = needed_total.min(self.max_capacity);
        let cur_cap = self.allocated_bytes();
        if target_bytes <= cur_cap {
            return true;
        }
        let max_chunks = self.max_capacity / CHUNK_SIZE;
        if self.chunks.len() >= max_chunks {
            return true;
        }

        self.normalize_head_chunk();

        let cur_cap = self.allocated_bytes();
        let is_wrapped = self.len > 0 && self.read_pos + self.len > cur_cap;
        let needed_chunks = chunks_for_bytes(
            if is_wrapped {
                // Unwrapping appends one chunk at the tail to hold `chunks[0][..wrapped_prefix]`.
                self.read_pos + self.len + target_bytes.saturating_sub(self.len)
            } else {
                self.read_pos + target_bytes
            }
            .min(self.max_capacity.saturating_add(CHUNK_SIZE)),
        )
        .min(max_chunks);

        if is_wrapped {
            let Some(mut unwrap_chunk) = prealloc.pop() else {
                return false;
            };
            // Proof: after `normalize_head_chunk`, `read_pos < CHUNK_SIZE` and `len <= cur_cap`,
            // so `wrapped_prefix = (read_pos + len) - cur_cap <= read_pos < CHUNK_SIZE`.
            let wrapped_prefix = (self.read_pos + self.len) - cur_cap;
            unwrap_chunk[..wrapped_prefix].copy_from_slice(&self.chunks[0][..wrapped_prefix]);
            self.chunks.push_back(unwrap_chunk);
        }

        while self.chunks.len() < needed_chunks {
            let Some(chunk) = prealloc.pop() else {
                return false;
            };
            self.chunks.push_back(chunk);
        }
        true
    }

    fn push_from_slice(
        &mut self,
        data: &[u8],
        prealloc: &mut Vec<Box<[u8]>>,
    ) -> (usize, bool) {
        if data.is_empty() || self.max_capacity == 0 {
            return (0, true);
        }
        let free_logical = self.max_capacity.saturating_sub(self.len);
        if free_logical == 0 {
            return (0, true);
        }

        let to_write = data.len().min(free_logical);
        let ready = self.attach_chunks_for(self.len + to_write, prealloc);

        let cap = self.allocated_bytes();
        if cap == 0 {
            return (0, ready);
        }
        let actual = to_write.min(cap.saturating_sub(self.len));
        if actual == 0 {
            return (0, ready);
        }

        let mut remaining = actual;
        let mut src_off = 0usize;
        let mut wpos = self.write_pos();
        while remaining > 0 {
            let chunk_idx = wpos / CHUNK_SIZE;
            let in_chunk = wpos % CHUNK_SIZE;
            let take = remaining.min(CHUNK_SIZE - in_chunk);
            self.chunks[chunk_idx][in_chunk..in_chunk + take]
                .copy_from_slice(&data[src_off..src_off + take]);
            src_off += take;
            remaining -= take;
            wpos += take;
            if wpos == cap {
                wpos = 0;
            }
        }

        self.len += actual;
        self.total_written = self.total_written.saturating_add(actual as u64);
        (actual, ready)
    }

    fn pull_slice(
        &mut self,
        out: &mut [u8],
        crossed_out: Option<&mut Vec<RingSegmentBoundary>>,
        rt_drop_slots: &mut [Option<Box<[u8]>>; RT_DROP_STACK_SLOTS],
        rt_drop_count: &mut usize,
    ) -> usize {
        if out.is_empty() || self.len == 0 || self.chunks.is_empty() {
            return 0;
        }

        let cap = self.allocated_bytes();
        let to_read = out.len().min(self.len);
        let mut remaining = to_read;
        let mut dst_off = 0usize;
        let mut rpos = self.read_pos;
        while remaining > 0 {
            let chunk_idx = rpos / CHUNK_SIZE;
            let in_chunk = rpos % CHUNK_SIZE;
            let take = remaining.min(CHUNK_SIZE - in_chunk);
            out[dst_off..dst_off + take]
                .copy_from_slice(&self.chunks[chunk_idx][in_chunk..in_chunk + take]);
            dst_off += take;
            remaining -= take;
            rpos += take;
            if rpos == cap {
                rpos = 0;
            }
        }

        self.read_pos = rpos;
        self.len -= to_read;
        self.total_read = self.total_read.saturating_add(to_read as u64);

        if self.len == 0 {
            self.read_pos = 0;
        }

        // If `on_trim_memory` lowered `max_capacity` while the RT path was active, opportunistically
        // detach fully consumed empty chunks onto the caller's stack array for lock-free drop
        // outside the mutex — ZERO heap allocation, ZERO unread byte loss, wrap-safe via O(chunks)
        // head pointer rotation.
        if self.allocated_bytes() > self.max_capacity {
            if self.len > 0 && self.read_pos >= CHUNK_SIZE {
                self.normalize_head_chunk();
            }
            while self.allocated_bytes() > self.max_capacity
                && *rt_drop_count < RT_DROP_STACK_SLOTS
            {
                let cur_alloc = self.allocated_bytes();
                if self.read_pos.saturating_add(self.len)
                    <= cur_alloc.saturating_sub(CHUNK_SIZE)
                {
                    if let Some(empty_chunk) = self.chunks.pop_back() {
                        rt_drop_slots[*rt_drop_count] = Some(empty_chunk);
                        *rt_drop_count += 1;
                    } else {
                        break;
                    }
                } else {
                    break;
                }
            }
        }

        if !self.boundaries.is_empty() {
            let cursor = self.total_read;
            if let Some(crossed) = crossed_out {
                while let Some(front) = self.boundaries.front() {
                    if front.byte_offset <= cursor {
                        if let Some(b) = self.boundaries.pop_front() {
                            crossed.push(b);
                        }
                    } else {
                        break;
                    }
                }
            } else {
                while let Some(front) = self.boundaries.front() {
                    if front.byte_offset <= cursor {
                        self.boundaries.pop_front();
                    } else {
                        break;
                    }
                }
            }
        }

        to_read
    }

    /// Zero-allocation, zero-`free()` real-time `-19` pull:
    /// - Copies unread bytes directly into `out`.
    /// - Retires any consumed excess chunks after `on_trim_memory` into pre-reserved
    ///   `self.retired_chunks` so OS `free()` / `munmap()` executes strictly off-thread on
    ///   `hires-audio-loader` / `hires-audio-feeder`.
    /// - Crosses `RingSegmentBoundary` markers strictly against the audible DAC cursor
    ///   (`self.total_read.saturating_sub(hardware_latency_bytes)`) so UI track metadata never
    ///   flips prematurely ahead of `AudioTrack` hardware pipeline latency, moving crossed
    ///   boundaries into pre-reserved `self.committed_boundaries` with zero heap allocation.
    fn pull_slice_rt_audible(
        &mut self,
        out: &mut [u8],
        hardware_latency_bytes: u64,
    ) -> (usize, Option<RtCrossedBoundaryPod>, usize) {
        if out.is_empty() || self.len == 0 || self.chunks.is_empty() {
            return (0, None, 0);
        }

        let cap = self.allocated_bytes();
        let to_read = out.len().min(self.len);
        let mut remaining = to_read;
        let mut dst_off = 0usize;
        let mut rpos = self.read_pos;
        while remaining > 0 {
            let chunk_idx = rpos / CHUNK_SIZE;
            let in_chunk = rpos % CHUNK_SIZE;
            let take = remaining.min(CHUNK_SIZE - in_chunk);
            out[dst_off..dst_off + take]
                .copy_from_slice(&self.chunks[chunk_idx][in_chunk..in_chunk + take]);
            dst_off += take;
            remaining -= take;
            rpos += take;
            if rpos == cap {
                rpos = 0;
            }
        }

        self.read_pos = rpos;
        self.len -= to_read;
        self.total_read = self.total_read.saturating_add(to_read as u64);

        if self.len == 0 {
            self.read_pos = 0;
        }

        if self.allocated_bytes() > self.max_capacity {
            if self.len > 0 && self.read_pos >= CHUNK_SIZE {
                self.normalize_head_chunk();
            }
            while self.allocated_bytes() > self.max_capacity
                && self.retired_chunks.len() < self.retired_chunks.capacity()
            {
                let cur_alloc = self.allocated_bytes();
                if self.read_pos.saturating_add(self.len)
                    <= cur_alloc.saturating_sub(CHUNK_SIZE)
                {
                    if let Some(empty_chunk) = self.chunks.pop_back() {
                        self.retired_chunks.push(empty_chunk);
                    } else {
                        break;
                    }
                } else {
                    break;
                }
            }
        }

        let audible_cursor = self.total_read.saturating_sub(hardware_latency_bytes);
        let (latest_pod, crossed_count) = self.commit_boundaries_up_to_cursor_rt(audible_cursor);
        (to_read, latest_pod, crossed_count)
    }

    #[inline]
    fn commit_boundaries_up_to_cursor_rt(
        &mut self,
        audible_cursor: u64,
    ) -> (Option<RtCrossedBoundaryPod>, usize) {
        let mut latest_pod: Option<RtCrossedBoundaryPod> = None;
        let mut crossed_count = 0usize;
        while let Some(front) = self.boundaries.front() {
            if front.byte_offset <= audible_cursor {
                if self.committed_boundaries.len() >= self.committed_boundaries.capacity() {
                    // Never reallocate or drop String on the -19 thread; leave remaining boundaries
                    // for the next pull once hires-audio-loader drains committed_boundaries.
                    break;
                }
                if let Some(b) = self.boundaries.pop_front() {
                    latest_pod = Some(RtCrossedBoundaryPod::from_boundary(&b));
                    self.committed_boundaries.push_back(b);
                    crossed_count += 1;
                }
            } else {
                break;
            }
        }
        (latest_pod, crossed_count)
    }
}

/// Thread-safe, low-contention chunked SPSC audio RAM ring buffer with atomic head/tail mirrors.
///
/// Key real-time guarantees:
/// - `preload` lives behind its own independent `Mutex` so `on_trim_memory` drops lookahead caches
///   without touching the audio ring path at all.
/// - `on_trim_memory` lowers `max_capacity_bytes` and `pending_trim_cap` atomically and never blocks
///   on the RT pull mutex (`try_lock` only). When contended, the shrink runs lazily outside the RT
///   consumer lock. Even when uncontended, shrinking is O(chunks) pointer detachment with ZERO
///   `16 MiB` allocation and ZERO `16 MiB` memcpy, freeing detached chunks strictly outside the lock.
/// - `head` (`total_read`) and `tail` (`total_written`) are mirrored via `Release`/`Acquire` atomics
///   for lock-free SPSC telemetry and backpressure checks.
pub struct AudioRingBuffer {
    inner: Mutex<RingInner>,
    preload: Mutex<Option<PreloadedLookahead>>,
    buffered_bytes: AtomicUsize,
    allocated_bytes: AtomicUsize,
    max_capacity_bytes: AtomicUsize,
    configured_capacity_bytes: AtomicUsize,
    pending_trim_cap: AtomicUsize,
    pending_boundaries: AtomicUsize,
    committed_boundaries_count: AtomicUsize,
    retired_chunks_count: AtomicUsize,
    preload_bytes: AtomicUsize,
    total_written: AtomicU64,
    total_read: AtomicU64,
    underrun_count: AtomicU64,
    trimmed: AtomicBool,
    pull_in_flight: AtomicBool,
}

impl Default for AudioRingBuffer {
    fn default() -> Self {
        Self::new(DEFAULT_RING_CAPACITY_MB)
    }
}

impl AudioRingBuffer {
    /// Create a new audio ring buffer configured to `capacity_mb` (snapped to `16/32/64/128 MiB`,
    /// defaulting to `64 MiB`). Backing memory is allocated lazily on first write in 1 MiB chunks.
    pub fn new(capacity_mb: u32) -> Self {
        let tier_mb = normalize_ring_capacity_mb(capacity_mb);
        let cap_bytes = (tier_mb as usize) * BYTES_PER_MIB;
        Self {
            inner: Mutex::new(RingInner::new(cap_bytes)),
            preload: Mutex::new(None),
            buffered_bytes: AtomicUsize::new(0),
            allocated_bytes: AtomicUsize::new(0),
            max_capacity_bytes: AtomicUsize::new(cap_bytes),
            configured_capacity_bytes: AtomicUsize::new(cap_bytes),
            pending_trim_cap: AtomicUsize::new(NO_PENDING_TRIM),
            pending_boundaries: AtomicUsize::new(0),
            committed_boundaries_count: AtomicUsize::new(0),
            retired_chunks_count: AtomicUsize::new(0),
            preload_bytes: AtomicUsize::new(0),
            total_written: AtomicU64::new(0),
            total_read: AtomicU64::new(0),
            underrun_count: AtomicU64::new(0),
            trimmed: AtomicBool::new(false),
            pull_in_flight: AtomicBool::new(false),
        }
    }

    #[inline]
    fn sync_ring_atomics(&self, guard: &RingInner) {
        self.buffered_bytes.store(guard.len, Ordering::Release);
        self.allocated_bytes
            .store(guard.allocated_bytes(), Ordering::Release);
        // Never overwrite a concurrently lowered atomic trim cap with a stale larger `guard.max_capacity`.
        // Callers that intentionally raise capacity (`set_capacity_mb`, `restore_after_trim`) store
        // `max_capacity_bytes` explicitly before syncing.
        self.max_capacity_bytes
            .fetch_min(guard.max_capacity, Ordering::AcqRel);
        self.pending_boundaries
            .store(guard.boundaries.len(), Ordering::Release);
        self.committed_boundaries_count
            .store(guard.committed_boundaries.len(), Ordering::Release);
        self.retired_chunks_count
            .store(guard.retired_chunks.len(), Ordering::Release);
        self.total_written
            .store(guard.total_written, Ordering::Release);
        self.total_read.store(guard.total_read, Ordering::Release);
    }

    #[inline]
    fn apply_pending_trim_locked(&self, guard: &mut RingInner) -> Vec<Box<[u8]>> {
        let pending = self.pending_trim_cap.swap(NO_PENDING_TRIM, Ordering::AcqRel);
        if pending == NO_PENDING_TRIM {
            return Vec::new();
        }
        let eff_max = if self.trimmed.load(Ordering::Acquire) {
            let trim_cap = (TRIMMED_RING_CAPACITY_MB as usize) * BYTES_PER_MIB;
            let atomic_cap = self.max_capacity_bytes.load(Ordering::Acquire);
            guard
                .max_capacity
                .min(guard.configured_capacity.min(trim_cap))
                .min(atomic_cap)
        } else {
            guard.max_capacity
        };
        guard.max_capacity = eff_max;

        let target = if pending == 0 && guard.len > 0 {
            // Producer pushed between idle check and lock acquisition; preserve live audio up to `eff_max`.
            eff_max
        } else {
            pending.min(eff_max)
        };
        // ZERO AUDIO DATA LOSS: never pop or discard unread decoded audio bytes sitting in
        // `guard.chunks`. Only detach empty/spare chunks above unread data; future `push()` calls
        // are capped by `guard.max_capacity` so the consumer drains naturally to `<= 16 MiB`.
        guard.detach_spare_chunks_to(target)
    }

    /// Returns `true` if a non-blocking `on_trim_memory` call queued a lazy shrink awaiting execution
    /// outside the RT consumer lock.
    #[inline]
    pub fn has_pending_trim(&self) -> bool {
        self.pending_trim_cap.load(Ordering::Acquire) != NO_PENDING_TRIM
    }

    /// Execute any deferred shrink queued by `on_trim_memory`, freeing detached chunks strictly
    /// outside the ring lock. Returns bytes freed.
    pub fn apply_pending_trim(&self) -> usize {
        if !self.has_pending_trim() {
            return 0;
        }
        let detached = {
            let mut guard = self
                .inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let detached = self.apply_pending_trim_locked(&mut guard);
            self.sync_ring_atomics(&guard);
            detached
        };
        let freed = detached.len().saturating_mul(CHUNK_SIZE);
        drop(detached);
        freed
    }

    /// Update configured capacity tier (`16 / 32 / 64 / 128 MiB`).
    /// Returns the normalized tier in MiB. If currently memory-trimmed, active cap stays <= 16 MiB
    /// until `restore_after_trim()` is explicitly called (or a new smaller tier is requested).
    pub fn set_capacity_mb(&self, capacity_mb: u32) -> u32 {
        let tier_mb = normalize_ring_capacity_mb(capacity_mb);
        let configured_bytes = (tier_mb as usize) * BYTES_PER_MIB;
        self.configured_capacity_bytes
            .store(configured_bytes, Ordering::Release);
        let trimmed_cap = (TRIMMED_RING_CAPACITY_MB as usize) * BYTES_PER_MIB;

        let detached = {
            let mut guard = self
                .inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let is_trimmed = self.trimmed.load(Ordering::Acquire);
            let effective_cap = if is_trimmed {
                configured_bytes.min(trimmed_cap)
            } else {
                configured_bytes
            };
            guard.configured_capacity = configured_bytes;
            guard.max_capacity = effective_cap;
            let mut detached = self.apply_pending_trim_locked(&mut guard);
            let target_cap = guard.max_capacity;
            if guard.allocated_bytes() > target_cap {
                detached.extend(guard.detach_spare_chunks_to(target_cap));
            }
            self.max_capacity_bytes
                .store(guard.max_capacity, Ordering::Release);
            if self.trimmed.load(Ordering::Acquire) {
                let capped = guard.max_capacity.min(configured_bytes.min(trimmed_cap));
                guard.max_capacity = capped;
                self.max_capacity_bytes.fetch_min(capped, Ordering::AcqRel);
            }
            self.sync_ring_atomics(&guard);
            detached
        };
        drop(detached);
        tier_mb
    }

    /// Push decoded audio bytes into the ring buffer. Returns the number of bytes actually accepted
    /// (`0` when full). Any chunk allocation and lazy trim deallocation occur strictly OUTSIDE the
    /// ring mutex.
    pub fn push(&self, data: &[u8]) -> usize {
        if data.is_empty() {
            return 0;
        }
        let mut prealloc: Vec<Box<[u8]>> = Vec::new();
        let mut total_pushed = 0usize;

        while total_pushed < data.len() {
            let slice = &data[total_pushed..];
            // Pre-allocate up to required chunks outside the lock using lock-free atomic estimates.
            let max_cap = self.max_capacity_bytes.load(Ordering::Acquire);
            let cur_len = self.buffered_bytes.load(Ordering::Acquire);
            let cur_alloc = self.allocated_bytes.load(Ordering::Acquire);
            let free_logical = max_cap.saturating_sub(cur_len);
            if free_logical == 0 {
                break;
            }
            let want_total = cur_len.saturating_add(slice.len().min(free_logical)).min(max_cap);
            if want_total > cur_alloc && cur_alloc < max_cap {
                let extra_chunks = chunks_for_bytes(want_total.saturating_sub(cur_alloc))
                    .min((max_cap - cur_alloc) / CHUNK_SIZE);
                while prealloc.len() < extra_chunks {
                    prealloc.push(alloc_chunk());
                }
            }

            let (written, ready, detached) = {
                let mut guard = self
                    .inner
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                let mut detached = self.apply_pending_trim_locked(&mut guard);
                let target_cap = guard.max_capacity;
                if guard.allocated_bytes() > target_cap {
                    detached.extend(guard.detach_spare_chunks_to(target_cap));
                }
                let (written, ready) = guard.push_from_slice(slice, &mut prealloc);
                if !guard.retired_chunks.is_empty() {
                    detached.extend(guard.retired_chunks.drain(..));
                }
                self.sync_ring_atomics(&guard);
                (written, ready, detached)
            };
            // Drop any lazily trimmed chunks outside the lock.
            drop(detached);

            total_pushed += written;
            if written == 0 && ready {
                break;
            }
            if !ready {
                // Grow prealloc pool by at least 1 chunk outside the lock and retry.
                prealloc.push(alloc_chunk());
            }
        }
        // Any unused pre-allocated chunks drop outside the lock.
        drop(prealloc);
        total_pushed
    }

    /// Push a gapless or `.cue` segment boundary anchored at the exact current write cursor
    /// (`total_written`).
    pub fn push_boundary(&self, mut boundary: RingSegmentBoundary) -> u64 {
        let (offset, retired) = {
            let mut guard = self
                .inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if guard.boundaries.capacity().saturating_sub(guard.boundaries.len()) < 4 {
                guard.boundaries.reserve(INITIAL_BOUNDARY_QUEUE_CAP);
            }
            if guard
                .committed_boundaries
                .capacity()
                .saturating_sub(guard.committed_boundaries.len())
                < 8
            {
                guard
                    .committed_boundaries
                    .reserve(INITIAL_BOUNDARY_QUEUE_CAP);
            }
            let offset = guard.total_written;
            boundary.byte_offset = offset;
            guard.boundaries.push_back(boundary);
            let retired: Vec<Box<[u8]>> = if guard.retired_chunks.is_empty() {
                Vec::new()
            } else {
                guard.retired_chunks.drain(..).collect()
            };
            self.sync_ring_atomics(&guard);
            (offset, retired)
        };
        drop(retired);
        offset
    }

    /// Zero-allocation, zero-`free()` real-time `-19` pull with hardware pipeline latency
    /// compensation for audible `RingSegmentBoundary` crossing.
    pub fn pull_rt_audible(
        &self,
        out: &mut [u8],
        hardware_latency_bytes: u64,
    ) -> (usize, Option<RtCrossedBoundaryPod>, usize) {
        if out.is_empty() {
            return (0, None, 0);
        }
        struct PullFlightGuard<'a>(&'a AtomicBool);
        impl Drop for PullFlightGuard<'_> {
            fn drop(&mut self) {
                self.0.store(false, Ordering::Release);
            }
        }
        self.pull_in_flight.store(true, Ordering::Release);
        let _flight = PullFlightGuard(&self.pull_in_flight);

        let res = {
            let mut guard = self
                .inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if self.trimmed.load(Ordering::Acquire) {
                let atomic_max = self.max_capacity_bytes.load(Ordering::Acquire);
                if atomic_max < guard.max_capacity {
                    guard.max_capacity = atomic_max;
                }
            }
            let res = guard.pull_slice_rt_audible(out, hardware_latency_bytes);
            self.sync_ring_atomics(&guard);
            res
        };
        if res.0 == 0 {
            self.underrun_count.fetch_add(1, Ordering::Relaxed);
        }
        res
    }

    /// Zero-allocation real-time commit of any pending `RingSegmentBoundary` markers whose
    /// `byte_offset <= audible_cursor` (used while hardware pipeline latency drains during EOS or
    /// sample-rate switch wire-silence fill).
    pub fn commit_audible_boundaries_up_to_rt(
        &self,
        audible_cursor: u64,
    ) -> (Option<RtCrossedBoundaryPod>, usize) {
        if self.pending_boundaries.load(Ordering::Acquire) == 0 {
            return (None, 0);
        }
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let res = guard.commit_boundaries_up_to_cursor_rt(audible_cursor);
        if res.1 > 0 {
            self.sync_ring_atomics(&guard);
        }
        res
    }

    /// Return `true` if crossed audible boundaries are waiting for `hires-audio-loader` to drain.
    #[inline]
    pub fn has_committed_boundaries(&self) -> bool {
        self.committed_boundaries_count.load(Ordering::Acquire) > 0
    }

    /// Return `true` if excess chunks retired by the RT path are waiting for off-thread deallocation.
    #[inline]
    pub fn has_retired_chunks(&self) -> bool {
        self.retired_chunks_count.load(Ordering::Acquire) > 0
    }

    /// Drain crossed audible `RingSegmentBoundary` markers into caller-owned `out` on the
    /// background loader thread, simultaneously reaping any RT-retired chunks outside the ring lock.
    pub fn drain_committed_boundaries(&self, out: &mut Vec<RingSegmentBoundary>) -> usize {
        let (drained_count, retired) = {
            let mut guard = self
                .inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let count = guard.committed_boundaries.len();
            out.extend(guard.committed_boundaries.drain(..));
            let cap = guard.committed_boundaries.capacity();
            if cap < INITIAL_BOUNDARY_QUEUE_CAP {
                guard
                    .committed_boundaries
                    .reserve(INITIAL_BOUNDARY_QUEUE_CAP - cap);
            }
            let retired: Vec<Box<[u8]>> = if guard.retired_chunks.is_empty() {
                Vec::new()
            } else {
                guard.retired_chunks.drain(..).collect()
            };
            self.sync_ring_atomics(&guard);
            (count, retired)
        };
        drop(retired);
        drained_count
    }

    /// Reap and deallocate any RT-retired `1 MiB` chunks strictly off the `-19` thread and
    /// strictly outside the ring mutex. Returns bytes freed.
    pub fn reap_retired_chunks(&self) -> usize {
        if self.retired_chunks_count.load(Ordering::Acquire) == 0 {
            return 0;
        }
        let retired = {
            let mut guard = self
                .inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let retired: Vec<Box<[u8]>> = guard.retired_chunks.drain(..).collect();
            self.sync_ring_atomics(&guard);
            retired
        };
        let freed = retired.len().saturating_mul(CHUNK_SIZE);
        drop(retired);
        freed
    }

    /// Pull up to `out.len()` decoded bytes for the Android urgent audio thread, appending any
    /// crossed `RingSegmentBoundary` markers into caller-reused `crossed_out` (zero allocation in
    /// steady state).
    pub fn pull_with_boundaries(
        &self,
        out: &mut [u8],
        crossed_out: &mut Vec<RingSegmentBoundary>,
    ) -> usize {
        if out.is_empty() {
            return 0;
        }
        struct PullFlightGuard<'a>(&'a AtomicBool);
        impl Drop for PullFlightGuard<'_> {
            fn drop(&mut self) {
                self.0.store(false, Ordering::Release);
            }
        }
        self.pull_in_flight.store(true, Ordering::Release);
        let _flight = PullFlightGuard(&self.pull_in_flight);

        let mut rt_drop_slots: [Option<Box<[u8]>>; RT_DROP_STACK_SLOTS] = Default::default();
        let mut rt_drop_count = 0usize;
        let read = {
            let mut guard = self
                .inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if self.trimmed.load(Ordering::Acquire) {
                let atomic_max = self.max_capacity_bytes.load(Ordering::Acquire);
                if atomic_max < guard.max_capacity {
                    guard.max_capacity = atomic_max;
                }
            }
            let read = guard.pull_slice(
                out,
                Some(crossed_out),
                &mut rt_drop_slots,
                &mut rt_drop_count,
            );
            self.sync_ring_atomics(&guard);
            read
        };
        if read == 0 {
            self.underrun_count.fetch_add(1, Ordering::Relaxed);
        }
        // Any opportunistically retired chunks drop strictly OUTSIDE the RT consumer lock.
        drop(rt_drop_slots);
        read
    }

    /// Pull up to `out.len()` decoded bytes directly into `out`.
    pub fn pull_bytes(&self, out: &mut [u8]) -> usize {
        if out.is_empty() {
            return 0;
        }
        struct PullFlightGuard<'a>(&'a AtomicBool);
        impl Drop for PullFlightGuard<'_> {
            fn drop(&mut self) {
                self.0.store(false, Ordering::Release);
            }
        }
        self.pull_in_flight.store(true, Ordering::Release);
        let _flight = PullFlightGuard(&self.pull_in_flight);

        let mut rt_drop_slots: [Option<Box<[u8]>>; RT_DROP_STACK_SLOTS] = Default::default();
        let mut rt_drop_count = 0usize;
        let read = {
            let mut guard = self
                .inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if self.trimmed.load(Ordering::Acquire) {
                let atomic_max = self.max_capacity_bytes.load(Ordering::Acquire);
                if atomic_max < guard.max_capacity {
                    guard.max_capacity = atomic_max;
                }
            }
            let read = guard.pull_slice(out, None, &mut rt_drop_slots, &mut rt_drop_count);
            self.sync_ring_atomics(&guard);
            read
        };
        if read == 0 {
            self.underrun_count.fetch_add(1, Ordering::Relaxed);
        }
        drop(rt_drop_slots);
        read
    }

    /// Discard all buffered audio bytes and segment markers while retaining the current backing
    /// allocation (fast seek / track switch without re-faulting pages).
    pub fn clear(&self) {
        let (detached, dropped_boundaries, dropped_committed) = {
            let mut guard = self
                .inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.read_pos = 0;
            guard.len = 0;
            let dropped_b: Vec<RingSegmentBoundary> = guard.boundaries.drain(..).collect();
            let dropped_c: Vec<RingSegmentBoundary> =
                guard.committed_boundaries.drain(..).collect();
            guard.total_written = 0;
            guard.total_read = 0;
            let mut detached = self.apply_pending_trim_locked(&mut guard);
            if !guard.retired_chunks.is_empty() {
                detached.extend(guard.retired_chunks.drain(..));
            }
            self.sync_ring_atomics(&guard);
            (detached, dropped_b, dropped_c)
        };
        drop(detached);
        drop(dropped_boundaries);
        drop(dropped_committed);
    }

    /// Clear buffered data and release all heap allocations back to the OS allocator (`0` bytes).
    pub fn release_memory(&self) {
        let _ = self.drop_preload();
        let (detached, dropped_boundaries, dropped_committed) = {
            let mut guard = self
                .inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let mut detached: Vec<Box<[u8]>> = guard.chunks.drain(..).collect();
            if !guard.retired_chunks.is_empty() {
                detached.extend(guard.retired_chunks.drain(..));
            }
            guard.read_pos = 0;
            guard.len = 0;
            let dropped_b: Vec<RingSegmentBoundary> = guard.boundaries.drain(..).collect();
            let dropped_c: Vec<RingSegmentBoundary> =
                guard.committed_boundaries.drain(..).collect();
            guard.total_written = 0;
            guard.total_read = 0;
            self.pending_trim_cap.store(NO_PENDING_TRIM, Ordering::Release);
            self.sync_ring_atomics(&guard);
            (detached, dropped_b, dropped_c)
        };
        drop(detached);
        drop(dropped_boundaries);
        drop(dropped_committed);
    }

    /// Android `ComponentCallbacks2.onTrimMemory(level)` handler (REDLINE #2: 4GB RAM safety).
    ///
    /// Respects Android's TWO separate `ComponentCallbacks2` numeric bands with ZERO audio data loss:
    /// - `TRIM_MEMORY_UI_HIDDEN (20)` (fires every screen-off / Home press):
    ///   - Active playback (`buffered_bytes > 0`): NEVER shrinks `max_capacity_bytes` to `16 MiB`,
    ///     NEVER drops preload, and NEVER touches buffered audio.
    ///   - Idle (`buffered_bytes == 0`): keeps full configured capacity tier and trims allocated
    ///     idle chunks to `0` bytes.
    /// - Foreground running pressure (`TRIM_MEMORY_RUNNING_MODERATE (5)` ..= `CRITICAL (15)`):
    ///   - `5..=15`: immediately drops secondary lookahead preload via its independent mutex.
    ///   - `10..=15`: lowers `max_capacity_bytes` to `16 MiB` (`TRIMMED_RING_CAPACITY_MB`),
    ///     detaches ONLY spare/empty chunks above unread audio (NEVER discards unread samples!),
    ///     and caps future `push()` calls so the consumer drains naturally to `<= 16 MiB`.
    /// - Background LRU pressure (`level >= 40`):
    ///   - Idle (`buffered_bytes == 0`): drops preload, lowers `max_capacity_bytes` to `16 MiB`,
    ///     and trims allocated chunks to `0` bytes.
    ///   - Active playback (`buffered_bytes > 0`): drops secondary preload only, preserving active
    ///     ring capacity and 100% of unread audio bytes.
    /// - Strictly non-blocking on the RT pull path (`try_lock()` only, drops detached chunks
    ///   strictly outside any lock).
    pub fn on_trim_memory(&self, level: i32) -> RingTrimReport {
        let cur_buffered = self.buffered_bytes.load(Ordering::Acquire);
        let is_running_pressure = level >= TRIM_MEMORY_RUNNING_MODERATE
            && level <= TRIM_MEMORY_RUNNING_CRITICAL;
        let is_running_low_or_critical = level >= TRIM_MEMORY_RUNNING_LOW
            && level <= TRIM_MEMORY_RUNNING_CRITICAL;
        let is_ui_hidden = level == TRIM_MEMORY_UI_HIDDEN;
        let is_background_pressure = level >= TRIM_MEMORY_BACKGROUND;

        // 1. Drop secondary preload cache via its own separate lock ONLY under real memory
        // pressure or when idle. NEVER drop preload on `TRIM_MEMORY_UI_HIDDEN (20)` during
        // active screen-off playback (`buffered_bytes > 0`).
        let should_drop_preload = is_running_pressure
            || is_background_pressure
            || (is_ui_hidden && cur_buffered == 0);
        let dropped_preload = if should_drop_preload {
            self.drop_preload()
        } else {
            0
        };

        let prev_alloc = self.allocated_bytes.load(Ordering::Acquire);
        let configured = self.configured_capacity_bytes.load(Ordering::Acquire);
        let mut active_trimmed = self.trimmed.load(Ordering::Acquire);
        let mut new_max = self.max_capacity_bytes.load(Ordering::Acquire);
        let mut should_try_trim = false;

        // 2. Lower `max_capacity_bytes` to 16 MiB ONLY when foreground running low/critical
        // (`10..=15`) OR background pressure (`>= 40`) while idle (`buffered_bytes == 0`).
        // On `TRIM_MEMORY_UI_HIDDEN (20)`: preserve full cap + unread bytes when playing,
        // and trim allocated capacity to `0` only when idle (`buffered_bytes == 0`).
        if is_running_low_or_critical || (is_background_pressure && cur_buffered == 0) {
            let trim_cap = (TRIMMED_RING_CAPACITY_MB as usize) * BYTES_PER_MIB;
            new_max = configured.min(trim_cap);
            active_trimmed = true;
            self.trimmed.store(true, Ordering::Release);
            self.max_capacity_bytes.fetch_min(new_max, Ordering::AcqRel);
            new_max = self.max_capacity_bytes.load(Ordering::Acquire).min(new_max);

            let target = if cur_buffered == 0 { 0 } else { new_max };
            self.pending_trim_cap.fetch_min(target, Ordering::AcqRel);
            should_try_trim = true;
        } else if is_ui_hidden && cur_buffered == 0 {
            self.pending_trim_cap.fetch_min(0, Ordering::AcqRel);
            should_try_trim = true;
        }

        // 3. Strictly non-blocking `try_lock()`: detach ONLY spare/empty chunks in O(chunks),
        // ZERO alloc, ZERO `16 MiB` memcpy, ZERO unread audio data loss, and deallocate strictly
        // OUTSIDE the lock. If contended with an active RT pull, return immediately and let the
        // shrink proceed lazily.
        let mut detached: Vec<Box<[u8]>> = Vec::new();
        if should_try_trim && !self.pull_in_flight.load(Ordering::Acquire) {
            if let Ok(mut guard) = self.inner.try_lock() {
                detached = self.apply_pending_trim_locked(&mut guard);
                self.sync_ring_atomics(&guard);
                new_max = guard.max_capacity;
            }
        }
        drop(detached);

        RingTrimReport {
            level,
            dropped_preload_bytes: dropped_preload,
            previous_allocated_bytes: prev_alloc,
            new_allocated_bytes: self.allocated_bytes.load(Ordering::Acquire),
            new_max_capacity_bytes: new_max,
            active_trimmed,
        }
    }

    /// Restore the configured capacity tier after memory pressure has subsided.
    pub fn restore_after_trim(&self) {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.max_capacity = guard.configured_capacity;
        self.pending_trim_cap.store(NO_PENDING_TRIM, Ordering::Release);
        self.trimmed.store(false, Ordering::Release);
        self.max_capacity_bytes
            .store(guard.max_capacity, Ordering::Release);
        self.sync_ring_atomics(&guard);
    }

    /// Store a preloaded lookahead buffer for an upcoming track if within memory policy.
    /// Rejected automatically while under memory trim pressure or if larger than `max_capacity / 2`.
    pub fn set_preload(&self, track_id: String, file_path: String, bytes: Vec<u8>) -> bool {
        if self.trimmed.load(Ordering::Acquire) || bytes.is_empty() {
            return false;
        }
        let max_preload = self.max_capacity_bytes.load(Ordering::Acquire) / 2;
        if bytes.len() > max_preload {
            return false;
        }
        let len = bytes.len();
        let old = {
            let mut pl = self
                .preload
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            // Re-check trim flag after acquiring preload lock to avoid racing with `on_trim_memory`.
            if self.trimmed.load(Ordering::Acquire) {
                return false;
            }
            let prev = pl.replace(PreloadedLookahead {
                track_id,
                file_path,
                bytes,
            });
            self.preload_bytes.store(len, Ordering::Release);
            prev
        };
        drop(old);
        true
    }

    /// Consume the preloaded lookahead buffer if it matches `track_id`.
    pub fn take_preload(&self, track_id: &str) -> Option<PreloadedLookahead> {
        let mut pl = self
            .preload
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let matches = pl.as_ref().is_some_and(|p| p.track_id == track_id);
        let out = if matches { pl.take() } else { None };
        let remaining = pl.as_ref().map(|p| p.bytes.len()).unwrap_or(0);
        self.preload_bytes.store(remaining, Ordering::Release);
        out
    }

    /// Immediately drop any preloaded lookahead buffer and return bytes freed.
    pub fn drop_preload(&self) -> usize {
        let dropped = {
            let mut pl = self
                .preload
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            self.preload_bytes.store(0, Ordering::Release);
            pl.take()
        };
        let freed = dropped.as_ref().map(|p| p.bytes.len()).unwrap_or(0);
        drop(dropped);
        freed
    }

    /// Return `true` if a preloaded lookahead buffer is currently stored for `track_id`.
    pub fn has_preload_for(&self, track_id: &str) -> bool {
        if self.preload_bytes.load(Ordering::Acquire) == 0 {
            return false;
        }
        let pl = self
            .preload
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        pl.as_ref()
            .is_some_and(|p| p.track_id == track_id && !p.bytes.is_empty())
    }

    /// Return `true` if at least one `RingSegmentBoundary` marker sits ahead of the read cursor.
    #[inline]
    pub fn has_pending_boundaries(&self) -> bool {
        self.pending_boundaries.load(Ordering::Acquire) > 0
    }

    /// Truncate unread ring buffer bytes at the earliest upcoming `RingSegmentBoundary`
    /// matching `predicate`, preserving 100% of unread bytes before that boundary bit-for-bit
    /// while removing future stitched tracks/segments beyond it and detaching freed excess tail
    /// chunks strictly outside the ring lock (used by `GracefulStop` and deterministic delete
    /// fencing).
    pub fn truncate_at_boundary_if<F>(&self, mut predicate: F) -> Option<RingSegmentBoundary>
    where
        F: FnMut(&RingSegmentBoundary) -> bool,
    {
        let (cut_boundary, detached) = {
            let mut guard = self
                .inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let pos = guard.boundaries.iter().position(|b| predicate(b))?;
            let cut_boundary = guard.boundaries.get(pos)?.clone();
            let unread_start = guard.total_read;
            let cut_offset = cut_boundary
                .byte_offset
                .clamp(unread_start, guard.total_written.max(unread_start));
            let keep_len = (cut_offset - unread_start).min(guard.len as u64) as usize;

            guard.len = keep_len;
            guard.total_written = unread_start.saturating_add(keep_len as u64);
            while guard.boundaries.len() > pos {
                guard.boundaries.pop_back();
            }
            // Also drop any boundaries sharing the exact same cut_offset so no orphan marker fires.
            while let Some(back) = guard.boundaries.back() {
                if back.byte_offset >= cut_offset {
                    guard.boundaries.pop_back();
                } else {
                    break;
                }
            }

            // Detach excess tail chunks freed beyond `keep_len` and drop them outside the lock.
            let detached = guard.detach_spare_chunks_to(0);
            self.sync_ring_atomics(&guard);
            (cut_boundary, detached)
        };
        drop(detached);
        Some(cut_boundary)
    }

    /// Lock-free consumer head cursor (`total_read`).
    #[inline]
    pub fn head(&self) -> u64 {
        self.total_read.load(Ordering::Acquire)
    }

    /// Lock-free producer tail cursor (`total_written`).
    #[inline]
    pub fn tail(&self) -> u64 {
        self.total_written.load(Ordering::Acquire)
    }

    /// Current unread bytes available for immediate audio pull (lock-free atomic read).
    #[inline]
    pub fn buffered_bytes(&self) -> usize {
        self.buffered_bytes.load(Ordering::Acquire)
    }

    /// Alias for [`AudioRingBuffer::buffered_bytes`]: unread bytes currently sitting in the ring
    /// between the audible consumer cursor and the feeder write cursor (lock-free atomic read).
    #[inline]
    pub fn available_bytes(&self) -> usize {
        self.buffered_bytes.load(Ordering::Acquire)
    }

    /// Currently allocated heap size of the ring buffer (lock-free atomic read).
    #[inline]
    pub fn allocated_bytes(&self) -> usize {
        self.allocated_bytes.load(Ordering::Acquire)
    }

    /// Maximum allowed ring buffer capacity in bytes (lock-free atomic read).
    #[inline]
    pub fn max_capacity_bytes(&self) -> usize {
        self.max_capacity_bytes.load(Ordering::Acquire)
    }

    /// Free byte capacity remaining before the ring buffer reaches `max_capacity_bytes`.
    #[inline]
    pub fn free_space(&self) -> usize {
        self.max_capacity_bytes()
            .saturating_sub(self.buffered_bytes())
    }

    /// Bytes currently held in the optional lookahead preload buffer.
    #[inline]
    pub fn preload_bytes(&self) -> usize {
        self.preload_bytes.load(Ordering::Acquire)
    }

    /// True if `on_trim_memory` (`10..=15` or `>= 40` while idle) has engaged the 16 MiB cap.
    #[inline]
    pub fn is_trimmed(&self) -> bool {
        self.trimmed.load(Ordering::Acquire)
    }

    /// Lock-free telemetry snapshot.
    pub fn stats(&self) -> RingBufferStats {
        RingBufferStats {
            buffered_bytes: self.buffered_bytes.load(Ordering::Acquire),
            allocated_bytes: self.allocated_bytes.load(Ordering::Acquire),
            max_capacity_bytes: self.max_capacity_bytes.load(Ordering::Acquire),
            preload_bytes: self.preload_bytes.load(Ordering::Acquire),
            total_written: self.total_written.load(Ordering::Acquire),
            total_read: self.total_read.load(Ordering::Acquire),
            trimmed: self.trimmed.load(Ordering::Acquire),
            underrun_count: self.underrun_count.load(Ordering::Relaxed),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_tiers_and_default_64mib() {
        assert_eq!(normalize_ring_capacity_mb(0), 64);
        assert_eq!(normalize_ring_capacity_mb(8), 16);
        assert_eq!(normalize_ring_capacity_mb(16), 16);
        assert_eq!(normalize_ring_capacity_mb(32), 32);
        assert_eq!(normalize_ring_capacity_mb(64), 64);
        assert_eq!(normalize_ring_capacity_mb(128), 128);
        assert_eq!(normalize_ring_capacity_mb(512), 128);

        let rb = AudioRingBuffer::default();
        assert_eq!(rb.max_capacity_bytes(), 64 * BYTES_PER_MIB);
        assert_eq!(rb.allocated_bytes(), 0);
        assert_eq!(rb.buffered_bytes(), 0);
    }

    #[test]
    fn circular_push_pull_and_boundaries_preserve_exact_bytes() {
        let rb = AudioRingBuffer::new(16);
        let chunk_a: Vec<u8> = (0..100_000usize).map(|i| (i & 0xFF) as u8).collect();
        let chunk_b: Vec<u8> = (0..100_000usize).map(|i| ((i * 7 + 3) & 0xFF) as u8).collect();

        assert_eq!(rb.push(&chunk_a), chunk_a.len());
        let b_offset = rb.push_boundary(RingSegmentBoundary {
            byte_offset: 0,
            track_index: 1,
            track_id: "track-2".to_string(),
            sample_rate: 96_000,
            bit_depth: 24,
            channels: 2,
            bytes_per_frame: 6,
            start_secs: 0.0,
            cue_index01_secs: 0.0,
            end_secs: None,
            is_cue_seamless: false,
        });
        assert_eq!(b_offset, chunk_a.len() as u64);
        assert_eq!(rb.push(&chunk_b), chunk_b.len());

        let mut out = vec![0u8; 60_000];
        let mut crossed = Vec::new();
        let n1 = rb.pull_with_boundaries(&mut out, &mut crossed);
        assert_eq!(n1, 60_000);
        assert_eq!(&out[..n1], &chunk_a[..60_000]);
        assert!(crossed.is_empty());

        let mut out2 = vec![0u8; 60_000];
        let n2 = rb.pull_with_boundaries(&mut out2, &mut crossed);
        assert_eq!(n2, 60_000);
        assert_eq!(&out2[..40_000], &chunk_a[60_000..]);
        assert_eq!(&out2[40_000..], &chunk_b[..20_000]);
        assert_eq!(crossed.len(), 1);
        assert_eq!(crossed[0].track_id, "track-2");
        assert_eq!(crossed[0].track_index, 1);
    }

    #[test]
    fn on_trim_memory_drops_preload_and_caps_at_16mib_with_zero_unread_loss() {
        let rb = AudioRingBuffer::new(64);
        assert!(rb.set_preload(
            "next-1".to_string(),
            "/storage/emulated/0/Music/02.flac".to_string(),
            vec![0xAB; 4 * BYTES_PER_MIB]
        ));
        assert_eq!(rb.preload_bytes(), 4 * BYTES_PER_MIB);

        // Grow active ring to 24 MiB, then drain 4 MiB so 20 MiB unread + 4 MiB spare sit in RAM.
        let markers: [u8; 6] = [0x11, 0x22, 0x33, 0x44, 0x55, 0x66];
        for &m in &markers {
            let block = vec![m; 4 * BYTES_PER_MIB];
            assert_eq!(rb.push(&block), block.len());
        }
        assert_eq!(rb.allocated_bytes(), 24 * BYTES_PER_MIB);
        assert_eq!(rb.buffered_bytes(), 24 * BYTES_PER_MIB);

        let mut drained_first = vec![0u8; 4 * BYTES_PER_MIB];
        assert_eq!(rb.pull_bytes(&mut drained_first), 4 * BYTES_PER_MIB);
        assert!(drained_first.iter().all(|&b| b == 0x11));
        assert_eq!(rb.allocated_bytes(), 24 * BYTES_PER_MIB);
        assert_eq!(rb.buffered_bytes(), 20 * BYTES_PER_MIB);

        // Trigger Android TRIM_MEMORY_RUNNING_LOW (10):
        // - Drops preload immediately
        // - Lowers max_capacity_bytes to 16 MiB
        // - Drops ONLY the 4 MiB spare chunks, preserving 100% of 20 MiB unread audio!
        let report = rb.on_trim_memory(TRIM_MEMORY_RUNNING_LOW);
        assert_eq!(report.dropped_preload_bytes, 4 * BYTES_PER_MIB);
        assert_eq!(report.new_max_capacity_bytes, 16 * BYTES_PER_MIB);
        assert_eq!(report.new_allocated_bytes, 20 * BYTES_PER_MIB);
        assert!(report.active_trimmed);
        assert!(rb.is_trimmed());
        assert_eq!(rb.preload_bytes(), 0);
        assert_eq!(rb.max_capacity_bytes(), 16 * BYTES_PER_MIB);
        assert_eq!(rb.buffered_bytes(), 20 * BYTES_PER_MIB);
        assert_eq!(rb.allocated_bytes(), 20 * BYTES_PER_MIB);

        // Future pushes are capped until consumer naturally drains below 16 MiB; preload rejected.
        assert_eq!(rb.push(&[0xEE; 4096]), 0);
        assert!(!rb.set_preload("next-2".to_string(), "p".to_string(), vec![1u8; 1024]));

        // Consumer drains 4 MiB -> allocated naturally drops down to 16 MiB with ZERO sample loss.
        let mut verify = vec![0u8; 4 * BYTES_PER_MIB];
        assert_eq!(rb.pull_bytes(&mut verify), 4 * BYTES_PER_MIB);
        assert!(verify.iter().all(|&b| b == 0x22));
        assert_eq!(rb.buffered_bytes(), 16 * BYTES_PER_MIB);
        assert_eq!(rb.allocated_bytes(), 16 * BYTES_PER_MIB);

        // Verify every remaining byte (0x33..0x66) survives bit-for-bit.
        for &m in &markers[2..] {
            assert_eq!(rb.pull_bytes(&mut verify), 4 * BYTES_PER_MIB);
            assert!(verify.iter().all(|&b| b == m));
        }
        assert_eq!(rb.buffered_bytes(), 0);

        // Restoring after trim re-enables full 64 MiB tier and preload.
        rb.restore_after_trim();
        assert!(!rb.is_trimmed());
        assert_eq!(rb.max_capacity_bytes(), 64 * BYTES_PER_MIB);
        assert!(rb.set_preload("next-3".to_string(), "p".to_string(), vec![1u8; 1024]));
    }

    #[test]
    fn on_trim_memory_ui_hidden_preserves_screen_off_playback_and_trims_idle_to_zero() {
        let rb = AudioRingBuffer::new(64);
        assert!(rb.set_preload(
            "next-screen-off".to_string(),
            "/storage/emulated/0/Music/02.flac".to_string(),
            vec![0xEF; 4 * BYTES_PER_MIB],
        ));

        let payload: Vec<u8> = (0..(20 * BYTES_PER_MIB))
            .map(|i| ((i / 1024) & 0xFF) as u8)
            .collect();
        assert_eq!(rb.push(&payload), payload.len());
        assert_eq!(rb.buffered_bytes(), 20 * BYTES_PER_MIB);
        assert_eq!(rb.allocated_bytes(), 20 * BYTES_PER_MIB);

        // Screen off / Home press while actively playing: TRIM_MEMORY_UI_HIDDEN (20) MUST NOT
        // lower 64 MiB cap, MUST NOT drop preload, and MUST preserve 100% of unread bytes.
        let report = rb.on_trim_memory(TRIM_MEMORY_UI_HIDDEN);
        assert_eq!(report.level, TRIM_MEMORY_UI_HIDDEN);
        assert_eq!(report.dropped_preload_bytes, 0);
        assert_eq!(report.new_max_capacity_bytes, 64 * BYTES_PER_MIB);
        assert_eq!(report.new_allocated_bytes, 20 * BYTES_PER_MIB);
        assert!(!report.active_trimmed);
        assert!(!rb.is_trimmed());
        assert_eq!(rb.max_capacity_bytes(), 64 * BYTES_PER_MIB);
        assert_eq!(rb.preload_bytes(), 4 * BYTES_PER_MIB);
        assert_eq!(rb.buffered_bytes(), 20 * BYTES_PER_MIB);

        // Background LRU trim (>= 40) while actively playing drops preload only, keeping 64 MiB cap.
        let bg_active = rb.on_trim_memory(TRIM_MEMORY_BACKGROUND);
        assert_eq!(bg_active.dropped_preload_bytes, 4 * BYTES_PER_MIB);
        assert_eq!(bg_active.new_max_capacity_bytes, 64 * BYTES_PER_MIB);
        assert!(!bg_active.active_trimmed);
        assert!(!rb.is_trimmed());
        assert_eq!(rb.max_capacity_bytes(), 64 * BYTES_PER_MIB);
        assert_eq!(rb.buffered_bytes(), 20 * BYTES_PER_MIB);

        // Drain all 20 MiB and verify 100% bit-exact preservation.
        let mut drained = vec![0u8; payload.len()];
        assert_eq!(rb.pull_bytes(&mut drained), payload.len());
        assert_eq!(drained, payload);
        assert_eq!(rb.buffered_bytes(), 0);
        assert_eq!(rb.allocated_bytes(), 20 * BYTES_PER_MIB);

        // Screen off while IDLE (buffered_bytes == 0): shrinks allocated RAM to 0 while keeping 64 MiB cap.
        let idle_report = rb.on_trim_memory(TRIM_MEMORY_UI_HIDDEN);
        assert_eq!(idle_report.previous_allocated_bytes, 20 * BYTES_PER_MIB);
        assert_eq!(idle_report.new_allocated_bytes, 0);
        assert_eq!(rb.allocated_bytes(), 0);
        assert_eq!(idle_report.new_max_capacity_bytes, 64 * BYTES_PER_MIB);
        assert!(!idle_report.active_trimmed);
        assert!(!rb.is_trimmed());

        // Background LRU trim (>= 40) while IDLE lowers cap to 16 MiB and frees allocated chunks to 0.
        let tmp = vec![0x42u8; 2 * BYTES_PER_MIB];
        assert_eq!(rb.push(&tmp), tmp.len());
        let mut tmp_out = vec![0u8; tmp.len()];
        assert_eq!(rb.pull_bytes(&mut tmp_out), tmp.len());
        assert_eq!(rb.buffered_bytes(), 0);
        assert_eq!(rb.allocated_bytes(), 2 * BYTES_PER_MIB);

        let bg_idle = rb.on_trim_memory(TRIM_MEMORY_BACKGROUND);
        assert!(bg_idle.active_trimmed);
        assert!(rb.is_trimmed());
        assert_eq!(bg_idle.new_max_capacity_bytes, 16 * BYTES_PER_MIB);
        assert_eq!(bg_idle.new_allocated_bytes, 0);
        assert_eq!(rb.allocated_bytes(), 0);
    }

    #[test]
    fn truncate_at_boundary_if_trims_future_tracks_in_o1_preserving_audible_track() {
        let rb = AudioRingBuffer::new(16);
        let song1 = vec![0x11u8; 48_000];
        let song2 = vec![0x22u8; 48_000];
        let song3 = vec![0x33u8; 48_000];

        assert_eq!(rb.push(&song1), song1.len());
        rb.push_boundary(RingSegmentBoundary {
            byte_offset: 0,
            track_index: 1,
            track_id: "song-2".to_string(),
            sample_rate: 48_000,
            bit_depth: 32,
            channels: 2,
            bytes_per_frame: 8,
            start_secs: 0.0,
            cue_index01_secs: 0.0,
            end_secs: None,
            is_cue_seamless: false,
        });
        assert_eq!(rb.push(&song2), song2.len());
        rb.push_boundary(RingSegmentBoundary {
            byte_offset: 0,
            track_index: 2,
            track_id: "song-3".to_string(),
            sample_rate: 48_000,
            bit_depth: 32,
            channels: 2,
            bytes_per_frame: 8,
            start_secs: 0.0,
            cue_index01_secs: 0.0,
            end_secs: None,
            is_cue_seamless: false,
        });
        assert_eq!(rb.push(&song3), song3.len());
        assert_eq!(rb.available_bytes(), 144_000);
        assert!(rb.has_pending_boundaries());

        // Audible thread consumes 8,000 bytes of song 1
        let mut head = vec![0u8; 8_000];
        assert_eq!(rb.pull_bytes(&mut head), 8_000);
        assert!(head.iter().all(|&b| b == 0x11));
        assert_eq!(rb.available_bytes(), 136_000);

        // Arm GracefulStop after current track -> truncate right before song 2
        let cut = rb.truncate_at_boundary_if(|_| true).expect("must cut at song-2");
        assert_eq!(cut.track_id, "song-2");
        assert_eq!(rb.available_bytes(), 40_000);
        assert!(!rb.has_pending_boundaries());

        // Drain remainder: must yield exact remaining 40,000 bytes of song 1 and 0 bytes of song 2
        let mut rem = vec![0u8; 64_000];
        let mut crossed = Vec::new();
        let n = rb.pull_with_boundaries(&mut rem, &mut crossed);
        assert_eq!(n, 40_000);
        assert!(rem[..n].iter().all(|&b| b == 0x11));
        assert!(crossed.is_empty());
        assert_eq!(rb.available_bytes(), 0);
    }

    #[test]
    fn truncate_at_boundary_if_preserves_track_a_removes_track_b_and_frees_tail_chunks() {
        let rb = AudioRingBuffer::new(16);
        let track_a: Vec<u8> = (0..(2 * BYTES_PER_MIB + 12_345))
            .map(|i| ((i * 3 + 1) & 0xFF) as u8)
            .collect();
        let track_b: Vec<u8> = (0..(4 * BYTES_PER_MIB))
            .map(|i| ((i * 5 + 9) & 0xFF) as u8)
            .collect();

        assert_eq!(rb.push(&track_a), track_a.len());
        let b_off = rb.push_boundary(RingSegmentBoundary {
            byte_offset: 0,
            track_index: 1,
            track_id: "track-b".to_string(),
            sample_rate: 96_000,
            bit_depth: 24,
            channels: 2,
            bytes_per_frame: 6,
            start_secs: 0.0,
            cue_index01_secs: 0.0,
            end_secs: None,
            is_cue_seamless: false,
        });
        assert_eq!(b_off, track_a.len() as u64);
        assert_eq!(rb.push(&track_b), track_b.len());
        assert_eq!(rb.allocated_bytes(), 7 * BYTES_PER_MIB);

        // Consume first 1 MiB + 500 bytes of Track A so head sits inside chunk 1.
        let first_pull = BYTES_PER_MIB + 500;
        let mut head = vec![0u8; first_pull];
        assert_eq!(rb.pull_bytes(&mut head), first_pull);
        assert_eq!(&head[..], &track_a[..first_pull]);

        // Non-matching FnMut predicate returns None and leaves ring untouched.
        let mut visited = 0usize;
        assert!(rb
            .truncate_at_boundary_if(|b| {
                visited += 1;
                b.track_id == "missing-track"
            })
            .is_none());
        assert_eq!(visited, 1);
        assert_eq!(
            rb.buffered_bytes(),
            (track_a.len() - first_pull) + track_b.len()
        );

        // Matching FnMut predicate removes Track B + boundary and detaches excess tail chunks.
        let mut checks = 0usize;
        let cut = rb
            .truncate_at_boundary_if(|b| {
                checks += 1;
                b.track_id == "track-b"
            })
            .expect("must truncate at track-b boundary");
        assert_eq!(checks, 1);
        assert_eq!(cut.track_id, "track-b");
        assert_eq!(rb.buffered_bytes(), track_a.len() - first_pull);
        assert_eq!(rb.allocated_bytes(), 2 * BYTES_PER_MIB);
        assert_eq!(rb.tail(), track_a.len() as u64);
        assert!(!rb.has_pending_boundaries());

        // Drain remainder: 100% of remaining Track A intact, 0 bytes of Track B, 0 boundaries.
        let mut tail = vec![0u8; track_a.len()];
        let mut crossed = Vec::new();
        let n = rb.pull_with_boundaries(&mut tail, &mut crossed);
        assert_eq!(n, track_a.len() - first_pull);
        assert_eq!(&tail[..n], &track_a[first_pull..]);
        assert!(crossed.is_empty());
        assert_eq!(rb.buffered_bytes(), 0);
    }

    #[test]
    fn on_trim_memory_is_non_blocking_when_rt_pull_lock_is_held_and_shrinks_lazily() {
        let rb = AudioRingBuffer::new(64);
        assert!(rb.set_preload(
            "lookahead-1".to_string(),
            "/music/02.flac".to_string(),
            vec![0xCD; 2 * BYTES_PER_MIB]
        ));
        let block = vec![0x77u8; 4 * BYTES_PER_MIB];
        for _ in 0..6 {
            assert_eq!(rb.push(&block), block.len());
        }
        // Drain 4 MiB so 20 MiB unread + 4 MiB spare chunks exist.
        let mut drain_first = vec![0u8; 4 * BYTES_PER_MIB];
        assert_eq!(rb.pull_bytes(&mut drain_first), 4 * BYTES_PER_MIB);
        assert_eq!(rb.allocated_bytes(), 24 * BYTES_PER_MIB);
        assert_eq!(rb.buffered_bytes(), 20 * BYTES_PER_MIB);
        assert_eq!(rb.tail(), 24 * BYTES_PER_MIB as u64);

        // Simulate active RT consumer holding the ring pull mutex.
        let held = rb.inner.lock().unwrap();
        let report = rb.on_trim_memory(TRIM_MEMORY_RUNNING_LOW);
        // Must return immediately without blocking: preload dropped & cap lowered atomically.
        assert_eq!(report.dropped_preload_bytes, 2 * BYTES_PER_MIB);
        assert_eq!(report.new_max_capacity_bytes, 16 * BYTES_PER_MIB);
        assert!(report.active_trimmed);
        assert!(rb.is_trimmed());
        assert!(rb.has_pending_trim());
        assert_eq!(rb.preload_bytes(), 0);
        // Backing chunks are not freed while the RT lock is held.
        assert_eq!(rb.allocated_bytes(), 24 * BYTES_PER_MIB);
        drop(held);

        // Once outside the RT consumer lock, lazy trim frees ONLY the 4 MiB spare chunks with
        // ZERO memcpy and ZERO unread audio byte loss.
        let freed = rb.apply_pending_trim();
        assert_eq!(freed, 4 * BYTES_PER_MIB);
        assert!(!rb.has_pending_trim());
        assert_eq!(rb.allocated_bytes(), 20 * BYTES_PER_MIB);
        assert_eq!(rb.buffered_bytes(), 20 * BYTES_PER_MIB);

        // Draining 4 MiB naturally retires 4 more chunks down to the 16 MiB cap.
        let mut drain_next = vec![0u8; 4 * BYTES_PER_MIB];
        assert_eq!(rb.pull_bytes(&mut drain_next), 4 * BYTES_PER_MIB);
        assert!(drain_next.iter().all(|&b| b == 0x77));
        assert_eq!(rb.allocated_bytes(), 16 * BYTES_PER_MIB);
        assert_eq!(rb.buffered_bytes(), 16 * BYTES_PER_MIB);
    }

    #[test]
    fn wrapped_chunked_ring_growth_and_trim_preserve_exact_bytes() {
        let rb = AudioRingBuffer::new(32);
        let chunk_a = vec![0x11u8; 2 * BYTES_PER_MIB];
        assert_eq!(rb.push(&chunk_a), chunk_a.len());
        let mut out = vec![0u8; BYTES_PER_MIB + 512 * 1024];
        assert_eq!(rb.pull_bytes(&mut out), out.len());
        assert_eq!(rb.head(), out.len() as u64);

        // Push across wrap boundary and grow past 16 MiB
        let chunk_b: Vec<u8> = (0..(18 * BYTES_PER_MIB))
            .map(|i| ((i / 4096) & 0xFF) as u8)
            .collect();
        assert_eq!(rb.push(&chunk_b), chunk_b.len());
        assert!(rb.allocated_bytes() > 16 * BYTES_PER_MIB);

        // Verify first unread bytes match remainder of chunk_a
        let rem_a = chunk_a.len() - out.len();
        let mut verify_a = vec![0u8; rem_a];
        assert_eq!(rb.pull_bytes(&mut verify_a), rem_a);
        assert!(verify_a.iter().all(|&b| b == 0x11));

        // Trim to 16 MiB cap: spare 1 MiB chunk drops, ZERO unread bytes of chunk_b are lost.
        let report = rb.on_trim_memory(TRIM_MEMORY_RUNNING_LOW);
        assert!(report.active_trimmed);
        assert_eq!(rb.max_capacity_bytes(), 16 * BYTES_PER_MIB);
        assert_eq!(rb.buffered_bytes(), chunk_b.len());
        assert_eq!(rb.allocated_bytes(), chunk_b.len());
        assert_eq!(rb.push(&[0xFF; 4096]), 0);

        // Drain chunk_b in 1 MiB steps: allocated naturally drops to 16 MiB and 100% of bytes match.
        let mut verify_b = Vec::with_capacity(chunk_b.len());
        let mut step = vec![0u8; BYTES_PER_MIB];
        for idx in 0..18 {
            assert_eq!(rb.pull_bytes(&mut step), BYTES_PER_MIB);
            verify_b.extend_from_slice(&step);
            if idx == 1 {
                assert_eq!(rb.buffered_bytes(), 16 * BYTES_PER_MIB);
                assert_eq!(rb.allocated_bytes(), 16 * BYTES_PER_MIB);
            }
        }
        assert_eq!(rb.buffered_bytes(), 0);
        assert_eq!(verify_b, chunk_b);
    }
}
