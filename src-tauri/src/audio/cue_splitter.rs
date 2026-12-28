//! Bit-exact lossless CUE sheet splitter for HiResDesk v3.0 Reference Transport.
//!
//! Zero DSP, zero EQ, zero resampling:
//! - Source `.cue` and lossless image files are opened strictly read-only and never modified.
//! - 44.1 kHz Red Book CD-DA boundaries snap strictly to 588-sample (1/75 s) sector multiples.
//! - Consecutive tracks on the same image satisfy `track[i].end_frame == track[i + 1].start_frame`
//!   with zero sample gap and zero overlap.
//! - Supports pure-Rust WAV / RF64 (verbatim PCM byte-slice copy), AIFF / AIFC (endianness swap
//!   to little-endian PCM / IEEE float WAV), and a self-contained single-pass RFC 9639 FLAC
//!   sequential frame decoder (Constant / Verbatim / Fixed 0..4 / LPC 1..32 in `i64`, Rice & Rice2,
//!   escaped partitions, wasted bits, Independent / Left-Side / Side-Right / Mid-Side `bps + 1`).
//! - Writes atomically via `.wav.part` -> rename `.wav`, applies `lofty` metadata tags best-effort,
//!   copies folder cover (`cover.*` / `folder.*`) when present, and honors cooperative cancellation.

use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use lofty::config::{ParseOptions, WriteOptions};
use lofty::file::{AudioFile, FileType, TaggedFileExt};
use lofty::probe::Probe;
use lofty::tag::{Accessor, Tag};
use serde::{Deserialize, Serialize};
use tracing::warn;

use crate::audio::cue::{
    parse_cue_file_with_duration_resolver, resolve_cue_audio_file, CueSheet, CueTrack,
};
use crate::error::{AppError, AppResult};

const COPY_BUFFER_BYTES: usize = 256 * 1024;
const FLAC_READ_BUFFER_BYTES: usize = 64 * 1024;
const PCM_STREAM_CHUNK_BYTES: usize = 64 * 1024;
const MAX_CHUNKS_TO_SCAN: usize = 256;
const MAX_FILENAME_CHARS: usize = 120;

/// Standard `KSDATAFORMAT_SUBTYPE_PCM` GUID (`00000001-0000-0010-8000-00aa00389b71`).
const WAV_SUBTYPE_PCM: [u8; 16] = [
    0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x10, 0x00, 0x80, 0x00, 0x00, 0xAA, 0x00, 0x38, 0x9B, 0x71,
];

/// Standard `KSDATAFORMAT_SUBTYPE_IEEE_FLOAT` GUID (`00000003-0000-0010-8000-00aa00389b71`).
const WAV_SUBTYPE_IEEE_FLOAT: [u8; 16] = [
    0x03, 0x00, 0x00, 0x00, 0x00, 0x00, 0x10, 0x00, 0x80, 0x00, 0x00, 0xAA, 0x00, 0x38, 0x9B, 0x71,
];

const COVER_CANDIDATE_NAMES: &[&str] = &[
    "cover.jpg",
    "cover.jpeg",
    "cover.png",
    "cover.webp",
    "folder.jpg",
    "folder.jpeg",
    "folder.png",
    "folder.webp",
    "front.jpg",
    "front.jpeg",
    "front.png",
    "front.webp",
];

