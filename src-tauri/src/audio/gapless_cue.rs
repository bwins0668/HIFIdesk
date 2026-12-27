//! Pure Master Gapless Playback, Red Book CUE Pre-Gap Continuity,
//! Graceful Stop State Machine, Adaptive Boundary Polling, and Hardware Anti-Pop Helpers.
//!
//! Zero DSP, zero EQ, zero resampling: every helper in this module exists strictly to keep
//! PCM / Red Book CD / WASAPI Exclusive DAC clocks locked and artifact-free.

use std::path::Path;
use std::time::Duration;

use crate::models::LocalTrack;

/// Canonical graceful stop mode identifiers (camelCase wire format shared with frontend IPC).
pub const GRACEFUL_STOP_OFF: &str = "off";
pub const GRACEFUL_STOP_AFTER_TRACK: &str = "afterTrack";
pub const GRACEFUL_STOP_AFTER_ALBUM: &str = "afterAlbum";
pub const GRACEFUL_STOP_TIMER_15: &str = "timer15";
pub const GRACEFUL_STOP_TIMER_30: &str = "timer30";
pub const GRACEFUL_STOP_TIMER_60: &str = "timer60";
pub const GRACEFUL_STOP_TIMER_90: &str = "timer90";

/// Duration constants for sleep-timer graceful stop modes (in seconds).
pub const TIMER_15_SECS: i64 = 900;
pub const TIMER_30_SECS: i64 = 1_800;
pub const TIMER_60_SECS: i64 = 3_600;
pub const TIMER_90_SECS: i64 = 5_400;

/// Lower tolerance for sequential same-file CUE track handoff (`next_start - current_end`), in seconds.
pub const CUE_SEAMLESS_MIN_DELTA_SECS: f64 = -0.25;
/// Maximum Red Book `INDEX 00 -> INDEX 01` pre-gap or live hall applause duration that plays
/// continuously without issuing `seek_absolute`, in seconds.
pub const CUE_SEAMLESS_MAX_PREGAP_SECS: f64 = 12.0;
/// Maximum playback position overshoot beyond `next_track.start_secs` before a corrective seek is issued.
pub const CUE_SEAMLESS_MAX_OVERSHOOT_SECS: f64 = 0.5;

/// Normal background poll loop sleep interval (milliseconds).
pub const DEFAULT_POLL_INTERVAL_MS: u64 = 250;
/// High-precision poll loop sleep interval near a virtual `.cue` track boundary (milliseconds).
pub const CUE_PRECISION_POLL_INTERVAL_MS: u64 = 15;
/// Remaining time window before a `.cue` track's `end_secs` that engages sub-15ms polling (seconds).
pub const CUE_PRECISION_WINDOW_SECS: f64 = 0.50;

/// Normalize any incoming graceful stop mode string into one of the seven canonical wire values:
/// `"off"`, `"afterTrack"`, `"afterAlbum"`, `"timer15"`, `"timer30"`, `"timer60"`, or `"timer90"`.
pub fn normalize_graceful_stop_mode(mode: &str) -> &'static str {
    match mode.trim().to_ascii_lowercase().as_str() {
        "aftertrack" | "after_track" | "after-track" => GRACEFUL_STOP_AFTER_TRACK,
        "afteralbum" | "after_album" | "after-album" => GRACEFUL_STOP_AFTER_ALBUM,
        "timer15" | "timer_15" | "timer-15" => GRACEFUL_STOP_TIMER_15,
        "timer30" | "timer_30" | "timer-30" => GRACEFUL_STOP_TIMER_30,
        "timer60" | "timer_60" | "timer-60" => GRACEFUL_STOP_TIMER_60,
        "timer90" | "timer_90" | "timer-90" => GRACEFUL_STOP_TIMER_90,
        _ => GRACEFUL_STOP_OFF,
    }
}

/// Graceful stop and sleep-timer state machine.
///
/// By default (`wait_for_track_end = true`), timer modes let the active musical phrase finish its
/// final note before halting playback. When `wait_for_track_end = false`, timer modes trigger an
/// immediate anti-pop stop once `now_unix >= target_at`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GracefulStopState {
    mode: &'static str,
    target_at: Option<i64>,
    wait_for_track_end: bool,
}

impl Default for GracefulStopState {
    fn default() -> Self {
        Self {
            mode: GRACEFUL_STOP_OFF,
            target_at: None,
            wait_for_track_end: true,
        }
    }
}

impl GracefulStopState {
    /// Create a new graceful stop state initialized to `"off"` with `wait_for_track_end = true`.
    pub fn new() -> Self {
        Self::default()
    }

    /// Update the graceful stop mode using the current Unix timestamp (seconds) to anchor
    /// timer deadlines (`timer15` = `+900s`, `timer30` = `+1800s`, `timer60` = `+3600s`,
    /// `timer90` = `+5400s`), preserving `wait_for_track_end`.
    pub fn set_mode(&mut self, mode: &str, now_unix: i64) {
        self.set_mode_with_options(mode, None, now_unix);
    }

    /// Update graceful stop mode and optional `wait_for_track_end` preference.
    pub fn set_mode_with_options(
        &mut self,
        mode: &str,
        wait_for_track_end: Option<bool>,
        now_unix: i64,
    ) {
        let normalized = normalize_graceful_stop_mode(mode);
        self.mode = normalized;
        self.target_at = match normalized {
            GRACEFUL_STOP_TIMER_15 => Some(now_unix.saturating_add(TIMER_15_SECS)),
            GRACEFUL_STOP_TIMER_30 => Some(now_unix.saturating_add(TIMER_30_SECS)),
            GRACEFUL_STOP_TIMER_60 => Some(now_unix.saturating_add(TIMER_60_SECS)),
            GRACEFUL_STOP_TIMER_90 => Some(now_unix.saturating_add(TIMER_90_SECS)),
            _ => None,
        };
        if let Some(wait) = wait_for_track_end {
            self.wait_for_track_end = wait;
        }
    }

    /// Return the normalized active graceful stop mode string.
    pub fn mode(&self) -> &str {
        self.mode
    }

