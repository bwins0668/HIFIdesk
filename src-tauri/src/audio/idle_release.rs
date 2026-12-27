//! WASAPI Exclusive Pause-Idle Lock Release & External USB DAC Standby Classifier.
//!
//! # Redline #0 — Zero EQ / Zero DSP Coloration
//! This module performs **zero** PCM/DSD sample modification, **zero** EQ, and **zero** DSP
//! filtering. It manages strictly:
//! 1. **External USB DAC Offline Standby vs. Runtime Fallback Classification**
//!    ([`classify_output_device_fallback`]) — prevents false-alarm amber `输出已回退` warnings when
//!    an external USB DAC (e.g. `xDuoo`, `Topping`, `FiiO`, `Chord`) is simply powered off at
//!    idle/startup, reserving `device_fallback_reason` strictly for genuine mid-playback USB drops
//!    or WASAPI Exclusive lock/initialization failures.
//! 2. **Pause-Idle WASAPI Exclusive Lock Release State Machine**
//!    ([`IdleExclusiveReleaseController`]) — after pausing playback for `>= threshold_secs`
//!    (default [`DEFAULT_IDLE_EXCLUSIVE_RELEASE_SECS`] = `3s`) while holding a WASAPI Exclusive
//!    endpoint lock, signals `mpv.rs` to release the Windows audio endpoint handle so browsers,
//!    video players, and voice calls can output sound normally, while preserving an exact
//!    [`SuspendedExclusiveBookmark`] to re-lock WASAPI Exclusive and resume seamlessly on Play.

use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

/// Default pause duration (in seconds) before releasing the WASAPI Exclusive endpoint lock.
pub const DEFAULT_IDLE_EXCLUSIVE_RELEASE_SECS: u64 = 3;

/// Fallback human-readable label when a configured external audio device has no saved friendly
/// name or only exposes a raw `wasapi/{guid}` endpoint identifier.
pub const DEFAULT_EXTERNAL_AUDIO_DEVICE_LABEL: &str = "已配置外置音频设备";

// ============================================================================
// 1. USB DAC Offline Standby vs. Runtime Error Fallback Classification
// ============================================================================

/// Classification of the current audio output device routing state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum OutputFallbackKind {
    /// Normal routing: `"auto"` is configured, or the configured external device is online and
    /// operating without any mid-playback drop or WASAPI Exclusive failure.
    #[default]
    None,
    /// Configured external device (e.g. USB DAC) is currently powered off or unplugged in standby
    /// with no mid-playback drop and no WASAPI Exclusive initialization failure.
    /// Keeps `runtime_fallback_reason = None` (suppressing false-alarm warnings) while populating
    /// `standby_device_name` for calm studio UI indication.
    StandbyOffline,
    /// Genuine runtime fallback: mid-playback device disconnect or WASAPI Exclusive lock/format
    /// initialization failure.
    RuntimeFallback,
}

/// Structured output routing fallback classification consumed by `AudioService` / `PlaybackState`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClassifiedOutputFallback {
    pub kind: OutputFallbackKind,
    pub standby_device_name: Option<String>,
    pub runtime_fallback_reason: Option<String>,
}

impl ClassifiedOutputFallback {
    /// Construct a clean `OutputFallbackKind::None` classification with neither standby notice
    /// nor runtime fallback error.
    pub fn none() -> Self {
        Self {
            kind: OutputFallbackKind::None,
            standby_device_name: None,
            runtime_fallback_reason: None,
        }
    }

    /// Returns `true` when the configured external DAC is calmly offline in standby.
    pub fn is_standby_offline(&self) -> bool {
        self.kind == OutputFallbackKind::StandbyOffline
    }

    /// Returns `true` when a genuine mid-playback drop or WASAPI Exclusive lock failure occurred.
    pub fn is_runtime_fallback(&self) -> bool {
        self.kind == OutputFallbackKind::RuntimeFallback
    }
}

