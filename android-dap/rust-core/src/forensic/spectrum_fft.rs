//! Strictly offline, read-only 2048-point Hann-windowed Welch FFT ultrasonic spectrum analyzer,
//! multi-stage DSD CIC5+FIR baseband decimator & fake-upsample detector.
//!
//! ZERO audio playback pipeline intrusion (Redline #0):
//! - Pure-Rust 2048-point in-place Radix-2 Cooley-Tukey Welch FFT (50% overlap, periodic Hann).
//! - Averages power spectra across evenly-spaced PCM / decimated-DSD windows (never straddling
//!   window boundaries).
//! - Real two-stage DSD decimator (5th-order Hogenauer CIC + Blackman-windowed sinc FIR) for
//!   Sony DSF (4096 B planar, LSB-first), Philips DFF (interleaved, MSB-first), and SACD ISO.
//! - Zero hardcoded/synthetic DSD spectrum curves: detects 16 kHz MP3 brick-walls and 22.05 kHz
//!   CD-upsampled trenches directly inside the measured `0..88.2/96 kHz` DSD baseband spectrum.
//! - Produces 48 frequency bins (`0–48 kHz` PCM / `0–88.2/96 kHz` DSD), `f_cut_khz`,
//!   `ultrasonic_floor_dbfs`, and objective verdict (`"nativeHiRes"` | `"suspectedUpsample"` |
//!   `"redBook44k"` | `"lossyTranscode"` | `"dsdNative1Bit"`).

use std::fs::{self, File};
use std::io::{ErrorKind, Read, Seek, SeekFrom};
use std::path::Path;

use symphonia::core::audio::SampleBuffer;
use symphonia::core::codecs::{DecoderOptions, CODEC_TYPE_NULL};
use symphonia::core::errors::Error as SymphoniaError;
use symphonia::core::formats::{FormatOptions, SeekMode, SeekTo};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;
use symphonia::core::probe::Hint;
use symphonia::core::units::Time;

pub use crate::models::UltrasonicSpectrumReport;

/// FFT frame length (power of 2, Radix-2 Cooley-Tukey Welch FFT).
pub const FFT_SIZE: usize = 2048;
/// Number of frequency display bins returned in `bins_dbfs`.
pub const SPECTRUM_BIN_COUNT: usize = 48;

const FFT_HALF_SIZE: usize = FFT_SIZE / 2;
const MAX_FFT_FRAMES: usize = 25; // up to 5 overlapping Welch frames * 5 windows
const MIN_DBFS: f64 = -120.0;
const MAX_DBFS: f64 = 0.0;

const PCM_WINDOW_COUNT: usize = 5;
const PCM_WINDOW_FRAMES: usize = 4096;
const MAX_PCM_WINDOW_BYTES: usize = 2 * 1024 * 1024;
const FLAC_SCAN_WINDOW_COUNT: usize = 5;
const FLAC_SCAN_WINDOW_BYTES: usize = 256 * 1024;
const FLAC_FRAMES_PER_WINDOW: usize = 4;
/// Sample windows at or below this RMS (~ -55 dBFS: silent intros, fades, gaps between movements)
/// are excluded from the Welch average whenever at least one louder window exists.
const WELCH_SILENT_WINDOW_RMS: f64 = 0.00178;
const DSD_SPECTRUM_WINDOW_COUNT: usize = 5;
const DSD_SPECTRUM_TARGET_SAMPLES: usize = 4096;
const DSD_MAX_WINDOW_BYTES: usize = 512 * 1024;
const MAX_SPECTRUM_CHANNELS: usize = 16;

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

fn round_2dp(val: f64) -> f64 {
    if !val.is_finite() {
        return 0.0;
    }
    let rounded = (val * 100.0).round() / 100.0;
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
pub fn fft_radix2_in_place(re: &mut [f64], im: &mut [f64]) {
    let n = re.len();
    if n <= 1 || n != im.len() || !n.is_power_of_two() {
        return;
    }

    // Bit-reversal permutation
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
    let ultrasonic_floor = if sample_rate >= 88_200 {
        Some(MIN_DBFS)
    } else {
        None
    };
    let (verdict, verdict_label) = if sample_rate >= 88_200 {
        (
            "suspectedUpsample".to_string(),
            "未检出有效高频音频样本".to_string(),
        )
    } else {
        (
            "redBook44k".to_string(),
            "未检出有效音频样本".to_string(),
        )
    };
    build_spectrum_report(
        vec![MIN_DBFS; SPECTRUM_BIN_COUNT],
        max_freq_hz,
        nyquist_hz,
        None,
        MIN_DBFS,
        ultrasonic_floor,
        verdict,
        verdict_label,
    )
}

#[allow(clippy::too_many_arguments)]
fn build_spectrum_report(
    bins_dbfs: Vec<f64>,
    max_freq_hz: u32,
    nyquist_hz: u32,
    cutoff_freq_hz: Option<u32>,
    audible_band_mean_dbfs: f64,
    ultrasonic_band_mean_dbfs: Option<f64>,
    verdict: String,
    verdict_label: String,
) -> UltrasonicSpectrumReport {
    let f_cut_khz = cutoff_freq_hz.map(|hz| round_2dp((hz as f64) / 1000.0));
    UltrasonicSpectrumReport {
        bins_dbfs,
        max_freq_hz,
        nyquist_hz,
        cutoff_freq_hz,
        f_cut_khz,
        audible_band_mean_dbfs,
        ultrasonic_band_mean_dbfs,
        ultrasonic_floor_dbfs: ultrasonic_band_mean_dbfs,
        verdict,
        verdict_label,
    }
}

/// RMS of the finite samples in one analysis window (`0.0` for an empty window).
fn window_rms(samples: &[f64]) -> f64 {
    let mut sum_sq = 0.0_f64;
    let mut count = 0usize;
    for &s in samples {
        if s.is_finite() {
            sum_sq += s * s;
            count += 1;
        }
    }
    if count == 0 {
        0.0
    } else {
        (sum_sq / (count as f64)).sqrt()
    }
}

/// Compute 2048-point Hann-windowed 50%-overlap Welch average power spectrum across non-empty
/// sample windows without ever spanning across window boundaries.
fn compute_welch_power_spectrum(
    all_windows: &[&[f64]],
) -> Option<([f64; FFT_HALF_SIZE + 1], usize)> {
    if all_windows.is_empty() {
        return None;
    }

    // Drop near-silent windows (silent intros / fade-outs) so they cannot drag the averaged
    // high-frequency spectrum down into a fake "cut-off"; keep them only if nothing louder exists.
    let loud_windows: Vec<&[f64]> = all_windows
        .iter()
        .copied()
        .filter(|w| window_rms(w) > WELCH_SILENT_WINDOW_RMS)
        .collect();
    let non_empty: &[&[f64]] = if loud_windows.is_empty() {
        all_windows
    } else {
        &loud_windows
    };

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
        return None;
    }

    let inv_frames = 1.0 / (total_frames_used as f64);
    for slot in &mut avg_power {
        *slot *= inv_frames;
    }
    Some((avg_power, total_frames_used))
}

fn map_power_to_display_bins(
    avg_power: &[f64; FFT_HALF_SIZE + 1],
    sample_rate: u32,
    max_freq_hz: u32,
) -> Vec<f64> {
    let df = (sample_rate as f64) / (FFT_SIZE as f64);
    let max_freq_f64 = max_freq_hz as f64;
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

    for (b, populated) in bin_populated.iter().enumerate() {
        if !populated {
            let center_hz = ((b as f64) + 0.5) * max_freq_f64 / (SPECTRUM_BIN_COUNT as f64);
            let nearest_k = ((center_hz / df).round() as usize).min(FFT_HALF_SIZE);
            bin_max_power[b] = avg_power[nearest_k];
        }
    }

    bin_max_power
        .iter()
        .map(|&p| round_1dp(power_to_dbfs(p)))
        .collect()
}

fn band_mean_dbfs(
    avg_power: &[f64; FFT_HALF_SIZE + 1],
    df: f64,
    lo_hz: f64,
    hi_hz: f64,
) -> Option<f64> {
    if hi_hz < lo_hz {
        return None;
    }
    let mut sum = 0.0_f64;
    let mut count = 0usize;
    for (k, &pwr) in avg_power.iter().enumerate() {
        let freq_k = (k as f64) * df;
        if freq_k >= lo_hz && freq_k <= hi_hz {
            sum += pwr;
            count += 1;
        }
    }
    (count > 0).then(|| round_1dp(power_to_dbfs(sum / (count as f64))))
}

fn estimate_cutoff_hz_below(
    fft_dbfs: &[f64; FFT_HALF_SIZE + 1],
    df: f64,
    upper_hz: f64,
    threshold_dbfs: f64,
) -> Option<u32> {
    let neighbor_floor = threshold_dbfs - 8.0;
    let max_k = ((upper_hz / df).floor() as usize).min(FFT_HALF_SIZE);
    if max_k < 2 {
        return None;
    }
    for k in (2..=max_k).rev() {
        if fft_dbfs[k] > threshold_dbfs {
            let left_ok = k > 1 && fft_dbfs[k - 1] > neighbor_floor;
            let right_ok = k + 1 <= FFT_HALF_SIZE && fft_dbfs[k + 1] > neighbor_floor;
            if left_ok || right_ok {
                return Some((((k as f64) * df).round() as u32).min(upper_hz.round() as u32));
            }
        }
    }
    None
}

