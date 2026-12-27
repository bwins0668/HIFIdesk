//! Sample-Time-Aligned Pressing A/B Reference Comparator (Zero Gain / Zero EQ).
//!
//! Allows instantaneous A/B switching between two pressings / master editions of a track
//! (e.g., Japan 1st Press CD vs SHM-SACD vs 24/192 Studio Master) at the exact locked
//! playback timestamp `position_secs`, with optional true blind listening mode (`blind_mode`)
//! and explicit `reveal()`.

use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::audio::dop_stream::dsd_tier_label;
use crate::error::{AppError, AppResult};
pub use crate::models::{AbCompareSlot, AbCompareState, AbSwitchPlan};
use crate::models::LocalTrack;

/// Pure-Rust Pressing A/B comparator state machine.
#[derive(Debug, Clone, Default)]
pub struct AbComparator {
    slot_a: Option<AbCompareSlot>,
    slot_b: Option<AbCompareSlot>,
    /// True underlying track slot currently playing: `"A"` or `"B"`.
    current_slot: String,
    /// When `blind_mode == true`, hides pressing labels and optionally swaps X/Y assignment.
    blind_mode: bool,
    blind_revealed: bool,
    blind_swapped: bool,
    /// True double-blind ABX mode (`A / B / X`, where `X` is secretly `"A"` or `"B"`).
    abx_mode: bool,
    /// Secret underlying slot behind `X`: `"A"` or `"B"` (never exposed while `blind_revealed == false`).
    abx_hidden_x: String,
    /// Currently monitored source in ABX mode: `"A"`, `"B"`, or `"X"`.
    abx_active_source: String,
    abx_trials: u32,
    abx_hits: u32,
    abx_last_guess_correct: Option<bool>,
    abx_entropy_counter: u64,
    /// Last locked playback timestamp (relative seconds within the track).
    locked_position_secs: f64,
}

impl AbComparator {
    pub fn new() -> Self {
        Self {
            slot_a: None,
            slot_b: None,
            current_slot: "A".to_string(),
            blind_mode: false,
            blind_revealed: false,
            blind_swapped: false,
            abx_mode: false,
            abx_hidden_x: "A".to_string(),
            abx_active_source: "A".to_string(),
            abx_trials: 0,
            abx_hits: 0,
            abx_last_guess_correct: None,
            abx_entropy_counter: 0,
            locked_position_secs: 0.0,
        }
    }

