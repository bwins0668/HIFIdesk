//! Multichannel-to-stereo exclusive anti-mute channel guard for HiResDesk v3.0 Reference Transport.
//!
//! # Redline #0 — Zero EQ / Zero Coloration
//! - On ALL 2.0 stereo (or mono, `<= 2ch`) sources, this module unconditionally returns
//!   [`ChannelGuardDecision::BypassStereo`] with zero intervention (`audio-channels = "auto-safe"`)
//!   and zero `af` filter chain.
//! - Passive stereo fold-down (`mpv` property `audio-channels = "stereo"`, using standard passive
//!   ITU-R BS.775 downmix coefficients without adding any `af` filter chain) activates ONLY when
//!   all four conditions hold simultaneously:
//!   1. `guard_enabled == true`
//!   2. `wasapi_exclusive == true`
//!   3. `source_channels > 2` (e.g., 5.1ch = 6ch, 7.1ch = 8ch)
//!   4. `dac_max_channels > 0 && dac_max_channels <= 2` (external 2ch USB DAC hardware rejects
//!      multichannel bitstreams in WASAPI Exclusive mode).

/// Default `mpv` `audio-channels` property value for zero-intervention stereo/native passthrough.
pub const MPV_AUDIO_CHANNELS_AUTO_SAFE: &str = "auto-safe";

/// Passive ITU-R BS.775 stereo fold-down `mpv` `audio-channels` property value (zero `af` filters).
pub const MPV_AUDIO_CHANNELS_STEREO: &str = "stereo";

const STEREO_CHANNEL_COUNT: u16 = 2;

/// Decision produced by [`evaluate_channel_guard`] for configuring `mpv`'s `audio-channels`
/// property without introducing any DSP/EQ filter chain.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChannelGuardDecision {
    /// Zero intervention: pass channels straight through (`audio-channels = "auto-safe"`).
    /// Always returned for all `<= 2ch` stereo/mono sources, shared mode, disabled guard,
    /// unknown DAC channel count (`0`), or multichannel-capable DACs (`> 2ch`).
    BypassStereo,
    /// Passive stereo fold-down (`audio-channels = "stereo"`, ITU-R BS.775 coefficients, zero `af`)
    /// to prevent silent hardware rejection when sending multichannel audio to a 2ch USB DAC in
    /// WASAPI Exclusive mode.
    ExclusiveStereoFoldDown {
        source_channels: u16,
        target_channels: u16,
        mpv_channels_prop: &'static str,
        summary_note: String,
    },
}

impl ChannelGuardDecision {
    /// Returns `true` when passive multichannel-to-stereo fold-down is engaged.
    pub fn is_fold_down(&self) -> bool {
        matches!(self, Self::ExclusiveStereoFoldDown { .. })
    }

    /// Returns the `mpv` `audio-channels` property value (`"auto-safe"` for [`Self::BypassStereo`],
    /// `"stereo"` for [`Self::ExclusiveStereoFoldDown`]).
    pub fn mpv_audio_channels_value(&self) -> &'static str {
        match self {
            Self::BypassStereo => MPV_AUDIO_CHANNELS_AUTO_SAFE,
            Self::ExclusiveStereoFoldDown {
                mpv_channels_prop, ..
            } => *mpv_channels_prop,
        }
    }

    /// Returns a concise human-readable note when fold-down is active, or `None` when bypassed.
    pub fn summary_note(&self) -> Option<String> {
        match self {
            Self::BypassStereo => None,
            Self::ExclusiveStereoFoldDown { summary_note, .. } => Some(summary_note.clone()),
        }
    }
}

/// Evaluates whether passive stereo fold-down should engage to prevent WASAPI Exclusive mute/error
/// on a 2ch-only USB DAC when playing multichannel (`> 2ch`) sources.
///
/// Guarantees Redline #0: all `<= 2ch` sources always return [`ChannelGuardDecision::BypassStereo`].
pub fn evaluate_channel_guard(
    guard_enabled: bool,
    wasapi_exclusive: bool,
    source_channels: u16,
    dac_max_channels: u16,
) -> ChannelGuardDecision {
    let should_fold_down = guard_enabled
        && wasapi_exclusive
        && source_channels > STEREO_CHANNEL_COUNT
        && dac_max_channels > 0
        && dac_max_channels <= STEREO_CHANNEL_COUNT;

    if !should_fold_down {
        return ChannelGuardDecision::BypassStereo;
    }

    let summary_note = match source_channels {
        6 => "5.1 -> 2.0 立体声折混 (ITU-R BS.775)".to_string(),
        8 => "7.1 -> 2.0 立体声折混 (ITU-R BS.775)".to_string(),
        other => format!("{other}ch -> 2.0 立体声折混"),
    };

    ChannelGuardDecision::ExclusiveStereoFoldDown {
        source_channels,
        target_channels: STEREO_CHANNEL_COUNT,
        mpv_channels_prop: MPV_AUDIO_CHANNELS_STEREO,
        summary_note,
    }
}

