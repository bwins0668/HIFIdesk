//! Pure-Rust Read-Only Mastering Edition Diff Laboratory.
//!
//! Compares two local audio master editions (A vs B) side-by-side in parallel:
//! - Container vs effective bit-depth (detecting 16-in-24 / zero-padded containers)
//! - Dynamic Range (TT-DR), Peak dBFS, RMS dBFS, Crest Factor, and 0 dBFS clipping counts
//! - Calibrated shared-Hz 48-bin spectrum alignment (`0 Hz .. shared_max_freq_hz`)
//! - Loudness-war compression and fake/upsampled Hi-Res detection with factual Chinese summary

use std::path::Path;

use crate::audio::ab_compare::{AbCompareManager, AbCompareState};
use crate::audio::cue_splitter::{
    align_cue_frame_index, probe_lossless_pcm_spec, stream_lossless_pcm_le_range, LosslessPcmSpec,
};
use crate::audio::mpv::dsd_tier_label;
use crate::audio::purity::{compute_dynamic_range_dr, inspect_track_purity, MasterPurityReport};
use crate::audio::sacd_iso::{inspect_sacd_iso, parse_sacd_track_uri};
use crate::audio::spectrum_audit::{
    analyze_file_spectrum, analyze_pcm_samples_spectrum, UltrasonicSpectrumReport,
    SPECTRUM_BIN_COUNT,
};
use crate::db::Database;
use crate::error::{AppError, AppResult};
use crate::models::{EditionDiffReport, EditionDiffRequest, EditionTrackMetrics, LocalTrack};

const MIN_DBFS: f64 = -120.0;
const MAX_DBFS: f64 = 0.0;
const MIN_LINEAR_AMPLITUDE: f64 = 1e-7;
const CLIPPING_THRESHOLD: f64 = 0.9999;
const MAX_EDITION_PREFIX_CHARS: usize = 56;
const CUE_SLICE_SPECTRUM_SAMPLES: usize = 16_384;

#[derive(Debug, Clone)]
struct ResolvedSide {
    track_id: Option<String>,
    title: String,
    artist: String,
    album_title: String,
    file_path: String,
    cue_path: Option<String>,
    sacd_track_no: Option<u32>,
    start_secs: f64,
    end_secs: Option<f64>,
    duration_secs: f64,
    format: String,
    sample_rate: u32,
    bit_depth: u16,
    channels: u16,
    explicit_label: Option<String>,
}

struct AnalyzedSide {
    metrics: EditionTrackMetrics,
    track_max_freq_hz: u32,
}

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

fn sanitize_dbfs(val: f64) -> f64 {
    if val.is_finite() {
        val.clamp(MIN_DBFS, MAX_DBFS)
    } else {
        MIN_DBFS
    }
}

fn linear_to_dbfs(amp: f64) -> f64 {
    round_2dp(20.0 * amp.max(MIN_LINEAR_AMPLITUDE).log10())
}

fn has_ascii_prefix_ignore_case(raw: &str, prefix: &str) -> bool {
    raw.as_bytes()
        .get(..prefix.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(prefix.as_bytes()))
}

fn is_http_url(raw: &str) -> bool {
    has_ascii_prefix_ignore_case(raw, "http://") || has_ascii_prefix_ignore_case(raw, "https://")
}

/// Extract a physical path and optional 1-based track number from either a normal local path or
/// a `sacd-iso://<path>[#track=N]` URI.
fn unwrap_sacd_uri_path(raw: &str) -> (String, Option<u32>) {
    let trimmed = raw.trim();
    if !has_ascii_prefix_ignore_case(trimmed, "sacd-iso://") {
        return (trimmed.to_string(), None);
    }
    let rest = &trimmed[11..];
    if let Some((path_part, frag)) = rest.split_once('#') {
        let track_no = frag
            .trim()
            .strip_prefix("track=")
            .or_else(|| frag.trim().strip_prefix("TRACK="))
            .and_then(|num| num.trim().parse::<u32>().ok())
            .filter(|&n| n > 0);
        (path_part.trim().to_string(), track_no)
    } else {
        (rest.trim().to_string(), None)
    }
}

fn is_virtual_cue_pcm_slice(side: &ResolvedSide) -> bool {
    if side.sacd_track_no.is_some() {
        return false;
    }
    let has_cue = side
        .cue_path
        .as_deref()
        .map(str::trim)
        .is_some_and(|c| !c.is_empty() && !has_ascii_prefix_ignore_case(c, "sacd-iso://"));
    let has_bounds = (side.start_secs.is_finite() && side.start_secs > 0.0)
        || side.end_secs.is_some_and(|e| e.is_finite() && e > 0.0);
    has_cue && has_bounds
}

fn extract_parent_dir_label(file_path: &str) -> Option<String> {
    let segments: Vec<&str> = file_path
        .trim()
        .split(|c| c == '/' || c == '\\')
        .map(str::trim)
        .filter(|seg| !seg.is_empty() && *seg != "." && *seg != "..")
        .filter(|seg| {
            !(seg.len() == 2
                && seg.as_bytes()[0].is_ascii_alphabetic()
                && seg.as_bytes()[1] == b':')
        })
        .collect();
    if segments.len() >= 2 {
        Some(segments[segments.len() - 2].to_string())
    } else {
        None
    }
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    let count = text.chars().count();
    if count <= max_chars {
        text.to_string()
    } else if max_chars <= 1 {
        text.chars().take(max_chars).collect()
    } else {
        let mut out: String = text.chars().take(max_chars - 1).collect();
        out.push('…');
        out
    }
}

fn format_khz(sample_rate: u32) -> String {
    if sample_rate % 1000 == 0 {
        format!("{}kHz", sample_rate / 1000)
    } else {
        let khz = format!("{:.1}", sample_rate as f64 / 1000.0);
        format!("{}kHz", khz.trim_end_matches(".0"))
    }
}

