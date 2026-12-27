//! Strictly read-only audiophile Master Purity & container integrity forensic analyzer.
//!
//! Zero audio playback pipeline intrusion:
//! - True effective bit-depth via bitwise `or_mask` (exposes 16-bit audio zero-padded into 24/32-bit).
//! - TT-DR dynamic range crest-factor approximation, Peak/RMS dBFS, clipping sample counter across
//!   ALL standalone & CUE-sliced `.wav`, `.aiff`, `.flac`, `.m4a`, `.alac`, `.mp3`, `.ogg`,
//!   `.dsf`, `.dff`, and `SACD .iso` tracks (never `--` on decodable audio).
//! - AIFF/AIFC 80-bit IEEE 754 extended precision sample rate decode (`NONE`/`twos`/`sowt`/`fl32`/`fl64`).
//! - Real multi-stage CIC5+FIR DSD baseband decimation (`176.4 / 192 kHz` for 2048-pt Welch FFT
//!   ultrasonic spectrum & fake-upsampled DSD detection; `44.1 / 48 kHz` for audible DR/Peak/RMS).
//! - Zero hardcoded/synthetic DSD spectrum curves or fake green PASS verdicts.

use std::fs::{self, File};
use std::io::{ErrorKind, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use lofty::file::{AudioFile, FileType, TaggedFileExt};
use lofty::probe::Probe;
use symphonia::core::audio::{AudioBufferRef, Signal};
use symphonia::core::codecs::{DecoderOptions, CODEC_TYPE_NULL};
use symphonia::core::errors::Error as SymphoniaError;
use symphonia::core::formats::{FormatOptions, SeekMode, SeekTo};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;
use symphonia::core::probe::Hint;
use symphonia::core::units::Time;

use crate::audio::sacd_iso::{inspect_sacd_iso, is_sacd_iso_file};
use crate::error::{AppError, AppResult};
use crate::forensic::spectrum_fft;
pub use crate::models::{AlbumDrProgressEvent, AlbumDrReport, AlbumDrTrackRow, MasterPurityReport};
use crate::models::{LocalAlbum, LocalTrack, UltrasonicSpectrumReport};

/// Canonical event topic emitted during offline Album DR acoustic measurement.
pub const ALBUM_DR_PROGRESS_EVENT: &str = "forensic:album-dr-progress";

/// Cooperative cancellation token for multi-track offline Album DR acoustic measurement.
#[derive(Clone, Default)]
pub struct AlbumDrControl {
    cancelled: Arc<AtomicBool>,
}

impl AlbumDrControl {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn reset(&self) {
        self.cancelled.store(false, Ordering::SeqCst);
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }
}

const FULL_SCAN_THRESHOLD_BYTES: u64 = 2 * 1024 * 1024;
const MAX_SAMPLE_WINDOWS: usize = 48;
const SAMPLE_WINDOW_BYTES: usize = 16 * 1024;
const FLAC_SCAN_WINDOW_BYTES: usize = 128 * 1024;
const SUBRANGE_FFT_WINDOWS: usize = 8;
const SUBRANGE_FFT_WINDOW_FRAMES: usize = 4096;
const DSD_FORENSIC_WINDOWS: usize = 5;
const DSD_FORENSIC_TARGET_SAMPLES: usize = 4096;
const DSD_FORENSIC_MAX_WINDOW_BYTES: usize = 512 * 1024;
const MAX_FORENSIC_CHANNELS: usize = 16;
const MAX_FORENSIC_PACKET_FRAMES: usize = 65_536;
const SACD_SECTOR_PAYLOAD_BYTES: u64 = 2048;
const SACD_MASTER_TOC_LSN: u64 = 510;
const MIN_LINEAR_AMPLITUDE: f64 = 1e-7;
const CLIPPING_THRESHOLD: f64 = 0.9999;

/// Map raw 1-bit DSD sample rate in Hz to its canonical tier badge (`DSD64`..`DSD512`).
pub fn dsd_tier_label(sample_rate: u32) -> &'static str {
    match sample_rate {
        r if r >= 20_000_000 => "DSD512",
        r if r >= 10_000_000 => "DSD256",
        r if r >= 5_000_000 => "DSD128",
        _ => "DSD64",
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PcmSampleEncoding {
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

impl PcmSampleEncoding {
    fn bytes_per_sample(self) -> usize {
        match self {
            Self::Unsigned8 | Self::Signed8 => 1,
            Self::Signed16Le | Self::Signed16Be => 2,
            Self::Signed24Le | Self::Signed24Be => 3,
            Self::Signed32Le | Self::Signed32Be | Self::Float32Le | Self::Float32Be => 4,
            Self::Float64Le | Self::Float64Be => 8,
        }
    }

    fn container_bit_depth(self) -> u16 {
        (self.bytes_per_sample() * 8) as u16
    }

    fn is_float(self) -> bool {
        matches!(
            self,
            Self::Float32Le | Self::Float32Be | Self::Float64Le | Self::Float64Be
        )
    }
}

#[derive(Debug, Default)]
struct PcmTelemetry {
    or_mask: u32,
    global_max_abs: f64,
    global_sum_sq: f64,
    total_samples: u64,
    clipped_samples: u64,
    block_stats: Vec<(f64, f64)>,
}

fn round_2dp(val: f64) -> f64 {
    let rounded = (val * 100.0).round() / 100.0;
    if rounded == 0.0 {
        0.0
    } else {
        rounded
    }
}

fn linear_to_dbfs(amp: f64) -> f64 {
    round_2dp(20.0 * amp.max(MIN_LINEAR_AMPLITUDE).log10())
}

fn read_window_bytes(file: &mut File, offset: u64, buf: &mut [u8]) -> AppResult<usize> {
    if buf.is_empty() {
        return Ok(0);
    }
    file.seek(SeekFrom::Start(offset))?;
    let mut total = 0usize;
    while total < buf.len() {
        match file.read(&mut buf[total..]) {
            Ok(0) => break,
            Ok(n) => total += n,
            Err(ref e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(AppError::from(e)),
        }
    }
    Ok(total)
}

/// Decode an 80-bit big-endian IEEE 754 extended precision float (used by AIFF/AIFC `COMM`).
pub fn decode_ieee_extended_80(bytes: [u8; 10]) -> f64 {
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

/// Compute TT-DR crest factor approximation from sampled `(block_peak_linear, block_rms_linear)` pairs.
pub fn compute_dynamic_range_dr(block_stats: &[(f64, f64)]) -> Option<u8> {
    let mut peaks: Vec<f64> = Vec::new();
    let mut rms_vals: Vec<f64> = Vec::new();

    for &(peak, rms) in block_stats {
        if peak.is_finite() && rms.is_finite() && peak > 1e-6 && rms > 0.0 {
            peaks.push(peak);
            rms_vals.push(rms);
        }
    }

    if peaks.is_empty() {
        return None;
    }

    peaks.sort_unstable_by(|a, b| b.total_cmp(a));
    rms_vals.sort_unstable_by(|a, b| b.total_cmp(a));

    let second_highest_peak = if peaks.len() >= 2 { peaks[1] } else { peaks[0] };
    let second_highest_peak_dbfs = 20.0 * second_highest_peak.max(MIN_LINEAR_AMPLITUDE).log10();

    let top_count = ((rms_vals.len() as f64) * 0.20)
        .ceil()
        .clamp(1.0, rms_vals.len() as f64) as usize;
    let top_rms_sq_mean = rms_vals[..top_count]
        .iter()
        .map(|&r| r * r)
        .sum::<f64>()
        / (top_count as f64);
    let top_20pct_block_rms_dbfs =
        20.0 * top_rms_sq_mean.sqrt().max(MIN_LINEAR_AMPLITUDE).log10();

    let dr = (top_20pct_block_rms_dbfs - second_highest_peak_dbfs)
        .abs()
        .round()
        .clamp(1.0, 24.0) as u8;
    Some(dr)
}

fn accumulate_pcm_block(bytes: &[u8], encoding: PcmSampleEncoding, telemetry: &mut PcmTelemetry) {
    let bps = encoding.bytes_per_sample();
    if bps == 0 || bytes.len() < bps {
        return;
    }
    let aligned_len = (bytes.len() / bps) * bps;
    let data = &bytes[..aligned_len];

    let mut block_max_abs = 0.0_f64;
    let mut block_sum_sq = 0.0_f64;
    let mut block_count = 0u64;
    let mut block_clipped = 0u64;
    let mut block_or_mask = 0u32;

    let mut push_sample = |sample: f64| {
        let s = if sample.is_finite() { sample } else { 0.0 };
        let a = s.abs();
        if a > block_max_abs {
            block_max_abs = a;
        }
        if a >= CLIPPING_THRESHOLD {
            block_clipped += 1;
        }
        block_sum_sq += s * s;
        block_count += 1;
    };

    match encoding {
        PcmSampleEncoding::Unsigned8 => {
            for &b in data {
                let signed = (b as i32) - 128;
                block_or_mask |= (signed as u32) & 0xFF;
                push_sample((signed as f64) / 128.0);
            }
        }
        PcmSampleEncoding::Signed8 => {
            for &b in data {
                let signed = b as i8 as i32;
                block_or_mask |= (signed as u32) & 0xFF;
                push_sample((signed as f64) / 128.0);
            }
        }
        PcmSampleEncoding::Signed16Le => {
            for chunk in data.chunks_exact(2) {
                let signed = i16::from_le_bytes([chunk[0], chunk[1]]);
                block_or_mask |= (signed as u16) as u32;
                push_sample((signed as f64) / 32_768.0);
            }
        }
        PcmSampleEncoding::Signed16Be => {
            for chunk in data.chunks_exact(2) {
                let signed = i16::from_be_bytes([chunk[0], chunk[1]]);
                block_or_mask |= (signed as u16) as u32;
                push_sample((signed as f64) / 32_768.0);
            }
        }
        PcmSampleEncoding::Signed24Le => {
            for chunk in data.chunks_exact(3) {
                let raw24 =
                    (chunk[0] as u32) | ((chunk[1] as u32) << 8) | ((chunk[2] as u32) << 16);
                let signed = ((raw24 << 8) as i32) >> 8;
                block_or_mask |= raw24;
                push_sample((signed as f64) / 8_388_608.0);
            }
        }
        PcmSampleEncoding::Signed24Be => {
            for chunk in data.chunks_exact(3) {
                let raw24 =
                    ((chunk[0] as u32) << 16) | ((chunk[1] as u32) << 8) | (chunk[2] as u32);
                let signed = ((raw24 << 8) as i32) >> 8;
                block_or_mask |= raw24;
                push_sample((signed as f64) / 8_388_608.0);
            }
        }
        PcmSampleEncoding::Signed32Le => {
            for chunk in data.chunks_exact(4) {
                let signed = i32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
                block_or_mask |= signed as u32;
                push_sample((signed as f64) / 2_147_483_648.0);
            }
        }
        PcmSampleEncoding::Signed32Be => {
            for chunk in data.chunks_exact(4) {
                let signed = i32::from_be_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
                block_or_mask |= signed as u32;
                push_sample((signed as f64) / 2_147_483_648.0);
            }
        }
        PcmSampleEncoding::Float32Le => {
            for chunk in data.chunks_exact(4) {
                let v = f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]) as f64;
                push_sample(v);
            }
        }
        PcmSampleEncoding::Float32Be => {
            for chunk in data.chunks_exact(4) {
                let v = f32::from_be_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]) as f64;
                push_sample(v);
            }
        }
        PcmSampleEncoding::Float64Le => {
            for chunk in data.chunks_exact(8) {
                let v = f64::from_le_bytes([
                    chunk[0], chunk[1], chunk[2], chunk[3], chunk[4], chunk[5], chunk[6], chunk[7],
                ]);
                push_sample(v);
            }
        }
        PcmSampleEncoding::Float64Be => {
            for chunk in data.chunks_exact(8) {
                let v = f64::from_be_bytes([
                    chunk[0], chunk[1], chunk[2], chunk[3], chunk[4], chunk[5], chunk[6], chunk[7],
                ]);
                push_sample(v);
            }
        }
    }

    telemetry.or_mask |= block_or_mask;
    if block_max_abs > telemetry.global_max_abs {
        telemetry.global_max_abs = block_max_abs;
    }
    telemetry.global_sum_sq += block_sum_sq;
    telemetry.total_samples += block_count;
    telemetry.clipped_samples += block_clipped;

    if block_count > 0 {
        let block_rms = (block_sum_sq / (block_count as f64)).sqrt();
        telemetry.block_stats.push((block_max_abs, block_rms));
    }
}

fn sample_pcm_telemetry(
    file: &mut File,
    data_offset: u64,
    data_size: u64,
    frame_align: u64,
    encoding: PcmSampleEncoding,
) -> AppResult<PcmTelemetry> {
    let mut telemetry = PcmTelemetry::default();
    let bps = encoding.bytes_per_sample() as u64;
    let align = frame_align.max(bps).max(1);
    let aligned_total = (data_size / align) * align;
    if aligned_total < bps {
        return Ok(telemetry);
    }

    if aligned_total <= FULL_SCAN_THRESHOLD_BYTES {
        let total_frames = aligned_total / align;
        let num_blocks = (total_frames as usize).clamp(1, MAX_SAMPLE_WINDOWS);
        let mut raw_all = vec![0u8; aligned_total as usize];
        let got = read_window_bytes(file, data_offset, &mut raw_all)?;
        let valid_len = (got / (align as usize)) * (align as usize);
        let valid = &raw_all[..valid_len];
        let valid_frames = valid_len / (align as usize);

        if valid_frames == 0 {
            return Ok(telemetry);
        }

        let actual_blocks = num_blocks.min(valid_frames).max(1);
        for i in 0..actual_blocks {
            let start_frame = (i * valid_frames) / actual_blocks;
            let end_frame = ((i + 1) * valid_frames) / actual_blocks;
            if end_frame <= start_frame {
                continue;
            }
            let start_byte = start_frame * (align as usize);
            let end_byte = end_frame * (align as usize);
            accumulate_pcm_block(&valid[start_byte..end_byte], encoding, &mut telemetry);
        }
        return Ok(telemetry);
    }

    let window_aligned = ((SAMPLE_WINDOW_BYTES as u64 / align).max(1) * align) as usize;
    let mut buf = vec![0u8; window_aligned];
    let windows = MAX_SAMPLE_WINDOWS;

    for i in 0..windows {
        let seg_start = (i as u128 * aligned_total as u128 / windows as u128) as u64;
        let seg_end = ((i + 1) as u128 * aligned_total as u128 / windows as u128) as u64;
        let seg_len = seg_end.saturating_sub(seg_start);

        let centered = if seg_len > window_aligned as u64 {
            seg_start + (seg_len - window_aligned as u64) / 2
        } else {
            seg_start
        };

        let mut rel_offset = (centered / align) * align;
        if rel_offset >= aligned_total {
            rel_offset = aligned_total.saturating_sub(align);
        }
        let max_avail = aligned_total.saturating_sub(rel_offset) as usize;
        let to_read = (window_aligned.min(max_avail) / (align as usize)) * (align as usize);
        if to_read < bps as usize {
            continue;
        }

        let got = read_window_bytes(file, data_offset + rel_offset, &mut buf[..to_read])?;
        let valid_len = (got / (align as usize)) * (align as usize);
        if valid_len >= bps as usize {
            accumulate_pcm_block(&buf[..valid_len], encoding, &mut telemetry);
        }
    }

    Ok(telemetry)
}

fn classify_pcm_bit_depth(
    encoding: PcmSampleEncoding,
    or_mask: u32,
) -> (u16, &'static str, &'static str) {
    let container_bits = encoding.container_bit_depth();
    if encoding.is_float() {
        return match container_bits {
            64 => (64, "trueMaster", "64-bit 浮点无损音频"),
            _ => (32, "trueMaster", "32-bit 浮点无损音频"),
        };
    }

    match container_bits {
        24 => {
            if (or_mask & 0xFF) == 0 && or_mask != 0 {
                (16, "paddedContainer", "24-bit 容器（有效位深 16-bit）")
            } else if (or_mask & 0x0F) == 0 && or_mask != 0 {
                (20, "trueMaster", "20-bit 无损音源（24-bit 容器）")
            } else {
                (24, "trueMaster", "24-bit 原生无损音源")
            }
        }
        32 => {
            if (or_mask & 0xFFFF) == 0 && or_mask != 0 {
                (16, "paddedContainer", "32-bit 容器（有效位深 16-bit）")
            } else if (or_mask & 0x0FFF) == 0 && or_mask != 0 {
                (20, "paddedContainer", "32-bit 容器（有效位深 20-bit）")
            } else if (or_mask & 0xFF) == 0 && or_mask != 0 {
                (24, "paddedContainer", "32-bit 容器（有效位深 24-bit）")
            } else {
                (32, "trueMaster", "32-bit 原生无损音源")
            }
        }
        16 => (16, "standardLossless", "16-bit 标准无损"),
        8 => (8, "standardLossless", "8-bit 无损 PCM"),
        other => (other, "standardLossless", "标准无损 PCM"),
    }
}

fn build_corrupted_report(
    file_path: String,
    format: impl Into<String>,
    detail: impl Into<String>,
) -> MasterPurityReport {
    MasterPurityReport {
        file_path,
        format: format.into(),
        container_bit_depth: 0,
        effective_bit_depth: 0,
        purity_verdict: "corrupted".to_string(),
        purity_label: "文件损坏或结构不完整".to_string(),
        sample_rate: 0,
        channels: 0,
        total_frames: 0,
        dynamic_range_dr: None,
        peak_dbfs: None,
        rms_dbfs: None,
        clipped_samples: 0,
        integrity_ok: false,
        integrity_detail: detail.into(),
        ultrasonic_spectrum: None,
    }
}

fn sanitize_subrange(
    start_secs: Option<f64>,
    end_secs: Option<f64>,
) -> (Option<f64>, Option<f64>, bool) {
    let start_opt = start_secs.filter(|s| s.is_finite() && *s > 0.0);
    let end_opt = end_secs
        .filter(|e| e.is_finite() && *e > 0.0)
        .filter(|&e| start_opt.map_or(true, |s| e > s));
    let has_subrange = start_opt.is_some() || end_opt.is_some();
    (start_opt, end_opt, has_subrange)
}

fn slice_pcm_subrange(
    data_offset: u64,
    data_bytes: u64,
    sample_rate: u32,
    frame_align: u64,
    start_opt: Option<f64>,
    end_opt: Option<f64>,
) -> (u64, u64, u64) {
    let align = frame_align.max(1);
    let total_frames = data_bytes / align;
    if (start_opt.is_none() && end_opt.is_none()) || sample_rate == 0 || total_frames == 0 {
        return (data_offset, data_bytes, total_frames);
    }
    let start_frame = start_opt
        .map(|s| {
            ((s.max(0.0) * (sample_rate as f64)).round() as u64)
                .min(total_frames.saturating_sub(1))
        })
        .unwrap_or(0);
    let mut end_frame = end_opt
        .map(|e| ((e.max(0.0) * (sample_rate as f64)).round() as u64).min(total_frames))
        .unwrap_or(total_frames);
    if end_frame <= start_frame {
        end_frame = total_frames.max(start_frame.saturating_add(1));
    }
    let sub_frames = end_frame.saturating_sub(start_frame);
    let sub_offset = data_offset.saturating_add(start_frame.saturating_mul(align));
    let sub_bytes = sub_frames
        .saturating_mul(align)
        .min(data_bytes.saturating_sub(start_frame.saturating_mul(align)));
    if sub_bytes == 0 {
        (data_offset, data_bytes, total_frames)
    } else {
        (sub_offset, sub_bytes, sub_bytes / align)
    }
}

fn decode_pcm_sample_norm(encoding: PcmSampleEncoding, bytes: &[u8]) -> f64 {
    let v = match encoding {
        PcmSampleEncoding::Unsigned8 => ((bytes[0] as i32) - 128) as f64 / 128.0,
        PcmSampleEncoding::Signed8 => (bytes[0] as i8 as i32) as f64 / 128.0,
        PcmSampleEncoding::Signed16Le => {
            (i16::from_le_bytes([bytes[0], bytes[1]]) as f64) / 32_768.0
        }
        PcmSampleEncoding::Signed16Be => {
            (i16::from_be_bytes([bytes[0], bytes[1]]) as f64) / 32_768.0
        }
        PcmSampleEncoding::Signed24Le => {
            let raw24 =
                (bytes[0] as u32) | ((bytes[1] as u32) << 8) | ((bytes[2] as u32) << 16);
            let signed = ((raw24 << 8) as i32) >> 8;
            (signed as f64) / 8_388_608.0
        }
        PcmSampleEncoding::Signed24Be => {
            let raw24 =
                ((bytes[0] as u32) << 16) | ((bytes[1] as u32) << 8) | (bytes[2] as u32);
            let signed = ((raw24 << 8) as i32) >> 8;
            (signed as f64) / 8_388_608.0
        }
        PcmSampleEncoding::Signed32Le => {
            (i32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as f64) / 2_147_483_648.0
        }
        PcmSampleEncoding::Signed32Be => {
            (i32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as f64) / 2_147_483_648.0
        }
        PcmSampleEncoding::Float32Le => {
            f32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as f64
        }
        PcmSampleEncoding::Float32Be => {
            f32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as f64
        }
        PcmSampleEncoding::Float64Le => f64::from_le_bytes([
            bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
        ]),
        PcmSampleEncoding::Float64Be => f64::from_be_bytes([
            bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
        ]),
    };
    if v.is_finite() {
        v.clamp(-1.0, 1.0)
    } else {
        0.0
    }
}

fn extract_pcm_subrange_spectrum(
    file: &mut File,
    sub_offset: u64,
    sub_bytes: u64,
    channels: u16,
    frame_align: u64,
    sample_rate: u32,
    encoding: PcmSampleEncoding,
) -> Option<UltrasonicSpectrumReport> {
    let ch = channels as usize;
    let bps = encoding.bytes_per_sample();
    let min_stride = ch.saturating_mul(bps);
    let stride = frame_align as usize;
    if ch == 0
        || ch > MAX_FORENSIC_CHANNELS
        || bps == 0
        || stride < min_stride
        || stride > min_stride.saturating_mul(4).max(256)
        || sample_rate == 0
    {
        return None;
    }

    let total_frames = sub_bytes / frame_align;
    if total_frames == 0 {
        return None;
    }

    let downmix_chunk = |raw: &[u8]| -> Vec<f64> {
        let frames = raw.len() / stride;
        let inv_ch = 1.0 / (ch as f64);
        let mut mono = Vec::with_capacity(frames);
        for f in 0..frames {
            let base = f * stride;
            let mut sum = 0.0_f64;
            for c in 0..ch {
                let off = base + c * bps;
                sum += decode_pcm_sample_norm(encoding, &raw[off..off + bps]);
            }
            mono.push((sum * inv_ch).clamp(-1.0, 1.0));
        }
        mono
    };

    let mut windows: Vec<Vec<f64>> = Vec::with_capacity(SUBRANGE_FFT_WINDOWS);
    let full_limit = (SUBRANGE_FFT_WINDOWS * SUBRANGE_FFT_WINDOW_FRAMES) as u64;

    if total_frames <= full_limit {
        let byte_len = (total_frames as usize).saturating_mul(stride);
        let mut buf = vec![0u8; byte_len];
        let got = read_window_bytes(file, sub_offset, &mut buf).ok()?;
        let mono = downmix_chunk(&buf[..got]);
        if !mono.is_empty() {
            windows.push(mono);
        }
    } else {
        let mut buf = vec![0u8; SUBRANGE_FFT_WINDOW_FRAMES.saturating_mul(stride)];
        for i in 0..SUBRANGE_FFT_WINDOWS {
            let seg_start =
                (i as u128 * total_frames as u128 / SUBRANGE_FFT_WINDOWS as u128) as u64;
            let seg_end =
                ((i + 1) as u128 * total_frames as u128 / SUBRANGE_FFT_WINDOWS as u128) as u64;
            let seg_len = seg_end.saturating_sub(seg_start);
            let start_frame = seg_start
                .saturating_add(seg_len.saturating_sub(SUBRANGE_FFT_WINDOW_FRAMES as u64) / 2);
            let avail_frames = total_frames.saturating_sub(start_frame);
            let read_frames = (SUBRANGE_FFT_WINDOW_FRAMES as u64).min(avail_frames) as usize;
            if read_frames == 0 {
                continue;
            }
            let off = sub_offset.saturating_add(start_frame.saturating_mul(frame_align));
            let byte_len = read_frames.saturating_mul(stride);
            let got = read_window_bytes(file, off, &mut buf[..byte_len]).ok()?;
            let mono = downmix_chunk(&buf[..got]);
            if !mono.is_empty() {
                windows.push(mono);
            }
        }
    }

    if windows.is_empty() {
        return None;
    }
    let refs: Vec<&[f64]> = windows.iter().map(|w| w.as_slice()).collect();
    Some(spectrum_fft::analyze_pcm_windows_spectrum(&refs, sample_rate))
}

// ============================================================================
// 1. RIFF / RF64 WAV Inspector
// ============================================================================

fn inspect_wav(
    file: &mut File,
    file_size: u64,
    file_path: String,
    start_opt: Option<f64>,
    end_opt: Option<f64>,
) -> AppResult<MasterPurityReport> {
    let mut riff_hdr = [0u8; 12];
    if read_window_bytes(file, 0, &mut riff_hdr)? < 12 {
        return Ok(build_corrupted_report(
            file_path,
            "WAV",
            "WAV 文件头不足 12 字节",
        ));
    }

    let is_rf64 = &riff_hdr[0..4] == b"RF64";
    let riff_declared_size =
        u32::from_le_bytes([riff_hdr[4], riff_hdr[5], riff_hdr[6], riff_hdr[7]]);

    let mut offset: u64 = 12;
    let mut rf64_riff_size: Option<u64> = None;
    let mut rf64_data_size: Option<u64> = None;
    let mut fmt_parsed: Option<(PcmSampleEncoding, u16, u32, u16)> = None;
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
                rf64_riff_size = Some(u64::from_le_bytes([
                    ds64[0], ds64[1], ds64[2], ds64[3], ds64[4], ds64[5], ds64[6], ds64[7],
                ]));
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
                    (Some(1), 8) => Some(PcmSampleEncoding::Unsigned8),
                    (Some(1), 16) => Some(PcmSampleEncoding::Signed16Le),
                    (Some(1), 24) => Some(PcmSampleEncoding::Signed24Le),
                    (Some(1), 32) => Some(PcmSampleEncoding::Signed32Le),
                    (Some(3), 32) => Some(PcmSampleEncoding::Float32Le),
                    (Some(3), 64) => Some(PcmSampleEncoding::Float64Le),
                    _ => None,
                };

                if let Some(enc) = encoding {
                    if channels > 0 && sample_rate > 0 {
                        fmt_parsed = Some((enc, channels, sample_rate, block_align));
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

        if fmt_parsed.is_some() && data_chunk.is_some() {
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

    let Some((encoding, channels, sample_rate, block_align)) = fmt_parsed else {
        return Ok(build_corrupted_report(
            file_path,
            "WAV",
            "WAV 缺少有效的 fmt 区块或使用不受支持的压缩编码",
        ));
    };

    let Some((data_offset, declared_data_size)) = data_chunk else {
        return Ok(build_corrupted_report(
            file_path,
            "WAV",
            "WAV 缺少 data 音频数据区块",
        ));
    };

    let bps = encoding.bytes_per_sample() as u64;
    let frame_align = if block_align > 0 {
        block_align as u64
    } else {
        (channels as u64).saturating_mul(bps)
    }
    .max(bps);

    let avail_data = file_size.saturating_sub(data_offset);
    let data_truncated = declared_data_size > avail_data;
    let header_truncated = if is_rf64 {
        rf64_riff_size
            .map(|sz| sz.saturating_add(8) > file_size.saturating_add(1))
            .unwrap_or(false)
    } else {
        riff_declared_size != u32::MAX
            && (riff_declared_size as u64).saturating_add(8) > file_size.saturating_add(1)
    };

    let actual_data = declared_data_size.min(avail_data);
    let disc_total_frames = actual_data / frame_align;
    let container_bit_depth = encoding.container_bit_depth();

    if declared_data_size == 0 || disc_total_frames == 0 {
        return Ok(MasterPurityReport {
            file_path,
            format: "WAV".to_string(),
            container_bit_depth,
            effective_bit_depth: 0,
            purity_verdict: "corrupted".to_string(),
            purity_label: "WAV 音频数据为空或已损坏".to_string(),
            sample_rate,
            channels,
            total_frames: 0,
            dynamic_range_dr: None,
            peak_dbfs: None,
            rms_dbfs: None,
            clipped_samples: 0,
            integrity_ok: false,
            integrity_detail: "WAV data 区块不包含完整音频帧".to_string(),
            ultrasonic_spectrum: None,
        });
    }

    let has_subrange = start_opt.is_some() || end_opt.is_some();
    let (sub_offset, sub_bytes, total_frames) = slice_pcm_subrange(
        data_offset,
        actual_data,
        sample_rate,
        frame_align,
        start_opt,
        end_opt,
    );

    let telemetry = sample_pcm_telemetry(file, sub_offset, sub_bytes, frame_align, encoding)?;
    let (effective_bit_depth, base_verdict, base_label) =
        classify_pcm_bit_depth(encoding, telemetry.or_mask);

    let peak_dbfs = if telemetry.total_samples > 0 {
        Some(linear_to_dbfs(telemetry.global_max_abs))
    } else {
        None
    };
    let rms_dbfs = if telemetry.total_samples > 0 {
        let rms = (telemetry.global_sum_sq / (telemetry.total_samples as f64)).sqrt();
        Some(linear_to_dbfs(rms))
    } else {
        None
    };
    let dynamic_range_dr = compute_dynamic_range_dr(&telemetry.block_stats);

    let integrity_ok = !data_truncated && !header_truncated;
    let (purity_verdict, purity_label, integrity_detail) = if integrity_ok {
        let kind = if is_rf64 { "RF64 WAV" } else { "RIFF WAV" };
        let detail = if has_subrange {
            format!("{kind} 头与 CUE 分轨区间完整（区间 {sub_bytes} 字节 / {total_frames} 帧）")
        } else {
            format!("{kind} 头与 data 区块完整（{actual_data} 字节）")
        };
        (
            base_verdict.to_string(),
            base_label.to_string(),
            detail,
        )
    } else if data_truncated {
        (
            "corrupted".to_string(),
            "音频数据截断（文件不完整）".to_string(),
            format!(
                "WAV data 区块截断（声明 {declared_data_size} 字节，实存 {avail_data} 字节）"
            ),
        )
    } else {
        (
            "corrupted".to_string(),
            "容器长度声明不匹配（文件可能截断）".to_string(),
            format!("WAV RIFF 容器头声明长度超过实际文件大小（实存 {file_size} 字节）"),
        )
    };

    let ultrasonic_spectrum = if integrity_ok && has_subrange {
        extract_pcm_subrange_spectrum(
            file,
            sub_offset,
            sub_bytes,
            channels,
            frame_align,
            sample_rate,
            encoding,
        )
    } else {
        None
    };

    Ok(MasterPurityReport {
        file_path,
        format: "WAV".to_string(),
        container_bit_depth,
        effective_bit_depth,
        purity_verdict,
        purity_label,
        sample_rate,
        channels,
        total_frames,
        dynamic_range_dr,
        peak_dbfs,
        rms_dbfs,
        clipped_samples: telemetry.clipped_samples,
        integrity_ok,
        integrity_detail,
        ultrasonic_spectrum,
    })
}

// ============================================================================
// 2. AIFF / AIFC Inspector
// ============================================================================

fn inspect_aiff(
    file: &mut File,
    file_size: u64,
    file_path: String,
    start_opt: Option<f64>,
    end_opt: Option<f64>,
) -> AppResult<MasterPurityReport> {
    let mut form_hdr = [0u8; 12];
    if read_window_bytes(file, 0, &mut form_hdr)? < 12 {
        return Ok(build_corrupted_report(
            file_path,
            "AIFF",
            "AIFF 文件头不足 12 字节",
        ));
    }

    let form_declared_size =
        u32::from_be_bytes([form_hdr[4], form_hdr[5], form_hdr[6], form_hdr[7]]) as u64;
    let is_aifc = &form_hdr[8..12] == b"AIFC";
    let format_label = if is_aifc { "AIFC" } else { "AIFF" };

    let mut offset: u64 = 12;
    let mut comm_info: Option<(PcmSampleEncoding, u16, u32, u64)> = None;
    let mut unsupported_aifc_codec: Option<(String, u16, u16, u32, u64)> = None;
    let mut ssnd_info: Option<(u64, u64, u64)> = None;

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
                let sample_rate = if sr_f64.is_finite() && sr_f64 > 0.0 {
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
                        (b"NONE" | b"twos", 8) => Some(PcmSampleEncoding::Signed8),
                        (b"NONE" | b"twos", 16) => Some(PcmSampleEncoding::Signed16Be),
                        (b"NONE" | b"twos", 24) => Some(PcmSampleEncoding::Signed24Be),
                        (b"NONE" | b"twos", 32) => Some(PcmSampleEncoding::Signed32Be),
                        (b"sowt", 16) => Some(PcmSampleEncoding::Signed16Le),
                        (b"sowt", 24) => Some(PcmSampleEncoding::Signed24Le),
                        (b"sowt", 32) => Some(PcmSampleEncoding::Signed32Le),
                        (b"fl32" | b"FL32", _) => Some(PcmSampleEncoding::Float32Be),
                        (b"fl64" | b"FL64", _) => Some(PcmSampleEncoding::Float64Be),
                        _ => None,
                    };
                    if let Some(enc) = encoding {
                        comm_info = Some((enc, channels, sample_rate, num_sample_frames));
                    } else {
                        let codec_str = String::from_utf8_lossy(&comp_type).trim().to_string();
                        unsupported_aifc_codec =
                            Some((codec_str, sample_size, channels, sample_rate, num_sample_frames));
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
                let ssnd_end = payload_offset.saturating_add(chunk_size);
                ssnd_info = Some((audio_offset, declared_audio, ssnd_end));
            }
        }

        if (comm_info.is_some() || unsupported_aifc_codec.is_some()) && ssnd_info.is_some() {
            break;
        }

        let padded = chunk_size.saturating_add(chunk_size & 1);
        let next_offset = payload_offset.saturating_add(padded);
        if next_offset <= offset || next_offset >= file_size {
            break;
        }
        offset = next_offset;
    }

    if let Some((codec_name, sample_size, channels, sample_rate, num_frames)) =
        unsupported_aifc_codec
    {
        let intact = ssnd_info
            .map(|(_, _, end)| end <= file_size)
            .unwrap_or(false)
            && form_declared_size.saturating_add(8) <= file_size.saturating_add(1);
        let is_lossy = matches!(
            codec_name.to_ascii_lowercase().as_str(),
            "alaw" | "ulaw" | "ima4" | "mac3" | "mac6" | "qclp"
        );
        return Ok(MasterPurityReport {
            file_path,
            format: format_label.to_string(),
            container_bit_depth: sample_size,
            effective_bit_depth: sample_size,
            purity_verdict: if !intact {
                "corrupted".to_string()
            } else if is_lossy {
                "lossy".to_string()
            } else if sample_size >= 24 {
                "trueMaster".to_string()
            } else {
                "standardLossless".to_string()
            },
            purity_label: if !intact {
                "AIFC 数据区块截断".to_string()
            } else if is_lossy {
                "有损压缩音频".to_string()
            } else {
                format!("{sample_size}-bit AIFC ({codec_name})")
            },
            sample_rate,
            channels,
            total_frames: num_frames,
            dynamic_range_dr: None,
            peak_dbfs: None,
            rms_dbfs: None,
            clipped_samples: 0,
            integrity_ok: intact,
            integrity_detail: format!("AIFC 压缩编码 '{codec_name}' 头部检测完成"),
            ultrasonic_spectrum: None,
        });
    }

    let Some((encoding, channels, sample_rate, num_sample_frames)) = comm_info else {
        return Ok(build_corrupted_report(
            file_path,
            format_label,
            "AIFF 缺少有效的 COMM 区块",
        ));
    };

    let Some((audio_offset, declared_ssnd_audio, ssnd_chunk_end)) = ssnd_info else {
        return Ok(build_corrupted_report(
            file_path,
            format_label,
            "AIFF 缺少 SSND 音频数据区块",
        ));
    };

    let bps = encoding.bytes_per_sample() as u64;
    let frame_align = (channels as u64).saturating_mul(bps).max(bps);
    let expected_pcm_bytes = num_sample_frames.saturating_mul(frame_align);
    let avail_audio = file_size.saturating_sub(audio_offset);

    let ssnd_truncated = ssnd_chunk_end > file_size
        || declared_ssnd_audio > avail_audio
        || expected_pcm_bytes > avail_audio;
    let form_truncated = form_declared_size.saturating_add(8) > file_size.saturating_add(1);

    let target_pcm_bytes = if expected_pcm_bytes > 0 {
        expected_pcm_bytes.min(declared_ssnd_audio).min(avail_audio)
    } else {
        declared_ssnd_audio.min(avail_audio)
    };
    let actual_frames = target_pcm_bytes / frame_align;
    let container_bit_depth = encoding.container_bit_depth();

    if actual_frames == 0 {
        return Ok(MasterPurityReport {
            file_path,
            format: format_label.to_string(),
            container_bit_depth,
            effective_bit_depth: 0,
            purity_verdict: "corrupted".to_string(),
            purity_label: "AIFF 音频数据为空或已损坏".to_string(),
            sample_rate,
            channels,
            total_frames: 0,
            dynamic_range_dr: None,
            peak_dbfs: None,
            rms_dbfs: None,
            clipped_samples: 0,
            integrity_ok: false,
            integrity_detail: "AIFF SSND 区块不包含完整音频帧".to_string(),
            ultrasonic_spectrum: None,
        });
    }

    let has_subrange = start_opt.is_some() || end_opt.is_some();
    let (sub_offset, sub_bytes, sub_frames) = slice_pcm_subrange(
        audio_offset,
        target_pcm_bytes,
        sample_rate,
        frame_align,
        start_opt,
        end_opt,
    );

    let telemetry =
        sample_pcm_telemetry(file, sub_offset, sub_bytes, frame_align, encoding)?;
    let (effective_bit_depth, base_verdict, base_label) =
        classify_pcm_bit_depth(encoding, telemetry.or_mask);

    let peak_dbfs = if telemetry.total_samples > 0 {
        Some(linear_to_dbfs(telemetry.global_max_abs))
    } else {
        None
    };
    let rms_dbfs = if telemetry.total_samples > 0 {
        let rms = (telemetry.global_sum_sq / (telemetry.total_samples as f64)).sqrt();
        Some(linear_to_dbfs(rms))
    } else {
        None
    };
    let dynamic_range_dr = compute_dynamic_range_dr(&telemetry.block_stats);

    let integrity_ok = !ssnd_truncated && !form_truncated;
    let (purity_verdict, purity_label, integrity_detail) = if integrity_ok {
        let detail = if has_subrange {
            format!("{format_label} COMM 与 CUE 分轨区间完整（区间 {sub_bytes} 字节 / {sub_frames} 帧）")
        } else {
            format!("{format_label} COMM 与 SSND 区块完整（{target_pcm_bytes} 字节）")
        };
        (
            base_verdict.to_string(),
            base_label.to_string(),
            detail,
        )
    } else {
        (
            "corrupted".to_string(),
            "AIFF 音频数据截断（文件不完整）".to_string(),
            format!(
                "{format_label} SSND 区块截断（预期 {expected_pcm_bytes} 字节，实存 {avail_audio} 字节）"
            ),
        )
    };

    let ultrasonic_spectrum = if integrity_ok && has_subrange {
        extract_pcm_subrange_spectrum(
            file,
            sub_offset,
            sub_bytes,
            channels,
            frame_align,
            sample_rate,
            encoding,
        )
    } else {
        None
    };

    Ok(MasterPurityReport {
        file_path,
        format: format_label.to_string(),
        container_bit_depth,
        effective_bit_depth,
        purity_verdict,
        purity_label,
        sample_rate,
        channels,
        total_frames: if has_subrange {
            sub_frames
        } else if num_sample_frames > 0 && integrity_ok {
            num_sample_frames
        } else {
            actual_frames
        },
        dynamic_range_dr,
        peak_dbfs,
        rms_dbfs,
        clipped_samples: telemetry.clipped_samples,
        integrity_ok,
        integrity_detail,
        ultrasonic_spectrum,
    })
}

// ============================================================================
// 3. FLAC Binary Metadata + Frame Integrity Inspector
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

#[derive(Debug, Clone, Copy)]
struct FlacStreamInfo {
    min_frame_size: u32,
    sample_rate: u32,
    channels: u16,
    bits_per_sample: u16,
    total_samples: u64,
    has_md5: bool,
}

#[derive(Debug, Clone, Copy)]
struct FlacParsedFrameHeader {
    header_len: usize,
    is_non_constant_subframe: bool,
    wasted_bits_per_sample: Option<u16>,
}

fn decode_flac_utf8_len(slice: &[u8]) -> Option<usize> {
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
    } else if first == 0xFE {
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

fn parse_flac_subframe0_wasted_bits(after_crc8: &[u8], max_bits: u16) -> Option<(bool, Option<u16>)> {
    let first = *after_crc8.first()?;
    if (first & 0x80) != 0 {
        return None;
    }
    let sf_type = (first >> 1) & 0x3F;
    let valid_type = sf_type == 0
        || sf_type == 1
        || (8..=12).contains(&sf_type)
        || (32..=63).contains(&sf_type);
    if !valid_type {
        return None;
    }

    let is_non_constant = sf_type != 0;
    let has_wasted_flag = (first & 0x01) != 0;
    if !has_wasted_flag {
        return Some((is_non_constant, Some(0)));
    }

    let mut zeros: u16 = 0;
    for &b in after_crc8.iter().skip(1).take(4) {
        for bit_idx in (0..8).rev() {
            if ((b >> bit_idx) & 1) == 1 {
                let wasted = zeros + 1;
                if wasted < max_bits {
                    return Some((is_non_constant, Some(wasted)));
                } else {
                    return None;
                }
            }
            zeros += 1;
            if zeros >= max_bits {
                return None;
            }
        }
    }
    Some((is_non_constant, None))
}

fn parse_flac_frame_header_at(
    buf: &[u8],
    pos: usize,
    info: FlacStreamInfo,
) -> Option<FlacParsedFrameHeader> {
    if pos + 6 > buf.len() {
        return None;
    }
    let slice = &buf[pos..];

    if slice[0] != 0xFF || (slice[1] & 0xFE) != 0xF8 {
        return None;
    }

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

    let frame_channels: u16 = if ch_assign <= 7 {
        (ch_assign as u16) + 1
    } else {
        2
    };
    if frame_channels != info.channels {
        return None;
    }

    let frame_bits: Option<u16> = match ss_code {
        0 => Some(info.bits_per_sample),
        1 => Some(8),
        2 => Some(12),
        4 => Some(16),
        5 => Some(20),
        6 => Some(24),
        7 => Some(32),
        _ => None,
    };
    if frame_bits != Some(info.bits_per_sample) {
        return None;
    }

    let fixed_sr: Option<u32> = match sr_code {
        1 => Some(88_200),
        2 => Some(176_400),
        3 => Some(192_000),
        4 => Some(8_000),
        5 => Some(16_000),
        6 => Some(22_050),
        7 => Some(24_000),
        8 => Some(32_000),
        9 => Some(44_100),
        10 => Some(48_000),
        11 => Some(96_000),
        _ => None,
    };
    if let Some(sr) = fixed_sr {
        if sr != info.sample_rate {
            return None;
        }
    }

    let utf8_len = decode_flac_utf8_len(&slice[4..])?;
    let mut cursor = 4 + utf8_len;

    match bs_code {
        6 => cursor += 1,
        7 => cursor += 2,
        _ => {}
    }

    match sr_code {
        12 => {
            if cursor >= slice.len() {
                return None;
            }
            let khz_sr = (slice[cursor] as u32) * 1000;
            if khz_sr != info.sample_rate {
                return None;
            }
            cursor += 1;
        }
        13 => {
            if cursor + 2 > slice.len() {
                return None;
            }
            let hz_sr = u16::from_be_bytes([slice[cursor], slice[cursor + 1]]) as u32;
            if hz_sr != info.sample_rate {
                return None;
            }
            cursor += 2;
        }
        14 => {
            if cursor + 2 > slice.len() {
                return None;
            }
            let tens_sr = (u16::from_be_bytes([slice[cursor], slice[cursor + 1]]) as u32) * 10;
            if tens_sr != info.sample_rate {
                return None;
            }
            cursor += 2;
        }
        _ => {}
    }

    if cursor >= slice.len() {
        return None;
    }
    let expected_crc = slice[cursor];
    let actual_crc = flac_crc8(&slice[..cursor]);
    if actual_crc != expected_crc {
        return None;
    }

    let header_len = cursor + 1;
    let (is_non_constant_subframe, wasted_bits_per_sample) = if header_len < slice.len() {
        match parse_flac_subframe0_wasted_bits(&slice[header_len..], info.bits_per_sample) {
            Some((non_const, wasted)) => (non_const, wasted),
            None => return None,
        }
    } else {
        (false, None)
    };

    Some(FlacParsedFrameHeader {
        header_len,
        is_non_constant_subframe,
        wasted_bits_per_sample,
    })
}

fn scan_flac_window(
    buf: &[u8],
    info: FlacStreamInfo,
    min_wasted_bits: &mut Option<u16>,
    active_subframes_seen: &mut usize,
) -> usize {
    let mut valid_frames = 0usize;
    let mut i = 0usize;
    while i + 6 <= buf.len() {
        if buf[i] == 0xFF && (buf[i + 1] & 0xFE) == 0xF8 {
            if let Some(parsed) = parse_flac_frame_header_at(buf, i, info) {
                valid_frames += 1;
                if parsed.is_non_constant_subframe {
                    if let Some(wasted) = parsed.wasted_bits_per_sample {
                        *active_subframes_seen += 1;
                        *min_wasted_bits = Some(match *min_wasted_bits {
                            Some(cur) => cur.min(wasted),
                            None => wasted,
                        });
                    }
                }
                i += parsed.header_len.max(2);
                continue;
            }
        }
        i += 1;
    }
    valid_frames
}

fn inspect_flac(
    file: &mut File,
    file_size: u64,
    flac_offset: u64,
    file_path: String,
) -> AppResult<MasterPurityReport> {
    let mut pos = flac_offset + 4;
    let mut stream_info: Option<FlacStreamInfo> = None;
    let mut reached_last_block = false;
    let mut metadata_truncated = false;

    for _ in 0..256 {
        if pos.saturating_add(4) > file_size {
            metadata_truncated = true;
            break;
        }
        let mut hdr = [0u8; 4];
        if read_window_bytes(file, pos, &mut hdr)? < 4 {
            metadata_truncated = true;
            break;
        }
        let is_last = (hdr[0] & 0x80) != 0;
        let block_type = hdr[0] & 0x7F;
        if block_type == 127 {
            metadata_truncated = true;
            break;
        }
        let block_len = ((hdr[1] as u64) << 16) | ((hdr[2] as u64) << 8) | (hdr[3] as u64);
        let data_start = pos + 4;
        let block_end = data_start.saturating_add(block_len);
        if block_end > file_size {
            metadata_truncated = true;
            break;
        }

        if block_type == 0 && block_len == 34 {
            let mut si = [0u8; 34];
            if read_window_bytes(file, data_start, &mut si)? == 34 {
                let min_frame_size =
                    ((si[4] as u32) << 16) | ((si[5] as u32) << 8) | (si[6] as u32);
                let packed = u64::from_be_bytes([
                    si[10], si[11], si[12], si[13], si[14], si[15], si[16], si[17],
                ]);
                let sample_rate = ((packed >> 44) & 0xF_FFFF) as u32;
                let channels = (((packed >> 41) & 0x7) as u16) + 1;
                let bits_per_sample = (((packed >> 36) & 0x1F) as u16) + 1;
                let total_samples = packed & 0xF_FFFF_FFFF;
                let has_md5 = si[18..34].iter().any(|&b| b != 0);

                if sample_rate > 0
                    && (4..=32).contains(&bits_per_sample)
                    && (1..=8).contains(&channels)
                {
                    stream_info = Some(FlacStreamInfo {
                        min_frame_size,
                        sample_rate,
                        channels,
                        bits_per_sample,
                        total_samples,
                        has_md5,
                    });
                }
            }
        }

        pos = block_end;
        if is_last {
            reached_last_block = true;
            break;
        }
    }

    let Some(info) = stream_info else {
        return Ok(build_corrupted_report(
            file_path,
            "FLAC",
            "FLAC STREAMINFO 元数据区块缺失或损坏",
        ));
    };

    if metadata_truncated || !reached_last_block {
        return Ok(MasterPurityReport {
            file_path,
            format: "FLAC".to_string(),
            container_bit_depth: info.bits_per_sample,
            effective_bit_depth: 0,
            purity_verdict: "corrupted".to_string(),
            purity_label: "FLAC 元数据区块截断".to_string(),
            sample_rate: info.sample_rate,
            channels: info.channels,
            total_frames: info.total_samples,
            dynamic_range_dr: None,
            peak_dbfs: None,
            rms_dbfs: None,
            clipped_samples: 0,
            integrity_ok: false,
            integrity_detail: "FLAC 元数据区块链不完整（文件可能截断）".to_string(),
            ultrasonic_spectrum: None,
        });
    }

    let audio_offset = pos;
    let audio_bytes = file_size.saturating_sub(audio_offset);
    if audio_bytes < 6
        || (info.min_frame_size > 0 && audio_bytes < info.min_frame_size as u64)
    {
        return Ok(MasterPurityReport {
            file_path,
            format: "FLAC".to_string(),
            container_bit_depth: info.bits_per_sample,
            effective_bit_depth: 0,
            purity_verdict: "corrupted".to_string(),
            purity_label: "FLAC 音频帧缺失或已截断".to_string(),
            sample_rate: info.sample_rate,
            channels: info.channels,
            total_frames: info.total_samples,
            dynamic_range_dr: None,
            peak_dbfs: None,
            rms_dbfs: None,
            clipped_samples: 0,
            integrity_ok: false,
            integrity_detail: "FLAC 未包含有效音频帧数据（文件截断或零帧）".to_string(),
            ultrasonic_spectrum: None,
        });
    }

    let mut min_wasted_bits: Option<u16> = None;
    let mut active_subframes_seen = 0usize;

    let (start_has_frame, middle_ok, end_ok, total_verified_frames) =
        if audio_bytes <= (FLAC_SCAN_WINDOW_BYTES as u64) * 3 {
            let mut buf = vec![0u8; audio_bytes as usize];
            let got = read_window_bytes(file, audio_offset, &mut buf)?;
            let valid_buf = &buf[..got];
            let start_ok = parse_flac_frame_header_at(valid_buf, 0, info).is_some();
            let frames = scan_flac_window(
                valid_buf,
                info,
                &mut min_wasted_bits,
                &mut active_subframes_seen,
            );
            (start_ok, true, true, frames)
        } else {
            let mut buf = vec![0u8; FLAC_SCAN_WINDOW_BYTES];

            let got_start = read_window_bytes(file, audio_offset, &mut buf)?;
            let start_ok = parse_flac_frame_header_at(&buf[..got_start], 0, info).is_some();
            let start_frames = scan_flac_window(
                &buf[..got_start],
                info,
                &mut min_wasted_bits,
                &mut active_subframes_seen,
            );

            let mid_off = audio_offset
                + (audio_bytes / 2).saturating_sub((FLAC_SCAN_WINDOW_BYTES / 2) as u64);
            let got_mid = read_window_bytes(file, mid_off, &mut buf)?;
            let mid_frames = scan_flac_window(
                &buf[..got_mid],
                info,
                &mut min_wasted_bits,
                &mut active_subframes_seen,
            );

            let end_off = file_size
                .saturating_sub(FLAC_SCAN_WINDOW_BYTES as u64)
                .max(audio_offset);
            let got_end = read_window_bytes(file, end_off, &mut buf)?;
            let end_frames = scan_flac_window(
                &buf[..got_end],
                info,
                &mut min_wasted_bits,
                &mut active_subframes_seen,
            );

            (
                start_ok,
                mid_frames > 0,
                end_frames > 0,
                start_frames + mid_frames + end_frames,
            )
        };

    let framing_intact = start_has_frame && total_verified_frames > 0 && middle_ok && end_ok;
    if !framing_intact {
        return Ok(MasterPurityReport {
            file_path,
            format: "FLAC".to_string(),
            container_bit_depth: info.bits_per_sample,
            effective_bit_depth: 0,
            purity_verdict: "corrupted".to_string(),
            purity_label: "FLAC 帧同步校验未通过".to_string(),
            sample_rate: info.sample_rate,
            channels: info.channels,
            total_frames: info.total_samples,
            dynamic_range_dr: None,
            peak_dbfs: None,
            rms_dbfs: None,
            clipped_samples: 0,
            integrity_ok: false,
            integrity_detail: if total_verified_frames == 0 {
                "FLAC 未检测到有效帧同步头（0xFFF8/0xFFF9 + CRC-8）".to_string()
            } else {
                "FLAC 首尾或中部帧同步断裂（文件可能损坏或截断）".to_string()
            },
            ultrasonic_spectrum: None,
        });
    }

    let detected_wasted = if active_subframes_seen > 0 {
        min_wasted_bits.unwrap_or(0)
    } else {
        0
    };
    let effective_bit_depth = info.bits_per_sample.saturating_sub(detected_wasted).max(1);

    let (purity_verdict, purity_label) = if info.bits_per_sample >= 24 && detected_wasted >= 8 {
        (
            "paddedContainer".to_string(),
            format!(
                "{}-bit FLAC 容器（有效位深 {}-bit）",
                info.bits_per_sample, effective_bit_depth
            ),
        )
    } else if info.bits_per_sample >= 24 && detected_wasted >= 4 {
        (
            "trueMaster".to_string(),
            format!(
                "{}-bit 无损音源（{}-bit FLAC 容器）",
                effective_bit_depth, info.bits_per_sample
            ),
        )
    } else if info.bits_per_sample >= 24 {
        (
            "trueMaster".to_string(),
            format!("{}-bit FLAC 原生无损音源", info.bits_per_sample),
        )
    } else {
        (
            "standardLossless".to_string(),
            format!("{}-bit 标准无损", info.bits_per_sample),
        )
    };

    let integrity_detail = if info.has_md5 {
        if detected_wasted > 0 {
            format!(
                "FLAC STREAMINFO MD5 已登记 · 帧同步完整（子帧检出 {detected_wasted} bit 补零）"
            )
        } else {
            "FLAC STREAMINFO MD5 已登记 · 帧同步完整".to_string()
        }
    } else if detected_wasted > 0 {
        format!(
            "FLAC 帧同步完整（未写入 STREAMINFO MD5 · 子帧检出 {detected_wasted} bit 补零）"
        )
    } else {
        "FLAC 帧同步完整（STREAMINFO 未写入 MD5 校验值）".to_string()
    };

    Ok(MasterPurityReport {
        file_path,
        format: "FLAC".to_string(),
        container_bit_depth: info.bits_per_sample,
        effective_bit_depth,
        purity_verdict,
        purity_label,
        sample_rate: info.sample_rate,
        channels: info.channels,
        total_frames: info.total_samples,
        dynamic_range_dr: None,
        peak_dbfs: None,
        rms_dbfs: None,
        clipped_samples: 0,
        integrity_ok: true,
        integrity_detail,
        ultrasonic_spectrum: None,
    })
}

// ============================================================================
// 4. Sony `.dsf` & Philips `.dff` DSD Inspectors
// ============================================================================

fn inspect_dsf(
    file: &mut File,
    file_size: u64,
    file_path: String,
) -> AppResult<MasterPurityReport> {
    let mut dsd_hdr = [0u8; 28];
    if read_window_bytes(file, 0, &mut dsd_hdr)? < 28 || &dsd_hdr[0..4] != b"DSD " {
        return Ok(build_corrupted_report(
            file_path,
            "DSD",
            "DSF 文件头不完整",
        ));
    }

    let dsd_chunk_size = u64::from_le_bytes([
        dsd_hdr[4], dsd_hdr[5], dsd_hdr[6], dsd_hdr[7], dsd_hdr[8], dsd_hdr[9], dsd_hdr[10],
        dsd_hdr[11],
    ]);
    let declared_total_size = u64::from_le_bytes([
        dsd_hdr[12], dsd_hdr[13], dsd_hdr[14], dsd_hdr[15], dsd_hdr[16], dsd_hdr[17], dsd_hdr[18],
        dsd_hdr[19],
    ]);
    let metadata_ptr = u64::from_le_bytes([
        dsd_hdr[20], dsd_hdr[21], dsd_hdr[22], dsd_hdr[23], dsd_hdr[24], dsd_hdr[25], dsd_hdr[26],
        dsd_hdr[27],
    ]);

    if dsd_chunk_size < 28 || dsd_chunk_size.saturating_add(52) > file_size {
        return Ok(build_corrupted_report(
            file_path,
            "DSD",
            "DSF fmt 区块位置超出文件范围",
        ));
    }

    let mut fmt = [0u8; 52];
    if read_window_bytes(file, dsd_chunk_size, &mut fmt)? < 52 || &fmt[0..4] != b"fmt " {
        return Ok(build_corrupted_report(
            file_path,
            "DSD",
            "DSF 缺少有效的 fmt 区块",
        ));
    }

    let fmt_chunk_size = u64::from_le_bytes([
        fmt[4], fmt[5], fmt[6], fmt[7], fmt[8], fmt[9], fmt[10], fmt[11],
    ]);
    let channels = u32::from_le_bytes([fmt[24], fmt[25], fmt[26], fmt[27]]);
    let sample_rate = u32::from_le_bytes([fmt[28], fmt[29], fmt[30], fmt[31]]);
    let sample_count = u64::from_le_bytes([
        fmt[36], fmt[37], fmt[38], fmt[39], fmt[40], fmt[41], fmt[42], fmt[43],
    ]);

    if fmt_chunk_size < 52 || channels == 0 || sample_rate == 0 {
        return Ok(build_corrupted_report(
            file_path,
            "DSD",
            "DSF fmt 参数无效（采样率或声道数为 0）",
        ));
    }

    let format_label = dsd_tier_label(sample_rate).to_string();
    let data_offset = dsd_chunk_size.saturating_add(fmt_chunk_size);
    let mut data_hdr = [0u8; 12];
    let has_data_hdr = data_offset.saturating_add(12) <= file_size
        && read_window_bytes(file, data_offset, &mut data_hdr)? == 12
        && &data_hdr[0..4] == b"data";

    if !has_data_hdr {
        return Ok(MasterPurityReport {
            file_path,
            format: format_label,
            container_bit_depth: 1,
            effective_bit_depth: 1,
            purity_verdict: "dsd1Bit".to_string(),
            purity_label: "原生 1-bit DSD".to_string(),
            sample_rate,
            channels: channels.min(u16::MAX as u32) as u16,
            total_frames: sample_count,
            dynamic_range_dr: None,
            peak_dbfs: None,
            rms_dbfs: None,
            clipped_samples: 0,
            integrity_ok: false,
            integrity_detail: "Sony DSF 缺少 data 数据区块头".to_string(),
            ultrasonic_spectrum: None,
        });
    }

    let data_chunk_size = u64::from_le_bytes([
        data_hdr[4], data_hdr[5], data_hdr[6], data_hdr[7], data_hdr[8], data_hdr[9],
        data_hdr[10], data_hdr[11],
    ]);
    let data_end = data_offset.saturating_add(data_chunk_size);
    let min_dsd_bytes = sample_count
        .saturating_mul(channels as u64)
        .saturating_add(7)
        / 8;
    let payload_size = data_chunk_size.saturating_sub(12);

    let size_ok = data_chunk_size >= 12
        && data_end <= file_size
        && payload_size >= min_dsd_bytes
        && (declared_total_size == 0 || declared_total_size <= file_size)
        && (metadata_ptr == 0 || metadata_ptr < file_size);

    let integrity_detail = if size_ok {
        format!("Sony DSF {format_label} 容器与 data 区块完整（{payload_size} 字节）")
    } else {
        format!("Sony DSF data 区块不完整（声明尾偏移 {data_end}，实际文件 {file_size} 字节）")
    };

    Ok(MasterPurityReport {
        file_path,
        format: format_label,
        container_bit_depth: 1,
        effective_bit_depth: 1,
        purity_verdict: "dsd1Bit".to_string(),
        purity_label: "原生 1-bit DSD".to_string(),
        sample_rate,
        channels: channels.min(u16::MAX as u32) as u16,
        total_frames: sample_count,
        dynamic_range_dr: None,
        peak_dbfs: None,
        rms_dbfs: None,
        clipped_samples: 0,
        integrity_ok: size_ok,
        integrity_detail,
        ultrasonic_spectrum: None,
    })
}

fn inspect_dff(
    file: &mut File,
    file_size: u64,
    file_path: String,
) -> AppResult<MasterPurityReport> {
    let mut top = [0u8; 16];
    if read_window_bytes(file, 0, &mut top)? < 16 || &top[0..4] != b"FRM8" || &top[12..16] != b"DSD "
    {
        return Ok(build_corrupted_report(
            file_path,
            "DSD",
            "Philips DSDIFF 文件头不完整",
        ));
    }

    let frm8_size = u64::from_be_bytes([
        top[4], top[5], top[6], top[7], top[8], top[9], top[10], top[11],
    ]);

    let mut sample_rate: u32 = 0;
    let mut channels: u16 = 0;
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
                                    channels = u16::from_be_bytes(b);
                                }
                            }
                            b"CMPR" if sub_sz >= 4 => {
                                let mut b = [0u8; 4];
                                if read_window_bytes(file, sub_data, &mut b)? == 4 && &b == b"DST "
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
            b"DSD " | b"DST " => {
                audio_chunk = Some((data_start, size));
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

    if sample_rate == 0 || channels == 0 {
        return Ok(build_corrupted_report(
            file_path,
            "DSD",
            "Philips DSDIFF 缺少有效的采样率或声道声明",
        ));
    }

    let format_label = dsd_tier_label(sample_rate).to_string();
    let frm8_ok = frm8_size.saturating_add(12) <= file_size.saturating_add(1);
    let (audio_ok, total_frames, declared_audio_bytes) = match audio_chunk {
        Some((start, sz)) => {
            let complete = sz > 0 && start.saturating_add(sz) <= file_size;
            let frames = if !is_dst && channels > 0 {
                sz.saturating_mul(8) / (channels as u64)
            } else {
                0
            };
            (complete, frames, sz)
        }
        None => (false, 0, 0),
    };

    let integrity_ok = frm8_ok && audio_ok;
    let integrity_detail = if integrity_ok {
        let mode = if is_dst { "DST 无损压缩" } else { "未压缩 DSD" };
        format!("Philips DSDIFF {format_label}（{mode}）容器与音频区块完整（{declared_audio_bytes} 字节）")
    } else {
        format!("Philips DSDIFF 区块长度超过文件实际大小（实存 {file_size} 字节）")
    };

    Ok(MasterPurityReport {
        file_path,
        format: format_label,
        container_bit_depth: 1,
        effective_bit_depth: 1,
        purity_verdict: "dsd1Bit".to_string(),
        purity_label: "原生 1-bit DSD".to_string(),
        sample_rate,
        channels,
        total_frames,
        dynamic_range_dr: None,
        peak_dbfs: None,
        rms_dbfs: None,
        clipped_samples: 0,
        integrity_ok,
        integrity_detail,
        ultrasonic_spectrum: None,
    })
}

// ============================================================================
// 5. Fallback via `lofty::probe::Probe::open(path)`
// ============================================================================

fn mp4_contains_alac_atom(path: &Path, file_size: u64) -> bool {
    let Ok(mut f) = File::open(path) else {
        return false;
    };
    let head_len = file_size.min(64 * 1024) as usize;
    let mut buf = vec![0u8; head_len];
    if read_window_bytes(&mut f, 0, &mut buf).ok().unwrap_or(0) >= 4
        && buf.windows(4).any(|w| w == b"alac")
    {
        return true;
    }
    if file_size > 64 * 1024 {
        let tail_off = file_size.saturating_sub(64 * 1024);
        let mut tail = vec![0u8; (file_size - tail_off) as usize];
        if read_window_bytes(&mut f, tail_off, &mut tail).ok().unwrap_or(0) >= 4
            && tail.windows(4).any(|w| w == b"alac")
        {
            return true;
        }
    }
    false
}

fn inspect_lofty_fallback(path: &Path, file_size: u64, file_path: String) -> MasterPurityReport {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();

    let probe = match Probe::open(path) {
        Ok(p) => p,
        Err(err) => {
            return build_corrupted_report(
                file_path,
                ext.to_ascii_uppercase(),
                format!("lofty 无法打开音频文件: {err}"),
            );
        }
    };

    let probe = match probe.guess_file_type() {
        Ok(p) => p,
        Err(err) => {
            return build_corrupted_report(
                file_path,
                ext.to_ascii_uppercase(),
                format!("音频容器类型探测失败: {err}"),
            );
        }
    };

    let tagged = match probe.read() {
        Ok(t) => t,
        Err(err) => {
            return build_corrupted_report(
                file_path,
                ext.to_ascii_uppercase(),
                format!("音频元数据解析失败（文件可能损坏）: {err}"),
            );
        }
    };

    let file_type = tagged.file_type();
    let props = tagged.properties();
    let sample_rate = props.sample_rate().unwrap_or(0);
    let channels = props.channels().map(u16::from).unwrap_or(0);
    let bit_depth = props.bit_depth().map(u16::from).unwrap_or(0);
    let duration_secs = props.duration().as_secs_f64();
    let total_frames = if sample_rate > 0 && duration_secs > 0.0 {
        (duration_secs * (sample_rate as f64)).round() as u64
    } else {
        0
    };

    let (format_name, is_lossy): (&str, bool) = match file_type {
        FileType::Mpeg => ("MP3", true),
        FileType::Vorbis => ("OGG", true),
        FileType::Opus => ("OPUS", true),
        FileType::Aac => ("AAC", true),
        FileType::Speex => ("SPEEX", true),
        FileType::Mpc => ("MPC", true),
        FileType::Mp4 => {
            let is_alac = ext == "alac" || bit_depth > 0 || mp4_contains_alac_atom(path, file_size);
            if is_alac {
                ("ALAC", false)
            } else {
                ("AAC", true)
            }
        }
        FileType::WavPack => ("WV", false),
        FileType::Ape => ("APE", false),
        FileType::Flac => ("FLAC", false),
        FileType::Wav => ("WAV", false),
        FileType::Aiff => ("AIFF", false),
        _ => match ext.as_str() {
            "mp3" => ("MP3", true),
            "ogg" => ("OGG", true),
            "opus" => ("OPUS", true),
            "aac" | "m4a" => ("AAC", true),
            "alac" => ("ALAC", false),
            "wv" => ("WV", false),
            "ape" => ("APE", false),
            _ => ("AUDIO", true),
        },
    };

    if sample_rate == 0 && channels == 0 && total_frames == 0 {
        return build_corrupted_report(
            file_path,
            format_name,
            format!("{format_name} 缺少有效音频流参数"),
        );
    }

    if is_lossy {
        return MasterPurityReport {
            file_path,
            format: format_name.to_string(),
            container_bit_depth: bit_depth,
            effective_bit_depth: bit_depth,
            purity_verdict: "lossy".to_string(),
            purity_label: "有损压缩音频".to_string(),
            sample_rate,
            channels,
            total_frames,
            dynamic_range_dr: None,
            peak_dbfs: None,
            rms_dbfs: None,
            clipped_samples: 0,
            integrity_ok: true,
            integrity_detail: format!("{format_name} 有损编码容器头可正常解析"),
            ultrasonic_spectrum: None,
        };
    }

    let container_bd = if bit_depth > 0 { bit_depth } else { 16 };
    let (purity_verdict, purity_label) = if container_bd >= 24 {
        (
            "trueMaster".to_string(),
            format!("{container_bd}-bit {format_name} 原生无损音源"),
        )
    } else {
        (
            "standardLossless".to_string(),
            format!("{container_bd}-bit {format_name} 标准无损"),
        )
    };

    MasterPurityReport {
        file_path,
        format: format_name.to_string(),
        container_bit_depth: container_bd,
        effective_bit_depth: container_bd,
        purity_verdict,
        purity_label,
        sample_rate,
        channels,
        total_frames,
        dynamic_range_dr: None,
        peak_dbfs: None,
        rms_dbfs: None,
        clipped_samples: 0,
        integrity_ok: true,
        integrity_detail: format!("{format_name} 无损容器元数据完整"),
        ultrasonic_spectrum: None,
    }
}

// ============================================================================
// 6. Scarlet Book SACD `.iso` (`sacd-iso://`) & `.cue` Sub-Range Helpers
// ============================================================================

#[derive(Debug, Clone)]
struct ResolvedSacdPurityTarget {
    iso_path: PathBuf,
    track_no: Option<u32>,
}

fn normalize_sacd_uri_path(raw_candidate: &str) -> PathBuf {
    let trimmed = raw_candidate.trim();
    let direct = PathBuf::from(trimmed);
    if direct.exists() {
        return direct;
    }

    let strip_win_slash = |s: &str| -> String {
        let bytes = s.as_bytes();
        if bytes.len() >= 3
            && bytes[0] == b'/'
            && bytes[1].is_ascii_alphabetic()
            && bytes[2] == b':'
        {
            s[1..].to_string()
        } else {
            s.to_string()
        }
    };

    let win_adjusted = PathBuf::from(strip_win_slash(trimmed));
    if win_adjusted.exists() {
        return win_adjusted;
    }

    if let Ok(decoded) = urlencoding::decode(trimmed) {
        let dec_adj = PathBuf::from(strip_win_slash(decoded.as_ref()));
        if dec_adj.exists() {
            return dec_adj;
        }
        return dec_adj;
    }

    win_adjusted
}

fn parse_sacd_track_query(tail: &str) -> Option<u32> {
    let cleaned = tail.trim().trim_start_matches(['#', '?', '&']);
    if cleaned.is_empty() {
        return None;
    }
    if let Ok(n) = cleaned.parse::<u32>() {
        if n > 0 {
            return Some(n);
        }
    }
    for part in cleaned.split(['&', '#', '?']) {
        let part = part.trim();
        if let Some(val) = part
            .strip_prefix("track=")
            .or_else(|| part.strip_prefix("TRACK="))
            .or_else(|| part.strip_prefix("trackNo="))
            .or_else(|| part.strip_prefix("t="))
        {
            let digits: String = val.chars().take_while(|c| c.is_ascii_digit()).collect();
            if let Ok(n) = digits.parse::<u32>() {
                if n > 0 {
                    return Some(n);
                }
            }
        }
    }
    None
}

fn split_sacd_path_and_track(input: &str) -> (String, Option<u32>) {
    if let Some(idx) = input.rfind('#') {
        if let Some(tno) = parse_sacd_track_query(&input[idx + 1..]) {
            return (input[..idx].to_string(), Some(tno));
        }
    }
    if let Some(idx) = input.rfind('?') {
        if let Some(tno) = parse_sacd_track_query(&input[idx + 1..]) {
            return (input[..idx].to_string(), Some(tno));
        }
    }
    let lower = input.to_ascii_lowercase();
    if let Some(iso_pos) = lower.rfind(".iso/") {
        let after_slash = &input[iso_pos + 5..];
        if let Ok(tno) = after_slash.trim_matches('/').parse::<u32>() {
            if tno > 0 {
                return (input[..iso_pos + 4].to_string(), Some(tno));
            }
        }
    }
    if let Some(iso_pos) = lower.rfind(".iso::") {
        let after_sep = &input[iso_pos + 6..];
        if let Ok(tno) = after_sep.trim().parse::<u32>() {
            if tno > 0 {
                return (input[..iso_pos + 4].to_string(), Some(tno));
            }
        }
    }
    (input.to_string(), None)
}

fn resolve_sacd_purity_target_with_cue(
    path: &Path,
    cue_path: Option<&str>,
) -> Option<ResolvedSacdPurityTarget> {
    if let Some(raw_cue) = cue_path.map(str::trim).filter(|s| !s.is_empty()) {
        if raw_cue
            .get(..11)
            .is_some_and(|p| p.eq_ignore_ascii_case("sacd-iso://"))
        {
            if let Some(mut target) = resolve_sacd_purity_target(Path::new(raw_cue)) {
                let has_real_iso = target
                    .iso_path
                    .extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| e.eq_ignore_ascii_case("iso"))
                    && !target
                        .iso_path
                        .to_string_lossy()
                        .to_ascii_lowercase()
                        .starts_with("sacd-iso://");
                if !has_real_iso {
                    if let Some(from_file) = resolve_sacd_purity_target(path) {
                        target.iso_path = from_file.iso_path;
                    } else {
                        target.iso_path = path.to_path_buf();
                    }
                }
                return Some(target);
            }
        }
    }
    resolve_sacd_purity_target(path)
}

fn resolve_sacd_purity_target(path: &Path) -> Option<ResolvedSacdPurityTarget> {
    let raw = path.to_string_lossy();
    let trimmed = raw.trim();
    let lower = trimmed.to_ascii_lowercase();

    if lower.starts_with("sacd-iso://") {
        let mut rest = &trimmed["sacd-iso://".len()..];
        if rest
            .as_bytes()
            .get(..10)
            .is_some_and(|b| b.eq_ignore_ascii_case(b"localhost/"))
        {
            rest = &rest[9..];
        }

        if rest
            .as_bytes()
            .get(..6)
            .is_some_and(|b| b.eq_ignore_ascii_case(b"track/"))
        {
            let after_track = &rest[6..];
            let digit_len = after_track
                .bytes()
                .take_while(|b| b.is_ascii_digit())
                .count();
            let track_no = (digit_len > 0)
                .then(|| after_track[..digit_len].parse::<u32>().ok())
                .flatten()
                .filter(|&n| n > 0);
            let remainder = after_track[digit_len..].trim_start_matches('/');
            if let Some(stripped_pipe) = remainder
                .strip_prefix('|')
                .or_else(|| remainder.strip_prefix('#'))
            {
                if !stripped_pipe.trim().is_empty() {
                    return Some(ResolvedSacdPurityTarget {
                        iso_path: normalize_sacd_uri_path(stripped_pipe),
                        track_no,
                    });
                }
            }
            if let Some(q_stripped) = remainder.strip_prefix('?') {
                for kv in q_stripped.split('&') {
                    if let Some((k, v)) = kv.split_once('=') {
                        if k.eq_ignore_ascii_case("path")
                            || k.eq_ignore_ascii_case("file")
                            || k.eq_ignore_ascii_case("iso")
                        {
                            return Some(ResolvedSacdPurityTarget {
                                iso_path: normalize_sacd_uri_path(v),
                                track_no,
                            });
                        }
                    }
                }
            }
            return Some(ResolvedSacdPurityTarget {
                iso_path: PathBuf::from(trimmed),
                track_no,
            });
        }

        let (path_part, track_no) = split_sacd_path_and_track(rest);
        return Some(ResolvedSacdPurityTarget {
            iso_path: normalize_sacd_uri_path(&path_part),
            track_no,
        });
    }

    if !path.is_file()
        && (lower.contains(".iso#") || lower.contains(".iso?") || lower.contains(".iso/"))
    {
        let (path_part, track_no) = split_sacd_path_and_track(trimmed);
        if track_no.is_some() || path_part.to_ascii_lowercase().ends_with(".iso") {
            return Some(ResolvedSacdPurityTarget {
                iso_path: normalize_sacd_uri_path(&path_part),
                track_no,
            });
        }
    }

    let is_iso_ext = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("iso"));
    if is_iso_ext && is_sacd_iso_file(path) {
        return Some(ResolvedSacdPurityTarget {
            iso_path: path.to_path_buf(),
            track_no: None,
        });
    }

    None
}

