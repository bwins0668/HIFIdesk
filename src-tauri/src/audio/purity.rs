use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

use chrono::Utc;
use lofty::file::{AudioFile, FileType, TaggedFileExt};
use lofty::probe::Probe;
use serde::{Deserialize, Serialize};

use crate::audio::cue_splitter::{
    align_cue_frame_index, probe_lossless_pcm_spec, stream_lossless_pcm_le_range,
};
use crate::audio::mpv::dsd_tier_label;
use crate::audio::sacd_iso::{parse_sacd_track_uri, SacdVirtualDsfReader};
use crate::db::Database;
use crate::error::{AppError, AppResult};
use crate::models::{AlbumDrReport, AlbumDrTrackEntry, LocalTrack};

const FULL_SCAN_THRESHOLD_BYTES: u64 = 2 * 1024 * 1024;
const MAX_SAMPLE_WINDOWS: usize = 48;
const SAMPLE_WINDOW_BYTES: usize = 16 * 1024;
const FLAC_SCAN_WINDOW_BYTES: usize = 128 * 1024;
const MIN_LINEAR_AMPLITUDE: f64 = 1e-7;
const CLIPPING_THRESHOLD: f64 = 0.9999;

/// Read-only audiophile master purity & integrity report matching `src/types/ipc.ts`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MasterPurityReport {
    pub file_path: String,
    pub format: String,
    pub container_bit_depth: u16,
    pub effective_bit_depth: u16,
    pub purity_verdict: String, // "trueMaster" | "paddedContainer" | "dsd1Bit" | "standardLossless" | "lossy" | "corrupted"
    pub purity_label: String,
    pub sample_rate: u32,
    pub channels: u16,
    pub total_frames: u64,
    pub dynamic_range_dr: Option<u8>,
    pub peak_dbfs: Option<f64>,
    pub rms_dbfs: Option<f64>,
    pub clipped_samples: u64,
    pub integrity_ok: bool,
    pub integrity_detail: String,
    #[serde(default)]
    pub spectrum: Option<crate::audio::spectrum_audit::UltrasonicSpectrumReport>,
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

    if exponent == 0 && mantissa == 0 {
        return 0.0;
    }
    if exponent == 0x7FFF {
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
///
/// Uses the second-highest block peak and the RMS of the loudest 20% blocks:
/// `(top_20pct_block_rms_dbfs - second_highest_peak_dbfs).abs().round().clamp(1.0, 24.0) as u8`.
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

fn classify_integer_bit_depth(
    container_bits: u16,
    or_mask: u32,
) -> (u16, &'static str, &'static str) {
    match container_bits {
        24 => {
            if (or_mask & 0xFF) == 0 && or_mask != 0 {
                (16, "paddedContainer", "容器 24-bit / 实测有效 16-bit（低 8 位补零）")
            } else if (or_mask & 0x0F) == 0 && or_mask != 0 {
                (20, "trueMaster", "20-bit 母带（封装于 24-bit 容器）")
            } else {
                (24, "trueMaster", "24-bit 原生无损")
            }
        }
        32 => {
            if (or_mask & 0xFFFF) == 0 && or_mask != 0 {
                (16, "paddedContainer", "容器 32-bit / 实测有效 16-bit（低 16 位补零）")
            } else if (or_mask & 0x0FFF) == 0 && or_mask != 0 {
                (20, "paddedContainer", "容器 32-bit / 实测有效 20-bit（低 12 位补零）")
            } else if (or_mask & 0xFF) == 0 && or_mask != 0 {
                (24, "paddedContainer", "容器 32-bit / 实测有效 24-bit（低 8 位补零）")
            } else {
                (32, "trueMaster", "32-bit 原生无损")
            }
        }
        20 => {
            if (or_mask & 0x0F) == 0 && or_mask != 0 {
                (16, "paddedContainer", "容器 20-bit / 实测有效 16-bit（低 4 位补零）")
            } else {
                (20, "trueMaster", "20-bit 原生无损")
            }
        }
        16 => (16, "standardLossless", "16-bit 标准无损"),
        8 => (8, "standardLossless", "8-bit 无损 PCM"),
        other => (other, "standardLossless", "标准无损 PCM"),
    }
}

fn classify_pcm_bit_depth(
    encoding: PcmSampleEncoding,
    or_mask: u32,
) -> (u16, &'static str, &'static str) {
    let container_bits = encoding.container_bit_depth();
    if encoding.is_float() {
        return match container_bits {
            64 => (64, "trueMaster", "64-bit 浮点原生无损"),
            _ => (32, "trueMaster", "32-bit 浮点原生无损"),
        };
    }

    classify_integer_bit_depth(container_bits, or_mask)
}

fn accumulate_flac_decoded_frames(
    frames: &[crate::audio::spectrum_audit::FlacDecodedIntFrame],
    telemetry: &mut PcmTelemetry,
) {
    for frame in frames {
        let bps = frame.bits_per_sample;
        if !(4..=32).contains(&bps) || frame.channels.is_empty() {
            continue;
        }
        let scale = (1u64 << (bps - 1)) as f64;
        let bit_mask: u32 = if bps == 32 {
            u32::MAX
        } else {
            (1u32 << bps) - 1
        };

        let mut block_max_abs = 0.0_f64;
        let mut block_sum_sq = 0.0_f64;
        let mut block_count = 0u64;
        let mut block_clipped = 0u64;
        let mut block_or_mask = 0u32;

        for ch_samples in &frame.channels {
            for &raw_s in ch_samples {
                block_or_mask |= (raw_s as u32) & bit_mask;
                let norm = (raw_s as f64) / scale;
                let a = norm.abs();
                if a > block_max_abs {
                    block_max_abs = a;
                }
                if a >= CLIPPING_THRESHOLD {
                    block_clipped += 1;
                }
                block_sum_sq += norm * norm;
                block_count += 1;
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
        spectrum: None,
    }
}

// ============================================================================
// 1. RIFF / RF64 WAV Inspector
// ============================================================================

fn inspect_wav(
    file: &mut File,
    file_size: u64,
    file_path: String,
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
    let total_frames = actual_data / frame_align;
    let container_bit_depth = encoding.container_bit_depth();

    if declared_data_size == 0 || total_frames == 0 {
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
            spectrum: None,
        });
    }

    let telemetry = sample_pcm_telemetry(file, data_offset, actual_data, frame_align, encoding)?;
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
        (
            base_verdict.to_string(),
            base_label.to_string(),
            format!("{kind} 头与 data 区块完整（{actual_data} 字节）"),
        )
    } else if data_truncated {
        (
            "corrupted".to_string(),
            "音频数据截断（文件不完整）".to_string(),
            format!("WAV data 区块截断（声明 {declared_data_size} 字节，实存 {avail_data} 字节）"),
        )
    } else {
        (
            "corrupted".to_string(),
            "容器长度声明不匹配（文件可能截断）".to_string(),
            format!("WAV RIFF 容器头声明长度超过实际文件大小（实存 {file_size} 字节）"),
        )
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
        spectrum: None,
    })
}

// ============================================================================
// 2. AIFF / AIFC Inspector
// ============================================================================