fn format_edition_spec(
    format_name: &str,
    bit_depth: u16,
    sample_rate: u32,
    channels: u16,
    is_dsd: bool,
) -> String {
    let upper = format_name.trim().to_ascii_uppercase();
    if is_dsd {
        let tier = if sample_rate > 0 {
            dsd_tier_label(sample_rate).to_string()
        } else if upper.starts_with("DSD") && upper.len() > 3 {
            upper
        } else {
            "DSD64".to_string()
        };
        let mut parts = vec![tier];
        if sample_rate >= 1_000_000 {
            parts.push(format!("{:.1}MHz", sample_rate as f64 / 1_000_000.0));
        } else if sample_rate > 0 {
            parts.push(format_khz(sample_rate));
        }
        if channels > 2 {
            parts.push(format!("{}ch", channels));
        }
        return parts.join(" ");
    }

    let codec = if upper.is_empty() {
        "AUDIO".to_string()
    } else if upper == "AIF" {
        "AIFF".to_string()
    } else {
        upper
    };

    let mut parts = vec![codec];
    if bit_depth > 0 && sample_rate > 0 {
        parts.push(format!("{}bit/{}", bit_depth, format_khz(sample_rate)));
    } else if sample_rate > 0 {
        parts.push(format_khz(sample_rate));
    } else if bit_depth > 0 {
        parts.push(format!("{}bit", bit_depth));
    }
    if channels > 2 {
        parts.push(format!("{}ch", channels));
    }
    parts.join(" ")
}

fn derive_clean_edition_label(
    explicit_label: Option<&str>,
    file_path: &str,
    title: &str,
    format_name: &str,
    bit_depth: u16,
    sample_rate: u32,
    channels: u16,
    is_dsd: bool,
) -> String {
    if let Some(lbl) = explicit_label.map(str::trim).filter(|s| !s.is_empty()) {
        return lbl.to_string();
    }

    let spec = format_edition_spec(format_name, bit_depth, sample_rate, channels, is_dsd);
    let source_label = extract_parent_dir_label(file_path)
        .or_else(|| {
            let trimmed = title.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            }
        })
        .or_else(|| {
            Path::new(file_path)
                .file_stem()
                .and_then(|s| s.to_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
        });

    match source_label {
        Some(raw) => {
            let prefix = truncate_chars(&raw, MAX_EDITION_PREFIX_CHARS);
            if spec.is_empty()
                || prefix
                    .to_ascii_lowercase()
                    .contains(&spec.to_ascii_lowercase())
            {
                prefix
            } else {
                format!("{prefix} · {spec}")
            }
        }
        None => spec,
    }
}

fn find_ab_slot_track(ab_state: Option<&AbCompareState>, track_id: &str) -> Option<LocalTrack> {
    let st = ab_state?;
    if let Some(ref slot_a) = st.slot_a {
        if slot_a.track.id == track_id {
            return Some(slot_a.track.clone());
        }
    }
    if let Some(ref slot_b) = st.slot_b {
        if slot_b.track.id == track_id {
            return Some(slot_b.track.clone());
        }
    }
    None
}

fn validate_physical_path(raw_path: &str, side_tag: &str) -> AppResult<(String, Option<u32>)> {
    let trimmed = raw_path.trim();
    if trimmed.is_empty() {
        return Err(AppError::InvalidInput(format!(
            "版本 {side_tag} 文件路径为空"
        )));
    }
    if is_http_url(trimmed) {
        return Err(AppError::InvalidInput(format!(
            "版本 {side_tag} 为网络流地址，仅支持本地音频文件对比"
        )));
    }
    let (physical_path, uri_track_no) = unwrap_sacd_uri_path(trimmed);
    if physical_path.is_empty() || !Path::new(&physical_path).is_file() {
        return Err(AppError::InvalidInput(format!(
            "版本 {side_tag} 音频文件不存在: {trimmed}"
        )));
    }
    Ok((physical_path, uri_track_no))
}

fn resolve_edition_side(
    side_tag: &str,
    db: &Database,
    ab_state: Option<&AbCompareState>,
    track_id_opt: Option<&str>,
    file_path_opt: Option<&str>,
    label_opt: Option<&str>,
) -> AppResult<ResolvedSide> {
    let track_id = track_id_opt.map(str::trim).filter(|s| !s.is_empty());
    let direct_path = file_path_opt.map(str::trim).filter(|s| !s.is_empty());
    let explicit_label = label_opt
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);

    if let Some(tid) = track_id {
        let found_track = db
            .get_local_track(tid)?
            .or_else(|| find_ab_slot_track(ab_state, tid));

        if let Some(track) = found_track {
            let (physical_path, uri_track_no) = validate_physical_path(&track.file_path, side_tag)?;
            let sacd_track_no = parse_sacd_track_uri(track.cue_path.as_deref()).or(uri_track_no);
            let album_title = if !track.album_id.trim().is_empty() {
                db.get_local_album(&track.album_id)
                    .ok()
                    .flatten()
                    .map(|album| album.title)
                    .unwrap_or_default()
            } else {
                String::new()
            };
            let title = if !track.title.trim().is_empty() {
                track.title.clone()
            } else {
                Path::new(&physical_path)
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("Unknown Track")
                    .to_string()
            };
            return Ok(ResolvedSide {
                track_id: Some(track.id),
                title,
                artist: track.artist,
                album_title,
                file_path: physical_path,
                cue_path: track.cue_path,
                sacd_track_no,
                start_secs: if track.start_secs.is_finite() {
                    track.start_secs.max(0.0)
                } else {
                    0.0
                },
                end_secs: track.end_secs.filter(|e| e.is_finite() && *e > 0.0),
                duration_secs: if track.duration_secs.is_finite() && track.duration_secs > 0.0 {
                    track.duration_secs
                } else {
                    0.0
                },
                format: track.format,
                sample_rate: track.sample_rate,
                bit_depth: track.bit_depth,
                channels: track.channels,
                explicit_label,
            });
        }

        if direct_path.is_none() {
            return Err(AppError::InvalidInput(format!(
                "未找到版本 {side_tag} 对应的音轨记录: {tid}"
            )));
        }
    }

    if let Some(raw_fp) = direct_path {
        let (physical_path, uri_track_no) = validate_physical_path(raw_fp, side_tag)?;
        let path_ref = Path::new(&physical_path);
        let title = path_ref
            .file_stem()
            .and_then(|s| s.to_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("Unknown Track")
            .to_string();
        let album_title = extract_parent_dir_label(&physical_path).unwrap_or_default();
        return Ok(ResolvedSide {
            track_id: track_id.map(ToString::to_string),
            title,
            artist: String::new(),
            album_title,
            file_path: physical_path,
            cue_path: None,
            sacd_track_no: uri_track_no,
            start_secs: 0.0,
            end_secs: None,
            duration_secs: 0.0,
            format: String::new(),
            sample_rate: 0,
            bit_depth: 0,
            channels: 0,
            explicit_label,
        });
    }

    Err(AppError::InvalidInput(format!(
        "请为版本 {side_tag} 指定有效的音轨 ID 或本地文件路径"
    )))
}

