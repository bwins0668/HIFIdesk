//! Mastering Edition Diff — Pure-Rust Zero-Dependency Side-by-Side Acoustic Forensic Comparator.
//!
//! Compares two editions/masterings of the same work (e.g., 1st Press RedBook CD vs Loudness-War
//! Remaster vs 24/192 Studio Master vs SACD DSD64):
//! - Container bit depth vs true effective bit depth (`is_zero_padded_fake_bit_depth`).
//! - Track DR, Peak dBFS, RMS dBFS, Crest Factor (dB), and `0 dBFS` clipped sample counter.
//! - Coaxial 48-bin Welch FFT spectrum mapped onto a shared physical frequency axis
//!   (`0..shared_max_freq_hz`) so RedBook `22.05 kHz` brick-wall cutoffs align directly against
//!   true ultrasonic Hi-Res / SACD extension.
//! - Strictly read-only, zero audio playback pipeline intrusion (Redline #0), zero new crates.

use std::path::Path;

use crate::error::{AppError, AppResult};
use crate::forensic::purity::inspect_track_purity_with_cue;
use crate::forensic::spectrum_fft::SPECTRUM_BIN_COUNT;
pub use crate::models::{EditionDiffReport, EditionDiffSlotReport};

const SPECTRUM_FLOOR_DBFS: f64 = -120.0;

#[derive(Debug, Clone)]
pub struct EditionDiffTarget<'a> {
    pub label: &'a str,
    pub title: &'a str,
    pub file_path: &'a str,
    pub cue_path: Option<&'a str>,
    pub start_secs: Option<f64>,
    pub end_secs: Option<f64>,
}

fn round_1dp(val: f64) -> f64 {
    if !val.is_finite() {
        return 0.0;
    }
    let r = (val * 10.0).round() / 10.0;
    if r == 0.0 { 0.0 } else { r }
}

/// Map a slot's native 48-bin spectrum (`0..src_max_freq_hz`) onto a shared physical frequency
/// grid `0..shared_max_freq_hz`. Frequencies above `src_max_freq_hz` are clamped to `-120.0 dBFS`
/// so a `44.1 kHz` RedBook edition visually terminates cleanly at `22.05 kHz` when overlaid
/// against a `96 kHz` / `192 kHz` / `DSD64` master.
pub fn resample_spectrum_to_shared_axis(
    src_bins: &[f64],
    src_max_freq_hz: u32,
    shared_max_freq_hz: u32,
) -> Vec<f64> {
    if src_bins.is_empty() || src_max_freq_hz == 0 || shared_max_freq_hz == 0 {
        return vec![SPECTRUM_FLOOR_DBFS; SPECTRUM_BIN_COUNT];
    }
    if src_max_freq_hz == shared_max_freq_hz && src_bins.len() == SPECTRUM_BIN_COUNT {
        return src_bins
            .iter()
            .map(|&v| {
                if v.is_finite() {
                    round_1dp(v.clamp(SPECTRUM_FLOOR_DBFS, 0.0))
                } else {
                    SPECTRUM_FLOOR_DBFS
                }
            })
            .collect();
    }

    let n_src = src_bins.len();
    let src_max = src_max_freq_hz as f64;
    let dst_max = shared_max_freq_hz as f64;
    let mut out = Vec::with_capacity(SPECTRUM_BIN_COUNT);

    for i in 0..SPECTRUM_BIN_COUNT {
        let freq_hz = ((i as f64) + 0.5) / (SPECTRUM_BIN_COUNT as f64) * dst_max;
        if freq_hz > src_max {
            out.push(SPECTRUM_FLOOR_DBFS);
            continue;
        }
        let pos = (freq_hz / src_max) * ((n_src - 1).max(1) as f64);
        let lo = (pos.floor() as usize).min(n_src - 1);
        let hi = (lo + 1).min(n_src - 1);
        let frac = pos - (lo as f64);
        let v_lo = src_bins[lo].clamp(SPECTRUM_FLOOR_DBFS, 0.0);
        let v_hi = src_bins[hi].clamp(SPECTRUM_FLOOR_DBFS, 0.0);
        let interp = v_lo * (1.0 - frac) + v_hi * frac;
        out.push(round_1dp(interp.clamp(SPECTRUM_FLOOR_DBFS, 0.0)));
    }
    out
}

fn build_slot_report(target: &EditionDiffTarget<'_>) -> AppResult<EditionDiffSlotReport> {
    let raw_path = target.file_path.trim();
    if raw_path.is_empty() {
        return Err(AppError::InvalidInput("对比版本缺少音频文件路径".to_string()));
    }

    let rep = inspect_track_purity_with_cue(
        Path::new(raw_path),
        target.cue_path,
        target.start_secs,
        target.end_secs,
    )?;

    let is_zero_padded = rep.purity_verdict.eq_ignore_ascii_case("paddedContainer")
        || (rep.container_bit_depth >= 24
            && rep.effective_bit_depth > 0
            && rep.effective_bit_depth <= 16);

    let crest_db = match (rep.peak_dbfs, rep.rms_dbfs) {
        (Some(pk), Some(rms)) if pk.is_finite() && rms.is_finite() => {
            Some(round_1dp((pk - rms).max(0.0)))
        }
        _ => None,
    };

    let (bins_dbfs, max_freq_hz, cutoff_freq_hz) = match rep.ultrasonic_spectrum {
        Some(spec) => {
            let max_f = spec
                .max_freq_hz
                .max(spec.nyquist_hz)
                .max((rep.sample_rate / 2).min(96_000));
            (spec.bins_dbfs, max_f, spec.cutoff_freq_hz)
        }
        None => (
            vec![SPECTRUM_FLOOR_DBFS; SPECTRUM_BIN_COUNT],
            (rep.sample_rate / 2).clamp(22_050, 96_000),
            None,
        ),
    };

    let clean_label = target.label.trim();
    let clean_title = target.title.trim();

    Ok(EditionDiffSlotReport {
        label: if clean_label.is_empty() {
            "对比版本".to_string()
        } else {
            clean_label.to_string()
        },
        title: if clean_title.is_empty() {
            Path::new(raw_path)
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("未知音轨")
                .to_string()
        } else {
            clean_title.to_string()
        },
        file_path: raw_path.to_string(),
        format: rep.format,
        sample_rate: rep.sample_rate,
        channels: rep.channels,
        container_bit_depth: rep.container_bit_depth,
        effective_bit_depth: rep.effective_bit_depth,
        is_zero_padded_fake_bit_depth: is_zero_padded,
        purity_verdict: rep.purity_verdict,
        purity_label: rep.purity_label,
        dr_value: rep.dynamic_range_dr,
        peak_dbfs: rep.peak_dbfs,
        rms_dbfs: rep.rms_dbfs,
        crest_db,
        clipped_samples: rep.clipped_samples,
        cutoff_freq_hz,
        max_freq_hz,
        bins_dbfs,
    })
}