/// Located steep lossy-codec low-pass "brick-wall" cliff.
#[derive(Debug, Clone, Copy)]
struct LossyBrickwallCliff {
    knee_hz: u32,
    cutoff_hz: u32,
    pre_dbfs: f64,
}

/// Scan `10.5 .. 19.5 kHz` for a steep lossy-encoder low-pass cliff: a strong band right below the
/// knee, a >= 20 dB drop within ~550 Hz that is far steeper than the natural acoustic slope just
/// below it, and a dead (<= -104 dBFS/bin) stop-band up to Nyquist. Natural HF roll-off of real
/// recordings (gentle dB/octave slope, dither floor) never satisfies all conditions.
fn find_lossy_brickwall_cliff(
    avg_power: &[f64; FFT_HALF_SIZE + 1],
    fft_dbfs: &[f64; FFT_HALF_SIZE + 1],
    df: f64,
    nyquist_hz: u32,
    audible_mean: f64,
) -> Option<LossyBrickwallCliff> {
    if audible_mean <= -65.0 || nyquist_hz < 14_000 {
        return None;
    }
    let nyq = nyquist_hz as f64;
    let scan_hi = nyquist_hz.saturating_sub(1_600).min(19_500);
    let band = |lo: f64, hi: f64| -> f64 {
        band_mean_dbfs(avg_power, df, lo, hi).unwrap_or(MIN_DBFS)
    };

    // (sharpness, knee_hz, pre_dbfs)
    let mut best: Option<(f64, u32, f64)> = None;
    let mut f_c = 10_500u32;
    while f_c <= scan_hi {
        let fc = f_c as f64;
        let prev = band((fc - 3_600.0).max(2_000.0), fc - 1_900.0);
        let pre = band(fc - 1_800.0, fc - 200.0);
        let post = band(fc + 350.0, (fc + 2_200.0).min(nyq - 200.0));
        let upper_stop = band((fc + 1_000.0).min(nyq - 700.0), nyq - 150.0);
        let natural_slope = (prev - pre).max(0.0);
        let drop = pre - post;
        let valid = pre > -80.0
            && drop >= 20.0
            && drop >= natural_slope + 11.0
            && upper_stop <= -104.0
            && (pre - upper_stop) >= 22.0;
        if valid {
            let sharpness = drop - natural_slope;
            if best.map_or(true, |(s, _, _)| sharpness > s) {
                best = Some((sharpness, f_c, pre));
            }
        }
        f_c += 250;
    }

    let (_, knee_hz, pre_dbfs) = best?;
    let cutoff_hz = estimate_cutoff_hz_below(
        fft_dbfs,
        df,
        (knee_hz as f64) + 600.0,
        (pre_dbfs - 14.0).max(-98.0),
    )
    .unwrap_or(knee_hz);
    Some(LossyBrickwallCliff {
        knee_hz,
        cutoff_hz,
        pre_dbfs,
    })
}

/// Detect a steep lossy-encoder brick-wall cliff and return its estimated cut-off frequency (Hz).
fn detect_lossy_brickwall_cliff(
    avg_power: &[f64; FFT_HALF_SIZE + 1],
    fft_dbfs: &[f64; FFT_HALF_SIZE + 1],
    df: f64,
    nyquist_hz: u32,
    audible_mean: f64,
) -> Option<u32> {
    find_lossy_brickwall_cliff(avg_power, fft_dbfs, df, nyquist_hz, audible_mean)
        .map(|cliff| cliff.cutoff_hz)
}

/// `true` when the band is broadband-dense (noise-like music/codec content, median bin within
/// 10 dB of the power mean) rather than a few isolated spectral lines over a dead floor.
fn band_is_broadband_dense(
    fft_dbfs: &[f64; FFT_HALF_SIZE + 1],
    df: f64,
    lo_hz: f64,
    hi_hz: f64,
    band_mean_db: f64,
) -> bool {
    let mut vals: Vec<f64> = fft_dbfs
        .iter()
        .enumerate()
        .filter_map(|(k, &db)| {
            let freq_k = (k as f64) * df;
            (freq_k >= lo_hz && freq_k <= hi_hz).then_some(db)
        })
        .collect();
    if vals.len() < 5 {
        return false;
    }
    vals.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let median = vals[vals.len() / 2];
    band_mean_db - median <= 10.0
}

/// Detect a 44.1/48 kHz-source upsampling signature inside a >= 88.2 kHz stream: a steep trench at
/// the 22.05 kHz (or 24 kHz) Nyquist knee with a dead ultrasonic band, or a completely dead
/// (<= -114.5 dBFS/bin) ultrasonic region under strong audible-band content.
fn detect_upsample_nyquist_cliff(
    avg_power: &[f64; FFT_HALF_SIZE + 1],
    df: f64,
    max_freq: f64,
    audible_mean: f64,
) -> Option<u32> {
    let band = |lo: f64, hi: f64| -> f64 {
        band_mean_dbfs(avg_power, df, lo, hi).unwrap_or(MIN_DBFS)
    };
    let mid_band = band(12_000.0, 20_500.0);
    let deep_ultra = band(24_500.0, max_freq);
    let dead_ultrasonic = audible_mean > -55.0 && mid_band > -82.0 && deep_ultra <= -114.5;

    let knees: [f64; 2] = [22_050.0, 24_000.0];
    for (idx, &knee) in knees.iter().enumerate() {
        if idx == 1 && max_freq < 28_000.0 {
            break;
        }
        let prev = band(knee - 7_000.0, knee - 3_500.0);
        let pre = band(knee - 3_200.0, knee - 450.0);
        let post = band(knee + 550.0, (knee + 4_500.0).min(max_freq));
        let ultra = band((knee + 1_500.0).min(max_freq - 500.0), max_freq);
        let trench = pre - post;
        let nyquist_cliff = audible_mean > -62.0
            && pre > -86.0
            && trench >= 17.0
            && trench >= (prev - pre).max(0.0) + 9.0
            && ultra <= -102.0;
        if nyquist_cliff || dead_ultrasonic {
            return Some(knee as u32);
        }
    }
    None
}

/// Analyze 1..=5 contiguous mono PCM sample windows (`[-1.0, 1.0]`) without placing an FFT frame
/// across window splice discontinuities, using 2048-point Hann-windowed Welch FFT.
pub fn analyze_pcm_windows_spectrum(
    windows: &[&[f64]],
    sample_rate: u32,
) -> UltrasonicSpectrumReport {
    let non_empty: Vec<&[f64]> = windows.iter().copied().filter(|w| !w.is_empty()).collect();
    if sample_rate == 0 || non_empty.is_empty() {
        return empty_spectrum_report(sample_rate);
    }

    let nyquist_hz = sample_rate / 2;
    let max_freq_hz = nyquist_hz.min(48_000);
    if max_freq_hz == 0 {
        return empty_spectrum_report(sample_rate);
    }

    let Some((avg_power, _)) = compute_welch_power_spectrum(&non_empty) else {
        return empty_spectrum_report(sample_rate);
    };

    let mut fft_dbfs = [MIN_DBFS; FFT_HALF_SIZE + 1];
    for k in 0..=FFT_HALF_SIZE {
        fft_dbfs[k] = power_to_dbfs(avg_power[k]);
    }

    let df = (sample_rate as f64) / (FFT_SIZE as f64);
    let max_freq_f64 = max_freq_hz as f64;
    let bins_dbfs = map_power_to_display_bins(&avg_power, sample_rate, max_freq_hz);

    let audible_band_mean_dbfs =
        band_mean_dbfs(&avg_power, df, 1_000.0, 18_000.0).unwrap_or(MIN_DBFS);

    let ultrasonic_band_mean_dbfs = if sample_rate >= 88_200 {
        Some(
            band_mean_dbfs(&avg_power, df, 22_050.0, max_freq_f64.min(48_000.0))
                .unwrap_or(MIN_DBFS),
        )
    } else {
        None
    };

    // Display-only spectral extent estimate (never used on its own to accuse a file of being fake).
    let cutoff_threshold = (audible_band_mean_dbfs - 58.0).clamp(-110.0, -88.0);
    let general_cutoff_hz =
        estimate_cutoff_hz_below(&fft_dbfs, df, max_freq_f64, cutoff_threshold);
    let is_low_freq_narrowband = general_cutoff_hz.is_some_and(|hz| hz < 8_500)
        && ultrasonic_band_mean_dbfs.unwrap_or(MIN_DBFS) <= -95.0
        && audible_band_mean_dbfs > -80.0;

    let (verdict, verdict_label, cutoff_freq_hz) = if sample_rate >= 88_200 {
        let lossy_cliff = find_lossy_brickwall_cliff(
            &avg_power,
            &fft_dbfs,
            df,
            nyquist_hz,
            audible_band_mean_dbfs,
        )
        .filter(|cliff| {
            cliff.cutoff_hz < 19_000
                && band_is_broadband_dense(
                    &fft_dbfs,
                    df,
                    (cliff.knee_hz as f64) - 1_800.0,
                    (cliff.knee_hz as f64) - 200.0,
                    cliff.pre_dbfs,
                )
        });
        if let Some(cliff) = lossy_cliff {
            (
                "lossyTranscode".to_string(),
                "疑似升频或有损转制".to_string(),
                Some(cliff.cutoff_hz),
            )
        } else if let Some(knee_hz) =
            detect_upsample_nyquist_cliff(&avg_power, df, max_freq_f64, audible_band_mean_dbfs)
        {
            (
                "suspectedUpsample".to_string(),
                "疑似升频或有损转制".to_string(),
                general_cutoff_hz.or(Some(knee_hz)),
            )
        } else if is_low_freq_narrowband {
            (
                "redBook44k".to_string(),
                "低频窄带信号".to_string(),
                general_cutoff_hz,
            )
        } else {
            (
                "nativeHiRes".to_string(),
                "高解析度超声延伸".to_string(),
                general_cutoff_hz,
            )
        }
    } else if let Some(cliff_hz) = detect_lossy_brickwall_cliff(
        &avg_power,
        &fft_dbfs,
        df,
        nyquist_hz,
        audible_band_mean_dbfs,
    ) {
        (
            "lossyTranscode".to_string(),
            "疑似升频或有损转制".to_string(),
            Some(cliff_hz),
        )
    } else if is_low_freq_narrowband {
        (
            "redBook44k".to_string(),
            "低频窄带信号".to_string(),
            general_cutoff_hz,
        )
    } else {
        let label = match sample_rate {
            44_100 => "标准 CD 无损带宽".to_string(),
            48_000 => "标准无损带宽（24.0 kHz 上限）".to_string(),
            _ => format!(
                "标准无损带宽（{:.2} kHz 上限）",
                (nyquist_hz as f64) / 1000.0
            ),
        };
        ("redBook44k".to_string(), label, general_cutoff_hz)
    };

    build_spectrum_report(
        bins_dbfs,
        max_freq_hz,
        nyquist_hz,
        cutoff_freq_hz,
        audible_band_mean_dbfs,
        ultrasonic_band_mean_dbfs,
        verdict,
        verdict_label,
    )
}

