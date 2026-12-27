//! Strictly offline, read-only forensic ultrasonic spectrum analyzer & fake-upsample detector.
//!
//! Zero external DSP/decoder crates — pure Rust:
//! - 1024-point in-place Radix-2 Cooley-Tukey FFT with periodic Hann windowing
//! - RIFF / RF64 WAV PCM & IEEE float extractor
//! - AIFF / AIFC (`COMM` 80-bit IEEE extended + `SSND`) extractor
//! - Native RFC 9639 FLAC frame decoder (Constant / Verbatim / Fixed 0..4 / LPC 1..32 in `i64`,
//!   Rice 4-bit & Rice2 5-bit residuals, wasted bits `k`, Independent / Left-Side / Side-Right /
//!   Mid-Side channel assignments with exact `bps + 1` side channel width, CRC-8 & CRC-16)
//! - Sony DSF & Philips DSDIFF (DFF) 1-bit DSD recognition (never false-flagged as upsampled)

use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use serde::{Deserialize, Serialize};

/// FFT frame length (power of 2, Radix-2 Cooley-Tukey).
pub const FFT_SIZE: usize = 1024;
/// Number of frequency display bins returned in [`UltrasonicSpectrumReport::bins_dbfs`].
pub const SPECTRUM_BIN_COUNT: usize = 48;

const FFT_HALF_SIZE: usize = FFT_SIZE / 2;
const MAX_FFT_FRAMES: usize = 16;
const MIN_DBFS: f64 = -120.0;
const MAX_DBFS: f64 = 0.0;

const PCM_WINDOW_COUNT: usize = 5;
const PCM_CANDIDATE_WINDOWS: usize = 8;
const PCM_WINDOW_FRAMES: usize = 4096;
const MAX_PCM_WINDOW_BYTES: usize = 2 * 1024 * 1024;
const FLAC_SCAN_WINDOW_COUNT: usize = 5;
const FLAC_CANDIDATE_WINDOWS: usize = 8;
const FLAC_SCAN_WINDOW_BYTES: usize = 256 * 1024;
const FLAC_FRAMES_PER_WINDOW: usize = 2;
/// Skip intro (`0..10%`) and outro (`90..100%`) fade/silence regions during multi-window sampling.
const ACTIVE_SCAN_START_RATIO: f64 = 0.10;
const ACTIVE_SCAN_SPAN_RATIO: f64 = 0.80;

/// Offline ultrasonic spectrum analysis report serialized as camelCase for IPC.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UltrasonicSpectrumReport {
    /// 48 display bins spanning `0 Hz .. max_freq_hz`, clamped to `[-120.0, 0.0]` and rounded to 1 dp.
    pub bins_dbfs: Vec<f64>,
    /// Upper frequency bound of `bins_dbfs` (`nyquist_hz.min(48_000)`).
    pub max_freq_hz: u32,
    /// True Nyquist frequency (`sample_rate / 2`).
    pub nyquist_hz: u32,
    /// Detected high-frequency cutoff in Hz, if active signal energy is present.
    pub cutoff_freq_hz: Option<u32>,
    /// Mean energy in dBFS across the audible band (`1 kHz .. 18 kHz`).
    pub audible_band_mean_dbfs: f64,
    /// Mean energy in dBFS across `23 kHz .. max_freq_hz.min(46_000)` when `sample_rate >= 88_200`.
    pub ultrasonic_band_mean_dbfs: Option<f64>,
    /// Verdict code: `"nativeHiRes"` | `"suspectedUpsample"` | `"redBook44k"` | `"dsdNative1Bit"` | `"lossyTranscode"`.
    pub verdict: String,
    /// Localized verdict summary label.
    pub verdict_label: String,
}

/// Core stream metadata extracted from a FLAC `STREAMINFO` block (used for frame decoding).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FlacBasicInfo {
    pub sample_rate: u32,
    pub channels: u16,
    pub bits_per_sample: u16,
    pub total_samples: u64,
}

// ============================================================================
// 1. Pure-Rust 1024-Point Radix-2 Cooley-Tukey FFT & Spectral Verdict Engine
// ============================================================================

fn round_1dp(val: f64) -> f64 {
    if !val.is_finite() {
        return MIN_DBFS;
    }
    let rounded = (val * 10.0).round() / 10.0;
    if rounded == 0.0 {
        0.0
    } else {
        rounded
    }
}

fn power_to_dbfs(power: f64) -> f64 {
    if !power.is_finite() || power <= 1e-12 {
        return MIN_DBFS;
    }
    (10.0 * power.log10()).clamp(MIN_DBFS, MAX_DBFS)
}

/// In-place Radix-2 Cooley-Tukey decimation-in-time FFT (`n` must be a power of two).
fn fft_radix2_in_place(re: &mut [f64], im: &mut [f64]) {
    let n = re.len();
    if n <= 1 || n != im.len() || !n.is_power_of_two() {
        return;
    }

    // In-place bit-reversal permutation
    let mut j = 0usize;
    for i in 1..n {
        let mut bit = n >> 1;
        while (j & bit) != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j ^= bit;
        if i < j {
            re.swap(i, j);
            im.swap(i, j);
        }
    }

    // Iterative butterfly stages
    let mut len = 2usize;
    while len <= n {
        let half = len >> 1;
        let angle_step = -std::f64::consts::TAU / (len as f64);
        for k in 0..half {
            let angle = angle_step * (k as f64);
            let w_re = angle.cos();
            let w_im = angle.sin();

            let mut start = 0usize;
            while start < n {
                let u = start + k;
                let v = u + half;

                let vr = re[v];
                let vi = im[v];
                let t_re = vr * w_re - vi * w_im;
                let t_im = vr * w_im + vi * w_re;

                let ur = re[u];
                let ui = im[u];
                re[u] = ur + t_re;
                im[u] = ui + t_im;
                re[v] = ur - t_re;
                im[v] = ui - t_im;

                start += len;
            }
        }
        len <<= 1;
    }
}

fn build_hann_window() -> ([f64; FFT_SIZE], f64) {
    let mut win = [0.0_f64; FFT_SIZE];
    let mut sum = 0.0_f64;
    let n_f64 = FFT_SIZE as f64;
    for (i, slot) in win.iter_mut().enumerate() {
        let w = 0.5 * (1.0 - (std::f64::consts::TAU * (i as f64) / n_f64).cos());
        *slot = w;
        sum += w;
    }
    (win, sum)
}

fn empty_spectrum_report(sample_rate: u32) -> UltrasonicSpectrumReport {
    let nyquist_hz = sample_rate / 2;
    let max_freq_hz = nyquist_hz.min(48_000);
    let ultrasonic_band_mean_dbfs = if sample_rate >= 88_200 {
        Some(MIN_DBFS)
    } else {
        None
    };
    let (verdict, verdict_label) = if sample_rate >= 88_200 {
        (
            "nativeHiRes".to_string(),
            "高解析无损（含 22 kHz 以上泛音）".to_string(),
        )
    } else {
        (
            "redBook44k".to_string(),
            "CD 规格无损（22.05 kHz）".to_string(),
        )
    };
    UltrasonicSpectrumReport {
        bins_dbfs: vec![MIN_DBFS; SPECTRUM_BIN_COUNT],
        max_freq_hz,
        nyquist_hz,
        cutoff_freq_hz: None,
        audible_band_mean_dbfs: MIN_DBFS,
        ultrasonic_band_mean_dbfs,
        verdict,
        verdict_label,
    }
}

/// Analyze one or more contiguous mono PCM sample windows (`[-1.0, 1.0]`) without ever
/// placing an FFT frame across a splice discontinuity between separate file windows.
fn analyze_pcm_windows_spectrum(
    windows: &[&[f64]],
    sample_rate: u32,
) -> UltrasonicSpectrumReport {
    let raw_non_empty: Vec<&[f64]> = windows.iter().copied().filter(|w| !w.is_empty()).collect();
    if sample_rate == 0 || raw_non_empty.is_empty() {
        return empty_spectrum_report(sample_rate);
    }

    // When given a single contiguous buffer spanning >= 4 FFT blocks (e.g., full-read tracks with
    // intro/outro silence), partition into 2048-sample sub-windows and select highest-RMS active
    // blocks (favoring 10%..90%) so silent intros/outros never dilute the spectral measurement.
    let sub_owned: Vec<&[f64]>;
    let non_empty: &[&[f64]] = if raw_non_empty.len() == 1 && raw_non_empty[0].len() >= FFT_SIZE * 5
    {
        let full = raw_non_empty[0];
        let chunk_len = FFT_SIZE * 2;
        let interior_start = ((full.len() as f64 * ACTIVE_SCAN_START_RATIO) as usize)
            .min(full.len().saturating_sub(chunk_len));
        let interior_end = ((full.len() as f64 * (ACTIVE_SCAN_START_RATIO + ACTIVE_SCAN_SPAN_RATIO))
            as usize)
            .max(interior_start + chunk_len)
            .min(full.len());
        let interior = &full[interior_start..interior_end];
        let mut candidates: Vec<(usize, f64, &[f64])> = interior
            .chunks(chunk_len)
            .filter(|c| c.len() >= FFT_SIZE)
            .enumerate()
            .map(|(idx, c)| (idx, compute_slice_rms(c), c))
            .collect();
        let max_rms = candidates
            .iter()
            .map(|(_, r, _)| *r)
            .fold(0.0_f64, f64::max);
        if max_rms > 1e-5 && !candidates.is_empty() {
            candidates.retain(|(_, r, _)| *r >= (max_rms * 0.15).max(1e-5));
            candidates.sort_by(|a, b| b.1.total_cmp(&a.1));
            candidates.truncate(PCM_WINDOW_COUNT);
            candidates.sort_by_key(|(idx, _, _)| *idx);
            sub_owned = candidates.into_iter().map(|(_, _, c)| c).collect();
            &sub_owned
        } else {
            &raw_non_empty
        }
    } else {
        &raw_non_empty
    };

    let nyquist_hz = sample_rate / 2;
    let max_freq_hz = nyquist_hz.min(48_000);
    if max_freq_hz == 0 {
        return empty_spectrum_report(sample_rate);
    }

    let (hann, hann_sum) = build_hann_window();
    let dc_scale_sq = (1.0 / hann_sum) * (1.0 / hann_sum);
    let ac_scale_sq = (2.0 / hann_sum) * (2.0 / hann_sum);

    let mut avg_power = [0.0_f64; FFT_HALF_SIZE + 1];
    let mut re = [0.0_f64; FFT_SIZE];
    let mut im = [0.0_f64; FFT_SIZE];
    let mut total_frames_used = 0usize;

    let win_count = non_empty.len();
    let base_budget = (MAX_FFT_FRAMES / win_count).max(1);
    let rem_budget = MAX_FFT_FRAMES % win_count;

    for (w_idx, slice) in non_empty.iter().enumerate() {
        if total_frames_used >= MAX_FFT_FRAMES {
            break;
        }
        let budget = if win_count == 1 {
            MAX_FFT_FRAMES
        } else {
            (base_budget + usize::from(w_idx < rem_budget))
                .min(MAX_FFT_FRAMES - total_frames_used)
        };
        if budget == 0 {
            break;
        }

        if slice.len() <= FFT_SIZE {
            for i in 0..FFT_SIZE {
                let s = slice.get(i).copied().unwrap_or(0.0);
                re[i] = if s.is_finite() { s * hann[i] } else { 0.0 };
                im[i] = 0.0;
            }
            fft_radix2_in_place(&mut re, &mut im);
            accumulate_fft_power(&re, &im, dc_scale_sq, ac_scale_sq, &mut avg_power);
            total_frames_used += 1;
            continue;
        }

        let max_start = slice.len() - FFT_SIZE;
        let max_overlap_frames = (max_start / FFT_HALF_SIZE) + 1;
        let n_frames = max_overlap_frames.min(budget).max(1);

        for f_idx in 0..n_frames {
            let start = if n_frames == 1 {
                if win_count == 1 {
                    0
                } else {
                    max_start / 2
                }
            } else {
                (f_idx * max_start) / (n_frames - 1)
            };

            let frame_slice = &slice[start..start + FFT_SIZE];
            for i in 0..FFT_SIZE {
                let s = frame_slice[i];
                re[i] = if s.is_finite() { s * hann[i] } else { 0.0 };
                im[i] = 0.0;
            }
            fft_radix2_in_place(&mut re, &mut im);
            accumulate_fft_power(&re, &im, dc_scale_sq, ac_scale_sq, &mut avg_power);
            total_frames_used += 1;
        }
    }

    if total_frames_used == 0 {
        return empty_spectrum_report(sample_rate);
    }

    let inv_frames = 1.0 / (total_frames_used as f64);
    let mut fft_dbfs = [MIN_DBFS; FFT_HALF_SIZE + 1];
    for k in 0..=FFT_HALF_SIZE {
        avg_power[k] *= inv_frames;
        fft_dbfs[k] = power_to_dbfs(avg_power[k]);
    }

    let df = (sample_rate as f64) / (FFT_SIZE as f64);
    let max_freq_f64 = max_freq_hz as f64;

    // Map 0..max_freq_hz into 48 display bins (max linear power per bin preserves narrowband harmonics)
    let mut bin_max_power = [0.0_f64; SPECTRUM_BIN_COUNT];
    let mut bin_populated = [false; SPECTRUM_BIN_COUNT];

    for (k, &pwr) in avg_power.iter().enumerate() {
        let freq_k = (k as f64) * df;
        if freq_k > max_freq_f64 + 1e-6 {
            break;
        }
        let b = (((freq_k / max_freq_f64) * (SPECTRUM_BIN_COUNT as f64)).floor() as isize)
            .clamp(0, (SPECTRUM_BIN_COUNT - 1) as isize) as usize;
        if !bin_populated[b] || pwr > bin_max_power[b] {
            bin_max_power[b] = pwr;
            bin_populated[b] = true;
        }
    }

    // Fallback nearest FFT bin if sample rate is extraordinarily high (df > max_freq_hz / 48)
    for b in 0..SPECTRUM_BIN_COUNT {
        if !bin_populated[b] {
            let center_hz = ((b as f64) + 0.5) * max_freq_f64 / (SPECTRUM_BIN_COUNT as f64);
            let nearest_k = ((center_hz / df).round() as usize).min(FFT_HALF_SIZE);
            bin_max_power[b] = avg_power[nearest_k];
        }
    }

    let bins_dbfs: Vec<f64> = bin_max_power
        .iter()
        .map(|&p| round_1dp(power_to_dbfs(p)))
        .collect();

    // Audible band mean (1 kHz .. 18 kHz) via linear power mean converted to dBFS
    let mut audible_sum = 0.0_f64;
    let mut audible_count = 0usize;
    for (k, &pwr) in avg_power.iter().enumerate() {
        let freq_k = (k as f64) * df;
        if (1_000.0..=18_000.0).contains(&freq_k) {
            audible_sum += pwr;
            audible_count += 1;
        }
    }
    let audible_band_mean_dbfs = if audible_count > 0 {
        round_1dp(power_to_dbfs(audible_sum / (audible_count as f64)))
    } else {
        MIN_DBFS
    };

    // Ultrasonic band mean (23 kHz .. max_freq_hz.min(46_000)) when sample_rate >= 88_200
    let ultrasonic_band_mean_dbfs = if sample_rate >= 88_200 {
        let ultra_hi = max_freq_hz.min(46_000) as f64;
        let mut ultra_sum = 0.0_f64;
        let mut ultra_count = 0usize;
        for (k, &pwr) in avg_power.iter().enumerate() {
            let freq_k = (k as f64) * df;
            if freq_k >= 23_000.0 && freq_k <= ultra_hi {
                ultra_sum += pwr;
                ultra_count += 1;
            }
        }
        if ultra_count > 0 {
            Some(round_1dp(power_to_dbfs(ultra_sum / (ultra_count as f64))))
        } else {
            Some(MIN_DBFS)
        }
    } else {
        None
    };

    // High-to-low cutoff frequency detection ignoring DC (k <= 1) and single isolated 1-bin spurs
    let cutoff_threshold = (audible_band_mean_dbfs - 42.0).max(-92.0);
    let neighbor_floor = cutoff_threshold - 8.0;
    let max_k = ((max_freq_f64 / df).floor() as usize).min(FFT_HALF_SIZE);

    let mut cutoff_freq_hz: Option<u32> = None;
    if max_k >= 2 {
        for k in (2..=max_k).rev() {
            if fft_dbfs[k] > cutoff_threshold {
                let left_ok = k > 1 && fft_dbfs[k - 1] > neighbor_floor;
                let right_ok = k + 1 <= FFT_HALF_SIZE && fft_dbfs[k + 1] > neighbor_floor;
                if left_ok || right_ok {
                    let hz = (((k as f64) * df).round() as u32).min(max_freq_hz);
                    cutoff_freq_hz = Some(hz);
                    break;
                }
            }
        }
    }

    // Forensic Verdict Classification:
    // - Distinguishes steep lossy brickwall cliffs (> 22 dB drop within ~2 kHz around 11-17.5 kHz
    //   or 19.5-20.5 kHz MP3 transcodes / 22 kHz fake-upsampled brickwalls) from smooth natural
    //   acoustic harmonic decay (solo piano, solo cello, dark jazz rolling off gently).
    // - Recognizes DSD-to-PCM rising ultrasonic sigma-delta noise-shaping above 26-30 kHz so
    //   genuine SACD/DSD-sourced Hi-Res PCM is classified as "nativeHiRes".
    let (verdict, verdict_label) = classify_forensic_spectrum(
        sample_rate,
        nyquist_hz,
        max_freq_hz,
        df,
        &avg_power,
        &fft_dbfs,
        cutoff_freq_hz,
        audible_band_mean_dbfs,
        ultrasonic_band_mean_dbfs,
    );

    UltrasonicSpectrumReport {
        bins_dbfs,
        max_freq_hz,
        nyquist_hz,
        cutoff_freq_hz,
        audible_band_mean_dbfs,
        ultrasonic_band_mean_dbfs,
        verdict,
        verdict_label,
    }
}