/// Formats a numeric channel count into a concise standard speaker layout label
/// (e.g. `1` -> `"1.0"`, `2` -> `"2.0"`, `6` -> `"5.1"`, `8` -> `"7.1"`).
pub fn format_channel_layout_label(channels: u16) -> &'static str {
    match channels {
        0 => "未知",
        1 => "1.0",
        2 => "2.0",
        3 => "3.0",
        4 => "4.0",
        5 => "5.0",
        6 => "5.1",
        7 => "6.1",
        8 => "7.1",
        _ => "多声道",
    }
}

/// Builds an honest user-facing signal-path disclosure whenever a multichannel (`> 2ch`)
/// source is folded down to `<= 2ch` stereo on a 2-channel WASAPI Exclusive DAC.
///
/// Returns `None` for all mono/stereo (`<= 2ch`) sources and for multichannel-capable DACs
/// where `output_channels >= source_channels`, guaranteeing Redline #0 (zero false alarms on 2.0).
pub fn build_fold_down_fallback_disclosure(
    source_channels: u16,
    output_channels: u16,
    device_name: &str,
) -> Option<String> {
    if source_channels <= STEREO_CHANNEL_COUNT
        || output_channels == 0
        || output_channels >= source_channels
    {
        return None;
    }

    let src_label = match source_channels {
        6 => "5.1".to_string(),
        8 => "7.1".to_string(),
        other => format!("{other}ch"),
    };
    let out_desc = match output_channels {
        1 => "单声道".to_string(),
        2 => "立体声".to_string(),
        _ => format!("{} 声道", format_channel_layout_label(output_channels)),
    };
    let clean_dev = device_name.trim();
    if clean_dev.is_empty() || clean_dev == "系统默认" {
        Some(format!("{src_label} 声道音源已折混为{out_desc}输出"))
    } else {
        Some(format!(
            "设备「{clean_dev}」为双声道输出，{src_label} 声道音源已折混为{out_desc}输出"
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redline_zero_always_bypasses_mono_and_stereo_sources() {
        for source_ch in [0u16, 1, 2] {
            for guard_enabled in [false, true] {
                for wasapi_exclusive in [false, true] {
                    for dac_max_ch in [0u16, 1, 2, 6, 8] {
                        let decision = evaluate_channel_guard(
                            guard_enabled,
                            wasapi_exclusive,
                            source_ch,
                            dac_max_ch,
                        );
                        assert_eq!(decision, ChannelGuardDecision::BypassStereo);
                        assert!(!decision.is_fold_down());
                        assert_eq!(decision.mpv_audio_channels_value(), "auto-safe");
                        assert_eq!(decision.summary_note(), None);
                    }
                }
            }
        }
    }

    #[test]
    fn bypasses_when_any_required_guard_condition_is_false() {
        // Guard disabled
        assert_eq!(
            evaluate_channel_guard(false, true, 6, 2),
            ChannelGuardDecision::BypassStereo
        );
        // Shared WASAPI mode (not Exclusive)
        assert_eq!(
            evaluate_channel_guard(true, false, 6, 2),
            ChannelGuardDecision::BypassStereo
        );
        // Unknown DAC max channel count (0)
        assert_eq!(
            evaluate_channel_guard(true, true, 6, 0),
            ChannelGuardDecision::BypassStereo
        );
        // Multichannel-capable DAC (> 2ch) preserves native multichannel bitstream
        assert_eq!(
            evaluate_channel_guard(true, true, 6, 6),
            ChannelGuardDecision::BypassStereo
        );
        assert_eq!(
            evaluate_channel_guard(true, true, 8, 8),
            ChannelGuardDecision::BypassStereo
        );
        assert_eq!(
            evaluate_channel_guard(true, true, 6, 3),
            ChannelGuardDecision::BypassStereo
        );
    }

    #[test]
    fn engages_passive_bs775_fold_down_for_5_1_and_7_1_on_2ch_exclusive_dac() {
        let d51 = evaluate_channel_guard(true, true, 6, 2);
        assert_eq!(
            d51,
            ChannelGuardDecision::ExclusiveStereoFoldDown {
                source_channels: 6,
                target_channels: 2,
                mpv_channels_prop: "stereo",
                summary_note: "5.1 -> 2.0 立体声折混 (ITU-R BS.775)".to_string(),
            }
        );
        assert!(d51.is_fold_down());
        assert_eq!(d51.mpv_audio_channels_value(), "stereo");
        assert_eq!(
            d51.summary_note().as_deref(),
            Some("5.1 -> 2.0 立体声折混 (ITU-R BS.775)")
        );

        let d71 = evaluate_channel_guard(true, true, 8, 2);
        assert_eq!(
            d71,
            ChannelGuardDecision::ExclusiveStereoFoldDown {
                source_channels: 8,
                target_channels: 2,
                mpv_channels_prop: "stereo",
                summary_note: "7.1 -> 2.0 立体声折混 (ITU-R BS.775)".to_string(),
            }
        );
        assert!(d71.is_fold_down());
        assert_eq!(d71.mpv_audio_channels_value(), "stereo");
        assert_eq!(
            d71.summary_note().as_deref(),
            Some("7.1 -> 2.0 立体声折混 (ITU-R BS.775)")
        );
    }

    #[test]
    fn engages_fold_down_for_other_multichannel_counts_and_1ch_dac_bound() {
        let d4 = evaluate_channel_guard(true, true, 4, 2);
        assert_eq!(
            d4,
            ChannelGuardDecision::ExclusiveStereoFoldDown {
                source_channels: 4,
                target_channels: 2,
                mpv_channels_prop: "stereo",
                summary_note: "4ch -> 2.0 立体声折混".to_string(),
            }
        );

        let d5 = evaluate_channel_guard(true, true, 5, 1);
        assert_eq!(
            d5,
            ChannelGuardDecision::ExclusiveStereoFoldDown {
                source_channels: 5,
                target_channels: 2,
                mpv_channels_prop: "stereo",
                summary_note: "5ch -> 2.0 立体声折混".to_string(),
            }
        );
        assert!(d5.is_fold_down());
        assert_eq!(d5.mpv_audio_channels_value(), "stereo");
    }

    #[test]
    fn formats_standard_channel_layout_labels() {
        assert_eq!(format_channel_layout_label(0), "未知");
        assert_eq!(format_channel_layout_label(1), "1.0");
        assert_eq!(format_channel_layout_label(2), "2.0");
        assert_eq!(format_channel_layout_label(3), "3.0");
        assert_eq!(format_channel_layout_label(4), "4.0");
        assert_eq!(format_channel_layout_label(5), "5.0");
        assert_eq!(format_channel_layout_label(6), "5.1");
        assert_eq!(format_channel_layout_label(7), "6.1");
        assert_eq!(format_channel_layout_label(8), "7.1");
        assert_eq!(format_channel_layout_label(10), "多声道");
    }

    #[test]
    fn fold_down_fallback_disclosure_is_honest_for_51_and_71_and_silent_for_stereo() {
        // Mono / stereo or matching multichannel output must return None
        assert_eq!(build_fold_down_fallback_disclosure(1, 2, "FiiO K7"), None);
        assert_eq!(build_fold_down_fallback_disclosure(2, 2, "FiiO K7"), None);
        assert_eq!(build_fold_down_fallback_disclosure(6, 6, "AVR HDMI"), None);
        assert_eq!(build_fold_down_fallback_disclosure(6, 0, "FiiO K7"), None);

        // 5.1 -> 2.0 on 2ch USB DAC discloses stereo fold-down concisely
        let msg_51 = build_fold_down_fallback_disclosure(6, 2, "FiiO K7")
            .expect("5.1 -> 2.0 disclosure");
        assert!(msg_51.contains("FiiO K7"));
        assert!(msg_51.contains("5.1 声道音源已折混为立体声输出"));

        // 7.1 -> 2.0 with generic system default label
        let msg_71 = build_fold_down_fallback_disclosure(8, 2, "系统默认")
            .expect("7.1 -> 2.0 disclosure");
        assert_eq!(msg_71, "7.1 声道音源已折混为立体声输出");
    }
}