    fn draw_random_abx_slot(&mut self) -> String {
        self.abx_entropy_counter = self.abx_entropy_counter.wrapping_add(1);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0);
        // SplitMix64 mixing so rapid consecutive calls in tests or live use stay unbiased
        let mut z = nanos
            .wrapping_add(self.abx_entropy_counter.wrapping_mul(0x9E37_79B9_7F4A_7C15));
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^= z >> 31;
        if (z & 1) == 1 {
            "B".to_string()
        } else {
            "A".to_string()
        }
    }

    /// True when both Slot A and Slot B are populated and ready for instant switching.
    pub fn is_active(&self) -> bool {
        self.slot_a.is_some() && self.slot_b.is_some()
    }

    pub fn locked_position_secs(&self) -> f64 {
        self.locked_position_secs
    }

    /// Assign Track A (Pressing A) and return the updated `AbCompareState`.
    pub fn set_track_a(
        &mut self,
        track: LocalTrack,
        edition_label: Option<String>,
        ram_ready: bool,
    ) -> AbCompareState {
        let slot = build_slot(track, edition_label, ram_ready);
        self.slot_a = Some(slot);
        if self.current_slot.is_empty() {
            self.current_slot = "A".to_string();
        }
        self.blind_revealed = false;
        self.state()
    }

    /// Assign Track B (Pressing B) and return the updated `AbCompareState`.
    pub fn set_track_b(
        &mut self,
        track: LocalTrack,
        edition_label: Option<String>,
        ram_ready: bool,
    ) -> AbCompareState {
        let slot = build_slot(track, edition_label, ram_ready);
        self.slot_b = Some(slot);
        if self.current_slot.is_empty() {
            self.current_slot = "A".to_string();
        }
        self.blind_revealed = false;
        self.state()
    }

    /// Update the RAM-readiness indicator for Slot A or Slot B.
    pub fn set_slot_ram_ready(&mut self, slot: &str, ready: bool) {
        if slot.eq_ignore_ascii_case("A") {
            if let Some(s) = self.slot_a.as_mut() {
                s.ram_ready = ready;
            }
        } else if slot.eq_ignore_ascii_case("B") {
            if let Some(s) = self.slot_b.as_mut() {
                s.ram_ready = ready;
            }
        }
    }

    /// Enable or disable Blind Listening Mode.
    /// Enabling blind mode selects a fresh pseudo-random X/Y mapping (`blind_swapped`) and
    /// hides edition/spec identities until `reveal()` is invoked.
    pub fn set_blind_mode(&mut self, enabled: bool) -> AbCompareState {
        if enabled {
            if !self.blind_mode {
                let nanos = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map(|d| d.subsec_nanos())
                    .unwrap_or(0);
                self.blind_swapped = (nanos & 1) == 1;
            }
            self.blind_mode = true;
            self.blind_revealed = false;
        } else {
            self.blind_mode = false;
            self.blind_revealed = false;
            self.blind_swapped = false;
        }
        self.state()
    }

    /// Toggle blind mode on/off.
    pub fn toggle_blind_mode(&mut self) -> AbCompareState {
        let next = !self.blind_mode;
        self.set_blind_mode(next)
    }

    /// Reveal the true pressing identities & specifications during blind or ABX listening.
    pub fn reveal(&mut self) -> AbCompareState {
        if self.blind_mode || self.abx_mode {
            self.blind_revealed = true;
        }
        self.state()
    }

    /// Enable or disable Audiophile ABX true double-blind testing (`A / B / X`).
    /// When enabled, draws a fresh hidden `X` (`"A"` or `"B"`), clears `blind_revealed`,
    /// and returns an `AbSwitchPlan` to monitor `X` at the locked `position_secs`.
    pub fn set_abx_mode(
        &mut self,
        enabled: bool,
        position_secs: f64,
    ) -> AppResult<Option<AbSwitchPlan>> {
        if enabled {
            if !self.is_active() {
                return Err(AppError::InvalidInput(
                    "请先同时指定母带 A 与 B 后再开启盲听 X".to_string(),
                ));
            }
            self.blind_mode = false;
            self.blind_swapped = false;
            self.blind_revealed = false;
            self.abx_mode = true;
            self.abx_hidden_x = self.draw_random_abx_slot();
            self.abx_active_source = "X".to_string();
            let plan = self.plan_switch_to("X", position_secs)?;
            Ok(Some(plan))
        } else {
            self.abx_mode = false;
            self.blind_revealed = false;
            self.abx_active_source = self.current_slot().to_string();
            Ok(None)
        }
    }

    /// Submit a blind identification guess (`"A"` or `"B"`) for the hidden `X`, record hit/trial,
    /// and draw a new independent random `X` for the next round.
    pub fn submit_abx_guess(
        &mut self,
        guess: &str,
        position_secs: f64,
    ) -> AppResult<(AbCompareState, Option<AbSwitchPlan>)> {
        if !self.abx_mode || !self.is_active() {
            return Err(AppError::InvalidInput(
                "当前未处于盲听 X 测试模式".to_string(),
            ));
        }
        let norm = guess.trim().to_ascii_uppercase();
        if norm != "A" && norm != "B" {
            return Err(AppError::InvalidInput(format!(
                "盲猜目标无效 '{}': 仅支持 A 或 B",
                guess
            )));
        }
        let hidden = if self.abx_hidden_x == "B" { "B" } else { "A" };
        let hit = norm == hidden;
        self.abx_trials = self.abx_trials.saturating_add(1);
        if hit {
            self.abx_hits = self.abx_hits.saturating_add(1);
        }
        self.abx_last_guess_correct = Some(hit);
        self.blind_revealed = false;
        self.abx_hidden_x = self.draw_random_abx_slot();

        if self.abx_active_source == "X" {
            let plan = self.plan_switch_to("X", position_secs)?;
            Ok((plan.state.clone(), Some(plan)))
        } else {
            Ok((self.state(), None))
        }
    }

    /// Reset cumulative ABX trials/hits and draw a fresh hidden `X`.
    pub fn reset_abx(
        &mut self,
        position_secs: f64,
    ) -> AppResult<(AbCompareState, Option<AbSwitchPlan>)> {
        self.abx_trials = 0;
        self.abx_hits = 0;
        self.abx_last_guess_correct = None;
        self.blind_revealed = false;
        if self.abx_mode && self.is_active() {
            self.abx_hidden_x = self.draw_random_abx_slot();
            if self.abx_active_source == "X" {
                let plan = self.plan_switch_to("X", position_secs)?;
                return Ok((plan.state.clone(), Some(plan)));
            }
        }
        Ok((self.state(), None))
    }

    /// Deterministic setter strictly for unit tests verifying exact hit/miss scoring.
    #[cfg(test)]
    pub fn set_abx_hidden_for_test(&mut self, slot: &str) {
        self.abx_hidden_x = if slot.eq_ignore_ascii_case("B") {
            "B".to_string()
        } else {
            "A".to_string()
        };
    }

    /// Clear both slots and exit Pressing A/B comparison mode.
    pub fn clear(&mut self) -> AbCompareState {
        self.slot_a = None;
        self.slot_b = None;
        self.current_slot = "A".to_string();
        self.blind_mode = false;
        self.blind_revealed = false;
        self.blind_swapped = false;
        self.abx_mode = false;
        self.abx_hidden_x = "A".to_string();
        self.abx_active_source = "A".to_string();
        self.abx_trials = 0;
        self.abx_hits = 0;
        self.abx_last_guess_correct = None;
        self.locked_position_secs = 0.0;
        self.state()
    }

    /// Return the currently selected underlying slot (`"A"` or `"B"`).
    pub fn current_slot(&self) -> &str {
        if self.current_slot == "B" {
            "B"
        } else {
            "A"
        }
    }

    /// Compute the user-visible channel label (`"A"`/`"B"` normally, `"X"`/`"Y"` during blind mode,
    /// or `"A"`/`"B"`/`"X"` during ABX mode).
    pub fn display_channel(&self) -> String {
        if self.abx_mode {
            return match self.abx_active_source.as_str() {
                "B" => "B".to_string(),
                "X" => "X".to_string(),
                _ => "A".to_string(),
            };
        }
        let is_b = self.current_slot == "B";
        if self.blind_mode {
            let is_y = if self.blind_swapped { !is_b } else { is_b };
            if is_y { "Y".to_string() } else { "X".to_string() }
        } else if is_b {
            "B".to_string()
        } else {
            "A".to_string()
        }
    }

    /// Snapshot the current `AbCompareState` DTO for JNI/Compose UI.
    pub fn state(&self) -> AbCompareState {
        let current_slot = self.current_slot().to_string();
        let abx_active_source = if self.abx_mode {
            match self.abx_active_source.as_str() {
                "B" => "B".to_string(),
                "X" => "X".to_string(),
                _ => "A".to_string(),
            }
        } else {
            current_slot.clone()
        };
        let abx_revealed_x = if self.abx_mode && self.blind_revealed {
            Some(if self.abx_hidden_x == "B" {
                "B".to_string()
            } else {
                "A".to_string()
            })
        } else {
            None
        };
        AbCompareState {
            active: self.is_active(),
            slot_a: self.slot_a.clone(),
            slot_b: self.slot_b.clone(),
            current_slot,
            display_channel: self.display_channel(),
            blind_mode: self.blind_mode,
            blind_revealed: self.blind_revealed,
            blind_swapped: self.blind_swapped,
            abx_mode: self.abx_mode,
            abx_active_source,
            abx_trials: self.abx_trials,
            abx_hits: self.abx_hits,
            abx_revealed_x,
            abx_last_guess_correct: self.abx_last_guess_correct,
        }
    }

    /// Plan an instantaneous switch to target slot `"A"`/`"B"` (or blind channel `"X"`/`"Y"`)
    /// locked at exact relative `position_secs` (accounting for `.cue` `start_secs` offsets).
    pub fn plan_switch_to(
        &mut self,
        target: &str,
        position_secs: f64,
    ) -> AppResult<AbSwitchPlan> {
        let normalized = target.trim().to_ascii_uppercase();
        let resolved_slot = if self.abx_mode {
            match normalized.as_str() {
                "A" => {
                    self.abx_active_source = "A".to_string();
                    "A"
                }
                "B" => {
                    self.abx_active_source = "B".to_string();
                    "B"
                }
                "X" => {
                    self.abx_active_source = "X".to_string();
                    if self.abx_hidden_x == "B" {
                        "B"
                    } else {
                        "A"
                    }
                }
                _ => {
                    return Err(AppError::InvalidInput(format!(
                        "Invalid ABX monitor target '{}': expected A, B, or X",
                        target
                    )));
                }
            }
        } else {
            match normalized.as_str() {
                "A" => "A",
                "B" => "B",
                "X" => {
                    if self.blind_mode && self.blind_swapped {
                        "B"
                    } else {
                        "A"
                    }
                }
                "Y" => {
                    if self.blind_mode && self.blind_swapped {
                        "A"
                    } else {
                        "B"
                    }
                }
                _ => {
                    return Err(AppError::InvalidInput(format!(
                        "Invalid A/B compare slot '{}': expected A, B, X, or Y",
                        target
                    )));
                }
            }
        };

        let target_slot_entry = match resolved_slot {
            "A" => self.slot_a.as_ref(),
            _ => self.slot_b.as_ref(),
        }
        .ok_or_else(|| {
            AppError::InvalidInput(format!(
                "Pressing A/B slot {} is not assigned yet",
                resolved_slot
            ))
        })?;

        let target_track = target_slot_entry.track.clone();
        let rel_pos = if position_secs.is_finite() && position_secs >= 0.0 {
            position_secs
        } else {
            0.0
        };
        let clamped_rel = if target_track.duration_secs > 0.2 {
            rel_pos.min((target_track.duration_secs - 0.1).max(0.0))
        } else {
            rel_pos
        };
        let track_start = if target_track.start_secs.is_finite() && target_track.start_secs > 0.0 {
            target_track.start_secs
        } else {
            0.0
        };
        let absolute_seek = track_start + clamped_rel;

        self.current_slot = resolved_slot.to_string();
        self.locked_position_secs = clamped_rel;

        Ok(AbSwitchPlan {
            target_track,
            seek_position_secs: absolute_seek,
            target_slot: resolved_slot.to_string(),
            state: self.state(),
        })
    }

    /// Toggle instantaneously between Slot A and Slot B at the locked `position_secs`.
    pub fn plan_toggle(&mut self, position_secs: f64) -> AppResult<AbSwitchPlan> {
        let next = if self.current_slot() == "A" { "B" } else { "A" };
        self.plan_switch_to(next, position_secs)
    }
}

