//! Pure Master Gapless Playback, Red Book CUE Pre-Gap Continuity,
//! Graceful Stop State Machine, Adaptive Boundary Polling, and 45ms Digital-Zero Anti-Pop Generator.
//!
//! Zero DSP, zero EQ, zero resampling: every helper in this module exists strictly to keep
//! Direct DAC & USB UAC2 clocks locked and relay-click-free.

use std::path::Path;
use std::time::Duration;

use crate::audio::decoder::{DecoderSpec, OutputSampleFormat};
use crate::audio::dop_stream::{
    build_dop_silence_frames_with_parity, DopPackingFormat, DOP_MARKER_EVEN, DOP_MARKER_ODD,
    DSD_SILENCE_MSB,
};
use crate::audio::sacd_iso::parse_sacd_track_uri;
use crate::models::LocalTrack;

/// Canonical graceful stop mode identifiers (camelCase wire format shared with JNI/UI).
pub const GRACEFUL_STOP_OFF: &str = "off";
pub const GRACEFUL_STOP_AFTER_TRACK: &str = "afterTrack";
pub const GRACEFUL_STOP_AFTER_ALBUM: &str = "afterAlbum";
pub const GRACEFUL_STOP_TIMER_15: &str = "timer15";
pub const GRACEFUL_STOP_TIMER_30: &str = "timer30";
pub const GRACEFUL_STOP_TIMER_45: &str = "timer45";
pub const GRACEFUL_STOP_TIMER_60: &str = "timer60";
pub const GRACEFUL_STOP_TIMER_90: &str = "timer90";

/// Duration constants for sleep-timer graceful stop modes (in seconds).
pub const TIMER_15_SECS: i64 = 900;
pub const TIMER_30_SECS: i64 = 1_800;
pub const TIMER_45_SECS: i64 = 2_700;
pub const TIMER_60_SECS: i64 = 3_600;
pub const TIMER_90_SECS: i64 = 5_400;

/// Default digital-zero anti-pop drain duration across sample-rate or PCM<->DSD transitions (ms).
pub const ANTI_POP_SILENCE_MS: u32 = 45;

/// Maximum hardware crystal / relay lock preamble silence duration (`0..=500ms`).
pub const MAX_DAC_LOCK_DELAY_MS: u32 = 500;

/// Default watchdog timeout while waiting for Kotlin AudioTrack `playbackHeadPosition`
/// to drain buffered hardware frames (prevents deadlock if HAL stops advancing).
pub const DEFAULT_HARDWARE_DRAIN_TIMEOUT_MS: u64 = 1_500;
/// Minimum allowed hardware drain watchdog timeout (ms).
pub const MIN_HARDWARE_DRAIN_TIMEOUT_MS: u64 = 100;
/// Maximum allowed hardware drain watchdog timeout (ms).
pub const MAX_HARDWARE_DRAIN_TIMEOUT_MS: u64 = 5_000;

/// Minimum integer decimation ratio (`dsd_rate_hz / pcm_rate_hz >= 16`) enforced for DSD->PCM
/// so DSD64 (`2_822_400` / `3_072_000`) never runs at `352_800` / `384_000` (which leaks
/// 50-85 kHz sigma-delta modulation noise).
pub const MIN_DSD_DECIMATION_RATIO: u32 = 16;

/// Lower tolerance for sequential same-file CUE track handoff (`next_start - current_end`), in seconds.
pub const CUE_SEAMLESS_MIN_DELTA_SECS: f64 = -0.25;
/// Maximum Red Book `INDEX 00 -> INDEX 01` pre-gap or live hall applause duration that plays
/// continuously without seeking, in seconds.
pub const CUE_SEAMLESS_MAX_PREGAP_SECS: f64 = 12.0;
/// Maximum playback position overshoot beyond `next_track.start_secs` before a corrective seek is issued.
pub const CUE_SEAMLESS_MAX_OVERSHOOT_SECS: f64 = 0.5;

/// Normal background poll loop sleep interval (milliseconds).
pub const DEFAULT_POLL_INTERVAL_MS: u64 = 250;
/// High-precision poll loop sleep interval near a virtual `.cue` track boundary (milliseconds).
pub const CUE_PRECISION_POLL_INTERVAL_MS: u64 = 15;
/// Remaining time window before a `.cue` track's `end_secs` that engages sub-15ms polling (seconds).
pub const CUE_PRECISION_WINDOW_SECS: f64 = 0.50;

/// Normalize any incoming graceful stop mode string into one of the canonical wire values:
/// `"off"`, `"afterTrack"`, `"afterAlbum"`, `"timer15"`, `"timer30"`, `"timer45"`, `"timer60"`, or `"timer90"`.
pub fn normalize_graceful_stop_mode(mode: &str) -> &'static str {
    match mode.trim().to_ascii_lowercase().as_str() {
        "aftertrack" | "after_track" | "after-track" | "aftercurrent" | "after_current" | "after-current" => {
            GRACEFUL_STOP_AFTER_TRACK
        }
        "afteralbum" | "after_album" | "after-album" => GRACEFUL_STOP_AFTER_ALBUM,
        "timer15" | "timer_15" | "timer-15" | "15m" => GRACEFUL_STOP_TIMER_15,
        "timer" | "timer30" | "timer_30" | "timer-30" | "30m" => GRACEFUL_STOP_TIMER_30,
        "timer45" | "timer_45" | "timer-45" | "45m" => GRACEFUL_STOP_TIMER_45,
        "timer60" | "timer_60" | "timer-60" | "60m" => GRACEFUL_STOP_TIMER_60,
        "timer90" | "timer_90" | "timer-90" | "90m" => GRACEFUL_STOP_TIMER_90,
        _ => GRACEFUL_STOP_OFF,
    }
}

/// Graceful stop state machine that always lets the active musical phrase finish its final note
/// before halting playback (never cuts mid-song, even on timer modes).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GracefulStopState {
    mode: &'static str,
    target_at: Option<i64>,
}

impl Default for GracefulStopState {
    fn default() -> Self {
        Self {
            mode: GRACEFUL_STOP_OFF,
            target_at: None,
        }
    }
}