fn starts_with_ignore_ascii_case(haystack: &str, prefix: &str) -> bool {
    haystack
        .get(..prefix.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
}

/// Compute the byte length of a leading raw WASAPI / MMDevice GUID token at the start of `s`,
/// such as `wasapi/{...}`, `{0.0.0.00000000}.{...}`, or `{...}`.
fn leading_raw_guid_token_len(s: &str) -> Option<usize> {
    if starts_with_ignore_ascii_case(s, "wasapi/{") {
        let rest = s.get(8..)?;
        if let Some(close_rel) = rest.find('}') {
            let mut consumed = 8 + close_rel + 1;
            if let Some(chained) = s.get(consumed..) {
                if chained.starts_with(".{") {
                    if let Some(next_close) = chained.get(2..).and_then(|tail| tail.find('}')) {
                        consumed += 2 + next_close + 1;
                    }
                }
            }
            return Some(consumed);
        }
        let token_end = rest.find(char::is_whitespace).unwrap_or(rest.len());
        return Some(8 + token_end);
    }

    if s.starts_with('{') {
        let rest = s.get(1..)?;
        if let Some(close_rel) = rest.find('}') {
            let mut consumed = 1 + close_rel + 1;
            if let Some(chained) = s.get(consumed..) {
                if chained.starts_with(".{") {
                    if let Some(next_close) = chained.get(2..).and_then(|tail| tail.find('}')) {
                        consumed += 2 + next_close + 1;
                    }
                }
            }
            return Some(consumed);
        }
        let token_end = rest.find(char::is_whitespace).unwrap_or(rest.len());
        return Some(1 + token_end);
    }

    None
}

fn strip_empty_brackets_and_collapse_spaces(input: &str) -> String {
    let without_empty_groups = input
        .replace("()", "")
        .replace("( )", "")
        .replace("（）", "")
        .replace("（　）", "")
        .replace("[]", "");

    let mut collapsed = String::with_capacity(without_empty_groups.len());
    let mut prev_space = false;
    for ch in without_empty_groups.chars() {
        if ch.is_whitespace() {
            if !prev_space && !collapsed.is_empty() {
                collapsed.push(' ');
            }
            prev_space = true;
        } else {
            collapsed.push(ch);
            prev_space = false;
        }
    }

    let trimmed = collapsed
        .trim()
        .trim_matches(|c: char| matches!(c, '-' | '|' | ':' | '·'));
    trimmed.trim().to_string()
}

fn is_generic_or_auto_device_placeholder(label: &str) -> bool {
    let trimmed = label.trim();
    trimmed.is_empty()
        || trimmed.eq_ignore_ascii_case("auto")
        || trimmed.eq_ignore_ascii_case("default")
        || trimmed.eq_ignore_ascii_case("autoselect device")
        || trimmed.eq_ignore_ascii_case("system default")
        || trimmed == "系统默认"
        || trimmed == "默认设备"
}

fn try_extract_clean_device_label(raw: &str) -> Option<String> {
    let mut stripped = String::with_capacity(raw.len());
    let mut idx = 0;
    while let Some(tail) = raw.get(idx..) {
        if tail.is_empty() {
            break;
        }
        if let Some(skip_len) = leading_raw_guid_token_len(tail) {
            idx = idx.saturating_add(skip_len);
            continue;
        }
        if let Some(ch) = tail.chars().next() {
            stripped.push(ch);
            idx = idx.saturating_add(ch.len_utf8());
        } else {
            break;
        }
    }

    let mut candidate = stripped.trim();
    if starts_with_ignore_ascii_case(candidate, "wasapi/") {
        candidate = candidate.get(7..).unwrap_or("");
    }

    let cleaned = strip_empty_brackets_and_collapse_spaces(candidate);
    if cleaned.is_empty()
        || cleaned.contains('{')
        || cleaned.contains('}')
        || starts_with_ignore_ascii_case(&cleaned, "wasapi/")
        || is_generic_or_auto_device_placeholder(&cleaned)
    {
        None
    } else {
        Some(cleaned)
    }
}

/// Clean any raw `wasapi/{guid}` or `{guid}` endpoint identifier out of a device label.
///
/// Falls back to [`DEFAULT_EXTERNAL_AUDIO_DEVICE_LABEL`] (`"已配置外置音频设备"`) whenever the
/// input is empty, generic (`"auto"` / `"系统默认"`), or consists solely of a `{guid}` endpoint ID.
pub fn sanitize_output_device_label(raw_label: &str) -> String {
    try_extract_clean_device_label(raw_label)
        .unwrap_or_else(|| DEFAULT_EXTERNAL_AUDIO_DEVICE_LABEL.to_string())
}

/// Sanitize a runtime fallback error message so raw `wasapi/{guid}` identifiers never leak into
/// user-facing UI banners or tooltips.
pub fn clean_fallback_reason_text(raw_reason: &str, friendly_device_name: Option<&str>) -> String {
    let trimmed = raw_reason.trim();
    if trimmed.is_empty() {
        return String::new();
    }

    let clean_dev = friendly_device_name
        .and_then(try_extract_clean_device_label)
        .unwrap_or_else(|| DEFAULT_EXTERNAL_AUDIO_DEVICE_LABEL.to_string());

    let mut out = String::with_capacity(trimmed.len() + 16);
    let mut idx = 0;
    while let Some(tail) = trimmed.get(idx..) {
        if tail.is_empty() {
            break;
        }
        if let Some(skip_len) = leading_raw_guid_token_len(tail) {
            let already_quoted = out.ends_with('「') || out.ends_with('"') || out.ends_with('\'');
            if already_quoted {
                out.push_str(&clean_dev);
            } else {
                out.push('「');
                out.push_str(&clean_dev);
                out.push('」');
            }
            idx = idx.saturating_add(skip_len);
            continue;
        }
        if let Some(ch) = tail.chars().next() {
            out.push(ch);
            idx = idx.saturating_add(ch.len_utf8());
        } else {
            break;
        }
    }

    strip_empty_brackets_and_collapse_spaces(&out)
}

/// Classify the audio output device state into [`OutputFallbackKind::None`],
/// [`OutputFallbackKind::StandbyOffline`], or [`OutputFallbackKind::RuntimeFallback`].
///
/// # Rules
/// 1. All device labels and error reasons are scrubbed of raw `wasapi/{guid}` strings (falling
///    back to `"已配置外置音频设备"` if empty or GUID-only).
/// 2. Genuine runtime failures (`had_mid_playback_drop || exclusive_init_failed`) produce
///    [`OutputFallbackKind::RuntimeFallback`] with `standby_device_name: None` and
///    `runtime_fallback_reason: Some(clean_human_reason)`.
/// 3. If `configured_device_id` is `"auto"` or empty (and no runtime failure occurred), or if the
///    configured device is online / matches `active_device_id` with no error, returns
///    [`OutputFallbackKind::None`] (`standby_device_name: None, runtime_fallback_reason: None`).
/// 4. If `configured_device_id != "auto"` and `!device_currently_online` and
///    `!had_mid_playback_drop` (and `!exclusive_init_failed`), returns
///    [`OutputFallbackKind::StandbyOffline`] with `standby_device_name: Some(friendly_name)` and
///    `runtime_fallback_reason: None` so `PlayerBar` never shows false-alarm warnings at idle.
pub fn classify_output_device_fallback(
    configured_device_id: &str,
    configured_friendly_name: Option<&str>,
    active_device_id: &str,
    device_currently_online: bool,
    had_mid_playback_drop: bool,
    exclusive_init_failed: bool,
    raw_fallback_reason: Option<&str>,
) -> ClassifiedOutputFallback {
    let cfg_id = configured_device_id.trim();
    let act_id = active_device_id.trim();
    let is_auto_configured = cfg_id.is_empty() || cfg_id.eq_ignore_ascii_case("auto");

    let friendly_name = configured_friendly_name
        .and_then(try_extract_clean_device_label)
        .or_else(|| {
            if is_auto_configured {
                None
            } else {
                try_extract_clean_device_label(cfg_id)
            }
        })
        .unwrap_or_else(|| DEFAULT_EXTERNAL_AUDIO_DEVICE_LABEL.to_string());

    if had_mid_playback_drop || exclusive_init_failed {
        let provided_reason = raw_fallback_reason
            .map(|r| clean_fallback_reason_text(r, Some(&friendly_name)))
            .filter(|s| !s.is_empty());

        let clean_human_reason = match provided_reason {
            Some(reason) => reason,
            None if had_mid_playback_drop => {
                if is_auto_configured {
                    "外置输出设备连接中断，已自动暂停播放".to_string()
                } else {
                    format!("外置设备「{friendly_name}」连接中断，已自动暂停播放")
                }
            }
            None => {
                if is_auto_configured {
                    "独占模式不可用或被占用，已回退至共享模式".to_string()
                } else {
                    format!("设备「{friendly_name}」独占模式不可用或被占用，已回退至共享输出")
                }
            }
        };

        return ClassifiedOutputFallback {
            kind: OutputFallbackKind::RuntimeFallback,
            standby_device_name: None,
            runtime_fallback_reason: Some(clean_human_reason),
        };
    }

    if is_auto_configured || (!act_id.is_empty() && cfg_id.eq_ignore_ascii_case(act_id)) {
        return ClassifiedOutputFallback::none();
    }

    if !device_currently_online {
        return ClassifiedOutputFallback {
            kind: OutputFallbackKind::StandbyOffline,
            standby_device_name: Some(friendly_name),
            runtime_fallback_reason: None,
        };
    }

    ClassifiedOutputFallback::none()
}

// ============================================================================
// 2. Pause-Idle WASAPI Exclusive Lock Release State Machine
// ============================================================================

/// Exact playback snapshot saved when the WASAPI Exclusive audio endpoint handle is released
/// during an extended pause, enabling sample-accurate reload and re-lock on resume.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SuspendedExclusiveBookmark {
    pub file_path: String,
    pub position_secs: f64,
    pub start_secs: f64,
    pub end_secs: Option<f64>,
    pub released_at_ms: u64,
}