fn accumulate_f64_telemetry(samples: &[f64], telemetry: &mut PcmTelemetry) {
    if samples.is_empty() {
        return;
    }
    let mut block_max_abs = 0.0_f64;
    let mut block_sum_sq = 0.0_f64;
    let mut block_count = 0u64;
    let mut block_clipped = 0u64;

    for &s in samples {
        let v = if s.is_finite() { s } else { 0.0 };
        let a = v.abs();
        if a > block_max_abs {
            block_max_abs = a;
        }
        if a >= CLIPPING_THRESHOLD {
            block_clipped += 1;
        }
        block_sum_sq += v * v;
        block_count += 1;
    }

    if block_count > 0 {
        if block_max_abs > telemetry.global_max_abs {
            telemetry.global_max_abs = block_max_abs;
        }
        telemetry.global_sum_sq += block_sum_sq;
        telemetry.total_samples += block_count;
        telemetry.clipped_samples += block_clipped;
        let block_rms = (block_sum_sq / (block_count as f64)).sqrt();
        telemetry.block_stats.push((block_max_abs, block_rms));
    }
}

fn apply_dsd_telemetry_and_spectrum(
    report: &mut MasterPurityReport,
    audio_telemetry: &PcmTelemetry,
    baseband_windows: &[Vec<f64>],
    baseband_pcm_sr: u32,
    dsd_sample_rate: u32,
) {
    if audio_telemetry.total_samples > 0 {
        report.peak_dbfs = Some(linear_to_dbfs(audio_telemetry.global_max_abs));
        let rms = (audio_telemetry.global_sum_sq / (audio_telemetry.total_samples as f64)).sqrt();
        report.rms_dbfs = Some(linear_to_dbfs(rms));
        report.dynamic_range_dr = compute_dynamic_range_dr(&audio_telemetry.block_stats);
        report.clipped_samples = audio_telemetry.clipped_samples;
    }

    if baseband_windows.is_empty() {
        return;
    }

    let refs: Vec<&[f64]> = baseband_windows.iter().map(|w| w.as_slice()).collect();
    let spec = spectrum_fft::analyze_dsd_baseband_windows_spectrum(
        &refs,
        baseband_pcm_sr,
        dsd_sample_rate,
    );

    // Fake upsampled DSD MUST raise a warning/FAIL, NEVER green `dsd1Bit` PASS.
    match spec.verdict.as_str() {
        "lossyTranscode" => {
            report.purity_verdict = "lossy".to_string();
            report.purity_label = "疑似升频或有损转制（约 16 kHz 高频截断）".to_string();
        }
        "suspectedUpsample" => {
            report.purity_verdict = "suspectedUpsample".to_string();
            report.purity_label = "疑似升频或有损转制（22.05 kHz 频段截断）".to_string();
        }
        _ => {}
    }

    report.ultrasonic_spectrum = Some(spec);
}