fn inspect_aiff(
    file: &mut File,
    file_size: u64,
    file_path: String,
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
    let mut ssnd_info: Option<(u64, u64, u64)> = None; // (audio_offset, declared_audio_bytes, ssnd_chunk_end)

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
            spectrum: None,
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
            spectrum: None,
        });
    }

    let telemetry =
        sample_pcm_telemetry(file, audio_offset, target_pcm_bytes, frame_align, encoding)?;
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
        (
            base_verdict.to_string(),
            base_label.to_string(),
            format!("{format_label} COMM 与 SSND 区块完整（{target_pcm_bytes} 字节）"),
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

    Ok(MasterPurityReport {
        file_path,
        format: format_label.to_string(),
        container_bit_depth,
        effective_bit_depth,
        purity_verdict,
        purity_label,
        sample_rate,
        channels,
        total_frames: if num_sample_frames > 0 && integrity_ok {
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
        spectrum: None,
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
    // Bit 7 (MSB) MUST be zero pad bit.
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

    // Unary-coded `(wasted_bits - 1)` zero bits followed by a single `1` bit.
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

    // 14-bit sync code `0xFFF8` (fixed) or `0xFFF9` (variable).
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
        let block_len =
            ((hdr[1] as u64) << 16) | ((hdr[2] as u64) << 8) | (hdr[3] as u64);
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

                if sample_rate > 0 && (4..=32).contains(&bits_per_sample) && (1..=8).contains(&channels)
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
            spectrum: None,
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
            spectrum: None,
        });
    }

    let mut min_wasted_bits: Option<u16> = None;
    let mut active_subframes_seen = 0usize;
    let flac_basic = crate::audio::spectrum_audit::FlacBasicInfo {
        sample_rate: info.sample_rate,
        channels: info.channels,
        bits_per_sample: info.bits_per_sample,
        total_samples: info.total_samples,
    };
    let mut decoded_telemetry = PcmTelemetry::default();
    let mut decoded_full_frames_count = 0usize;

    let (start_has_frame, middle_ok, end_ok, total_verified_frames) =
        if audio_bytes <= (FLAC_SCAN_WINDOW_BYTES as u64) * 4 {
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
            let decoded = crate::audio::spectrum_audit::decode_flac_int_frames_from_slice(
                valid_buf,
                &flac_basic,
                24,
            );
            decoded_full_frames_count += decoded.len();
            accumulate_flac_decoded_frames(&decoded, &mut decoded_telemetry);
            (start_ok, true, true, frames)
        } else {
            let mut buf = vec![0u8; FLAC_SCAN_WINDOW_BYTES];

            // Start region
            let got_start = read_window_bytes(file, audio_offset, &mut buf)?;
            let start_ok = parse_flac_frame_header_at(&buf[..got_start], 0, info).is_some();
            let start_frames = scan_flac_window(
                &buf[..got_start],
                info,
                &mut min_wasted_bits,
                &mut active_subframes_seen,
            );

            // Middle region
            let mid_off = audio_offset
                + (audio_bytes / 2).saturating_sub((FLAC_SCAN_WINDOW_BYTES / 2) as u64);
            let got_mid = read_window_bytes(file, mid_off, &mut buf)?;
            let mid_frames = scan_flac_window(
                &buf[..got_mid],
                info,
                &mut min_wasted_bits,
                &mut active_subframes_seen,
            );

            // End region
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

            // Multi-point RFC 9639 full-frame integer PCM decoding across 10%..90% of stream
            // to compute true decoded `or_mask`, `effective_bit_depth`, Peak/RMS dBFS, & DR!
            let interior_start = ((audio_bytes as f64) * 0.10) as u64;
            let interior_span = (((audio_bytes as f64) * 0.80) as u64).max(1);
            let decode_windows = 6usize;
            for w in 0..decode_windows {
                let rel = interior_start
                    + (w as u128 * interior_span as u128 / decode_windows as u128) as u64;
                let off = (audio_offset + rel).min(file_size.saturating_sub(8));
                let max_avail = file_size.saturating_sub(off);
                let to_read = (FLAC_SCAN_WINDOW_BYTES as u64).min(max_avail) as usize;
                if to_read >= 16 {
                    let got_w = read_window_bytes(file, off, &mut buf[..to_read])?;
                    let decoded = crate::audio::spectrum_audit::decode_flac_int_frames_from_slice(
                        &buf[..got_w],
                        &flac_basic,
                        3,
                    );
                    decoded_full_frames_count += decoded.len();
                    accumulate_flac_decoded_frames(&decoded, &mut decoded_telemetry);
                }
            }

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
            spectrum: None,
        });
    }

    // Prefer true decoded PCM integer `or_mask` whenever >= 1 complete RFC 9639 frame decoded
    // (catches 16-bit audio zero-padded into 24/32-bit FLAC even when `wasted_bits` flag is 0!).
    // Falls back to subframe header `wasted_bits` only for header-only synthetic mock fixtures.
    let (effective_bit_depth, purity_verdict, purity_label, detected_pad_bits) =
        if decoded_full_frames_count > 0 && decoded_telemetry.total_samples > 0 {
            let (eff_bits, verdict_code, _) =
                classify_integer_bit_depth(info.bits_per_sample, decoded_telemetry.or_mask);
            let pad_bits = info.bits_per_sample.saturating_sub(eff_bits);
            let label = if verdict_code == "paddedContainer" {
                format!(
                    "容器 {}-bit / 实测有效 {}-bit（低 {} 位补零）",
                    info.bits_per_sample, eff_bits, pad_bits
                )
            } else if info.bits_per_sample >= 24 && eff_bits < info.bits_per_sample {
                format!(
                    "{}-bit 原生无损（封装于 {}-bit 容器）",
                    eff_bits, info.bits_per_sample
                )
            } else if info.bits_per_sample >= 24 {
                format!("{}-bit 原生无损", info.bits_per_sample)
            } else {
                format!("{}-bit 标准无损", info.bits_per_sample)
            };
            (eff_bits, verdict_code.to_string(), label, pad_bits)
        } else {
            let detected_wasted = if active_subframes_seen > 0 {
                min_wasted_bits.unwrap_or(0)
            } else {
                0
            };
            let eff_bits = info.bits_per_sample.saturating_sub(detected_wasted).max(1);
            let pad_bits = info.bits_per_sample.saturating_sub(eff_bits);
            let (verdict_code, label) = if info.bits_per_sample >= 24 && detected_wasted >= 8 {
                (
                    "paddedContainer".to_string(),
                    format!(
                        "容器 {}-bit / 实测有效 {}-bit（低 {} 位补零）",
                        info.bits_per_sample, eff_bits, pad_bits
                    ),
                )
            } else if info.bits_per_sample >= 24 && detected_wasted >= 4 {
                (
                    "trueMaster".to_string(),
                    format!(
                        "{}-bit 原生无损（封装于 {}-bit 容器）",
                        eff_bits, info.bits_per_sample
                    ),
                )
            } else if info.bits_per_sample >= 24 {
                (
                    "trueMaster".to_string(),
                    format!("{}-bit 原生无损", info.bits_per_sample),
                )
            } else {
                (
                    "standardLossless".to_string(),
                    format!("{}-bit 标准无损", info.bits_per_sample),
                )
            };
            (eff_bits, verdict_code, label, detected_wasted)
        };

    let peak_dbfs = if decoded_telemetry.total_samples > 0 {
        Some(linear_to_dbfs(decoded_telemetry.global_max_abs))
    } else {
        None
    };
    let rms_dbfs = if decoded_telemetry.total_samples > 0 {
        let rms =
            (decoded_telemetry.global_sum_sq / (decoded_telemetry.total_samples as f64)).sqrt();
        Some(linear_to_dbfs(rms))
    } else {
        None
    };
    let dynamic_range_dr = if !decoded_telemetry.block_stats.is_empty() {
        compute_dynamic_range_dr(&decoded_telemetry.block_stats)
    } else {
        None
    };

    let integrity_detail = if info.has_md5 {
        if detected_pad_bits > 0 {
            format!(
                "FLAC STREAMINFO MD5 已登记 · 帧同步完整（PCM 解码检出 {detected_pad_bits} bit 补零）"
            )
        } else {
            "FLAC STREAMINFO MD5 已登记 · 帧同步完整".to_string()
        }
    } else if detected_pad_bits > 0 {
        format!(
            "FLAC 帧同步完整（未写入 STREAMINFO MD5 · PCM 解码检出 {detected_pad_bits} bit 补零）"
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
        dynamic_range_dr,
        peak_dbfs,
        rms_dbfs,
        clipped_samples: decoded_telemetry.clipped_samples,
        integrity_ok: true,
        integrity_detail,
        spectrum: None,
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
            purity_label: "1-bit DSD 原生位流".to_string(),
            sample_rate,
            channels: channels.min(u16::MAX as u32) as u16,
            total_frames: sample_count,
            dynamic_range_dr: None,
            peak_dbfs: None,
            rms_dbfs: None,
            clipped_samples: 0,
            integrity_ok: false,
            integrity_detail: "Sony DSF 缺少 data 数据区块头".to_string(),
            spectrum: None,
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
        format!(
            "Sony DSF data 区块不完整（声明尾偏移 {data_end}，实际文件 {file_size} 字节）"
        )
    };

    Ok(MasterPurityReport {
        file_path,
        format: format_label,
        container_bit_depth: 1,
        effective_bit_depth: 1,
        purity_verdict: "dsd1Bit".to_string(),
        purity_label: "1-bit DSD 原生位流".to_string(),
        sample_rate,
        channels: channels.min(u16::MAX as u32) as u16,
        total_frames: sample_count,
        dynamic_range_dr: None,
        peak_dbfs: None,
        rms_dbfs: None,
        clipped_samples: 0,
        integrity_ok: size_ok,
        integrity_detail,
        spectrum: None,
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
    let mut audio_chunk: Option<(u64, u64)> = None; // (data_start, chunk_size)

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
        purity_label: "1-bit DSD 原生位流".to_string(),
        sample_rate,
        channels,
        total_frames,
        dynamic_range_dr: None,
        peak_dbfs: None,
        rms_dbfs: None,
        clipped_samples: 0,
        integrity_ok,
        integrity_detail,
        spectrum: None,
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
            spectrum: None,
        };
    }

    let container_bd = if bit_depth > 0 { bit_depth } else { 16 };
    let (purity_verdict, purity_label) = if container_bd >= 24 {
        (
            "trueMaster".to_string(),
            format!("{container_bd}-bit {format_name} 原生无损"),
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
        spectrum: None,
    }
}

// ============================================================================
// Public Entry Point (100% Read-Only Diagnostics)
// ============================================================================

/// Inspect an audio file on disk in strictly read-only mode to verify container integrity,
/// true effective bit-depth (detecting 16-bit zero-padded 24/32-bit containers), Peak/RMS dBFS,
/// clipping, and Dynamic Range (DR).
pub fn inspect_track_purity(path: &Path) -> AppResult<MasterPurityReport> {
    let meta = fs::metadata(path).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            AppError::NotFound(format!("音频文件不存在: {}", path.display()))
        } else {
            AppError::Io(format!("读取音频文件元数据失败 '{}': {}", path.display(), e))
        }
    })?;

    if !meta.is_file() {
        return Err(AppError::InvalidInput(format!(
            "路径不是有效的音频文件: {}",
            path.display()
        )));
    }

    let file_size = meta.len();
    let file_path = path.to_string_lossy().into_owned();
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_uppercase())
        .unwrap_or_default();

    if file_size < 12 {
        return Ok(build_corrupted_report(
            file_path,
            if ext.is_empty() { "AUDIO" } else { &ext },
            format!("文件体积过小（{file_size} 字节），缺少有效音频容器头"),
        ));
    }

    let mut file = File::open(path)?;
    let mut magic = [0u8; 16];
    let magic_len = read_window_bytes(&mut file, 0, &mut magic)?;

    let mut report = if magic_len >= 12
        && (&magic[0..4] == b"RIFF" || &magic[0..4] == b"RF64")
        && &magic[8..12] == b"WAVE"
    {
        // 1. RIFF / RF64 WAV
        inspect_wav(&mut file, file_size, file_path)?
    } else if magic_len >= 12
        && &magic[0..4] == b"FORM"
        && (&magic[8..12] == b"AIFF" || &magic[8..12] == b"AIFC")
    {
        // 2. AIFF / AIFC
        inspect_aiff(&mut file, file_size, file_path)?
    } else if magic_len >= 4 && &magic[0..4] == b"fLaC" {
        // 3. FLAC (native `fLaC`)
        inspect_flac(&mut file, file_size, 0, file_path)?
    } else if magic_len >= 10 && &magic[0..3] == b"ID3" {
        // 3b. ID3v2-prefixed `fLaC`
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
            inspect_flac(&mut file, file_size, id3_len, file_path)?
        } else {
            inspect_lofty_fallback(path, file_size, file_path)
        }
    } else if magic_len >= 4 && &magic[0..4] == b"DSD " {
        // 4a. Sony `.dsf`
        inspect_dsf(&mut file, file_size, file_path)?
    } else if magic_len >= 16 && &magic[0..4] == b"FRM8" && &magic[12..16] == b"DSD " {
        // 4b. Philips `.dff`
        inspect_dff(&mut file, file_size, file_path)?
    } else {
        // 5. Fallback via `lofty::probe::Probe::open(path)`
        inspect_lofty_fallback(path, file_size, file_path)
    };

    if report.integrity_ok {
        report.spectrum = crate::audio::spectrum_audit::analyze_file_spectrum(path);
    }

    Ok(report)
}

// ============================================================================
// Whole-Album Dynamic Range (DR) Measurement & `DR_Report.txt` Export
// ============================================================================

const DSD_METER_FULL_SCAN_BYTES_PER_CH: u64 = 128 * 1024;
const DSD_METER_WINDOW_SUPERBLOCKS: u64 = 4;

#[derive(Debug, Default, Clone, Copy)]
struct DsdMeteringResult {
    dynamic_range_dr: Option<u8>,
    peak_dbfs: Option<f64>,
    rms_dbfs: Option<f64>,
    clipped_samples: u64,
}