#[derive(Debug, Clone)]
struct PendingPauseSnapshot {
    paused_since_ms: u64,
    file_path: String,
    position_secs: f64,
    start_secs: f64,
    end_secs: Option<f64>,
}

#[derive(Debug)]
struct IdleReleaseInner {
    enabled: bool,
    threshold_ms: u64,
    released: bool,
    paused_pending: Option<PendingPauseSnapshot>,
    suspended_bookmark: Option<SuspendedExclusiveBookmark>,
}

/// Thread-safe state machine that releases the Windows WASAPI Exclusive endpoint lock after
/// playback stays paused for `threshold_secs` (default `3s`) and restores the exact track
/// position when playback resumes.
///
/// All time-dependent transitions accept an explicit `now_ms: u64` timestamp so both production
/// polling loops and deterministic offline unit tests run with zero wall-clock sleeps.
#[derive(Debug)]
pub struct IdleExclusiveReleaseController {
    inner: Mutex<IdleReleaseInner>,
}

impl Default for IdleExclusiveReleaseController {
    fn default() -> Self {
        Self::new(true, DEFAULT_IDLE_EXCLUSIVE_RELEASE_SECS)
    }
}

impl IdleExclusiveReleaseController {
    /// Create a new controller. If `threshold_secs == 0`, defaults to
    /// [`DEFAULT_IDLE_EXCLUSIVE_RELEASE_SECS`] (`3` seconds).
    pub fn new(enabled: bool, threshold_secs: u64) -> Self {
        let secs = if threshold_secs == 0 {
            DEFAULT_IDLE_EXCLUSIVE_RELEASE_SECS
        } else {
            threshold_secs
        };
        Self {
            inner: Mutex::new(IdleReleaseInner {
                enabled,
                threshold_ms: secs.saturating_mul(1_000),
                released: false,
                paused_pending: None,
                suspended_bookmark: None,
            }),
        }
    }