impl GracefulStopState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set_mode(&mut self, mode: &str, now_unix: i64) {
        let normalized = normalize_graceful_stop_mode(mode);
        self.mode = normalized;
        self.target_at = match normalized {
            GRACEFUL_STOP_TIMER_15 => Some(now_unix.saturating_add(TIMER_15_SECS)),
            GRACEFUL_STOP_TIMER_30 => Some(now_unix.saturating_add(TIMER_30_SECS)),
            GRACEFUL_STOP_TIMER_45 => Some(now_unix.saturating_add(TIMER_45_SECS)),
            GRACEFUL_STOP_TIMER_60 => Some(now_unix.saturating_add(TIMER_60_SECS)),
            GRACEFUL_STOP_TIMER_90 => Some(now_unix.saturating_add(TIMER_90_SECS)),
            _ => None,
        };
    }

    pub fn is_timer_mode(&self) -> bool {
        matches!(
            self.mode,
            GRACEFUL_STOP_TIMER_15
                | GRACEFUL_STOP_TIMER_30
                | GRACEFUL_STOP_TIMER_45
                | GRACEFUL_STOP_TIMER_60
                | GRACEFUL_STOP_TIMER_90
        )
    }

    /// Arm a custom sleep timer duration in seconds (still stops cleanly at track boundary).
    pub fn set_custom_timer_secs(&mut self, duration_secs: i64, now_unix: i64) {
        if duration_secs <= 0 {
            self.clear();
            return;
        }
        self.mode = if duration_secs > TIMER_60_SECS {
            GRACEFUL_STOP_TIMER_90
        } else if duration_secs > TIMER_45_SECS {
            GRACEFUL_STOP_TIMER_60
        } else if duration_secs > TIMER_30_SECS {
            GRACEFUL_STOP_TIMER_45
        } else if duration_secs > TIMER_15_SECS {
            GRACEFUL_STOP_TIMER_30
        } else {
            GRACEFUL_STOP_TIMER_15
        };
        self.target_at = Some(now_unix.saturating_add(duration_secs));
    }

    pub fn mode(&self) -> &str {
        self.mode
    }

    pub fn target_at(&self) -> Option<i64> {
        self.target_at
    }

    pub fn is_active(&self) -> bool {
        self.mode != GRACEFUL_STOP_OFF
    }

    pub fn should_stop_at_track_end(
        &self,
        current: &LocalTrack,
        next: Option<&LocalTrack>,
        wrapped: bool,
        now_unix: i64,
    ) -> bool {
        match self.mode {
            GRACEFUL_STOP_OFF => false,
            GRACEFUL_STOP_AFTER_TRACK => true,
            GRACEFUL_STOP_AFTER_ALBUM => {
                if wrapped {
                    true
                } else {
                    match next {
                        None => true,
                        Some(next_track) => next_track.album_id != current.album_id,
                    }
                }
            }
            GRACEFUL_STOP_TIMER_15
            | GRACEFUL_STOP_TIMER_30
            | GRACEFUL_STOP_TIMER_45
            | GRACEFUL_STOP_TIMER_60
            | GRACEFUL_STOP_TIMER_90 => {
                self.target_at.is_some_and(|deadline| now_unix >= deadline)
            }
            _ => false,
        }
    }

    pub fn clear(&mut self) {
        self.mode = GRACEFUL_STOP_OFF;
        self.target_at = None;
    }
}

/// Detect whether a `LocalTrack` represents a 1-bit DSD stream (`.dsf`, `.dff`, SACD ISO, or `DSD*`).
pub fn is_dsd_track(track: &LocalTrack) -> bool {
    let upper = track.format.trim().to_ascii_uppercase();
    if upper.starts_with("DSD") || upper == "DSF" || upper == "DFF" || upper.starts_with("SACD") {
        return true;
    }
    if track.bit_depth == 1 && track.sample_rate >= 2_822_400 {
        return true;
    }
    if parse_sacd_track_uri(track.cue_path.as_deref()).is_some() {
        return true;
    }
    Path::new(&track.file_path)
        .extension()
        .and_then(|e| e.to_str())
        .map(|ext| ext.eq_ignore_ascii_case("dsf") || ext.eq_ignore_ascii_case("dff"))
        .unwrap_or(false)
}

/// Determine whether `next` can be stitched directly into the active `AudioRingBuffer` behind
/// `current` for 0-sample-gap continuous playback without unlocking or resetting the DAC clock.
pub fn can_stitch_gapless_in_ring(
    current: &LocalTrack,
    next: &LocalTrack,
    current_spec: Option<&DecoderSpec>,
    loop_mode: &str,
    graceful_stop: &GracefulStopState,
    now_unix: i64,
) -> bool {
    if loop_mode != "list" {
        return false;
    }
    if graceful_stop.should_stop_at_track_end(current, Some(next), false, now_unix) {
        return false;
    }
    // Virtual `.cue` tracks on the same image are handled by `plan_cue_transition`.
    let cur_is_cue = current.cue_path.is_some()
        && parse_sacd_track_uri(current.cue_path.as_deref()).is_none();
    let next_is_cue =
        next.cue_path.is_some() && parse_sacd_track_uri(next.cue_path.as_deref()).is_none();
    if cur_is_cue || next_is_cue {
        return false;
    }

    let cur_path = current.file_path.trim();
    let next_path = next.file_path.trim();
    if cur_path.is_empty()
        || next_path.is_empty()
        || cur_path.starts_with("dap-pending://")
        || next_path.starts_with("dap-pending://")
        || !Path::new(next_path).is_file()
    {
        return false;
    }

    let cur_dsd = is_dsd_track(current);
    let next_dsd = is_dsd_track(next);
    if cur_dsd != next_dsd {
        return false;
    }

    let (cur_sr, cur_ch, cur_bd) = if let Some(spec) = current_spec {
        (spec.source_sample_rate, spec.channels, spec.source_bit_depth)
    } else {
        (current.sample_rate, current.channels, current.bit_depth)
    };

    if cur_sr == 0 || cur_sr != next.sample_rate || cur_ch == 0 || cur_ch != next.channels {
        return false;
    }
    if !cur_dsd && cur_bd != next.bit_depth {
        return false;
    }

    true
}

/// Desktop-compatible helper checking whether two non-DSD PCM tracks qualify for gapless append.
pub fn can_append_gapless_next(
    current: &LocalTrack,
    next: &LocalTrack,
    loop_mode: &str,
    graceful_stop: &GracefulStopState,
    now_unix: i64,
) -> bool {
    if is_dsd_track(current) || is_dsd_track(next) {
        return false;
    }
    can_stitch_gapless_in_ring(current, next, None, loop_mode, graceful_stop, now_unix)
}

/// Deterministic action planned when a virtual `.cue` track reaches its boundary (`end_secs`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum CueBoundaryDecision {
    None,
    StopGracefully,
    RepeatCurrentSeek(f64),
    /// Red Book CD continuous laser playback across sequential tracks / `INDEX 00 -> INDEX 01`
    /// pre-gap (or live hall applause up to 12 seconds): update metadata only, NEVER seek!
    SeamlessContinueNoSeek { next_index: usize },
    /// Non-adjacent or backwards jump within the same underlying image file: seek to `seek_secs`.
    SameFileSeek { next_index: usize, seek_secs: f64 },
    /// Transition to a track backed by a different underlying audio file.
    LoadDifferentIndex { next_index: usize },
}