fn build_objective_summary(a: &EditionDiffSlotReport, b: &EditionDiffSlotReport) -> String {
    let mut findings: Vec<String> = Vec::new();

    if a.is_zero_padded_fake_bit_depth {
        findings.push(format!(
            "{} 检出低位补零（标称 {}-bit / 实测 {}-bit）",
            a.label, a.container_bit_depth, a.effective_bit_depth
        ));
    }
    if b.is_zero_padded_fake_bit_depth {
        findings.push(format!(
            "{} 检出低位补零（标称 {}-bit / 实测 {}-bit）",
            b.label, b.container_bit_depth, b.effective_bit_depth
        ));
    }

    if let (Some(dr_a), Some(dr_b)) = (a.dr_value, b.dr_value) {
        let diff = (dr_a as i32) - (dr_b as i32);
        if diff >= 2 {
            findings.push(format!(
                "{} 动态范围更高（DR{} vs DR{}，多出 +{} dB）",
                a.label, dr_a, dr_b, diff
            ));
        } else if diff <= -2 {
            findings.push(format!(
                "{} 动态范围更高（DR{} vs DR{}，多出 +{} dB）",
                b.label, dr_b, dr_a, -diff
            ));
        }
    }

    if a.clipped_samples == 0 && b.clipped_samples > 0 {
        findings.push(format!(
            "{} 零削波，{} 检出 {} 处 0 dBFS 削波采样",
            a.label, b.label, b.clipped_samples
        ));
    } else if b.clipped_samples == 0 && a.clipped_samples > 0 {
        findings.push(format!(
            "{} 零削波，{} 检出 {} 处 0 dBFS 削波采样",
            b.label, a.label, a.clipped_samples
        ));
    } else if a.clipped_samples > 0 && b.clipped_samples > 0 && a.clipped_samples != b.clipped_samples {
        findings.push(format!(
            "0 dBFS 削波采样：{} ({}) vs {} ({})",
            a.label, a.clipped_samples, b.label, b.clipped_samples
        ));
    }

    let a_ultrasonic = a.cutoff_freq_hz.unwrap_or(0) >= 24_000;
    let b_ultrasonic = b.cutoff_freq_hz.unwrap_or(0) >= 24_000;
    if a_ultrasonic && !b_ultrasonic {
        findings.push(format!("{} 保留 >22.05 kHz 母带高频延伸", a.label));
    } else if b_ultrasonic && !a_ultrasonic {
        findings.push(format!("{} 保留 >22.05 kHz 母带高频延伸", b.label));
    }

    if findings.is_empty() {
        format!(
            "{} 与 {} 频谱分布及动态特征接近（可结合 A/B 盲听细品音色微差）",
            a.label, b.label
        )
    } else {
        findings.join("；")
    }
}

/// Run read-only Mastering Edition Diff between two audio tracks and produce a coaxial 48-bin
/// overlaid spectrum & dynamic-range forensic comparison report.
pub fn compare_mastering_editions(
    target_a: &EditionDiffTarget<'_>,
    target_b: &EditionDiffTarget<'_>,
) -> AppResult<EditionDiffReport> {
    let slot_a = build_slot_report(target_a)?;
    let slot_b = build_slot_report(target_b)?;

    let shared_max_freq_hz = slot_a.max_freq_hz.max(slot_b.max_freq_hz).max(22_050);
    let aligned_bins_a =
        resample_spectrum_to_shared_axis(&slot_a.bins_dbfs, slot_a.max_freq_hz, shared_max_freq_hz);
    let aligned_bins_b =
        resample_spectrum_to_shared_axis(&slot_b.bins_dbfs, slot_b.max_freq_hz, shared_max_freq_hz);

    let dr_delta = match (slot_a.dr_value, slot_b.dr_value) {
        (Some(a), Some(b)) => (a as i32) - (b as i32),
        _ => 0,
    };
    let rms_delta_db = match (slot_a.rms_dbfs, slot_b.rms_dbfs) {
        (Some(a), Some(b)) if a.is_finite() && b.is_finite() => Some(round_1dp(a - b)),
        _ => None,
    };
    let clip_delta = (slot_a.clipped_samples as i64).saturating_sub(slot_b.clipped_samples as i64);
    let summary_verdict = build_objective_summary(&slot_a, &slot_b);

    Ok(EditionDiffReport {
        slot_a,
        slot_b,
        shared_max_freq_hz,
        aligned_bins_a,
        aligned_bins_b,
        dr_delta,
        rms_delta_db,
        clip_delta,
        summary_verdict,
    })
}