    /// Enable or disable automatic WASAPI Exclusive lock release on pause.
    ///
    /// If disabled while a pause countdown is still pending (`!released`), clears the pending
    /// countdown. If the endpoint lock was *already* released (`released == true`), preserves the
    /// [`SuspendedExclusiveBookmark`] so pressing Play still reloads the suspended track cleanly.
    pub fn set_enabled(&self, enabled: bool) {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.enabled = enabled;
        if !enabled && !guard.released {
            guard.paused_pending = None;
        }
    }

    /// Return whether pause-idle WASAPI Exclusive lock release is currently enabled.
    pub fn is_enabled(&self) -> bool {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .enabled
    }

    /// Return the configured pause-idle release threshold in milliseconds.
    pub fn threshold_ms(&self) -> u64 {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .threshold_ms
    }

    /// Update the pause-idle release threshold in seconds (defaults to `3` if `0` is passed).
    pub fn set_threshold_secs(&self, threshold_secs: u64) {
        let secs = if threshold_secs == 0 {
            DEFAULT_IDLE_EXCLUSIVE_RELEASE_SECS
        } else {
            threshold_secs
        };
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.threshold_ms = secs.saturating_mul(1_000);
    }

    /// Return `true` when the WASAPI Exclusive AO handle is currently released in pause-standby
    /// with a [`SuspendedExclusiveBookmark`] ready for seamless reload on resume.
    pub fn is_released(&self) -> bool {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .released
    }

    /// Non-destructively inspect the currently suspended bookmark (if `is_released() == true`).
    pub fn peek_bookmark(&self) -> Option<SuspendedExclusiveBookmark> {
        let guard = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if guard.released {
            guard.suspended_bookmark.clone()
        } else {
            None
        }
    }

    /// Notify that active playback has started or resumed; clears any pause countdown timestamp,
    /// clears `released`, and discards any stale suspended bookmark.
    pub fn notify_playback_started(&self) {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.paused_pending = None;
        guard.released = false;
        guard.suspended_bookmark = None;
    }