/// Plan the exact transition at a virtual `.cue` track boundary.
#[allow(clippy::too_many_arguments)]
pub fn plan_cue_transition(
    queue: &[LocalTrack],
    current_index: usize,
    current: &LocalTrack,
    stream_pos: f64,
    current_end: f64,
    loop_mode: &str,
    shuffle_next_index: Option<usize>,
    graceful_stop: &GracefulStopState,
    now_unix: i64,
) -> CueBoundaryDecision {
    let len = queue.len();
    if len == 0 {
        return CueBoundaryDecision::None;
    }

    if loop_mode == "one" {
        if graceful_stop.should_stop_at_track_end(current, Some(current), false, now_unix) {
            return CueBoundaryDecision::StopGracefully;
        }
        let restart_secs = if current.start_secs.is_finite() {
            current.start_secs.max(0.0)
        } else {
            0.0
        };
        return CueBoundaryDecision::RepeatCurrentSeek(restart_secs);
    }

    let (next_index, wrapped) = if loop_mode == "shuffle" {
        if len <= 1 {
            (0, true)
        } else {
            let candidate = shuffle_next_index
                .filter(|&idx| idx < len)
                .unwrap_or((current_index + 1) % len);
            (candidate, false)
        }
    } else {
        let raw_next = current_index.saturating_add(1);
        if raw_next >= len {
            (0, true)
        } else {
            (raw_next, false)
        }
    };

    let next_track = queue.get(next_index);
    if graceful_stop.should_stop_at_track_end(current, next_track, wrapped, now_unix) {
        return CueBoundaryDecision::StopGracefully;
    }

    let Some(next_track) = next_track else {
        return CueBoundaryDecision::None;
    };

    if !current.file_path.is_empty()
        && next_track.file_path.eq_ignore_ascii_case(&current.file_path)
    {
        let next_start = if next_track.start_secs.is_finite() {
            next_track.start_secs.max(0.0)
        } else {
            0.0
        };
        let delta = next_start - current_end;
        let is_continuous_redbook = next_index != current_index
            && delta.is_finite()
            && stream_pos.is_finite()
            && (CUE_SEAMLESS_MIN_DELTA_SECS..=CUE_SEAMLESS_MAX_PREGAP_SECS).contains(&delta)
            && next_start >= stream_pos - CUE_SEAMLESS_MAX_OVERSHOOT_SECS;

        if is_continuous_redbook {
            return CueBoundaryDecision::SeamlessContinueNoSeek { next_index };
        }
        return CueBoundaryDecision::SameFileSeek {
            next_index,
            seek_secs: next_start,
        };
    }

    CueBoundaryDecision::LoadDifferentIndex { next_index }
}

/// Compute the adaptive background poll sleep interval (`250ms` normal, `15ms` near `.cue` boundary).
pub fn compute_adaptive_poll_sleep(
    is_playing: bool,
    current: Option<&LocalTrack>,
    stream_pos: Option<f64>,
) -> Duration {
    if !is_playing {
        return Duration::from_millis(DEFAULT_POLL_INTERVAL_MS);
    }
    let Some(track) = current else {
        return Duration::from_millis(DEFAULT_POLL_INTERVAL_MS);
    };
    if track.cue_path.is_none() || parse_sacd_track_uri(track.cue_path.as_deref()).is_some() {
        return Duration::from_millis(DEFAULT_POLL_INTERVAL_MS);
    }
    let (Some(end_secs), Some(pos)) = (track.end_secs, stream_pos) else {
        return Duration::from_millis(DEFAULT_POLL_INTERVAL_MS);
    };
    let start = if track.start_secs.is_finite() {
        track.start_secs.max(0.0)
    } else {
        0.0
    };
    if !end_secs.is_finite() || !pos.is_finite() || end_secs <= start {
        return Duration::from_millis(DEFAULT_POLL_INTERVAL_MS);
    }

    let remaining = end_secs - pos;
    if (0.0..=CUE_PRECISION_WINDOW_SECS).contains(&remaining) {
        Duration::from_millis(CUE_PRECISION_POLL_INTERVAL_MS)
    } else {
        Duration::from_millis(DEFAULT_POLL_INTERVAL_MS)
    }
}

/// Determine whether a 45ms digital-zero hardware drain should run before switching output streams
/// to suppress relay/DAC click-pop artifacts on PCM<->DSD or sample-rate clock transitions.
pub fn should_drain_before_switch(
    prev_sr: u32,
    next_sr: u32,
    prev_dsd: bool,
    next_dsd: bool,
    anti_pop_enabled: bool,
) -> bool {
    if !anti_pop_enabled {
        return false;
    }
    prev_dsd != next_dsd || (prev_sr > 0 && next_sr > 0 && prev_sr != next_sr)
}

/// Reason a two-phase hardware drain was initiated when the Rust ring buffer became empty.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub enum HardwareDrainReason {
    #[default]
    None,
    RateSwitch,
    StreamEos,
}

/// Current phase of the two-phase hardware drain state machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub enum HardwareDrainPhase {
    #[default]
    Idle,
    /// Phase 1: Waiting for Kotlin AudioTrack `playbackHeadPosition` to catch up to `target_head_frames`.
    Draining,
    /// Phase 2: Hardware buffer drained (or watchdog expired); safe to switch clock or pause on EOS.
    ReadyToFinalize,
}

/// Outcome returned when polling [`HardwareDrainTracker::poll`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HardwareDrainPollResult {
    /// No drain is active.
    Idle,
    /// Hardware buffer is still draining; keep supplying format-aware wire silence and do not
    /// switch clock or pause yet.
    Waiting { remaining_frames: u64 },
    /// Hardware playback head reached `target_head_frames` (or watchdog expired); finalize transition.
    Complete {
        reason: HardwareDrainReason,
        timed_out: bool,
    },
}

/// Two-phase hardware drain state tracker.
///
/// When the Rust ring buffer empties on a rate switch or stream EOS, arming this tracker prevents
/// cutting off the 150-400ms still queued inside Kotlin `AudioTrack` / USB FIFO and prevents wiping
/// out the 45ms anti-pop silence tail before hardware finishes playing it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub struct HardwareDrainTracker {
    reason: HardwareDrainReason,
    phase: HardwareDrainPhase,
    armed_head_frames: u64,
    target_head_frames: u64,
    last_head_frames: u64,
    armed_at_ms: u64,
    timeout_ms: u64,
    timed_out: bool,
    anti_pop_appended: bool,
}

impl HardwareDrainTracker {
    pub fn new() -> Self {
        Self::default()
    }

    /// Arm Phase 1 drain using [`DEFAULT_HARDWARE_DRAIN_TIMEOUT_MS`].
    /// Passing [`HardwareDrainReason::None`] resets the tracker to `Idle`.
    pub fn begin(
        &mut self,
        reason: HardwareDrainReason,
        armed_head_frames: u64,
        target_head_frames: u64,
        now_ms: u64,
    ) {
        self.begin_with_timeout(
            reason,
            armed_head_frames,
            target_head_frames,
            now_ms,
            DEFAULT_HARDWARE_DRAIN_TIMEOUT_MS,
        );
    }