/// Analyze real decimated DSD baseband sample windows (`176.4 kHz` or `192 kHz` PCM, spanning
/// `0..88.2 kHz` or `0..96 kHz`) with 2048-point Hann-windowed Welch FFT and detect fake upsampled
/// DSD (`16 kHz` MP3 brick-wall or `22.05 kHz` CD-upsampled trench).
pub fn analyze_dsd_baseband_windows_spectrum(
    windows: &[&[f64]],
    pcm_sample_rate: u32,
    dsd_sample_rate: u32,
) -> UltrasonicSpectrumReport {
    let non_empty: Vec<&[f64]> = windows.iter().copied().filter(|w| !w.is_empty()).collect();
    let max_freq_hz = pcm_sample_rate / 2;
    let nyquist_hz = dsd_sample_rate / 2;
    if pcm_sample_rate == 0 || max_freq_hz == 0 || non_empty.is_empty() {
        return build_spectrum_report(
            vec![MIN_DBFS; SPECTRUM_BIN_COUNT],
            max_freq_hz,
            nyquist_hz,
            None,
            MIN_DBFS,
            Some(MIN_DBFS),
            "dsdNative1Bit".to_string(),
            "1-bit DSD 未检出可解码基带样本".to_string(),
        );
    }

    let Some((avg_power, _)) = compute_welch_power_spectrum(&non_empty) else {
        return build_spectrum_report(
            vec![MIN_DBFS; SPECTRUM_BIN_COUNT],
            max_freq_hz,
            nyquist_hz,
            None,
            MIN_DBFS,
            Some(MIN_DBFS),
            "dsdNative1Bit".to_string(),
            "1-bit DSD 未检出可解码基带样本".to_string(),
        );
    };

    let mut fft_dbfs = [MIN_DBFS; FFT_HALF_SIZE + 1];
    for k in 0..=FFT_HALF_SIZE {
        fft_dbfs[k] = power_to_dbfs(avg_power[k]);
    }

    let df = (pcm_sample_rate as f64) / (FFT_SIZE as f64);
    let max_freq_f64 = max_freq_hz as f64;
    let bins_dbfs = map_power_to_display_bins(&avg_power, pcm_sample_rate, max_freq_hz);

    let audible_mean = band_mean_dbfs(&avg_power, df, 1_000.0, 15_000.0).unwrap_or(MIN_DBFS);
    let pre_mp3_mean = band_mean_dbfs(&avg_power, df, 13_500.0, 15_800.0).unwrap_or(MIN_DBFS);
    let mp3_trench_mean = band_mean_dbfs(&avg_power, df, 16_600.0, 19_000.0).unwrap_or(MIN_DBFS);
    let mp3_upper_trench_mean =
        band_mean_dbfs(&avg_power, df, 19_000.0, 22_000.0).unwrap_or(MIN_DBFS);
    let pre_cd_mean = band_mean_dbfs(&avg_power, df, 19_000.0, 21_600.0).unwrap_or(MIN_DBFS);
    let cd_trench_mean = band_mean_dbfs(&avg_power, df, 22_600.0, 26_000.0).unwrap_or(MIN_DBFS);
    let ultra_high_lo = 45_000.0_f64.min(max_freq_f64 * 0.6);
    let ultra_high_mean =
        band_mean_dbfs(&avg_power, df, ultra_high_lo, max_freq_f64).unwrap_or(MIN_DBFS);
    let ultrasonic_mean = band_mean_dbfs(&avg_power, df, 22_050.0, max_freq_f64).unwrap_or(MIN_DBFS);

    // Require a true sharp brick-wall cliff at ~16 kHz rather than a natural acoustic roll-off.
    let is_mp3_brickwall = audible_mean > -65.0
        && pre_mp3_mean > -68.0
        && pre_mp3_mean >= audible_mean - 22.0
        && (pre_mp3_mean - mp3_trench_mean) >= 22.0
        && (pre_mp3_mean - mp3_upper_trench_mean) >= 24.0;

    // Require a true sharp 22.05 kHz Nyquist brick-wall (with DSD64 ultrasonic SDM hump or dead floor).
    let is_cd_trench = audible_mean > -65.0
        && pre_cd_mean > -74.0
        && (pre_cd_mean - cd_trench_mean) >= 18.0
        && ((ultra_high_mean - cd_trench_mean) >= 8.0 || cd_trench_mean < -80.0);

    let (verdict, verdict_label, cutoff_freq_hz) = if is_mp3_brickwall {
        let thresh = (pre_mp3_mean - 16.0).max(-82.0);
        let cut = estimate_cutoff_hz_below(&fft_dbfs, df, 20_500.0, thresh).or(Some(16_000));
        (
            "lossyTranscode".to_string(),
            "疑似升频或有损转制（约 16 kHz 高频截断）".to_string(),
            cut,
        )
    } else if is_cd_trench {
        let thresh = (pre_cd_mean - 14.0).max(-82.0);
        let cut = estimate_cutoff_hz_below(&fft_dbfs, df, 24_000.0, thresh).or(Some(22_050));
        (
            "suspectedUpsample".to_string(),
            "疑似升频或有损转制（22.05 kHz 频段截断）".to_string(),
            cut,
        )
    } else if audible_mean <= -95.0 && ultrasonic_mean <= -95.0 {
        (
            "dsdNative1Bit".to_string(),
            "原生 1-bit DSD（静音或极低电平）".to_string(),
            None,
        )
    } else {
        (
            "dsdNative1Bit".to_string(),
            "原生 1-bit DSD 宽带频谱".to_string(),
            None,
        )
    };

    build_spectrum_report(
        bins_dbfs,
        max_freq_hz,
        nyquist_hz,
        cutoff_freq_hz,
        audible_mean,
        Some(ultrasonic_mean),
        verdict,
        verdict_label,
    )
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
/// 2048-point Hann-windowed Radix-2 Cooley-Tukey Welch FFT.
pub fn analyze_pcm_samples_spectrum(
    mono_samples: &[f64],
    sample_rate: u32,
) -> UltrasonicSpectrumReport {
    analyze_pcm_windows_spectrum(&[mono_samples], sample_rate)
}

// ============================================================================
// 1b. Pure-Rust Multi-Stage DSD CIC5 + Blackman-Windowed Sinc FIR Decimator
// ============================================================================

/// Target baseband PCM sample rate for DSD ultrasonic spectrum inspection (`176.4 kHz` or `192 kHz`).
pub fn dsd_target_baseband_rate(dsd_sample_rate: u32) -> u32 {
    if dsd_sample_rate > 0 && dsd_sample_rate % 48_000 == 0 && dsd_sample_rate % 44_100 != 0 {
        192_000
    } else {
        176_400
    }
}

/// Target audible-band PCM sample rate for DSD waveform envelope / DR meters (`44.1 kHz` or `48 kHz`).
pub fn dsd_target_audio_rate(dsd_sample_rate: u32) -> u32 {
    if dsd_sample_rate > 0 && dsd_sample_rate % 48_000 == 0 && dsd_sample_rate % 44_100 != 0 {
        48_000
    } else {
        44_100
    }
}

/// Stateful 5th-order Hogenauer CIC + Blackman-windowed sinc low-pass FIR decimator for 1-bit DSD.
struct DsdCicFirDecimator {
    r1: usize,
    r2: usize,
    cic_phase: usize,
    fir_phase: usize,
    integ: [i64; 5],
    comb_delay: [i64; 5],
    cic_inv_gain: f64,
    taps: Vec<f64>,
    ring: Vec<f64>,
    ring_pos: usize,
}

impl DsdCicFirDecimator {
    fn new(dsd_sample_rate: u32, target_pcm_rate: u32) -> Self {
        let total_r = if target_pcm_rate > 0 {
            ((dsd_sample_rate as f64) / (target_pcm_rate as f64))
                .round()
                .max(1.0) as usize
        } else {
            16
        };
        let (r1, r2) = if total_r >= 4 && total_r % 4 == 0 {
            (total_r / 4, 4)
        } else if total_r >= 2 && total_r % 2 == 0 {
            (total_r / 2, 2)
        } else {
            (total_r.max(1), 1)
        };

        let (tap_count, fc_norm) = if r2 <= 1 {
            (1usize, 0.5)
        } else if target_pcm_rate >= 100_000 {
            // Ultrasonic baseband passband up to ~72 kHz (176.4k) / ~78 kHz (192k), strong stopband above Nyquist
            (129usize, 0.41 / (r2 as f64))
        } else {
            // Audible baseband passband (~16 kHz at 44.1k / ~18 kHz at 48k), suppresses ultrasonic SDM noise
            (65usize, 0.37 / (r2 as f64))
        };

        let taps = build_blackman_sinc_lowpass(tap_count, fc_norm);
        let cic_inv_gain = 1.0 / (r1 as f64).powi(5);

        Self {
            r1,
            r2,
            cic_phase: 0,
            fir_phase: 0,
            integ: [0i64; 5],
            comb_delay: [0i64; 5],
            cic_inv_gain,
            ring: vec![0.0_f64; tap_count],
            ring_pos: 0,
            taps,
        }
    }

    #[inline]
    fn warmup_samples(&self) -> usize {
        if self.r2 <= 1 {
            4
        } else {
            ((self.taps.len() / 2) / self.r2) + 4
        }
    }

    #[inline]
    fn push_bit(&mut self, bit: u8, out: &mut Vec<f64>) {
        let x: i64 = if bit != 0 { 1 } else { -1 };
        self.integ[0] = self.integ[0].wrapping_add(x);
        self.integ[1] = self.integ[1].wrapping_add(self.integ[0]);
        self.integ[2] = self.integ[2].wrapping_add(self.integ[1]);
        self.integ[3] = self.integ[3].wrapping_add(self.integ[2]);
        self.integ[4] = self.integ[4].wrapping_add(self.integ[3]);

        self.cic_phase += 1;
        if self.cic_phase < self.r1 {
            return;
        }
        self.cic_phase = 0;

        let mut v = self.integ[4];
        for s in 0..5 {
            let diff = v.wrapping_sub(self.comb_delay[s]);
            self.comb_delay[s] = v;
            v = diff;
        }
        let mid = (v as f64) * self.cic_inv_gain;

        if self.r2 <= 1 {
            out.push(mid.clamp(-1.0, 1.0));
            return;
        }

        let len = self.ring.len();
        self.ring[self.ring_pos] = mid;
        self.ring_pos += 1;
        if self.ring_pos == len {
            self.ring_pos = 0;
        }

        self.fir_phase += 1;
        if self.fir_phase < self.r2 {
            return;
        }
        self.fir_phase = 0;

        let mut acc = 0.0_f64;
        let mut idx = self.ring_pos;
        for &tap in &self.taps {
            if idx == 0 {
                idx = len - 1;
            } else {
                idx -= 1;
            }
            acc += self.ring[idx] * tap;
        }
        out.push(acc.clamp(-1.0, 1.0));
    }

    #[inline]
    fn push_byte(&mut self, byte: u8, lsb_first: bool, out: &mut Vec<f64>) {
        if lsb_first {
            for b in 0..8 {
                self.push_bit((byte >> b) & 1, out);
            }
        } else {
            for b in (0..8).rev() {
                self.push_bit((byte >> b) & 1, out);
            }
        }
    }

    fn trim_warmup(&self, mut out: Vec<f64>) -> Vec<f64> {
        let w = self.warmup_samples();
        if out.len() > w + 8 {
            out.drain(..w);
        }
        out
    }
}

fn build_blackman_sinc_lowpass(tap_count: usize, fc_norm: f64) -> Vec<f64> {
    if tap_count <= 1 {
        return vec![1.0];
    }
    let m = (tap_count - 1) as f64;
    let half = m * 0.5;
    let mut taps = Vec::with_capacity(tap_count);
    let mut sum = 0.0_f64;

    for n in 0..tap_count {
        let nf = n as f64;
        let x = nf - half;
        let sinc = if x.abs() < 1e-12 {
            2.0 * fc_norm
        } else {
            let pix = std::f64::consts::TAU * fc_norm * x;
            pix.sin() / (std::f64::consts::PI * x)
        };
        let win = 0.42
            - 0.5 * (std::f64::consts::TAU * nf / m).cos()
            + 0.08 * (2.0 * std::f64::consts::TAU * nf / m).cos();
        let coeff = sinc * win;
        sum += coeff;
        taps.push(coeff);
    }

    if sum.abs() > 1e-12 {
        let inv = 1.0 / sum;
        for t in &mut taps {
            *t *= inv;
        }
    }
    taps
}

/// Decimate one DSF channel-planar multi-block buffer (`[CH0: B][CH1: B]...[CH0: B]...`) into
/// per-channel normalized PCM `f64` vectors via CIC5 + Blackman-windowed sinc FIR.
pub fn decimate_dsf_planar_to_channels(
    superblocks: &[u8],
    channels: usize,
    block_per_ch: usize,
    lsb_first: bool,
    dsd_sample_rate: u32,
    target_pcm_rate: u32,
    max_channels: usize,
) -> Vec<Vec<f64>> {
    if channels == 0 || block_per_ch == 0 || dsd_sample_rate == 0 || target_pcm_rate == 0 {
        return Vec::new();
    }
    let superblock_len = channels.saturating_mul(block_per_ch);
    if superblock_len == 0 || superblocks.len() < superblock_len {
        return Vec::new();
    }
    let active_ch = channels.min(max_channels.max(1));
    let num_superblocks = superblocks.len() / superblock_len;
    let total_r = ((dsd_sample_rate as f64) / (target_pcm_rate as f64))
        .round()
        .max(1.0) as usize;
    let est_out = ((num_superblocks * block_per_ch * 8) / total_r).max(16);

    let mut out_channels = Vec::with_capacity(active_ch);
    for ch in 0..active_ch {
        let mut dec = DsdCicFirDecimator::new(dsd_sample_rate, target_pcm_rate);
        let mut pcm = Vec::with_capacity(est_out);
        for sb_idx in 0..num_superblocks {
            let start = sb_idx * superblock_len + ch * block_per_ch;
            let end = start + block_per_ch;
            for &byte in &superblocks[start..end] {
                dec.push_byte(byte, lsb_first, &mut pcm);
            }
        }
        let settled = dec.trim_warmup(pcm);
        if !settled.is_empty() {
            out_channels.push(settled);
        }
    }
    out_channels
}

/// Decimate a byte-interleaved DSD buffer (Philips `.dff` or Scarlett Book `SACD .iso`) into
/// per-channel normalized PCM `f64` vectors via CIC5 + Blackman-windowed sinc FIR.
pub fn decimate_interleaved_dsd_to_channels(
    bytes: &[u8],
    channels: usize,
    lsb_first: bool,
    dsd_sample_rate: u32,
    target_pcm_rate: u32,
    max_channels: usize,
) -> Vec<Vec<f64>> {
    if channels == 0 || bytes.len() < channels || dsd_sample_rate == 0 || target_pcm_rate == 0 {
        return Vec::new();
    }
    let active_ch = channels.min(max_channels.max(1));
    let frames = bytes.len() / channels;
    let total_r = ((dsd_sample_rate as f64) / (target_pcm_rate as f64))
        .round()
        .max(1.0) as usize;
    let est_out = ((frames * 8) / total_r).max(16);

    let mut out_channels = Vec::with_capacity(active_ch);
    for ch in 0..active_ch {
        let mut dec = DsdCicFirDecimator::new(dsd_sample_rate, target_pcm_rate);
        let mut pcm = Vec::with_capacity(est_out);
        for f in 0..frames {
            dec.push_byte(bytes[f * channels + ch], lsb_first, &mut pcm);
        }
        let settled = dec.trim_warmup(pcm);
        if !settled.is_empty() {
            out_channels.push(settled);
        }
    }
    out_channels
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
            Err(ref e) if e.kind() == ErrorKind::Interrupted => continue,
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
    if ch == 0 || ch > MAX_SPECTRUM_CHANNELS || min_stride == 0 || frame_stride < min_stride {
        return None;
    }
    if frame_stride > min_stride.saturating_mul(4).max(1024) {
        return None;
    }

    let total_frames = actual_data_bytes / frame_stride;
    if total_frames == 0 {
        return None;
    }

    let stride_usize = frame_stride as usize;
    let max_frames_per_read = (MAX_PCM_WINDOW_BYTES / stride_usize).max(1);
    let full_threshold =
        ((PCM_WINDOW_COUNT * PCM_WINDOW_FRAMES) as u64).min(max_frames_per_read as u64);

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

        for i in 0..PCM_WINDOW_COUNT {
            let seg_start = (i as u128 * total_frames as u128 / PCM_WINDOW_COUNT as u128) as u64;
            let seg_end =
                ((i + 1) as u128 * total_frames as u128 / PCM_WINDOW_COUNT as u128) as u64;
            let seg_len = seg_end.saturating_sub(seg_start);
            let start_frame =
                seg_start.saturating_add(seg_len.saturating_sub(win_frames as u64) / 2);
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
                windows.push(mono);
            }
        }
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
    let fmt_chunk_size = u64::from_le_bytes([
        fmt[4], fmt[5], fmt[6], fmt[7], fmt[8], fmt[9], fmt[10], fmt[11],
    ]);
    let channels = u32::from_le_bytes([fmt[24], fmt[25], fmt[26], fmt[27]]) as usize;
    let sample_rate = u32::from_le_bytes([fmt[28], fmt[29], fmt[30], fmt[31]]);
    let bits_per_sample = u32::from_le_bytes([fmt[32], fmt[33], fmt[34], fmt[35]]);
    let block_per_ch = u32::from_le_bytes([fmt[44], fmt[45], fmt[46], fmt[47]]) as usize;
    if sample_rate == 0
        || channels == 0
        || channels > MAX_SPECTRUM_CHANNELS
        || block_per_ch == 0
        || block_per_ch > DSD_MAX_WINDOW_BYTES
    {
        return None;
    }

    let data_hdr_off = dsd_chunk_size.checked_add(fmt_chunk_size)?;
    let mut data_hdr = [0u8; 12];
    if data_hdr_off.saturating_add(12) > file_size
        || read_window_bytes(file, data_hdr_off, &mut data_hdr)? < 12
        || &data_hdr[0..4] != b"data"
    {
        return None;
    }
    let data_chunk_size = u64::from_le_bytes([
        data_hdr[4], data_hdr[5], data_hdr[6], data_hdr[7], data_hdr[8], data_hdr[9],
        data_hdr[10], data_hdr[11],
    ]);
    let audio_offset = data_hdr_off + 12;
    let audio_size = data_chunk_size
        .saturating_sub(12)
        .min(file_size.saturating_sub(audio_offset));
    let superblock_len = (channels as u64).checked_mul(block_per_ch as u64)?;
    if superblock_len == 0 || superblock_len > (DSD_MAX_WINDOW_BYTES as u64) {
        return None;
    }
    let total_superblocks = audio_size / superblock_len;
    if total_superblocks == 0 {
        return None;
    }

    let target_pcm = dsd_target_baseband_rate(sample_rate);
    let ratio = ((sample_rate as f64) / (target_pcm as f64)).round().max(1.0) as u64;
    let needed_bytes_per_ch = ((DSD_SPECTRUM_TARGET_SAMPLES as u64) * ratio + 7) / 8;
    let max_sb_by_ram = ((DSD_MAX_WINDOW_BYTES as u64) / superblock_len).max(1);
    let sb_per_win = ((needed_bytes_per_ch + (block_per_ch as u64) - 1) / (block_per_ch as u64))
        .clamp(1, max_sb_by_ram)
        .min(total_superblocks);

    let lsb_first = bits_per_sample <= 1;
    let win_count = if total_superblocks <= sb_per_win {
        1
    } else {
        DSD_SPECTRUM_WINDOW_COUNT.min((total_superblocks / sb_per_win).max(1) as usize)
    };

    let mut windows: Vec<Vec<f64>> = Vec::with_capacity(win_count * 2);
    let mut buf = vec![0u8; (sb_per_win * superblock_len) as usize];

    for i in 0..win_count {
        let sb_idx = if win_count == 1 {
            0
        } else {
            let max_start = total_superblocks - sb_per_win;
            (i as u64 * max_start) / ((win_count - 1) as u64)
        };
        let off = audio_offset.saturating_add(sb_idx.saturating_mul(superblock_len));
        let got = read_window_bytes(file, off, &mut buf)?;
        let ch_pcm = decimate_dsf_planar_to_channels(
            &buf[..got],
            channels,
            block_per_ch,
            lsb_first,
            sample_rate,
            target_pcm,
            2,
        );
        for w in ch_pcm {
            if !w.is_empty() {
                windows.push(w);
            }
        }
    }

    if windows.is_empty() {
        return None;
    }
    let refs: Vec<&[f64]> = windows.iter().map(|w| w.as_slice()).collect();
    Some(analyze_dsd_baseband_windows_spectrum(
        &refs,
        target_pcm,
        sample_rate,
    ))
}