    /// Record a pause snapshot at `now_ms` if not already paused or already released.
    ///
    /// Idempotent across repeated poll ticks while paused: subsequent calls while a pause snapshot
    /// is already recorded or already released do not reset the countdown timer.
    pub fn notify_paused(
        &self,
        now_ms: u64,
        file_path: &str,
        position_secs: f64,
        start_secs: f64,
        end_secs: Option<f64>,
    ) {
        let trimmed_path = file_path.trim();
        if trimmed_path.is_empty() {
            return;
        }

        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if guard.released || guard.paused_pending.is_some() {
            return;
        }

        let clean_pos = if position_secs.is_finite() && position_secs >= 0.0 {
            position_secs
        } else {
            0.0
        };
        let clean_start = if start_secs.is_finite() && start_secs >= 0.0 {
            start_secs
        } else {
            0.0
        };
        let clean_end = end_secs.filter(|e| e.is_finite() && *e >= 0.0);

        guard.paused_pending = Some(PendingPauseSnapshot {
            paused_since_ms: now_ms,
            file_path: trimmed_path.to_string(),
            position_secs: clean_pos,
            start_secs: clean_start,
            end_secs: clean_end,
        });
    }

    /// Notify that playback was explicitly stopped or switched to another track; resets both the
    /// pause countdown timer and any released bookmark state.
    pub fn notify_stopped_or_track_changed(&self) {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.paused_pending = None;
        guard.released = false;
        guard.suspended_bookmark = None;
    }

    /// Evaluate whether the WASAPI Exclusive AO handle should be released on this poll tick.
    ///
    /// When `enabled && wasapi_exclusive_active && !is_playing && !released` and
    /// `now_ms.saturating_sub(paused_since_ms) >= threshold_ms`, atomically transitions to
    /// `released = true` and returns `Some(SuspendedExclusiveBookmark)` once so `mpv.rs` can issue
    /// `stop` / release the endpoint lock while keeping UI state paused at `position_secs`.
    pub fn poll_should_release(
        &self,
        now_ms: u64,
        wasapi_exclusive_active: bool,
        is_playing: bool,
    ) -> Option<SuspendedExclusiveBookmark> {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if !guard.enabled || !wasapi_exclusive_active || is_playing || guard.released {
            return None;
        }

        let should_fire = guard
            .paused_pending
            .as_ref()
            .is_some_and(|p| now_ms.saturating_sub(p.paused_since_ms) >= guard.threshold_ms);
        if !should_fire {
            return None;
        }

        let pending = guard.paused_pending.take()?;
        let bookmark = SuspendedExclusiveBookmark {
            file_path: pending.file_path,
            position_secs: pending.position_secs,
            start_secs: pending.start_secs,
            end_secs: pending.end_secs,
            released_at_ms: now_ms,
        };
        guard.released = true;
        guard.suspended_bookmark = Some(bookmark.clone());
        Some(bookmark)
    }

    /// Atomically consume the suspended bookmark when the user presses Play while
    /// `released == true`, clearing `released = false` and returning `Some(bookmark)` so `mpv.rs`
    /// reloads the track into WASAPI Exclusive at the exact `bookmark.position_secs`.
    pub fn take_resume_bookmark(&self) -> Option<SuspendedExclusiveBookmark> {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if !guard.released {
            return None;
        }
        guard.released = false;
        guard.paused_pending = None;
        guard.suspended_bookmark.take()
    }

    /// Restore a previously taken [`SuspendedExclusiveBookmark`] back into `released = true`
    /// standby if re-acquiring the audio engine fails on resume (e.g. DAC temporarily busy or
    /// unplugged), guaranteeing the paused playback timestamp is never lost or reset to `0.0s`.
    pub fn restore_bookmark(&self, bookmark: SuspendedExclusiveBookmark) {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.paused_pending = None;
        guard.released = true;
        guard.suspended_bookmark = Some(bookmark);
    }

    /// Seamlessly update `position_secs` if the user drags the seek bar while paused (both after
    /// `released == true` and during the pre-release pause countdown).
    pub fn update_suspended_seek(&self, new_position_secs: f64) {
        if !new_position_secs.is_finite() {
            return;
        }
        let clamped = new_position_secs.max(0.0);
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if guard.released {
            if let Some(ref mut bm) = guard.suspended_bookmark {
                bm.position_secs = clamped;
            }
        } else if let Some(ref mut pending) = guard.paused_pending {
            pending.position_secs = clamped;
        }
    }
}