    /// Arm Phase 1 drain with an explicit watchdog timeout clamped to
    /// [`MIN_HARDWARE_DRAIN_TIMEOUT_MS`]..=[`MAX_HARDWARE_DRAIN_TIMEOUT_MS`].
    pub fn begin_with_timeout(
        &mut self,
        reason: HardwareDrainReason,
        armed_head_frames: u64,
        target_head_frames: u64,
        now_ms: u64,
        timeout_ms: u64,
    ) {
        if reason == HardwareDrainReason::None {
            self.reset();
            return;
        }
        self.reason = reason;
        self.phase = HardwareDrainPhase::Draining;
        self.armed_head_frames = armed_head_frames;
        self.target_head_frames = target_head_frames.max(armed_head_frames);
        self.last_head_frames = armed_head_frames;
        self.armed_at_ms = now_ms;
        self.timeout_ms = timeout_ms.clamp(
            MIN_HARDWARE_DRAIN_TIMEOUT_MS,
            MAX_HARDWARE_DRAIN_TIMEOUT_MS,
        );
        self.timed_out = false;
        self.anti_pop_appended = false;
    }

    /// Record that anti-pop tail frames were queued once for the active drain, advancing
    /// `target_head_frames` idempotently so hardware plays the full anti-pop tail.
    pub fn mark_anti_pop_appended(&mut self, anti_pop_frames: u64) {
        if self.is_draining() && !self.anti_pop_appended {
            self.target_head_frames = self.target_head_frames.saturating_add(anti_pop_frames);
            self.anti_pop_appended = true;
        }
    }

    /// Extend the target playback head frame count (for example when extra silence frames are queued).
    pub fn extend_target_frames(&mut self, extra_frames: u64) {
        if self.is_draining() {
            self.target_head_frames = self.target_head_frames.saturating_add(extra_frames);
        }
    }

    /// Advance the drain state machine using the latest Kotlin `AudioTrack.getPlaybackHeadPosition()`
    /// frame count and monotonic wall clock (`now_ms`).
    pub fn poll(&mut self, playback_head_frames: u64, now_ms: u64) -> HardwareDrainPollResult {
        match self.phase {
            HardwareDrainPhase::Idle => HardwareDrainPollResult::Idle,
            HardwareDrainPhase::ReadyToFinalize => HardwareDrainPollResult::Complete {
                reason: self.reason,
                timed_out: self.timed_out,
            },
            HardwareDrainPhase::Draining => {
                if self.reason == HardwareDrainReason::None {
                    self.reset();
                    return HardwareDrainPollResult::Idle;
                }
                self.last_head_frames = playback_head_frames;
                if playback_head_frames >= self.target_head_frames {
                    self.phase = HardwareDrainPhase::ReadyToFinalize;
                    self.timed_out = false;
                    return HardwareDrainPollResult::Complete {
                        reason: self.reason,
                        timed_out: false,
                    };
                }
                let elapsed_ms = now_ms.saturating_sub(self.armed_at_ms);
                if elapsed_ms >= self.timeout_ms {
                    self.phase = HardwareDrainPhase::ReadyToFinalize;
                    self.timed_out = true;
                    return HardwareDrainPollResult::Complete {
                        reason: self.reason,
                        timed_out: true,
                    };
                }
                HardwareDrainPollResult::Waiting {
                    remaining_frames: self.target_head_frames - playback_head_frames,
                }
            }
        }
    }

    /// Consume a completed drain once and return its [`HardwareDrainReason`], resetting to `Idle`.
    pub fn take_completed(&mut self) -> Option<HardwareDrainReason> {
        if self.phase == HardwareDrainPhase::ReadyToFinalize {
            let reason = self.reason;
            self.reset();
            Some(reason)
        } else {
            None
        }
    }

    pub fn reason(&self) -> HardwareDrainReason {
        self.reason
    }

    pub fn phase(&self) -> HardwareDrainPhase {
        self.phase
    }

    pub fn is_active(&self) -> bool {
        self.phase != HardwareDrainPhase::Idle
    }

    pub fn is_draining(&self) -> bool {
        self.phase == HardwareDrainPhase::Draining
    }

    pub fn is_ready_to_finalize(&self) -> bool {
        self.phase == HardwareDrainPhase::ReadyToFinalize
    }

    pub fn is_timed_out(&self) -> bool {
        self.timed_out
    }

    pub fn anti_pop_appended(&self) -> bool {
        self.anti_pop_appended
    }

    pub fn armed_head_frames(&self) -> u64 {
        self.armed_head_frames
    }

    pub fn target_head_frames(&self) -> u64 {
        self.target_head_frames
    }

    pub fn last_head_frames(&self) -> u64 {
        self.last_head_frames
    }

    pub fn remaining_frames(&self) -> u64 {
        if self.is_draining() {
            self.target_head_frames.saturating_sub(self.last_head_frames)
        } else {
            0
        }
    }

    pub fn reset(&mut self) {
        *self = Self::default();
    }
}

/// Generate format-aware wire silence bytes suitable for ring underruns and two-phase hardware drains.
///
/// - PCM (`"pcm"`, `"pcm_16_le"`, `"pcm_24_packed_le"`, `"pcm_32_le"`, etc.): pure `0x00` bytes.
/// - DoP (`"dop"`, `"dop_24_packed_le"`, `"dop_32_le"`, etc.): `0x69` DSD silence payload with
///   alternating `0x05` / `0xFA` markers in the MSB byte of each sample, starting from
///   `odd_dop_frame` (`false` => `0x05`, `true` => `0xFA`), returning `(bytes, next_odd_dop_frame)`.
/// - Native DSD (`"dsd_native"`, `"native_dsd"`, `"dsd_native_uac32"`, `"dsd_raw"`): `0x69`
///   throughout (NEVER `0x00`, which would trigger a `-1.0` DC blast on 1-bit DACs).
pub fn build_wire_silence_bytes(
    format_tag: &str,
    frames: usize,
    bytes_per_frame: usize,
    odd_dop_frame: bool,
) -> (Vec<u8>, bool) {
    if frames == 0 || bytes_per_frame == 0 {
        return (Vec::new(), odd_dop_frame);
    }
    let Some(total_bytes) = frames.checked_mul(bytes_per_frame) else {
        return (Vec::new(), odd_dop_frame);
    };

    let tag = format_tag.trim().to_ascii_lowercase();
    let is_native_dsd = tag == "dsd_native"
        || tag == "native_dsd"
        || tag.contains("dsd_native")
        || tag.contains("native_dsd")
        || tag.contains("dsd_raw")
        || tag.contains("dsd_uac")
        || tag.contains("native_uac");
    if is_native_dsd {
        return (vec![0x69u8; total_bytes], false);
    }

    let is_dop = tag == "dop"
        || tag.starts_with("dop_")
        || tag.starts_with("dop-")
        || tag.contains("dop");
    if is_dop {
        let inferred_packing = if tag.contains("32") && bytes_per_frame % 4 == 0 {
            Some(DopPackingFormat::Aligned32Le)
        } else if tag.contains("24") && bytes_per_frame % 3 == 0 {
            Some(DopPackingFormat::Packed24Le)
        } else if bytes_per_frame % 3 == 0 && bytes_per_frame % 4 != 0 {
            Some(DopPackingFormat::Packed24Le)
        } else if bytes_per_frame % 4 == 0 {
            Some(DopPackingFormat::Aligned32Le)
        } else {
            None
        };

        if let Some(packing) = inferred_packing {
            let channels = bytes_per_frame / packing.bytes_per_sample();
            if channels > 0 && channels <= u16::MAX as usize {
                return build_dop_silence_frames_with_parity(
                    channels as u16,
                    frames,
                    odd_dop_frame,
                    packing,
                );
            }
        }

        // Generic fallback for non-standard frame widths in DoP mode: fill with 0x69 and
        // alternate the MSB marker byte (`0x05`/`0xFA`) per frame.
        let mut out = vec![0x69u8; total_bytes];
        let mut is_odd = odd_dop_frame;
        for frame_idx in 0..frames {
            let marker = if is_odd { 0xFAu8 } else { 0x05u8 };
            out[frame_idx * bytes_per_frame + (bytes_per_frame - 1)] = marker;
            is_odd = !is_odd;
        }
        return (out, is_odd);
    }

    (vec![0u8; total_bytes], false)
}

