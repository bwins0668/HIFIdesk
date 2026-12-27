//! Pure Reference Master A/B Comparison & Blind ABX State Manager.
//!
//! Strictly compares two untouched raw masters at a locked playback timestamp.
//! Zero EQ, zero DSP, zero loudness matching, and zero gain compensation —
//! audible level, dynamic range, and tonal differences between masterings
//! are preserved verbatim.

use std::path::Path;
use std::sync::{Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::audio::mpv::dsd_tier_label;
use crate::error::{AppError, AppResult};
use crate::models::LocalTrack;

/// Maximum character length for the directory/source prefix of `edition_label`
/// before ellipsis truncation (keeps the appended format/rate spec always visible).
const MAX_EDITION_PREFIX_CHARS: usize = 56;

/// One loaded master slot (A or B) in the reference A/B comparator.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AbCompareSlot {
    pub track: LocalTrack,
    pub edition_label: String,
    pub spec_badge: String,
    pub ram_ready: bool,
}

/// Single trial record in a blind ABX statistical listening session.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AbxTrialRecord {
    pub trial_index: u32,
    pub guess_slot: String,
    pub actual_slot: String,
    pub correct: bool,
}

/// Serializable snapshot of the reference A/B comparator state exposed to the UI.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AbCompareState {
    pub active: bool,
    pub slot_a: Option<AbCompareSlot>,
    pub slot_b: Option<AbCompareSlot>,
    pub current_slot: String,
    pub display_channel: String,
    pub blind_mode: bool,
    pub blind_revealed: bool,
    pub blind_swapped: bool,
    #[serde(default)]
    pub abx_active: bool,
    #[serde(default)]
    pub abx_listening_target: String,
    #[serde(default)]
    pub abx_trial_index: u32,
    #[serde(default)]
    pub abx_target_trials: u32,
    #[serde(default)]
    pub abx_completed_trials: u32,
    #[serde(default)]
    pub abx_correct_count: u32,
    #[serde(default)]
    pub abx_p_value: Option<f64>,
    #[serde(default)]
    pub abx_verdict_label: String,
    #[serde(default)]
    pub abx_completed: bool,
    #[serde(default)]
    pub abx_history: Vec<AbxTrialRecord>,
}

impl Default for AbCompareState {
    fn default() -> Self {
        Self {
            active: false,
            slot_a: None,
            slot_b: None,
            current_slot: "A".to_string(),
            display_channel: "A".to_string(),
            blind_mode: false,
            blind_revealed: false,
            blind_swapped: false,
            abx_active: false,
            abx_listening_target: String::new(),
            abx_trial_index: 0,
            abx_target_trials: 0,
            abx_completed_trials: 0,
            abx_correct_count: 0,
            abx_p_value: None,
            abx_verdict_label: String::new(),
            abx_completed: false,
            abx_history: Vec::new(),
        }
    }
}

/// Pure transport switch plan returned by [`AbCompareManager::plan_switch`].
///
/// Contains only the untouched target master track, the timestamp-locked seek
/// position (clamped safely within track bounds), the resolved slot (`"A"`/`"B"`),
/// and the updated [`AbCompareState`]. Never applies gain or EQ adjustments.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AbSwitchPlan {
    pub target_track: LocalTrack,
    pub seek_position_secs: f64,
    pub target_slot: String,
    pub state: AbCompareState,
}

/// Snapshot of the user's playback queue & transport position captured before entering
/// A/B Master Comparison mode so exiting A/B restores the original queue cleanly.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PreAbQueueSnapshot {
    pub queue: Vec<LocalTrack>,
    pub queue_index: usize,
    pub current_track: Option<LocalTrack>,
    pub position_secs: f64,
    pub is_playing: bool,
    pub loop_mode: String,
}

#[derive(Debug)]
struct AbCompareInner {
    slot_a: Option<AbCompareSlot>,
    slot_b: Option<AbCompareSlot>,
    current_slot: String,
    blind_mode: bool,
    blind_revealed: bool,
    blind_swapped: bool,
    blind_toggle_counter: u32,
    pre_ab_queue: Option<PreAbQueueSnapshot>,
    abx_active: bool,
    abx_listening_target: String,
    abx_trial_index: u32,
    abx_target_trials: u32,
    abx_current_x_slot: String,
    abx_completed: bool,
    abx_revealed: bool,
    abx_history: Vec<AbxTrialRecord>,
}

impl Default for AbCompareInner {
    fn default() -> Self {
        Self {
            slot_a: None,
            slot_b: None,
            current_slot: "A".to_string(),
            blind_mode: false,
            blind_revealed: false,
            blind_swapped: false,
            blind_toggle_counter: 0,
            pre_ab_queue: None,
            abx_active: false,
            abx_listening_target: String::new(),
            abx_trial_index: 0,
            abx_target_trials: 0,
            abx_current_x_slot: String::new(),
            abx_completed: false,
            abx_revealed: false,
            abx_history: Vec::new(),
        }
    }
}

impl AbCompareInner {
    fn reset_abx(&mut self) {
        self.abx_active = false;
        self.abx_listening_target.clear();
        self.abx_trial_index = 0;
        self.abx_target_trials = 0;
        self.abx_current_x_slot.clear();
        self.abx_completed = false;
        self.abx_revealed = false;
        self.abx_history.clear();
    }

    fn snapshot(&self) -> AbCompareState {
        let active = self.slot_a.is_some() && self.slot_b.is_some();
        let abx_unrevealed = self.abx_active && !self.abx_completed && !self.abx_revealed;

        // While an unrevealed ABX round is active, never expose the underlying A/B slot
        // corresponding to hidden X via `current_slot` or `display_channel`.
        let (current_slot, display_channel) = if abx_unrevealed {
            let masked_slot = match self.abx_listening_target.as_str() {
                "A" => "A".to_string(),
                "B" => "B".to_string(),
                _ => "X".to_string(),
            };
            let display = if self.abx_listening_target.is_empty() {
                "X".to_string()
            } else {
                self.abx_listening_target.clone()
            };
            (masked_slot, display)
        } else {
            let canonical = if self.current_slot == "B" {
                "B".to_string()
            } else {
                "A".to_string()
            };
            let display = compute_display_channel(
                &canonical,
                self.blind_mode,
                self.blind_revealed,
                self.blind_swapped,
            );
            (canonical, display)
        };

        let abx_completed_trials = self.abx_history.len() as u32;
        let abx_correct_count = self.abx_history.iter().filter(|r| r.correct).count() as u32;
        let abx_p_value = if abx_completed_trials > 0 {
            Some(abx_binomial_p_value(abx_correct_count, abx_completed_trials))
        } else {
            None
        };
        let abx_verdict_label = if self.abx_completed && abx_completed_trials > 0 {
            abx_verdict_for_p_value(abx_p_value.unwrap_or(1.0)).to_string()
        } else {
            String::new()
        };
        let abx_history = if self.abx_completed || self.abx_revealed {
            self.abx_history.clone()
        } else {
            self.abx_history
                .iter()
                .map(|rec| AbxTrialRecord {
                    trial_index: rec.trial_index,
                    guess_slot: rec.guess_slot.clone(),
                    actual_slot: "?".to_string(),
                    correct: rec.correct,
                })
                .collect()
        };

        AbCompareState {
            active,
            slot_a: self.slot_a.clone(),
            slot_b: self.slot_b.clone(),
            current_slot,
            display_channel,
            blind_mode: self.blind_mode,
            blind_revealed: self.blind_revealed,
            blind_swapped: self.blind_swapped,
            abx_active: self.abx_active,
            abx_listening_target: self.abx_listening_target.clone(),
            abx_trial_index: self.abx_trial_index,
            abx_target_trials: self.abx_target_trials,
            abx_completed_trials,
            abx_correct_count,
            abx_p_value,
            abx_verdict_label,
            abx_completed: self.abx_completed,
            abx_history,
        }
    }