fn compute_slice_rms(samples: &[f64]) -> f64 {
    if samples.is_empty() {
        return 0.0;
    }
    let mut sum_sq = 0.0_f64;
    for &s in samples {
        if s.is_finite() {
            sum_sq += s * s;
        }
    }
    (sum_sq / (samples.len() as f64)).sqrt()
}

fn select_highest_rms_windows(candidates: Vec<Vec<f64>>, keep_top: usize) -> Vec<Vec<f64>> {
    if candidates.len() <= 1 || keep_top == 0 {
        return candidates;
    }
    let mut scored: Vec<(usize, f64, Vec<f64>)> = candidates
        .into_iter()
        .enumerate()
        .map(|(idx, w)| {
            let rms = compute_slice_rms(&w);
            (idx, rms, w)
        })
        .collect();
    let max_rms = scored.iter().map(|(_, r, _)| *r).fold(0.0_f64, f64::max);
    if max_rms <= 1e-6 {
        return scored.into_iter().take(keep_top).map(|(_, _, w)| w).collect();
    }
    // Filter out silent intro/outro/break windows relative to loudest musical passage
    let floor = (max_rms * 0.12).max(1e-5);
    let active_count = scored.iter().filter(|(_, r, _)| *r >= floor).count();
    if active_count > 0 {
        scored.retain(|(_, r, _)| *r >= floor);
    }
    scored.sort_by(|a, b| b.1.total_cmp(&a.1));
    scored.truncate(keep_top);
    scored.sort_by_key(|(idx, _, _)| *idx);
    scored.into_iter().map(|(_, _, w)| w).collect()
}

fn band_power_dbfs(avg_power: &[f64], df: f64, lo_hz: f64, hi_hz: f64) -> Option<f64> {
    if df <= 0.0 || hi_hz <= lo_hz {
        return None;
    }
    let mut sum = 0.0_f64;
    let mut count = 0usize;
    for (k, &pwr) in avg_power.iter().enumerate() {
        let f = (k as f64) * df;
        if f >= lo_hz && f <= hi_hz {
            sum += pwr;
            count += 1;
        }
    }
    (count > 0).then(|| power_to_dbfs(sum / (count as f64)))
}

fn band_active_bin_ratio(fft_dbfs: &[f64], df: f64, lo_hz: f64, hi_hz: f64, thresh_dbfs: f64) -> f64 {
    if df <= 0.0 || hi_hz <= lo_hz {
        return 0.0;
    }
    let mut active = 0usize;
    let mut total = 0usize;
    for (k, &db) in fft_dbfs.iter().enumerate() {
        let f = (k as f64) * df;
        if f >= lo_hz && f <= hi_hz {
            total += 1;
            if db > thresh_dbfs {
                active += 1;
            }
        }
    }
    if total == 0 {
        0.0
    } else {
        (active as f64) / (total as f64)
    }
}

/// Detect a steep brickwall low-pass cliff (`> 22 dB` drop within `~2 kHz` into a suppressed
/// stopband) across `[min_cliff_hz ..= max_cliff_hz]`. Returns `Some((cliff_hz, drop_db))`.
fn detect_steep_brickwall_cliff(
    avg_power: &[f64],
    fft_dbfs: &[f64],
    df: f64,
    min_cliff_hz: f64,
    max_cliff_hz: f64,
    stopband_upper_hz: f64,
    require_broadband_above_hz: Option<f64>,
) -> Option<(u32, f64)> {
    if max_cliff_hz <= min_cliff_hz || stopband_upper_hz <= min_cliff_hz + 600.0 {
        return None;
    }
    let mut best: Option<(u32, f64)> = None;
    let mut center = min_cliff_hz;
    while center <= max_cliff_hz + 1e-3 {
        let pre_lo = (center - 1_800.0).max(1_000.0);
        let pre_hi = center;
        let post_lo = center + 350.0;
        let post_hi = (center + 2_150.0).min(stopband_upper_hz);
        if post_hi > post_lo + df * 1.5 {
            if let (Some(pre_db), Some(post_db), Some(tail_db)) = (
                band_power_dbfs(avg_power, df, pre_lo, pre_hi),
                band_power_dbfs(avg_power, df, post_lo, post_hi),
                band_power_dbfs(avg_power, df, post_lo, stopband_upper_hz),
            ) {
                let drop_db = pre_db - post_db;
                let tail_drop_db = pre_db - tail_db;
                let broadband_ok = match require_broadband_above_hz {
                    Some(gate_hz) if center >= gate_hz => {
                        band_active_bin_ratio(fft_dbfs, df, (center - 3_500.0).max(14_000.0), center, -85.0)
                            >= 0.25
                    }
                    _ => true,
                };

                // Steep lossy / upsample brickwall cliff:
                // 1) Active pre-cliff treble energy (> -68 dBFS, not already decayed to room floor)
                // 2) > 22 dB drop within ~2 kHz
                // 3) Stopband stays suppressed (< -78 dBFS and >= 22 dB below pre-cliff)
                if broadband_ok
                    && pre_db > -68.0
                    && drop_db > 22.0
                    && tail_drop_db > 22.0
                    && tail_db < -78.0
                {
                    match best {
                        Some((_, best_drop)) if drop_db <= best_drop => {}
                        _ => best = Some((center.round() as u32, drop_db)),
                    }
                }
            }
        }
        center += 400.0;
    }
    best
}

#[allow(clippy::too_many_arguments)]
fn classify_forensic_spectrum(
    sample_rate: u32,
    nyquist_hz: u32,
    max_freq_hz: u32,
    df: f64,
    avg_power: &[f64],
    fft_dbfs: &[f64],
    cutoff_freq_hz: Option<u32>,
    audible_band_mean_dbfs: f64,
    ultrasonic_band_mean_dbfs: Option<f64>,
) -> (String, String) {
    if sample_rate >= 88_200 {
        let u_mean = ultrasonic_band_mean_dbfs.unwrap_or(MIN_DBFS);

        // 1. Recognize genuine DSD-to-PCM / SACD-sourced Hi-Res masters:
        //    5th/7th-order sigma-delta DSD modulation produces rising ultrasonic noise-shaping
        //    above 26-30 kHz even when acoustic harmonics dip around 21-25 kHz!
        if max_freq_hz >= 36_000 && audible_band_mean_dbfs > -80.0 {
            let dip_21_26k = band_power_dbfs(avg_power, df, 21_000.0, 26_000.0).unwrap_or(MIN_DBFS);
            let mid_26_32k = band_power_dbfs(avg_power, df, 26_000.0, 32_000.0).unwrap_or(MIN_DBFS);
            let rise_30_44k = band_power_dbfs(
                avg_power,
                df,
                30_000.0,
                (max_freq_hz.min(44_000)) as f64,
            )
            .unwrap_or(MIN_DBFS);

            let has_dsd_noise_shaping = rise_30_44k > -96.0
                && (rise_30_44k >= dip_21_26k + 2.5
                    || (mid_26_32k > -96.0 && mid_26_32k >= dip_21_26k + 2.5 && rise_30_44k >= mid_26_32k - 2.0));
            if has_dsd_noise_shaping {
                return (
                    "nativeHiRes".to_string(),
                    "高解析无损（含 DSD/SACD 超高频特征）".to_string(),
                );
            }
        }

        // 2. Check for steep brickwall cliff in 10..24.2 kHz (fake 44.1/48 kHz or MP3 upsample).
        let upsample_cliff = detect_steep_brickwall_cliff(
            avg_power,
            fft_dbfs,
            df,
            10_000.0,
            24_200.0,
            (max_freq_hz.min(46_000)) as f64,
            None,
        );
        if upsample_cliff.is_some() {
            return (
                "suspectedUpsample".to_string(),
                "疑似 44.1/48 kHz 升频（22 kHz 截止）".to_string(),
            );
        }

        // 3. Protect smooth natural acoustic harmonic decay (solo piano, solo cello, dark jazz)
        //    recorded natively at 88.2 / 96 / 192 kHz:
        //    When upper treble (12..19 kHz) has already rolled off smoothly >= 16 dB below
        //    low-mids (0.8..4.5 kHz) with NO brickwall cliff AND a continuous analog/dither floor
        //    exists in 23..44 kHz (`u_mean > -106 dBFS`, i.e. not dead -120 dBFS zero-stuffing),
        //    it is a genuine dark acoustic Hi-Res recording!
        let low_mid_db = band_power_dbfs(avg_power, df, 800.0, 4_500.0).unwrap_or(audible_band_mean_dbfs);
        let upper_treble_db = band_power_dbfs(avg_power, df, 12_000.0, 19_000.0).unwrap_or(MIN_DBFS);
        let is_smooth_acoustic_hires =
            upper_treble_db <= low_mid_db - 16.0 && u_mean > -106.0;
        if is_smooth_acoustic_hires {
            return (
                "nativeHiRes".to_string(),
                "高解析无损（自然声学泛音衰减）".to_string(),
            );
        }

        let cutoff_low = cutoff_freq_hz.map_or(true, |hz| hz <= 22_600);
        let suspected_upsample = (cutoff_low && u_mean < audible_band_mean_dbfs - 32.0)
            || (u_mean < -108.0 && audible_band_mean_dbfs > -55.0);
        if suspected_upsample {
            (
                "suspectedUpsample".to_string(),
                "疑似 44.1/48 kHz 升频（22 kHz 截止）".to_string(),
            )
        } else {
            (
                "nativeHiRes".to_string(),
                "高解析无损（含 22 kHz 以上泛音）".to_string(),
            )
        }
    } else {
        // Red Book 44.1 / 48 kHz container:
        // Require a genuine steep lossy brickwall cliff (> 22 dB drop within ~2 kHz) around
        // 10..20.5 kHz (catching both 128k 16 kHz MP3s and 320k 19.5-20.5 kHz MP3s) while NEVER
        // false-flagging smooth natural acoustic decay (solo piano, solo cello, dark jazz)!
        let nyq_f64 = nyquist_hz as f64;
        let stopband_hi = (nyq_f64 - 250.0).max(18_000.0);
        let max_cliff_center = (nyq_f64 - 1_750.0).clamp(16_000.0, 20_600.0);
        let lossy_cliff = if audible_band_mean_dbfs > -62.0 {
            detect_steep_brickwall_cliff(
                avg_power,
                fft_dbfs,
                df,
                10_000.0,
                max_cliff_center,
                stopband_hi,
                Some(17_500.0),
            )
        } else {
            None
        };

        if let Some((cliff_hz, _)) = lossy_cliff {
            let label = if cliff_hz >= 18_500 {
                format!("疑似有损转码（{:.1} kHz 截止）", (cliff_hz as f64) / 1000.0)
            } else {
                "疑似有损转码（17.5 kHz 以下截止）".to_string()
            };
            ("lossyTranscode".to_string(), label)
        } else {
            (
                "redBook44k".to_string(),
                "CD 规格无损（22.05 kHz）".to_string(),
            )
        }
    }
}