fn analyze_dsf_forensics(
    file: &mut File,
    file_size: u64,
    start_opt: Option<f64>,
    end_opt: Option<f64>,
) -> Option<(PcmTelemetry, Vec<Vec<f64>>, u32, u32)> {
    let mut dsd_hdr = [0u8; 28];
    if read_window_bytes(file, 0, &mut dsd_hdr).ok()? < 28 || &dsd_hdr[0..4] != b"DSD " {
        return None;
    }
    let dsd_chunk_size = u64::from_le_bytes(dsd_hdr[4..12].try_into().ok()?);
    let mut fmt = [0u8; 52];
    if read_window_bytes(file, dsd_chunk_size, &mut fmt).ok()? < 52 || &fmt[0..4] != b"fmt " {
        return None;
    }
    let fmt_chunk_size = u64::from_le_bytes(fmt[4..12].try_into().ok()?);
    let channels = u32::from_le_bytes(fmt[24..28].try_into().ok()?) as usize;
    let sample_rate = u32::from_le_bytes(fmt[28..32].try_into().ok()?);
    let bits_per_sample = u32::from_le_bytes(fmt[32..36].try_into().ok()?);
    let sample_count = u64::from_le_bytes(fmt[36..44].try_into().ok()?);
    let block_per_ch = u32::from_le_bytes(fmt[44..48].try_into().ok()?) as usize;
    if sample_rate == 0
        || channels == 0
        || channels > MAX_FORENSIC_CHANNELS
        || block_per_ch == 0
        || block_per_ch > DSD_FORENSIC_MAX_WINDOW_BYTES
    {
        return None;
    }

    let data_hdr_off = dsd_chunk_size.checked_add(fmt_chunk_size)?;
    let mut data_hdr = [0u8; 12];
    if read_window_bytes(file, data_hdr_off, &mut data_hdr).ok()? < 12 || &data_hdr[0..4] != b"data"
    {
        return None;
    }
    let data_chunk_size = u64::from_le_bytes(data_hdr[4..12].try_into().ok()?);
    let audio_offset = data_hdr_off + 12;
    let audio_size = data_chunk_size
        .saturating_sub(12)
        .min(file_size.saturating_sub(audio_offset));
    let superblock_len = (channels as u64).checked_mul(block_per_ch as u64)?;
    if superblock_len == 0 || superblock_len > (DSD_FORENSIC_MAX_WINDOW_BYTES as u64) {
        return None;
    }
    let total_superblocks = audio_size / superblock_len;
    if total_superblocks == 0 {
        return None;
    }

    let duration_secs = (sample_count as f64) / (sample_rate as f64);
    let (sb_begin, sb_count) = if (start_opt.is_some() || end_opt.is_some()) && duration_secs > 0.0
    {
        let s = start_opt.unwrap_or(0.0).clamp(0.0, duration_secs);
        let e = end_opt.unwrap_or(duration_secs).clamp(s, duration_secs);
        let i0 = (((total_superblocks as f64) * (s / duration_secs)).floor() as u64)
            .min(total_superblocks.saturating_sub(1));
        let i1 = (((total_superblocks as f64) * (e / duration_secs)).ceil() as u64)
            .clamp(i0.saturating_add(1), total_superblocks);
        (i0, i1 - i0)
    } else {
        (0, total_superblocks)
    };

    let baseband_sr = spectrum_fft::dsd_target_baseband_rate(sample_rate);
    let audio_sr = spectrum_fft::dsd_target_audio_rate(sample_rate);
    let ratio = ((sample_rate as f64) / (baseband_sr as f64)).round().max(1.0) as u64;
    let needed_bytes_per_ch = ((DSD_FORENSIC_TARGET_SAMPLES as u64) * ratio + 7) / 8;
    let max_sb_ram = ((DSD_FORENSIC_MAX_WINDOW_BYTES as u64) / superblock_len).max(1);
    let sb_per_win = ((needed_bytes_per_ch + (block_per_ch as u64) - 1) / (block_per_ch as u64))
        .clamp(1, max_sb_ram)
        .min(sb_count);
    let win_count = if sb_count <= sb_per_win {
        1
    } else {
        DSD_FORENSIC_WINDOWS.min((sb_count / sb_per_win).max(1) as usize)
    };
    let lsb_first = bits_per_sample <= 1;

    let mut telemetry = PcmTelemetry::default();
    let mut baseband_windows: Vec<Vec<f64>> = Vec::with_capacity(win_count * 2);
    let mut buf = vec![0u8; (sb_per_win * superblock_len) as usize];

    for i in 0..win_count {
        let rel_sb = if win_count == 1 {
            0
        } else {
            let max_start = sb_count - sb_per_win;
            (i as u64 * max_start) / ((win_count - 1) as u64)
        };
        let off = audio_offset.saturating_add((sb_begin + rel_sb).saturating_mul(superblock_len));
        let got = read_window_bytes(file, off, &mut buf).ok()?;
        let bb_ch = spectrum_fft::decimate_dsf_planar_to_channels(
            &buf[..got],
            channels,
            block_per_ch,
            lsb_first,
            sample_rate,
            baseband_sr,
            2,
        );
        for w in bb_ch {
            if !w.is_empty() {
                baseband_windows.push(w);
            }
        }
        let au_ch = spectrum_fft::decimate_dsf_planar_to_channels(
            &buf[..got],
            channels,
            block_per_ch,
            lsb_first,
            sample_rate,
            audio_sr,
            2,
        );
        for w in &au_ch {
            accumulate_f64_telemetry(w, &mut telemetry);
        }
    }

    Some((telemetry, baseband_windows, baseband_sr, sample_rate))
}