fn analyze_dff_file(file: &mut File, file_size: u64) -> Option<UltrasonicSpectrumReport> {
    let mut top = [0u8; 16];
    if read_window_bytes(file, 0, &mut top)? < 16 || &top[0..4] != b"FRM8" || &top[12..16] != b"DSD "
    {
        return None;
    }

    let mut sample_rate: u32 = 0;
    let mut channels: usize = 0;
    let mut is_dst = false;
    let mut audio_chunk: Option<(u64, u64)> = None;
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

        match id {
            b"PROP" if size >= 4 => {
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
                        match sub_id {
                            b"FS  " if sub_sz >= 4 => {
                                let mut b = [0u8; 4];
                                if read_window_bytes(file, sub_data, &mut b)? == 4 {
                                    sample_rate = u32::from_be_bytes(b);
                                }
                            }
                            b"CHNL" if sub_sz >= 2 => {
                                let mut b = [0u8; 2];
                                if read_window_bytes(file, sub_data, &mut b)? == 2 {
                                    channels = u16::from_be_bytes(b) as usize;
                                }
                            }
                            b"CMPR" if sub_sz >= 4 => {
                                let mut b = [0u8; 4];
                                if read_window_bytes(file, sub_data, &mut b)? == 4
                                    && &b == b"DST "
                                {
                                    is_dst = true;
                                }
                            }
                            _ => {}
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
            b"DSD " => {
                let avail = size.min(file_size.saturating_sub(data_start));
                if avail > 0 {
                    audio_chunk = Some((data_start, avail));
                }
            }
            b"DST " => {
                is_dst = true;
            }
            _ => {}
        }

        let padded = size.saturating_add(size & 1);
        let next_pos = data_start.saturating_add(padded);
        if next_pos <= pos || next_pos >= file_size {
            break;
        }
        pos = next_pos;
    }

    if is_dst || sample_rate == 0 || channels == 0 || channels > MAX_SPECTRUM_CHANNELS {
        return None;
    }
    let (audio_offset, audio_size) = audio_chunk?;
    let total_frames = audio_size / (channels as u64);
    if total_frames == 0 {
        return None;
    }

    let target_pcm = dsd_target_baseband_rate(sample_rate);
    let ratio = ((sample_rate as f64) / (target_pcm as f64)).round().max(1.0) as u64;
    let needed_bytes_per_ch = ((DSD_SPECTRUM_TARGET_SAMPLES as u64) * ratio + 7) / 8;
    let max_frames_ram = (DSD_MAX_WINDOW_BYTES as u64) / (channels as u64);
    let win_frames = needed_bytes_per_ch
        .clamp(1, max_frames_ram.max(1))
        .min(total_frames);

    let win_count = if total_frames <= win_frames {
        1
    } else {
        DSD_SPECTRUM_WINDOW_COUNT.min((total_frames / win_frames).max(1) as usize)
    };

    let mut windows: Vec<Vec<f64>> = Vec::with_capacity(win_count * 2);
    let mut buf = vec![0u8; (win_frames * (channels as u64)) as usize];

    for i in 0..win_count {
        let start_frame = if win_count == 1 {
            0
        } else {
            let max_start = total_frames - win_frames;
            (i as u64 * max_start) / ((win_count - 1) as u64)
        };
        let off = audio_offset.saturating_add(start_frame.saturating_mul(channels as u64));
        let got = read_window_bytes(file, off, &mut buf)?;
        let ch_pcm = decimate_interleaved_dsd_to_channels(
            &buf[..got],
            channels,
            false,
            sample_rate,
            target_pcm,
            2,
        );
        for w in ch_pcm {
            if !w.is_empty() {
                windows.push(w);
            }
        }
    }

    if windows.is_empty() {
        return None;
    }
    let refs: Vec<&[f64]> = windows.iter().map(|w| w.as_slice()).collect();
    Some(analyze_dsd_baseband_windows_spectrum(
        &refs,
        target_pcm,
        sample_rate,
    ))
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
            if zeros > 1_048_576 {
                return None;
            }
        }
    }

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
        0 => (4, 15),
        1 => (5, 31),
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
        0 => {
            let v = br.read_i64_signed(eff_bps)?;
            samples.resize(block_size, v);
        }
        1 => {
            for _ in 0..block_size {
                samples.push(br.read_i64_signed(eff_bps)?);
            }
        }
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