    /// Return the Unix deadline timestamp (seconds) when a timer mode is armed.
    pub fn target_at(&self) -> Option<i64> {
        self.target_at
    }

    /// Return whether timer stop modes wait for the active track to finish before halting.
    pub fn wait_for_track_end(&self) -> bool {
        self.wait_for_track_end
    }

    /// Returns `true` when the active mode is one of the sleep-timer modes (`timer15/30/60/90`).
    pub fn is_timer_mode(&self) -> bool {
        matches!(
            self.mode,
            GRACEFUL_STOP_TIMER_15
                | GRACEFUL_STOP_TIMER_30
                | GRACEFUL_STOP_TIMER_60
                | GRACEFUL_STOP_TIMER_90
        )
    }

    /// Returns `true` when any graceful stop mode other than `"off"` is armed.
    pub fn is_active(&self) -> bool {
        self.mode != GRACEFUL_STOP_OFF
    }

    /// Returns `true` ONLY when `!wait_for_track_end` and a sleep-timer deadline has expired
    /// (`now_unix >= target_at`), signaling the poller to execute an immediate anti-pop stop.
    pub fn should_stop_immediately(&self, now_unix: i64) -> bool {
        !self.wait_for_track_end
            && self.is_timer_mode()
            && self.target_at.is_some_and(|deadline| now_unix >= deadline)
    }

    /// Returns `true` when a sleep-timer deadline is already reached OR will expire before the
    /// active track's remaining duration elapses, inhibiting gapless pre-append of the next track.
    pub fn will_expire_before_track_end(&self, remaining_track_secs: f64, now_unix: i64) -> bool {
        if !self.is_timer_mode() {
            return false;
        }
        let Some(deadline) = self.target_at else {
            return false;
        };
        if now_unix >= deadline {
            return true;
        }
        if !remaining_track_secs.is_finite() || remaining_track_secs <= 0.0 {
            return false;
        }
        let clamped_remaining = remaining_track_secs.min(86_400.0 * 365.0).ceil() as i64;
        now_unix.saturating_add(clamped_remaining) >= deadline
    }

    /// Evaluate whether playback should stop cleanly when `current` finishes its final note.
    ///
    /// - `"off"`: never stops automatically.
    /// - `"afterTrack"`: always stops at the end of `current`.
    /// - `"afterAlbum"`: stops when wrapping back to queue start (`wrapped == true`), when there
    ///   is no `next` track, or when `next.album_id != current.album_id`.
    /// - `"timer15"` / `"timer30"` / `"timer60"` / `"timer90"`: stops once `now_unix >= target_at`.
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
            | GRACEFUL_STOP_TIMER_60
            | GRACEFUL_STOP_TIMER_90 => {
                self.target_at.is_some_and(|deadline| now_unix >= deadline)
            }
            _ => false,
        }
    }

    /// Reset graceful stop state back to `"off"` and clear any armed timer deadline.
    pub fn clear(&mut self) {
        self.mode = GRACEFUL_STOP_OFF;
        self.target_at = None;
        self.wait_for_track_end = true;
    }
}

/// Detect whether a `LocalTrack` represents a 1-bit DSD stream (`.dsf`, `.dff`, or `DSD*` format).
pub fn is_dsd_track(track: &LocalTrack) -> bool {
    let upper = track.format.trim().to_ascii_uppercase();
    if upper.starts_with("DSD") || upper == "DSF" || upper == "DFF" {
        return true;
    }
    if track.bit_depth == 1 && track.sample_rate >= 2_822_400 {
        return true;
    }
    Path::new(&track.file_path)
        .extension()
        .and_then(|e| e.to_str())
        .map(|ext| ext.eq_ignore_ascii_case("dsf") || ext.eq_ignore_ascii_case("dff"))
        .unwrap_or(false)
}

/// Determine whether `next` can be appended directly to `libmpv` (`loadfile <next> append` with
/// `gapless-audio=weak`) for 0-sample-gap continuous PCM playback without releasing or re-locking
/// the WASAPI Exclusive USB DAC clock.
///
/// Returns `true` ONLY when ALL conditions hold:
/// - `loop_mode == "list"` (not `"one"` or `"shuffle"`)
/// - Graceful stop will NOT halt after `current` and any armed sleep timer will NOT expire before
///   `current` finishes (`!graceful_stop.will_expire_before_track_end(...)`)
/// - Neither track is a virtual `.cue` track (`cue_path.is_none()`)
/// - Neither track is unmaterialized (`!file_path.starts_with("dap-pending://")` and `next` exists on disk)
/// - Neither track is DSD (`!is_dsd_track(current) && !is_dsd_track(next)`)
/// - Both tracks share matching non-zero `sample_rate`, matching non-zero `channels`, and matching `bit_depth`
pub fn can_append_gapless_next(
    current: &LocalTrack,
    next: &LocalTrack,
    loop_mode: &str,
    graceful_stop: &GracefulStopState,
    now_unix: i64,
) -> bool {
    can_append_gapless_next_with_remaining(
        current,
        next,
        loop_mode,
        graceful_stop,
        current.duration_secs,
        now_unix,
    )
}

/// Variant of [`can_append_gapless_next`] taking the live remaining seconds of `current` so
/// mid-track sleep-timer expiration accurately inhibits gapless lookahead pre-append.
pub fn can_append_gapless_next_with_remaining(
    current: &LocalTrack,
    next: &LocalTrack,
    loop_mode: &str,
    graceful_stop: &GracefulStopState,
    remaining_track_secs: f64,
    now_unix: i64,
) -> bool {
    if loop_mode != "list" {
        return false;
    }
    if graceful_stop.should_stop_at_track_end(current, Some(next), false, now_unix) {
        return false;
    }
    if graceful_stop.will_expire_before_track_end(remaining_track_secs, now_unix) {
        return false;
    }
    if current.cue_path.is_some() || next.cue_path.is_some() {
        return false;
    }
    let cur_path = current.file_path.trim();
    let next_path = next.file_path.trim();
    if cur_path.is_empty()
        || next_path.is_empty()
        || cur_path.starts_with("dap-pending://")
        || next_path.starts_with("dap-pending://")
    {
        return false;
    }
    if !Path::new(next_path).is_file() {
        return false;
    }
    if is_dsd_track(current) || is_dsd_track(next) {
        return false;
    }
    if current.sample_rate == 0
        || current.sample_rate != next.sample_rate
        || current.channels == 0
        || current.channels != next.channels
        || current.bit_depth != next.bit_depth
    {
        return false;
    }
    true
}