    fn next_blind_swapped(&mut self) -> bool {
        self.blind_toggle_counter = self.blind_toggle_counter.wrapping_add(1);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.subsec_nanos())
            .unwrap_or(0);
        // Fold subsec_nanos across bit positions because Windows FILETIME ticks in
        // 100ns steps (leaving raw LSB often 0), then combine with the toggle counter.
        let mixed = nanos ^ (nanos >> 7) ^ (nanos >> 15) ^ (nanos >> 23);
        ((mixed.wrapping_add(self.blind_toggle_counter)) & 1) == 1
    }
}

fn roll_csprng_x_slot() -> String {
    if (uuid::Uuid::new_v4().as_bytes()[0] & 1) == 1 {
        "B".to_string()
    } else {
        "A".to_string()
    }
}

/// Exact one-tailed binomial p-value for a double-blind ABX session:
/// `P(X >= correct | n = trials, p = 0.5) = sum_{i = correct..=trials} C(trials, i) * 0.5^trials`.
///
/// Uses exact `u128` iterative binomial coefficients for `trials <= 100` (zero overflow, exact
/// integer numerators) and log-space summation for larger `trials`.
pub fn abx_binomial_p_value(correct: u32, trials: u32) -> f64 {
    if trials == 0 || correct == 0 {
        return 1.0;
    }
    if correct > trials {
        return 0.0;
    }

    if trials <= 100 {
        let n = trials as u128;
        let k = correct as u128;
        let mut comb: u128 = 1;
        let mut tail_sum: u128 = 0;
        for i in 0..=n {
            if i > 0 {
                comb = comb * (n - i + 1) / i;
            }
            if i >= k {
                tail_sum = tail_sum.saturating_add(comb);
            }
        }
        let p = (tail_sum as f64) * 0.5_f64.powi(trials as i32);
        return p.clamp(0.0, 1.0);
    }

    let n = trials as usize;
    let k = correct as usize;
    let mut ln_fact = vec![0.0_f64; n + 1];
    for i in 1..=n {
        ln_fact[i] = ln_fact[i - 1] + (i as f64).ln();
    }
    let n_ln2 = (trials as f64) * std::f64::consts::LN_2;
    let mut sum = 0.0_f64;
    for i in k..=n {
        let ln_term = ln_fact[n] - ln_fact[i] - ln_fact[n - i] - n_ln2;
        sum += ln_term.exp();
    }
    sum.clamp(0.0, 1.0)
}

/// Concise factual verdict for a completed ABX session given its one-tailed binomial `p_value`.
pub fn abx_verdict_for_p_value(p_value: f64) -> &'static str {
    if !p_value.is_finite() {
        return "未达统计显著";
    }
    if p_value < 0.05 {
        "差异可辨 (p < 0.05)"
    } else if p_value < 0.10 {
        "边界显著 (p < 0.10)"
    } else {
        "未达统计显著"
    }
}

/// Thread-safe manager coordinating A/B master slots, locked-timestamp switching,
/// and double-blind X/Y channel obfuscation.
#[derive(Debug)]
pub struct AbCompareManager {
    inner: Mutex<AbCompareInner>,
}

impl Default for AbCompareManager {
    fn default() -> Self {
        Self::new()
    }
}