fn decode_single_flac_frame(
    buf: &[u8],
    pos: usize,
    stream_info: &FlacBasicInfo,
) -> Option<(Vec<f64>, usize)> {
    let hdr = parse_flac_frame_header(buf, pos, stream_info)?;
    let subframe_start = pos.checked_add(hdr.header_len)?;
    let mut br = BitReader::new(buf, subframe_start)?;

    let ch_count = hdr.channels as usize;
    let mut channel_samples: Vec<Vec<i64>> = Vec::with_capacity(ch_count);

    for ch in 0..ch_count {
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

    let crc_offset = br.align_to_byte_zero_padded()?;
    if crc_offset.checked_add(2)? > buf.len() {
        return None;
    }
    let expected_crc16 = u16::from_be_bytes([buf[crc_offset], buf[crc_offset + 1]]);
    if flac_crc16(&buf[pos..crc_offset]) != expected_crc16 {
        return None;
    }

    match hdr.channel_assignment {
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

    let scale = (1u64 << (hdr.bits_per_sample - 1)) as f64;
    let inv_scale_ch = 1.0 / (scale * (ch_count as f64));
    let mut mono = Vec::with_capacity(hdr.block_size);
    for i in 0..hdr.block_size {
        let mut sum = 0.0_f64;
        for ch in &channel_samples {
            sum += ch[i] as f64;
        }
        mono.push((sum * inv_scale_ch).clamp(-1.0, 1.0));
    }

    Some((mono, crc_offset + 2))
}

/// Scan `bytes` for valid RFC 9639 FLAC frames matching `stream_info` and decode up to
/// `max_frames` complete frames into normalized mono `f64` PCM samples (`[-1.0, 1.0]`).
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
        for i in 0..FLAC_SCAN_WINDOW_COUNT {
            let seg_start =
                (i as u128 * audio_bytes as u128 / FLAC_SCAN_WINDOW_COUNT as u128) as u64;
            let seg_end =
                ((i + 1) as u128 * audio_bytes as u128 / FLAC_SCAN_WINDOW_COUNT as u128) as u64;
            let seg_len = seg_end.saturating_sub(seg_start);
            let rel_off =
                seg_start.saturating_add(seg_len.saturating_sub(FLAC_SCAN_WINDOW_BYTES as u64) / 2);
            let max_avail = audio_bytes.saturating_sub(rel_off);
            let to_read = (FLAC_SCAN_WINDOW_BYTES as u64).min(max_avail) as usize;
            if to_read < 8 {
                continue;
            }
            let got = read_window_bytes(file, audio_offset + rel_off, &mut buf[..to_read])?;
            let decoded =
                decode_flac_frames_from_slice(&buf[..got], &info, FLAC_FRAMES_PER_WINDOW);
            if !decoded.is_empty() {
                windows.push(decoded);
            }
        }
    }

    if windows.is_empty() {
        return None;
    }
    let refs: Vec<&[f64]> = windows.iter().map(|w| w.as_slice()).collect();
    Some(analyze_pcm_windows_spectrum(&refs, info.sample_rate))
}