fn read_reader_window<R: Read + Seek>(
    reader: &mut R,
    offset: u64,
    buf: &mut [u8],
) -> AppResult<usize> {
    if buf.is_empty() {
        return Ok(0);
    }
    reader.seek(SeekFrom::Start(offset))?;
    let mut total = 0usize;
    while total < buf.len() {
        match reader.read(&mut buf[total..]) {
            Ok(0) => break,
            Ok(n) => total += n,
            Err(ref e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(AppError::from(e)),
        }
    }
    Ok(total)
}

/// Decimate raw 1-bit DSD bytes into a read-only PCM envelope solely for acoustic DR/Peak/RMS metering.
/// Uses bit-order-invariant popcount averaging followed by a unity-DC `[0.25, 0.5, 0.25]` low-pass filter
/// to suppress ultrasonic Sigma-Delta noise shaping.
fn decimate_dsd_bytes_to_envelope(bytes: &[u8], decim_bytes: usize, out: &mut Vec<f64>) {
    out.clear();
    let step = decim_bytes.max(1);
    let num_raw = bytes.len() / step;
    if num_raw == 0 {
        return;
    }
    let total_bits = (step * 8) as f64;
    let mut raw = Vec::with_capacity(num_raw);
    for chunk in bytes.chunks_exact(step) {
        let mut ones: u32 = 0;
        for &b in chunk {
            ones += b.count_ones();
        }
        let val = ((2.0 * (ones as f64)) - total_bits) / total_bits;
        raw.push(val);
    }
    if raw.len() >= 3 {
        out.reserve(raw.len() - 2);
        for i in 1..(raw.len() - 1) {
            out.push(0.25 * raw[i - 1] + 0.5 * raw[i] + 0.25 * raw[i + 1]);
        }
    } else {
        out.extend_from_slice(&raw);
    }
}

fn push_float_channels_block(channel_pcm: &[Vec<f64>], telemetry: &mut PcmTelemetry) {
    let mut block_max_abs = 0.0_f64;
    let mut block_sum_sq = 0.0_f64;
    let mut block_count = 0u64;
    let mut block_clipped = 0u64;

    for ch in channel_pcm {
        for &s in ch {
            if !s.is_finite() {
                continue;
            }
            let a = s.abs();
            if a > block_max_abs {
                block_max_abs = a;
            }
            if a >= CLIPPING_THRESHOLD {
                block_clipped += 1;
            }
            block_sum_sq += s * s;
            block_count += 1;
        }
    }

    if block_max_abs > telemetry.global_max_abs {
        telemetry.global_max_abs = block_max_abs;
    }
    telemetry.global_sum_sq += block_sum_sq;
    telemetry.total_samples += block_count;
    telemetry.clipped_samples += block_clipped;
    if block_count > 0 {
        let rms = (block_sum_sq / (block_count as f64)).sqrt();
        telemetry.block_stats.push((block_max_abs, rms));
    }
}

fn finalize_dsd_metering(telemetry: &PcmTelemetry) -> DsdMeteringResult {
    if telemetry.total_samples == 0 || telemetry.global_max_abs <= 1e-6 {
        return DsdMeteringResult::default();
    }
    let peak_dbfs = Some(linear_to_dbfs(telemetry.global_max_abs));
    let rms = (telemetry.global_sum_sq / (telemetry.total_samples as f64)).sqrt();
    let rms_dbfs = Some(linear_to_dbfs(rms));
    let dynamic_range_dr = compute_dynamic_range_dr(&telemetry.block_stats);
    DsdMeteringResult {
        dynamic_range_dr,
        peak_dbfs,
        rms_dbfs,
        clipped_samples: telemetry.clipped_samples,
    }
}

fn measure_dsf_stream_metering<R: Read + Seek>(
    reader: &mut R,
    stream_len: u64,
) -> AppResult<DsdMeteringResult> {
    let mut dsd_hdr = [0u8; 28];
    if read_reader_window(reader, 0, &mut dsd_hdr)? < 28 || &dsd_hdr[0..4] != b"DSD " {
        return Ok(DsdMeteringResult::default());
    }
    let dsd_chunk_size = u64::from_le_bytes([
        dsd_hdr[4], dsd_hdr[5], dsd_hdr[6], dsd_hdr[7], dsd_hdr[8], dsd_hdr[9], dsd_hdr[10],
        dsd_hdr[11],
    ]);
    if dsd_chunk_size < 28 || dsd_chunk_size.saturating_add(52) > stream_len {
        return Ok(DsdMeteringResult::default());
    }

    let mut fmt = [0u8; 52];
    if read_reader_window(reader, dsd_chunk_size, &mut fmt)? < 52 || &fmt[0..4] != b"fmt " {
        return Ok(DsdMeteringResult::default());
    }
    let fmt_chunk_size = u64::from_le_bytes([
        fmt[4], fmt[5], fmt[6], fmt[7], fmt[8], fmt[9], fmt[10], fmt[11],
    ]);
    let channels = u32::from_le_bytes([fmt[24], fmt[25], fmt[26], fmt[27]]) as usize;
    let sample_rate = u32::from_le_bytes([fmt[28], fmt[29], fmt[30], fmt[31]]);
    let sample_count = u64::from_le_bytes([
        fmt[36], fmt[37], fmt[38], fmt[39], fmt[40], fmt[41], fmt[42], fmt[43],
    ]);
    let block_size_per_ch =
        u32::from_le_bytes([fmt[44], fmt[45], fmt[46], fmt[47]]).max(1) as usize;

    if channels == 0 || channels > 8 || sample_rate == 0 || sample_count < 64 {
        return Ok(DsdMeteringResult::default());
    }

    let data_offset = dsd_chunk_size.saturating_add(fmt_chunk_size);
    let mut data_hdr = [0u8; 12];
    if read_reader_window(reader, data_offset, &mut data_hdr)? < 12 || &data_hdr[0..4] != b"data" {
        return Ok(DsdMeteringResult::default());
    }
    let data_chunk_size = u64::from_le_bytes([
        data_hdr[4], data_hdr[5], data_hdr[6], data_hdr[7], data_hdr[8], data_hdr[9],
        data_hdr[10], data_hdr[11],
    ]);
    let payload_offset = data_offset.saturating_add(12);
    let payload_avail = data_chunk_size
        .saturating_sub(12)
        .min(stream_len.saturating_sub(payload_offset));
    let superblock_bytes = (block_size_per_ch as u64).saturating_mul(channels as u64);
    if superblock_bytes == 0 || payload_avail < superblock_bytes {
        return Ok(DsdMeteringResult::default());
    }

    let total_superblocks = payload_avail / superblock_bytes;
    let valid_bytes_per_ch = (sample_count / 8).min(total_superblocks * block_size_per_ch as u64);
    if valid_bytes_per_ch < 8 {
        return Ok(DsdMeteringResult::default());
    }

    let decim_bytes = (((sample_rate / 44_100).max(1)) / 8).clamp(1, 64) as usize;
    let mut telemetry = PcmTelemetry::default();

    if valid_bytes_per_ch <= DSD_METER_FULL_SCAN_BYTES_PER_CH {
        let mut ch_raw: Vec<Vec<u8>> = (0..channels)
            .map(|_| Vec::with_capacity(valid_bytes_per_ch as usize))
            .collect();
        let mut sb_buf = vec![0u8; superblock_bytes as usize];
        let needed_sbs = valid_bytes_per_ch.div_ceil(block_size_per_ch as u64);
        let mut remaining = valid_bytes_per_ch;

        for sb_idx in 0..needed_sbs.min(total_superblocks) {
            let off = payload_offset.saturating_add(sb_idx.saturating_mul(superblock_bytes));
            let got = read_reader_window(reader, off, &mut sb_buf)?;
            if got < superblock_bytes as usize {
                break;
            }
            let take = remaining.min(block_size_per_ch as u64) as usize;
            for (c, dst) in ch_raw.iter_mut().enumerate() {
                let start = c * block_size_per_ch;
                dst.extend_from_slice(&sb_buf[start..start + take]);
            }
            remaining = remaining.saturating_sub(take as u64);
        }

        let mut ch_env: Vec<Vec<f64>> = (0..channels).map(|_| Vec::new()).collect();
        for c in 0..channels {
            decimate_dsd_bytes_to_envelope(&ch_raw[c], decim_bytes, &mut ch_env[c]);
        }
        let min_len = ch_env.iter().map(Vec::len).min().unwrap_or(0);
        if min_len > 0 {
            let num_blocks = (min_len / 16).clamp(1, MAX_SAMPLE_WINDOWS);
            for b in 0..num_blocks {
                let lo = (b * min_len) / num_blocks;
                let hi = ((b + 1) * min_len) / num_blocks;
                if hi <= lo {
                    continue;
                }
                let slice_channels: Vec<Vec<f64>> =
                    ch_env.iter().map(|v| v[lo..hi].to_vec()).collect();
                push_float_channels_block(&slice_channels, &mut telemetry);
            }
        }
        return Ok(finalize_dsd_metering(&telemetry));
    }

    let windows = (total_superblocks as usize).clamp(1, MAX_SAMPLE_WINDOWS);
    let mut sb_buf = vec![0u8; superblock_bytes as usize];
    let mut ch_win_raw: Vec<Vec<u8>> = (0..channels)
        .map(|_| Vec::with_capacity(block_size_per_ch * DSD_METER_WINDOW_SUPERBLOCKS as usize))
        .collect();
    let mut ch_win_env: Vec<Vec<f64>> = (0..channels).map(|_| Vec::new()).collect();

    for w in 0..windows {
        let start_sb = ((w as u128 * total_superblocks as u128) / (windows as u128)) as u64;
        let end_sb = (start_sb + DSD_METER_WINDOW_SUPERBLOCKS).min(total_superblocks);
        for v in &mut ch_win_raw {
            v.clear();
        }
        for sb_idx in start_sb..end_sb {
            let byte_base = sb_idx.saturating_mul(block_size_per_ch as u64);
            if byte_base >= valid_bytes_per_ch {
                break;
            }
            let off = payload_offset.saturating_add(sb_idx.saturating_mul(superblock_bytes));
            let got = read_reader_window(reader, off, &mut sb_buf)?;
            if got < superblock_bytes as usize {
                break;
            }
            let take = (valid_bytes_per_ch - byte_base).min(block_size_per_ch as u64) as usize;
            for (c, dst) in ch_win_raw.iter_mut().enumerate() {
                let start = c * block_size_per_ch;
                dst.extend_from_slice(&sb_buf[start..start + take]);
            }
        }
        for c in 0..channels {
            decimate_dsd_bytes_to_envelope(&ch_win_raw[c], decim_bytes, &mut ch_win_env[c]);
        }
        push_float_channels_block(&ch_win_env, &mut telemetry);
    }

    Ok(finalize_dsd_metering(&telemetry))
}

fn measure_dff_file_metering(file: &mut File, file_size: u64) -> AppResult<DsdMeteringResult> {
    let mut top = [0u8; 16];
    if read_window_bytes(file, 0, &mut top)? < 16 || &top[0..4] != b"FRM8" || &top[12..16] != b"DSD "
    {
        return Ok(DsdMeteringResult::default());
    }

    let mut sample_rate: u32 = 0;
    let mut channels: usize = 0;
    let mut is_dst = false;
    let mut dsd_chunk: Option<(u64, u64)> = None;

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
                        let next = sub_data.saturating_add(sub_sz.saturating_add(sub_sz & 1));
                        if next <= sub_pos {
                            break;
                        }
                        sub_pos = next;
                    }
                }
            }
            b"DSD " => {
                dsd_chunk = Some((data_start, size.min(file_size.saturating_sub(data_start))));
            }
            b"DST " => {
                is_dst = true;
            }
            _ => {}
        }

        let next_pos = data_start.saturating_add(size.saturating_add(size & 1));
        if next_pos <= pos || next_pos >= file_size {
            break;
        }
        pos = next_pos;
    }

    if is_dst || sample_rate == 0 || channels == 0 || channels > 8 {
        return Ok(DsdMeteringResult::default());
    }
    let Some((data_offset, data_size)) = dsd_chunk else {
        return Ok(DsdMeteringResult::default());
    };
    let valid_bytes_per_ch = data_size / (channels as u64);
    if valid_bytes_per_ch < 8 {
        return Ok(DsdMeteringResult::default());
    }

    let decim_bytes = (((sample_rate / 44_100).max(1)) / 8).clamp(1, 64) as usize;
    let mut telemetry = PcmTelemetry::default();

    if valid_bytes_per_ch <= DSD_METER_FULL_SCAN_BYTES_PER_CH {
        let total_bytes = (valid_bytes_per_ch as usize) * channels;
        let mut raw = vec![0u8; total_bytes];
        let got = read_window_bytes(file, data_offset, &mut raw)?;
        let frames = got / channels;
        let mut ch_raw: Vec<Vec<u8>> = (0..channels).map(|_| Vec::with_capacity(frames)).collect();
        for i in 0..frames {
            for (c, dst) in ch_raw.iter_mut().enumerate() {
                dst.push(raw[i * channels + c]);
            }
        }
        let mut ch_env: Vec<Vec<f64>> = (0..channels).map(|_| Vec::new()).collect();
        for c in 0..channels {
            decimate_dsd_bytes_to_envelope(&ch_raw[c], decim_bytes, &mut ch_env[c]);
        }
        let min_len = ch_env.iter().map(Vec::len).min().unwrap_or(0);
        if min_len > 0 {
            let num_blocks = (min_len / 16).clamp(1, MAX_SAMPLE_WINDOWS);
            for b in 0..num_blocks {
                let lo = (b * min_len) / num_blocks;
                let hi = ((b + 1) * min_len) / num_blocks;
                if hi <= lo {
                    continue;
                }
                let slice_channels: Vec<Vec<f64>> =
                    ch_env.iter().map(|v| v[lo..hi].to_vec()).collect();
                push_float_channels_block(&slice_channels, &mut telemetry);
            }
        }
        return Ok(finalize_dsd_metering(&telemetry));
    }

    let win_per_ch: usize = 16_384;
    let win_bytes = win_per_ch * channels;
    let mut raw = vec![0u8; win_bytes];
    let mut ch_raw: Vec<Vec<u8>> = (0..channels)
        .map(|_| Vec::with_capacity(win_per_ch))
        .collect();
    let mut ch_env: Vec<Vec<f64>> = (0..channels).map(|_| Vec::new()).collect();

    for w in 0..MAX_SAMPLE_WINDOWS {
        let start_per_ch =
            ((w as u128 * valid_bytes_per_ch as u128) / (MAX_SAMPLE_WINDOWS as u128)) as u64;
        let avail_per_ch = valid_bytes_per_ch.saturating_sub(start_per_ch);
        let take_per_ch = avail_per_ch.min(win_per_ch as u64) as usize;
        if take_per_ch < decim_bytes {
            continue;
        }
        let off = data_offset.saturating_add(start_per_ch.saturating_mul(channels as u64));
        let got = read_window_bytes(file, off, &mut raw[..take_per_ch * channels])?;
        let frames = got / channels;
        for v in &mut ch_raw {
            v.clear();
        }
        for i in 0..frames {
            for (c, dst) in ch_raw.iter_mut().enumerate() {
                dst.push(raw[i * channels + c]);
            }
        }
        for c in 0..channels {
            decimate_dsd_bytes_to_envelope(&ch_raw[c], decim_bytes, &mut ch_env[c]);
        }
        push_float_channels_block(&ch_env, &mut telemetry);
    }

    Ok(finalize_dsd_metering(&telemetry))
}

fn measure_physical_dsd_file_metering(path: &Path) -> DsdMeteringResult {
    let Ok(mut file) = File::open(path) else {
        return DsdMeteringResult::default();
    };
    let Ok(meta) = file.metadata() else {
        return DsdMeteringResult::default();
    };
    let file_size = meta.len();
    let mut magic = [0u8; 16];
    let Ok(got) = read_window_bytes(&mut file, 0, &mut magic) else {
        return DsdMeteringResult::default();
    };
    if got >= 4 && &magic[0..4] == b"DSD " {
        measure_dsf_stream_metering(&mut file, file_size).unwrap_or_default()
    } else if got >= 16 && &magic[0..4] == b"FRM8" && &magic[12..16] == b"DSD " {
        measure_dff_file_metering(&mut file, file_size).unwrap_or_default()
    } else {
        DsdMeteringResult::default()
    }
}

fn is_flac_source_file(path: &Path) -> bool {
    let Ok(mut file) = File::open(path) else {
        return false;
    };
    let mut magic = [0u8; 10];
    let Ok(got) = read_window_bytes(&mut file, 0, &mut magic) else {
        return false;
    };
    if got >= 4 && &magic[0..4] == b"fLaC" {
        return true;
    }
    if got >= 10 && &magic[0..3] == b"ID3" {
        if let Some(id3_len) = id3v2_prefix_size(&magic) {
            let mut flac_magic = [0u8; 4];
            if read_window_bytes(&mut file, id3_len, &mut flac_magic).ok() == Some(4)
                && &flac_magic == b"fLaC"
            {
                return true;
            }
        }
    }
    false
}