/// Zero-allocation in-place wire silence writer for the `-19` real-time audio thread.
///
/// Writes format-aware digital silence directly into `dst` with ZERO heap allocations:
/// - PCM (`Pcm16Le` / `Pcm24PackedLe` / `Pcm32Le`): pure `0x00` bytes.
/// - Native DSD (`DsdNativeUac32`): pure `0x69` (`DSD_SILENCE_MSB`) bytes (zero DC).
/// - DoP (`Dop24PackedLe` / `Dop32Le`): `0x69` DSD silence payload with continuously alternating
///   `0x05` / `0xFA` wire-frame markers starting from `odd_dop_frame`, returning the next
///   `odd_dop_frame` parity state.
#[inline]
pub fn fill_wire_silence_in_place(
    dst: &mut [u8],
    format: OutputSampleFormat,
    bytes_per_frame: usize,
    odd_dop_frame: bool,
) -> bool {
    if dst.is_empty() {
        return odd_dop_frame;
    }
    match format {
        OutputSampleFormat::Pcm16Le
        | OutputSampleFormat::Pcm24PackedLe
        | OutputSampleFormat::Pcm32Le => {
            dst.fill(0x00);
            false
        }
        OutputSampleFormat::DsdNativeUac32 => {
            dst.fill(DSD_SILENCE_MSB);
            false
        }
        OutputSampleFormat::Dop24PackedLe => {
            let stride = bytes_per_frame.max(3);
            let mut is_odd = odd_dop_frame;
            let mut pos = 0usize;
            while pos + stride <= dst.len() {
                let marker = if is_odd {
                    DOP_MARKER_ODD
                } else {
                    DOP_MARKER_EVEN
                };
                is_odd = !is_odd;
                let frame_slice = &mut dst[pos..pos + stride];
                let mut ch_off = 0usize;
                while ch_off + 3 <= frame_slice.len() {
                    frame_slice[ch_off] = DSD_SILENCE_MSB;
                    frame_slice[ch_off + 1] = DSD_SILENCE_MSB;
                    frame_slice[ch_off + 2] = marker;
                    ch_off += 3;
                }
                if ch_off < frame_slice.len() {
                    frame_slice[ch_off..].fill(DSD_SILENCE_MSB);
                }
                pos += stride;
            }
            if pos < dst.len() {
                dst[pos..].fill(DSD_SILENCE_MSB);
            }
            is_odd
        }
        OutputSampleFormat::Dop32Le => {
            let stride = bytes_per_frame.max(4);
            let mut is_odd = odd_dop_frame;
            let mut pos = 0usize;
            while pos + stride <= dst.len() {
                let marker = if is_odd {
                    DOP_MARKER_ODD
                } else {
                    DOP_MARKER_EVEN
                };
                is_odd = !is_odd;
                let frame_slice = &mut dst[pos..pos + stride];
                let mut ch_off = 0usize;
                while ch_off + 4 <= frame_slice.len() {
                    frame_slice[ch_off] = 0x00;
                    frame_slice[ch_off + 1] = DSD_SILENCE_MSB;
                    frame_slice[ch_off + 2] = DSD_SILENCE_MSB;
                    frame_slice[ch_off + 3] = marker;
                    ch_off += 4;
                }
                if ch_off < frame_slice.len() {
                    frame_slice[ch_off..].fill(DSD_SILENCE_MSB);
                }
                pos += stride;
            }
            if pos < dst.len() {
                dst[pos..].fill(DSD_SILENCE_MSB);
            }
            is_odd
        }
    }
}

/// Resolve the safe DSD->PCM output sample rate while strictly enforcing:
/// - `requested_rate_hz == 0` selects Auto Native Rate.
/// - Minimum `16:1` decimation ratio (`dsd_rate_hz / out_rate >= 16`) so DSD64 NEVER runs at
///   `352_800` / `384_000` (preventing 50-85 kHz SDM noise leakage).
/// - Clock-family matching (`44.1 kHz` vs `48 kHz`):
///   - `DSD64` -> `176_400` / `192_000`
///   - `DSD128` -> `352_800` / `384_000`
///   - `DSD256` -> `352_800` / `384_000` (explicit request supports `705_600` / `768_000` for UAC2)
///   - `DSD512` -> `352_800` / `384_000` (explicit request supports `705_600` / `768_000` for UAC2)
pub fn resolve_auto_dsd_pcm_rate(
    dsd_rate_hz: u32,
    requested_rate_hz: u32,
    hal_supported_rates: &[u32],
) -> u32 {
    const RATES_44K_DESC: [u32; 5] = [705_600, 352_800, 176_400, 88_200, 44_100];
    const RATES_48K_DESC: [u32; 5] = [768_000, 384_000, 192_000, 96_000, 48_000];

    let has_hal_rates = hal_supported_rates.iter().any(|&r| r > 0);
    let is_supported = |rate: u32| -> bool {
        rate > 0 && (!has_hal_rates || hal_supported_rates.contains(&rate))
    };

    if dsd_rate_hz == 0 {
        if requested_rate_hz > 0 && is_supported(requested_rate_hz) {
            return requested_rate_hz;
        }
        return if has_hal_rates {
            RATES_44K_DESC
                .into_iter()
                .chain(RATES_48K_DESC)
                .filter(|&r| r <= 176_400)
                .find(|&r| is_supported(r))
                .or_else(|| hal_supported_rates.iter().copied().filter(|&r| r > 0).min())
                .unwrap_or(176_400)
        } else {
            176_400
        };
    }

    let is_48k_family = dsd_rate_hz % 48_000 == 0 && dsd_rate_hz % 44_100 != 0;
    let (same_family_desc, cross_family_desc) = if is_48k_family {
        (RATES_48K_DESC, RATES_44K_DESC)
    } else {
        (RATES_44K_DESC, RATES_48K_DESC)
    };

    let max_decimated_rate = dsd_rate_hz / MIN_DSD_DECIMATION_RATIO;
    let safe_auto_floor = if is_48k_family { 192_000 } else { 176_400 };
    let default_auto_cap = if dsd_rate_hz >= 5_500_000 {
        if is_48k_family { 384_000 } else { 352_800 }
    } else {
        safe_auto_floor
    }
    .min(max_decimated_rate);

    let pick_from_hal = |cap: u32| -> Option<u32> {
        same_family_desc
            .into_iter()
            .filter(|&r| r <= cap && is_supported(r))
            .next()
            .or_else(|| {
                cross_family_desc
                    .into_iter()
                    .filter(|&r| r <= cap && is_supported(r))
                    .next()
            })
            .or_else(|| {
                hal_supported_rates
                    .iter()
                    .copied()
                    .filter(|&r| r > 0 && r <= cap)
                    .max()
            })
    };

    // Explicit target rate requested (still strictly subject to >= 16:1 decimation limit).
    if requested_rate_hz > 0 {
        let clamped_request = requested_rate_hz.min(max_decimated_rate);
        if clamped_request == 0 {
            return same_family_desc
                .into_iter()
                .rev()
                .find(|&r| dsd_rate_hz >= r && dsd_rate_hz / r >= MIN_DSD_DECIMATION_RATIO)
                .unwrap_or(if is_48k_family { 48_000 } else { 44_100 });
        }
        if is_supported(clamped_request) {
            return clamped_request;
        }
        // If requested_rate_hz was clamped down because it broke >= 16:1, pick the highest
        // supported rate <= max_decimated_rate (matching clock family first).
        if let Some(rate) = pick_from_hal(clamped_request) {
            return rate;
        }
        return clamped_request;
    }

    // Auto Native Rate (`requested_rate_hz == 0`).
    if !has_hal_rates {
        return same_family_desc
            .into_iter()
            .find(|&r| r <= default_auto_cap)
            .unwrap_or(default_auto_cap.max(if is_48k_family { 48_000 } else { 44_100 }));
    }

    // Auto Native Rate (`requested_rate_hz == 0`) stays capped at `default_auto_cap`
    // (352.8 / 384 kHz, subject to >= 16:1 decimation) to avoid overflowing Android AudioOut
    // 384 kHz hardware ceilings (e.g., FiiO M21). Explicit `requested_rate_hz = 705_600 / 768_000`
    // remains supported above for UAC2 DACs.
    if let Some(rate) = pick_from_hal(default_auto_cap) {
        return rate;
    }

    same_family_desc
        .into_iter()
        .find(|&r| r <= default_auto_cap)
        .unwrap_or(default_auto_cap.max(if is_48k_family { 48_000 } else { 44_100 }))
}