// ============================================================================
// 5. Symphonia Universal Fallback (ALAC/M4A, MP3, OGG/Vorbis, Edge Cases)
// ============================================================================

fn analyze_via_symphonia(path: &Path) -> Option<UltrasonicSpectrumReport> {
    let file = File::open(path).ok()?;
    let mss = MediaSourceStream::new(Box::new(file), Default::default());
    let mut hint = Hint::new();
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        hint.with_extension(ext);
    }

    let probed = symphonia::default::get_probe()
        .format(
            &hint,
            mss,
            &FormatOptions::default(),
            &MetadataOptions::default(),
        )
        .ok()?;
    let mut format = probed.format;
    let track = format
        .tracks()
        .iter()
        .find(|t| t.codec_params.codec != CODEC_TYPE_NULL)?;

    let track_id = track.id;
    let sample_rate = track.codec_params.sample_rate?;
    if sample_rate == 0 {
        return None;
    }

    let duration_secs = track
        .codec_params
        .n_frames
        .map(|frames| (frames as f64) / (sample_rate as f64))
        .unwrap_or(0.0);

    let mut decoder = symphonia::default::get_codecs()
        .make(&track.codec_params, &DecoderOptions::default())
        .ok()?;

    let mut windows: Vec<Vec<f64>> = Vec::with_capacity(PCM_WINDOW_COUNT);
    let mut reusable_sb: Option<(usize, u32, usize, SampleBuffer<f32>)> = None;

    let mut decode_window =
        |format: &mut Box<dyn symphonia::core::formats::FormatReader>,
         decoder: &mut Box<dyn symphonia::core::codecs::Decoder>|
         -> Vec<f64> {
            let mut mono = Vec::with_capacity(PCM_WINDOW_FRAMES);
            for _ in 0..64 {
                if mono.len() >= PCM_WINDOW_FRAMES {
                    break;
                }
                let packet = match format.next_packet() {
                    Ok(p) => p,
                    Err(SymphoniaError::IoError(e)) if e.kind() == ErrorKind::UnexpectedEof => {
                        break
                    }
                    Err(SymphoniaError::ResetRequired) => {
                        decoder.reset();
                        continue;
                    }
                    Err(_) => break,
                };
                if packet.track_id() != track_id {
                    continue;
                }
                let decoded = match decoder.decode(&packet) {
                    Ok(d) => d,
                    Err(SymphoniaError::DecodeError(_)) => continue,
                    Err(_) => break,
                };
                let spec = *decoded.spec();
                let ch = spec.channels.count();
                if ch == 0 || ch > MAX_SPECTRUM_CHANNELS {
                    break;
                }
                let cap = decoded.capacity();
                if cap == 0 || cap > 65_536 {
                    break;
                }
                let need_new = reusable_sb
                    .as_ref()
                    .map_or(true, |(c, r, sc, _)| *c < cap || *r != spec.rate || *sc != ch);
                if need_new {
                    reusable_sb =
                        Some((cap, spec.rate, ch, SampleBuffer::<f32>::new(cap as u64, spec)));
                }
                let Some((_, _, _, ref mut sb)) = reusable_sb else {
                    break;
                };
                sb.copy_interleaved_ref(decoded);
                let interleaved = sb.samples();
                let inv_ch = 1.0 / (ch as f64);
                for frame in interleaved.chunks_exact(ch) {
                    let mut sum = 0.0_f64;
                    for &s in frame {
                        sum += s as f64;
                    }
                    mono.push((sum * inv_ch).clamp(-1.0, 1.0));
                    if mono.len() >= PCM_WINDOW_FRAMES {
                        break;
                    }
                }
            }
            mono
        };

    if duration_secs >= 10.0 {
        for i in 0..PCM_WINDOW_COUNT {
            let ratio = ((i as f64) + 0.5) / (PCM_WINDOW_COUNT as f64);
            let target_sec = (duration_secs * ratio).max(0.0);
            let whole = target_sec.floor() as u64;
            let frac = (target_sec - (whole as f64)).clamp(0.0, 0.999_999);
            let seek_res = format.seek(
                SeekMode::Coarse,
                SeekTo::Time {
                    time: Time::new(whole, frac),
                    track_id: Some(track_id),
                },
            );
            if seek_res.is_ok() {
                decoder.reset();
                let w = decode_window(&mut format, &mut decoder);
                if w.len() >= FFT_SIZE {
                    windows.push(w);
                }
            }
        }
    }

    if windows.is_empty() {
        let w = decode_window(&mut format, &mut decoder);
        if !w.is_empty() {
            windows.push(w);
        }
    }

    if windows.is_empty() {
        return None;
    }

    let refs: Vec<&[f64]> = windows.iter().map(|w| w.as_slice()).collect();
    Some(analyze_pcm_windows_spectrum(&refs, sample_rate))
}

// ============================================================================
// 6. Public File-Level Entry Point (Strictly Offline Read-Only)
// ============================================================================