/// Deterministic action planned when a virtual `.cue` track reaches its boundary (`end_secs`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum CueBoundaryDecision {
    /// No transition possible (e.g. empty queue).
    None,
    /// Stop playback cleanly at the track boundary (honoring `GracefulStopState`).
    StopGracefully,
    /// Single-track loop: seek back to the start of the current `.cue` track.
    RepeatCurrentSeek(f64),
    /// Red Book CD continuous laser playback across sequential tracks / `INDEX 00 -> INDEX 01`
    /// pre-gap (or live hall applause up to 12 seconds): update metadata only, NEVER seek!
    SeamlessContinueNoSeek { next_index: usize },
    /// Non-adjacent or backwards jump within the same underlying image file: seek to `seek_secs`.
    SameFileSeek { next_index: usize, seek_secs: f64 },
    /// Transition to a track backed by a different underlying audio file.
    LoadDifferentIndex { next_index: usize },
}

fn normalize_audio_file_key(raw: &str) -> String {
    let trimmed = raw.trim();
    let stripped = trimmed.strip_prefix(r"\\?\").unwrap_or(trimmed);
    stripped.replace('\\', "/").to_lowercase()
}

fn same_backing_audio_file(a: &str, b: &str) -> bool {
    let ka = normalize_audio_file_key(a);
    !ka.is_empty() && ka == normalize_audio_file_key(b)
}

/// Plan the exact transition at a virtual `.cue` track boundary.
///
/// Fixes the Red Book pre-gap seek bug where `INDEX 00 -> INDEX 01` gaps (`> 0.25s`) previously
/// triggered `seek_absolute` and clipped inter-track decay or live concert applause. Whenever
/// `next_track` shares the same audio file (case-insensitive) and
/// `delta = next_track.start_secs - current_end` satisfies
/// `-0.25 <= delta <= 12.0` with `next_track.start_secs >= mpv_pos - 0.5`, playback continues
/// uninterrupted with `CueBoundaryDecision::SeamlessContinueNoSeek`.
#[allow(clippy::too_many_arguments)]
pub fn plan_cue_transition(
    queue: &[LocalTrack],
    current_index: usize,
    current: &LocalTrack,
    mpv_pos: f64,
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
                .filter(|&idx| idx < len && idx != current_index)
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

    if same_backing_audio_file(&current.file_path, &next_track.file_path) {
        let next_start = if next_track.start_secs.is_finite() {
            next_track.start_secs.max(0.0)
        } else {
            0.0
        };
        let delta = next_start - current_end;
        let is_continuous_redbook = next_index != current_index
            && delta.is_finite()
            && mpv_pos.is_finite()
            && (CUE_SEAMLESS_MIN_DELTA_SECS..=CUE_SEAMLESS_MAX_PREGAP_SECS).contains(&delta)
            && next_start >= mpv_pos - CUE_SEAMLESS_MAX_OVERSHOOT_SECS;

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

/// Compute the adaptive background poll sleep interval.
///
/// Returns `250ms` during normal playback or idle/paused states, and switches to `15ms` ONLY when
/// actively playing a virtual `.cue` track with a known `end_secs` whose remaining time
/// `end_secs - mpv_pos` falls within `0.0..=0.50` seconds for sub-15ms boundary accuracy.
pub fn compute_adaptive_poll_sleep(
    is_playing: bool,
    current: Option<&LocalTrack>,
    mpv_pos: Option<f64>,
) -> Duration {
    if !is_playing {
        return Duration::from_millis(DEFAULT_POLL_INTERVAL_MS);
    }
    let Some(track) = current else {
        return Duration::from_millis(DEFAULT_POLL_INTERVAL_MS);
    };
    if track.cue_path.is_none() {
        return Duration::from_millis(DEFAULT_POLL_INTERVAL_MS);
    }
    let (Some(end_secs), Some(pos)) = (track.end_secs, mpv_pos) else {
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

/// Determine whether a digital-zero hardware drain should run before switching output streams
/// to suppress relay/DAC click-pop artifacts on PCM<->DSD or sample-rate clock changes.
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

/// Generate a standards-compliant 16-bit signed little-endian PCM RIFF `WAVE` buffer containing
/// pure digital zero (`0x0000`) samples for clean zero-crossing hardware drain.
pub fn build_silent_wav_bytes(sample_rate: u32, channels: u16, duration_ms: u32) -> Vec<u8> {
    let sr = if sample_rate == 0 {
        44_100
    } else {
        sample_rate
    };
    let ch = if channels == 0 { 2 } else { channels.min(8) };
    let clamped_ms = duration_ms.min(5_000);

    let bits_per_sample: u16 = 16;
    let bytes_per_sample: u16 = bits_per_sample / 8;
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
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM integer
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

    fn make_track(
        id: &str,
        album_id: &str,
        file_path: &str,
        format: &str,
        sample_rate: u32,
        bit_depth: u16,
        channels: u16,
    ) -> LocalTrack {
        LocalTrack {
            id: id.to_string(),
            album_id: album_id.to_string(),
            disc_no: 1,
            track_no: 1,
            title: format!("Track {id}"),
            artist: "Test Artist".to_string(),
            file_path: file_path.to_string(),
            cue_path: None,
            start_secs: 0.0,
            end_secs: None,
            duration_secs: 240.0,
            format: format.to_string(),
            sample_rate,
            bit_depth,
            channels,
            bitrate_kbps: 2_304,
            is_favorite: false,
            cover_path: None,
            ..Default::default()
        }
    }

    fn make_cue_track(
        id: &str,
        album_id: &str,
        file_path: &str,
        start_secs: f64,
        end_secs: Option<f64>,
    ) -> LocalTrack {
        let mut t = make_track(id, album_id, file_path, "FLAC", 44_100, 16, 2);
        t.cue_path = Some(r"D:\Rip\CDImage.cue".to_string());
        t.start_secs = start_secs;
        t.end_secs = end_secs;
        t.duration_secs = end_secs.map(|e| (e - start_secs).max(0.0)).unwrap_or(200.0);
        t
    }

    #[test]
    fn test_normalize_graceful_stop_mode() {
        assert_eq!(normalize_graceful_stop_mode("off"), "off");
        assert_eq!(normalize_graceful_stop_mode("  "), "off");
        assert_eq!(normalize_graceful_stop_mode("unknown"), "off");
        assert_eq!(normalize_graceful_stop_mode("afterTrack"), "afterTrack");
        assert_eq!(normalize_graceful_stop_mode("after_track"), "afterTrack");
        assert_eq!(normalize_graceful_stop_mode("AFTER-TRACK"), "afterTrack");
        assert_eq!(normalize_graceful_stop_mode("afterAlbum"), "afterAlbum");
        assert_eq!(normalize_graceful_stop_mode("after_album"), "afterAlbum");
        assert_eq!(normalize_graceful_stop_mode("timer15"), "timer15");
        assert_eq!(normalize_graceful_stop_mode("TIMER_15"), "timer15");
        assert_eq!(normalize_graceful_stop_mode("timer-15"), "timer15");
        assert_eq!(normalize_graceful_stop_mode("timer30"), "timer30");
        assert_eq!(normalize_graceful_stop_mode("TIMER_30"), "timer30");
        assert_eq!(normalize_graceful_stop_mode("timer60"), "timer60");
        assert_eq!(normalize_graceful_stop_mode("timer-60"), "timer60");
        assert_eq!(normalize_graceful_stop_mode("timer90"), "timer90");
        assert_eq!(normalize_graceful_stop_mode("TIMER_90"), "timer90");
        assert_eq!(normalize_graceful_stop_mode("timer-90"), "timer90");
    }

    #[test]
    fn test_graceful_stop_state_machine_modes_and_clear() {
        let t1 = make_track("t1", "alb-a", "a1.flac", "FLAC", 96_000, 24, 2);
        let t2_same = make_track("t2", "alb-a", "a2.flac", "FLAC", 96_000, 24, 2);
        let t3_other = make_track("t3", "alb-b", "b1.flac", "FLAC", 96_000, 24, 2);

        let mut gs = GracefulStopState::default();
        assert_eq!(gs.mode(), "off");
        assert_eq!(gs.target_at(), None);
        assert!(!gs.is_active());
        assert!(!gs.should_stop_at_track_end(&t1, Some(&t2_same), false, 1_000));
        assert!(!gs.should_stop_at_track_end(&t1, None, true, 1_000));

        // afterTrack stops unconditionally at track end
        gs.set_mode("afterTrack", 1_000);
        assert_eq!(gs.mode(), "afterTrack");
        assert_eq!(gs.target_at(), None);
        assert!(gs.is_active());
        assert!(gs.should_stop_at_track_end(&t1, Some(&t2_same), false, 1_000));

        // afterAlbum continues within same album, stops on album change, None, or wraparound
        gs.set_mode("afterAlbum", 1_000);
        assert_eq!(gs.mode(), "afterAlbum");
        assert_eq!(gs.target_at(), None);
        assert!(!gs.should_stop_at_track_end(&t1, Some(&t2_same), false, 1_000));
        assert!(gs.should_stop_at_track_end(&t1, Some(&t3_other), false, 1_000));
        assert!(gs.should_stop_at_track_end(&t1, None, false, 1_000));
        assert!(gs.should_stop_at_track_end(&t1, Some(&t2_same), true, 1_000));

        // timer30 (+1800s): waits until now >= target_at at track end
        gs.set_mode("timer30", 10_000);
        assert_eq!(gs.mode(), "timer30");
        assert_eq!(gs.target_at(), Some(11_800));
        assert!(!gs.should_stop_at_track_end(&t1, Some(&t2_same), false, 11_799));
        assert!(gs.should_stop_at_track_end(&t1, Some(&t2_same), false, 11_800));
        assert!(gs.should_stop_at_track_end(&t1, Some(&t2_same), false, 12_500));

        // timer60 (+3600s)
        gs.set_mode("timer60", 20_000);
        assert_eq!(gs.mode(), "timer60");
        assert_eq!(gs.target_at(), Some(23_600));
        assert!(!gs.should_stop_at_track_end(&t1, Some(&t2_same), false, 23_599));
        assert!(gs.should_stop_at_track_end(&t1, Some(&t2_same), false, 23_600));

        // clear resets to off
        gs.clear();
        assert_eq!(gs.mode(), "off");
        assert_eq!(gs.target_at(), None);
        assert!(!gs.is_active());
    }

    #[test]
    fn test_can_append_gapless_next_strict_conditions() {
        let dir = tempfile::tempdir().expect("create temp dir");
        let cur_file = dir.path().join("01.flac");
        let next_file = dir.path().join("02.flac");
        let dsf_file = dir.path().join("03.dsf");
        std::fs::write(&cur_file, b"flac-1").expect("write cur flac");
        std::fs::write(&next_file, b"flac-2").expect("write next flac");
        std::fs::write(&dsf_file, b"dsf-3").expect("write next dsf");

        let cur_path = cur_file.to_string_lossy().to_string();
        let next_path = next_file.to_string_lossy().to_string();
        let dsf_path = dsf_file.to_string_lossy().to_string();

        let cur = make_track("t1", "alb-1", &cur_path, "FLAC", 96_000, 24, 2);
        let next = make_track("t2", "alb-1", &next_path, "FLAC", 96_000, 24, 2);
        let mut gs = GracefulStopState::default();

        // Happy path: matching 24/96/2ch PCM FLAC in list mode with materialized next file
        assert!(can_append_gapless_next(&cur, &next, "list", &gs, 1_000));

        // Loop mode restrictions
        assert!(!can_append_gapless_next(&cur, &next, "one", &gs, 1_000));
        assert!(!can_append_gapless_next(&cur, &next, "shuffle", &gs, 1_000));

        // Graceful stop restrictions
        gs.set_mode("afterTrack", 1_000);
        assert!(!can_append_gapless_next(&cur, &next, "list", &gs, 1_000));

        gs.set_mode("afterAlbum", 1_000);
        assert!(can_append_gapless_next(&cur, &next, "list", &gs, 1_000));
        let mut next_other_album = next.clone();
        next_other_album.album_id = "alb-2".to_string();
        assert!(!can_append_gapless_next(
            &cur,
            &next_other_album,
            "list",
            &gs,
            1_000
        ));

        gs.set_mode("timer30", 1_000);
        // `cur.duration_secs == 240.0`: ends at `2_559 + 240 = 2_799 < 2_800` -> allowed
        assert!(can_append_gapless_next(&cur, &next, "list", &gs, 2_559));
        // At `now = 2_560`..`2_799`, timer will expire before track finishes -> inhibited!
        assert!(!can_append_gapless_next(&cur, &next, "list", &gs, 2_560));
        assert!(!can_append_gapless_next(&cur, &next, "list", &gs, 2_799));
        assert!(!can_append_gapless_next(&cur, &next, "list", &gs, 2_800));
        // With explicit short remaining time (`10s` left at `now = 2_700`), still allowed
        assert!(can_append_gapless_next_with_remaining(
            &cur, &next, "list", &gs, 10.0, 2_700
        ));
        assert!(!can_append_gapless_next_with_remaining(
            &cur, &next, "list", &gs, 100.0, 2_700
        ));
        gs.clear();

        // Virtual CUE tracks must not use append gapless
        let mut cur_cue = cur.clone();
        cur_cue.cue_path = Some("album.cue".to_string());
        assert!(!can_append_gapless_next(&cur_cue, &next, "list", &gs, 1_000));
        let mut next_cue = next.clone();
        next_cue.cue_path = Some("album.cue".to_string());
        assert!(!can_append_gapless_next(&cur, &next_cue, "list", &gs, 1_000));

        // Unmaterialized DAP or nonexistent files must not append
        let mut cur_pending = cur.clone();
        cur_pending.file_path = "dap-pending://dev1/obj1".to_string();
        assert!(!can_append_gapless_next(
            &cur_pending,
            &next,
            "list",
            &gs,
            1_000
        ));
        let mut next_pending = next.clone();
        next_pending.file_path = "dap-pending://dev1/obj2".to_string();
        assert!(!can_append_gapless_next(
            &cur,
            &next_pending,
            "list",
            &gs,
            1_000
        ));
        let mut next_missing = next.clone();
        next_missing.file_path = r"Z:\definitely_nonexistent_hiresdesk_file_98765.flac".to_string();
        assert!(!can_append_gapless_next(
            &cur,
            &next_missing,
            "list",
            &gs,
            1_000
        ));

        // DSD tracks must not append (detected by format or extension)
        let mut next_dsd = next.clone();
        next_dsd.format = "DSD64".to_string();
        assert!(!can_append_gapless_next(
            &cur,
            &next_dsd,
            "list",
            &gs,
            1_000
        ));
        let mut next_dsf_ext = next.clone();
        next_dsf_ext.format = "AUDIO".to_string();
        next_dsf_ext.file_path = dsf_path;
        assert!(!can_append_gapless_next(
            &cur,
            &next_dsf_ext,
            "list",
            &gs,
            1_000
        ));

        // Sample rate / channel / bit depth mismatches or zeros must reject
        let mut diff_sr = next.clone();
        diff_sr.sample_rate = 44_100;
        assert!(!can_append_gapless_next(&cur, &diff_sr, "list", &gs, 1_000));

        let mut zero_sr_cur = cur.clone();
        let mut zero_sr_next = next.clone();
        zero_sr_cur.sample_rate = 0;
        zero_sr_next.sample_rate = 0;
        assert!(!can_append_gapless_next(
            &zero_sr_cur,
            &zero_sr_next,
            "list",
            &gs,
            1_000
        ));

        let mut diff_ch = next.clone();
        diff_ch.channels = 6;
        assert!(!can_append_gapless_next(&cur, &diff_ch, "list", &gs, 1_000));

        let mut diff_bd = next.clone();
        diff_bd.bit_depth = 16;
        assert!(!can_append_gapless_next(&cur, &diff_bd, "list", &gs, 1_000));
    }

    #[test]
    fn test_plan_cue_transition_redbook_pregap_continuous_no_seek() {
        let img = r"D:\Rip\CDImage.flac";
        let img_upper = r"d:\rip\CDIMAGE.FLAC";
        // Track 1 ends at Track 2's INDEX 00 (195.0s); Track 2 starts at INDEX 01 (197.2s) -> 2.2s pre-gap
        let t1 = make_cue_track("c1", "alb-cd", img, 0.0, Some(195.0));
        let t2 = make_cue_track("c2", "alb-cd", img_upper, 197.2, Some(400.0));
        // Track 3 has 12.0s live concert applause pre-gap (400.0 -> 412.0)
        let t3 = make_cue_track("c3", "alb-cd", img, 412.0, Some(600.0));
        // Track 4 is zero-gap contiguous (600.0 -> 600.0)
        let t4 = make_cue_track("c4", "alb-cd", img, 600.0, Some(780.0));
        // Track 5 has a slight -0.20s rounding overlap
        let t5 = make_cue_track("c5", "alb-cd", img, 779.80, Some(900.0));

        let queue = vec![t1.clone(), t2.clone(), t3.clone(), t4.clone(), t5.clone()];
        let gs = GracefulStopState::default();

        // 2.2s Red Book INDEX 00 -> INDEX 01 pre-gap: MUST NOT SEEK!
        assert_eq!(
            plan_cue_transition(&queue, 0, &t1, 194.92, 195.0, "list", None, &gs, 1_000),
            CueBoundaryDecision::SeamlessContinueNoSeek { next_index: 1 }
        );

        // 12.0s live concert hall applause pre-gap (exact upper bound): MUST NOT SEEK!
        assert_eq!(
            plan_cue_transition(&queue, 1, &t2, 399.95, 400.0, "list", None, &gs, 1_000),
            CueBoundaryDecision::SeamlessContinueNoSeek { next_index: 2 }
        );

        // Zero-gap sequential track: MUST NOT SEEK!
        assert_eq!(
            plan_cue_transition(&queue, 2, &t3, 599.98, 600.0, "list", None, &gs, 1_000),
            CueBoundaryDecision::SeamlessContinueNoSeek { next_index: 3 }
        );

        // Small negative tolerance (-0.20s >= -0.25s): MUST NOT SEEK!
        assert_eq!(
            plan_cue_transition(&queue, 3, &t4, 779.95, 780.0, "list", None, &gs, 1_000),
            CueBoundaryDecision::SeamlessContinueNoSeek { next_index: 4 }
        );
    }

    #[test]
    fn test_plan_cue_transition_seeks_wrap_shuffle_and_different_file() {
        let img = r"D:\Rip\CDImage.flac";
        let t1 = make_cue_track("c1", "alb-cd", img, 0.0, Some(180.0));
        let t2 = make_cue_track("c2", "alb-cd", img, 192.5, Some(360.0)); // delta = +12.5s (> 12.0s)
        let t3 = make_cue_track("c3", "alb-cd", img, 500.0, Some(700.0));
        let t4 = make_track(
            "f4",
            "alb-next",
            r"D:\Rip\NextAlbum\01.flac",
            "FLAC",
            96_000,
            24,
            2,
        );

        let queue = vec![t1.clone(), t2.clone(), t3.clone(), t4.clone()];
        let gs = GracefulStopState::default();

        // Empty queue -> None
        assert_eq!(
            plan_cue_transition(&[], 0, &t1, 179.9, 180.0, "list", None, &gs, 1_000),
            CueBoundaryDecision::None
        );

        // Gap > 12.0s -> SameFileSeek
        assert_eq!(
            plan_cue_transition(&queue, 0, &t1, 179.95, 180.0, "list", None, &gs, 1_000),
            CueBoundaryDecision::SameFileSeek {
                next_index: 1,
                seek_secs: 192.5
            }
        );

        // Shuffle jump backwards (index 2 -> index 0) -> SameFileSeek
        assert_eq!(
            plan_cue_transition(&queue, 2, &t3, 699.95, 700.0, "shuffle", Some(0), &gs, 1_000),
            CueBoundaryDecision::SameFileSeek {
                next_index: 0,
                seek_secs: 0.0
            }
        );

        // Position overshot next_start by > 0.5s -> corrective SameFileSeek
        let t_seq = make_cue_track("c_seq", "alb-cd", img, 180.0, Some(360.0));
        let q_seq = vec![t1.clone(), t_seq];
        assert_eq!(
            plan_cue_transition(&q_seq, 0, &t1, 180.8, 180.0, "list", None, &gs, 1_000),
            CueBoundaryDecision::SameFileSeek {
                next_index: 1,
                seek_secs: 180.0
            }
        );

        // Different underlying file -> LoadDifferentIndex
        assert_eq!(
            plan_cue_transition(&queue, 2, &t3, 699.95, 700.0, "list", None, &gs, 1_000),
            CueBoundaryDecision::LoadDifferentIndex { next_index: 3 }
        );

        // Single-track loop -> RepeatCurrentSeek
        assert_eq!(
            plan_cue_transition(&queue, 1, &t2, 359.95, 360.0, "one", None, &gs, 1_000),
            CueBoundaryDecision::RepeatCurrentSeek(192.5)
        );

        // Wraparound on same-file CUE album -> SameFileSeek back to track 0
        let same_album_queue = vec![t1.clone(), t3.clone()];
        assert_eq!(
            plan_cue_transition(
                &same_album_queue,
                1,
                &t3,
                699.95,
                700.0,
                "list",
                None,
                &gs,
                1_000
            ),
            CueBoundaryDecision::SameFileSeek {
                next_index: 0,
                seek_secs: 0.0
            }
        );
    }

    #[test]
    fn test_plan_cue_transition_honors_graceful_stop() {
        let img = r"D:\Rip\CDImage.flac";
        let t1 = make_cue_track("c1", "alb-cd", img, 0.0, Some(180.0));
        let t2 = make_cue_track("c2", "alb-cd", img, 182.0, Some(360.0));
        let t3_other = make_cue_track("c3", "alb-other", r"D:\Rip\Disc2.flac", 0.0, Some(200.0));

        let queue = vec![t1.clone(), t2.clone(), t3_other];
        let mut gs = GracefulStopState::default();

        // afterTrack stops even in loop_mode="one" and loop_mode="list"
        gs.set_mode("afterTrack", 1_000);
        assert_eq!(
            plan_cue_transition(&queue, 0, &t1, 179.95, 180.0, "list", None, &gs, 1_000),
            CueBoundaryDecision::StopGracefully
        );
        assert_eq!(
            plan_cue_transition(&queue, 0, &t1, 179.95, 180.0, "one", None, &gs, 1_000),
            CueBoundaryDecision::StopGracefully
        );

        // afterAlbum continues across t1->t2 (same album), stops at t2->t3 (different album)
        gs.set_mode("afterAlbum", 1_000);
        assert_eq!(
            plan_cue_transition(&queue, 0, &t1, 179.95, 180.0, "list", None, &gs, 1_000),
            CueBoundaryDecision::SeamlessContinueNoSeek { next_index: 1 }
        );
        assert_eq!(
            plan_cue_transition(&queue, 1, &t2, 359.95, 360.0, "list", None, &gs, 1_000),
            CueBoundaryDecision::StopGracefully
        );

        // afterAlbum stops when last track of single-album queue wraps back to index 0
        let single_album = vec![t1.clone(), t2.clone()];
        assert_eq!(
            plan_cue_transition(
                &single_album,
                1,
                &t2,
                359.95,
                360.0,
                "list",
                None,
                &gs,
                1_000
            ),
            CueBoundaryDecision::StopGracefully
        );

        // timer30 continues before deadline, stops at deadline
        gs.set_mode("timer30", 5_000);
        assert_eq!(
            plan_cue_transition(&queue, 0, &t1, 179.95, 180.0, "list", None, &gs, 6_799),
            CueBoundaryDecision::SeamlessContinueNoSeek { next_index: 1 }
        );
        assert_eq!(
            plan_cue_transition(&queue, 0, &t1, 179.95, 180.0, "list", None, &gs, 6_800),
            CueBoundaryDecision::StopGracefully
        );
    }

    #[test]
    fn test_compute_adaptive_poll_sleep() {
        let cue_track = make_cue_track("c1", "alb", r"D:\Rip\CD.flac", 0.0, Some(200.0));
        let plain_track = make_track("p1", "alb", r"D:\Rip\01.flac", "FLAC", 44_100, 16, 2);
        let mut cue_no_end = cue_track.clone();
        cue_no_end.end_secs = None;

        // Inside 0.0..=0.50s window while playing virtual CUE -> 15ms
        assert_eq!(
            compute_adaptive_poll_sleep(true, Some(&cue_track), Some(199.50)),
            Duration::from_millis(15)
        );
        assert_eq!(
            compute_adaptive_poll_sleep(true, Some(&cue_track), Some(199.85)),
            Duration::from_millis(15)
        );
        assert_eq!(
            compute_adaptive_poll_sleep(true, Some(&cue_track), Some(200.00)),
            Duration::from_millis(15)
        );

        // Outside window (> 0.50s remaining or already past end_secs) -> 250ms
        assert_eq!(
            compute_adaptive_poll_sleep(true, Some(&cue_track), Some(199.49)),
            Duration::from_millis(250)
        );
        assert_eq!(
            compute_adaptive_poll_sleep(true, Some(&cue_track), Some(200.01)),
            Duration::from_millis(250)
        );

        // Paused, non-CUE, missing end_secs, missing/NaN pos -> 250ms
        assert_eq!(
            compute_adaptive_poll_sleep(false, Some(&cue_track), Some(199.90)),
            Duration::from_millis(250)
        );
        assert_eq!(
            compute_adaptive_poll_sleep(true, Some(&plain_track), Some(199.90)),
            Duration::from_millis(250)
        );
        assert_eq!(
            compute_adaptive_poll_sleep(true, Some(&cue_no_end), Some(199.90)),
            Duration::from_millis(250)
        );
        assert_eq!(
            compute_adaptive_poll_sleep(true, None, Some(199.90)),
            Duration::from_millis(250)
        );
        assert_eq!(
            compute_adaptive_poll_sleep(true, Some(&cue_track), None),
            Duration::from_millis(250)
        );
        assert_eq!(
            compute_adaptive_poll_sleep(true, Some(&cue_track), Some(f64::NAN)),
            Duration::from_millis(250)
        );
    }

    #[test]
    fn test_should_drain_before_switch() {
        // Anti-pop disabled -> always false
        assert!(!should_drain_before_switch(
            44_100, 96_000, false, false, false
        ));
        assert!(!should_drain_before_switch(
            176_400, 2_822_400, false, true, false
        ));

        // Same PCM rate -> no drain needed
        assert!(!should_drain_before_switch(
            44_100, 44_100, false, false, true
        ));
        // Cold start (prev_sr == 0, both PCM) -> no drain needed
        assert!(!should_drain_before_switch(0, 96_000, false, false, true));

        // PCM sample rate change -> drain
        assert!(should_drain_before_switch(
            44_100, 96_000, false, false, true
        ));
        // PCM <-> DSD transitions -> drain even when rates happen to match
        assert!(should_drain_before_switch(
            176_400, 176_400, false, true, true
        ));
        assert!(should_drain_before_switch(
            2_822_400, 96_000, true, false, true
        ));
        // DSD64 -> DSD128 rate switch -> drain; DSD64 -> DSD64 -> no drain
        assert!(should_drain_before_switch(
            2_822_400, 5_644_800, true, true, true
        ));
        assert!(!should_drain_before_switch(
            2_822_400, 2_822_400, true, true, true
        ));
    }

    #[test]
    fn test_build_silent_wav_bytes_structure_and_digital_zero() {
        let wav = build_silent_wav_bytes(44_100, 2, 50);
        // 44100 Hz * 50 ms = 2205 frames * 4 bytes/frame = 8820 bytes payload
        let expected_data_bytes: u32 = 2_205 * 4;
        assert_eq!(wav.len(), 44 + expected_data_bytes as usize);
        assert_eq!(&wav[0..4], b"RIFF");
        assert_eq!(
            u32::from_le_bytes(wav[4..8].try_into().unwrap()),
            36 + expected_data_bytes
        );
        assert_eq!(&wav[8..12], b"WAVE");
        assert_eq!(&wav[12..16], b"fmt ");
        assert_eq!(u32::from_le_bytes(wav[16..20].try_into().unwrap()), 16);
        assert_eq!(u16::from_le_bytes(wav[20..22].try_into().unwrap()), 1);
        assert_eq!(u16::from_le_bytes(wav[22..24].try_into().unwrap()), 2);
        assert_eq!(
            u32::from_le_bytes(wav[24..28].try_into().unwrap()),
            44_100
        );
        assert_eq!(
            u32::from_le_bytes(wav[28..32].try_into().unwrap()),
            44_100 * 4
        );
        assert_eq!(u16::from_le_bytes(wav[32..34].try_into().unwrap()), 4);
        assert_eq!(u16::from_le_bytes(wav[34..36].try_into().unwrap()), 16);
        assert_eq!(&wav[36..40], b"data");
        assert_eq!(
            u32::from_le_bytes(wav[40..44].try_into().unwrap()),
            expected_data_bytes
        );
        assert!(wav[44..].iter().all(|&b| b == 0));

        // 96 kHz stereo 20 ms -> 1920 frames * 4 bytes = 7680 payload bytes
        let wav_96k = build_silent_wav_bytes(96_000, 2, 20);
        assert_eq!(wav_96k.len(), 44 + 7_680);
        assert_eq!(
            u32::from_le_bytes(wav_96k[24..28].try_into().unwrap()),
            96_000
        );
        assert!(wav_96k[44..].iter().all(|&b| b == 0));

        // Edge cases: zero duration and sanitized zero sr/channels never panic
        let wav_zero_dur = build_silent_wav_bytes(0, 0, 0);
        assert_eq!(wav_zero_dur.len(), 44);
        assert_eq!(u16::from_le_bytes(wav_zero_dur[22..24].try_into().unwrap()), 2);
        assert_eq!(
            u32::from_le_bytes(wav_zero_dur[24..28].try_into().unwrap()),
            44_100
        );
        assert_eq!(
            u32::from_le_bytes(wav_zero_dur[40..44].try_into().unwrap()),
            0
        );
    }

    #[test]
    fn test_mixed_path_separators_and_repeat_one_no_bleed() {
        // Mixed Windows/POSIX separators & verbatim prefix on the same CUE backing image must
        // transition gaplessly without reopening the underlying stream!
        let t1 = make_cue_track(
            "c1",
            "alb-cd",
            r"\\?\E:\Music\DarkSide\CDImage.flac",
            0.0,
            Some(120.4),
        );
        let t2 = make_cue_track(
            "c2",
            "alb-cd",
            "e:/music/darkside/CDImage.FLAC",
            122.0,
            Some(250.0),
        );
        let queue = vec![t1.clone(), t2.clone()];
        let gs = GracefulStopState::default();

        assert_eq!(
            plan_cue_transition(&queue, 0, &t1, 120.39, 120.4, "list", None, &gs, 1_000),
            CueBoundaryDecision::SeamlessContinueNoSeek { next_index: 1 }
        );

        // Repeat-One on Track 2 must seek strictly back to Track 2's INDEX 01 (122.0s) right at
        // Track 2's `end_secs` (250.0s) without bleeding into any subsequent track's intro.
        assert_eq!(
            plan_cue_transition(&queue, 1, &t2, 250.0, 250.0, "one", None, &gs, 1_000),
            CueBoundaryDecision::RepeatCurrentSeek(122.0)
        );
    }

    #[test]
    fn test_sleep_timer_15_30_60_90_wait_track_end_and_cue_boundary() {
        let img = r"D:\Rip\Nocturne.flac";
        let c1 = make_cue_track("c1", "alb-noc", img, 0.0, Some(240.0));
        let c2 = make_cue_track("c2", "alb-noc", img, 241.5, Some(480.0));
        let queue = vec![c1.clone(), c2.clone()];

        let mut gs = GracefulStopState::new();
        assert!(gs.wait_for_track_end());
        assert!(!gs.should_stop_immediately(10_000));

        // timer15 (+900s) with wait_for_track_end = true
        gs.set_mode_with_options("timer15", Some(true), 1_000);
        assert_eq!(gs.mode(), GRACEFUL_STOP_TIMER_15);
        assert_eq!(gs.target_at(), Some(1_900));
        assert!(gs.wait_for_track_end());
        assert!(!gs.should_stop_immediately(1_900));
        assert!(!gs.should_stop_immediately(2_500));
        assert!(gs.will_expire_before_track_end(200.0, 1_750));
        assert!(!gs.will_expire_before_track_end(100.0, 1_750));
        assert_eq!(
            plan_cue_transition(&queue, 0, &c1, 239.95, 240.0, "list", None, &gs, 1_899),
            CueBoundaryDecision::SeamlessContinueNoSeek { next_index: 1 }
        );
        assert_eq!(
            plan_cue_transition(&queue, 0, &c1, 239.95, 240.0, "list", None, &gs, 1_900),
            CueBoundaryDecision::StopGracefully
        );

        // timer30 (+1800s) with wait_for_track_end = false -> immediate stop at deadline
        gs.set_mode_with_options("timer30", Some(false), 5_000);
        assert_eq!(gs.mode(), GRACEFUL_STOP_TIMER_30);
        assert_eq!(gs.target_at(), Some(6_800));
        assert!(!gs.wait_for_track_end());
        assert!(!gs.should_stop_immediately(6_799));
        assert!(gs.should_stop_immediately(6_800));
        assert!(gs.should_stop_immediately(7_000));

        // timer60 (+3600s) preserves wait_for_track_end = false when None is passed
        gs.set_mode_with_options("timer60", None, 10_000);
        assert_eq!(gs.mode(), GRACEFUL_STOP_TIMER_60);
        assert_eq!(gs.target_at(), Some(13_600));
        assert!(!gs.wait_for_track_end());
        assert!(!gs.should_stop_immediately(13_599));
        assert!(gs.should_stop_immediately(13_600));

        // timer90 (+5400s) with wait_for_track_end = true + virtual CUE boundary stop
        gs.set_mode_with_options("timer90", Some(true), 20_000);
        assert_eq!(gs.mode(), GRACEFUL_STOP_TIMER_90);
        assert_eq!(gs.target_at(), Some(25_400));
        assert!(gs.wait_for_track_end());
        assert!(!gs.should_stop_immediately(26_000));
        assert!(gs.should_stop_at_track_end(&c1, Some(&c2), false, 25_400));
        assert_eq!(
            plan_cue_transition(&queue, 0, &c1, 239.95, 240.0, "list", None, &gs, 25_399),
            CueBoundaryDecision::SeamlessContinueNoSeek { next_index: 1 }
        );
        assert_eq!(
            plan_cue_transition(&queue, 0, &c1, 239.95, 240.0, "list", None, &gs, 25_400),
            CueBoundaryDecision::StopGracefully
        );

        // Non-timer modes NEVER trigger should_stop_immediately even if wait_for_track_end = false
        gs.set_mode_with_options("afterTrack", Some(false), 30_000);
        assert!(!gs.should_stop_immediately(99_999));
        gs.set_mode_with_options("afterAlbum", Some(false), 30_000);
        assert!(!gs.should_stop_immediately(99_999));
        gs.clear();
        assert!(gs.wait_for_track_end());
        assert!(!gs.is_active());
    }
}