impl AbCompareManager {
    /// Create a new empty `AbCompareManager`.
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(AbCompareInner::default()),
        }
    }

    fn lock_inner(&self) -> MutexGuard<'_, AbCompareInner> {
        self.inner.lock().unwrap_or_else(|err| err.into_inner())
    }

    /// Return the current immutable [`AbCompareState`] snapshot.
    pub fn state(&self) -> AbCompareState {
        self.lock_inner().snapshot()
    }

    /// Load a raw master track into slot `"A"`/`"a"` or `"B"`/`"b"`.
    ///
    /// Automatically normalizes virtual CUE slice bounds (`start_secs` / `end_secs`),
    /// derives `edition_label` and `spec_badge`, sets `active` once both slots are
    /// populated, and pins `current_slot` to the sole populated slot when only one
    /// slot is loaded.
    pub fn set_slot(
        &self,
        slot: &str,
        mut track: LocalTrack,
        ram_ready: bool,
    ) -> AppResult<AbCompareState> {
        let normalized = normalize_slot_name(slot)?;
        normalize_ab_track_bounds(&mut track);
        let edition_label = derive_edition_label(&track);
        let spec_badge = format_ab_spec_badge(&track);
        let slot_entry = AbCompareSlot {
            track,
            edition_label,
            spec_badge,
            ram_ready,
        };

        let mut inner = self.lock_inner();
        match normalized {
            "A" => inner.slot_a = Some(slot_entry),
            "B" => inner.slot_b = Some(slot_entry),
            _ => unreachable!(),
        }
        inner.reset_abx();

        match (&inner.slot_a, &inner.slot_b) {
            (Some(_), None) => inner.current_slot = "A".to_string(),
            (None, Some(_)) => inner.current_slot = "B".to_string(),
            (Some(_), Some(_)) => {
                if inner.current_slot != "A" && inner.current_slot != "B" {
                    inner.current_slot = "A".to_string();
                }
            }
            (None, None) => inner.current_slot = "A".to_string(),
        }

        Ok(inner.snapshot())
    }

    /// Update the RAM-resident readiness flag for slot `"A"`/`"a"` or `"B"`/`"b"`.
    pub fn set_slot_ram_ready(&self, slot: &str, ram_ready: bool) {
        let Ok(normalized) = normalize_slot_name(slot) else {
            return;
        };
        let mut inner = self.lock_inner();
        match normalized {
            "A" => {
                if let Some(slot_a) = inner.slot_a.as_mut() {
                    slot_a.ram_ready = ram_ready;
                }
            }
            "B" => {
                if let Some(slot_b) = inner.slot_b.as_mut() {
                    slot_b.ram_ready = ram_ready;
                }
            }
            _ => unreachable!(),
        }
    }

    /// Configure blind A/B mode (`X`/`Y` anonymization) and reveal state.
    ///
    /// - Turning `blind` ON from OFF generates a fresh non-predictable
    ///   `blind_swapped` mapping and sets `blind_revealed = false` (unless `reveal`
    ///   is also requested).
    /// - Passing `reveal = true` while blind mode is active sets `blind_revealed = true`
    ///   while preserving `blind_mode` and `blind_swapped` so the UI can reveal the
    ///   true `X`/`Y` -> `A`/`B` mapping.
    /// - Turning `blind` OFF (`blind = false, reveal = false`) resets `blind_mode`,
    ///   `blind_revealed`, and `blind_swapped` to `false`.
    pub fn set_blind_mode(&self, blind: bool, reveal: bool) -> AbCompareState {
        let mut inner = self.lock_inner();

        if inner.abx_active {
            if reveal {
                inner.abx_revealed = true;
            } else if !blind {
                inner.reset_abx();
                inner.blind_mode = false;
                inner.blind_revealed = false;
                inner.blind_swapped = false;
            }
            return inner.snapshot();
        }

        if reveal {
            if blind && !inner.blind_mode {
                inner.blind_mode = true;
                inner.blind_swapped = inner.next_blind_swapped();
                inner.blind_revealed = true;
            } else if inner.blind_mode {
                inner.blind_revealed = true;
            } else {
                inner.blind_mode = false;
                inner.blind_revealed = false;
                inner.blind_swapped = false;
            }
        } else if !blind {
            inner.blind_mode = false;
            inner.blind_revealed = false;
            inner.blind_swapped = false;
        } else if !inner.blind_mode {
            inner.blind_mode = true;
            inner.blind_swapped = inner.next_blind_swapped();
            inner.blind_revealed = false;
        } else if inner.blind_revealed {
            // Re-engaging blind mode after a reveal starts a fresh blind round.
            inner.blind_swapped = inner.next_blind_swapped();
            inner.blind_revealed = false;
        }

        inner.snapshot()
    }

    /// Deterministic test helper to pin `blind_swapped` without clock jitter.
    pub fn set_blind_swapped_for_test(&self, swapped: bool) {
        let mut inner = self.lock_inner();
        inner.blind_swapped = swapped;
    }

    /// Deterministic test helper to pin the hidden ABX `X` master slot (`"A"` or `"B"`).
    pub fn set_abx_x_slot_for_test(&self, slot: &str) {
        if let Ok(normalized) = normalize_slot_name(slot) {
            let mut inner = self.lock_inner();
            inner.abx_current_x_slot = normalized.to_string();
        }
    }

    /// Start a true double-blind ABX statistical listening session across `slot_a` and `slot_b`.
    ///
    /// - Requires both `slot_a` and `slot_b` to be populated.
    /// - Clamps `target_trials` into `3..=20` (default `5`).
    /// - Rolls an OS CSPRNG hidden `X` assignment (`"A"` or `"B"`) kept strictly private until
    ///   completion or explicit reveal.
    pub fn start_abx(&self, target_trials: Option<u32>) -> AppResult<AbCompareState> {
        let mut inner = self.lock_inner();
        if inner.slot_a.is_none() || inner.slot_b.is_none() {
            return Err(AppError::InvalidInput(
                "盲听 ABX 需要同时装入母带 A 和母带 B".to_string(),
            ));
        }

        inner.blind_mode = false;
        inner.blind_revealed = false;
        inner.blind_swapped = false;
        inner.reset_abx();

        inner.abx_active = true;
        inner.abx_target_trials = target_trials.unwrap_or(5).clamp(3, 20);
        inner.abx_trial_index = 1;
        inner.abx_current_x_slot = roll_csprng_x_slot();
        inner.abx_listening_target.clear();

        Ok(inner.snapshot())
    }

    /// Plan an untouched, timestamp-locked ABX audition switch for `"A"`, `"B"`, or hidden `"X"`.
    ///
    /// Resolves `"X"` privately to `abx_current_x_slot` inside the returned [`AbSwitchPlan`]
    /// for `libmpv` playback while keeping `plan.state` completely masked against leaking `X`.
    pub fn plan_abx_listen(
        &self,
        target: &str,
        current_position_secs: f64,
    ) -> AppResult<AbSwitchPlan> {
        let mut inner = self.lock_inner();
        if !inner.abx_active {
            return Err(AppError::InvalidInput("盲听 ABX 尚未开始".to_string()));
        }
        if inner.slot_a.is_none() || inner.slot_b.is_none() {
            return Err(AppError::InvalidInput(
                "盲听 ABX 需要同时装入母带 A 和母带 B".to_string(),
            ));
        }

        let normalized_target = match target.trim().to_ascii_uppercase().as_str() {
            "A" => "A",
            "B" => "B",
            "X" => "X",
            other => {
                return Err(AppError::InvalidInput(format!(
                    "无效的 ABX 试听目标 '{}'：仅支持 'A'、'B' 或 'X'",
                    other
                )));
            }
        };

        let resolved_slot: &'static str = match normalized_target {
            "A" => "A",
            "B" => "B",
            "X" => match inner.abx_current_x_slot.as_str() {
                "A" => "A",
                "B" => "B",
                _ => {
                    return Err(AppError::Internal(
                        "ABX 隐藏目标状态未初始化".to_string(),
                    ));
                }
            },
            _ => unreachable!(),
        };

        let target_track = match resolved_slot {
            "A" => inner
                .slot_a
                .as_ref()
                .ok_or_else(|| AppError::InvalidInput("A/B 槽位 A 未装入".to_string()))?
                .track
                .clone(),
            "B" => inner
                .slot_b
                .as_ref()
                .ok_or_else(|| AppError::InvalidInput("A/B 槽位 B 未装入".to_string()))?
                .track
                .clone(),
            _ => unreachable!(),
        };

        let safe_pos = if current_position_secs.is_finite() {
            current_position_secs.max(0.0)
        } else {
            0.0
        };
        let eff_duration = effective_track_duration_secs(&target_track);
        let seek_position_secs = if eff_duration > 0.3 {
            safe_pos.clamp(0.0, (eff_duration - 0.15).max(0.0))
        } else if eff_duration > 0.0 {
            safe_pos.clamp(0.0, eff_duration)
        } else {
            safe_pos
        };

        inner.abx_listening_target = normalized_target.to_string();
        inner.current_slot = resolved_slot.to_string();
        let state = inner.snapshot();

        Ok(AbSwitchPlan {
            target_track,
            seek_position_secs,
            target_slot: resolved_slot.to_string(),
            state,
        })
    }

    /// Submit a guess (`"A"` or `"B"`) for the current ABX trial.
    ///
    /// Records the true `actual_slot` internally (masked as `"?"` in snapshots until completion
    /// or explicit reveal). On the final trial, marks the session completed and revealed so exact
    /// one-tailed binomial `p_value`, verdict, and trial history become visible.
    pub fn submit_abx_guess(&self, guess: &str) -> AppResult<AbCompareState> {
        let mut inner = self.lock_inner();
        if !inner.abx_active {
            return Err(AppError::InvalidInput("盲听 ABX 尚未开始".to_string()));
        }
        if inner.abx_completed {
            return Err(AppError::InvalidInput(
                "当前盲听 ABX 已完成，请重新开始".to_string(),
            ));
        }

        let normalized_guess = normalize_slot_name(guess)?;
        let actual_slot = match inner.abx_current_x_slot.as_str() {
            "A" => "A",
            "B" => "B",
            _ => {
                return Err(AppError::Internal(
                    "ABX 隐藏目标状态未初始化".to_string(),
                ));
            }
        };

        let trial_index = if inner.abx_trial_index > 0 {
            inner.abx_trial_index
        } else {
            (inner.abx_history.len() as u32) + 1
        };
        let correct = normalized_guess == actual_slot;
        inner.abx_history.push(AbxTrialRecord {
            trial_index,
            guess_slot: normalized_guess.to_string(),
            actual_slot: actual_slot.to_string(),
            correct,
        });

        let completed_trials = inner.abx_history.len() as u32;
        if completed_trials >= inner.abx_target_trials {
            inner.abx_completed = true;
            inner.abx_revealed = true;
        } else {
            inner.abx_trial_index = completed_trials + 1;
            inner.abx_current_x_slot = roll_csprng_x_slot();
            inner.abx_listening_target.clear();
        }

        Ok(inner.snapshot())
    }

    /// Plan an untouched master switch at `current_position_secs`.
    ///
    /// - Requires both `slot_a` and `slot_b` to be populated.
    /// - `target = None` toggles `"A" <-> "B"`.
    /// - `target = Some("X" | "Y")` maps through `blind_swapped` back to `"A"`/`"B"`.
    /// - `target = Some("A" | "B")` selects that slot directly.
    /// - Clamps `seek_position_secs` safely inside the target master's duration.
    pub fn plan_switch(
        &self,
        target: Option<&str>,
        current_position_secs: f64,
    ) -> AppResult<AbSwitchPlan> {
        let mut inner = self.lock_inner();
        if inner.slot_a.is_none() || inner.slot_b.is_none() {
            return Err(AppError::InvalidInput(
                "A/B 对比需要同时装入母带 A 和母带 B".to_string(),
            ));
        }

        let target_slot = resolve_target_slot(target, &inner.current_slot, inner.blind_swapped)?;
        let target_track = match target_slot {
            "A" => inner
                .slot_a
                .as_ref()
                .ok_or_else(|| AppError::InvalidInput("A/B 槽位 A 未装入".to_string()))?
                .track
                .clone(),
            "B" => inner
                .slot_b
                .as_ref()
                .ok_or_else(|| AppError::InvalidInput("A/B 槽位 B 未装入".to_string()))?
                .track
                .clone(),
            _ => unreachable!(),
        };

        let safe_pos = if current_position_secs.is_finite() {
            current_position_secs.max(0.0)
        } else {
            0.0
        };
        let eff_duration = effective_track_duration_secs(&target_track);
        let seek_position_secs = if eff_duration > 0.3 {
            safe_pos.clamp(0.0, (eff_duration - 0.15).max(0.0))
        } else if eff_duration > 0.0 {
            safe_pos.clamp(0.0, eff_duration)
        } else {
            safe_pos
        };

        inner.current_slot = target_slot.to_string();
        let state = inner.snapshot();

        Ok(AbSwitchPlan {
            target_track,
            seek_position_secs,
            target_slot: target_slot.to_string(),
            state,
        })
    }

    /// Capture the user's pre-AB playback queue & transport position before entering A/B mode.
    ///
    /// Preserves the first captured snapshot across subsequent slot loads and A<->B switches
    /// so intermediate comparison tracks never clobber the user's original queue.
    pub fn save_pre_ab_queue(&self, mut snapshot: PreAbQueueSnapshot) {
        let mut inner = self.lock_inner();
        if inner.pre_ab_queue.is_some() {
            return;
        }
        if !snapshot.queue.is_empty() && snapshot.queue_index >= snapshot.queue.len() {
            snapshot.queue_index = snapshot.queue.len() - 1;
        } else if snapshot.queue.is_empty() {
            snapshot.queue_index = 0;
        }
        if !snapshot.position_secs.is_finite() || snapshot.position_secs < 0.0 {
            snapshot.position_secs = 0.0;
        }
        inner.pre_ab_queue = Some(snapshot);
    }

    /// Peek at the saved pre-AB playback queue snapshot, if one was captured.
    pub fn pre_ab_queue(&self) -> Option<PreAbQueueSnapshot> {
        self.lock_inner().pre_ab_queue.clone()
    }

    /// Take and clear the saved pre-AB playback queue snapshot.
    pub fn take_pre_ab_queue(&self) -> Option<PreAbQueueSnapshot> {
        self.lock_inner().pre_ab_queue.take()
    }

    /// Atomically exit A/B comparison mode (clearing both slots and blind state) and return
    /// the saved [`PreAbQueueSnapshot`] so the caller can restore the pre-AB playback queue.
    pub fn exit_and_restore_queue(&self) -> (AbCompareState, Option<PreAbQueueSnapshot>) {
        let mut inner = self.lock_inner();
        inner.slot_a = None;
        inner.slot_b = None;
        inner.current_slot = "A".to_string();
        inner.blind_mode = false;
        inner.blind_revealed = false;
        inner.blind_swapped = false;
        inner.reset_abx();
        let restored = inner.pre_ab_queue.take();
        (inner.snapshot(), restored)
    }

    /// Clear both A/B slots, blind mode state, and any saved pre-AB queue snapshot.
    pub fn clear(&self) -> AbCompareState {
        let mut inner = self.lock_inner();
        inner.slot_a = None;
        inner.slot_b = None;
        inner.current_slot = "A".to_string();
        inner.blind_mode = false;
        inner.blind_revealed = false;
        inner.blind_swapped = false;
        inner.reset_abx();
        inner.pre_ab_queue = None;
        inner.snapshot()
    }
}