/// Generate exact `duration_ms` (typically `45ms` = [`ANTI_POP_SILENCE_MS`]) of digital-zero
/// anti-pop silence frames matching the exact active `OutputSampleFormat` (`Pcm16Le`,
/// `Pcm24PackedLe`, `Pcm32Le`, `Dop24PackedLe`, `Dop32Le`) while preserving DoP `0x05`/`0xFA`
/// wire-frame parity from `start_marker_is_fa`, returning `(bytes, next_marker_is_fa)`.
pub fn build_anti_pop_silence_frames_with_parity(
    sample_rate: u32,
    channels: u16,
    format: OutputSampleFormat,
    duration_ms: u32,
    start_marker_is_fa: bool,
) -> (Vec<u8>, bool) {
    let sr = if sample_rate == 0 { 44_100 } else { sample_rate };
    let ch = if channels == 0 { 2 } else { channels.min(8) };
    let clamped_ms = duration_ms.min(2_000);
    if clamped_ms == 0 {
        return (Vec::new(), start_marker_is_fa);
    }

    let mut num_frames =
        (((sr as u64).saturating_mul(clamped_ms as u64)) / 1_000).max(1) as usize;
    if format.is_dop() && (num_frames & 1) != 0 {
        // Always emit complete `(0x05, 0xFA)` marker pairs so wire parity remains invariant.
        num_frames += 1;
    }

    match format {
        OutputSampleFormat::Dop24PackedLe => build_dop_silence_frames_with_parity(
            ch,
            num_frames,
            start_marker_is_fa,
            DopPackingFormat::Packed24Le,
        ),
        OutputSampleFormat::Dop32Le => build_dop_silence_frames_with_parity(
            ch,
            num_frames,
            start_marker_is_fa,
            DopPackingFormat::Aligned32Le,
        ),
        OutputSampleFormat::DsdNativeUac32 => {
            let total_bytes = num_frames
                .saturating_mul(ch as usize)
                .saturating_mul(format.bytes_per_sample());
            (vec![0x69u8; total_bytes], false)
        }
        OutputSampleFormat::Pcm16Le
        | OutputSampleFormat::Pcm24PackedLe
        | OutputSampleFormat::Pcm32Le => {
            let total_bytes = num_frames
                .saturating_mul(ch as usize)
                .saturating_mul(format.bytes_per_sample());
            (vec![0u8; total_bytes], false)
        }
    }
}

/// Generate exact `duration_ms` (typically `45ms` = [`ANTI_POP_SILENCE_MS`]) of digital-zero
/// anti-pop silence frames matching the exact active `OutputSampleFormat` (`Pcm16Le`,
/// `Pcm24PackedLe`, `Pcm32Le`, `Dop24PackedLe`, `Dop32Le`) for seamless ring-buffer injection.
pub fn build_anti_pop_silence_frames(
    sample_rate: u32,
    channels: u16,
    format: OutputSampleFormat,
    duration_ms: u32,
) -> Vec<u8> {
    build_anti_pop_silence_frames_with_parity(sample_rate, channels, format, duration_ms, false).0
}

/// Generate `dac_lock_delay_ms` (`0..=500ms`) hardware DAC crystal / relay stabilization preamble
/// silence bytes (`0x69` alternating `0x05`/`0xFA` DoP v1.1 silence for DoP, or `0x00` digital-zero
/// bytes for PCM) to prevent first-syllable clipping during hardware clock switching.
///
/// Accepts either `&str` / `String` wire format labels (`"PCM_16_LE"`, `"PCM_24_PACKED_LE"`,
/// `"PCM_32_LE"`, `"DOP_24_PACKED_LE"`, `"DOP_32_LE"`) or `OutputSampleFormat` directly.
pub fn build_dac_lock_silence_bytes<F: AsRef<str>>(
    sample_rate: u32,
    channels: u16,
    wire_format: F,
    is_dop: bool,
    delay_ms: u32,
) -> Vec<u8> {
    build_dac_lock_silence_bytes_with_parity(
        sample_rate,
        channels,
        wire_format,
        is_dop,
        delay_ms,
        false,
    )
    .0
}

/// Parity-tracking variant of [`build_dac_lock_silence_bytes`] returning `(bytes, next_marker_is_fa)`.
pub fn build_dac_lock_silence_bytes_with_parity<F: AsRef<str>>(
    sample_rate: u32,
    channels: u16,
    wire_format: F,
    is_dop: bool,
    delay_ms: u32,
    start_marker_is_fa: bool,
) -> (Vec<u8>, bool) {
    let clamped_ms = delay_ms.min(MAX_DAC_LOCK_DELAY_MS);
    if clamped_ms == 0 {
        return (Vec::new(), start_marker_is_fa);
    }
    let resolved_format = OutputSampleFormat::from_wire_format_str(wire_format.as_ref(), is_dop);
    build_anti_pop_silence_frames_with_parity(
        sample_rate,
        channels,
        resolved_format,
        clamped_ms,
        start_marker_is_fa,
    )
}

