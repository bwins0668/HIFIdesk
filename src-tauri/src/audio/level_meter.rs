//! 100% Out-of-Band Read-Only Sidecar Stereo Peak / RMS / Crest / Phase Correlation Analyzer
//! for HiResDesk Desktop v12.0.0.
//!
//! STRICT REDLINE #0:
//! - ZERO `libmpv` interaction, ZERO `af=` audio filters, ZERO WASAPI Exclusive / DoP stream
//!   mutation, ZERO resampling or DSP in the playback chain!
//! - Opens local audio files strictly read-only (`File::open`), seeks O(1) directly to the live
//!   playback timestamp window (`~120 ms`), and computes equipment-grade stereo telemetry.
//! - Caches a lightweight single-file FLAC seek index (`SEEKTABLE` or fast sparse sync-frame
//!   index) so repeated ~150 ms UI telemetry polls complete in `< 1 ms`.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::Mutex;
use std::time::UNIX_EPOCH;

use crate::audio::cue_splitter::stream_lossless_pcm_le_range;
use crate::audio::sacd_iso::{parse_sacd_track_uri, SacdVirtualDsfReader};
use crate::audio::spectrum_audit::{decode_flac_int_frames_from_slice, FlacBasicInfo};
use crate::models::{LocalTrack, StereoTelemetrySnapshot};

const WINDOW_DURATION_SECS: f64 = 0.120;
const MIN_WINDOW_FRAMES: usize = 64;
const MAX_WINDOW_FRAMES: usize = 16_384;
const MAX_DSD_WINDOW_BYTES_PER_CH: usize = 32_768;
const MAX_CHUNKS_TO_SCAN: usize = 256;
const FLAC_SMALL_FILE_THRESHOLD: u64 = 512 * 1024;
const FLAC_SPARSE_INDEX_PROBES: usize = 64;
const FLAC_PROBE_WINDOW_BYTES: usize = 24 * 1024;
const FLAC_DECODE_CHUNK_BYTES: usize = 384 * 1024;
const MIN_DBFS_FLOOR: f64 = -96.0;
const CLIPPING_LINEAR_THRESHOLD: f64 = 0.99985;

// ============================================================================
// FLAC Lightweight Single-File Seek Index Cache
// ============================================================================

#[derive(Debug, Clone, Copy)]
struct FlacSeekPoint {
    sample_number: u64,
    byte_offset: u64,
}

#[derive(Debug, Clone)]
struct FlacSeekIndex {
    path_key: String,
    file_size: u64,
    mtime_nanos: u128,
    sample_rate: u32,
    channels: u16,
    bits_per_sample: u16,
    total_samples: u64,
    audio_offset: u64,
    points: Vec<FlacSeekPoint>,
}

/// Thread-safe, strictly read-only sidecar stereo level & phase correlation analyzer.
#[derive(Debug, Default)]
pub struct StereoLevelAnalyzer {
    flac_cache: Mutex<Option<FlacSeekIndex>>,
}

impl StereoLevelAnalyzer {
    pub fn new() -> Self {
        Self {
            flac_cache: Mutex::new(None),
        }
    }

    /// Sample a ~120 ms read-only stereo window of `track` at `rel_position_secs` and return
    /// Peak dBFS, RMS dBFS, Crest Factor dB, Phase Correlation `[-1.0, +1.0]`, and Clipping flag.
    pub fn sample_track_window(
        &self,
        track: &LocalTrack,
        rel_position_secs: f64,
    ) -> StereoTelemetrySnapshot {
        let raw_path = track.file_path.trim();
        let rel_pos = if rel_position_secs.is_finite() && rel_position_secs >= 0.0 {
            rel_position_secs
        } else {
            0.0
        };

        let unavailable = StereoTelemetrySnapshot {
            available: false,
            track_id: track.id.clone(),
            position_secs: round_3dp(rel_pos),
            ..Default::default()
        };

        if raw_path.is_empty()
            || raw_path.starts_with("http://")
            || raw_path.starts_with("https://")
            || raw_path.starts_with("dap-pending://")
        {
            return unavailable;
        }

        let path = Path::new(raw_path);
        if !path.is_file() {
            return unavailable;
        }

        let start_offset = if track.start_secs.is_finite() && track.start_secs > 0.0 {
            track.start_secs
        } else {
            0.0
        };
        let mut abs_secs = start_offset + rel_pos;
        if let Some(end_s) = track
            .end_secs
            .filter(|e| e.is_finite() && *e > start_offset)
        {
            let max_start = (end_s - 0.02).max(start_offset);
            abs_secs = abs_secs.min(max_start);
        }

        // 1. Virtual SACD ISO track (`sacd-iso://track/N`)
        if let Some(sacd_track_no) = parse_sacd_track_uri(track.cue_path.as_deref()) {
            return match sample_sacd_iso_window(path, sacd_track_no, rel_pos) {
                Some((left, right, channels)) => compute_stereo_metrics(
                    &track.id,
                    rel_pos,
                    channels,
                    true,
                    &left,
                    &right,
                ),
                None => unavailable,
            };
        }

        // 2. Dispatch by container magic bytes (read-only)
        let mut file = match File::open(path) {
            Ok(f) => f,
            Err(_) => return unavailable,
        };
        let meta = match file.metadata() {
            Ok(m) if m.is_file() && m.len() >= 16 => m,
            _ => return unavailable,
        };
        let file_size = meta.len();
        let mtime_nanos = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_nanos())
            .unwrap_or(0);

        let mut magic = [0u8; 16];
        let got = read_window_bytes(&mut file, 0, &mut magic).unwrap_or(0);
        if got < 12 {
            return unavailable;
        }

        // WAV / RF64
        if (&magic[0..4] == b"RIFF" || &magic[0..4] == b"RF64") && &magic[8..12] == b"WAVE" {
            return match sample_wav_window(&mut file, file_size, abs_secs) {
                Some((left, right, channels)) => compute_stereo_metrics(
                    &track.id,
                    rel_pos,
                    channels,
                    false,
                    &left,
                    &right,
                ),
                None => unavailable,
            };
        }

        // AIFF / AIFC
        if &magic[0..4] == b"FORM" && (&magic[8..12] == b"AIFF" || &magic[8..12] == b"AIFC") {
            return match sample_aiff_window(&mut file, file_size, abs_secs) {
                Some((left, right, channels)) => compute_stereo_metrics(
                    &track.id,
                    rel_pos,
                    channels,
                    false,
                    &left,
                    &right,
                ),
                None => unavailable,
            };
        }

        // FLAC (raw or ID3v2-prefixed)
        let flac_offset = if &magic[0..4] == b"fLaC" {
            Some(0u64)
        } else if &magic[0..3] == b"ID3" {
            id3v2_prefix_size(&magic[..10]).and_then(|off| {
                let mut post = [0u8; 4];
                if read_window_bytes(&mut file, off, &mut post).unwrap_or(0) == 4
                    && &post == b"fLaC"
                {
                    Some(off)
                } else {
                    None
                }
            })
        } else {
            None
        };
        if let Some(f_off) = flac_offset {
            return match self.sample_flac_window(
                path,
                &mut file,
                file_size,
                mtime_nanos,
                f_off,
                abs_secs,
            ) {
                Some((left, right, channels)) => compute_stereo_metrics(
                    &track.id,
                    rel_pos,
                    channels,
                    false,
                    &left,
                    &right,
                ),
                None => unavailable,
            };
        }

        // Sony DSF
        if &magic[0..4] == b"DSD " {
            return match sample_dsf_window(&mut file, file_size, abs_secs) {
                Some((left, right, channels)) => compute_stereo_metrics(
                    &track.id,
                    rel_pos,
                    channels,
                    true,
                    &left,
                    &right,
                ),
                None => unavailable,
            };
        }

        // Philips DSDIFF (.dff)
        if got >= 16 && &magic[0..4] == b"FRM8" && &magic[12..16] == b"DSD " {
            return match sample_dff_window(&mut file, file_size, abs_secs) {
                Some((left, right, channels)) => compute_stereo_metrics(
                    &track.id,
                    rel_pos,
                    channels,
                    true,
                    &left,
                    &right,
                ),
                None => unavailable,
            };
        }