fn accumulate_fft_power(
    re: &[f64; FFT_SIZE],
    im: &[f64; FFT_SIZE],
    dc_scale_sq: f64,
    ac_scale_sq: f64,
    avg_power: &mut [f64; FFT_HALF_SIZE + 1],
) {
    avg_power[0] += (re[0] * re[0] + im[0] * im[0]) * dc_scale_sq;
    for k in 1..FFT_HALF_SIZE {
        avg_power[k] += (re[k] * re[k] + im[k] * im[k]) * ac_scale_sq;
    }
    avg_power[FFT_HALF_SIZE] += (re[FFT_HALF_SIZE] * re[FFT_HALF_SIZE]
        + im[FFT_HALF_SIZE] * im[FFT_HALF_SIZE])
        * dc_scale_sq;
}

/// Analyze normalized mono PCM samples (`[-1.0, 1.0]`) at `sample_rate` Hz using a
/// 1024-point Hann-windowed Radix-2 Cooley-Tukey FFT.
pub fn analyze_pcm_samples_spectrum(
    mono_samples: &[f64],
    sample_rate: u32,
) -> UltrasonicSpectrumReport {
    analyze_pcm_windows_spectrum(&[mono_samples], sample_rate)
}

// ============================================================================
// 2. Shared File I/O & PCM Sample Decoding Helpers
// ============================================================================