fn classify_integer_bit_depth_local(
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

struct CueSliceAudit {
    effective_bit_depth: u16,
    purity_verdict: &'static str,
    purity_label: &'static str,
    dynamic_range_dr: Option<u8>,
    peak_dbfs: Option<f64>,
    rms_dbfs: Option<f64>,
    clipped_samples: u64,
    frames_measured: u64,
    spectrum: Option<UltrasonicSpectrumReport>,
}

fn measure_cue_pcm_slice(
    path: &Path,
    spec: &LosslessPcmSpec,
    is_flac_source: bool,
    start_frame: u64,
    end_frame: Option<u64>,
) -> AppResult<CueSliceAudit> {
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

    // Capture a contiguous mono PCM window centered inside the CUE slice for artifact-free FFT.
    let spec_win_start = est_slice_frames
        .saturating_sub(CUE_SLICE_SPECTRUM_SAMPLES as u64)
        / 2;
    let spec_win_end = spec_win_start.saturating_add(CUE_SLICE_SPECTRUM_SAMPLES as u64);
    let mut mono_window = Vec::with_capacity(
        (est_slice_frames as usize).min(CUE_SLICE_SPECTRUM_SAMPLES),
    );

    let int_bps = spec.bits_per_sample.clamp(4, 32);
    let int_scale = (1u64 << (int_bps - 1)) as f64;
    let int_bit_mask: u32 = if int_bps >= 32 {
        u32::MAX
    } else {
        (1u32 << int_bps) - 1
    };

    let mut or_mask = 0u32;
    let mut global_max_abs = 0.0_f64;
    let mut global_sum_sq = 0.0_f64;
    let mut total_samples = 0u64;
    let mut clipped_samples = 0u64;
    let mut block_stats: Vec<(f64, f64)> = Vec::new();

    let mut cur_max_abs = 0.0_f64;
    let mut cur_sum_sq = 0.0_f64;
    let mut cur_samples = 0u64;
    let mut cur_frames = 0u64;
    let mut cur_clipped = 0u64;
    let mut cur_or_mask = 0u32;
    let mut seen_frames = 0u64;

    let flush_block = |or_mask: &mut u32,
                       global_max_abs: &mut f64,
                       global_sum_sq: &mut f64,
                       total_samples: &mut u64,
                       clipped_samples: &mut u64,
                       block_stats: &mut Vec<(f64, f64)>,
                       cur_max_abs: &mut f64,
                       cur_sum_sq: &mut f64,
                       cur_samples: &mut u64,
                       cur_frames: &mut u64,
                       cur_clipped: &mut u64,
                       cur_or_mask: &mut u32| {
        if *cur_samples == 0 {
            return;
        }
        *or_mask |= *cur_or_mask;
        if *cur_max_abs > *global_max_abs {
            *global_max_abs = *cur_max_abs;
        }
        *global_sum_sq += *cur_sum_sq;
        *total_samples += *cur_samples;
        *clipped_samples += *cur_clipped;
        let block_rms = (*cur_sum_sq / (*cur_samples as f64)).sqrt();
        block_stats.push((*cur_max_abs, block_rms));

        *cur_max_abs = 0.0;
        *cur_sum_sq = 0.0;
        *cur_samples = 0;
        *cur_frames = 0;
        *cur_clipped = 0;
        *cur_or_mask = 0;
    };

    let (_, frames_emitted) =
        stream_lossless_pcm_le_range(path, start_frame, end_frame, |chunk| {
            for frame_slice in chunk.chunks_exact(frame_bytes) {
                let collect_mono = seen_frames >= spec_win_start
                    && seen_frames < spec_win_end
                    && mono_window.len() < CUE_SLICE_SPECTRUM_SAMPLES;
                let mut mono_sum = 0.0_f64;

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
                                let signed = if is_flac_source {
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
                    if collect_mono {
                        mono_sum += s;
                    }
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

                if collect_mono {
                    mono_window.push(mono_sum / (channels as f64));
                }

                seen_frames += 1;
                cur_frames += 1;
                if cur_frames >= block_frames {
                    flush_block(
                        &mut or_mask,
                        &mut global_max_abs,
                        &mut global_sum_sq,
                        &mut total_samples,
                        &mut clipped_samples,
                        &mut block_stats,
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
        &mut or_mask,
        &mut global_max_abs,
        &mut global_sum_sq,
        &mut total_samples,
        &mut clipped_samples,
        &mut block_stats,
        &mut cur_max_abs,
        &mut cur_sum_sq,
        &mut cur_samples,
        &mut cur_frames,
        &mut cur_clipped,
        &mut cur_or_mask,
    );

    let (effective_bit_depth, purity_verdict, purity_label) = if spec.is_float {
        if spec.bits_per_sample >= 64 {
            (64, "trueMaster", "64-bit 浮点原生无损")
        } else {
            (32, "trueMaster", "32-bit 浮点原生无损")
        }
    } else {
        classify_integer_bit_depth_local(spec.bits_per_sample, or_mask)
    };

    let peak_dbfs = if total_samples > 0 {
        Some(linear_to_dbfs(global_max_abs))
    } else {
        None
    };
    let rms_dbfs = if total_samples > 0 {
        let rms = (global_sum_sq / (total_samples as f64)).sqrt();
        Some(linear_to_dbfs(rms))
    } else {
        None
    };
    let dynamic_range_dr = compute_dynamic_range_dr(&block_stats);
    let spectrum = if mono_window.len() >= 256 && spec.sample_rate > 0 {
        Some(analyze_pcm_samples_spectrum(&mono_window, spec.sample_rate))
    } else {
        None
    };

    Ok(CueSliceAudit {
        effective_bit_depth,
        purity_verdict,
        purity_label,
        dynamic_range_dr,
        peak_dbfs,
        rms_dbfs,
        clipped_samples,
        frames_measured: frames_emitted,
        spectrum,
    })
}

fn inspect_sacd_iso_side(side: &ResolvedSide, path: &Path) -> AppResult<AnalyzedSide> {
    let info = inspect_sacd_iso(path)?;
    let sample_rate = info.sample_rate.max(side.sample_rate).max(2_822_400);
    let nyquist_hz = sample_rate / 2;
    let track_max_freq_hz = nyquist_hz.min(48_000);
    let format = dsd_tier_label(sample_rate).to_string();

    let matched_track = side
        .sacd_track_no
        .and_then(|no| info.tracks.iter().find(|t| t.track_no == no))
        .or_else(|| info.tracks.first());

    let title = if !side.title.trim().is_empty() {
        side.title.clone()
    } else {
        matched_track
            .map(|t| t.title.clone())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| info.album_title.clone())
    };
    let artist = if !side.artist.trim().is_empty() {
        side.artist.clone()
    } else {
        matched_track
            .map(|t| t.artist.clone())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| info.artist.clone())
    };
    let album_title = if !side.album_title.trim().is_empty() {
        side.album_title.clone()
    } else {
        info.album_title.clone()
    };
    let duration_secs = if side.duration_secs > 0.0 {
        side.duration_secs
    } else {
        matched_track.map(|t| t.duration_secs).unwrap_or(0.0)
    };
    let channels = side.channels.max(2);
    let edition_label = derive_clean_edition_label(
        side.explicit_label.as_deref(),
        &side.file_path,
        &title,
        &format,
        1,
        sample_rate,
        channels,
        true,
    );

    let metrics = EditionTrackMetrics {
        track_id: side.track_id.clone(),
        title,
        artist,
        album_title,
        edition_label,
        file_path: side.file_path.clone(),
        format,
        sample_rate,
        channels,
        duration_secs: round_2dp(duration_secs),
        container_bit_depth: 1,
        effective_bit_depth: 1,
        is_bit_padded: false,
        is_dsd: true,
        purity_verdict: "dsd1Bit".to_string(),
        purity_label: "1-bit DSD 原生位流".to_string(),
        dynamic_range_dr: None,
        peak_dbfs: None,
        rms_dbfs: None,
        crest_factor_db: None,
        clipped_samples: 0,
        spectrum_bins_dbfs: vec![MIN_DBFS; SPECTRUM_BIN_COUNT],
        aligned_bins_dbfs: Vec::new(),
        valid_bin_count: 0,
        nyquist_hz,
        cutoff_freq_hz: None,
        audible_band_mean_dbfs: MIN_DBFS,
        ultrasonic_band_mean_dbfs: None,
        spectrum_verdict: "dsdNative1Bit".to_string(),
        spectrum_verdict_label: "1-bit DSD 原生位流（不适用 PCM 截止判定）".to_string(),
    };

    Ok(AnalyzedSide {
        metrics,
        track_max_freq_hz,
    })
}

fn analyze_edition_side(side: &ResolvedSide) -> AppResult<AnalyzedSide> {
    let path = Path::new(&side.file_path);

    let is_iso_ext = path
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("iso"));
    if side.sacd_track_no.is_some() || is_iso_ext {
        return inspect_sacd_iso_side(side, path);
    }

    let mut purity: MasterPurityReport = inspect_track_purity(path)?;
    let mut slice_frames_measured: Option<u64> = None;

    if purity.integrity_ok && is_virtual_cue_pcm_slice(side) {
        if let Ok(spec) = probe_lossless_pcm_spec(path) {
            let (start_frame, _) = align_cue_frame_index(side.start_secs, spec.sample_rate);
            let end_frame = if let Some(end_s) = side
                .end_secs
                .filter(|s| s.is_finite() && *s > side.start_secs)
            {
                Some(align_cue_frame_index(end_s, spec.sample_rate).0)
            } else if side.duration_secs.is_finite() && side.duration_secs > 0.0 {
                Some(align_cue_frame_index(side.start_secs + side.duration_secs, spec.sample_rate).0)
            } else {
                None
            };
            let is_flac = purity.format.eq_ignore_ascii_case("FLAC");
            if let Ok(audit) = measure_cue_pcm_slice(path, &spec, is_flac, start_frame, end_frame) {
                if audit.frames_measured > 0 {
                    purity.effective_bit_depth = audit.effective_bit_depth;
                    purity.purity_verdict = audit.purity_verdict.to_string();
                    purity.purity_label = audit.purity_label.to_string();
                    purity.dynamic_range_dr = audit.dynamic_range_dr;
                    purity.peak_dbfs = audit.peak_dbfs;
                    purity.rms_dbfs = audit.rms_dbfs;
                    purity.clipped_samples = audit.clipped_samples;
                    slice_frames_measured = Some(audit.frames_measured);
                    if let Some(slice_spec) = audit.spectrum {
                        purity.spectrum = Some(slice_spec);
                    }
                }
            }
        }
    }

    if purity.spectrum.is_none() && purity.integrity_ok {
        purity.spectrum = analyze_file_spectrum(path);
    }

    let sample_rate = if purity.sample_rate > 0 {
        purity.sample_rate
    } else {
        side.sample_rate
    };
    let channels = if purity.channels > 0 {
        purity.channels
    } else {
        side.channels
    };
    let container_bit_depth = if purity.container_bit_depth > 0 {
        purity.container_bit_depth
    } else {
        side.bit_depth
    };
    let effective_bit_depth = if purity.effective_bit_depth > 0 {
        purity.effective_bit_depth
    } else {
        container_bit_depth
    };
    let format = if !purity.format.trim().is_empty() {
        purity.format.clone()
    } else if !side.format.trim().is_empty() {
        side.format.clone()
    } else {
        path.extension()
            .and_then(|e| e.to_str())
            .map(|s| s.to_ascii_uppercase())
            .unwrap_or_else(|| "AUDIO".to_string())
    };

    let is_dsd = container_bit_depth == 1
        || sample_rate >= 2_800_000
        || purity.purity_verdict == "dsd1Bit";
    let is_bit_padded = !is_dsd
        && container_bit_depth > 16
        && effective_bit_depth > 0
        && effective_bit_depth < container_bit_depth;
    let crest_factor_db = match (purity.peak_dbfs, purity.rms_dbfs) {
        (Some(p), Some(r)) if p.is_finite() && r.is_finite() => Some(round_2dp((p - r).abs())),
        _ => None,
    };

    let duration_secs = if side.duration_secs > 0.0 {
        round_2dp(side.duration_secs)
    } else if let Some(frames) = slice_frames_measured.filter(|&f| f > 0 && sample_rate > 0) {
        round_2dp((frames as f64) / (sample_rate as f64))
    } else if sample_rate > 0 && purity.total_frames > 0 {
        round_2dp((purity.total_frames as f64) / (sample_rate as f64))
    } else {
        0.0
    };

    let edition_label = derive_clean_edition_label(
        side.explicit_label.as_deref(),
        &side.file_path,
        &side.title,
        &format,
        container_bit_depth,
        sample_rate,
        channels,
        is_dsd,
    );

    let (
        spectrum_bins_dbfs,
        track_max_freq_hz,
        nyquist_hz,
        cutoff_freq_hz,
        audible_band_mean_dbfs,
        ultrasonic_band_mean_dbfs,
        spectrum_verdict,
        spectrum_verdict_label,
    ) = match purity.spectrum {
        Some(spec) => {
            let nyq = if spec.nyquist_hz > 0 {
                spec.nyquist_hz
            } else {
                sample_rate / 2
            };
            let max_hz = if spec.max_freq_hz > 0 {
                spec.max_freq_hz
            } else {
                nyq.min(48_000)
            };
            (
                spec.bins_dbfs,
                max_hz,
                nyq,
                spec.cutoff_freq_hz,
                spec.audible_band_mean_dbfs,
                spec.ultrasonic_band_mean_dbfs,
                spec.verdict,
                spec.verdict_label,
            )
        }
        None => {
            let nyq = sample_rate / 2;
            let max_hz = nyq.min(48_000);
            let (v, vl) = if is_dsd {
                (
                    "dsdNative1Bit".to_string(),
                    "1-bit DSD 原生位流（不适用 PCM 截止判定）".to_string(),
                )
            } else {
                (String::new(), "无频谱数据".to_string())
            };
            (
                vec![MIN_DBFS; SPECTRUM_BIN_COUNT],
                max_hz,
                nyq,
                None,
                MIN_DBFS,
                None,
                v,
                vl,
            )
        }
    };

    let metrics = EditionTrackMetrics {
        track_id: side.track_id.clone(),
        title: side.title.clone(),
        artist: side.artist.clone(),
        album_title: side.album_title.clone(),
        edition_label,
        file_path: side.file_path.clone(),
        format,
        sample_rate,
        channels,
        duration_secs,
        container_bit_depth,
        effective_bit_depth,
        is_bit_padded,
        is_dsd,
        purity_verdict: purity.purity_verdict,
        purity_label: purity.purity_label,
        dynamic_range_dr: purity.dynamic_range_dr,
        peak_dbfs: purity.peak_dbfs,
        rms_dbfs: purity.rms_dbfs,
        crest_factor_db,
        clipped_samples: purity.clipped_samples,
        spectrum_bins_dbfs,
        aligned_bins_dbfs: Vec::new(),
        valid_bin_count: 0,
        nyquist_hz,
        cutoff_freq_hz,
        audible_band_mean_dbfs,
        ultrasonic_band_mean_dbfs,
        spectrum_verdict,
        spectrum_verdict_label,
    };

    Ok(AnalyzedSide {
        metrics,
        track_max_freq_hz,
    })
}

/// Resample a track's spectrum bins (spanning `0 .. track_max_freq_hz`) onto a calibrated 48-bin
/// shared frequency axis (`0 .. shared_max_freq_hz`).
///
/// Output bin `i` is evaluated at center frequency `f = (i + 0.5) / 48.0 * shared_max_freq_hz`:
/// - When `f <= track_max_freq_hz`: linearly interpolated from `bins` and counted in `valid_bin_count`.
/// - When `f > track_max_freq_hz`: filled with `-120.0` dBFS so a 44.1 kHz CD master stops accurately
///   at `22.05 kHz` on a `0 .. 48 kHz` axis alongside a 96/192 kHz master.
pub fn align_bins_to_shared_axis(
    bins: &[f64],
    track_max_freq_hz: u32,
    shared_max_freq_hz: u32,
) -> (Vec<f64>, usize) {
    if bins.is_empty() || track_max_freq_hz == 0 || shared_max_freq_hz == 0 {
        return (vec![MIN_DBFS; SPECTRUM_BIN_COUNT], 0);
    }

    let n_out = SPECTRUM_BIN_COUNT;
    let n_src = bins.len();
    let track_max = track_max_freq_hz as f64;
    let shared_max = shared_max_freq_hz as f64;

    let mut aligned = Vec::with_capacity(n_out);
    let mut valid_bin_count = 0usize;

    for i in 0..n_out {
        let freq = ((i as f64) + 0.5) / (n_out as f64) * shared_max;
        if freq <= track_max {
            let pos = ((freq / track_max) * (n_src as f64) - 0.5)
                .clamp(0.0, (n_src.saturating_sub(1)) as f64);
            let lo = pos.floor() as usize;
            let hi = (lo + 1).min(n_src.saturating_sub(1));
            let frac = pos - (lo as f64);
            let v_lo = sanitize_dbfs(bins[lo]);
            let v_hi = sanitize_dbfs(bins[hi]);
            let interp = round_1dp((v_lo + (v_hi - v_lo) * frac).clamp(MIN_DBFS, MAX_DBFS));
            aligned.push(interp);
            valid_bin_count += 1;
        } else {
            aligned.push(MIN_DBFS);
        }
    }

    (aligned, valid_bin_count)
}

fn build_summary_verdict(track_a: &EditionTrackMetrics, track_b: &EditionTrackMetrics) -> String {
    let mut parts: Vec<String> = Vec::new();

    if let (Some(dr_a), Some(dr_b)) = (track_a.dynamic_range_dr, track_b.dynamic_range_dr) {
        if dr_a > dr_b.saturating_add(1) {
            parts.push(format!(
                "A 版动态范围更高（DR{dr_a} vs DR{dr_b}，差值 +{}）",
                dr_a - dr_b
            ));
        } else if dr_b > dr_a.saturating_add(1) {
            parts.push(format!(
                "B 版动态范围更高（DR{dr_b} vs DR{dr_a}，差值 +{}）",
                dr_b - dr_a
            ));
        } else {
            parts.push(format!("两版动态范围相近（DR{dr_a} vs DR{dr_b}）"));
        }
    }

    match (track_a.clipped_samples, track_b.clipped_samples) {
        (0, b) if b > 0 => parts.push(format!("B 版检出 {b} 处 0 dBFS 削波采样，A 版无削波")),
        (a, 0) if a > 0 => parts.push(format!("A 版检出 {a} 处 0 dBFS 削波采样，B 版无削波")),
        (a, b) if a > 0 && b > 0 => {
            parts.push(format!("两版均存在 0 dBFS 削波（A 版 {a} 处，B 版 {b} 处）"));
        }
        _ => {}
    }

    for (label, m) in [("A", track_a), ("B", track_b)] {
        if m.is_bit_padded {
            parts.push(format!(
                "{label} 版容器为 {}-bit，实测有效位深仅 {}-bit（低位补零）",
                m.container_bit_depth, m.effective_bit_depth
            ));
        }
        if m.spectrum_verdict == "suspectedUpsample" {
            parts.push(format!("{label} 版高频在 22 kHz 附近截止，疑似升频封装"));
        } else if m.spectrum_verdict == "lossyTranscode" {
            parts.push(format!("{label} 版高频存在陡降截止，疑似有损转码"));
        }
    }

    match (
        track_a.ultrasonic_band_mean_dbfs,
        track_b.ultrasonic_band_mean_dbfs,
    ) {
        (Some(ua), Some(ub)) if ua.is_finite() && ub.is_finite() && (ua - ub).abs() >= 3.0 => {
            if ua > ub {
                parts.push(format!("A 版 >22 kHz 超声频段能量高 {:.1} dB", ua - ub));
            } else {
                parts.push(format!("B 版 >22 kHz 超声频段能量高 {:.1} dB", ub - ua));
            }
        }
        (Some(_), None) if track_a.spectrum_verdict == "nativeHiRes" => {
            parts.push("A 版保留 22 kHz 以上原生高频延伸".to_string());
        }
        (None, Some(_)) if track_b.spectrum_verdict == "nativeHiRes" => {
            parts.push("B 版保留 22 kHz 以上原生高频延伸".to_string());
        }
        _ => {}
    }

    if parts.is_empty() {
        format!(
            "两版规格对照完成：A 版 {} 与 B 版 {}。",
            track_a.format, track_b.format
        )
    } else {
        format!("{}。", parts.join("；"))
    }
}

/// Compare two audio master editions side-by-side in read-only mode.
pub fn compare_track_editions(
    db: &Database,
    ab_compare: Option<&AbCompareManager>,
    req: &EditionDiffRequest,
) -> AppResult<EditionDiffReport> {
    let ab_state = ab_compare.map(AbCompareManager::state);

    let side_a = resolve_edition_side(
        "A",
        db,
        ab_state.as_ref(),
        req.track_a_id.as_deref(),
        req.file_a_path.as_deref(),
        req.label_a.as_deref(),
    )?;
    let side_b = resolve_edition_side(
        "B",
        db,
        ab_state.as_ref(),
        req.track_b_id.as_deref(),
        req.file_b_path.as_deref(),
        req.label_b.as_deref(),
    )?;

    let (analyzed_a, analyzed_b) =
        std::thread::scope(|s| -> AppResult<(AnalyzedSide, AnalyzedSide)> {
            let handle_a = s.spawn(|| analyze_edition_side(&side_a));
            let res_b = analyze_edition_side(&side_b);
            let res_a = handle_a
                .join()
                .map_err(|_| AppError::Internal("版本 A 声学分析线程异常中止".to_string()))?;
            Ok((res_a?, res_b?))
        })?;

    let mut track_a = analyzed_a.metrics;
    let mut track_b = analyzed_b.metrics;

    let shared_max_freq_hz = analyzed_a
        .track_max_freq_hz
        .max(analyzed_b.track_max_freq_hz)
        .max(22_050)
        .min(48_000);

    let (aligned_a, valid_a) = align_bins_to_shared_axis(
        &track_a.spectrum_bins_dbfs,
        analyzed_a.track_max_freq_hz,
        shared_max_freq_hz,
    );
    let (aligned_b, valid_b) = align_bins_to_shared_axis(
        &track_b.spectrum_bins_dbfs,
        analyzed_b.track_max_freq_hz,
        shared_max_freq_hz,
    );

    track_a.aligned_bins_dbfs = aligned_a;
    track_a.valid_bin_count = valid_a;
    track_b.aligned_bins_dbfs = aligned_b;
    track_b.valid_bin_count = valid_b;

    let dr_delta = match (track_a.dynamic_range_dr, track_b.dynamic_range_dr) {
        (Some(a), Some(b)) => Some(i16::from(a) - i16::from(b)),
        _ => None,
    };
    let rms_delta_db = match (track_a.rms_dbfs, track_b.rms_dbfs) {
        (Some(a), Some(b)) if a.is_finite() && b.is_finite() => Some(round_2dp(a - b)),
        _ => None,
    };
    let peak_delta_db = match (track_a.peak_dbfs, track_b.peak_dbfs) {
        (Some(a), Some(b)) if a.is_finite() && b.is_finite() => Some(round_2dp(a - b)),
        _ => None,
    };
    let ultrasonic_delta_db = match (
        track_a.ultrasonic_band_mean_dbfs,
        track_b.ultrasonic_band_mean_dbfs,
    ) {
        (Some(a), Some(b)) if a.is_finite() && b.is_finite() => Some(round_2dp(a - b)),
        _ => None,
    };
    let clipped_delta = (track_a.clipped_samples.min(i64::MAX as u64) as i64)
        - (track_b.clipped_samples.min(i64::MAX as u64) as i64);

    let has_low_dr_compressed = |m: &EditionTrackMetrics| -> bool {
        let low_dr = m.dynamic_range_dr.is_some_and(|dr| dr <= 7);
        let hot_clipped = m.clipped_samples > 0
            && (m.dynamic_range_dr.is_some_and(|dr| dr <= 9)
                || m.rms_dbfs.is_some_and(|rms| rms >= -11.0));
        low_dr || hot_clipped
    };
    let significant_dr_collapse = match (track_a.dynamic_range_dr, track_b.dynamic_range_dr) {
        (Some(a), Some(b)) => a.abs_diff(b) >= 3 && a.min(b) <= 8,
        _ => false,
    };
    let loudness_war_warning = has_low_dr_compressed(&track_a)
        || has_low_dr_compressed(&track_b)
        || significant_dr_collapse;

    let is_suspect_hires = |m: &EditionTrackMetrics| -> bool {
        m.is_bit_padded
            || m.purity_verdict == "paddedContainer"
            || m.spectrum_verdict == "suspectedUpsample"
            || m.spectrum_verdict == "lossyTranscode"
    };
    let fake_hires_warning = is_suspect_hires(&track_a) || is_suspect_hires(&track_b);

    let summary_verdict = build_summary_verdict(&track_a, &track_b);

    Ok(EditionDiffReport {
        track_a,
        track_b,
        shared_max_freq_hz,
        dr_delta,
        rms_delta_db,
        peak_delta_db,
        ultrasonic_delta_db,
        clipped_delta,
        loudness_war_warning,
        fake_hires_warning,
        summary_verdict,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::File;
    use std::io::Write;
    use tempfile::tempdir;

    fn write_wav_pcm_stereo(
        path: &Path,
        sample_rate: u32,
        bits_per_sample: u16,
        pcm_payload: &[u8],
    ) {
        let channels: u16 = 2;
        let bytes_per_sample = bits_per_sample / 8;
        let block_align = channels * bytes_per_sample;
        let byte_rate = sample_rate * u32::from(block_align);
        let data_size = pcm_payload.len() as u32;
        let riff_size = 36 + data_size;

        let mut file = File::create(path).expect("create synthetic WAV");
        file.write_all(b"RIFF").unwrap();
        file.write_all(&riff_size.to_le_bytes()).unwrap();
        file.write_all(b"WAVE").unwrap();
        file.write_all(b"fmt ").unwrap();
        file.write_all(&16u32.to_le_bytes()).unwrap();
        file.write_all(&1u16.to_le_bytes()).unwrap();
        file.write_all(&channels.to_le_bytes()).unwrap();
        file.write_all(&sample_rate.to_le_bytes()).unwrap();
        file.write_all(&byte_rate.to_le_bytes()).unwrap();
        file.write_all(&block_align.to_le_bytes()).unwrap();
        file.write_all(&bits_per_sample.to_le_bytes()).unwrap();
        file.write_all(b"data").unwrap();
        file.write_all(&data_size.to_le_bytes()).unwrap();
        file.write_all(pcm_payload).unwrap();
    }

    #[test]
    fn edition_diff_detects_loudness_war_clipping_and_16_in_24_bit_padding() {
        let dir = tempdir().unwrap();
        let db = Database::new_in_memory().unwrap();

        // Version A: 16-bit / 44.1 kHz clean high-DR master (zero clipping, natural transients)
        let path_a = dir.path().join("1986_original_cd_16_44.wav");
        let sr_a = 44_100u32;
        let frames_a = 44_100usize;
        let mut payload_a = Vec::with_capacity(frames_a * 4);
        for i in 0..frames_a {
            let t = (i as f64) / (sr_a as f64);
            let mut s = 0.055 * (std::f64::consts::TAU * 1_200.0 * t).sin()
                + 0.045 * (std::f64::consts::TAU * 5_500.0 * t).sin()
                + 0.035 * (std::f64::consts::TAU * 13_000.0 * t).sin()
                + 0.025 * (std::f64::consts::TAU * 19_500.0 * t).sin();
            // Inject 4 crisp musical transients (~0.84 peak, well below 0 dBFS clipping)
            if (5_000..5_024).contains(&i)
                || (15_000..15_024).contains(&i)
                || (25_000..25_024).contains(&i)
                || (35_000..35_024).contains(&i)
            {
                let phase = ((i % 24) as f64) / 24.0;
                s = 0.84 * (std::f64::consts::TAU * phase).sin();
            }
            let q = (s.clamp(-0.95, 0.95) * 32_767.0).round() as i16;
            let le = q.to_le_bytes();
            payload_a.extend_from_slice(&le);
            payload_a.extend_from_slice(&le);
        }
        write_wav_pcm_stereo(&path_a, sr_a, 16, &payload_a);

        // Version B: 24-bit / 96 kHz brickwalled clipped master with lowest 8 bits all zero (16-in-24)
        let path_b = dir.path().join("2020_remaster_24_96_padded.wav");
        let sr_b = 96_000u32;
        let frames_b = 48_000usize;
        let mut payload_b = Vec::with_capacity(frames_b * 6);
        for i in 0..frames_b {
            let t = (i as f64) / (sr_b as f64);
            let hot = 2.4
                * (0.65 * (std::f64::consts::TAU * 1_000.0 * t).sin()
                    + 0.45 * (std::f64::consts::TAU * 4_000.0 * t).sin()
                    + 0.30 * (std::f64::consts::TAU * 12_000.0 * t).sin());
            let clipped = hot.clamp(-1.0, 1.0);
            let q16 = (clipped * 32_767.0).round().clamp(-32_768.0, 32_767.0) as i16;
            let padded_24 = (q16 as i32) << 8;
            let le = padded_24.to_le_bytes();
            // Byte 0 is strictly 0x00 -> lowest 8 bits are zero-padded!
            assert_eq!(le[0], 0);
            payload_b.extend_from_slice(&le[0..3]);
            payload_b.extend_from_slice(&le[0..3]);
        }
        write_wav_pcm_stereo(&path_b, sr_b, 24, &payload_b);

        let req = EditionDiffRequest {
            track_a_id: None,
            file_a_path: Some(path_a.to_string_lossy().into_owned()),
            label_a: Some("1986 初版 CD".to_string()),
            track_b_id: None,
            file_b_path: Some(path_b.to_string_lossy().into_owned()),
            label_b: Some("2020 重制 24/96".to_string()),
        };

        let report = compare_track_editions(&db, None, &req).expect("compare_track_editions");
        assert_eq!(report.track_a.edition_label, "1986 初版 CD");
        assert_eq!(report.track_b.edition_label, "2020 重制 24/96");
        assert!(
            report.track_a.dynamic_range_dr > report.track_b.dynamic_range_dr,
            "expected clean CD DR ({:?}) > brickwalled remaster DR ({:?})",
            report.track_a.dynamic_range_dr,
            report.track_b.dynamic_range_dr
        );
        assert_eq!(report.track_a.clipped_samples, 0);
        assert!(report.track_b.clipped_samples > 0);
        assert!(!report.track_a.is_bit_padded);
        assert!(report.track_b.is_bit_padded);
        assert_eq!(report.track_b.container_bit_depth, 24);
        assert_eq!(report.track_b.effective_bit_depth, 16);
        assert!(report.loudness_war_warning);
        assert!(report.fake_hires_warning);
        assert!(!report.summary_verdict.trim().is_empty());

        // Missing side must be rejected with AppError::InvalidInput
        let missing_req = EditionDiffRequest {
            file_a_path: Some(path_a.to_string_lossy().into_owned()),
            ..Default::default()
        };
        assert!(matches!(
            compare_track_editions(&db, None, &missing_req),
            Err(AppError::InvalidInput(_))
        ));
    }

    #[test]
    fn edition_diff_calibrates_shared_frequency_axis_between_44k_and_96k() {
        let dir = tempdir().unwrap();
        let db = Database::new_in_memory().unwrap();

        // Version A: 16-bit / 44.1 kHz Red Book master
        let path_a = dir.path().join("cd_44k.wav");
        let sr_a = 44_100u32;
        let frames_a = 8_192usize;
        let mut payload_a = Vec::with_capacity(frames_a * 4);
        for i in 0..frames_a {
            let t = (i as f64) / (sr_a as f64);
            let s = 0.25 * (std::f64::consts::TAU * 1_200.0 * t).sin()
                + 0.20 * (std::f64::consts::TAU * 5_500.0 * t).sin()
                + 0.15 * (std::f64::consts::TAU * 13_000.0 * t).sin()
                + 0.12 * (std::f64::consts::TAU * 19_500.0 * t).sin();
            let q = (s.clamp(-0.95, 0.95) * 32_767.0).round() as i16;
            let le = q.to_le_bytes();
            payload_a.extend_from_slice(&le);
            payload_a.extend_from_slice(&le);
        }
        write_wav_pcm_stereo(&path_a, sr_a, 16, &payload_a);

        // Version B: true 24-bit / 96 kHz Hi-Res master with genuine ultrasonic harmonics
        let path_b = dir.path().join("hires_96k.wav");
        let sr_b = 96_000u32;
        let frames_b = 16_384usize;
        let mut payload_b = Vec::with_capacity(frames_b * 6);
        for i in 0..frames_b {
            let t = (i as f64) / (sr_b as f64);
            let s = 0.22 * (std::f64::consts::TAU * 1_500.0 * t).sin()
                + 0.18 * (std::f64::consts::TAU * 5_000.0 * t).sin()
                + 0.14 * (std::f64::consts::TAU * 12_000.0 * t).sin()
                + 0.10 * (std::f64::consts::TAU * 26_000.0 * t).sin()
                + 0.08 * (std::f64::consts::TAU * 34_000.0 * t).sin()
                + 0.06 * (std::f64::consts::TAU * 38_000.0 * t).sin();
            let mut q24 = (s.clamp(-0.95, 0.95) * 8_388_607.0).round() as i32;
            if i == 0 {
                q24 |= 1; // Ensure true 24-bit LSB activity
            }
            let le = q24.to_le_bytes();
            payload_b.extend_from_slice(&le[0..3]);
            payload_b.extend_from_slice(&le[0..3]);
        }
        write_wav_pcm_stereo(&path_b, sr_b, 24, &payload_b);

        let req = EditionDiffRequest {
            file_a_path: Some(path_a.to_string_lossy().into_owned()),
            file_b_path: Some(path_b.to_string_lossy().into_owned()),
            ..Default::default()
        };

        let report = compare_track_editions(&db, None, &req).expect("compare_track_editions");
        assert_eq!(report.shared_max_freq_hz, 48_000);
        assert_eq!(report.track_a.aligned_bins_dbfs.len(), SPECTRUM_BIN_COUNT);
        assert_eq!(report.track_b.aligned_bins_dbfs.len(), SPECTRUM_BIN_COUNT);
        assert!(
            (22..=23).contains(&report.track_a.valid_bin_count),
            "expected 44.1 kHz valid_bin_count in 22..=23, got {}",
            report.track_a.valid_bin_count
        );
        assert_eq!(report.track_b.valid_bin_count, SPECTRUM_BIN_COUNT);
        assert!(
            report.track_a.aligned_bins_dbfs[report.track_a.valid_bin_count..]
                .iter()
                .all(|&v| (v - MIN_DBFS).abs() < 1e-6),
            "bins beyond 44.1 kHz Nyquist must be padded at -120 dBFS"
        );
        assert!(!report.track_a.is_bit_padded);
        assert!(!report.track_b.is_bit_padded);
        assert!(!report.fake_hires_warning);
    }
}