// ============================================================================
// Public Exported Models & Cancel Handle
// ============================================================================

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CueSplitTrackItem {
    pub track_no: u32,
    pub title: String,
    pub artist: String,
    pub start_secs: f64,
    pub end_secs: f64,
    pub duration_secs: f64,
    pub sector_aligned: bool,
    pub output_filename: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CueSplitPreview {
    pub cue_path: String,
    pub audio_path: String,
    pub album_title: String,
    pub artist: String,
    pub source_format: String,
    pub sample_rate: u32,
    pub bit_depth: u16,
    pub channels: u16,
    pub default_output_dir: String,
    pub tracks: Vec<CueSplitTrackItem>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CueSplitProgressEvent {
    pub running: bool,
    pub cue_path: String,
    pub current_track: String,
    pub tracks_done: u32,
    pub tracks_total: u32,
    pub progress: f64,
    pub cancelled: bool,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CueSplitResult {
    pub cue_path: String,
    pub output_dir: String,
    pub files_written: Vec<String>,
    pub tracks_split: u32,
    pub bytes_written: u64,
    pub imported_album_count: u32,
    pub cancelled: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LosslessPcmSpec {
    pub sample_rate: u32,
    pub channels: u16,
    pub bits_per_sample: u16,
    pub is_float: bool,
    pub total_frames: u64,
    pub streaminfo_md5: Option<[u8; 16]>,
}

/// Cooperative cancellation handle shared between UI cancel actions and background split tasks.
#[derive(Debug, Clone)]
pub struct CueSplitControl {
    cancelled: Arc<AtomicBool>,
}

impl Default for CueSplitControl {
    fn default() -> Self {
        Self::new()
    }
}

impl CueSplitControl {
    pub fn new() -> Self {
        Self {
            cancelled: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn reset(&self) {
        self.cancelled.store(false, Ordering::SeqCst);
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }
}

// ============================================================================
// Frame Alignment & Path Sanitization Helpers
// ============================================================================

/// Convert a CUE timestamp in seconds into an exact sample frame index and alignment flag.
///
/// - For `sample_rate == 44_100`: snaps strictly to 588-sample CD-DA Red Book sector multiples
///   (`((secs * 75.0).round() as u64) * 588`) and returns `(frame, true)`.
/// - For Hi-Res or other sample rates (`88_200`, `96_000`, `192_000`, etc.): computes exact frame
///   `(secs * sample_rate as f64).round() as u64` and returns `(frame, sample_rate % 75 == 0)`.
pub fn align_cue_frame_index(secs: f64, sample_rate: u32) -> (u64, bool) {
    if sample_rate == 0 {
        return (0, false);
    }
    let clamped = if secs.is_finite() && secs > 0.0 {
        secs
    } else {
        0.0
    };
    if sample_rate == 44_100 {
        let sectors = (clamped * 75.0).round() as u64;
        (sectors.saturating_mul(588), true)
    } else {
        let frame = (clamped * (sample_rate as f64)).round() as u64;
        (frame, sample_rate % 75 == 0)
    }
}

fn sanitize_filename_component(raw: &str, fallback: &str) -> String {
    let mut cleaned = String::with_capacity(raw.len().min(MAX_FILENAME_CHARS));
    for ch in raw.chars() {
        if ch == '\0' || ch.is_control() {
            continue;
        }
        let mapped = match ch {
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' => '_',
            other => other,
        };
        cleaned.push(mapped);
    }

    // Collapse repeated whitespace and strip trailing dots/spaces (Windows filesystem rule).
    let collapsed = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    let trimmed = collapsed.trim().trim_end_matches(['.', ' ']);

    let mut truncated = String::new();
    for ch in trimmed.chars().take(MAX_FILENAME_CHARS) {
        truncated.push(ch);
    }
    let final_str = truncated.trim().trim_end_matches(['.', ' ']);

    if final_str.is_empty() {
        return fallback.to_string();
    }

    if is_windows_reserved_name(final_str) {
        format!("{final_str}_")
    } else {
        final_str.to_string()
    }
}

fn is_windows_reserved_name(name: &str) -> bool {
    let base = name.split('.').next().unwrap_or(name);
    let upper = base.to_ascii_uppercase();
    matches!(
        upper.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

fn normalize_path_key(path: &Path) -> String {
    let raw = path.to_string_lossy();
    let stripped = raw.strip_prefix(r"\\?\").unwrap_or(&raw);
    let unified = stripped.replace('\\', "/");
    if cfg!(target_os = "windows") {
        unified.to_ascii_lowercase()
    } else {
        unified
    }
}

fn paths_refer_to_same_file(a: &Path, b: &Path) -> bool {
    if let (Ok(ca), Ok(cb)) = (fs::canonicalize(a), fs::canonicalize(b)) {
        return ca == cb;
    }
    normalize_path_key(a) == normalize_path_key(b)
}

// ============================================================================
// Pure-Rust Source Container Probing (WAV / RF64 / AIFF / AIFC / FLAC + lofty)
// ============================================================================

#[derive(Debug, Clone)]
struct WavSourceInfo {
    is_rf64: bool,
    is_float: bool,
    channels: u16,
    sample_rate: u32,
    bits_per_sample: u16,
    valid_bits_per_sample: u16,
    block_align: u16,
    channel_mask: u32,
    use_extensible: bool,
    data_offset: u64,
    data_size: u64,
    total_frames: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AiffSampleEncoding {
    Signed8,
    Signed16Be,
    Signed24Be,
    Signed32Be,
    Signed16Le,
    Signed24Le,
    Signed32Le,
    Float32Be,
    Float64Be,
}

impl AiffSampleEncoding {
    fn bytes_per_sample(self) -> usize {
        match self {
            Self::Signed8 => 1,
            Self::Signed16Be | Self::Signed16Le => 2,
            Self::Signed24Be | Self::Signed24Le => 3,
            Self::Signed32Be | Self::Signed32Le | Self::Float32Be => 4,
            Self::Float64Be => 8,
        }
    }

    fn bits_per_sample(self) -> u16 {
        (self.bytes_per_sample() * 8) as u16
    }

    fn is_float(self) -> bool {
        matches!(self, Self::Float32Be | Self::Float64Be)
    }
}

#[derive(Debug, Clone)]
struct AiffSourceInfo {
    is_aifc: bool,
    encoding: AiffSampleEncoding,
    channels: u16,
    sample_rate: u32,
    bits_per_sample: u16,
    data_offset: u64,
    total_frames: u64,
}

#[derive(Debug, Clone)]
struct FlacSourceInfo {
    sample_rate: u32,
    channels: u16,
    bits_per_sample: u16,
    total_samples: u64,
    has_known_total_samples: bool,
    audio_offset: u64,
    streaminfo_md5: Option<[u8; 16]>,
}

#[derive(Debug, Clone)]
enum SourceContainer {
    Wav(WavSourceInfo),
    Aiff(AiffSourceInfo),
    Flac(FlacSourceInfo),
    Unsupported(String),
}

#[derive(Debug, Clone)]
struct SourceAudioInfo {
    source_format: String,
    sample_rate: u32,
    bit_depth: u16,
    channels: u16,
    total_frames: u64,
    eof_unknown: bool,
    container: SourceContainer,
}

impl SourceAudioInfo {
    fn duration_secs(&self) -> f64 {
        if self.sample_rate == 0 || self.total_frames == 0 {
            0.0
        } else {
            (self.total_frames as f64) / (self.sample_rate as f64)
        }
    }
}

fn read_at_exact_or_eof(file: &mut File, offset: u64, buf: &mut [u8]) -> AppResult<usize> {
    if buf.is_empty() {
        return Ok(0);
    }
    file.seek(SeekFrom::Start(offset))?;
    let mut read_total = 0usize;
    while read_total < buf.len() {
        match file.read(&mut buf[read_total..]) {
            Ok(0) => break,
            Ok(n) => read_total += n,
            Err(ref e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(AppError::from(e)),
        }
    }
    Ok(read_total)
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
    let value = (mantissa as f64) * 2.0_f64.powi(exp_shift);
    if !value.is_finite() {
        return 0.0;
    }
    if sign {
        -value
    } else {
        value
    }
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

fn probe_wav_source(file: &mut File, file_size: u64) -> AppResult<SourceAudioInfo> {
    let mut riff_hdr = [0u8; 12];
    if read_at_exact_or_eof(file, 0, &mut riff_hdr)? < 12 {
        return Err(AppError::Parse("WAV 文件头不足 12 字节".to_string()));
    }
    let is_rf64 = &riff_hdr[0..4] == b"RF64";
    if (!is_rf64 && &riff_hdr[0..4] != b"RIFF") || &riff_hdr[8..12] != b"WAVE" {
        return Err(AppError::Parse("不是有效的 RIFF/RF64 WAVE 文件".to_string()));
    }

    let mut offset: u64 = 12;
    let mut rf64_data_size: Option<u64> = None;
    let mut fmt_parsed: Option<(bool, u16, u32, u16, u16, u16, u32, bool)> = None;
    let mut data_chunk: Option<(u64, u64)> = None;

    for _ in 0..MAX_CHUNKS_TO_SCAN {
        if offset.saturating_add(8) > file_size {
            break;
        }
        let mut ck = [0u8; 8];
        if read_at_exact_or_eof(file, offset, &mut ck)? < 8 {
            break;
        }
        let chunk_id = &ck[0..4];
        let raw_size = u32::from_le_bytes([ck[4], ck[5], ck[6], ck[7]]);
        let payload_offset = offset + 8;

        if is_rf64 && chunk_id == b"ds64" && raw_size >= 24 {
            let mut ds64 = [0u8; 24];
            if read_at_exact_or_eof(file, payload_offset, &mut ds64)? == 24 {
                rf64_data_size = Some(u64::from_le_bytes([
                    ds64[8], ds64[9], ds64[10], ds64[11], ds64[12], ds64[13], ds64[14], ds64[15],
                ]));
            }
        } else if chunk_id == b"fmt " && raw_size >= 16 {
            let read_len = (raw_size as usize).min(40);
            let mut fmt_buf = [0u8; 40];
            let got = read_at_exact_or_eof(file, payload_offset, &mut fmt_buf[..read_len])?;
            if got >= 16 {
                let format_tag = u16::from_le_bytes([fmt_buf[0], fmt_buf[1]]);
                let channels = u16::from_le_bytes([fmt_buf[2], fmt_buf[3]]);
                let sample_rate =
                    u32::from_le_bytes([fmt_buf[4], fmt_buf[5], fmt_buf[6], fmt_buf[7]]);
                let block_align = u16::from_le_bytes([fmt_buf[12], fmt_buf[13]]);
                let bits_per_sample = u16::from_le_bytes([fmt_buf[14], fmt_buf[15]]);

                let mut valid_bits = bits_per_sample;
                let mut channel_mask: u32 = 0;
                let mut use_extensible = false;

                let is_float_opt = match format_tag {
                    1 => Some(false),
                    3 => Some(true),
                    0xFFFE if got >= 40 => {
                        let vb = u16::from_le_bytes([fmt_buf[18], fmt_buf[19]]);
                        if vb > 0 && vb <= bits_per_sample {
                            valid_bits = vb;
                        }
                        channel_mask = u32::from_le_bytes([
                            fmt_buf[20],
                            fmt_buf[21],
                            fmt_buf[22],
                            fmt_buf[23],
                        ]);
                        let sub = &fmt_buf[24..40];
                        use_extensible = channels > 2 || valid_bits != bits_per_sample;
                        if sub == WAV_SUBTYPE_PCM {
                            Some(false)
                        } else if sub == WAV_SUBTYPE_IEEE_FLOAT {
                            Some(true)
                        } else {
                            None
                        }
                    }
                    _ => None,
                };

                if let Some(is_float) = is_float_opt {
                    let valid_depth = if is_float {
                        matches!(bits_per_sample, 32 | 64)
                    } else {
                        matches!(bits_per_sample, 8 | 16 | 24 | 32)
                    };
                    if valid_depth && channels > 0 && sample_rate > 0 {
                        let bytes_per_sample = bits_per_sample / 8;
                        let effective_align = if block_align > 0 {
                            block_align
                        } else {
                            channels.saturating_mul(bytes_per_sample)
                        };
                        if effective_align > 0 {
                            fmt_parsed = Some((
                                is_float,
                                channels,
                                sample_rate,
                                bits_per_sample,
                                valid_bits,
                                effective_align,
                                channel_mask,
                                use_extensible,
                            ));
                        }
                    }
                }
            }
        } else if chunk_id == b"data" {
            let declared = if raw_size == u32::MAX {
                rf64_data_size.unwrap_or_else(|| file_size.saturating_sub(payload_offset))
            } else {
                raw_size as u64
            };
            let clamped = declared.min(file_size.saturating_sub(payload_offset));
            data_chunk = Some((payload_offset, clamped));
        }

        if fmt_parsed.is_some() && data_chunk.is_some() {
            break;
        }

        let body_size = if chunk_id == b"data" && raw_size == u32::MAX {
            rf64_data_size.unwrap_or_else(|| file_size.saturating_sub(payload_offset))
        } else {
            raw_size as u64
        };
        let padded = body_size.saturating_add(body_size & 1);
        let next_offset = payload_offset.saturating_add(padded);
        if next_offset <= offset || next_offset >= file_size {
            break;
        }
        offset = next_offset;
    }

    let (
        is_float,
        channels,
        sample_rate,
        bits_per_sample,
        valid_bits_per_sample,
        block_align,
        channel_mask,
        use_extensible,
    ) = fmt_parsed
        .ok_or_else(|| AppError::Parse("WAV 缺少有效的线性 PCM/Float fmt 区块".to_string()))?;

    let (data_offset, data_size) =
        data_chunk.ok_or_else(|| AppError::Parse("WAV 缺少 data 音频数据区块".to_string()))?;

    let total_frames = data_size / (block_align as u64);
    let source_format = if is_rf64 { "RF64" } else { "WAV" }.to_string();

    Ok(SourceAudioInfo {
        source_format,
        sample_rate,
        bit_depth: valid_bits_per_sample,
        channels,
        total_frames,
        eof_unknown: false,
        container: SourceContainer::Wav(WavSourceInfo {
            is_rf64,
            is_float,
            channels,
            sample_rate,
            bits_per_sample,
            valid_bits_per_sample,
            block_align,
            channel_mask,
            use_extensible,
            data_offset,
            data_size,
            total_frames,
        }),
    })
}

fn probe_aiff_source(file: &mut File, file_size: u64) -> AppResult<SourceAudioInfo> {
    let mut form_hdr = [0u8; 12];
    if read_at_exact_or_eof(file, 0, &mut form_hdr)? < 12 {
        return Err(AppError::Parse("AIFF 文件头不足 12 字节".to_string()));
    }
    if &form_hdr[0..4] != b"FORM" {
        return Err(AppError::Parse("不是有效的 AIFF/AIFC 容器".to_string()));
    }
    let is_aifc = &form_hdr[8..12] == b"AIFC";
    if !is_aifc && &form_hdr[8..12] != b"AIFF" {
        return Err(AppError::Parse("不支持的 FORM 音频类型".to_string()));
    }

    let mut offset: u64 = 12;
    let mut comm_info: Option<(AiffSampleEncoding, u16, u32, u64)> = None;
    let mut ssnd_info: Option<(u64, u64)> = None;

    for _ in 0..MAX_CHUNKS_TO_SCAN {
        if offset.saturating_add(8) > file_size {
            break;
        }
        let mut ck = [0u8; 8];
        if read_at_exact_or_eof(file, offset, &mut ck)? < 8 {
            break;
        }
        let chunk_id = &ck[0..4];
        let chunk_size = u32::from_be_bytes([ck[4], ck[5], ck[6], ck[7]]) as u64;
        let payload_offset = offset + 8;

        if chunk_id == b"COMM" && chunk_size >= 18 {
            let read_len = (chunk_size as usize).min(22);
            let mut comm = [0u8; 22];
            let got = read_at_exact_or_eof(file, payload_offset, &mut comm[..read_len])?;
            if got >= 18 {
                let channels = u16::from_be_bytes([comm[0], comm[1]]);
                let num_sample_frames =
                    u32::from_be_bytes([comm[2], comm[3], comm[4], comm[5]]) as u64;
                let sample_size = u16::from_be_bytes([comm[6], comm[7]]);
                let mut ext80 = [0u8; 10];
                ext80.copy_from_slice(&comm[8..18]);
                let sr_f64 = decode_ieee_extended_80(ext80);
                let sample_rate = if sr_f64.is_finite() && sr_f64 > 0.0 {
                    sr_f64.round() as u32
                } else {
                    0
                };
                let comp_type = if is_aifc && got >= 22 {
                    [comm[18], comm[19], comm[20], comm[21]]
                } else {
                    *b"NONE"
                };

                let encoding = match (&comp_type, sample_size) {
                    (b"NONE" | b"twos" | b"sowt", 8) => Some(AiffSampleEncoding::Signed8),
                    (b"NONE" | b"twos", 16) => Some(AiffSampleEncoding::Signed16Be),
                    (b"NONE" | b"twos", 24) | (b"in24", _) => Some(AiffSampleEncoding::Signed24Be),
                    (b"NONE" | b"twos", 32) | (b"in32", _) => Some(AiffSampleEncoding::Signed32Be),
                    (b"sowt", 16) => Some(AiffSampleEncoding::Signed16Le),
                    (b"sowt", 24) => Some(AiffSampleEncoding::Signed24Le),
                    (b"sowt", 32) => Some(AiffSampleEncoding::Signed32Le),
                    (b"fl32" | b"FL32", _) => Some(AiffSampleEncoding::Float32Be),
                    (b"fl64" | b"FL64", _) => Some(AiffSampleEncoding::Float64Be),
                    _ => None,
                };

                if let Some(enc) = encoding {
                    if channels > 0 && sample_rate > 0 {
                        comm_info = Some((enc, channels, sample_rate, num_sample_frames));
                    }
                }
            }
        } else if chunk_id == b"SSND" && chunk_size >= 8 {
            let mut ssnd_hdr = [0u8; 8];
            if read_at_exact_or_eof(file, payload_offset, &mut ssnd_hdr)? == 8 {
                let ssnd_offset =
                    u32::from_be_bytes([ssnd_hdr[0], ssnd_hdr[1], ssnd_hdr[2], ssnd_hdr[3]]) as u64;
                let data_offset = payload_offset.saturating_add(8).saturating_add(ssnd_offset);
                let declared_audio = chunk_size.saturating_sub(8u64.saturating_add(ssnd_offset));
                let avail_audio = file_size.saturating_sub(data_offset);
                ssnd_info = Some((data_offset, declared_audio.min(avail_audio)));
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

    let (encoding, channels, sample_rate, num_sample_frames) = comm_info.ok_or_else(|| {
        AppError::Parse("AIFF/AIFC 缺少有效的线性 PCM/Float COMM 区块".to_string())
    })?;
    let (data_offset, ssnd_bytes) =
        ssnd_info.ok_or_else(|| AppError::Parse("AIFF/AIFC 缺少 SSND 音频数据区块".to_string()))?;

    let frame_bytes = (channels as u64).saturating_mul(encoding.bytes_per_sample() as u64);
    if frame_bytes == 0 {
        return Err(AppError::Parse("AIFF 帧字节对齐无效".to_string()));
    }
    let avail_frames = ssnd_bytes / frame_bytes;
    let total_frames = if num_sample_frames > 0 {
        num_sample_frames.min(avail_frames)
    } else {
        avail_frames
    };
    let bits_per_sample = encoding.bits_per_sample();

    Ok(SourceAudioInfo {
        source_format: if is_aifc { "AIFC" } else { "AIFF" }.to_string(),
        sample_rate,
        bit_depth: bits_per_sample,
        channels,
        total_frames,
        eof_unknown: false,
        container: SourceContainer::Aiff(AiffSourceInfo {
            is_aifc,
            encoding,
            channels,
            sample_rate,
            bits_per_sample,
            data_offset,
            total_frames,
        }),
    })
}

fn probe_flac_source(
    file: &mut File,
    file_size: u64,
    flac_offset: u64,
    path_for_fallback: &Path,
) -> AppResult<SourceAudioInfo> {
    let mut magic = [0u8; 4];
    if read_at_exact_or_eof(file, flac_offset, &mut magic)? < 4 || &magic != b"fLaC" {
        return Err(AppError::Parse("无效的 FLAC 流标识（缺少 fLaC 头）".to_string()));
    }

    let mut pos = flac_offset + 4;
    let mut stream_info: Option<(u32, u16, u16, u64, Option<[u8; 16]>)> = None;
    let mut reached_last = false;

    for _ in 0..MAX_CHUNKS_TO_SCAN {
        if pos.saturating_add(4) > file_size {
            break;
        }
        let mut hdr = [0u8; 4];
        if read_at_exact_or_eof(file, pos, &mut hdr)? < 4 {
            break;
        }
        let is_last = (hdr[0] & 0x80) != 0;
        let block_type = hdr[0] & 0x7F;
        if block_type == 127 {
            return Err(AppError::Parse("无效的 FLAC 元数据块类型 127".to_string()));
        }
        let block_len = ((hdr[1] as u64) << 16) | ((hdr[2] as u64) << 8) | (hdr[3] as u64);
        let data_start = pos + 4;
        let block_end = data_start.saturating_add(block_len);
        if block_end > file_size {
            return Err(AppError::Parse("FLAC 元数据区块超出文件末尾".to_string()));
        }

        if block_type == 0 && block_len == 34 {
            let mut si = [0u8; 34];
            if read_at_exact_or_eof(file, data_start, &mut si)? == 34 {
                let packed = u64::from_be_bytes([
                    si[10], si[11], si[12], si[13], si[14], si[15], si[16], si[17],
                ]);
                let sample_rate = ((packed >> 44) & 0xF_FFFF) as u32;
                let channels = (((packed >> 41) & 0x7) as u16) + 1;
                let bits_per_sample = (((packed >> 36) & 0x1F) as u16) + 1;
                let total_samples = packed & 0xF_FFFF_FFFF;
                let mut md5 = [0u8; 16];
                md5.copy_from_slice(&si[18..34]);
                let streaminfo_md5 = if md5.iter().any(|&b| b != 0) {
                    Some(md5)
                } else {
                    None
                };
                if sample_rate > 0
                    && (1..=8).contains(&channels)
                    && (4..=32).contains(&bits_per_sample)
                {
                    stream_info = Some((
                        sample_rate,
                        channels,
                        bits_per_sample,
                        total_samples,
                        streaminfo_md5,
                    ));
                }
            }
        }

        pos = block_end;
        if is_last {
            reached_last = true;
            break;
        }
    }

    let (sample_rate, channels, bits_per_sample, raw_total_samples, streaminfo_md5) =
        stream_info.ok_or_else(|| AppError::Parse("FLAC 缺少有效的 STREAMINFO 元数据块".to_string()))?;
    if !reached_last {
        return Err(AppError::Parse("FLAC 元数据区块链未完整闭合".to_string()));
    }

    let has_known_total_samples = raw_total_samples > 0;
    let estimated_total_frames = if has_known_total_samples {
        raw_total_samples
    } else {
        probe_lofty_duration_frames(path_for_fallback, sample_rate).unwrap_or(0)
    };

    Ok(SourceAudioInfo {
        source_format: "FLAC".to_string(),
        sample_rate,
        bit_depth: bits_per_sample,
        channels,
        total_frames: estimated_total_frames,
        eof_unknown: !has_known_total_samples,
        container: SourceContainer::Flac(FlacSourceInfo {
            sample_rate,
            channels,
            bits_per_sample,
            total_samples: raw_total_samples,
            has_known_total_samples,
            audio_offset: pos,
            streaminfo_md5,
        }),
    })
}

fn probe_lofty_duration_frames(path: &Path, sample_rate: u32) -> Option<u64> {
    if sample_rate == 0 {
        return None;
    }
    let tagged = Probe::open(path)
        .ok()?
        .guess_file_type()
        .ok()?
        .options(ParseOptions::new().read_properties(true))
        .read()
        .ok()?;
    let dur = tagged.properties().duration().as_secs_f64();
    if dur.is_finite() && dur > 0.0 {
        Some((dur * (sample_rate as f64)).round() as u64)
    } else {
        None
    }
}

fn probe_lofty_fallback(path: &Path) -> AppResult<SourceAudioInfo> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();

    let tagged = Probe::open(path)
        .map_err(|e| AppError::Io(format!("无法打开关联音频文件 '{}': {e}", path.display())))?
        .guess_file_type()
        .map_err(|e| AppError::Parse(format!("无法识别音频格式 '{}': {e}", path.display())))?
        .options(ParseOptions::new().read_properties(true))
        .read()
        .map_err(|e| AppError::Parse(format!("读取音频头失败 '{}': {e}", path.display())))?;

    let format_name = match tagged.file_type() {
        FileType::Flac => "FLAC",
        FileType::Wav => "WAV",
        FileType::Aiff => "AIFF",
        FileType::Ape => "APE",
        FileType::WavPack => "WV",
        FileType::Mp4 => {
            if ext == "alac" {
                "ALAC"
            } else {
                "M4A"
            }
        }
        FileType::Mpeg => "MP3",
        FileType::Vorbis => "OGG",
        FileType::Opus => "OPUS",
        _ => match ext.as_str() {
            "ape" => "APE",
            "wv" => "WV",
            "alac" => "ALAC",
            "m4a" => "M4A",
            "mp3" => "MP3",
            "ogg" => "OGG",
            "opus" => "OPUS",
            _ => "AUDIO",
        },
    }
    .to_string();

    let props = tagged.properties();
    let sample_rate = props.sample_rate().unwrap_or(44_100);
    let bit_depth = props.bit_depth().map(u16::from).unwrap_or(16);
    let channels = props.channels().map(u16::from).unwrap_or(2).max(1);
    let duration_secs = props.duration().as_secs_f64();
    let total_frames = if sample_rate > 0 && duration_secs.is_finite() && duration_secs > 0.0 {
        (duration_secs * (sample_rate as f64)).round() as u64
    } else {
        0
    };

    Ok(SourceAudioInfo {
        source_format: format_name.clone(),
        sample_rate,
        bit_depth,
        channels,
        total_frames,
        eof_unknown: total_frames == 0,
        container: SourceContainer::Unsupported(format_name),
    })
}

fn probe_source_audio_info(path: &Path) -> AppResult<SourceAudioInfo> {
    let mut file = File::open(path).map_err(|e| {
        AppError::Io(format!(
            "无法读取源音频文件 '{}': {e}",
            path.display()
        ))
    })?;
    let file_size = file.metadata()?.len();
    if file_size < 12 {
        return Err(AppError::Parse(format!(
            "源音频文件过短或为空: '{}'",
            path.display()
        )));
    }

    let mut magic = [0u8; 12];
    read_at_exact_or_eof(&mut file, 0, &mut magic)?;

    if (&magic[0..4] == b"RIFF" || &magic[0..4] == b"RF64") && &magic[8..12] == b"WAVE" {
        return probe_wav_source(&mut file, file_size);
    }

    if &magic[0..4] == b"FORM" && (&magic[8..12] == b"AIFF" || &magic[8..12] == b"AIFC") {
        return probe_aiff_source(&mut file, file_size);
    }

    if &magic[0..4] == b"fLaC" {
        return probe_flac_source(&mut file, file_size, 0, path);
    }

    if &magic[0..3] == b"ID3" {
        if let Some(id3_len) = id3v2_prefix_size(&magic[..10]) {
            if id3_len.saturating_add(4) <= file_size {
                let mut post_id3 = [0u8; 4];
                if read_at_exact_or_eof(&mut file, id3_len, &mut post_id3)? == 4
                    && &post_id3 == b"fLaC"
                {
                    return probe_flac_source(&mut file, file_size, id3_len, path);
                }
            }
        }
    }

    probe_lofty_fallback(path)
}

// ============================================================================
// Unified Split Plan Construction (Shared by Preview & Execution)
// ============================================================================

#[derive(Debug, Clone)]
struct PlannedTrack {
    global_index: usize,
    track_no: u32,
    disc_no: u32,
    title: String,
    artist: String,
    start_frame: u64,
    end_frame: u64,
    write_until_eof: bool,
    start_secs: f64,
    end_secs: f64,
    duration_secs: f64,
    sector_aligned: bool,
    output_filename: String,
}

#[derive(Debug, Clone)]
struct PlannedFileGroup {
    audio_path: PathBuf,
    source_info: SourceAudioInfo,
    tracks: Vec<PlannedTrack>,
}

#[derive(Debug, Clone)]
struct CueSplitPlan {
    cue_path: PathBuf,
    primary_audio_path: PathBuf,
    album_title: String,
    album_artist: String,
    source_format: String,
    sample_rate: u32,
    bit_depth: u16,
    channels: u16,
    default_output_dir: PathBuf,
    groups: Vec<PlannedFileGroup>,
    total_tracks: u32,
}

fn resolve_track_audio_path(cue_dir: &Path, cue_path: &Path, track: &CueTrack) -> PathBuf {
    if track.audio_file.is_file() {
        return track.audio_file.clone();
    }
    resolve_cue_audio_file(cue_dir, cue_path, &track.declared_file)
}

fn build_unique_output_filename(
    track_no: u32,
    title: &str,
    used_lower: &mut HashSet<String>,
) -> String {
    let fallback = format!("Track {:02}", track_no);
    let safe_title = sanitize_filename_component(title, &fallback);
    let base = format!("{:02} - {}", track_no, safe_title);
    let mut candidate = format!("{base}.wav");
    let mut suffix = 2u32;
    while !used_lower.insert(candidate.to_ascii_lowercase()) {
        candidate = format!("{base} ({suffix}).wav");
        suffix = suffix.saturating_add(1);
    }
    candidate
}

fn build_split_plan(cue_path: &Path) -> AppResult<CueSplitPlan> {
    if !cue_path.is_file() {
        return Err(AppError::NotFound(format!(
            "CUE 文件不存在: {}",
            cue_path.display()
        )));
    }
    let cue_dir = cue_path.parent().unwrap_or_else(|| Path::new("."));

    let sheet: CueSheet = parse_cue_file_with_duration_resolver(cue_path, |audio_path| {
        let resolved = if audio_path.is_file() {
            audio_path.to_path_buf()
        } else {
            let hint = audio_path.to_string_lossy();
            resolve_cue_audio_file(cue_dir, cue_path, &hint)
        };
        if !resolved.is_file() {
            return None;
        }
        probe_source_audio_info(&resolved)
            .ok()
            .map(|info| info.duration_secs())
            .filter(|&d| d > 0.0)
    })?;

    if sheet.tracks.is_empty() {
        return Err(AppError::Parse(format!(
            "CUE 文件未包含有效 AUDIO 音轨: {}",
            cue_path.display()
        )));
    }

    let album_title = sheet
        .album_title
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| {
            cue_path
                .file_stem()
                .and_then(|s| s.to_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        })
        .unwrap_or_else(|| "Unknown Album".to_string());

    let album_artist = sheet
        .album_performer
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| {
            sheet.tracks.iter().find_map(|t| {
                t.performer
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
            })
        })
        .unwrap_or_else(|| "Unknown Artist".to_string());

    let safe_album_folder = sanitize_filename_component(&album_title, "Album");
    let default_output_dir = cue_dir.join(format!("{safe_album_folder} [Split WAV]"));

    // Group consecutive tracks referencing the same resolved audio file (usually 1 single image).
    let mut raw_groups: Vec<(PathBuf, Vec<&CueTrack>)> = Vec::new();
    for track in &sheet.tracks {
        let resolved = resolve_track_audio_path(cue_dir, cue_path, track);
        if !resolved.is_file() {
            return Err(AppError::NotFound(format!(
                "未找到 CUE 关联的源音频文件: {}",
                resolved.display()
            )));
        }
        let same_as_last = raw_groups
            .last()
            .is_some_and(|(p, _)| paths_refer_to_same_file(p, &resolved));
        if same_as_last {
            if let Some((_, list)) = raw_groups.last_mut() {
                list.push(track);
            }
        } else {
            raw_groups.push((resolved, vec![track]));
        }
    }

    let mut used_filenames: HashSet<String> = HashSet::new();
    let mut groups: Vec<PlannedFileGroup> = Vec::with_capacity(raw_groups.len());
    let mut global_idx = 0usize;

    for (audio_path, raw_tracks) in raw_groups {
        let source_info = probe_source_audio_info(&audio_path)?;
        let sr = source_info.sample_rate.max(1);
        let total_frames = source_info.total_frames;
        let eof_unknown = source_info.eof_unknown;

        // First pass: aligned start frames (monotonically non-decreasing).
        let mut start_frames: Vec<(u64, bool)> = Vec::with_capacity(raw_tracks.len());
        for (i, t) in raw_tracks.iter().enumerate() {
            let (mut sf, aligned) = align_cue_frame_index(t.start_secs, sr);
            if !eof_unknown && total_frames > 0 {
                sf = sf.min(total_frames);
            }
            if i > 0 {
                sf = sf.max(start_frames[i - 1].0);
            }
            start_frames.push((sf, aligned));
        }

        // Second pass: zero-gap, zero-overlap end frames (`track[i].end_frame == track[i+1].start_frame`).
        let mut planned_tracks: Vec<PlannedTrack> = Vec::with_capacity(raw_tracks.len());
        let count = raw_tracks.len();
        for i in 0..count {
            let t = raw_tracks[i];
            let (start_frame, sector_aligned) = start_frames[i];
            let (end_frame, write_until_eof, display_end_frame) = if i + 1 < count {
                let next_start = start_frames[i + 1].0;
                (next_start, false, next_start)
            } else if eof_unknown {
                let est_end = if total_frames > start_frame {
                    total_frames
                } else if let Some(cue_end) = t.end_secs {
                    align_cue_frame_index(cue_end, sr).0.max(start_frame)
                } else {
                    start_frame
                };
                (u64::MAX, true, est_end)
            } else {
                let ef = total_frames.max(start_frame);
                (ef, false, ef)
            };

            let start_secs = (start_frame as f64) / (sr as f64);
            let end_secs = (display_end_frame as f64) / (sr as f64);
            let duration_secs = (display_end_frame.saturating_sub(start_frame) as f64) / (sr as f64);

            let title = if t.title.trim().is_empty() {
                format!("Track {:02}", t.track_no)
            } else {
                t.title.trim().to_string()
            };
            let artist = t
                .performer
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| album_artist.clone());
            let output_filename =
                build_unique_output_filename(t.track_no, &title, &mut used_filenames);

            planned_tracks.push(PlannedTrack {
                global_index: global_idx,
                track_no: t.track_no,
                disc_no: t.disc_no,
                title,
                artist,
                start_frame,
                end_frame,
                write_until_eof,
                start_secs,
                end_secs,
                duration_secs,
                sector_aligned,
                output_filename,
            });
            global_idx += 1;
        }

        groups.push(PlannedFileGroup {
            audio_path,
            source_info,
            tracks: planned_tracks,
        });
    }

    let primary = groups
        .first()
        .ok_or_else(|| AppError::Parse("未能规划任何 CUE 分轨条目".to_string()))?;

    Ok(CueSplitPlan {
        cue_path: cue_path.to_path_buf(),
        primary_audio_path: primary.audio_path.clone(),
        album_title,
        album_artist,
        source_format: primary.source_info.source_format.clone(),
        sample_rate: primary.source_info.sample_rate,
        bit_depth: primary.source_info.bit_depth,
        channels: primary.source_info.channels,
        default_output_dir,
        total_tracks: global_idx as u32,
        groups,
    })
}

/// Parse a `.cue` sheet, probe its companion lossless audio image read-only, and build a preview
/// of every sector-aligned output WAV track and default output directory.
pub fn preview_cue_split(cue_path: &Path) -> AppResult<CueSplitPreview> {
    let plan = build_split_plan(cue_path)?;
    let mut tracks = Vec::with_capacity(plan.total_tracks as usize);
    for group in &plan.groups {
        for t in &group.tracks {
            tracks.push(CueSplitTrackItem {
                track_no: t.track_no,
                title: t.title.clone(),
                artist: t.artist.clone(),
                start_secs: t.start_secs,
                end_secs: t.end_secs,
                duration_secs: t.duration_secs,
                sector_aligned: t.sector_aligned,
                output_filename: t.output_filename.clone(),
            });
        }
    }

    Ok(CueSplitPreview {
        cue_path: plan.cue_path.to_string_lossy().into_owned(),
        audio_path: plan.primary_audio_path.to_string_lossy().into_owned(),
        album_title: plan.album_title,
        artist: plan.album_artist,
        source_format: plan.source_format,
        sample_rate: plan.sample_rate,
        bit_depth: plan.bit_depth,
        channels: plan.channels,
        default_output_dir: plan.default_output_dir.to_string_lossy().into_owned(),
        tracks,
    })
}

// ============================================================================
// WAV / RF64 Atomic Track Writer (`.wav.part` -> `.wav` + Best-Effort `lofty`)
// ============================================================================

#[derive(Debug, Clone)]
struct WavOutputSpec {
    sample_rate: u32,
    channels: u16,
    bits_per_sample: u16,
    valid_bits_per_sample: u16,
    is_float: bool,
    channel_mask: u32,
    use_extensible: bool,
}

impl WavOutputSpec {
    fn bytes_per_sample(&self) -> u16 {
        (self.bits_per_sample / 8).max(1)
    }

    fn block_align(&self) -> u16 {
        self.channels.saturating_mul(self.bytes_per_sample())
    }

    fn byte_rate(&self) -> u32 {
        self.sample_rate.saturating_mul(self.block_align() as u32)
    }

    fn effective_channel_mask(&self) -> u32 {
        if self.channel_mask != 0 {
            return self.channel_mask;
        }
        match self.channels {
            1 => 0x0004, // FC
            2 => 0x0003, // FL | FR
            3 => 0x0007, // FL | FR | FC
            4 => 0x0033, // FL | FR | BL | BR
            5 => 0x0037, // FL | FR | FC | BL | BR
            6 => 0x003F, // 5.1
            7 => 0x013F, // 6.1
            8 => 0x063F, // 7.1
            _ => 0,
        }
    }

    fn fmt_body_len(&self) -> u32 {
        if self.use_extensible {
            40
        } else {
            16
        }
    }

    fn write_fmt_chunk(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(b"fmt ");
        out.extend_from_slice(&self.fmt_body_len().to_le_bytes());

        let format_tag: u16 = if self.use_extensible {
            0xFFFE
        } else if self.is_float {
            3
        } else {
            1
        };
        out.extend_from_slice(&format_tag.to_le_bytes());
        out.extend_from_slice(&self.channels.to_le_bytes());
        out.extend_from_slice(&self.sample_rate.to_le_bytes());
        out.extend_from_slice(&self.byte_rate().to_le_bytes());
        out.extend_from_slice(&self.block_align().to_le_bytes());
        out.extend_from_slice(&self.bits_per_sample.to_le_bytes());

        if self.use_extensible {
            out.extend_from_slice(&22u16.to_le_bytes());
            out.extend_from_slice(&self.valid_bits_per_sample.to_le_bytes());
            out.extend_from_slice(&self.effective_channel_mask().to_le_bytes());
            let sub = if self.is_float {
                WAV_SUBTYPE_IEEE_FLOAT
            } else {
                WAV_SUBTYPE_PCM
            };
            out.extend_from_slice(&sub);
        }
    }

    fn build_header(&self, data_bytes: u64, sample_frames: u64, use_rf64: bool) -> Vec<u8> {
        let fmt_chunk_total = 8u64 + self.fmt_body_len() as u64;
        let pad_byte = data_bytes & 1;

        if use_rf64 {
            let ds64_chunk_total = 8u64 + 28u64;
            let riff_size_64 = 4u64
                .saturating_add(ds64_chunk_total)
                .saturating_add(fmt_chunk_total)
                .saturating_add(8)
                .saturating_add(data_bytes)
                .saturating_add(pad_byte);

            let mut hdr = Vec::with_capacity(12 + ds64_chunk_total as usize + fmt_chunk_total as usize + 8);
            hdr.extend_from_slice(b"RF64");
            hdr.extend_from_slice(&u32::MAX.to_le_bytes());
            hdr.extend_from_slice(b"WAVE");
            hdr.extend_from_slice(b"ds64");
            hdr.extend_from_slice(&28u32.to_le_bytes());
            hdr.extend_from_slice(&riff_size_64.to_le_bytes());
            hdr.extend_from_slice(&data_bytes.to_le_bytes());
            hdr.extend_from_slice(&sample_frames.to_le_bytes());
            hdr.extend_from_slice(&0u32.to_le_bytes()); // tableLength = 0
            self.write_fmt_chunk(&mut hdr);
            hdr.extend_from_slice(b"data");
            hdr.extend_from_slice(&u32::MAX.to_le_bytes());
            hdr
        } else {
            let riff_size_32 = (4u64
                .saturating_add(fmt_chunk_total)
                .saturating_add(8)
                .saturating_add(data_bytes)
                .saturating_add(pad_byte))
            .min(u32::MAX as u64) as u32;
            let data_size_32 = data_bytes.min(u32::MAX as u64) as u32;

            let mut hdr = Vec::with_capacity(12 + fmt_chunk_total as usize + 8);
            hdr.extend_from_slice(b"RIFF");
            hdr.extend_from_slice(&riff_size_32.to_le_bytes());
            hdr.extend_from_slice(b"WAVE");
            self.write_fmt_chunk(&mut hdr);
            hdr.extend_from_slice(b"data");
            hdr.extend_from_slice(&data_size_32.to_le_bytes());
            hdr
        }
    }
}

struct AtomicWavWriter {
    part_path: PathBuf,
    final_path: PathBuf,
    spec: WavOutputSpec,
    use_rf64: bool,
    writer: Option<BufWriter<File>>,
    data_bytes_written: u64,
    frames_written: u64,
}

impl AtomicWavWriter {
    fn create(
        final_path: PathBuf,
        spec: WavOutputSpec,
        expected_data_bytes: Option<u64>,
    ) -> AppResult<Self> {
        let mut part_os = final_path.as_os_str().to_os_string();
        part_os.push(".part");
        let part_path = PathBuf::from(part_os);

        // Choose RF64 upfront only when expected payload exceeds standard 4 GiB RIFF ceiling.
        let use_rf64 = expected_data_bytes.is_some_and(|b| b > (u32::MAX as u64 - 128));

        let file = File::create(&part_path).map_err(|e| {
            AppError::Io(format!(
                "无法创建临时分轨文件 '{}': {e}",
                part_path.display()
            ))
        })?;
        let mut writer = BufWriter::with_capacity(COPY_BUFFER_BYTES, file);
        let placeholder = spec.build_header(0, 0, use_rf64);
        writer.write_all(&placeholder)?;

        Ok(Self {
            part_path,
            final_path,
            spec,
            use_rf64,
            writer: Some(writer),
            data_bytes_written: 0,
            frames_written: 0,
        })
    }

    fn write_pcm_bytes(&mut self, bytes: &[u8], frames: u64) -> AppResult<()> {
        if bytes.is_empty() {
            return Ok(());
        }
        let writer = self
            .writer
            .as_mut()
            .ok_or_else(|| AppError::Internal("WAV 写入器已关闭".to_string()))?;
        writer.write_all(bytes)?;
        self.data_bytes_written = self.data_bytes_written.saturating_add(bytes.len() as u64);
        self.frames_written = self.frames_written.saturating_add(frames);
        Ok(())
    }

    fn finalize(
        mut self,
        title: &str,
        artist: &str,
        album: &str,
        track_no: u32,
        disc_no: u32,
    ) -> AppResult<(PathBuf, u64)> {
        let mut writer = self
            .writer
            .take()
            .ok_or_else(|| AppError::Internal("WAV 写入器重复关闭".to_string()))?;

        // RIFF / RF64 chunks require even byte alignment; add 1 pad byte if data size is odd.
        if (self.data_bytes_written & 1) != 0 {
            writer.write_all(&[0u8])?;
        }
        writer.flush()?;

        let mut file = writer
            .into_inner()
            .map_err(|e| AppError::Io(format!("刷新分轨缓冲失败: {}", e.error())))?;

        let header =
            self.spec
                .build_header(self.data_bytes_written, self.frames_written, self.use_rf64);
        file.seek(SeekFrom::Start(0))?;
        file.write_all(&header)?;
        file.flush()?;
        let _ = file.sync_data();
        drop(file);

        // Atomically replace destination without pre-deleting it first (`std::fs::rename` uses
        // `MOVEFILE_REPLACE_EXISTING` on Windows and `rename(2)` on Unix). Only clear a readonly
        // destination flag and retry if `rename` hits `PermissionDenied`.
        if let Err(err) = fs::rename(&self.part_path, &self.final_path) {
            let mut recovered = false;
            if err.kind() == std::io::ErrorKind::PermissionDenied && self.final_path.exists() {
                if let Ok(meta) = fs::metadata(&self.final_path) {
                    let mut perms = meta.permissions();
                    if perms.readonly() {
                        #[allow(clippy::permissions_set_readonly_false)]
                        perms.set_readonly(false);
                        if fs::set_permissions(&self.final_path, perms).is_ok()
                            && fs::rename(&self.part_path, &self.final_path).is_ok()
                        {
                            recovered = true;
                        }
                    }
                }
            }
            if !recovered {
                let _ = fs::remove_file(&self.part_path);
                return Err(AppError::Io(format!(
                    "重命名分轨文件 '{}' -> '{}' 失败: {err}",
                    self.part_path.display(),
                    self.final_path.display()
                )));
            }
        }

        // Best-effort `lofty` tag writing: never fail the lossless split if tagging is unsupported.
        if !self.use_rf64 {
            best_effort_write_wav_tags(&self.final_path, title, artist, album, track_no, disc_no);
        }

        let fallback_size = header.len() as u64
            + self.data_bytes_written
            + (self.data_bytes_written & 1);
        let final_size = fs::metadata(&self.final_path)
            .map(|m| m.len())
            .unwrap_or(fallback_size);

        Ok((self.final_path.clone(), final_size))
    }

    fn abort(mut self) {
        if let Some(writer) = self.writer.take() {
            drop(writer);
        }
        let _ = fs::remove_file(&self.part_path);
    }
}

impl Drop for AtomicWavWriter {
    fn drop(&mut self) {
        if let Some(writer) = self.writer.take() {
            drop(writer);
            let _ = fs::remove_file(&self.part_path);
        }
    }
}

fn best_effort_write_wav_tags(
    path: &Path,
    title: &str,
    artist: &str,
    album: &str,
    track_no: u32,
    disc_no: u32,
) {
    if let Err(err) = try_write_wav_tags(path, title, artist, album, track_no, disc_no) {
        warn!(
            "Best-effort lofty WAV tag write skipped for '{}': {}",
            path.display(),
            err
        );
    }
}

fn try_write_wav_tags(
    path: &Path,
    title: &str,
    artist: &str,
    album: &str,
    track_no: u32,
    disc_no: u32,
) -> AppResult<()> {
    let mut tagged = Probe::open(path)
        .map_err(|e| AppError::Io(e.to_string()))?
        .guess_file_type()
        .map_err(|e| AppError::Parse(e.to_string()))?
        .read()
        .map_err(|e| AppError::Parse(e.to_string()))?;

    if tagged.primary_tag().is_none() {
        let primary_type = tagged.primary_tag_type();
        tagged.insert_tag(Tag::new(primary_type));
    }

    if let Some(tag) = tagged.primary_tag_mut() {
        if !title.trim().is_empty() {
            tag.set_title(title.trim().to_string());
        }
        if !artist.trim().is_empty() {
            tag.set_artist(artist.trim().to_string());
        }
        if !album.trim().is_empty() {
            tag.set_album(album.trim().to_string());
        }
        if track_no > 0 {
            tag.set_track(track_no);
        }
        if disc_no > 0 {
            tag.set_disk(disc_no);
        }
    }

    tagged
        .save_to_path(path, WriteOptions::default())
        .map_err(|e| AppError::Io(e.to_string()))?;
    Ok(())
}

// ============================================================================
// Pure-Rust RFC 9639 FLAC Sequential Frame Decoder
// ============================================================================

const fn build_crc8_table() -> [u8; 256] {
    let mut table = [0u8; 256];
    let mut i = 0usize;
    while i < 256 {
        let mut crc = i as u8;
        let mut bit = 0;
        while bit < 8 {
            if (crc & 0x80) != 0 {
                crc = (crc << 1) ^ 0x07;
            } else {
                crc <<= 1;
            }
            bit += 1;
        }
        table[i] = crc;
        i += 1;
    }
    table
}

const fn build_crc16_table() -> [u16; 256] {
    let mut table = [0u16; 256];
    let mut i = 0usize;
    while i < 256 {
        let mut crc = (i as u16) << 8;
        let mut bit = 0;
        while bit < 8 {
            if (crc & 0x8000) != 0 {
                crc = (crc << 1) ^ 0x8005;
            } else {
                crc <<= 1;
            }
            bit += 1;
        }
        table[i] = crc;
        i += 1;
    }
    table
}

static FLAC_CRC8_TABLE: [u8; 256] = build_crc8_table();
static FLAC_CRC16_TABLE: [u16; 256] = build_crc16_table();

/// Buffered bit reader that updates RFC 9639 CRC-8 (frame header) and CRC-16 (entire frame)
/// strictly byte-by-byte without over-fetching beyond the current byte.
struct FlacBitReader<R: Read> {
    reader: R,
    buf: Vec<u8>,
    pos: usize,
    len: usize,
    /// Remaining `bits_left` bits stored MSB-aligned (bit 7 is the next bit to read);
    /// the low `8 - bits_left` bits are always zero.
    cur_byte: u8,
    bits_left: u8,
    crc8: u8,
    crc16: u16,
    track_crc8: bool,
    /// Number of complete audio frames decoded so far (used to recognize trailing tag footers).
    frames_decoded: u64,
}

impl<R: Read> FlacBitReader<R> {
    fn new(reader: R) -> Self {
        Self {
            reader,
            buf: vec![0u8; FLAC_READ_BUFFER_BYTES],
            pos: 0,
            len: 0,
            cur_byte: 0,
            bits_left: 0,
            crc8: 0,
            crc16: 0,
            track_crc8: false,
            frames_decoded: 0,
        }
    }

    fn matches_remaining_magic(&mut self, expected_tail: &[u8]) -> AppResult<bool> {
        for &want in expected_tail {
            match self.next_byte_opt(false)? {
                Some(got) if got == want => {}
                _ => return Ok(false),
            }
        }
        Ok(true)
    }

    fn begin_frame(&mut self) {
        self.cur_byte = 0;
        self.bits_left = 0;
        self.crc8 = 0;
        self.crc16 = 0;
        self.track_crc8 = true;
    }

    fn refill(&mut self) -> AppResult<usize> {
        self.pos = 0;
        self.len = 0;
        loop {
            match self.reader.read(&mut self.buf) {
                Ok(n) => {
                    self.len = n;
                    return Ok(n);
                }
                Err(ref e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(AppError::from(e)),
            }
        }
    }

    #[inline]
    fn next_byte_opt(&mut self, update_crc: bool) -> AppResult<Option<u8>> {
        if self.pos >= self.len && self.refill()? == 0 {
            return Ok(None);
        }
        let b = self.buf[self.pos];
        self.pos += 1;
        if update_crc {
            self.crc16 = (self.crc16 << 8) ^ FLAC_CRC16_TABLE[((self.crc16 >> 8) as u8 ^ b) as usize];
            if self.track_crc8 {
                self.crc8 = FLAC_CRC8_TABLE[(self.crc8 ^ b) as usize];
            }
        }
        Ok(Some(b))
    }

    #[inline]
    fn read_byte_for_frame(&mut self) -> AppResult<u8> {
        self.next_byte_opt(true)?
            .ok_or_else(|| AppError::Parse("FLAC 音频帧数据意外提前结束（EOF）".to_string()))
    }

    fn read_u16_be_for_frame(&mut self) -> AppResult<u16> {
        let hi = self.read_byte_for_frame()?;
        let lo = self.read_byte_for_frame()?;
        Ok(u16::from_be_bytes([hi, lo]))
    }

    fn read_u16_be_raw(&mut self) -> AppResult<u16> {
        let hi = self
            .next_byte_opt(false)?
            .ok_or_else(|| AppError::Parse("FLAC 帧尾 CRC-16 缺失".to_string()))?;
        let lo = self
            .next_byte_opt(false)?
            .ok_or_else(|| AppError::Parse("FLAC 帧尾 CRC-16 截断".to_string()))?;
        Ok(u16::from_be_bytes([hi, lo]))
    }

    fn read_utf8_coded_number(&mut self, variable_block_size: bool) -> AppResult<u64> {
        let first = self.read_byte_for_frame()?;
        let (total_bytes, mask): (usize, u8) = if (first & 0x80) == 0 {
            return Ok(first as u64);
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
        } else if first == 0xFE && variable_block_size {
            (7, 0x00)
        } else {
            return Err(AppError::Parse(format!(
                "FLAC 帧头 UTF-8 编码序号首字节无效: 0x{first:02X}"
            )));
        };

        let mut value = (first & mask) as u64;
        for _ in 1..total_bytes {
            let cont = self.read_byte_for_frame()?;
            if (cont & 0xC0) != 0x80 {
                return Err(AppError::Parse("FLAC 帧头 UTF-8 续字节无效".to_string()));
            }
            value = (value << 6) | ((cont & 0x3F) as u64);
        }
        Ok(value)
    }

    #[inline]
    fn read_bits_u64(&mut self, mut n: u32) -> AppResult<u64> {
        if n == 0 {
            return Ok(0);
        }
        if n > 64 {
            return Err(AppError::Parse(format!("FLAC 位读取宽度越界: {n}")));
        }
        let mut out: u64 = 0;

        if self.bits_left > 0 {
            let take = n.min(self.bits_left as u32);
            out = (self.cur_byte >> (8 - take)) as u64;
            self.cur_byte = if take == 8 { 0 } else { self.cur_byte << take };
            self.bits_left -= take as u8;
            n -= take;
        }

        while n >= 8 {
            let b = self.read_byte_for_frame()?;
            out = (out << 8) | (b as u64);
            n -= 8;
        }

        if n > 0 {
            let b = self.read_byte_for_frame()?;
            out = (out << n) | ((b >> (8 - n)) as u64);
            self.cur_byte = b << n;
            self.bits_left = (8 - n) as u8;
        }

        Ok(out)
    }

    #[inline]
    fn read_bits_i64(&mut self, n: u32) -> AppResult<i64> {
        if n == 0 {
            return Ok(0);
        }
        let raw = self.read_bits_u64(n)?;
        if n >= 64 {
            return Ok(raw as i64);
        }
        let shift = 64 - n;
        Ok(((raw << shift) as i64) >> shift)
    }

    #[inline]
    fn read_unary_zeros(&mut self) -> AppResult<u32> {
        let mut zeros: u32 = 0;

        if self.bits_left > 0 {
            let lz = self.cur_byte.leading_zeros();
            if lz < self.bits_left as u32 {
                let consumed = lz + 1;
                self.cur_byte = if consumed >= 8 {
                    0
                } else {
                    self.cur_byte << consumed
                };
                self.bits_left -= consumed as u8;
                return Ok(lz);
            }
            zeros += self.bits_left as u32;
            self.cur_byte = 0;
            self.bits_left = 0;
        }

        loop {
            let b = self.read_byte_for_frame()?;
            if b == 0 {
                zeros = zeros
                    .checked_add(8)
                    .ok_or_else(|| AppError::Parse("FLAC Rice 一元商计数溢出".to_string()))?;
                if zeros > (1 << 24) {
                    return Err(AppError::Parse("FLAC Rice 一元商长度异常".to_string()));
                }
                continue;
            }
            let lz = b.leading_zeros();
            let consumed = lz + 1;
            self.cur_byte = if consumed >= 8 { 0 } else { b << consumed };
            self.bits_left = (8 - consumed) as u8;
            return Ok(zeros + lz);
        }
    }

    fn align_to_byte(&mut self) -> AppResult<()> {
        if self.bits_left > 0 {
            if self.cur_byte != 0 {
                return Err(AppError::Parse("FLAC 帧尾对齐填充位非零".to_string()));
            }
            self.bits_left = 0;
        }
        Ok(())
    }
}

fn decode_flac_residual<R: Read>(
    reader: &mut FlacBitReader<R>,
    out: &mut [i64],
    block_size: usize,
    predictor_order: usize,
) -> AppResult<()> {
    let coding_method = reader.read_bits_u64(2)? as u8;
    let (param_bits, escape_code): (u32, u32) = match coding_method {
        0 => (4, 15), // RICE
        1 => (5, 31), // RICE2
        _ => {
            return Err(AppError::Parse(format!(
                "不支持的 FLAC 残差编码方法: {coding_method}"
            )));
        }
    };

    let partition_order = reader.read_bits_u64(4)? as u32;
    let num_partitions = 1usize << partition_order;
    if block_size % num_partitions != 0 {
        return Err(AppError::Parse(format!(
            "FLAC 分区阶数 {partition_order} 无法整除块大小 {block_size}"
        )));
    }

    let partition_samples = block_size / num_partitions;
    if predictor_order > partition_samples {
        return Err(AppError::Parse(format!(
            "FLAC 预测阶数 {predictor_order} 超过首分区采样数 {partition_samples}"
        )));
    }

    let mut sample_idx = predictor_order;
    for partition in 0..num_partitions {
        let count = if partition == 0 {
            partition_samples - predictor_order
        } else {
            partition_samples
        };

        let rice_param = reader.read_bits_u64(param_bits)? as u32;
        if rice_param == escape_code {
            let esc_bps = reader.read_bits_u64(5)? as u32;
            if esc_bps == 0 {
                for slot in &mut out[sample_idx..sample_idx + count] {
                    *slot = 0;
                }
            } else {
                for slot in &mut out[sample_idx..sample_idx + count] {
                    *slot = reader.read_bits_i64(esc_bps)?;
                }
            }
            sample_idx += count;
        } else {
            for slot in &mut out[sample_idx..sample_idx + count] {
                let q = reader.read_unary_zeros()? as u64;
                let r = if rice_param == 0 {
                    0
                } else {
                    reader.read_bits_u64(rice_param)?
                };
                let shifted = q
                    .checked_shl(rice_param)
                    .ok_or_else(|| AppError::Parse("FLAC Rice 折叠值左移溢出".to_string()))?;
                let folded = shifted | r;
                if folded > 0xFFFF_FFFE {
                    return Err(AppError::Parse(format!(
                        "FLAC Rice 折叠残差越界（RFC 9639 §9.2.5 上限 0xFFFFFFFE，实际 0x{folded:X}）"
                    )));
                }
                // RFC 9639 §9.2.5 zigzag decode: 0->0, 1->-1, 2->1, 3->-2, 4->2, ...
                *slot = ((folded >> 1) as i64) ^ -((folded & 1) as i64);
            }
            sample_idx += count;
        }
    }

    if sample_idx != block_size {
        return Err(AppError::Parse(format!(
            "FLAC 残差解码数量不匹配: 预期 {block_size}，实际 {sample_idx}"
        )));
    }
    Ok(())
}

fn decode_flac_subframe<R: Read>(
    reader: &mut FlacBitReader<R>,
    out: &mut [i64],
    block_size: usize,
    subframe_bps: u16,
) -> AppResult<()> {
    let pad_bit = reader.read_bits_u64(1)?;
    if pad_bit != 0 {
        return Err(AppError::Parse("FLAC 子帧头保留填充位必须为 0".to_string()));
    }
    let sf_type = reader.read_bits_u64(6)? as u8;
    let has_wasted = reader.read_bits_u64(1)? != 0;
    let wasted_bits: u32 = if has_wasted {
        reader.read_unary_zeros()? + 1
    } else {
        0
    };

    let eff_bps = (subframe_bps as u32)
        .checked_sub(wasted_bits)
        .filter(|&b| b >= 1)
        .ok_or_else(|| {
            AppError::Parse(format!(
                "FLAC 子帧 wasted_bits={wasted_bits} 超过位深 {subframe_bps}"
            ))
        })?;

    match sf_type {
        // SUBFRAME_CONSTANT
        0 => {
            let val = reader.read_bits_i64(eff_bps)?;
            for slot in &mut out[..block_size] {
                *slot = val;
            }
        }
        // SUBFRAME_VERBATIM
        1 => {
            for slot in &mut out[..block_size] {
                *slot = reader.read_bits_i64(eff_bps)?;
            }
        }
        // SUBFRAME_FIXED (orders 0..=4)
        8..=12 => {
            let order = (sf_type - 8) as usize;
            if order > block_size {
                return Err(AppError::Parse(format!(
                    "FLAC FIXED 阶数 {order} 超过块大小 {block_size}"
                )));
            }
            for slot in &mut out[..order] {
                *slot = reader.read_bits_i64(eff_bps)?;
            }
            decode_flac_residual(reader, out, block_size, order)?;
            match order {
                0 => {}
                1 => {
                    for i in 1..block_size {
                        out[i] = out[i].wrapping_add(out[i - 1]);
                    }
                }
                2 => {
                    for i in 2..block_size {
                        let pred = out[i - 1].wrapping_mul(2).wrapping_sub(out[i - 2]);
                        out[i] = out[i].wrapping_add(pred);
                    }
                }
                3 => {
                    for i in 3..block_size {
                        let pred = out[i - 1]
                            .wrapping_mul(3)
                            .wrapping_sub(out[i - 2].wrapping_mul(3))
                            .wrapping_add(out[i - 3]);
                        out[i] = out[i].wrapping_add(pred);
                    }
                }
                4 => {
                    for i in 4..block_size {
                        let pred = out[i - 1]
                            .wrapping_mul(4)
                            .wrapping_sub(out[i - 2].wrapping_mul(6))
                            .wrapping_add(out[i - 3].wrapping_mul(4))
                            .wrapping_sub(out[i - 4]);
                        out[i] = out[i].wrapping_add(pred);
                    }
                }
                _ => unreachable!(),
            }
        }
        // SUBFRAME_LPC (orders 1..=32)
        32..=63 => {
            let order = (sf_type - 31) as usize;
            if order > block_size {
                return Err(AppError::Parse(format!(
                    "FLAC LPC 阶数 {order} 超过块大小 {block_size}"
                )));
            }
            for slot in &mut out[..order] {
                *slot = reader.read_bits_i64(eff_bps)?;
            }
            let raw_prec = reader.read_bits_u64(4)? as u32;
            if raw_prec == 15 {
                return Err(AppError::Parse(
                    "FLAC LPC 量化系数精度为非法保留值 15".to_string(),
                ));
            }
            let qlp_precision = raw_prec + 1;
            let qlp_shift = reader.read_bits_i64(5)?;
            if qlp_shift < 0 {
                return Err(AppError::Parse(format!(
                    "FLAC LPC 移位值为非法负数: {qlp_shift}"
                )));
            }
            let shift = qlp_shift as u32;

            let mut coeffs = [0i64; 32];
            for coeff in &mut coeffs[..order] {
                *coeff = reader.read_bits_i64(qlp_precision)?;
            }

            decode_flac_residual(reader, out, block_size, order)?;

            for i in order..block_size {
                let mut sum: i64 = 0;
                for (j, &coeff) in coeffs[..order].iter().enumerate() {
                    sum = sum.wrapping_add(coeff.wrapping_mul(out[i - 1 - j]));
                }
                out[i] = out[i].wrapping_add(sum >> shift);
            }
        }
        _ => {
            return Err(AppError::Parse(format!(
                "不支持的 FLAC 子帧保留类型: {sf_type}"
            )));
        }
    }

    if wasted_bits > 0 {
        for sample in &mut out[..block_size] {
            *sample = sample.wrapping_shl(wasted_bits);
        }
    }

    Ok(())
}

/// Decode the next sequential FLAC frame into `channel_bufs`, returning `Ok(Some(block_size))`
/// or `Ok(None)` on clean EOF.
fn decode_next_flac_frame<R: Read>(
    reader: &mut FlacBitReader<R>,
    stream_info: &FlacSourceInfo,
    channel_bufs: &mut [Vec<i64>],
) -> AppResult<Option<usize>> {
    reader.begin_frame();
    let Some(b0) = reader.next_byte_opt(true)? else {
        return Ok(None);
    };
    let b1 = reader.read_byte_for_frame()?;
    if b0 != 0xFF || (b1 & 0xFE) != 0xF8 {
        if !stream_info.has_known_total_samples && reader.frames_decoded > 0 {
            // Recognize legacy trailing ID3v1 (`TAG`), APEv2 (`APETAGEX`), or ID3 (`ID3`) footers
            // appended after valid FLAC audio frames (common on unknown-total-samples rips) as clean EOF.
            let is_trailing_tag_footer = match [b0, b1] {
                [b'T', b'A'] => reader.matches_remaining_magic(b"G")?,
                [b'I', b'D'] => reader.matches_remaining_magic(b"3")?,
                [b'A', b'P'] => reader.matches_remaining_magic(b"ETAGEX")?,
                _ => false,
            };
            if is_trailing_tag_footer {
                return Ok(None);
            }
        }
        return Err(AppError::Parse(format!(
            "FLAC 帧同步码无效: 0x{b0:02X}{b1:02X}"
        )));
    }
    let variable_block_size = (b1 & 0x01) != 0;

    let b2 = reader.read_byte_for_frame()?;
    let bs_code = b2 >> 4;
    let sr_code = b2 & 0x0F;
    if bs_code == 0 || sr_code == 0x0F {
        return Err(AppError::Parse(format!(
            "FLAC 帧头块大小或采样率编码非法: bs={bs_code}, sr={sr_code}"
        )));
    }

    let b3 = reader.read_byte_for_frame()?;
    let ch_assign = b3 >> 4;
    let ss_code = (b3 >> 1) & 0x07;
    let reserved = b3 & 0x01;
    if reserved != 0 || ch_assign >= 11 || ss_code == 3 {
        return Err(AppError::Parse(format!(
            "FLAC 帧头声道或位深编码非法: ch={ch_assign}, ss={ss_code}, rsv={reserved}"
        )));
    }

    let frame_channels: u16 = if ch_assign <= 7 {
        (ch_assign as u16) + 1
    } else {
        2
    };
    if frame_channels != stream_info.channels {
        return Err(AppError::Parse(format!(
            "FLAC 帧声道数 {frame_channels} 与 STREAMINFO ({}) 不一致",
            stream_info.channels
        )));
    }

    let frame_bps: u16 = match ss_code {
        0 => stream_info.bits_per_sample,
        1 => 8,
        2 => 12,
        4 => 16,
        5 => 20,
        6 => 24,
        7 => 32,
        _ => unreachable!(),
    };

    // Consume UTF-8-coded frame or sample number (validated per RFC 9639 §9.1.5).
    let _coded_number = reader.read_utf8_coded_number(variable_block_size)?;

    let block_size: usize = match bs_code {
        1 => 192,
        2..=5 => 576usize << (bs_code - 2),
        6 => (reader.read_byte_for_frame()? as usize) + 1,
        7 => (reader.read_u16_be_for_frame()? as usize) + 1,
        8..=15 => 256usize << (bs_code - 8),
        _ => unreachable!(),
    };

    let frame_sr: u32 = match sr_code {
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
        12 => (reader.read_byte_for_frame()? as u32) * 1000,
        13 => reader.read_u16_be_for_frame()? as u32,
        14 => (reader.read_u16_be_for_frame()? as u32) * 10,
        _ => unreachable!(),
    };
    if frame_sr != stream_info.sample_rate {
        return Err(AppError::Parse(format!(
            "FLAC 帧采样率 {frame_sr} Hz 与 STREAMINFO ({} Hz) 不一致",
            stream_info.sample_rate
        )));
    }

    // Verify frame header CRC-8 (note: the CRC-8 byte itself participates in frame CRC-16).
    let computed_crc8 = reader.crc8;
    reader.track_crc8 = false;
    let expected_crc8 = reader.read_byte_for_frame()?;
    if computed_crc8 != expected_crc8 {
        return Err(AppError::Parse(format!(
            "FLAC 帧头 CRC-8 校验失败: 计算 0x{computed_crc8:02X} != 期望 0x{expected_crc8:02X}"
        )));
    }

    let ch_count = frame_channels as usize;
    for ch_buf in channel_bufs.iter_mut().take(ch_count) {
        if ch_buf.len() < block_size {
            ch_buf.resize(block_size, 0);
        }
    }

    // Decode each subframe with exact channel-assignment bit depth (`bps + 1` on Side channel).
    for (ch, ch_buf) in channel_bufs.iter_mut().take(ch_count).enumerate() {
        let subframe_bps = match (ch_assign, ch) {
            (8, 1) | (9, 0) | (10, 1) => frame_bps + 1,
            _ => frame_bps,
        };
        decode_flac_subframe(reader, ch_buf, block_size, subframe_bps)?;
    }

    // Byte-align padding bits and verify full-frame CRC-16.
    reader.align_to_byte()?;
    let computed_crc16 = reader.crc16;
    let expected_crc16 = reader.read_u16_be_raw()?;
    if computed_crc16 != expected_crc16 {
        return Err(AppError::Parse(format!(
            "FLAC 帧数据 CRC-16 校验失败: 计算 0x{computed_crc16:04X} != 期望 0x{expected_crc16:04X}"
        )));
    }

    // Apply lossless stereo channel decorrelation in `i64`.
    match ch_assign {
        0..=7 => {}
        // Left-Side: ch0 = Left, ch1 = Side (L - R) => R = L - S
        8 => {
            let (left_slice, right_rest) = channel_bufs.split_at_mut(1);
            let left = &left_slice[0];
            let side_to_right = &mut right_rest[0];
            for i in 0..block_size {
                side_to_right[i] = left[i].wrapping_sub(side_to_right[i]);
            }
        }
        // Side-Right: ch0 = Side (L - R), ch1 = Right => L = S + R
        9 => {
            let (left_slice, right_rest) = channel_bufs.split_at_mut(1);
            let side_to_left = &mut left_slice[0];
            let right = &right_rest[0];
            for i in 0..block_size {
                side_to_left[i] = side_to_left[i].wrapping_add(right[i]);
            }
        }
        // Mid-Side: ch0 = Mid, ch1 = Side (L - R)
        10 => {
            let (left_slice, right_rest) = channel_bufs.split_at_mut(1);
            let mid_to_left = &mut left_slice[0];
            let side_to_right = &mut right_rest[0];
            for i in 0..block_size {
                let side = side_to_right[i];
                let mid = (mid_to_left[i] << 1) | (side & 1);
                mid_to_left[i] = (mid + side) >> 1;
                side_to_right[i] = (mid - side) >> 1;
            }
        }
        _ => unreachable!(),
    }

    reader.frames_decoded = reader.frames_decoded.saturating_add(1);
    Ok(Some(block_size))
}

fn pack_flac_samples_to_wav_le(
    channel_bufs: &[Vec<i64>],
    channels: usize,
    start_idx: usize,
    end_idx: usize,
    flac_bps: u16,
    container_bytes_per_sample: usize,
    out: &mut Vec<u8>,
) {
    let frame_count = end_idx.saturating_sub(start_idx);
    out.clear();
    out.reserve(frame_count * channels * container_bytes_per_sample);

    let container_bits = (container_bytes_per_sample * 8) as u16;
    let left_shift = container_bits.saturating_sub(flac_bps) as u32;

    match (container_bytes_per_sample, left_shift) {
        (1, shift) => {
            for i in start_idx..end_idx {
                for ch_buf in channel_bufs.iter().take(channels) {
                    let s = (ch_buf[i] << shift) as i8;
                    out.push((s as u8).wrapping_add(128));
                }
            }
        }
        (2, 0) => {
            for i in start_idx..end_idx {
                for ch_buf in channel_bufs.iter().take(channels) {
                    out.extend_from_slice(&(ch_buf[i] as i16).to_le_bytes());
                }
            }
        }
        (2, shift) => {
            for i in start_idx..end_idx {
                for ch_buf in channel_bufs.iter().take(channels) {
                    let s = (ch_buf[i] << shift) as i16;
                    out.extend_from_slice(&s.to_le_bytes());
                }
            }
        }
        (3, 0) => {
            for i in start_idx..end_idx {
                for ch_buf in channel_bufs.iter().take(channels) {
                    let bytes = (ch_buf[i] as i32).to_le_bytes();
                    out.extend_from_slice(&bytes[0..3]);
                }
            }
        }
        (3, shift) => {
            for i in start_idx..end_idx {
                for ch_buf in channel_bufs.iter().take(channels) {
                    let bytes = ((ch_buf[i] << shift) as i32).to_le_bytes();
                    out.extend_from_slice(&bytes[0..3]);
                }
            }
        }
        (4, 0) => {
            for i in start_idx..end_idx {
                for ch_buf in channel_bufs.iter().take(channels) {
                    out.extend_from_slice(&(ch_buf[i] as i32).to_le_bytes());
                }
            }
        }
        (4, shift) => {
            for i in start_idx..end_idx {
                for ch_buf in channel_bufs.iter().take(channels) {
                    let s = (ch_buf[i] << shift) as i32;
                    out.extend_from_slice(&s.to_le_bytes());
                }
            }
        }
        _ => {}
    }
}

// ============================================================================
// Format-Specific Bit-Exact Split Executors
// ============================================================================

struct SplitExecCtx<'a, F: Fn(CueSplitProgressEvent)> {
    cue_path_str: &'a str,
    album_title: &'a str,
    output_dir: &'a Path,
    protected_paths: &'a [PathBuf],
    tracks_total: u32,
    tracks_done: u32,
    files_written: Vec<String>,
    bytes_written: u64,
    cancelled: bool,
    control: &'a CueSplitControl,
    on_progress: &'a F,
}

impl<'a, F: Fn(CueSplitProgressEvent)> SplitExecCtx<'a, F> {
    fn emit_progress(
        &self,
        running: bool,
        current_track: &str,
        intra_track_fraction: f64,
        cancelled: bool,
        message: String,
    ) {
        let progress = if self.tracks_total == 0 {
            if running { 0.0 } else { 1.0 }
        } else {
            let done_f = (self.tracks_done as f64) + intra_track_fraction.clamp(0.0, 1.0);
            (done_f / (self.tracks_total as f64)).clamp(0.0, 1.0)
        };
        (self.on_progress)(CueSplitProgressEvent {
            running,
            cue_path: self.cue_path_str.to_string(),
            current_track: current_track.to_string(),
            tracks_done: self.tracks_done,
            tracks_total: self.tracks_total,
            progress,
            cancelled,
            message,
        });
    }

    fn resolve_safe_output_path(&self, filename: &str) -> PathBuf {
        let candidate = self.output_dir.join(filename);
        let collides = self
            .protected_paths
            .iter()
            .any(|p| paths_refer_to_same_file(p, &candidate));
        if !collides {
            return candidate;
        }
        let stem = Path::new(filename)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("track");
        self.output_dir.join(format!("{stem} (split).wav"))
    }
}

fn split_wav_group<F: Fn(CueSplitProgressEvent)>(
    group: &PlannedFileGroup,
    wav: &WavSourceInfo,
    ctx: &mut SplitExecCtx<'_, F>,
) -> AppResult<()> {
    let mut src = File::open(&group.audio_path).map_err(|e| {
        AppError::Io(format!(
            "无法读取源音频文件 '{}': {e}",
            group.audio_path.display()
        ))
    })?;

    let frame_bytes = wav.block_align as u64;
    let out_spec = WavOutputSpec {
        sample_rate: wav.sample_rate,
        channels: wav.channels,
        bits_per_sample: wav.bits_per_sample,
        valid_bits_per_sample: wav.valid_bits_per_sample,
        is_float: wav.is_float,
        channel_mask: wav.channel_mask,
        use_extensible: wav.use_extensible,
    };

    let aligned_buf_len =
        ((COPY_BUFFER_BYTES as u64 / frame_bytes).max(1) * frame_bytes) as usize;
    let mut buf = vec![0u8; aligned_buf_len];

    let fmt_label = if wav.is_rf64 { "RF64" } else { "WAV" };

    for track in &group.tracks {
        if ctx.control.is_cancelled() {
            ctx.cancelled = true;
            return Ok(());
        }

        ctx.emit_progress(
            true,
            &track.title,
            0.0,
            false,
            format!(
                "正在无损切分 {fmt_label} 音轨 {:02}/{}：{}",
                track.global_index + 1,
                ctx.tracks_total,
                track.title
            ),
        );

        let start_frame = track.start_frame.min(wav.total_frames);
        let end_frame = track.end_frame.min(wav.total_frames).max(start_frame);
        let track_frames = end_frame.saturating_sub(start_frame);
        let mut remaining_bytes = track_frames
            .saturating_mul(frame_bytes)
            .min(wav.data_size.saturating_sub(start_frame.saturating_mul(frame_bytes)));

        let src_offset = wav
            .data_offset
            .saturating_add(start_frame.saturating_mul(frame_bytes));
        src.seek(SeekFrom::Start(src_offset))?;

        let final_path = ctx.resolve_safe_output_path(&track.output_filename);
        let mut writer = AtomicWavWriter::create(final_path, out_spec.clone(), Some(remaining_bytes))?;

        while remaining_bytes > 0 {
            if ctx.control.is_cancelled() {
                writer.abort();
                ctx.cancelled = true;
                return Ok(());
            }
            let to_read = (remaining_bytes as usize).min(buf.len());
            let mut got = 0usize;
            while got < to_read {
                match src.read(&mut buf[got..to_read]) {
                    Ok(0) => break,
                    Ok(n) => got += n,
                    Err(ref e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(e) => {
                        writer.abort();
                        return Err(AppError::from(e));
                    }
                }
            }
            if got == 0 {
                break;
            }
            let aligned_got = (got / (frame_bytes as usize)) * (frame_bytes as usize);
            if aligned_got == 0 {
                break;
            }
            let chunk_frames = (aligned_got as u64) / frame_bytes;
            writer.write_pcm_bytes(&buf[..aligned_got], chunk_frames)?;
            remaining_bytes = remaining_bytes.saturating_sub(aligned_got as u64);
        }

        let (written_path, written_bytes) = writer.finalize(
            &track.title,
            &track.artist,
            ctx.album_title,
            track.track_no,
            track.disc_no,
        )?;

        ctx.files_written
            .push(written_path.to_string_lossy().into_owned());
        ctx.bytes_written = ctx.bytes_written.saturating_add(written_bytes);
        ctx.tracks_done = ctx.tracks_done.saturating_add(1);
        ctx.emit_progress(
            true,
            &track.title,
            0.0,
            false,
            format!("已完成 {:02}/{}：{}", ctx.tracks_done, ctx.tracks_total, track.output_filename),
        );
    }

    Ok(())
}

fn convert_aiff_chunk_to_wav_le(buf: &mut [u8], encoding: AiffSampleEncoding) {
    match encoding {
        AiffSampleEncoding::Signed8 => {
            for b in buf.iter_mut() {
                *b = b.wrapping_add(128);
            }
        }
        AiffSampleEncoding::Signed16Be => {
            for chunk in buf.chunks_exact_mut(2) {
                chunk.swap(0, 1);
            }
        }
        AiffSampleEncoding::Signed24Be => {
            for chunk in buf.chunks_exact_mut(3) {
                chunk.swap(0, 2);
            }
        }
        AiffSampleEncoding::Signed32Be | AiffSampleEncoding::Float32Be => {
            for chunk in buf.chunks_exact_mut(4) {
                chunk.reverse();
            }
        }
        AiffSampleEncoding::Float64Be => {
            for chunk in buf.chunks_exact_mut(8) {
                chunk.reverse();
            }
        }
        AiffSampleEncoding::Signed16Le
        | AiffSampleEncoding::Signed24Le
        | AiffSampleEncoding::Signed32Le => {
            // Already signed little-endian PCM (`sowt`).
        }
    }
}

fn split_aiff_group<F: Fn(CueSplitProgressEvent)>(
    group: &PlannedFileGroup,
    aiff: &AiffSourceInfo,
    ctx: &mut SplitExecCtx<'_, F>,
) -> AppResult<()> {
    let mut src = File::open(&group.audio_path).map_err(|e| {
        AppError::Io(format!(
            "无法读取源音频文件 '{}': {e}",
            group.audio_path.display()
        ))
    })?;

    let frame_bytes =
        (aiff.channels as u64).saturating_mul(aiff.encoding.bytes_per_sample() as u64);
    let out_spec = WavOutputSpec {
        sample_rate: aiff.sample_rate,
        channels: aiff.channels,
        bits_per_sample: aiff.bits_per_sample,
        valid_bits_per_sample: aiff.bits_per_sample,
        is_float: aiff.encoding.is_float(),
        channel_mask: 0,
        use_extensible: aiff.channels > 2,
    };

    let aligned_buf_len =
        ((COPY_BUFFER_BYTES as u64 / frame_bytes).max(1) * frame_bytes) as usize;
    let mut buf = vec![0u8; aligned_buf_len];

    let label = if aiff.is_aifc { "AIFC" } else { "AIFF" };

    for track in &group.tracks {
        if ctx.control.is_cancelled() {
            ctx.cancelled = true;
            return Ok(());
        }

        ctx.emit_progress(
            true,
            &track.title,
            0.0,
            false,
            format!(
                "正在无损转换 {label} 音轨 {:02}/{}：{}",
                track.global_index + 1,
                ctx.tracks_total,
                track.title
            ),
        );

        let start_frame = track.start_frame.min(aiff.total_frames);
        let end_frame = track.end_frame.min(aiff.total_frames).max(start_frame);
        let track_frames = end_frame.saturating_sub(start_frame);
        let mut remaining_bytes = track_frames.saturating_mul(frame_bytes);

        let src_offset = aiff
            .data_offset
            .saturating_add(start_frame.saturating_mul(frame_bytes));
        src.seek(SeekFrom::Start(src_offset))?;

        let final_path = ctx.resolve_safe_output_path(&track.output_filename);
        let mut writer = AtomicWavWriter::create(final_path, out_spec.clone(), Some(remaining_bytes))?;

        while remaining_bytes > 0 {
            if ctx.control.is_cancelled() {
                writer.abort();
                ctx.cancelled = true;
                return Ok(());
            }
            let to_read = (remaining_bytes as usize).min(buf.len());
            let mut got = 0usize;
            while got < to_read {
                match src.read(&mut buf[got..to_read]) {
                    Ok(0) => break,
                    Ok(n) => got += n,
                    Err(ref e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(e) => {
                        writer.abort();
                        return Err(AppError::from(e));
                    }
                }
            }
            if got == 0 {
                break;
            }
            let aligned_got = (got / (frame_bytes as usize)) * (frame_bytes as usize);
            if aligned_got == 0 {
                break;
            }
            convert_aiff_chunk_to_wav_le(&mut buf[..aligned_got], aiff.encoding);
            let chunk_frames = (aligned_got as u64) / frame_bytes;
            writer.write_pcm_bytes(&buf[..aligned_got], chunk_frames)?;
            remaining_bytes = remaining_bytes.saturating_sub(aligned_got as u64);
        }

        let (written_path, written_bytes) = writer.finalize(
            &track.title,
            &track.artist,
            ctx.album_title,
            track.track_no,
            track.disc_no,
        )?;

        ctx.files_written
            .push(written_path.to_string_lossy().into_owned());
        ctx.bytes_written = ctx.bytes_written.saturating_add(written_bytes);
        ctx.tracks_done = ctx.tracks_done.saturating_add(1);
        ctx.emit_progress(
            true,
            &track.title,
            0.0,
            false,
            format!("已完成 {:02}/{}：{}", ctx.tracks_done, ctx.tracks_total, track.output_filename),
        );
    }

    Ok(())
}

fn write_empty_flac_split_track<F: Fn(CueSplitProgressEvent)>(
    track: &PlannedTrack,
    out_spec: &WavOutputSpec,
    ctx: &mut SplitExecCtx<'_, F>,
) -> AppResult<()> {
    let final_path = ctx.resolve_safe_output_path(&track.output_filename);
    let writer = AtomicWavWriter::create(final_path, out_spec.clone(), Some(0))?;
    let (written_path, written_bytes) = writer.finalize(
        &track.title,
        &track.artist,
        ctx.album_title,
        track.track_no,
        track.disc_no,
    )?;
    ctx.files_written
        .push(written_path.to_string_lossy().into_owned());
    ctx.bytes_written = ctx.bytes_written.saturating_add(written_bytes);
    ctx.tracks_done = ctx.tracks_done.saturating_add(1);
    ctx.emit_progress(
        true,
        &track.title,
        0.0,
        false,
        format!(
            "已完成 {:02}/{}：{}",
            ctx.tracks_done, ctx.tracks_total, track.output_filename
        ),
    );
    Ok(())
}

fn split_flac_group<F: Fn(CueSplitProgressEvent)>(
    group: &PlannedFileGroup,
    flac: &FlacSourceInfo,
    ctx: &mut SplitExecCtx<'_, F>,
) -> AppResult<()> {
    let mut src = File::open(&group.audio_path).map_err(|e| {
        AppError::Io(format!(
            "无法读取源音频文件 '{}': {e}",
            group.audio_path.display()
        ))
    })?;
    src.seek(SeekFrom::Start(flac.audio_offset))?;

    let container_bytes_per_sample = ((flac.bits_per_sample + 7) / 8).clamp(1, 4) as usize;
    let container_bits = (container_bytes_per_sample * 8) as u16;
    let out_spec = WavOutputSpec {
        sample_rate: flac.sample_rate,
        channels: flac.channels,
        bits_per_sample: container_bits,
        valid_bits_per_sample: flac.bits_per_sample,
        is_float: false,
        channel_mask: 0,
        use_extensible: flac.channels > 2 || flac.bits_per_sample != container_bits,
    };

    let channels = flac.channels as usize;
    let frame_bytes = (channels * container_bytes_per_sample) as u64;
    let mut reader = FlacBitReader::new(src);
    let mut channel_bufs: Vec<Vec<i64>> = (0..channels).map(|_| Vec::with_capacity(4096)).collect();
    let mut pack_buf: Vec<u8> = Vec::with_capacity(4096 * channels * container_bytes_per_sample);

    let mut current_frame_pos: u64 = 0;
    let mut track_idx: usize = 0;
    let mut active_writer: Option<AtomicWavWriter> = None;
    let mut frames_since_progress_emit: u64 = 0;

    // Handle any leading zero-length tracks immediately so they never stall progress.
    while track_idx < group.tracks.len() {
        if ctx.control.is_cancelled() {
            ctx.cancelled = true;
            return Ok(());
        }
        let t = &group.tracks[track_idx];
        if !t.write_until_eof && t.end_frame <= t.start_frame {
            write_empty_flac_split_track(t, &out_spec, ctx)?;
            track_idx += 1;
        } else {
            break;
        }
    }

    while track_idx < group.tracks.len() {
        if ctx.control.is_cancelled() {
            if let Some(w) = active_writer.take() {
                w.abort();
            }
            ctx.cancelled = true;
            return Ok(());
        }

        let Some(block_size) = decode_next_flac_frame(&mut reader, flac, &mut channel_bufs)? else {
            break;
        };

        let frame_start = current_frame_pos;
        let frame_end = frame_start.saturating_add(block_size as u64);
        current_frame_pos = frame_end;
        frames_since_progress_emit = frames_since_progress_emit.saturating_add(block_size as u64);

        while track_idx < group.tracks.len() {
            let track = &group.tracks[track_idx];

            // Handle any mid-album zero-length track immediately before checking frame boundaries
            // so consecutive zero-length entries never stall or get dropped at frame/EOF edges.
            if !track.write_until_eof && track.end_frame <= track.start_frame && active_writer.is_none()
            {
                if ctx.control.is_cancelled() {
                    ctx.cancelled = true;
                    return Ok(());
                }
                write_empty_flac_split_track(track, &out_spec, ctx)?;
                track_idx += 1;
                frames_since_progress_emit = 0;
                continue;
            }

            // Entire decoded frame precedes this track's start boundary (e.g., HTOA pre-gap).
            if frame_end <= track.start_frame {
                break;
            }

            if active_writer.is_none() {
                ctx.emit_progress(
                    true,
                    &track.title,
                    0.0,
                    false,
                    format!(
                        "正在单遍解码 FLAC 音轨 {:02}/{}：{}",
                        track.global_index + 1,
                        ctx.tracks_total,
                        track.title
                    ),
                );
                let expected_bytes = if track.write_until_eof {
                    None
                } else {
                    Some(
                        track
                            .end_frame
                            .saturating_sub(track.start_frame)
                            .saturating_mul(frame_bytes),
                    )
                };
                let final_path = ctx.resolve_safe_output_path(&track.output_filename);
                active_writer = Some(AtomicWavWriter::create(
                    final_path,
                    out_spec.clone(),
                    expected_bytes,
                )?);
                frames_since_progress_emit = 0;
            }

            let slice_start = frame_start.max(track.start_frame);
            let slice_end = if track.write_until_eof {
                frame_end
            } else {
                frame_end.min(track.end_frame)
            };

            if slice_end > slice_start {
                let local_lo = (slice_start - frame_start) as usize;
                let local_hi = (slice_end - frame_start) as usize;
                pack_flac_samples_to_wav_le(
                    &channel_bufs,
                    channels,
                    local_lo,
                    local_hi,
                    flac.bits_per_sample,
                    container_bytes_per_sample,
                    &mut pack_buf,
                );
                if let Some(writer) = active_writer.as_mut() {
                    writer.write_pcm_bytes(&pack_buf, slice_end - slice_start)?;
                }
            }

            // Finish this track if we reached or crossed its exact end frame.
            if !track.write_until_eof && frame_end >= track.end_frame {
                if let Some(writer) = active_writer.take() {
                    let (written_path, written_bytes) = writer.finalize(
                        &track.title,
                        &track.artist,
                        ctx.album_title,
                        track.track_no,
                        track.disc_no,
                    )?;
                    ctx.files_written
                        .push(written_path.to_string_lossy().into_owned());
                    ctx.bytes_written = ctx.bytes_written.saturating_add(written_bytes);
                }
                ctx.tracks_done = ctx.tracks_done.saturating_add(1);
                ctx.emit_progress(
                    true,
                    &track.title,
                    0.0,
                    false,
                    format!(
                        "已完成 {:02}/{}：{}",
                        ctx.tracks_done, ctx.tracks_total, track.output_filename
                    ),
                );
                track_idx += 1;
                frames_since_progress_emit = 0;
                continue;
            }

            // Periodic intra-track progress update (~every 2 seconds of audio).
            let emit_threshold = (flac.sample_rate as u64).saturating_mul(2).max(8_192);
            if frames_since_progress_emit >= emit_threshold {
                frames_since_progress_emit = 0;
                let intra = if !track.write_until_eof && track.end_frame > track.start_frame {
                    let written_in_track = frame_end.saturating_sub(track.start_frame) as f64;
                    let total_in_track = (track.end_frame - track.start_frame) as f64;
                    (written_in_track / total_in_track).clamp(0.0, 0.99)
                } else {
                    0.5
                };
                ctx.emit_progress(
                    true,
                    &track.title,
                    intra,
                    false,
                    format!(
                        "正在无损解码 FLAC 音轨 {:02}/{}：{}",
                        track.global_index + 1,
                        ctx.tracks_total,
                        track.title
                    ),
                );
            }

            break;
        }

        // Stop cleanly once all declared STREAMINFO samples have been decoded and tracks finished.
        if flac.has_known_total_samples && current_frame_pos >= flac.total_samples {
            break;
        }
    }

    // Reject frame-boundary truncated FLAC streams when STREAMINFO declares total_samples so
    // truncated images (even with zero MD5) can never silently produce incomplete tracks.
    let expected_known_end: u64 = if flac.has_known_total_samples {
        group
            .tracks
            .iter()
            .map(|t| {
                if t.write_until_eof {
                    flac.total_samples
                } else {
                    t.end_frame
                }
            })
            .max()
            .unwrap_or(0)
            .min(flac.total_samples)
    } else {
        0
    };
    if !ctx.cancelled && flac.has_known_total_samples && current_frame_pos < expected_known_end {
        if let Some(writer) = active_writer.take() {
            writer.abort();
        }
        return Err(AppError::Parse(format!(
            "FLAC 音频流意外提前结束：已解码 {current_frame_pos} 采样帧，少于 STREAMINFO 声明的 {expected_known_end} 帧"
        )));
    }

    // Finalize the trailing active track on stream EOF (e.g., `write_until_eof`, exact EOF, or
    // truncated unknown-length stream) and advance `track_idx` past it.
    if let Some(writer) = active_writer.take() {
        if let Some(track) = group.tracks.get(track_idx) {
            let (written_path, written_bytes) = writer.finalize(
                &track.title,
                &track.artist,
                ctx.album_title,
                track.track_no,
                track.disc_no,
            )?;
            ctx.files_written
                .push(written_path.to_string_lossy().into_owned());
            ctx.bytes_written = ctx.bytes_written.saturating_add(written_bytes);
            ctx.tracks_done = ctx.tracks_done.saturating_add(1);
            ctx.emit_progress(
                true,
                &track.title,
                0.0,
                false,
                format!(
                    "已完成 {:02}/{}：{}",
                    ctx.tracks_done, ctx.tracks_total, track.output_filename
                ),
            );
            track_idx += 1;
        } else {
            writer.abort();
        }
    }

    // Finalize any remaining zero-length or post-EOF clamped tracks (matching WAV/AIFF splitters)
    // so truncated streams or trailing zero-length CUE entries never drop tracks or leave temp files.
    while track_idx < group.tracks.len() {
        if ctx.control.is_cancelled() {
            ctx.cancelled = true;
            return Ok(());
        }
        let track = &group.tracks[track_idx];
        write_empty_flac_split_track(track, &out_spec, ctx)?;
        track_idx += 1;
    }

    Ok(())
}

// ============================================================================
// Folder Cover Art Copy Helper (Read-Only Source)
// ============================================================================

fn copy_folder_cover_if_present(cue_dir: &Path, output_dir: &Path) {
    if paths_refer_to_same_file(cue_dir, output_dir) {
        return;
    }

    let Ok(entries) = fs::read_dir(cue_dir) else {
        return;
    };
    let dir_files: Vec<PathBuf> = entries
        .filter_map(|e| e.ok().map(|ent| ent.path()))
        .filter(|p| p.is_file())
        .collect();

    for candidate in COVER_CANDIDATE_NAMES {
        if let Some(src_cover) = dir_files.iter().find(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|name| name.eq_ignore_ascii_case(candidate))
        }) {
            if let Some(file_name) = src_cover.file_name() {
                let dst_cover = output_dir.join(file_name);
                if !dst_cover.exists() {
                    if let Err(err) = fs::copy(src_cover, &dst_cover) {
                        warn!(
                            "Failed to copy album cover '{}' -> '{}': {}",
                            src_cover.display(),
                            dst_cover.display(),
                            err
                        );
                    }
                }
            }
            return;
        }
    }
}

// ============================================================================
// Public Read-Only Lossless PCM Range Decoder (WAV / RF64 / AIFF / AIFC / FLAC)
// ============================================================================

fn lossless_spec_from_source(info: &SourceAudioInfo) -> AppResult<LosslessPcmSpec> {
    match &info.container {
        SourceContainer::Wav(wav) => Ok(LosslessPcmSpec {
            sample_rate: wav.sample_rate,
            channels: wav.channels,
            bits_per_sample: wav.bits_per_sample,
            is_float: wav.is_float,
            total_frames: wav.total_frames,
            streaminfo_md5: None,
        }),
        SourceContainer::Aiff(aiff) => Ok(LosslessPcmSpec {
            sample_rate: aiff.sample_rate,
            channels: aiff.channels,
            bits_per_sample: aiff.bits_per_sample,
            is_float: aiff.encoding.is_float(),
            total_frames: aiff.total_frames,
            streaminfo_md5: None,
        }),
        SourceContainer::Flac(flac) => Ok(LosslessPcmSpec {
            sample_rate: flac.sample_rate,
            channels: flac.channels,
            bits_per_sample: flac.bits_per_sample,
            is_float: false,
            total_frames: if flac.has_known_total_samples {
                flac.total_samples
            } else {
                info.total_frames
            },
            streaminfo_md5: flac.streaminfo_md5,
        }),
        SourceContainer::Unsupported(fmt) => Err(AppError::InvalidInput(format!(
            "暂不支持直接无损 PCM 解码 {fmt} 格式（当前支持 WAV / RF64 / AIFF / AIFC / FLAC）"
        ))),
    }
}

fn pack_flac_samples_to_canonical_le(
    channel_bufs: &[Vec<i64>],
    channels: usize,
    start_idx: usize,
    end_idx: usize,
    bytes_per_sample: usize,
    out: &mut Vec<u8>,
) {
    let frame_count = end_idx.saturating_sub(start_idx);
    out.clear();
    out.reserve(frame_count * channels * bytes_per_sample);

    match bytes_per_sample {
        1 => {
            for i in start_idx..end_idx {
                for ch_buf in channel_bufs.iter().take(channels) {
                    out.push((ch_buf[i] as i8) as u8);
                }
            }
        }
        2 => {
            for i in start_idx..end_idx {
                for ch_buf in channel_bufs.iter().take(channels) {
                    out.extend_from_slice(&(ch_buf[i] as i16).to_le_bytes());
                }
            }
        }
        3 => {
            for i in start_idx..end_idx {
                for ch_buf in channel_bufs.iter().take(channels) {
                    let bytes = (ch_buf[i] as i32).to_le_bytes();
                    out.extend_from_slice(&bytes[0..3]);
                }
            }
        }
        4 => {
            for i in start_idx..end_idx {
                for ch_buf in channel_bufs.iter().take(channels) {
                    out.extend_from_slice(&(ch_buf[i] as i32).to_le_bytes());
                }
            }
        }
        _ => {}
    }
}

/// Probe read-only lossless PCM stream specification for WAV / RF64, AIFF / AIFC, or FLAC.
pub fn probe_lossless_pcm_spec(path: &Path) -> AppResult<LosslessPcmSpec> {
    let info = probe_source_audio_info(path)?;
    lossless_spec_from_source(&info)
}

/// Stream little-endian PCM bytes (`channels * ((bits_per_sample + 7) / 8)` bytes/frame)
/// for frames `[start_frame, end_frame.unwrap_or(total_frames))`.
/// Emits chunks (e.g. up to 64 KiB) to `on_pcm_le_bytes`; stops early if callback returns `Ok(false)`.
/// Returns `(spec, frames_emitted)`.
pub fn stream_lossless_pcm_le_range<F>(
    path: &Path,
    start_frame: u64,
    end_frame: Option<u64>,
    mut on_pcm_le_bytes: F,
) -> AppResult<(LosslessPcmSpec, u64)>
where
    F: FnMut(&[u8]) -> AppResult<bool>,
{
    let info = probe_source_audio_info(path)?;
    let spec = lossless_spec_from_source(&info)?;

    match &info.container {
        SourceContainer::Wav(wav) => {
            let frame_bytes = wav.block_align as u64;
            if frame_bytes == 0 {
                return Err(AppError::Parse("WAV 帧字节对齐无效".to_string()));
            }
            let clamped_start = start_frame.min(wav.total_frames);
            let effective_end = end_frame.unwrap_or(wav.total_frames).min(wav.total_frames);
            if clamped_start >= effective_end {
                return Ok((spec, 0));
            }
            let requested_frames = effective_end.saturating_sub(clamped_start);
            let start_byte_rel = clamped_start
                .checked_mul(frame_bytes)
                .ok_or_else(|| AppError::Parse("WAV 起始偏移溢出".to_string()))?;
            let max_avail_bytes = wav.data_size.saturating_sub(start_byte_rel);
            let mut remaining_bytes = requested_frames
                .saturating_mul(frame_bytes)
                .min(max_avail_bytes);
            remaining_bytes -= remaining_bytes % frame_bytes;
            if remaining_bytes == 0 {
                return Ok((spec, 0));
            }

            let mut src = File::open(path).map_err(|e| {
                AppError::Io(format!("无法读取源音频文件 '{}': {e}", path.display()))
            })?;
            let src_offset = wav
                .data_offset
                .checked_add(start_byte_rel)
                .ok_or_else(|| AppError::Parse("WAV 音频偏移溢出".to_string()))?;
            src.seek(SeekFrom::Start(src_offset))?;

            let aligned_buf_len = ((PCM_STREAM_CHUNK_BYTES as u64 / frame_bytes)
                .max(1)
                .saturating_mul(frame_bytes)) as usize;
            let mut buf = vec![0u8; aligned_buf_len];
            let mut frames_emitted: u64 = 0;

            while remaining_bytes > 0 {
                let to_read = remaining_bytes.min(buf.len() as u64) as usize;
                let mut got = 0usize;
                while got < to_read {
                    match src.read(&mut buf[got..to_read]) {
                        Ok(0) => break,
                        Ok(n) => got += n,
                        Err(ref e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                        Err(e) => return Err(AppError::from(e)),
                    }
                }
                if got == 0 {
                    break;
                }
                let aligned_got = (got / (frame_bytes as usize)) * (frame_bytes as usize);
                if aligned_got == 0 {
                    break;
                }
                let chunk_frames = (aligned_got as u64) / frame_bytes;
                let keep_going = on_pcm_le_bytes(&buf[..aligned_got])?;
                frames_emitted = frames_emitted.saturating_add(chunk_frames);
                remaining_bytes = remaining_bytes.saturating_sub(aligned_got as u64);
                if !keep_going {
                    break;
                }
            }

            Ok((spec, frames_emitted))
        }
        SourceContainer::Aiff(aiff) => {
            let frame_bytes =
                (aiff.channels as u64).saturating_mul(aiff.encoding.bytes_per_sample() as u64);
            if frame_bytes == 0 {
                return Err(AppError::Parse("AIFF 帧字节对齐无效".to_string()));
            }
            let clamped_start = start_frame.min(aiff.total_frames);
            let effective_end = end_frame.unwrap_or(aiff.total_frames).min(aiff.total_frames);
            if clamped_start >= effective_end {
                return Ok((spec, 0));
            }
            let requested_frames = effective_end.saturating_sub(clamped_start);
            let start_byte_rel = clamped_start
                .checked_mul(frame_bytes)
                .ok_or_else(|| AppError::Parse("AIFF 起始偏移溢出".to_string()))?;
            let mut remaining_bytes = requested_frames
                .checked_mul(frame_bytes)
                .ok_or_else(|| AppError::Parse("AIFF 数据长度溢出".to_string()))?;
            if remaining_bytes == 0 {
                return Ok((spec, 0));
            }

            let mut src = File::open(path).map_err(|e| {
                AppError::Io(format!("无法读取源音频文件 '{}': {e}", path.display()))
            })?;
            let src_offset = aiff
                .data_offset
                .checked_add(start_byte_rel)
                .ok_or_else(|| AppError::Parse("AIFF 音频偏移溢出".to_string()))?;
            src.seek(SeekFrom::Start(src_offset))?;

            let aligned_buf_len = ((PCM_STREAM_CHUNK_BYTES as u64 / frame_bytes)
                .max(1)
                .saturating_mul(frame_bytes)) as usize;
            let mut buf = vec![0u8; aligned_buf_len];
            let mut frames_emitted: u64 = 0;

            while remaining_bytes > 0 {
                let to_read = remaining_bytes.min(buf.len() as u64) as usize;
                let mut got = 0usize;
                while got < to_read {
                    match src.read(&mut buf[got..to_read]) {
                        Ok(0) => break,
                        Ok(n) => got += n,
                        Err(ref e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                        Err(e) => return Err(AppError::from(e)),
                    }
                }
                if got == 0 {
                    break;
                }
                let aligned_got = (got / (frame_bytes as usize)) * (frame_bytes as usize);
                if aligned_got == 0 {
                    break;
                }
                convert_aiff_chunk_to_wav_le(&mut buf[..aligned_got], aiff.encoding);
                let chunk_frames = (aligned_got as u64) / frame_bytes;
                let keep_going = on_pcm_le_bytes(&buf[..aligned_got])?;
                frames_emitted = frames_emitted.saturating_add(chunk_frames);
                remaining_bytes = remaining_bytes.saturating_sub(aligned_got as u64);
                if !keep_going {
                    break;
                }
            }

            Ok((spec, frames_emitted))
        }
        SourceContainer::Flac(flac) => {
            let effective_end: u64 = match end_frame {
                Some(ef) if flac.has_known_total_samples => ef.min(flac.total_samples),
                Some(ef) => ef,
                None if flac.has_known_total_samples => flac.total_samples,
                None => u64::MAX,
            };
            if start_frame >= effective_end {
                return Ok((spec, 0));
            }

            let bytes_per_sample = ((flac.bits_per_sample + 7) / 8).clamp(1, 4) as usize;
            let channels = flac.channels as usize;
            let frame_bytes = channels.saturating_mul(bytes_per_sample);
            if frame_bytes == 0 {
                return Err(AppError::Parse("FLAC 帧字节对齐无效".to_string()));
            }
            let max_frames_per_chunk = (PCM_STREAM_CHUNK_BYTES / frame_bytes).max(1);

            let mut src = File::open(path).map_err(|e| {
                AppError::Io(format!("无法读取源音频文件 '{}': {e}", path.display()))
            })?;
            src.seek(SeekFrom::Start(flac.audio_offset))?;

            let mut reader = FlacBitReader::new(src);
            let mut channel_bufs: Vec<Vec<i64>> =
                (0..channels).map(|_| Vec::with_capacity(4096)).collect();
            let mut pack_buf: Vec<u8> = Vec::with_capacity(max_frames_per_chunk * frame_bytes);

            let mut current_frame: u64 = 0;
            let mut frames_emitted: u64 = 0;
            let mut stopped_by_callback = false;

            while current_frame < effective_end {
                let Some(block_size) =
                    decode_next_flac_frame(&mut reader, flac, &mut channel_bufs)?
                else {
                    break;
                };
                let frame_start = current_frame;
                let frame_end = frame_start.saturating_add(block_size as u64);
                current_frame = frame_end;

                if frame_end <= start_frame {
                    if flac.has_known_total_samples && current_frame >= flac.total_samples {
                        break;
                    }
                    continue;
                }

                let slice_start = frame_start.max(start_frame);
                let slice_end = frame_end.min(effective_end);
                if slice_end > slice_start {
                    let mut local_cursor = (slice_start - frame_start) as usize;
                    let local_limit = (slice_end - frame_start) as usize;
                    let mut stopped = false;

                    while local_cursor < local_limit {
                        let chunk_hi = (local_cursor + max_frames_per_chunk).min(local_limit);
                        pack_flac_samples_to_canonical_le(
                            &channel_bufs,
                            channels,
                            local_cursor,
                            chunk_hi,
                            bytes_per_sample,
                            &mut pack_buf,
                        );
                        let chunk_frames = (chunk_hi - local_cursor) as u64;
                        let keep_going = on_pcm_le_bytes(&pack_buf)?;
                        frames_emitted = frames_emitted.saturating_add(chunk_frames);
                        local_cursor = chunk_hi;
                        if !keep_going {
                            stopped = true;
                            break;
                        }
                    }

                    if stopped {
                        stopped_by_callback = true;
                        break;
                    }
                }

                if current_frame >= effective_end
                    || (flac.has_known_total_samples && current_frame >= flac.total_samples)
                {
                    break;
                }
            }

            if !stopped_by_callback
                && flac.has_known_total_samples
                && current_frame < effective_end
            {
                return Err(AppError::Parse(format!(
                    "FLAC 音频流意外提前结束：已解码 {current_frame} 采样帧，少于预期 {effective_end} 帧"
                )));
            }

            Ok((spec, frames_emitted))
        }
        SourceContainer::Unsupported(fmt) => Err(AppError::InvalidInput(format!(
            "暂不支持直接无损 PCM 解码 {fmt} 格式（当前支持 WAV / RF64 / AIFF / AIFC / FLAC）"
        ))),
    }
}

// ============================================================================
// Public Split Executor
// ============================================================================

/// Execute bit-exact lossless CUE splitting into individual `.wav` tracks.
///
/// - Source `.cue` and referenced audio images remain 100% read-only and untouched.
/// - Supports WAV / RF64, AIFF / AIFC, and RFC 9639 FLAC (single-pass sequential decoding).
/// - Writes each track atomically via `.wav.part` -> rename `.wav`, applies best-effort `lofty`
///   tags, copies folder cover art (`cover.jpg` / `folder.jpg`, etc.) if present, and checks
///   `control.is_cancelled()` cooperatively.
pub fn execute_cue_split<F>(
    cue_path: &Path,
    output_dir: Option<&Path>,
    control: &CueSplitControl,
    on_progress: F,
) -> AppResult<CueSplitResult>
where
    F: Fn(CueSplitProgressEvent),
{
    let plan = build_split_plan(cue_path)?;
    let cue_path_str = plan.cue_path.to_string_lossy().into_owned();
    let target_output_dir = output_dir
        .map(Path::to_path_buf)
        .unwrap_or_else(|| plan.default_output_dir.clone());
    let output_dir_str = target_output_dir.to_string_lossy().into_owned();

    // Validate every referenced source container is lossless-split-supported before creating files.
    for group in &plan.groups {
        if let SourceContainer::Unsupported(ref fmt) = group.source_info.container {
            return Err(AppError::InvalidInput(format!(
                "暂不支持直接无损分轨 {fmt} 格式镜像（当前支持 WAV / RF64 / AIFF / AIFC / FLAC）"
            )));
        }
    }

    if control.is_cancelled() {
        on_progress(CueSplitProgressEvent {
            running: false,
            cue_path: cue_path_str.clone(),
            current_track: String::new(),
            tracks_done: 0,
            tracks_total: plan.total_tracks,
            progress: 0.0,
            cancelled: true,
            message: "CUE 分轨已取消".to_string(),
        });
        return Ok(CueSplitResult {
            cue_path: cue_path_str,
            output_dir: output_dir_str,
            files_written: Vec::new(),
            tracks_split: 0,
            bytes_written: 0,
            imported_album_count: 0,
            cancelled: true,
        });
    }

    fs::create_dir_all(&target_output_dir).map_err(|e| {
        AppError::Io(format!(
            "无法创建 CUE 分轨输出目录 '{}': {e}",
            target_output_dir.display()
        ))
    })?;

    // Collect every source path so we can strictly guarantee none is ever overwritten.
    let mut protected_paths: Vec<PathBuf> = vec![plan.cue_path.clone()];
    for group in &plan.groups {
        protected_paths.push(group.audio_path.clone());
    }

    let mut ctx = SplitExecCtx {
        cue_path_str: &cue_path_str,
        album_title: &plan.album_title,
        output_dir: &target_output_dir,
        protected_paths: &protected_paths,
        tracks_total: plan.total_tracks,
        tracks_done: 0,
        files_written: Vec::with_capacity(plan.total_tracks as usize),
        bytes_written: 0,
        cancelled: false,
        control,
        on_progress: &on_progress,
    };

    ctx.emit_progress(
        true,
        "",
        0.0,
        false,
        format!("准备分轨（共 {} 首）", plan.total_tracks),
    );

    for group in &plan.groups {
        if ctx.control.is_cancelled() {
            ctx.cancelled = true;
            break;
        }
        match &group.source_info.container {
            SourceContainer::Wav(wav) => split_wav_group(group, wav, &mut ctx)?,
            SourceContainer::Aiff(aiff) => split_aiff_group(group, aiff, &mut ctx)?,
            SourceContainer::Flac(flac) => split_flac_group(group, flac, &mut ctx)?,
            SourceContainer::Unsupported(fmt) => {
                return Err(AppError::InvalidInput(format!(
                    "不支持的源格式: {fmt}"
                )));
            }
        }
        if ctx.cancelled {
            break;
        }
    }

    if ctx.cancelled {
        ctx.emit_progress(
            false,
            "",
            0.0,
            true,
            format!(
                "分轨已中止（已完成 {}/{} 首，源盘未改动）",
                ctx.tracks_done, ctx.tracks_total
            ),
        );
        let files_written = ctx.files_written;
        let tracks_split = ctx.tracks_done;
        let bytes_written = ctx.bytes_written;
        return Ok(CueSplitResult {
            cue_path: cue_path_str,
            output_dir: output_dir_str,
            files_written,
            tracks_split,
            bytes_written,
            imported_album_count: 0,
            cancelled: true,
        });
    }

    if let Some(cue_dir) = plan.cue_path.parent() {
        copy_folder_cover_if_present(cue_dir, &target_output_dir);
    }

    ctx.emit_progress(
        false,
        "",
        0.0,
        false,
        format!("无损分轨完成：共生成 {} 首 WAV 曲目", ctx.tracks_done),
    );

    let files_written = ctx.files_written;
    let tracks_split = ctx.tracks_done;
    let bytes_written = ctx.bytes_written;

    Ok(CueSplitResult {
        cue_path: cue_path_str,
        output_dir: output_dir_str,
        files_written,
        tracks_split,
        bytes_written,
        imported_album_count: 0,
        cancelled: false,
    })
}

// ============================================================================
// Unit Tests
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use tempfile::TempDir;

    fn extract_wav_data_chunk(path: &Path) -> Vec<u8> {
        let bytes = fs::read(path).expect("read output wav");
        assert!(bytes.len() >= 44);
        assert_eq!(&bytes[0..4], b"RIFF");
        assert_eq!(&bytes[8..12], b"WAVE");
        let mut pos = 12usize;
        while pos + 8 <= bytes.len() {
            let id = &bytes[pos..pos + 4];
            let sz = u32::from_le_bytes([
                bytes[pos + 4],
                bytes[pos + 5],
                bytes[pos + 6],
                bytes[pos + 7],
            ]) as usize;
            let start = pos + 8;
            let end = start + sz;
            if id == b"data" {
                return bytes[start..end].to_vec();
            }
            pos = end + (sz & 1);
        }
        panic!("WAV missing data chunk");
    }

    fn encode_ieee_extended_80_positive(val: f64) -> [u8; 10] {
        assert!(val > 0.0 && val.is_finite());
        let mut exp: i32 = 16_383;
        let mut norm = val;
        while norm >= 2.0 {
            norm /= 2.0;
            exp += 1;
        }
        while norm < 1.0 {
            norm *= 2.0;
            exp -= 1;
        }
        let mantissa = (norm * 2.0_f64.powi(63)).round() as u64;
        let mut out = [0u8; 10];
        let exp_u16 = (exp as u16) & 0x7FFF;
        out[0..2].copy_from_slice(&exp_u16.to_be_bytes());
        out[2..10].copy_from_slice(&mantissa.to_be_bytes());
        out
    }

    struct TestFlacBitWriter {
        bytes: Vec<u8>,
        cur_byte: u8,
        bits_used: u8,
    }

    impl TestFlacBitWriter {
        fn new() -> Self {
            Self {
                bytes: Vec::new(),
                cur_byte: 0,
                bits_used: 0,
            }
        }

        fn write_bits(&mut self, val: u64, n: u32) {
            for shift in (0..n).rev() {
                let bit = ((val >> shift) & 1) as u8;
                self.cur_byte = (self.cur_byte << 1) | bit;
                self.bits_used += 1;
                if self.bits_used == 8 {
                    self.bytes.push(self.cur_byte);
                    self.cur_byte = 0;
                    self.bits_used = 0;
                }
            }
        }

        fn write_signed_bits(&mut self, val: i64, n: u32) {
            let mask = if n >= 64 {
                u64::MAX
            } else {
                (1u64 << n) - 1
            };
            self.write_bits((val as u64) & mask, n);
        }

        fn write_unary_zeros(&mut self, zeros: u32) {
            for _ in 0..zeros {
                self.write_bits(0, 1);
            }
            self.write_bits(1, 1);
        }

        fn align_zero(&mut self) {
            if self.bits_used > 0 {
                let rem = 8 - self.bits_used;
                self.cur_byte <<= rem;
                self.bytes.push(self.cur_byte);
                self.cur_byte = 0;
                self.bits_used = 0;
            }
        }

        fn crc8(data: &[u8]) -> u8 {
            let mut crc = 0u8;
            for &b in data {
                crc = FLAC_CRC8_TABLE[(crc ^ b) as usize];
            }
            crc
        }

        fn crc16(data: &[u8]) -> u16 {
            let mut crc = 0u16;
            for &b in data {
                crc = (crc << 8) ^ FLAC_CRC16_TABLE[((crc >> 8) as u8 ^ b) as usize];
            }
            crc
        }

        fn write_rice_residual(&mut self, residual: i64, k: u32) {
            let folded: u64 = if residual >= 0 {
                (residual as u64) << 1
            } else {
                (((-residual) as u64) << 1) - 1
            };
            let q = (folded >> k) as u32;
            let r = folded & ((1u64 << k) - 1);
            self.write_unary_zeros(q);
            if k > 0 {
                self.write_bits(r, k);
            }
        }
    }

    fn build_flac_streaminfo_block(
        sample_rate: u32,
        channels: u16,
        bps: u16,
        block_size: u16,
        total_samples: u64,
    ) -> Vec<u8> {
        let mut out = Vec::with_capacity(42);
        out.extend_from_slice(b"fLaC");
        out.push(0x80); // last metadata block + type 0 (STREAMINFO)
        out.extend_from_slice(&[0x00, 0x00, 34]);
        out.extend_from_slice(&block_size.to_be_bytes()); // min_block_size
        out.extend_from_slice(&block_size.to_be_bytes()); // max_block_size
        out.extend_from_slice(&[0u8; 6]); // min/max frame size unknown
        let packed: u64 = ((sample_rate as u64 & 0xF_FFFF) << 44)
            | ((((channels - 1) as u64) & 0x7) << 41)
            | ((((bps - 1) as u64) & 0x1F) << 36)
            | (total_samples & 0xF_FFFF_FFFF);
        out.extend_from_slice(&packed.to_be_bytes());
        out.extend_from_slice(&[0u8; 16]); // MD5
        out
    }

    #[test]
    fn test_align_cue_frame_index_redbook_and_hires() {
        // 44.1 kHz strictly snaps to 588-sample CD-DA sectors
        assert_eq!(align_cue_frame_index(0.0, 44_100), (0, true));
        assert_eq!(align_cue_frame_index(1.0 / 75.0, 44_100), (588, true));
        assert_eq!(align_cue_frame_index(1.0, 44_100), (44_100, true));
        let (f_3m12s37f, aligned) = align_cue_frame_index(192.0 + 37.0 / 75.0, 44_100);
        assert_eq!(f_3m12s37f, (192 * 75 + 37) * 588);
        assert_eq!(f_3m12s37f % 588, 0);
        assert!(aligned);

        // Hi-Res sample rates divisible by 75
        assert_eq!(align_cue_frame_index(1.5, 96_000), (144_000, true));
        assert_eq!(align_cue_frame_index(2.0, 192_000), (384_000, true));
        assert_eq!(align_cue_frame_index(1.0 / 75.0, 88_200), (1_176, true));

        // Rate not divisible by 75
        assert_eq!(align_cue_frame_index(1.0, 32_000), (32_000, false));

        // Edge cases
        assert_eq!(align_cue_frame_index(-5.0, 44_100), (0, true));
        assert_eq!(align_cue_frame_index(f64::NAN, 96_000), (0, true));
        assert_eq!(align_cue_frame_index(10.0, 0), (0, false));
    }

    #[test]
    fn test_wav_24bit_96khz_split_bit_exact_with_tags_and_cover() {
        let tmp = TempDir::new().expect("tempdir");
        let wav_path = tmp.path().join("MasterImage.wav");
        let cue_path = tmp.path().join("MasterImage.cue");
        let cover_path = tmp.path().join("cover.jpg");

        // 2 seconds @ 96 kHz stereo 24-bit = 192_000 frames, 6 bytes/frame
        let sr = 96_000u32;
        let total_frames = 192_000u64;
        let mut pcm = Vec::with_capacity((total_frames * 6) as usize);
        for f in 0..total_frames {
            let l: i32 = (((f as i64 * 137) % 8_000_000) - 4_000_000) as i32;
            let r: i32 = -l;
            pcm.extend_from_slice(&l.to_le_bytes()[0..3]);
            pcm.extend_from_slice(&r.to_le_bytes()[0..3]);
        }

        let spec = WavOutputSpec {
            sample_rate: sr,
            channels: 2,
            bits_per_sample: 24,
            valid_bits_per_sample: 24,
            is_float: false,
            channel_mask: 0,
            use_extensible: false,
        };
        let mut wav_bytes = spec.build_header(pcm.len() as u64, total_frames, false);
        wav_bytes.extend_from_slice(&pcm);
        fs::write(&wav_path, &wav_bytes).expect("write wav");
        let orig_wav_snapshot = wav_bytes.clone();

        let cue_text = r#"PERFORMER "Reference Artist"
TITLE "HiRes Master: Vol. 1"
FILE "MasterImage.wav" WAVE
  TRACK 01 AUDIO
    TITLE "Opening Movement"
    INDEX 01 00:00:00
  TRACK 02 AUDIO
    TITLE "Second / Finale"
    INDEX 00 00:00:60
    INDEX 01 00:01:00
"#;
        fs::write(&cue_path, cue_text).expect("write cue");
        fs::write(&cover_path, [0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10]).expect("write cover");

        let preview = preview_cue_split(&cue_path).expect("preview");
        assert_eq!(preview.source_format, "WAV");
        assert_eq!(preview.sample_rate, 96_000);
        assert_eq!(preview.bit_depth, 24);
        assert_eq!(preview.channels, 2);
        assert_eq!(preview.tracks.len(), 2);
        assert_eq!(preview.tracks[0].end_secs, preview.tracks[1].start_secs);
        assert_eq!(preview.tracks[0].output_filename, "01 - Opening Movement.wav");
        assert_eq!(preview.tracks[1].output_filename, "02 - Second _ Finale.wav");
        assert!(preview.default_output_dir.ends_with("[Split WAV]"));

        let control = CueSplitControl::new();
        let events = Mutex::new(Vec::<CueSplitProgressEvent>::new());
        let res = execute_cue_split(&cue_path, None, &control, |ev| {
            events.lock().unwrap().push(ev);
        })
        .expect("execute split");

        assert!(!res.cancelled);
        assert_eq!(res.tracks_split, 2);
        assert_eq!(res.files_written.len(), 2);
        assert_eq!(res.imported_album_count, 0);

        // Verify source files are 100% untouched
        assert_eq!(fs::read(&wav_path).unwrap(), orig_wav_snapshot);
        assert_eq!(fs::read_to_string(&cue_path).unwrap(), cue_text);

        // Verify zero gap/overlap & 100% bit-exact PCM concatenation
        let p0 = PathBuf::from(&res.files_written[0]);
        let p1 = PathBuf::from(&res.files_written[1]);
        let d0 = extract_wav_data_chunk(&p0);
        let d1 = extract_wav_data_chunk(&p1);
        assert_eq!(d0.len(), 96_000 * 6);
        assert_eq!(d1.len(), 96_000 * 6);
        let mut combined = Vec::with_capacity(d0.len() + d1.len());
        combined.extend_from_slice(&d0);
        combined.extend_from_slice(&d1);
        assert_eq!(combined, pcm);

        // Verify lofty tags were written cleanly
        let tagged0 = Probe::open(&p0)
            .unwrap()
            .guess_file_type()
            .unwrap()
            .read()
            .unwrap();
        let tag0 = tagged0.primary_tag().expect("primary tag on wav");
        assert_eq!(tag0.title().as_deref(), Some("Opening Movement"));
        assert_eq!(tag0.artist().as_deref(), Some("Reference Artist"));
        assert_eq!(tag0.album().as_deref(), Some("HiRes Master: Vol. 1"));
        assert_eq!(tag0.track(), Some(1));

        // Verify cover art was copied and no .part files remain
        let out_dir = PathBuf::from(&res.output_dir);
        assert!(out_dir.join("cover.jpg").is_file());
        let has_part = fs::read_dir(&out_dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .any(|e| e.file_name().to_string_lossy().ends_with(".part"));
        assert!(!has_part);

        let evs = events.lock().unwrap();
        assert!(evs.last().is_some_and(|e| !e.running && !e.cancelled));
    }

    #[test]
    fn test_aiff_big_endian_split_bit_exact() {
        let tmp = TempDir::new().expect("tempdir");
        let aiff_path = tmp.path().join("CDImage.aiff");
        let cue_path = tmp.path().join("CDImage.cue");

        // 20 CD frames = 20 * 588 = 11_760 frames @ 44.1 kHz 16-bit stereo BE
        let total_frames = 11_760u32;
        let mut be_pcm = Vec::with_capacity((total_frames as usize) * 4);
        let mut expected_le = Vec::with_capacity((total_frames as usize) * 4);
        for i in 0..total_frames {
            let l = ((i as i32 * 31) % 30_000 - 15_000) as i16;
            let r = ((i as i32 * 53) % 30_000 - 15_000) as i16;
            be_pcm.extend_from_slice(&l.to_be_bytes());
            be_pcm.extend_from_slice(&r.to_be_bytes());
            expected_le.extend_from_slice(&l.to_le_bytes());
            expected_le.extend_from_slice(&r.to_le_bytes());
        }

        let ssnd_size = 8u32 + be_pcm.len() as u32;
        let form_size = 4u32 + (8 + 18) + (8 + ssnd_size);
        let mut aiff = Vec::with_capacity((8 + form_size) as usize);
        aiff.extend_from_slice(b"FORM");
        aiff.extend_from_slice(&form_size.to_be_bytes());
        aiff.extend_from_slice(b"AIFF");
        aiff.extend_from_slice(b"COMM");
        aiff.extend_from_slice(&18u32.to_be_bytes());
        aiff.extend_from_slice(&2u16.to_be_bytes()); // channels
        aiff.extend_from_slice(&total_frames.to_be_bytes());
        aiff.extend_from_slice(&16u16.to_be_bytes()); // bits
        aiff.extend_from_slice(&encode_ieee_extended_80_positive(44_100.0));
        aiff.extend_from_slice(b"SSND");
        aiff.extend_from_slice(&ssnd_size.to_be_bytes());
        aiff.extend_from_slice(&0u32.to_be_bytes()); // offset
        aiff.extend_from_slice(&0u32.to_be_bytes()); // blockSize
        aiff.extend_from_slice(&be_pcm);
        fs::write(&aiff_path, &aiff).expect("write aiff");

        let cue_text = r#"PERFORMER "CD Artist"
TITLE "Red Book AIFF"
FILE "CDImage.aiff" AIFF
  TRACK 01 AUDIO
    TITLE "Part One"
    INDEX 01 00:00:00
  TRACK 02 AUDIO
    TITLE "Part Two"
    INDEX 01 00:00:08
"#;
        fs::write(&cue_path, cue_text).expect("write cue");

        let control = CueSplitControl::new();
        let res = execute_cue_split(&cue_path, None, &control, |_| {}).expect("split aiff");
        assert_eq!(res.tracks_split, 2);

        let d0 = extract_wav_data_chunk(Path::new(&res.files_written[0]));
        let d1 = extract_wav_data_chunk(Path::new(&res.files_written[1]));
        assert_eq!(d0.len(), (8 * 588) * 4);
        assert_eq!(d1.len(), (12 * 588) * 4);
        let mut combined = Vec::with_capacity(d0.len() + d1.len());
        combined.extend_from_slice(&d0);
        combined.extend_from_slice(&d1);
        assert_eq!(combined, expected_le);
    }

    #[test]
    fn test_flac_rfc9639_decoder_subframes_and_stereo_decorrelation() {
        // Synthesize a valid 4-frame stereo 16-bit 44.1 kHz FLAC stream (total 64 frames = 4 * 16)
        // exercising Constant, Verbatim, Fixed (order 1 & 2, Rice & Rice2 & escaped), LPC (order 2,
        // wasted bits), and all 4 channel assignments (Independent, Left-Side, Side-Right, Mid-Side).
        let mut flac_bytes = build_flac_streaminfo_block(44_100, 2, 16, 16, 64);
        let mut expected_left = Vec::<i16>::with_capacity(64);
        let mut expected_right = Vec::<i16>::with_capacity(64);

        // --- Frame 0 (Independent ch_assign=1, bs=16 via code 6): Constant + Verbatim ---
        {
            let mut bw = TestFlacBitWriter::new();
            bw.write_bits(0xFFF8, 16); // fixed blocksize sync
            bw.write_bits(0x69, 8); // bs_code=6 (8-bit bs-1), sr_code=9 (44100)
            bw.write_bits((1 << 4) | (4 << 1), 8); // ch_assign=1 (2ch indep), ss_code=4 (16-bit)
            bw.write_bits(0, 8); // frame 0
            bw.write_bits(15, 8); // block_size - 1 = 15 (16 samples)
            let crc8 = TestFlacBitWriter::crc8(&bw.bytes);
            bw.write_bits(crc8 as u64, 8);

            // Ch0: CONSTANT = 1234
            bw.write_bits(0, 1);
            bw.write_bits(0, 6);
            bw.write_bits(0, 1); // no wasted bits
            bw.write_signed_bits(1234, 16);
            for _ in 0..16 {
                expected_left.push(1234);
            }

            // Ch1: VERBATIM (16 samples)
            bw.write_bits(0, 1);
            bw.write_bits(1, 6);
            bw.write_bits(0, 1);
            for i in 0..16i16 {
                let s = -500 + i * 77;
                bw.write_signed_bits(s as i64, 16);
                expected_right.push(s);
            }

            bw.align_zero();
            let crc16 = TestFlacBitWriter::crc16(&bw.bytes);
            bw.write_bits(crc16 as u64, 16);
            flac_bytes.extend_from_slice(&bw.bytes);
        }

        // --- Frame 1 (Mid-Side ch_assign=10, bs=16): FIXED order 1 (RICE) + FIXED order 2 (RICE2) ---
        {
            let mut mid_vals = [0i64; 16];
            let mut side_vals = [0i64; 16];
            for i in 0..16 {
                let l = (1000 + (i as i32) * 19 - if i % 2 == 0 { 3 } else { 0 }) as i16;
                let r = (-2000 + (i as i32) * 11) as i16;
                let li = l as i64;
                let ri = r as i64;
                side_vals[i] = li - ri;
                mid_vals[i] = (li + ri) >> 1;
                expected_left.push(l);
                expected_right.push(r);
            }

            let mut bw = TestFlacBitWriter::new();
            bw.write_bits(0xFFF8, 16);
            bw.write_bits(0x69, 8);
            bw.write_bits((10 << 4) | (4 << 1), 8); // Mid-Side (ch0=Mid 16b, ch1=Side 17b)
            bw.write_bits(1, 8); // frame 1
            bw.write_bits(15, 8);
            let crc8 = TestFlacBitWriter::crc8(&bw.bytes);
            bw.write_bits(crc8 as u64, 8);

            // Subframe 0 (Mid, 16-bit): FIXED order 1, RICE k=4
            bw.write_bits(0, 1);
            bw.write_bits(8 + 1, 6);
            bw.write_bits(0, 1);
            bw.write_signed_bits(mid_vals[0], 16);
            bw.write_bits(0, 2); // RICE
            bw.write_bits(0, 4); // partition_order = 0
            bw.write_bits(4, 4); // k = 4
            for i in 1..16 {
                let res = mid_vals[i] - mid_vals[i - 1];
                bw.write_rice_residual(res, 4);
            }

            // Subframe 1 (Side, 17-bit!): FIXED order 2, RICE2 k=5
            bw.write_bits(0, 1);
            bw.write_bits(8 + 2, 6);
            bw.write_bits(0, 1);
            bw.write_signed_bits(side_vals[0], 17);
            bw.write_signed_bits(side_vals[1], 17);
            bw.write_bits(1, 2); // RICE2
            bw.write_bits(0, 4); // partition_order = 0
            bw.write_bits(5, 5); // k = 5
            for i in 2..16 {
                let pred = 2 * side_vals[i - 1] - side_vals[i - 2];
                bw.write_rice_residual(side_vals[i] - pred, 5);
            }

            bw.align_zero();
            let crc16 = TestFlacBitWriter::crc16(&bw.bytes);
            bw.write_bits(crc16 as u64, 16);
            flac_bytes.extend_from_slice(&bw.bytes);
        }

        // --- Frame 2 (Left-Side ch_assign=8, bs=16): LPC order 2 + wasted_bits=1 + escaped partition ---
        {
            let mut l_vals = [0i16; 16];
            let mut side_vals = [0i64; 16];
            for i in 0..16 {
                // Even values on Left so wasted_bits=1 is exact!
                let l = (((i as i32) * 20 - 300) * 2) as i16;
                let r = ((i as i32) * 15 - 100) as i16;
                l_vals[i] = l;
                side_vals[i] = (l as i64) - (r as i64);
                expected_left.push(l);
                expected_right.push(r);
            }

            let mut bw = TestFlacBitWriter::new();
            bw.write_bits(0xFFF8, 16);
            bw.write_bits(0x69, 8);
            bw.write_bits((8 << 4) | (4 << 1), 8); // Left-Side (ch0=Left 16b, ch1=Side 17b)
            bw.write_bits(2, 8); // frame 2
            bw.write_bits(15, 8);
            let crc8 = TestFlacBitWriter::crc8(&bw.bytes);
            bw.write_bits(crc8 as u64, 8);

            // Subframe 0 (Left, 16-bit, wasted_bits=1 => eff_bps=15): LPC order 2
            // Coeffs [3, -1] with shift=1 => pred = (3*s[i-1] - s[i-2]) >> 1
            let shifted_l: Vec<i64> = l_vals.iter().map(|&v| (v as i64) >> 1).collect();
            bw.write_bits(0, 1);
            bw.write_bits(31 + 2, 6); // LPC order 2
            bw.write_bits(1, 1); // has_wasted_bits = 1
            bw.write_unary_zeros(0); // wasted_bits = 0 + 1 = 1
            bw.write_signed_bits(shifted_l[0], 15);
            bw.write_signed_bits(shifted_l[1], 15);
            bw.write_bits(3, 4); // qlp_precision = 3 + 1 = 4 bits
            bw.write_signed_bits(1, 5); // qlp_shift = 1
            bw.write_signed_bits(3, 4); // coeff[0] = 3
            bw.write_signed_bits(-1, 4); // coeff[1] = -1
            bw.write_bits(0, 2); // RICE
            bw.write_bits(0, 4); // partition_order = 0
            bw.write_bits(6, 4); // k = 6
            for i in 2..16 {
                let pred = (3 * shifted_l[i - 1] - shifted_l[i - 2]) >> 1;
                bw.write_rice_residual(shifted_l[i] - pred, 6);
            }

            // Subframe 1 (Side, 17-bit): FIXED order 0 with RICE escaped partition (esc_bps=17)
            bw.write_bits(0, 1);
            bw.write_bits(8, 6); // FIXED order 0
            bw.write_bits(0, 1);
            bw.write_bits(0, 2); // RICE
            bw.write_bits(0, 4); // partition_order = 0
            bw.write_bits(15, 4); // escape code
            bw.write_bits(17, 5); // esc_bps = 17
            for &sv in &side_vals {
                bw.write_signed_bits(sv, 17);
            }

            bw.align_zero();
            let crc16 = TestFlacBitWriter::crc16(&bw.bytes);
            bw.write_bits(crc16 as u64, 16);
            flac_bytes.extend_from_slice(&bw.bytes);
        }

        // --- Frame 3 (Side-Right ch_assign=9, bs=16): Verbatim Side (17b) + Constant Right (16b) ---
        {
            let mut bw = TestFlacBitWriter::new();
            bw.write_bits(0xFFF8, 16);
            bw.write_bits(0x69, 8);
            bw.write_bits((9 << 4) | (4 << 1), 8); // Side-Right (ch0=Side 17b, ch1=Right 16b)
            bw.write_bits(3, 8); // frame 3
            bw.write_bits(15, 8);
            let crc8 = TestFlacBitWriter::crc8(&bw.bytes);
            bw.write_bits(crc8 as u64, 8);

            // Ch0: Side (17-bit) Verbatim with side > 32767 to prove `bps + 1` signed decoding
            bw.write_bits(0, 1);
            bw.write_bits(1, 6);
            bw.write_bits(0, 1);
            let right_const: i16 = -12_000;
            for i in 0..16i16 {
                let l: i16 = 25_000 + i * 50;
                let side: i64 = (l as i64) - (right_const as i64); // 37_000..37_750 (> i16::MAX)
                bw.write_signed_bits(side, 17);
                expected_left.push(l);
                expected_right.push(right_const);
            }

            // Ch1: Right (16-bit) Constant
            bw.write_bits(0, 1);
            bw.write_bits(0, 6);
            bw.write_bits(0, 1);
            bw.write_signed_bits(right_const as i64, 16);

            bw.align_zero();
            let crc16 = TestFlacBitWriter::crc16(&bw.bytes);
            bw.write_bits(crc16 as u64, 16);
            flac_bytes.extend_from_slice(&bw.bytes);
        }

        // Decode through `execute_cue_split` into WAV and verify 100% bit-exact output!
        let tmp = TempDir::new().expect("tempdir");
        let flac_path = tmp.path().join("Suite.flac");
        let cue_path = tmp.path().join("Suite.cue");
        fs::write(&flac_path, &flac_bytes).expect("write flac");

        let cue_text = r#"PERFORMER "FLAC Spec"
TITLE "RFC 9639 Suite"
FILE "Suite.flac" WAVE
  TRACK 01 AUDIO
    TITLE "All Subframes"
    INDEX 01 00:00:00
"#;
        fs::write(&cue_path, cue_text).expect("write cue");

        let control = CueSplitControl::new();
        let res = execute_cue_split(&cue_path, None, &control, |_| {}).expect("split flac");
        assert_eq!(res.tracks_split, 1);

        let wav_pcm = extract_wav_data_chunk(Path::new(&res.files_written[0]));
        let mut expected_pcm = Vec::with_capacity(64 * 4);
        for i in 0..64 {
            expected_pcm.extend_from_slice(&expected_left[i].to_le_bytes());
            expected_pcm.extend_from_slice(&expected_right[i].to_le_bytes());
        }
        assert_eq!(wav_pcm, expected_pcm);
    }

    #[test]
    fn test_flac_mid_frame_sector_aligned_multi_track_split() {
        // 3 FLAC frames of 512 samples each (`bs_code = 9`) = 1536 samples @ 44.1 kHz stereo 16-bit.
        // CUE boundaries at `00:00:00` (0), `00:00:01` (588, mid-frame 1), `00:00:02` (1176, mid-frame 2).
        let total_samples = 1536usize;
        let mut flac_bytes = build_flac_streaminfo_block(44_100, 2, 16, 512, total_samples as u64);
        let mut expected_pcm = Vec::with_capacity(total_samples * 4);

        for frame_no in 0..3u64 {
            let mut bw = TestFlacBitWriter::new();
            bw.write_bits(0xFFF8, 16);
            bw.write_bits((9 << 4) | 9, 8); // bs_code=9 (512 samples), sr_code=9 (44100 Hz)
            bw.write_bits((10 << 4) | (4 << 1), 8); // Mid-Side stereo, 16-bit
            bw.write_bits(frame_no, 8);
            let crc8 = TestFlacBitWriter::crc8(&bw.bytes);
            bw.write_bits(crc8 as u64, 8);

            let mut mid_vals = Vec::with_capacity(512);
            let mut side_vals = Vec::with_capacity(512);
            for i in 0..512usize {
                let idx = (frame_no as usize) * 512 + i;
                let l = (((idx as i32) * 17) % 24_000 - 12_000) as i16;
                let r = (((idx as i32) * 29) % 24_000 - 12_000) as i16;
                expected_pcm.extend_from_slice(&l.to_le_bytes());
                expected_pcm.extend_from_slice(&r.to_le_bytes());
                let li = l as i64;
                let ri = r as i64;
                side_vals.push(li - ri);
                mid_vals.push((li + ri) >> 1);
            }

            // Subframe 0 (Mid, 16-bit): Verbatim
            bw.write_bits(0, 1);
            bw.write_bits(1, 6);
            bw.write_bits(0, 1);
            for &m in &mid_vals {
                bw.write_signed_bits(m, 16);
            }

            // Subframe 1 (Side, 17-bit): Verbatim
            bw.write_bits(0, 1);
            bw.write_bits(1, 6);
            bw.write_bits(0, 1);
            for &s in &side_vals {
                bw.write_signed_bits(s, 17);
            }

            bw.align_zero();
            let crc16 = TestFlacBitWriter::crc16(&bw.bytes);
            bw.write_bits(crc16 as u64, 16);
            flac_bytes.extend_from_slice(&bw.bytes);
        }

        let tmp = TempDir::new().expect("tempdir");
        let flac_path = tmp.path().join("MidFrame.flac");
        let cue_path = tmp.path().join("MidFrame.cue");
        fs::write(&flac_path, &flac_bytes).expect("write flac");

        let cue_text = r#"PERFORMER "Sector Test"
TITLE "Mid-Frame FLAC"
FILE "MidFrame.flac" WAVE
  TRACK 01 AUDIO
    TITLE "Track A"
    INDEX 01 00:00:00
  TRACK 02 AUDIO
    TITLE "Track B"
    INDEX 01 00:00:01
  TRACK 03 AUDIO
    TITLE "Track C"
    INDEX 01 00:00:02
"#;
        fs::write(&cue_path, cue_text).expect("write cue");

        let control = CueSplitControl::new();
        let res = execute_cue_split(&cue_path, None, &control, |_| {}).expect("split flac");
        assert_eq!(res.tracks_split, 3);

        let d0 = extract_wav_data_chunk(Path::new(&res.files_written[0]));
        let d1 = extract_wav_data_chunk(Path::new(&res.files_written[1]));
        let d2 = extract_wav_data_chunk(Path::new(&res.files_written[2]));
        assert_eq!(d0.len(), 588 * 4);
        assert_eq!(d1.len(), 588 * 4);
        assert_eq!(d2.len(), (1536 - 1176) * 4);

        let mut combined = Vec::with_capacity(d0.len() + d1.len() + d2.len());
        combined.extend_from_slice(&d0);
        combined.extend_from_slice(&d1);
        combined.extend_from_slice(&d2);
        assert_eq!(combined, expected_pcm);
    }

    #[test]
    fn test_cue_split_cancellation_leaves_no_part_files() {
        let tmp = TempDir::new().expect("tempdir");
        let wav_path = tmp.path().join("CancelTest.wav");
        let cue_path = tmp.path().join("CancelTest.cue");

        let spec = WavOutputSpec {
            sample_rate: 44_100,
            channels: 2,
            bits_per_sample: 16,
            valid_bits_per_sample: 16,
            is_float: false,
            channel_mask: 0,
            use_extensible: false,
        };
        let mut wav = spec.build_header(588 * 4, 588, false);
        wav.resize(wav.len() + 588 * 4, 0u8);
        fs::write(&wav_path, &wav).expect("write wav");

        let cue_text = r#"TITLE "Cancel Test"
FILE "CancelTest.wav" WAVE
  TRACK 01 AUDIO
    TITLE "Track 1"
    INDEX 01 00:00:00
"#;
        fs::write(&cue_path, cue_text).expect("write cue");

        let control = CueSplitControl::new();
        control.cancel();
        assert!(control.is_cancelled());

        let out_dir = tmp.path().join("CustomOut");
        let res = execute_cue_split(&cue_path, Some(&out_dir), &control, |_| {})
            .expect("cancelled split");
        assert!(res.cancelled);
        assert_eq!(res.tracks_split, 0);
        assert!(res.files_written.is_empty());
        assert!(!out_dir.exists());

        control.reset();
        assert!(!control.is_cancelled());
    }

    #[test]
    fn test_atomic_wav_writer_drop_rollback_preserves_existing_destination() {
        let tmp = TempDir::new().expect("tempdir");
        let final_path = tmp.path().join("01 - ProtectedTarget.wav");
        fs::write(&final_path, b"EXISTING_DEST_DATA").expect("write existing dest");

        let spec = WavOutputSpec {
            sample_rate: 44_100,
            channels: 2,
            bits_per_sample: 16,
            valid_bits_per_sample: 16,
            is_float: false,
            channel_mask: 0,
            use_extensible: false,
        };

        let mut writer =
            AtomicWavWriter::create(final_path.clone(), spec, Some(4096)).expect("create writer");
        let part_path = writer.part_path.clone();
        writer
            .write_pcm_bytes(&[0x11u8; 1024], 256)
            .expect("write chunk");
        assert!(part_path.exists());

        // Simulate mid-split error / cancellation abort before finalize().
        writer.abort();

        assert!(!part_path.exists(), ".part temp file must be cleaned up on abort");
        assert_eq!(
            fs::read(&final_path).expect("read destination"),
            b"EXISTING_DEST_DATA",
            "pre-existing destination must remain 100% untouched on abort"
        );
    }

    fn build_two_frame_unknown_length_flac() -> (Vec<u8>, Vec<u8>) {
        // 2 FLAC frames * 512 samples = 1024 samples @ 44.1 kHz stereo 16-bit with
        // STREAMINFO.total_samples == 0 (`!has_known_total_samples`).
        let mut flac_bytes = build_flac_streaminfo_block(44_100, 2, 16, 512, 0);
        let mut expected_pcm = Vec::with_capacity(1024 * 4);

        for frame_no in 0..2u64 {
            let mut bw = TestFlacBitWriter::new();
            bw.write_bits(0xFFF8, 16);
            bw.write_bits((9 << 4) | 9, 8); // bs_code=9 (512 samples), sr_code=9 (44100 Hz)
            bw.write_bits((1 << 4) | (4 << 1), 8); // 2ch independent, 16-bit
            bw.write_bits(frame_no, 8);
            let crc8 = TestFlacBitWriter::crc8(&bw.bytes);
            bw.write_bits(crc8 as u64, 8);

            let mut left_vals = Vec::with_capacity(512);
            let mut right_vals = Vec::with_capacity(512);
            for i in 0..512usize {
                let idx = (frame_no as usize) * 512 + i;
                let l = (((idx as i32) * 23) % 20_000 - 10_000) as i16;
                let r = (((idx as i32) * 37) % 20_000 - 10_000) as i16;
                left_vals.push(l);
                right_vals.push(r);
                expected_pcm.extend_from_slice(&l.to_le_bytes());
                expected_pcm.extend_from_slice(&r.to_le_bytes());
            }

            // Ch0 Verbatim
            bw.write_bits(0, 1);
            bw.write_bits(1, 6);
            bw.write_bits(0, 1);
            for &l in &left_vals {
                bw.write_signed_bits(l as i64, 16);
            }

            // Ch1 Verbatim
            bw.write_bits(0, 1);
            bw.write_bits(1, 6);
            bw.write_bits(0, 1);
            for &r in &right_vals {
                bw.write_signed_bits(r as i64, 16);
            }

            bw.align_zero();
            let crc16 = TestFlacBitWriter::crc16(&bw.bytes);
            bw.write_bits(crc16 as u64, 16);
            flac_bytes.extend_from_slice(&bw.bytes);
        }

        (flac_bytes, expected_pcm)
    }

    #[test]
    fn test_flac_unknown_total_samples_with_trailing_apev2_and_id3v1_footers() {
        let (base_flac, expected_pcm) = build_two_frame_unknown_length_flac();

        // Case 1: Appended APEv2 (`APETAGEX`) 32-byte footer.
        {
            let tmp = TempDir::new().expect("tempdir apev2");
            let mut flac_with_ape = base_flac.clone();
            let mut ape_footer = [0u8; 32];
            ape_footer[0..8].copy_from_slice(b"APETAGEX");
            ape_footer[8..12].copy_from_slice(&2000u32.to_le_bytes());
            ape_footer[12..16].copy_from_slice(&32u32.to_le_bytes());
            flac_with_ape.extend_from_slice(&ape_footer);

            let flac_path = tmp.path().join("ApeFooter.flac");
            let cue_path = tmp.path().join("ApeFooter.cue");
            fs::write(&flac_path, &flac_with_ape).expect("write ape flac");

            let cue_text = r#"PERFORMER "Footer Artist"
TITLE "APEv2 Footer Album"
FILE "ApeFooter.flac" WAVE
  TRACK 01 AUDIO
    TITLE "Track One"
    INDEX 01 00:00:00
  TRACK 02 AUDIO
    TITLE "Track Two"
    INDEX 01 00:00:01
"#;
            fs::write(&cue_path, cue_text).expect("write ape cue");

            let control = CueSplitControl::new();
            let res = execute_cue_split(&cue_path, None, &control, |_| {})
                .expect("split FLAC with unknown total_samples + APEv2 footer");
            assert!(!res.cancelled);
            assert_eq!(res.tracks_split, 2);
            assert_eq!(res.files_written.len(), 2);

            let d0 = extract_wav_data_chunk(Path::new(&res.files_written[0]));
            let d1 = extract_wav_data_chunk(Path::new(&res.files_written[1]));
            assert_eq!(d0.len(), 588 * 4);
            assert_eq!(d1.len(), (1024 - 588) * 4);
            assert_eq!(d0, expected_pcm[0..588 * 4]);
            assert_eq!(d1, expected_pcm[588 * 4..1024 * 4]);
        }

        // Case 2: Appended 128-byte ID3v1 (`TAG`) footer.
        {
            let tmp = TempDir::new().expect("tempdir id3v1");
            let mut flac_with_id3v1 = base_flac.clone();
            let mut id3v1 = [0u8; 128];
            id3v1[0..3].copy_from_slice(b"TAG");
            id3v1[3..15].copy_from_slice(b"Legacy Title");
            flac_with_id3v1.extend_from_slice(&id3v1);

            let flac_path = tmp.path().join("Id3v1Footer.flac");
            let cue_path = tmp.path().join("Id3v1Footer.cue");
            fs::write(&flac_path, &flac_with_id3v1).expect("write id3v1 flac");

            let cue_text = r#"PERFORMER "Footer Artist"
TITLE "ID3v1 Footer Album"
FILE "Id3v1Footer.flac" WAVE
  TRACK 01 AUDIO
    TITLE "Track One"
    INDEX 01 00:00:00
  TRACK 02 AUDIO
    TITLE "Track Two"
    INDEX 01 00:00:01
"#;
            fs::write(&cue_path, cue_text).expect("write id3v1 cue");

            let control = CueSplitControl::new();
            let res = execute_cue_split(&cue_path, None, &control, |_| {})
                .expect("split FLAC with unknown total_samples + ID3v1 TAG footer");
            assert!(!res.cancelled);
            assert_eq!(res.tracks_split, 2);
            assert_eq!(res.files_written.len(), 2);

            let d0 = extract_wav_data_chunk(Path::new(&res.files_written[0]));
            let d1 = extract_wav_data_chunk(Path::new(&res.files_written[1]));
            assert_eq!(d0.len(), 588 * 4);
            assert_eq!(d1.len(), (1024 - 588) * 4);
            assert_eq!(d0, expected_pcm[0..588 * 4]);
            assert_eq!(d1, expected_pcm[588 * 4..1024 * 4]);
        }

        // Case 3: Corrupt FLAC with `TAG` right at frame 0 (0 decoded audio frames) must still error.
        {
            let tmp = TempDir::new().expect("tempdir zero-frame tag");
            let mut bad_flac = build_flac_streaminfo_block(44_100, 2, 16, 512, 0);
            let mut id3v1 = [0u8; 128];
            id3v1[0..3].copy_from_slice(b"TAG");
            bad_flac.extend_from_slice(&id3v1);

            let flac_path = tmp.path().join("NoAudioFrames.flac");
            fs::write(&flac_path, &bad_flac).expect("write bad flac");
            let err = stream_lossless_pcm_le_range(&flac_path, 0, None, |_| Ok(true)).unwrap_err();
            assert!(matches!(err, AppError::Parse(_)));
        }

        // Case 4: Mid-album zero-length track + trailing post-EOF clamped track finalize cleanly
        // with zero dropped tracks and zero leftover `.part` temp files.
        {
            let tmp = TempDir::new().expect("tempdir zero-length tracks");
            let mut flac_with_id3 = base_flac;
            flac_with_id3.extend_from_slice(b"ID3\x04\x00\x00\x00\x00\x00\x00");

            let flac_path = tmp.path().join("ZeroLen.flac");
            let cue_path = tmp.path().join("ZeroLen.cue");
            fs::write(&flac_path, &flac_with_id3).expect("write zero-len flac");

            let cue_text = r#"PERFORMER "Edge Tester"
TITLE "Zero Length Safety"
FILE "ZeroLen.flac" WAVE
  TRACK 01 AUDIO
    TITLE "First"
    INDEX 01 00:00:00
  TRACK 02 AUDIO
    TITLE "MidZero"
    INDEX 01 00:00:01
  TRACK 03 AUDIO
    TITLE "Third"
    INDEX 01 00:00:01
  TRACK 04 AUDIO
    TITLE "PostEofZero"
    INDEX 01 00:00:03
"#;
            fs::write(&cue_path, cue_text).expect("write zero-len cue");

            let control = CueSplitControl::new();
            let res = execute_cue_split(&cue_path, None, &control, |_| {})
                .expect("split FLAC with mid-album and trailing zero-length tracks");
            assert_eq!(res.tracks_split, 4);
            assert_eq!(res.files_written.len(), 4);

            let d0 = extract_wav_data_chunk(Path::new(&res.files_written[0]));
            let d1 = extract_wav_data_chunk(Path::new(&res.files_written[1]));
            let d2 = extract_wav_data_chunk(Path::new(&res.files_written[2]));
            let d3 = extract_wav_data_chunk(Path::new(&res.files_written[3]));
            assert_eq!(d0.len(), 588 * 4);
            assert_eq!(d1.len(), 0);
            assert_eq!(d2.len(), (1024 - 588) * 4);
            assert_eq!(d3.len(), 0);
            assert_eq!(d0, expected_pcm[0..588 * 4]);
            assert_eq!(d2, expected_pcm[588 * 4..1024 * 4]);

            let out_dir = Path::new(&res.output_dir);
            let leftover_parts: Vec<_> = fs::read_dir(out_dir)
                .unwrap()
                .filter_map(Result::ok)
                .filter(|e| e.file_name().to_string_lossy().ends_with(".part"))
                .collect();
            assert!(leftover_parts.is_empty(), "no .part files may remain");
        }
    }

    #[test]
    fn test_flac_rejects_frame_boundary_truncation_and_rfc9639_forbidden_folded_residual() {
        // 1. Frame-boundary truncated FLAC declaring total_samples = 1536 (zero MD5) with only
        //    1024 samples encoded must return Err(AppError::Parse) in both stream & CUE split.
        {
            let tmp = TempDir::new().expect("tempdir truncated flac");
            let (base_unknown_flac, _) = build_two_frame_unknown_length_flac();
            // Replace STREAMINFO block (first 42 bytes: 4B magic + 4B header + 34B body) with total_samples = 1536.
            let mut truncated = build_flac_streaminfo_block(44_100, 2, 16, 512, 1536);
            truncated.extend_from_slice(&base_unknown_flac[42..]);

            let flac_path = tmp.path().join("TruncatedKnownLen.flac");
            let cue_path = tmp.path().join("TruncatedKnownLen.cue");
            fs::write(&flac_path, &truncated).expect("write truncated flac");

            let stream_err =
                stream_lossless_pcm_le_range(&flac_path, 0, None, |_| Ok(true)).unwrap_err();
            assert!(
                matches!(stream_err, AppError::Parse(_)),
                "expected AppError::Parse for truncated known-length FLAC stream, got: {stream_err:?}"
            );

            let cue_text = r#"PERFORMER "Trunc Test"
TITLE "Truncated Known Length"
FILE "TruncatedKnownLen.flac" WAVE
  TRACK 01 AUDIO
    TITLE "Track One"
    INDEX 01 00:00:00
  TRACK 02 AUDIO
    TITLE "Track Two"
    INDEX 01 00:00:01
"#;
            fs::write(&cue_path, cue_text).expect("write truncated cue");
            let control = CueSplitControl::new();
            let split_out = tmp.path().join("TruncOut");
            let split_err = execute_cue_split(&cue_path, Some(&split_out), &control, |_| {})
                .unwrap_err();
            assert!(
                matches!(split_err, AppError::Parse(_)),
                "expected AppError::Parse for truncated known-length FLAC split, got: {split_err:?}"
            );
            let leftover_parts: Vec<_> = fs::read_dir(&split_out)
                .unwrap()
                .filter_map(Result::ok)
                .filter(|e| e.file_name().to_string_lossy().ends_with(".part"))
                .collect();
            assert!(leftover_parts.is_empty(), "aborted split must leave no .part files");
        }

        // 2. RFC 9639 §9.2.5 forbids folded Rice residual 0xFFFF_FFFF (-2^31): decoder must reject.
        {
            let tmp = TempDir::new().expect("tempdir forbidden residual");
            let mut bad_flac = build_flac_streaminfo_block(44_100, 1, 32, 16, 16);
            let mut bw = TestFlacBitWriter::new();
            bw.write_bits(0xFFF8, 16);
            bw.write_bits(0x69, 8); // bs_code=6 (8-bit bs-1), sr_code=9 (44100 Hz)
            bw.write_bits(7 << 1, 8); // ch_assign=0 (mono), ss_code=7 (32-bit)
            bw.write_bits(0, 8); // frame 0
            bw.write_bits(15, 8); // block_size - 1 = 15 (16 samples)
            let crc8 = TestFlacBitWriter::crc8(&bw.bytes);
            bw.write_bits(crc8 as u64, 8);

            // Subframe 0: FIXED order 0, RICE2 k=30, first residual folded = 0xFFFF_FFFF (q=3, r=0x3FFF_FFFF)
            bw.write_bits(0, 1);
            bw.write_bits(8, 6);
            bw.write_bits(0, 1);
            bw.write_bits(1, 2); // RICE2
            bw.write_bits(0, 4); // partition_order = 0
            bw.write_bits(30, 5); // k = 30
            bw.write_unary_zeros(3);
            bw.write_bits(0x3FFF_FFFF, 30);
            for _ in 1..16 {
                bw.write_unary_zeros(0);
                bw.write_bits(0, 30);
            }

            bw.align_zero();
            let crc16 = TestFlacBitWriter::crc16(&bw.bytes);
            bw.write_bits(crc16 as u64, 16);
            bad_flac.extend_from_slice(&bw.bytes);

            let flac_path = tmp.path().join("ForbiddenResidual.flac");
            fs::write(&flac_path, &bad_flac).expect("write forbidden residual flac");
            let err = stream_lossless_pcm_le_range(&flac_path, 0, None, |_| Ok(true)).unwrap_err();
            assert!(
                matches!(err, AppError::Parse(_)),
                "expected AppError::Parse for folded residual 0xFFFF_FFFF, got: {err:?}"
            );
        }
    }
}