/// Compute the exact underlying audio stream seek timestamp (in seconds) for a target master
/// given a sub-second track-relative position, accounting for virtual `.cue` slice `start_secs`
/// and `end_secs` boundaries without bleeding into the following CUE track.
pub fn resolve_absolute_stream_seek_secs(track: &LocalTrack, relative_position_secs: f64) -> f64 {
    let rel = if relative_position_secs.is_finite() {
        relative_position_secs.max(0.0)
    } else {
        0.0
    };
    let eff_dur = effective_track_duration_secs(track);
    let clamped_rel = if eff_dur > 0.3 {
        rel.clamp(0.0, (eff_dur - 0.15).max(0.0))
    } else if eff_dur > 0.0 {
        rel.clamp(0.0, eff_dur)
    } else {
        rel
    };
    if is_virtual_cue_slice(track) {
        let start = if track.start_secs.is_finite() {
            track.start_secs.max(0.0)
        } else {
            0.0
        };
        let abs = start + clamped_rel;
        if let Some(end) = track.end_secs.filter(|e| e.is_finite() && *e > start) {
            abs.min((end - 0.01).max(start))
        } else {
            abs
        }
    } else {
        clamped_rel
    }
}

fn is_virtual_cue_slice(track: &LocalTrack) -> bool {
    let Some(cue) = track.cue_path.as_deref().map(str::trim) else {
        return false;
    };
    !cue.is_empty() && !cue.to_ascii_lowercase().starts_with("sacd-iso://")
}

fn effective_track_duration_secs(track: &LocalTrack) -> f64 {
    let declared = if track.duration_secs.is_finite() && track.duration_secs > 0.0 {
        track.duration_secs
    } else {
        0.0
    };
    if is_virtual_cue_slice(track) {
        let start = if track.start_secs.is_finite() {
            track.start_secs.max(0.0)
        } else {
            0.0
        };
        if let Some(end) = track.end_secs.filter(|e| e.is_finite() && *e > start) {
            let slice_dur = end - start;
            return if declared > 0.0 {
                declared.min(slice_dur)
            } else {
                slice_dur
            };
        }
    }
    declared
}

fn normalize_ab_track_bounds(track: &mut LocalTrack) {
    if !track.start_secs.is_finite() || track.start_secs < 0.0 {
        track.start_secs = 0.0;
    }
    if is_virtual_cue_slice(track) {
        if let Some(end) = track.end_secs.filter(|e| e.is_finite() && *e > track.start_secs) {
            let slice_dur = end - track.start_secs;
            if !track.duration_secs.is_finite()
                || track.duration_secs <= 0.0
                || track.duration_secs > slice_dur
            {
                track.duration_secs = slice_dur;
            }
        }
    }
}

/// Format a concise audiophile technical spec badge for A/B master comparison
/// (e.g. `"FLAC 24bit/96kHz"`, `"WAV 16bit/44.1kHz"`, `"DSD64 2.8MHz"`).
pub fn format_ab_spec_badge(track: &LocalTrack) -> String {
    let raw_fmt = track.format.trim().to_ascii_uppercase();
    let upper = if raw_fmt.is_empty() {
        Path::new(&track.file_path)
            .extension()
            .and_then(|ext| ext.to_str())
            .map(|ext| ext.trim().to_ascii_uppercase())
            .filter(|ext| !ext.is_empty())
            .unwrap_or_else(|| "AUDIO".to_string())
    } else {
        raw_fmt
    };

    if is_dsd_format(&upper) {
        let tier = if track.sample_rate > 0 {
            dsd_tier_label(track.sample_rate).to_string()
        } else if upper.starts_with("DSD") && upper.len() > 3 {
            upper
        } else {
            "DSD64".to_string()
        };

        let mut parts = vec![tier];
        if track.sample_rate >= 1_000_000 {
            parts.push(format!("{:.1}MHz", track.sample_rate as f64 / 1_000_000.0));
        } else if track.sample_rate > 0 {
            parts.push(format_khz(track.sample_rate));
        }
        if track.channels > 2 {
            parts.push(format!("{}ch", track.channels));
        }
        return parts.join(" ");
    }

    let codec = match upper.as_str() {
        "AIF" => "AIFF".to_string(),
        _ => upper,
    };

    let mut parts = vec![codec];
    if track.bit_depth > 0 && track.sample_rate > 0 {
        parts.push(format!(
            "{}bit/{}",
            track.bit_depth,
            format_khz(track.sample_rate)
        ));
    } else if track.sample_rate > 0 {
        parts.push(format_khz(track.sample_rate));
    } else if track.bit_depth > 0 {
        parts.push(format!("{}bit", track.bit_depth));
    }

    if track.channels > 2 {
        parts.push(format!("{}ch", track.channels));
    }

    parts.join(" ")
}

