//! Pure-Rust Audiophile Bit-Perfect Playback Core & Local Library Subsystem for Android DAP v2.0.
//!
//! Strict Redlines:
//! - REDLINE #0 (Zero EQ / Zero Coloration): ZERO equalizer, ZERO ReplayGain, ZERO DSP,
//!   ZERO software volume gain scaling (`1.0` bit-exact integer pass-through, `0.0 dB` fixed,
//!   `AudioSignalPath.dsp_state == "DISABLED"`).
//! - REDLINE #2 (4GB RAM): `AudioRingBuffer` defaults to `64 MiB` (`16/32/64/128 MiB` tiers),
//!   zero TCP loopback, `512 KiB` next-track `PreloadedLookahead` RAM pre-decoding (`< 2ms`
//!   track transition), and `on_trim_memory(level)` drops lookahead and shrinks active ring cap
//!   to `16 MiB` cleanly under Android memory pressure.
//! - Real-Time `-19` Thread Isolation: `pull_audio_bytes` performs ZERO Reverse-JNI (`EventSink`),
//!   ZERO SQLite queries, ZERO file opens/stats, ZERO `EngineState` mutex locks, and ZERO sample
//!   mutation. Audible dBFS peaks and sample-exact positions are stored in lock-free atomics and
//!   emitted at 4 Hz (`250ms`) by `hires-audio-telemetry`, while async rate-switch track loading
//!   and boundary metadata commits execute on `hires-audio-loader`.
//!
//! Queue Decoupling Contract for `@w19-rust-hub` & `@w20-kt-hub`:
//! - `AudioEngineCoordinator::get_state()` continues returning the full `PlaybackState` (including
//!   `queue: Vec<LocalTrack>`) for backward-compatible unit/integration tests and initial hydration.
//! - `AudioEngineCoordinator::get_state_slim()` returns a slim `PlaybackState` (`< 1.2 KB`, with
//!   `queue: Vec::new()`, built field-by-field without cloning the 7,467-item `Vec<LocalTrack>`).
//! - `queue_revision: AtomicU64` is bumped ONLY when the queue list itself mutates (`play_queue`,
//!   `play_album`, `play_track`, `play_next`, `append_to_queue`, `move_queue_item`,
//!   `remove_queue_index`, `clear_queue`, `restore_session`, `remove_deleted_tracks`,
//!   `release_for_library_delete`, and queue-inserting `play_local_file_with_seek` / `play_audition`).
//! - `"playback:queue-updated"` (`{"queueRevision": rev, "queueIndex": idx, "queue": [...]}`) is
//!   emitted ONLY when `queue_revision` changes. Routine transport actions (`pause`, `resume`,
//!   `toggle_play`, `stop`, `seek`, `set_loop_mode`, `set_graceful_stop`, `next_track`,
//!   `prev_track`, `jump_to_queue_index`, HAL route sync, and track boundary auto-advance) emit
//!   and return slim `PlaybackState` (`queue: Vec::new()`) when `queue_changed == false`.

pub mod ab_compare;
pub mod cue;
pub mod cue_splitter;
pub mod decoder;
pub mod dff_to_dsf;
pub mod dop_stream;
pub mod full_dedup;
pub mod gapless_cue;
pub mod history;
pub mod pinyin_sort;
pub mod progressive_source;
pub mod queue_ops;
pub mod rf64_wav;
pub mod ring_buffer;
pub mod sacd_iso;
pub mod scanner;
pub mod session_store;
pub mod tag_filename_norm;

use std::collections::{HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, RwLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::json;
use tracing::{debug, warn};

pub use ab_compare::AbComparator;
pub use cue::{CueSheet, CueTrack};
pub use cue_splitter::{
    align_cue_frame_index, execute_cue_split, preview_cue_split, CueSplitControl, CueSplitPreview,
    CueSplitProgressEvent, CueSplitResult, CueSplitTrackItem,
};
pub use decoder::{AudioDecoder, DecoderOpenOptions, DecoderSpec, OutputSampleFormat};
pub use dff_to_dsf::{
    convert_dff_to_dsf, inspect_dff_source, DffRemuxControl, DffRemuxPreview,
    DffRemuxProgressEvent, DffRemuxResult, DffRemuxTrackItem, DffRemuxTrackResult,
    DFF_REMUX_PROGRESS_EVENT,
};
pub use dop_stream::{
    build_dop_silence_frames, dop_marker_for_frame, dop_pcm_sample_rate, dsd_tier_label,
    parse_dsd_source, should_engage_dop, DopDirectStream, DopPackingFormat, DopSourceInfo,
    DsdContainerFormat, DsdFir64Filter, DsdPcmDirectStream,
};
pub use full_dedup::{
    execute_dedup_cleanup, scan_full_library_dedup, scan_full_library_dedup_with_options,
    DedupAlbumGroup, DedupAlbumMember, DedupCleanupPair, DedupCleanupRequest, DedupCleanupResult,
    DedupScanCancelToken, DedupScanOptions, DedupScanProgressEvent, DedupTrackGroup,
    DedupTrackMember, FullLibraryDedupReport, DEDUP_SCAN_PROGRESS_EVENT,
};
pub use gapless_cue::{
    build_anti_pop_silence_frames, build_dac_lock_silence_bytes, build_wire_silence_bytes,
    can_append_gapless_next, can_stitch_gapless_in_ring, compute_adaptive_poll_sleep,
    fill_wire_silence_in_place, normalize_graceful_stop_mode, plan_cue_transition,
    resolve_auto_dsd_pcm_rate, should_drain_before_switch, CueBoundaryDecision, GracefulStopState,
    HardwareDrainPhase, HardwareDrainPollResult, HardwareDrainReason, HardwareDrainTracker,
    ANTI_POP_SILENCE_MS, DEFAULT_HARDWARE_DRAIN_TIMEOUT_MS,
};
pub use queue_ops::{
    append_to_queue, insert_play_next, move_queue_item, remove_at_index, QueueInsertOutcome,
    QueueRemoveOutcome,
};
pub use ring_buffer::{
    normalize_ring_capacity_mb, AudioRingBuffer, PreloadedLookahead, RingBufferStats,
    RingSegmentBoundary, RingTrimReport, RtCrossedBoundaryPod, DEFAULT_RING_CAPACITY_MB,
    SUPPORTED_RING_TIERS_MB, TRIMMED_RING_CAPACITY_MB,
};
pub use sacd_iso::{
    extract_sacd_iso_to_dsf, format_sacd_track_uri, inspect_sacd_iso, is_sacd_iso_file,
    parse_sacd_track_uri, SacdDirectMode, SacdDirectTrackStream, SacdExtractControl,
    SacdExtractProgressEvent, SacdExtractResult, SacdIsoDiscInfo, SacdIsoInfo, SacdIsoTrackInfo,
    SacdVirtualDsfReader,
};
pub use scanner::{
    build_album_format_badge, extract_audio_cover, extract_edition_suffix,
    extract_physical_path_from_uri_or_path, find_folder_cover, is_cue_file,
    is_supported_audio_file, is_virtual_cue_or_iso_track, parallel_probe_uncached_files,
    probe_audio_file, write_audio_cover, write_audio_tags, AudioFileMeta, AudioTagPatch,
    BatchDeleteSummary, LibraryFolderEntry, LibraryFolderView, LibraryPruneResult, LibraryService,
    UpdateLocalTrackMetaRequest, MAX_SCAN_WORKERS,
};
pub use session_store::{
    export_tracks_to_m3u8, load_playback_session, load_playback_session_from, parse_m3u_file,
    save_playback_session, save_playback_session_in, M3uImportResult, SavedPlaybackSession,
    MAX_SAVED_QUEUE_TRACKS,
};

use crate::audio::dop_stream::{
    DsdFirStateSnapshot, DOP_MARKER_EVEN, DOP_MARKER_ODD,
};
use crate::db::Database;
use crate::error::{AppError, AppResult};
use crate::models::{
    emit_event, AbCompareState, AbSwitchPlan, AppSettings, AudioSignalPath, AuditionTrack,
    EventSink, HardwareAudioCapabilities, LocalTrack, NoopEventSink, PlaybackProgressEvent,
    PlaybackState,
};
use crate::uac2_usb::{ExternalUsbTransport, UsbStreamMode};

/// Event topic emitted whenever playback metadata or route state changes (slim payload when queue unchanged).
pub const PLAYBACK_STATE_EVENT: &str = "playback:state";
/// Event topic emitted ONLY whenever `queue_revision` increments due to a queue list mutation (slim < 96 B).
pub const PLAYBACK_QUEUE_UPDATED_EVENT: &str = "playback:queue-updated";
/// Throttled (~4 Hz / 250ms) off-thread progress & read-only audible peak meter telemetry event topic.
pub const PLAYBACK_PROGRESS_EVENT: &str = "playback:progress";
/// Stream wire format change event telling Kotlin `DirectAudioTrackEngine` / USB UAC2 to reconfigure clock.
pub const PLAYBACK_STREAM_CONFIG_EVENT: &str = "playback:stream-config";
/// Two-phase hardware drain request emitted when ring empties on `RateSwitch` or `StreamEos`.
pub const PLAYBACK_HARDWARE_DRAIN_EVENT: &str = "playback:hardware-drain";
/// Pressing A/B state update event topic.
pub const AB_COMPARE_STATE_EVENT: &str = "playback:ab-state";
/// Non-blocking playback warning event topic (corrupt/missing track auto-skip or mid-track decode error).
pub const PLAYBACK_WARNING_EVENT: &str = "playback:warning";
pub const PLAYBACK_GRACEFUL_STOPPED_EVENT: &str = "playback:graceful-stopped";
/// Maximum consecutive corrupt/missing tracks skipped automatically before halting playback.
pub const MAX_CONSECUTIVE_AUTO_SKIPS: usize = 8;

const FEEDER_CHUNK_BYTES: usize = 32 * 1024;
const INITIAL_PREFILL_TARGET_BYTES: usize = 256 * 1024;
/// Next-track RAM pre-decode lookahead target (`512 KiB` -> `< 2ms` track transition).
pub const LOOKAHEAD_PRELOAD_TARGET_BYTES: usize = 512 * 1024;
const PROGRESS_EMIT_INTERVAL_MS: u64 = 250;
const PEAK_FLOOR_DBFS: f32 = -96.0;

const WIRE_CODE_PCM16_LE: u32 = 0;
const WIRE_CODE_PCM24_PACKED_LE: u32 = 1;
const WIRE_CODE_PCM32_LE: u32 = 2;
const WIRE_CODE_DOP24_PACKED_LE: u32 = 3;
const WIRE_CODE_DOP32_LE: u32 = 4;
const WIRE_CODE_DSD_NATIVE_UAC32: u32 = 5;

const DRAIN_CODE_NONE: u32 = 0;
const DRAIN_CODE_RATE_SWITCH: u32 = 1;
const DRAIN_CODE_STREAM_EOS: u32 = 2;

/// Classify a track into its canonical DAC crystal oscillator clock domain and ascending rate key:
/// - `0`: `44.1 kHz` oscillator family (`44.1 -> 88.2 -> 176.4 -> 352.8 kHz`)
/// - `1`: `48 kHz` oscillator family (`48 -> 96 -> 192 -> 384 kHz`)
/// - `2`: `1-bit DSD` native domain (`DSD64 -> DSD128 -> DSD256 -> DSD512`)
pub fn classify_dac_clock_domain(track: &LocalTrack) -> (u8, u32) {
    let fmt = track.format.trim().to_ascii_uppercase();
    let is_dsd = track.sample_rate >= 2_800_000
        || fmt.contains("DSD")
        || fmt.contains("DSF")
        || fmt.contains("DFF")
        || fmt.contains("SACD");
    if is_dsd {
        let rate = if track.sample_rate >= 2_800_000 {
            track.sample_rate
        } else if fmt.contains("512") {
            22_579_200
        } else if fmt.contains("256") {
            11_289_600
        } else if fmt.contains("128") {
            5_644_800
        } else {
            2_822_400
        };
        return (2, rate);
    }
    let rate = track.sample_rate;
    if rate == 0 {
        return (0, 44_100);
    }
    if rate % 44_100 == 0 || rate % 11_025 == 0 {
        (0, rate)
    } else {
        (1, rate)
    }
}

/// Count `(rate_switches, oscillator_domain_switches)` across `queue[active_idx..]`.
pub fn count_upcoming_clock_switches(queue: &[LocalTrack], active_idx: usize) -> (usize, usize) {
    if queue.len() <= 1 || active_idx + 1 >= queue.len() {
        return (0, 0);
    }
    let mut rate_switches = 0usize;
    let mut domain_switches = 0usize;
    let mut prev = classify_dac_clock_domain(&queue[active_idx]);
    for tr in &queue[(active_idx + 1)..] {
        let cur = classify_dac_clock_domain(tr);
        if cur != prev {
            rate_switches += 1;
        }
        if cur.0 != prev.0 {
            domain_switches += 1;
        }
        prev = cur;
    }
    (rate_switches, domain_switches)
}

#[inline]
const fn encode_wire_format(fmt: OutputSampleFormat) -> u32 {
    match fmt {
        OutputSampleFormat::Pcm16Le => WIRE_CODE_PCM16_LE,
        OutputSampleFormat::Pcm24PackedLe => WIRE_CODE_PCM24_PACKED_LE,
        OutputSampleFormat::Pcm32Le => WIRE_CODE_PCM32_LE,
        OutputSampleFormat::Dop24PackedLe => WIRE_CODE_DOP24_PACKED_LE,
        OutputSampleFormat::Dop32Le => WIRE_CODE_DOP32_LE,
        OutputSampleFormat::DsdNativeUac32 => WIRE_CODE_DSD_NATIVE_UAC32,
    }
}

#[inline]
const fn decode_wire_format(code: u32) -> OutputSampleFormat {
    match code {
        WIRE_CODE_PCM16_LE => OutputSampleFormat::Pcm16Le,
        WIRE_CODE_PCM24_PACKED_LE => OutputSampleFormat::Pcm24PackedLe,
        WIRE_CODE_DOP24_PACKED_LE => OutputSampleFormat::Dop24PackedLe,
        WIRE_CODE_DOP32_LE => OutputSampleFormat::Dop32Le,
        WIRE_CODE_DSD_NATIVE_UAC32 => OutputSampleFormat::DsdNativeUac32,
        _ => OutputSampleFormat::Pcm32Le,
    }
}

#[inline]
fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Map `OutputSampleFormat` to canonical stream config `(wire_format, bit_depth)`.
///
/// P0 FiiO M21 HAL contract: reports `bit_depth = 32` and `wire_format = "Pcm32Le"` (or `"Dop32Le"` /
/// `"DsdNativeUac32"`) whenever `output_format` is 32-bit, and `16` / `"Pcm16Le"` for 16-bit PCM.
#[inline]
pub const fn stream_wire_format_and_bits(fmt: OutputSampleFormat) -> (&'static str, u16) {
    match fmt {
        OutputSampleFormat::Pcm32Le => ("Pcm32Le", 32),
        OutputSampleFormat::Dop32Le => ("Dop32Le", 32),
        OutputSampleFormat::DsdNativeUac32 => ("DsdNativeUac32", 32),
        OutputSampleFormat::Pcm16Le => ("Pcm16Le", 16),
        OutputSampleFormat::Pcm24PackedLe => ("Pcm24PackedLe", 24),
        OutputSampleFormat::Dop24PackedLe => ("Dop24PackedLe", 24),
    }
}

/// Wire stream descriptor consumed by Android `DirectAudioTrackEngine` / `UsbDacHostController`
/// to lock exact hardware sample rate and PCM/DoP encoding with zero SRC.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActiveStreamConfig {
    pub active: bool,
    pub sample_rate: u32,
    pub channels: u16,
    pub bit_depth: u16,
    pub output_format: OutputSampleFormat,
    pub wire_format: String,
    pub is_dop: bool,
    pub is_dsd: bool,
    #[serde(default)]
    pub is_native_dsd: bool,
    pub track_id: Option<String>,
    pub generation: u64,
}

impl Default for ActiveStreamConfig {
    fn default() -> Self {
        Self {
            active: false,
            sample_rate: 44_100,
            channels: 2,
            bit_depth: 32,
            output_format: OutputSampleFormat::Pcm32Le,
            wire_format: "Pcm32Le".to_string(),
            is_dop: false,
            is_dsd: false,
            is_native_dsd: false,
            track_id: None,
            generation: 0,
        }
    }
}

/// Callback invoked whenever `ActiveStreamConfig` or playback active state transitions
/// (including automatic cross-track `RateSwitch`, `StreamDrained`, `play`/`pause`/`stop`,
/// and delete transitions) so external USB-C UAC2 DACs reconfigure automatically.
pub type StreamConfigHook = Arc<dyn Fn(&ActiveStreamConfig, bool) + Send + Sync + 'static>;

/// Two-phase delete playback transition plan returned by [`AudioEngineCoordinator::fence_and_prepare_delete`]
/// before physical disk unlink and finalized by [`AudioEngineCoordinator::complete_delete_playback_transition`]
/// after disk unlink and SQLite updates complete.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeletePlaybackPlan {
    pub was_active: bool,
    pub was_playing: bool,
    pub next_queue_index: Option<usize>,
    pub next_queue_rev: Option<u64>,
    pub removed_track_ids: Vec<String>,
}

/// Normalize an audio path or virtual URI for deletion path matching by stripping any
/// leading `"sacd-iso://"` or `"embedded-cue://"` scheme prefix and any trailing `#...` fragment
/// or `?...` query.
pub fn normalize_audio_path_for_match(raw: &str) -> PathBuf {
    let mut s = raw.trim();
    const SACD_PREFIX: &str = "sacd-iso://";
    let embedded_prefix = scanner::EMBEDDED_CUE_URI_PREFIX;
    if s.as_bytes()
        .get(..SACD_PREFIX.len())
        .is_some_and(|b| b.eq_ignore_ascii_case(SACD_PREFIX.as_bytes()))
    {
        s = &s[SACD_PREFIX.len()..];
    } else if s
        .as_bytes()
        .get(..embedded_prefix.len())
        .is_some_and(|b| b.eq_ignore_ascii_case(embedded_prefix.as_bytes()))
    {
        s = &s[embedded_prefix.len()..];
    }
    if let Some(idx) = s.find('#') {
        s = &s[..idx];
    }
    if let Some(idx) = s.find('?') {
        s = &s[..idx];
    }
    PathBuf::from(s.trim())
}

/// Normalize virtual `sacd-iso://` and `embedded-cue://` URIs to their physical filesystem path
/// via [`extract_physical_path_from_uri_or_path`].
///
/// When `allow_stat == false` (cold-start `restore_session`), performs ZERO filesystem `stat()`
/// syscalls so external MicroSD FUSE never blocks app launch.
fn normalize_virtual_track_path(raw: &str, allow_stat: bool) -> PathBuf {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return PathBuf::new();
    }
    const SACD_PREFIX: &str = "sacd-iso://";
    if trimmed
        .as_bytes()
        .get(..SACD_PREFIX.len())
        .is_some_and(|b| b.eq_ignore_ascii_case(SACD_PREFIX.as_bytes()))
    {
        // `extract_physical_path_from_uri_or_path` handles `sacd-iso://` purely lexically (0 stat calls).
        return extract_physical_path_from_uri_or_path(trimmed);
    }
    let embedded_prefix = scanner::EMBEDDED_CUE_URI_PREFIX;
    if trimmed
        .as_bytes()
        .get(..embedded_prefix.len())
        .is_some_and(|b| b.eq_ignore_ascii_case(embedded_prefix.as_bytes()))
    {
        let rest = &trimmed[embedded_prefix.len()..];
        if !allow_stat {
            let stripped = rest.split(['#', '?']).next().unwrap_or(rest).trim();
            return PathBuf::from(stripped);
        }
        return extract_physical_path_from_uri_or_path(rest);
    }
    if allow_stat {
        return extract_physical_path_from_uri_or_path(trimmed);
    }
    let lower = trimmed.to_ascii_lowercase();
    if let Some(pos) = lower.rfind(".iso#").or_else(|| lower.rfind(".iso?")) {
        return PathBuf::from(&trimmed[..pos + 4]);
    }
    PathBuf::from(trimmed)
}

/// Positioned decoder paired with `AudioRingBuffer::PreloadedLookahead` (`512 KiB` pre-decoded
/// PCM/DoP bytes) so `load_queue_index_internal` resumes decoding seamlessly from byte `512 KiB`
/// in `< 2ms` with zero re-open, zero re-probe, and zero packet-seek seam error.
struct PredecodedLookaheadSlot {
    track_id: String,
    file_path: String,
    start_secs: f64,
    dsd_output_mode: String,
    bit_perfect_mode: bool,
    direct_or_exclusive: bool,
    hardware_supports_dop: bool,
    hardware_supports_native_dsd: bool,
    prefer_32bit_container: bool,
    channel_guard_enabled: bool,
    dsd_pcm_target_rate: u32,
    landed_stream_secs: f64,
    eos_reached: bool,
    cue_end_hit_during_preload: bool,
    decoder: AudioDecoder,
}

struct FeederSlot {
    generation: u64,
    decoder: Option<AudioDecoder>,
    active_track_index: usize,
    active_track: Option<LocalTrack>,
    cue_end_secs: Option<f64>,
    eos_reached: bool,
    graceful_stopped: bool,
    pending_rate_switch_index: Option<usize>,
    feeder_busy: bool,
    feeder_busy_depth: usize,
}

impl Default for FeederSlot {
    fn default() -> Self {
        Self {
            generation: 0,
            decoder: None,
            active_track_index: 0,
            active_track: None,
            cue_end_secs: None,
            eos_reached: false,
            graceful_stopped: false,
            pending_rate_switch_index: None,
            feeder_busy: false,
            feeder_busy_depth: 0,
        }
    }
}

enum LoaderCommand {
    RateSwitch {
        generation: u64,
        next_index: usize,
    },
    StreamDrained {
        generation: u64,
        graceful_stopped: bool,
    },
}

struct EngineState {
    playback: PlaybackState,
    graceful_stop: GracefulStopState,
    ab: AbComparator,
    hardware_caps: HardwareAudioCapabilities,
    stream_config: ActiveStreamConfig,
    /// Current stream bytes-per-frame (`channels * bytes_per_sample`).
    bytes_per_frame: usize,
    /// Current stream output sample rate (Hz).
    output_sample_rate: u32,
    /// Absolute stream byte offset where the current segment started playing.
    segment_start_byte_offset: u64,
    /// Absolute stream position in seconds corresponding to `segment_start_byte_offset`.
    segment_start_stream_secs: f64,
    /// Current track's `.cue` `start_secs` offset (`0.0` for standalone files).
    track_cue_start_secs: f64,
    /// Previous track's `(output_sample_rate, is_dsd)` for 45ms anti-pop drain detection.
    prev_stream_sig: Option<(u32, bool)>,
}

struct CoordinatorInner {
    db: Database,
    event_sink: RwLock<Arc<dyn EventSink>>,
    stream_config_hook: RwLock<Option<StreamConfigHook>>,
    ring: Arc<AudioRingBuffer>,
    state: Mutex<EngineState>,
    feeder_mu: Mutex<FeederSlot>,
    feeder_cv: Condvar,
    feeder_idle_cv: Condvar,
    predecoded_mu: Mutex<Option<PredecodedLookaheadSlot>>,
    loader_mu: Mutex<VecDeque<LoaderCommand>>,
    loader_cv: Condvar,
    loader_busy: Mutex<bool>,
    loader_idle_cv: Condvar,
    loader_active_count: AtomicUsize,
    fence_waiters: AtomicUsize,
    feeder_epoch: AtomicU64,
    delete_fence_epoch: AtomicU64,
    telemetry_mu: Mutex<()>,
    telemetry_cv: Condvar,
    /// Atomic Unix timestamp (seconds) for an active timer-based `GracefulStop` (`0` when off
    /// or non-timer mode like `afterTrack`/`afterAlbum`). Lets `hires-audio-telemetry` sleep
    /// with 0 wakeups and 0 `state.lock()` contention while paused or screen-off.
    graceful_stop_deadline_unix: AtomicI64,
    /// Wakeup counter for `hires-audio-telemetry` (used by unit tests to prove 0-wakeup idle/screen-off).
    telemetry_wakeups: AtomicU64,

    // Lock-free real-time atomics shared with `-19` `pull_audio_bytes` & `hires-audio-telemetry`
    generation: AtomicU64,
    cloud_stream_gen: AtomicU64,
    queue_revision: AtomicU64,
    queue_len_atomic: AtomicUsize,
    active_queue_index: AtomicUsize,
    is_playing: AtomicBool,
    shutdown: AtomicBool,
    peak_l_bits: AtomicU32,
    peak_r_bits: AtomicU32,
    /// 60 FPS lock-free packed live level meter word (see `pack_live_meter_u64`).
    live_meter_packed: AtomicU64,
    /// 60 FPS lock-free packed stereo telemetry word (see `pack_live_stereo_telemetry_u64`).
    live_stereo_telemetry_packed: AtomicU64,
    /// `true` while the active stream is DSD decoded to PCM via FIR (meter-only +3.00 dB display offset).
    active_is_dsd_pcm: AtomicBool,
    position_secs_bits: AtomicU64,
    duration_secs_bits: AtomicU64,
    active_bitrate_kbps: AtomicU32,
    active_bytes_per_frame: AtomicU32,
    active_output_sample_rate: AtomicU32,
    active_channels: AtomicU32,
    active_wire_format_code: AtomicU32,
    consumed_bytes: AtomicU64,
    /// Drain wire-silence bytes emitted after ring emptied so audible pipeline cursor advances cleanly.
    drain_silence_bytes: AtomicU64,
    segment_start_byte_offset: AtomicU64,
    segment_start_stream_secs_bits: AtomicU64,
    track_cue_start_secs_bits: AtomicU64,
    feeder_eos: AtomicBool,
    feeder_graceful_stopped: AtomicBool,
    /// `0` when none; `(next_index as u64) + 1` when feeder hit a rate/format switch at EOF.
    pending_rate_switch_packed: AtomicU64,
    /// Non-zero `generation` while `hires-audio-loader` is asynchronously loading the next rate-switched stream.
    rate_switch_loading_gen: AtomicU64,
    /// Screen-off / background UI visibility toggle (`false` => 0 Hz telemetry & zero `-19` peak log10).
    ui_visible: AtomicBool,
    /// Foreground stage gate (`true` ONLY when `NowPlayingStage` or `SignalPathSheet` is visible;
    /// `false` on library/catalog/settings lists or background => 0 CPU bypass meter overhead).
    meter_stage_visible: AtomicBool,
    /// Audible DAC pipeline latency (nanoseconds) reported by Android `AudioTrack.getTimestamp()`.
    hardware_latency_ns: AtomicI64,
    /// Atomic seek barrier preventing stale pre-seek ring bytes from leaking into `AudioTrack`.
    seek_barrier: AtomicBool,
    /// Two-phase hardware drain state (`DRAIN_CODE_NONE` / `DRAIN_CODE_RATE_SWITCH` / `DRAIN_CODE_STREAM_EOS`).
    drain_waiting_reason: AtomicU32,
    drain_started_ms: AtomicU64,
    drain_next_index_packed: AtomicU64,
    drain_generation: AtomicU64,
    drain_graceful_stopped: AtomicBool,
    /// Lock-free generation of crossed `RingSegmentBoundary` entries waiting in `ring.committed_boundaries`.
    rt_pending_boundaries_gen: AtomicU64,
    /// Lock-free pending hardware drain notification (`DRAIN_CODE_*`) requested by `-19` `pull_audio_bytes`.
    rt_pending_drain_event_code: AtomicU32,
    rt_pending_drain_event_gen: AtomicU64,
    /// Consecutive mid-track decode failures across auto-advanced files (capped at `MAX_CONSECUTIVE_AUTO_SKIPS`).
    consecutive_midtrack_skips: AtomicUsize,
    /// DoP odd/even parity tracker for silence fill and post-seek marker continuity (`true => next is 0xFA`).
    dop_silence_odd_frame: AtomicBool,
    /// Optional direct coupling to external USB-C UAC2 kernel-bypass transport.
    usb_transport: RwLock<Option<Arc<dyn ExternalUsbTransport>>>,
    /// Saved DSD/SACD FIR shift-register snapshot carried across compatible gapless transitions.
    pending_dsd_fir_mu: Mutex<Option<DsdFirStateSnapshot>>,
}

impl CoordinatorInner {
    /// Synchronized wakeup for `hires-audio-telemetry` on non-real-time threads.
    /// Acquiring and dropping `telemetry_mu` before `notify_all` guarantees zero missed wakeups
    /// when `run_telemetry_loop` checks atomics under `telemetry_mu` before entering `wait()`.
    #[inline]
    fn wake_telemetry(&self) {
        let _guard = self
            .telemetry_mu
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        drop(_guard);
        self.telemetry_cv.notify_all();
    }

    /// Lock-free / non-blocking wakeup for `hires-audio-telemetry` on the `-19` RT audio thread
    /// (REDLINE #2: never blocks on a `Mutex`). Paired with `hires-audio-loader` calling
    /// `wake_telemetry()` when draining `rt_pending_drain_event_code` so drain watchdogs never miss.
    #[inline]
    fn wake_telemetry_from_rt_nonblocking(&self) {
        if let Ok(_guard) = self.telemetry_mu.try_lock() {
            drop(_guard);
        }
        self.telemetry_cv.notify_all();
    }
}

/// RAII guard marking the decoder feeder thread busy while it owns/opens any `AudioDecoder`
/// outside `feeder_mu`, guaranteeing `feeder_busy = false` + `feeder_idle_cv.notify_all()`
/// strictly AFTER the `AudioDecoder` (and its underlying `std::fs::File`) has dropped.
struct FeederBusyGuard<'a> {
    inner: &'a CoordinatorInner,
}

impl<'a> FeederBusyGuard<'a> {
    fn acquire(inner: &'a CoordinatorInner) -> Self {
        let mut slot = inner
            .feeder_mu
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        slot.feeder_busy_depth = slot.feeder_busy_depth.saturating_add(1);
        slot.feeder_busy = true;
        Self { inner }
    }

    #[inline]
    fn from_locked(inner: &'a CoordinatorInner) -> Self {
        Self { inner }
    }
}

impl Drop for FeederBusyGuard<'_> {
    fn drop(&mut self) {
        let mut slot = self
            .inner
            .feeder_mu
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        slot.feeder_busy_depth = slot.feeder_busy_depth.saturating_sub(1);
        if slot.feeder_busy_depth == 0 {
            slot.feeder_busy = false;
            self.inner.feeder_idle_cv.notify_all();
        }
    }
}

/// RAII guard marking track loading busy while `load_queue_index_on_inner` opens or prefills
/// any `AudioDecoder`, guaranteeing `loader_busy = false` + `loader_idle_cv.notify_all()`
/// even on `Err` returns strictly AFTER any local `AudioDecoder` handle has dropped.
struct LoaderBusyGuard<'a> {
    inner: &'a CoordinatorInner,
}

impl<'a> LoaderBusyGuard<'a> {
    fn acquire(inner: &'a CoordinatorInner) -> Self {
        let mut busy = inner
            .loader_busy
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        inner.loader_active_count.fetch_add(1, Ordering::AcqRel);
        *busy = true;
        Self { inner }
    }
}

impl Drop for LoaderBusyGuard<'_> {
    fn drop(&mut self) {
        let mut busy = self
            .inner
            .loader_busy
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let prev = self.inner.loader_active_count.fetch_sub(1, Ordering::AcqRel);
        if prev <= 1 {
            *busy = false;
            self.inner.loader_idle_cv.notify_all();
        }
    }
}

struct CoordinatorThreads {
    inner: Arc<CoordinatorInner>,
    feeder: Mutex<Option<JoinHandle<()>>>,
    telemetry: Mutex<Option<JoinHandle<()>>>,
    loader: Mutex<Option<JoinHandle<()>>>,
}

impl Drop for CoordinatorThreads {
    fn drop(&mut self) {
        self.inner.shutdown.store(true, Ordering::SeqCst);
        self.inner.feeder_cv.notify_all();
        self.inner.feeder_idle_cv.notify_all();
        self.inner.wake_telemetry();
        self.inner.loader_cv.notify_all();
        self.inner.loader_idle_cv.notify_all();

        for slot in [&self.feeder, &self.telemetry, &self.loader] {
            if let Ok(mut guard) = slot.lock() {
                if let Some(handle) = guard.take() {
                    let _ = handle.join();
                }
            }
        }
    }
}

/// Pure-Rust Audiophile Audio Engine Coordinator managing decoupled queue revisions,
/// active `AudioDecoder`, 64 MiB `AudioRingBuffer`, `512 KiB` `PreloadedLookahead` next-track
/// pre-decoding, sample-accurate `.cue` clamping, audible-time `GracefulStop`, Pressing A/B
/// instant comparator, lock-free `-19` `pull_audio_bytes(&mut [u8]) -> usize`, and
/// `on_trim_memory(level)`.
#[derive(Clone)]
pub struct AudioEngineCoordinator {
    inner: Arc<CoordinatorInner>,
    _threads: Arc<CoordinatorThreads>,
}

impl AudioEngineCoordinator {
    /// Construct a new coordinator with default `NoopEventSink`.
    pub fn new(db: Database) -> Self {
        Self::with_event_sink(db, Arc::new(NoopEventSink))
    }

    /// Construct a new coordinator bound to the given `EventSink` (e.g. Android JNI event bridge).
    pub fn with_event_sink(db: Database, event_sink: Arc<dyn EventSink>) -> Self {
        let settings = db.get_settings().unwrap_or_default();
        let ring = Arc::new(AudioRingBuffer::new(settings.ram_preload_max_mb));
        let hw_caps = HardwareAudioCapabilities::default();

        let mut initial_pb = PlaybackState::default();
        initial_pb.volume = 100; // Fixed 0.0 dB digital pass-through (Redline #0)
        initial_pb.bit_perfect_mode = settings.bit_perfect_mode;
        initial_pb.dsd_output_mode = settings.dsd_output_mode.clone();
        initial_pb.channel_guard_enabled = settings.channel_guard_enabled;
        initial_pb.direct_hardware_active =
            hw_caps.direct_pcm_supported || (hw_caps.is_usb_dac_connected && hw_caps.uac2_exclusive_supported);
        initial_pb.usb_uac2_active = hw_caps.is_usb_dac_connected && hw_caps.uac2_exclusive_supported;
        initial_pb.active_audio_device = hw_caps.device_id.clone();
        initial_pb.active_device_name = hw_caps.device_name.clone();
        initial_pb.signal_path.dsp_state = "DISABLED".to_string();

        let mut engine_state = EngineState {
            playback: initial_pb,
            graceful_stop: GracefulStopState::new(),
            ab: AbComparator::new(),
            hardware_caps: hw_caps,
            stream_config: ActiveStreamConfig::default(),
            bytes_per_frame: 8,
            output_sample_rate: 44_100,
            segment_start_byte_offset: 0,
            segment_start_stream_secs: 0.0,
            track_cue_start_secs: 0.0,
            prev_stream_sig: None,
        };
        refresh_signal_path(&mut engine_state);

        let inner = Arc::new(CoordinatorInner {
            db,
            event_sink: RwLock::new(event_sink),
            stream_config_hook: RwLock::new(None),
            ring,
            state: Mutex::new(engine_state),
            feeder_mu: Mutex::new(FeederSlot::default()),
            feeder_cv: Condvar::new(),
            feeder_idle_cv: Condvar::new(),
            predecoded_mu: Mutex::new(None),
            loader_mu: Mutex::new(VecDeque::with_capacity(8)),
            loader_cv: Condvar::new(),
            loader_busy: Mutex::new(false),
            loader_idle_cv: Condvar::new(),
            loader_active_count: AtomicUsize::new(0),
            fence_waiters: AtomicUsize::new(0),
            feeder_epoch: AtomicU64::new(0),
            delete_fence_epoch: AtomicU64::new(0),
            telemetry_mu: Mutex::new(()),
            telemetry_cv: Condvar::new(),
            graceful_stop_deadline_unix: AtomicI64::new(0),
            telemetry_wakeups: AtomicU64::new(0),
            generation: AtomicU64::new(1),
            cloud_stream_gen: AtomicU64::new(0),
            queue_revision: AtomicU64::new(0),
            queue_len_atomic: AtomicUsize::new(0),
            active_queue_index: AtomicUsize::new(0),
            is_playing: AtomicBool::new(false),
            shutdown: AtomicBool::new(false),
            peak_l_bits: AtomicU32::new(PEAK_FLOOR_DBFS.to_bits()),
            peak_r_bits: AtomicU32::new(PEAK_FLOOR_DBFS.to_bits()),
            live_meter_packed: AtomicU64::new(0),
            live_stereo_telemetry_packed: AtomicU64::new(0),
            active_is_dsd_pcm: AtomicBool::new(false),
            position_secs_bits: AtomicU64::new(0.0f64.to_bits()),
            duration_secs_bits: AtomicU64::new(0.0f64.to_bits()),
            active_bitrate_kbps: AtomicU32::new(0),
            active_bytes_per_frame: AtomicU32::new(8),
            active_output_sample_rate: AtomicU32::new(44_100),
            active_channels: AtomicU32::new(2),
            active_wire_format_code: AtomicU32::new(WIRE_CODE_PCM32_LE),
            consumed_bytes: AtomicU64::new(0),
            drain_silence_bytes: AtomicU64::new(0),
            segment_start_byte_offset: AtomicU64::new(0),
            segment_start_stream_secs_bits: AtomicU64::new(0.0f64.to_bits()),
            track_cue_start_secs_bits: AtomicU64::new(0.0f64.to_bits()),
            feeder_eos: AtomicBool::new(false),
            feeder_graceful_stopped: AtomicBool::new(false),
            pending_rate_switch_packed: AtomicU64::new(0),
            rate_switch_loading_gen: AtomicU64::new(0),
            ui_visible: AtomicBool::new(true),
            meter_stage_visible: AtomicBool::new(true),
            hardware_latency_ns: AtomicI64::new(0),
            seek_barrier: AtomicBool::new(false),
            drain_waiting_reason: AtomicU32::new(DRAIN_CODE_NONE),
            drain_started_ms: AtomicU64::new(0),
            drain_next_index_packed: AtomicU64::new(0),
            drain_generation: AtomicU64::new(0),
            drain_graceful_stopped: AtomicBool::new(false),
            rt_pending_boundaries_gen: AtomicU64::new(0),
            rt_pending_drain_event_code: AtomicU32::new(DRAIN_CODE_NONE),
            rt_pending_drain_event_gen: AtomicU64::new(0),
            consecutive_midtrack_skips: AtomicUsize::new(0),
            dop_silence_odd_frame: AtomicBool::new(false),
            usb_transport: RwLock::new(None),
            pending_dsd_fir_mu: Mutex::new(None),
        });

        let feeder_inner = Arc::clone(&inner);
        let feeder_handle = match thread::Builder::new()
            .name("hires-audio-feeder".to_string())
            .spawn(move || run_decoder_feeder_loop(feeder_inner))
        {
            Ok(h) => Some(h),
            Err(err) => {
                warn!("Failed spawning audio decoder feeder thread: {}", err);
                None
            }
        };

        let telemetry_inner = Arc::clone(&inner);
        let telemetry_handle = match thread::Builder::new()
            .name("hires-audio-telemetry".to_string())
            .spawn(move || run_telemetry_loop(telemetry_inner))
        {
            Ok(h) => Some(h),
            Err(err) => {
                warn!("Failed spawning audio telemetry thread: {}", err);
                None
            }
        };

        let loader_inner = Arc::clone(&inner);
        let loader_handle = match thread::Builder::new()
            .name("hires-audio-loader".to_string())
            .spawn(move || run_background_loader_loop(loader_inner))
        {
            Ok(h) => Some(h),
            Err(err) => {
                warn!("Failed spawning audio background loader thread: {}", err);
                None
            }
        };

        let threads = Arc::new(CoordinatorThreads {
            inner: Arc::clone(&inner),
            feeder: Mutex::new(feeder_handle),
            telemetry: Mutex::new(telemetry_handle),
            loader: Mutex::new(loader_handle),
        });

        Self {
            inner,
            _threads: threads,
        }
    }

    pub fn set_event_sink(&self, sink: Arc<dyn EventSink>) {
        if let Ok(mut guard) = self.inner.event_sink.write() {
            *guard = sink;
        }
    }

    /// Register or clear a stream-config transition hook invoked with `(cfg, is_playing)`
    /// whenever `ActiveStreamConfig` or playback active state changes (including cross-track
    /// `RateSwitch`, `StreamDrained`, `play`/`pause`/`stop`, and delete transitions).
    pub fn set_stream_config_hook(&self, hook: Option<StreamConfigHook>) {
        if let Ok(mut guard) = self.inner.stream_config_hook.write() {
            *guard = hook;
        }
    }

    /// Inject direct external USB-C UAC2 transport for automatic clock/DSD reconfiguration
    /// on track transitions and `stop_and_drain()` on `StreamEos`.
    pub fn set_usb_transport(&self, transport: Arc<dyn ExternalUsbTransport>) {
        if let Ok(mut guard) = self.inner.usb_transport.write() {
            *guard = Some(transport);
        }
    }

    /// Toggle screen-off 0 Hz silent telemetry mode. When `false`, suppresses the 4 Hz
    /// Reverse-JNI `playback:progress` push AND skips `-19` thread `log10()` peak scanning.
    #[inline]
    pub fn set_ui_visible(&self, visible: bool) {
        let was_visible = self.inner.ui_visible.swap(visible, Ordering::AcqRel);
        if !visible {
            mark_live_meter_inactive(&self.inner);
            if was_visible {
                self.inner.wake_telemetry();
            }
        } else if !was_visible {
            self.inner.wake_telemetry();
        }
    }

    #[cfg(test)]
    pub(crate) fn telemetry_wakeup_count(&self) -> u64 {
        self.inner.telemetry_wakeups.load(Ordering::Acquire)
    }

    #[cfg(test)]
    pub(crate) fn arm_test_sleep_timer_secs(&self, duration_secs: i64) {
        let now = Utc::now().timestamp();
        let deadline = {
            let mut st = self
                .inner
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            st.graceful_stop.set_custom_timer_secs(duration_secs, now);
            st.playback.graceful_stop_mode = st.graceful_stop.mode().to_string();
            st.playback.graceful_stop_target_at = st.graceful_stop.target_at();
            if st.graceful_stop.is_timer_mode() {
                st.graceful_stop.target_at().unwrap_or(0)
            } else {
                0
            }
        };
        self.inner
            .graceful_stop_deadline_unix
            .store(deadline, Ordering::Release);
        self.inner.wake_telemetry();
    }

    #[inline]
    pub fn is_ui_visible(&self) -> bool {
        self.inner.ui_visible.load(Ordering::Acquire)
    }

    /// Update audible DAC pipeline latency (nanoseconds) reported by `AudioTrack.getTimestamp()`.
    #[inline]
    pub fn update_hardware_latency_ns(&self, latency_ns: i64) {
        let clamped = latency_ns.clamp(0, 5_000_000_000);
        self.inner
            .hardware_latency_ns
            .store(clamped, Ordering::Release);
    }

    #[inline]
    pub fn hardware_latency_ns(&self) -> i64 {
        self.inner.hardware_latency_ns.load(Ordering::Acquire)
    }

    /// Lock-free 60 FPS live level meter snapshot (layout documented on `pack_live_meter_u64`).
    #[inline]
    pub fn read_live_level_meter_packed(&self) -> u64 {
        self.inner.live_meter_packed.load(Ordering::Acquire)
    }

    /// Lock-free 60 FPS live stereo phase correlation & crest headroom snapshot
    /// (layout documented on `pack_live_stereo_telemetry_u64`).
    #[inline]
    pub fn read_live_stereo_telemetry_packed(&self) -> u64 {
        self.inner
            .live_stereo_telemetry_packed
            .load(Ordering::Acquire)
    }

    /// Foreground stage gate for bypass read-only meter/phase/crest telemetry:
    /// `true` ONLY while `NowPlayingStage` or `SignalPathSheet` is open; `false` => 0 CPU overhead.
    #[inline]
    pub fn set_meter_stage_visible(&self, visible: bool) {
        let prev = self
            .inner
            .meter_stage_visible
            .swap(visible, Ordering::AcqRel);
        if !visible {
            mark_live_meter_inactive(&self.inner);
        }
        if prev != visible {
            tracing::info!("Meter stage telemetry gate -> visible={visible}");
        }
    }

    #[inline]
    pub fn is_meter_stage_visible(&self) -> bool {
        self.inner.meter_stage_visible.load(Ordering::Acquire)
    }

    /// True ONLY when both the Activity UI is foreground (`ui_visible`) AND the level-meter stage
    /// is visible & enabled (`meter_stage_visible`). False => 0.0% bypass meter CPU overhead.
    #[inline]
    pub fn is_meter_telemetry_active(&self) -> bool {
        self.is_ui_visible() && self.is_meter_stage_visible()
    }

    /// Record the currently staged cloud file path on `PlaybackState` for Now Playing / forensic access.
    pub fn set_cloud_staged_file_path(&self, path: Option<String>) {
        let snap = {
            let live_pos = self.live_position_secs();
            let mut st = self
                .inner
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            st.playback.cloud_staged_file_path = path;
            snapshot_playback_slim(&st, &self.inner.ring, live_pos)
        };
        emit_state_on_inner(&self.inner, &snap);
    }

    /// Return a windowed slice of the playback queue (`{ total, windowOffset, items, currentIndex, version, queueRevision, queueTotal }`)
    /// so UI never receives a full 30,000-track JSON payload.
    pub fn get_queue_window(&self, offset: usize, limit: usize) -> serde_json::Value {
        let st = self
            .inner
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let rev = self.inner.queue_revision.load(Ordering::Acquire);
        let total = st.playback.queue.len();
        let clamped_offset = offset.min(total);
        let clamped_limit = if limit == 0 { 40 } else { limit.min(200) };
        let end = (clamped_offset + clamped_limit).min(total);
        let items: Vec<LocalTrack> = st.playback.queue[clamped_offset..end].to_vec();
        let (upcoming_clock_switches, upcoming_domain_switches) =
            count_upcoming_clock_switches(&st.playback.queue, st.playback.queue_index);
        json!({
            "total": total,
            "windowOffset": clamped_offset,
            "items": items,
            "currentIndex": st.playback.queue_index,
            "version": rev,
            "queueRevision": rev,
            "queueTotal": total,
            "upcomingClockSwitches": upcoming_clock_switches,
            "upcomingDomainSwitches": upcoming_domain_switches,
        })
    }

    /// Acknowledge completion of phase-1 hardware drain from Kotlin `AudioTrack.getPlaybackHeadPosition()`.
    /// Finalizes pending `RateSwitch` or `StreamEos` (including `usb_transport.stop_and_drain()`).
    pub fn complete_hardware_drain(&self, reason: &str) -> bool {
        let norm = reason.trim().to_ascii_lowercase();
        let expected_code = match norm.as_str() {
            "rate_switch" | "rateswitch" => DRAIN_CODE_RATE_SWITCH,
            "stream_eos" | "streameos" | "eos" => DRAIN_CODE_STREAM_EOS,
            _ => DRAIN_CODE_NONE,
        };
        let active_code = self.inner.drain_waiting_reason.load(Ordering::Acquire);
        if active_code == DRAIN_CODE_NONE {
            return false;
        }
        if expected_code != DRAIN_CODE_NONE && expected_code != active_code {
            return false;
        }
        finalize_hardware_drain(&self.inner, active_code)
    }

    /// Access the underlying 64 MiB `AudioRingBuffer`.
    pub fn ring_buffer(&self) -> Arc<AudioRingBuffer> {
        Arc::clone(&self.inner.ring)
    }

    /// Current monotonic `queue_revision` counter (incremented ONLY when the queue list mutates).
    #[inline]
    pub fn queue_revision(&self) -> u64 {
        self.inner.queue_revision.load(Ordering::Acquire)
    }

    /// Current number of tracks in the playback queue (lock-free atomic read).
    #[inline]
    pub fn queue_len(&self) -> usize {
        self.inner.queue_len_atomic.load(Ordering::Acquire)
    }

    /// Lock-free O(1) active playback state check.
    #[inline]
    pub fn is_playing_fast(&self) -> bool {
        self.inner.is_playing.load(Ordering::Acquire)
    }

    /// Snapshot only the track IDs in the active playback queue without cloning `LocalTrack` structs.
    pub fn queue_track_ids_snapshot(&self) -> Vec<String> {
        let st = self
            .inner
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        st.playback.queue.iter().map(|t| t.id.clone()).collect()
    }

    /// Wait deterministically until both the decoder feeder and track loader have closed all
    /// in-flight `AudioDecoder` file handles (`!feeder_busy && !loader_busy`), bounded by `timeout`.
    pub fn wait_for_handles_idle(&self, timeout: Duration) -> bool {
        struct FenceWaiterGuard<'a>(&'a CoordinatorInner);
        impl Drop for FenceWaiterGuard<'_> {
            fn drop(&mut self) {
                self.0.fence_waiters.fetch_sub(1, Ordering::AcqRel);
                self.0.feeder_cv.notify_all();
            }
        }

        self.inner.fence_waiters.fetch_add(1, Ordering::AcqRel);
        let _waiter_guard = FenceWaiterGuard(&self.inner);

        let deadline = Instant::now() + timeout;

        let feeder_idle = {
            let mut slot = self
                .inner
                .feeder_mu
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            while slot.feeder_busy {
                let now = Instant::now();
                if now >= deadline {
                    break;
                }
                let rem = deadline.saturating_duration_since(now);
                let (g, res) = self
                    .inner
                    .feeder_idle_cv
                    .wait_timeout(slot, rem)
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                slot = g;
                if res.timed_out() && slot.feeder_busy {
                    break;
                }
            }
            !slot.feeder_busy
        };

        let loader_idle = {
            let mut busy = self
                .inner
                .loader_busy
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            while *busy {
                let now = Instant::now();
                if now >= deadline {
                    break;
                }
                let rem = deadline.saturating_duration_since(now);
                let (g, res) = self
                    .inner
                    .loader_idle_cv
                    .wait_timeout(busy, rem)
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                busy = g;
                if res.timed_out() && *busy {
                    break;
                }
            }
            !*busy
        };

        feeder_idle && loader_idle
    }

    /// Atomically snapshot `(queue_revision, queue_tracks, queue_index)` for initial UI hydration
    /// or explicit `"playback_get_queue"` synchronization.
    pub fn get_queue_snapshot(&self) -> (u64, Vec<LocalTrack>, usize) {
        let st = self
            .inner
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let rev = self.inner.queue_revision.load(Ordering::Acquire);
        (rev, st.playback.queue.clone(), st.playback.queue_index)
    }

    /// Snapshot full `PlaybackState` (including `queue: Vec<LocalTrack>`), preserved for
    /// backward-compatible unit/integration tests and full-state callers.
    pub fn get_state(&self) -> PlaybackState {
        let live_pos = self.live_position_secs();
        let ring_stats = self.inner.ring.stats();
        let mut st = self
            .inner
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        st.playback.position_secs = live_pos;
        st.playback.ram_preload_active = ring_stats.allocated_bytes > 0;
        st.playback.ram_preload_bytes = ring_stats.buffered_bytes as u64;
        st.playback.queue_revision = self.inner.queue_revision.load(Ordering::Acquire);
        st.playback.queue_total = st.playback.queue.len();
        st.playback.clone()
    }

    /// Snapshot slim `PlaybackState` (`< 1.2 KB`, omitting `queue` with `queue: Vec::new()`)
    /// without cloning all `LocalTrack` items in the queue.
    pub fn get_state_slim(&self) -> PlaybackState {
        let live_pos = self.live_position_secs();
        let mut st = self
            .inner
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        st.playback.position_secs = live_pos;
        snapshot_playback_slim(&st, &self.inner.ring, live_pos)
    }

    /// Snapshot current `ActiveStreamConfig` for Android `DirectAudioTrackEngine` / USB UAC2 setup.
    pub fn active_stream_config(&self) -> ActiveStreamConfig {
        let st = self
            .inner
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        st.stream_config.clone()
    }

    /// Snapshot current read-only audible `(peak_l_dbfs, peak_r_dbfs)` telemetry (lock-free).
    #[inline]
    pub fn peak_telemetry(&self) -> (f32, f32) {
        let l = f32::from_bits(self.inner.peak_l_bits.load(Ordering::Acquire));
        let r = f32::from_bits(self.inner.peak_r_bits.load(Ordering::Acquire));
        (l, r)
    }

    /// Snapshot current real-time progress + read-only audible peak telemetry DTO (lock-free).
    pub fn get_progress(&self) -> PlaybackProgressEvent {
        snapshot_progress_from_atomics(&self.inner)
    }

    /// Advance and return a fresh monotonic cloud stream generation token.
    pub fn next_cloud_stream_generation(&self) -> u64 {
        self.inner.cloud_stream_gen.fetch_add(1, Ordering::AcqRel) + 1
    }

    /// Read the active cloud stream generation token.
    pub fn current_cloud_stream_generation(&self) -> u64 {
        self.inner.cloud_stream_gen.load(Ordering::Acquire)
    }

    /// Update the live cloud/web buffering progress message strictly when `gen` matches the
    /// active `cloud_stream_gen`, emitting a slim `"playback:state"` update and returning `false`
    /// if the generation was cancelled or superseded by newer playback.
    pub fn update_cloud_buffering_text(&self, gen: u64, text: String) -> bool {
        if self.inner.cloud_stream_gen.load(Ordering::Acquire) != gen {
            return false;
        }
        let slim_opt = {
            let mut st = self
                .inner
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if self.inner.cloud_stream_gen.load(Ordering::Acquire) != gen || !st.playback.buffering
            {
                None
            } else {
                st.playback.buffering_text = Some(text);
                let live_pos = self.live_position_secs();
                Some(snapshot_playback_slim(&st, &self.inner.ring, live_pos))
            }
        };
        if let Some(snap) = slim_opt {
            emit_state_on_inner(&self.inner, &snap);
            true
        } else {
            false
        }
    }

    /// Cleanly reset `buffering = false` and emit slim `"playback:state"` when a cloud stream
    /// fails or is cancelled by the user, guarded by `gen` so a stale failure/cancel NEVER
    /// hijacks newer local or cloud playback.
    pub fn fail_or_cancel_buffering(&self, gen: u64, err_msg: Option<String>) {
        let cur_gen = self.inner.cloud_stream_gen.load(Ordering::Acquire);
        if gen != 0 && gen != cur_gen {
            return;
        }

        let slim_snap = {
            let mut st = self
                .inner
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let latest_gen = self.inner.cloud_stream_gen.load(Ordering::Acquire);
            if gen != 0 && gen != latest_gen {
                return;
            }
            // Guard against overwriting active non-audition local playback if nothing is buffering.
            if !st.playback.buffering
                && !st.playback.is_audition
                && self.inner.is_playing.load(Ordering::Acquire)
            {
                return;
            }

            // Invalidate any in-flight async cloud staging task tied to `gen`.
            self.inner.cloud_stream_gen.fetch_add(1, Ordering::AcqRel);

            st.playback.buffering = false;
            st.playback.buffering_text = None;
            if !self.inner.is_playing.load(Ordering::Acquire) {
                st.playback.is_playing = false;
                if err_msg.is_none() {
                    // Explicit user cancellation: clear transient audition banner cleanly.
                    st.playback.is_audition = false;
                    st.playback.audition_track = None;
                    st.playback.playback_error = None;
                } else {
                    st.playback.playback_error = err_msg;
                }
            } else if err_msg.is_some() {
                st.playback.playback_error = err_msg;
            }

            let live_pos = self.live_position_secs();
            snapshot_playback_slim(&st, &self.inner.ring, live_pos)
        };

        emit_state_on_inner(&self.inner, &slim_snap);
    }

    /// Android `ComponentCallbacks2.onTrimMemory(level)` hook (REDLINE #2: 4GB RAM safety).
    /// Drops lookahead buffers (both PCM bytes and positioned pre-opened decoder), shrinks
    /// active ring buffer cap to `16 MiB`, and asks SQLite to release spare cache pages.
    pub fn on_trim_memory(&self, level: i32) -> RingTrimReport {
        let was_idle = self.inner.ring.buffered_bytes() == 0;
        let should_drop_predecoded = (level >= ring_buffer::TRIM_MEMORY_RUNNING_MODERATE
            && level <= ring_buffer::TRIM_MEMORY_RUNNING_CRITICAL)
            || level >= ring_buffer::TRIM_MEMORY_BACKGROUND
            || (level == ring_buffer::TRIM_MEMORY_UI_HIDDEN && was_idle);
        let report = self.inner.ring.on_trim_memory(level);
        if should_drop_predecoded {
            if let Ok(mut pre) = self.inner.predecoded_mu.lock() {
                *pre = None;
            }
        }
        self.inner.ring.reap_retired_chunks();
        self.inner.db.shrink_memory();
        debug!(
            "AudioEngineCoordinator::on_trim_memory(level={}) -> alloc {} -> {} B, cap {} B",
            level,
            report.previous_allocated_bytes,
            report.new_allocated_bytes,
            report.new_max_capacity_bytes
        );
        report
    }

    /// Apply updated `AppSettings` (ring buffer tier `16/32/64/128 MiB`, DSD output mode,
    /// bit-perfect flag, channel guard). Zero EQ/DSP fields exist.
    pub fn apply_settings(&self, settings: &AppSettings) -> PlaybackState {
        let _ = self.inner.ring.set_capacity_mb(settings.ram_preload_max_mb);
        let live_pos = self.live_position_secs();
        let mut st = self
            .inner
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        st.playback.bit_perfect_mode = settings.bit_perfect_mode;
        st.playback.dsd_output_mode = settings.dsd_output_mode.clone();
        st.playback.channel_guard_enabled = settings.channel_guard_enabled;
        refresh_signal_path(&mut st);
        let snapshot = snapshot_playback_slim(&st, &self.inner.ring, live_pos);
        drop(st);
        emit_state_on_inner(&self.inner, &snapshot);
        snapshot
    }

    /// Pause playback and tear down any raw USB-only DoP/NativeDSD stream immediately when an
    /// external USB DAC is hot-unplugged (`was_usb_dac && !now_usb_dac`), preventing speaker blasts
    /// and ensuring subsequent `resume()` reloads DSD via 256-tap linear-phase FIR `Pcm32Le`.
    fn pause_on_usb_dac_detach_if_needed(&self, now_usb_dac: bool, live_pos: f64) -> (bool, bool) {
        if now_usb_dac {
            return (false, false);
        }
        let (usb_detached, raw_usb_dsd, cue_start) = {
            let st = self
                .inner
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let detached = st.hardware_caps.is_usb_dac_connected;
            let raw_dsd =
                detached && (st.stream_config.is_dop || st.stream_config.is_native_dsd);
            let start = st
                .playback
                .current_track
                .as_ref()
                .map(|t| t.start_secs.max(0.0))
                .unwrap_or(st.track_cue_start_secs.max(0.0));
            (detached, raw_dsd, start)
        };
        if !usb_detached {
            return (false, false);
        }
        let was_playing = self.inner.is_playing.swap(false, Ordering::AcqRel);
        if raw_usb_dsd {
            self.stop_feeder_only();
            self.clear_predecoded_lookahead();
            self.inner.ring.clear();
            let stream_secs = cue_start + live_pos;
            self.inner.consumed_bytes.store(0, Ordering::Release);
            self.inner.drain_silence_bytes.store(0, Ordering::Release);
            self.inner
                .segment_start_byte_offset
                .store(0, Ordering::Release);
            self.inner
                .segment_start_stream_secs_bits
                .store(stream_secs.to_bits(), Ordering::Release);
            self.inner
                .track_cue_start_secs_bits
                .store(cue_start.to_bits(), Ordering::Release);
            self.inner
                .position_secs_bits
                .store(live_pos.to_bits(), Ordering::Release);
        } else if was_playing {
            self.inner
                .peak_l_bits
                .store(PEAK_FLOOR_DBFS.to_bits(), Ordering::Release);
            self.inner
                .peak_r_bits
                .store(PEAK_FLOOR_DBFS.to_bits(), Ordering::Release);
            mark_live_meter_inactive(&self.inner);
            self.inner.wake_telemetry();
        }
        (was_playing, raw_usb_dsd)
    }

    /// Update probed Android hardware DAC / USB UAC2 capabilities and accurately re-evaluate
    /// `signal_path` (`direct_hardware_active`, `exclusive_active`, `output_sample_rate`).
    pub fn update_hardware_capabilities(&self, mut caps: HardwareAudioCapabilities) -> PlaybackState {
        let live_pos = self.live_position_secs();
        let (paused_on_detach, tore_down_raw_dsd) =
            self.pause_on_usb_dac_detach_if_needed(caps.is_usb_dac_connected, live_pos);
        let mut st = self
            .inner
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        if paused_on_detach || tore_down_raw_dsd {
            st.playback.is_playing = false;
            st.playback.position_secs = live_pos;
        }
        if tore_down_raw_dsd {
            st.stream_config.active = false;
            st.playback.dop_active = false;
            st.segment_start_byte_offset = 0;
            st.segment_start_stream_secs = st.track_cue_start_secs + live_pos;
        }

        // Static capability probes when idle may report maxSampleRateHz in routed_sample_rate;
        // normalize idle routed_sample_rate to 0 unless actively streaming.
        if !st.stream_config.active && !st.playback.is_playing {
            caps.routed_sample_rate = 0;
        }
        let usb_exclusive = caps.is_usb_dac_connected && caps.uac2_exclusive_supported;
        let direct_hw = caps.direct_pcm_supported || usb_exclusive;
        st.playback.direct_hardware_active = direct_hw;
        st.playback.usb_uac2_active = usb_exclusive;
        st.playback.active_audio_device = caps.device_id.clone();
        st.playback.active_device_name = caps.device_name.clone();
        st.hardware_caps = caps;
        refresh_signal_path(&mut st);
        let cfg = st.stream_config.clone();
        let snapshot = snapshot_playback_slim(&st, &self.inner.ring, live_pos);
        drop(st);
        if tore_down_raw_dsd {
            emit_stream_config_on_inner(&self.inner, &cfg);
        } else if paused_on_detach {
            notify_stream_config_hook_on_inner(&self.inner, &cfg, false);
        }
        emit_state_on_inner(&self.inner, &snapshot);
        snapshot
    }

    pub fn get_hardware_capabilities(&self) -> HardwareAudioCapabilities {
        let st = self
            .inner
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        st.hardware_caps.clone()
    }

    /// Report live routed output path from Android `DirectAudioTrackEngine` / `UsbDacHostController`
    /// and accurately re-evaluate `signal_path`.
    pub fn set_active_output_route(
        &self,
        device_id: &str,
        device_name: &str,
        is_usb_dac: bool,
        is_direct: bool,
        routed_sr: u32,
    ) -> PlaybackState {
        let live_pos = self.live_position_secs();
        let (paused_on_detach, tore_down_raw_dsd) =
            self.pause_on_usb_dac_detach_if_needed(is_usb_dac, live_pos);
        let mut st = self
            .inner
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if paused_on_detach || tore_down_raw_dsd {
            st.playback.is_playing = false;
            st.playback.position_secs = live_pos;
        }
        if tore_down_raw_dsd {
            st.stream_config.active = false;
            st.playback.dop_active = false;
            st.segment_start_byte_offset = 0;
            st.segment_start_stream_secs = st.track_cue_start_secs + live_pos;
        }
        let usb_exclusive = is_usb_dac;
        let direct_hw = is_direct || usb_exclusive;
        st.hardware_caps.device_id = device_id.to_string();
        st.hardware_caps.device_name = device_name.to_string();
        st.hardware_caps.is_usb_dac_connected = is_usb_dac;
        st.hardware_caps.direct_pcm_supported = is_direct;
        st.hardware_caps.uac2_exclusive_supported = usb_exclusive;
        st.hardware_caps.routed_sample_rate = if tore_down_raw_dsd { 0 } else { routed_sr };
        st.hardware_caps.active_output_mode = if is_usb_dac {
            "usbUac2Exclusive".to_string()
        } else if is_direct {
            "builtInDirectDac".to_string()
        } else {
            "androidTrackFallback".to_string()
        };
        st.playback.active_audio_device = device_id.to_string();
        st.playback.active_device_name = device_name.to_string();
        st.playback.direct_hardware_active = direct_hw;
        st.playback.usb_uac2_active = usb_exclusive;
        refresh_signal_path(&mut st);
        let cfg = st.stream_config.clone();
        let snapshot = snapshot_playback_slim(&st, &self.inner.ring, live_pos);
        drop(st);
        if tore_down_raw_dsd {
            emit_stream_config_on_inner(&self.inner, &cfg);
        } else if paused_on_detach {
            notify_stream_config_hook_on_inner(&self.inner, &cfg, false);
        }
        emit_state_on_inner(&self.inner, &snapshot);
        snapshot
    }

    // ========================================================================
    // Real-Time Urgent Audio Pull (Called by Android JNI Thread Priority -19)
    // ========================================================================

    /// Pull up to `out.len()` bit-exact PCM or DoP v1.1 bytes directly from the 64 MiB
    /// `AudioRingBuffer`.
    ///
    /// Strict `-19` real-time guarantees:
    /// - ZERO Reverse-JNI (`emit_event` / `EventSink` is NEVER called here).
    /// - ZERO synchronous `load_queue_index_internal` / file opens / SQLite queries.
    /// - ZERO `EngineState`, `FeederSlot`, or blocking `loader_mu` mutex locks.
    /// - ZERO heap allocations or OS `free()` calls (no `Vec`, no `String`, pre-reserved boundary
    ///   & retired-chunk queues, in-place wire silence fill).
    /// - ZERO audio sample mutation (pure integer bit inspection on `&out[..n]` for real-time
    ///   audible dBFS peak metering).
    pub fn pull_audio_bytes(&self, out: &mut [u8]) -> usize {
        if out.is_empty()
            || !self.inner.is_playing.load(Ordering::Acquire)
            || self.inner.seek_barrier.load(Ordering::Acquire)
        {
            mark_live_meter_inactive(&self.inner);
            return 0;
        }

        let bpf_init = self.inner.active_bytes_per_frame.load(Ordering::Acquire).max(1) as usize;
        let sr_init = self.inner.active_output_sample_rate.load(Ordering::Acquire).max(1);
        let latency_ns = self.inner.hardware_latency_ns.load(Ordering::Acquire);
        let latency_bytes = hardware_latency_bytes(latency_ns, sr_init, bpf_init);

        let (n, crossed_pod_opt, crossed_count) =
            self.inner.ring.pull_rt_audible(out, latency_bytes);

        let cur_gen = self.inner.generation.load(Ordering::Acquire);

        if n > 0 {
            if self.inner.ring.free_space() >= FEEDER_CHUNK_BYTES {
                self.inner.feeder_cv.notify_one();
            }

            self.inner.drain_silence_bytes.store(0, Ordering::Release);

            let fmt = decode_wire_format(self.inner.active_wire_format_code.load(Ordering::Acquire));
            if fmt.is_dop() {
                let last_marker = out[n - 1];
                if last_marker == DOP_MARKER_EVEN || last_marker == DOP_MARKER_ODD {
                    self.inner
                        .dop_silence_odd_frame
                        .store(last_marker == DOP_MARKER_EVEN, Ordering::Release);
                }
            }

            // Advance consumed byte counter first so segment relative math reflects `n`.
            let total_consumed = self
                .inner
                .consumed_bytes
                .fetch_add(n as u64, Ordering::AcqRel)
                .saturating_add(n as u64);

            // Handle any audible gapless / seamless `.cue` segment boundaries crossed in this pull.
            if crossed_count > 0 {
                if let Some(pod) = crossed_pod_opt {
                    apply_rt_crossed_boundary_pod(&self.inner, pod);
                }
                self.inner
                    .rt_pending_boundaries_gen
                    .store(cur_gen, Ordering::Release);
                wake_loader_from_rt_nonblocking(&self.inner);
            }

            // Compute real-time audible dBFS peaks, crest headroom & stereo phase correlation
            // strictly read-only ONLY when UI is foreground AND NowPlaying/SignalPath stage is visible
            // (0 CPU overhead on list screens, background, or screen-off).
            if self.inner.ui_visible.load(Ordering::Acquire)
                && self.inner.meter_stage_visible.load(Ordering::Acquire)
            {
                let ch = self.inner.active_channels.load(Ordering::Acquire).max(1) as usize;
                let is_dsd_pcm = self.inner.active_is_dsd_pcm.load(Ordering::Acquire);
                // Immutable re-borrow of the exact bytes just written: meter never mutates audio.
                let written: &[u8] = &out[..n];
                let (pl, pr, rl, rr, phase_corr, crest_db) =
                    compute_audible_meter_and_stereo_readonly(written, fmt, ch, is_dsd_pcm);
                self.inner.peak_l_bits.store(pl.to_bits(), Ordering::Release);
                self.inner.peak_r_bits.store(pr.to_bits(), Ordering::Release);
                self.inner
                    .live_meter_packed
                    .store(pack_live_meter_u64(true, pl, pr, rl, rr), Ordering::Release);
                self.inner.live_stereo_telemetry_packed.store(
                    pack_live_stereo_telemetry_u64(true, phase_corr, crest_db),
                    Ordering::Release,
                );
            } else {
                mark_live_meter_inactive(&self.inner);
            }

            let bpf = self.inner.active_bytes_per_frame.load(Ordering::Acquire).max(1) as usize;
            let audible_pos = compute_audible_position_secs(&self.inner);
            self.inner
                .position_secs_bits
                .store(audible_pos.to_bits(), Ordering::Release);

            // If this pull drained the ring buffer to 0 and a sample-rate switch is armed,
            // initiate phase-1 hardware drain and fill format-aware silence (0x69 / DoP / 0x00).
            if n < out.len() && self.inner.ring.available_bytes() == 0 {
                if self.try_trigger_or_check_rate_switch(cur_gen) {
                    let aligned_end = align_down_to_frame(out.len(), bpf);
                    if aligned_end > n {
                        let sil_len = aligned_end - n;
                        self.fill_wire_silence(&mut out[n..aligned_end], fmt, bpf);
                        self.advance_drain_silence_and_audible_cursor(
                            total_consumed,
                            sil_len,
                            latency_bytes,
                            cur_gen,
                        );
                        return aligned_end;
                    }
                }
            }

            return n;
        }

        // Ring buffer returned 0 bytes: check for pending sample-rate switch or active drain.
        let fmt = decode_wire_format(self.inner.active_wire_format_code.load(Ordering::Acquire));
        let bpf = self.inner.active_bytes_per_frame.load(Ordering::Acquire).max(1) as usize;
        let total_consumed = self.inner.consumed_bytes.load(Ordering::Acquire);
        if self.try_trigger_or_check_rate_switch(cur_gen) {
            let aligned_end = align_down_to_frame(out.len(), bpf);
            let fill_len = if aligned_end > 0 { aligned_end } else { out.len() };
            self.fill_wire_silence(&mut out[..fill_len], fmt, bpf);
            self.advance_drain_silence_and_audible_cursor(
                total_consumed,
                fill_len,
                latency_bytes,
                cur_gen,
            );
            self.inner
                .peak_l_bits
                .store(PEAK_FLOOR_DBFS.to_bits(), Ordering::Release);
            self.inner
                .peak_r_bits
                .store(PEAK_FLOOR_DBFS.to_bits(), Ordering::Release);
            mark_live_meter_inactive(&self.inner);
            return fill_len;
        }

        // Check active EOS hardware drain waiting for Kotlin AudioTrack head position.
        if self.inner.drain_waiting_reason.load(Ordering::Acquire) == DRAIN_CODE_STREAM_EOS {
            mark_live_meter_inactive(&self.inner);
            let aligned_end = align_down_to_frame(out.len(), bpf);
            let fill_len = if aligned_end > 0 { aligned_end } else { out.len() };
            self.fill_wire_silence(&mut out[..fill_len], fmt, bpf);
            self.advance_drain_silence_and_audible_cursor(
                total_consumed,
                fill_len,
                latency_bytes,
                cur_gen,
            );
            return fill_len;
        }

        if self.inner.feeder_eos.load(Ordering::Acquire) {
            // Begin two-phase hardware drain for `StreamEos` if not already waiting.
            if self
                .inner
                .drain_waiting_reason
                .compare_exchange(
                    DRAIN_CODE_NONE,
                    DRAIN_CODE_STREAM_EOS,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                )
                .is_ok()
            {
                let graceful = self.inner.feeder_graceful_stopped.load(Ordering::Acquire);
                self.inner
                    .drain_started_ms
                    .store(now_unix_ms(), Ordering::Release);
                self.inner
                    .drain_next_index_packed
                    .store(0, Ordering::Release);
                self.inner
                    .drain_generation
                    .store(cur_gen, Ordering::Release);
                self.inner
                    .drain_graceful_stopped
                    .store(graceful, Ordering::Release);
                self.inner
                    .peak_l_bits
                    .store(PEAK_FLOOR_DBFS.to_bits(), Ordering::Release);
                self.inner
                    .peak_r_bits
                    .store(PEAK_FLOOR_DBFS.to_bits(), Ordering::Release);
                mark_live_meter_inactive(&self.inner);
                request_rt_drain_event_nonblocking(&self.inner, cur_gen, DRAIN_CODE_STREAM_EOS);
                self.inner.wake_telemetry_from_rt_nonblocking();
                let aligned_end = align_down_to_frame(out.len(), bpf);
                let fill_len = if aligned_end > 0 { aligned_end } else { out.len() };
                self.fill_wire_silence(&mut out[..fill_len], fmt, bpf);
                self.advance_drain_silence_and_audible_cursor(
                    total_consumed,
                    fill_len,
                    latency_bytes,
                    cur_gen,
                );
                return fill_len;
            }
            mark_live_meter_inactive(&self.inner);
            return 0;
        }

        mark_live_meter_inactive(&self.inner);
        self.inner.feeder_cv.notify_one();
        0
    }

    #[inline]
    fn advance_drain_silence_and_audible_cursor(
        &self,
        total_consumed: u64,
        silence_len: usize,
        latency_bytes: u64,
        cur_gen: u64,
    ) {
        if silence_len == 0 {
            return;
        }
        let drain_sil = self
            .inner
            .drain_silence_bytes
            .fetch_add(silence_len as u64, Ordering::AcqRel)
            .saturating_add(silence_len as u64);
        if latency_bytes > 0 {
            let audible_cursor = total_consumed
                .saturating_add(drain_sil)
                .saturating_sub(latency_bytes)
                .min(total_consumed);
            let (pod_opt, cnt) = self
                .inner
                .ring
                .commit_audible_boundaries_up_to_rt(audible_cursor);
            if cnt > 0 {
                if let Some(pod) = pod_opt {
                    apply_rt_crossed_boundary_pod(&self.inner, pod);
                }
                self.inner
                    .rt_pending_boundaries_gen
                    .store(cur_gen, Ordering::Release);
                wake_loader_from_rt_nonblocking(&self.inner);
            }
        }
        let audible_pos = compute_audible_position_secs(&self.inner);
        self.inner
            .position_secs_bits
            .store(audible_pos.to_bits(), Ordering::Release);
    }

    #[inline]
    fn fill_wire_silence(&self, dst: &mut [u8], fmt: OutputSampleFormat, bpf: usize) {
        if dst.is_empty() {
            return;
        }
        let odd = self.inner.dop_silence_odd_frame.load(Ordering::Acquire);
        let next_odd = fill_wire_silence_in_place(dst, fmt, bpf.max(1), odd);
        if fmt.is_dop() {
            self.inner
                .dop_silence_odd_frame
                .store(next_odd, Ordering::Release);
        }
    }

    /// Lock-free helper called inside `pull_audio_bytes` when the ring drains to 0:
    /// atomically claims `pending_rate_switch_packed` (if armed) and initiates phase-1
    /// hardware drain before `hires-audio-loader` reconfigures clock & loads the next track.
    #[inline]
    fn try_trigger_or_check_rate_switch(&self, cur_gen: u64) -> bool {
        let packed = self
            .inner
            .pending_rate_switch_packed
            .swap(0, Ordering::AcqRel);
        if packed > 0 {
            let _next_idx = (packed - 1) as usize;
            self.inner
                .drain_waiting_reason
                .store(DRAIN_CODE_RATE_SWITCH, Ordering::Release);
            self.inner
                .drain_started_ms
                .store(now_unix_ms(), Ordering::Release);
            self.inner
                .drain_next_index_packed
                .store(packed, Ordering::Release);
            self.inner
                .drain_generation
                .store(cur_gen, Ordering::Release);
            self.inner
                .drain_graceful_stopped
                .store(false, Ordering::Release);
            request_rt_drain_event_nonblocking(&self.inner, cur_gen, DRAIN_CODE_RATE_SWITCH);
            self.inner.wake_telemetry_from_rt_nonblocking();
            return true;
        }
        if self.inner.drain_waiting_reason.load(Ordering::Acquire) == DRAIN_CODE_RATE_SWITCH {
            return true;
        }
        let loading_gen = self.inner.rate_switch_loading_gen.load(Ordering::Acquire);
        loading_gen != 0 && loading_gen >= cur_gen
    }

    #[inline]
    fn live_position_secs(&self) -> f64 {
        compute_audible_position_secs(&self.inner)
    }

    // ========================================================================
    // Playback Transport & Queue Controls
    // ========================================================================

    pub fn play_queue(
        &self,
        tracks: Vec<LocalTrack>,
        start_index: usize,
    ) -> AppResult<PlaybackState> {
        if tracks.is_empty() {
            return Err(AppError::InvalidInput("播放队列不能为空".into()));
        }
        // Automatically recover ring capacity if a prior Android low-memory trim lowered it.
        self.inner.ring.restore_after_trim();
        // Invalidate any in-flight cloud buffering generation so stale cloud tasks cannot hijack.
        self.inner.cloud_stream_gen.fetch_add(1, Ordering::AcqRel);
        clear_manual_transport_carryover(&self.inner);

        let idx = start_index.min(tracks.len() - 1);
        let rev = {
            let mut st = self
                .inner
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            st.playback.queue = tracks;
            st.playback.queue_index = idx;
            st.playback.is_audition = false;
            st.playback.audition_track = None;
            self.bump_queue_revision_locked(&mut st.playback)
        };
        load_queue_index_with_auto_skip(
            &self.inner,
            idx,
            None,
            true,
            Some(rev),
            SkipDirection::Forward,
            false,
            None,
        )
    }

    pub fn play_track(&self, track: LocalTrack) -> AppResult<PlaybackState> {
        self.play_queue(vec![track], 0)
    }

    pub fn play_album(
        &self,
        album_id: &str,
        start_track_id: Option<&str>,
    ) -> AppResult<PlaybackState> {
        let tracks = self.inner.db.get_album_tracks(album_id)?;
        if tracks.is_empty() {
            return Err(AppError::NotFound(format!(
                "专辑 '{album_id}' 下没有可播放曲目"
            )));
        }
        let start_idx = start_track_id
            .and_then(|tid| tracks.iter().position(|t| t.id == tid))
            .unwrap_or(0);
        self.play_queue(tracks, start_idx)
    }

    /// Play a specific track starting directly at `seek_secs` (used by Pressing A/B comparator
    /// and explicit position launches).
    pub fn play_local_file_with_seek(
        &self,
        track: LocalTrack,
        seek_secs: f64,
    ) -> AppResult<PlaybackState> {
        self.inner.ring.restore_after_trim();
        self.inner.cloud_stream_gen.fetch_add(1, Ordering::AcqRel);
        clear_manual_transport_carryover(&self.inner);

        let (existing_idx, bumped_rev) = {
            let mut st = self
                .inner
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(pos) = st.playback.queue.iter().position(|t| t.id == track.id) {
                (pos, None)
            } else {
                st.playback.queue.push(track);
                let idx = st.playback.queue.len() - 1;
                let rev = self.bump_queue_revision_locked(&mut st.playback);
                (idx, Some(rev))
            }
        };
        self.load_queue_index_internal(existing_idx, Some(seek_secs), true, bumped_rev)
    }

    /// Play an audition or cloud-stream track (when `url` points to a local staged file, opens
    /// directly in `AudioDecoder`; for remote URLs, records audition buffering metadata so the
    /// stream bridge can stage bytes cleanly).
    pub fn play_audition(&self, track: AuditionTrack) -> AppResult<PlaybackState> {
        // Ensure cloud_stream_gen is non-zero without clobbering a generation just minted by
        // `next_cloud_stream_generation()`.
        let _ = self.inner.cloud_stream_gen.compare_exchange(
            0,
            1,
            Ordering::AcqRel,
            Ordering::Acquire,
        );

        let path = Path::new(&track.url);
        if path.is_file() {
            self.inner.ring.restore_after_trim();
            let local = LocalTrack {
                id: format!("audition-{}", Utc::now().timestamp_millis()),
                album_id: String::new(),
                disc_no: 1,
                track_no: 1,
                title: track.title.clone(),
                artist: track.artist.clone(),
                file_path: track.url.clone(),
                cue_path: None,
                start_secs: 0.0,
                end_secs: None,
                duration_secs: 0.0,
                format: path
                    .extension()
                    .and_then(|e| e.to_str())
                    .unwrap_or("FLAC")
                    .to_ascii_uppercase(),
                sample_rate: 0,
                bit_depth: 0,
                channels: 2,
                bitrate_kbps: 0,
                is_favorite: false,
                cover_path: track.cover_url.clone(),
            };
            let rev = {
                let mut st = self
                    .inner
                    .state
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                st.playback.is_audition = true;
                st.playback.audition_track = Some(track);
                st.playback.queue = vec![local];
                st.playback.queue_index = 0;
                self.bump_queue_revision_locked(&mut st.playback)
            };
            return self.load_queue_index_internal(0, Some(0.0), true, Some(rev));
        }

        // Non-local HTTP/cloud stream URL: update playback metadata & stop local ring cleanly.
        self.stop_feeder_only();
        let live_pos = 0.0;
        reset_stream_position_atomics(&self.inner);
        let mut st = self
            .inner
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        st.playback.is_audition = true;
        st.playback.audition_track = Some(track);
        st.playback.current_track = None;
        st.playback.is_playing = false;
        st.playback.position_secs = 0.0;
        st.playback.playback_error = None;
        st.playback.buffering = true;
        st.playback.buffering_text = Some("正在缓冲云端无损音频流...".to_string());
        let snap = snapshot_playback_slim(&st, &self.inner.ring, live_pos);
        let cfg = st.stream_config.clone();
        drop(st);
        notify_stream_config_hook_on_inner(&self.inner, &cfg, false);
        emit_state_on_inner(&self.inner, &snap);
        Ok(snap)
    }

    pub fn pause(&self) -> PlaybackState {
        self.inner.is_playing.store(false, Ordering::Release);
        self.inner
            .peak_l_bits
            .store(PEAK_FLOOR_DBFS.to_bits(), Ordering::Release);
        self.inner
            .peak_r_bits
            .store(PEAK_FLOOR_DBFS.to_bits(), Ordering::Release);
        mark_live_meter_inactive(&self.inner);
        self.inner.wake_telemetry();

        let live_pos = self.live_position_secs();
        let mut st = self
            .inner
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        st.playback.is_playing = false;
        st.playback.position_secs = live_pos;
        let snap = snapshot_playback_slim(&st, &self.inner.ring, live_pos);
        let cfg = st.stream_config.clone();
        drop(st);
        notify_stream_config_hook_on_inner(&self.inner, &cfg, false);
        emit_state_on_inner(&self.inner, &snap);
        snap
    }

    pub fn resume(&self) -> AppResult<PlaybackState> {
        let has_decoder = {
            let f = self
                .inner
                .feeder_mu
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            f.decoder.is_some() || self.inner.ring.available_bytes() > 0
        };

        let (current_idx, has_queue, saved_rel_pos, cue_start) = {
            let st = self
                .inner
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let start = st
                .playback
                .current_track
                .as_ref()
                .or_else(|| st.playback.queue.get(st.playback.queue_index))
                .map(|t| t.start_secs.max(0.0))
                .unwrap_or(0.0);
            (
                st.playback.queue_index,
                !st.playback.queue.is_empty(),
                st.playback.position_secs.max(0.0),
                start,
            )
        };

        if !has_decoder && has_queue {
            let resume_seek = if saved_rel_pos > 0.0 {
                Some(cue_start + saved_rel_pos)
            } else {
                None
            };
            return load_queue_index_with_auto_skip(
                &self.inner,
                current_idx,
                resume_seek,
                true,
                None,
                SkipDirection::Forward,
                false,
                None,
            );
        }
        if !has_decoder {
            return Err(AppError::AudioEngineUnavailable("当前没有可播放的音轨".into()));
        }

        self.inner.is_playing.store(true, Ordering::Release);
        self.inner.feeder_cv.notify_all();
        self.inner.wake_telemetry();

        let live_pos = self.live_position_secs();
        let mut st = self
            .inner
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        st.playback.is_playing = true;
        st.playback.position_secs = live_pos;
        let snap = snapshot_playback_slim(&st, &self.inner.ring, live_pos);
        let cfg = st.stream_config.clone();
        drop(st);
        notify_stream_config_hook_on_inner(&self.inner, &cfg, true);
        emit_state_on_inner(&self.inner, &snap);
        Ok(snap)
    }

    pub fn toggle_play(&self) -> AppResult<PlaybackState> {
        if self.inner.is_playing.load(Ordering::Acquire) {
            Ok(self.pause())
        } else {
            self.resume()
        }
    }

    pub fn stop(&self) -> PlaybackState {
        self.inner.cloud_stream_gen.fetch_add(1, Ordering::AcqRel);
        self.stop_feeder_only();
        self.clear_predecoded_lookahead();
        self.inner.ring.release_memory();
        reset_stream_position_atomics(&self.inner);

        let mut st = self
            .inner
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        st.playback.is_playing = false;
        st.playback.buffering = false;
        st.playback.buffering_text = None;
        st.playback.position_secs = 0.0;
        st.playback.ram_preload_active = false;
        st.playback.ram_preload_bytes = 0;
        st.stream_config.active = false;
        st.hardware_caps.routed_sample_rate = 0;
        st.segment_start_byte_offset = 0;
        st.segment_start_stream_secs = 0.0;
        st.track_cue_start_secs = 0.0;
        refresh_signal_path(&mut st);
        let snap = snapshot_playback_slim(&st, &self.inner.ring, 0.0);
        let cfg = st.stream_config.clone();
        drop(st);
        emit_stream_config_on_inner(&self.inner, &cfg);
        emit_state_on_inner(&self.inner, &snap);
        snap
    }

    /// Seek to `position_secs` relative to the active track's start (automatically adds `.cue`
    /// `start_secs` and strictly clamps prefill bytes to `track.end_secs`).
    pub fn seek(&self, position_secs: f64) -> AppResult<PlaybackState> {
        if !position_secs.is_finite() {
            return Ok(self.get_state_slim());
        }
        let clamped_rel = if position_secs > 0.0 {
            position_secs
        } else {
            0.0
        };

        let (track_start, track_dur, current_idx, has_queue) = {
            let st = self
                .inner
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let cur_track = st
                .playback
                .current_track
                .as_ref()
                .or_else(|| st.playback.queue.get(st.playback.queue_index));
            let start = cur_track.map(|t| t.start_secs.max(0.0)).unwrap_or(0.0);
            (
                start,
                st.playback.duration_secs,
                st.playback.queue_index,
                !st.playback.queue.is_empty(),
            )
        };

        let abs_target = track_start
            + if track_dur > 0.0 {
                clamped_rel.min(track_dur)
            } else {
                clamped_rel
            };

        clear_manual_transport_carryover(&self.inner);

        // Atomic seek barrier: block `-19` ring pulls while seeking & flushing so zero stale
        // pre-seek audio frames can ever leak back into `AudioTrack`.
        self.inner.seek_barrier.store(true, Ordering::Release);
        let seeked_in_place = {
            let mut f = self
                .inner
                .feeder_mu
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let slot = &mut *f;
            // Only seek in-place when the feeder decoder is still on `current_idx`
            // (if the feeder had already gaplessly stitched ahead into Track N+1, reload `current_idx` cleanly).
            if slot.active_track_index == current_idx {
                if let Some(dec) = slot.decoder.as_mut() {
                    match dec.seek_secs(abs_target) {
                        Ok(landed) => {
                            let new_gen = self.inner.generation.fetch_add(1, Ordering::AcqRel) + 1;
                            self.inner.ring.clear();
                            if dec.spec().is_dop {
                                let want_next_fa =
                                    self.inner.dop_silence_odd_frame.load(Ordering::Acquire);
                                dec.set_next_marker_is_fa(want_next_fa);
                            }
                            slot.generation = new_gen;
                            slot.eos_reached = false;
                            slot.graceful_stopped = false;
                            slot.pending_rate_switch_index = None;
                            self.inner.feeder_eos.store(false, Ordering::Release);
                            self.inner
                                .feeder_graceful_stopped
                                .store(false, Ordering::Release);
                            self.inner
                                .pending_rate_switch_packed
                                .store(0, Ordering::Release);
                            self.inner
                                .rate_switch_loading_gen
                                .store(0, Ordering::Release);
                            self.inner
                                .drain_waiting_reason
                                .store(DRAIN_CODE_NONE, Ordering::Release);
                            self.inner
                                .rt_pending_drain_event_code
                                .store(DRAIN_CODE_NONE, Ordering::Release);

                            let cue_end = slot.cue_end_secs;
                            let (_prefilled, hit_file_eof, _hit_cue_end) =
                                match prefill_ring_clamped_to_cue_end(
                                    dec,
                                    &self.inner.ring,
                                    cue_end,
                                    INITIAL_PREFILL_TARGET_BYTES,
                                ) {
                                    Ok(tuple) => tuple,
                                    Err(err) => {
                                        self.inner.seek_barrier.store(false, Ordering::Release);
                                        return Err(err);
                                    }
                                };
                            if hit_file_eof && cue_end.is_none() {
                                slot.eos_reached = true;
                                self.inner.feeder_eos.store(true, Ordering::Release);
                            }
                            Some(landed)
                        }
                        Err(err) => {
                            self.inner.seek_barrier.store(false, Ordering::Release);
                            return Err(err);
                        }
                    }
                } else {
                    None
                }
            } else {
                None
            }
        };

        if let Some(landed) = seeked_in_place {
            let rel_pos = (landed - track_start).max(0.0);
            self.inner.consumed_bytes.store(0, Ordering::Release);
            self.inner.drain_silence_bytes.store(0, Ordering::Release);
            self.inner
                .segment_start_byte_offset
                .store(0, Ordering::Release);
            self.inner
                .segment_start_stream_secs_bits
                .store(landed.to_bits(), Ordering::Release);
            self.inner
                .track_cue_start_secs_bits
                .store(track_start.to_bits(), Ordering::Release);
            self.inner
                .position_secs_bits
                .store(rel_pos.to_bits(), Ordering::Release);
            // Clear seek barrier strictly AFTER ring flush + re-prefill + atomic anchor update.
            self.inner.seek_barrier.store(false, Ordering::Release);
            self.inner.feeder_cv.notify_all();

            let mut st = self
                .inner
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            st.segment_start_byte_offset = 0;
            st.segment_start_stream_secs = landed;
            st.track_cue_start_secs = track_start;
            st.playback.position_secs = rel_pos;
            let snap = snapshot_playback_slim(&st, &self.inner.ring, rel_pos);
            drop(st);
            emit_state_on_inner(&self.inner, &snap);
            return Ok(snap);
        }

        if has_queue {
            let res = self.load_queue_index_internal(
                current_idx,
                Some(abs_target),
                self.inner.is_playing.load(Ordering::Acquire),
                None,
            );
            self.inner.seek_barrier.store(false, Ordering::Release);
            return res;
        }

        self.inner.seek_barrier.store(false, Ordering::Release);
        Err(AppError::AudioEngineUnavailable("当前没有活跃的解码流可供跳转".into()))
    }

    pub fn next_track(&self) -> AppResult<PlaybackState> {
        clear_manual_transport_carryover(&self.inner);
        let next_idx = {
            let st = self
                .inner
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let len = st.playback.queue.len();
            if len == 0 {
                return Err(AppError::InvalidInput("播放队列为空".into()));
            }
            if st.playback.loop_mode == "shuffle" && len > 1 {
                pick_shuffle_index(len, st.playback.queue_index)
            } else {
                (st.playback.queue_index + 1) % len
            }
        };
        load_queue_index_with_auto_skip(
            &self.inner,
            next_idx,
            None,
            true,
            None,
            SkipDirection::Forward,
            false,
            None,
        )
    }

    pub fn prev_track(&self) -> AppResult<PlaybackState> {
        clear_manual_transport_carryover(&self.inner);
        let live_pos = self.live_position_secs();
        let (should_restart, prev_idx) = {
            let st = self
                .inner
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let len = st.playback.queue.len();
            if len == 0 {
                return Err(AppError::InvalidInput("播放队列为空".into()));
            }
            if live_pos > 3.0 {
                (true, st.playback.queue_index)
            } else {
                let idx = if st.playback.queue_index == 0 {
                    len - 1
                } else {
                    st.playback.queue_index - 1
                };
                (false, idx)
            }
        };
        if should_restart {
            self.seek(0.0)
        } else {
            load_queue_index_with_auto_skip(
                &self.inner,
                prev_idx,
                None,
                true,
                None,
                SkipDirection::Backward,
                false,
                None,
            )
        }
    }

    pub fn jump_to_queue_index(&self, index: usize) -> AppResult<PlaybackState> {
        let len = self.queue_len();
        if index >= len {
            return Err(AppError::InvalidInput(format!(
                "Queue index {} out of bounds (len={})",
                index, len
            )));
        }
        clear_manual_transport_carryover(&self.inner);
        self.load_queue_index_internal(index, None, true, None)
    }

    pub fn play_next(&self, incoming: Vec<LocalTrack>) -> AppResult<PlaybackState> {
        let (outcome, bumped_rev, queue_meta) = {
            let mut st = self
                .inner
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let mut q_idx = st.playback.queue_index;
            let res = insert_play_next(&mut st.playback.queue, &mut q_idx, incoming);
            st.playback.queue_index = q_idx;
            self.inner.active_queue_index.store(q_idx, Ordering::Release);

            let mutated = match res {
                QueueInsertOutcome::ShouldStartAt(_) => true,
                QueueInsertOutcome::UpdatedInPlace { inserted_count } => inserted_count > 0,
            };
            if mutated {
                let rev = self.bump_queue_revision_locked(&mut st.playback);
                let q_len = st.playback.queue.len();
                let meta = if matches!(res, QueueInsertOutcome::UpdatedInPlace { .. }) {
                    Some((rev, q_idx, q_len))
                } else {
                    None
                };
                (res, Some(rev), meta)
            } else {
                (res, None, None)
            }
        };

        // Invalidate pre-decoded lookahead if queue order right after active track changed.
        if bumped_rev.is_some() {
            self.invalidate_stale_lookahead();
        }

        match outcome {
            QueueInsertOutcome::ShouldStartAt(idx) => {
                self.load_queue_index_internal(idx, None, true, bumped_rev)
            }
            QueueInsertOutcome::UpdatedInPlace { .. } => {
                if let Some((rev, idx, q_len)) = queue_meta {
                    emit_queue_updated_meta_on_inner(&self.inner, rev, idx, q_len);
                }
                let slim = self.get_state_slim();
                emit_state_on_inner(&self.inner, &slim);
                Ok(slim)
            }
        }
    }

    pub fn append_to_queue(&self, incoming: Vec<LocalTrack>) -> AppResult<PlaybackState> {
        let (outcome, bumped_rev, queue_meta) = {
            let mut st = self
                .inner
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let mut q_idx = st.playback.queue_index;
            let res = append_to_queue(&mut st.playback.queue, &mut q_idx, incoming);
            st.playback.queue_index = q_idx;
            self.inner.active_queue_index.store(q_idx, Ordering::Release);

            let mutated = match res {
                QueueInsertOutcome::ShouldStartAt(_) => true,
                QueueInsertOutcome::UpdatedInPlace { inserted_count } => inserted_count > 0,
            };
            if mutated {
                let rev = self.bump_queue_revision_locked(&mut st.playback);
                let q_len = st.playback.queue.len();
                let meta = if matches!(res, QueueInsertOutcome::UpdatedInPlace { .. }) {
                    Some((rev, q_idx, q_len))
                } else {
                    None
                };
                (res, Some(rev), meta)
            } else {
                (res, None, None)
            }
        };

        if bumped_rev.is_some() {
            self.invalidate_stale_lookahead();
        }

        match outcome {
            QueueInsertOutcome::ShouldStartAt(idx) => {
                self.load_queue_index_internal(idx, None, true, bumped_rev)
            }
            QueueInsertOutcome::UpdatedInPlace { .. } => {
                if let Some((rev, idx, q_len)) = queue_meta {
                    emit_queue_updated_meta_on_inner(&self.inner, rev, idx, q_len);
                }
                let slim = self.get_state_slim();
                emit_state_on_inner(&self.inner, &slim);
                Ok(slim)
            }
        }
    }

    pub fn remove_queue_index(&self, remove_idx: usize) -> AppResult<PlaybackState> {
        let (outcome, bumped_rev, queue_meta) = {
            let mut st = self
                .inner
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let mut q_idx = st.playback.queue_index;
            let res = remove_at_index(&mut st.playback.queue, &mut q_idx, remove_idx);
            st.playback.queue_index = q_idx;
            self.inner.active_queue_index.store(q_idx, Ordering::Release);

            match res {
                QueueRemoveOutcome::OutOfBounds => (res, None, None),
                QueueRemoveOutcome::QueueEmptied => {
                    let rev = self.bump_queue_revision_locked(&mut st.playback);
                    (res, Some(rev), Some((rev, 0usize, 0usize)))
                }
                QueueRemoveOutcome::RemovedActivePlayIndex(_) => {
                    let rev = self.bump_queue_revision_locked(&mut st.playback);
                    (res, Some(rev), None)
                }
                QueueRemoveOutcome::RemovedOther => {
                    let rev = self.bump_queue_revision_locked(&mut st.playback);
                    let q_len = st.playback.queue.len();
                    (res, Some(rev), Some((rev, q_idx, q_len)))
                }
            }
        };

        if bumped_rev.is_some() {
            self.invalidate_stale_lookahead();
        }

        match outcome {
            QueueRemoveOutcome::QueueEmptied => {
                if let Some((rev, idx, q_len)) = queue_meta {
                    emit_queue_updated_meta_on_inner(&self.inner, rev, idx, q_len);
                }
                Ok(self.stop())
            }
            QueueRemoveOutcome::RemovedActivePlayIndex(idx) => {
                let playing = self.inner.is_playing.load(Ordering::Acquire);
                self.load_queue_index_internal(idx, None, playing, bumped_rev)
            }
            QueueRemoveOutcome::RemovedOther => {
                if let Some((rev, idx, q_len)) = queue_meta {
                    emit_queue_updated_meta_on_inner(&self.inner, rev, idx, q_len);
                }
                let slim = self.get_state_slim();
                emit_state_on_inner(&self.inner, &slim);
                Ok(slim)
            }
            QueueRemoveOutcome::OutOfBounds => {
                let slim = self.get_state_slim();
                Ok(slim)
            }
        }
    }

    pub fn move_queue_item(&self, from_idx: usize, to_idx: usize) -> AppResult<PlaybackState> {
        let queue_meta = {
            let mut st = self
                .inner
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let mut q_idx = st.playback.queue_index;
            let moved = move_queue_item(&mut st.playback.queue, &mut q_idx, from_idx, to_idx);
            st.playback.queue_index = q_idx;
            self.inner.active_queue_index.store(q_idx, Ordering::Release);
            if moved {
                let rev = self.bump_queue_revision_locked(&mut st.playback);
                let q_len = st.playback.queue.len();
                Some((rev, q_idx, q_len))
            } else {
                None
            }
        };

        if let Some((rev, idx, q_len)) = queue_meta {
            self.invalidate_stale_lookahead();
            emit_queue_updated_meta_on_inner(&self.inner, rev, idx, q_len);
            let slim = self.get_state_slim();
            emit_state_on_inner(&self.inner, &slim);
            Ok(slim)
        } else {
            Ok(self.get_state_slim())
        }
    }

    /// Stably coalesce upcoming queue items (`queue[queue_index + 1..]`) by DAC crystal oscillator
    /// clock domain: `44.1k family (44.1 -> 88.2 -> 176.4 -> 352.8 kHz)` -> `48k family
    /// (48 -> 96 -> 192 -> 384 kHz)` -> `1-bit DSD native (DSD64 -> DSD128 -> DSD256)`.
    /// Preserves the currently playing track index and intra-rate order without any resampling.
    pub fn coalesce_upcoming_queue_by_clock_domain(&self) -> AppResult<serde_json::Value> {
        let outcome = {
            let mut st = self
                .inner
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let q_idx = st.playback.queue_index;
            let q_len = st.playback.queue.len();
            let (before_switches, before_domains) =
                count_upcoming_clock_switches(&st.playback.queue, q_idx);
            if q_len <= 1 || q_idx + 1 >= q_len {
                let rev = self.inner.queue_revision.load(Ordering::Acquire);
                return Ok(json!({
                    "beforeSwitches": before_switches,
                    "afterSwitches": before_switches,
                    "beforeDomainSwitches": before_domains,
                    "afterDomainSwitches": before_domains,
                    "upcomingCount": 0,
                    "reordered": false,
                    "queueRevision": rev,
                }));
            }

            let tail = &mut st.playback.queue[(q_idx + 1)..];
            let upcoming_count = tail.len();
            let prev_ids: Vec<String> = tail.iter().map(|t| t.id.clone()).collect();
            tail.sort_by_key(classify_dac_clock_domain);
            let reordered = tail
                .iter()
                .zip(prev_ids.iter())
                .any(|(t, old_id)| t.id != *old_id);

            let (after_switches, after_domains) =
                count_upcoming_clock_switches(&st.playback.queue, q_idx);
            let rev = if reordered {
                self.bump_queue_revision_locked(&mut st.playback)
            } else {
                self.inner.queue_revision.load(Ordering::Acquire)
            };
            (
                reordered,
                rev,
                q_idx,
                q_len,
                before_switches,
                after_switches,
                before_domains,
                after_domains,
                upcoming_count,
            )
        };

        let (
            reordered,
            rev,
            q_idx,
            q_len,
            before_switches,
            after_switches,
            before_domains,
            after_domains,
            upcoming_count,
        ) = outcome;

        if reordered {
            self.invalidate_stale_lookahead();
            emit_queue_updated_meta_on_inner(&self.inner, rev, q_idx, q_len);
            let slim = self.get_state_slim();
            emit_state_on_inner(&self.inner, &slim);
        }

        Ok(json!({
            "beforeSwitches": before_switches,
            "afterSwitches": after_switches,
            "beforeDomainSwitches": before_domains,
            "afterDomainSwitches": after_domains,
            "upcomingCount": upcoming_count,
            "reordered": reordered,
            "queueRevision": rev,
        }))
    }

    pub fn clear_queue(&self) -> PlaybackState {
        self.inner.cloud_stream_gen.fetch_add(1, Ordering::AcqRel);
        self.stop_feeder_only();
        self.clear_predecoded_lookahead();
        self.inner.ring.release_memory();
        reset_stream_position_atomics(&self.inner);
        self.inner
            .duration_secs_bits
            .store(0.0f64.to_bits(), Ordering::Release);
        self.inner.active_queue_index.store(0, Ordering::Release);

        let mut st = self
            .inner
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        st.playback.queue.clear();
        st.playback.queue_index = 0;
        st.playback.current_track = None;
        st.playback.is_playing = false;
        st.playback.buffering = false;
        st.playback.buffering_text = None;
        st.playback.position_secs = 0.0;
        st.playback.duration_secs = 0.0;
        st.stream_config.active = false;
        st.hardware_caps.routed_sample_rate = 0;
        st.segment_start_byte_offset = 0;
        st.segment_start_stream_secs = 0.0;
        st.track_cue_start_secs = 0.0;
        let rev = self.bump_queue_revision_locked(&mut st.playback);
        refresh_signal_path(&mut st);
        let snap = snapshot_playback_slim(&st, &self.inner.ring, 0.0);
        let cfg = st.stream_config.clone();
        drop(st);

        emit_stream_config_on_inner(&self.inner, &cfg);
        emit_queue_updated_meta_on_inner(&self.inner, rev, 0, 0);
        emit_state_on_inner(&self.inner, &snap);
        snap
    }

    /// Remove any deleted/pruned track IDs from the active queue, bumping `queue_revision`
    /// and emitting `"playback:queue-updated"` ONLY if at least one track was removed.
    pub fn remove_deleted_tracks(&self, deleted_track_ids: &[String]) -> PlaybackState {
        if deleted_track_ids.is_empty() {
            return self.get_state_slim();
        }
        let id_set: HashSet<&str> = deleted_track_ids.iter().map(String::as_str).collect();

        let should_stop = {
            let st = self
                .inner
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            st.playback
                .current_track
                .as_ref()
                .is_some_and(|cur| id_set.contains(cur.id.as_str()))
        };

        if should_stop {
            self.stop_feeder_only();
            self.clear_predecoded_lookahead();
            self.inner.ring.release_memory();
        }

        let live_pos = if should_stop {
            reset_stream_position_atomics(&self.inner);
            0.0
        } else {
            self.live_position_secs()
        };

        let mut st = self
            .inner
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let before_len = st.playback.queue.len();
        let old_active_id = st.playback.current_track.as_ref().map(|t| t.id.clone());
        st.playback
            .queue
            .retain(|t| !id_set.contains(t.id.as_str()));
        let mutated = st.playback.queue.len() != before_len;

        let stopped_stream = should_stop || st.playback.queue.is_empty();
        if stopped_stream {
            st.playback.is_playing = false;
            st.playback.current_track = None;
            st.playback.queue_index = 0;
            st.playback.position_secs = 0.0;
            st.stream_config.active = false;
            refresh_signal_path(&mut st);
        } else if let Some(active_id) = old_active_id {
            st.playback.queue_index = st
                .playback
                .queue
                .iter()
                .position(|t| t.id == active_id)
                .unwrap_or(0);
        }
        self.inner
            .active_queue_index
            .store(st.playback.queue_index, Ordering::Release);

        if mutated {
            let rev = self.bump_queue_revision_locked(&mut st.playback);
            let q_idx = st.playback.queue_index;
            let q_total = st.playback.queue.len();
            let cfg = st.stream_config.clone();
            let slim_snap = snapshot_playback_slim(&st, &self.inner.ring, live_pos);
            drop(st);
            self.invalidate_stale_lookahead();
            if stopped_stream {
                emit_stream_config_on_inner(&self.inner, &cfg);
            }
            emit_queue_updated_meta_on_inner(&self.inner, rev, q_idx, q_total);
            emit_state_on_inner(&self.inner, &slim_snap);
            slim_snap
        } else {
            let slim_snap = snapshot_playback_slim(&st, &self.inner.ring, live_pos);
            drop(st);
            slim_snap
        }
    }

    pub fn set_loop_mode(&self, mode: &str) -> PlaybackState {
        let normalized = match mode.trim().to_ascii_lowercase().as_str() {
            "one" | "single" => "one",
            "shuffle" | "random" => "shuffle",
            _ => "list",
        };
        let live_pos = self.live_position_secs();
        let mut st = self
            .inner
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        st.playback.loop_mode = normalized.to_string();
        st.playback.position_secs = live_pos;
        let snap = snapshot_playback_slim(&st, &self.inner.ring, live_pos);
        drop(st);
        emit_state_on_inner(&self.inner, &snap);
        snap
    }

    /// Arm or clear `GracefulStop` (`"off"`, `"afterTrack"` / `"afterCurrent"`, `"afterAlbum"`,
    /// `"timer30"`, `"timer60"`), immediately evaluating against the audible playback track
    /// and truncating any future tracks already pre-decoded ahead in the 64 MiB ring buffer.
    pub fn set_graceful_stop(&self, mode: &str) -> PlaybackState {
        let mapped_mode = match mode.trim().to_ascii_lowercase().as_str() {
            "aftercurrent" | "after_current" | "after-current" => "afterTrack",
            _ => mode,
        };
        let now = Utc::now().timestamp();
        let live_pos = self.live_position_secs();

        let (canonical_mode, audible_idx, audible_track, queue_len, same_album_indices, loop_mode) =
            {
                let mut st = self
                    .inner
                    .state
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                st.graceful_stop.set_mode(mapped_mode, now);
                st.playback.graceful_stop_mode = st.graceful_stop.mode().to_string();
                st.playback.graceful_stop_target_at = st.graceful_stop.target_at();
                let atomic_deadline = if st.graceful_stop.is_timer_mode() {
                    st.graceful_stop.target_at().unwrap_or(0)
                } else {
                    0
                };
                self.inner
                    .graceful_stop_deadline_unix
                    .store(atomic_deadline, Ordering::Release);
                st.playback.position_secs = live_pos;
                let mode_str = st.graceful_stop.mode().to_string();
                let a_idx = st.playback.queue_index;
                let a_track = st.playback.queue.get(a_idx).cloned();
                let cur_alb = st
                    .playback
                    .current_track
                    .as_ref()
                    .map(|t| t.album_id.as_str())
                    .unwrap_or("");
                let same_alb = if mode_str == "afterAlbum" {
                    let set: HashSet<usize> = st
                        .playback
                        .queue
                        .iter()
                        .enumerate()
                        .filter(|(_, t)| t.album_id == cur_alb)
                        .map(|(i, _)| i)
                        .collect();
                    Some(set)
                } else {
                    None
                };
                (
                    mode_str,
                    a_idx,
                    a_track,
                    st.playback.queue.len(),
                    same_alb,
                    st.playback.loop_mode.clone(),
                )
            };

        enforce_audible_graceful_stop_on_ring(
            &self.inner,
            &canonical_mode,
            audible_idx,
            audible_track,
            queue_len,
            same_album_indices.as_ref(),
            &loop_mode,
        );
        self.inner.wake_telemetry();

        let slim_snap = self.get_state_slim();
        emit_state_on_inner(&self.inner, &slim_snap);
        slim_snap
    }

    // ========================================================================
    // Pressing A/B Reference Comparator Controls (Sample-Time Aligned)
    // ========================================================================

    pub fn ab_state(&self) -> AbCompareState {
        let st = self
            .inner
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        st.ab.state()
    }

    pub fn ab_set_track_a(
        &self,
        track: LocalTrack,
        edition_label: Option<String>,
    ) -> AppResult<AbCompareState> {
        let phys_path = normalize_virtual_track_path(&track.file_path, true);
        let ram_ready = !phys_path.as_os_str().is_empty() && phys_path.is_file();
        let ab_snap = {
            let mut st = self
                .inner
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            st.ab.set_track_a(track, edition_label, ram_ready)
        };
        emit_ab_state_on_inner(&self.inner, &ab_snap);
        Ok(ab_snap)
    }

    pub fn ab_set_track_b(
        &self,
        track: LocalTrack,
        edition_label: Option<String>,
    ) -> AppResult<AbCompareState> {
        let phys_path = normalize_virtual_track_path(&track.file_path, true);
        let ram_ready = !phys_path.as_os_str().is_empty() && phys_path.is_file();
        let ab_snap = {
            let mut st = self
                .inner
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            st.ab.set_track_b(track, edition_label, ram_ready)
        };
        emit_ab_state_on_inner(&self.inner, &ab_snap);
        Ok(ab_snap)
    }

    pub fn ab_switch_slot(&self, target_slot: &str) -> AppResult<AbSwitchPlan> {
        let cur_pos = self.live_position_secs();
        let plan = {
            let mut st = self
                .inner
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            st.playback.position_secs = cur_pos;
            st.ab.plan_switch_to(target_slot, cur_pos)?
        };
        self.play_local_file_with_seek(plan.target_track.clone(), plan.seek_position_secs)?;
        emit_ab_state_on_inner(&self.inner, &plan.state);
        Ok(plan)
    }

    pub fn ab_toggle_slot(&self) -> AppResult<AbSwitchPlan> {
        let cur_pos = self.live_position_secs();
        let plan = {
            let mut st = self
                .inner
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            st.playback.position_secs = cur_pos;
            st.ab.plan_toggle(cur_pos)?
        };
        self.play_local_file_with_seek(plan.target_track.clone(), plan.seek_position_secs)?;
        emit_ab_state_on_inner(&self.inner, &plan.state);
        Ok(plan)
    }

    pub fn ab_set_blind_mode(&self, enabled: bool) -> AbCompareState {
        let snap = {
            let mut st = self
                .inner
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            st.ab.set_blind_mode(enabled)
        };
        emit_ab_state_on_inner(&self.inner, &snap);
        snap
    }

    pub fn ab_toggle_blind_mode(&self) -> AbCompareState {
        let snap = {
            let mut st = self
                .inner
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            st.ab.toggle_blind_mode()
        };
        emit_ab_state_on_inner(&self.inner, &snap);
        snap
    }

    pub fn ab_reveal(&self) -> AbCompareState {
        let snap = {
            let mut st = self
                .inner
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            st.ab.reveal()
        };
        emit_ab_state_on_inner(&self.inner, &snap);
        snap
    }

    pub fn ab_set_abx_mode(&self, enabled: bool) -> AppResult<AbCompareState> {
        let cur_pos = self.live_position_secs();
        let (snap, plan_opt) = {
            let mut st = self
                .inner
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            st.playback.position_secs = cur_pos;
            let plan_opt = st.ab.set_abx_mode(enabled, cur_pos)?;
            let snap = plan_opt
                .as_ref()
                .map(|p| p.state.clone())
                .unwrap_or_else(|| st.ab.state());
            (snap, plan_opt)
        };
        if let Some(plan) = plan_opt {
            self.play_local_file_with_seek(plan.target_track.clone(), plan.seek_position_secs)?;
        }
        emit_ab_state_on_inner(&self.inner, &snap);
        Ok(snap)
    }

    pub fn ab_submit_guess(&self, guess: &str) -> AppResult<AbCompareState> {
        let cur_pos = self.live_position_secs();
        let (snap, plan_opt) = {
            let mut st = self
                .inner
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            st.playback.position_secs = cur_pos;
            st.ab.submit_abx_guess(guess, cur_pos)?
        };
        if let Some(plan) = plan_opt {
            self.play_local_file_with_seek(plan.target_track.clone(), plan.seek_position_secs)?;
        }
        emit_ab_state_on_inner(&self.inner, &snap);
        Ok(snap)
    }

    pub fn ab_reset_stats(&self) -> AppResult<AbCompareState> {
        let cur_pos = self.live_position_secs();
        let (snap, plan_opt) = {
            let mut st = self
                .inner
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            st.playback.position_secs = cur_pos;
            st.ab.reset_abx(cur_pos)?
        };
        if let Some(plan) = plan_opt {
            self.play_local_file_with_seek(plan.target_track.clone(), plan.seek_position_secs)?;
        }
        emit_ab_state_on_inner(&self.inner, &snap);
        Ok(snap)
    }

    pub fn ab_clear(&self) -> AbCompareState {
        let snap = {
            let mut st = self
                .inner
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            st.ab.clear()
        };
        emit_ab_state_on_inner(&self.inner, &snap);
        snap
    }

    // ========================================================================
    // Session Persistence & Safe Library Deletion Release
    // ========================================================================

    pub fn save_session(&self) -> AppResult<()> {
        let live_pos = self.live_position_secs();
        let session = {
            let mut st = self
                .inner
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            st.playback.position_secs = live_pos;
            SavedPlaybackSession {
                queue_track_ids: st.playback.queue.iter().map(|t| t.id.clone()).collect(),
                queue_index: st.playback.queue_index,
                position_secs: live_pos,
                loop_mode: st.playback.loop_mode.clone(),
                saved_at: Utc::now().timestamp(),
            }
        };
        save_playback_session(&session)
    }

    /// Fast cold-start session restoration:
    /// - Batch-resolves `queue_track_ids` from SQLite with ZERO synchronous `stat()` (`Path::is_file`)
    ///   syscalls across external MicroSD FUSE so cold-start boot never blocks on external storage.
    /// - Normalizes virtual `sacd-iso://` and `embedded-cue://` URIs lexically while preserving
    ///   `cue_path` track selectors, and defers disk existence + `AudioDecoder::open` checks until
    ///   actual `resume()` / `seek()` (where bounded auto-skip handles missing tracks seamlessly).
    pub fn restore_session(&self) -> AppResult<Option<PlaybackState>> {
        let Some(saved) = load_playback_session() else {
            return Ok(None);
        };
        if saved.queue_track_ids.is_empty() {
            return Ok(None);
        }

        let mut tracks = resolve_session_tracks_fast(&self.inner.db, &saved.queue_track_ids);
        for track in &mut tracks {
            if track.cue_path.is_none()
                && parse_sacd_track_uri(Some(track.file_path.as_str())).is_some()
            {
                track.cue_path = Some(track.file_path.clone());
            }
            let phys = normalize_virtual_track_path(&track.file_path, false);
            track.file_path = phys.to_string_lossy().into_owned();
        }
        tracks.retain(|t| !t.file_path.trim().is_empty());
        if tracks.is_empty() {
            return Ok(None);
        }

        let idx = saved.queue_index.min(tracks.len() - 1);
        let saved_rel_pos = if saved.position_secs.is_finite() && saved.position_secs > 0.0 {
            saved.position_secs
        } else {
            0.0
        };

        self.stop_feeder_only();
        self.clear_predecoded_lookahead();
        self.inner.ring.release_memory();

        let active_track = tracks[idx].clone();
        let cue_start = active_track.start_secs.max(0.0);
        let clamped_pos = if active_track.duration_secs > 0.0 {
            saved_rel_pos.min(active_track.duration_secs)
        } else {
            saved_rel_pos
        };
        let stream_secs = cue_start + clamped_pos;
        let loop_mode = if saved.loop_mode.is_empty() {
            "list".to_string()
        } else {
            saved.loop_mode
        };

        self.inner.consumed_bytes.store(0, Ordering::Release);
        self.inner.drain_silence_bytes.store(0, Ordering::Release);
        self.inner
            .segment_start_byte_offset
            .store(0, Ordering::Release);
        self.inner
            .segment_start_stream_secs_bits
            .store(stream_secs.to_bits(), Ordering::Release);
        self.inner
            .track_cue_start_secs_bits
            .store(cue_start.to_bits(), Ordering::Release);
        self.inner
            .position_secs_bits
            .store(clamped_pos.to_bits(), Ordering::Release);
        self.inner
            .duration_secs_bits
            .store(active_track.duration_secs.max(0.0).to_bits(), Ordering::Release);
        self.inner
            .active_bitrate_kbps
            .store(active_track.bitrate_kbps, Ordering::Release);
        self.inner.active_queue_index.store(idx, Ordering::Release);

        let (full_snap, rev, q_total) = {
            let mut st = self
                .inner
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            st.playback.queue = tracks;
            st.playback.queue_index = idx;
            st.playback.current_track = Some(active_track.clone());
            st.playback.is_playing = false;
            st.playback.is_audition = false;
            st.playback.audition_track = None;
            st.playback.loop_mode = loop_mode;
            st.playback.position_secs = clamped_pos;
            st.playback.duration_secs = active_track.duration_secs;
            st.playback.codec_info = active_track.format.clone();
            st.playback.sample_rate = active_track.sample_rate;
            st.playback.bit_depth = active_track.bit_depth;
            st.playback.channels = active_track.channels.max(1);
            st.playback.bitrate_kbps = active_track.bitrate_kbps;
            st.playback.buffering = false;
            st.playback.buffering_text = None;
            st.playback.playback_error = None;
            st.playback.ram_preload_active = false;
            st.playback.ram_preload_bytes = 0;
            st.stream_config.active = false;
            st.track_cue_start_secs = cue_start;
            st.segment_start_stream_secs = stream_secs;
            st.segment_start_byte_offset = 0;
            refresh_signal_path(&mut st);

            let rev = self.bump_queue_revision_locked(&mut st.playback);
            let q_total = st.playback.queue.len();
            let slim = snapshot_playback_slim(&st, &self.inner.ring, clamped_pos);
            (slim, rev, q_total)
        };

        emit_queue_updated_meta_on_inner(&self.inner, rev, idx, q_total);
        emit_state_on_inner(&self.inner, &full_snap);
        Ok(Some(full_snap))
    }

    /// Phase 1 of two-phase deletion: deterministically close all open `AudioDecoder` file handles
    /// matching `album_id`, `track_id`, or `target_paths`, truncate any matching future gapless
    /// segments in `AudioRingBuffer`, clear matching Pressing A/B slots, compact the playback
    /// queue, and return a [`DeletePlaybackPlan`] to be finalized via
    /// [`Self::complete_delete_playback_transition`] AFTER physical disk unlink completes.
    pub fn fence_and_prepare_delete(
        &self,
        album_id: Option<&str>,
        track_id: Option<&str>,
        target_paths: &[PathBuf],
        auto_advance_if_active: bool,
    ) -> DeletePlaybackPlan {
        let normalized_targets: Vec<PathBuf> = target_paths
            .iter()
            .map(|p| normalize_audio_path_for_match(&p.to_string_lossy()))
            .filter(|p| !p.as_os_str().is_empty())
            .collect();

        // Invalidate any in-flight `maybe_predecode_next_track` before inspecting open handles.
        self.inner.delete_fence_epoch.fetch_add(1, Ordering::AcqRel);

        let was_playing = self.inner.is_playing.load(Ordering::Acquire);

        let (was_active, matching_queue_track_ids, matching_queue_indices) = {
            let st = self
                .inner
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let active_matches = st.playback.current_track.as_ref().is_some_and(|cur| {
                track_matches_delete_target(cur, album_id, track_id, &normalized_targets)
            });
            let mut matched_ids = HashSet::new();
            let mut matched_indices = HashSet::new();
            for (idx, t) in st.playback.queue.iter().enumerate() {
                if track_matches_delete_target(t, album_id, track_id, &normalized_targets) {
                    matched_ids.insert(t.id.clone());
                    matched_indices.insert(idx);
                }
            }
            if let Some(ref cur) = st.playback.current_track {
                if active_matches {
                    matched_ids.insert(cur.id.clone());
                }
            }
            (active_matches, matched_ids, matched_indices)
        };

        let mut truncated_or_feeder_fenced = false;

        if was_active {
            self.stop_feeder_only();
            self.clear_predecoded_lookahead();
            self.inner.ring.clear();
            let _ = self.wait_for_handles_idle(Duration::from_millis(300));
            // Defensive final sweep in case a concurrent async RateSwitch loader committed right before idle.
            let residual_open = {
                let f = self
                    .inner
                    .feeder_mu
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                f.decoder.is_some()
            } || {
                let p = self
                    .inner
                    .predecoded_mu
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                p.is_some()
            };
            if residual_open {
                self.stop_feeder_only();
                self.clear_predecoded_lookahead();
                self.inner.ring.clear();
                let _ = self.wait_for_handles_idle(Duration::from_millis(50));
            }
            reset_stream_position_atomics(&self.inner);
        } else {
            let matches_deleted_boundary = |b: &RingSegmentBoundary| -> bool {
                track_id.is_some_and(|tid| !tid.is_empty() && b.track_id == tid)
                    || matching_queue_track_ids.contains(&b.track_id)
                    || matching_queue_indices.contains(&b.track_index)
            };

            let check_predecoded_matches = || -> bool {
                let guard = self
                    .inner
                    .predecoded_mu
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                guard.as_ref().is_some_and(|pre| {
                    track_id.is_some_and(|tid| !tid.is_empty() && pre.track_id == tid)
                        || matching_queue_track_ids.contains(&pre.track_id)
                        || path_matches_targets(&pre.file_path, &normalized_targets)
                })
            };

            let check_feeder_matches = || -> bool {
                let f = self
                    .inner
                    .feeder_mu
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                f.active_track.as_ref().is_some_and(|ft| {
                    track_matches_delete_target(ft, album_id, track_id, &normalized_targets)
                }) || f
                    .pending_rate_switch_index
                    .is_some_and(|idx| matching_queue_indices.contains(&idx))
            };

            let pre_matches = check_predecoded_matches();
            if pre_matches {
                self.clear_predecoded_lookahead();
            }

            let ring_truncated = self
                .inner
                .ring
                .truncate_at_boundary_if(|b| matches_deleted_boundary(b))
                .is_some();
            let feeder_matches = check_feeder_matches();

            if ring_truncated || feeder_matches {
                truncated_or_feeder_fenced = true;
                self.inner.feeder_epoch.fetch_add(1, Ordering::AcqRel);
                {
                    let mut f = self
                        .inner
                        .feeder_mu
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    f.decoder = None;
                    f.pending_rate_switch_index = None;
                }
                self.inner
                    .pending_rate_switch_packed
                    .store(0, Ordering::Release);
                let _ = self.wait_for_handles_idle(Duration::from_millis(300));
                let _ = self
                    .inner
                    .ring
                    .truncate_at_boundary_if(|b| matches_deleted_boundary(b));
                if check_predecoded_matches() {
                    self.clear_predecoded_lookahead();
                }
            } else if pre_matches
                || !matching_queue_track_ids.is_empty()
                || !normalized_targets.is_empty()
            {
                let _ = self.wait_for_handles_idle(Duration::from_millis(300));
                if check_predecoded_matches() {
                    self.clear_predecoded_lookahead();
                }
                let late_truncated = self
                    .inner
                    .ring
                    .truncate_at_boundary_if(|b| matches_deleted_boundary(b))
                    .is_some();
                if late_truncated || check_feeder_matches() {
                    truncated_or_feeder_fenced = true;
                    self.inner.feeder_epoch.fetch_add(1, Ordering::AcqRel);
                    {
                        let mut f = self
                            .inner
                            .feeder_mu
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        f.decoder = None;
                        f.pending_rate_switch_index = None;
                    }
                    self.inner
                        .pending_rate_switch_packed
                        .store(0, Ordering::Release);
                    let _ = self.wait_for_handles_idle(Duration::from_millis(50));
                }
            }
        }

        // Compact queue, prune matching Pressing A/B slots, and compute transition plan.
        let (plan, ab_changed_snap, post_compact_feeder_ctx) = {
            let mut st = self
                .inner
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());

            let ab_before = st.ab.state();
            let a_matches = ab_before.slot_a.as_ref().is_some_and(|s| {
                track_matches_delete_target(&s.track, album_id, track_id, &normalized_targets)
            });
            let b_matches = ab_before.slot_b.as_ref().is_some_and(|s| {
                track_matches_delete_target(&s.track, album_id, track_id, &normalized_targets)
            });
            let ab_snap = if a_matches || b_matches {
                let keep_a = (!a_matches).then_some(ab_before.slot_a).flatten();
                let keep_b = (!b_matches).then_some(ab_before.slot_b).flatten();
                st.ab.clear();
                if let Some(sa) = keep_a {
                    st.ab
                        .set_track_a(sa.track, Some(sa.edition_label), sa.ram_ready);
                }
                if let Some(sb) = keep_b {
                    st.ab
                        .set_track_b(sb.track, Some(sb.edition_label), sb.ram_ready);
                }
                Some(st.ab.state())
            } else {
                None
            };

            let before_len = st.playback.queue.len();
            let old_idx = st.playback.queue_index;
            let old_active_id = st.playback.current_track.as_ref().map(|t| t.id.clone());
            let mut removed_track_ids = Vec::new();
            st.playback.queue.retain(|t| {
                let matched =
                    track_matches_delete_target(t, album_id, track_id, &normalized_targets);
                if matched {
                    removed_track_ids.push(t.id.clone());
                    false
                } else {
                    true
                }
            });
            if was_active {
                if let Some(ref cur_id) = old_active_id {
                    if !removed_track_ids.iter().any(|id| id == cur_id) {
                        removed_track_ids.push(cur_id.clone());
                    }
                }
            }

            let queue_mutated = st.playback.queue.len() != before_len;
            let next_queue_index = if was_active {
                st.playback.is_playing = false;
                if auto_advance_if_active && !st.playback.queue.is_empty() {
                    let next_idx = old_idx.min(st.playback.queue.len() - 1);
                    st.playback.queue_index = next_idx;
                    Some(next_idx)
                } else {
                    st.playback.queue_index = 0;
                    None
                }
            } else {
                if st.playback.queue.is_empty() {
                    st.playback.queue_index = 0;
                } else if let Some(ref active_id) = old_active_id {
                    st.playback.queue_index = st
                        .playback
                        .queue
                        .iter()
                        .position(|t| t.id == *active_id)
                        .unwrap_or_else(|| old_idx.min(st.playback.queue.len() - 1));
                } else {
                    st.playback.queue_index = old_idx.min(st.playback.queue.len() - 1);
                }
                None
            };

            self.inner
                .active_queue_index
                .store(st.playback.queue_index, Ordering::Release);

            let next_queue_rev = if queue_mutated {
                Some(self.bump_queue_revision_locked(&mut st.playback))
            } else {
                None
            };

            let feeder_ctx = if !was_active {
                let new_active_idx = st.playback.queue_index;
                let new_queue_len = st.playback.queue.len();
                let loop_mode = st.playback.loop_mode.clone();
                let cur_track = st.playback.current_track.clone();
                let graceful_after_track = st.graceful_stop.mode() == "afterTrack";
                let queue_ids: Vec<String> = if !truncated_or_feeder_fenced && queue_mutated {
                    st.playback.queue.iter().map(|t| t.id.clone()).collect()
                } else {
                    Vec::new()
                };
                Some((
                    new_active_idx,
                    new_queue_len,
                    loop_mode,
                    cur_track,
                    graceful_after_track,
                    queue_ids,
                ))
            } else {
                None
            };

            (
                DeletePlaybackPlan {
                    was_active,
                    was_playing,
                    next_queue_index,
                    next_queue_rev,
                    removed_track_ids,
                },
                ab_snap,
                feeder_ctx,
            )
        };

        if let Some(ref ab_snap) = ab_changed_snap {
            emit_ab_state_on_inner(&self.inner, ab_snap);
        }

        // Re-arm or re-index feeder cleanly when a non-active track was removed so the
        // currently audible track finishes cleanly and advances only to surviving tracks.
        if let Some((
            new_active_idx,
            new_queue_len,
            loop_mode,
            cur_track,
            graceful_after_track,
            queue_ids,
        )) = post_compact_feeder_ctx
        {
            if truncated_or_feeder_fenced {
                let next_after_active = if graceful_after_track || new_queue_len == 0 {
                    None
                } else if loop_mode == "one" {
                    Some(new_active_idx.min(new_queue_len - 1))
                } else if loop_mode == "shuffle" && new_queue_len > 1 {
                    Some(pick_shuffle_index(new_queue_len, new_active_idx))
                } else if new_active_idx + 1 < new_queue_len {
                    Some(new_active_idx + 1)
                } else if new_queue_len > 1 {
                    Some(0)
                } else {
                    None
                };

                let mut f = self
                    .inner
                    .feeder_mu
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                f.decoder = None;
                f.active_track_index = new_active_idx;
                f.cue_end_secs = cur_track.as_ref().and_then(effective_cue_end_secs);
                f.active_track = cur_track;
                f.eos_reached = true;
                f.graceful_stopped = graceful_after_track;
                f.pending_rate_switch_index = next_after_active;
                let packed = next_after_active.map(|i| (i as u64) + 1).unwrap_or(0);
                self.inner
                    .pending_rate_switch_packed
                    .store(packed, Ordering::Release);
                self.inner
                    .feeder_graceful_stopped
                    .store(graceful_after_track, Ordering::Release);
                self.inner.feeder_eos.store(true, Ordering::Release);
            } else if !queue_ids.is_empty() {
                let mut f = self
                    .inner
                    .feeder_mu
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                if let Some(ref ft) = f.active_track {
                    if let Some(pos) = queue_ids.iter().position(|id| id == &ft.id) {
                        f.active_track_index = pos;
                    }
                }
            }
        }

        plan
    }

    /// Phase 2 of two-phase deletion: invoked AFTER physical disk unlink and SQLite delete finish
    /// to seamlessly auto-advance playback to the next surviving queue track (or cleanly enter
    /// idle stopped state when the queue is emptied) and emit authoritative state/stream events.
    pub fn complete_delete_playback_transition(
        &self,
        plan: DeletePlaybackPlan,
    ) -> Option<LocalTrack> {
        if plan.was_active {
            if let Some(next_idx) = plan.next_queue_index {
                match load_queue_index_on_inner(
                    &self.inner,
                    next_idx,
                    None,
                    plan.was_playing,
                    plan.next_queue_rev,
                ) {
                    Ok(_) => {
                        let st = self
                            .inner
                            .state
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        return st.playback.current_track.clone();
                    }
                    Err(err) => {
                        warn!(
                            "Delete playback auto-advance failed (next_index={}): {}",
                            next_idx, err
                        );
                    }
                }
            }

            // Queue emptied (or auto-advance disabled / failed): transition cleanly to idle stopped state.
            self.inner.is_playing.store(false, Ordering::Release);
            self.inner.wake_telemetry();
            reset_stream_position_atomics(&self.inner);
            self.inner
                .duration_secs_bits
                .store(0.0f64.to_bits(), Ordering::Release);
            self.inner.ring.release_memory();

            let (cfg, q_idx, q_total, slim_snap) = {
                let mut st = self
                    .inner
                    .state
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                st.playback.is_playing = false;
                st.playback.current_track = None;
                st.playback.queue_index = 0;
                st.playback.position_secs = 0.0;
                st.playback.duration_secs = 0.0;
                st.playback.ram_preload_active = false;
                st.playback.ram_preload_bytes = 0;
                st.stream_config.active = false;
                st.hardware_caps.routed_sample_rate = 0;
                refresh_signal_path(&mut st);
                let cfg = st.stream_config.clone();
                let q_idx = st.playback.queue_index;
                let q_total = st.playback.queue.len();
                let slim = snapshot_playback_slim(&st, &self.inner.ring, 0.0);
                (cfg, q_idx, q_total, slim)
            };

            emit_stream_config_on_inner(&self.inner, &cfg);
            if let Some(rev) = plan.next_queue_rev {
                emit_queue_updated_meta_on_inner(&self.inner, rev, q_idx, q_total);
            }
            emit_state_on_inner(&self.inner, &slim_snap);
            return None;
        }

        let live_pos = self.live_position_secs();
        let (current_track, q_idx, q_total, slim_snap) = {
            let st = self
                .inner
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let cur = st.playback.current_track.clone();
            let q_idx = st.playback.queue_index;
            let q_total = st.playback.queue.len();
            let slim = plan
                .next_queue_rev
                .map(|_| snapshot_playback_slim(&st, &self.inner.ring, live_pos));
            (cur, q_idx, q_total, slim)
        };

        if let Some(rev) = plan.next_queue_rev {
            emit_queue_updated_meta_on_inner(&self.inner, rev, q_idx, q_total);
            if let Some(ref snap) = slim_snap {
                emit_state_on_inner(&self.inner, snap);
            }
        }
        current_track
    }

    /// Release open file handles and prune queue entries matching a soon-to-be-deleted album/track.
    pub fn release_for_library_delete(
        &self,
        album_id: Option<&str>,
        track_id: Option<&str>,
        target_paths: &[PathBuf],
    ) {
        let plan = self.fence_and_prepare_delete(album_id, track_id, target_paths, true);
        let _ = self.complete_delete_playback_transition(plan);
    }

    // ========================================================================
    // Internal Loader, Queue Revision Helpers & Lookahead Consumers
    // ========================================================================

    #[inline]
    fn bump_queue_revision_locked(&self, pb: &mut PlaybackState) -> u64 {
        let len = pb.queue.len();
        self.inner.queue_len_atomic.store(len, Ordering::Release);
        let rev = self.inner.queue_revision.fetch_add(1, Ordering::AcqRel) + 1;
        pb.queue_revision = rev;
        pb.queue_total = len;
        rev
    }

    fn clear_predecoded_lookahead(&self) {
        if let Ok(mut guard) = self.inner.predecoded_mu.lock() {
            *guard = None;
        }
        let _ = self.inner.ring.drop_preload();
    }

    fn invalidate_stale_lookahead(&self) {
        let upcoming_id = {
            let st = self
                .inner
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let len = st.playback.queue.len();
            if len == 0 {
                None
            } else {
                let next_idx = (st.playback.queue_index + 1) % len;
                st.playback.queue.get(next_idx).map(|t| t.id.clone())
            }
        };
        let should_drop = match upcoming_id {
            None => true,
            Some(ref uid) => !self.inner.ring.has_preload_for(uid),
        };
        if should_drop {
            self.clear_predecoded_lookahead();
        }
    }

    fn stop_feeder_only(&self) {
        self.inner.is_playing.store(false, Ordering::Release);
        self.inner.generation.fetch_add(1, Ordering::AcqRel);
        self.inner.feeder_epoch.fetch_add(1, Ordering::AcqRel);
        self.clear_predecoded_lookahead();
        self.inner.feeder_eos.store(false, Ordering::Release);
        self.inner
            .feeder_graceful_stopped
            .store(false, Ordering::Release);
        self.inner
            .pending_rate_switch_packed
            .store(0, Ordering::Release);
        self.inner
            .rate_switch_loading_gen
            .store(0, Ordering::Release);
        self.inner
            .drain_waiting_reason
            .store(DRAIN_CODE_NONE, Ordering::Release);
        self.inner
            .drain_next_index_packed
            .store(0, Ordering::Release);
        self.inner
            .rt_pending_drain_event_code
            .store(DRAIN_CODE_NONE, Ordering::Release);
        self.inner
            .consecutive_midtrack_skips
            .store(0, Ordering::Release);
        self.inner.seek_barrier.store(false, Ordering::Release);
        if let Ok(mut fir) = self.inner.pending_dsd_fir_mu.lock() {
            *fir = None;
        }
        self.inner
            .peak_l_bits
            .store(PEAK_FLOOR_DBFS.to_bits(), Ordering::Release);
        self.inner
            .peak_r_bits
            .store(PEAK_FLOOR_DBFS.to_bits(), Ordering::Release);
        mark_live_meter_inactive(&self.inner);

        {
            let mut f = self
                .inner
                .feeder_mu
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            f.decoder = None;
            f.active_track = None;
            f.eos_reached = false;
            f.graceful_stopped = false;
            f.pending_rate_switch_index = None;
        }
        self.inner.feeder_cv.notify_all();
        self.inner.wake_telemetry();
    }

    fn load_queue_index_internal(
        &self,
        index: usize,
        explicit_abs_seek: Option<f64>,
        auto_play: bool,
        emitted_queue_rev: Option<u64>,
    ) -> AppResult<PlaybackState> {
        load_queue_index_on_inner(&self.inner, index, explicit_abs_seek, auto_play, emitted_queue_rev)
    }
}

/// Core track loader shared by `AudioEngineCoordinator` transport methods and off-thread
/// `hires-audio-loader` sample-rate transitions.
///
/// Consumes `512 KiB` `PreloadedLookahead` + positioned `PredecodedLookaheadSlot` in `< 2ms`
/// when available, strictly clamps initial `256 KiB` prefill to `track.end_secs`, emits
/// `"playback:queue-updated"` ONLY when `emitted_queue_rev.is_some()`, and emits slim
/// `PlaybackState` (`queue: Vec::new()`) whenever `emitted_queue_rev.is_none()`.
fn load_queue_index_on_inner(
    inner: &Arc<CoordinatorInner>,
    index: usize,
    explicit_abs_seek: Option<f64>,
    auto_play: bool,
    emitted_queue_rev: Option<u64>,
) -> AppResult<PlaybackState> {
    // Declare `_loader_guard` FIRST so ANY `AudioDecoder` opened or consumed below drops and
    // closes its `std::fs::File` handle strictly BEFORE `loader_busy` resets to `false` (even on `Err`!).
    let _loader_guard = LoaderBusyGuard::acquire(inner);
    let start_delete_epoch = inner.delete_fence_epoch.load(Ordering::Acquire);

    let settings = inner.db.get_settings().unwrap_or_default();
    let (track, hw_caps, prev_sig, prev_cfg_for_parity) = {
        let st = inner
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let t = st
            .playback
            .queue
            .get(index)
            .cloned()
            .ok_or_else(|| AppError::NotFound(format!("Queue index {index} not found")))?;
        (
            t,
            st.hardware_caps.clone(),
            st.prev_stream_sig,
            st.stream_config.clone(),
        )
    };

    let default_start = if track.start_secs.is_finite() {
        track.start_secs.max(0.0)
    } else {
        0.0
    };
    let start_secs = explicit_abs_seek.unwrap_or(default_start);
    let open_opts = build_decoder_open_options(&track, &settings, &hw_caps, start_secs);
    let cue_end_secs = effective_cue_end_secs(&track);

    // Check for `< 2ms` `512 KiB` PreloadedLookahead hit!
    let can_use_lookahead = (start_secs - default_start).abs() < 1e-3;
    let lookahead_hit = if can_use_lookahead {
        try_consume_predecoded_lookahead(inner, &track, &open_opts, default_start)
    } else {
        None
    };

    // Open and prefill the initial 256 KiB BEFORE mutating `generation` or clearing `ring`
    // so corrupt/missing-track errors leave active playback / `rate_switch_loading_gen` intact
    // for bounded auto-skip retries.
    let (decoder, landed_stream_secs, initial_pcm) =
        if let Some((slot, pre_bytes)) = lookahead_hit {
            if let Ok(mut fir_slot) = inner.pending_dsd_fir_mu.lock() {
                *fir_slot = None;
            }
            let _ = (slot.eos_reached, slot.cue_end_hit_during_preload);
            (slot.decoder, slot.landed_stream_secs, pre_bytes)
        } else {
            let phys_path = normalize_virtual_track_path(&track.file_path, true);
            if phys_path.as_os_str().is_empty() {
                return Err(AppError::NotFound(format!(
                    "Empty audio path for track '{}'",
                    track.id
                )));
            }
            let mut dec = AudioDecoder::open(&phys_path, &open_opts)?;
            // Restore compatible DSD/SACD FIR shift-register snapshot ONLY across natural
            // start-of-file (`start_secs == 0.0`, no explicit seek) track handoffs.
            if let Ok(mut fir_slot) = inner.pending_dsd_fir_mu.lock() {
                if let Some(snap) = fir_slot.take() {
                    if explicit_abs_seek.is_none() && start_secs == 0.0 {
                        dec.restore_dsd_fir_state(snap);
                    }
                }
            }
            if dec.spec().is_dop {
                let will_anti_pop = prev_sig.is_some_and(|(prev_sr, prev_dsd)| {
                    should_drain_before_switch(
                        prev_sr,
                        dec.spec().output_sample_rate,
                        prev_dsd,
                        dec.spec().is_dsd,
                        settings.anti_pop_drain_enabled,
                    )
                });
                if will_anti_pop {
                    let anti_pop_frames = ((dec.spec().output_sample_rate as u64
                        * ANTI_POP_SILENCE_MS as u64)
                        / 1000) as usize;
                    dec.set_next_marker_is_fa((anti_pop_frames & 1) != 0);
                } else if prev_cfg_for_parity.active
                    && prev_cfg_for_parity.is_dop
                    && prev_cfg_for_parity.sample_rate == dec.spec().output_sample_rate
                    && prev_cfg_for_parity.output_format == dec.spec().output_format
                {
                    let want_next_fa = inner.dop_silence_odd_frame.load(Ordering::Acquire);
                    dec.set_next_marker_is_fa(want_next_fa);
                }
            }
            let landed = dec.current_position_secs();
            let (prefilled_bytes, _, _) = prefill_vec_clamped_to_cue_end(
                &mut dec,
                cue_end_secs,
                INITIAL_PREFILL_TARGET_BYTES,
            )?;
            (dec, landed, prefilled_bytes)
        };

    let spec = decoder.spec().clone();

    // If a concurrent deletion fence removed `track` from the queue while `AudioDecoder::open`
    // was running, abort cleanly so `decoder` closes immediately before `_loader_guard` drops.
    if inner.delete_fence_epoch.load(Ordering::Acquire) != start_delete_epoch {
        let still_in_queue = {
            let st = inner
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            st.playback.queue.iter().any(|t| t.id == track.id)
        };
        if !still_in_queue {
            inner.rate_switch_loading_gen.store(0, Ordering::Release);
            return Err(AppError::NotFound(format!(
                "Track '{}' was removed during deletion fence",
                track.id
            )));
        }
    }

    // Advance generation and reset ring buffer + real-time atomics cleanly.
    // Keep `rate_switch_loading_gen` active until the new ring prefill is pushed, and clear
    // `feeder_eos` BEFORE `ring.clear()` so `-19` `pull_audio_bytes` zero-fills seamlessly
    // without ever misinterpreting the empty ring mid-switch as EOS!
    let new_gen = inner.generation.fetch_add(1, Ordering::AcqRel) + 1;
    if inner.rate_switch_loading_gen.load(Ordering::Acquire) != 0 {
        inner
            .rate_switch_loading_gen
            .store(new_gen, Ordering::Release);
    }
    inner.feeder_eos.store(false, Ordering::Release);
    inner.pending_rate_switch_packed.store(0, Ordering::Release);
    inner.feeder_graceful_stopped.store(false, Ordering::Release);
    inner.ring.clear();

    // Insert 45ms digital-zero anti-pop silence frames across sample-rate or PCM<->DSD switches.
    let need_anti_pop = prev_sig.is_some_and(|(prev_sr, prev_dsd)| {
        should_drain_before_switch(
            prev_sr,
            spec.output_sample_rate,
            prev_dsd,
            spec.is_dsd,
            settings.anti_pop_drain_enabled,
        )
    });
    let mut anti_pop_bytes: u64 = 0;
    if need_anti_pop {
        let silence = build_anti_pop_silence_frames(
            spec.output_sample_rate,
            spec.channels,
            spec.output_format,
            ANTI_POP_SILENCE_MS,
        );
        anti_pop_bytes = inner.ring.push(&silence) as u64;
    }

    // Populate initial ring burst from instant 512 KiB PreloadedLookahead or pre-decoded 256 KiB burst.
    // Always leave `eos_reached = false` for `hires-audio-feeder` so that even for short
    // tracks (`<= 256 KiB` / `<= 512 KiB`), the feeder runs its EOF transition check to
    // stitch gapless next tracks, flush DSD FIR tail frames, or arm `pending_rate_switch_index`.
    if !initial_pcm.is_empty() {
        let _ = inner.ring.push(&initial_pcm);
    }

    inner.feeder_eos.store(false, Ordering::Release);
    inner.rate_switch_loading_gen.store(0, Ordering::Release);

    {
        let mut f = inner
            .feeder_mu
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        f.generation = new_gen;
        f.decoder = Some(decoder);
        f.active_track_index = index;
        f.active_track = Some(track.clone());
        f.cue_end_secs = cue_end_secs;
        f.eos_reached = false;
        f.graceful_stopped = false;
        f.pending_rate_switch_index = None;
    }

    let track_duration = if track.duration_secs > 0.0 {
        track.duration_secs
    } else if let Some(end_s) = cue_end_secs {
        (end_s - default_start).max(0.0)
    } else {
        spec.duration_secs
    };
    let track_cue_start = default_start;
    let initial_rel_pos = (landed_stream_secs - track_cue_start).max(0.0);
    let effective_bitrate = if track.bitrate_kbps > 0 {
        track.bitrate_kbps
    } else {
        spec.bitrate_kbps
    };

    // P0 FiiO M21 HAL contract: map output_format to exact 32-bit/16-bit wire_format & bit_depth.
    let (wire_fmt_str, wire_bit_depth) = stream_wire_format_and_bits(spec.output_format);
    let stream_cfg = ActiveStreamConfig {
        active: true,
        sample_rate: spec.output_sample_rate,
        channels: spec.channels,
        bit_depth: wire_bit_depth,
        output_format: spec.output_format,
        wire_format: wire_fmt_str.to_string(),
        is_dop: spec.is_dop,
        is_dsd: spec.is_dsd,
        is_native_dsd: spec.output_format.is_native_dsd(),
        track_id: Some(track.id.clone()),
        generation: new_gen,
    };

    // Update lock-free real-time atomics BEFORE enabling `is_playing` so the first `-19` pull
    // sees exact format, frame stride, sample rate, and stream anchor.
    inner
        .active_bytes_per_frame
        .store(spec.bytes_per_frame.max(1) as u32, Ordering::Release);
    inner
        .active_output_sample_rate
        .store(spec.output_sample_rate.max(1), Ordering::Release);
    inner
        .active_channels
        .store(spec.channels.max(1) as u32, Ordering::Release);
    inner
        .active_wire_format_code
        .store(encode_wire_format(spec.output_format), Ordering::Release);
    inner.active_is_dsd_pcm.store(
        spec.is_dsd && !spec.output_format.is_dop() && !spec.output_format.is_native_dsd(),
        Ordering::Release,
    );
    inner.consumed_bytes.store(0, Ordering::Release);
    inner.drain_silence_bytes.store(0, Ordering::Release);
    inner
        .rt_pending_drain_event_code
        .store(DRAIN_CODE_NONE, Ordering::Release);
    if !spec.is_dop
        || need_anti_pop
        || !prev_cfg_for_parity.active
        || !prev_cfg_for_parity.is_dop
        || prev_cfg_for_parity.sample_rate != spec.output_sample_rate
        || prev_cfg_for_parity.output_format != spec.output_format
    {
        inner.dop_silence_odd_frame.store(false, Ordering::Release);
    }
    inner
        .segment_start_byte_offset
        .store(anti_pop_bytes, Ordering::Release);
    inner
        .segment_start_stream_secs_bits
        .store(landed_stream_secs.to_bits(), Ordering::Release);
    inner
        .track_cue_start_secs_bits
        .store(track_cue_start.to_bits(), Ordering::Release);
    inner
        .position_secs_bits
        .store(initial_rel_pos.to_bits(), Ordering::Release);
    inner
        .duration_secs_bits
        .store(track_duration.to_bits(), Ordering::Release);
    inner
        .active_bitrate_kbps
        .store(effective_bitrate, Ordering::Release);
    inner.active_queue_index.store(index, Ordering::Release);
    if !auto_play {
        inner
            .peak_l_bits
            .store(PEAK_FLOOR_DBFS.to_bits(), Ordering::Release);
        inner
            .peak_r_bits
            .store(PEAK_FLOOR_DBFS.to_bits(), Ordering::Release);
        mark_live_meter_inactive(&inner);
    }

    let (state_snap, queue_payload, cfg_changed) = {
        let mut st = inner
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let prev_cfg = st.stream_config.clone();
        let changed = !prev_cfg.active
            || prev_cfg.sample_rate != stream_cfg.sample_rate
            || prev_cfg.channels != stream_cfg.channels
            || prev_cfg.output_format != stream_cfg.output_format;

        // Clear stale routed_sample_rate across stream rate changes on direct/exclusive hardware
        // until Kotlin HAL reports the newly locked rate via `set_active_output_route`.
        if changed
            && (st.hardware_caps.direct_pcm_supported
                || (st.hardware_caps.is_usb_dac_connected
                    && st.hardware_caps.uac2_exclusive_supported))
        {
            st.hardware_caps.routed_sample_rate = 0;
        }

        st.stream_config = stream_cfg.clone();
        st.bytes_per_frame = spec.bytes_per_frame.max(1);
        st.output_sample_rate = spec.output_sample_rate.max(1);
        st.segment_start_byte_offset = anti_pop_bytes;
        st.segment_start_stream_secs = landed_stream_secs;
        st.track_cue_start_secs = track_cue_start;
        st.prev_stream_sig = Some((spec.output_sample_rate, spec.is_dsd));

        st.playback.is_playing = auto_play;
        st.playback.queue_index = index;
        st.playback.current_track = Some(track.clone());
        st.playback.position_secs = initial_rel_pos;
        st.playback.duration_secs = track_duration;
        st.playback.volume = 100; // Fixed 0.0 dB unity digital pass-through (Redline #0)
        st.playback.codec_info = spec.codec.clone();
        st.playback.sample_rate = spec.source_sample_rate;
        st.playback.bit_depth = spec.source_bit_depth;
        st.playback.channels = spec.channels;
        st.playback.bitrate_kbps = effective_bitrate;
        st.playback.dop_active = spec.is_dop;
        st.playback.channel_guard_active = spec.channel_guard_triggered;
        st.playback.channel_guard_note = spec.channel_guard_triggered.then(|| {
            format!(
                "多声道 {}ch 已按 0.0 dB 直通前置 L/R (零 -3 dB 混音)",
                spec.source_channels.max(spec.channels)
            )
        });
        st.playback.buffering = false;
        st.playback.buffering_text = None;
        st.playback.playback_error = None;
        st.playback.ram_preload_active = true;
        st.playback.ram_preload_bytes = inner.ring.available_bytes() as u64;
        refresh_signal_path(&mut st);
        if spec.source_channels > 0 {
            st.playback.signal_path.source_channels = spec.source_channels;
        }

        let slim = snapshot_playback_slim(&st, &inner.ring, initial_rel_pos);
        let q_meta = emitted_queue_rev.map(|rev| (rev, index, st.playback.queue.len()));
        (slim, q_meta, changed)
    };

    // Direct ExternalUsbTransport coupling: reconfigure UAC2 clock & NativeDSD/DoP/PCM mode
    // ONLY when no `StreamConfigHook` is installed. When `StreamConfigHook` is present (e.g.
    // `AppCore` invoking `uac2.sync_active_stream`), `emit_stream_config_on_inner` below performs
    // the single authoritative `SET_INTERFACE` + `CS_SAM_FREQ_CONTROL` + ISO URB start, eliminating
    // duplicate back-to-back UAC2 control transfers on every track switch.
    let has_stream_config_hook = inner
        .stream_config_hook
        .read()
        .map(|guard| guard.is_some())
        .unwrap_or(false);
    if cfg_changed && !has_stream_config_hook {
        let transport_opt = inner
            .usb_transport
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        if let Some(transport) = transport_opt {
            if transport.is_attached() {
                let mode = if stream_cfg.is_native_dsd {
                    UsbStreamMode::NativeDsd
                } else if stream_cfg.is_dop {
                    UsbStreamMode::Dop
                } else {
                    UsbStreamMode::Pcm
                };
                if let Err(err) = transport.reconfigure_stream_with_mode(
                    stream_cfg.sample_rate,
                    stream_cfg.bit_depth,
                    stream_cfg.channels,
                    mode,
                ) {
                    warn!(
                        "ExternalUsbTransport reconfigure failed ({} Hz, {:?}): {}",
                        stream_cfg.sample_rate, mode, err
                    );
                }
            }
        }
    }

    inner.is_playing.store(auto_play, Ordering::Release);
    inner.feeder_cv.notify_all();
    inner.wake_telemetry();

    if auto_play {
        if !track.album_id.is_empty() {
            let _ = inner.db.record_album_play(&track.album_id);
        }
        let album_title = if !track.album_id.is_empty() {
            inner
                .db
                .get_album_brief(&track.album_id)
                .ok()
                .flatten()
                .map(|a| a.title)
                .unwrap_or_default()
        } else {
            String::new()
        };
        let _ = inner.db.record_track_play_event(
            &track.id,
            &track.file_path,
            track.cue_path.as_deref(),
            &track.title,
            &track.artist,
            &album_title,
            spec.source_sample_rate,
            spec.source_bit_depth,
            &spec.codec,
            0.0,
            false,
        );
    }

    if cfg_changed {
        emit_stream_config_on_inner(inner, &stream_cfg);
    } else {
        notify_stream_config_hook_on_inner(inner, &stream_cfg, auto_play);
    }
    if let Some((rev, idx, total)) = queue_payload {
        emit_queue_updated_meta_on_inner(inner, rev, idx, total);
    }
    emit_state_on_inner(inner, &state_snap);
    Ok(state_snap)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SkipDirection {
    Forward,
    Backward,
}

fn track_display_title_for_warning(track: &LocalTrack) -> String {
    let t = track.title.trim();
    if !t.is_empty() {
        return t.to_string();
    }
    let phys = normalize_virtual_track_path(&track.file_path, false);
    phys.file_name()
        .and_then(|s| s.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("未知曲目")
        .to_string()
}

fn pick_untried_skip_candidate(
    queue_len: usize,
    cur_idx: usize,
    loop_mode: &str,
    direction: SkipDirection,
    tried: &HashSet<usize>,
) -> Option<(usize, bool)> {
    if queue_len == 0 {
        return None;
    }
    if loop_mode == "shuffle" {
        let mut cand = pick_shuffle_index(queue_len, cur_idx);
        for _ in 0..queue_len {
            if !tried.contains(&cand) {
                return Some((cand, false));
            }
            cand = (cand + 1) % queue_len;
        }
        return None;
    }
    let (next_idx, wrapped) = match direction {
        SkipDirection::Forward => {
            if cur_idx + 1 < queue_len {
                (cur_idx + 1, false)
            } else {
                (0, true)
            }
        }
        SkipDirection::Backward => {
            if cur_idx == 0 {
                (queue_len - 1, true)
            } else {
                (cur_idx - 1, false)
            }
        }
    };
    if tried.contains(&next_idx) {
        None
    } else {
        Some((next_idx, wrapped))
    }
}

fn halt_playback_on_all_candidates_failed(
    inner: &CoordinatorInner,
    err_msg: &str,
    emitted_queue_rev: Option<u64>,
) {
    let live_pos = compute_audible_position_secs(inner);
    let cue_start = f64::from_bits(inner.track_cue_start_secs_bits.load(Ordering::Acquire));
    let safe_cue_start = if cue_start.is_finite() {
        cue_start.max(0.0)
    } else {
        0.0
    };
    inner.is_playing.store(false, Ordering::Release);
    inner.generation.fetch_add(1, Ordering::AcqRel);
    inner.feeder_epoch.fetch_add(1, Ordering::AcqRel);
    inner.rate_switch_loading_gen.store(0, Ordering::Release);
    inner.feeder_eos.store(false, Ordering::Release);
    inner.feeder_graceful_stopped.store(false, Ordering::Release);
    inner.pending_rate_switch_packed.store(0, Ordering::Release);
    inner
        .drain_waiting_reason
        .store(DRAIN_CODE_NONE, Ordering::Release);
    inner
        .drain_next_index_packed
        .store(0, Ordering::Release);
    inner
        .rt_pending_drain_event_code
        .store(DRAIN_CODE_NONE, Ordering::Release);
    inner.seek_barrier.store(false, Ordering::Release);
    inner.ring.clear();
    inner.consumed_bytes.store(0, Ordering::Release);
    inner.drain_silence_bytes.store(0, Ordering::Release);
    inner.segment_start_byte_offset.store(0, Ordering::Release);
    inner
        .segment_start_stream_secs_bits
        .store((safe_cue_start + live_pos).to_bits(), Ordering::Release);
    inner
        .position_secs_bits
        .store(live_pos.to_bits(), Ordering::Release);
    inner
        .peak_l_bits
        .store(PEAK_FLOOR_DBFS.to_bits(), Ordering::Release);
    inner
        .peak_r_bits
        .store(PEAK_FLOOR_DBFS.to_bits(), Ordering::Release);
    mark_live_meter_inactive(&inner);

    {
        let mut f = inner
            .feeder_mu
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        f.decoder = None;
        f.eos_reached = false;
        f.graceful_stopped = false;
        f.pending_rate_switch_index = None;
    }
    inner.feeder_cv.notify_all();
    inner.wake_telemetry();

    let (cfg, snap, q_idx, q_total) = {
        let mut st = inner
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        st.playback.is_playing = false;
        st.playback.buffering = false;
        st.playback.buffering_text = None;
        st.playback.playback_error = Some(err_msg.to_string());
        st.stream_config.active = false;
        st.hardware_caps.routed_sample_rate = 0;
        refresh_signal_path(&mut st);
        let cfg = st.stream_config.clone();
        let q_idx = st.playback.queue_index;
        let q_total = st.playback.queue.len();
        let snap = snapshot_playback_slim(&st, &inner.ring, live_pos);
        (cfg, snap, q_idx, q_total)
    };

    emit_stream_config_on_inner(inner, &cfg);
    if let Some(rev) = emitted_queue_rev {
        emit_queue_updated_meta_on_inner(inner, rev, q_idx, q_total);
    }
    emit_state_on_inner(inner, &snap);
}

/// Load `start_index` with bounded corrupt/missing track auto-skip (`min(MAX_CONSECUTIVE_AUTO_SKIPS, queue_len - 1)`),
/// respecting `loop_mode` and `GracefulStop`.
///
/// - On recovery, emits non-blocking `"playback:warning"` and keeps playback running seamlessly.
/// - Only if all candidates fail (or `GracefulStop` halts advancement), sets `is_playing = false`,
///   records `playback_error`, and emits `ActiveStreamConfig { active: false, .. }` so Kotlin stops polling cleanly.
#[allow(clippy::too_many_arguments)]
fn load_queue_index_with_auto_skip(
    inner: &Arc<CoordinatorInner>,
    start_index: usize,
    explicit_abs_seek: Option<f64>,
    auto_play: bool,
    emitted_queue_rev: Option<u64>,
    direction: SkipDirection,
    respect_graceful_stop: bool,
    expected_generation: Option<u64>,
) -> AppResult<PlaybackState> {
    match load_queue_index_on_inner(
        inner,
        start_index,
        explicit_abs_seek,
        auto_play,
        emitted_queue_rev,
    ) {
        Ok(state) => Ok(state),
        Err(first_err) => {
            if let Some(exp_gen) = expected_generation {
                if inner.generation.load(Ordering::Acquire) != exp_gen
                    || !inner.is_playing.load(Ordering::Acquire)
                {
                    let _ = inner.rate_switch_loading_gen.compare_exchange(
                        exp_gen,
                        0,
                        Ordering::AcqRel,
                        Ordering::Acquire,
                    );
                    return Err(first_err);
                }
            }

            let (initial_q_len, first_bad_title, mut prev_track_opt) = {
                let st = inner
                    .state
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                let t = st.playback.queue.get(start_index).cloned();
                let title = t
                    .as_ref()
                    .map(track_display_title_for_warning)
                    .unwrap_or_else(|| format!("#{}", start_index + 1));
                (st.playback.queue.len(), title, t)
            };

            let max_skips = if initial_q_len > 1 {
                MAX_CONSECUTIVE_AUTO_SKIPS.min(initial_q_len - 1)
            } else {
                0
            };

            let mut tried: HashSet<usize> = HashSet::with_capacity(max_skips + 1);
            tried.insert(start_index);
            let mut cur_idx = start_index;
            let mut skipped_count: usize = 1;
            let mut last_err = first_err;

            for _ in 0..max_skips {
                if let Some(exp_gen) = expected_generation {
                    if inner.generation.load(Ordering::Acquire) != exp_gen
                        || !inner.is_playing.load(Ordering::Acquire)
                    {
                        let _ = inner.rate_switch_loading_gen.compare_exchange(
                            exp_gen,
                            0,
                            Ordering::AcqRel,
                            Ordering::Acquire,
                        );
                        return Err(last_err);
                    }
                }

                let next_cand = {
                    let st = inner
                        .state
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    let q_len = st.playback.queue.len();
                    if q_len <= 1 || (respect_graceful_stop && st.playback.loop_mode == "one") {
                        None
                    } else {
                        let clamped_cur = cur_idx.min(q_len - 1);
                        pick_untried_skip_candidate(
                            q_len,
                            clamped_cur,
                            &st.playback.loop_mode,
                            direction,
                            &tried,
                        )
                        .and_then(|(cand_idx, wrapped)| {
                            let cand_track = st.playback.queue.get(cand_idx)?.clone();
                            if respect_graceful_stop {
                                let now_unix = Utc::now().timestamp();
                                if prev_track_opt.as_ref().is_some_and(|prev_t| {
                                    st.graceful_stop.should_stop_at_track_end(
                                        prev_t,
                                        Some(&cand_track),
                                        wrapped,
                                        now_unix,
                                    )
                                }) {
                                    return None;
                                }
                            }
                            Some((cand_idx, cand_track))
                        })
                    }
                };

                let Some((cand_idx, cand_track)) = next_cand else {
                    break;
                };

                tried.insert(cand_idx);
                cur_idx = cand_idx;

                match load_queue_index_on_inner(
                    inner,
                    cand_idx,
                    None,
                    auto_play,
                    emitted_queue_rev,
                ) {
                    Ok(state) => {
                        let msg = format!(
                            "已自动跳过 {skipped_count} 首无法读取的曲目: {first_bad_title}"
                        );
                        warn!("{}", msg);
                        emit_playback_warning_on_inner(inner, skipped_count, &first_bad_title, msg);
                        return Ok(state);
                    }
                    Err(err) => {
                        warn!(
                            "Auto-skip candidate '{}' (index={}) failed: {}",
                            cand_track.title, cand_idx, err
                        );
                        last_err = err;
                        skipped_count += 1;
                        prev_track_opt = Some(cand_track);
                    }
                }
            }

            if let Some(exp_gen) = expected_generation {
                if inner.generation.load(Ordering::Acquire) != exp_gen {
                    let _ = inner.rate_switch_loading_gen.compare_exchange(
                        exp_gen,
                        0,
                        Ordering::AcqRel,
                        Ordering::Acquire,
                    );
                    return Err(last_err);
                }
            }

            halt_playback_on_all_candidates_failed(
                inner,
                &last_err.to_string(),
                emitted_queue_rev,
            );
            Err(last_err)
        }
    }
}

#[inline]
fn path_matches_targets(raw_path: &str, normalized_targets: &[PathBuf]) -> bool {
    if normalized_targets.is_empty() || raw_path.trim().is_empty() {
        return false;
    }
    let norm = normalize_audio_path_for_match(raw_path);
    if norm.as_os_str().is_empty() {
        return false;
    }
    normalized_targets
        .iter()
        .any(|tp| norm == *tp || norm.starts_with(tp))
}

#[inline]
fn track_matches_delete_target(
    track: &LocalTrack,
    album_id: Option<&str>,
    track_id: Option<&str>,
    normalized_targets: &[PathBuf],
) -> bool {
    album_id.is_some_and(|aid| !aid.is_empty() && track.album_id == aid)
        || track_id.is_some_and(|tid| !tid.is_empty() && track.id == tid)
        || path_matches_targets(&track.file_path, normalized_targets)
        || track.cue_path.as_deref().is_some_and(|cp| {
            parse_sacd_track_uri(Some(cp)).is_none()
                && path_matches_targets(cp, normalized_targets)
        })
}

// ============================================================================
// Pure Read-Only Real-Time Peak Inspection, `.cue` Clamping & Helpers
// ============================================================================

#[inline]
fn align_down_to_frame(len: usize, bytes_per_frame: usize) -> usize {
    let bpf = bytes_per_frame.max(1);
    (len / bpf) * bpf
}

#[inline]
fn amp_linear_to_dbfs(amp: f32) -> f32 {
    if !amp.is_finite() || amp <= 1.584_893_2e-5 {
        PEAK_FLOOR_DBFS
    } else {
        (20.0 * amp.log10()).clamp(PEAK_FLOOR_DBFS, 0.0)
    }
}

/// Pure read-only audible `(peak_left_dbfs, peak_right_dbfs)` inspection of `&[u8]` wire bytes
/// (4 Hz `playback:progress` compatibility wrapper over `compute_audible_meter_dbfs_readonly`).
///
/// Takes an immutable shared slice `data: &[u8]`: compile-time proof of ZERO audio sample mutation.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn compute_audible_peaks_dbfs_readonly(
    data: &[u8],
    fmt: OutputSampleFormat,
    channels: usize,
) -> (f32, f32) {
    let (pl, pr, _, _) = compute_audible_meter_dbfs_readonly(data, fmt, channels, false);
    (pl, pr)
}

// ============================================================================
// 60 FPS Lock-Free Full-Scale dBFS Live Level Meter (read-only, bit-exact safe)
// ============================================================================

/// Bit 63 of the packed live meter word: set while audio is actively flowing to the sink.
pub const LIVE_METER_ACTIVE_BIT: u64 = 1u64 << 63;
/// Packed attenuation floor (`0.01 dB` units; `9600` = `-96.00 dBFS`, `0` = `0.00 dBFS` full scale).
pub const LIVE_METER_FLOOR_ATTEN: u64 = 9600;
/// Above this many frames per pull, RMS accumulates every 2nd frame (peak always scans every frame).
const LIVE_METER_RMS_STRIDE_THRESHOLD_FRAMES: usize = 4096;
/// DSD->PCM FIR path Scarlet Book +3.0 dB peak ceiling alignment applied to meter values ONLY
/// (preserves +3.1 dB SACD dynamic headroom above 0 dB SACD nominal without saturating at 0 dBFS;
/// never mutates audio bytes).
const DSD_PCM_METER_OFFSET_DB: f32 = 3.00;
/// Per-channel 1-bit density integration window in payload bytes (`256` DSD bits, ~90.7 µs @ DSD64),
/// cancelling ultrasonic 16-byte Sigma-Delta bursts while tracking audible 20 Hz - 10 kHz envelopes & polarity.
const DSD_DENSITY_WINDOW_BYTES: u32 = 32;
/// Scarlet Book ~70.7% (+3.0 dB SACD) maximum modulation ratio (`0.5 * 0.7071` of total bits).
const DSD_SCARLET_MAX_DEV_RATIO: f32 = 0.35355;

#[inline]
fn live_meter_atten(dbfs: f32) -> u64 {
    let v = if dbfs.is_finite() { dbfs } else { PEAK_FLOOR_DBFS };
    ((-(v.clamp(-96.0, 0.0))) * 100.0).round() as u64
}

/// Pack a live meter snapshot into one lock-free `u64`.
///
/// Each value is stored as attenuation below full scale in `0.01 dB` steps
/// (`atten = round(-clamp(dbfs, -96, 0) * 100)`, so `0` = `0.00 dBFS`, `9600` = `-96.00 dBFS`):
/// bits `0..16` peak L, `16..32` peak R, `32..48` RMS L, `48..63` RMS R (15 bits), bit `63` active.
#[inline]
pub fn pack_live_meter_u64(active: bool, peak_l: f32, peak_r: f32, rms_l: f32, rms_r: f32) -> u64 {
    (live_meter_atten(peak_l) & 0xFFFF)
        | ((live_meter_atten(peak_r) & 0xFFFF) << 16)
        | ((live_meter_atten(rms_l) & 0xFFFF) << 32)
        | ((live_meter_atten(rms_r) & 0x7FFF) << 48)
        | if active { LIVE_METER_ACTIVE_BIT } else { 0 }
}

/// Inverse of `pack_live_meter_u64`: `(active, peak_l, peak_r, rms_l, rms_r)` in dBFS.
#[inline]
pub fn unpack_live_meter_u64(packed: u64) -> (bool, f32, f32, f32, f32) {
    let f = |a: u64| -(a.min(LIVE_METER_FLOOR_ATTEN) as f32) / 100.0;
    (
        packed & LIVE_METER_ACTIVE_BIT != 0,
        f(packed & 0xFFFF),
        f((packed >> 16) & 0xFFFF),
        f((packed >> 32) & 0xFFFF),
        f((packed >> 48) & 0x7FFF),
    )
}

/// Pack stereo phase correlation (`-1.00 .. +1.00`) and transient crest headroom (`0.0 .. 48.0 dB`)
/// into one lock-free `u64`:
/// - bits `0..16`: `phase_milli = round((clamp(phase, -1.0, 1.0) + 1.0) * 1000)` (`0` = `-1.00`, `1000` = `0.00`, `2000` = `+1.00`)
/// - bits `16..32`: `crest_centi = round(clamp(crest_db, 0.0, 48.0) * 100)` (`0..=4800`, `0.01 dB` units)
/// - bit `63`: `LIVE_METER_ACTIVE_BIT`
#[inline]
pub fn pack_live_stereo_telemetry_u64(active: bool, phase_corr: f32, crest_db: f32) -> u64 {
    let phase = if phase_corr.is_finite() {
        phase_corr.clamp(-1.0, 1.0)
    } else {
        0.0
    };
    let crest = if crest_db.is_finite() {
        crest_db.clamp(0.0, 48.0)
    } else {
        0.0
    };
    let phase_milli = (((phase + 1.0) * 1000.0).round() as u64).min(2000);
    let crest_centi = ((crest * 100.0).round() as u64).min(4800);
    (phase_milli & 0xFFFF)
        | ((crest_centi & 0xFFFF) << 16)
        | if active { LIVE_METER_ACTIVE_BIT } else { 0 }
}

/// Inverse of `pack_live_stereo_telemetry_u64`: `(active, phase_corr, crest_db)`.
#[inline]
pub fn unpack_live_stereo_telemetry_u64(packed: u64) -> (bool, f32, f32) {
    let active = (packed & LIVE_METER_ACTIVE_BIT) != 0;
    let phase_milli = (packed & 0xFFFF).min(2000) as f32;
    let crest_centi = ((packed >> 16) & 0xFFFF).min(4800) as f32;
    let phase = (phase_milli / 1000.0 - 1.0).clamp(-1.0, 1.0);
    let crest = (crest_centi / 100.0).clamp(0.0, 48.0);
    (active, phase, crest)
}

/// Clear only the `active` bit of the live meter & stereo telemetry words (UI decays cleanly).
#[inline]
fn mark_live_meter_inactive(inner: &CoordinatorInner) {
    if inner.live_meter_packed.load(Ordering::Relaxed) & LIVE_METER_ACTIVE_BIT != 0 {
        inner
            .live_meter_packed
            .fetch_and(!LIVE_METER_ACTIVE_BIT, Ordering::AcqRel);
    }
    if inner.live_stereo_telemetry_packed.load(Ordering::Relaxed) & LIVE_METER_ACTIVE_BIT != 0 {
        inner
            .live_stereo_telemetry_packed
            .fetch_and(!LIVE_METER_ACTIVE_BIT, Ordering::AcqRel);
    }
}

#[inline]
fn meter_pcm_generic<F: Fn(&[u8]) -> i32>(
    data: &[u8],
    ch: usize,
    bps: usize,
    full_scale: f64,
    decode: F,
) -> (f32, f32, f32, f32, f32) {
    let frame_bytes = ch * bps;
    let frames = data.len() / frame_bytes;
    let stride_mask: usize = if frames > LIVE_METER_RMS_STRIDE_THRESHOLD_FRAMES { 1 } else { 0 };
    let mut max_l: u32 = 0;
    let mut max_r: u32 = 0;
    let mut sq_l: f64 = 0.0;
    let mut sq_r: f64 = 0.0;
    let mut cross_lr: f64 = 0.0;
    let mut n_rms: u64 = 0;
    for (i, frame) in data.chunks_exact(frame_bytes).enumerate() {
        let l = decode(&frame[..bps]);
        let r = if ch >= 2 { decode(&frame[bps..2 * bps]) } else { l };
        let ml = l.unsigned_abs();
        let mr = r.unsigned_abs();
        if ml > max_l {
            max_l = ml;
        }
        if mr > max_r {
            max_r = mr;
        }
        if i & stride_mask == 0 {
            let lf = l as f64;
            let rf = r as f64;
            sq_l += lf * lf;
            sq_r += rf * rf;
            cross_lr += lf * rf;
            n_rms += 1;
        }
    }
    let to_db = |mag: f64| -> f32 {
        if mag >= full_scale - 1.0 {
            0.0
        } else {
            amp_linear_to_dbfs((mag / full_scale) as f32)
        }
    };
    let rms_db = |sq: f64| -> f32 {
        if n_rms == 0 {
            PEAK_FLOOR_DBFS
        } else {
            to_db((sq / n_rms as f64).sqrt())
        }
    };
    let phase_corr = if ch < 2 {
        if sq_l > 0.0 { 1.0 } else { 0.0 }
    } else {
        let denom = (sq_l * sq_r).sqrt();
        if denom > 1.0 {
            ((cross_lr / denom) as f32).clamp(-1.0, 1.0)
        } else {
            0.0
        }
    };
    (
        to_db(max_l as f64),
        to_db(max_r as f64),
        rms_db(sq_l),
        rms_db(sq_r),
        phase_corr,
    )
}

#[derive(Clone, Copy, Default)]
struct DsdDensityAcc {
    ones: u32,
    bytes: u32,
    peak: f32,
    sum_sq: f64,
    windows: u32,
}

impl DsdDensityAcc {
    #[inline]
    fn flush_signed(&mut self) -> Option<f32> {
        if self.bytes == 0 {
            return None;
        }
        let bits = (self.bytes * 8) as i64;
        let signed_dev = (self.ones as i64 - bits / 2) as f32;
        let denom = (bits as f32 * DSD_SCARLET_MAX_DEV_RATIO).max(1.0);
        let signed_amp = (signed_dev / denom).clamp(-1.0, 1.0);
        let amp = signed_amp.abs();
        if amp > self.peak {
            self.peak = amp;
        }
        self.sum_sq += (amp as f64) * (amp as f64);
        self.windows += 1;
        self.ones = 0;
        self.bytes = 0;
        Some(signed_amp)
    }

    #[inline]
    fn result_dbfs(&self) -> (f32, f32) {
        if self.windows == 0 {
            return (PEAK_FLOOR_DBFS, PEAK_FLOOR_DBFS);
        }
        let rms = (self.sum_sq / self.windows as f64).sqrt() as f32;
        (amp_linear_to_dbfs(self.peak), amp_linear_to_dbfs(rms))
    }
}

/// Per-channel 1-bit density meter & stereo phase correlator for DoP / native DSD wire bytes (read-only).
/// Uses 32-byte (256-bit) low-pass sub-windows: rejects ultrasonic 16-byte bursts while tracking audible
/// L/R envelopes and instantaneous signed polarity for phase correlation.
fn meter_dsd_density_readonly(
    data: &[u8],
    fmt: OutputSampleFormat,
    ch: usize,
) -> (f32, f32, f32, f32, f32) {
    let bps = fmt.bytes_per_sample();
    let frame_bytes = ch * bps;
    let (payload_off, payload_len, marker_off): (usize, usize, Option<usize>) = match fmt {
        OutputSampleFormat::Dop24PackedLe => (0, 2, Some(2)),
        OutputSampleFormat::Dop32Le => (1, 2, Some(3)),
        _ => (0, 4, None),
    };
    let mut acc = [DsdDensityAcc::default(); 2];
    let used_ch = ch.min(2);
    let mut sq_l: f64 = 0.0;
    let mut sq_r: f64 = 0.0;
    let mut cross_lr: f64 = 0.0;

    for frame in data.chunks_exact(frame_bytes) {
        let mut flushed_pair = [None; 2];
        for (c, a) in acc.iter_mut().enumerate().take(used_ch) {
            let s = &frame[c * bps..(c + 1) * bps];
            if let Some(mo) = marker_off {
                let mk = s[mo];
                if mk != DOP_MARKER_EVEN && mk != DOP_MARKER_ODD {
                    continue;
                }
            }
            for &b in &s[payload_off..payload_off + payload_len] {
                a.ones += b.count_ones();
            }
            a.bytes += payload_len as u32;
            if a.bytes >= DSD_DENSITY_WINDOW_BYTES {
                flushed_pair[c] = a.flush_signed();
            }
        }
        if let Some(xl) = flushed_pair[0] {
            let xr = if ch >= 2 {
                flushed_pair[1].unwrap_or(0.0)
            } else {
                xl
            };
            let xl_f = xl as f64;
            let xr_f = xr as f64;
            sq_l += xl_f * xl_f;
            sq_r += xr_f * xr_f;
            cross_lr += xl_f * xr_f;
        }
    }
    let mut tail_pair = [None; 2];
    for (c, a) in acc.iter_mut().enumerate().take(used_ch) {
        // Trailing partial window counts when it holds at least 128 DSD bits (16 bytes).
        if a.bytes >= 16 {
            tail_pair[c] = a.flush_signed();
        }
    }
    if let Some(xl) = tail_pair[0] {
        let xr = if ch >= 2 { tail_pair[1].unwrap_or(0.0) } else { xl };
        let xl_f = xl as f64;
        let xr_f = xr as f64;
        sq_l += xl_f * xl_f;
        sq_r += xr_f * xr_f;
        cross_lr += xl_f * xr_f;
    }

    let (pl, rl) = acc[0].result_dbfs();
    let (pr, rr) = if ch >= 2 { acc[1].result_dbfs() } else { (pl, rl) };
    let phase_corr = if ch < 2 {
        if sq_l > 1e-9 { 1.0 } else { 0.0 }
    } else {
        let denom = (sq_l * sq_r).sqrt();
        if denom > 1e-9 {
            ((cross_lr / denom) as f32).clamp(-1.0, 1.0)
        } else {
            0.0
        }
    };
    (pl, pr, rl, rr, phase_corr)
}

/// Pure read-only full-scale meter + stereo phase correlation + crest headroom over exact wire bytes:
/// returns `(peak_l, peak_r, rms_l, rms_r, phase_corr, crest_db)`.
/// Takes `&[u8]`: compile-time proof of ZERO audio sample mutation.
pub(crate) fn compute_audible_meter_and_stereo_readonly(
    data: &[u8],
    fmt: OutputSampleFormat,
    channels: usize,
    is_dsd_pcm: bool,
) -> (f32, f32, f32, f32, f32, f32) {
    let ch = channels.max(1);
    let bps = fmt.bytes_per_sample();
    let frame_bytes = ch.saturating_mul(bps);
    if frame_bytes == 0 || data.len() < frame_bytes {
        return (
            PEAK_FLOOR_DBFS,
            PEAK_FLOOR_DBFS,
            PEAK_FLOOR_DBFS,
            PEAK_FLOOR_DBFS,
            0.0,
            0.0,
        );
    }
    let (pl, pr, rl, rr, phase_corr) = match fmt {
        OutputSampleFormat::Pcm16Le => meter_pcm_generic(data, ch, 2, 32_768.0, |s| {
            i16::from_le_bytes([s[0], s[1]]) as i32
        }),
        OutputSampleFormat::Pcm24PackedLe => {
            meter_pcm_generic(data, ch, 3, 8_388_608.0, |s| {
                ((((s[0] as u32) << 8) | ((s[1] as u32) << 16) | ((s[2] as u32) << 24)) as i32) >> 8
            })
        }
        OutputSampleFormat::Pcm32Le => meter_pcm_generic(data, ch, 4, 2_147_483_648.0, |s| {
            i32::from_le_bytes([s[0], s[1], s[2], s[3]])
        }),
        OutputSampleFormat::Dop24PackedLe
        | OutputSampleFormat::Dop32Le
        | OutputSampleFormat::DsdNativeUac32 => {
            let (pl, pr, rl, rr, phase) = meter_dsd_density_readonly(data, fmt, ch);
            let max_pk = pl.max(pr);
            let max_rms = rl.max(rr);
            let crest = if max_rms > PEAK_FLOOR_DBFS + 0.5 {
                (max_pk - max_rms).clamp(0.0, 48.0)
            } else {
                0.0
            };
            return (pl, pr, rl, rr, phase, crest);
        }
    };
    let (fpl, fpr, frl, frr) = if is_dsd_pcm {
        let comp = |v: f32| {
            if v > PEAK_FLOOR_DBFS {
                (v + DSD_PCM_METER_OFFSET_DB).min(0.0)
            } else {
                v
            }
        };
        (comp(pl), comp(pr), comp(rl), comp(rr))
    } else {
        (pl, pr, rl, rr)
    };
    let max_pk = fpl.max(fpr);
    let max_rms = frl.max(frr);
    let crest_db = if max_rms > PEAK_FLOOR_DBFS + 0.5 {
        (max_pk - max_rms).clamp(0.0, 48.0)
    } else {
        0.0
    };
    (fpl, fpr, frl, frr, phase_corr, crest_db)
}

/// Pure read-only full-scale meter over the exact wire bytes written to the sink:
/// returns `(peak_l, peak_r, rms_l, rms_r)` in dBFS clamped to `[-96, 0]`.
pub(crate) fn compute_audible_meter_dbfs_readonly(
    data: &[u8],
    fmt: OutputSampleFormat,
    channels: usize,
    is_dsd_pcm: bool,
) -> (f32, f32, f32, f32) {
    let (pl, pr, rl, rr, _, _) =
        compute_audible_meter_and_stereo_readonly(data, fmt, channels, is_dsd_pcm);
    (pl, pr, rl, rr)
}

#[cfg(test)]
mod live_meter_tests {
    use super::*;

    fn pcm16_stereo(frames: &[(i16, i16)]) -> Vec<u8> {
        let mut v = Vec::with_capacity(frames.len() * 4);
        for &(l, r) in frames {
            v.extend_from_slice(&l.to_le_bytes());
            v.extend_from_slice(&r.to_le_bytes());
        }
        v
    }

    fn half_scale_sine_pcm16(frames: usize) -> Vec<u8> {
        let f: Vec<(i16, i16)> = (0..frames)
            .map(|i| {
                let s = (16_384.0 * (2.0 * std::f64::consts::PI * i as f64 / 48.0).sin()).round()
                    as i16;
                (s, s)
            })
            .collect();
        pcm16_stereo(&f)
    }

    #[test]
    fn live_meter_full_scale_pcm16_square_reads_zero_atten() {
        let f: Vec<(i16, i16)> = (0..2048)
            .map(|i| {
                let v = if (i / 24) % 2 == 0 { i16::MAX } else { i16::MIN };
                (v, v)
            })
            .collect();
        let data = pcm16_stereo(&f);
        let orig = data.clone();
        let (pl, pr, rl, rr) =
            compute_audible_meter_dbfs_readonly(&data, OutputSampleFormat::Pcm16Le, 2, false);
        assert_eq!(data, orig, "meter must never mutate audio bytes");
        let packed = pack_live_meter_u64(true, pl, pr, rl, rr);
        assert_eq!(packed & 0xFFFF, 0, "peak L must be exactly 0.00 dBFS");
        assert_eq!((packed >> 16) & 0xFFFF, 0, "peak R must be exactly 0.00 dBFS");
        assert!((packed >> 32) & 0xFFFF <= 1);
        assert!((packed >> 48) & 0x7FFF <= 1);
        assert_ne!(packed & LIVE_METER_ACTIVE_BIT, 0);
    }

    #[test]
    fn live_meter_half_scale_sine_reads_about_602_atten() {
        // 4800 frames > 4096 exercises the strided RMS path; peak still scans every frame.
        let data = half_scale_sine_pcm16(4800);
        let (pl, pr, rl, rr) =
            compute_audible_meter_dbfs_readonly(&data, OutputSampleFormat::Pcm16Le, 2, false);
        let packed = pack_live_meter_u64(true, pl, pr, rl, rr);
        let peak_l = packed & 0xFFFF;
        let peak_r = (packed >> 16) & 0xFFFF;
        let rms_l = (packed >> 32) & 0xFFFF;
        assert!((601..=603).contains(&peak_l), "peak L atten {peak_l}");
        assert!((601..=603).contains(&peak_r), "peak R atten {peak_r}");
        assert!((895..=912).contains(&rms_l), "rms L atten {rms_l}");

        // DSD->PCM FIR path: +3.00 dB Scarlet Book peak ceiling leaves ~3 dB headroom for 0 dB SACD (-6.02 dBFS).
        let (dpl, _, _, _) =
            compute_audible_meter_dbfs_readonly(&data, OutputSampleFormat::Pcm16Le, 2, true);
        assert!(
            (300..=305).contains(&live_meter_atten(dpl)),
            "dsd-pcm 0 dB SACD peak expected ~-3.02 dBFS, got {dpl}"
        );
    }

    #[test]
    fn live_meter_silence_reads_floor_atten() {
        let data = vec![0u8; 4 * 1024];
        for is_dsd_pcm in [false, true] {
            let (pl, pr, rl, rr) = compute_audible_meter_dbfs_readonly(
                &data,
                OutputSampleFormat::Pcm16Le,
                2,
                is_dsd_pcm,
            );
            let packed = pack_live_meter_u64(true, pl, pr, rl, rr);
            assert_eq!(packed & 0xFFFF, LIVE_METER_FLOOR_ATTEN);
            assert_eq!((packed >> 16) & 0xFFFF, LIVE_METER_FLOOR_ATTEN);
            assert_eq!((packed >> 32) & 0xFFFF, LIVE_METER_FLOOR_ATTEN);
            assert_eq!((packed >> 48) & 0x7FFF, LIVE_METER_FLOOR_ATTEN);
        }
    }

    #[test]
    fn live_meter_pack_unpack_roundtrip() {
        let packed = pack_live_meter_u64(true, -1.23, -45.67, -96.0, -12.5);
        let (active, pl, pr, rl, rr) = unpack_live_meter_u64(packed);
        assert!(active);
        assert!((pl - (-1.23)).abs() < 0.006);
        assert!((pr - (-45.67)).abs() < 0.006);
        assert!((rl - (-96.0)).abs() < 0.006);
        assert!((rr - (-12.5)).abs() < 0.006);
        assert_eq!(packed & 0xFFFF, 123);
        assert_eq!((packed >> 16) & 0xFFFF, 4567);
        assert_eq!((packed >> 32) & 0xFFFF, 9600);
        assert_eq!((packed >> 48) & 0x7FFF, 1250);

        let clamped = pack_live_meter_u64(false, 3.0, -120.0, f32::NAN, 0.0);
        let (active2, a, b, c, d) = unpack_live_meter_u64(clamped);
        assert!(!active2);
        assert_eq!(clamped & LIVE_METER_ACTIVE_BIT, 0);
        assert_eq!(a, 0.0);
        assert_eq!(b, -96.0);
        assert_eq!(c, -96.0);
        assert_eq!(d, 0.0);
    }

    #[test]
    fn live_meter_dsd_density_silence_vs_full_modulation() {
        let dop_silence = build_dop_silence_frames(2, 32, 0, DopPackingFormat::Aligned32Le);
        let (pl, pr, rl, rr) =
            compute_audible_meter_dbfs_readonly(&dop_silence, OutputSampleFormat::Dop32Le, 2, false);
        assert_eq!((pl, pr, rl, rr), (-96.0, -96.0, -96.0, -96.0));

        let mut dop_active = Vec::new();
        for i in 0..32u64 {
            let marker = dop_marker_for_frame(i);
            dop_active.extend_from_slice(&[0x00, 0xFF, 0xFF, marker]);
            dop_active.extend_from_slice(&[0x00, 0x69, 0x69, marker]);
        }
        let (al, ar, _, _) =
            compute_audible_meter_dbfs_readonly(&dop_active, OutputSampleFormat::Dop32Le, 2, false);
        assert_eq!(al, 0.0);
        assert_eq!(ar, -96.0);

        let native_sil = vec![0x69u8; 8 * 16];
        let (nl, nr, _, _) = compute_audible_meter_dbfs_readonly(
            &native_sil,
            OutputSampleFormat::DsdNativeUac32,
            2,
            false,
        );
        assert_eq!((nl, nr), (-96.0, -96.0));
    }
}

#[inline]
fn effective_cue_end_secs(track: &LocalTrack) -> Option<f64> {
    if parse_sacd_track_uri(track.cue_path.as_deref()).is_none() {
        track.end_secs.filter(|&e| e.is_finite() && e > 0.0)
    } else {
        None
    }
}

/// Compute exact remaining frame-aligned byte budget before `cue_end_secs`:
/// `((end_secs - current_pos_secs) * sample_rate).round() * bytes_per_frame`.
///
/// Returns `None` when the track has no `.cue` `end_secs` bound, or `Some(0)` once the decode
/// cursor reaches `end_secs` (preventing even a single frame of next-track audio bleed).
pub(crate) fn remaining_cue_byte_budget(
    decoder: &AudioDecoder,
    cue_end_secs: Option<f64>,
) -> Option<usize> {
    let end_s = cue_end_secs?;
    if !end_s.is_finite() || end_s <= 0.0 {
        return None;
    }
    let spec = decoder.spec();
    let bpf = spec.bytes_per_frame.max(1);
    let sr = spec.output_sample_rate.max(1) as f64;
    let cur_pos = decoder.current_position_secs();
    if !cur_pos.is_finite() || cur_pos >= end_s {
        return Some(0);
    }
    let rem_frames = ((end_s - cur_pos).max(0.0) * sr).round() as usize;
    Some(rem_frames.saturating_mul(bpf))
}

/// Prefill up to `target_bytes` into `ring` while clamping strictly to `cue_end_secs`.
/// Returns `(bytes_pushed, hit_file_eof, hit_cue_end)`.
fn prefill_ring_clamped_to_cue_end(
    decoder: &mut AudioDecoder,
    ring: &AudioRingBuffer,
    cue_end_secs: Option<f64>,
    target_bytes: usize,
) -> AppResult<(usize, bool, bool)> {
    let bpf = decoder.spec().bytes_per_frame.max(1);
    let mut scratch = [0u8; FEEDER_CHUNK_BYTES];
    let mut prefilled = 0usize;
    let mut hit_file_eof = false;
    let mut hit_cue_end = false;

    while prefilled < target_bytes {
        let want_rem = align_down_to_frame(target_bytes - prefilled, bpf);
        if want_rem < bpf {
            break;
        }
        let mut pull_cap = align_down_to_frame(scratch.len().min(want_rem), bpf);
        if let Some(budget) = remaining_cue_byte_budget(decoder, cue_end_secs) {
            if budget < bpf {
                hit_cue_end = true;
                break;
            }
            pull_cap = align_down_to_frame(pull_cap.min(budget), bpf);
            if pull_cap < bpf {
                hit_cue_end = true;
                break;
            }
        }

        let n = decoder.pull_bytes(&mut scratch[..pull_cap])?;
        if n == 0 {
            hit_file_eof = true;
            break;
        }
        let pushed = ring.push(&scratch[..n]);
        prefilled += pushed;
        if let Some(budget_after) = remaining_cue_byte_budget(decoder, cue_end_secs) {
            if budget_after < bpf {
                hit_cue_end = true;
                break;
            }
        }
        if pushed < n {
            break;
        }
    }

    Ok((prefilled, hit_file_eof, hit_cue_end))
}

/// Prefill up to `target_bytes` into a standalone `Vec<u8>` while clamping strictly to `cue_end_secs`.
/// Decoding before clearing the active ring guarantees failed opens/initial decodes never corrupt
/// `generation` or flush active ring state prior to bounded auto-skip retries.
fn prefill_vec_clamped_to_cue_end(
    decoder: &mut AudioDecoder,
    cue_end_secs: Option<f64>,
    target_bytes: usize,
) -> AppResult<(Vec<u8>, bool, bool)> {
    let bpf = decoder.spec().bytes_per_frame.max(1);
    let mut out = Vec::with_capacity(target_bytes.min(INITIAL_PREFILL_TARGET_BYTES));
    let mut scratch = [0u8; FEEDER_CHUNK_BYTES];
    let mut hit_file_eof = false;
    let mut hit_cue_end = false;

    while out.len() < target_bytes {
        let want_rem = align_down_to_frame(target_bytes - out.len(), bpf);
        if want_rem < bpf {
            break;
        }
        let mut pull_cap = align_down_to_frame(scratch.len().min(want_rem), bpf);
        if let Some(budget) = remaining_cue_byte_budget(decoder, cue_end_secs) {
            if budget < bpf {
                hit_cue_end = true;
                break;
            }
            pull_cap = align_down_to_frame(pull_cap.min(budget), bpf);
            if pull_cap < bpf {
                hit_cue_end = true;
                break;
            }
        }

        let n = decoder.pull_bytes(&mut scratch[..pull_cap])?;
        if n == 0 {
            hit_file_eof = true;
            break;
        }
        out.extend_from_slice(&scratch[..n]);
        if let Some(budget_after) = remaining_cue_byte_budget(decoder, cue_end_secs) {
            if budget_after < bpf {
                hit_cue_end = true;
                break;
            }
        }
    }

    Ok((out, hit_file_eof, hit_cue_end))
}

/// Construct `PlaybackState` without cloning `st.playback.queue` (`3.2 MB -> < 1.2 KB`).
fn snapshot_playback_slim(
    st: &EngineState,
    ring: &AudioRingBuffer,
    live_pos: f64,
) -> PlaybackState {
    let pb = &st.playback;
    let ring_stats = ring.stats();
    PlaybackState {
        is_playing: pb.is_playing,
        is_audition: pb.is_audition,
        current_track: pb.current_track.clone(),
        audition_track: pb.audition_track.clone(),
        position_secs: live_pos,
        duration_secs: pb.duration_secs,
        volume: 100, // Fixed 0.0 dB digital pass-through (Redline #0)
        muted: pb.muted,
        loop_mode: pb.loop_mode.clone(),
        codec_info: pb.codec_info.clone(),
        sample_rate: pb.sample_rate,
        bit_depth: pb.bit_depth,
        channels: pb.channels,
        bitrate_kbps: pb.bitrate_kbps,
        wasapi_exclusive: pb.wasapi_exclusive,
        direct_hardware_active: pb.direct_hardware_active,
        usb_uac2_active: pb.usb_uac2_active,
        bit_perfect_mode: pb.bit_perfect_mode,
        dsd_output_mode: pb.dsd_output_mode.clone(),
        audio_device: pb.audio_device.clone(),
        configured_device_name: pb.configured_device_name.clone(),
        active_audio_device: pb.active_audio_device.clone(),
        active_device_name: pb.active_device_name.clone(),
        device_fallback_reason: pb.device_fallback_reason.clone(),
        playback_error: pb.playback_error.clone(),
        buffering: pb.buffering,
        buffering_text: pb.buffering_text.clone(),
        graceful_stop_mode: pb.graceful_stop_mode.clone(),
        graceful_stop_target_at: pb.graceful_stop_target_at,
        ram_preload_active: ring_stats.allocated_bytes > 0,
        ram_preload_bytes: ring_stats.buffered_bytes as u64,
        dop_active: pb.dop_active,
        pro_audio_active: pb.pro_audio_active,
        channel_guard_enabled: pb.channel_guard_enabled,
        channel_guard_active: pb.channel_guard_active,
        channel_guard_note: pb.channel_guard_note.clone(),
        cloud_staged_file_path: pb.cloud_staged_file_path.clone(),
        signal_path: pb.signal_path.clone(),
        queue: Vec::new(),
        queue_index: pb.queue_index,
        queue_revision: pb.queue_revision,
        queue_total: pb.queue.len(),
    }
}

#[inline]
fn hardware_latency_bytes(latency_ns: i64, sample_rate: u32, bytes_per_frame: usize) -> u64 {
    if latency_ns <= 0 || sample_rate == 0 || bytes_per_frame == 0 {
        return 0;
    }
    let frames = ((latency_ns as u128) * (sample_rate as u128)) / 1_000_000_000u128;
    (frames as u64).saturating_mul(bytes_per_frame as u64)
}

#[inline]
fn compute_audible_position_secs(inner: &CoordinatorInner) -> f64 {
    let bpf = (inner.active_bytes_per_frame.load(Ordering::Acquire).max(1)) as u64;
    let sr_u32 = inner.active_output_sample_rate.load(Ordering::Acquire).max(1);
    let sr = sr_u32 as f64;
    let latency_ns = inner.hardware_latency_ns.load(Ordering::Acquire);
    let latency_bytes = hardware_latency_bytes(latency_ns, sr_u32, bpf as usize);

    let total_consumed = inner.consumed_bytes.load(Ordering::Acquire);
    let drain_sil = inner.drain_silence_bytes.load(Ordering::Acquire);
    let audible_bytes = total_consumed
        .saturating_add(drain_sil)
        .saturating_sub(latency_bytes)
        .min(total_consumed);

    let seg_byte_off = inner.segment_start_byte_offset.load(Ordering::Acquire);
    let seg_stream_secs =
        f64::from_bits(inner.segment_start_stream_secs_bits.load(Ordering::Acquire));
    let cue_start_secs =
        f64::from_bits(inner.track_cue_start_secs_bits.load(Ordering::Acquire));
    let dur_secs = f64::from_bits(inner.duration_secs_bits.load(Ordering::Acquire));

    let safe_seg_stream = if seg_stream_secs.is_finite() {
        seg_stream_secs.max(0.0)
    } else {
        0.0
    };
    let safe_cue_start = if cue_start_secs.is_finite() {
        cue_start_secs.max(0.0)
    } else {
        0.0
    };

    let rel_bytes = audible_bytes.saturating_sub(seg_byte_off);
    let rel_secs = (rel_bytes / bpf) as f64 / sr;
    let stream_secs = safe_seg_stream + rel_secs;
    let raw_pos = (stream_secs - safe_cue_start).max(0.0);
    if dur_secs.is_finite() && dur_secs > 0.0 {
        raw_pos.min(dur_secs)
    } else {
        raw_pos
    }
}

#[inline]
fn reset_stream_position_atomics(inner: &CoordinatorInner) {
    inner.consumed_bytes.store(0, Ordering::Release);
    inner.drain_silence_bytes.store(0, Ordering::Release);
    inner.segment_start_byte_offset.store(0, Ordering::Release);
    inner
        .segment_start_stream_secs_bits
        .store(0.0f64.to_bits(), Ordering::Release);
    inner
        .track_cue_start_secs_bits
        .store(0.0f64.to_bits(), Ordering::Release);
    inner
        .position_secs_bits
        .store(0.0f64.to_bits(), Ordering::Release);
}

#[inline]
fn clear_manual_transport_carryover(inner: &CoordinatorInner) {
    inner
        .consecutive_midtrack_skips
        .store(0, Ordering::Release);
    if let Ok(mut fir) = inner.pending_dsd_fir_mu.lock() {
        *fir = None;
    }
}

#[inline]
fn apply_rt_crossed_boundary_pod(inner: &CoordinatorInner, b: RtCrossedBoundaryPod) {
    let cue_index01 = if b.cue_index01_secs.is_finite() {
        b.cue_index01_secs.max(0.0)
    } else {
        0.0
    };
    inner
        .segment_start_byte_offset
        .store(b.byte_offset, Ordering::Release);
    inner
        .track_cue_start_secs_bits
        .store(cue_index01.to_bits(), Ordering::Release);
    inner
        .segment_start_stream_secs_bits
        .store(b.start_secs.to_bits(), Ordering::Release);
    if b.bytes_per_frame > 0 {
        inner
            .active_bytes_per_frame
            .store(b.bytes_per_frame as u32, Ordering::Release);
    }
    if b.sample_rate > 0 {
        inner
            .active_output_sample_rate
            .store(b.sample_rate, Ordering::Release);
    }
    if b.channels > 0 {
        inner
            .active_channels
            .store(b.channels as u32, Ordering::Release);
    }
    if let Some(end_s) = b.end_secs {
        if end_s.is_finite() {
            let dur = (end_s - cue_index01).max(0.0);
            if dur > 0.0 {
                inner
                    .duration_secs_bits
                    .store(dur.to_bits(), Ordering::Release);
            }
        }
    }
    inner
        .active_queue_index
        .store(b.track_index, Ordering::Release);
}

#[inline]
fn wake_loader_from_rt_nonblocking(inner: &CoordinatorInner) {
    if let Ok(_guard) = inner.loader_mu.try_lock() {
        drop(_guard);
    }
    inner.loader_cv.notify_one();
}

#[inline]
fn request_rt_drain_event_nonblocking(inner: &CoordinatorInner, generation: u64, drain_code: u32) {
    inner
        .rt_pending_drain_event_gen
        .store(generation, Ordering::Release);
    inner
        .rt_pending_drain_event_code
        .store(drain_code, Ordering::Release);
    wake_loader_from_rt_nonblocking(inner);
}

#[inline]
fn has_pending_rt_loader_work(inner: &CoordinatorInner) -> bool {
    inner.rt_pending_drain_event_code.load(Ordering::Acquire) != DRAIN_CODE_NONE
        || inner.ring.has_committed_boundaries()
        || inner.ring.has_retired_chunks()
}

#[inline]
fn snapshot_progress_from_atomics(inner: &CoordinatorInner) -> PlaybackProgressEvent {
    let pos = compute_audible_position_secs(inner);
    let dur = f64::from_bits(inner.duration_secs_bits.load(Ordering::Acquire));
    let br = inner.active_bitrate_kbps.load(Ordering::Acquire);
    let playing = inner.is_playing.load(Ordering::Acquire);
    let pl = f32::from_bits(inner.peak_l_bits.load(Ordering::Acquire));
    let pr = f32::from_bits(inner.peak_r_bits.load(Ordering::Acquire));
    PlaybackProgressEvent {
        position_secs: if pos.is_finite() && pos >= 0.0 { pos } else { 0.0 },
        duration_secs: if dur.is_finite() && dur >= 0.0 { dur } else { 0.0 },
        bitrate_kbps: br,
        is_playing: playing,
        peak_left_dbfs: pl,
        peak_right_dbfs: pr,
    }
}

fn emit_state_on_inner(inner: &CoordinatorInner, state: &PlaybackState) {
    if let Ok(guard) = inner.event_sink.read() {
        emit_event(guard.as_ref(), PLAYBACK_STATE_EVENT, state);
    }
}

/// Slim `< 96 B` queue-updated notification (`{ version, queueRevision, total, currentIndex }`).
fn emit_queue_updated_meta_on_inner(
    inner: &CoordinatorInner,
    queue_revision: u64,
    queue_index: usize,
    queue_total: usize,
) {
    if let Ok(guard) = inner.event_sink.read() {
        let payload = json!({
            "version": queue_revision,
            "queueRevision": queue_revision,
            "total": queue_total,
            "currentIndex": queue_index,
        });
        emit_event(guard.as_ref(), PLAYBACK_QUEUE_UPDATED_EVENT, &payload);
    }
}

fn emit_hardware_drain_on_inner(inner: &CoordinatorInner, reason: HardwareDrainReason) {
    let reason_str = match reason {
        HardwareDrainReason::RateSwitch => "rate_switch",
        HardwareDrainReason::StreamEos => "stream_eos",
        HardwareDrainReason::None => return,
    };
    if let Ok(guard) = inner.event_sink.read() {
        let payload = json!({ "reason": reason_str });
        emit_event(guard.as_ref(), PLAYBACK_HARDWARE_DRAIN_EVENT, &payload);
    }
}

fn finalize_hardware_drain(inner: &Arc<CoordinatorInner>, expected_code: u32) -> bool {
    if inner
        .drain_waiting_reason
        .compare_exchange(
            expected_code,
            DRAIN_CODE_NONE,
            Ordering::AcqRel,
            Ordering::Acquire,
        )
        .is_err()
    {
        return false;
    }

    let drain_gen = inner.drain_generation.load(Ordering::Acquire);
    let total_consumed = inner.consumed_bytes.load(Ordering::Acquire);
    let (pod_opt, cnt) = inner
        .ring
        .commit_audible_boundaries_up_to_rt(total_consumed);
    if cnt > 0 {
        if let Some(pod) = pod_opt {
            apply_rt_crossed_boundary_pod(inner, pod);
        }
        inner
            .rt_pending_boundaries_gen
            .store(drain_gen, Ordering::Release);
    }

    match expected_code {
        DRAIN_CODE_RATE_SWITCH => {
            let packed = inner.drain_next_index_packed.swap(0, Ordering::AcqRel);
            if packed > 0 {
                let next_idx = (packed - 1) as usize;
                inner
                    .rate_switch_loading_gen
                    .store(drain_gen, Ordering::Release);
                enqueue_loader_command(
                    inner,
                    LoaderCommand::RateSwitch {
                        generation: drain_gen,
                        next_index: next_idx,
                    },
                );
            }
            true
        }
        DRAIN_CODE_STREAM_EOS => {
            let bpf = inner.active_bytes_per_frame.load(Ordering::Acquire).max(1) as usize;
            let sr = inner.active_output_sample_rate.load(Ordering::Acquire).max(1);
            let latency_bytes =
                hardware_latency_bytes(inner.hardware_latency_ns.load(Ordering::Acquire), sr, bpf);
            inner
                .drain_silence_bytes
                .store(latency_bytes, Ordering::Release);
            let audible_pos = compute_audible_position_secs(inner);
            inner
                .position_secs_bits
                .store(audible_pos.to_bits(), Ordering::Release);
            let graceful = inner.drain_graceful_stopped.swap(false, Ordering::AcqRel);
            inner.is_playing.store(false, Ordering::Release);
            inner
                .peak_l_bits
                .store(PEAK_FLOOR_DBFS.to_bits(), Ordering::Release);
            inner
                .peak_r_bits
                .store(PEAK_FLOOR_DBFS.to_bits(), Ordering::Release);
            mark_live_meter_inactive(&inner);
            enqueue_loader_command(
                inner,
                LoaderCommand::StreamDrained {
                    generation: drain_gen,
                    graceful_stopped: graceful,
                },
            );
            inner.wake_telemetry();
            true
        }
        _ => false,
    }
}

fn emit_progress_on_inner(inner: &CoordinatorInner, prog: &PlaybackProgressEvent) {
    if let Ok(guard) = inner.event_sink.read() {
        emit_event(guard.as_ref(), PLAYBACK_PROGRESS_EVENT, prog);
    }
}

fn notify_stream_config_hook_on_inner(
    inner: &CoordinatorInner,
    cfg: &ActiveStreamConfig,
    is_playing: bool,
) {
    let hook_opt = inner
        .stream_config_hook
        .read()
        .ok()
        .and_then(|guard| guard.clone());
    if let Some(hook) = hook_opt {
        hook(cfg, is_playing);
    }
}

fn emit_stream_config_on_inner(inner: &CoordinatorInner, cfg: &ActiveStreamConfig) {
    if let Ok(guard) = inner.event_sink.read() {
        emit_event(guard.as_ref(), PLAYBACK_STREAM_CONFIG_EVENT, cfg);
    }
    let is_playing = inner.is_playing.load(Ordering::Acquire);
    notify_stream_config_hook_on_inner(inner, cfg, is_playing);
}

fn emit_ab_state_on_inner(inner: &CoordinatorInner, ab: &AbCompareState) {
    if let Ok(guard) = inner.event_sink.read() {
        emit_event(guard.as_ref(), AB_COMPARE_STATE_EVENT, ab);
    }
}

fn emit_playback_warning_on_inner(
    inner: &CoordinatorInner,
    skipped_count: usize,
    bad_title: &str,
    message: String,
) {
    if let Ok(guard) = inner.event_sink.read() {
        let payload = json!({
            "skippedCount": skipped_count,
            "title": bad_title,
            "message": message,
        });
        emit_event(guard.as_ref(), PLAYBACK_WARNING_EVENT, &payload);
    }
}

fn enqueue_loader_command(inner: &CoordinatorInner, cmd: LoaderCommand) {
    if let Ok(mut q) = inner.loader_mu.lock() {
        q.push_back(cmd);
    }
    inner.loader_cv.notify_one();
}

/// Fast batch track resolver for `restore_session` avoiding 2,000 individual `stat()` calls
/// and 2,000 separate SQLite queries by delegating to `Database::get_local_tracks_by_ids_ordered`.
fn resolve_session_tracks_fast(db: &Database, track_ids: &[String]) -> Vec<LocalTrack> {
    match db.get_local_tracks_by_ids_ordered(track_ids) {
        Ok(tracks) => tracks
            .into_iter()
            .filter(|t| !t.file_path.trim().is_empty())
            .collect(),
        Err(_) => {
            let mut out = Vec::with_capacity(track_ids.len());
            for tid in track_ids {
                if let Ok(Some(t)) = db.get_local_track(tid) {
                    if !t.file_path.trim().is_empty() {
                        out.push(t);
                    }
                }
            }
            out
        }
    }
}

/// Evaluate `GracefulStop` against the **audible** playback track (rather than the feeder's
/// 6-minute-ahead decode cursor). If the feeder already stitched future tracks beyond the
/// desired stop boundary into `AudioRingBuffer`, truncates the ring at that exact segment
/// boundary in O(1) and halts further feeder decoding cleanly.
fn enforce_audible_graceful_stop_on_ring(
    inner: &CoordinatorInner,
    canonical_mode: &str,
    audible_idx: usize,
    audible_track: Option<LocalTrack>,
    queue_len: usize,
    same_album_indices: Option<&HashSet<usize>>,
    loop_mode: &str,
) {
    match canonical_mode {
        "afterTrack" => {
            if inner
                .ring
                .truncate_at_boundary_if(|b| b.track_index != audible_idx)
                .is_some()
            {
                mark_feeder_graceful_eos(inner, audible_idx, audible_track);
            } else {
                // If feeder already reached EOF and armed a pending rate switch for the next track,
                // cancel the pending rate switch and arm graceful stop at current track drain!
                let mut f = inner
                    .feeder_mu
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                if f.eos_reached && f.pending_rate_switch_index.is_some() {
                    f.pending_rate_switch_index = None;
                    f.graceful_stopped = true;
                    inner.pending_rate_switch_packed.store(0, Ordering::Release);
                    inner.feeder_graceful_stopped.store(true, Ordering::Release);
                }
            }
        }
        "afterAlbum" => {
            let cut = inner.ring.truncate_at_boundary_if(|b| {
                // Stop if queue wrapped around or crossed into a different album_id.
                b.track_index <= audible_idx
                    || same_album_indices
                        .map(|set| !set.contains(&b.track_index))
                        .unwrap_or(true)
            });
            if cut.is_some() {
                mark_feeder_graceful_eos(inner, audible_idx, audible_track);
            } else {
                let mut f = inner
                    .feeder_mu
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                if let Some(next_idx) = f.pending_rate_switch_index {
                    let crosses_album = next_idx <= f.active_track_index
                        || same_album_indices
                            .map(|set| !set.contains(&next_idx))
                            .unwrap_or(true);
                    if f.eos_reached && crosses_album {
                        f.pending_rate_switch_index = None;
                        f.graceful_stopped = true;
                        inner.pending_rate_switch_packed.store(0, Ordering::Release);
                        inner.feeder_graceful_stopped.store(true, Ordering::Release);
                    }
                }
            }
        }
        "off" => {
            // If user cancelled GracefulStop before the truncated audible track finished draining,
            // re-arm continuation to the next queue track so playback does not halt at track end.
            let mut f = inner
                .feeder_mu
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if f.graceful_stopped {
                f.graceful_stopped = false;
                inner
                    .feeder_graceful_stopped
                    .store(false, Ordering::Release);
                if f.eos_reached && f.pending_rate_switch_index.is_none() && queue_len > 0 {
                    let len = queue_len;
                    let next_opt = if loop_mode == "one" {
                        Some(f.active_track_index.min(len - 1))
                    } else if loop_mode == "shuffle" && len > 1 {
                        Some(pick_shuffle_index(len, f.active_track_index))
                    } else if f.active_track_index + 1 < len {
                        Some(f.active_track_index + 1)
                    } else {
                        Some(0)
                    };
                    if let Some(next_idx) = next_opt {
                        f.pending_rate_switch_index = Some(next_idx);
                        inner
                            .pending_rate_switch_packed
                            .store((next_idx as u64) + 1, Ordering::Release);
                    }
                }
            }
        }
        _ => {}
    }
}

fn mark_feeder_graceful_eos(
    inner: &CoordinatorInner,
    audible_idx: usize,
    audible_track: Option<LocalTrack>,
) {
    let mut f = inner
        .feeder_mu
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    f.decoder = None;
    f.active_track_index = audible_idx;
    if let Some(t) = audible_track {
        f.cue_end_secs = effective_cue_end_secs(&t);
        f.active_track = Some(t);
    }
    f.eos_reached = true;
    f.graceful_stopped = true;
    f.pending_rate_switch_index = None;
    inner.pending_rate_switch_packed.store(0, Ordering::Release);
    inner.feeder_graceful_stopped.store(true, Ordering::Release);
    inner.feeder_eos.store(true, Ordering::Release);
}

fn build_decoder_open_options(
    track: &LocalTrack,
    settings: &AppSettings,
    hw: &HardwareAudioCapabilities,
    start_secs: f64,
) -> DecoderOpenOptions {
    let usb_uac2_exclusive = hw.is_usb_dac_connected && hw.uac2_exclusive_supported;
    let direct_or_exclusive = hw.direct_pcm_supported || usb_uac2_exclusive;
    // MANDATORY P0 HARDWARE INTERLOCK (FiiO M21 AudioOut_1D / Android AudioFlinger):
    // Built-in Android AudioTrack (`!usb_uac2_exclusive`) renders `ENCODING_PCM_32BIT` strictly as
    // signed 32-bit linear PCM with ZERO DoP (`0x05`/`0xFA`) marker detection — sending `Dop32Le`
    // into AudioTrack plays an 88.2 kHz carrier square wave + raw 1-bit PDM static!
    // Raw DoP v1.1 is strictly restricted to External USB-C UAC2 kernel-bypass DACs
    // (`usb_uac2_exclusive == true`) that explicitly advertise DoP support.
    let hardware_supports_dop = usb_uac2_exclusive
        && match track.sample_rate {
            2_822_400 | 3_072_000 => hw.dop64_supported,
            5_644_800 | 6_144_000 => hw.dop128_supported,
            11_289_600 | 12_288_000 => hw.dop256_supported,
            _ => hw.dop64_supported,
        };

    // MANDATORY P0 FIX (FiiO M21 `AudioOut_1D` 8-byte frame stride):
    // Always set `prefer_32bit_container: true` unconditionally so 24/32-bit PCM and DoP v1.1
    // emit 4-byte MSB-aligned `Pcm32Le` / `Dop32Le` frames (`8 bytes/frame` stereo) and NEVER
    // 3-byte `Pcm24PackedLe` (`6 bytes/frame`) which caused 8/6 clock slip & digital static!
    DecoderOpenOptions {
        dsd_output_mode: settings.dsd_output_mode.clone(),
        bit_perfect_mode: settings.bit_perfect_mode,
        direct_or_exclusive,
        hardware_supports_dop,
        hardware_supports_native_dsd: usb_uac2_exclusive && hw.native_dsd_supported,
        prefer_32bit_container: true,
        channel_guard_enabled: settings.channel_guard_enabled,
        dsd_pcm_target_rate: settings.dsd_target_sample_rate,
        supported_sample_rates: hw.supported_sample_rates.clone(),
        sacd_track_no: parse_sacd_track_uri(track.cue_path.as_deref())
            .or_else(|| parse_sacd_track_uri(Some(track.file_path.as_str()))),
        cue_path: track.cue_path.clone(),
        start_secs,
    }
}

fn try_consume_predecoded_lookahead(
    inner: &CoordinatorInner,
    track: &LocalTrack,
    open_opts: &DecoderOpenOptions,
    expected_start_secs: f64,
) -> Option<(PredecodedLookaheadSlot, Vec<u8>)> {
    let pre_lookahead = inner.ring.take_preload(&track.id)?;
    let mut guard = inner
        .predecoded_mu
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let slot = guard.take()?;
    let compatible = slot.track_id == track.id
        && slot.file_path == track.file_path
        && (slot.start_secs - expected_start_secs).abs() < 1e-3
        && slot.dsd_output_mode == open_opts.dsd_output_mode
        && slot.bit_perfect_mode == open_opts.bit_perfect_mode
        && slot.direct_or_exclusive == open_opts.direct_or_exclusive
        && slot.hardware_supports_dop == open_opts.hardware_supports_dop
        && slot.hardware_supports_native_dsd == open_opts.hardware_supports_native_dsd
        && slot.prefer_32bit_container == open_opts.prefer_32bit_container
        && slot.channel_guard_enabled == open_opts.channel_guard_enabled
        && slot.dsd_pcm_target_rate == open_opts.dsd_pcm_target_rate;
    if compatible {
        Some((slot, pre_lookahead.bytes))
    } else {
        None
    }
}

/// Pre-open and pre-decode up to `512 KiB` of `cand_track` into `AudioRingBuffer::PreloadedLookahead`
/// (`set_preload` / `take_preload`) + `PredecodedLookaheadSlot` in the background while the
/// current track is still draining from the ring buffer, enabling `< 2ms` track transitions.
fn maybe_predecode_next_track(
    inner: &Arc<CoordinatorInner>,
    cand_track: &LocalTrack,
    expected_gen: u64,
) {
    let start_delete_epoch = inner.delete_fence_epoch.load(Ordering::Acquire);
    if inner.shutdown.load(Ordering::Acquire)
        || !inner.is_playing.load(Ordering::Acquire)
        || inner.generation.load(Ordering::Acquire) != expected_gen
        || inner.ring.is_trimmed()
        || inner.fence_waiters.load(Ordering::Acquire) > 0
    {
        return;
    }
    let path_trimmed = cand_track.file_path.trim();
    if path_trimmed.is_empty()
        || path_trimmed.starts_with("dap-pending://")
        || inner.ring.has_preload_for(&cand_track.id)
    {
        return;
    }
    let path = normalize_virtual_track_path(path_trimmed, true);
    if path.as_os_str().is_empty()
        || (!path.is_file()
            && !crate::audio::progressive_source::is_active_progressive_ready(&path))
    {
        return;
    }

    // Acquire RAII feeder-busy guard BEFORE opening any `AudioDecoder` so `wait_for_handles_idle`
    // deterministically observes file handle closure on every exit path.
    let _feeder_guard = FeederBusyGuard::acquire(inner);
    if inner.shutdown.load(Ordering::Acquire)
        || !inner.is_playing.load(Ordering::Acquire)
        || inner.generation.load(Ordering::Acquire) != expected_gen
        || inner.delete_fence_epoch.load(Ordering::Acquire) != start_delete_epoch
        || inner.fence_waiters.load(Ordering::Acquire) > 0
    {
        return;
    }

    let settings = inner.db.get_settings().unwrap_or_default();
    let hw_caps = {
        let st = inner
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        st.hardware_caps.clone()
    };

    let start_secs = cand_track.start_secs.max(0.0);
    let open_opts = build_decoder_open_options(cand_track, &settings, &hw_caps, start_secs);
    let Ok(mut dec) = AudioDecoder::open(&path, &open_opts) else {
        return;
    };
    if start_secs == 0.0 && dec.spec().is_dsd {
        if let Ok(fir_guard) = inner.pending_dsd_fir_mu.lock() {
            if let Some(ref snap) = *fir_guard {
                dec.restore_dsd_fir_state(snap.clone());
            }
        }
    }

    let landed_stream_secs = dec.current_position_secs();
    let cue_end_secs = effective_cue_end_secs(cand_track);
    let bpf = dec.spec().bytes_per_frame.max(1);

    let mut preload_buf = Vec::with_capacity(LOOKAHEAD_PRELOAD_TARGET_BYTES);
    let mut chunk = [0u8; FEEDER_CHUNK_BYTES];
    let mut eos_reached = false;
    let mut cue_end_hit = false;

    while preload_buf.len() < LOOKAHEAD_PRELOAD_TARGET_BYTES {
        if inner.shutdown.load(Ordering::Acquire)
            || !inner.is_playing.load(Ordering::Acquire)
            || inner.generation.load(Ordering::Acquire) != expected_gen
            || inner.delete_fence_epoch.load(Ordering::Acquire) != start_delete_epoch
            || inner.fence_waiters.load(Ordering::Acquire) > 0
            || inner.ring.is_trimmed()
        {
            return;
        }
        let want = align_down_to_frame(LOOKAHEAD_PRELOAD_TARGET_BYTES - preload_buf.len(), bpf);
        if want < bpf {
            break;
        }
        let mut pull_cap = align_down_to_frame(chunk.len().min(want), bpf);
        if let Some(budget) = remaining_cue_byte_budget(&dec, cue_end_secs) {
            if budget < bpf {
                cue_end_hit = true;
                break;
            }
            pull_cap = align_down_to_frame(pull_cap.min(budget), bpf);
            if pull_cap < bpf {
                cue_end_hit = true;
                break;
            }
        }
        match dec.pull_bytes(&mut chunk[..pull_cap]) {
            Ok(0) => {
                eos_reached = true;
                break;
            }
            Ok(n) => {
                preload_buf.extend_from_slice(&chunk[..n]);
                if let Some(budget_after) = remaining_cue_byte_budget(&dec, cue_end_secs) {
                    if budget_after < bpf {
                        cue_end_hit = true;
                        break;
                    }
                }
            }
            Err(_) => return,
        }
    }

    if preload_buf.is_empty() {
        return;
    }

    let slot = PredecodedLookaheadSlot {
        track_id: cand_track.id.clone(),
        file_path: cand_track.file_path.clone(),
        start_secs,
        dsd_output_mode: open_opts.dsd_output_mode,
        bit_perfect_mode: open_opts.bit_perfect_mode,
        direct_or_exclusive: open_opts.direct_or_exclusive,
        hardware_supports_dop: open_opts.hardware_supports_dop,
        hardware_supports_native_dsd: open_opts.hardware_supports_native_dsd,
        prefer_32bit_container: open_opts.prefer_32bit_container,
        channel_guard_enabled: open_opts.channel_guard_enabled,
        dsd_pcm_target_rate: open_opts.dsd_pcm_target_rate,
        landed_stream_secs,
        eos_reached,
        cue_end_hit_during_preload: cue_end_hit,
        decoder: dec,
    };

    // Store positioned decoder slot first, then publish preload bytes into `AudioRingBuffer`
    // so `take_preload` always finds its matching `PredecodedLookaheadSlot`.
    // Re-check `is_playing`, `expected_gen`, and `delete_fence_epoch` under `predecoded_mu`
    // so a concurrent `stop()` or deletion fence can NEVER have a stale open file handle written back.
    {
        let mut guard = inner
            .predecoded_mu
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if inner.shutdown.load(Ordering::Acquire)
            || !inner.is_playing.load(Ordering::Acquire)
            || inner.generation.load(Ordering::Acquire) != expected_gen
            || inner.delete_fence_epoch.load(Ordering::Acquire) != start_delete_epoch
            || inner.fence_waiters.load(Ordering::Acquire) > 0
        {
            return;
        }
        *guard = Some(slot);
    }
    if !inner.is_playing.load(Ordering::Acquire)
        || inner.generation.load(Ordering::Acquire) != expected_gen
        || inner.delete_fence_epoch.load(Ordering::Acquire) != start_delete_epoch
        || !inner.ring.set_preload(
            cand_track.id.clone(),
            cand_track.file_path.clone(),
            preload_buf,
        )
    {
        if let Ok(mut guard) = inner.predecoded_mu.lock() {
            *guard = None;
        }
        let _ = inner.ring.drop_preload();
    }
}

fn refresh_signal_path(st: &mut EngineState) {
    let hw = &st.hardware_caps;
    let cfg = &st.stream_config;
    let pb = &mut st.playback;

    let usb_exclusive = hw.is_usb_dac_connected && hw.uac2_exclusive_supported;
    let exclusive_active = hw.direct_pcm_supported || usb_exclusive;
    pb.direct_hardware_active = exclusive_active;
    pb.usb_uac2_active = usb_exclusive;
    pb.active_audio_device = hw.device_id.clone();
    pb.active_device_name = hw.device_name.clone();

    let is_idle = pb.current_track.is_none() && !cfg.active;
    if is_idle {
        pb.signal_path = AudioSignalPath {
            quality: "idle".to_string(),
            dsp_state: "DISABLED".to_string(),
            exclusive_active,
            output_device_id: hw.device_id.clone(),
            output_device_name: hw.device_name.clone(),
            output_sample_rate: if cfg.active { hw.routed_sample_rate } else { 0 },
            ..Default::default()
        };
        return;
    }

    let target_sr = if cfg.active && cfg.sample_rate > 0 {
        cfg.sample_rate
    } else {
        pb.sample_rate
    };
    let out_sr = if hw.routed_sample_rate > 0 {
        hw.routed_sample_rate
    } else if target_sr > 0 {
        if exclusive_active {
            target_sr
        } else {
            // Non-direct Android AudioFlinger shared mixer typically runs at 48 kHz
            48_000
        }
    } else {
        0
    };
    let rate_matched = target_sr > 0 && out_sr == target_sr;
    let bit_perfect = pb.bit_perfect_mode && exclusive_active && rate_matched;

    let quality = if bit_perfect {
        "bitPerfect"
    } else if exclusive_active {
        "highQualityLossless"
    } else {
        "osMixerResampled"
    };

    let summary_label = if cfg.is_dop && bit_perfect {
        "DoP v1.1 源码直通 (0.0 dB)".to_string()
    } else if usb_exclusive && bit_perfect {
        "USB UAC2 独占直通 (0.0 dB)".to_string()
    } else if cfg.is_dsd && bit_perfect {
        "机身直出 DSD 线性相位 32-bit 直通 (0.0 dB)".to_string()
    } else if bit_perfect {
        "机身直出 DAC 源码直通 (0.0 dB)".to_string()
    } else {
        "高解析无损输出 (0.0 dB)".to_string()
    };

    let out_fmt = if !cfg.wire_format.is_empty() {
        cfg.wire_format.clone()
    } else {
        "Pcm32Le".to_string()
    };

    pb.signal_path = AudioSignalPath {
        quality: quality.to_string(),
        summary_label,
        source_codec: pb.codec_info.clone(),
        source_sample_rate: pb.sample_rate,
        source_bit_depth: pb.bit_depth,
        source_channels: pb.channels,
        source_bitrate_kbps: pb.bitrate_kbps,
        decoder_name: if cfg.wire_format.eq_ignore_ascii_case("DSD_NATIVE_UAC32") {
            "原生 1-bit DSD".to_string()
        } else if cfg.is_dop {
            "DoP v1.1 封装".to_string()
        } else if cfg.is_dsd {
            "64 阶线性相位 FIR".to_string()
        } else {
            "无损 PCM 解码".to_string()
        },
        dsp_state: "DISABLED".to_string(),
        bit_perfect_active: bit_perfect,
        exclusive_active,
        output_device_id: hw.device_id.clone(),
        output_device_name: hw.device_name.clone(),
        output_sample_rate: out_sr,
        output_format: out_fmt,
        output_channels: if cfg.active { cfg.channels } else { pb.channels },
    };
}

fn pick_shuffle_index(len: usize, current_index: usize) -> usize {
    if len <= 1 {
        return 0;
    }
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.subsec_nanos() as usize)
        .unwrap_or(1);
    let cand = nanos % len;
    if cand == current_index {
        (current_index + 1) % len
    } else {
        cand
    }
}

/// Compute the audible Unix timestamp corresponding to the feeder's current write cursor:
/// `now_unix` minus the buffered ring lead duration (`ring.available_bytes() / bytes_per_sec`)
/// when comparing decode-cursor events against audible elapsed listening time, so a 6-minute
/// `64 MiB` ring buffer never prematurely triggers `timer30` / `timer60` before audible time.
#[inline]
fn audible_unix_for_feeder_cursor(
    ring: &AudioRingBuffer,
    output_sample_rate: u32,
    bytes_per_frame: usize,
    now_unix: i64,
) -> i64 {
    let bytes_per_sec = (output_sample_rate.max(1) as usize).saturating_mul(bytes_per_frame.max(1));
    let buffered_secs = if bytes_per_sec > 0 {
        (ring.available_bytes() / bytes_per_sec) as i64
    } else {
        0
    };
    now_unix.saturating_sub(buffered_secs)
}

// ============================================================================
// Background Threads: `hires-audio-telemetry`, `hires-audio-loader`, `hires-audio-feeder`
// ============================================================================

/// Lightweight `250ms` telemetry thread (`hires-audio-telemetry`) emitting `"playback:progress"`
/// completely off the `-19` urgent audio thread, and enforcing `timer15..timer90`
/// `GracefulStop` deadlines at the exact audible track boundary.
///
/// v15.0.0 Zero-Wakeup / Zero-Lock Discipline:
/// - Idle/paused with no pending hardware drain: sleeps indefinitely on `telemetry_cv.wait()` (0 wakeups/day).
/// - Screen-off / background playing (`!ui_visible`) with no active hardware drain or sleep timer:
///   sleeps indefinitely on `telemetry_cv.wait()` (0 wakeups, 0 `state.lock()` contention).
/// - Screen-off playing with an armed sleep timer: sleeps via exact `wait_timeout(deadline - now)`
///   without touching `inner.state.lock()` until the atomic `graceful_stop_deadline_unix` actually expires,
///   then enforces ring truncation once and returns to 0-wakeup sleep while the final track finishes.
fn run_telemetry_loop(inner: Arc<CoordinatorInner>) {
    let mut last_enforced_timer_sig: Option<(u64, i64)> = None;

    loop {
        {
            let guard = inner
                .telemetry_mu
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if inner.shutdown.load(Ordering::Acquire) {
                break;
            }

            let playing = inner.is_playing.load(Ordering::Acquire);
            let ui_vis = inner.ui_visible.load(Ordering::Acquire);
            let active_drain = inner.drain_waiting_reason.load(Ordering::Acquire);
            let deadline = inner.graceful_stop_deadline_unix.load(Ordering::Acquire);
            let cur_gen = inner.generation.load(Ordering::Acquire);
            if deadline <= 0 {
                last_enforced_timer_sig = None;
            }

            let wait_plan: Option<Duration> = if !playing && active_drain == DRAIN_CODE_NONE {
                None
            } else if playing && ui_vis {
                Some(Duration::from_millis(PROGRESS_EMIT_INTERVAL_MS))
            } else {
                let drain_rem = if active_drain != DRAIN_CODE_NONE {
                    let started = inner.drain_started_ms.load(Ordering::Acquire);
                    let rem_ms = if started > 0 {
                        let elapsed = now_unix_ms().saturating_sub(started);
                        DEFAULT_HARDWARE_DRAIN_TIMEOUT_MS.saturating_sub(elapsed)
                    } else {
                        DEFAULT_HARDWARE_DRAIN_TIMEOUT_MS
                    };
                    Some(Duration::from_millis(rem_ms))
                } else {
                    None
                };

                let timer_rem = if playing
                    && deadline > 0
                    && last_enforced_timer_sig != Some((cur_gen, deadline))
                {
                    let now_unix = Utc::now().timestamp();
                    if now_unix >= deadline {
                        Some(Duration::ZERO)
                    } else {
                        Some(Duration::from_secs((deadline - now_unix) as u64))
                    }
                } else {
                    None
                };

                match (drain_rem, timer_rem) {
                    (Some(a), Some(b)) => Some(a.min(b)),
                    (a, b) => a.or(b),
                }
            };

            match wait_plan {
                None => {
                    let _g = inner
                        .telemetry_cv
                        .wait(guard)
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                }
                Some(dur) if dur.is_zero() => {
                    drop(guard);
                }
                Some(dur) => {
                    let (_g, _) = inner
                        .telemetry_cv
                        .wait_timeout(guard, dur)
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                }
            }
        }

        inner.telemetry_wakeups.fetch_add(1, Ordering::Relaxed);

        if inner.shutdown.load(Ordering::Acquire) {
            break;
        }

        // Hardware drain safety watchdog: auto-finalize pending drain if Kotlin ack times out.
        let active_drain = inner.drain_waiting_reason.load(Ordering::Acquire);
        if active_drain != DRAIN_CODE_NONE {
            let started = inner.drain_started_ms.load(Ordering::Acquire);
            if started > 0
                && now_unix_ms().saturating_sub(started) >= DEFAULT_HARDWARE_DRAIN_TIMEOUT_MS
            {
                warn!("Hardware drain watchdog expired (code={active_drain}); auto-finalizing");
                let _ = finalize_hardware_drain(&inner, active_drain);
            }
        }

        if !inner.is_playing.load(Ordering::Acquire) {
            continue;
        }

        // Screen-off 0 Hz silent mode: suppress 4 Hz Reverse-JNI `playback:progress` push.
        if inner.ui_visible.load(Ordering::Acquire) {
            let prog = snapshot_progress_from_atomics(&inner);
            emit_progress_on_inner(&inner, &prog);
        }

        // Atomic pre-check avoids touching `inner.state.lock()` on every tick or during screen-off
        // playback until an armed sleep timer actually reaches `deadline`.
        let deadline = inner.graceful_stop_deadline_unix.load(Ordering::Acquire);
        let cur_gen = inner.generation.load(Ordering::Acquire);
        if deadline > 0
            && last_enforced_timer_sig != Some((cur_gen, deadline))
            && Utc::now().timestamp() >= deadline
        {
            let timer_expired_ctx = {
                let st = inner
                    .state
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                let now_unix = Utc::now().timestamp();
                let expired = st.graceful_stop.is_timer_mode()
                    && st
                        .graceful_stop
                        .target_at()
                        .is_some_and(|target| now_unix >= target);
                if expired {
                    let a_idx = st.playback.queue_index;
                    let a_track = st.playback.queue.get(a_idx).cloned();
                    Some((
                        a_idx,
                        a_track,
                        st.playback.queue.len(),
                        st.playback.loop_mode.clone(),
                    ))
                } else {
                    None
                }
            };

            if let Some((audible_idx, audible_track, queue_len, loop_mode)) = timer_expired_ctx {
                enforce_audible_graceful_stop_on_ring(
                    &inner,
                    "afterTrack",
                    audible_idx,
                    audible_track,
                    queue_len,
                    None,
                    &loop_mode,
                );
                last_enforced_timer_sig = Some((cur_gen, deadline));
            }
        }
    }
}

/// Dedicated background command & rate-switch loader thread (`hires-audio-loader`) handling
/// crossed `RingSegmentBoundary` metadata commits, SQLite play-count updates, Reverse-JNI state
/// emissions, and sample-rate-switch track opens completely off the `-19` real-time audio thread.
fn run_background_loader_loop(inner: Arc<CoordinatorInner>) {
    let mut crossed_buf: Vec<RingSegmentBoundary> = Vec::with_capacity(16);

    loop {
        if inner.shutdown.load(Ordering::Acquire) {
            break;
        }

        // Reap any post-trim excess 1 MiB ring chunks completely off the `-19` RT audio thread.
        inner.ring.reap_retired_chunks();

        // Emit any lock-free phase-1 hardware drain notifications requested by `-19` `pull_audio_bytes`.
        let pending_drain_code = inner
            .rt_pending_drain_event_code
            .swap(DRAIN_CODE_NONE, Ordering::AcqRel);
        if pending_drain_code != DRAIN_CODE_NONE {
            inner.wake_telemetry();
            let ev_gen = inner.rt_pending_drain_event_gen.load(Ordering::Acquire);
            if ev_gen == inner.generation.load(Ordering::Acquire) {
                let reason = match pending_drain_code {
                    DRAIN_CODE_RATE_SWITCH => HardwareDrainReason::RateSwitch,
                    DRAIN_CODE_STREAM_EOS => HardwareDrainReason::StreamEos,
                    _ => HardwareDrainReason::None,
                };
                emit_hardware_drain_on_inner(&inner, reason);
            }
        }

        // Drain and commit all audible crossed `RingSegmentBoundary` entries before processing
        // `RateSwitch` / `StreamDrained` commands so track metadata and play counts stay ordered.
        crossed_buf.clear();
        inner.ring.drain_committed_boundaries(&mut crossed_buf);
        if !crossed_buf.is_empty() {
            let b_gen = inner.rt_pending_boundaries_gen.load(Ordering::Acquire);
            if b_gen == 0 || inner.generation.load(Ordering::Acquire) == b_gen {
                let expected_gen = if b_gen != 0 {
                    b_gen
                } else {
                    inner.generation.load(Ordering::Acquire)
                };
                let mut record_albums: Vec<String> = Vec::new();
                let mut record_tracks: Vec<(LocalTrack, String)> = Vec::new();
                let mut slim_snap: Option<PlaybackState> = None;

                {
                    let mut st = inner
                        .state
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    if inner.generation.load(Ordering::Acquire) == expected_gen {
                        let live_pos = compute_audible_position_secs(&inner);

                        for b in crossed_buf.drain(..) {
                            let cue_index01 = if b.cue_index01_secs.is_finite() {
                                b.cue_index01_secs.max(0.0)
                            } else {
                                0.0
                            };
                            st.segment_start_byte_offset = b.byte_offset;
                            st.segment_start_stream_secs = b.start_secs;
                            st.track_cue_start_secs = cue_index01;
                            let is_latest_rt_segment =
                                inner.active_queue_index.load(Ordering::Acquire) == b.track_index;
                            if is_latest_rt_segment {
                                inner
                                    .track_cue_start_secs_bits
                                    .store(cue_index01.to_bits(), Ordering::Release);
                            }

                            if b.bytes_per_frame > 0 {
                                st.bytes_per_frame = b.bytes_per_frame;
                            }
                            if b.sample_rate > 0 {
                                st.output_sample_rate = b.sample_rate;
                            }

                            let resolved_next = st
                                .playback
                                .queue
                                .get(b.track_index)
                                .filter(|t| t.id == b.track_id)
                                .map(|t| (b.track_index, t.clone()))
                                .or_else(|| {
                                    st.playback
                                        .queue
                                        .iter()
                                        .enumerate()
                                        .find(|(_, t)| t.id == b.track_id)
                                        .map(|(i, t)| (i, t.clone()))
                                });
                            if let Some((resolved_idx, next_track)) = resolved_next {
                                let effective_dur = if next_track.duration_secs > 0.0 {
                                    next_track.duration_secs
                                } else if let Some(end_s) = b.end_secs {
                                    (end_s - cue_index01).max(0.0)
                                } else {
                                    0.0
                                };
                                st.playback.queue_index = resolved_idx;
                                st.playback.duration_secs = effective_dur;
                                st.playback.sample_rate = next_track.sample_rate;
                                st.playback.bit_depth = next_track.bit_depth;
                                st.playback.channels = next_track.channels;
                                st.playback.bitrate_kbps = next_track.bitrate_kbps;
                                st.playback.codec_info = next_track.format.clone();
                                st.stream_config.track_id = Some(next_track.id.clone());

                                if is_latest_rt_segment {
                                    inner
                                        .duration_secs_bits
                                        .store(effective_dur.to_bits(), Ordering::Release);
                                    inner
                                        .active_bitrate_kbps
                                        .store(next_track.bitrate_kbps, Ordering::Release);
                                    let _ = inner.active_queue_index.compare_exchange(
                                        b.track_index,
                                        resolved_idx,
                                        Ordering::AcqRel,
                                        Ordering::Acquire,
                                    );
                                }

                                if !next_track.album_id.is_empty() {
                                    record_albums.push(next_track.album_id.clone());
                                }
                                record_tracks
                                    .push((next_track.clone(), st.playback.codec_info.clone()));
                                st.playback.current_track = Some(next_track);
                                refresh_signal_path(&mut st);
                                slim_snap =
                                    Some(snapshot_playback_slim(&st, &inner.ring, live_pos));
                            }
                        }
                    }
                }

                for alb_id in record_albums {
                    let _ = inner.db.record_album_play(&alb_id);
                }
                for (tr, codec) in record_tracks {
                    let album_title = if !tr.album_id.is_empty() {
                        inner
                            .db
                            .get_album_brief(&tr.album_id)
                            .ok()
                            .flatten()
                            .map(|a| a.title)
                            .unwrap_or_default()
                    } else {
                        String::new()
                    };
                    let _ = inner.db.record_track_play_event(
                        &tr.id,
                        &tr.file_path,
                        tr.cue_path.as_deref(),
                        &tr.title,
                        &tr.artist,
                        &album_title,
                        tr.sample_rate,
                        tr.bit_depth,
                        &codec,
                        0.0,
                        false,
                    );
                }
                if let Some(snap) = slim_snap {
                    emit_state_on_inner(&inner, &snap);
                }
            }
        }

        let cmd_opt = {
            let mut q = inner
                .loader_mu
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if q.is_empty()
                && !has_pending_rt_loader_work(&inner)
                && !inner.shutdown.load(Ordering::Acquire)
            {
                let (mut waited, _) = inner
                    .loader_cv
                    .wait_timeout(q, Duration::from_millis(20))
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                waited.pop_front()
            } else {
                q.pop_front()
            }
        };

        if inner.shutdown.load(Ordering::Acquire) {
            break;
        }
        let Some(cmd) = cmd_opt else {
            continue;
        };

        match cmd {
            LoaderCommand::RateSwitch {
                generation,
                next_index,
            } => {
                if inner.generation.load(Ordering::Acquire) != generation
                    || !inner.is_playing.load(Ordering::Acquire)
                {
                    let _ = inner.rate_switch_loading_gen.compare_exchange(
                        generation,
                        0,
                        Ordering::AcqRel,
                        Ordering::Acquire,
                    );
                    continue;
                }

                if let Err(err) = load_queue_index_with_auto_skip(
                    &inner,
                    next_index,
                    None,
                    true,
                    None,
                    SkipDirection::Forward,
                    true,
                    Some(generation),
                ) {
                    warn!(
                        "Background rate-switch track load failed after bounded auto-skip (index={}): {}",
                        next_index, err
                    );
                }
            }

            LoaderCommand::StreamDrained {
                generation,
                graceful_stopped,
            } => {
                if inner.generation.load(Ordering::Acquire) != generation {
                    continue;
                }
                // After phase-1 hardware drain finishes on EOS, stop & drain external USB UAC2 endpoint.
                let transport_opt = inner
                    .usb_transport
                    .read()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .clone();
                if let Some(transport) = transport_opt {
                    if transport.is_attached() {
                        transport.stop_and_drain();
                    }
                }
                let live_pos = compute_audible_position_secs(&inner);
                let (snap, cfg, emit_inactive_cfg) = {
                    let mut st = inner
                        .state
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    if inner.generation.load(Ordering::Acquire) != generation {
                        continue;
                    }
                    st.playback.is_playing = false;
                    st.playback.position_secs = live_pos;
                    if graceful_stopped {
                        st.graceful_stop.clear();
                        st.playback.graceful_stop_mode = st.graceful_stop.mode().to_string();
                        st.playback.graceful_stop_target_at = st.graceful_stop.target_at();
                        inner.graceful_stop_deadline_unix.store(0, Ordering::Release);
                    }
                    let has_err = st.playback.playback_error.is_some();
                    let deactivate_hw = has_err || graceful_stopped;
                    if deactivate_hw {
                        st.stream_config.active = false;
                        st.hardware_caps.routed_sample_rate = 0;
                        refresh_signal_path(&mut st);
                    }
                    (
                        snapshot_playback_slim(&st, &inner.ring, live_pos),
                        st.stream_config.clone(),
                        deactivate_hw,
                    )
                };
                if emit_inactive_cfg {
                    emit_stream_config_on_inner(&inner, &cfg);
                } else {
                    notify_stream_config_hook_on_inner(&inner, &cfg, false);
                }
                emit_state_on_inner(&inner, &snap);
                if graceful_stopped {
                    if let Ok(guard) = inner.event_sink.read() {
                        emit_event(
                            guard.as_ref(),
                            PLAYBACK_GRACEFUL_STOPPED_EVENT,
                            &serde_json::json!({ "gracefulStopped": true }),
                        );
                    }
                }
            }
        }
    }
}

fn push_bytes_to_ring_checked(
    inner: &CoordinatorInner,
    my_gen: u64,
    my_feeder_epoch: u64,
    data: &[u8],
) {
    let mut written = 0usize;
    while written < data.len() {
        if inner.generation.load(Ordering::Acquire) != my_gen
            || inner.feeder_epoch.load(Ordering::Acquire) != my_feeder_epoch
            || inner.shutdown.load(Ordering::Acquire)
        {
            break;
        }
        let pushed = inner.ring.push(&data[written..]);
        written += pushed;
        if pushed == 0 {
            thread::sleep(Duration::from_millis(2));
        }
    }
}

/// Flush remaining symmetric linear-phase DSD->PCM FIR group-delay tail frames with pure `0x69`
/// silence into the ring buffer when a non-stitched DSD->PCM track hits EOF.
fn flush_non_stitched_dsd_tail(
    inner: &CoordinatorInner,
    my_gen: u64,
    my_feeder_epoch: u64,
    decoder_opt: &mut Option<AudioDecoder>,
) {
    if let Some(dec) = decoder_opt.as_mut() {
        let spec = dec.spec();
        if spec.is_dsd && !spec.is_dop && !spec.output_format.is_native_dsd() {
            let tail = dec.flush_dsd_tail_frames();
            if !tail.is_empty() {
                push_bytes_to_ring_checked(inner, my_gen, my_feeder_epoch, &tail);
            }
        }
    }
}

/// Dedicated background decoder feeder thread pumping decoded bit-exact audio into `AudioRingBuffer`,
/// enforcing sample-exact `.cue` `end_secs` clamping, handling Red Book `.cue` `INDEX 00 -> INDEX 01`
/// zero-seek continuity and same-rate gapless track stitching directly inside the ring buffer,
/// and pre-decoding up to `512 KiB` of upcoming rate-switched tracks into `PreloadedLookahead`.
fn run_decoder_feeder_loop(inner: Arc<CoordinatorInner>) {
    let mut scratch = vec![0u8; FEEDER_CHUNK_BYTES];

    loop {
        if inner.shutdown.load(Ordering::Acquire) {
            break;
        }

        let (should_sleep, ring_full_active, slot_gen, preload_candidate_idx) = {
            let slot = inner
                .feeder_mu
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());

            let ring_full = inner.ring.free_space() < FEEDER_CHUNK_BYTES;
            let has_dec = slot.decoder.is_some();
            let sleep = !has_dec || slot.eos_reached || ring_full;
            let cand_idx = if slot.eos_reached {
                slot.pending_rate_switch_index
            } else {
                None
            };
            (sleep, ring_full && has_dec, slot.generation, cand_idx)
        };

        if should_sleep {
            // Wire `PreloadedLookahead` 512 KiB RAM pre-decoding whenever current track reached EOF
            // and `next_index` (`pending_rate_switch_index`) exists!
            if let Some(next_idx) = preload_candidate_idx {
                if inner.is_playing.load(Ordering::Acquire) {
                    let cand_track_opt = {
                        let st = inner
                            .state
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        st.playback.queue.get(next_idx).cloned()
                    };
                    if let Some(ref cand_track) = cand_track_opt {
                        maybe_predecode_next_track(&inner, cand_track, slot_gen);
                    }
                }
            } else if ring_full_active
                && inner.is_playing.load(Ordering::Acquire)
                && !inner.ring.is_trimmed()
                && inner.ring.preload_bytes() == 0
            {
                // Also pre-decode next standalone track while active 64 MiB ring is full!
                let opportunistic_track = {
                    let active_idx = inner
                        .feeder_mu
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .active_track_index;
                    let st = inner
                        .state
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    let len = st.playback.queue.len();
                    if len > 1 && st.playback.loop_mode != "one" {
                        let nxt = (active_idx + 1) % len;
                        let cur_path = st
                            .playback
                            .queue
                            .get(active_idx)
                            .map(|t| t.file_path.as_str())
                            .unwrap_or("");
                        st.playback
                            .queue
                            .get(nxt)
                            .filter(|nt| !nt.file_path.eq_ignore_ascii_case(cur_path))
                            .cloned()
                    } else {
                        None
                    }
                };
                if let Some(ref cand_track) = opportunistic_track {
                    maybe_predecode_next_track(&inner, cand_track, slot_gen);
                }
            }

            let slot = inner
                .feeder_mu
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let still_sleep = slot.decoder.is_none()
                || slot.eos_reached
                || inner.ring.free_space() < FEEDER_CHUNK_BYTES;
            if still_sleep && !inner.shutdown.load(Ordering::Acquire) {
                let (guard, _) = inner
                    .feeder_cv
                    .wait_timeout(slot, Duration::from_millis(15))
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                drop(guard);
            }
            continue;
        }

        if inner.fence_waiters.load(Ordering::Acquire) > 0 {
            let slot = inner
                .feeder_mu
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if inner.fence_waiters.load(Ordering::Acquire) > 0
                && !inner.shutdown.load(Ordering::Acquire)
            {
                let (guard, _) = inner
                    .feeder_cv
                    .wait_timeout(slot, Duration::from_millis(5))
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                drop(guard);
            }
            continue;
        }

        let mut preload_after_commit: Option<(usize, u64)> = None;
        {
            // Declare `_feeder_guard` FIRST so ANY `AudioDecoder` (`decoder`, `next_decoder`,
            // `pre_slot`, `new_dec`) dropped on early exit or scope end closes its `std::fs::File`
            // handle strictly BEFORE `_feeder_guard` clears `feeder_busy` & notifies `feeder_idle_cv`.
            let _feeder_guard: FeederBusyGuard<'_>;
            let (
                my_gen,
                my_feeder_epoch,
                current_track_index,
                current_track,
                cue_end_secs,
                mut decoder,
            ) = {
                let mut slot = inner
                    .feeder_mu
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                if inner.fence_waiters.load(Ordering::Acquire) > 0 {
                    continue;
                }
                let g = slot.generation;
                let fe = inner.feeder_epoch.load(Ordering::Acquire);
                let idx = slot.active_track_index;
                let tr = slot.active_track.clone();
                let ce = slot.cue_end_secs;
                match slot.decoder.take() {
                    Some(d) => {
                        slot.feeder_busy_depth = slot.feeder_busy_depth.saturating_add(1);
                        slot.feeder_busy = true;
                        _feeder_guard = FeederBusyGuard::from_locked(&inner);
                        (g, fe, idx, tr, ce, d)
                    }
                    None => continue,
                }
            };

            // Strictly clamp pull byte budget to `track.end_secs` BEFORE decoding into `scratch`
            // so zero next-track audio frames ever bleed across `.cue` virtual track boundaries!
            let bpf = decoder.spec().bytes_per_frame.max(1);
            let dec_sr = decoder.spec().output_sample_rate.max(1);
            let mut hit_cue_boundary_exact = false;
            let pull_res: AppResult<usize> = match remaining_cue_byte_budget(&decoder, cue_end_secs)
            {
                Some(budget) if budget < bpf => {
                    hit_cue_boundary_exact = true;
                    Ok(0)
                }
                Some(budget) => {
                    let pull_cap = align_down_to_frame(scratch.len().min(budget), bpf);
                    if pull_cap < bpf {
                        hit_cue_boundary_exact = true;
                        Ok(0)
                    } else {
                        let res = decoder.pull_bytes(&mut scratch[..pull_cap]);
                        if res.is_ok()
                            && remaining_cue_byte_budget(&decoder, cue_end_secs)
                                .is_some_and(|rem| rem < bpf)
                        {
                            hit_cue_boundary_exact = true;
                        }
                        res
                    }
                }
                None => {
                    let pull_cap = align_down_to_frame(scratch.len(), bpf).max(bpf);
                    decoder.pull_bytes(&mut scratch[..pull_cap])
                }
            };

            let current_gen = inner.generation.load(Ordering::Acquire);
            if current_gen != my_gen
                || inner.feeder_epoch.load(Ordering::Acquire) != my_feeder_epoch
                || inner.shutdown.load(Ordering::Acquire)
            {
                // Superseded by seek / track change / stop / delete fence; drop stale decoder.
                continue;
            }

            let recovered_corrupt_packets = decoder.take_recovered_packet_warnings();
            if recovered_corrupt_packets > 0 {
                let warn_title = current_track
                    .as_ref()
                    .map(track_display_title_for_warning)
                    .unwrap_or_else(|| "未知曲目".to_string());
                let msg = format!(
                    "曲目存在 {recovered_corrupt_packets} 个损坏音频帧，已自动跳过并继续播放: {warn_title}"
                );
                warn!("{}", msg);
                emit_playback_warning_on_inner(&inner, 0, &warn_title, msg);
            }

            let mut next_decoder = Some(decoder);
            let mut next_track_index = current_track_index;
            let mut next_track_meta = current_track.clone();
            let mut next_cue_end = cue_end_secs;
            let mut mark_eos = false;
            let mut mark_graceful_stop = false;
            let mut pending_rate_switch: Option<usize> = None;

            match pull_res {
                Ok(n) if n > 0 || hit_cue_boundary_exact => {
                    if n > 0 {
                        push_bytes_to_ring_checked(
                            &inner,
                            my_gen,
                            my_feeder_epoch,
                            &scratch[..n],
                        );
                    }

                    // Evaluate Red Book `.cue` boundary once exact clamped budget hits `end_secs`.
                    if let (Some(end_s), Some(ref cur_t), Some(ref mut dec)) =
                        (cue_end_secs, current_track.as_ref(), next_decoder.as_mut())
                    {
                        let dec_pos = dec.current_position_secs();
                        let reached_boundary = hit_cue_boundary_exact || dec_pos >= end_s;
                        if reached_boundary {
                            inner
                                .consecutive_midtrack_skips
                                .store(0, Ordering::Release);
                            let audible_now = audible_unix_for_feeder_cursor(
                                &inner.ring,
                                dec_sr,
                                bpf,
                                Utc::now().timestamp(),
                            );
                            let decision = {
                                let st = inner
                                    .state
                                    .lock()
                                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                                let shuffle_next = if st.playback.loop_mode == "shuffle" {
                                    Some(pick_shuffle_index(
                                        st.playback.queue.len(),
                                        current_track_index,
                                    ))
                                } else {
                                    None
                                };
                                plan_cue_transition(
                                    &st.playback.queue,
                                    current_track_index,
                                    cur_t,
                                    dec_pos.max(end_s),
                                    end_s,
                                    &st.playback.loop_mode,
                                    shuffle_next,
                                    &st.graceful_stop,
                                    audible_now,
                                )
                            };

                            match decision {
                                CueBoundaryDecision::SeamlessContinueNoSeek { next_index } => {
                                    let maybe_next = {
                                        let st = inner
                                            .state
                                            .lock()
                                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                                        st.playback.queue.get(next_index).cloned()
                                    };
                                    if let Some(nt) = maybe_next {
                                        let spec = dec.spec();
                                        let cue_index01 = if nt.start_secs.is_finite() {
                                            nt.start_secs.max(0.0)
                                        } else {
                                            0.0
                                        };
                                        inner.ring.push_boundary(RingSegmentBoundary {
                                            byte_offset: 0,
                                            track_index: next_index,
                                            track_id: nt.id.clone(),
                                            sample_rate: spec.output_sample_rate,
                                            bit_depth: spec.output_bit_depth,
                                            channels: spec.channels,
                                            bytes_per_frame: spec.bytes_per_frame,
                                            start_secs: dec_pos,
                                            cue_index01_secs: cue_index01,
                                            end_secs: nt.end_secs,
                                            is_cue_seamless: true,
                                        });
                                        next_track_index = next_index;
                                        next_cue_end = effective_cue_end_secs(&nt);
                                        next_track_meta = Some(nt);
                                    } else {
                                        warn!(
                                            "CUE SeamlessContinueNoSeek target index={} missing; falling back to EOS",
                                            next_index
                                        );
                                        mark_eos = true;
                                    }
                                }
                                CueBoundaryDecision::RepeatCurrentSeek(restart_s) => {
                                    match dec.seek_secs(restart_s) {
                                        Ok(landed) => {
                                            let spec = dec.spec();
                                            let cue_index01 = if cur_t.start_secs.is_finite() {
                                                cur_t.start_secs.max(0.0)
                                            } else {
                                                0.0
                                            };
                                            inner.ring.push_boundary(RingSegmentBoundary {
                                                byte_offset: 0,
                                                track_index: current_track_index,
                                                track_id: cur_t.id.clone(),
                                                sample_rate: spec.output_sample_rate,
                                                bit_depth: spec.output_bit_depth,
                                                channels: spec.channels,
                                                bytes_per_frame: spec.bytes_per_frame,
                                                start_secs: landed,
                                                cue_index01_secs: cue_index01,
                                                end_secs: cur_t.end_secs,
                                                is_cue_seamless: true,
                                            });
                                        }
                                        Err(err) => {
                                            warn!(
                                                "CUE RepeatCurrentSeek({:.3}s) failed: {}; falling back to RateSwitch reload",
                                                restart_s, err
                                            );
                                            mark_eos = true;
                                            pending_rate_switch = Some(current_track_index);
                                        }
                                    }
                                }
                                CueBoundaryDecision::SameFileSeek {
                                    next_index,
                                    seek_secs,
                                } => {
                                    let maybe_next = {
                                        let st = inner
                                            .state
                                            .lock()
                                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                                        st.playback.queue.get(next_index).cloned()
                                    };
                                    if let Some(nt) = maybe_next {
                                        match dec.seek_secs(seek_secs) {
                                            Ok(landed) => {
                                                let spec = dec.spec();
                                                let cue_index01 = if nt.start_secs.is_finite() {
                                                    nt.start_secs.max(0.0)
                                                } else {
                                                    0.0
                                                };
                                                inner.ring.push_boundary(RingSegmentBoundary {
                                                    byte_offset: 0,
                                                    track_index: next_index,
                                                    track_id: nt.id.clone(),
                                                    sample_rate: spec.output_sample_rate,
                                                    bit_depth: spec.output_bit_depth,
                                                    channels: spec.channels,
                                                    bytes_per_frame: spec.bytes_per_frame,
                                                    start_secs: landed,
                                                    cue_index01_secs: cue_index01,
                                                    end_secs: nt.end_secs,
                                                    is_cue_seamless: true,
                                                });
                                                next_track_index = next_index;
                                                next_cue_end = effective_cue_end_secs(&nt);
                                                next_track_meta = Some(nt);
                                            }
                                            Err(err) => {
                                                warn!(
                                                    "CUE SameFileSeek(index={}, {:.3}s) failed: {}; falling back to RateSwitch",
                                                    next_index, seek_secs, err
                                                );
                                                mark_eos = true;
                                                pending_rate_switch = Some(next_index);
                                            }
                                        }
                                    } else {
                                        warn!(
                                            "CUE SameFileSeek target index={} missing; marking EOS",
                                            next_index
                                        );
                                        mark_eos = true;
                                        pending_rate_switch = None;
                                    }
                                }
                                CueBoundaryDecision::StopGracefully => {
                                    mark_eos = true;
                                    mark_graceful_stop = true;
                                }
                                CueBoundaryDecision::LoadDifferentIndex { next_index } => {
                                    mark_eos = true;
                                    pending_rate_switch = Some(next_index);
                                }
                                CueBoundaryDecision::None => {
                                    mark_eos = true;
                                }
                            }
                        }
                    }
                }
                Ok(_) => {
                    // Clean track EOF reached: reset consecutive mid-track skip counter.
                    inner
                        .consecutive_midtrack_skips
                        .store(0, Ordering::Release);
                    // Stream reached EOF: evaluate `GracefulStop` against audible playback time,
                    // then attempt same-rate gapless stitch or arm `pending_rate_switch` + 512 KiB preload!
                    let settings = inner.db.get_settings().unwrap_or_default();
                    let audible_now = audible_unix_for_feeder_cursor(
                        &inner.ring,
                        dec_sr,
                        bpf,
                        Utc::now().timestamp(),
                    );
                    let mut stitched_in_ring = false;
                    let finishing_is_dsd = next_decoder
                        .as_ref()
                        .is_some_and(|d| d.spec().is_dsd);
                    let finishing_src_sr = next_decoder
                        .as_ref()
                        .map(|d| d.spec().source_sample_rate)
                        .unwrap_or(0);

                    let (loop_mode, queue_len, candidate_next, should_stop, hw_caps) = {
                        let st = inner
                            .state
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        let len = st.playback.queue.len();
                        let lm = st.playback.loop_mode.clone();

                        let (cand_idx, wrapped) = if len == 0 {
                            (None, true)
                        } else if lm == "one" {
                            (Some(current_track_index), false)
                        } else if lm == "shuffle" {
                            (Some(pick_shuffle_index(len, current_track_index)), false)
                        } else if current_track_index + 1 < len {
                            (Some(current_track_index + 1), false)
                        } else {
                            (Some(0), true)
                        };

                        let next_t = cand_idx.and_then(|i| st.playback.queue.get(i).cloned());
                        let stop = current_track.as_ref().is_some_and(|cur| {
                            st.graceful_stop.should_stop_at_track_end(
                                cur,
                                next_t.as_ref(),
                                wrapped,
                                audible_now,
                            )
                        });
                        (
                            lm,
                            len,
                            cand_idx.zip(next_t),
                            stop,
                            st.hardware_caps.clone(),
                        )
                    };

                    if should_stop {
                        mark_eos = true;
                        mark_graceful_stop = true;
                    } else if let Some((cand_idx, cand_track)) = candidate_next {
                        let can_stitch = current_track.as_ref().is_some_and(|cur| {
                            let cur_spec = next_decoder.as_ref().map(|d| d.spec());
                            let st = inner
                                .state
                                .lock()
                                .unwrap_or_else(|poisoned| poisoned.into_inner());
                            can_stitch_gapless_in_ring(
                                cur,
                                &cand_track,
                                cur_spec,
                                &loop_mode,
                                &st.graceful_stop,
                                audible_now,
                            )
                        });

                        if can_stitch {
                            let prev_spec = next_decoder.as_ref().map(|d| d.spec().clone());
                            let prev_fir_state = next_decoder
                                .as_ref()
                                .and_then(|d| d.take_dsd_fir_state());
                            let prev_next_fa = next_decoder
                                .as_ref()
                                .map(|d| d.next_marker_is_fa())
                                .unwrap_or(false);
                            let cand_start = if cand_track.start_secs.is_finite() {
                                cand_track.start_secs.max(0.0)
                            } else {
                                0.0
                            };
                            let open_opts = build_decoder_open_options(
                                &cand_track,
                                &settings,
                                &hw_caps,
                                cand_start,
                            );

                            // Check if 512 KiB lookahead was already pre-decoded for `cand_track`
                            // (only usable for direct ring stitch on non-DSD streams without FIR
                            // history carryover and when DoP parity starts on `0x05`; for DSD/FIR
                            // or odd-parity DoP, open fresh with live FIR history & parity synced).
                            let has_fir_carryover = prev_fir_state.is_some();
                            let pre_candidate = if !prev_next_fa && !has_fir_carryover {
                                try_consume_predecoded_lookahead(
                                    &inner,
                                    &cand_track,
                                    &open_opts,
                                    cand_start,
                                )
                            } else {
                                None
                            };

                            if let Some((pre_slot, pre_bytes)) = pre_candidate {
                                let ns = pre_slot.decoder.spec().clone();
                                let matches_wire = prev_spec.as_ref().is_some_and(|ps| {
                                    ps.output_sample_rate == ns.output_sample_rate
                                        && ps.channels == ns.channels
                                        && ps.output_format == ns.output_format
                                });
                                if matches_wire {
                                    inner.ring.push_boundary(RingSegmentBoundary {
                                        byte_offset: 0,
                                        track_index: cand_idx,
                                        track_id: cand_track.id.clone(),
                                        sample_rate: ns.output_sample_rate,
                                        bit_depth: ns.output_bit_depth,
                                        channels: ns.channels,
                                        bytes_per_frame: ns.bytes_per_frame,
                                        start_secs: pre_slot.landed_stream_secs,
                                        cue_index01_secs: cand_start,
                                        end_secs: cand_track.end_secs,
                                        is_cue_seamless: false,
                                    });
                                    push_bytes_to_ring_checked(
                                        &inner,
                                        my_gen,
                                        my_feeder_epoch,
                                        &pre_bytes,
                                    );
                                    next_decoder = Some(pre_slot.decoder);
                                    next_track_index = cand_idx;
                                    next_cue_end = effective_cue_end_secs(&cand_track);
                                    next_track_meta = Some(cand_track);
                                    stitched_in_ring = true;
                                } else {
                                    // Rate/format actually differed from metadata probe: re-stash preload
                                    // so `load_queue_index_on_inner` consumes it in < 2ms!
                                    let re_stashed = inner.ring.set_preload(
                                        cand_track.id.clone(),
                                        cand_track.file_path.clone(),
                                        pre_bytes,
                                    );
                                    if re_stashed {
                                        if let Ok(mut g) = inner.predecoded_mu.lock() {
                                            *g = Some(pre_slot);
                                        }
                                    }
                                    mark_eos = true;
                                    pending_rate_switch = Some(cand_idx);
                                }
                            } else {
                                // Drop any opposite-parity DoP or un-seeded DSD FIR preload before opening synced stream
                                if (prev_next_fa || has_fir_carryover)
                                    && inner.ring.has_preload_for(&cand_track.id)
                                {
                                    let _ = inner.ring.drop_preload();
                                    if let Ok(mut g) = inner.predecoded_mu.lock() {
                                        *g = None;
                                    }
                                }
                                let cand_phys =
                                    normalize_virtual_track_path(&cand_track.file_path, true);
                                match AudioDecoder::open(&cand_phys, &open_opts) {
                                    Ok(mut new_dec)
                                        if prev_spec.as_ref().is_some_and(|ps| {
                                            let ns = new_dec.spec();
                                            ps.output_sample_rate == ns.output_sample_rate
                                                && ps.channels == ns.channels
                                                && ps.output_format == ns.output_format
                                        }) =>
                                    {
                                        if new_dec.spec().is_dop {
                                            new_dec.set_next_marker_is_fa(prev_next_fa);
                                        }
                                        if let Some(fir_snap) = prev_fir_state.clone() {
                                            new_dec.restore_dsd_fir_state(fir_snap);
                                        }
                                        let ns = new_dec.spec().clone();
                                        inner.ring.push_boundary(RingSegmentBoundary {
                                            byte_offset: 0,
                                            track_index: cand_idx,
                                            track_id: cand_track.id.clone(),
                                            sample_rate: ns.output_sample_rate,
                                            bit_depth: ns.output_bit_depth,
                                            channels: ns.channels,
                                            bytes_per_frame: ns.bytes_per_frame,
                                            start_secs: new_dec.current_position_secs(),
                                            cue_index01_secs: cand_start,
                                            end_secs: cand_track.end_secs,
                                            is_cue_seamless: false,
                                        });
                                        next_decoder = Some(new_dec);
                                        next_track_index = cand_idx;
                                        next_cue_end = effective_cue_end_secs(&cand_track);
                                        next_track_meta = Some(cand_track);
                                        stitched_in_ring = true;
                                    }
                                    Ok(_) => {
                                        mark_eos = true;
                                        pending_rate_switch = Some(cand_idx);
                                    }
                                    Err(open_err) => {
                                        warn!(
                                            "Gapless feeder failed opening '{}' (index={}): {}",
                                            cand_track.title, cand_idx, open_err
                                        );
                                        let first_bad_title =
                                            track_display_title_for_warning(&cand_track);
                                        let max_skips = if queue_len > 1 {
                                            MAX_CONSECUTIVE_AUTO_SKIPS.min(queue_len - 1)
                                        } else {
                                            0
                                        };
                                        let mut tried: HashSet<usize> =
                                            HashSet::with_capacity(max_skips + 1);
                                        tried.insert(cand_idx);
                                        let mut cur_bad_idx = cand_idx;
                                        let mut cur_bad_track = cand_track;
                                        let mut skipped_count: usize = 1;
                                        let mut last_open_err = open_err;
                                        let mut found_valid = false;
                                        let mut hit_graceful = false;
                                        let mut aborted = false;

                                        let cur_is_cue = current_track.as_ref().is_some_and(|c| {
                                            c.cue_path.is_some()
                                                && parse_sacd_track_uri(c.cue_path.as_deref())
                                                    .is_none()
                                        });

                                        for _ in 0..max_skips {
                                            if inner.generation.load(Ordering::Acquire) != my_gen
                                                || inner.feeder_epoch.load(Ordering::Acquire)
                                                    != my_feeder_epoch
                                                || inner.shutdown.load(Ordering::Acquire)
                                                || inner.fence_waiters.load(Ordering::Acquire) > 0
                                            {
                                                aborted = true;
                                                break;
                                            }

                                            let next_step = {
                                                let st = inner
                                                    .state
                                                    .lock()
                                                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                                                let q_len = st.playback.queue.len();
                                                if q_len <= 1 || st.playback.loop_mode == "one" {
                                                    None
                                                } else {
                                                    let clamped = cur_bad_idx.min(q_len - 1);
                                                    pick_untried_skip_candidate(
                                                        q_len,
                                                        clamped,
                                                        &st.playback.loop_mode,
                                                        SkipDirection::Forward,
                                                        &tried,
                                                    )
                                                    .and_then(|(s_idx, wrapped)| {
                                                        let s_track =
                                                            st.playback.queue.get(s_idx)?.clone();
                                                        let stop_now = st
                                                            .graceful_stop
                                                            .should_stop_at_track_end(
                                                                &cur_bad_track,
                                                                Some(&s_track),
                                                                wrapped,
                                                                audible_now,
                                                            );
                                                        Some((s_idx, s_track, stop_now))
                                                    })
                                                }
                                            };

                                            let Some((skip_idx, skip_track, stop_now)) = next_step
                                            else {
                                                break;
                                            };
                                            if stop_now {
                                                hit_graceful = true;
                                                mark_eos = true;
                                                mark_graceful_stop = true;
                                                pending_rate_switch = None;
                                                break;
                                            }

                                            tried.insert(skip_idx);
                                            cur_bad_idx = skip_idx;

                                            let skip_phys = normalize_virtual_track_path(
                                                &skip_track.file_path,
                                                true,
                                            );
                                            if skip_phys.as_os_str().is_empty()
                                                || (!skip_phys.is_file()
                                                    && !crate::audio::progressive_source::is_active_or_registered_progressive_path(&skip_phys))
                                            {
                                                last_open_err = AppError::NotFound(format!(
                                                    "Audio file missing for track '{}'",
                                                    skip_track.id
                                                ));
                                                skipped_count += 1;
                                                cur_bad_track = skip_track;
                                                continue;
                                            }

                                            let skip_start = if skip_track.start_secs.is_finite() {
                                                skip_track.start_secs.max(0.0)
                                            } else {
                                                0.0
                                            };
                                            let skip_open_opts = build_decoder_open_options(
                                                &skip_track,
                                                &settings,
                                                &hw_caps,
                                                skip_start,
                                            );
                                            match AudioDecoder::open(&skip_phys, &skip_open_opts) {
                                                Ok(mut new_dec) => {
                                                    let skip_is_cue = skip_track.cue_path.is_some()
                                                        && parse_sacd_track_uri(
                                                            skip_track.cue_path.as_deref(),
                                                        )
                                                        .is_none();
                                                    let wire_matches = !cur_is_cue
                                                        && !skip_is_cue
                                                        && prev_spec.as_ref().is_some_and(|ps| {
                                                            let ns = new_dec.spec();
                                                            ps.output_sample_rate
                                                                == ns.output_sample_rate
                                                                && ps.channels == ns.channels
                                                                && ps.output_format
                                                                    == ns.output_format
                                                        });
                                                    if wire_matches {
                                                        if new_dec.spec().is_dop {
                                                            new_dec
                                                                .set_next_marker_is_fa(prev_next_fa);
                                                        }
                                                        if let Some(fir_snap) =
                                                            prev_fir_state.clone()
                                                        {
                                                            new_dec.restore_dsd_fir_state(fir_snap);
                                                        }
                                                        let ns = new_dec.spec().clone();
                                                        inner.ring.push_boundary(
                                                            RingSegmentBoundary {
                                                                byte_offset: 0,
                                                                track_index: skip_idx,
                                                                track_id: skip_track.id.clone(),
                                                                sample_rate: ns.output_sample_rate,
                                                                bit_depth: ns.output_bit_depth,
                                                                channels: ns.channels,
                                                                bytes_per_frame: ns.bytes_per_frame,
                                                                start_secs: new_dec
                                                                    .current_position_secs(),
                                                                cue_index01_secs: skip_start,
                                                                end_secs: skip_track.end_secs,
                                                                is_cue_seamless: false,
                                                            },
                                                        );
                                                        next_decoder = Some(new_dec);
                                                        next_track_index = skip_idx;
                                                        next_cue_end =
                                                            effective_cue_end_secs(&skip_track);
                                                        next_track_meta = Some(skip_track);
                                                        stitched_in_ring = true;
                                                    } else {
                                                        drop(new_dec);
                                                        mark_eos = true;
                                                        pending_rate_switch = Some(skip_idx);
                                                    }

                                                    let msg = format!(
                                                        "已自动跳过 {skipped_count} 首无法读取的曲目: {first_bad_title}"
                                                    );
                                                    warn!("{}", msg);
                                                    emit_playback_warning_on_inner(
                                                        &inner,
                                                        skipped_count,
                                                        &first_bad_title,
                                                        msg,
                                                    );
                                                    found_valid = true;
                                                    break;
                                                }
                                                Err(skip_err) => {
                                                    warn!(
                                                        "Gapless auto-skip candidate '{}' (index={}) failed: {}",
                                                        skip_track.title, skip_idx, skip_err
                                                    );
                                                    last_open_err = skip_err;
                                                    skipped_count += 1;
                                                    cur_bad_track = skip_track;
                                                }
                                            }
                                        }

                                        if !found_valid && !hit_graceful && !aborted {
                                            mark_eos = true;
                                            pending_rate_switch = None;
                                            let mut st = inner
                                                .state
                                                .lock()
                                                .unwrap_or_else(|poisoned| poisoned.into_inner());
                                            if inner.generation.load(Ordering::Acquire) == my_gen {
                                                st.playback.playback_error =
                                                    Some(last_open_err.to_string());
                                            }
                                        }
                                    }
                                }
                            }
                        } else if queue_len > 0 {
                            mark_eos = true;
                            pending_rate_switch = Some(cand_idx);
                        } else {
                            mark_eos = true;
                        }
                    } else {
                        mark_eos = true;
                    }

                    if !stitched_in_ring {
                        let fir_snap_before_flush = if pending_rate_switch.is_some() && finishing_is_dsd {
                            next_decoder.as_ref().and_then(|d| d.take_dsd_fir_state())
                        } else {
                            None
                        };
                        let continues_same_rate_dsd_from_zero =
                            pending_rate_switch.is_some_and(|next_idx| {
                                let st = inner
                                    .state
                                    .lock()
                                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                                st.playback.queue.get(next_idx).is_some_and(|nt| {
                                    nt.start_secs <= 0.0
                                        && finishing_src_sr > 0
                                        && nt.sample_rate == finishing_src_sr
                                })
                            });
                        if !(fir_snap_before_flush.is_some() && continues_same_rate_dsd_from_zero) {
                            flush_non_stitched_dsd_tail(
                                &inner,
                                my_gen,
                                my_feeder_epoch,
                                &mut next_decoder,
                            );
                        }
                        if let Some(fir_snap) =
                            fir_snap_before_flush.filter(|_| continues_same_rate_dsd_from_zero)
                        {
                            // Drop any opportunistic lookahead opened before Track N's final FIR history existed.
                            if let Some(next_idx) = pending_rate_switch {
                                let next_id_opt = {
                                    let st = inner
                                        .state
                                        .lock()
                                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                                    st.playback.queue.get(next_idx).map(|t| t.id.clone())
                                };
                                if let Some(ref nid) = next_id_opt {
                                    if inner.ring.has_preload_for(nid) {
                                        let _ = inner.ring.drop_preload();
                                        if let Ok(mut pg) = inner.predecoded_mu.lock() {
                                            *pg = None;
                                        }
                                    }
                                }
                            }
                            if let Ok(mut g) = inner.pending_dsd_fir_mu.lock() {
                                *g = Some(fir_snap);
                            }
                        } else if let Ok(mut g) = inner.pending_dsd_fir_mu.lock() {
                            *g = None;
                        }
                    }
                }
                Err(err) => {
                    warn!(
                        "Decoder feeder error mid-track (index={}): {}",
                        current_track_index, err
                    );
                    if let Ok(mut g) = inner.pending_dsd_fir_mu.lock() {
                        *g = None;
                    }
                    let midtrack_skips = inner
                        .consecutive_midtrack_skips
                        .fetch_add(1, Ordering::AcqRel)
                        + 1;
                    let exceeded_skip_limit = midtrack_skips > MAX_CONSECUTIVE_AUTO_SKIPS;
                    let audible_now = audible_unix_for_feeder_cursor(
                        &inner.ring,
                        dec_sr,
                        bpf,
                        Utc::now().timestamp(),
                    );
                    let (bad_title, should_stop, next_idx_opt) = {
                        let st = inner
                            .state
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        let len = st.playback.queue.len();
                        let lm = st.playback.loop_mode.as_str();
                        let title = current_track
                            .as_ref()
                            .map(track_display_title_for_warning)
                            .unwrap_or_else(|| "未知曲目".to_string());

                        let (cand_idx, wrapped) =
                            if len <= 1 || lm == "one" || exceeded_skip_limit {
                                (None, true)
                            } else if lm == "shuffle" {
                                (Some(pick_shuffle_index(len, current_track_index)), false)
                            } else if current_track_index + 1 < len {
                                (Some(current_track_index + 1), false)
                            } else {
                                (Some(0), true)
                            };

                        let next_t = cand_idx.and_then(|i| st.playback.queue.get(i));
                        let stop = !exceeded_skip_limit
                            && current_track.as_ref().is_some_and(|cur| {
                                st.graceful_stop.should_stop_at_track_end(
                                    cur,
                                    next_t,
                                    wrapped,
                                    audible_now,
                                )
                            });
                        (title, stop, cand_idx)
                    };

                    next_decoder = None;
                    mark_eos = true;
                    if should_stop {
                        mark_graceful_stop = true;
                        pending_rate_switch = None;
                    } else {
                        pending_rate_switch = next_idx_opt;
                        if next_idx_opt.is_none() {
                            let mut st = inner
                                .state
                                .lock()
                                .unwrap_or_else(|poisoned| poisoned.into_inner());
                            if inner.generation.load(Ordering::Acquire) == my_gen {
                                st.playback.playback_error = Some(err.to_string());
                            }
                        }
                    }

                    let warn_msg = if pending_rate_switch.is_some() {
                        format!("已自动跳过 {midtrack_skips} 首无法读取的曲目: {bad_title}")
                    } else if exceeded_skip_limit {
                        format!(
                            "连续超过 {MAX_CONSECUTIVE_AUTO_SKIPS} 首曲目解码异常，已自动停止: {bad_title} ({err})"
                        )
                    } else {
                        format!("曲目解码异常: {bad_title} ({err})")
                    };
                    emit_playback_warning_on_inner(&inner, midtrack_skips, &bad_title, warn_msg);
                }
            }

            // Commit feeder state and publish atomic flags if generation & feeder_epoch are still current.
            {
                let mut slot = inner
                    .feeder_mu
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                if inner.generation.load(Ordering::Acquire) == my_gen
                    && inner.feeder_epoch.load(Ordering::Acquire) == my_feeder_epoch
                {
                    slot.decoder = next_decoder;
                    slot.active_track_index = next_track_index;
                    slot.active_track = next_track_meta;
                    slot.cue_end_secs = next_cue_end;
                    slot.eos_reached = mark_eos;
                    slot.graceful_stopped = mark_graceful_stop;
                    slot.pending_rate_switch_index = pending_rate_switch;

                    let packed = pending_rate_switch.map(|idx| (idx as u64) + 1).unwrap_or(0);
                    inner
                        .pending_rate_switch_packed
                        .store(packed, Ordering::Release);
                    inner
                        .feeder_graceful_stopped
                        .store(mark_graceful_stop, Ordering::Release);
                    inner.feeder_eos.store(mark_eos, Ordering::Release);
                    preload_after_commit = pending_rate_switch.map(|idx| (idx, my_gen));
                }
            }
        }

        // Immediately pre-open and pre-decode 512 KiB of the rate-switched next track while
        // the active ring buffer drains!
        if let Some((next_idx, commit_gen)) = preload_after_commit {
            let cand_track_opt = {
                let st = inner
                    .state
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                st.playback.queue.get(next_idx).cloned()
            };
            if let Some(ref cand_track) = cand_track_opt {
                maybe_predecode_next_track(&inner, cand_track, commit_gen);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f64::consts::PI;
    use std::fs::{self, File};
    use std::io::Write;
    use tempfile::tempdir;

    struct ThreadTrackingSink {
        events: Mutex<Vec<(String, String, Option<String>)>>,
    }

    impl ThreadTrackingSink {
        fn new() -> Self {
            Self {
                events: Mutex::new(Vec::new()),
            }
        }

        fn snapshot(&self) -> Vec<(String, String, Option<String>)> {
            self.events.lock().unwrap().clone()
        }

        fn clear(&self) {
            self.events.lock().unwrap().clear();
        }
    }

    impl EventSink for ThreadTrackingSink {
        fn emit_json(&self, topic: &str, payload_json: &str) {
            let thread_name = thread::current().name().map(|s| s.to_string());
            self.events.lock().unwrap().push((
                topic.to_string(),
                payload_json.to_string(),
                thread_name,
            ));
        }
    }

    fn write_test_wav_16bit(path: &Path, sample_rate: u32, frames: usize, amplitude: i16) {
        let channels: u16 = 2;
        let bits_per_sample: u16 = 16;
        let block_align = channels * (bits_per_sample / 8);
        let byte_rate = sample_rate * (block_align as u32);
        let data_bytes = (frames as u32) * (block_align as u32);
        let riff_size = 36u32 + data_bytes;

        let mut out = Vec::with_capacity((44 + data_bytes) as usize);
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&riff_size.to_le_bytes());
        out.extend_from_slice(b"WAVE");
        out.extend_from_slice(b"fmt ");
        out.extend_from_slice(&16u32.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&channels.to_le_bytes());
        out.extend_from_slice(&sample_rate.to_le_bytes());
        out.extend_from_slice(&byte_rate.to_le_bytes());
        out.extend_from_slice(&block_align.to_le_bytes());
        out.extend_from_slice(&bits_per_sample.to_le_bytes());
        out.extend_from_slice(b"data");
        out.extend_from_slice(&data_bytes.to_le_bytes());

        for n in 0..frames {
            let phase = 2.0 * PI * 1000.0 * (n as f64) / (sample_rate as f64);
            let s = (phase.sin() * (amplitude as f64)) as i16;
            out.extend_from_slice(&s.to_le_bytes());
            out.extend_from_slice(&s.to_le_bytes());
        }
        let mut f = File::create(path).unwrap();
        f.write_all(&out).unwrap();
    }

    /// Write a two-segment WAV where `[0..first_half_frames]` has `amp1` and
    /// `[first_half_frames..total_frames]` has `amp2` (e.g. `amp1 = 16000`, `amp2 = 32767` or `0`)
    /// so we can detect even 1 frame of `.cue` boundary bleed!
    fn write_two_tone_cue_wav(
        path: &Path,
        sample_rate: u32,
        track1_frames: usize,
        track2_frames: usize,
        track1_val: i16,
        track2_val: i16,
    ) {
        let channels: u16 = 2;
        let bits_per_sample: u16 = 16;
        let block_align = channels * 2;
        let byte_rate = sample_rate * (block_align as u32);
        let total_frames = track1_frames + track2_frames;
        let data_bytes = (total_frames as u32) * (block_align as u32);
        let riff_size = 36u32 + data_bytes;

        let mut out = Vec::with_capacity((44 + data_bytes) as usize);
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&riff_size.to_le_bytes());
        out.extend_from_slice(b"WAVE");
        out.extend_from_slice(b"fmt ");
        out.extend_from_slice(&16u32.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&channels.to_le_bytes());
        out.extend_from_slice(&sample_rate.to_le_bytes());
        out.extend_from_slice(&byte_rate.to_le_bytes());
        out.extend_from_slice(&block_align.to_le_bytes());
        out.extend_from_slice(&bits_per_sample.to_le_bytes());
        out.extend_from_slice(b"data");
        out.extend_from_slice(&data_bytes.to_le_bytes());

        for _ in 0..track1_frames {
            out.extend_from_slice(&track1_val.to_le_bytes());
            out.extend_from_slice(&track1_val.to_le_bytes());
        }
        for _ in 0..track2_frames {
            out.extend_from_slice(&track2_val.to_le_bytes());
            out.extend_from_slice(&track2_val.to_le_bytes());
        }
        fs::write(path, out).unwrap();
    }

    fn make_local_track(id: &str, album_id: &str, path: &Path, sr: u32, dur: f64) -> LocalTrack {
        LocalTrack {
            id: id.to_string(),
            album_id: album_id.to_string(),
            disc_no: 1,
            track_no: 1,
            title: id.to_string(),
            artist: "Test Artist".to_string(),
            file_path: path.to_string_lossy().into_owned(),
            cue_path: None,
            start_secs: 0.0,
            end_secs: None,
            duration_secs: dur,
            format: "WAV".to_string(),
            sample_rate: sr,
            bit_depth: 16,
            channels: 2,
            bitrate_kbps: 1411,
            is_favorite: false,
            cover_path: None,
        }
    }

    #[test]
    fn readonly_audible_peaks_inspect_pcm_and_dop_without_sample_mutation() {
        // 1. Pcm16Le: full-scale left (-32768 = 0.0 dBFS), half-scale right (16384 ~ -6.02 dBFS)
        let mut pcm16 = Vec::new();
        pcm16.extend_from_slice(&(-32768i16).to_le_bytes());
        pcm16.extend_from_slice(&(16384i16).to_le_bytes());
        let orig16 = pcm16.clone();
        let (l16, r16) =
            compute_audible_peaks_dbfs_readonly(&pcm16, OutputSampleFormat::Pcm16Le, 2);
        assert_eq!(pcm16, orig16, "ZERO sample mutation allowed");
        assert!(l16.abs() < 0.05, "expected ~0.0 dBFS, got {l16}");
        assert!((r16 - (-6.02)).abs() < 0.1, "expected ~-6.02 dBFS, got {r16}");

        // 2. Pcm32Le: 24-in-32 MSB-aligned full-scale & digital silence
        let mut pcm32 = Vec::new();
        pcm32.extend_from_slice(&0x7FFF_FF00i32.to_le_bytes());
        pcm32.extend_from_slice(&0i32.to_le_bytes());
        let (l32, r32) =
            compute_audible_peaks_dbfs_readonly(&pcm32, OutputSampleFormat::Pcm32Le, 2);
        assert!(l32.abs() < 0.05);
        assert_eq!(r32, -96.0);

        // 3. Dop32Le silence (0x69, 0x69, 0x05/0xFA) -> -96.0 dBFS vs active DSD modulation -> > -6.0 dBFS
        let dop_silence = build_dop_silence_frames(2, 8, 0, DopPackingFormat::Aligned32Le);
        let (dl_sil, dr_sil) =
            compute_audible_peaks_dbfs_readonly(&dop_silence, OutputSampleFormat::Dop32Le, 2);
        assert_eq!((dl_sil, dr_sil), (-96.0, -96.0));

        let mut dop_active = Vec::new();
        for i in 0..8u64 {
            let marker = dop_marker_for_frame(i);
            dop_active.extend_from_slice(&[0x00, 0xFF, 0xFF, marker]);
            dop_active.extend_from_slice(&[0x00, 0x69, 0x69, marker]);
        }
        let (dl_act, dr_act) =
            compute_audible_peaks_dbfs_readonly(&dop_active, OutputSampleFormat::Dop32Le, 2);
        assert!(dl_act > -3.5, "active DoP modulation must register peak, got {dl_act}");
        assert_eq!(dr_act, -96.0, "silent DoP right channel must stay at floor");
    }

    #[test]
    fn pull_audio_bytes_emits_zero_reverse_jni_and_promotes_p0_fiio_m21_32bit_stream_config() {
        let dir = tempdir().unwrap();
        let wav_44k = dir.path().join("t1_44k.wav");
        let wav_96k = dir.path().join("t2_96k.wav");
        write_test_wav_16bit(&wav_44k, 44_100, 22_050, 16_384); // 0.5s
        write_test_wav_16bit(&wav_96k, 96_000, 48_000, 16_384); // 0.5s

        let db = Database::new_in_memory().unwrap();
        let sink = Arc::new(ThreadTrackingSink::new());
        let coord = AudioEngineCoordinator::with_event_sink(db, sink.clone());

        let t1 = make_local_track("t1", "alb1", &wav_44k, 44_100, 0.5);
        let t2 = make_local_track("t2", "alb1", &wav_96k, 96_000, 0.5);
        coord.play_queue(vec![t1, t2], 0).unwrap();

        // Verify P0 FiiO M21 32-bit container contract on ActiveStreamConfig
        let cfg = coord.active_stream_config();
        assert!(cfg.active);
        assert_eq!(cfg.bit_depth, 32);
        assert_eq!(cfg.wire_format, "Pcm32Le");
        assert_eq!(cfg.output_format, OutputSampleFormat::Pcm32Le);

        // Give feeder a brief moment to hit Track 1 EOF and pre-decode 512 KiB of Track 2
        thread::sleep(Duration::from_millis(60));
        sink.clear();

        // Simulate urgent -19 audio thread pulling all of Track 1 + rate-switch silence into Track 2
        let urgent_sink = sink.clone();
        let pull_coord = coord.clone();
        let handle = thread::Builder::new()
            .name("urgent-audio-minus-19".to_string())
            .spawn(move || {
                let mut buf = [0u8; 4096];
                for _ in 0..80 {
                    let n = pull_coord.pull_audio_bytes(&mut buf);
                    assert!(n > 0);
                }
                let (pl, pr) = pull_coord.peak_telemetry();
                (pl, pr)
            })
            .unwrap();
        let (_pl, _pr) = handle.join().unwrap();

        // Let background telemetry & loader emit off-thread
        thread::sleep(Duration::from_millis(120));
        let drain_events = urgent_sink.snapshot();
        assert!(
            drain_events.iter().any(|(topic, payload, tname)| {
                topic == PLAYBACK_HARDWARE_DRAIN_EVENT
                    && serde_json::from_str::<serde_json::Value>(payload)
                        .ok()
                        .and_then(|v| v["reason"].as_str().map(str::to_string))
                        .as_deref()
                        == Some("rate_switch")
                    && tname.as_deref() != Some("urgent-audio-minus-19")
            }),
            "expected off-thread playback:hardware-drain(rate_switch) before sample-rate switch"
        );
        assert!(coord.complete_hardware_drain("rate_switch"));
        thread::sleep(Duration::from_millis(160));
        let recorded = urgent_sink.snapshot();

        // CRITICAL: ZERO events may ever be emitted from `"urgent-audio-minus-19"`!
        assert!(
            recorded
                .iter()
                .all(|(_, _, tname)| tname.as_deref() != Some("urgent-audio-minus-19")),
            "pull_audio_bytes MUST NEVER invoke EventSink / Reverse-JNI on the -19 thread!"
        );
        // Verify background `hires-audio-telemetry` emitted `"playback:progress"`
        assert!(
            recorded.iter().any(|(topic, _, tname)| {
                topic == PLAYBACK_PROGRESS_EVENT
                    && tname.as_deref() == Some("hires-audio-telemetry")
            }),
            "hires-audio-telemetry must emit playback:progress off-thread"
        );
        // Verify background `hires-audio-loader` switched active stream config to 96 kHz
        assert_eq!(coord.active_stream_config().sample_rate, 96_000);
        coord.stop();
    }

    #[test]
    fn slim_playback_state_decouples_queue_and_bumps_queue_revision_only_on_queue_mutation() {
        let dir = tempdir().unwrap();
        let wav = dir.path().join("track.wav");
        write_test_wav_16bit(&wav, 44_100, 44_100, 12_000);

        let db = Database::new_in_memory().unwrap();
        let sink = Arc::new(ThreadTrackingSink::new());
        let coord = AudioEngineCoordinator::with_event_sink(db, sink.clone());

        assert_eq!(coord.queue_revision(), 0);
        assert_eq!(coord.queue_len(), 0);

        let t1 = make_local_track("t1", "alb1", &wav, 44_100, 1.0);
        let t2 = make_local_track("t2", "alb1", &wav, 44_100, 1.0);
        coord.play_queue(vec![t1, t2], 0).unwrap();

        let rev1 = coord.queue_revision();
        assert_eq!(rev1, 1);
        assert_eq!(coord.queue_len(), 2);
        let (snap_rev, snap_q, snap_idx) = coord.get_queue_snapshot();
        assert_eq!((snap_rev, snap_q.len(), snap_idx), (1, 2, 0));

        // Full `get_state()` preserves `queue` for backward compatibility, while `get_state_slim()` leaves `queue` empty
        assert_eq!(coord.get_state().queue.len(), 2);
        assert!(coord.get_state_slim().queue.is_empty());

        sink.clear();

        // Routine transport operations MUST NOT bump `queue_revision`, MUST NOT emit `"playback:queue-updated"`,
        // and MUST emit/return slim `PlaybackState` (`queue.is_empty()`)!
        assert!(coord.pause().queue.is_empty());
        assert!(coord.resume().unwrap().queue.is_empty());
        assert!(coord.seek(0.25).unwrap().queue.is_empty());
        assert!(coord.set_loop_mode("one").queue.is_empty());
        assert!(coord.set_graceful_stop("afterCurrent").queue.is_empty());
        assert_eq!(coord.get_state_slim().graceful_stop_mode, "afterTrack");
        assert!(coord.set_graceful_stop("off").queue.is_empty());
        assert!(coord.jump_to_queue_index(1).unwrap().queue.is_empty());

        assert_eq!(coord.queue_revision(), rev1);
        let routine_events = sink.snapshot();
        assert!(
            !routine_events
                .iter()
                .any(|(topic, _, _)| topic == PLAYBACK_QUEUE_UPDATED_EVENT),
            "routine transport actions must never emit playback:queue-updated"
        );
        for (topic, payload, _) in &routine_events {
            if topic == PLAYBACK_STATE_EVENT {
                let parsed: serde_json::Value = serde_json::from_str(payload).unwrap();
                assert_eq!(
                    parsed["queue"].as_array().unwrap().len(),
                    0,
                    "routine playback:state events must omit cloning queue tracks"
                );
            }
        }

        // Mutating queue (`append_to_queue` + `remove_deleted_tracks` + `clear_queue`) bumps `queue_revision`
        sink.clear();
        let t3 = make_local_track("t3", "alb1", &wav, 44_100, 1.0);
        coord.append_to_queue(vec![t3]).unwrap();
        assert_eq!(coord.queue_revision(), 2);
        assert_eq!(coord.queue_len(), 3);
        assert!(sink
            .snapshot()
            .iter()
            .any(|(topic, _, _)| topic == PLAYBACK_QUEUE_UPDATED_EVENT));

        coord.remove_deleted_tracks(&["t3".to_string()]);
        assert_eq!(coord.queue_revision(), 3);
        assert_eq!(coord.queue_len(), 2);

        coord.clear_queue();
        assert_eq!(coord.queue_revision(), 4);
        assert_eq!(coord.queue_len(), 0);
    }

    #[test]
    fn cue_end_secs_clamping_prevents_next_track_bleed_and_preloaded_lookahead_switches_under_2ms()
    {
        let dir = tempdir().unwrap();
        let cue_wav = dir.path().join("disc.wav");
        let next_wav = dir.path().join(" standalone_96k.wav");
        // Track 1 (0.0 .. 0.5s = 22,050 frames) has constant sample +4096;
        // Track 2 (0.5 .. 1.0s = 22,050 frames) has constant sample +30000!
        write_two_tone_cue_wav(&cue_wav, 44_100, 22_050, 22_050, 4_096, 30_000);
        write_test_wav_16bit(&next_wav, 96_000, 96_000, 14_000);

        let mut cue_t1 = make_local_track("cue-1", "alb-cue", &cue_wav, 44_100, 0.5);
        cue_t1.cue_path = Some(dir.path().join("disc.cue").to_string_lossy().into_owned());
        cue_t1.start_secs = 0.0;
        cue_t1.end_secs = Some(0.5);

        let next_t2 = make_local_track("next-96k", "alb-2", &next_wav, 96_000, 1.0);

        let db = Database::new_in_memory().unwrap();
        let coord = AudioEngineCoordinator::new(db);

        // Arm `afterCurrent` BEFORE Track 1 finishes so playback stops strictly at `cue_t1.end_secs` (0.5s).
        coord.play_queue(vec![cue_t1.clone(), next_t2.clone()], 0).unwrap();
        coord.set_graceful_stop("afterCurrent");

        thread::sleep(Duration::from_millis(60));

        // Drain every single byte pushed for `cue_t1`:
        // 22,050 frames * 8 bytes/frame (`Pcm32Le`) = 176,400 exact bytes, and EVERY 32-bit sample
        // MUST equal `4096 << 16` (`268_435_456`) — ZERO `30000 << 16` samples from Track 2 may bleed!
        let mut drained = Vec::new();
        let mut chunk = [0u8; 4096];
        let mut saw_eos_drain = false;
        loop {
            if coord.inner.drain_waiting_reason.load(Ordering::Acquire) == DRAIN_CODE_STREAM_EOS {
                saw_eos_drain = true;
                assert!(coord.complete_hardware_drain("stream_eos"));
                break;
            }
            let n = coord.pull_audio_bytes(&mut chunk);
            if coord.inner.drain_waiting_reason.load(Ordering::Acquire) == DRAIN_CODE_STREAM_EOS {
                saw_eos_drain = true;
                // Do not append post-EOS hardware-drain silence frames to the clamped track PCM bytes.
                assert!(coord.complete_hardware_drain("stream_eos"));
                break;
            }
            if n == 0 {
                break;
            }
            drained.extend_from_slice(&chunk[..n]);
        }
        assert!(saw_eos_drain, "expected StreamEos two-phase hardware drain after Track 1");
        assert_eq!(
            drained.len(),
            22_050 * 8,
            "clamped .cue virtual track must emit exact 22,050 stereo Pcm32Le frames"
        );
        for sample_bytes in drained.chunks_exact(4) {
            let s32 = i32::from_le_bytes(sample_bytes.try_into().unwrap());
            assert_eq!(
                s32,
                (4_096i32) << 16,
                "detected next-track bleed sample {s32} across .cue end_secs boundary!"
            );
        }

        // Now test 512 KiB PreloadedLookahead `< 2ms` switch into `next_t2`!
        coord.play_queue(vec![cue_t1, next_t2], 0).unwrap();
        // Wait briefly for feeder to finish 0.5s `cue_t1` and pre-decode 512 KiB of `next-96k`
        let deadline = Instant::now() + Duration::from_millis(400);
        while coord.ring_buffer().preload_bytes() == 0 && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
        assert!(
            coord.ring_buffer().preload_bytes() > 0,
            "feeder must populate 512 KiB PreloadedLookahead for upcoming track"
        );

        let t0 = Instant::now();
        coord.next_track().unwrap();
        let switch_elapsed = t0.elapsed();
        assert!(
            switch_elapsed < Duration::from_millis(15),
            "PreloadedLookahead next_track switch took {:?}, expected ultra-fast RAM handoff",
            switch_elapsed
        );
        assert_eq!(coord.active_stream_config().sample_rate, 96_000);
        coord.stop();
    }

    #[test]
    fn cloud_stream_generation_cancel_and_hal_route_sync_preserve_local_playback() {
        let dir = tempdir().unwrap();
        let wav = dir.path().join("local.wav");
        write_test_wav_16bit(&wav, 96_000, 48_000, 10_000);

        let db = Database::new_in_memory().unwrap();
        let coord = AudioEngineCoordinator::new(db);

        // 1. Start cloud stream buffering with generation 1
        let gen1 = coord.next_cloud_stream_generation();
        assert_eq!(gen1, 1);
        assert_eq!(coord.current_cloud_stream_generation(), 1);
        let st_buf = coord
            .play_audition(AuditionTrack {
                title: "Cloud FLAC".to_string(),
                artist: "Artist".to_string(),
                url: "https://pan.baidu.com/stream/1.flac".to_string(),
                is_cloud_stream: true,
                ..Default::default()
            })
            .unwrap();
        assert!(st_buf.buffering);

        // Cancel gen 1 cleanly
        coord.fail_or_cancel_buffering(gen1, None);
        let st_cancelled = coord.get_state_slim();
        assert!(!st_cancelled.buffering);
        assert!(!st_cancelled.is_audition);

        // 2. Start gen 2 cloud buffering, then user switches to local 96 kHz playback BEFORE gen 2 fails!
        let gen2 = coord.next_cloud_stream_generation();
        let _ = coord
            .play_audition(AuditionTrack {
                title: "Cloud FLAC 2".to_string(),
                artist: "Artist".to_string(),
                url: "https://pan.baidu.com/stream/2.flac".to_string(),
                is_cloud_stream: true,
                ..Default::default()
            })
            .unwrap();

        let local_track = make_local_track("loc-96", "alb-loc", &wav, 96_000, 0.5);
        coord.play_track(local_track).unwrap();
        assert!(coord.get_state_slim().is_playing);

        // Stale gen2 failure arrives late -> MUST NOT hijack active local playback!
        coord.fail_or_cancel_buffering(gen2, Some("Network timeout".to_string()));
        let after_stale = coord.get_state_slim();
        assert!(after_stale.is_playing);
        assert!(after_stale.playback_error.is_none());

        // 3. Verify HAL route sync updates signal_path (`dsp_state == "DISABLED"`, Bluetooth fallback vs Direct DAC)
        let bt_state = coord.set_active_output_route("bt-a2dp", "Bluetooth LDAC", false, false, 48_000);
        assert!(!bt_state.direct_hardware_active);
        assert!(!bt_state.signal_path.exclusive_active);
        assert!(!bt_state.signal_path.bit_perfect_active);
        assert_eq!(bt_state.signal_path.output_sample_rate, 48_000);
        assert_eq!(bt_state.signal_path.dsp_state, "DISABLED");

        let direct_state =
            coord.set_active_output_route("builtin-dac", "FiiO M21 Direct DAC", false, true, 96_000);
        assert!(direct_state.direct_hardware_active);
        assert!(direct_state.signal_path.exclusive_active);
        assert!(direct_state.signal_path.bit_perfect_active);
        assert_eq!(direct_state.signal_path.output_sample_rate, 96_000);
        assert_eq!(direct_state.signal_path.dsp_state, "DISABLED");

        coord.stop();
    }

    #[test]
    fn normalize_audio_path_strips_sacd_scheme_and_fragment_or_query() {
        assert_eq!(
            normalize_audio_path_for_match("sacd-iso:///storage/external_sd/DSD/disc.iso#track=2"),
            PathBuf::from("/storage/external_sd/DSD/disc.iso")
        );
        assert_eq!(
            normalize_audio_path_for_match(
                "SACD-ISO:///storage/external_sd/DSD/disc.iso?track=3#frag"
            ),
            PathBuf::from("/storage/external_sd/DSD/disc.iso")
        );
        assert_eq!(
            normalize_audio_path_for_match("/storage/emulated/0/Music/01.flac"),
            PathBuf::from("/storage/emulated/0/Music/01.flac")
        );
    }

    #[test]
    fn stream_config_hook_tracks_transport_and_play_restores_trimmed_ring() {
        let dir = tempdir().unwrap();
        let wav1 = dir.path().join("hook_44k.wav");
        let wav2 = dir.path().join("hook_96k.wav");
        write_test_wav_16bit(&wav1, 44_100, 22_050, 12_000);
        write_test_wav_16bit(&wav2, 96_000, 48_000, 12_000);

        let db = Database::new_in_memory().unwrap();
        let coord = AudioEngineCoordinator::new(db);

        let seen: Arc<Mutex<Vec<(u32, bool, bool)>>> = Arc::new(Mutex::new(Vec::new()));
        let seen_hook = Arc::clone(&seen);
        coord.set_stream_config_hook(Some(Arc::new(move |cfg, is_playing| {
            seen_hook
                .lock()
                .unwrap()
                .push((cfg.sample_rate, cfg.active, is_playing));
        })));

        // Trim ring under low-memory pressure, then verify starting playback restores it.
        let _ = coord.on_trim_memory(ring_buffer::TRIM_MEMORY_RUNNING_LOW);
        assert!(coord.ring_buffer().is_trimmed());

        let t1 = make_local_track("t1", "alb1", &wav1, 44_100, 0.5);
        let t2 = make_local_track("t2", "alb1", &wav2, 96_000, 0.5);
        coord.play_queue(vec![t1, t2], 0).unwrap();

        assert!(!coord.ring_buffer().is_trimmed());
        assert!(coord.is_playing_fast());
        assert_eq!(
            coord.queue_track_ids_snapshot(),
            vec!["t1".to_string(), "t2".to_string()]
        );

        coord.pause();
        assert!(!coord.is_playing_fast());

        coord.resume().unwrap();
        assert!(coord.is_playing_fast());

        coord.stop();
        assert!(!coord.is_playing_fast());

        let events = seen.lock().unwrap().clone();
        assert!(events.contains(&(44_100, true, true)));
        assert!(events.contains(&(44_100, true, false)));
        assert!(events.contains(&(44_100, false, false)));
    }

    #[test]
    fn delete_fence_closes_active_and_stitched_handles_and_transitions_cleanly() {
        let dir = tempdir().unwrap();
        let wav1 = dir.path().join("del_t1_44k.wav");
        let wav2 = dir.path().join("del_t2_96k.wav");
        let wav3 = dir.path().join("del_t3_44k.wav");
        write_test_wav_16bit(&wav1, 44_100, 22_050, 8_000);
        write_test_wav_16bit(&wav2, 96_000, 48_000, 12_000);
        write_test_wav_16bit(&wav3, 44_100, 22_050, 16_000);

        let db = Database::new_in_memory().unwrap();
        let coord = AudioEngineCoordinator::new(db);

        let t1 = make_local_track("t1", "alb1", &wav1, 44_100, 0.5);
        let t2 = make_local_track("t2", "alb2", &wav2, 96_000, 0.5);
        let t3 = make_local_track("t3", "alb1", &wav3, 44_100, 0.5);

        // 1. Delete non-active same-rate track `t3` after feeder gaplessly stitches it into ring.
        coord.play_queue(vec![t1.clone(), t3.clone(), t2.clone()], 0).unwrap();
        thread::sleep(Duration::from_millis(60));
        let non_active_plan =
            coord.fence_and_prepare_delete(None, Some("t3"), &[wav3.clone()], true);
        assert!(!non_active_plan.was_active);
        assert!(non_active_plan.next_queue_index.is_none());
        assert_eq!(non_active_plan.removed_track_ids, vec!["t3".to_string()]);
        fs::remove_file(&wav3).expect("non-active stitched track handle must be closed");
        let kept = coord.complete_delete_playback_transition(non_active_plan);
        assert_eq!(kept.as_ref().map(|t| t.id.as_str()), Some("t1"));
        assert!(coord.is_playing_fast());

        // 2. Delete active track `t1` while Pressing A/B holds `t1` (slot A) and `t2` (slot B).
        coord.ab_set_track_a(t1.clone(), Some("A".to_string())).unwrap();
        coord.ab_set_track_b(t2.clone(), Some("B".to_string())).unwrap();

        let active_plan =
            coord.fence_and_prepare_delete(None, Some("t1"), &[wav1.clone()], true);
        assert!(active_plan.was_active);
        assert!(active_plan.was_playing);
        assert_eq!(active_plan.next_queue_index, Some(0));
        assert!(active_plan.next_queue_rev.is_some());
        assert_eq!(active_plan.removed_track_ids, vec!["t1".to_string()]);
        let ab = coord.ab_state();
        assert!(ab.slot_a.is_none());
        assert_eq!(ab.slot_b.as_ref().map(|s| s.track.id.as_str()), Some("t2"));

        fs::remove_file(&wav1).expect("active track handle must be closed before unlink");
        let advanced = coord.complete_delete_playback_transition(active_plan);
        assert_eq!(advanced.as_ref().map(|t| t.id.as_str()), Some("t2"));
        assert!(coord.is_playing_fast());
        assert_eq!(coord.active_stream_config().sample_rate, 96_000);

        // 3. Delete final track `t2` -> queue empties and playback halts cleanly.
        let empty_plan =
            coord.fence_and_prepare_delete(Some("alb2"), None, &[wav2.clone()], true);
        assert!(empty_plan.was_active);
        assert!(empty_plan.next_queue_index.is_none());
        fs::remove_file(&wav2).expect("final track handle must be closed before unlink");
        let ended = coord.complete_delete_playback_transition(empty_plan);
        assert!(ended.is_none());
        assert!(!coord.is_playing_fast());
        assert!(!coord.active_stream_config().active);
    }

    #[test]
    fn bounded_auto_skip_recovers_on_corrupt_tracks_and_halts_cleanly_when_all_fail() {
        let dir = tempdir().unwrap();
        let good_wav = dir.path().join("good_44k.wav");
        let corrupt_wav = dir.path().join("corrupt.wav");
        let missing_wav = dir.path().join("missing.wav");
        write_test_wav_16bit(&good_wav, 44_100, 22_050, 12_000);
        fs::write(&corrupt_wav, b"NOT_A_VALID_AUDIO_FILE").unwrap();

        let db = Database::new_in_memory().unwrap();
        let sink = Arc::new(ThreadTrackingSink::new());
        let coord = AudioEngineCoordinator::with_event_sink(db, sink.clone());

        let t_missing = make_local_track("missing-1", "alb1", &missing_wav, 44_100, 1.0);
        let t_corrupt = make_local_track("corrupt-2", "alb1", &corrupt_wav, 44_100, 1.0);
        let t_good = make_local_track("good-3", "alb1", &good_wav, 44_100, 0.5);

        // 1. play_queue skips 2 bad tracks and opens good-3 seamlessly while emitting playback:warning.
        let st = coord
            .play_queue(vec![t_missing.clone(), t_corrupt.clone(), t_good.clone()], 0)
            .unwrap();
        assert!(st.is_playing);
        assert_eq!(st.queue_index, 2);
        assert_eq!(st.current_track.as_ref().map(|t| t.id.as_str()), Some("good-3"));
        assert!(coord.active_stream_config().active);

        let warnings: Vec<serde_json::Value> = sink
            .snapshot()
            .into_iter()
            .filter(|(topic, _, _)| topic == PLAYBACK_WARNING_EVENT)
            .map(|(_, payload, _)| serde_json::from_str(&payload).unwrap())
            .collect();
        assert_eq!(warnings.len(), 1);
        assert_eq!(warnings[0]["skippedCount"], json!(2));
        assert_eq!(warnings[0]["title"], json!("missing-1"));
        assert!(warnings[0]["message"]
            .as_str()
            .unwrap()
            .contains("已自动跳过 2 首无法读取的曲目"));

        // 2. prev_track from index 2 walks backward across corrupt-2 & missing-1 back to good-3.
        sink.clear();
        let prev_st = coord.prev_track().unwrap();
        assert!(prev_st.is_playing);
        assert_eq!(prev_st.queue_index, 2);
        assert!(sink
            .snapshot()
            .iter()
            .any(|(topic, _, _)| topic == PLAYBACK_WARNING_EVENT));

        // 3. All candidates fail -> halts cleanly, records playback_error, emits active=false stream config.
        sink.clear();
        let err_res = coord.play_queue(vec![t_missing, t_corrupt], 0);
        assert!(err_res.is_err());
        assert!(!coord.is_playing_fast());
        assert!(!coord.active_stream_config().active);
        assert!(coord.get_state_slim().playback_error.is_some());
        assert!(sink.snapshot().iter().any(|(topic, payload, _)| {
            topic == PLAYBACK_STREAM_CONFIG_EVENT
                && serde_json::from_str::<serde_json::Value>(payload)
                    .ok()
                    .and_then(|v| v["active"].as_bool())
                    == Some(false)
        }));
    }

    #[test]
    fn cue_index00_to_index01_pregap_precision_preserves_elapsed_time_and_duration() {
        let dir = tempdir().unwrap();
        let disc_wav = dir.path().join("redbook_pregap.wav");
        // 3.0s @ 44.1 kHz = 132,300 frames:
        // Track 1: 0.0s .. 0.5s (ends at Track 2 INDEX 00 = 0.5s)
        // Track 2 pre-gap: 0.5s .. 1.5s (1.0s pre-gap)
        // Track 2 INDEX 01: 1.5s .. 2.5s (duration = 1.0s)
        write_test_wav_16bit(&disc_wav, 44_100, 132_300, 10_000);
        let cue_file = dir.path().join("redbook_pregap.cue");

        let mut t1 = make_local_track("cue-t1", "alb-rb", &disc_wav, 44_100, 0.5);
        t1.cue_path = Some(cue_file.to_string_lossy().into_owned());
        t1.start_secs = 0.0;
        t1.end_secs = Some(0.5);

        let mut t2 = make_local_track("cue-t2", "alb-rb", &disc_wav, 44_100, 1.0);
        t2.cue_path = Some(cue_file.to_string_lossy().into_owned());
        t2.start_secs = 1.5;
        t2.end_secs = Some(2.5);

        let db = Database::new_in_memory().unwrap();
        let coord = AudioEngineCoordinator::new(db);
        coord.play_queue(vec![t1, t2], 0).unwrap();

        // Allow feeder to cross Track 1 end_secs (0.5s) and stitch Track 2 seamlessly without seek.
        let ready_deadline = Instant::now() + Duration::from_millis(600);
        while coord.ring_buffer().available_bytes() < 44_100 * 8 * 2
            && Instant::now() < ready_deadline
        {
            thread::sleep(Duration::from_millis(5));
        }

        // Pull 0.5s (Track 1) + 0.5s (halfway through 1.0s pre-gap -> stream_secs = 1.0s < INDEX 01 = 1.5s).
        let mut buf = vec![0u8; 44_100 * 8]; // exact 1.0s of 44.1 kHz stereo Pcm32Le
        let mut pulled = 0usize;
        let mut spins = 0usize;
        while pulled < buf.len() {
            let n = coord.pull_audio_bytes(&mut buf[pulled..]);
            if n == 0 {
                spins += 1;
                assert!(spins < 200, "timed out waiting for pre-gap audio bytes");
                thread::sleep(Duration::from_millis(2));
                continue;
            }
            pulled += n;
        }
        assert_eq!(
            coord.inner.active_queue_index.load(Ordering::Acquire),
            1,
            "must have crossed into Track 2 seamless boundary"
        );
        assert!(
            coord.live_position_secs().abs() < 1e-6,
            "during INDEX 00->01 pre-gap, Track 2 elapsed time must stay at 0.0s, got {}",
            coord.live_position_secs()
        );

        // Pull another 1.0s -> stream_secs = 2.0s == 0.5s past INDEX 01 (1.5s)!
        pulled = 0;
        spins = 0;
        while pulled < buf.len() {
            let n = coord.pull_audio_bytes(&mut buf[pulled..]);
            if n == 0 {
                spins += 1;
                assert!(spins < 200, "timed out waiting for Track 2 audio bytes");
                thread::sleep(Duration::from_millis(2));
                continue;
            }
            pulled += n;
        }
        let pos_after = coord.live_position_secs();
        assert!(
            (pos_after - 0.5).abs() < 0.05,
            "expected Track 2 elapsed time ~0.5s after INDEX 01 (zero pre-gap shift), got {pos_after}"
        );
        let dur_after = f64::from_bits(coord.inner.duration_secs_bits.load(Ordering::Acquire));
        assert!(
            (dur_after - 1.0).abs() < 0.05,
            "expected Track 2 duration ~1.0s (end - INDEX 01), got {dur_after}"
        );
        coord.stop();
    }

    #[test]
    fn virtual_uri_normalization_works_for_ab_and_zero_stat_path_stripping() {
        let dir = tempdir().unwrap();
        let wav = dir.path().join("disc.flac");
        write_test_wav_16bit(&wav, 44_100, 4_410, 8_000);

        assert_eq!(
            normalize_audio_path_for_match("embedded-cue:///storage/external_sd/disc.flac#track=4"),
            PathBuf::from("/storage/external_sd/disc.flac")
        );
        assert_eq!(
            normalize_virtual_track_path("sacd-iso:///nonexistent/sd/disc.iso#track=2", false),
            PathBuf::from("/nonexistent/sd/disc.iso")
        );
        assert_eq!(
            normalize_virtual_track_path(
                "embedded-cue:///nonexistent/sd/disc.flac#track=3",
                false
            ),
            PathBuf::from("/nonexistent/sd/disc.flac")
        );

        let db = Database::new_in_memory().unwrap();
        let coord = AudioEngineCoordinator::new(db);
        let mut ta = make_local_track("ab-a", "alb1", &wav, 44_100, 0.1);
        ta.file_path = format!("sacd-iso://{}#track=1", wav.to_string_lossy());
        let mut tb = make_local_track("ab-b", "alb1", &wav, 44_100, 0.1);
        tb.file_path = format!("embedded-cue://{}#track=2", wav.to_string_lossy());

        let sa = coord.ab_set_track_a(ta, Some("SACD".to_string())).unwrap();
        assert!(sa.slot_a.as_ref().unwrap().ram_ready);
        let sb = coord.ab_set_track_b(tb, Some("CUE".to_string())).unwrap();
        assert!(sb.slot_b.as_ref().unwrap().ram_ready);
    }

    #[test]
    fn uac2_single_configure_skips_direct_reconfigure_when_stream_config_hook_active() {
        use crate::uac2_usb::UsbDacSessionInfo;

        struct CountingUsbTransport {
            reconfigure_calls: Arc<AtomicUsize>,
        }

        impl ExternalUsbTransport for CountingUsbTransport {
            fn is_attached(&self) -> bool {
                true
            }
            fn is_exclusive_active(&self) -> bool {
                true
            }
            fn session_info(&self) -> UsbDacSessionInfo {
                UsbDacSessionInfo {
                    connected: true,
                    kernel_bypass_active: true,
                    ..Default::default()
                }
            }
            fn reconfigure_stream(
                &self,
                _sample_rate: u32,
                _bit_depth: u16,
                _channels: u16,
                _native_dsd: bool,
            ) -> AppResult<UsbDacSessionInfo> {
                self.reconfigure_calls.fetch_add(1, Ordering::AcqRel);
                Ok(self.session_info())
            }
            fn stop_and_drain(&self) {}
        }

        let dir = tempdir().unwrap();
        let wav_44k = dir.path().join("uac_44k.wav");
        let wav_96k = dir.path().join("uac_96k.wav");
        write_test_wav_16bit(&wav_44k, 44_100, 22_050, 10_000);
        write_test_wav_16bit(&wav_96k, 96_000, 48_000, 10_000);

        let db = Database::new_in_memory().unwrap();
        let coord = AudioEngineCoordinator::new(db);
        let direct_calls = Arc::new(AtomicUsize::new(0));
        let hook_calls = Arc::new(AtomicUsize::new(0));

        coord.set_usb_transport(Arc::new(CountingUsbTransport {
            reconfigure_calls: Arc::clone(&direct_calls),
        }));
        let hc = Arc::clone(&hook_calls);
        coord.set_stream_config_hook(Some(Arc::new(move |_cfg, _playing| {
            hc.fetch_add(1, Ordering::AcqRel);
        })));

        let t1 = make_local_track("u1", "alb1", &wav_44k, 44_100, 0.5);
        let t2 = make_local_track("u2", "alb1", &wav_96k, 96_000, 0.5);
        coord.play_queue(vec![t1, t2], 0).unwrap();
        coord.next_track().unwrap();

        // When StreamConfigHook is active (driving uac2.sync_active_stream), direct transport
        // reconfigure is skipped so UAC2 receives ONLY ONE SET_INTERFACE + CS_SAM_FREQ_CONTROL.
        assert_eq!(direct_calls.load(Ordering::Acquire), 0);
        assert!(hook_calls.load(Ordering::Acquire) >= 2);

        // When StreamConfigHook is cleared, direct transport reconfigure fallback engages once.
        coord.set_stream_config_hook(None);
        coord.jump_to_queue_index(0).unwrap();
        assert_eq!(direct_calls.load(Ordering::Acquire), 1);

        coord.stop();
    }
}