/// Generate a standards-compliant 16-bit signed LE PCM RIFF `WAVE` buffer containing pure
/// digital zero (`0x0000`) samples.
pub fn build_silent_wav_bytes(sample_rate: u32, channels: u16, duration_ms: u32) -> Vec<u8> {
    let sr = if sample_rate == 0 { 44_100 } else { sample_rate };
    let ch = if channels == 0 { 2 } else { channels.min(8) };
    let clamped_ms = duration_ms.min(5_000);

    let bits_per_sample: u16 = 16;
    let bytes_per_sample: u16 = 2;
    let block_align: u16 = ch * bytes_per_sample;
    let byte_rate: u32 = sr.saturating_mul(block_align as u32);

    let num_frames: u64 = if clamped_ms == 0 {
        0
    } else {
        ((sr as u64).saturating_mul(clamped_ms as u64) / 1_000).max(1)
    };

    let raw_data_bytes = num_frames.saturating_mul(block_align as u64);
    let max_riff_data = (u32::MAX - 36) as u64;
    let mut data_bytes = raw_data_bytes.min(max_riff_data) as u32;
    let align_u32 = block_align as u32;
    if align_u32 > 0 {
        data_bytes -= data_bytes % align_u32;
    }
    let riff_size: u32 = 36 + data_bytes;

    let mut out = Vec::with_capacity(44 + data_bytes as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&riff_size.to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&ch.to_le_bytes());
    out.extend_from_slice(&sr.to_le_bytes());
    out.extend_from_slice(&byte_rate.to_le_bytes());
    out.extend_from_slice(&block_align.to_le_bytes());
    out.extend_from_slice(&bits_per_sample.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_bytes.to_le_bytes());
    out.resize(44 + data_bytes as usize, 0u8);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn anti_pop_45ms_silence_frames_match_exact_sample_format() {
        // 96 kHz stereo 24-bit packed LE for 45ms = 4320 frames * 6 bytes = 25920 zero bytes
        let pcm = build_anti_pop_silence_frames(
            96_000,
            2,
            OutputSampleFormat::Pcm24PackedLe,
            ANTI_POP_SILENCE_MS,
        );
        assert_eq!(pcm.len(), 4320 * 6);
        assert!(pcm.iter().all(|&b| b == 0));

        // 176.4 kHz stereo DoP 24-bit packed LE for 45ms = 7938 frames * 6 bytes with 0x05/0xFA markers
        let dop = build_anti_pop_silence_frames(
            176_400,
            2,
            OutputSampleFormat::Dop24PackedLe,
            ANTI_POP_SILENCE_MS,
        );
        assert_eq!(dop.len(), 7938 * 6);
        assert_eq!(&dop[0..6], &[0x69, 0x69, 0x05, 0x69, 0x69, 0x05]);
        assert_eq!(&dop[6..12], &[0x69, 0x69, 0xFA, 0x69, 0x69, 0xFA]);
    }

    #[test]
    fn dac_lock_silence_bytes_supports_pcm_and_dop_and_clamps_to_500ms() {
        assert!(build_dac_lock_silence_bytes(176_400, 2, "DOP_24_PACKED_LE", true, 0).is_empty());

        // 150ms @ 96 kHz stereo 32-bit PCM = 14400 frames * 8 bytes = 115200 zero bytes
        let pcm32 = build_dac_lock_silence_bytes(96_000, 2, "PCM_32_LE", false, 150);
        assert_eq!(pcm32.len(), 14_400 * 8);
        assert!(pcm32.iter().all(|&b| b == 0));

        // Clamp > 500ms strictly to 500ms (`44_100 * 500 / 1000 = 22_050` frames * 4 bytes)
        let pcm16_clamped =
            build_dac_lock_silence_bytes(44_100, 2, OutputSampleFormat::Pcm16Le, false, 950);
        assert_eq!(pcm16_clamped.len(), 22_050 * 4);

        // Odd raw frame count in DoP mode (3ms @ 176.4 kHz = 529 -> rounded to 530 even frames)
        // preserves complete `(0x05, 0xFA)` marker pairs so subsequent track frame 0 (`0x05`) never glitches!
        let (dop32, next_is_fa) = build_dac_lock_silence_bytes_with_parity(
            176_400,
            2,
            OutputSampleFormat::Dop32Le,
            true,
            3,
            false,
        );
        assert_eq!(dop32.len(), 530 * 8);
        assert!(!next_is_fa);
        assert_eq!(&dop32[0..8], &[0x00, 0x69, 0x69, 0x05, 0x00, 0x69, 0x69, 0x05]);
        assert_eq!(
            &dop32[dop32.len() - 8..],
            &[0x00, 0x69, 0x69, 0xFA, 0x00, 0x69, 0x69, 0xFA]
        );
    }

    #[test]
    fn hardware_drain_tracker_waits_for_playback_head_before_finalizing() {
        let mut tracker = HardwareDrainTracker::new();
        assert_eq!(tracker.phase(), HardwareDrainPhase::Idle);
        assert_eq!(tracker.reason(), HardwareDrainReason::None);
        assert_eq!(tracker.poll(100, 1_000), HardwareDrainPollResult::Idle);

        // Phase 1: ring emptied on RateSwitch with 12_000 frames still inside AudioTrack.
        tracker.begin(HardwareDrainReason::RateSwitch, 48_000, 60_000, 1_000);
        assert!(tracker.is_active());
        assert!(tracker.is_draining());
        assert!(!tracker.is_ready_to_finalize());
        assert_eq!(tracker.remaining_frames(), 12_000);

        // Idempotent anti-pop tail append adds 4_320 frames once.
        tracker.mark_anti_pop_appended(4_320);
        tracker.mark_anti_pop_appended(4_320);
        assert!(tracker.anti_pop_appended());
        assert_eq!(tracker.target_head_frames(), 64_320);

        // Still draining while playbackHeadPosition lags target.
        assert_eq!(
            tracker.poll(58_000, 1_200),
            HardwareDrainPollResult::Waiting {
                remaining_frames: 6_320
            }
        );
        assert!(tracker.take_completed().is_none());

        // Phase 2: playbackHeadPosition reaches target -> Complete (no timeout).
        assert_eq!(
            tracker.poll(64_320, 1_350),
            HardwareDrainPollResult::Complete {
                reason: HardwareDrainReason::RateSwitch,
                timed_out: false
            }
        );
        assert!(tracker.is_ready_to_finalize());
        assert!(!tracker.is_timed_out());
        assert_eq!(
            tracker.take_completed(),
            Some(HardwareDrainReason::RateSwitch)
        );
        assert_eq!(tracker.phase(), HardwareDrainPhase::Idle);
        assert!(tracker.take_completed().is_none());

        // Watchdog timeout fallback prevents deadlock when playbackHeadPosition stalls on EOS.
        tracker.begin_with_timeout(HardwareDrainReason::StreamEos, 10_000, 20_000, 2_000, 250);
        assert_eq!(
            tracker.poll(10_000, 2_249),
            HardwareDrainPollResult::Waiting {
                remaining_frames: 10_000
            }
        );
        assert_eq!(
            tracker.poll(10_000, 2_250),
            HardwareDrainPollResult::Complete {
                reason: HardwareDrainReason::StreamEos,
                timed_out: true
            }
        );
        assert!(tracker.is_timed_out());
        assert_eq!(
            tracker.take_completed(),
            Some(HardwareDrainReason::StreamEos)
        );

        // Passing None resets immediately.
        tracker.begin(HardwareDrainReason::RateSwitch, 10, 20, 3_000);
        tracker.begin(HardwareDrainReason::None, 0, 0, 3_000);
        assert_eq!(tracker.phase(), HardwareDrainPhase::Idle);
        assert_eq!(tracker.reason(), HardwareDrainReason::None);
    }

    #[test]
    fn wire_silence_bytes_respect_pcm_dop_and_native_dsd_formats() {
        // PCM -> pure 0x00 bytes
        let (pcm, pcm_odd) = build_wire_silence_bytes("pcm_24_packed_le", 4, 6, true);
        assert_eq!(pcm.len(), 24);
        assert!(pcm.iter().all(|&b| b == 0x00));
        assert!(!pcm_odd);

        // Native DSD -> pure 0x69 bytes (never 0x00 DC blast)
        let (dsd1, dsd1_odd) = build_wire_silence_bytes("dsd_native", 4, 8, true);
        assert_eq!(dsd1.len(), 32);
        assert!(dsd1.iter().all(|&b| b == 0x69));
        assert!(!dsd1_odd);

        let (dsd2, dsd2_odd) = build_wire_silence_bytes("native_dsd", 2, 8, false);
        assert_eq!(dsd2.len(), 16);
        assert!(dsd2.iter().all(|&b| b == 0x69));
        assert!(!dsd2_odd);

        // DoP 24-bit stereo (6 B/frame), odd frame count flips parity cleanly
        let (dop24, next_odd) = build_wire_silence_bytes("dop", 3, 6, false);
        assert_eq!(dop24.len(), 18);
        assert!(next_odd);
        assert_eq!(&dop24[0..6], &[0x69, 0x69, 0x05, 0x69, 0x69, 0x05]);
        assert_eq!(&dop24[6..12], &[0x69, 0x69, 0xFA, 0x69, 0x69, 0xFA]);
        assert_eq!(&dop24[12..18], &[0x69, 0x69, 0x05, 0x69, 0x69, 0x05]);

        // Continuation with returned odd parity starts with 0xFA (no duplicate 0x05)
        let (dop24_cont, next_odd2) = build_wire_silence_bytes("dop", 1, 6, next_odd);
        assert!(!next_odd2);
        assert_eq!(&dop24_cont[0..6], &[0x69, 0x69, 0xFA, 0x69, 0x69, 0xFA]);

        // DoP 32-bit stereo (8 B/frame)
        let (dop32, next_odd32) = build_wire_silence_bytes("dop_32_le", 2, 8, true);
        assert!(next_odd32);
        assert_eq!(&dop32[0..8], &[0x00, 0x69, 0x69, 0xFA, 0x00, 0x69, 0x69, 0xFA]);
        assert_eq!(&dop32[8..16], &[0x00, 0x69, 0x69, 0x05, 0x00, 0x69, 0x69, 0x05]);

        // Zero frames preserves parity
        let (empty, kept_odd) = build_wire_silence_bytes("dop", 0, 6, true);
        assert!(empty.is_empty());
        assert!(kept_odd);
    }

    #[test]
    fn resolve_auto_dsd_pcm_rate_enforces_16x_decimation_and_clock_family() {
        // Auto native with empty HAL
        assert_eq!(resolve_auto_dsd_pcm_rate(2_822_400, 0, &[]), 176_400);
        assert_eq!(resolve_auto_dsd_pcm_rate(3_072_000, 0, &[]), 192_000);
        assert_eq!(resolve_auto_dsd_pcm_rate(5_644_800, 0, &[]), 352_800);
        assert_eq!(resolve_auto_dsd_pcm_rate(6_144_000, 0, &[]), 384_000);
        assert_eq!(resolve_auto_dsd_pcm_rate(11_289_600, 0, &[]), 352_800);
        assert_eq!(resolve_auto_dsd_pcm_rate(12_288_000, 0, &[]), 384_000);
        assert_eq!(resolve_auto_dsd_pcm_rate(22_579_200, 0, &[]), 352_800);
        assert_eq!(resolve_auto_dsd_pcm_rate(24_576_000, 0, &[]), 384_000);

        // DSD256 / DSD512 Auto(0) stay capped at 352.8k / 384k even when HAL advertises 705.6k / 768k
        let hal_705 = [44_100, 88_200, 176_400, 352_800, 705_600];
        let hal_352 = [44_100, 88_200, 176_400, 352_800];
        let hal_768 = [48_000, 96_000, 192_000, 384_000, 768_000];
        assert_eq!(resolve_auto_dsd_pcm_rate(11_289_600, 0, &hal_705), 352_800);
        assert_eq!(resolve_auto_dsd_pcm_rate(11_289_600, 0, &hal_352), 352_800);
        assert_eq!(resolve_auto_dsd_pcm_rate(22_579_200, 0, &hal_705), 352_800);
        assert_eq!(resolve_auto_dsd_pcm_rate(12_288_000, 0, &hal_768), 384_000);
        assert_eq!(resolve_auto_dsd_pcm_rate(24_576_000, 0, &hal_768), 384_000);

        // Strict >= 16:1 decimation: DSD64 MUST NEVER run at 352_800 or 384_000
        assert_eq!(resolve_auto_dsd_pcm_rate(2_822_400, 352_800, &[]), 176_400);
        assert_eq!(
            resolve_auto_dsd_pcm_rate(2_822_400, 384_000, &hal_352),
            176_400
        );
        // When HAL only has 48k-family rates, 192_000 violates 2_822_400 / 192_000 = 14 < 16
        assert_eq!(
            resolve_auto_dsd_pcm_rate(2_822_400, 384_000, &[48_000, 96_000, 192_000, 384_000]),
            96_000
        );
        assert_eq!(
            resolve_auto_dsd_pcm_rate(3_072_000, 384_000, &[48_000, 96_000, 192_000, 384_000]),
            192_000
        );

        // Explicit safe request honored if supported, otherwise stepped down within same family
        assert_eq!(resolve_auto_dsd_pcm_rate(2_822_400, 88_200, &hal_352), 88_200);
        assert_eq!(
            resolve_auto_dsd_pcm_rate(11_289_600, 705_600, &hal_352),
            352_800
        );
        assert_eq!(
            resolve_auto_dsd_pcm_rate(11_289_600, 705_600, &hal_705),
            705_600
        );
    }
}