struct StreamedPcmMeasurement {
    sample_rate: u32,
    container_bit_depth: u16,
    effective_bit_depth: u16,
    dynamic_range_dr: Option<u8>,
    peak_dbfs: Option<f64>,
    rms_dbfs: Option<f64>,
    clipped_samples: u64,
    frames_measured: u64,
}

fn measure_lossless_pcm_range(
    path: &Path,
    start_frame: u64,
    end_frame: Option<u64>,
) -> AppResult<StreamedPcmMeasurement> {
    let spec = probe_lossless_pcm_spec(path)?;
    let is_flac = is_flac_source_file(path);
    let channels = spec.channels.max(1) as usize;
    let bytes_per_sample = if spec.is_float {
        if spec.bits_per_sample >= 64 {
            8usize
        } else {
            4usize
        }
    } else {
        ((spec.bits_per_sample + 7) / 8).clamp(1, 4) as usize
    };
    let frame_bytes = channels.saturating_mul(bytes_per_sample).max(1);

    let effective_end = end_frame.unwrap_or(spec.total_frames);
    let est_slice_frames = effective_end.saturating_sub(start_frame);
    let three_sec_frames = (spec.sample_rate as u64).saturating_mul(3).max(1);
    let block_frames = if est_slice_frames > 0
        && est_slice_frames < three_sec_frames.saturating_mul(2)
    {
        (est_slice_frames / 16).max(64).min(three_sec_frames)
    } else {
        three_sec_frames
    };

    let int_bps = spec.bits_per_sample.clamp(4, 32);
    let int_scale = (1u64 << (int_bps - 1)) as f64;
    let int_bit_mask: u32 = if int_bps >= 32 {
        u32::MAX
    } else {
        (1u32 << int_bps) - 1
    };

    let mut telemetry = PcmTelemetry::default();
    let mut cur_max_abs = 0.0_f64;
    let mut cur_sum_sq = 0.0_f64;
    let mut cur_samples = 0u64;
    let mut cur_frames = 0u64;
    let mut cur_clipped = 0u64;
    let mut cur_or_mask = 0u32;

    let flush_block = |telemetry: &mut PcmTelemetry,
                       max_abs: &mut f64,
                       sum_sq: &mut f64,
                       samples: &mut u64,
                       frames: &mut u64,
                       clipped: &mut u64,
                       or_mask: &mut u32| {
        if *samples == 0 {
            return;
        }
        telemetry.or_mask |= *or_mask;
        if *max_abs > telemetry.global_max_abs {
            telemetry.global_max_abs = *max_abs;
        }
        telemetry.global_sum_sq += *sum_sq;
        telemetry.total_samples += *samples;
        telemetry.clipped_samples += *clipped;
        let block_rms = (*sum_sq / (*samples as f64)).sqrt();
        telemetry.block_stats.push((*max_abs, block_rms));

        *max_abs = 0.0;
        *sum_sq = 0.0;
        *samples = 0;
        *frames = 0;
        *clipped = 0;
        *or_mask = 0;
    };

    let (_, frames_emitted) =
        stream_lossless_pcm_le_range(path, start_frame, end_frame, |chunk| {
            for frame_slice in chunk.chunks_exact(frame_bytes) {
                for ch_slice in frame_slice.chunks_exact(bytes_per_sample) {
                    let norm = if spec.is_float {
                        if bytes_per_sample == 8 {
                            f64::from_le_bytes([
                                ch_slice[0],
                                ch_slice[1],
                                ch_slice[2],
                                ch_slice[3],
                                ch_slice[4],
                                ch_slice[5],
                                ch_slice[6],
                                ch_slice[7],
                            ])
                        } else {
                            f32::from_le_bytes([
                                ch_slice[0],
                                ch_slice[1],
                                ch_slice[2],
                                ch_slice[3],
                            ]) as f64
                        }
                    } else {
                        match bytes_per_sample {
                            1 => {
                                let signed = if is_flac {
                                    ch_slice[0] as i8 as i32
                                } else {
                                    (ch_slice[0] as i32) - 128
                                };
                                cur_or_mask |= (signed as u32) & int_bit_mask;
                                (signed as f64) / int_scale
                            }
                            2 => {
                                let signed = i16::from_le_bytes([ch_slice[0], ch_slice[1]]) as i32;
                                cur_or_mask |= (signed as u32) & int_bit_mask;
                                (signed as f64) / int_scale
                            }
                            3 => {
                                let raw24 = (ch_slice[0] as u32)
                                    | ((ch_slice[1] as u32) << 8)
                                    | ((ch_slice[2] as u32) << 16);
                                let signed = ((raw24 << 8) as i32) >> 8;
                                cur_or_mask |= raw24 & int_bit_mask;
                                (signed as f64) / int_scale
                            }
                            4 => {
                                let signed = i32::from_le_bytes([
                                    ch_slice[0],
                                    ch_slice[1],
                                    ch_slice[2],
                                    ch_slice[3],
                                ]);
                                cur_or_mask |= (signed as u32) & int_bit_mask;
                                (signed as f64) / int_scale
                            }
                            _ => 0.0,
                        }
                    };

                    let s = if norm.is_finite() { norm } else { 0.0 };
                    let a = s.abs();
                    if a > cur_max_abs {
                        cur_max_abs = a;
                    }
                    if a >= CLIPPING_THRESHOLD {
                        cur_clipped += 1;
                    }
                    cur_sum_sq += s * s;
                    cur_samples += 1;
                }

                cur_frames += 1;
                if cur_frames >= block_frames {
                    flush_block(
                        &mut telemetry,
                        &mut cur_max_abs,
                        &mut cur_sum_sq,
                        &mut cur_samples,
                        &mut cur_frames,
                        &mut cur_clipped,
                        &mut cur_or_mask,
                    );
                }
            }
            Ok(true)
        })?;

    flush_block(
        &mut telemetry,
        &mut cur_max_abs,
        &mut cur_sum_sq,
        &mut cur_samples,
        &mut cur_frames,
        &mut cur_clipped,
        &mut cur_or_mask,
    );

    let effective_bit_depth = if spec.is_float {
        spec.bits_per_sample
    } else {
        classify_integer_bit_depth(spec.bits_per_sample, telemetry.or_mask).0
    };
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

    Ok(StreamedPcmMeasurement {
        sample_rate: spec.sample_rate,
        container_bit_depth: spec.bits_per_sample,
        effective_bit_depth,
        dynamic_range_dr,
        peak_dbfs,
        rms_dbfs,
        clipped_samples: telemetry.clipped_samples,
        frames_measured: frames_emitted,
    })
}

fn measure_single_album_track_dr(track: &LocalTrack) -> AlbumDrTrackEntry {
    let fallback_entry = || AlbumDrTrackEntry {
        track_id: track.id.clone(),
        disc_no: track.disc_no,
        track_no: track.track_no,
        title: track.title.clone(),
        duration_secs: track.duration_secs.max(0.0),
        format: track.format.clone(),
        sample_rate: track.sample_rate,
        container_bit_depth: track.bit_depth,
        effective_bit_depth: track.bit_depth,
        dynamic_range_dr: None,
        peak_dbfs: None,
        rms_dbfs: None,
        clipped_samples: 0,
    };

    let path = Path::new(&track.file_path);

    // 1. Virtual `sacd-iso://` track: read-only DSD decimation envelope via `SacdVirtualDsfReader`.
    if let Some(sacd_track_no) = parse_sacd_track_uri(track.cue_path.as_deref()) {
        let Ok(mut reader) = SacdVirtualDsfReader::open(path, sacd_track_no) else {
            return fallback_entry();
        };
        let stream_len = reader.total_len();
        let metering = measure_dsf_stream_metering(&mut reader, stream_len).unwrap_or_default();
        let sr = if track.sample_rate > 0 {
            track.sample_rate
        } else {
            2_822_400
        };
        let fmt = if !track.format.trim().is_empty() {
            track.format.clone()
        } else {
            dsd_tier_label(sr).to_string()
        };
        return AlbumDrTrackEntry {
            track_id: track.id.clone(),
            disc_no: track.disc_no,
            track_no: track.track_no,
            title: track.title.clone(),
            duration_secs: if track.duration_secs > 0.0 {
                track.duration_secs
            } else {
                reader.track_info().duration_secs
            },
            format: fmt,
            sample_rate: sr,
            container_bit_depth: 1,
            effective_bit_depth: 1,
            dynamic_range_dr: metering.dynamic_range_dr,
            peak_dbfs: metering.peak_dbfs,
            rms_dbfs: metering.rms_dbfs,
            clipped_samples: metering.clipped_samples,
        };
    }

    // 2. Virtual `.cue` track: exact `[start_frame, Some(end_frame))` slice streamed into `PcmTelemetry`.
    if track.cue_path.is_some() {
        if let Ok(spec) = probe_lossless_pcm_spec(path) {
            let (start_frame, _) = align_cue_frame_index(track.start_secs, spec.sample_rate);
            let end_frame = if let Some(end_s) =
                track.end_secs.filter(|s| s.is_finite() && *s > track.start_secs)
            {
                Some(align_cue_frame_index(end_s, spec.sample_rate).0)
            } else if track.duration_secs.is_finite() && track.duration_secs > 0.0 {
                Some(align_cue_frame_index(track.start_secs + track.duration_secs, spec.sample_rate).0)
            } else {
                None
            };

            if let Ok(measured) = measure_lossless_pcm_range(path, start_frame, end_frame) {
                let dur = if track.duration_secs > 0.0 {
                    track.duration_secs
                } else if measured.sample_rate > 0 && measured.frames_measured > 0 {
                    (measured.frames_measured as f64) / (measured.sample_rate as f64)
                } else {
                    0.0
                };
                return AlbumDrTrackEntry {
                    track_id: track.id.clone(),
                    disc_no: track.disc_no,
                    track_no: track.track_no,
                    title: track.title.clone(),
                    duration_secs: dur,
                    format: track.format.clone(),
                    sample_rate: measured.sample_rate,
                    container_bit_depth: measured.container_bit_depth,
                    effective_bit_depth: measured.effective_bit_depth,
                    dynamic_range_dr: measured.dynamic_range_dr,
                    peak_dbfs: measured.peak_dbfs,
                    rms_dbfs: measured.rms_dbfs,
                    clipped_samples: measured.clipped_samples,
                };
            }
        }
        return fallback_entry();
    }

    // 3. Standalone physical PCM / DSD file.
    match inspect_track_purity(path) {
        Ok(mut rep) => {
            if rep.dynamic_range_dr.is_none() && rep.integrity_ok {
                if rep.purity_verdict == "dsd1Bit" {
                    let metering = measure_physical_dsd_file_metering(path);
                    rep.dynamic_range_dr = metering.dynamic_range_dr;
                    rep.peak_dbfs = metering.peak_dbfs;
                    rep.rms_dbfs = metering.rms_dbfs;
                    rep.clipped_samples = metering.clipped_samples;
                } else if rep.format == "FLAC" {
                    if let Ok(measured) = measure_lossless_pcm_range(path, 0, None) {
                        rep.dynamic_range_dr = measured.dynamic_range_dr;
                        rep.peak_dbfs = measured.peak_dbfs;
                        rep.rms_dbfs = measured.rms_dbfs;
                        rep.clipped_samples = measured.clipped_samples;
                        if measured.effective_bit_depth > 0 {
                            rep.effective_bit_depth = measured.effective_bit_depth;
                        }
                    }
                }
            }

            let duration_secs = if track.duration_secs > 0.0 {
                track.duration_secs
            } else if rep.sample_rate > 0 && rep.total_frames > 0 {
                (rep.total_frames as f64) / (rep.sample_rate as f64)
            } else {
                0.0
            };

            AlbumDrTrackEntry {
                track_id: track.id.clone(),
                disc_no: track.disc_no,
                track_no: track.track_no,
                title: track.title.clone(),
                duration_secs,
                format: if !rep.format.is_empty() {
                    rep.format
                } else {
                    track.format.clone()
                },
                sample_rate: if rep.sample_rate > 0 {
                    rep.sample_rate
                } else {
                    track.sample_rate
                },
                container_bit_depth: if rep.container_bit_depth > 0 {
                    rep.container_bit_depth
                } else {
                    track.bit_depth
                },
                effective_bit_depth: if rep.effective_bit_depth > 0 {
                    rep.effective_bit_depth
                } else {
                    track.bit_depth
                },
                dynamic_range_dr: rep.dynamic_range_dr,
                peak_dbfs: rep.peak_dbfs,
                rms_dbfs: rep.rms_dbfs,
                clipped_samples: rep.clipped_samples,
            }
        }
        Err(_) => fallback_entry(),
    }
}