fn analyze_dff_forensics(
    file: &mut File,
    file_size: u64,
    start_opt: Option<f64>,
    end_opt: Option<f64>,
) -> Option<(PcmTelemetry, Vec<Vec<f64>>, u32, u32)> {
    let mut top = [0u8; 16];
    if read_window_bytes(file, 0, &mut top).ok()? < 16
        || &top[0..4] != b"FRM8"
        || &top[12..16] != b"DSD "
    {
        return None;
    }

    let mut sample_rate = 0u32;
    let mut channels = 0usize;
    let mut is_dst = false;
    let mut audio_chunk: Option<(u64, u64)> = None;
    let mut pos = 16u64;

    for _ in 0..128 {
        if pos.saturating_add(12) > file_size {
            break;
        }
        let mut ck = [0u8; 12];
        if read_window_bytes(file, pos, &mut ck).ok()? < 12 {
            break;
        }
        let id = &ck[0..4];
        let size = u64::from_be_bytes(ck[4..12].try_into().ok()?);
        let data_start = pos + 12;
        let data_end = data_start.saturating_add(size).min(file_size);

        match id {
            b"PROP" if size >= 4 => {
                let mut ptype = [0u8; 4];
                if read_window_bytes(file, data_start, &mut ptype).ok()? == 4 && &ptype == b"SND " {
                    let mut sub_pos = data_start + 4;
                    for _ in 0..64 {
                        if sub_pos.saturating_add(12) > data_end {
                            break;
                        }
                        let mut sub_ck = [0u8; 12];
                        if read_window_bytes(file, sub_pos, &mut sub_ck).ok()? < 12 {
                            break;
                        }
                        let sub_id = &sub_ck[0..4];
                        let sub_sz = u64::from_be_bytes(sub_ck[4..12].try_into().ok()?);
                        let sub_data = sub_pos + 12;
                        match sub_id {
                            b"FS  " if sub_sz >= 4 => {
                                let mut b = [0u8; 4];
                                if read_window_bytes(file, sub_data, &mut b).ok()? == 4 {
                                    sample_rate = u32::from_be_bytes(b);
                                }
                            }
                            b"CHNL" if sub_sz >= 2 => {
                                let mut b = [0u8; 2];
                                if read_window_bytes(file, sub_data, &mut b).ok()? == 2 {
                                    channels = u16::from_be_bytes(b) as usize;
                                }
                            }
                            b"CMPR" if sub_sz >= 4 => {
                                let mut b = [0u8; 4];
                                if read_window_bytes(file, sub_data, &mut b).ok()? == 4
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

    if is_dst || sample_rate == 0 || channels == 0 || channels > MAX_FORENSIC_CHANNELS {
        return None;
    }
    let (audio_offset, audio_size) = audio_chunk?;
    let total_frames = audio_size / (channels as u64);
    if total_frames == 0 {
        return None;
    }

    let bytes_per_sec = ((sample_rate as f64) * (channels as f64)) / 8.0;
    let duration_secs = if bytes_per_sec > 0.0 {
        (audio_size as f64) / bytes_per_sec
    } else {
        0.0
    };
    let (f_begin, f_count) = if (start_opt.is_some() || end_opt.is_some()) && duration_secs > 0.0 {
        let s = start_opt.unwrap_or(0.0).clamp(0.0, duration_secs);
        let e = end_opt.unwrap_or(duration_secs).clamp(s, duration_secs);
        let i0 = (((total_frames as f64) * (s / duration_secs)).floor() as u64)
            .min(total_frames.saturating_sub(1));
        let i1 = (((total_frames as f64) * (e / duration_secs)).ceil() as u64)
            .clamp(i0.saturating_add(1), total_frames);
        (i0, i1 - i0)
    } else {
        (0, total_frames)
    };

    let baseband_sr = spectrum_fft::dsd_target_baseband_rate(sample_rate);
    let audio_sr = spectrum_fft::dsd_target_audio_rate(sample_rate);
    let ratio = ((sample_rate as f64) / (baseband_sr as f64)).round().max(1.0) as u64;
    let needed_bytes_per_ch = ((DSD_FORENSIC_TARGET_SAMPLES as u64) * ratio + 7) / 8;
    let max_frames_ram = (DSD_FORENSIC_MAX_WINDOW_BYTES as u64) / (channels as u64);
    let win_frames = needed_bytes_per_ch
        .clamp(1, max_frames_ram.max(1))
        .min(f_count);
    let win_count = if f_count <= win_frames {
        1
    } else {
        DSD_FORENSIC_WINDOWS.min((f_count / win_frames).max(1) as usize)
    };

    let mut telemetry = PcmTelemetry::default();
    let mut baseband_windows: Vec<Vec<f64>> = Vec::with_capacity(win_count * 2);
    let mut buf = vec![0u8; (win_frames * (channels as u64)) as usize];

    for i in 0..win_count {
        let rel_f = if win_count == 1 {
            0
        } else {
            let max_start = f_count - win_frames;
            (i as u64 * max_start) / ((win_count - 1) as u64)
        };
        let off = audio_offset.saturating_add((f_begin + rel_f).saturating_mul(channels as u64));
        let got = read_window_bytes(file, off, &mut buf).ok()?;
        let bb_ch = spectrum_fft::decimate_interleaved_dsd_to_channels(
            &buf[..got],
            channels,
            false,
            sample_rate,
            baseband_sr,
            2,
        );
        for w in bb_ch {
            if !w.is_empty() {
                baseband_windows.push(w);
            }
        }
        let au_ch = spectrum_fft::decimate_interleaved_dsd_to_channels(
            &buf[..got],
            channels,
            false,
            sample_rate,
            audio_sr,
            2,
        );
        for w in &au_ch {
            accumulate_f64_telemetry(w, &mut telemetry);
        }
    }

    Some((telemetry, baseband_windows, baseband_sr, sample_rate))
}

fn analyze_sacd_iso_dsd_forensics(
    file: &mut File,
    file_size: u64,
    sector_size: u64,
    header_skip: u64,
    start_lsn: u32,
    sector_count: u32,
    dsd_sample_rate: u32,
) -> Option<(PcmTelemetry, Vec<Vec<f64>>, u32)> {
    if sector_count == 0 {
        return None;
    }
    let baseband_sr = spectrum_fft::dsd_target_baseband_rate(dsd_sample_rate);
    let audio_sr = spectrum_fft::dsd_target_audio_rate(dsd_sample_rate);
    let ratio = ((dsd_sample_rate as f64) / (baseband_sr as f64)).round().max(1.0) as u64;
    let needed_bytes_per_ch = ((DSD_FORENSIC_TARGET_SAMPLES as u64) * ratio + 7) / 8;
    // Each 2048 B stereo sector carries 1024 bytes per channel
    let sectors_per_win = ((needed_bytes_per_ch + 1023) / 1024)
        .clamp(1, 32)
        .min(sector_count as u64) as u32;
    let win_count = if sector_count <= sectors_per_win {
        1
    } else {
        DSD_FORENSIC_WINDOWS.min((sector_count / sectors_per_win).max(1) as usize)
    };

    let mut telemetry = PcmTelemetry::default();
    let mut baseband_windows: Vec<Vec<f64>> = Vec::with_capacity(win_count * 2);
    let mut buf = vec![0u8; (sectors_per_win as usize) * (SACD_SECTOR_PAYLOAD_BYTES as usize)];

    for i in 0..win_count {
        let rel_lsn = if win_count == 1 {
            0
        } else {
            let max_start = sector_count - sectors_per_win;
            ((i as u64 * max_start as u64) / ((win_count - 1) as u64)) as u32
        };
        let mut filled = 0usize;
        for s in 0..sectors_per_win {
            let lsn = start_lsn.saturating_add(rel_lsn).saturating_add(s) as u64;
            let off = lsn.saturating_mul(sector_size).saturating_add(header_skip);
            if off.saturating_add(SACD_SECTOR_PAYLOAD_BYTES) > file_size {
                break;
            }
            let end = filled + (SACD_SECTOR_PAYLOAD_BYTES as usize);
            if read_window_bytes(file, off, &mut buf[filled..end]).ok()?
                == (SACD_SECTOR_PAYLOAD_BYTES as usize)
            {
                filled = end;
            } else {
                break;
            }
        }
        if filled < 16 {
            continue;
        }
        let bb_ch = spectrum_fft::decimate_interleaved_dsd_to_channels(
            &buf[..filled],
            2,
            false,
            dsd_sample_rate,
            baseband_sr,
            2,
        );
        for w in bb_ch {
            if !w.is_empty() {
                baseband_windows.push(w);
            }
        }
        let au_ch = spectrum_fft::decimate_interleaved_dsd_to_channels(
            &buf[..filled],
            2,
            false,
            dsd_sample_rate,
            audio_sr,
            2,
        );
        for w in &au_ch {
            accumulate_f64_telemetry(w, &mut telemetry);
        }
    }

    Some((telemetry, baseband_windows, baseband_sr))
}

fn detect_sacd_sector_layout_bytes(file: &mut File, file_size: u64) -> (u64, u64) {
    for (sector_size, header_skip) in [(2048u64, 0u64), (2064u64, 12u64)] {
        let off = SACD_MASTER_TOC_LSN * sector_size + header_skip;
        if off + 8 <= file_size {
            let mut sig = [0u8; 8];
            if read_window_bytes(file, off, &mut sig).ok() == Some(8) && &sig == b"SACDMTOC" {
                return (sector_size, header_skip);
            }
        }
    }
    (2048, 0)
}

fn inspect_sacd_iso_purity(
    raw_display_path: String,
    target: ResolvedSacdPurityTarget,
    start_opt: Option<f64>,
    end_opt: Option<f64>,
) -> AppResult<MasterPurityReport> {
    let meta = fs::metadata(&target.iso_path).map_err(|e| {
        if e.kind() == ErrorKind::NotFound {
            AppError::NotFound(format!(
                "SACD ISO 镜像文件不存在: {}",
                target.iso_path.display()
            ))
        } else {
            AppError::Io(format!(
                "读取 SACD ISO 元数据失败 '{}': {}",
                target.iso_path.display(),
                e
            ))
        }
    })?;

    if !meta.is_file() {
        return Err(AppError::InvalidInput(format!(
            "路径不是有效的 SACD ISO 文件: {}",
            target.iso_path.display()
        )));
    }

    let file_size = meta.len();
    let info = match inspect_sacd_iso(&target.iso_path) {
        Ok(i) => i,
        Err(err) => {
            return Ok(build_corrupted_report(
                raw_display_path,
                "SACD ISO",
                format!("Scarlet Book SACD ISO TOC 解析失败: {err}"),
            ));
        }
    };

    let sample_rate = info.sample_rate.max(2_822_400);
    let tier = dsd_tier_label(sample_rate);
    let mhz = (sample_rate as f64) / 1_000_000.0;
    let purity_label = format!("SACD 1-bit {tier} ({mhz:.4} MHz) 原生流");

    let mut file = File::open(&target.iso_path)?;
    let (sector_size, header_skip) = detect_sacd_sector_layout_bytes(&mut file, file_size);

    let selected_track = if let Some(tno) = target.track_no {
        let found = info
            .tracks
            .iter()
            .find(|t| t.track_no == tno)
            .ok_or_else(|| {
                AppError::NotFound(format!(
                    "SACD ISO '{}' 中未找到第 {} 轨",
                    target.iso_path.display(),
                    tno
                ))
            })?;
        Some(found)
    } else if start_opt.is_some() || end_opt.is_some() {
        let req_s = start_opt.unwrap_or(0.0).max(0.0);
        let mut cum = 0.0_f64;
        let mut matched = None;
        for t in &info.tracks {
            let t_end = cum + t.duration_secs.max(0.0);
            if req_s >= cum - 0.5 && req_s < t_end - 0.05 {
                matched = Some(t);
                break;
            }
            cum = t_end;
        }
        matched.or_else(|| info.tracks.first())
    } else {
        None
    };

    let (bounds_ok, total_frames, integrity_detail) = if let Some(track) = selected_track {
        let last_lsn = track
            .start_lsn
            .saturating_add(track.length_lsn.saturating_sub(1)) as u64;
        let end_byte = last_lsn
            .saturating_mul(sector_size)
            .saturating_add(header_skip)
            .saturating_add(SACD_SECTOR_PAYLOAD_BYTES);
        let ok = track.length_lsn > 0 && end_byte <= file_size;

        // 2048 stereo bytes/sector = 1024 bytes/channel = 8192 1-bit DSD samples/sector
        let mut frames = (track.length_lsn as u64).saturating_mul(8192);
        if (start_opt.is_some() || end_opt.is_some()) && track.duration_secs > 0.0 {
            let s = start_opt.unwrap_or(0.0).clamp(0.0, track.duration_secs);
            let e = end_opt
                .unwrap_or(track.duration_secs)
                .clamp(s, track.duration_secs);
            if e > s && (e - s) < track.duration_secs {
                frames = (((e - s) * (sample_rate as f64)).round() as u64).max(1);
            }
        }
        let codec_mode = if info.is_dst_compressed {
            "DST 无损压缩"
        } else {
            "未压缩原生 1-bit DSD"
        };
        let detail = if ok {
            format!(
                "Scarlet Book SACD ISO {tier} 立体声区第 {} 轨完整（LSN {}..+{}，{}）",
                track.track_no, track.start_lsn, track.length_lsn, codec_mode
            )
        } else {
            format!(
                "Scarlet Book SACD ISO 第 {} 轨扇区超出镜像长度（尾偏移 {} > {} 字节）",
                track.track_no, end_byte, file_size
            )
        };
        (ok, frames, detail)
    } else {
        let mut all_ok = !info.tracks.is_empty();
        let mut sum_frames = 0u64;
        for t in &info.tracks {
            sum_frames = sum_frames.saturating_add((t.length_lsn as u64).saturating_mul(8192));
            let last_lsn = t.start_lsn.saturating_add(t.length_lsn.saturating_sub(1)) as u64;
            let end_byte = last_lsn
                .saturating_mul(sector_size)
                .saturating_add(header_skip)
                .saturating_add(SACD_SECTOR_PAYLOAD_BYTES);
            if t.length_lsn == 0 || end_byte > file_size {
                all_ok = false;
            }
        }
        let codec_mode = if info.is_dst_compressed {
            "DST 无损压缩"
        } else {
            "未压缩原生 1-bit DSD"
        };
        let detail = if all_ok {
            format!(
                "Scarlet Book SACD ISO {tier} 母盘 TOC 与 {} 条立体声音轨完整（{}）",
                info.tracks.len(),
                codec_mode
            )
        } else {
            format!("Scarlet Book SACD ISO 扇区长度超出镜像大小（实存 {file_size} 字节）")
        };
        (all_ok, sum_frames, detail)
    };

    let mut report = MasterPurityReport {
        file_path: raw_display_path,
        format: tier.to_string(),
        container_bit_depth: 1,
        effective_bit_depth: 1,
        purity_verdict: if bounds_ok {
            "dsd1Bit".to_string()
        } else {
            "corrupted".to_string()
        },
        purity_label: if bounds_ok {
            purity_label
        } else {
            "SACD ISO 扇区截断或不完整".to_string()
        },
        sample_rate,
        channels: 2,
        total_frames,
        dynamic_range_dr: None,
        peak_dbfs: None,
        rms_dbfs: None,
        clipped_samples: 0,
        integrity_ok: bounds_ok,
        integrity_detail,
        ultrasonic_spectrum: None,
    };

    if bounds_ok && !info.is_dst_compressed {
        let (lsn_start, lsn_count) = if let Some(track) = selected_track {
            let mut s_lsn = track.start_lsn;
            let mut len_lsn = track.length_lsn;
            if (start_opt.is_some() || end_opt.is_some()) && track.duration_secs > 0.0 {
                let s = start_opt.unwrap_or(0.0).clamp(0.0, track.duration_secs);
                let e = end_opt
                    .unwrap_or(track.duration_secs)
                    .clamp(s, track.duration_secs);
                if e > s && s < track.duration_secs {
                    let off0 = ((len_lsn as f64) * (s / track.duration_secs)).floor() as u32;
                    let off1 = (((len_lsn as f64) * (e / track.duration_secs)).ceil() as u32)
                        .clamp(off0.saturating_add(1), len_lsn.max(1));
                    s_lsn = s_lsn.saturating_add(off0);
                    len_lsn = off1.saturating_sub(off0).max(1);
                }
            }
            (s_lsn, len_lsn)
        } else if let Some(first) = info.tracks.first() {
            (first.start_lsn, first.length_lsn)
        } else {
            (0, 0)
        };

        if let Some((telemetry, bb_windows, bb_sr)) = analyze_sacd_iso_dsd_forensics(
            &mut file,
            file_size,
            sector_size,
            header_skip,
            lsn_start,
            lsn_count,
            sample_rate,
        ) {
            apply_dsd_telemetry_and_spectrum(&mut report, &telemetry, &bb_windows, bb_sr, sample_rate);
        }
    } else if bounds_ok && info.is_dst_compressed {
        report
            .integrity_detail
            .push_str(" · DST 无损压缩流暂未解码基带频谱");
    }

    Ok(report)
}

fn narrow_frame_count_for_subrange(
    full_frames: u64,
    sample_rate: u32,
    start_opt: Option<f64>,
    end_opt: Option<f64>,
) -> u64 {
    if (start_opt.is_none() && end_opt.is_none()) || sample_rate == 0 || full_frames == 0 {
        return full_frames;
    }
    let s_frame = start_opt
        .map(|s| ((s.max(0.0) * (sample_rate as f64)).round() as u64).min(full_frames))
        .unwrap_or(0);
    let e_frame = end_opt
        .map(|e| ((e.max(0.0) * (sample_rate as f64)).round() as u64).min(full_frames))
        .unwrap_or(full_frames);
    if e_frame > s_frame {
        e_frame - s_frame
    } else {
        full_frames
    }
}

/// Convert one floating-point sample into a full-scale signed word narrowed to the native codec
/// width (for the `or_mask`) plus its normalized `[-1.0, 1.0]` value.
fn float_native_word(v: f64, s32_native_shift: u32) -> (u32, f64) {
    let norm = if v.is_finite() { v.clamp(-1.0, 1.0) } else { 0.0 };
    let s32 = (norm * 2_147_483_647.0).round() as i32;
    ((s32 as u32) >> s32_native_shift, norm)
}

/// Interleave one decoded Symphonia packet straight from its native `AudioBufferRef` (no
/// `SampleBuffer` conversion) into raw native-width integer words (bit-depth `or_mask`) and
/// normalized `[-1.0, 1.0]` samples (Peak / RMS / mono spectrum windows).
///
/// `s32_native_shift` narrows left-justified 32-bit decoder output (Symphonia FLAC/ALAC shift
/// `N`-bit samples up to the full 32-bit range) back to the native `N`-bit word.
/// Returns the interleaved channel count (`0` when the buffer carries no channels).
fn interleave_native_audio_buffer(
    decoded: &AudioBufferRef<'_>,
    s32_native_shift: u32,
    raw_out: &mut Vec<u32>,
    norm_out: &mut Vec<f64>,
) -> usize {
    raw_out.clear();
    norm_out.clear();
    let ch = decoded.spec().channels.count();
    if ch == 0 || ch > MAX_FORENSIC_CHANNELS {
        return 0;
    }
    let capped_frames = decoded.frames().min(MAX_FORENSIC_PACKET_FRAMES);
    let total = capped_frames.saturating_mul(ch);
    raw_out.reserve(total);
    norm_out.reserve(total);

    macro_rules! interleave_with {
        ($buf:expr, $conv:expr) => {{
            let buf = $buf;
            let frames = buf.frames().min(MAX_FORENSIC_PACKET_FRAMES);
            for f in 0..frames {
                for c in 0..ch {
                    let (raw, norm): (u32, f64) = ($conv)(buf.chan(c)[f]);
                    raw_out.push(raw);
                    norm_out.push(norm);
                }
            }
        }};
    }

    match decoded {
        AudioBufferRef::U8(b) => {
            interleave_with!(b, |s: u8| ((s ^ 0x80) as u32, ((s as f64) - 128.0) / 128.0))
        }
        AudioBufferRef::U16(b) => interleave_with!(b, |s: u16| (
            (s ^ 0x8000) as u32,
            ((s as f64) - 32_768.0) / 32_768.0
        )),
        AudioBufferRef::U24(b) => interleave_with!(b, |s: symphonia::core::sample::u24| {
            let v = s.inner() & 0x00FF_FFFF;
            (v ^ 0x0080_0000, ((v as f64) - 8_388_608.0) / 8_388_608.0)
        }),
        AudioBufferRef::U32(b) => interleave_with!(b, |s: u32| (
            (s ^ 0x8000_0000) >> s32_native_shift,
            ((s as f64) - 2_147_483_648.0) / 2_147_483_648.0
        )),
        AudioBufferRef::S8(b) => {
            interleave_with!(b, |s: i8| ((s as u8) as u32, (s as f64) / 128.0))
        }
        AudioBufferRef::S16(b) => {
            interleave_with!(b, |s: i16| ((s as u16) as u32, (s as f64) / 32_768.0))
        }
        AudioBufferRef::S24(b) => interleave_with!(b, |s: symphonia::core::sample::i24| {
            let v = s.inner();
            ((v as u32) & 0x00FF_FFFF, (v as f64) / 8_388_608.0)
        }),
        AudioBufferRef::S32(b) => interleave_with!(b, |s: i32| (
            (s as u32) >> s32_native_shift,
            (s as f64) / 2_147_483_648.0
        )),
        AudioBufferRef::F32(b) => {
            interleave_with!(b, |s: f32| float_native_word(s as f64, s32_native_shift))
        }
        AudioBufferRef::F64(b) => {
            interleave_with!(b, |s: f64| float_native_word(s, s32_native_shift))
        }
    }
    ch
}

/// Decode 5 evenly spaced PCM windows strictly inside `[start_opt, end_opt]` via Symphonia
/// (`FLAC`, `ALAC/M4A`, `MP3`, `OGG`) to produce track-scoped telemetry and 48-band FFT spectrum.
fn inspect_symphonia_subrange_telemetry(
    path: &Path,
    container_bits: u16,
    start_opt: Option<f64>,
    end_opt: Option<f64>,
) -> Option<(PcmTelemetry, UltrasonicSpectrumReport)> {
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
    let sample_rate = track.codec_params.sample_rate.filter(|&sr| sr > 0)?;
    let time_base = track.codec_params.time_base;
    // Native codec word width: Symphonia FLAC/ALAC left-justify N-bit samples into S32.
    let native_bits: u32 = track
        .codec_params
        .bits_per_sample
        .filter(|b| (8..=32).contains(b))
        .unwrap_or(u32::from(container_bits.clamp(8, 32)));
    let s32_native_shift = 32u32.saturating_sub(native_bits);
    let total_duration = match (track.codec_params.n_frames, time_base) {
        (Some(frames), Some(tb)) => {
            let t = tb.calc_time(frames);
            (t.seconds as f64) + t.frac
        }
        (Some(frames), None) => (frames as f64) / (sample_rate as f64),
        _ => 0.0,
    };

    let range_start = start_opt.unwrap_or(0.0).max(0.0);
    let range_end_opt = match end_opt {
        Some(e) if e > range_start => {
            if total_duration > 0.0 {
                Some(e.min(total_duration))
            } else {
                Some(e)
            }
        }
        _ if total_duration > range_start => Some(total_duration),
        _ => None,
    };

    let mut decoder = symphonia::default::get_codecs()
        .make(&track.codec_params, &DecoderOptions::default())
        .ok()?;

    let mut telemetry = PcmTelemetry::default();
    let mut mono_windows: Vec<Vec<f64>> = Vec::with_capacity(SUBRANGE_FFT_WINDOWS);
    let mut raw_buf: Vec<u32> = Vec::new();
    let mut norm_buf: Vec<f64> = Vec::new();

    let packet_time_secs = |ts: u64| -> f64 {
        if let Some(tb) = time_base {
            let t = tb.calc_time(ts);
            (t.seconds as f64) + t.frac
        } else {
            (ts as f64) / (sample_rate as f64)
        }
    };

    // Standalone track with unknown duration metadata: bounded sequential block decode
    let Some(range_end) = range_end_opt else {
        let mut mono = Vec::with_capacity(SUBRANGE_FFT_WINDOW_FRAMES);
        let mut block_max_abs = 0.0_f64;
        let mut block_sum_sq = 0.0_f64;
        let mut block_count = 0u64;
        let mut block_clipped = 0u64;
        let mut block_or_mask = 0u32;

        for _ in 0..512 {
            if mono_windows.len() >= SUBRANGE_FFT_WINDOWS {
                break;
            }
            let packet = match format.next_packet() {
                Ok(p) => p,
                Err(SymphoniaError::IoError(ref e)) if e.kind() == ErrorKind::UnexpectedEof => {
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
            if decoded.frames() == 0 {
                continue;
            }
            let ch = interleave_native_audio_buffer(
                &decoded,
                s32_native_shift,
                &mut raw_buf,
                &mut norm_buf,
            );
            if ch == 0 {
                continue;
            }
            let inv_ch = 1.0 / (ch as f64);

            for (raw_frame, norm_frame) in
                raw_buf.chunks_exact(ch).zip(norm_buf.chunks_exact(ch))
            {
                let mut frame_sum = 0.0_f64;
                for (&raw, &norm) in raw_frame.iter().zip(norm_frame.iter()) {
                    block_or_mask |= raw;
                    let a = norm.abs();
                    if a > block_max_abs {
                        block_max_abs = a;
                    }
                    if a >= CLIPPING_THRESHOLD {
                        block_clipped += 1;
                    }
                    block_sum_sq += norm * norm;
                    block_count += 1;
                    frame_sum += norm;
                }
                mono.push((frame_sum * inv_ch).clamp(-1.0, 1.0));
                if mono.len() >= SUBRANGE_FFT_WINDOW_FRAMES {
                    telemetry.or_mask |= block_or_mask;
                    if block_max_abs > telemetry.global_max_abs {
                        telemetry.global_max_abs = block_max_abs;
                    }
                    telemetry.global_sum_sq += block_sum_sq;
                    telemetry.total_samples += block_count;
                    telemetry.clipped_samples += block_clipped;
                    let block_rms = (block_sum_sq / (block_count as f64)).sqrt();
                    telemetry.block_stats.push((block_max_abs, block_rms));
                    mono_windows.push(std::mem::take(&mut mono));
                    block_max_abs = 0.0;
                    block_sum_sq = 0.0;
                    block_count = 0;
                    block_clipped = 0;
                    block_or_mask = 0;
                    if mono_windows.len() >= SUBRANGE_FFT_WINDOWS {
                        break;
                    }
                }
            }
        }
        if block_count > 0 {
            telemetry.or_mask |= block_or_mask;
            if block_max_abs > telemetry.global_max_abs {
                telemetry.global_max_abs = block_max_abs;
            }
            telemetry.global_sum_sq += block_sum_sq;
            telemetry.total_samples += block_count;
            telemetry.clipped_samples += block_clipped;
            let block_rms = (block_sum_sq / (block_count as f64)).sqrt();
            telemetry.block_stats.push((block_max_abs, block_rms));
        }
        if !mono.is_empty() {
            mono_windows.push(mono);
        }
        if mono_windows.is_empty() {
            return None;
        }
        let refs: Vec<&[f64]> = mono_windows.iter().map(|w| w.as_slice()).collect();
        let spectrum = spectrum_fft::analyze_pcm_windows_spectrum(&refs, sample_rate);
        return Some((telemetry, spectrum));
    };

    let range_dur = range_end - range_start;
    if !range_dur.is_finite() || range_dur <= 0.01 {
        return None;
    }

    let win_count = if range_dur < 3.0 {
        1
    } else if range_dur < 10.0 {
        5
    } else {
        SUBRANGE_FFT_WINDOWS
    };

    for w_idx in 0..win_count {
        let ratio = if win_count == 1 {
            0.0
        } else {
            ((w_idx as f64) + 0.5) / (win_count as f64)
        };
        let target_sec = (range_start + ratio * range_dur).clamp(range_start, range_end);
        let whole = target_sec.floor() as u64;
        let frac = (target_sec - (whole as f64)).clamp(0.0, 0.999_999);

        if format
            .seek(
                SeekMode::Coarse,
                SeekTo::Time {
                    time: Time::new(whole, frac),
                    track_id: Some(track_id),
                },
            )
            .is_err()
        {
            break;
        }
        decoder.reset();

        let mut mono = Vec::with_capacity(SUBRANGE_FFT_WINDOW_FRAMES);
        let mut block_max_abs = 0.0_f64;
        let mut block_sum_sq = 0.0_f64;
        let mut block_count = 0u64;
        let mut block_clipped = 0u64;
        let mut block_or_mask = 0u32;

        for _ in 0..32 {
            if mono.len() >= SUBRANGE_FFT_WINDOW_FRAMES {
                break;
            }
            let packet = match format.next_packet() {
                Ok(p) => p,
                Err(SymphoniaError::IoError(ref e)) if e.kind() == ErrorKind::UnexpectedEof => {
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
            let pkt_start_sec = packet_time_secs(packet.ts());
            if pkt_start_sec > range_end + 0.1 {
                break;
            }

            let decoded = match decoder.decode(&packet) {
                Ok(d) => d,
                Err(SymphoniaError::DecodeError(_)) => continue,
                Err(_) => break,
            };
            let frames = decoded.frames();
            if frames == 0 {
                continue;
            }
            let pkt_end_sec = pkt_start_sec + (frames as f64) / (sample_rate as f64);
            if pkt_end_sec <= range_start {
                continue;
            }

            let ch = interleave_native_audio_buffer(
                &decoded,
                s32_native_shift,
                &mut raw_buf,
                &mut norm_buf,
            );
            if ch == 0 {
                continue;
            }
            let inv_ch = 1.0 / (ch as f64);
            let inv_sr = 1.0 / (sample_rate as f64);

            for (f_idx, (raw_frame, norm_frame)) in raw_buf
                .chunks_exact(ch)
                .zip(norm_buf.chunks_exact(ch))
                .enumerate()
            {
                let t = pkt_start_sec + (f_idx as f64) * inv_sr;
                if t < range_start {
                    continue;
                }
                if t > range_end {
                    break;
                }
                let mut frame_sum = 0.0_f64;
                for (&raw, &norm) in raw_frame.iter().zip(norm_frame.iter()) {
                    block_or_mask |= raw;
                    let a = norm.abs();
                    if a > block_max_abs {
                        block_max_abs = a;
                    }
                    if a >= CLIPPING_THRESHOLD {
                        block_clipped += 1;
                    }
                    block_sum_sq += norm * norm;
                    block_count += 1;
                    frame_sum += norm;
                }
                if mono.len() < SUBRANGE_FFT_WINDOW_FRAMES {
                    mono.push((frame_sum * inv_ch).clamp(-1.0, 1.0));
                }
            }
        }

        if block_count > 0 {
            telemetry.or_mask |= block_or_mask;
            if block_max_abs > telemetry.global_max_abs {
                telemetry.global_max_abs = block_max_abs;
            }
            telemetry.global_sum_sq += block_sum_sq;
            telemetry.total_samples += block_count;
            telemetry.clipped_samples += block_clipped;
            let block_rms = (block_sum_sq / (block_count as f64)).sqrt();
            telemetry.block_stats.push((block_max_abs, block_rms));
        }
        if !mono.is_empty() {
            mono_windows.push(mono);
        }
    }

    if mono_windows.is_empty() {
        return None;
    }
    let refs: Vec<&[f64]> = mono_windows.iter().map(|w| w.as_slice()).collect();
    let spectrum = spectrum_fft::analyze_pcm_windows_spectrum(&refs, sample_rate);
    Some((telemetry, spectrum))
}

// ============================================================================
// Public Entry Points (100% Read-Only Diagnostics)
// ============================================================================

/// Inspect an audio file on disk in strictly read-only mode to verify container integrity,
/// true effective bit-depth, Peak/RMS dBFS, clipping, Dynamic Range (DR), and offline
/// 2048-point Hann-windowed Welch FFT ultrasonic spectrum.
pub fn inspect_track_purity(path: &Path) -> AppResult<MasterPurityReport> {
    inspect_track_purity_with_cue(path, None, None, None)
}

/// Inspect an audio track (including `.cue` `[start_secs, end_secs]` virtual tracks inside a
/// monolithic disc image and `sacd-iso://` virtual URIs) in strictly read-only mode.
pub fn inspect_track_purity_range(
    path: &Path,
    start_secs: Option<f64>,
    end_secs: Option<f64>,
) -> AppResult<MasterPurityReport> {
    inspect_track_purity_with_cue(path, None, start_secs, end_secs)
}

/// Inspect an audio track supporting standalone files, `.cue` `[start_secs, end_secs]` ranges,
/// and `sacd-iso://track/N?path=...` URIs supplied via either `path` or `cue_path`.
pub fn inspect_track_purity_with_cue(
    path: &Path,
    cue_path: Option<&str>,
    start_secs: Option<f64>,
    end_secs: Option<f64>,
) -> AppResult<MasterPurityReport> {
    let raw_file_path = path.to_string_lossy().into_owned();
    let (start_opt, end_opt, has_subrange) = sanitize_subrange(start_secs, end_secs);

    // 1. Handle `sacd-iso://` virtual URIs (from `cue_path` or `path`) and SACD `.iso` disc images
    if let Some(sacd_target) = resolve_sacd_purity_target_with_cue(path, cue_path) {
        return inspect_sacd_iso_purity(raw_file_path, sacd_target, start_opt, end_opt);
    }

    // 2. Standard audio container on disk
    let meta = fs::metadata(path).map_err(|e| {
        if e.kind() == ErrorKind::NotFound {
            AppError::NotFound(format!("音频文件不存在: {}", path.display()))
        } else {
            AppError::Io(format!(
                "读取音频文件元数据失败 '{}': {}",
                path.display(),
                e
            ))
        }
    })?;

    if !meta.is_file() {
        return Err(AppError::InvalidInput(format!(
            "路径不是有效的音频文件: {}",
            path.display()
        )));
    }

    let file_size = meta.len();
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_uppercase())
        .unwrap_or_default();

    if file_size < 12 {
        return Ok(build_corrupted_report(
            raw_file_path,
            if ext.is_empty() { "AUDIO" } else { &ext },
            format!("文件体积过小（{file_size} 字节），缺少有效音频容器头"),
        ));
    }

    let mut file = File::open(path)?;
    let mut magic = [0u8; 16];
    let magic_len = read_window_bytes(&mut file, 0, &mut magic)?;

    let mut is_native_pcm_subrange_handled = false;
    let mut is_dsf_container = false;
    let mut is_dff_container = false;

    let mut report = if magic_len >= 12
        && (&magic[0..4] == b"RIFF" || &magic[0..4] == b"RF64")
        && &magic[8..12] == b"WAVE"
    {
        is_native_pcm_subrange_handled = has_subrange;
        inspect_wav(&mut file, file_size, raw_file_path, start_opt, end_opt)?
    } else if magic_len >= 12
        && &magic[0..4] == b"FORM"
        && (&magic[8..12] == b"AIFF" || &magic[8..12] == b"AIFC")
    {
        is_native_pcm_subrange_handled = has_subrange;
        inspect_aiff(&mut file, file_size, raw_file_path, start_opt, end_opt)?
    } else if magic_len >= 4 && &magic[0..4] == b"fLaC" {
        inspect_flac(&mut file, file_size, 0, raw_file_path)?
    } else if magic_len >= 10 && &magic[0..3] == b"ID3" {
        let mut flac_id3_offset: Option<u64> = None;
        if let Some(id3_len) = id3v2_prefix_size(&magic[0..10]) {
            if id3_len.saturating_add(4) <= file_size {
                let mut flac_magic = [0u8; 4];
                if read_window_bytes(&mut file, id3_len, &mut flac_magic)? == 4
                    && &flac_magic == b"fLaC"
                {
                    flac_id3_offset = Some(id3_len);
                }
            }
        }
        if let Some(id3_len) = flac_id3_offset {
            inspect_flac(&mut file, file_size, id3_len, raw_file_path)?
        } else {
            inspect_lofty_fallback(path, file_size, raw_file_path)
        }
    } else if magic_len >= 4 && &magic[0..4] == b"DSD " {
        is_dsf_container = true;
        inspect_dsf(&mut file, file_size, raw_file_path)?
    } else if magic_len >= 16 && &magic[0..4] == b"FRM8" && &magic[12..16] == b"DSD " {
        is_dff_container = true;
        inspect_dff(&mut file, file_size, raw_file_path)?
    } else {
        inspect_lofty_fallback(path, file_size, raw_file_path)
    };

    if report.integrity_ok {
        if has_subrange && !is_native_pcm_subrange_handled {
            report.total_frames = narrow_frame_count_for_subrange(
                report.total_frames,
                report.sample_rate,
                start_opt,
                end_opt,
            );
        }

        if is_dsf_container {
            if let Some((telemetry, bb_windows, bb_sr, dsd_sr)) =
                analyze_dsf_forensics(&mut file, file_size, start_opt, end_opt)
            {
                apply_dsd_telemetry_and_spectrum(&mut report, &telemetry, &bb_windows, bb_sr, dsd_sr);
            }
        } else if is_dff_container {
            if let Some((telemetry, bb_windows, bb_sr, dsd_sr)) =
                analyze_dff_forensics(&mut file, file_size, start_opt, end_opt)
            {
                apply_dsd_telemetry_and_spectrum(&mut report, &telemetry, &bb_windows, bb_sr, dsd_sr);
            } else {
                report
                    .integrity_detail
                    .push_str(" · DST 无损压缩流暂未解码基带频谱");
            }
        } else if !is_native_pcm_subrange_handled {
            let needs_telemetry = has_subrange
                || report.peak_dbfs.is_none()
                || report.rms_dbfs.is_none()
                || report.dynamic_range_dr.is_none();

            if needs_telemetry {
                if let Some((telemetry, spec)) = inspect_symphonia_subrange_telemetry(
                    path,
                    report.container_bit_depth,
                    start_opt,
                    end_opt,
                ) {
                    report.ultrasonic_spectrum = Some(spec);
                    if telemetry.total_samples > 0 {
                        report.peak_dbfs = Some(linear_to_dbfs(telemetry.global_max_abs));
                        let rms =
                            (telemetry.global_sum_sq / (telemetry.total_samples as f64)).sqrt();
                        report.rms_dbfs = Some(linear_to_dbfs(rms));
                        report.dynamic_range_dr =
                            compute_dynamic_range_dr(&telemetry.block_stats);
                        report.clipped_samples = telemetry.clipped_samples;

                        if report.purity_verdict != "lossy" && report.container_bit_depth >= 24 {
                            let enc = if report.container_bit_depth >= 32 {
                                PcmSampleEncoding::Signed32Le
                            } else {
                                PcmSampleEncoding::Signed24Le
                            };
                            let (eff_bits, verdict, label) =
                                classify_pcm_bit_depth(enc, telemetry.or_mask);
                            report.effective_bit_depth = eff_bits;
                            report.purity_verdict = verdict.to_string();
                            report.purity_label = if report.format == "FLAC"
                                && eff_bits < report.container_bit_depth
                                && verdict == "paddedContainer"
                            {
                                format!(
                                    "{}-bit FLAC 容器（有效位深 {}-bit）",
                                    report.container_bit_depth, eff_bits
                                )
                            } else if report.format == "FLAC" && eff_bits >= 24 {
                                format!("{}-bit FLAC 原生无损音源", report.container_bit_depth)
                            } else {
                                label.to_string()
                            };

                            // Decoded FLAC samples actually exercise the low-order bits of the
                            // 24/32-bit word: genuine native master, regardless of what the
                            // header-level wasted-bits scan suggested.
                            let low_bits_used = if report.container_bit_depth >= 32 {
                                (telemetry.or_mask & 0xFFFF) != 0
                            } else {
                                (telemetry.or_mask & 0xFF) != 0
                            };
                            if report.format == "FLAC" && low_bits_used {
                                report.effective_bit_depth = report.container_bit_depth;
                                report.purity_verdict = "trueMaster".to_string();
                                report.purity_label = format!(
                                    "{}-bit FLAC 原生无损音源",
                                    report.container_bit_depth
                                );
                            }
                        }
                    }
                } else if report.ultrasonic_spectrum.is_none() {
                    report.ultrasonic_spectrum = spectrum_fft::analyze_file_spectrum(path);
                }
            } else if report.ultrasonic_spectrum.is_none() {
                report.ultrasonic_spectrum = spectrum_fft::analyze_file_spectrum(path);
            }
        } else if report.ultrasonic_spectrum.is_none() {
            report.ultrasonic_spectrum = spectrum_fft::analyze_file_spectrum(path);
        }
    }

    // Intact <= 16-bit lossless PCM-family containers (genuine CD rips etc.) carry their full
    // word length by definition: never report them as zero-padded containers.
    let is_lossless_pcm_family = matches!(
        report.format.as_str(),
        "FLAC" | "WAV" | "AIFF" | "AIFC" | "ALAC"
    );
    if report.integrity_ok
        && is_lossless_pcm_family
        && report.purity_verdict != "lossy"
        && report.container_bit_depth > 0
        && report.container_bit_depth <= 16
    {
        report.effective_bit_depth = report.container_bit_depth;
        report.purity_verdict = "standardLossless".to_string();
        report.purity_label = if report.container_bit_depth == 16 && report.sample_rate == 44_100 {
            "标准 CD 无损带宽".to_string()
        } else {
            format!("{}-bit 标准无损", report.container_bit_depth)
        };
    }

    Ok(report)
}

fn format_dr_duration_clock(secs: f64) -> String {
    let total = if secs.is_finite() && secs > 0.0 {
        secs.round() as u64
    } else {
        0
    };
    let mins = total / 60;
    let rem = total % 60;
    format!("{mins:02}:{rem:02}")
}

/// Format a classic monospace `DR_Report.txt` acoustic archive string (strictly read-only,
/// zero ReplayGain or playback DSP intervention).
pub fn build_album_dr_report_txt(
    album_title: &str,
    artist: &str,
    format_summary: &str,
    official_album_dr: u8,
    tracks: &[AlbumDrTrackRow],
) -> String {
    let analyzed_at = chrono::Local::now().format("%Y-%m-%d %H:%M:%S");
    let mut out = String::with_capacity(512 + tracks.len() * 96);
    out.push_str("--------------------------------------------------------------------------------\n");
    out.push_str("HiResDesk Offline Acoustic Archive\n");
    out.push_str(&format!("Analyzed: {analyzed_at}\n"));
    out.push_str(&format!("Artist  : {}\n", artist.trim()));
    out.push_str(&format!("Album   : {}\n", album_title.trim()));
    if !format_summary.trim().is_empty() {
        out.push_str(&format!("Format  : {}\n", format_summary.trim()));
    }
    out.push_str("--------------------------------------------------------------------------------\n");
    out.push_str("DR         Peak         RMS          Bits    Duration   Track\n");
    out.push_str("--------------------------------------------------------------------------------\n");

    for row in tracks {
        let dr_col = row
            .dr_value
            .map(|d| format!("DR{d:<2}"))
            .unwrap_or_else(|| "--  ".to_string());
        let peak_col = row
            .peak_dbfs
            .map(|v| format!("{v:>6.2} dBFS"))
            .unwrap_or_else(|| "    -- dBFS".to_string());
        let rms_col = row
            .rms_dbfs
            .map(|v| format!("{v:>6.2} dBFS"))
            .unwrap_or_else(|| "    -- dBFS".to_string());
        let bits_col = if row.effective_bit_depth == 1 {
            "1-bit ".to_string()
        } else if row.effective_bit_depth > 0 {
            format!("{:>2}-bit", row.effective_bit_depth)
        } else {
            "  --  ".to_string()
        };
        let dur_col = format_dr_duration_clock(row.duration_secs);
        let prefix = if row.disc_no > 1 {
            format!("D{}-{:02}", row.disc_no, row.track_no)
        } else {
            format!("{:02}", row.track_no)
        };
        out.push_str(&format!(
            "{dr_col:<10} {peak_col:<12} {rms_col:<12} {bits_col:<7} {dur_col:<10} {prefix} - {}\n",
            row.title.trim()
        ));
    }

    out.push_str("--------------------------------------------------------------------------------\n");
    out.push_str(&format!("Number of tracks : {}\n", tracks.len()));
    if official_album_dr > 0 {
        out.push_str(&format!("Official Album DR: DR{official_album_dr}\n"));
    } else {
        out.push_str("Official Album DR: --\n");
    }
    out.push_str("================================================================================\n");
    out
}

/// Run bounded-RAM, cooperatively cancellable offline acoustic DR measurement across an entire
/// local album (`DR`, `Peak dBFS`, `RMS dBFS`, effective bit depth, and `DR_Report.txt`).
pub fn measure_album_dr<F>(
    album: &LocalAlbum,
    tracks: &[LocalTrack],
    control: &AlbumDrControl,
    mut on_progress: F,
) -> AppResult<AlbumDrReport>
where
    F: FnMut(AlbumDrProgressEvent),
{
    let total_tracks = tracks.len() as u32;
    let mut rows = Vec::with_capacity(tracks.len());
    let mut cancelled = false;

    on_progress(AlbumDrProgressEvent {
        album_id: album.id.clone(),
        done: 0,
        total: total_tracks,
        current_track: tracks.first().map(|t| t.title.clone()).unwrap_or_default(),
        running: true,
    });

    for (idx, tr) in tracks.iter().enumerate() {
        if control.is_cancelled() {
            cancelled = true;
            break;
        }

        let start_opt = if tr.start_secs > 0.0 || tr.end_secs.is_some() {
            Some(tr.start_secs)
        } else {
            None
        };
        let inspected = inspect_track_purity_with_cue(
            Path::new(&tr.file_path),
            tr.cue_path.as_deref(),
            start_opt,
            tr.end_secs,
        );

        let row = match inspected {
            Ok(rep) => AlbumDrTrackRow {
                track_id: tr.id.clone(),
                disc_no: tr.disc_no.max(1),
                track_no: tr.track_no,
                title: tr.title.clone(),
                duration_secs: tr.duration_secs,
                format: if rep.format.is_empty() {
                    tr.format.clone()
                } else {
                    rep.format
                },
                sample_rate: if rep.sample_rate > 0 {
                    rep.sample_rate
                } else {
                    tr.sample_rate
                },
                container_bit_depth: if rep.container_bit_depth > 0 {
                    rep.container_bit_depth
                } else {
                    tr.bit_depth
                },
                effective_bit_depth: rep.effective_bit_depth,
                dr_value: rep.dynamic_range_dr,
                peak_dbfs: rep.peak_dbfs,
                rms_dbfs: rep.rms_dbfs,
                clipped_samples: rep.clipped_samples,
            },
            Err(_) => AlbumDrTrackRow {
                track_id: tr.id.clone(),
                disc_no: tr.disc_no.max(1),
                track_no: tr.track_no,
                title: tr.title.clone(),
                duration_secs: tr.duration_secs,
                format: tr.format.clone(),
                sample_rate: tr.sample_rate,
                container_bit_depth: tr.bit_depth,
                effective_bit_depth: tr.bit_depth,
                dr_value: None,
                peak_dbfs: None,
                rms_dbfs: None,
                clipped_samples: 0,
            },
        };
        rows.push(row);

        on_progress(AlbumDrProgressEvent {
            album_id: album.id.clone(),
            done: (idx + 1) as u32,
            total: total_tracks,
            current_track: tr.title.clone(),
            running: (idx + 1) < tracks.len(),
        });
    }

    if cancelled {
        on_progress(AlbumDrProgressEvent {
            album_id: album.id.clone(),
            done: rows.len() as u32,
            total: total_tracks,
            current_track: String::new(),
            running: false,
        });
    }

    let valid_drs: Vec<u8> = rows.iter().filter_map(|r| r.dr_value).collect();
    let (mean_dr, official_album_dr, min_dr, max_dr) = if valid_drs.is_empty() {
        (0.0, 0, 0, 0)
    } else {
        let sum: u64 = valid_drs.iter().map(|&d| d as u64).sum();
        let mean = (sum as f64) / (valid_drs.len() as f64);
        let official = mean.round().clamp(1.0, 24.0) as u8;
        let min_v = *valid_drs.iter().min().unwrap_or(&0);
        let max_v = *valid_drs.iter().max().unwrap_or(&0);
        (round_2dp(mean), official, min_v, max_v)
    };

    let format_summary = if album.sample_rate >= 2_822_400 {
        format!(
            "{} · 1-bit / {:.2} MHz",
            dsd_tier_label(album.sample_rate),
            (album.sample_rate as f64) / 1_000_000.0
        )
    } else if album.sample_rate > 0 {
        let rate_label = if album.sample_rate % 1000 == 0 {
            format!("{} kHz", album.sample_rate / 1000)
        } else {
            format!("{:.1} kHz", (album.sample_rate as f64) / 1000.0)
        };
        format!("{}-bit / {rate_label} {}", album.bit_depth, album.format_badge)
    } else {
        album.format_badge.clone()
    };

    let report_text = build_album_dr_report_txt(
        &album.title,
        &album.artist,
        &format_summary,
        official_album_dr,
        &rows,
    );

    Ok(AlbumDrReport {
        album_id: album.id.clone(),
        album_title: album.title.clone(),
        artist: album.artist.clone(),
        folder_path: album.folder_path.clone(),
        format_summary,
        official_album_dr,
        mean_dr,
        min_dr,
        max_dr,
        scanned_tracks: rows.len() as u32,
        total_tracks,
        cancelled,
        tracks: rows,
        report_text,
    })
}

/// Export a formatted `DR_Report.txt` file into the album directory (or sibling directory when
/// the album path points to a single `.iso` image file).
pub fn export_album_dr_report_txt(album_folder: &Path, report_text: &str) -> AppResult<PathBuf> {
    let target_dir = if album_folder.is_dir() {
        album_folder.to_path_buf()
    } else if let Some(parent) = album_folder.parent().filter(|p| p.is_dir()) {
        parent.to_path_buf()
    } else {
        return Err(AppError::NotFound(format!(
            "专辑目录不存在，无法导出 DR_Report.txt: {}",
            album_folder.display()
        )));
    };
    let dest = target_dir.join("DR_Report.txt");
    fs::write(&dest, report_text.as_bytes())?;
    Ok(dest)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use tempfile::tempdir;

    fn write_wav_raw_samples(
        path: &Path,
        sample_rate: u32,
        channels: u16,
        bits_per_sample: u16,
        raw_payload: &[u8],
    ) {
        let bytes_per_sample = (bits_per_sample / 8) as u32;
        let block_align = channels * (bits_per_sample / 8);
        let byte_rate = sample_rate * channels as u32 * bytes_per_sample;
        let data_size = raw_payload.len() as u32;
        let riff_size = 36 + data_size;

        let mut f = File::create(path).expect("create test wav");
        f.write_all(b"RIFF").unwrap();
        f.write_all(&riff_size.to_le_bytes()).unwrap();
        f.write_all(b"WAVE").unwrap();
        f.write_all(b"fmt ").unwrap();
        f.write_all(&16u32.to_le_bytes()).unwrap();
        f.write_all(&1u16.to_le_bytes()).unwrap();
        f.write_all(&channels.to_le_bytes()).unwrap();
        f.write_all(&sample_rate.to_le_bytes()).unwrap();
        f.write_all(&byte_rate.to_le_bytes()).unwrap();
        f.write_all(&block_align.to_le_bytes()).unwrap();
        f.write_all(&bits_per_sample.to_le_bytes()).unwrap();
        f.write_all(b"data").unwrap();
        f.write_all(&data_size.to_le_bytes()).unwrap();
        f.write_all(raw_payload).unwrap();
    }

    #[test]
    fn test_wav_true_24bit_master_and_attached_ultrasonic_spectrum() {
        let dir = tempdir().unwrap();
        let wav_path = dir.path().join("true_24bit_96k.wav");

        let frames = 48usize * 128;
        let mut payload = Vec::with_capacity(frames * 2 * 3);
        for i in 0..frames {
            let t = (i as f64) / 96_000.0;
            let sig = 0.35 * (std::f64::consts::TAU * 3_000.0 * t).sin()
                + 0.15 * (std::f64::consts::TAU * 32_000.0 * t).sin();
            let s = (sig * 8_388_607.0).round() as i32;
            let bytes = s.to_le_bytes();
            payload.extend_from_slice(&bytes[0..3]);
            payload.extend_from_slice(&bytes[0..3]);
        }
        write_wav_raw_samples(&wav_path, 96_000, 2, 24, &payload);

        let report = inspect_track_purity(&wav_path).unwrap();
        assert_eq!(report.container_bit_depth, 24);
        assert_eq!(report.effective_bit_depth, 24);
        assert_eq!(report.purity_verdict, "trueMaster");
        assert!(report.integrity_ok);
        let spec = report
            .ultrasonic_spectrum
            .as_ref()
            .expect("ultrasonic_spectrum must be attached");
        assert_eq!(spec.bins_dbfs.len(), 48);
        assert_eq!(spec.verdict, "nativeHiRes");
    }

    #[test]
    fn test_wav_fake_24bit_padded_16bit() {
        let dir = tempdir().unwrap();
        let padded_path = dir.path().join("fake_24bit.wav");
        let mut payload = Vec::with_capacity(2048 * 3);
        for i in 0..2048usize {
            let s16 = (0.7 * ((i as f64) * 0.12).sin() * 32_767.0).round() as i16;
            let s24 = (s16 as i32) << 8;
            payload.extend_from_slice(&s24.to_le_bytes()[0..3]);
        }
        write_wav_raw_samples(&padded_path, 48_000, 1, 24, &payload);

        let report = inspect_track_purity(&padded_path).unwrap();
        assert_eq!(report.container_bit_depth, 24);
        assert_eq!(report.effective_bit_depth, 16);
        assert_eq!(report.purity_verdict, "paddedContainer");
    }

    #[test]
    fn test_cue_virtual_track_range_isolates_padded_vs_true_24bit_master() {
        let dir = tempdir().unwrap();
        let cue_wav = dir.path().join("cue_mixed_96k.wav");

        let sr = 96_000usize;
        let mut payload = Vec::with_capacity(sr * 2 * 3);
        // Track 1 (0.0..1.0s): 16-bit zero-padded into 24-bit, only 3 kHz + 12 kHz (suspectedUpsample)
        for i in 0..sr {
            let t = (i as f64) / (sr as f64);
            let sig = 0.40 * (std::f64::consts::TAU * 3_000.0 * t).sin()
                + 0.20 * (std::f64::consts::TAU * 12_000.0 * t).sin();
            let s16 = (sig * 32_767.0).round() as i16;
            let s24 = (s16 as i32) << 8;
            payload.extend_from_slice(&s24.to_le_bytes()[0..3]);
        }
        // Track 2 (1.0..2.0s): true 24-bit with 32 kHz ultrasonic harmonic (trueMaster + nativeHiRes)
        for i in 0..sr {
            let t = (i as f64) / (sr as f64);
            let sig = 0.35 * (std::f64::consts::TAU * 3_000.0 * t).sin()
                + 0.20 * (std::f64::consts::TAU * 32_000.0 * t).sin();
            let s24 = (sig * 8_388_607.0).round() as i32;
            payload.extend_from_slice(&s24.to_le_bytes()[0..3]);
        }
        write_wav_raw_samples(&cue_wav, 96_000, 1, 24, &payload);

        let r1 = inspect_track_purity_range(&cue_wav, Some(0.0), Some(1.0)).unwrap();
        assert_eq!(r1.total_frames, 96_000);
        assert_eq!(r1.effective_bit_depth, 16);
        assert_eq!(r1.purity_verdict, "paddedContainer");
        assert_eq!(
            r1.ultrasonic_spectrum.as_ref().unwrap().verdict,
            "suspectedUpsample"
        );

        let r2 = inspect_track_purity_range(&cue_wav, Some(1.0), Some(2.0)).unwrap();
        assert_eq!(r2.total_frames, 96_000);
        assert_eq!(r2.effective_bit_depth, 24);
        assert_eq!(r2.purity_verdict, "trueMaster");
        assert_eq!(
            r2.ultrasonic_spectrum.as_ref().unwrap().verdict,
            "nativeHiRes"
        );
    }

    #[test]
    fn test_sacd_iso_virtual_uri_reports_scarlet_book_dsd64_purity() {
        let dir = tempdir().unwrap();
        let iso_path = dir.path().join("scarlet_master.iso");

        let total_sectors = 545usize;
        let mut img = vec![0x69u8; total_sectors * 2048];
        let mtoc = &mut img[510 * 2048..511 * 2048];
        mtoc.fill(0);
        mtoc[0..8].copy_from_slice(b"SACDMTOC");
        mtoc[64..68].copy_from_slice(&520u32.to_be_bytes());
        mtoc[82..84].copy_from_slice(&4u16.to_be_bytes());

        let twoch = &mut img[520 * 2048..521 * 2048];
        twoch.fill(0);
        twoch[0..8].copy_from_slice(b"TWOCHTOC");
        twoch[10..12].copy_from_slice(&4u16.to_be_bytes());
        twoch[16..20].copy_from_slice(&2_822_400u32.to_be_bytes());
        twoch[20] = 2;
        twoch[21] = 2;
        twoch[69] = 2;

        let trl1 = &mut img[521 * 2048..522 * 2048];
        trl1.fill(0);
        trl1[0..8].copy_from_slice(b"SACDTRL1");
        trl1[8..12].copy_from_slice(&530u32.to_be_bytes());
        trl1[8 + 255 * 4..8 + 255 * 4 + 4].copy_from_slice(&6u32.to_be_bytes());
        trl1[12..16].copy_from_slice(&536u32.to_be_bytes());
        trl1[8 + 255 * 4 + 4..8 + 255 * 4 + 8].copy_from_slice(&8u32.to_be_bytes());
        fs::write(&iso_path, img).unwrap();

        let virtual_uri = format!("sacd-iso://{}#track=2", iso_path.display());
        let rep = inspect_track_purity_range(Path::new(&virtual_uri), None, None).unwrap();
        assert_eq!(rep.file_path, virtual_uri);
        assert_eq!(rep.format, "DSD64");
        assert_eq!(rep.container_bit_depth, 1);
        assert_eq!(rep.effective_bit_depth, 1);
        assert_eq!(rep.purity_verdict, "dsd1Bit");
        assert_eq!(rep.sample_rate, 2_822_400);
        assert_eq!(rep.channels, 2);
        assert_eq!(rep.total_frames, 8 * 8192);
        assert!(rep.integrity_ok);
        assert_eq!(
            rep.ultrasonic_spectrum.as_ref().unwrap().verdict,
            "dsdNative1Bit"
        );
    }
}