/// Convenience wall-clock helper returning current Unix epoch time in milliseconds (`u64`).
pub fn unix_now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::thread;

    #[test]
    fn sanitize_device_label_strips_raw_wasapi_guids_and_falls_back_cleanly() {
        assert_eq!(
            sanitize_output_device_label("wasapi/{0895ce88-4c5a-4d19-9e08-123456789abc}"),
            DEFAULT_EXTERNAL_AUDIO_DEVICE_LABEL
        );
        assert_eq!(
            sanitize_output_device_label("WASAPI/{0895CE88-4C5A-4D19-9E08-123456789ABC}"),
            DEFAULT_EXTERNAL_AUDIO_DEVICE_LABEL
        );
        assert_eq!(
            sanitize_output_device_label("{0.0.0.00000000}.{0895ce88-4c5a-4d19-9e08-123456789abc}"),
            DEFAULT_EXTERNAL_AUDIO_DEVICE_LABEL
        );
        assert_eq!(
            sanitize_output_device_label("{guid}"),
            DEFAULT_EXTERNAL_AUDIO_DEVICE_LABEL
        );
        assert_eq!(
            sanitize_output_device_label("   "),
            DEFAULT_EXTERNAL_AUDIO_DEVICE_LABEL
        );
        assert_eq!(
            sanitize_output_device_label("auto"),
            DEFAULT_EXTERNAL_AUDIO_DEVICE_LABEL
        );
        assert_eq!(
            sanitize_output_device_label("系统默认"),
            DEFAULT_EXTERNAL_AUDIO_DEVICE_LABEL
        );

        // Preserves clean DAC name and strips embedded `wasapi/{guid}` suffixes
        assert_eq!(
            sanitize_output_device_label("Speakers (xDuoo USB Audio 2.0)"),
            "Speakers (xDuoo USB Audio 2.0)"
        );
        assert_eq!(
            sanitize_output_device_label(
                "xDuoo XD05 Plus (wasapi/{0895ce88-4c5a-4d19-9e08-123456789abc})"
            ),
            "xDuoo XD05 Plus"
        );
    }

    #[test]
    fn classify_fallback_returns_none_for_auto_or_online_active_device() {
        let auto_res =
            classify_output_device_fallback("auto", None, "auto", true, false, false, None);
        assert_eq!(auto_res.kind, OutputFallbackKind::None);
        assert_eq!(auto_res.standby_device_name, None);
        assert_eq!(auto_res.runtime_fallback_reason, None);
        assert!(!auto_res.is_standby_offline());
        assert!(!auto_res.is_runtime_fallback());

        let empty_res = classify_output_device_fallback("", None, "auto", true, false, false, None);
        assert_eq!(empty_res, ClassifiedOutputFallback::none());

        let online_dac = classify_output_device_fallback(
            "wasapi/{0895ce88-4c5a-4d19-9e08-123456789abc}",
            Some("Speakers (xDuoo USB Audio 2.0)"),
            "wasapi/{0895ce88-4c5a-4d19-9e08-123456789abc}",
            true,
            false,
            false,
            None,
        );
        assert_eq!(online_dac, ClassifiedOutputFallback::none());
    }

    #[test]
    fn classify_fallback_eliminates_false_alarm_when_usb_dac_powered_off_at_idle() {
        // Configured xDuoo USB DAC is powered off at launch: must be StandbyOffline with
        // `runtime_fallback_reason: None` so PlayerBar shows zero scary yellow warnings.
        let standby = classify_output_device_fallback(
            "wasapi/{0895ce88-4c5a-4d19-9e08-123456789abc}",
            Some("xDuoo USB Audio 2.0"),
            "auto",
            false,
            false,
            false,
            Some("已保存的输出设备当前未连接，已自动回退至系统默认输出"),
        );
        assert_eq!(standby.kind, OutputFallbackKind::StandbyOffline);
        assert!(standby.is_standby_offline());
        assert_eq!(
            standby.standby_device_name.as_deref(),
            Some("xDuoo USB Audio 2.0")
        );
        assert_eq!(standby.runtime_fallback_reason, None);

        // If saved friendly name is missing or contains a raw GUID, falls back to clean label.
        let standby_raw_guid = classify_output_device_fallback(
            "wasapi/{0895ce88-4c5a-4d19-9e08-123456789abc}",
            Some("wasapi/{0895ce88-4c5a-4d19-9e08-123456789abc}"),
            "auto",
            false,
            false,
            false,
            None,
        );
        assert_eq!(standby_raw_guid.kind, OutputFallbackKind::StandbyOffline);
        assert_eq!(
            standby_raw_guid.standby_device_name.as_deref(),
            Some(DEFAULT_EXTERNAL_AUDIO_DEVICE_LABEL)
        );
        assert_eq!(standby_raw_guid.runtime_fallback_reason, None);
    }

    #[test]
    fn classify_fallback_reports_runtime_fallback_on_mid_playback_drop_or_exclusive_failure() {
        // Mid-playback USB cable unplug
        let mid_drop = classify_output_device_fallback(
            "wasapi/{0895ce88-4c5a-4d19-9e08-123456789abc}",
            Some("xDuoo XD05 Bal2"),
            "auto",
            false,
            true,
            false,
            None,
        );
        assert_eq!(mid_drop.kind, OutputFallbackKind::RuntimeFallback);
        assert!(mid_drop.is_runtime_fallback());
        assert_eq!(mid_drop.standby_device_name, None);
        let drop_msg = mid_drop
            .runtime_fallback_reason
            .expect("mid-playback drop reason");
        assert!(drop_msg.contains("xDuoo XD05 Bal2"));
        assert!(!drop_msg.contains("wasapi/"));
        assert!(!drop_msg.contains('{'));

        // WASAPI Exclusive lock contention / format init failure with raw GUID in mpv error text
        let excl_fail = classify_output_device_fallback(
            "wasapi/{0895ce88-4c5a-4d19-9e08-123456789abc}",
            Some("Topping D90SE"),
            "wasapi/{0895ce88-4c5a-4d19-9e08-123456789abc}",
            true,
            false,
            true,
            Some("无法锁定独占设备 wasapi/{0895ce88-4c5a-4d19-9e08-123456789abc}，已回退共享模式"),
        );
        assert_eq!(excl_fail.kind, OutputFallbackKind::RuntimeFallback);
        assert_eq!(excl_fail.standby_device_name, None);
        let excl_msg = excl_fail
            .runtime_fallback_reason
            .expect("exclusive failure reason");
        assert!(excl_msg.contains("Topping D90SE"));
        assert!(!excl_msg.contains("wasapi/"));
        assert!(!excl_msg.contains('{'));
    }

    #[test]
    fn idle_exclusive_release_lifecycle_pause_seek_and_resume_deterministic() {
        let ctrl = IdleExclusiveReleaseController::new(true, DEFAULT_IDLE_EXCLUSIVE_RELEASE_SECS);
        assert!(ctrl.is_enabled());
        assert_eq!(ctrl.threshold_ms(), 3_000);
        assert!(!ctrl.is_released());

        // Pause at t = 1_000ms on a virtual CUE track
        ctrl.notify_paused(
            1_000,
            r"E:\Masters\Bill Evans\Waltz for Debby.flac",
            48.25,
            120.0,
            Some(410.5),
        );
        // Repeated poll ticks calling notify_paused must NOT reset the 1_000ms anchor
        ctrl.notify_paused(
            2_500,
            r"E:\Masters\Bill Evans\Waltz for Debby.flac",
            48.25,
            120.0,
            Some(410.5),
        );

        // Before 3,000ms threshold: must not release
        assert_eq!(ctrl.poll_should_release(3_999, true, false), None);
        assert!(!ctrl.is_released());

        // Guards: shared mode or actively playing must not release
        assert_eq!(ctrl.poll_should_release(4_500, false, false), None);
        assert_eq!(ctrl.poll_should_release(4_500, true, true), None);
        assert!(!ctrl.is_released());

        // User drags seek bar during pre-release pause countdown
        ctrl.update_suspended_seek(64.75);

        // At t = 4_000ms (>= 1_000 + 3_000): transitions to released = true once
        let released_bm = ctrl
            .poll_should_release(4_000, true, false)
            .expect("should release WASAPI Exclusive lock at 3s threshold");
        assert!(ctrl.is_released());
        assert_eq!(
            released_bm,
            SuspendedExclusiveBookmark {
                file_path: r"E:\Masters\Bill Evans\Waltz for Debby.flac".to_string(),
                position_secs: 64.75,
                start_secs: 120.0,
                end_secs: Some(410.5),
                released_at_ms: 4_000,
            }
        );
        assert_eq!(ctrl.peek_bookmark().as_ref(), Some(&released_bm));

        // Subsequent polls while already released return None (idempotent)
        assert_eq!(ctrl.poll_should_release(4_250, true, false), None);
        assert!(ctrl.is_released());

        // User drags seek bar while paused & released: updates bookmark seamlessly
        ctrl.update_suspended_seek(92.125);
        assert_eq!(
            ctrl.peek_bookmark().map(|b| b.position_secs),
            Some(92.125)
        );

        // Disabling the preference while ALREADY released still preserves the resume bookmark!
        ctrl.set_enabled(false);
        assert!(!ctrl.is_enabled());
        assert!(ctrl.is_released());

        // User presses Play -> atomically consumes bookmark and clears `released`
        let resumed = ctrl
            .take_resume_bookmark()
            .expect("take suspended bookmark on Play");
        assert!(!ctrl.is_released());
        assert_eq!(resumed.position_secs, 92.125);
        assert_eq!(resumed.start_secs, 120.0);
        assert_eq!(resumed.end_secs, Some(410.5));
        assert_eq!(ctrl.take_resume_bookmark(), None);
    }

    #[test]
    fn idle_exclusive_release_resets_on_play_stop_track_change_and_thread_contention() {
        let ctrl = Arc::new(IdleExclusiveReleaseController::default());
        ctrl.set_threshold_secs(0); // 0 defaults to 3s
        assert_eq!(ctrl.threshold_ms(), 3_000);

        ctrl.notify_paused(500, r"E:\Music\Track01.dsf", 12.0, 0.0, None);
        ctrl.notify_playback_started();
        assert_eq!(ctrl.poll_should_release(10_000, true, false), None);

        ctrl.notify_paused(1_000, r"E:\Music\Track01.dsf", 15.5, 0.0, None);
        assert!(ctrl.poll_should_release(4_000, true, false).is_some());
        assert!(ctrl.is_released());

        // Track change / explicit stop clears released state immediately
        ctrl.notify_stopped_or_track_changed();
        assert!(!ctrl.is_released());
        assert_eq!(ctrl.take_resume_bookmark(), None);

        // Multi-threaded atomic take_resume_bookmark race test: exactly 1 thread wins
        ctrl.notify_paused(2_000, r"E:\Music\Track02.flac", 33.0, 0.0, None);
        assert!(ctrl.poll_should_release(5_500, true, false).is_some());

        let handles: Vec<_> = (0..8)
            .map(|_| {
                let c = Arc::clone(&ctrl);
                thread::spawn(move || c.take_resume_bookmark())
            })
            .collect();

        let winners: Vec<_> = handles
            .into_iter()
            .filter_map(|h| h.join().expect("thread join"))
            .collect();
        assert_eq!(winners.len(), 1);
        assert_eq!(winners[0].position_secs, 33.0);
        assert!(!ctrl.is_released());
        assert!(unix_now_ms() > 0);
    }

    #[test]
    fn idle_release_retains_sub_10ms_and_microsecond_positions_and_restores_on_failed_resume() {
        let ctrl = IdleExclusiveReleaseController::new(true, 3);

        // 1. Sub-10ms pause position (0.0045s) MUST NOT be rounded or dropped to 0.0s!
        ctrl.notify_paused(100, r"E:\Masters\Chopin.flac", 0.0045, 0.0, None);
        let bm_tiny = ctrl
            .poll_should_release(3_100, true, false)
            .expect("release at 3.0s");
        assert!((bm_tiny.position_secs - 0.0045).abs() < 1e-12);

        // Simulate failed DAC re-acquisition on Resume: restore_bookmark keeps exact timestamp intact!
        let taken = ctrl.take_resume_bookmark().expect("take tiny bookmark");
        assert!(!ctrl.is_released());
        ctrl.restore_bookmark(taken);
        assert!(ctrl.is_released());

        // User drags seek bar to microsecond-exact Hi-Res position while restored in standby
        ctrl.update_suspended_seek(142.837_512);
        let retaken = ctrl
            .take_resume_bookmark()
            .expect("retake restored bookmark");
        assert!((retaken.position_secs - 142.837_512).abs() < 1e-12);
        assert!(!ctrl.is_released());

        // 2. Mid-playback USB DAC hot-unplug message discloses self-healing pause protection cleanly
        let unplug = classify_output_device_fallback(
            "wasapi/{0895ce88-4c5a-4d19-9e08-123456789abc}",
            Some("Chord Mojo 2"),
            "auto",
            false,
            true,
            false,
            None,
        );
        assert!(unplug.is_runtime_fallback());
        let msg = unplug.runtime_fallback_reason.expect("unplug fallback msg");
        assert!(msg.contains("Chord Mojo 2"));
        assert!(msg.contains("暂停"));
        assert!(!msg.contains("wasapi/"));
        assert!(!msg.contains('{'));
    }
}