fn format_dr_duration(secs: f64) -> String {
    let total_secs = if secs.is_finite() && secs > 0.0 {
        secs.round() as u64
    } else {
        0
    };
    let mins = total_secs / 60;
    let rem_secs = total_secs % 60;
    format!("{mins}:{rem_secs:02}")
}

fn format_dr_bit_depth(container: u16, effective: u16) -> String {
    if container == 1 {
        "1-bit".to_string()
    } else if container == 0 {
        "--".to_string()
    } else if effective > 0 && effective != container {
        format!("{container}/{effective}-bit")
    } else {
        format!("{container}-bit")
    }
}

/// Format a classic audiophile monospace `DR_Report.txt` report with aligned acoustic columns.
pub fn format_album_dr_report_txt(
    album_title: &str,
    artist: &str,
    format_summary: &str,
    analyzed_at: &str,
    official_dr: Option<u8>,
    tracks: &[AlbumDrTrackEntry],
) -> String {
    let mut out = String::with_capacity(512 + tracks.len() * 96);
    let rule = "--------------------------------------------------------------------------------\n";
    let double_rule =
        "================================================================================\n";

    out.push_str(rule);
    out.push_str(&format!(
        "Analyzed: {} / {}\n",
        if artist.trim().is_empty() {
            "Unknown Artist"
        } else {
            artist.trim()
        },
        if album_title.trim().is_empty() {
            "Unknown Album"
        } else {
            album_title.trim()
        }
    ));
    if !format_summary.trim().is_empty() {
        out.push_str(&format!("Format:   {}\n", format_summary.trim()));
    }
    if !analyzed_at.trim().is_empty() {
        out.push_str(&format!("Date:     {}\n", analyzed_at.trim()));
    }
    out.push_str(rule);
    out.push('\n');
    out.push_str(&format!(
        "{:<6}  {:>10}  {:>10}  {:>8}  {:>10}  {}\n",
        "DR", "Peak", "RMS", "Duration", "Bit Depth", "Track"
    ));
    out.push_str(rule);

    let multi_disc = tracks.iter().any(|t| t.disc_no > 1);
    for t in tracks {
        let dr_col = match t.dynamic_range_dr {
            Some(dr) => format!("DR{dr:<2}"),
            None => "--".to_string(),
        };
        let peak_col = match t.peak_dbfs {
            Some(p) => format!("{p:>6.2} dB"),
            None => "--".to_string(),
        };
        let rms_col = match t.rms_dbfs {
            Some(r) => format!("{r:>6.2} dB"),
            None => "--".to_string(),
        };
        let dur_col = format_dr_duration(t.duration_secs);
        let bd_col = format_dr_bit_depth(t.container_bit_depth, t.effective_bit_depth);
        let track_col = if multi_disc {
            format!("{}-{:02} {}", t.disc_no, t.track_no, t.title)
        } else {
            format!("{:02} {}", t.track_no, t.title)
        };
        out.push_str(&format!(
            "{:<6}  {:>10}  {:>10}  {:>8}  {:>10}  {}\n",
            dr_col, peak_col, rms_col, dur_col, bd_col, track_col
        ));
    }

    out.push_str(rule);
    out.push('\n');
    out.push_str(&format!("Number of tracks:  {}\n", tracks.len()));
    let official_label = match official_dr {
        Some(dr) => format!("DR{dr}"),
        None => "N/A".to_string(),
    };
    out.push_str(&format!("Official DR value: {official_label}\n"));
    out.push_str(double_rule);
    out
}

/// Measure the Dynamic Range (DR), Peak/RMS dBFS, effective bit depth, and clipping across all
/// tracks of a local album (supporting standalone PCM/DSD files, virtual `.cue` slices, and
/// virtual `sacd-iso://` tracks) concurrently with up to 4 worker threads.
pub fn measure_album_dr(db: &Database, album_id: &str) -> AppResult<AlbumDrReport> {
    let trimmed_id = album_id.trim();
    if trimmed_id.is_empty() {
        return Err(AppError::InvalidInput("专辑 ID 不能为空".to_string()));
    }

    let album = db
        .get_local_album(trimmed_id)?
        .ok_or_else(|| AppError::NotFound(format!("未找到专辑: {trimmed_id}")))?;
    let mut tracks = db.get_album_tracks(&album.id)?;
    tracks.sort_by(|a, b| {
        (a.disc_no, a.track_no)
            .cmp(&(b.disc_no, b.track_no))
            .then_with(|| a.title.to_lowercase().cmp(&b.title.to_lowercase()))
    });

    let measured_entries: Vec<AlbumDrTrackEntry> = if tracks.is_empty() {
        Vec::new()
    } else {
        let slots: Vec<Mutex<Option<AlbumDrTrackEntry>>> =
            (0..tracks.len()).map(|_| Mutex::new(None)).collect();
        let next_idx = AtomicUsize::new(0);
        let worker_count = tracks.len().min(4).max(1);

        std::thread::scope(|scope| {
            for _ in 0..worker_count {
                scope.spawn(|| loop {
                    let idx = next_idx.fetch_add(1, Ordering::Relaxed);
                    if idx >= tracks.len() {
                        break;
                    }
                    let entry = measure_single_album_track_dr(&tracks[idx]);
                    if let Ok(mut guard) = slots[idx].lock() {
                        *guard = Some(entry);
                    }
                });
            }
        });

        let mut out = Vec::with_capacity(tracks.len());
        for (idx, slot) in slots.into_iter().enumerate() {
            let item = slot
                .into_inner()
                .ok()
                .flatten()
                .unwrap_or_else(|| measure_single_album_track_dr(&tracks[idx]));
            out.push(item);
        }
        out
    };

    let mut measured_tracks: u32 = 0;
    let mut sum_dr: u64 = 0;
    for entry in &measured_entries {
        if let Some(dr) = entry.dynamic_range_dr {
            measured_tracks = measured_tracks.saturating_add(1);
            sum_dr = sum_dr.saturating_add(dr as u64);
        }
    }

    let official_dr = if measured_tracks > 0 {
        Some(((sum_dr as f64) / (measured_tracks as f64)).round().clamp(1.0, 24.0) as u8)
    } else {
        None
    };

    if let Some(dr) = official_dr.filter(|&v| v > 0) {
        let _ = db.set_album_official_dr(&album.id, dr);
    }

    let format_summary = if !album.format_badge.trim().is_empty() {
        album.format_badge.clone()
    } else if let Some(first) = measured_entries.first() {
        let khz = (first.sample_rate as f64) / 1000.0;
        if first.container_bit_depth == 1 {
            first.format.clone()
        } else if first.sample_rate > 0 {
            format!("{} {}-bit/{:.1}kHz", first.format, first.container_bit_depth, khz)
        } else {
            first.format.clone()
        }
    } else {
        String::new()
    };

    let analyzed_at = Utc::now().format("%Y-%m-%d %H:%M:%S UTC").to_string();
    let report_text = format_album_dr_report_txt(
        &album.title,
        &album.artist,
        &format_summary,
        &analyzed_at,
        official_dr,
        &measured_entries,
    );

    Ok(AlbumDrReport {
        album_id: album.id,
        album_title: album.title,
        artist: album.artist,
        folder_path: album.folder_path,
        format_summary,
        track_count: measured_entries.len() as u32,
        measured_tracks,
        official_dr,
        analyzed_at,
        tracks: measured_entries,
        report_text,
    })
}