fn build_slot(track: LocalTrack, edition_label: Option<String>, ram_ready: bool) -> AbCompareSlot {
    let spec_badge = format_track_spec_badge(&track);
    let edition = edition_label
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| infer_edition_label(&track));
    AbCompareSlot {
        track,
        edition_label: edition,
        spec_badge,
        ram_ready,
    }
}

fn format_track_spec_badge(track: &LocalTrack) -> String {
    let fmt = track.format.trim().to_ascii_uppercase();
    if fmt.starts_with("DSD") || fmt == "DSF" || fmt == "DFF" || track.bit_depth == 1 {
        return dsd_tier_label(track.sample_rate).to_string();
    }
    if track.sample_rate > 0 && track.bit_depth > 0 {
        let khz = if track.sample_rate % 1000 == 0 {
            format!("{}kHz", track.sample_rate / 1000)
        } else {
            format!("{:.1}kHz", track.sample_rate as f64 / 1000.0)
        };
        format!("{} {}bit/{}", if fmt.is_empty() { "PCM" } else { &fmt }, track.bit_depth, khz)
    } else if !fmt.is_empty() {
        fmt
    } else {
        "LOSSLESS".to_string()
    }
}

fn infer_edition_label(track: &LocalTrack) -> String {
    if let Some(parent_name) = Path::new(&track.file_path)
        .parent()
        .and_then(|p| p.file_name())
        .and_then(|n| n.to_str())
    {
        let trimmed = parent_name.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    track.title.clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_track(id: &str, sr: u32, bd: u16, fmt: &str, dur: f64) -> LocalTrack {
        LocalTrack {
            id: id.to_string(),
            album_id: format!("alb-{id}"),
            disc_no: 1,
            track_no: 1,
            title: "So What".to_string(),
            artist: "Miles Davis".to_string(),
            file_path: format!("/storage/emulated/0/Music/{id}/01.flac"),
            cue_path: None,
            start_secs: 0.0,
            end_secs: None,
            duration_secs: dur,
            format: fmt.to_string(),
            sample_rate: sr,
            bit_depth: bd,
            channels: 2,
            bitrate_kbps: 2400,
            is_favorite: false,
            cover_path: None,
        }
    }

    #[test]
    fn ab_compare_switches_at_locked_position_and_supports_blind_reveal() {
        let mut ab = AbComparator::new();
        assert!(!ab.is_active());

        ab.set_track_a(
            sample_track("jp-cd", 44_100, 16, "FLAC", 300.0),
            Some("日首版 CD".to_string()),
            true,
        );
        assert!(!ab.is_active());

        let state = ab.set_track_b(
            sample_track("master-24-192", 192_000, 24, "FLAC", 295.0),
            Some("24/192 母带".to_string()),
            true,
        );
        assert!(state.active);
        assert_eq!(state.current_slot, "A");
        assert_eq!(state.display_channel, "A");

        let plan = ab.plan_toggle(123.45).unwrap();
        assert_eq!(plan.target_slot, "B");
        assert_eq!(plan.target_track.id, "master-24-192");
        assert!((plan.seek_position_secs - 123.45).abs() < 1e-6);

        let blind = ab.set_blind_mode(true);
        assert!(blind.blind_mode);
        assert!(!blind.blind_revealed);
        assert!(blind.display_channel == "X" || blind.display_channel == "Y");

        let revealed = ab.reveal();
        assert!(revealed.blind_revealed);
    }
}