/// Derive a clean human-readable edition label from the track's parent directory
/// name combined with its format/rate spec badge.
pub fn derive_edition_label(track: &LocalTrack) -> String {
    let spec_badge = format_ab_spec_badge(track);
    let source_label = extract_parent_dir_label(&track.file_path)
        .or_else(|| {
            let title = track.title.trim();
            if title.is_empty() {
                None
            } else {
                Some(title.to_string())
            }
        })
        .or_else(|| {
            Path::new(&track.file_path)
                .file_stem()
                .and_then(|s| s.to_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        });

    match source_label {
        Some(raw_label) => {
            let prefix = truncate_chars(&raw_label, MAX_EDITION_PREFIX_CHARS);
            if spec_badge.is_empty()
                || prefix
                    .to_ascii_lowercase()
                    .contains(&spec_badge.to_ascii_lowercase())
            {
                prefix
            } else {
                format!("{} · {}", prefix, spec_badge)
            }
        }
        None => spec_badge,
    }
}

fn normalize_slot_name(slot: &str) -> AppResult<&'static str> {
    match slot.trim().to_ascii_uppercase().as_str() {
        "A" => Ok("A"),
        "B" => Ok("B"),
        other => Err(AppError::InvalidInput(format!(
            "无效的 A/B 槽位 '{}'：仅支持 'A' 或 'B'",
            other
        ))),
    }
}

fn resolve_target_slot(
    target: Option<&str>,
    current_slot: &str,
    blind_swapped: bool,
) -> AppResult<&'static str> {
    match target {
        None => Ok(if current_slot == "A" { "B" } else { "A" }),
        Some(raw) => match raw.trim().to_ascii_uppercase().as_str() {
            "A" => Ok("A"),
            "B" => Ok("B"),
            "X" => Ok(if blind_swapped { "B" } else { "A" }),
            "Y" => Ok(if blind_swapped { "A" } else { "B" }),
            other => Err(AppError::InvalidInput(format!(
                "无效的 A/B 切换目标 '{}'：仅支持 'A'、'B'、'X' 或 'Y'",
                other
            ))),
        },
    }
}

fn compute_display_channel(
    current_slot: &str,
    blind_mode: bool,
    blind_revealed: bool,
    blind_swapped: bool,
) -> String {
    let canonical = if current_slot == "B" { "B" } else { "A" };
    if !blind_mode || blind_revealed {
        return canonical.to_string();
    }
    match (canonical, blind_swapped) {
        ("A", false) | ("B", true) => "X".to_string(),
        ("B", false) | ("A", true) => "Y".to_string(),
        _ => "X".to_string(),
    }
}

fn is_dsd_format(upper: &str) -> bool {
    upper.starts_with("DSD") || upper == "DSF" || upper == "DFF" || upper == "SACD"
}

fn format_khz(sample_rate: u32) -> String {
    if sample_rate % 1000 == 0 {
        format!("{}kHz", sample_rate / 1000)
    } else {
        let khz = format!("{:.1}", sample_rate as f64 / 1000.0);
        format!("{}kHz", khz.trim_end_matches(".0"))
    }
}

fn extract_parent_dir_label(file_path: &str) -> Option<String> {
    let segments: Vec<&str> = file_path
        .trim()
        .split(|c| c == '/' || c == '\\')
        .map(str::trim)
        .filter(|seg| !seg.is_empty() && *seg != "." && *seg != "..")
        .filter(|seg| {
            // Skip Windows drive prefixes like "C:" or "E:"
            !(seg.len() == 2 && seg.as_bytes()[0].is_ascii_alphabetic() && seg.as_bytes()[1] == b':')
        })
        .collect();

    if segments.len() < 2 {
        return None;
    }

    let parent = segments[segments.len() - 2];
    if is_generic_disc_dir(parent) && segments.len() >= 3 {
        let grandparent = segments[segments.len() - 3];
        return Some(format!("{} / {}", grandparent, parent));
    }

    Some(parent.to_string())
}

fn is_generic_disc_dir(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    for prefix in ["cd", "disc", "disk", "side"] {
        if let Some(rest) = lower.strip_prefix(prefix) {
            let suffix = rest.trim_start_matches(|c: char| c == ' ' || c == '-' || c == '_');
            if !suffix.is_empty()
                && suffix.len() <= 3
                && suffix.chars().all(|c| c.is_ascii_alphanumeric())
            {
                return true;
            }
        }
    }
    false
}