/// Measure an album's DR and write `DR_Report.txt` atomically via `.DR_Report.txt.tmp` -> rename.
pub fn save_album_dr_report(
    db: &Database,
    album_id: &str,
    output_path: Option<&str>,
) -> AppResult<String> {
    let report = measure_album_dr(db, album_id)?;
    let dest = match output_path.map(str::trim).filter(|s| !s.is_empty()) {
        Some(custom) => PathBuf::from(custom),
        None => {
            if report.folder_path.trim().is_empty() {
                return Err(AppError::InvalidInput(
                    "专辑目录路径为空，请指定 DR_Report.txt 保存路径".to_string(),
                ));
            }
            PathBuf::from(&report.folder_path).join("DR_Report.txt")
        }
    };

    if let Some(parent) = dest.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|e| {
                AppError::Io(format!("创建 DR 报告输出目录 '{}' 失败: {e}", parent.display()))
            })?;
        }
    }

    let file_name = dest
        .file_name()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("DR_Report.txt");
    let tmp_path = dest
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(|p| p.join(format!(".{file_name}.tmp")))
        .unwrap_or_else(|| PathBuf::from(format!(".{file_name}.tmp")));

    {
        let mut f = File::create(&tmp_path).map_err(|e| {
            AppError::Io(format!(
                "创建临时 DR 报告文件 '{}' 失败: {e}",
                tmp_path.display()
            ))
        })?;
        if let Err(err) = f
            .write_all(report.report_text.as_bytes())
            .and_then(|_| f.flush())
        {
            drop(f);
            let _ = fs::remove_file(&tmp_path);
            return Err(AppError::Io(format!(
                "写入临时 DR 报告文件 '{}' 失败: {err}",
                tmp_path.display()
            )));
        }
        let _ = f.sync_data();
    }

    if let Err(err) = fs::rename(&tmp_path, &dest) {
        let mut recovered = false;
        if err.kind() == std::io::ErrorKind::PermissionDenied && dest.exists() {
            if let Ok(meta) = fs::metadata(&dest) {
                let mut perms = meta.permissions();
                if perms.readonly() {
                    #[allow(clippy::permissions_set_readonly_false)]
                    perms.set_readonly(false);
                    if fs::set_permissions(&dest, perms).is_ok()
                        && fs::rename(&tmp_path, &dest).is_ok()
                    {
                        recovered = true;
                    }
                }
            }
        }
        if !recovered {
            let _ = fs::remove_file(&tmp_path);
            return Err(AppError::Io(format!(
                "原子保存 DR 报告 '{}' 失败: {err}",
                dest.display()
            )));
        }
    }

    Ok(dest.to_string_lossy().into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use tempfile::tempdir;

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

    fn write_aiff_raw_24bit(
        path: &Path,
        sample_rate: u32,
        channels: u16,
        samples_i32: &[i32],
    ) {
        let num_frames = (samples_i32.len() / channels as usize) as u32;
        let mut pcm = Vec::with_capacity(samples_i32.len() * 3);
        for &s in samples_i32 {
            let b = s.to_be_bytes();
            pcm.extend_from_slice(&b[1..4]);
        }
        let ssnd_size = 8 + pcm.len() as u32;
        let ssnd_padded = ssnd_size + (ssnd_size & 1);
        let form_size = 4 + (8 + 18) + (8 + ssnd_padded);

        let mut f = File::create(path).expect("create test aiff");
        f.write_all(b"FORM").unwrap();
        f.write_all(&form_size.to_be_bytes()).unwrap();
        f.write_all(b"AIFF").unwrap();
        f.write_all(b"COMM").unwrap();
        f.write_all(&18u32.to_be_bytes()).unwrap();
        f.write_all(&channels.to_be_bytes()).unwrap();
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

    fn build_synthetic_flac_bytes(
        sample_rate: u32,
        channels: u16,
        bits_per_sample: u16,
        total_samples: u64,
        md5: [u8; 16],
        wasted_bits: Option<u8>,
        include_frames: bool,
    ) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(b"fLaC");
        // Last metadata block (0x80) | STREAMINFO (0x00), length = 34
        out.extend_from_slice(&[0x80, 0x00, 0x00, 34]);

        let mut si = [0u8; 34];
        si[0..2].copy_from_slice(&4096u16.to_be_bytes());
        si[2..4].copy_from_slice(&4096u16.to_be_bytes());
        let packed: u64 = ((sample_rate as u64 & 0xF_FFFF) << 44)
            | ((((channels - 1) as u64) & 0x7) << 41)
            | ((((bits_per_sample - 1) as u64) & 0x1F) << 36)
            | (total_samples & 0xF_FFFF_FFFF);
        si[10..18].copy_from_slice(&packed.to_be_bytes());
        si[18..34].copy_from_slice(&md5);
        out.extend_from_slice(&si);

        if include_frames {
            let sr_code: u8 = match sample_rate {
                44_100 => 9,
                48_000 => 10,
                96_000 => 11,
                192_000 => 3,
                _ => 0,
            };
            let ss_code: u8 = match bits_per_sample {
                16 => 4,
                20 => 5,
                24 => 6,
                _ => 0,
            };
            let ch_assign: u8 = (channels - 1) as u8;

            for frame_no in 0u8..3u8 {
                let mut fh = Vec::new();
                fh.push(0xFF);
                fh.push(0xF8);
                fh.push((0x0C << 4) | sr_code); // 4096 samples + sr_code
                fh.push((ch_assign << 4) | (ss_code << 1));
                fh.push(frame_no);
                let crc = flac_crc8(&fh);
                out.extend_from_slice(&fh);
                out.push(crc);

                // Subframe 0 header: FIXED order 0 (sf_type = 8 -> 0b001000 << 1 = 0x10)
                if let Some(w) = wasted_bits.filter(|&w| w > 0) {
                    out.push(0x10 | 0x01); // wasted_bits_flag = 1
                    // Unary encode (w - 1) zeros followed by a 1 bit
                    let mut byte_val = 0u8;
                    let mut bit_pos = 7i32;
                    for _ in 0..(w - 1) {
                        bit_pos -= 1;
                        if bit_pos < 0 {
                            out.push(byte_val);
                            byte_val = 0;
                            bit_pos = 7;
                        }
                    }
                    byte_val |= 1u8 << bit_pos;
                    out.push(byte_val);
                    out.extend_from_slice(&[0xAA, 0x55, 0x12, 0x34]);
                } else {
                    out.push(0x10); // wasted_bits_flag = 0
                    out.extend_from_slice(&[0x12, 0x34, 0x56, 0x78]);
                }
            }
        }

        out
    }

    #[test]
    fn test_wav_true_24bit_master_and_camel_case_json() {
        let dir = tempdir().unwrap();
        let wav_path = dir.path().join("true_24bit_96k.wav");

        // 48 blocks * 128 frames/block = 6144 frames; period = 32 frames -> exact 4 full sine cycles/block
        let frames = 48usize * 128;
        let mut payload = Vec::with_capacity(frames * 2 * 3);
        for i in 0..frames {
            let phase = (i as f64) * std::f64::consts::TAU / 32.0;
            // Amplitude 0.5 -> Peak = -6.02 dBFS, RMS = -9.03 dBFS, DR = 3
            let s = (0.5 * phase.sin() * 8_388_607.0).round() as i32;
            let bytes = s.to_le_bytes();
            payload.extend_from_slice(&bytes[0..3]);
            payload.extend_from_slice(&bytes[0..3]);
        }
        write_wav_raw_samples(&wav_path, 96_000, 2, 24, &payload);

        let report = inspect_track_purity(&wav_path).unwrap();
        assert_eq!(report.format, "WAV");
        assert_eq!(report.container_bit_depth, 24);
        assert_eq!(report.effective_bit_depth, 24);
        assert_eq!(report.purity_verdict, "trueMaster");
        assert_eq!(report.purity_label, "24-bit 原生无损");
        assert_eq!(report.sample_rate, 96_000);
        assert_eq!(report.channels, 2);
        assert_eq!(report.total_frames, frames as u64);
        assert_eq!(report.clipped_samples, 0);
        assert!(report.integrity_ok);

        let peak = report.peak_dbfs.expect("peak_dbfs");
        assert!((-6.2..=-5.8).contains(&peak), "unexpected peak_dbfs: {peak}");
        let rms = report.rms_dbfs.expect("rms_dbfs");
        assert!((-9.3..=-8.8).contains(&rms), "unexpected rms_dbfs: {rms}");
        assert_eq!(report.dynamic_range_dr, Some(3));

        let json = serde_json::to_value(&report).unwrap();
        assert!(json.get("filePath").is_some());
        assert!(json.get("containerBitDepth").is_some());
        assert!(json.get("effectiveBitDepth").is_some());
        assert!(json.get("purityVerdict").is_some());
        assert!(json.get("purityLabel").is_some());
        assert!(json.get("sampleRate").is_some());
        assert!(json.get("totalFrames").is_some());
        assert!(json.get("dynamicRangeDr").is_some());
        assert!(json.get("peakDbfs").is_some());
        assert!(json.get("rmsDbfs").is_some());
        assert!(json.get("clippedSamples").is_some());
        assert!(json.get("integrityOk").is_some());
        assert!(json.get("integrityDetail").is_some());
    }

    #[test]
    fn test_wav_fake_24bit_padded_16bit_and_20bit_and_truncated() {
        let dir = tempdir().unwrap();

        // 16-bit audio zero-padded into a 24-bit WAV container
        let padded_path = dir.path().join("fake_24bit_padded16.wav");
        let frames = 2048usize;
        let mut padded_payload = Vec::with_capacity(frames * 3);
        for i in 0..frames {
            let s16 = (0.7 * ((i as f64) * 0.12).sin() * 32_767.0).round() as i16;
            let s24 = (s16 as i32) << 8; // LSB byte is always 0x00
            let bytes = s24.to_le_bytes();
            padded_payload.extend_from_slice(&bytes[0..3]);
        }
        write_wav_raw_samples(&padded_path, 48_000, 1, 24, &padded_payload);

        let report = inspect_track_purity(&padded_path).unwrap();
        assert_eq!(report.container_bit_depth, 24);
        assert_eq!(report.effective_bit_depth, 16);
        assert_eq!(report.purity_verdict, "paddedContainer");
        assert_eq!(report.purity_label, "容器 24-bit / 实测有效 16-bit（低 8 位补零）");
        assert!(report.integrity_ok);

        // 20-bit master inside a 24-bit WAV container
        let master20_path = dir.path().join("master_20bit_in_24.wav");
        let mut payload20 = Vec::with_capacity(frames * 3);
        for i in 0..frames {
            let s20 = (0.6 * ((i as f64) * 0.11).sin() * 524_287.0).round() as i32;
            let s24 = s20 << 4; // low nibble always 0x0, high nibble of LSB non-zero
            let bytes = s24.to_le_bytes();
            payload20.extend_from_slice(&bytes[0..3]);
        }
        write_wav_raw_samples(&master20_path, 48_000, 1, 24, &payload20);

        let report20 = inspect_track_purity(&master20_path).unwrap();
        assert_eq!(report20.container_bit_depth, 24);
        assert_eq!(report20.effective_bit_depth, 20);
        assert_eq!(report20.purity_verdict, "trueMaster");
        assert_eq!(report20.purity_label, "20-bit 母带（封装于 24-bit 容器）");
        assert!(report20.integrity_ok);

        // Truncated WAV must report integrity_ok == false
        let trunc_path = dir.path().join("truncated.wav");
        let full_bytes = fs::read(&padded_path).unwrap();
        fs::write(&trunc_path, &full_bytes[..full_bytes.len() - 512]).unwrap();
        let trunc_report = inspect_track_purity(&trunc_path).unwrap();
        assert!(!trunc_report.integrity_ok);
        assert_eq!(trunc_report.purity_verdict, "corrupted");
    }

    #[test]
    fn test_aiff_24bit_true_master_and_padded_and_ieee80() {
        for sr in [44_100u32, 48_000, 88_200, 96_000, 176_400, 192_000, 384_000] {
            let encoded = encode_ieee_extended_80(sr);
            let decoded = decode_ieee_extended_80(encoded);
            assert!(
                (decoded - sr as f64).abs() < 1e-6,
                "IEEE 80-bit mismatch for {sr}: got {decoded}"
            );
        }

        let dir = tempdir().unwrap();
        let true_aiff = dir.path().join("master_24bit.aiff");
        let mut samples = Vec::with_capacity(4096 * 2);
        for i in 0..4096usize {
            let s = (0.55 * ((i as f64) * 0.08).sin() * 8_388_607.0).round() as i32;
            samples.push(s);
            samples.push(s);
        }
        write_aiff_raw_24bit(&true_aiff, 96_000, 2, &samples);

        let report = inspect_track_purity(&true_aiff).unwrap();
        assert_eq!(report.format, "AIFF");
        assert_eq!(report.container_bit_depth, 24);
        assert_eq!(report.effective_bit_depth, 24);
        assert_eq!(report.purity_verdict, "trueMaster");
        assert_eq!(report.sample_rate, 96_000);
        assert_eq!(report.channels, 2);
        assert_eq!(report.total_frames, 4096);
        assert!(report.integrity_ok);
        assert!(report.peak_dbfs.is_some());
        assert!(report.rms_dbfs.is_some());
        assert!(report.dynamic_range_dr.is_some());

        let fake_aiff = dir.path().join("padded_24bit.aif");
        let padded_samples: Vec<i32> = samples.iter().map(|&s| s & !0xFF).collect();
        write_aiff_raw_24bit(&fake_aiff, 44_100, 2, &padded_samples);

        let fake_report = inspect_track_purity(&fake_aiff).unwrap();
        assert_eq!(fake_report.container_bit_depth, 24);
        assert_eq!(fake_report.effective_bit_depth, 16);
        assert_eq!(fake_report.purity_verdict, "paddedContainer");
        assert!(fake_report.integrity_ok);
    }

    #[test]
    fn test_flac_streaminfo_and_frame_integrity() {
        let dir = tempdir().unwrap();

        // True 24-bit / 96 kHz FLAC with populated MD5
        let true_flac = dir.path().join("master_24_96.flac");
        let md5 = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16];
        fs::write(
            &true_flac,
            build_synthetic_flac_bytes(96_000, 2, 24, 96_000 * 180, md5, None, true),
        )
        .unwrap();

        let report = inspect_track_purity(&true_flac).unwrap();
        assert_eq!(report.format, "FLAC");
        assert_eq!(report.container_bit_depth, 24);
        assert_eq!(report.effective_bit_depth, 24);
        assert_eq!(report.purity_verdict, "trueMaster");
        assert_eq!(report.sample_rate, 96_000);
        assert_eq!(report.channels, 2);
        assert_eq!(report.total_frames, 96_000 * 180);
        assert!(report.integrity_ok);
        assert!(report.integrity_detail.contains("MD5 已登记"));

        // 24-bit FLAC with 8 wasted bits per sample -> paddedContainer
        let padded_flac = dir.path().join("padded_24.flac");
        fs::write(
            &padded_flac,
            build_synthetic_flac_bytes(48_000, 2, 24, 48_000 * 60, md5, Some(8), true),
        )
        .unwrap();
        let padded_rep = inspect_track_purity(&padded_flac).unwrap();
        assert_eq!(padded_rep.container_bit_depth, 24);
        assert_eq!(padded_rep.effective_bit_depth, 16);
        assert_eq!(padded_rep.purity_verdict, "paddedContainer");
        assert!(padded_rep.integrity_ok);

        // 16-bit / 44.1 kHz standard lossless FLAC with empty MD5
        let cd_flac = dir.path().join("cd_16_44.flac");
        fs::write(
            &cd_flac,
            build_synthetic_flac_bytes(44_100, 2, 16, 44_100 * 200, [0u8; 16], None, true),
        )
        .unwrap();
        let cd_rep = inspect_track_purity(&cd_flac).unwrap();
        assert_eq!(cd_rep.container_bit_depth, 16);
        assert_eq!(cd_rep.effective_bit_depth, 16);
        assert_eq!(cd_rep.purity_verdict, "standardLossless");
        assert!(cd_rep.integrity_ok);

        // Broken FLAC with zero frames
        let broken_flac = dir.path().join("zero_frames.flac");
        fs::write(
            &broken_flac,
            build_synthetic_flac_bytes(96_000, 2, 24, 96_000 * 10, md5, None, false),
        )
        .unwrap();
        let broken_rep = inspect_track_purity(&broken_flac).unwrap();
        assert_eq!(broken_rep.purity_verdict, "corrupted");
        assert!(!broken_rep.integrity_ok);
    }

    #[test]
    fn test_dsf_and_dff_dsd_purity() {
        let dir = tempdir().unwrap();

        // Valid Sony DSF (DSD64)
        let dsf_path = dir.path().join("track.dsf");
        let dsd_payload = vec![0x69u8; 8192];
        let total_size = 28u64 + 52 + 12 + dsd_payload.len() as u64;
        {
            let mut f = File::create(&dsf_path).unwrap();
            f.write_all(b"DSD ").unwrap();
            f.write_all(&28u64.to_le_bytes()).unwrap();
            f.write_all(&total_size.to_le_bytes()).unwrap();
            f.write_all(&0u64.to_le_bytes()).unwrap();
            f.write_all(b"fmt ").unwrap();
            f.write_all(&52u64.to_le_bytes()).unwrap();
            f.write_all(&1u32.to_le_bytes()).unwrap();
            f.write_all(&0u32.to_le_bytes()).unwrap();
            f.write_all(&2u32.to_le_bytes()).unwrap();
            f.write_all(&2u32.to_le_bytes()).unwrap(); // channels
            f.write_all(&2_822_400u32.to_le_bytes()).unwrap(); // DSD64
            f.write_all(&1u32.to_le_bytes()).unwrap();
            f.write_all(&32_768u64.to_le_bytes()).unwrap(); // sample_count
            f.write_all(&4096u32.to_le_bytes()).unwrap();
            f.write_all(&0u32.to_le_bytes()).unwrap();
            f.write_all(b"data").unwrap();
            f.write_all(&(12u64 + dsd_payload.len() as u64).to_le_bytes())
                .unwrap();
            f.write_all(&dsd_payload).unwrap();
        }

        let dsf_rep = inspect_track_purity(&dsf_path).unwrap();
        assert_eq!(dsf_rep.format, "DSD64");
        assert_eq!(dsf_rep.container_bit_depth, 1);
        assert_eq!(dsf_rep.effective_bit_depth, 1);
        assert_eq!(dsf_rep.purity_verdict, "dsd1Bit");
        assert_eq!(dsf_rep.purity_label, "1-bit DSD 原生位流");
        assert_eq!(dsf_rep.sample_rate, 2_822_400);
        assert_eq!(dsf_rep.channels, 2);
        assert!(dsf_rep.integrity_ok);

        // Truncated DSF -> dsd1Bit with integrity_ok == false
        let trunc_dsf = dir.path().join("trunc.dsf");
        let dsf_bytes = fs::read(&dsf_path).unwrap();
        fs::write(&trunc_dsf, &dsf_bytes[..dsf_bytes.len() - 1024]).unwrap();
        let trunc_rep = inspect_track_purity(&trunc_dsf).unwrap();
        assert_eq!(trunc_rep.purity_verdict, "dsd1Bit");
        assert!(!trunc_rep.integrity_ok);

        // Valid Philips DFF (DSD128)
        let dff_path = dir.path().join("track.dff");
        let mut prop_body = Vec::new();
        prop_body.extend_from_slice(b"SND ");
        prop_body.extend_from_slice(b"FS  ");
        prop_body.extend_from_slice(&4u64.to_be_bytes());
        prop_body.extend_from_slice(&5_644_800u32.to_be_bytes()); // DSD128
        prop_body.extend_from_slice(b"CHNL");
        prop_body.extend_from_slice(&2u64.to_be_bytes());
        prop_body.extend_from_slice(&2u16.to_be_bytes());
        prop_body.extend_from_slice(b"CMPR");
        prop_body.extend_from_slice(&4u64.to_be_bytes());
        prop_body.extend_from_slice(b"DSD ");

        let dff_audio = vec![0x96u8; 4096];
        let frm8_size: u64 = 4 + (12 + prop_body.len() as u64) + (12 + dff_audio.len() as u64);
        {
            let mut f = File::create(&dff_path).unwrap();
            f.write_all(b"FRM8").unwrap();
            f.write_all(&frm8_size.to_be_bytes()).unwrap();
            f.write_all(b"DSD ").unwrap();
            f.write_all(b"PROP").unwrap();
            f.write_all(&(prop_body.len() as u64).to_be_bytes()).unwrap();
            f.write_all(&prop_body).unwrap();
            f.write_all(b"DSD ").unwrap();
            f.write_all(&(dff_audio.len() as u64).to_be_bytes()).unwrap();
            f.write_all(&dff_audio).unwrap();
        }
        let dff_rep = inspect_track_purity(&dff_path).unwrap();
        assert_eq!(dff_rep.format, "DSD128");
        assert_eq!(dff_rep.container_bit_depth, 1);
        assert_eq!(dff_rep.effective_bit_depth, 1);
        assert_eq!(dff_rep.purity_verdict, "dsd1Bit");
        assert_eq!(dff_rep.sample_rate, 5_644_800);
        assert_eq!(dff_rep.channels, 2);
        assert_eq!(dff_rep.total_frames, (4096 * 8) / 2);
        assert!(dff_rep.integrity_ok);
    }

    #[test]
    fn test_dynamic_range_dr_calculation_and_clipping() {
        // Brickwalled loudness-war master -> DR 1
        let brickwalled: Vec<(f64, f64)> = vec![(0.999, 0.96); 20];
        assert_eq!(compute_dynamic_range_dr(&brickwalled), Some(1));

        // Pure sine wave -> crest factor ~3.01 dB -> DR 3
        let sine_blocks: Vec<(f64, f64)> = vec![(0.5, 0.5 / 2.0_f64.sqrt()); 20];
        assert_eq!(compute_dynamic_range_dr(&sine_blocks), Some(3));

        // Audiophile dynamic master: 2nd highest peak ~ -0.45 dBFS, top-20% RMS ~ -14.42 dBFS -> DR 14
        let mut dynamic_blocks = vec![(0.25, 0.08); 16];
        dynamic_blocks.push((0.98, 0.19));
        dynamic_blocks.push((0.95, 0.19));
        dynamic_blocks.push((0.90, 0.19));
        dynamic_blocks.push((0.88, 0.19));
        assert_eq!(compute_dynamic_range_dr(&dynamic_blocks), Some(14));

        // Digital silence -> None
        assert_eq!(compute_dynamic_range_dr(&[(0.0, 0.0); 8]), None);

        // Verify clipping sample counter on 16-bit WAV
        let dir = tempdir().unwrap();
        let clipped_wav = dir.path().join("clipped_16bit.wav");
        let mut payload = Vec::new();
        for i in 0..1024usize {
            let s: i16 = if i < 12 { i16::MAX } else { 4096 };
            payload.extend_from_slice(&s.to_le_bytes());
        }
        write_wav_raw_samples(&clipped_wav, 44_100, 1, 16, &payload);
        let rep = inspect_track_purity(&clipped_wav).unwrap();
        assert_eq!(rep.purity_verdict, "standardLossless");
        assert_eq!(rep.purity_label, "16-bit 标准无损");
        assert_eq!(rep.clipped_samples, 12);
        assert!(rep.integrity_ok);
    }

    /// Encode a complete RFC 9639 CRC-8 + CRC-16 valid Verbatim FLAC file (`wasted_bits_flag = 0`!)
    /// from raw signed integer stereo samples to test true decoded PCM `or_mask` detection even
    /// when the FLAC encoder did NOT set the subframe `wasted_bits` header flag!
    fn build_full_rfc9639_verbatim_flac(
        sample_rate: u32,
        bits_per_sample: u16,
        stereo_frames: &[(i32, i32)],
    ) -> Vec<u8> {
        fn flac_crc16_local(bytes: &[u8]) -> u16 {
            let mut crc: u16 = 0;
            for &b in bytes {
                crc ^= (b as u16) << 8;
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

        let block_size = 192usize; // bs_code = 1
        assert_eq!(stereo_frames.len() % block_size, 0);
        let sr_code: u8 = match sample_rate {
            44_100 => 9,
            48_000 => 10,
            96_000 => 11,
            _ => panic!("unsupported test sample_rate"),
        };
        let ss_code: u8 = match bits_per_sample {
            16 => 4,
            24 => 6,
            32 => 7,
            _ => panic!("unsupported test bits_per_sample"),
        };

        let mut out = Vec::new();
        out.extend_from_slice(b"fLaC");
        out.extend_from_slice(&[0x80, 0x00, 0x00, 34]);
        let mut si = [0u8; 34];
        si[0..2].copy_from_slice(&(block_size as u16).to_be_bytes());
        si[2..4].copy_from_slice(&(block_size as u16).to_be_bytes());
        let packed: u64 = ((sample_rate as u64 & 0xF_FFFF) << 44)
            | (1u64 << 41) // 2 channels (channels - 1 = 1)
            | (((bits_per_sample as u64 - 1) & 0x1F) << 36)
            | (stereo_frames.len() as u64 & 0xF_FFFF_FFFF);
        si[10..18].copy_from_slice(&packed.to_be_bytes());
        si[18..34].copy_from_slice(&[0xAB; 16]);
        out.extend_from_slice(&si);

        for (frame_no, chunk) in stereo_frames.chunks_exact(block_size).enumerate() {
            let mut frame = Vec::new();
            frame.push(0xFF);
            frame.push(0xF8);
            frame.push((1u8 << 4) | sr_code); // bs_code = 1 (192), sr_code
            frame.push((1u8 << 4) | (ss_code << 1)); // ch_assign = 1 (2ch independent), ss_code
            frame.push(frame_no as u8);
            let crc8 = flac_crc8(&frame);
            frame.push(crc8);

            // Bitstream packer for 2 Verbatim subframes (`0 | 000001 | 0` = `0x02`, wasted_bits = 0!)
            let mut bit_acc: u64 = 0;
            let mut bit_len: u32 = 0;
            let push_bits = |val: u64, nbits: u32, dst: &mut Vec<u8>, acc: &mut u64, len: &mut u32| {
                for shift in (0..nbits).rev() {
                    let bit = (val >> shift) & 1;
                    *acc = (*acc << 1) | bit;
                    *len += 1;
                    if *len == 8 {
                        dst.push(*acc as u8);
                        *acc = 0;
                        *len = 0;
                    }
                }
            };

            let mask: u64 = if bits_per_sample == 32 {
                u32::MAX as u64
            } else {
                (1u64 << bits_per_sample) - 1
            };

            for ch in 0..2 {
                // Subframe header: pad=0 (1b), type=Verbatim=1 (6b), wasted_bits_flag=0 (1b) -> 0x02
                push_bits(0x02, 8, &mut frame, &mut bit_acc, &mut bit_len);
                for &(l, r) in chunk {
                    let v = if ch == 0 { l } else { r };
                    let u = (v as i64 as u64) & mask;
                    push_bits(u, bits_per_sample as u32, &mut frame, &mut bit_acc, &mut bit_len);
                }
            }
            if bit_len > 0 {
                frame.push((bit_acc << (8 - bit_len)) as u8);
            }
            let crc16 = flac_crc16_local(&frame);
            frame.extend_from_slice(&crc16.to_be_bytes());
            out.extend_from_slice(&frame);
        }

        out
    }

    #[test]
    fn test_flac_24_and_32_bit_true_decoded_or_mask_catches_zero_padded_without_wasted_bits_flag() {
        let dir = tempdir().unwrap();

        // 1. 24-bit FLAC where 16-bit PCM was zero-padded (`s16 << 8`, lowest 8 bits == 0) AND
        //    encoded with `wasted_bits_flag == 0` (Verbatim subframes!):
        //    Header-only inspection would falsely report 24-bit, whereas our full RFC 9639 decoded
        //    PCM `or_mask` inspection (`(or_mask & 0xFF) == 0`) catches `effective_bit_depth = 16`,
        //    `purity_verdict = "paddedContainer"`!
        let mut padded_24_frames = Vec::with_capacity(384);
        let mut genuine_24_frames = Vec::with_capacity(384);
        let mut padded_32_frames = Vec::with_capacity(384);
        for i in 0..384usize {
            let s16 = (0.65 * ((i as f64) * 0.13).sin() * 32_767.0).round() as i32;
            padded_24_frames.push((s16 << 8, (-s16) << 8));

            let s24 = (0.65 * ((i as f64) * 0.13).sin() * 8_388_607.0).round() as i32;
            genuine_24_frames.push((s24 | 1, (-s24) | 3));

            padded_32_frames.push((s16 << 16, (-s16) << 16));
        }

        let fake24_flac = dir.path().join("fake24_no_wasted_flag.flac");
        fs::write(
            &fake24_flac,
            build_full_rfc9639_verbatim_flac(96_000, 24, &padded_24_frames),
        )
        .unwrap();
        let rep_fake24 = inspect_track_purity(&fake24_flac).unwrap();
        assert_eq!(rep_fake24.container_bit_depth, 24);
        assert_eq!(rep_fake24.effective_bit_depth, 16);
        assert_eq!(rep_fake24.purity_verdict, "paddedContainer");
        assert!(rep_fake24.peak_dbfs.is_some());
        assert!(rep_fake24.rms_dbfs.is_some());
        assert!(rep_fake24.dynamic_range_dr.is_some());
        assert!(rep_fake24.integrity_ok);

        // 2. Genuine 24-bit FLAC with active LSBs -> effective_bit_depth = 24, "trueMaster"
        let true24_flac = dir.path().join("true24_verbatim.flac");
        fs::write(
            &true24_flac,
            build_full_rfc9639_verbatim_flac(96_000, 24, &genuine_24_frames),
        )
        .unwrap();
        let rep_true24 = inspect_track_purity(&true24_flac).unwrap();
        assert_eq!(rep_true24.container_bit_depth, 24);
        assert_eq!(rep_true24.effective_bit_depth, 24);
        assert_eq!(rep_true24.purity_verdict, "trueMaster");
        assert!(rep_true24.integrity_ok);

        // 3. 32-bit FLAC containing 16-bit audio shifted << 16 with wasted_bits_flag == 0
        let fake32_flac = dir.path().join("fake32_padded16.flac");
        fs::write(
            &fake32_flac,
            build_full_rfc9639_verbatim_flac(96_000, 32, &padded_32_frames),
        )
        .unwrap();
        let rep_fake32 = inspect_track_purity(&fake32_flac).unwrap();
        assert_eq!(rep_fake32.container_bit_depth, 32);
        assert_eq!(rep_fake32.effective_bit_depth, 16);
        assert_eq!(rep_fake32.purity_verdict, "paddedContainer");
        assert!(rep_fake32.integrity_ok);

        // 4. 24-bit WAV with odd-sized 5-byte JUNK chunk (+ 1 RIFF alignment pad byte) containing
        //    zero-padded 16-bit samples -> container_bit_depth = 24, effective_bit_depth = 16, paddedContainer!
        let odd_wav_path = dir.path().join("odd_chunk_padded24.wav");
        let mut pcm24 = Vec::with_capacity(512 * 3);
        for i in 0..512usize {
            let s16 = (0.5 * ((i as f64) * 0.2).sin() * 32_767.0).round() as i32;
            let b = (s16 << 8).to_le_bytes();
            pcm24.extend_from_slice(&b[0..3]);
        }
        let data_sz = pcm24.len() as u32;
        // RIFF body: 4 ("WAVE") + (8 + 5 + 1 pad = 14 "JUNK") + (8 + 16 = 24 "fmt ") + (8 + data_sz)
        let riff_sz = 4 + 14 + 24 + 8 + data_sz;
        let mut wav_bytes = Vec::new();
        wav_bytes.extend_from_slice(b"RIFF");
        wav_bytes.extend_from_slice(&riff_sz.to_le_bytes());
        wav_bytes.extend_from_slice(b"WAVE");
        wav_bytes.extend_from_slice(b"JUNK");
        wav_bytes.extend_from_slice(&5u32.to_le_bytes());
        wav_bytes.extend_from_slice(&[1, 2, 3, 4, 5, 0]); // 5-byte odd chunk + 1-byte RIFF word pad
        wav_bytes.extend_from_slice(b"fmt ");
        wav_bytes.extend_from_slice(&16u32.to_le_bytes());
        wav_bytes.extend_from_slice(&1u16.to_le_bytes());
        wav_bytes.extend_from_slice(&1u16.to_le_bytes());
        wav_bytes.extend_from_slice(&96_000u32.to_le_bytes());
        wav_bytes.extend_from_slice(&(96_000u32 * 3).to_le_bytes());
        wav_bytes.extend_from_slice(&3u16.to_le_bytes());
        wav_bytes.extend_from_slice(&24u16.to_le_bytes());
        wav_bytes.extend_from_slice(b"data");
        wav_bytes.extend_from_slice(&data_sz.to_le_bytes());
        wav_bytes.extend_from_slice(&pcm24);
        fs::write(&odd_wav_path, &wav_bytes).unwrap();

        let rep_odd_wav = inspect_track_purity(&odd_wav_path).unwrap();
        assert!(rep_odd_wav.integrity_ok);
        assert_eq!(rep_odd_wav.container_bit_depth, 24);
        assert_eq!(rep_odd_wav.effective_bit_depth, 16);
        assert_eq!(rep_odd_wav.purity_verdict, "paddedContainer");
    }

    #[test]
    fn test_measure_album_dr_multi_track_wav_and_atomic_export() {
        use crate::models::LocalAlbum;

        let dir = tempdir().unwrap();
        let db = Database::new_in_memory().unwrap();

        // Track 1: steady sine wave -> crest factor ~3 dB -> DR 3
        let wav1 = dir.path().join("01_sine.wav");
        let frames_per_track = 48usize * 128; // 6144 frames
        let mut payload1 = Vec::with_capacity(frames_per_track * 2 * 3);
        for i in 0..frames_per_track {
            let phase = (i as f64) * std::f64::consts::TAU / 32.0;
            let s = (0.5 * phase.sin() * 8_388_607.0).round() as i32;
            let b = s.to_le_bytes();
            payload1.extend_from_slice(&b[0..3]);
            payload1.extend_from_slice(&b[0..3]);
        }
        write_wav_raw_samples(&wav1, 96_000, 2, 24, &payload1);

        // Track 2: highly dynamic impulses in 4 blocks + quiet floor -> much higher DR (>= 10)
        let wav2 = dir.path().join("02_dynamic.wav");
        let mut payload2 = Vec::with_capacity(frames_per_track * 2 * 3);
        for blk in 0..48usize {
            for j in 0..128usize {
                let amp = if blk < 4 && j < 4 {
                    0.95
                } else {
                    0.06
                };
                let phase = (j as f64) * std::f64::consts::TAU / 16.0;
                let s = (amp * phase.sin() * 8_388_607.0).round() as i32;
                let b = s.to_le_bytes();
                payload2.extend_from_slice(&b[0..3]);
                payload2.extend_from_slice(&b[0..3]);
            }
        }
        write_wav_raw_samples(&wav2, 96_000, 2, 24, &payload2);

        let album = LocalAlbum {
            id: "alb-dr-wav".to_string(),
            title: "Reference Test Album".to_string(),
            artist: "Acoustic Ensemble".to_string(),
            format_badge: "WAV 24-bit/96kHz".to_string(),
            sample_rate: 96_000,
            bit_depth: 24,
            cover_path: None,
            cover_updated_at: 0,
            folder_path: dir.path().to_string_lossy().into_owned(),
            track_count: 2,
            total_duration_secs: 2.0,
            is_favorite: false,
            added_at: 1_700_000_000,
            ..Default::default()
        };
        db.upsert_local_album(&album).unwrap();
        let tracks = vec![
            LocalTrack {
                id: "trk-dr-2".to_string(),
                album_id: album.id.clone(),
                disc_no: 1,
                track_no: 2,
                title: "Dynamic Movement".to_string(),
                artist: album.artist.clone(),
                file_path: wav2.to_string_lossy().into_owned(),
                cue_path: None,
                start_secs: 0.0,
                end_secs: None,
                duration_secs: (frames_per_track as f64) / 96_000.0,
                format: "WAV".to_string(),
                sample_rate: 96_000,
                bit_depth: 24,
                channels: 2,
                bitrate_kbps: 4608,
                is_favorite: false,
                cover_path: None,
                ..Default::default()
            },
            LocalTrack {
                id: "trk-dr-1".to_string(),
                album_id: album.id.clone(),
                disc_no: 1,
                track_no: 1,
                title: "Steady Sine".to_string(),
                artist: album.artist.clone(),
                file_path: wav1.to_string_lossy().into_owned(),
                cue_path: None,
                start_secs: 0.0,
                end_secs: None,
                duration_secs: (frames_per_track as f64) / 96_000.0,
                format: "WAV".to_string(),
                sample_rate: 96_000,
                bit_depth: 24,
                channels: 2,
                bitrate_kbps: 4608,
                is_favorite: false,
                cover_path: None,
                ..Default::default()
            },
        ];
        db.replace_album_tracks(&album.id, &tracks).unwrap();

        let report = measure_album_dr(&db, &album.id).unwrap();
        assert_eq!(report.track_count, 2);
        assert_eq!(report.measured_tracks, 2);
        assert_eq!(report.tracks[0].track_no, 1);
        assert_eq!(report.tracks[1].track_no, 2);
        let dr1 = report.tracks[0].dynamic_range_dr.expect("track 1 DR");
        let dr2 = report.tracks[1].dynamic_range_dr.expect("track 2 DR");
        assert_eq!(dr1, 3);
        assert!(dr2 >= 10, "expected high DR for dynamic track 2, got DR{dr2}");
        let expected_official = (((dr1 as f64) + (dr2 as f64)) / 2.0).round() as u8;
        assert_eq!(report.official_dr, Some(expected_official));
        assert_eq!(
            db.get_local_album(&album.id).unwrap().unwrap().official_dr,
            expected_official
        );
        assert!(report.report_text.contains("Number of tracks:  2"));
        assert!(report
            .report_text
            .contains(&format!("Official DR value: DR{expected_official}")));

        // Atomic export to default `folder_path/DR_Report.txt`
        let saved = save_album_dr_report(&db, &album.id, None).unwrap();
        let saved_path = Path::new(&saved);
        assert_eq!(saved_path, dir.path().join("DR_Report.txt"));
        assert!(saved_path.is_file());
        assert!(!dir.path().join(".DR_Report.txt.tmp").exists());
        let on_disk = fs::read_to_string(saved_path).unwrap();
        assert!(on_disk.contains("Reference Test Album"));
        assert!(on_disk.contains("Steady Sine"));
        assert!(on_disk.contains("Dynamic Movement"));
        assert!(on_disk.contains(&format!("Official DR value: DR{expected_official}")));
    }

    #[test]
    fn test_measure_album_dr_virtual_cue_slices_produce_distinct_dr() {
        use crate::models::LocalAlbum;

        let dir = tempdir().unwrap();
        let db = Database::new_in_memory().unwrap();
        let sr = 44_100u32;
        // Build a single 2-second 16-bit stereo WAV backing image (88,200 frames):
        // - Slice 1 [0.0s .. 1.0s): compressed near-square / brickwalled signal -> low DR (DR 1..2)
        // - Slice 2 [1.0s .. 2.0s): dynamic transient pulses over quiet bed -> high DR (>= 10)
        let half_frames = sr as usize;
        let mut payload = Vec::with_capacity(half_frames * 2 * 2 * 2);

        // Slice 1: constant high amplitude square-like signal (peak ~= rms -> DR 1)
        for i in 0..half_frames {
            let s: i16 = if (i / 16) % 2 == 0 { 28_000 } else { -28_000 };
            payload.extend_from_slice(&s.to_le_bytes());
            payload.extend_from_slice(&s.to_le_bytes());
        }

        // Slice 2: 16 blocks of ~2756 frames each; sparse crisp peaks + low RMS bed -> DR >= 10
        for i in 0..half_frames {
            let in_block = i % 2756;
            let amp = if in_block < 12 { 0.92 } else { 0.05 };
            let phase = (i as f64) * std::f64::consts::TAU / 24.0;
            let s = (amp * phase.sin() * 32_767.0).round() as i16;
            payload.extend_from_slice(&s.to_le_bytes());
            payload.extend_from_slice(&s.to_le_bytes());
        }

        let image_path = dir.path().join("album_image.wav");
        write_wav_raw_samples(&image_path, sr, 2, 16, &payload);
        let cue_path = dir.path().join("album_image.cue");
        fs::write(&cue_path, "FILE \"album_image.wav\" WAVE\n").unwrap();

        let album = LocalAlbum {
            id: "alb-dr-cue".to_string(),
            title: "Virtual CUE Suite".to_string(),
            artist: "Chamber Quartet".to_string(),
            format_badge: "WAV 16-bit/44.1kHz".to_string(),
            sample_rate: sr,
            bit_depth: 16,
            cover_path: None,
            cover_updated_at: 0,
            folder_path: dir.path().to_string_lossy().into_owned(),
            track_count: 2,
            total_duration_secs: 2.0,
            is_favorite: false,
            added_at: 1_700_000_001,
            ..Default::default()
        };
        db.upsert_local_album(&album).unwrap();
        let tracks = vec![
            LocalTrack {
                id: "cue-trk-1".to_string(),
                album_id: album.id.clone(),
                disc_no: 1,
                track_no: 1,
                title: "Brickwalled Intro".to_string(),
                artist: album.artist.clone(),
                file_path: image_path.to_string_lossy().into_owned(),
                cue_path: Some(cue_path.to_string_lossy().into_owned()),
                start_secs: 0.0,
                end_secs: Some(1.0),
                duration_secs: 1.0,
                format: "WAV".to_string(),
                sample_rate: sr,
                bit_depth: 16,
                channels: 2,
                bitrate_kbps: 1411,
                is_favorite: false,
                cover_path: None,
                ..Default::default()
            },
            LocalTrack {
                id: "cue-trk-2".to_string(),
                album_id: album.id.clone(),
                disc_no: 1,
                track_no: 2,
                title: "Dynamic Adagio".to_string(),
                artist: album.artist.clone(),
                file_path: image_path.to_string_lossy().into_owned(),
                cue_path: Some(cue_path.to_string_lossy().into_owned()),
                start_secs: 1.0,
                end_secs: Some(2.0),
                duration_secs: 1.0,
                format: "WAV".to_string(),
                sample_rate: sr,
                bit_depth: 16,
                channels: 2,
                bitrate_kbps: 1411,
                is_favorite: false,
                cover_path: None,
                ..Default::default()
            },
        ];
        db.replace_album_tracks(&album.id, &tracks).unwrap();

        let report = measure_album_dr(&db, &album.id).unwrap();
        assert_eq!(report.measured_tracks, 2);
        let dr1 = report.tracks[0].dynamic_range_dr.expect("CUE track 1 DR");
        let dr2 = report.tracks[1].dynamic_range_dr.expect("CUE track 2 DR");
        assert!(dr1 <= 2, "expected compressed CUE track 1 DR <= 2, got DR{dr1}");
        assert!(dr2 >= 10, "expected dynamic CUE track 2 DR >= 10, got DR{dr2}");
        assert_ne!(dr1, dr2, "virtual CUE slices must measure distinct DR values");
    }
}