fn read_window_bytes(file: &mut File, offset: u64, buf: &mut [u8]) -> Option<usize> {
    if buf.is_empty() {
        return Some(0);
    }
    file.seek(SeekFrom::Start(offset)).ok()?;
    let mut total = 0usize;
    while total < buf.len() {
        match file.read(&mut buf[total..]) {
            Ok(0) => break,
            Ok(n) => total += n,
            Err(ref e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return None,
        }
    }
    Some(total)
}

fn decode_ieee_extended_80(bytes: [u8; 10]) -> f64 {
    let sign_exp = u16::from_be_bytes([bytes[0], bytes[1]]);
    let sign = (sign_exp & 0x8000) != 0;
    let exponent = (sign_exp & 0x7FFF) as i32;
    let mantissa = u64::from_be_bytes([
        bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7], bytes[8], bytes[9],
    ]);

    if (exponent == 0 && mantissa == 0) || exponent == 0x7FFF {
        return 0.0;
    }

    let exp_shift = if exponent == 0 {
        1 - 16_383 - 63
    } else {
        exponent - 16_383 - 63
    };
    let val = (mantissa as f64) * 2.0_f64.powi(exp_shift);
    if !val.is_finite() {
        return 0.0;
    }
    if sign {
        -val
    } else {
        val
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PcmEncoding {
    Unsigned8,
    Signed8,
    Signed16Le,
    Signed16Be,
    Signed24Le,
    Signed24Be,
    Signed32Le,
    Signed32Be,
    Float32Le,
    Float32Be,
    Float64Le,
    Float64Be,
}

impl PcmEncoding {
    fn bytes_per_sample(self) -> usize {
        match self {
            Self::Unsigned8 | Self::Signed8 => 1,
            Self::Signed16Le | Self::Signed16Be => 2,
            Self::Signed24Le | Self::Signed24Be => 3,
            Self::Signed32Le | Self::Signed32Be | Self::Float32Le | Self::Float32Be => 4,
            Self::Float64Le | Self::Float64Be => 8,
        }
    }

    fn decode_sample(self, bytes: &[u8]) -> f64 {
        let v = match self {
            Self::Unsigned8 => ((bytes[0] as i32) - 128) as f64 / 128.0,
            Self::Signed8 => (bytes[0] as i8 as i32) as f64 / 128.0,
            Self::Signed16Le => (i16::from_le_bytes([bytes[0], bytes[1]]) as f64) / 32_768.0,
            Self::Signed16Be => (i16::from_be_bytes([bytes[0], bytes[1]]) as f64) / 32_768.0,
            Self::Signed24Le => {
                let raw24 =
                    (bytes[0] as u32) | ((bytes[1] as u32) << 8) | ((bytes[2] as u32) << 16);
                let signed = ((raw24 << 8) as i32) >> 8;
                (signed as f64) / 8_388_608.0
            }
            Self::Signed24Be => {
                let raw24 =
                    ((bytes[0] as u32) << 16) | ((bytes[1] as u32) << 8) | (bytes[2] as u32);
                let signed = ((raw24 << 8) as i32) >> 8;
                (signed as f64) / 8_388_608.0
            }
            Self::Signed32Le => {
                (i32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as f64)
                    / 2_147_483_648.0
            }
            Self::Signed32Be => {
                (i32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as f64)
                    / 2_147_483_648.0
            }
            Self::Float32Le => {
                f32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as f64
            }
            Self::Float32Be => {
                f32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as f64
            }
            Self::Float64Le => f64::from_le_bytes([
                bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
            ]),
            Self::Float64Be => f64::from_be_bytes([
                bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
            ]),
        };
        if v.is_finite() {
            v.clamp(-1.0, 1.0)
        } else {
            0.0
        }
    }
}

fn downmix_pcm_bytes_to_mono(
    raw: &[u8],
    encoding: PcmEncoding,
    channels: usize,
    frame_stride: usize,
) -> Vec<f64> {
    let bps = encoding.bytes_per_sample();
    let min_stride = channels.saturating_mul(bps);
    if channels == 0 || bps == 0 || frame_stride < min_stride {
        return Vec::new();
    }
    let frame_count = raw.len() / frame_stride;
    let mut out = Vec::with_capacity(frame_count);
    let inv_ch = 1.0 / (channels as f64);

    for f in 0..frame_count {
        let base = f * frame_stride;
        let mut sum = 0.0_f64;
        for ch in 0..channels {
            let s_off = base + ch * bps;
            sum += encoding.decode_sample(&raw[s_off..s_off + bps]);
        }
        out.push((sum * inv_ch).clamp(-1.0, 1.0));
    }
    out
}

fn extract_pcm_windows(
    file: &mut File,
    data_offset: u64,
    actual_data_bytes: u64,
    channels: u16,
    frame_stride: u64,
    encoding: PcmEncoding,
) -> Option<Vec<Vec<f64>>> {
    let ch = channels as usize;
    let bps = encoding.bytes_per_sample() as u64;
    let min_stride = (ch as u64).saturating_mul(bps);
    if ch == 0 || ch > 64 || min_stride == 0 || frame_stride < min_stride {
        return None;
    }
    // Reject absurdly inflated block_align values from malformed containers
    if frame_stride > min_stride.saturating_mul(4).max(1024) {
        return None;
    }

    let total_frames = actual_data_bytes / frame_stride;
    if total_frames == 0 {
        return None;
    }

    let stride_usize = frame_stride as usize;
    let max_frames_per_read = (MAX_PCM_WINDOW_BYTES / stride_usize).max(1);
    let full_threshold = ((PCM_WINDOW_COUNT * PCM_WINDOW_FRAMES) as u64).min(max_frames_per_read as u64);

    let mut windows: Vec<Vec<f64>> = Vec::with_capacity(PCM_WINDOW_COUNT);

    if total_frames <= full_threshold {
        let byte_len = (total_frames as usize).saturating_mul(stride_usize);
        let mut buf = vec![0u8; byte_len];
        let got = read_window_bytes(file, data_offset, &mut buf)?;
        let mono = downmix_pcm_bytes_to_mono(&buf[..got], encoding, ch, stride_usize);
        if !mono.is_empty() {
            windows.push(mono);
        }
    } else {
        let win_frames = PCM_WINDOW_FRAMES.min(max_frames_per_read);
        let mut buf = vec![0u8; win_frames.saturating_mul(stride_usize)];
        let interior_start = ((total_frames as f64) * ACTIVE_SCAN_START_RATIO) as u64;
        let interior_span = (((total_frames as f64) * ACTIVE_SCAN_SPAN_RATIO) as u64).max(1);
        let mut candidates: Vec<Vec<f64>> = Vec::with_capacity(PCM_CANDIDATE_WINDOWS);

        for i in 0..PCM_CANDIDATE_WINDOWS {
            let seg_start = interior_start
                + (i as u128 * interior_span as u128 / PCM_CANDIDATE_WINDOWS as u128) as u64;
            let seg_end = interior_start
                + ((i + 1) as u128 * interior_span as u128 / PCM_CANDIDATE_WINDOWS as u128) as u64;
            let seg_len = seg_end.saturating_sub(seg_start);
            let start_frame = seg_start
                .saturating_add(seg_len.saturating_sub(win_frames as u64) / 2)
                .min(total_frames.saturating_sub(1));
            let frames_avail = total_frames.saturating_sub(start_frame);
            let to_read_frames = (win_frames as u64).min(frames_avail) as usize;
            if to_read_frames == 0 {
                continue;
            }
            let byte_offset = data_offset.saturating_add(start_frame.saturating_mul(frame_stride));
            let byte_len = to_read_frames.saturating_mul(stride_usize);
            let got = read_window_bytes(file, byte_offset, &mut buf[..byte_len])?;
            let mono = downmix_pcm_bytes_to_mono(&buf[..got], encoding, ch, stride_usize);
            if !mono.is_empty() {
                candidates.push(mono);
            }
        }
        windows = select_highest_rms_windows(candidates, PCM_WINDOW_COUNT);
    }

    if windows.is_empty() {
        None
    } else {
        Some(windows)
    }
}

// ============================================================================
// 3. Container Extractors: WAV/RF64, AIFF/AIFC, DSF/DFF
// ============================================================================

fn analyze_wav_file(file: &mut File, file_size: u64) -> Option<UltrasonicSpectrumReport> {
    let mut riff_hdr = [0u8; 12];
    if read_window_bytes(file, 0, &mut riff_hdr)? < 12 {
        return None;
    }
    let is_rf64 = &riff_hdr[0..4] == b"RF64";

    let mut offset: u64 = 12;
    let mut rf64_data_size: Option<u64> = None;
    let mut fmt_info: Option<(PcmEncoding, u16, u32, u16)> = None;
    let mut data_chunk: Option<(u64, u64)> = None;

    for _ in 0..128 {
        if offset.saturating_add(8) > file_size {
            break;
        }
        let mut chunk_hdr = [0u8; 8];
        if read_window_bytes(file, offset, &mut chunk_hdr)? < 8 {
            break;
        }
        let chunk_id = &chunk_hdr[0..4];
        let raw_chunk_size =
            u32::from_le_bytes([chunk_hdr[4], chunk_hdr[5], chunk_hdr[6], chunk_hdr[7]]);
        let payload_offset = offset + 8;

        if is_rf64 && chunk_id == b"ds64" && raw_chunk_size >= 24 {
            let mut ds64 = [0u8; 24];
            if read_window_bytes(file, payload_offset, &mut ds64)? == 24 {
                rf64_data_size = Some(u64::from_le_bytes([
                    ds64[8], ds64[9], ds64[10], ds64[11], ds64[12], ds64[13], ds64[14], ds64[15],
                ]));
            }
        } else if chunk_id == b"fmt " && raw_chunk_size >= 16 {
            let read_len = (raw_chunk_size as usize).min(40);
            let mut fmt_buf = [0u8; 40];
            let got = read_window_bytes(file, payload_offset, &mut fmt_buf[..read_len])?;
            if got >= 16 {
                let format_tag = u16::from_le_bytes([fmt_buf[0], fmt_buf[1]]);
                let channels = u16::from_le_bytes([fmt_buf[2], fmt_buf[3]]);
                let sample_rate =
                    u32::from_le_bytes([fmt_buf[4], fmt_buf[5], fmt_buf[6], fmt_buf[7]]);
                let block_align = u16::from_le_bytes([fmt_buf[12], fmt_buf[13]]);
                let bits_per_sample = u16::from_le_bytes([fmt_buf[14], fmt_buf[15]]);

                let effective_tag = match format_tag {
                    1 => Some(1u16),
                    3 => Some(3u16),
                    0xFFFE if got >= 40 => {
                        let sub_tag = u32::from_le_bytes([
                            fmt_buf[24],
                            fmt_buf[25],
                            fmt_buf[26],
                            fmt_buf[27],
                        ]);
                        match sub_tag {
                            1 => Some(1u16),
                            3 => Some(3u16),
                            _ => None,
                        }
                    }
                    _ => None,
                };

                let encoding = match (effective_tag, bits_per_sample) {
                    (Some(1), 8) => Some(PcmEncoding::Unsigned8),
                    (Some(1), 16) => Some(PcmEncoding::Signed16Le),
                    (Some(1), 24) => Some(PcmEncoding::Signed24Le),
                    (Some(1), 32) => Some(PcmEncoding::Signed32Le),
                    (Some(3), 32) => Some(PcmEncoding::Float32Le),
                    (Some(3), 64) => Some(PcmEncoding::Float64Le),
                    _ => None,
                };

                if let Some(enc) = encoding {
                    if channels > 0 && sample_rate > 0 {
                        fmt_info = Some((enc, channels, sample_rate, block_align));
                    }
                }
            }
        } else if chunk_id == b"data" {
            let declared = if raw_chunk_size == u32::MAX {
                rf64_data_size.unwrap_or_else(|| file_size.saturating_sub(payload_offset))
            } else {
                raw_chunk_size as u64
            };
            data_chunk = Some((payload_offset, declared));
        }

        if fmt_info.is_some() && data_chunk.is_some() {
            break;
        }

        let body_size = if chunk_id == b"data" && raw_chunk_size == u32::MAX {
            rf64_data_size.unwrap_or_else(|| file_size.saturating_sub(payload_offset))
        } else {
            raw_chunk_size as u64
        };
        let padded = body_size.saturating_add(body_size & 1);
        let next_offset = payload_offset.saturating_add(padded);
        if next_offset <= offset || next_offset >= file_size {
            break;
        }
        offset = next_offset;
    }

    let (encoding, channels, sample_rate, block_align) = fmt_info?;
    let (data_offset, declared_data_size) = data_chunk?;
    let actual_data = declared_data_size.min(file_size.saturating_sub(data_offset));
    let min_stride = (channels as u64).saturating_mul(encoding.bytes_per_sample() as u64);
    let frame_stride = if (block_align as u64) >= min_stride {
        block_align as u64
    } else {
        min_stride
    };

    let windows = extract_pcm_windows(
        file,
        data_offset,
        actual_data,
        channels,
        frame_stride,
        encoding,
    )?;
    let refs: Vec<&[f64]> = windows.iter().map(|w| w.as_slice()).collect();
    Some(analyze_pcm_windows_spectrum(&refs, sample_rate))
}

fn analyze_aiff_file(file: &mut File, file_size: u64) -> Option<UltrasonicSpectrumReport> {
    let mut form_hdr = [0u8; 12];
    if read_window_bytes(file, 0, &mut form_hdr)? < 12 {
        return None;
    }
    let is_aifc = &form_hdr[8..12] == b"AIFC";

    let mut offset: u64 = 12;
    let mut comm_info: Option<(PcmEncoding, u16, u32, u64)> = None;
    let mut ssnd_info: Option<(u64, u64)> = None;

    for _ in 0..128 {
        if offset.saturating_add(8) > file_size {
            break;
        }
        let mut chunk_hdr = [0u8; 8];
        if read_window_bytes(file, offset, &mut chunk_hdr)? < 8 {
            break;
        }
        let chunk_id = &chunk_hdr[0..4];
        let chunk_size =
            u32::from_be_bytes([chunk_hdr[4], chunk_hdr[5], chunk_hdr[6], chunk_hdr[7]]) as u64;
        let payload_offset = offset + 8;

        if chunk_id == b"COMM" && chunk_size >= 18 {
            let read_len = (chunk_size as usize).min(22);
            let mut comm_buf = [0u8; 22];
            let got = read_window_bytes(file, payload_offset, &mut comm_buf[..read_len])?;
            if got >= 18 {
                let channels = u16::from_be_bytes([comm_buf[0], comm_buf[1]]);
                let num_sample_frames =
                    u32::from_be_bytes([comm_buf[2], comm_buf[3], comm_buf[4], comm_buf[5]]) as u64;
                let sample_size = u16::from_be_bytes([comm_buf[6], comm_buf[7]]);
                let mut ext80 = [0u8; 10];
                ext80.copy_from_slice(&comm_buf[8..18]);
                let sr_f64 = decode_ieee_extended_80(ext80);
                let sample_rate = if sr_f64.is_finite() && sr_f64 > 0.0 && sr_f64 <= 20_000_000.0 {
                    sr_f64.round() as u32
                } else {
                    0
                };
                let comp_type = if is_aifc && got >= 22 {
                    [comm_buf[18], comm_buf[19], comm_buf[20], comm_buf[21]]
                } else {
                    *b"NONE"
                };

                if channels > 0 && sample_rate > 0 {
                    let encoding = match (&comp_type, sample_size) {
                        (b"NONE" | b"twos", 8) => Some(PcmEncoding::Signed8),
                        (b"NONE" | b"twos", 16) => Some(PcmEncoding::Signed16Be),
                        (b"NONE" | b"twos", 24) => Some(PcmEncoding::Signed24Be),
                        (b"NONE" | b"twos", 32) => Some(PcmEncoding::Signed32Be),
                        (b"sowt", 16) => Some(PcmEncoding::Signed16Le),
                        (b"sowt", 24) => Some(PcmEncoding::Signed24Le),
                        (b"sowt", 32) => Some(PcmEncoding::Signed32Le),
                        (b"fl32" | b"FL32", _) => Some(PcmEncoding::Float32Be),
                        (b"fl64" | b"FL64", _) => Some(PcmEncoding::Float64Be),
                        _ => None,
                    };
                    if let Some(enc) = encoding {
                        comm_info = Some((enc, channels, sample_rate, num_sample_frames));
                    }
                }
            }
        } else if chunk_id == b"SSND" && chunk_size >= 8 {
            let mut ssnd_hdr = [0u8; 8];
            if read_window_bytes(file, payload_offset, &mut ssnd_hdr)? == 8 {
                let ssnd_offset =
                    u32::from_be_bytes([ssnd_hdr[0], ssnd_hdr[1], ssnd_hdr[2], ssnd_hdr[3]]) as u64;
                let audio_offset = payload_offset.saturating_add(8).saturating_add(ssnd_offset);
                let declared_audio = chunk_size.saturating_sub(8u64.saturating_add(ssnd_offset));
                ssnd_info = Some((audio_offset, declared_audio));
            }
        }

        if comm_info.is_some() && ssnd_info.is_some() {
            break;
        }

        let padded = chunk_size.saturating_add(chunk_size & 1);
        let next_offset = payload_offset.saturating_add(padded);
        if next_offset <= offset || next_offset >= file_size {
            break;
        }
        offset = next_offset;
    }

    let (encoding, channels, sample_rate, num_sample_frames) = comm_info?;
    let (audio_offset, declared_ssnd_audio) = ssnd_info?;

    let frame_stride = (channels as u64).saturating_mul(encoding.bytes_per_sample() as u64);
    let avail = file_size.saturating_sub(audio_offset);
    let expected = num_sample_frames.saturating_mul(frame_stride);
    let actual_data = if expected > 0 {
        expected.min(declared_ssnd_audio).min(avail)
    } else {
        declared_ssnd_audio.min(avail)
    };

    let windows = extract_pcm_windows(
        file,
        audio_offset,
        actual_data,
        channels,
        frame_stride,
        encoding,
    )?;
    let refs: Vec<&[f64]> = windows.iter().map(|w| w.as_slice()).collect();
    Some(analyze_pcm_windows_spectrum(&refs, sample_rate))
}

fn build_dsd_report(sample_rate: u32) -> UltrasonicSpectrumReport {
    let nyquist_hz = sample_rate / 2;
    let max_freq_hz = nyquist_hz.min(48_000);
    // Clean indicative 1-bit DSD sigma-delta profile (flat audible floor + gentle ultrasonic shaping)
    let mut bins_dbfs = Vec::with_capacity(SPECTRUM_BIN_COUNT);
    for b in 0..SPECTRUM_BIN_COUNT {
        let freq = ((b as f64) + 0.5) * (max_freq_hz as f64) / (SPECTRUM_BIN_COUNT as f64);
        let db = if freq <= 22_000.0 {
            -48.0
        } else {
            let t = ((freq - 22_000.0) / 26_000.0).clamp(0.0, 1.0);
            round_1dp(-48.0 + 14.0 * t * t)
        };
        bins_dbfs.push(db.clamp(MIN_DBFS, MAX_DBFS));
    }

    UltrasonicSpectrumReport {
        bins_dbfs,
        max_freq_hz,
        nyquist_hz,
        cutoff_freq_hz: None,
        audible_band_mean_dbfs: -48.0,
        ultrasonic_band_mean_dbfs: Some(-42.0),
        verdict: "dsdNative1Bit".to_string(),
        verdict_label: "1-bit DSD 原生位流".to_string(),
    }
}

fn analyze_dsf_file(file: &mut File, file_size: u64) -> Option<UltrasonicSpectrumReport> {
    let mut dsd_hdr = [0u8; 28];
    if read_window_bytes(file, 0, &mut dsd_hdr)? < 28 || &dsd_hdr[0..4] != b"DSD " {
        return None;
    }
    let dsd_chunk_size = u64::from_le_bytes([
        dsd_hdr[4], dsd_hdr[5], dsd_hdr[6], dsd_hdr[7], dsd_hdr[8], dsd_hdr[9], dsd_hdr[10],
        dsd_hdr[11],
    ]);
    if dsd_chunk_size < 28 || dsd_chunk_size.saturating_add(52) > file_size {
        return None;
    }

    let mut fmt = [0u8; 52];
    if read_window_bytes(file, dsd_chunk_size, &mut fmt)? < 52 || &fmt[0..4] != b"fmt " {
        return None;
    }
    let sample_rate = u32::from_le_bytes([fmt[28], fmt[29], fmt[30], fmt[31]]);
    if sample_rate == 0 {
        return None;
    }
    Some(build_dsd_report(sample_rate))
}

fn analyze_dff_file(file: &mut File, file_size: u64) -> Option<UltrasonicSpectrumReport> {
    let mut top = [0u8; 16];
    if read_window_bytes(file, 0, &mut top)? < 16 || &top[0..4] != b"FRM8" || &top[12..16] != b"DSD "
    {
        return None;
    }

    let mut sample_rate: u32 = 0;
    let mut pos: u64 = 16;

    for _ in 0..128 {
        if pos.saturating_add(12) > file_size {
            break;
        }
        let mut ck = [0u8; 12];
        if read_window_bytes(file, pos, &mut ck)? < 12 {
            break;
        }
        let id = &ck[0..4];
        let size = u64::from_be_bytes([
            ck[4], ck[5], ck[6], ck[7], ck[8], ck[9], ck[10], ck[11],
        ]);
        let data_start = pos + 12;
        let data_end = data_start.saturating_add(size).min(file_size);

        if id == b"PROP" && size >= 4 {
            let mut ptype = [0u8; 4];
            if read_window_bytes(file, data_start, &mut ptype)? == 4 && &ptype == b"SND " {
                let mut sub_pos = data_start + 4;
                for _ in 0..64 {
                    if sub_pos.saturating_add(12) > data_end {
                        break;
                    }
                    let mut sub_ck = [0u8; 12];
                    if read_window_bytes(file, sub_pos, &mut sub_ck)? < 12 {
                        break;
                    }
                    let sub_id = &sub_ck[0..4];
                    let sub_sz = u64::from_be_bytes([
                        sub_ck[4], sub_ck[5], sub_ck[6], sub_ck[7], sub_ck[8], sub_ck[9],
                        sub_ck[10], sub_ck[11],
                    ]);
                    let sub_data = sub_pos + 12;
                    if sub_id == b"FS  " && sub_sz >= 4 {
                        let mut b = [0u8; 4];
                        if read_window_bytes(file, sub_data, &mut b)? == 4 {
                            sample_rate = u32::from_be_bytes(b);
                            break;
                        }
                    }
                    let padded = sub_sz.saturating_add(sub_sz & 1);
                    let next = sub_data.saturating_add(padded);
                    if next <= sub_pos {
                        break;
                    }
                    sub_pos = next;
                }
            }
        }

        if sample_rate > 0 {
            break;
        }

        let padded = size.saturating_add(size & 1);
        let next_pos = data_start.saturating_add(padded);
        if next_pos <= pos || next_pos >= file_size {
            break;
        }
        pos = next_pos;
    }

    if sample_rate == 0 {
        return None;
    }
    Some(build_dsd_report(sample_rate))
}

// ============================================================================
// 4. Native RFC 9639 Pure-Rust FLAC Frame Decoder
// ============================================================================

fn flac_crc8(data: &[u8]) -> u8 {
    let mut crc: u8 = 0;
    for &byte in data {
        crc ^= byte;
        for _ in 0..8 {
            if (crc & 0x80) != 0 {
                crc = (crc << 1) ^ 0x07;
            } else {
                crc <<= 1;
            }
        }
    }
    crc
}

fn flac_crc16(data: &[u8]) -> u16 {
    let mut crc: u16 = 0;
    for &byte in data {
        crc ^= (byte as u16) << 8;
        for _ in 0..8 {
            if (crc & 0x8000) != 0 {
                crc = (crc << 1) ^ 0x8005;
            } else {
                crc <<= 1;
            }
        }
    }
    crc
}

fn id3v2_prefix_size(header10: &[u8]) -> Option<u64> {
    if header10.len() < 10 || &header10[0..3] != b"ID3" {
        return None;
    }
    if (header10[6] | header10[7] | header10[8] | header10[9]) & 0x80 != 0 {
        return None;
    }
    let body = ((header10[6] as u64) << 21)
        | ((header10[7] as u64) << 14)
        | ((header10[8] as u64) << 7)
        | (header10[9] as u64);
    let footer = if (header10[5] & 0x10) != 0 { 10 } else { 0 };
    10u64.checked_add(body)?.checked_add(footer)
}

/// Bounds-checked MSB-first bit reader for RFC 9639 FLAC frames.
struct BitReader<'a> {
    data: &'a [u8],
    bit_pos: usize,
}

impl<'a> BitReader<'a> {
    fn new(data: &'a [u8], byte_offset: usize) -> Option<Self> {
        let clamped = byte_offset.min(data.len());
        let bit_pos = clamped.checked_mul(8)?;
        Some(Self { data, bit_pos })
    }

    fn bits_remaining(&self) -> usize {
        self.data
            .len()
            .saturating_mul(8)
            .saturating_sub(self.bit_pos)
    }

    fn read_u64(&mut self, mut n: u32) -> Option<u64> {
        if n == 0 {
            return Some(0);
        }
        if n > 64 || (n as usize) > self.bits_remaining() {
            return None;
        }
        let mut val: u64 = 0;
        while n > 0 {
            let byte_idx = self.bit_pos >> 3;
            let bit_off = (self.bit_pos & 7) as u32;
            let avail_in_byte = 8 - bit_off;
            let take = n.min(avail_in_byte);
            let shift = avail_in_byte - take;
            let mask: u8 = if take == 8 {
                0xFF
            } else {
                (1u8 << take) - 1
            };
            let bits = (self.data[byte_idx] >> shift) & mask;
            val = (val << take) | (bits as u64);
            self.bit_pos += take as usize;
            n -= take;
        }
        Some(val)
    }

    fn read_i64_signed(&mut self, n: u32) -> Option<i64> {
        if n == 0 {
            return Some(0);
        }
        if n > 64 {
            return None;
        }
        let raw = self.read_u64(n)?;
        if n == 64 {
            return Some(raw as i64);
        }
        let shift = 64 - n;
        Some(((raw << shift) as i64) >> shift)
    }

    /// Read unary-coded zero count terminated by a single `1` bit.
    fn read_unary_zeros(&mut self) -> Option<u32> {
        let mut zeros: u32 = 0;
        loop {
            let byte_idx = self.bit_pos >> 3;
            if byte_idx >= self.data.len() {
                return None;
            }
            let bit_off = (self.bit_pos & 7) as u32;
            let shifted = self.data[byte_idx] << bit_off;
            if shifted != 0 {
                let lz = shifted.leading_zeros();
                zeros = zeros.checked_add(lz)?;
                self.bit_pos += (lz as usize) + 1;
                return Some(zeros);
            }
            let avail = 8 - bit_off;
            zeros = zeros.checked_add(avail)?;
            self.bit_pos += avail as usize;
            // Reject pathological runaway zero streams on corrupted data
            if zeros > 1_048_576 {
                return None;
            }
        }
    }

    /// Consume 0..=7 zero padding bits to reach the next byte boundary and return byte index.
    fn align_to_byte_zero_padded(&mut self) -> Option<usize> {
        let rem = (self.bit_pos & 7) as u32;
        if rem != 0 {
            let pad = self.read_u64(8 - rem)?;
            if pad != 0 {
                return None;
            }
        }
        Some(self.bit_pos >> 3)
    }
}

fn decode_flac_utf8_len(slice: &[u8], allow_7_bytes: bool) -> Option<usize> {
    let first = *slice.first()?;
    let len = if (first & 0x80) == 0 {
        1
    } else if (first & 0xE0) == 0xC0 {
        2
    } else if (first & 0xF0) == 0xE0 {
        3
    } else if (first & 0xF8) == 0xF0 {
        4
    } else if (first & 0xFC) == 0xF8 {
        5
    } else if (first & 0xFE) == 0xFC {
        6
    } else if first == 0xFE && allow_7_bytes {
        7
    } else {
        return None;
    };
    if slice.len() < len {
        return None;
    }
    for &b in &slice[1..len] {
        if (b & 0xC0) != 0x80 {
            return None;
        }
    }
    Some(len)
}

#[derive(Debug, Clone, Copy)]
struct FlacFrameHeader {
    header_len: usize,
    block_size: usize,
    channels: u16,
    bits_per_sample: u16,
    channel_assignment: u8,
}

fn parse_flac_frame_header(
    buf: &[u8],
    pos: usize,
    stream_info: &FlacBasicInfo,
) -> Option<FlacFrameHeader> {
    if pos.saturating_add(6) > buf.len() {
        return None;
    }
    let slice = &buf[pos..];

    // 14-bit sync code `0xFFF8` (fixed) or `0xFFF9` (variable)
    if slice[0] != 0xFF || (slice[1] & 0xFE) != 0xF8 {
        return None;
    }
    let is_variable_blocksize = (slice[1] & 0x01) != 0;

    let bs_code = slice[2] >> 4;
    let sr_code = slice[2] & 0x0F;
    if bs_code == 0 || sr_code == 0x0F {
        return None;
    }

    let ch_assign = slice[3] >> 4;
    let ss_code = (slice[3] >> 1) & 0x07;
    let reserved_zero = slice[3] & 0x01;
    if reserved_zero != 0 || ss_code == 3 || ch_assign >= 11 {
        return None;
    }

    let channels: u16 = if ch_assign <= 7 {
        (ch_assign as u16) + 1
    } else {
        2
    };
    if stream_info.channels > 0 && channels != stream_info.channels {
        return None;
    }

    let bits_per_sample: u16 = match ss_code {
        0 => stream_info.bits_per_sample,
        1 => 8,
        2 => 12,
        4 => 16,
        5 => 20,
        6 => 24,
        7 => 32,
        _ => return None,
    };
    if !(4..=32).contains(&bits_per_sample) {
        return None;
    }
    if stream_info.bits_per_sample > 0 && bits_per_sample != stream_info.bits_per_sample {
        return None;
    }

    let utf8_len = decode_flac_utf8_len(&slice[4..], is_variable_blocksize)?;
    let mut cursor = 4 + utf8_len;

    let block_size: usize = match bs_code {
        1 => 192,
        2..=5 => 576usize << (bs_code - 2),
        6 => {
            if cursor >= slice.len() {
                return None;
            }
            let bs = (slice[cursor] as usize) + 1;
            cursor += 1;
            bs
        }
        7 => {
            if cursor + 2 > slice.len() {
                return None;
            }
            let raw = u16::from_be_bytes([slice[cursor], slice[cursor + 1]]);
            if raw == u16::MAX {
                return None;
            }
            cursor += 2;
            (raw as usize) + 1
        }
        8..=15 => 256usize << (bs_code - 8),
        _ => return None,
    };
    if block_size == 0 || block_size > 65_535 {
        return None;
    }

    let frame_sample_rate: u32 = match sr_code {
        0 => stream_info.sample_rate,
        1 => 88_200,
        2 => 176_400,
        3 => 192_000,
        4 => 8_000,
        5 => 16_000,
        6 => 22_050,
        7 => 24_000,
        8 => 32_000,
        9 => 44_100,
        10 => 48_000,
        11 => 96_000,
        12 => {
            if cursor >= slice.len() {
                return None;
            }
            let sr = (slice[cursor] as u32) * 1000;
            cursor += 1;
            sr
        }
        13 => {
            if cursor + 2 > slice.len() {
                return None;
            }
            let sr = u16::from_be_bytes([slice[cursor], slice[cursor + 1]]) as u32;
            cursor += 2;
            sr
        }
        14 => {
            if cursor + 2 > slice.len() {
                return None;
            }
            let sr = (u16::from_be_bytes([slice[cursor], slice[cursor + 1]]) as u32) * 10;
            cursor += 2;
            sr
        }
        _ => return None,
    };
    if frame_sample_rate == 0 {
        return None;
    }
    if stream_info.sample_rate > 0 && frame_sample_rate != stream_info.sample_rate {
        return None;
    }

    if cursor >= slice.len() {
        return None;
    }
    if flac_crc8(&slice[..cursor]) != slice[cursor] {
        return None;
    }

    Some(FlacFrameHeader {
        header_len: cursor + 1,
        block_size,
        channels,
        bits_per_sample,
        channel_assignment: ch_assign,
    })
}

fn decode_flac_residual(
    br: &mut BitReader<'_>,
    block_size: usize,
    predictor_order: usize,
) -> Option<Vec<i64>> {
    if predictor_order > block_size {
        return None;
    }
    let coding_method = br.read_u64(2)? as u8;
    let (param_bits, escape_code): (u32, u32) = match coding_method {
        0 => (4, 15), // Rice (4-bit parameter)
        1 => (5, 31), // Rice2 (5-bit parameter)
        _ => return None,
    };

    let partition_order = br.read_u64(4)? as u32;
    let num_partitions = 1usize << partition_order;
    if (block_size & (num_partitions - 1)) != 0 {
        return None;
    }
    let partition_samples = block_size >> partition_order;
    if partition_samples < predictor_order {
        return None;
    }

    let total_residuals = block_size - predictor_order;
    let mut residuals = Vec::with_capacity(total_residuals);

    for part in 0..num_partitions {
        let count = if part == 0 {
            partition_samples - predictor_order
        } else {
            partition_samples
        };
        let rice_param = br.read_u64(param_bits)? as u32;

        if rice_param == escape_code {
            let raw_bits = br.read_u64(5)? as u32;
            if raw_bits == 0 {
                residuals.resize(residuals.len() + count, 0);
            } else {
                for _ in 0..count {
                    residuals.push(br.read_i64_signed(raw_bits)?);
                }
            }
        } else {
            let max_q = u64::MAX >> rice_param;
            for _ in 0..count {
                let q = br.read_unary_zeros()? as u64;
                if q > max_q {
                    return None;
                }
                let r = if rice_param > 0 {
                    br.read_u64(rice_param)?
                } else {
                    0
                };
                let folded = (q << rice_param).checked_add(r)?;
                // Branchless signed zigzag decode: 0->0, 1->-1, 2->1, 3->-2, 4->2 ...
                let signed = ((folded >> 1) as i64) ^ -((folded & 1) as i64);
                residuals.push(signed);
            }
        }
    }

    if residuals.len() != total_residuals {
        return None;
    }
    Some(residuals)
}

fn decode_flac_subframe(
    br: &mut BitReader<'_>,
    block_size: usize,
    subframe_bps: u16,
) -> Option<Vec<i64>> {
    // Subframe header: 1-bit zero pad, 6-bit type, 1-bit wasted-bits flag
    let pad = br.read_u64(1)?;
    if pad != 0 {
        return None;
    }
    let sf_type = br.read_u64(6)? as u8;
    let wasted_flag = br.read_u64(1)?;

    let wasted_bits: u32 = if wasted_flag != 0 {
        let zeros = br.read_unary_zeros()?;
        zeros.checked_add(1)?
    } else {
        0
    };
    if wasted_bits >= subframe_bps as u32 {
        return None;
    }
    let eff_bps = (subframe_bps as u32) - wasted_bits;

    let mut samples = Vec::with_capacity(block_size);

    match sf_type {
        // Constant subframe
        0 => {
            let v = br.read_i64_signed(eff_bps)?;
            samples.resize(block_size, v);
        }
        // Verbatim subframe
        1 => {
            for _ in 0..block_size {
                samples.push(br.read_i64_signed(eff_bps)?);
            }
        }
        // Fixed predictor subframe (order 0..=4)
        8..=12 => {
            let order = (sf_type - 8) as usize;
            if order > block_size {
                return None;
            }
            for _ in 0..order {
                samples.push(br.read_i64_signed(eff_bps)?);
            }
            let residuals = decode_flac_residual(br, block_size, order)?;
            for (idx, &res) in residuals.iter().enumerate() {
                let i = order + idx;
                let pred: i64 = match order {
                    0 => 0,
                    1 => samples[i - 1],
                    2 => samples[i - 1].checked_mul(2)?.checked_sub(samples[i - 2])?,
                    3 => samples[i - 1]
                        .checked_mul(3)?
                        .checked_sub(samples[i - 2].checked_mul(3)?)?
                        .checked_add(samples[i - 3])?,
                    4 => samples[i - 1]
                        .checked_mul(4)?
                        .checked_sub(samples[i - 2].checked_mul(6)?)?
                        .checked_add(samples[i - 3].checked_mul(4)?)?
                        .checked_sub(samples[i - 4])?,
                    _ => return None,
                };
                samples.push(pred.checked_add(res)?);
            }
        }
        // LPC predictor subframe (order 1..=32) using `i64` arithmetic so 24/32-bit never overflows
        32..=63 => {
            let order = (sf_type - 31) as usize;
            if order > block_size {
                return None;
            }
            for _ in 0..order {
                samples.push(br.read_i64_signed(eff_bps)?);
            }
            let prec_minus_1 = br.read_u64(4)? as u32;
            if prec_minus_1 == 15 {
                return None;
            }
            let qlp_precision = prec_minus_1 + 1;
            let qlp_shift = br.read_i64_signed(5)?;
            if qlp_shift < 0 {
                return None;
            }
            let shift = qlp_shift as u32;

            let mut coeffs = [0i64; 32];
            for coeff in coeffs.iter_mut().take(order) {
                *coeff = br.read_i64_signed(qlp_precision)?;
            }

            let residuals = decode_flac_residual(br, block_size, order)?;
            for (idx, &res) in residuals.iter().enumerate() {
                let i = order + idx;
                let mut acc: i64 = 0;
                for (j, &c) in coeffs.iter().take(order).enumerate() {
                    let prod = c.checked_mul(samples[i - 1 - j])?;
                    acc = acc.checked_add(prod)?;
                }
                let pred = acc >> shift;
                samples.push(pred.checked_add(res)?);
            }
        }
        _ => return None,
    }

    if wasted_bits > 0 {
        for s in &mut samples {
            *s <<= wasted_bits;
        }
    }

    Some(samples)
}

/// Decoded raw integer samples of a single CRC-verified RFC 9639 FLAC frame (shared with `purity.rs`).
#[derive(Debug, Clone)]
pub(crate) struct FlacDecodedIntFrame {
    pub bits_per_sample: u16,
    pub block_size: usize,
    pub channels: Vec<Vec<i64>>,
}

fn decode_single_flac_frame_raw(
    buf: &[u8],
    pos: usize,
    stream_info: &FlacBasicInfo,
) -> Option<(FlacDecodedIntFrame, usize)> {
    let hdr = parse_flac_frame_header(buf, pos, stream_info)?;
    let subframe_start = pos.checked_add(hdr.header_len)?;
    let mut br = BitReader::new(buf, subframe_start)?;

    let ch_count = hdr.channels as usize;
    let mut channel_samples: Vec<Vec<i64>> = Vec::with_capacity(ch_count);

    for ch in 0..ch_count {
        // Side channel carries exact `bps + 1` bit width for Left-Side (8), Side-Right (9), Mid-Side (10)
        let is_side = (hdr.channel_assignment == 8 && ch == 1)
            || (hdr.channel_assignment == 9 && ch == 0)
            || (hdr.channel_assignment == 10 && ch == 1);
        let subframe_bps = if is_side {
            hdr.bits_per_sample + 1
        } else {
            hdr.bits_per_sample
        };
        let sf = decode_flac_subframe(&mut br, hdr.block_size, subframe_bps)?;
        channel_samples.push(sf);
    }

    // Verify zero-padding to byte boundary and 16-bit frame CRC footer (RFC 9639 Section 9.3)
    let crc_offset = br.align_to_byte_zero_padded()?;
    if crc_offset.checked_add(2)? > buf.len() {
        return None;
    }
    let expected_crc16 = u16::from_be_bytes([buf[crc_offset], buf[crc_offset + 1]]);
    if flac_crc16(&buf[pos..crc_offset]) != expected_crc16 {
        return None;
    }

    // Inter-channel stereo decorrelation
    match hdr.channel_assignment {
        // Left-Side: ch0 = L, ch1 = S = L - R  =>  R = L - S
        8 => {
            if channel_samples.len() != 2 {
                return None;
            }
            for i in 0..hdr.block_size {
                let l = channel_samples[0][i];
                let s = channel_samples[1][i];
                channel_samples[1][i] = l.checked_sub(s)?;
            }
        }
        // Side-Right: ch0 = S = L - R, ch1 = R  =>  L = R + S
        9 => {
            if channel_samples.len() != 2 {
                return None;
            }
            for i in 0..hdr.block_size {
                let s = channel_samples[0][i];
                let r = channel_samples[1][i];
                channel_samples[0][i] = r.checked_add(s)?;
            }
        }
        // Mid-Side: ch0 = M = (L + R) >> 1, ch1 = S = L - R
        10 => {
            if channel_samples.len() != 2 {
                return None;
            }
            for i in 0..hdr.block_size {
                let mut mid = channel_samples[0][i];
                let side = channel_samples[1][i];
                mid = mid.checked_mul(2)?.checked_add(side & 1)?;
                channel_samples[0][i] = mid.checked_add(side)? >> 1;
                channel_samples[1][i] = mid.checked_sub(side)? >> 1;
            }
        }
        _ => {}
    }

    Some((
        FlacDecodedIntFrame {
            bits_per_sample: hdr.bits_per_sample,
            block_size: hdr.block_size,
            channels: channel_samples,
        },
        crc_offset + 2,
    ))
}

/// Decode up to `max_frames` CRC-8 + CRC-16 verified RFC 9639 FLAC frames from `bytes`
/// returning untouched per-channel `i64` integer PCM samples (used by `purity.rs` for true
/// decoded `or_mask` / `effective_bit_depth` and DR telemetry).
pub(crate) fn decode_flac_int_frames_from_slice(
    bytes: &[u8],
    stream_info: &FlacBasicInfo,
    max_frames: usize,
) -> Vec<FlacDecodedIntFrame> {
    if bytes.len() < 8 || max_frames == 0 {
        return Vec::new();
    }

    let mut out = Vec::new();
    let mut pos = 0usize;

    while pos + 8 <= bytes.len() && out.len() < max_frames {
        if bytes[pos] == 0xFF && (bytes[pos + 1] & 0xFE) == 0xF8 {
            if let Some((frame, next_pos)) = decode_single_flac_frame_raw(bytes, pos, stream_info) {
                out.push(frame);
                if next_pos > pos {
                    pos = next_pos;
                    continue;
                }
            }
        }
        pos += 1;
    }

    out
}

fn decode_single_flac_frame(
    buf: &[u8],
    pos: usize,
    stream_info: &FlacBasicInfo,
) -> Option<(Vec<f64>, usize)> {
    let (raw, next_pos) = decode_single_flac_frame_raw(buf, pos, stream_info)?;
    let ch_count = raw.channels.len().max(1);
    let scale = (1u64 << (raw.bits_per_sample - 1)) as f64;
    let inv_scale_ch = 1.0 / (scale * (ch_count as f64));
    let mut mono = Vec::with_capacity(raw.block_size);
    for i in 0..raw.block_size {
        let mut sum = 0.0_f64;
        for ch in &raw.channels {
            sum += ch[i] as f64;
        }
        mono.push((sum * inv_scale_ch).clamp(-1.0, 1.0));
    }

    Some((mono, next_pos))
}

/// Scan `bytes` for valid RFC 9639 FLAC frames matching `stream_info` (verified by both
/// header CRC-8 and footer CRC-16) and decode up to `max_frames` complete frames into
/// normalized mono `f64` PCM samples (`[-1.0, 1.0]`).
pub fn decode_flac_frames_from_slice(
    bytes: &[u8],
    stream_info: &FlacBasicInfo,
    max_frames: usize,
) -> Vec<f64> {
    if bytes.len() < 8 || max_frames == 0 {
        return Vec::new();
    }

    let mut out = Vec::new();
    let mut decoded_frames = 0usize;
    let mut pos = 0usize;

    while pos + 8 <= bytes.len() && decoded_frames < max_frames {
        if bytes[pos] == 0xFF && (bytes[pos + 1] & 0xFE) == 0xF8 {
            if let Some((samples, next_pos)) = decode_single_flac_frame(bytes, pos, stream_info) {
                out.extend_from_slice(&samples);
                decoded_frames += 1;
                if next_pos > pos {
                    pos = next_pos;
                    continue;
                }
            }
        }
        pos += 1;
    }

    out
}

fn analyze_flac_file(
    file: &mut File,
    file_size: u64,
    flac_offset: u64,
) -> Option<UltrasonicSpectrumReport> {
    let mut pos = flac_offset.checked_add(4)?;
    let mut stream_info: Option<FlacBasicInfo> = None;
    let mut reached_last = false;

    for _ in 0..256 {
        if pos.saturating_add(4) > file_size {
            return None;
        }
        let mut hdr = [0u8; 4];
        if read_window_bytes(file, pos, &mut hdr)? < 4 {
            return None;
        }
        let is_last = (hdr[0] & 0x80) != 0;
        let block_type = hdr[0] & 0x7F;
        if block_type == 127 {
            return None;
        }
        let block_len = ((hdr[1] as u64) << 16) | ((hdr[2] as u64) << 8) | (hdr[3] as u64);
        let data_start = pos + 4;
        let block_end = data_start.checked_add(block_len)?;
        if block_end > file_size {
            return None;
        }

        if block_type == 0 && block_len == 34 {
            let mut si = [0u8; 34];
            if read_window_bytes(file, data_start, &mut si)? == 34 {
                let packed = u64::from_be_bytes([
                    si[10], si[11], si[12], si[13], si[14], si[15], si[16], si[17],
                ]);
                let sample_rate = ((packed >> 44) & 0xF_FFFF) as u32;
                let channels = (((packed >> 41) & 0x7) as u16) + 1;
                let bits_per_sample = (((packed >> 36) & 0x1F) as u16) + 1;
                let total_samples = packed & 0xF_FFFF_FFFF;

                if sample_rate > 0
                    && (1..=8).contains(&channels)
                    && (4..=32).contains(&bits_per_sample)
                {
                    stream_info = Some(FlacBasicInfo {
                        sample_rate,
                        channels,
                        bits_per_sample,
                        total_samples,
                    });
                }
            }
        }

        pos = block_end;
        if is_last {
            reached_last = true;
            break;
        }
    }

    if !reached_last {
        return None;
    }
    let info = stream_info?;
    let audio_offset = pos;
    let audio_bytes = file_size.saturating_sub(audio_offset);
    if audio_bytes < 8 {
        return None;
    }

    let mut windows: Vec<Vec<f64>> = Vec::with_capacity(FLAC_SCAN_WINDOW_COUNT);
    let full_read_limit = (FLAC_SCAN_WINDOW_BYTES as u64) * (FLAC_SCAN_WINDOW_COUNT as u64);

    if audio_bytes <= full_read_limit {
        let mut buf = vec![0u8; audio_bytes as usize];
        let got = read_window_bytes(file, audio_offset, &mut buf)?;
        let decoded = decode_flac_frames_from_slice(
            &buf[..got],
            &info,
            FLAC_SCAN_WINDOW_COUNT * FLAC_FRAMES_PER_WINDOW,
        );
        if !decoded.is_empty() {
            windows.push(decoded);
        }
    } else {
        let mut buf = vec![0u8; FLAC_SCAN_WINDOW_BYTES];
        let interior_start = ((audio_bytes as f64) * ACTIVE_SCAN_START_RATIO) as u64;
        let interior_span = (((audio_bytes as f64) * ACTIVE_SCAN_SPAN_RATIO) as u64).max(1);
        let mut candidates: Vec<Vec<f64>> = Vec::with_capacity(FLAC_CANDIDATE_WINDOWS);

        for i in 0..FLAC_CANDIDATE_WINDOWS {
            let seg_start = interior_start
                + (i as u128 * interior_span as u128 / FLAC_CANDIDATE_WINDOWS as u128) as u64;
            let seg_end = interior_start
                + ((i + 1) as u128 * interior_span as u128 / FLAC_CANDIDATE_WINDOWS as u128)
                    as u64;
            let seg_len = seg_end.saturating_sub(seg_start);
            let rel_off = seg_start
                .saturating_add(seg_len.saturating_sub(FLAC_SCAN_WINDOW_BYTES as u64) / 2)
                .min(audio_bytes.saturating_sub(8));
            let max_avail = audio_bytes.saturating_sub(rel_off);
            let to_read = (FLAC_SCAN_WINDOW_BYTES as u64).min(max_avail) as usize;
            if to_read < 8 {
                continue;
            }
            let got = read_window_bytes(file, audio_offset + rel_off, &mut buf[..to_read])?;
            let decoded =
                decode_flac_frames_from_slice(&buf[..got], &info, FLAC_FRAMES_PER_WINDOW);
            if !decoded.is_empty() {
                candidates.push(decoded);
            }
        }
        windows = select_highest_rms_windows(candidates, FLAC_SCAN_WINDOW_COUNT);
    }

    if windows.is_empty() {
        return None;
    }
    let refs: Vec<&[f64]> = windows.iter().map(|w| w.as_slice()).collect();
    Some(analyze_pcm_windows_spectrum(&refs, info.sample_rate))
}

// ============================================================================
// 5. Public File-Level Entry Point (Strictly Offline Read-Only)
// ============================================================================

/// Perform strictly offline, read-only ultrasonic spectrum & fake-upsample analysis on an
/// audio file (`WAV`/`RF64`, `AIFF`/`AIFC`, `FLAC`, `DSF`, `DFF`).
///
/// Returns `None` on unsupported formats, unreadable paths, or truncated/unparseable files
/// without ever panicking.
pub fn analyze_file_spectrum(path: &Path) -> Option<UltrasonicSpectrumReport> {
    let meta = fs::metadata(path).ok()?;
    if !meta.is_file() {
        return None;
    }
    let file_size = meta.len();
    if file_size < 12 {
        return None;
    }

    let mut file = File::open(path).ok()?;
    let mut magic = [0u8; 16];
    let magic_len = read_window_bytes(&mut file, 0, &mut magic)?;

    // 1. RIFF / RF64 WAV
    if magic_len >= 12
        && (&magic[0..4] == b"RIFF" || &magic[0..4] == b"RF64")
        && &magic[8..12] == b"WAVE"
    {
        return analyze_wav_file(&mut file, file_size);
    }

    // 2. AIFF / AIFC
    if magic_len >= 12
        && &magic[0..4] == b"FORM"
        && (&magic[8..12] == b"AIFF" || &magic[8..12] == b"AIFC")
    {
        return analyze_aiff_file(&mut file, file_size);
    }

    // 3. FLAC (native `fLaC` or ID3v2-prefixed `fLaC`)
    if magic_len >= 4 && &magic[0..4] == b"fLaC" {
        return analyze_flac_file(&mut file, file_size, 0);
    }
    if magic_len >= 10 && &magic[0..3] == b"ID3" {
        let mut offset = 0u64;
        for _ in 0..4 {
            let mut id3_hdr = [0u8; 10];
            if read_window_bytes(&mut file, offset, &mut id3_hdr)? < 10 {
                break;
            }
            if let Some(id3_len) = id3v2_prefix_size(&id3_hdr) {
                offset = offset.checked_add(id3_len)?;
                if offset.saturating_add(4) > file_size {
                    return None;
                }
                let mut probe4 = [0u8; 4];
                if read_window_bytes(&mut file, offset, &mut probe4)? == 4 && &probe4 == b"fLaC" {
                    return analyze_flac_file(&mut file, file_size, offset);
                }
            } else {
                break;
            }
        }
    }

    // 4. Sony `.dsf` & Philips `.dff` (DSDIFF)
    if magic_len >= 4 && &magic[0..4] == b"DSD " {
        return analyze_dsf_file(&mut file, file_size);
    }
    if magic_len >= 16 && &magic[0..4] == b"FRM8" && &magic[12..16] == b"DSD " {
        return analyze_dff_file(&mut file, file_size);
    }

    None
}

// ============================================================================
// 6. Comprehensive Unit Tests
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use tempfile::tempdir;

    /// Minimal MSB-first bit writer for building bit-exact RFC 9639 FLAC test frames.
    struct BitWriter {
        bytes: Vec<u8>,
        cur_byte: u8,
        cur_bits: u32,
    }

    impl BitWriter {
        fn new() -> Self {
            Self {
                bytes: Vec::new(),
                cur_byte: 0,
                cur_bits: 0,
            }
        }

        fn write_bits(&mut self, val: u64, n: u32) {
            for i in (0..n).rev() {
                let bit = ((val >> i) & 1) as u8;
                self.cur_byte = (self.cur_byte << 1) | bit;
                self.cur_bits += 1;
                if self.cur_bits == 8 {
                    self.bytes.push(self.cur_byte);
                    self.cur_byte = 0;
                    self.cur_bits = 0;
                }
            }
        }

        fn write_signed(&mut self, val: i64, n: u32) {
            let mask = if n == 64 { u64::MAX } else { (1u64 << n) - 1 };
            self.write_bits((val as u64) & mask, n);
        }

        fn write_unary_zeros(&mut self, zeros: u32) {
            for _ in 0..zeros {
                self.write_bits(0, 1);
            }
            self.write_bits(1, 1);
        }

        fn write_rice_signed(&mut self, val: i64, param: u32) {
            let folded: u64 = if val >= 0 {
                (val as u64) << 1
            } else {
                (((-val - 1) as u64) << 1) | 1
            };
            let q = (folded >> param) as u32;
            let r = folded & ((1u64 << param) - 1);
            self.write_unary_zeros(q);
            if param > 0 {
                self.write_bits(r, param);
            }
        }

        fn align_zero_pad(&mut self) {
            if self.cur_bits != 0 {
                let pad = 8 - self.cur_bits;
                self.write_bits(0, pad);
            }
        }

        fn finalize_with_crc16(mut self) -> Vec<u8> {
            self.align_zero_pad();
            let crc = flac_crc16(&self.bytes);
            self.bytes.push((crc >> 8) as u8);
            self.bytes.push((crc & 0xFF) as u8);
            self.bytes
        }
    }

    fn write_flac_frame_header(
        bw: &mut BitWriter,
        bs_code: u8,
        sr_code: u8,
        ch_assign: u8,
        ss_code: u8,
        frame_no: u8,
    ) {
        let mut hdr = Vec::new();
        hdr.push(0xFF);
        hdr.push(0xF8);
        hdr.push((bs_code << 4) | (sr_code & 0x0F));
        hdr.push((ch_assign << 4) | ((ss_code & 0x07) << 1));
        hdr.push(frame_no);
        let crc8 = flac_crc8(&hdr);
        for &b in &hdr {
            bw.write_bits(b as u64, 8);
        }
        bw.write_bits(crc8 as u64, 8);
    }

    fn encode_ieee_extended_80(rate: u32) -> [u8; 10] {
        if rate == 0 {
            return [0u8; 10];
        }
        let lz = rate.leading_zeros();
        let msb_bit = 31 - lz;
        let exponent = (16_383 + msb_bit) as u16;
        let mantissa = (rate as u64) << (63 - msb_bit);
        let mut out = [0u8; 10];
        out[0..2].copy_from_slice(&exponent.to_be_bytes());
        out[2..10].copy_from_slice(&mantissa.to_be_bytes());
        out
    }

    fn write_wav_24bit_stereo(path: &Path, sample_rate: u32, mono: &[f64]) {
        let mut payload = Vec::with_capacity(mono.len() * 6);
        for &s in mono {
            let v = (s.clamp(-1.0, 1.0) * 8_388_607.0).round() as i32;
            let b = v.to_le_bytes();
            payload.extend_from_slice(&b[0..3]);
            payload.extend_from_slice(&b[0..3]);
        }
        let data_size = payload.len() as u32;
        let riff_size = 36 + data_size;
        let byte_rate = sample_rate * 2 * 3;

        let mut f = File::create(path).unwrap();
        f.write_all(b"RIFF").unwrap();
        f.write_all(&riff_size.to_le_bytes()).unwrap();
        f.write_all(b"WAVE").unwrap();
        f.write_all(b"fmt ").unwrap();
        f.write_all(&16u32.to_le_bytes()).unwrap();
        f.write_all(&1u16.to_le_bytes()).unwrap();
        f.write_all(&2u16.to_le_bytes()).unwrap();
        f.write_all(&sample_rate.to_le_bytes()).unwrap();
        f.write_all(&byte_rate.to_le_bytes()).unwrap();
        f.write_all(&6u16.to_le_bytes()).unwrap();
        f.write_all(&24u16.to_le_bytes()).unwrap();
        f.write_all(b"data").unwrap();
        f.write_all(&data_size.to_le_bytes()).unwrap();
        f.write_all(&payload).unwrap();
    }

    fn write_aiff_24bit_stereo(path: &Path, sample_rate: u32, mono: &[f64]) {
        let mut pcm = Vec::with_capacity(mono.len() * 6);
        for &s in mono {
            let v = (s.clamp(-1.0, 1.0) * 8_388_607.0).round() as i32;
            let b = v.to_be_bytes();
            pcm.extend_from_slice(&b[1..4]);
            pcm.extend_from_slice(&b[1..4]);
        }
        let num_frames = mono.len() as u32;
        let ssnd_size = 8 + pcm.len() as u32;
        let ssnd_padded = ssnd_size + (ssnd_size & 1);
        let form_size = 4 + (8 + 18) + (8 + ssnd_padded);

        let mut f = File::create(path).unwrap();
        f.write_all(b"FORM").unwrap();
        f.write_all(&form_size.to_be_bytes()).unwrap();
        f.write_all(b"AIFF").unwrap();
        f.write_all(b"COMM").unwrap();
        f.write_all(&18u32.to_be_bytes()).unwrap();
        f.write_all(&2u16.to_be_bytes()).unwrap();
        f.write_all(&num_frames.to_be_bytes()).unwrap();
        f.write_all(&24u16.to_be_bytes()).unwrap();
        f.write_all(&encode_ieee_extended_80(sample_rate)).unwrap();
        f.write_all(b"SSND").unwrap();
        f.write_all(&ssnd_size.to_be_bytes()).unwrap();
        f.write_all(&0u32.to_be_bytes()).unwrap();
        f.write_all(&0u32.to_be_bytes()).unwrap();
        f.write_all(&pcm).unwrap();
        if (ssnd_size & 1) == 1 {
            f.write_all(&[0u8]).unwrap();
        }
    }

    fn synth_tones(sample_rate: u32, len: usize, tones: &[(f64, f64)]) -> Vec<f64> {
        let sr = sample_rate as f64;
        (0..len)
            .map(|n| {
                let t = (n as f64) / sr;
                let sum: f64 = tones
                    .iter()
                    .map(|&(hz, amp)| amp * (std::f64::consts::TAU * hz * t).sin())
                    .sum();
                sum.clamp(-1.0, 1.0)
            })
            .collect()
    }

    #[test]
    fn test_fft_full_scale_sine_calibration_and_camel_case_json() {
        // Exact bin k = 32 at 96 kHz => 3000.0 Hz -> display bin 3 (3..4 kHz)
        let samples = synth_tones(96_000, 4096, &[(3_000.0, 1.0)]);
        let report = analyze_pcm_samples_spectrum(&samples, 96_000);

        assert_eq!(report.bins_dbfs.len(), SPECTRUM_BIN_COUNT);
        assert_eq!(report.nyquist_hz, 48_000);
        assert_eq!(report.max_freq_hz, 48_000);
        assert!(
            (-0.5..=0.0).contains(&report.bins_dbfs[3]),
            "expected ~0 dBFS at 3 kHz bin, got {}",
            report.bins_dbfs[3]
        );
        assert!(report
            .bins_dbfs
            .iter()
            .all(|&v| v.is_finite() && (-120.0..=0.0).contains(&v)));

        let json = serde_json::to_value(&report).unwrap();
        assert!(json.get("binsDbfs").is_some());
        assert!(json.get("maxFreqHz").is_some());
        assert!(json.get("nyquistHz").is_some());
        assert!(json.get("cutoffFreqHz").is_some());
        assert!(json.get("audibleBandMeanDbfs").is_some());
        assert!(json.get("ultrasonicBandMeanDbfs").is_some());
        assert!(json.get("verdict").is_some());
        assert!(json.get("verdictLabel").is_some());
    }

    #[test]
    fn test_verdicts_native_hires_suspected_upsample_redbook_lossy() {
        // 1. True 96 kHz Hi-Res with genuine ultrasonic harmonics up to 38 kHz
        let hires = synth_tones(
            96_000,
            8192,
            &[
                (1_500.0, 0.25),
                (5_000.0, 0.20),
                (12_000.0, 0.15),
                (26_000.0, 0.12),
                (34_000.0, 0.10),
                (38_000.0, 0.08),
            ],
        );
        let r_hires = analyze_pcm_samples_spectrum(&hires, 96_000);
        assert_eq!(r_hires.verdict, "nativeHiRes");
        assert!(r_hires.cutoff_freq_hz.unwrap_or(0) >= 35_000);
        assert!(r_hires.ultrasonic_band_mean_dbfs.unwrap() > -65.0);

        // 2. Suspected fake-upsampled 96 kHz (brickwall <= 20 kHz, dead ultrasonic band)
        let fake = synth_tones(
            96_000,
            8192,
            &[(1_500.0, 0.30), (6_000.0, 0.25), (14_000.0, 0.20), (19_500.0, 0.12)],
        );
        let r_fake = analyze_pcm_samples_spectrum(&fake, 96_000);
        assert_eq!(r_fake.verdict, "suspectedUpsample");
        assert!(r_fake.cutoff_freq_hz.unwrap_or(99_999) <= 22_600);
        assert!(r_fake.ultrasonic_band_mean_dbfs.unwrap() < -86.0);

        // 3. Standard Red Book 44.1 kHz lossless (content extending to 19.5 kHz)
        let cd = synth_tones(
            44_100,
            8192,
            &[(1_200.0, 0.30), (5_500.0, 0.25), (13_000.0, 0.20), (19_500.0, 0.15)],
        );
        let r_cd = analyze_pcm_samples_spectrum(&cd, 44_100);
        assert_eq!(r_cd.verdict, "redBook44k");
        assert!(r_cd.ultrasonic_band_mean_dbfs.is_none());
        assert!(r_cd.cutoff_freq_hz.unwrap_or(0) >= 18_500);

        // 4. Lossy transcode at 44.1 kHz (hard cutoff below 17.5 kHz)
        let lossy = synth_tones(
            44_100,
            8192,
            &[(1_200.0, 0.35), (5_500.0, 0.30), (14_000.0, 0.20)],
        );
        let r_lossy = analyze_pcm_samples_spectrum(&lossy, 44_100);
        assert_eq!(r_lossy.verdict, "lossyTranscode");
        assert!(r_lossy.cutoff_freq_hz.unwrap_or(99_999) < 17_500);
        assert!(r_lossy.audible_band_mean_dbfs > -55.0);
    }

    #[test]
    fn test_wav_aiff_dsf_dff_file_extractors() {
        let dir = tempdir().unwrap();

        // WAV 96 kHz native Hi-Res vs suspected upsample
        let wav_hires = dir.path().join("hires_96k.wav");
        write_wav_24bit_stereo(
            &wav_hires,
            96_000,
            &synth_tones(96_000, 4096, &[(2_000.0, 0.35), (32_000.0, 0.15)]),
        );
        let rep_wav_hi = analyze_file_spectrum(&wav_hires).expect("wav hires");
        assert_eq!(rep_wav_hi.verdict, "nativeHiRes");

        let wav_fake = dir.path().join("upsampled_96k.wav");
        write_wav_24bit_stereo(
            &wav_fake,
            96_000,
            &synth_tones(96_000, 4096, &[(2_000.0, 0.35), (15_000.0, 0.25)]),
        );
        let rep_wav_fake = analyze_file_spectrum(&wav_fake).expect("wav fake");
        assert_eq!(rep_wav_fake.verdict, "suspectedUpsample");

        // AIFF 96 kHz native Hi-Res
        let aiff_path = dir.path().join("master_96k.aiff");
        write_aiff_24bit_stereo(
            &aiff_path,
            96_000,
            &synth_tones(96_000, 4096, &[(3_000.0, 0.30), (35_000.0, 0.12)]),
        );
        let rep_aiff = analyze_file_spectrum(&aiff_path).expect("aiff hires");
        assert_eq!(rep_aiff.verdict, "nativeHiRes");

        // Sony DSF (DSD64)
        let dsf_path = dir.path().join("dsd64.dsf");
        {
            let mut f = File::create(&dsf_path).unwrap();
            let total_size = 28u64 + 52 + 12 + 64;
            f.write_all(b"DSD ").unwrap();
            f.write_all(&28u64.to_le_bytes()).unwrap();
            f.write_all(&total_size.to_le_bytes()).unwrap();
            f.write_all(&0u64.to_le_bytes()).unwrap();
            f.write_all(b"fmt ").unwrap();
            f.write_all(&52u64.to_le_bytes()).unwrap();
            f.write_all(&1u32.to_le_bytes()).unwrap();
            f.write_all(&0u32.to_le_bytes()).unwrap();
            f.write_all(&2u32.to_le_bytes()).unwrap();
            f.write_all(&2u32.to_le_bytes()).unwrap();
            f.write_all(&2_822_400u32.to_le_bytes()).unwrap();
            f.write_all(&1u32.to_le_bytes()).unwrap();
            f.write_all(&256u64.to_le_bytes()).unwrap();
            f.write_all(&4096u32.to_le_bytes()).unwrap();
            f.write_all(&0u32.to_le_bytes()).unwrap();
            f.write_all(b"data").unwrap();
            f.write_all(&(12u64 + 64).to_le_bytes()).unwrap();
            f.write_all(&[0x69u8; 64]).unwrap();
        }
        let rep_dsf = analyze_file_spectrum(&dsf_path).expect("dsf report");
        assert_eq!(rep_dsf.verdict, "dsdNative1Bit");
        assert_eq!(rep_dsf.nyquist_hz, 1_411_200);
        assert_eq!(rep_dsf.max_freq_hz, 48_000);
        assert_eq!(rep_dsf.bins_dbfs.len(), SPECTRUM_BIN_COUNT);

        // Philips DFF (DSD128)
        let dff_path = dir.path().join("dsd128.dff");
        {
            let mut prop_body = Vec::new();
            prop_body.extend_from_slice(b"SND ");
            prop_body.extend_from_slice(b"FS  ");
            prop_body.extend_from_slice(&4u64.to_be_bytes());
            prop_body.extend_from_slice(&5_644_800u32.to_be_bytes());

            let frm8_size = 4 + 12 + prop_body.len() as u64;
            let mut f = File::create(&dff_path).unwrap();
            f.write_all(b"FRM8").unwrap();
            f.write_all(&frm8_size.to_be_bytes()).unwrap();
            f.write_all(b"DSD ").unwrap();
            f.write_all(b"PROP").unwrap();
            f.write_all(&(prop_body.len() as u64).to_be_bytes()).unwrap();
            f.write_all(&prop_body).unwrap();
        }
        let rep_dff = analyze_file_spectrum(&dff_path).expect("dff report");
        assert_eq!(rep_dff.verdict, "dsdNative1Bit");
        assert_eq!(rep_dff.nyquist_hz, 2_822_400);
        assert_eq!(rep_dff.max_freq_hz, 48_000);
    }

    #[test]
    fn test_flac_decoder_fixed_rice_mid_side_wasted_bits_and_17bit_side() {
        // 16-bit Mid-Side stereo (`ch_assign = 10`), block_size = 192 (`bs_code = 1`), 96 kHz
        // L[i] = 24_000 + 16*i, R[i] = -24_000 + 16*i  =>  M[i] = 16*i, S[i] = 48_000 (requires 17-bit!)
        let info = FlacBasicInfo {
            sample_rate: 96_000,
            channels: 2,
            bits_per_sample: 16,
            total_samples: 192,
        };

        let mut bw = BitWriter::new();
        write_flac_frame_header(&mut bw, 1, 11, 10, 4, 0);

        // Subframe 0 (Mid, 16-bit): Fixed order 1 (`sf_type = 9`), wasted_bits = 4 -> eff_bps = 12
        bw.write_bits(0, 1); // zero pad
        bw.write_bits(9, 6); // FIXED order 1
        bw.write_bits(1, 1); // wasted_bits_flag = 1
        bw.write_unary_zeros(3); // k = 3 + 1 = 4
        bw.write_signed(0, 12); // warm-up sample 0 = 0
        // Residual: Rice 4-bit (method 0), partition_order = 0, rice_param = 1, 191 samples of +1
        bw.write_bits(0, 2);
        bw.write_bits(0, 4);
        bw.write_bits(1, 4);
        for _ in 1..192 {
            bw.write_rice_signed(1, 1);
        }

        // Subframe 1 (Side, 17-bit!): Constant (`sf_type = 0`), wasted = 0, value = 48_000
        bw.write_bits(0, 1);
        bw.write_bits(0, 6);
        bw.write_bits(0, 1);
        bw.write_signed(48_000, 17);

        let frame_bytes = bw.finalize_with_crc16();
        let decoded = decode_flac_frames_from_slice(&frame_bytes, &info, 2);
        assert_eq!(decoded.len(), 192);
        for (i, &got) in decoded.iter().enumerate() {
            let expected = ((i as f64) * 16.0) / 32_768.0;
            assert!(
                (got - expected).abs() < 1e-6,
                "Mid-Side sample {i} mismatch: got {got}, expected {expected}"
            );
        }
    }

    #[test]
    fn test_flac_decoder_24bit_lpc_rice2_left_side_no_i32_overflow() {
        // 24-bit Left-Side stereo (`ch_assign = 8`), block_size = 192, 96 kHz
        // L[i] = 4_000_000 + 1000*i (1536 * L[i-1] > 6.4e9 >> i32::MAX, verifying i64 LPC!)
        // R[i] = -5_000_000 + 1000*i  =>  S[i] = L - R = 9_000_000 (requires 25-bit signed!)
        let info = FlacBasicInfo {
            sample_rate: 96_000,
            channels: 2,
            bits_per_sample: 24,
            total_samples: 192,
        };

        let mut bw = BitWriter::new();
        write_flac_frame_header(&mut bw, 1, 11, 8, 6, 0);

        // Subframe 0 (Left, 24-bit): LPC order 2 (`sf_type = 33`), coeffs = [1536, -512], shift = 10
        bw.write_bits(0, 1);
        bw.write_bits(33, 6); // LPC order 2 (31 + 2)
        bw.write_bits(0, 1); // no wasted bits
        bw.write_signed(4_000_000, 24); // warm-up 0
        bw.write_signed(4_001_000, 24); // warm-up 1
        bw.write_bits(11, 4); // qlp_precision = 12 bits
        bw.write_signed(10, 5); // qlp_shift = 10
        bw.write_signed(1536, 12); // coeff[0]
        bw.write_signed(-512, 12); // coeff[1]
        // Residual: Rice2 (method 1, 5-bit param = 8), partition_order = 0, 190 samples of +500
        bw.write_bits(1, 2);
        bw.write_bits(0, 4);
        bw.write_bits(8, 5);
        for _ in 2..192 {
            bw.write_rice_signed(500, 8);
        }

        // Subframe 1 (Side, 25-bit!): Constant 9_000_000
        bw.write_bits(0, 1);
        bw.write_bits(0, 6);
        bw.write_bits(0, 1);
        bw.write_signed(9_000_000, 25);

        let frame_bytes = bw.finalize_with_crc16();
        let decoded = decode_flac_frames_from_slice(&frame_bytes, &info, 2);
        assert_eq!(decoded.len(), 192);
        for (i, &got) in decoded.iter().enumerate() {
            let expected = (-500_000.0 + 1000.0 * (i as f64)) / 8_388_608.0;
            assert!(
                (got - expected).abs() < 1e-6,
                "24-bit LPC Left-Side sample {i} mismatch: got {got}, expected {expected}"
            );
        }
    }

    #[test]
    fn test_flac_decoder_side_right_escaped_partitions_and_end_to_end_file() {
        // Side-Right (`ch_assign = 9`) with escaped Rice partitions (`raw_bits = 0` & `raw_bits = 10`)
        let info = FlacBasicInfo {
            sample_rate: 48_000,
            channels: 2,
            bits_per_sample: 16,
            total_samples: 192,
        };
        let mut bw = BitWriter::new();
        write_flac_frame_header(&mut bw, 1, 10, 9, 4, 0);

        // Subframe 0 (Side, 17-bit): Fixed order 0 (`sf_type = 8`), 2 partitions (order 1 => 96 each)
        bw.write_bits(0, 1);
        bw.write_bits(8, 6);
        bw.write_bits(0, 1);
        bw.write_bits(0, 2); // Rice 4-bit
        bw.write_bits(1, 4); // partition_order = 1 -> 2 partitions of 96
        // Partition 0: escaped, raw_bits = 0 (all zeros)
        bw.write_bits(15, 4);
        bw.write_bits(0, 5);
        // Partition 1: escaped, raw_bits = 10, 96 samples of -100
        bw.write_bits(15, 4);
        bw.write_bits(10, 5);
        for _ in 0..96 {
            bw.write_signed(-100, 10);
        }

        // Subframe 1 (Right, 16-bit): Constant 1000
        bw.write_bits(0, 1);
        bw.write_bits(0, 6);
        bw.write_bits(0, 1);
        bw.write_signed(1000, 16);

        let frame_bytes = bw.finalize_with_crc16();
        let decoded = decode_flac_frames_from_slice(&frame_bytes, &info, 2);
        assert_eq!(decoded.len(), 192);
        assert!((decoded[0] - 1000.0 / 32_768.0).abs() < 1e-6);
        assert!((decoded[96] - 950.0 / 32_768.0).abs() < 1e-6);

        // End-to-end ID3v2-prefixed 96 kHz FLAC file -> analyze_file_spectrum
        let dir = tempdir().unwrap();
        let flac_path = dir.path().join("id3_hires_96k.flac");
        let sig = synth_tones(96_000, 4096, &[(2_000.0, 0.35), (32_000.0, 0.15)]);

        let mut file_bytes = Vec::new();
        // Minimal 14-byte ID3v2.3 prefix (10-byte header + 4-byte body)
        file_bytes.extend_from_slice(b"ID3\x03\x00\x00\x00\x00\x00\x04TEST");
        file_bytes.extend_from_slice(b"fLaC");
        file_bytes.extend_from_slice(&[0x80, 0x00, 0x00, 34]);
        let mut si = [0u8; 34];
        si[0..2].copy_from_slice(&2048u16.to_be_bytes());
        si[2..4].copy_from_slice(&2048u16.to_be_bytes());
        let packed: u64 = ((96_000u64 & 0xF_FFFF) << 44) | ((15u64 & 0x1F) << 36) | 4096u64;
        si[10..18].copy_from_slice(&packed.to_be_bytes());
        file_bytes.extend_from_slice(&si);

        // Two Verbatim 2048-sample mono 16-bit frames (`bs_code = 11`, `sr_code = 11`, `ch_assign = 0`, `ss_code = 4`)
        for frame_no in 0u8..2u8 {
            let mut fbw = BitWriter::new();
            write_flac_frame_header(&mut fbw, 11, 11, 0, 4, frame_no);
            fbw.write_bits(0, 1);
            fbw.write_bits(1, 6); // Verbatim
            fbw.write_bits(0, 1);
            let start = (frame_no as usize) * 2048;
            for &s in &sig[start..start + 2048] {
                let q = (s * 32_767.0).round() as i64;
                fbw.write_signed(q, 16);
            }
            file_bytes.extend_from_slice(&fbw.finalize_with_crc16());
        }

        fs::write(&flac_path, &file_bytes).unwrap();
        let rep = analyze_file_spectrum(&flac_path).expect("id3-prefixed flac report");
        assert_eq!(rep.verdict, "nativeHiRes");
        assert!(rep.cutoff_freq_hz.unwrap_or(0) >= 30_000);
    }

    #[test]
    fn test_malformed_and_truncated_inputs_zero_panics() {
        // Empty, short, zero-rate, and non-finite slices
        let r_empty = analyze_pcm_samples_spectrum(&[], 96_000);
        assert_eq!(r_empty.bins_dbfs.len(), SPECTRUM_BIN_COUNT);

        let r_zero_sr = analyze_pcm_samples_spectrum(&[0.5; 2048], 0);
        assert_eq!(r_zero_sr.max_freq_hz, 0);

        let r_nan = analyze_pcm_samples_spectrum(&[f64::NAN, f64::INFINITY, -f64::INFINITY, 0.25], 44_100);
        assert_eq!(r_nan.bins_dbfs.len(), SPECTRUM_BIN_COUNT);
        assert!(r_nan.bins_dbfs.iter().all(|v| v.is_finite()));

        // Garbage bytes to FLAC frame decoder
        let info = FlacBasicInfo {
            sample_rate: 96_000,
            channels: 2,
            bits_per_sample: 24,
            total_samples: 0,
        };
        let garbage = vec![0xFFu8, 0xF8, 0xCC, 0x1C, 0x00, 0x00, 0xFF, 0xFF, 0x00, 0x00];
        assert!(decode_flac_frames_from_slice(&garbage, &info, 4).is_empty());

        // Truncated / unknown files
        let dir = tempdir().unwrap();
        assert!(analyze_file_spectrum(&dir.path().join("missing.wav")).is_none());

        let tiny = dir.path().join("tiny.wav");
        fs::write(&tiny, b"RIFF\x00\x00\x00\x00WAVE").unwrap();
        assert!(analyze_file_spectrum(&tiny).is_none());

        let bad_flac = dir.path().join("bad.flac");
        fs::write(&bad_flac, b"fLaC\x80\x00\x00\x22short").unwrap();
        assert!(analyze_file_spectrum(&bad_flac).is_none());
    }

    #[test]
    fn test_natural_acoustic_decay_never_false_flagged_vs_mp3_brickwall_and_dsd_shaping() {
        // 1. Solo Piano / Solo Cello natural harmonic decay at 44.1 kHz:
        //    Strong fundamentals (220..1800 Hz), smooth exponential harmonic rolloff (~4.2 dB/kHz)
        //    plus -96 dBFS studio analog/dither floor — MUST be "redBook44k", NEVER "lossyTranscode"!
        let sr_44 = 44_100u32;
        let len = 16_384usize;
        let mut solo_cello_44k = vec![0.0_f64; len];
        // Add long intro & outro silence (first 20% and last 20%) to ALSO verify 10%..90% highest-RMS windowing!
        let active_range = (len / 5)..(len * 4 / 5);
        let mut lcg = 0x1234_5678_9ABC_DEF0u64;
        for (n, slot) in solo_cello_44k.iter_mut().enumerate() {
            if !active_range.contains(&n) {
                continue;
            }
            let t = (n as f64) / (sr_44 as f64);
            let mut s = 0.0_f64;
            // Harmonic series from 220 Hz up to 21 kHz with smooth natural 1/h^2.4 acoustic rolloff
            let mut h = 1u32;
            while (220 * h) < 21_500 {
                let freq = (220 * h) as f64;
                let amp = 0.42 / (h as f64).powf(2.15);
                s += amp * (std::f64::consts::TAU * freq * t + (h as f64) * 0.37).sin();
                h += 1;
            }
            lcg = lcg.wrapping_mul(6364136223846793005).wrapping_add(1);
            let dither = (((lcg >> 33) as f64) / (u32::MAX as f64) - 0.5) * 2e-5;
            *slot = (s + dither).clamp(-1.0, 1.0);
        }
        let rep_cello_44 = analyze_pcm_samples_spectrum(&solo_cello_44k, sr_44);
        assert_eq!(
            rep_cello_44.verdict, "redBook44k",
            "smooth solo cello harmonic decay at 44.1kHz must NEVER be false-flagged as lossyTranscode: {:?}",
            rep_cello_44
        );

        // 2. Solo Piano / Dark Jazz at 96 kHz (smooth harmonic decay + -98 dBFS studio mic/preamp floor):
        //    MUST be "nativeHiRes", NEVER false-flagged as "suspectedUpsample"!
        let sr_96 = 96_000u32;
        let mut solo_piano_96k = vec![0.0_f64; len];
        for (n, slot) in solo_piano_96k.iter_mut().enumerate() {
            if !active_range.contains(&n) {
                continue;
            }
            let t = (n as f64) / (sr_96 as f64);
            let mut s = 0.0_f64;
            let mut h = 1u32;
            while (262 * h) < 42_000 {
                let freq = (262 * h) as f64;
                let amp = 0.45 / (h as f64).powf(2.25);
                s += amp * (std::f64::consts::TAU * freq * t + (h as f64) * 0.51).sin();
                h += 1;
            }
            lcg = lcg.wrapping_mul(6364136223846793005).wrapping_add(1);
            let analog_floor = (((lcg >> 33) as f64) / (u32::MAX as f64) - 0.5) * 3.5e-5;
            *slot = (s + analog_floor).clamp(-1.0, 1.0);
        }
        let rep_piano_96 = analyze_pcm_samples_spectrum(&solo_piano_96k, sr_96);
        assert_eq!(
            rep_piano_96.verdict, "nativeHiRes",
            "smooth solo piano decay at 96kHz must NEVER be false-flagged as suspectedUpsample: {:?}",
            rep_piano_96
        );

        // 3. MP3 320 kbps transcode at 44.1 kHz (broadband harmonics up to 19.8 kHz, then steep > 35 dB
        //    brickwall cliff within ~2 kHz above 19.8 kHz): MUST be caught as "lossyTranscode"!
        let mut mp3_320_transcode = vec![0.0_f64; 8192];
        for (n, slot) in mp3_320_transcode.iter_mut().enumerate() {
            let t = (n as f64) / (sr_44 as f64);
            let mut s = 0.0_f64;
            let mut f_hz = 250.0_f64;
            let mut idx = 1u32;
            while f_hz <= 19_700.0 {
                let amp = 0.022 / (1.0 + f_hz / 4_000.0);
                s += amp * (std::f64::consts::TAU * f_hz * t + (idx as f64) * 0.73).sin();
                f_hz += 180.0;
                idx += 1;
            }
            *slot = s.clamp(-1.0, 1.0);
        }
        let rep_mp3_320 = analyze_pcm_samples_spectrum(&mp3_320_transcode, sr_44);
        assert_eq!(
            rep_mp3_320.verdict, "lossyTranscode",
            "19.8 kHz steep brickwall MP3 320k transcode must be detected: {:?}",
            rep_mp3_320
        );

        // 4. Genuine SACD / DSD-to-PCM 88.2 kHz master: musical tones roll off by 20 kHz, dip in
        //    21..26 kHz, and rising ultrasonic sigma-delta noise-shaping above 28..42 kHz —
        //    MUST be recognized as "nativeHiRes", NEVER "suspectedUpsample"!
        let sr_88 = 88_200u32;
        let mut dsd_sourced_pcm = vec![0.0_f64; 8192];
        for (n, slot) in dsd_sourced_pcm.iter_mut().enumerate() {
            let t = (n as f64) / (sr_88 as f64);
            let mut s = 0.30 * (std::f64::consts::TAU * 1_000.0 * t).sin()
                + 0.12 * (std::f64::consts::TAU * 6_000.0 * t).sin()
                + 0.03 * (std::f64::consts::TAU * 15_000.0 * t).sin();
            // Rising DSD ultrasonic quantization noise from 27 kHz to 43 kHz
            let mut nf = 27_000.0_f64;
            let mut k = 1u32;
            while nf <= 43_000.0 {
                let shaped_amp = 0.0002 + 0.0025 * ((nf - 26_000.0) / 17_000.0).powi(2);
                s += shaped_amp * (std::f64::consts::TAU * nf * t + (k as f64) * 1.17).sin();
                nf += 450.0;
                k += 1;
            }
            *slot = s.clamp(-1.0, 1.0);
        }
        let rep_dsd_pcm = analyze_pcm_samples_spectrum(&dsd_sourced_pcm, sr_88);
        assert_eq!(
            rep_dsd_pcm.verdict, "nativeHiRes",
            "DSD-sourced Hi-Res PCM with rising ultrasonic noise-shaping must be nativeHiRes: {:?}",
            rep_dsd_pcm
        );
    }
}