        unavailable
    }

    fn get_or_build_flac_index(
        &self,
        path: &Path,
        file: &mut File,
        file_size: u64,
        mtime_nanos: u128,
        flac_offset: u64,
    ) -> Option<FlacSeekIndex> {
        let path_key = path.to_string_lossy().to_ascii_lowercase();
        {
            let guard = self
                .flac_cache
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(ref cached) = *guard {
                if cached.path_key == path_key
                    && cached.file_size == file_size
                    && cached.mtime_nanos == mtime_nanos
                {
                    return Some(cached.clone());
                }
            }
        }

        let built = build_flac_seek_index(path_key, file, file_size, mtime_nanos, flac_offset)?;
        {
            let mut guard = self
                .flac_cache
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            *guard = Some(built.clone());
        }
        Some(built)
    }

    fn sample_flac_window(
        &self,
        path: &Path,
        file: &mut File,
        file_size: u64,
        mtime_nanos: u128,
        flac_offset: u64,
        abs_secs: f64,
    ) -> Option<(Vec<f64>, Vec<f64>, u16)> {
        let index = self.get_or_build_flac_index(path, file, file_size, mtime_nanos, flac_offset)?;
        if index.sample_rate == 0 || index.channels == 0 {
            return None;
        }

        let target_frames = ((index.sample_rate as f64) * WINDOW_DURATION_SECS)
            .round()
            .clamp(MIN_WINDOW_FRAMES as f64, MAX_WINDOW_FRAMES as f64)
            as usize;

        let raw_start = (abs_secs * (index.sample_rate as f64)).round() as u64;
        let start_frame = if index.total_samples > 0 {
            let max_start = index.total_samples.saturating_sub(target_frames as u64);
            raw_start.min(max_start)
        } else {
            raw_start
        };
        let end_frame = start_frame.saturating_add(target_frames as u64);

        // Fast exact path for small FLAC files or near the beginning of the stream.
        if file_size <= FLAC_SMALL_FILE_THRESHOLD || start_frame <= 32_768 {
            if let Some(res) = sample_flac_via_range_decoder(path, start_frame, end_frame) {
                return Some(res);
            }
        }

        // Fast O(log N) seek via cached `FlacSeekIndex` (SEEKTABLE or sparse sync-frame index).
        let sp_idx = index
            .points
            .partition_point(|p| p.sample_number <= start_frame)
            .saturating_sub(1);
        let sp = index.points.get(sp_idx).copied().unwrap_or(FlacSeekPoint {
            sample_number: 0,
            byte_offset: index.audio_offset,
        });

        let basic = FlacBasicInfo {
            sample_rate: index.sample_rate,
            channels: index.channels,
            bits_per_sample: index.bits_per_sample,
            total_samples: index.total_samples,
        };
        let scale = (1u64 << (index.bits_per_sample.saturating_sub(1).min(31))) as f64;
        let ch_count = index.channels as usize;

        let mut read_offset = sp.byte_offset;
        let mut current_sample = sp.sample_number;

        // If the nearest seekpoint is still far away (no SEEKTABLE & sparse probes), jump using
        // linear byte interpolation so we never scan megabytes on a 150ms poll.
        let max_linear_walk = (index.sample_rate as u64).saturating_mul(3);
        let interpolated = start_frame.saturating_sub(sp.sample_number) > max_linear_walk
            && index.total_samples > 0;
        if interpolated {
            let audio_bytes = file_size.saturating_sub(index.audio_offset);
            let frac = ((start_frame as f64) / (index.total_samples as f64)).clamp(0.0, 0.99);
            read_offset = index
                .audio_offset
                .saturating_add((audio_bytes as f64 * frac) as u64)
                .min(file_size.saturating_sub(64));
        }

        let mut left = Vec::with_capacity(target_frames);
        let mut right = Vec::with_capacity(target_frames);
        let mut buf = vec![0u8; FLAC_DECODE_CHUNK_BYTES];

        for _ in 0..3 {
            if read_offset >= file_size || left.len() >= target_frames {
                break;
            }
            let avail = file_size.saturating_sub(read_offset);
            let to_read = (buf.len() as u64).min(avail) as usize;
            if to_read < 16 {
                break;
            }
            let got = read_window_bytes(file, read_offset, &mut buf[..to_read])?;
            if got < 16 {
                break;
            }

            let frames = decode_flac_int_frames_from_slice(&buf[..got], &basic, 24);
            if frames.is_empty() {
                break;
            }

            if interpolated {
                for frame in &frames {
                    let take = frame.block_size.min(target_frames.saturating_sub(left.len()));
                    push_flac_int_frame_lr(frame, ch_count, 0, take, scale, &mut left, &mut right);
                    if left.len() >= target_frames {
                        break;
                    }
                }
                break;
            }

            let mut decoded_any_for_window = false;
            for frame in &frames {
                let f_start = current_sample;
                let f_end = f_start.saturating_add(frame.block_size as u64);
                current_sample = f_end;

                if f_end <= start_frame {
                    continue;
                }
                let lo = start_frame.saturating_sub(f_start) as usize;
                let hi = (f_end.min(end_frame).saturating_sub(f_start)) as usize;
                if hi > lo {
                    push_flac_int_frame_lr(frame, ch_count, lo, hi, scale, &mut left, &mut right);
                    decoded_any_for_window = true;
                }
                if f_end >= end_frame || left.len() >= target_frames {
                    break;
                }
            }

            if decoded_any_for_window || left.len() >= target_frames {
                break;
            }
            // Advance past roughly 80% of this chunk (avoiding splitting the next sync header)
            read_offset = read_offset.saturating_add((got as u64 * 4) / 5);
        }

        if !left.is_empty() {
            return Some((left, right, index.channels));
        }

        // Final fallback: read a compact chunk at interpolated byte offset and decode first frames.
        let audio_bytes = file_size.saturating_sub(index.audio_offset);
        let frac = if index.total_samples > 0 {
            ((start_frame as f64) / (index.total_samples as f64)).clamp(0.0, 0.98)
        } else {
            0.0
        };
        let fallback_off = index
            .audio_offset
            .saturating_add((audio_bytes as f64 * frac) as u64)
            .min(file_size.saturating_sub(64));
        let to_read = (buf.len() as u64)
            .min(file_size.saturating_sub(fallback_off)) as usize;
        if to_read >= 16 {
            let got = read_window_bytes(file, fallback_off, &mut buf[..to_read])?;
            let frames = decode_flac_int_frames_from_slice(&buf[..got], &basic, 8);
            for frame in &frames {
                let take = frame.block_size.min(target_frames.saturating_sub(left.len()));
                push_flac_int_frame_lr(frame, ch_count, 0, take, scale, &mut left, &mut right);
                if left.len() >= target_frames {
                    break;
                }
            }
        }

        if left.is_empty() {
            None
        } else {
            Some((left, right, index.channels))
        }
    }
}

fn push_flac_int_frame_lr(
    frame: &crate::audio::spectrum_audit::FlacDecodedIntFrame,
    ch_count: usize,
    lo: usize,
    hi: usize,
    scale: f64,
    left: &mut Vec<f64>,
    right: &mut Vec<f64>,
) {
    let Some(ch0) = frame.channels.first() else {
        return;
    };
    let ch1 = if ch_count >= 2 {
        frame.channels.get(1).unwrap_or(ch0)
    } else {
        ch0
    };
    let limit = hi.min(ch0.len()).min(ch1.len());
    for i in lo..limit {
        left.push(((ch0[i] as f64) / scale).clamp(-1.0, 1.0));
        right.push(((ch1[i] as f64) / scale).clamp(-1.0, 1.0));
    }
}

fn sample_flac_via_range_decoder(
    path: &Path,
    start_frame: u64,
    end_frame: u64,
) -> Option<(Vec<f64>, Vec<f64>, u16)> {
    let mut raw = Vec::new();
    let (spec, _) = stream_lossless_pcm_le_range(path, start_frame, Some(end_frame), |chunk| {
        raw.extend_from_slice(chunk);
        Ok(true)
    })
    .ok()?;

    let bps_bytes = ((spec.bits_per_sample + 7) / 8).clamp(1, 4) as usize;
    let channels = spec.channels as usize;
    let frame_stride = channels.saturating_mul(bps_bytes);
    if frame_stride == 0 || raw.len() < frame_stride {
        return None;
    }

    let enc = match bps_bytes {
        1 => PcmEncoding::Signed8,
        2 => PcmEncoding::Signed16Le,
        3 => PcmEncoding::Signed24Le,
        4 => PcmEncoding::Signed32Le,
        _ => return None,
    };

    let (left, right) = decode_interleaved_pcm_lr(&raw, enc, channels, frame_stride);
    if left.is_empty() {
        None
    } else {
        Some((left, right, spec.channels))
    }
}

// ============================================================================
// FLAC Metadata & Sparse Sync-Frame Seek Index Builder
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