fn truncate_chars(input: &str, max_chars: usize) -> String {
    let trimmed = input.trim();
    if trimmed.chars().count() <= max_chars {
        return trimmed.to_string();
    }
    let keep = max_chars.saturating_sub(1);
    let prefix: String = trimmed.chars().take(keep).collect();
    format!("{}…", prefix.trim_end())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_track(
        id: &str,
        title: &str,
        file_path: &str,
        format: &str,
        sample_rate: u32,
        bit_depth: u16,
        duration_secs: f64,
    ) -> LocalTrack {
        LocalTrack {
            id: id.to_string(),
            album_id: format!("album-{}", id),
            disc_no: 1,
            track_no: 1,
            title: title.to_string(),
            artist: "Miles Davis".to_string(),
            file_path: file_path.to_string(),
            cue_path: None,
            start_secs: 0.0,
            end_secs: None,
            duration_secs,
            format: format.to_string(),
            sample_rate,
            bit_depth,
            channels: 2,
            bitrate_kbps: 0,
            is_favorite: false,
            cover_path: None,
            ..Default::default()
        }
    }

    #[test]
    fn manager_is_send_and_sync_with_clean_defaults() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<AbCompareManager>();

        let manager = AbCompareManager::default();
        let state = manager.state();
        assert!(!state.active);
        assert!(state.slot_a.is_none());
        assert!(state.slot_b.is_none());
        assert_eq!(state.current_slot, "A");
        assert_eq!(state.display_channel, "A");
        assert!(!state.blind_mode);
        assert!(!state.blind_revealed);
        assert!(!state.blind_swapped);
    }

    #[test]
    fn set_slot_tracks_single_and_dual_slot_activation() {
        let manager = AbCompareManager::new();
        let track_b = make_track(
            "b",
            "So What",
            r"E:\Music\Kind of Blue (2013 Remaster)\01.flac",
            "FLAC",
            96_000,
            24,
            562.0,
        );
        let state = manager.set_slot("b", track_b, false).unwrap();
        assert!(!state.active);
        assert!(state.slot_a.is_none());
        assert!(state.slot_b.is_some());
        assert_eq!(state.current_slot, "B");
        assert_eq!(state.display_channel, "B");

        let track_a = make_track(
            "a",
            "So What",
            r"E:\Music\Kind of Blue (1997 CD)\01.flac",
            "FLAC",
            44_100,
            16,
            562.0,
        );
        let state = manager.set_slot("A", track_a, true).unwrap();
        assert!(state.active);
        assert!(state.slot_a.as_ref().unwrap().ram_ready);
        assert!(!state.slot_b.as_ref().unwrap().ram_ready);
        assert_eq!(state.current_slot, "B");

        manager.set_slot_ram_ready("b", true);
        assert!(manager.state().slot_b.as_ref().unwrap().ram_ready);

        let err = manager.set_slot(
            "C",
            make_track("c", "Invalid", "01.flac", "FLAC", 44_100, 16, 100.0),
            false,
        );
        assert!(err.is_err());
    }

    #[test]
    fn plan_switch_toggles_selects_and_clamps_timestamps() {
        let manager = AbCompareManager::new();
        let track_a = make_track(
            "a",
            "Master A",
            r"D:\Masters\Original 1987\01.wav",
            "WAV",
            44_100,
            16,
            120.0,
        );
        let track_b = make_track(
            "b",
            "Master B",
            r"D:\Masters\Remaster 2024\01.flac",
            "FLAC",
            96_000,
            24,
            100.0,
        );

        manager.set_slot("A", track_a, true).unwrap();
        assert!(manager.plan_switch(None, 10.0).is_err());

        manager.set_slot("B", track_b, true).unwrap();

        // Toggle A -> B with timestamp exceeding B's duration (clamps to 100.0 - 0.15 = 99.85).
        let plan_b = manager.plan_switch(None, 115.0).unwrap();
        assert_eq!(plan_b.target_slot, "B");
        assert_eq!(plan_b.target_track.id, "b");
        assert!((plan_b.seek_position_secs - 99.85).abs() < 1e-6);
        assert_eq!(plan_b.state.current_slot, "B");

        // Toggle B -> A at normal mid-track timestamp.
        let plan_a = manager.plan_switch(None, 42.25).unwrap();
        assert_eq!(plan_a.target_slot, "A");
        assert_eq!(plan_a.target_track.id, "a");
        assert!((plan_a.seek_position_secs - 42.25).abs() < 1e-6);

        // Negative and NaN positions clamp to 0.0.
        let plan_neg = manager.plan_switch(Some("b"), -4.5).unwrap();
        assert_eq!(plan_neg.seek_position_secs, 0.0);
        let plan_nan = manager.plan_switch(Some("a"), f64::NAN).unwrap();
        assert_eq!(plan_nan.seek_position_secs, 0.0);

        // Very short / unknown duration (<= 0.3s) uses position.max(0.0).
        let short_track = make_track("short", "Short", "short.flac", "FLAC", 44_100, 16, 0.2);
        manager.set_slot("B", short_track, false).unwrap();
        let plan_short = manager.plan_switch(Some("B"), 0.12).unwrap();
        assert!((plan_short.seek_position_secs - 0.12).abs() < 1e-6);
    }

    #[test]
    fn blind_mode_obfuscates_channels_and_preserves_mapping_on_reveal() {
        let manager = AbCompareManager::new();
        let track_a = make_track("a", "A", r"E:\Editions\Press A\01.flac", "FLAC", 96_000, 24, 240.0);
        let track_b = make_track("b", "B", r"E:\Editions\Press B\01.dsf", "DSF", 2_822_400, 1, 240.0);
        manager.set_slot("A", track_a, true).unwrap();
        manager.set_slot("B", track_b, true).unwrap();

        // Enable blind mode and pin swapped = true deterministically.
        let blind = manager.set_blind_mode(true, false);
        assert!(blind.blind_mode);
        assert!(!blind.blind_revealed);

        manager.set_blind_swapped_for_test(true);
        let swapped_state = manager.state();
        assert_eq!(swapped_state.current_slot, "A");
        assert_eq!(swapped_state.display_channel, "Y");

        // Selecting "X" while swapped must switch to underlying slot "B" and display "X".
        let plan_x = manager.plan_switch(Some("X"), 50.0).unwrap();
        assert_eq!(plan_x.target_slot, "B");
        assert_eq!(plan_x.target_track.id, "b");
        assert_eq!(plan_x.state.current_slot, "B");
        assert_eq!(plan_x.state.display_channel, "X");

        // Selecting "Y" while swapped must switch to underlying slot "A" and display "Y".
        let plan_y = manager.plan_switch(Some("y"), 60.0).unwrap();
        assert_eq!(plan_y.target_slot, "A");
        assert_eq!(plan_y.state.display_channel, "Y");

        // Reveal keeps blind_mode and blind_swapped intact, showing true channel "A".
        let revealed = manager.set_blind_mode(true, true);
        assert!(revealed.blind_mode);
        assert!(revealed.blind_revealed);
        assert!(revealed.blind_swapped);
        assert_eq!(revealed.display_channel, "A");

        // Disabling blind mode resets all blind flags.
        let off = manager.set_blind_mode(false, false);
        assert!(!off.blind_mode);
        assert!(!off.blind_revealed);
        assert!(!off.blind_swapped);
        assert_eq!(off.display_channel, "A");

        // Test unswapped mapping (A -> X, B -> Y).
        manager.set_blind_mode(true, false);
        manager.set_blind_swapped_for_test(false);
        let plan_unswapped_y = manager.plan_switch(Some("Y"), 15.0).unwrap();
        assert_eq!(plan_unswapped_y.target_slot, "B");
        assert_eq!(plan_unswapped_y.state.display_channel, "Y");
    }

    #[test]
    fn clear_resets_slots_and_blind_state() {
        let manager = AbCompareManager::new();
        let track_a = make_track("a", "A", r"E:\A\01.flac", "FLAC", 96_000, 24, 180.0);
        let track_b = make_track("b", "B", r"E:\B\01.flac", "FLAC", 192_000, 24, 180.0);
        manager.set_slot("A", track_a, true).unwrap();
        manager.set_slot("B", track_b, true).unwrap();
        manager.set_blind_mode(true, false);
        manager.set_blind_swapped_for_test(true);

        let cleared = manager.clear();
        assert!(!cleared.active);
        assert!(cleared.slot_a.is_none());
        assert!(cleared.slot_b.is_none());
        assert_eq!(cleared.current_slot, "A");
        assert_eq!(cleared.display_channel, "A");
        assert!(!cleared.blind_mode);
        assert!(!cleared.blind_revealed);
        assert!(!cleared.blind_swapped);
    }

    #[test]
    fn format_ab_spec_badge_handles_pcm_and_dsd() {
        let flac_96 = make_track("1", "T", "01.flac", "flac", 96_000, 24, 100.0);
        assert_eq!(format_ab_spec_badge(&flac_96), "FLAC 24bit/96kHz");

        let wav_44 = make_track("2", "T", "01.wav", "WAV", 44_100, 16, 100.0);
        assert_eq!(format_ab_spec_badge(&wav_44), "WAV 16bit/44.1kHz");

        let aiff_192 = make_track("3", "T", "01.aif", "aif", 192_000, 24, 100.0);
        assert_eq!(format_ab_spec_badge(&aiff_192), "AIFF 24bit/192kHz");

        let dsd64 = make_track("4", "T", "01.dsf", "DSF", 2_822_400, 1, 100.0);
        assert_eq!(format_ab_spec_badge(&dsd64), "DSD64 2.8MHz");

        let dsd128 = make_track("5", "T", "01.dff", "DFF", 5_644_800, 1, 100.0);
        assert_eq!(format_ab_spec_badge(&dsd128), "DSD128 5.6MHz");

        let dsd256 = make_track("6", "T", "01.dsf", "DSD", 11_289_600, 1, 100.0);
        assert_eq!(format_ab_spec_badge(&dsd256), "DSD256 11.3MHz");

        let fallback = make_track("7", "T", r"E:\Music\track.flac", "", 88_200, 24, 100.0);
        assert_eq!(format_ab_spec_badge(&fallback), "FLAC 24bit/88.2kHz");
    }

    #[test]
    fn derive_edition_label_uses_parent_dir_disc_context_and_spec() {
        let regular = make_track(
            "1",
            "So What",
            r"E:\Music\Kind of Blue (1997 Master)\01.flac",
            "FLAC",
            96_000,
            24,
            300.0,
        );
        assert_eq!(
            derive_edition_label(&regular),
            "Kind of Blue (1997 Master) · FLAC 24bit/96kHz"
        );

        let multi_disc = make_track(
            "2",
            "Speak to Me",
            r"E:\Music\DSOTM [SACD Japan]\Disc 1\01.dsf",
            "DSF",
            2_822_400,
            1,
            240.0,
        );
        assert_eq!(
            derive_edition_label(&multi_disc),
            "DSOTM [SACD Japan] / Disc 1 · DSD64 2.8MHz"
        );

        let bare = make_track("3", "Solo Master", r"E:\01.wav", "WAV", 44_100, 16, 120.0);
        assert_eq!(derive_edition_label(&bare), "Solo Master · WAV 16bit/44.1kHz");
    }

    #[test]
    fn state_serializes_with_camel_case_fields() {
        let manager = AbCompareManager::new();
        let track_a = make_track("a", "A", r"E:\Editions\Orig\01.flac", "FLAC", 96_000, 24, 200.0);
        let state = manager.set_slot("A", track_a, true).unwrap();
        let json = serde_json::to_value(&state).unwrap();

        assert_eq!(json["active"], serde_json::json!(false));
        assert_eq!(json["currentSlot"], serde_json::json!("A"));
        assert_eq!(json["displayChannel"], serde_json::json!("A"));
        assert_eq!(json["blindMode"], serde_json::json!(false));
        assert_eq!(json["blindRevealed"], serde_json::json!(false));
        assert_eq!(json["blindSwapped"], serde_json::json!(false));
        assert_eq!(json["slotA"]["specBadge"], serde_json::json!("FLAC 24bit/96kHz"));
        assert_eq!(json["slotA"]["ramReady"], serde_json::json!(true));
        assert!(json["slotB"].is_null());

        let roundtrip: AbCompareState = serde_json::from_value(json).unwrap();
        assert_eq!(roundtrip.current_slot, "A");
        assert_eq!(roundtrip.slot_a.unwrap().spec_badge, "FLAC 24bit/96kHz");
    }

    #[test]
    fn sub_second_cue_slice_cross_sample_rate_switch_and_pre_ab_queue_restore() {
        let manager = AbCompareManager::new();

        // Save user's pre-AB playback queue before loading A/B comparison masters.
        let orig_q1 = make_track("q1", "Album Track 1", r"E:\Lib\01.flac", "FLAC", 44_100, 16, 210.0);
        let orig_q2 = make_track("q2", "Album Track 2", r"E:\Lib\02.flac", "FLAC", 44_100, 16, 195.0);
        manager.save_pre_ab_queue(PreAbQueueSnapshot {
            queue: vec![orig_q1.clone(), orig_q2.clone()],
            queue_index: 1,
            current_track: Some(orig_q2.clone()),
            position_secs: 73.418,
            is_playing: true,
            loop_mode: "list".to_string(),
        });
        // Subsequent save_pre_ab_queue calls during active A/B switching must NOT clobber original queue!
        manager.save_pre_ab_queue(PreAbQueueSnapshot {
            queue: vec![orig_q1.clone()],
            queue_index: 0,
            current_track: Some(orig_q1.clone()),
            position_secs: 0.0,
            is_playing: false,
            loop_mode: "one".to_string(),
        });

        // Slot A: 44.1 kHz Red Book CUE virtual slice [185.400s .. 395.400s] (slice duration = 210.0s),
        // even if track.duration_secs was mistakenly populated with the whole-disc 2800.0s duration!
        let mut cue_slot_a = make_track(
            "cue_a",
            "Time (1983 JP First Press)",
            r"E:\Masters\DSOTM_JP\CDImage.wav",
            "WAV",
            44_100,
            16,
            2800.0,
        );
        cue_slot_a.cue_path = Some(r"E:\Masters\DSOTM_JP\CDImage.cue".to_string());
        cue_slot_a.start_secs = 185.400;
        cue_slot_a.end_secs = Some(395.400);

        // Slot B: 192 kHz / 24-bit Hi-Res standalone track (duration = 209.600s)
        let hires_slot_b = make_track(
            "hires_b",
            "Time (2011 Immersion 24/192)",
            r"E:\Masters\DSOTM_24_192\04 - Time.flac",
            "FLAC",
            192_000,
            24,
            209.600,
        );

        manager.set_slot("A", cue_slot_a, true).unwrap();
        manager.set_slot("B", hires_slot_b, true).unwrap();

        // Exact sub-second relative position (64.7392s) preserved verbatim when switching A -> B (44.1k -> 192k)
        let to_b = manager.plan_switch(Some("B"), 64.7392).unwrap();
        assert_eq!(to_b.target_slot, "B");
        assert!((to_b.seek_position_secs - 64.7392).abs() < 1e-9);
        assert!(
            (resolve_absolute_stream_seek_secs(&to_b.target_track, to_b.seek_position_secs)
                - 64.7392)
                .abs()
                < 1e-9
        );

        // Switching B -> A at 64.7392s preserves exact sub-second offset and maps to `185.400 + 64.7392 = 250.1392s`
        let to_a = manager.plan_switch(Some("A"), 64.7392).unwrap();
        assert_eq!(to_a.target_slot, "A");
        assert!((to_a.seek_position_secs - 64.7392).abs() < 1e-9);
        assert!(
            (resolve_absolute_stream_seek_secs(&to_a.target_track, to_a.seek_position_secs)
                - (185.400 + 64.7392))
                .abs()
                < 1e-9
        );

        // Position exceeding CUE slice duration (e.g. 240.0s > 210.0s slice) MUST clamp to `210.0 - 0.15 = 209.85s`
        // so seeking never bleeds past `end_secs` (395.400s) into the next CUE track!
        let clamped_a = manager.plan_switch(Some("A"), 240.0).unwrap();
        assert!((clamped_a.seek_position_secs - 209.85).abs() < 1e-6);
        assert!(
            resolve_absolute_stream_seek_secs(&clamped_a.target_track, clamped_a.seek_position_secs)
                < 395.400
        );

        // Exiting A/B cleanly clears comparator state and restores exact pre-AB playback queue & sub-second position.
        let (exited_state, restored) = manager.exit_and_restore_queue();
        assert!(!exited_state.active);
        assert!(exited_state.slot_a.is_none());
        assert!(exited_state.slot_b.is_none());
        let snap = restored.expect("restored pre-AB queue");
        assert_eq!(snap.queue.len(), 2);
        assert_eq!(snap.queue_index, 1);
        assert_eq!(snap.current_track.unwrap().id, "q2");
        assert!((snap.position_secs - 73.418).abs() < 1e-9);
        assert!(snap.is_playing);
        assert_eq!(snap.loop_mode, "list");
        assert!(manager.pre_ab_queue().is_none());
    }

    #[test]
    fn abx_binomial_p_value_matches_exact_one_tailed_distribution() {
        assert!((abx_binomial_p_value(5, 5) - 0.03125).abs() < 1e-12);
        assert!(abx_binomial_p_value(5, 5) < 0.05);
        assert!((abx_binomial_p_value(9, 10) - 0.0107421875).abs() < 1e-12);
        assert!((abx_binomial_p_value(5, 10) - 0.623046875).abs() < 1e-12);
        assert!((abx_binomial_p_value(10, 10) - 0.0009765625).abs() < 1e-12);
        assert!((abx_binomial_p_value(8, 10) - 0.0546875).abs() < 1e-12);
        assert_eq!(abx_binomial_p_value(0, 5), 1.0);
        assert_eq!(abx_binomial_p_value(0, 0), 1.0);
        assert_eq!(abx_binomial_p_value(6, 5), 0.0);

        // Large n <= 50 runs cleanly without overflow.
        let p_mid_50 = abx_binomial_p_value(25, 50);
        assert!(p_mid_50 > 0.55 && p_mid_50 < 0.56);
        let p_all_50 = abx_binomial_p_value(50, 50);
        assert!(p_all_50 > 0.0 && p_all_50 < 1e-14);

        assert_eq!(abx_verdict_for_p_value(0.03125), "差异可辨 (p < 0.05)");
        assert_eq!(abx_verdict_for_p_value(0.0546875), "边界显著 (p < 0.10)");
        assert_eq!(abx_verdict_for_p_value(0.623046875), "未达统计显著");
    }

    #[test]
    fn abx_full_five_trial_workflow_masks_hidden_x_until_completion() {
        let manager = AbCompareManager::new();
        let track_a = make_track(
            "abx-a",
            "So What (1959 Mono)",
            r"E:\Masters\KOB_1959\01.flac",
            "FLAC",
            44_100,
            16,
            240.0,
        );
        let track_b = make_track(
            "abx-b",
            "So What (2013 Remaster)",
            r"E:\Masters\KOB_2013\01.flac",
            "FLAC",
            192_000,
            24,
            240.0,
        );

        // Starting ABX without both slots fails cleanly.
        manager.set_slot("A", track_a.clone(), true).unwrap();
        assert!(manager.start_abx(Some(5)).is_err());
        assert!(manager.plan_abx_listen("X", 10.0).is_err());
        assert!(manager.submit_abx_guess("A").is_err());

        manager.set_slot("B", track_b.clone(), true).unwrap();

        let started = manager.start_abx(Some(5)).unwrap();
        assert!(started.abx_active);
        assert_eq!(started.abx_trial_index, 1);
        assert_eq!(started.abx_target_trials, 5);
        assert_eq!(started.abx_completed_trials, 0);
        assert_eq!(started.abx_correct_count, 0);
        assert!(started.abx_p_value.is_none());
        assert_eq!(started.abx_verdict_label, "");
        assert!(!started.abx_completed);
        assert!(started.abx_history.is_empty());

        // Pin deterministic hidden X assignments for all 5 trials and verify zero leak before completion.
        let hidden_sequence = ["B", "A", "B", "A", "B"];
        for (idx, &expected_x) in hidden_sequence.iter().enumerate() {
            manager.set_abx_x_slot_for_test(expected_x);

            // Listening to hidden X resolves to the real slot internally, but serialized state masks it.
            let plan_x = manager.plan_abx_listen("x", 42.5 + idx as f64).unwrap();
            assert_eq!(plan_x.target_slot, expected_x);
            assert_eq!(
                plan_x.target_track.id,
                if expected_x == "A" { "abx-a" } else { "abx-b" }
            );
            assert!((plan_x.seek_position_secs - (42.5 + idx as f64)).abs() < 1e-9);

            let listen_json = serde_json::to_value(&plan_x.state).unwrap();
            assert_eq!(listen_json["abxListeningTarget"], serde_json::json!("X"));
            assert_eq!(listen_json["currentSlot"], serde_json::json!("X"));
            assert_eq!(listen_json["displayChannel"], serde_json::json!("X"));
            let listen_json_str = listen_json.to_string();
            assert!(!listen_json_str.contains("abxCurrentXSlot"));
            assert!(!listen_json_str.contains("abx_current_x_slot"));

            // Listening to reference A / B directly resolves to A / B cleanly.
            let plan_a = manager.plan_abx_listen("A", 43.0).unwrap();
            assert_eq!(plan_a.target_slot, "A");
            assert_eq!(plan_a.state.abx_listening_target, "A");

            let plan_b = manager.plan_abx_listen("B", 44.0).unwrap();
            assert_eq!(plan_b.target_slot, "B");
            assert_eq!(plan_b.state.abx_listening_target, "B");

            let after_guess = manager.submit_abx_guess(expected_x).unwrap();
            let guess_json = serde_json::to_value(&after_guess).unwrap();

            if idx < 4 {
                assert!(!after_guess.abx_completed);
                assert_eq!(after_guess.abx_trial_index, (idx + 2) as u32);
                assert_eq!(after_guess.abx_completed_trials, (idx + 1) as u32);
                assert_eq!(after_guess.abx_correct_count, (idx + 1) as u32);
                assert_eq!(after_guess.abx_verdict_label, "");
                assert_eq!(after_guess.abx_listening_target, "");

                // Every completed trial's actualSlot MUST remain masked as "?" before completion.
                let history_arr = guess_json["abxHistory"].as_array().unwrap();
                assert_eq!(history_arr.len(), idx + 1);
                for rec in history_arr {
                    assert_eq!(rec["actualSlot"], serde_json::json!("?"));
                }
            } else {
                // Final trial completes and unmasks full history + exact binomial p-value + verdict.
                assert!(after_guess.abx_completed);
                assert_eq!(after_guess.abx_completed_trials, 5);
                assert_eq!(after_guess.abx_correct_count, 5);
                let p = after_guess.abx_p_value.expect("p-value computed");
                assert!((p - 0.03125).abs() < 1e-12);
                assert_eq!(after_guess.abx_verdict_label, "差异可辨 (p < 0.05)");

                let history_arr = guess_json["abxHistory"].as_array().unwrap();
                assert_eq!(history_arr.len(), 5);
                for (i, rec) in history_arr.iter().enumerate() {
                    assert_eq!(rec["trialIndex"], serde_json::json!((i + 1) as u32));
                    assert_eq!(rec["guessSlot"], serde_json::json!(hidden_sequence[i]));
                    assert_eq!(rec["actualSlot"], serde_json::json!(hidden_sequence[i]));
                    assert_eq!(rec["correct"], serde_json::json!(true));
                }
            }
        }

        // Submitting after completion is rejected.
        assert!(manager.submit_abx_guess("A").is_err());

        // Exiting ABX cleanly via set_blind_mode(false, false).
        let exited = manager.set_blind_mode(false, false);
        assert!(!exited.abx_active);
        assert!(exited.abx_history.is_empty());
        assert_eq!(exited.abx_target_trials, 0);

        // Verify mid-session reveal via set_blind_mode(true, true) and reset on set_slot().
        let round2 = manager.start_abx(Some(3)).unwrap();
        assert_eq!(round2.abx_target_trials, 3);
        manager.set_abx_x_slot_for_test("A");
        let mid = manager.submit_abx_guess("B").unwrap();
        assert_eq!(mid.abx_history[0].actual_slot, "?");
        assert!(!mid.abx_history[0].correct);

        let revealed_mid = manager.set_blind_mode(true, true);
        assert!(revealed_mid.abx_active);
        assert_eq!(revealed_mid.abx_history[0].actual_slot, "A");

        // Changing a slot cleanly resets ABX state.
        let reset_by_slot = manager.set_slot("A", track_a, true).unwrap();
        assert!(!reset_by_slot.abx_active);
        assert!(reset_by_slot.abx_history.is_empty());
    }
}