/// Perform strictly offline, read-only ultrasonic spectrum & fake-upsample analysis on an audio file.
///
/// Fast native extractors handle `WAV`/`RF64`, `AIFF`/`AIFC`, `FLAC`, `DSF`, `DFF`; any other
/// supported format (`ALAC`/`M4A`, `MP3`, `OGG`/`Vorbis`) falls back cleanly to `symphonia`.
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

    if magic_len >= 12
        && (&magic[0..4] == b"RIFF" || &magic[0..4] == b"RF64")
        && &magic[8..12] == b"WAVE"
    {
        if let Some(rep) = analyze_wav_file(&mut file, file_size) {
            return Some(rep);
        }
    }

    if magic_len >= 12
        && &magic[0..4] == b"FORM"
        && (&magic[8..12] == b"AIFF" || &magic[8..12] == b"AIFC")
    {
        if let Some(rep) = analyze_aiff_file(&mut file, file_size) {
            return Some(rep);
        }
    }

    if magic_len >= 4 && &magic[0..4] == b"fLaC" {
        if let Some(rep) = analyze_flac_file(&mut file, file_size, 0) {
            return Some(rep);
        }
    } else if magic_len >= 10 && &magic[0..3] == b"ID3" {
        let mut offset = 0u64;
        for _ in 0..4 {
            let mut id3_hdr = [0u8; 10];
            if read_window_bytes(&mut file, offset, &mut id3_hdr)? < 10 {
                break;
            }
            if let Some(id3_len) = id3v2_prefix_size(&id3_hdr) {
                offset = offset.checked_add(id3_len)?;
                if offset.saturating_add(4) > file_size {
                    break;
                }
                let mut probe4 = [0u8; 4];
                if read_window_bytes(&mut file, offset, &mut probe4)? == 4 && &probe4 == b"fLaC" {
                    if let Some(rep) = analyze_flac_file(&mut file, file_size, offset) {
                        return Some(rep);
                    }
                    break;
                }
            } else {
                break;
            }
        }
    }

    if magic_len >= 4 && &magic[0..4] == b"DSD " {
        return analyze_dsf_file(&mut file, file_size);
    }
    if magic_len >= 16 && &magic[0..4] == b"FRM8" && &magic[12..16] == b"DSD " {
        return analyze_dff_file(&mut file, file_size);
    }

    analyze_via_symphonia(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use tempfile::tempdir;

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

    #[test]
    fn test_fft_verdicts_native_hires_fake_upsample_redbook_lossy() {
        // 1. Native 96 kHz Hi-Res with real ultrasonic harmonics
        let hires = synth_tones(
            96_000,
            8192,
            &[
                (1_500.0, 0.25),
                (6_000.0, 0.20),
                (14_000.0, 0.15),
                (28_000.0, 0.12),
                (36_000.0, 0.10),
            ],
        );
        let r_hi = analyze_pcm_samples_spectrum(&hires, 96_000);
        assert_eq!(r_hi.bins_dbfs.len(), 48);
        assert_eq!(r_hi.verdict, "nativeHiRes");
        assert!(r_hi.cutoff_freq_hz.unwrap_or(0) >= 34_000);

        // 2. Suspected fake-upsampled 96 kHz (brickwall <= 20 kHz)
        let fake = synth_tones(
            96_000,
            8192,
            &[(1_500.0, 0.30), (6_000.0, 0.25), (14_000.0, 0.20), (19_500.0, 0.12)],
        );
        let r_fake = analyze_pcm_samples_spectrum(&fake, 96_000);
        assert_eq!(r_fake.verdict, "suspectedUpsample");

        // 3. Red Book 44.1 kHz
        let cd = synth_tones(
            44_100,
            8192,
            &[(1_200.0, 0.30), (5_500.0, 0.25), (13_000.0, 0.20), (19_500.0, 0.15)],
        );
        let r_cd = analyze_pcm_samples_spectrum(&cd, 44_100);
        assert_eq!(r_cd.verdict, "redBook44k");

        // 4. Lossy transcode (< 17.5 kHz)
        let lossy = synth_tones(
            44_100,
            8192,
            &[(1_200.0, 0.35), (5_500.0, 0.30), (14_000.0, 0.20)],
        );
        let r_lossy = analyze_pcm_samples_spectrum(&lossy, 44_100);
        assert_eq!(r_lossy.verdict, "lossyTranscode");
    }

    #[test]
    fn test_wav_file_spectrum_analysis() {
        let dir = tempdir().unwrap();
        let hires_wav = dir.path().join("hires_96k.wav");
        write_wav_24bit_stereo(
            &hires_wav,
            96_000,
            &synth_tones(96_000, 4096, &[(2_000.0, 0.35), (32_000.0, 0.15)]),
        );
        let rep = analyze_file_spectrum(&hires_wav).expect("wav spectrum");
        assert_eq!(rep.verdict, "nativeHiRes");
        assert_eq!(rep.bins_dbfs.len(), 48);
    }

    /// Deterministic xorshift64 PRNG (no `rand` crate).
    struct XorShift64(u64);

    impl XorShift64 {
        fn next_u64(&mut self) -> u64 {
            let mut x = self.0;
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            self.0 = x;
            x
        }

        /// Uniform `[0, 1)`.
        fn unit(&mut self) -> f64 {
            ((self.next_u64() >> 11) as f64) / ((1u64 << 53) as f64)
        }
    }

    /// Broadband noise-like music surrogate: dense random-phase, jittered multitone comb from
    /// `f_lo` to `f_hi` with per-frequency amplitude `amp_fn(f)` (0 => omitted).
    fn synth_multitone_noise(
        sample_rate: u32,
        len: usize,
        f_lo: f64,
        f_hi: f64,
        spacing_hz: f64,
        seed: u64,
        amp_fn: impl Fn(f64) -> f64,
    ) -> Vec<f64> {
        let mut rng = XorShift64(seed);
        let sr = sample_rate as f64;
        let mut out = vec![0.0_f64; len];
        let mut f = f_lo;
        while f <= f_hi {
            let jitter = (rng.unit() - 0.5) * spacing_hz * 0.5;
            let phase = rng.unit() * std::f64::consts::TAU;
            let freq = f + jitter;
            let amp = amp_fn(freq);
            if amp > 0.0 {
                let w = std::f64::consts::TAU * freq / sr;
                for (n, slot) in out.iter_mut().enumerate() {
                    *slot += amp * ((n as f64) * w + phase).sin();
                }
            }
            f += spacing_hz;
        }
        out
    }

    /// 16-bit quantization with +-1 LSB TPDF dither (real CD mastering chain).
    fn quantize_16bit_tpdf(samples: &[f64], seed: u64) -> Vec<f64> {
        let mut rng = XorShift64(seed);
        samples
            .iter()
            .map(|&v| {
                let dither = rng.unit() + rng.unit() - 1.0;
                let q = (v * 32_767.0 + dither).round().clamp(-32_768.0, 32_767.0);
                q / 32_768.0
            })
            .collect()
    }

    fn quantize_24bit(samples: &[f64]) -> Vec<f64> {
        samples
            .iter()
            .map(|&v| (v.clamp(-1.0, 1.0) * 8_388_607.0).round() / 8_388_608.0)
            .collect()
    }

    /// Flat to 4 kHz, then natural ~-8 dB/octave acoustic HF roll-off.
    fn cd_master_amplitude(freq: f64) -> f64 {
        let mut amp = 0.01;
        if freq > 4_000.0 {
            amp *= 10f64.powf(-8.0 / 20.0 * (freq / 4_000.0).log2());
        }
        amp
    }

    #[test]
    fn test_genuine_cd_rip_natural_rolloff_with_tpdf_dither_is_redbook() {
        let music = synth_multitone_noise(
            44_100,
            16_384,
            40.0,
            21_500.0,
            31.0,
            0x9E37_79B9_7F4A_7C15,
            cd_master_amplitude,
        );
        let cd_rip = quantize_16bit_tpdf(&music, 0xD1B5_4A32_D192_ED03);
        let rep = analyze_pcm_samples_spectrum(&cd_rip, 44_100);
        assert_eq!(
            rep.verdict, "redBook44k",
            "genuine 16/44.1 CD rip with natural HF roll-off must not be flagged: {:?}",
            rep
        );
        assert_eq!(rep.verdict_label, "标准 CD 无损带宽");

        // A near-silent intro window must not drag the averaged spectrum into a fake cut-off.
        let silent_intro: Vec<f64> = (0..4096).map(|n| 1e-5 * (n as f64).sin()).collect();
        let rep_mixed = analyze_pcm_windows_spectrum(&[&silent_intro, &cd_rip], 44_100);
        assert_eq!(rep_mixed.verdict, "redBook44k");

        // Pure low-frequency sine/bass passage must report objective "低频窄带信号" without mislabeling
        let pure_1khz = synth_tones(96_000, 8192, &[(1_000.0, 0.5)]);
        let rep_narrow = analyze_pcm_samples_spectrum(&pure_1khz, 96_000);
        assert_eq!(rep_narrow.verdict_label, "低频窄带信号");
    }

    #[test]
    fn test_24_96_acoustic_master_with_ultrasonic_air_is_native_hires() {
        let air_amp = 5.5e-6; // ~ -100 dBFS/bin ultrasonic air / analog noise floor
        let master = synth_multitone_noise(
            96_000,
            16_384,
            40.0,
            47_500.0,
            37.0,
            0x2545_F491_4F6C_DD1D,
            |freq| {
                let mut amp = cd_master_amplitude(freq);
                if freq > 20_000.0 {
                    // microphone / instrument natural ultrasonic roll-off
                    amp *= 10f64.powf(-36.0 / 20.0 * (freq / 20_000.0).log2());
                }
                amp.max(air_amp)
            },
        );
        let rep = analyze_pcm_samples_spectrum(&quantize_24bit(&master), 96_000);
        assert_eq!(
            rep.verdict, "nativeHiRes",
            "real 24/96 acoustic master with smooth roll-off must stay nativeHiRes: {:?}",
            rep
        );
    }

    #[test]
    fn test_broadband_hard_lowpass_16khz_at_44k_is_lossy_transcode() {
        let music = synth_multitone_noise(
            44_100,
            16_384,
            40.0,
            16_000.0,
            31.0,
            0xA076_1D64_78BD_642F,
            cd_master_amplitude,
        );
        let transcode = quantize_16bit_tpdf(&music, 0xE703_7ED1_A0B4_28DB);
        let rep = analyze_pcm_samples_spectrum(&transcode, 44_100);
        assert_eq!(rep.verdict, "lossyTranscode", "{:?}", rep);
        let cut = rep.cutoff_freq_hz.expect("lossy cut-off frequency");
        assert!(
            (15_000..=16_700).contains(&cut),
            "expected ~16 kHz brick-wall, got {cut}"
        );

        // Same lossy 16 kHz brick-wall upsampled into a 24/96 container -> lossyTranscode.
        let up96 = synth_multitone_noise(
            96_000,
            16_384,
            40.0,
            16_000.0,
            37.0,
            0x8EBC_6AF0_9C88_C6E3,
            cd_master_amplitude,
        );
        let rep96 = analyze_pcm_samples_spectrum(&quantize_24bit(&up96), 96_000);
        assert_eq!(rep96.verdict, "lossyTranscode", "{:?}", rep96);
    }

    #[test]
    fn test_dsd_baseband_welch_detects_mp3_brickwall_and_cd_trench() {
        let pcm_sr = 176_400u32;
        let dsd_sr = 2_822_400u32;

        // 1. Simulated MP3 upsampled into DSD: energy stops at 15 kHz, trench 16.5..20.5 kHz, SDM noise above 45 kHz
        let mp3_like: Vec<f64> = (0..8192)
            .map(|n| {
                let t = (n as f64) / (pcm_sr as f64);
                0.20 * (std::f64::consts::TAU * 2_000.0 * t).sin()
                    + 0.15 * (std::f64::consts::TAU * 13_500.0 * t).sin()
                    + 0.08 * (std::f64::consts::TAU * 62_000.0 * t).sin()
            })
            .collect();
        let r_mp3 = analyze_dsd_baseband_windows_spectrum(&[&mp3_like], pcm_sr, dsd_sr);
        assert_eq!(r_mp3.max_freq_hz, 88_200);
        assert_eq!(r_mp3.verdict, "lossyTranscode");

        // 2. Simulated CD 44.1 kHz upsampled into DSD: energy up to 20.5 kHz, trench 22.3..27.5 kHz, SDM noise above 45 kHz
        let cd_like: Vec<f64> = (0..8192)
            .map(|n| {
                let t = (n as f64) / (pcm_sr as f64);
                0.20 * (std::f64::consts::TAU * 2_000.0 * t).sin()
                    + 0.12 * (std::f64::consts::TAU * 19_500.0 * t).sin()
                    + 0.09 * (std::f64::consts::TAU * 62_000.0 * t).sin()
            })
            .collect();
        let r_cd = analyze_dsd_baseband_windows_spectrum(&[&cd_like], pcm_sr, dsd_sr);
        assert_eq!(r_cd.verdict, "suspectedUpsample");

        // 3. Simulated native DSD64: continuous harmonics across 16 kHz and 22-30 kHz + ultrasonic SDM noise
        let native_like: Vec<f64> = (0..8192)
            .map(|n| {
                let t = (n as f64) / (pcm_sr as f64);
                0.20 * (std::f64::consts::TAU * 2_000.0 * t).sin()
                    + 0.12 * (std::f64::consts::TAU * 13_500.0 * t).sin()
                    + 0.10 * (std::f64::consts::TAU * 19_000.0 * t).sin()
                    + 0.08 * (std::f64::consts::TAU * 24_500.0 * t).sin()
                    + 0.08 * (std::f64::consts::TAU * 36_000.0 * t).sin()
                    + 0.12 * (std::f64::consts::TAU * 65_000.0 * t).sin()
            })
            .collect();
        let r_native = analyze_dsd_baseband_windows_spectrum(&[&native_like], pcm_sr, dsd_sr);
        assert_eq!(r_native.verdict, "dsdNative1Bit");
    }

    #[test]
    fn test_dsd256_natural_acoustic_rolloff_is_native_and_brickwalls_flagged() {
        let pcm_sr = 176_400u32;
        let dsd256_sr = 11_289_600u32;
        let n = 8192usize;

        // Solo acoustic DSD256 (e.g., solo violin): strong audible fundamentals/harmonics,
        // gentle natural roll-off above ~10 kHz, and < -85 dBFS across 22-88 kHz (5th-order SDM
        // noise sits above 90-500 kHz). Must report native dsdNative1Bit.
        let acoustic_dsd256: Vec<f64> = (0..n)
            .map(|i| {
                let t = (i as f64) / (pcm_sr as f64);
                0.22 * (std::f64::consts::TAU * 1_500.0 * t).sin()
                    + 0.14 * (std::f64::consts::TAU * 4_200.0 * t).sin()
                    + 0.06 * (std::f64::consts::TAU * 8_500.0 * t).sin()
                    + 0.008 * (std::f64::consts::TAU * 12_500.0 * t).sin()
                    + 0.0012 * (std::f64::consts::TAU * 14_500.0 * t).sin()
                    + 0.0005 * (std::f64::consts::TAU * 17_500.0 * t).sin()
                    + 0.0002 * (std::f64::consts::TAU * 20_500.0 * t).sin()
            })
            .collect();
        let r_acoustic =
            analyze_dsd_baseband_windows_spectrum(&[&acoustic_dsd256], pcm_sr, dsd256_sr);
        assert!(
            r_acoustic.ultrasonic_floor_dbfs.unwrap_or(0.0) < -85.0,
            "expected quiet ultrasonic floor < -85 dBFS, got {:?}",
            r_acoustic.ultrasonic_floor_dbfs
        );
        assert_eq!(r_acoustic.verdict, "dsdNative1Bit");

        // Synthetic 16 kHz MP3 brick-wall upsampled into DSD256 -> lossyTranscode
        let mp3_dsd256: Vec<f64> = (0..n)
            .map(|i| {
                let t = (i as f64) / (pcm_sr as f64);
                0.20 * (std::f64::consts::TAU * 2_000.0 * t).sin()
                    + 0.16 * (std::f64::consts::TAU * 10_000.0 * t).sin()
                    + 0.12 * (std::f64::consts::TAU * 14_500.0 * t).sin()
            })
            .collect();
        let r_mp3 = analyze_dsd_baseband_windows_spectrum(&[&mp3_dsd256], pcm_sr, dsd256_sr);
        assert_eq!(r_mp3.verdict, "lossyTranscode");

        // Synthetic 22.05 kHz CD brick-wall upsampled into DSD256 -> suspectedUpsample
        let cd_dsd256: Vec<f64> = (0..n)
            .map(|i| {
                let t = (i as f64) / (pcm_sr as f64);
                0.20 * (std::f64::consts::TAU * 2_000.0 * t).sin()
                    + 0.14 * (std::f64::consts::TAU * 14_000.0 * t).sin()
                    + 0.10 * (std::f64::consts::TAU * 20_200.0 * t).sin()
            })
            .collect();
        let r_cd = analyze_dsd_baseband_windows_spectrum(&[&cd_dsd256], pcm_sr, dsd256_sr);
        assert_eq!(r_cd.verdict, "suspectedUpsample");
    }

    #[test]
    fn test_dsd_cic_fir_decimator_separates_silence_vs_high_density() {
        let silence_bytes = vec![0x69u8; 4096];
        let loud_dc_bytes = vec![0xFEu8; 4096];
        let s_pcm = decimate_dsf_planar_to_channels(&silence_bytes, 1, 4096, false, 2_822_400, 44_100, 1);
        let l_pcm = decimate_dsf_planar_to_channels(&loud_dc_bytes, 1, 4096, false, 2_822_400, 44_100, 1);
        assert!(!s_pcm.is_empty() && !l_pcm.is_empty());
        let s_rms = (s_pcm[0].iter().map(|v| v * v).sum::<f64>() / s_pcm[0].len() as f64).sqrt();
        let l_rms = (l_pcm[0].iter().map(|v| v * v).sum::<f64>() / l_pcm[0].len() as f64).sqrt();
        assert!(s_rms < 0.01, "expected DSD silence RMS < 0.01, got {s_rms}");
        assert!(l_rms > 0.65, "expected high-density DSD RMS > 0.65, got {l_rms}");
    }
}