fn decode_flac_utf8_number(slice: &[u8], allow_7_bytes: bool) -> Option<(u64, usize)> {
    let first = *slice.first()?;
    let (len, mask): (usize, u8) = if (first & 0x80) == 0 {
        return Some((first as u64, 1));
    } else if (first & 0xE0) == 0xC0 {
        (2, 0x1F)
    } else if (first & 0xF0) == 0xE0 {
        (3, 0x0F)
    } else if (first & 0xF8) == 0xF0 {
        (4, 0x07)
    } else if (first & 0xFC) == 0xF8 {
        (5, 0x03)
    } else if (first & 0xFE) == 0xFC {
        (6, 0x01)
    } else if first == 0xFE && allow_7_bytes {
        (7, 0x00)
    } else {
        return None;
    };

    if slice.len() < len {
        return None;
    }
    let mut val = (first & mask) as u64;
    for &b in &slice[1..len] {
        if (b & 0xC0) != 0x80 {
            return None;
        }
        val = (val << 6) | ((b & 0x3F) as u64);
    }
    Some((val, len))
}

fn probe_first_flac_frame_sample_number(
    buf: &[u8],
    sample_rate: u32,
    channels: u16,
    bits_per_sample: u16,
    min_block_size: u16,
    max_block_size: u16,
    total_samples: u64,
) -> Option<(usize, u64)> {
    let mut pos = 0usize;
    while pos + 8 <= buf.len() {
        if buf[pos] == 0xFF && (buf[pos + 1] & 0xFE) == 0xF8 {
            let slice = &buf[pos..];
            let is_variable = (slice[1] & 0x01) != 0;
            let bs_code = slice[2] >> 4;
            let sr_code = slice[2] & 0x0F;
            let ch_assign = slice[3] >> 4;
            let ss_code = (slice[3] >> 1) & 0x07;
            let reserved = slice[3] & 0x01;

            if bs_code != 0 && sr_code != 0x0F && reserved == 0 && ss_code != 3 && ch_assign < 11 {
                let f_ch: u16 = if ch_assign <= 7 {
                    (ch_assign as u16) + 1
                } else {
                    2
                };
                let f_bps: u16 = match ss_code {
                    0 => bits_per_sample,
                    1 => 8,
                    2 => 12,
                    4 => 16,
                    5 => 20,
                    6 => 24,
                    7 => 32,
                    _ => 0,
                };
                if f_ch == channels && f_bps == bits_per_sample {
                    if let Some((coded_num, utf8_len)) =
                        decode_flac_utf8_number(&slice[4..], is_variable)
                    {
                        let mut cur = 4 + utf8_len;
                        let block_size: Option<usize> = match bs_code {
                            1 => Some(192),
                            2..=5 => Some(576usize << (bs_code - 2)),
                            6 if cur < slice.len() => {
                                let bs = (slice[cur] as usize) + 1;
                                cur += 1;
                                Some(bs)
                            }
                            7 if cur + 2 <= slice.len() => {
                                let raw = u16::from_be_bytes([slice[cur], slice[cur + 1]]);
                                cur += 2;
                                (raw != u16::MAX).then_some((raw as usize) + 1)
                            }
                            8..=15 => Some(256usize << (bs_code - 8)),
                            _ => None,
                        };
                        let frame_sr: Option<u32> = match sr_code {
                            0 => Some(sample_rate),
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
                            12 if cur < slice.len() => {
                                let sr = (slice[cur] as u32) * 1000;
                                cur += 1;
                                Some(sr)
                            }
                            13 if cur + 2 <= slice.len() => {
                                let sr = u16::from_be_bytes([slice[cur], slice[cur + 1]]) as u32;
                                cur += 2;
                                Some(sr)
                            }
                            14 if cur + 2 <= slice.len() => {
                                let sr =
                                    (u16::from_be_bytes([slice[cur], slice[cur + 1]]) as u32) * 10;
                                cur += 2;
                                Some(sr)
                            }
                            _ => None,
                        };

                        if let (Some(bs), Some(sr)) = (block_size, frame_sr) {
                            if sr == sample_rate
                                && cur + 1 < slice.len()
                                && flac_crc8(&slice[..cur]) == slice[cur]
                            {
                                let sf0 = slice[cur + 1];
                                let sf_pad = sf0 & 0x80;
                                let sf_type = (sf0 >> 1) & 0x3F;
                                let sf_valid = sf_pad == 0
                                    && (sf_type == 0
                                        || sf_type == 1
                                        || (8..=12).contains(&sf_type)
                                        || (32..=63).contains(&sf_type));
                                if sf_valid {
                                    let sample_num = if is_variable {
                                        coded_num
                                    } else if min_block_size > 0
                                        && min_block_size == max_block_size
                                    {
                                        coded_num.saturating_mul(min_block_size as u64)
                                    } else {
                                        coded_num.saturating_mul(bs as u64)
                                    };
                                    if total_samples == 0 || sample_num < total_samples {
                                        return Some((pos, sample_num));
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        pos += 1;
    }
    None
}

fn build_flac_seek_index(
    path_key: String,
    file: &mut File,
    file_size: u64,
    mtime_nanos: u128,
    flac_offset: u64,
) -> Option<FlacSeekIndex> {
    let mut pos = flac_offset + 4;
    let mut stream_info: Option<(u16, u16, u32, u16, u16, u64)> = None;
    let mut raw_seektable: Vec<(u64, u64)> = Vec::new();
    let mut reached_last = false;

    for _ in 0..MAX_CHUNKS_TO_SCAN {
        if pos.saturating_add(4) > file_size {
            break;
        }
        let mut hdr = [0u8; 4];
        if read_window_bytes(file, pos, &mut hdr)? < 4 {
            break;
        }
        let is_last = (hdr[0] & 0x80) != 0;
        let block_type = hdr[0] & 0x7F;
        if block_type == 127 {
            return None;
        }
        let block_len = ((hdr[1] as u64) << 16) | ((hdr[2] as u64) << 8) | (hdr[3] as u64);
        let data_start = pos + 4;
        let block_end = data_start.saturating_add(block_len);
        if block_end > file_size {
            return None;
        }

        if block_type == 0 && block_len == 34 {
            let mut si = [0u8; 34];
            if read_window_bytes(file, data_start, &mut si)? == 34 {
                let min_bs = u16::from_be_bytes([si[0], si[1]]);
                let max_bs = u16::from_be_bytes([si[2], si[3]]);
                let packed = u64::from_be_bytes([
                    si[10], si[11], si[12], si[13], si[14], si[15], si[16], si[17],
                ]);
                let sr = ((packed >> 44) & 0xF_FFFF) as u32;
                let ch = (((packed >> 41) & 0x7) as u16) + 1;
                let bps = (((packed >> 36) & 0x1F) as u16) + 1;
                let total = packed & 0xF_FFFF_FFFF;
                if sr > 0 && (1..=8).contains(&ch) && (4..=32).contains(&bps) {
                    stream_info = Some((min_bs, max_bs, sr, ch, bps, total));
                }
            }
        } else if block_type == 3 && block_len >= 18 && block_len % 18 == 0 && block_len <= 1024 * 1024 {
            let mut st_buf = vec![0u8; block_len as usize];
            if read_window_bytes(file, data_start, &mut st_buf)? == st_buf.len() {
                for entry in st_buf.chunks_exact(18) {
                    let sample_num = u64::from_be_bytes([
                        entry[0], entry[1], entry[2], entry[3], entry[4], entry[5], entry[6],
                        entry[7],
                    ]);
                    if sample_num == u64::MAX {
                        continue;
                    }
                    let rel_offset = u64::from_be_bytes([
                        entry[8], entry[9], entry[10], entry[11], entry[12], entry[13], entry[14],
                        entry[15],
                    ]);
                    let frame_samples = u16::from_be_bytes([entry[16], entry[17]]);
                    if frame_samples > 0 {
                        raw_seektable.push((sample_num, rel_offset));
                    }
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
    let (min_bs, max_bs, sample_rate, channels, bits_per_sample, total_samples) = stream_info?;
    let audio_offset = pos;
    let audio_bytes = file_size.saturating_sub(audio_offset);

    let mut points = Vec::with_capacity(raw_seektable.len() + 1);
    points.push(FlacSeekPoint {
        sample_number: 0,
        byte_offset: audio_offset,
    });
    for (sample_num, rel_off) in raw_seektable {
        let abs_off = audio_offset.saturating_add(rel_off);
        if abs_off < file_size {
            points.push(FlacSeekPoint {
                sample_number: sample_num,
                byte_offset: abs_off,
            });
        }
    }

    // If no SEEKTABLE was present on a larger file, build a fast sparse sync-frame index once.
    if points.len() <= 2 && audio_bytes > FLAC_SMALL_FILE_THRESHOLD {
        let mut probe_buf = vec![0u8; FLAC_PROBE_WINDOW_BYTES];
        for i in 1..FLAC_SPARSE_INDEX_PROBES {
            let probe_off = audio_offset
                .saturating_add((audio_bytes * (i as u64)) / (FLAC_SPARSE_INDEX_PROBES as u64));
            if probe_off >= file_size.saturating_sub(16) {
                break;
            }
            let to_read = (probe_buf.len() as u64)
                .min(file_size.saturating_sub(probe_off)) as usize;
            if let Some(got) = read_window_bytes(file, probe_off, &mut probe_buf[..to_read]) {
                if let Some((rel, sample_num)) = probe_first_flac_frame_sample_number(
                    &probe_buf[..got],
                    sample_rate,
                    channels,
                    bits_per_sample,
                    min_bs,
                    max_bs,
                    total_samples,
                ) {
                    let abs_off = probe_off.saturating_add(rel as u64);
                    if points.last().map_or(true, |prev| {
                        sample_num > prev.sample_number && abs_off > prev.byte_offset
                    }) {
                        points.push(FlacSeekPoint {
                            sample_number: sample_num,
                            byte_offset: abs_off,
                        });
                    }
                }
            }
        }
    }

    points.sort_by_key(|p| p.sample_number);
    points.dedup_by_key(|p| p.sample_number);

    Some(FlacSeekIndex {
        path_key,
        file_size,
        mtime_nanos,
        sample_rate,
        channels,
        bits_per_sample,
        total_samples,
        audio_offset,
        points,
    })
}

// ============================================================================
// WAV / RF64 & AIFF / AIFC O(1) Read-Only Window Samplers
// ============================================================================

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

    #[inline]
    fn decode_sample(self, b: &[u8]) -> f64 {
        let v = match self {
            Self::Unsigned8 => ((b[0] as i32) - 128) as f64 / 128.0,
            Self::Signed8 => (b[0] as i8 as i32) as f64 / 128.0,
            Self::Signed16Le => (i16::from_le_bytes([b[0], b[1]]) as f64) / 32_768.0,
            Self::Signed16Be => (i16::from_be_bytes([b[0], b[1]]) as f64) / 32_768.0,
            Self::Signed24Le => {
                let raw = (b[0] as u32) | ((b[1] as u32) << 8) | ((b[2] as u32) << 16);
                let signed = ((raw << 8) as i32) >> 8;
                (signed as f64) / 8_388_608.0
            }
            Self::Signed24Be => {
                let raw = ((b[0] as u32) << 16) | ((b[1] as u32) << 8) | (b[2] as u32);
                let signed = ((raw << 8) as i32) >> 8;
                (signed as f64) / 8_388_608.0
            }
            Self::Signed32Le => {
                (i32::from_le_bytes([b[0], b[1], b[2], b[3]]) as f64) / 2_147_483_648.0
            }
            Self::Signed32Be => {
                (i32::from_be_bytes([b[0], b[1], b[2], b[3]]) as f64) / 2_147_483_648.0
            }
            Self::Float32Le => f32::from_le_bytes([b[0], b[1], b[2], b[3]]) as f64,
            Self::Float32Be => f32::from_be_bytes([b[0], b[1], b[2], b[3]]) as f64,
            Self::Float64Le => f64::from_le_bytes([
                b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
            ]),
            Self::Float64Be => f64::from_be_bytes([
                b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
            ]),
        };
        if v.is_finite() {
            v.clamp(-1.0, 1.0)
        } else {
            0.0
        }
    }
}

fn decode_interleaved_pcm_lr(
    raw: &[u8],
    encoding: PcmEncoding,
    channels: usize,
    frame_stride: usize,
) -> (Vec<f64>, Vec<f64>) {
    let bps = encoding.bytes_per_sample();
    let min_stride = channels.saturating_mul(bps);
    if channels == 0 || bps == 0 || frame_stride < min_stride {
        return (Vec::new(), Vec::new());
    }
    let frames = raw.len() / frame_stride;
    let mut left = Vec::with_capacity(frames);
    let mut right = Vec::with_capacity(frames);

    for f in 0..frames {
        let base = f * frame_stride;
        let l = encoding.decode_sample(&raw[base..base + bps]);
        let r = if channels >= 2 {
            encoding.decode_sample(&raw[base + bps..base + bps * 2])
        } else {
            l
        };
        left.push(l);
        right.push(r);
    }

    (left, right)
}

fn sample_wav_window(
    file: &mut File,
    file_size: u64,
    abs_secs: f64,
) -> Option<(Vec<f64>, Vec<f64>, u16)> {
    let mut riff_hdr = [0u8; 12];
    if read_window_bytes(file, 0, &mut riff_hdr)? < 12 {
        return None;
    }
    let is_rf64 = &riff_hdr[0..4] == b"RF64";

    let mut offset: u64 = 12;
    let mut rf64_data_size: Option<u64> = None;
    let mut fmt_info: Option<(PcmEncoding, u16, u32, u16)> = None;
    let mut data_chunk: Option<(u64, u64)> = None;

    for _ in 0..MAX_CHUNKS_TO_SCAN {
        if offset.saturating_add(8) > file_size {
            break;
        }
        let mut ck = [0u8; 8];
        if read_window_bytes(file, offset, &mut ck)? < 8 {
            break;
        }
        let chunk_id = &ck[0..4];
        let raw_size = u32::from_le_bytes([ck[4], ck[5], ck[6], ck[7]]);
        let payload_offset = offset + 8;

        if is_rf64 && chunk_id == b"ds64" && raw_size >= 24 {
            let mut ds64 = [0u8; 24];
            if read_window_bytes(file, payload_offset, &mut ds64)? == 24 {
                rf64_data_size = Some(u64::from_le_bytes([
                    ds64[8], ds64[9], ds64[10], ds64[11], ds64[12], ds64[13], ds64[14], ds64[15],
                ]));
            }
        } else if chunk_id == b"fmt " && raw_size >= 16 {
            let read_len = (raw_size as usize).min(40);
            let mut fmt_buf = [0u8; 40];
            let got = read_window_bytes(file, payload_offset, &mut fmt_buf[..read_len])?;
            if got >= 16 {
                let format_tag = u16::from_le_bytes([fmt_buf[0], fmt_buf[1]]);
                let channels = u16::from_le_bytes([fmt_buf[2], fmt_buf[3]]);
                let sample_rate =
                    u32::from_le_bytes([fmt_buf[4], fmt_buf[5], fmt_buf[6], fmt_buf[7]]);
                let block_align = u16::from_le_bytes([fmt_buf[12], fmt_buf[13]]);
                let bits_per_sample = u16::from_le_bytes([fmt_buf[14], fmt_buf[15]]);

                let eff_tag = match format_tag {
                    1 => Some(1u16),
                    3 => Some(3u16),
                    0xFFFE if got >= 40 => {
                        let sub = u32::from_le_bytes([
                            fmt_buf[24],
                            fmt_buf[25],
                            fmt_buf[26],
                            fmt_buf[27],
                        ]);
                        match sub {
                            1 => Some(1u16),
                            3 => Some(3u16),
                            _ => None,
                        }
                    }
                    _ => None,
                };

                let enc = match (eff_tag, bits_per_sample) {
                    (Some(1), 8) => Some(PcmEncoding::Unsigned8),
                    (Some(1), 16) => Some(PcmEncoding::Signed16Le),
                    (Some(1), 24) => Some(PcmEncoding::Signed24Le),
                    (Some(1), 32) => Some(PcmEncoding::Signed32Le),
                    (Some(3), 32) => Some(PcmEncoding::Float32Le),
                    (Some(3), 64) => Some(PcmEncoding::Float64Le),
                    _ => None,
                };
                if let Some(e) = enc {
                    if channels > 0 && sample_rate > 0 {
                        fmt_info = Some((e, channels, sample_rate, block_align));
                    }
                }
            }
        } else if chunk_id == b"data" {
            let declared = if raw_size == u32::MAX {
                rf64_data_size.unwrap_or_else(|| file_size.saturating_sub(payload_offset))
            } else {
                raw_size as u64
            };
            data_chunk = Some((payload_offset, declared.min(file_size.saturating_sub(payload_offset))));
        }

        if fmt_info.is_some() && data_chunk.is_some() {
            break;
        }

        let body_size = if chunk_id == b"data" && raw_size == u32::MAX {
            rf64_data_size.unwrap_or_else(|| file_size.saturating_sub(payload_offset))
        } else {
            raw_size as u64
        };
        let padded = body_size.saturating_add(body_size & 1);
        let next = payload_offset.saturating_add(padded);
        if next <= offset || next >= file_size {
            break;
        }
        offset = next;
    }

    let (encoding, channels, sample_rate, block_align) = fmt_info?;
    let (data_offset, data_size) = data_chunk?;
    let min_stride = (channels as u64).saturating_mul(encoding.bytes_per_sample() as u64);
    let frame_stride = (block_align as u64).max(min_stride);
    if frame_stride == 0 {
        return None;
    }
    let total_frames = data_size / frame_stride;
    if total_frames == 0 {
        return None;
    }

    let win_frames = ((sample_rate as f64) * WINDOW_DURATION_SECS)
        .round()
        .clamp(MIN_WINDOW_FRAMES as f64, MAX_WINDOW_FRAMES as f64) as u64;
    let target_frames = win_frames.min(total_frames) as usize;
    let raw_start = (abs_secs * (sample_rate as f64)).round() as u64;
    let start_frame = raw_start.min(total_frames.saturating_sub(target_frames as u64));

    let byte_offset = data_offset.saturating_add(start_frame.saturating_mul(frame_stride));
    let byte_len = target_frames.saturating_mul(frame_stride as usize);
    let mut buf = vec![0u8; byte_len];
    let got = read_window_bytes(file, byte_offset, &mut buf)?;
    let (left, right) =
        decode_interleaved_pcm_lr(&buf[..got], encoding, channels as usize, frame_stride as usize);
    if left.is_empty() {
        None
    } else {
        Some((left, right, channels))
    }
}

fn sample_aiff_window(
    file: &mut File,
    file_size: u64,
    abs_secs: f64,
) -> Option<(Vec<f64>, Vec<f64>, u16)> {
    let mut form_hdr = [0u8; 12];
    if read_window_bytes(file, 0, &mut form_hdr)? < 12 {
        return None;
    }
    let is_aifc = &form_hdr[8..12] == b"AIFC";

    let mut offset: u64 = 12;
    let mut comm_info: Option<(PcmEncoding, u16, u32, u64)> = None;
    let mut ssnd_info: Option<(u64, u64)> = None;

    for _ in 0..MAX_CHUNKS_TO_SCAN {
        if offset.saturating_add(8) > file_size {
            break;
        }
        let mut ck = [0u8; 8];
        if read_window_bytes(file, offset, &mut ck)? < 8 {
            break;
        }
        let chunk_id = &ck[0..4];
        let chunk_size = u32::from_be_bytes([ck[4], ck[5], ck[6], ck[7]]) as u64;
        let payload_offset = offset + 8;

        if chunk_id == b"COMM" && chunk_size >= 18 {
            let read_len = (chunk_size as usize).min(22);
            let mut comm = [0u8; 22];
            let got = read_window_bytes(file, payload_offset, &mut comm[..read_len])?;
            if got >= 18 {
                let channels = u16::from_be_bytes([comm[0], comm[1]]);
                let num_frames =
                    u32::from_be_bytes([comm[2], comm[3], comm[4], comm[5]]) as u64;
                let sample_size = u16::from_be_bytes([comm[6], comm[7]]);
                let mut ext80 = [0u8; 10];
                ext80.copy_from_slice(&comm[8..18]);
                let sr_f64 = decode_ieee_extended_80(ext80);
                let sample_rate = if sr_f64.is_finite() && sr_f64 > 0.0 && sr_f64 <= 20_000_000.0 {
                    sr_f64.round() as u32
                } else {
                    0
                };
                let comp_type = if is_aifc && got >= 22 {
                    [comm[18], comm[19], comm[20], comm[21]]
                } else {
                    *b"NONE"
                };

                let enc = match (&comp_type, sample_size) {
                    (b"NONE" | b"twos" | b"sowt", 8) => Some(PcmEncoding::Signed8),
                    (b"NONE" | b"twos", 16) => Some(PcmEncoding::Signed16Be),
                    (b"NONE" | b"twos", 24) | (b"in24", _) => Some(PcmEncoding::Signed24Be),
                    (b"NONE" | b"twos", 32) | (b"in32", _) => Some(PcmEncoding::Signed32Be),
                    (b"sowt", 16) => Some(PcmEncoding::Signed16Le),
                    (b"sowt", 24) => Some(PcmEncoding::Signed24Le),
                    (b"sowt", 32) => Some(PcmEncoding::Signed32Le),
                    (b"fl32" | b"FL32", _) => Some(PcmEncoding::Float32Be),
                    (b"fl64" | b"FL64", _) => Some(PcmEncoding::Float64Be),
                    _ => None,
                };
                if let Some(e) = enc {
                    if channels > 0 && sample_rate > 0 {
                        comm_info = Some((e, channels, sample_rate, num_frames));
                    }
                }
            }
        } else if chunk_id == b"SSND" && chunk_size >= 8 {
            let mut ssnd_hdr = [0u8; 8];
            if read_window_bytes(file, payload_offset, &mut ssnd_hdr)? == 8 {
                let ssnd_off =
                    u32::from_be_bytes([ssnd_hdr[0], ssnd_hdr[1], ssnd_hdr[2], ssnd_hdr[3]]) as u64;
                let audio_offset = payload_offset.saturating_add(8).saturating_add(ssnd_off);
                let declared = chunk_size.saturating_sub(8u64.saturating_add(ssnd_off));
                let avail = file_size.saturating_sub(audio_offset);
                ssnd_info = Some((audio_offset, declared.min(avail)));
            }
        }

        if comm_info.is_some() && ssnd_info.is_some() {
            break;
        }

        let padded = chunk_size.saturating_add(chunk_size & 1);
        let next = payload_offset.saturating_add(padded);
        if next <= offset || next >= file_size {
            break;
        }
        offset = next;
    }

    let (encoding, channels, sample_rate, num_frames) = comm_info?;
    let (audio_offset, avail_bytes) = ssnd_info?;
    let frame_stride = (channels as u64).saturating_mul(encoding.bytes_per_sample() as u64);
    if frame_stride == 0 {
        return None;
    }
    let avail_frames = avail_bytes / frame_stride;
    let total_frames = if num_frames > 0 {
        num_frames.min(avail_frames)
    } else {
        avail_frames
    };
    if total_frames == 0 {
        return None;
    }

    let win_frames = ((sample_rate as f64) * WINDOW_DURATION_SECS)
        .round()
        .clamp(MIN_WINDOW_FRAMES as f64, MAX_WINDOW_FRAMES as f64) as u64;
    let target_frames = win_frames.min(total_frames) as usize;
    let raw_start = (abs_secs * (sample_rate as f64)).round() as u64;
    let start_frame = raw_start.min(total_frames.saturating_sub(target_frames as u64));

    let byte_offset = audio_offset.saturating_add(start_frame.saturating_mul(frame_stride));
    let byte_len = target_frames.saturating_mul(frame_stride as usize);
    let mut buf = vec![0u8; byte_len];
    let got = read_window_bytes(file, byte_offset, &mut buf)?;
    let (left, right) =
        decode_interleaved_pcm_lr(&buf[..got], encoding, channels as usize, frame_stride as usize);
    if left.is_empty() {
        None
    } else {
        Some((left, right, channels))
    }
}

// ============================================================================
// DSD (Sony DSF / Philips DSDIFF / SACD ISO) 64-bit Popcount Envelope Samplers
// ============================================================================

fn dsd_bytes_to_envelope(left_bytes: &[u8], right_bytes: &[u8]) -> (Vec<f64>, Vec<f64>) {
    let chunks_count = (left_bytes.len().min(right_bytes.len())) / 8;
    let mut left = Vec::with_capacity(chunks_count);
    let mut right = Vec::with_capacity(chunks_count);

    for i in 0..chunks_count {
        let off = i * 8;
        let l_u64 = u64::from_le_bytes([
            left_bytes[off],
            left_bytes[off + 1],
            left_bytes[off + 2],
            left_bytes[off + 3],
            left_bytes[off + 4],
            left_bytes[off + 5],
            left_bytes[off + 6],
            left_bytes[off + 7],
        ]);
        let r_u64 = u64::from_le_bytes([
            right_bytes[off],
            right_bytes[off + 1],
            right_bytes[off + 2],
            right_bytes[off + 3],
            right_bytes[off + 4],
            right_bytes[off + 5],
            right_bytes[off + 6],
            right_bytes[off + 7],
        ]);
        let lx = ((l_u64.count_ones() as f64) - 32.0) / 32.0;
        let rx = ((r_u64.count_ones() as f64) - 32.0) / 32.0;
        left.push(lx.clamp(-1.0, 1.0));
        right.push(rx.clamp(-1.0, 1.0));
    }

    (left, right)
}

fn read_dsf_superblocks_lr<R: Read + Seek>(
    reader: &mut R,
    data_offset: u64,
    channels: u16,
    block_size: u64,
    dsd_sample_rate: u32,
    active_bytes_per_ch: u64,
    abs_secs: f64,
) -> Option<(Vec<f64>, Vec<f64>, u16)> {
    if channels == 0 || block_size == 0 || dsd_sample_rate == 0 || active_bytes_per_ch < 8 {
        return None;
    }

    let raw_win_bytes = ((dsd_sample_rate as f64) * WINDOW_DURATION_SECS / 8.0)
        .round()
        .clamp(64.0, MAX_DSD_WINDOW_BYTES_PER_CH as f64) as u64;
    let target_bytes = (raw_win_bytes.min(active_bytes_per_ch) / 8) * 8;
    if target_bytes < 8 {
        return None;
    }

    let raw_start = (abs_secs * (dsd_sample_rate as f64) / 8.0).round() as u64;
    let start_byte_per_ch = ((raw_start.min(active_bytes_per_ch.saturating_sub(target_bytes))) / 8) * 8;
    let end_byte_per_ch = start_byte_per_ch.saturating_add(target_bytes);

    let superblock_bytes = (channels as u64).checked_mul(block_size)?;
    let first_sb = start_byte_per_ch / block_size;
    let last_sb = (end_byte_per_ch.saturating_sub(1)) / block_size;

    let mut left_bytes = Vec::with_capacity(target_bytes as usize);
    let mut right_bytes = Vec::with_capacity(target_bytes as usize);
    let mut ch_buf = vec![0u8; block_size.min(1024 * 1024) as usize];

    for sb_idx in first_sb..=last_sb {
        let sb_base_ch_byte = sb_idx.saturating_mul(block_size);
        let local_lo = start_byte_per_ch.saturating_sub(sb_base_ch_byte);
        let local_hi = end_byte_per_ch
            .min(sb_base_ch_byte.saturating_add(block_size))
            .saturating_sub(sb_base_ch_byte);
        if local_hi <= local_lo {
            continue;
        }
        let slice_len = (local_hi - local_lo) as usize;
        if slice_len > ch_buf.len() {
            ch_buf.resize(slice_len, 0);
        }

        let sb_file_offset = data_offset.saturating_add(sb_idx.saturating_mul(superblock_bytes));
        let l_off = sb_file_offset.saturating_add(local_lo);
        let got_l = read_generic_window(reader, l_off, &mut ch_buf[..slice_len])?;
        left_bytes.extend_from_slice(&ch_buf[..got_l]);

        if channels >= 2 {
            let r_off = sb_file_offset
                .saturating_add(block_size)
                .saturating_add(local_lo);
            let got_r = read_generic_window(reader, r_off, &mut ch_buf[..slice_len])?;
            right_bytes.extend_from_slice(&ch_buf[..got_r]);
        } else {
            right_bytes.extend_from_slice(&ch_buf[..got_l]);
        }
    }

    let (left, right) = dsd_bytes_to_envelope(&left_bytes, &right_bytes);
    if left.is_empty() {
        None
    } else {
        Some((left, right, channels))
    }
}

fn sample_dsf_window(
    file: &mut File,
    file_size: u64,
    abs_secs: f64,
) -> Option<(Vec<f64>, Vec<f64>, u16)> {
    if file_size < 92 {
        return None;
    }
    let mut dsd_hdr = [0u8; 28];
    if read_window_bytes(file, 0, &mut dsd_hdr)? < 28 || &dsd_hdr[0..4] != b"DSD " {
        return None;
    }
    let dsd_chunk_size = u64::from_le_bytes([
        dsd_hdr[4], dsd_hdr[5], dsd_hdr[6], dsd_hdr[7], dsd_hdr[8], dsd_hdr[9], dsd_hdr[10],
        dsd_hdr[11],
    ]);
    if dsd_chunk_size < 28 || dsd_chunk_size.saturating_add(64) > file_size {
        return None;
    }

    let mut fmt = [0u8; 52];
    if read_window_bytes(file, dsd_chunk_size, &mut fmt)? < 52 || &fmt[0..4] != b"fmt " {
        return None;
    }
    let fmt_chunk_size = u64::from_le_bytes([
        fmt[4], fmt[5], fmt[6], fmt[7], fmt[8], fmt[9], fmt[10], fmt[11],
    ]);
    let format_id = u32::from_le_bytes([fmt[16], fmt[17], fmt[18], fmt[19]]);
    let channels = u32::from_le_bytes([fmt[24], fmt[25], fmt[26], fmt[27]]);
    let dsd_sample_rate = u32::from_le_bytes([fmt[28], fmt[29], fmt[30], fmt[31]]);
    let sample_count = u64::from_le_bytes([
        fmt[36], fmt[37], fmt[38], fmt[39], fmt[40], fmt[41], fmt[42], fmt[43],
    ]);
    let block_size = u32::from_le_bytes([fmt[44], fmt[45], fmt[46], fmt[47]]);
    if format_id != 0 || channels == 0 || channels > 32 || dsd_sample_rate == 0 || block_size == 0 {
        return None;
    }

    let data_hdr_off = dsd_chunk_size.saturating_add(fmt_chunk_size);
    let mut data_hdr = [0u8; 12];
    if read_window_bytes(file, data_hdr_off, &mut data_hdr)? < 12 || &data_hdr[0..4] != b"data" {
        return None;
    }
    let data_chunk_size = u64::from_le_bytes([
        data_hdr[4], data_hdr[5], data_hdr[6], data_hdr[7], data_hdr[8], data_hdr[9], data_hdr[10],
        data_hdr[11],
    ]);
    if data_chunk_size < 12 {
        return None;
    }
    let data_offset = data_hdr_off + 12;
    let avail_data = (data_chunk_size - 12).min(file_size.saturating_sub(data_offset));
    let avail_per_ch = avail_data / (channels as u64);
    let active_bytes_per_ch = if sample_count > 0 {
        (sample_count / 8).min(avail_per_ch)
    } else {
        avail_per_ch
    };

    read_dsf_superblocks_lr(
        file,
        data_offset,
        channels as u16,
        block_size as u64,
        dsd_sample_rate,
        active_bytes_per_ch,
        abs_secs,
    )
}

fn sample_dff_window(
    file: &mut File,
    file_size: u64,
    abs_secs: f64,
) -> Option<(Vec<f64>, Vec<f64>, u16)> {
    let mut sample_rate: u32 = 0;
    let mut channels: u16 = 0;
    let mut is_dst = false;
    let mut dsd_chunk: Option<(u64, u64)> = None;

    let mut pos: u64 = 16;
    for _ in 0..MAX_CHUNKS_TO_SCAN {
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
                        if sub_id == b"FS  " && sub_sz >= 4 {
                            let mut b = [0u8; 4];
                            if read_window_bytes(file, sub_data, &mut b)? == 4 {
                                sample_rate = u32::from_be_bytes(b);
                            }
                        } else if sub_id == b"CHNL" && sub_sz >= 2 {
                            let mut b = [0u8; 2];
                            if read_window_bytes(file, sub_data, &mut b)? == 2 {
                                channels = u16::from_be_bytes(b);
                            }
                        } else if sub_id == b"CMPR" && sub_sz >= 4 {
                            let mut b = [0u8; 4];
                            if read_window_bytes(file, sub_data, &mut b)? == 4 && &b == b"DST " {
                                is_dst = true;
                            }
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

        if sample_rate > 0 && channels > 0 && dsd_chunk.is_some() {
            break;
        }
        let next = data_start.saturating_add(size.saturating_add(size & 1));
        if next <= pos || next >= file_size {
            break;
        }
        pos = next;
    }

    if is_dst || sample_rate == 0 || channels == 0 || channels > 32 {
        return None;
    }
    let (data_offset, data_bytes) = dsd_chunk?;
    let ch = channels as u64;
    let total_per_ch = data_bytes / ch;
    if total_per_ch < 8 {
        return None;
    }

    let raw_win = ((sample_rate as f64) * WINDOW_DURATION_SECS / 8.0)
        .round()
        .clamp(64.0, MAX_DSD_WINDOW_BYTES_PER_CH as f64) as u64;
    let target_per_ch = (raw_win.min(total_per_ch) / 8) * 8;
    if target_per_ch < 8 {
        return None;
    }

    let raw_start = (abs_secs * (sample_rate as f64) / 8.0).round() as u64;
    let start_per_ch = raw_start.min(total_per_ch.saturating_sub(target_per_ch));
    let read_off = data_offset.saturating_add(start_per_ch.saturating_mul(ch));
    let read_len = target_per_ch.saturating_mul(ch) as usize;

    let mut interleaved = vec![0u8; read_len];
    let got = read_window_bytes(file, read_off, &mut interleaved)?;
    let frames = got / (channels as usize);
    let mut left_bytes = Vec::with_capacity(frames);
    let mut right_bytes = Vec::with_capacity(frames);
    let ch_usize = channels as usize;

    for i in 0..frames {
        let base = i * ch_usize;
        left_bytes.push(interleaved[base]);
        right_bytes.push(if ch_usize >= 2 {
            interleaved[base + 1]
        } else {
            interleaved[base]
        });
    }

    let (left, right) = dsd_bytes_to_envelope(&left_bytes, &right_bytes);
    if left.is_empty() {
        None
    } else {
        Some((left, right, channels))
    }
}

fn sample_sacd_iso_window(
    iso_path: &Path,
    sacd_track_no: u32,
    rel_pos: f64,
) -> Option<(Vec<f64>, Vec<f64>, u16)> {
    let mut reader = SacdVirtualDsfReader::open(iso_path, sacd_track_no).ok()?;
    let (header_bytes, _data_bytes) = reader.dsd_header_and_data_size();
    let active_bytes_per_ch = (reader.track_info().length_lsn as u64).saturating_mul(1024);

    // Read sample_rate directly from the virtual 92-byte DSF header (bytes 56..60).
    let mut hdr = [0u8; 92];
    if read_generic_window(&mut reader, 0, &mut hdr)? < 92 {
        return None;
    }
    let dsd_sample_rate = u32::from_le_bytes([hdr[56], hdr[57], hdr[58], hdr[59]]);
    let channels = u32::from_le_bytes([hdr[52], hdr[53], hdr[54], hdr[55]]) as u16;
    let block_size = u32::from_le_bytes([hdr[72], hdr[73], hdr[74], hdr[75]]) as u64;

    read_dsf_superblocks_lr(
        &mut reader,
        header_bytes,
        channels,
        block_size,
        dsd_sample_rate,
        active_bytes_per_ch,
        rel_pos,
    )
}

// ============================================================================
// Stereo Telemetry Metrics & Low-Level I/O Utilities
// ============================================================================

fn round_2dp(val: f64) -> f64 {
    if !val.is_finite() {
        return 0.0;
    }
    let r = (val * 100.0).round() / 100.0;
    if r == 0.0 {
        0.0
    } else {
        r
    }
}

fn round_3dp(val: f64) -> f64 {
    if !val.is_finite() {
        return 0.0;
    }
    let r = (val * 1000.0).round() / 1000.0;
    if r == 0.0 {
        0.0
    } else {
        r
    }
}

fn linear_to_dbfs_clamped(amp: f64) -> f64 {
    (20.0 * amp.max(1e-5).log10()).clamp(MIN_DBFS_FLOOR, 0.0)
}

fn compute_stereo_metrics(
    track_id: &str,
    position_secs: f64,
    channels: u16,
    is_dsd: bool,
    left: &[f64],
    right: &[f64],
) -> StereoTelemetrySnapshot {
    let n = left.len().min(right.len());
    if n == 0 {
        return StereoTelemetrySnapshot {
            available: false,
            track_id: track_id.to_string(),
            position_secs: round_3dp(position_secs),
            ..Default::default()
        };
    }

    let mut l_peak = 0.0_f64;
    let mut r_peak = 0.0_f64;
    let mut sum_l2 = 0.0_f64;
    let mut sum_r2 = 0.0_f64;
    let mut sum_lr = 0.0_f64;

    for i in 0..n {
        let l = left[i];
        let r = right[i];
        let al = l.abs();
        let ar = r.abs();
        if al > l_peak {
            l_peak = al;
        }
        if ar > r_peak {
            r_peak = ar;
        }
        sum_l2 += l * l;
        sum_r2 += r * r;
        sum_lr += l * r;
    }

    let n_f64 = n as f64;
    let mean_l2 = sum_l2 / n_f64;
    let mean_r2 = sum_r2 / n_f64;
    let l_rms = mean_l2.sqrt();
    let r_rms = mean_r2.sqrt();

    let l_peak_db = linear_to_dbfs_clamped(l_peak);
    let r_peak_db = linear_to_dbfs_clamped(r_peak);
    let l_rms_db = linear_to_dbfs_clamped(l_rms);
    let r_rms_db = linear_to_dbfs_clamped(r_rms);

    let stereo_rms = (0.5 * (mean_l2 + mean_r2)).sqrt();
    let stereo_rms_db = linear_to_dbfs_clamped(stereo_rms);
    let crest_factor_db = (l_peak_db.max(r_peak_db) - stereo_rms_db).max(0.0);
    let clipping = l_peak.max(r_peak) >= CLIPPING_LINEAR_THRESHOLD;

    let denom = (sum_l2 * sum_r2).sqrt();
    let phase_corr = if denom > 1e-12 {
        (sum_lr / denom).clamp(-1.0, 1.0)
    } else if channels == 1 {
        1.0
    } else {
        0.0
    };

    StereoTelemetrySnapshot {
        available: true,
        track_id: track_id.to_string(),
        position_secs: round_3dp(position_secs),
        channels,
        is_dsd,
        left_peak_dbfs: round_2dp(l_peak_db),
        right_peak_dbfs: round_2dp(r_peak_db),
        left_rms_dbfs: round_2dp(l_rms_db),
        right_rms_dbfs: round_2dp(r_rms_db),
        crest_factor_db: round_2dp(crest_factor_db),
        phase_correlation: round_3dp(phase_corr),
        clipping,
    }
}

fn read_window_bytes(file: &mut File, offset: u64, buf: &mut [u8]) -> Option<usize> {
    read_generic_window(file, offset, buf)
}

fn read_generic_window<R: Read + Seek>(
    reader: &mut R,
    offset: u64,
    buf: &mut [u8],
) -> Option<usize> {
    if buf.is_empty() {
        return Some(0);
    }
    reader.seek(SeekFrom::Start(offset)).ok()?;
    let mut total = 0usize;
    while total < buf.len() {
        match reader.read(&mut buf[total..]) {
            Ok(0) => break,
            Ok(n) => total += n,
            Err(ref e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return None,
        }
    }
    Some(total)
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

fn decode_ieee_extended_80(bytes: [u8; 10]) -> f64 {
    let sign = (bytes[0] & 0x80) != 0;
    let exponent = (((bytes[0] & 0x7F) as u16) << 8) | (bytes[1] as u16);
    let mantissa = u64::from_be_bytes([
        bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7], bytes[8], bytes[9],
    ]);

    if exponent == 0 || exponent == 0x7FFF || mantissa == 0 {
        return 0.0;
    }

    let exp_shift = (exponent as i32) - 16_383 - 63;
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

// ============================================================================
// Unit Tests
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::io::Write;
    use tempfile::tempdir;

    fn write_stereo_wav_16(path: &Path, sample_rate: u32, left: &[i16], right: &[i16]) {
        assert_eq!(left.len(), right.len());
        let mut pcm = Vec::with_capacity(left.len() * 4);
        for (&l, &r) in left.iter().zip(right.iter()) {
            pcm.extend_from_slice(&l.to_le_bytes());
            pcm.extend_from_slice(&r.to_le_bytes());
        }
        let data_size = pcm.len() as u32;
        let riff_size = 36 + data_size;
        let byte_rate = sample_rate * 4;

        let mut f = File::create(path).expect("create test wav");
        f.write_all(b"RIFF").unwrap();
        f.write_all(&riff_size.to_le_bytes()).unwrap();
        f.write_all(b"WAVE").unwrap();
        f.write_all(b"fmt ").unwrap();
        f.write_all(&16u32.to_le_bytes()).unwrap();
        f.write_all(&1u16.to_le_bytes()).unwrap();
        f.write_all(&2u16.to_le_bytes()).unwrap();
        f.write_all(&sample_rate.to_le_bytes()).unwrap();
        f.write_all(&byte_rate.to_le_bytes()).unwrap();
        f.write_all(&4u16.to_le_bytes()).unwrap();
        f.write_all(&16u16.to_le_bytes()).unwrap();
        f.write_all(b"data").unwrap();
        f.write_all(&data_size.to_le_bytes()).unwrap();
        f.write_all(&pcm).unwrap();
    }

    fn make_track(id: &str, path: &Path, sample_rate: u32, bit_depth: u16) -> LocalTrack {
        LocalTrack {
            id: id.to_string(),
            album_id: "alb-meter".to_string(),
            disc_no: 1,
            track_no: 1,
            title: id.to_string(),
            file_path: path.to_string_lossy().into_owned(),
            sample_rate,
            bit_depth,
            channels: 2,
            ..Default::default()
        }
    }

    #[test]
    fn stereo_phase_correlation_distinguishes_in_phase_out_of_phase_and_quadrature_wav() {
        let dir = tempdir().unwrap();
        let analyzer = StereoLevelAnalyzer::new();
        let sr = 44_100u32;
        let frames = 22_050usize; // 0.50 s
        let amp = 0.5_f64;

        // 1. In-phase (L == R): 440 Hz @ -6.02 dBFS peak, -9.03 dBFS RMS, ~3.01 dB crest, r > 0.99
        let mut l_in = Vec::with_capacity(frames);
        let mut r_in = Vec::with_capacity(frames);
        for i in 0..frames {
            let t = (i as f64) / (sr as f64);
            let s = (amp * (std::f64::consts::TAU * 440.0 * t).sin() * 32_768.0).round() as i16;
            l_in.push(s);
            r_in.push(s);
        }
        let in_path = dir.path().join("in_phase.wav");
        write_stereo_wav_16(&in_path, sr, &l_in, &r_in);
        let snap_in = analyzer.sample_track_window(&make_track("in", &in_path, sr, 16), 0.10);

        assert!(snap_in.available);
        assert!(!snap_in.is_dsd);
        assert_eq!(snap_in.channels, 2);
        assert!(snap_in.phase_correlation > 0.99, "got {}", snap_in.phase_correlation);
        assert!((snap_in.left_peak_dbfs - (-6.02)).abs() < 0.1, "got {}", snap_in.left_peak_dbfs);
        assert!((snap_in.left_rms_dbfs - (-9.03)).abs() < 0.15, "got {}", snap_in.left_rms_dbfs);
        assert!((snap_in.crest_factor_db - 3.01).abs() < 0.15, "got {}", snap_in.crest_factor_db);
        assert!(!snap_in.clipping);

        // 2. Inverted phase (L == -R): r < -0.99
        let r_inv: Vec<i16> = l_in.iter().map(|&s| s.saturating_neg()).collect();
        let inv_path = dir.path().join("inverted.wav");
        write_stereo_wav_16(&inv_path, sr, &l_in, &r_inv);
        let snap_inv = analyzer.sample_track_window(&make_track("inv", &inv_path, sr, 16), 0.10);

        assert!(snap_inv.available);
        assert!(
            snap_inv.phase_correlation < -0.99,
            "got {}",
            snap_inv.phase_correlation
        );

        // 3. Quadrature (L = sin, R = cos): |r| < 0.05
        let mut r_quad = Vec::with_capacity(frames);
        for i in 0..frames {
            let t = (i as f64) / (sr as f64);
            let c = (amp * (std::f64::consts::TAU * 440.0 * t).cos() * 32_768.0).round() as i16;
            r_quad.push(c);
        }
        let quad_path = dir.path().join("quadrature.wav");
        write_stereo_wav_16(&quad_path, sr, &l_in, &r_quad);
        let snap_quad = analyzer.sample_track_window(&make_track("quad", &quad_path, sr, 16), 0.10);

        assert!(snap_quad.available);
        assert!(
            snap_quad.phase_correlation.abs() < 0.05,
            "got {}",
            snap_quad.phase_correlation
        );

        // 4. Full-scale clipping detection
        let clip_l = vec![i16::MAX; 8192];
        let clip_r = vec![i16::MAX; 8192];
        let clip_path = dir.path().join("clipped.wav");
        write_stereo_wav_16(&clip_path, sr, &clip_l, &clip_r);
        let snap_clip =
            analyzer.sample_track_window(&make_track("clip", &clip_path, sr, 16), 0.0);
        assert!(snap_clip.available);
        assert!(snap_clip.clipping);
        assert!(snap_clip.left_peak_dbfs >= -0.05);

        // 5. Remote HTTP URL returns available=false cleanly
        let http_track = LocalTrack {
            id: "remote-1".to_string(),
            file_path: "http://192.168.1.5:28920/api/stream?trackId=1".to_string(),
            ..Default::default()
        };
        let snap_http = analyzer.sample_track_window(&http_track, 1.0);
        assert!(!snap_http.available);
        assert_eq!(snap_http.track_id, "remote-1");
    }

    #[test]
    fn dsf_sidecar_level_meter_reads_1bit_envelope_readonly_without_mutating_file() {
        let dir = tempdir().unwrap();
        let dsf_path = dir.path().join("test_dsd64.dsf");

        let block_size = 4096usize;
        let num_superblocks = 4usize; // 16,384 bytes/ch -> ~46 ms at DSD64
        let sample_count = (num_superblocks * block_size * 8) as u64;
        let data_payload_bytes = (num_superblocks * block_size * 2) as u64;
        let data_chunk_size = 12 + data_payload_bytes;
        let total_file_size = 92 + data_payload_bytes;

        let mut raw = Vec::with_capacity(total_file_size as usize);
        // "DSD " chunk (28 bytes)
        raw.extend_from_slice(b"DSD ");
        raw.extend_from_slice(&28u64.to_le_bytes());
        raw.extend_from_slice(&total_file_size.to_le_bytes());
        raw.extend_from_slice(&0u64.to_le_bytes());
        // "fmt " chunk (52 bytes)
        raw.extend_from_slice(b"fmt ");
        raw.extend_from_slice(&52u64.to_le_bytes());
        raw.extend_from_slice(&1u32.to_le_bytes());
        raw.extend_from_slice(&0u32.to_le_bytes());
        raw.extend_from_slice(&2u32.to_le_bytes());
        raw.extend_from_slice(&2u32.to_le_bytes());
        raw.extend_from_slice(&2_822_400u32.to_le_bytes());
        raw.extend_from_slice(&1u32.to_le_bytes());
        raw.extend_from_slice(&sample_count.to_le_bytes());
        raw.extend_from_slice(&(block_size as u32).to_le_bytes());
        raw.extend_from_slice(&0u32.to_le_bytes());
        // "data" chunk header (12 bytes)
        raw.extend_from_slice(b"data");
        raw.extend_from_slice(&data_chunk_size.to_le_bytes());

        // Fill 4 superblocks with deterministic correlated 1-bit density modulation:
        // alternating 0xFF (density +1.0) and 0x00 (density -1.0) every 16 bytes on both L & R!
        for sb in 0..num_superblocks {
            let mut ch_block = vec![0x96u8; block_size];
            for i in 0..block_size {
                let phase = ((sb * block_size + i) / 16) % 4;
                ch_block[i] = match phase {
                    0 => 0xFF, // 8 ones -> positive swing
                    1 => 0xEE, // 6 ones -> +0.5 swing
                    2 => 0x00, // 0 ones -> negative swing
                    _ => 0x11, // 2 ones -> -0.5 swing
                };
            }
            raw.extend_from_slice(&ch_block); // Left 4096B
            raw.extend_from_slice(&ch_block); // Right 4096B (in-phase)
        }

        fs::write(&dsf_path, &raw).unwrap();
        let before_bytes = fs::read(&dsf_path).unwrap();

        let analyzer = StereoLevelAnalyzer::new();
        let track = make_track("dsf-1", &dsf_path, 2_822_400, 1);
        let snap = analyzer.sample_track_window(&track, 0.01);

        let after_bytes = fs::read(&dsf_path).unwrap();
        assert_eq!(before_bytes, after_bytes, "DSF file must NEVER be mutated");

        assert!(snap.available);
        assert!(snap.is_dsd);
        assert_eq!(snap.channels, 2);
        assert!(snap.left_peak_dbfs > -6.0, "got {}", snap.left_peak_dbfs);
        assert!(snap.left_rms_dbfs > -12.0, "got {}", snap.left_rms_dbfs);
        assert!(
            snap.phase_correlation > 0.99,
            "in-phase DSD envelope should correlate > 0.99, got {}",
            snap.phase_correlation
        );
    }
}
