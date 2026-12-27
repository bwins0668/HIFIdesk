//! Strictly offline, read-only lossless archive integrity verifier & EAC/XLD rip-log CRC
//! reconciler for HiResDesk Desktop v12.0.0.
//!
//! Redline #0 guarantees:
//! - Source audio files, `.cue` sheets, SACD `.iso` images, and `.log` files are strictly opened
//!   read-only and never modified.
//! - Zero `libmpv` interaction, zero DSP, zero resampling.
//! - Verifies:
//!   - Standalone FLAC: full-stream RFC 9639 decode (CRC-8/CRC-16 per frame) + RFC 1321 PCM MD5
//!     comparison against `STREAMINFO` MD5 + IEEE 802.3 CRC32 (full & skip-null 16-bit).
//!   - WAV / RF64 / AIFF / AIFC (standalone or virtual `.cue` slice, plus virtual `.cue` on FLAC):
//!     strict physical container chunk bounds validation + full PCM stream decode + MD5 + CRC32.
//!   - Sony DSF / Philips DSDIFF (`.dff`) / Scarlett Book `sacd-iso://`: header & chunk/sector
//!     bounds validation + active 1-bit DSD stream IEEE 802.3 CRC32.
//!   - M4A / ALAC and other containers: `lofty` property verification + stream byte CRC32.
//!   - Automatic EAC / XLD `.log` per-track CRC cross-reconciliation (English & Chinese logs).

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use chrono::Utc;
use lofty::config::ParseOptions;
use lofty::file::AudioFile;
use lofty::probe::Probe;
use md5::{Digest, Md5};

use crate::audio::cue_splitter::{
    align_cue_frame_index, probe_lossless_pcm_spec, stream_lossless_pcm_le_range,
};
use crate::audio::media_assets::read_rip_logs;
use crate::audio::sacd_iso::{parse_sacd_track_uri, SacdVirtualDsfReader};
use crate::db::Database;
use crate::error::{AppError, AppResult};
use crate::models::{
    AlbumIntegrityReport, IntegrityProgressEvent, LocalTrack, TrackIntegrityEntry,
};

const STREAM_IO_BUF_BYTES: usize = 64 * 1024;
const MAX_CHUNKS_TO_SCAN: usize = 256;

// ============================================================================
// Cooperative Cancellation Handle
// ============================================================================

/// Cooperative cancellation handle shared between IPC commands and background integrity tasks.
#[derive(Debug, Clone, Default)]
pub struct IntegrityControl {
    cancelled: Arc<AtomicBool>,
}

impl IntegrityControl {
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
// Pure-Rust IEEE 802.3 CRC32 (`0xEDB88320` Reflected Table)
// ============================================================================

const fn build_ieee_crc32_table() -> [u32; 256] {
    let mut table = [0u32; 256];
    let mut i = 0usize;
    while i < 256 {
        let mut crc = i as u32;
        let mut bit = 0;
        while bit < 8 {
            if (crc & 1) != 0 {
                crc = (crc >> 1) ^ 0xEDB8_8320;
            } else {
                crc >>= 1;
            }
            bit += 1;
        }
        table[i] = crc;
        i += 1;
    }
    table
}

static IEEE_CRC32_TABLE: [u32; 256] = build_ieee_crc32_table();

/// Streaming IEEE 802.3 CRC-32 hasher (`0xEDB88320`, matches XLD `CRC32 hash` & modern EAC).
#[derive(Debug, Clone)]
pub struct Crc32Hasher {
    state: u32,
}

impl Default for Crc32Hasher {
    fn default() -> Self {
        Self::new()
    }
}

impl Crc32Hasher {
    pub fn new() -> Self {
        Self { state: 0xFFFF_FFFF }
    }

    #[inline]
    pub fn update(&mut self, bytes: &[u8]) {
        let mut s = self.state;
        for &b in bytes {
            let idx = ((s as u8) ^ b) as usize;
            s = (s >> 8) ^ IEEE_CRC32_TABLE[idx];
        }
        self.state = s;
    }

    #[inline]
    pub fn finalize(self) -> u32 {
        !self.state
    }

    pub fn finalize_hex(self) -> String {
        format!("{:08X}", self.finalize())
    }
}

/// Convenience one-shot IEEE 802.3 CRC-32 over raw bytes (`crc32_full`).
pub fn crc32_full(bytes: &[u8]) -> u32 {
    let mut hasher = Crc32Hasher::new();
    hasher.update(bytes);
    hasher.finalize()
}

/// Streaming IEEE 802.3 CRC-32 for 16-bit LE PCM that skips `0x0000` zero samples
/// (matches legacy EAC `"Null samples used: No"` and XLD `"CRC32 hash (skip zero)"`).
#[derive(Debug, Clone)]
struct SkipNull16Crc32Hasher {
    inner: Crc32Hasher,
    pending_byte: Option<u8>,
}

impl SkipNull16Crc32Hasher {
    fn new() -> Self {
        Self {
            inner: Crc32Hasher::new(),
            pending_byte: None,
        }
    }

    fn update(&mut self, mut bytes: &[u8]) {
        if let Some(prev) = self.pending_byte.take() {
            if let Some((&first, rest)) = bytes.split_first() {
                if prev != 0 || first != 0 {
                    self.inner.update(&[prev, first]);
                }
                bytes = rest;
            } else {
                self.pending_byte = Some(prev);
                return;
            }
        }

        let chunks = bytes.chunks_exact(2);
        let rem = chunks.remainder();
        for pair in chunks {
            if pair[0] != 0 || pair[1] != 0 {
                self.inner.update(pair);
            }
        }
        if let Some(&tail) = rem.first() {
            self.pending_byte = Some(tail);
        }
    }

    fn finalize(mut self) -> u32 {
        if let Some(tail) = self.pending_byte.take() {
            if tail != 0 {
                self.inner.update(&[tail]);
            }
        }
        self.inner.finalize()
    }

    fn finalize_hex(self) -> String {
        format!("{:08X}", self.finalize())
    }
}

/// Convenience one-shot IEEE 802.3 CRC-32 skipping `0x0000` 16-bit LE samples (`crc32_skip_null`).
pub fn crc32_skip_null(pcm16_le: &[u8]) -> u32 {
    let mut hasher = SkipNull16Crc32Hasher::new();
    hasher.update(pcm16_le);
    hasher.finalize()
}

// ============================================================================
// EAC / XLD `.log` Per-Track Hex CRC Parser
// ============================================================================

fn parse_track_section_header(trimmed: &str) -> Option<u32> {
    let rest = if let Some(prefix) = trimmed.get(..5) {
        if prefix.eq_ignore_ascii_case("track") {
            let after = &trimmed[5..];
            if !after.starts_with(char::is_whitespace) {
                return None;
            }
            after.trim_start()
        } else if let Some(cn_after) = trimmed.strip_prefix("音轨") {
            cn_after.trim_start()
        } else {
            return None
        }
    } else if let Some(cn_after) = trimmed.strip_prefix("音轨") {
        cn_after.trim_start()
    } else {
        return None;
    };

    let digit_end = rest
        .bytes()
        .take_while(|b| b.is_ascii_digit())
        .count();
    if digit_end == 0 || digit_end > 4 {
        return None;
    }

    let trailing = rest[digit_end..].trim();
    if !trailing.is_empty()
        && !trailing
            .chars()
            .all(|c| matches!(c, ':' | '：' | '-' | '.' | '—'))
    {
        return None;
    }

    let track_no = rest[..digit_end].parse::<u32>().ok()?;
    (track_no > 0).then_some(track_no)
}

fn is_non_track_section_boundary(trimmed: &str) -> bool {
    let check_prefix = |p: &str| {
        trimmed
            .get(..p.len())
            .is_some_and(|s| s.eq_ignore_ascii_case(p))
    };
    check_prefix("all tracks")
        || check_prefix("range status")
        || check_prefix("end of status report")
        || check_prefix("no errors occurred")
        || trimmed.starts_with("全部音轨")
        || trimmed.starts_with("状态报告结束")
}

fn extract_crc_hex_from_log_line(trimmed: &str) -> Option<String> {
    let after_label: &str = if trimmed
        .get(..8)
        .is_some_and(|p| p.eq_ignore_ascii_case("copy crc") || p.eq_ignore_ascii_case("test crc"))
    {
        &trimmed[8..]
    } else if let Some(rest) = trimmed
        .strip_prefix("复制")
        .or_else(|| trimmed.strip_prefix("测试"))
    {
        let r = rest.trim_start();
        if r.get(..3).is_some_and(|p| p.eq_ignore_ascii_case("crc")) {
            &r[3..]
        } else {
            return None;
        }
    } else if trimmed
        .get(..10)
        .is_some_and(|p| p.eq_ignore_ascii_case("crc32 hash"))
    {
        let (_, rhs) = trimmed.split_once(':')?;
        rhs
    } else {
        return None;
    };

    let cleaned = after_label
        .trim()
        .trim_start_matches([':', '：', '='])
        .trim();
    let token = cleaned.split_whitespace().next()?;
    let without_0x = token
        .strip_prefix("0x")
        .or_else(|| token.strip_prefix("0X"))
        .unwrap_or(token);
    let hex_token = without_0x.trim_matches(|c: char| !c.is_ascii_hexdigit());
    if hex_token.len() == 8 && hex_token.bytes().all(|b| b.is_ascii_hexdigit()) {
        Some(hex_token.to_ascii_uppercase())
    } else {
        None
    }
}

/// Parse per-track 8-character uppercase hex CRC32 values from an EAC (English / Chinese) or
/// XLD rip `.log` file.
///
/// Recognizes `Track <N>` / `音轨 <N>` headers and extracts CRCs from `Copy CRC`, `Test CRC`,
/// `复制 CRC`, `测试 CRC`, `CRC32 hash :`, and `CRC32 hash (skip zero) :`.
pub fn parse_rip_log_track_crcs(log_content: &str) -> HashMap<u32, Vec<String>> {
    let mut map: HashMap<u32, Vec<String>> = HashMap::new();
    let cleaned = log_content.strip_prefix('\u{FEFF}').unwrap_or(log_content);
    let mut current_track: Option<u32> = None;

    for raw_line in cleaned.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            continue;
        }

        if is_non_track_section_boundary(trimmed) {
            current_track = None;
            continue;
        }

        if let Some(track_no) = parse_track_section_header(trimmed) {
            current_track = Some(track_no);
            continue;
        }

        if let Some(track_no) = current_track {
            if let Some(hex_crc) = extract_crc_hex_from_log_line(trimmed) {
                let entry = map.entry(track_no).or_default();
                if !entry.contains(&hex_crc) {
                    entry.push(hex_crc);
                }
            }
        }
    }

    map
}

// ============================================================================
// Read-Only Low-Level Container Bounds Validators
// ============================================================================

fn read_at_exact_or_eof(file: &mut File, offset: u64, buf: &mut [u8]) -> AppResult<usize> {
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

/// Strictly validate WAV / RF64 declared container & `data` chunk bounds against physical file size.
fn validate_wav_container_bounds(path: &Path) -> Result<(u64, &'static str), String> {
    let mut file = File::open(path).map_err(|e| format!("无法打开 WAV 文件: {e}"))?;
    let file_size = file
        .metadata()
        .map_err(|e| format!("无法读取 WAV 文件属性: {e}"))?
        .len();
    if file_size < 44 {
        return Err(format!("WAV 文件过短（{file_size} 字节）"));
    }

    let mut hdr = [0u8; 12];
    let got = read_at_exact_or_eof(&mut file, 0, &mut hdr)
        .map_err(|e| format!("读取 WAV 文件头失败: {e}"))?;
    if got < 12 {
        return Err("WAV 文件头不足 12 字节".to_string());
    }
    let is_rf64 = &hdr[0..4] == b"RF64";
    if (!is_rf64 && &hdr[0..4] != b"RIFF") || &hdr[8..12] != b"WAVE" {
        return Err("不是有效的 RIFF/RF64 WAVE 容器".to_string());
    }
    let riff_declared = u32::from_le_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]);

    let mut offset: u64 = 12;
    let mut rf64_riff_size: Option<u64> = None;
    let mut rf64_data_size: Option<u64> = None;
    let mut block_align: Option<u64> = None;
    let mut data_chunk: Option<(u64, u64)> = None;

    for _ in 0..MAX_CHUNKS_TO_SCAN {
        if offset.saturating_add(8) > file_size {
            break;
        }
        let mut ck = [0u8; 8];
        if read_at_exact_or_eof(&mut file, offset, &mut ck)
            .map_err(|e| format!("读取 WAV 区块头失败: {e}"))?
            < 8
        {
            break;
        }
        let chunk_id = &ck[0..4];
        let raw_size = u32::from_le_bytes([ck[4], ck[5], ck[6], ck[7]]);
        let payload_offset = offset + 8;

        if is_rf64 && chunk_id == b"ds64" && raw_size >= 24 {
            let mut ds64 = [0u8; 24];
            if read_at_exact_or_eof(&mut file, payload_offset, &mut ds64)
                .map_err(|e| format!("读取 RF64 ds64 失败: {e}"))?
                == 24
            {
                rf64_riff_size = Some(u64::from_le_bytes([
                    ds64[0], ds64[1], ds64[2], ds64[3], ds64[4], ds64[5], ds64[6], ds64[7],
                ]));
                rf64_data_size = Some(u64::from_le_bytes([
                    ds64[8], ds64[9], ds64[10], ds64[11], ds64[12], ds64[13], ds64[14], ds64[15],
                ]));
            }
        } else if chunk_id == b"fmt " && raw_size >= 16 {
            let mut fmt_buf = [0u8; 16];
            if read_at_exact_or_eof(&mut file, payload_offset, &mut fmt_buf)
                .map_err(|e| format!("读取 WAV fmt 失败: {e}"))?
                == 16
            {
                let channels = u16::from_le_bytes([fmt_buf[2], fmt_buf[3]]);
                let raw_align = u16::from_le_bytes([fmt_buf[12], fmt_buf[13]]);
                let bits = u16::from_le_bytes([fmt_buf[14], fmt_buf[15]]);
                let eff_align = if raw_align > 0 {
                    raw_align as u64
                } else {
                    (channels as u64).saturating_mul((bits / 8) as u64)
                };
                if eff_align > 0 {
                    block_align = Some(eff_align);
                }
            }
        } else if chunk_id == b"data" {
            let declared = if raw_size == u32::MAX {
                rf64_data_size.unwrap_or_else(|| file_size.saturating_sub(payload_offset))
            } else {
                raw_size as u64
            };
            data_chunk = Some((payload_offset, declared));
        }

        if block_align.is_some() && data_chunk.is_some() {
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

    let align = block_align.ok_or_else(|| "WAV 缺少有效的 fmt 区块".to_string())?;
    let (data_offset, declared_data_size) =
        data_chunk.ok_or_else(|| "WAV 缺少 data 音频数据区块".to_string())?;

    if declared_data_size == 0 {
        return Err("WAV data 区块声明大小为 0".to_string());
    }

    let avail_data = file_size.saturating_sub(data_offset);
    if declared_data_size > avail_data {
        return Err(format!(
            "WAV data 区块截断（声明 {declared_data_size} 字节，实存 {avail_data} 字节）"
        ));
    }

    let header_truncated = if is_rf64 {
        rf64_riff_size.is_some_and(|sz| sz.saturating_add(8) > file_size.saturating_add(1))
    } else {
        riff_declared != u32::MAX
            && (riff_declared as u64).saturating_add(8) > file_size.saturating_add(1)
    };
    if header_truncated {
        return Err(format!(
            "WAV 容器头声明长度超过实际文件长度（实存 {file_size} 字节）"
        ));
    }

    let declared_frames = declared_data_size / align;
    if declared_frames == 0 {
        return Err("WAV data 区块不包含完整音频帧".to_string());
    }

    Ok((declared_frames, if is_rf64 { "RF64" } else { "WAV" }))
}

/// Strictly validate AIFF / AIFC declared container & `SSND` chunk bounds against physical file size.
fn validate_aiff_container_bounds(path: &Path) -> Result<(u64, &'static str), String> {
    let mut file = File::open(path).map_err(|e| format!("无法打开 AIFF 文件: {e}"))?;
    let file_size = file
        .metadata()
        .map_err(|e| format!("无法读取 AIFF 文件属性: {e}"))?
        .len();
    if file_size < 46 {
        return Err(format!("AIFF 文件过短（{file_size} 字节）"));
    }

    let mut form_hdr = [0u8; 12];
    let got = read_at_exact_or_eof(&mut file, 0, &mut form_hdr)
        .map_err(|e| format!("读取 AIFF 文件头失败: {e}"))?;
    if got < 12 || &form_hdr[0..4] != b"FORM" {
        return Err("不是有效的 FORM AIFF/AIFC 容器".to_string());
    }
    let is_aifc = &form_hdr[8..12] == b"AIFC";
    if !is_aifc && &form_hdr[8..12] != b"AIFF" {
        return Err("不支持的 FORM 容器类型".to_string());
    }
    let form_declared =
        u32::from_be_bytes([form_hdr[4], form_hdr[5], form_hdr[6], form_hdr[7]]) as u64;

    let mut offset: u64 = 12;
    let mut comm_info: Option<(u16, u64, u16, u32)> = None;
    let mut ssnd_info: Option<(u64, u64, u64)> = None;

    for _ in 0..MAX_CHUNKS_TO_SCAN {
        if offset.saturating_add(8) > file_size {
            break;
        }
        let mut ck = [0u8; 8];
        if read_at_exact_or_eof(&mut file, offset, &mut ck)
            .map_err(|e| format!("读取 AIFF 区块头失败: {e}"))?
            < 8
        {
            break;
        }
        let chunk_id = &ck[0..4];
        let chunk_size = u32::from_be_bytes([ck[4], ck[5], ck[6], ck[7]]) as u64;
        let payload_offset = offset + 8;

        if chunk_id == b"COMM" && chunk_size >= 18 {
            let mut comm = [0u8; 22];
            let read_len = (chunk_size as usize).min(22);
            let c_got = read_at_exact_or_eof(&mut file, payload_offset, &mut comm[..read_len])
                .map_err(|e| format!("读取 AIFF COMM 失败: {e}"))?;
            if c_got >= 18 {
                let channels = u16::from_be_bytes([comm[0], comm[1]]);
                let num_frames =
                    u32::from_be_bytes([comm[2], comm[3], comm[4], comm[5]]) as u64;
                let sample_size = u16::from_be_bytes([comm[6], comm[7]]);
                let mut ext80 = [0u8; 10];
                ext80.copy_from_slice(&comm[8..18]);
                let sr = decode_ieee_extended_80(ext80).round() as u32;
                let bps_bytes = match (is_aifc && c_got >= 22, sample_size) {
                    (true, _) if &comm[18..22] == b"fl32" || &comm[18..22] == b"FL32" => 4u16,
                    (true, _) if &comm[18..22] == b"fl64" || &comm[18..22] == b"FL64" => 8u16,
                    (true, _) if &comm[18..22] == b"in24" => 3u16,
                    (true, _) if &comm[18..22] == b"in32" => 4u16,
                    _ => ((sample_size + 7) / 8).max(1),
                };
                if channels > 0 && sr > 0 {
                    comm_info = Some((channels, num_frames, bps_bytes, sr));
                }
            }
        } else if chunk_id == b"SSND" && chunk_size >= 8 {
            let mut ssnd_hdr = [0u8; 8];
            if read_at_exact_or_eof(&mut file, payload_offset, &mut ssnd_hdr)
                .map_err(|e| format!("读取 AIFF SSND 失败: {e}"))?
                == 8
            {
                let ssnd_offset =
                    u32::from_be_bytes([ssnd_hdr[0], ssnd_hdr[1], ssnd_hdr[2], ssnd_hdr[3]]) as u64;
                let audio_offset = payload_offset.saturating_add(8).saturating_add(ssnd_offset);
                let declared_audio = chunk_size.saturating_sub(8u64.saturating_add(ssnd_offset));
                let ssnd_end = payload_offset.saturating_add(chunk_size);
                ssnd_info = Some((audio_offset, declared_audio, ssnd_end));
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

    let (channels, num_frames, bps_bytes, _sr) =
        comm_info.ok_or_else(|| "AIFF 缺少有效的 COMM 区块".to_string())?;
    let (audio_offset, declared_audio, ssnd_end) =
        ssnd_info.ok_or_else(|| "AIFF 缺少 SSND 音频数据区块".to_string())?;

    let frame_bytes = (channels as u64).saturating_mul(bps_bytes as u64);
    let expected_pcm_bytes = num_frames.saturating_mul(frame_bytes);
    let avail_audio = file_size.saturating_sub(audio_offset);

    if form_declared.saturating_add(8) > file_size.saturating_add(1) {
        return Err(format!(
            "AIFF FORM 容器头声明长度超过实际文件长度（实存 {file_size} 字节）"
        ));
    }
    if ssnd_end > file_size || declared_audio > avail_audio || expected_pcm_bytes > avail_audio {
        return Err(format!(
            "AIFF SSND 区块截断（声明 {expected_pcm_bytes} 字节，实存 {avail_audio} 字节）"
        ));
    }

    let effective_frames = if num_frames > 0 {
        num_frames
    } else if frame_bytes > 0 {
        declared_audio / frame_bytes
    } else {
        0
    };
    if effective_frames == 0 {
        return Err("AIFF SSND 区块不包含完整音频帧".to_string());
    }

    Ok((effective_frames, if is_aifc { "AIFC" } else { "AIFF" }))
}

// ============================================================================
// Format-Specific Track Verifiers
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TrackContainerKind {
    Flac,
    Wav,
    Aiff,
    Dsf,
    Dff,
    Other,
}

fn detect_container_kind(path: &Path) -> TrackContainerKind {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();

    if let Ok(mut f) = File::open(path) {
        let mut magic = [0u8; 16];
        if let Ok(got) = read_at_exact_or_eof(&mut f, 0, &mut magic) {
            if got >= 12
                && (&magic[0..4] == b"RIFF" || &magic[0..4] == b"RF64")
                && &magic[8..12] == b"WAVE"
            {
                return TrackContainerKind::Wav;
            }
            if got >= 12
                && &magic[0..4] == b"FORM"
                && (&magic[8..12] == b"AIFF" || &magic[8..12] == b"AIFC")
            {
                return TrackContainerKind::Aiff;
            }
            if got >= 4 && &magic[0..4] == b"fLaC" {
                return TrackContainerKind::Flac;
            }
            if got >= 10 && &magic[0..3] == b"ID3" {
                if let Some(id3_len) = id3v2_prefix_size(&magic[..10]) {
                    let mut post = [0u8; 4];
                    if read_at_exact_or_eof(&mut f, id3_len, &mut post).unwrap_or(0) == 4
                        && &post == b"fLaC"
                    {
                        return TrackContainerKind::Flac;
                    }
                }
            }
            if got >= 4 && &magic[0..4] == b"DSD " {
                return TrackContainerKind::Dsf;
            }
            if got >= 16 && &magic[0..4] == b"FRM8" && &magic[12..16] == b"DSD " {
                return TrackContainerKind::Dff;
            }
        }
    }

    match ext.as_str() {
        "flac" => TrackContainerKind::Flac,
        "wav" | "rf64" => TrackContainerKind::Wav,
        "aiff" | "aif" | "aifc" => TrackContainerKind::Aiff,
        "dsf" => TrackContainerKind::Dsf,
        "dff" => TrackContainerKind::Dff,
        _ => TrackContainerKind::Other,
    }
}

fn base_entry(track: &LocalTrack, format_fallback: &str) -> TrackIntegrityEntry {
    let format = if !track.format.trim().is_empty() {
        track.format.clone()
    } else {
        format_fallback.to_string()
    };
    TrackIntegrityEntry {
        track_id: track.id.clone(),
        disc_no: track.disc_no,
        track_no: track.track_no,
        title: track.title.clone(),
        format,
        status: String::new(),
        status_label: String::new(),
        embedded_md5: None,
        computed_md5: None,
        crc32_hex: String::new(),
        crc32_skip_null_hex: None,
        log_crc_hex: None,
        log_crc_status: "noLog".to_string(),
        log_crc_label: String::new(),
        expected_frames: 0,
        decoded_frames: 0,
        detail: String::new(),
    }
}

fn verify_standalone_flac(
    track: &LocalTrack,
    path: &Path,
    control: &IntegrityControl,
) -> Option<TrackIntegrityEntry> {
    let mut entry = base_entry(track, "FLAC");

    let spec = match probe_lossless_pcm_spec(path) {
        Ok(s) => s,
        Err(err) => {
            entry.status = "corrupted".to_string();
            entry.status_label = "MD5 不匹配或帧损坏".to_string();
            entry.detail = format!("FLAC 元数据解析失败: {err}");
            return Some(entry);
        }
    };

    entry.expected_frames = spec.total_frames;
    entry.embedded_md5 = spec.streaminfo_md5.map(hex::encode);

    let is_16bit_int = spec.bits_per_sample == 16 && !spec.is_float;
    let mut md5 = Md5::new();
    let mut crc_full = Crc32Hasher::new();
    let mut crc_skip = is_16bit_int.then(SkipNull16Crc32Hasher::new);

    let decode_res = stream_lossless_pcm_le_range(path, 0, None, |chunk| {
        if control.is_cancelled() {
            return Ok(false);
        }
        md5.update(chunk);
        crc_full.update(chunk);
        if let Some(skip) = crc_skip.as_mut() {
            skip.update(chunk);
        }
        Ok(true)
    });

    if control.is_cancelled() {
        return None;
    }

    match decode_res {
        Ok((_spec, decoded_frames)) => {
            let computed_bytes: [u8; 16] = md5.finalize().into();
            let computed_hex = hex::encode(computed_bytes);
            entry.computed_md5 = Some(computed_hex);
            entry.crc32_hex = crc_full.finalize_hex();
            entry.crc32_skip_null_hex = crc_skip.map(SkipNull16Crc32Hasher::finalize_hex);
            entry.decoded_frames = decoded_frames;

            if decoded_frames == 0 {
                entry.status = "corrupted".to_string();
                entry.status_label = "MD5 不匹配或帧损坏".to_string();
                entry.detail = "FLAC 未解码出任何有效音频帧".to_string();
            } else if spec.total_frames > 0 && decoded_frames != spec.total_frames {
                entry.status = "corrupted".to_string();
                entry.status_label = "MD5 不匹配或帧损坏".to_string();
                entry.detail = format!(
                    "FLAC 帧数截断或不匹配（实测 {decoded_frames} / 声明 {} 帧）",
                    spec.total_frames
                );
            } else if let Some(embedded) = spec.streaminfo_md5 {
                if embedded == computed_bytes {
                    entry.status = "md5Matched".to_string();
                    entry.status_label = "MD5 校验一致".to_string();
                    entry.detail = format!(
                        "STREAMINFO 内嵌 MD5 与全流解码完全一致（{decoded_frames} 帧）"
                    );
                } else {
                    entry.status = "corrupted".to_string();
                    entry.status_label = "MD5 不匹配或帧损坏".to_string();
                    entry.detail = "全流解码 PCM MD5 与 STREAMINFO 内嵌 MD5 不一致".to_string();
                }
            } else {
                entry.status = "decodedNoEmbeddedMd5".to_string();
                entry.status_label = "无内嵌 MD5 · 解码完整".to_string();
                entry.detail = format!(
                    "STREAMINFO 未内嵌 MD5，全部 {decoded_frames} 帧 CRC-8/16 完整通过"
                );
            }
        }
        Err(err) => {
            entry.status = "corrupted".to_string();
            entry.status_label = "MD5 不匹配或帧损坏".to_string();
            entry.detail = format!("FLAC 帧解码或 CRC 校验失败: {err}");
        }
    }

    Some(entry)
}

fn verify_pcm_or_cue_slice(
    track: &LocalTrack,
    path: &Path,
    kind: TrackContainerKind,
    is_cue_virtual: bool,
    control: &IntegrityControl,
) -> Option<TrackIntegrityEntry> {
    let fmt_fallback = match kind {
        TrackContainerKind::Wav => "WAV",
        TrackContainerKind::Aiff => "AIFF",
        TrackContainerKind::Flac => "FLAC",
        _ => "PCM",
    };
    let mut entry = base_entry(track, fmt_fallback);

    // Strictly check container bounds first (catching truncated WAV/RF64/AIFF/AIFC files!).
    let declared_total_frames: Option<u64> = match kind {
        TrackContainerKind::Wav => match validate_wav_container_bounds(path) {
            Ok((frames, label)) => {
                if entry.format.trim().is_empty() {
                    entry.format = label.to_string();
                }
                Some(frames)
            }
            Err(reason) => {
                entry.status = "corrupted".to_string();
                entry.status_label = "容器截断或帧损坏".to_string();
                entry.detail = reason;
                return Some(entry);
            }
        },
        TrackContainerKind::Aiff => match validate_aiff_container_bounds(path) {
            Ok((frames, label)) => {
                if entry.format.trim().is_empty() {
                    entry.format = label.to_string();
                }
                Some(frames)
            }
            Err(reason) => {
                entry.status = "corrupted".to_string();
                entry.status_label = "容器截断或帧损坏".to_string();
                entry.detail = reason;
                return Some(entry);
            }
        },
        _ => None,
    };

    let spec = match probe_lossless_pcm_spec(path) {
        Ok(s) => s,
        Err(err) => {
            entry.status = "corrupted".to_string();
            entry.status_label = "容器截断或帧损坏".to_string();
            entry.detail = format!("无损容器头解析失败: {err}");
            return Some(entry);
        }
    };

    let file_total_frames = declared_total_frames.unwrap_or(spec.total_frames);
    let (start_frame, end_frame_opt, expected_frames) = if is_cue_virtual {
        let (sf, _) = align_cue_frame_index(track.start_secs, spec.sample_rate);
        if let Some(end_s) = track
            .end_secs
            .filter(|e| e.is_finite() && *e > track.start_secs)
        {
            let (ef, _) = align_cue_frame_index(end_s, spec.sample_rate);
            if file_total_frames > 0 && sf >= file_total_frames {
                entry.status = "corrupted".to_string();
                entry.status_label = "容器截断或帧损坏".to_string();
                entry.detail = format!(
                    "CUE 音轨起始帧 ({sf}) 超出源镜像总帧数 ({file_total_frames})"
                );
                return Some(entry);
            }
            let exp = ef.saturating_sub(sf);
            (sf, Some(ef), exp)
        } else {
            let exp = file_total_frames.saturating_sub(sf);
            (sf, None, exp)
        }
    } else {
        (0u64, None, file_total_frames)
    };

    entry.expected_frames = expected_frames;

    let is_16bit_int = spec.bits_per_sample == 16 && !spec.is_float;
    let mut md5 = Md5::new();
    let mut crc_full = Crc32Hasher::new();
    let mut crc_skip = is_16bit_int.then(SkipNull16Crc32Hasher::new);

    let stream_res = stream_lossless_pcm_le_range(path, start_frame, end_frame_opt, |chunk| {
        if control.is_cancelled() {
            return Ok(false);
        }
        md5.update(chunk);
        crc_full.update(chunk);
        if let Some(skip) = crc_skip.as_mut() {
            skip.update(chunk);
        }
        Ok(true)
    });

    if control.is_cancelled() {
        return None;
    }

    match stream_res {
        Ok((_spec, decoded_frames)) => {
            let computed_bytes: [u8; 16] = md5.finalize().into();
            entry.computed_md5 = Some(hex::encode(computed_bytes));
            entry.crc32_hex = crc_full.finalize_hex();
            entry.crc32_skip_null_hex = crc_skip.map(SkipNull16Crc32Hasher::finalize_hex);
            entry.decoded_frames = decoded_frames;

            let tolerance = if is_cue_virtual {
                (spec.sample_rate as u64 / 75).max(588)
            } else {
                0
            };
            let frames_short = expected_frames > 0
                && decoded_frames.saturating_add(tolerance) < expected_frames;

            if decoded_frames == 0 || frames_short {
                entry.status = "corrupted".to_string();
                entry.status_label = "容器截断或帧损坏".to_string();
                entry.detail = format!(
                    "PCM 流帧数不完整（实测 {decoded_frames} / 预期 {expected_frames} 帧）"
                );
            } else {
                entry.status = "containerVerified".to_string();
                entry.status_label = "流解码完整".to_string();
                entry.detail = if is_cue_virtual {
                    format!(
                        "CUE 虚拟分轨区间无损解码完整（{decoded_frames} 帧，{} Hz / {}-bit）",
                        spec.sample_rate, spec.bits_per_sample
                    )
                } else {
                    format!(
                        "容器边界与 PCM 全流校验完整（{decoded_frames} 帧，{} Hz / {}-bit）",
                        spec.sample_rate, spec.bits_per_sample
                    )
                };
            }
        }
        Err(err) => {
            entry.status = "corrupted".to_string();
            entry.status_label = "容器截断或帧损坏".to_string();
            entry.detail = format!("无损流解码失败: {err}");
        }
    }

    Some(entry)
}

fn stream_file_range_crc32(
    file: &mut File,
    start_offset: u64,
    byte_len: u64,
    control: &IntegrityControl,
) -> AppResult<Option<(u32, u64)>> {
    file.seek(SeekFrom::Start(start_offset))?;
    let mut hasher = Crc32Hasher::new();
    let mut buf = vec![0u8; STREAM_IO_BUF_BYTES];
    let mut remaining = byte_len;
    let mut total_read = 0u64;

    while remaining > 0 {
        if control.is_cancelled() {
            return Ok(None);
        }
        let to_read = remaining.min(buf.len() as u64) as usize;
        let got = loop {
            match file.read(&mut buf[..to_read]) {
                Ok(n) => break n,
                Err(ref e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(AppError::from(e)),
            }
        };
        if got == 0 {
            break;
        }
        hasher.update(&buf[..got]);
        total_read = total_read.saturating_add(got as u64);
        remaining = remaining.saturating_sub(got as u64);
    }

    Ok(Some((hasher.finalize(), total_read)))
}

fn verify_dsf(
    track: &LocalTrack,
    path: &Path,
    control: &IntegrityControl,
) -> Option<TrackIntegrityEntry> {
    let mut entry = base_entry(track, "DSF");
    let mut file = match File::open(path) {
        Ok(f) => f,
        Err(err) => {
            entry.status = "corrupted".to_string();
            entry.status_label = "DSD 容器截断或损坏".to_string();
            entry.detail = format!("无法打开 DSF 文件: {err}");
            return Some(entry);
        }
    };
    let file_size = match file.metadata() {
        Ok(m) => m.len(),
        Err(err) => {
            entry.status = "corrupted".to_string();
            entry.status_label = "DSD 容器截断或损坏".to_string();
            entry.detail = format!("无法读取 DSF 文件属性: {err}");
            return Some(entry);
        }
    };
    if file_size < 92 {
        entry.status = "corrupted".to_string();
        entry.status_label = "DSD 容器截断或损坏".to_string();
        entry.detail = format!("DSF 文件头不足 92 字节（实存 {file_size} 字节）");
        return Some(entry);
    }

    let mut dsd_hdr = [0u8; 28];
    if read_at_exact_or_eof(&mut file, 0, &mut dsd_hdr).unwrap_or(0) < 28
        || &dsd_hdr[0..4] != b"DSD "
    {
        entry.status = "corrupted".to_string();
        entry.status_label = "DSD 容器截断或损坏".to_string();
        entry.detail = "DSF DSD 区块标识无效".to_string();
        return Some(entry);
    }
    let dsd_chunk_size = u64::from_le_bytes([
        dsd_hdr[4], dsd_hdr[5], dsd_hdr[6], dsd_hdr[7], dsd_hdr[8], dsd_hdr[9], dsd_hdr[10],
        dsd_hdr[11],
    ]);
    let total_file_size = u64::from_le_bytes([
        dsd_hdr[12], dsd_hdr[13], dsd_hdr[14], dsd_hdr[15], dsd_hdr[16], dsd_hdr[17], dsd_hdr[18],
        dsd_hdr[19],
    ]);
    let metadata_ptr = u64::from_le_bytes([
        dsd_hdr[20], dsd_hdr[21], dsd_hdr[22], dsd_hdr[23], dsd_hdr[24], dsd_hdr[25], dsd_hdr[26],
        dsd_hdr[27],
    ]);

    if dsd_chunk_size < 28
        || dsd_chunk_size.saturating_add(64) > file_size
        || total_file_size > file_size
        || (metadata_ptr > 0 && metadata_ptr > file_size)
    {
        entry.status = "corrupted".to_string();
        entry.status_label = "DSD 容器截断或损坏".to_string();
        entry.detail = format!(
            "DSF 容器头长度截断（声明 {total_file_size} 字节，实存 {file_size} 字节）"
        );
        return Some(entry);
    }

    let mut fmt = [0u8; 52];
    if read_at_exact_or_eof(&mut file, dsd_chunk_size, &mut fmt).unwrap_or(0) < 52
        || &fmt[0..4] != b"fmt "
    {
        entry.status = "corrupted".to_string();
        entry.status_label = "DSD 容器截断或损坏".to_string();
        entry.detail = "DSF fmt 区块缺失或无效".to_string();
        return Some(entry);
    }
    let fmt_chunk_size = u64::from_le_bytes([
        fmt[4], fmt[5], fmt[6], fmt[7], fmt[8], fmt[9], fmt[10], fmt[11],
    ]);
    let format_id = u32::from_le_bytes([fmt[16], fmt[17], fmt[18], fmt[19]]);
    let channels = u32::from_le_bytes([fmt[24], fmt[25], fmt[26], fmt[27]]);
    let sample_rate = u32::from_le_bytes([fmt[28], fmt[29], fmt[30], fmt[31]]);
    let sample_count = u64::from_le_bytes([
        fmt[36], fmt[37], fmt[38], fmt[39], fmt[40], fmt[41], fmt[42], fmt[43],
    ]);
    let block_size = u32::from_le_bytes([fmt[44], fmt[45], fmt[46], fmt[47]]);

    if fmt_chunk_size < 52 || format_id != 0 || channels == 0 || sample_rate == 0 || block_size == 0
    {
        entry.status = "corrupted".to_string();
        entry.status_label = "DSD 容器截断或损坏".to_string();
        entry.detail = "DSF fmt 声学参数无效".to_string();
        return Some(entry);
    }

    let data_hdr_offset = dsd_chunk_size.saturating_add(fmt_chunk_size);
    let mut data_hdr = [0u8; 12];
    if read_at_exact_or_eof(&mut file, data_hdr_offset, &mut data_hdr).unwrap_or(0) < 12
        || &data_hdr[0..4] != b"data"
    {
        entry.status = "corrupted".to_string();
        entry.status_label = "DSD 容器截断或损坏".to_string();
        entry.detail = "DSF data 区块头缺失或无效".to_string();
        return Some(entry);
    }
    let data_chunk_size = u64::from_le_bytes([
        data_hdr[4], data_hdr[5], data_hdr[6], data_hdr[7], data_hdr[8], data_hdr[9], data_hdr[10],
        data_hdr[11],
    ]);
    let data_payload_offset = data_hdr_offset + 12;
    if data_chunk_size < 12 {
        entry.status = "corrupted".to_string();
        entry.status_label = "DSD 容器截断或损坏".to_string();
        entry.detail = "DSF data 区块长度异常".to_string();
        return Some(entry);
    }
    let data_payload_bytes = data_chunk_size - 12;
    let active_bytes_per_ch = sample_count.div_ceil(8);
    let min_required_bytes = active_bytes_per_ch.saturating_mul(channels as u64);

    if data_payload_bytes == 0
        || data_payload_offset.saturating_add(data_payload_bytes) > file_size
        || (sample_count > 0 && min_required_bytes > data_payload_bytes)
    {
        entry.status = "corrupted".to_string();
        entry.status_label = "DSD 容器截断或损坏".to_string();
        entry.detail = format!(
            "DSF 1-bit 数据区截断（声明 {data_payload_bytes} 字节，实存 {} 字节）",
            file_size.saturating_sub(data_payload_offset)
        );
        return Some(entry);
    }

    entry.expected_frames = sample_count;
    match stream_file_range_crc32(&mut file, data_payload_offset, data_payload_bytes, control) {
        Ok(None) => None,
        Ok(Some((crc, bytes_read))) if bytes_read == data_payload_bytes => {
            entry.crc32_hex = format!("{crc:08X}");
            entry.decoded_frames = sample_count;
            entry.status = "containerVerified".to_string();
            entry.status_label = "1-bit 位流完整".to_string();
            entry.detail = format!(
                "Sony DSF 容器边界与 {data_payload_bytes} 字节 1-bit DSD 位流完整"
            );
            Some(entry)
        }
        Ok(Some((_, bytes_read))) => {
            entry.status = "corrupted".to_string();
            entry.status_label = "DSD 容器截断或损坏".to_string();
            entry.detail = format!(
                "DSF 读取提前结束（实读 {bytes_read} / 预期 {data_payload_bytes} 字节）"
            );
            Some(entry)
        }
        Err(err) => {
            entry.status = "corrupted".to_string();
            entry.status_label = "DSD 容器截断或损坏".to_string();
            entry.detail = format!("读取 DSF 数据流失败: {err}");
            Some(entry)
        }
    }
}

fn verify_dff(
    track: &LocalTrack,
    path: &Path,
    control: &IntegrityControl,
) -> Option<TrackIntegrityEntry> {
    let mut entry = base_entry(track, "DFF");
    let mut file = match File::open(path) {
        Ok(f) => f,
        Err(err) => {
            entry.status = "corrupted".to_string();
            entry.status_label = "DSD 容器截断或损坏".to_string();
            entry.detail = format!("无法打开 DFF 文件: {err}");
            return Some(entry);
        }
    };
    let file_size = match file.metadata() {
        Ok(m) => m.len(),
        Err(err) => {
            entry.status = "corrupted".to_string();
            entry.status_label = "DSD 容器截断或损坏".to_string();
            entry.detail = format!("无法读取 DFF 文件属性: {err}");
            return Some(entry);
        }
    };
    if file_size < 16 {
        entry.status = "corrupted".to_string();
        entry.status_label = "DSD 容器截断或损坏".to_string();
        entry.detail = format!("DFF 文件头不足 16 字节（实存 {file_size} 字节）");
        return Some(entry);
    }

    let mut top = [0u8; 16];
    if read_at_exact_or_eof(&mut file, 0, &mut top).unwrap_or(0) < 16
        || &top[0..4] != b"FRM8"
        || &top[12..16] != b"DSD "
    {
        entry.status = "corrupted".to_string();
        entry.status_label = "DSD 容器截断或损坏".to_string();
        entry.detail = "不是有效的 Philips DSDIFF (FRM8/DSD) 容器".to_string();
        return Some(entry);
    }

    let frm8_size = u64::from_be_bytes([
        top[4], top[5], top[6], top[7], top[8], top[9], top[10], top[11],
    ]);
    if 12u64.saturating_add(frm8_size) > file_size.saturating_add(1) {
        entry.status = "corrupted".to_string();
        entry.status_label = "DSD 容器截断或损坏".to_string();
        entry.detail = format!(
            "DFF FRM8 容器声明长度超出实际文件（声明 {}，实存 {file_size} 字节）",
            12u64.saturating_add(frm8_size)
        );
        return Some(entry);
    }

    let mut sample_rate: u32 = 0;
    let mut channels: u16 = 0;
    let mut audio_chunk: Option<(u64, u64, bool)> = None; // (offset, size, is_dst)

    let mut pos: u64 = 16;
    for _ in 0..MAX_CHUNKS_TO_SCAN {
        if pos.saturating_add(12) > file_size {
            break;
        }
        let mut ck = [0u8; 12];
        if read_at_exact_or_eof(&mut file, pos, &mut ck).unwrap_or(0) < 12 {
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
                if read_at_exact_or_eof(&mut file, data_start, &mut ptype).unwrap_or(0) == 4
                    && &ptype == b"SND "
                {
                    let mut sub_pos = data_start + 4;
                    for _ in 0..64 {
                        if sub_pos.saturating_add(12) > data_end {
                            break;
                        }
                        let mut sub_ck = [0u8; 12];
                        if read_at_exact_or_eof(&mut file, sub_pos, &mut sub_ck).unwrap_or(0) < 12 {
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
                            if read_at_exact_or_eof(&mut file, sub_data, &mut b).unwrap_or(0) == 4 {
                                sample_rate = u32::from_be_bytes(b);
                            }
                        } else if sub_id == b"CHNL" && sub_sz >= 2 {
                            let mut b = [0u8; 2];
                            if read_at_exact_or_eof(&mut file, sub_data, &mut b).unwrap_or(0) == 2 {
                                channels = u16::from_be_bytes(b);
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
                audio_chunk = Some((data_start, size, false));
            }
            b"DST " => {
                audio_chunk = Some((data_start, size, true));
            }
            _ => {}
        }

        let next = data_start.saturating_add(size.saturating_add(size & 1));
        if next <= pos || next >= file_size {
            break;
        }
        pos = next;
    }

    let Some((audio_offset, audio_size, is_dst)) = audio_chunk else {
        entry.status = "corrupted".to_string();
        entry.status_label = "DSD 容器截断或损坏".to_string();
        entry.detail = "DFF 缺少 DSD/DST 音频数据区块".to_string();
        return Some(entry);
    };

    if sample_rate == 0 || channels == 0 || audio_size == 0 {
        entry.status = "corrupted".to_string();
        entry.status_label = "DSD 容器截断或损坏".to_string();
        entry.detail = "DFF PROP 参数无效或音频数据为空".to_string();
        return Some(entry);
    }

    if audio_offset.saturating_add(audio_size) > file_size {
        entry.status = "corrupted".to_string();
        entry.status_label = "DSD 容器截断或损坏".to_string();
        entry.detail = format!(
            "DFF 音频数据区块截断（声明 {audio_size} 字节，实存 {} 字节）",
            file_size.saturating_sub(audio_offset)
        );
        return Some(entry);
    }

    let expected_samples = if is_dst {
        0
    } else {
        (audio_size / (channels as u64)).saturating_mul(8)
    };
    entry.expected_frames = expected_samples;

    match stream_file_range_crc32(&mut file, audio_offset, audio_size, control) {
        Ok(None) => None,
        Ok(Some((crc, bytes_read))) if bytes_read == audio_size => {
            entry.crc32_hex = format!("{crc:08X}");
            entry.decoded_frames = expected_samples;
            entry.status = "containerVerified".to_string();
            entry.status_label = "1-bit 位流完整".to_string();
            entry.detail = format!(
                "Philips DSDIFF {} 容器边界与 {audio_size} 字节位流完整",
                if is_dst { "DST" } else { "DSD" }
            );
            Some(entry)
        }
        Ok(Some((_, bytes_read))) => {
            entry.status = "corrupted".to_string();
            entry.status_label = "DSD 容器截断或损坏".to_string();
            entry.detail = format!("DFF 读取提前结束（实读 {bytes_read} / 预期 {audio_size} 字节）");
            Some(entry)
        }
        Err(err) => {
            entry.status = "corrupted".to_string();
            entry.status_label = "DSD 容器截断或损坏".to_string();
            entry.detail = format!("读取 DFF 数据流失败: {err}");
            Some(entry)
        }
    }
}

fn verify_sacd_iso_track(
    track: &LocalTrack,
    iso_path: &Path,
    sacd_track_no: u32,
    control: &IntegrityControl,
) -> Option<TrackIntegrityEntry> {
    let mut entry = base_entry(track, "SACD DSD64");
    let mut reader = match SacdVirtualDsfReader::open(iso_path, sacd_track_no) {
        Ok(r) => r,
        Err(err) => {
            entry.status = "corrupted".to_string();
            entry.status_label = "DSD 容器截断或损坏".to_string();
            entry.detail = format!("SACD ISO 第 {sacd_track_no} 轨校验失败: {err}");
            return Some(entry);
        }
    };

    let (header_bytes, data_bytes) = reader.dsd_header_and_data_size();
    let expected_samples = (reader.track_info().length_lsn as u64)
        .saturating_mul(1024)
        .saturating_mul(8);
    entry.expected_frames = expected_samples;

    if let Err(err) = reader.seek(SeekFrom::Start(header_bytes)) {
        entry.status = "corrupted".to_string();
        entry.status_label = "DSD 容器截断或损坏".to_string();
        entry.detail = format!("SACD ISO 定位扇区失败: {err}");
        return Some(entry);
    }

    let mut hasher = Crc32Hasher::new();
    let mut buf = vec![0u8; STREAM_IO_BUF_BYTES];
    let mut remaining = data_bytes;
    let mut total_read = 0u64;

    while remaining > 0 {
        if control.is_cancelled() {
            return None;
        }
        let to_read = remaining.min(buf.len() as u64) as usize;
        match reader.read(&mut buf[..to_read]) {
            Ok(0) => break,
            Ok(n) => {
                hasher.update(&buf[..n]);
                total_read = total_read.saturating_add(n as u64);
                remaining = remaining.saturating_sub(n as u64);
            }
            Err(err) => {
                entry.status = "corrupted".to_string();
                entry.status_label = "DSD 容器截断或损坏".to_string();
                entry.detail = format!("SACD ISO 扇区读取错误: {err}");
                return Some(entry);
            }
        }
    }

    if data_bytes == 0 || total_read != data_bytes {
        entry.status = "corrupted".to_string();
        entry.status_label = "DSD 容器截断或损坏".to_string();
        entry.detail = format!(
            "SACD ISO 第 {sacd_track_no} 轨位流截断（实读 {total_read} / 预期 {data_bytes} 字节）"
        );
    } else {
        entry.crc32_hex = hasher.finalize_hex();
        entry.decoded_frames = expected_samples;
        entry.status = "containerVerified".to_string();
        entry.status_label = "1-bit 位流完整".to_string();
        entry.detail = format!(
            "SACD ISO 第 {sacd_track_no} 轨扇区边界与 {data_bytes} 字节 1-bit 位流完整"
        );
    }

    Some(entry)
}

fn verify_other_container(
    track: &LocalTrack,
    path: &Path,
    control: &IntegrityControl,
) -> Option<TrackIntegrityEntry> {
    let ext_label = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_uppercase())
        .unwrap_or_else(|| "AUDIO".to_string());
    let mut entry = base_entry(track, &ext_label);

    let meta = match fs::metadata(path) {
        Ok(m) if m.is_file() && m.len() > 0 => m,
        _ => {
            entry.status = "corrupted".to_string();
            entry.status_label = "容器截断或帧损坏".to_string();
            entry.detail = "音频文件为空或无法读取".to_string();
            return Some(entry);
        }
    };
    let file_size = meta.len();

    let probe_res: Result<lofty::file::TaggedFile, String> = Probe::open(path)
        .map_err(|e| e.to_string())
        .and_then(|p| p.guess_file_type().map_err(|e| e.to_string()))
        .and_then(|p| {
            p.options(ParseOptions::new().read_properties(true))
                .read()
                .map_err(|e| e.to_string())
        });
    let tagged = match probe_res {
        Ok(t) => t,
        Err(err) => {
            entry.status = "corrupted".to_string();
            entry.status_label = "容器截断或帧损坏".to_string();
            entry.detail = format!("音频容器头解析失败: {err}");
            return Some(entry);
        }
    };

    let props = tagged.properties();
    let dur = props.duration().as_secs_f64();
    if !dur.is_finite() || dur <= 0.0 {
        entry.status = "corrupted".to_string();
        entry.status_label = "容器截断或帧损坏".to_string();
        entry.detail = "音频容器时长为 0 或属性异常".to_string();
        return Some(entry);
    }

    let sr = props.sample_rate().unwrap_or(track.sample_rate);
    let est_frames = if sr > 0 {
        (dur * (sr as f64)).round() as u64
    } else {
        0
    };
    entry.expected_frames = est_frames;

    let mut file = match File::open(path) {
        Ok(f) => f,
        Err(err) => {
            entry.status = "corrupted".to_string();
            entry.status_label = "容器截断或帧损坏".to_string();
            entry.detail = format!("无法打开音频文件: {err}");
            return Some(entry);
        }
    };

    match stream_file_range_crc32(&mut file, 0, file_size, control) {
        Ok(None) => None,
        Ok(Some((crc, bytes_read))) if bytes_read == file_size => {
            entry.crc32_hex = format!("{crc:08X}");
            entry.decoded_frames = est_frames;
            entry.status = "containerVerified".to_string();
            entry.status_label = "流解码完整".to_string();
            entry.detail = format!(
                "容器元数据与全文件 {file_size} 字节完整校验通过（时长 {:.2}s）",
                dur
            );
            Some(entry)
        }
        Ok(Some((_, bytes_read))) => {
            entry.status = "corrupted".to_string();
            entry.status_label = "容器截断或帧损坏".to_string();
            entry.detail = format!("文件读取不完整（实读 {bytes_read} / 声明 {file_size} 字节）");
            Some(entry)
        }
        Err(err) => {
            entry.status = "corrupted".to_string();
            entry.status_label = "容器截断或帧损坏".to_string();
            entry.detail = format!("文件字节校验读取失败: {err}");
            Some(entry)
        }
    }
}

fn verify_single_track(
    track: &LocalTrack,
    control: &IntegrityControl,
) -> Option<TrackIntegrityEntry> {
    let raw_path = track.file_path.trim();
    if raw_path.is_empty()
        || raw_path.starts_with("http://")
        || raw_path.starts_with("https://")
        || raw_path.starts_with("dap-pending://")
    {
        let mut entry = base_entry(track, "STREAM");
        entry.status = "corrupted".to_string();
        entry.status_label = "容器截断或帧损坏".to_string();
        entry.detail = "仅本地音频文件支持离线完整性校验".to_string();
        return Some(entry);
    }

    let path = Path::new(raw_path);
    if !path.is_file() {
        let mut entry = base_entry(track, "AUDIO");
        entry.status = "corrupted".to_string();
        entry.status_label = "容器截断或帧损坏".to_string();
        entry.detail = format!("本地音频文件不存在: {}", path.display());
        return Some(entry);
    }

    if let Some(sacd_track_no) = parse_sacd_track_uri(track.cue_path.as_deref()) {
        return verify_sacd_iso_track(track, path, sacd_track_no, control);
    }

    let is_cue_virtual = track
        .cue_path
        .as_deref()
        .map(str::trim)
        .is_some_and(|s| !s.is_empty());

    let kind = detect_container_kind(path);
    match kind {
        TrackContainerKind::Flac if !is_cue_virtual => verify_standalone_flac(track, path, control),
        TrackContainerKind::Flac | TrackContainerKind::Wav | TrackContainerKind::Aiff => {
            verify_pcm_or_cue_slice(track, path, kind, is_cue_virtual, control)
        }
        TrackContainerKind::Dsf => verify_dsf(track, path, control),
        TrackContainerKind::Dff => verify_dff(track, path, control),
        TrackContainerKind::Other => verify_other_container(track, path, control),
    }
}

fn reconcile_track_with_log_crcs(
    entry: &mut TrackIntegrityEntry,
    log_crcs: &HashMap<u32, Vec<String>>,
) {
    let Some(expected_list) = log_crcs.get(&entry.track_no).filter(|v| !v.is_empty()) else {
        entry.log_crc_hex = None;
        entry.log_crc_status = "noLog".to_string();
        entry.log_crc_label = String::new();
        return;
    };

    if entry.status != "corrupted" && !entry.crc32_hex.is_empty() {
        if let Some(matched) = expected_list.iter().find(|c| {
            c.eq_ignore_ascii_case(&entry.crc32_hex)
                || entry
                    .crc32_skip_null_hex
                    .as_deref()
                    .is_some_and(|sn| c.eq_ignore_ascii_case(sn))
        }) {
            entry.log_crc_hex = Some(matched.clone());
            entry.log_crc_status = "matched".to_string();
            entry.log_crc_label = "抓轨日志 CRC 吻合".to_string();
            return;
        }
    }

    entry.log_crc_hex = Some(expected_list[0].clone());
    entry.log_crc_status = "mismatch".to_string();
    entry.log_crc_label = "CRC 不一致".to_string();
}

// ============================================================================
// Public Album Integrity Verification Entrypoint
// ============================================================================

/// Verify every track of a local album strictly read-only, checking FLAC `STREAMINFO` MD5,
/// WAV/RF64/AIFF/AIFC container bounds & full PCM stream, DSF/DFF/SACD-ISO 1-bit stream
/// integrity, and cross-reconciling computed IEEE 802.3 CRC32 against EAC/XLD `.log` files.
pub fn verify_album_integrity<F>(
    db: &Database,
    album_id: &str,
    control: &IntegrityControl,
    mut on_progress: F,
) -> AppResult<AlbumIntegrityReport>
where
    F: FnMut(IntegrityProgressEvent),
{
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

    let rip_logs = read_rip_logs(&album.folder_path).unwrap_or_default();
    let rip_log_found = !rip_logs.is_empty();
    let rip_log_name = rip_logs.first().map(|l| l.file_name.clone());

    let mut log_crcs: HashMap<u32, Vec<String>> = HashMap::new();
    for log in &rip_logs {
        let parsed = parse_rip_log_track_crcs(&log.content);
        for (track_no, crc_list) in parsed {
            let slot = log_crcs.entry(track_no).or_default();
            for crc in crc_list {
                if !slot.contains(&crc) {
                    slot.push(crc);
                }
            }
        }
    }

    let total_tracks = tracks.len() as u32;
    let mut entries: Vec<TrackIntegrityEntry> = Vec::with_capacity(tracks.len());
    let mut passed_tracks: u32 = 0;
    let mut failed_tracks: u32 = 0;
    let mut log_matched_tracks: u32 = 0;
    let mut log_mismatched_tracks: u32 = 0;
    let mut cancelled = false;

    on_progress(IntegrityProgressEvent {
        running: true,
        album_id: album.id.clone(),
        current_track: String::new(),
        tracks_done: 0,
        tracks_total: total_tracks,
        progress: 0.0,
        cancelled: false,
        message: format!("开始校验专辑（共 {total_tracks} 首曲目）"),
    });

    for (idx, track) in tracks.iter().enumerate() {
        if control.is_cancelled() {
            cancelled = true;
            break;
        }

        let done_before = idx as u32;
        let progress = if total_tracks == 0 {
            0.0
        } else {
            (done_before as f64) / (total_tracks as f64)
        };
        on_progress(IntegrityProgressEvent {
            running: true,
            album_id: album.id.clone(),
            current_track: track.title.clone(),
            tracks_done: done_before,
            tracks_total: total_tracks,
            progress,
            cancelled: false,
            message: format!(
                "正在校验 {:02}/{}：{}",
                idx + 1,
                total_tracks,
                track.title
            ),
        });

        let Some(mut entry) = verify_single_track(track, control) else {
            cancelled = true;
            break;
        };

        reconcile_track_with_log_crcs(&mut entry, &log_crcs);

        if entry.status == "corrupted" {
            failed_tracks = failed_tracks.saturating_add(1);
        } else {
            passed_tracks = passed_tracks.saturating_add(1);
        }
        match entry.log_crc_status.as_str() {
            "matched" => log_matched_tracks = log_matched_tracks.saturating_add(1),
            "mismatch" => log_mismatched_tracks = log_mismatched_tracks.saturating_add(1),
            _ => {}
        }

        entries.push(entry);
    }

    let done_final = entries.len() as u32;
    let final_progress = if cancelled && total_tracks > 0 {
        ((done_final as f64) / (total_tracks as f64)).clamp(0.0, 1.0)
    } else {
        1.0
    };
    let final_message = if cancelled {
        format!("已取消完整性校验（已完成 {done_final}/{total_tracks} 首）")
    } else if failed_tracks > 0 {
        format!("校验完成：通过 {passed_tracks} 首，异常 {failed_tracks} 首")
    } else {
        format!("校验完成：全部 {passed_tracks}/{total_tracks} 首通过")
    };

    on_progress(IntegrityProgressEvent {
        running: false,
        album_id: album.id.clone(),
        current_track: String::new(),
        tracks_done: done_final,
        tracks_total: total_tracks,
        progress: final_progress,
        cancelled,
        message: final_message,
    });

    Ok(AlbumIntegrityReport {
        album_id: album.id,
        album_title: album.title,
        folder_path: album.folder_path,
        total_tracks,
        passed_tracks,
        failed_tracks,
        log_matched_tracks,
        log_mismatched_tracks,
        rip_log_found,
        rip_log_name,
        cancelled,
        analyzed_at: Utc::now().to_rfc3339(),
        tracks: entries,
    })
}

// ============================================================================
// Unit Tests
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::LocalAlbum;
    use std::io::Write;
    use tempfile::tempdir;

    fn flac_crc8(data: &[u8]) -> u8 {
        let mut crc: u8 = 0;
        for &b in data {
            crc ^= b;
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
        for &b in data {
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

    /// Build a genuine single-frame 16-bit / 44.1 kHz stereo RFC 9639 FLAC (VERBATIM subframes)
    /// with the exact supplied `streaminfo_md5`.
    fn write_synthetic_verbatim_flac_16_44k(
        path: &Path,
        left: &[i16],
        right: &[i16],
        streaminfo_md5: [u8; 16],
    ) {
        assert_eq!(left.len(), right.len());
        let block_size = left.len();
        assert_eq!(block_size, 256, "synthetic helper uses bs_code=8 (256 samples)");

        let mut frame = Vec::new();
        // Sync 0xFFF8 (fixed blocksize), bs_code=8 (256) | sr_code=9 (44.1k),
        // ch_assign=1 (2ch independent) | ss_code=4 (16-bit) | rsv=0, frame_num=0.
        frame.push(0xFF);
        frame.push(0xF8);
        frame.push((8 << 4) | 9);
        frame.push((1 << 4) | (4 << 1));
        frame.push(0x00);
        let c8 = flac_crc8(&frame);
        frame.push(c8);

        // Subframe 0 (Left): 0 pad | 000001 verbatim | 0 no-wasted => 0x02, then 256 big-endian i16
        frame.push(0x02);
        for &s in left {
            frame.extend_from_slice(&s.to_be_bytes());
        }
        // Subframe 1 (Right): verbatim 0x02, then 256 big-endian i16
        frame.push(0x02);
        for &s in right {
            frame.extend_from_slice(&s.to_be_bytes());
        }

        let c16 = flac_crc16(&frame);
        frame.extend_from_slice(&c16.to_be_bytes());

        // STREAMINFO (34 bytes)
        let mut si = [0u8; 34];
        si[0..2].copy_from_slice(&(block_size as u16).to_be_bytes());
        si[2..4].copy_from_slice(&(block_size as u16).to_be_bytes());
        let flen = frame.len() as u32;
        si[4] = ((flen >> 16) & 0xFF) as u8;
        si[5] = ((flen >> 8) & 0xFF) as u8;
        si[6] = (flen & 0xFF) as u8;
        si.copy_within(4..7, 7);

        let packed: u64 = ((44_100u64 & 0xF_FFFF) << 44)
            | (((2u64 - 1) & 0x7) << 41)
            | (((16u64 - 1) & 0x1F) << 36)
            | ((block_size as u64) & 0xF_FFFF_FFFF);
        si[10..18].copy_from_slice(&packed.to_be_bytes());
        si[18..34].copy_from_slice(&streaminfo_md5);

        let mut f = File::create(path).expect("create synthetic flac");
        f.write_all(b"fLaC").unwrap();
        // Last metadata block (0x80) | STREAMINFO (0), length 34
        f.write_all(&[0x80, 0x00, 0x00, 34]).unwrap();
        f.write_all(&si).unwrap();
        f.write_all(&frame).unwrap();
    }

    fn write_test_wav_16(path: &Path, sample_rate: u32, channels: u16, pcm_le: &[u8]) {
        let block_align = channels * 2;
        let byte_rate = sample_rate * (block_align as u32);
        let data_size = pcm_le.len() as u32;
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
        f.write_all(&16u16.to_le_bytes()).unwrap();
        f.write_all(b"data").unwrap();
        f.write_all(&data_size.to_le_bytes()).unwrap();
        f.write_all(pcm_le).unwrap();
    }

    fn seed_album(db: &Database, album_id: &str, folder: &Path, tracks: Vec<LocalTrack>) {
        let album = LocalAlbum {
            id: album_id.to_string(),
            title: "Integrity Test Album".to_string(),
            artist: "Test Artist".to_string(),
            format_badge: "FLAC".to_string(),
            sample_rate: 44_100,
            bit_depth: 16,
            folder_path: folder.to_string_lossy().into_owned(),
            track_count: tracks.len() as u32,
            ..Default::default()
        };
        db.upsert_local_album(&album).unwrap();
        db.replace_album_tracks(&album.id, &tracks).unwrap();
    }

    #[test]
    fn verify_flac_streaminfo_md5_match_and_detects_tampered_corrupted_md5() {
        assert_eq!(crc32_full(b"123456789"), 0xCBF4_3926);

        let dir = tempdir().unwrap();
        let db = Database::new_in_memory().unwrap();

        let mut left = Vec::with_capacity(256);
        let mut right = Vec::with_capacity(256);
        let mut pcm_le = Vec::with_capacity(256 * 4);
        for i in 0..256usize {
            let l = ((i as i32 * 131 - 12_000) as i16).wrapping_mul(1);
            let r = ((i as i32 * 97 - 8_000) as i16).wrapping_mul(-1);
            left.push(l);
            right.push(r);
            pcm_le.extend_from_slice(&l.to_le_bytes());
            pcm_le.extend_from_slice(&r.to_le_bytes());
        }

        let mut md5 = Md5::new();
        md5.update(&pcm_le);
        let valid_md5: [u8; 16] = md5.finalize().into();

        let flac_path = dir.path().join("01 - Pure.flac");
        write_synthetic_verbatim_flac_16_44k(&flac_path, &left, &right, valid_md5);

        let track = LocalTrack {
            id: "trk-flac-int-1".to_string(),
            album_id: "alb-flac-int".to_string(),
            disc_no: 1,
            track_no: 1,
            title: "Pure Signal".to_string(),
            artist: "Test Artist".to_string(),
            file_path: flac_path.to_string_lossy().into_owned(),
            format: "FLAC".to_string(),
            sample_rate: 44_100,
            bit_depth: 16,
            channels: 2,
            ..Default::default()
        };
        seed_album(&db, "alb-flac-int", dir.path(), vec![track]);

        let control = IntegrityControl::new();
        let mut events = Vec::new();
        let report_ok = verify_album_integrity(&db, "alb-flac-int", &control, |ev| {
            events.push(ev);
        })
        .unwrap();

        assert!(!report_ok.cancelled);
        assert_eq!(report_ok.total_tracks, 1);
        assert_eq!(report_ok.passed_tracks, 1);
        assert_eq!(report_ok.failed_tracks, 0);
        assert_eq!(report_ok.tracks[0].status, "md5Matched");
        assert_eq!(report_ok.tracks[0].status_label, "MD5 校验一致");
        assert_eq!(
            report_ok.tracks[0].embedded_md5.as_deref(),
            Some(hex::encode(valid_md5).as_str())
        );
        assert_eq!(
            report_ok.tracks[0].computed_md5,
            report_ok.tracks[0].embedded_md5
        );
        assert_eq!(report_ok.tracks[0].decoded_frames, 256);
        assert_eq!(report_ok.tracks[0].expected_frames, 256);
        assert!(!events.is_empty());

        // Flip 1 byte in STREAMINFO MD5 (at offset 4 + 4 + 18 = 26) -> MUST detect `"corrupted"`!
        let mut tampered = fs::read(&flac_path).unwrap();
        tampered[26] ^= 0xFF;
        fs::write(&flac_path, &tampered).unwrap();

        control.reset();
        let report_bad = verify_album_integrity(&db, "alb-flac-int", &control, |_| {}).unwrap();
        assert_eq!(report_bad.passed_tracks, 0);
        assert_eq!(report_bad.failed_tracks, 1);
        assert_eq!(report_bad.tracks[0].status, "corrupted");
        assert_eq!(report_bad.tracks[0].status_label, "MD5 不匹配或帧损坏");
        assert_ne!(
            report_bad.tracks[0].embedded_md5,
            report_bad.tracks[0].computed_md5
        );
    }

    #[test]
    fn verify_truncated_wav_detected_and_eac_log_crc_reconciles_match_and_mismatch() {
        let dir = tempdir().unwrap();
        let db = Database::new_in_memory().unwrap();

        // Include zero (0x0000) samples to verify BOTH full CRC32 and skip-null CRC32!
        let mut pcm1 = Vec::with_capacity(512 * 4);
        for i in 0..512usize {
            let (l, r): (i16, i16) = if i < 32 {
                (0, 0)
            } else {
                (((i * 53) as i16).wrapping_sub(7_000), ((i * 29) as i16))
            };
            pcm1.extend_from_slice(&l.to_le_bytes());
            pcm1.extend_from_slice(&r.to_le_bytes());
        }
        let expected_full_hex = format!("{:08X}", crc32_full(&pcm1));
        let expected_skip_hex = format!("{:08X}", crc32_skip_null(&pcm1));
        assert_ne!(expected_full_hex, expected_skip_hex);

        let wav1 = dir.path().join("01 - Good.wav");
        write_test_wav_16(&wav1, 44_100, 2, &pcm1);

        // Track 2: valid WAV whose log CRC will intentionally mismatch.
        let mut pcm2 = Vec::with_capacity(256 * 4);
        for i in 0..256usize {
            let s = (i as i16).wrapping_mul(111);
            pcm2.extend_from_slice(&s.to_le_bytes());
            pcm2.extend_from_slice(&s.to_le_bytes());
        }
        let wav2 = dir.path().join("02 - LogMismatch.wav");
        write_test_wav_16(&wav2, 44_100, 2, &pcm2);

        // Track 3: truncated WAV (data chunk declares 4096 bytes, physical file only keeps 512 bytes).
        let wav3 = dir.path().join("03 - Truncated.wav");
        write_test_wav_16(&wav3, 44_100, 2, &vec![0x11u8; 4096]);
        let mut raw_trunc = fs::read(&wav3).unwrap();
        raw_trunc.truncate(44 + 512);
        fs::write(&wav3, &raw_trunc).unwrap();

        // Write EAC rip log with matching skip-null CRC for Track 1 & altered CRC for Track 2.
        let log_path = dir.path().join("ExactAudioCopy.log");
        let log_text = format!(
            "Exact Audio Copy V1.6\n\n\
             Track  1\n\
                  Filename 01 - Good.wav\n\
                  Test CRC {expected_skip_hex}\n\
                  Copy CRC {expected_skip_hex}\n\
                  Copy OK\n\n\
             音轨  2\n\
                  文件名 02 - LogMismatch.wav\n\
                  复制 CRC DEADBEEF\n\
                  复制完成\n\n\
             No errors occurred\n"
        );
        fs::write(&log_path, log_text).unwrap();

        let parsed = parse_rip_log_track_crcs(&fs::read_to_string(&log_path).unwrap());
        assert_eq!(parsed.get(&1).cloned(), Some(vec![expected_skip_hex.clone()]));
        assert_eq!(parsed.get(&2).cloned(), Some(vec!["DEADBEEF".to_string()]));

        let tracks = vec![
            LocalTrack {
                id: "trk-w1".to_string(),
                album_id: "alb-wav-int".to_string(),
                disc_no: 1,
                track_no: 1,
                title: "Good WAV".to_string(),
                file_path: wav1.to_string_lossy().into_owned(),
                format: "WAV".to_string(),
                sample_rate: 44_100,
                bit_depth: 16,
                channels: 2,
                ..Default::default()
            },
            LocalTrack {
                id: "trk-w2".to_string(),
                album_id: "alb-wav-int".to_string(),
                disc_no: 1,
                track_no: 2,
                title: "Mismatch Log WAV".to_string(),
                file_path: wav2.to_string_lossy().into_owned(),
                format: "WAV".to_string(),
                sample_rate: 44_100,
                bit_depth: 16,
                channels: 2,
                ..Default::default()
            },
            LocalTrack {
                id: "trk-w3".to_string(),
                album_id: "alb-wav-int".to_string(),
                disc_no: 1,
                track_no: 3,
                title: "Truncated WAV".to_string(),
                file_path: wav3.to_string_lossy().into_owned(),
                format: "WAV".to_string(),
                sample_rate: 44_100,
                bit_depth: 16,
                channels: 2,
                ..Default::default()
            },
        ];
        seed_album(&db, "alb-wav-int", dir.path(), tracks);

        let control = IntegrityControl::new();
        let report = verify_album_integrity(&db, "alb-wav-int", &control, |_| {}).unwrap();

        assert!(report.rip_log_found);
        assert_eq!(report.rip_log_name.as_deref(), Some("ExactAudioCopy.log"));
        assert_eq!(report.total_tracks, 3);
        assert_eq!(report.passed_tracks, 2);
        assert_eq!(report.failed_tracks, 1);
        assert_eq!(report.log_matched_tracks, 1);
        assert_eq!(report.log_mismatched_tracks, 1);

        assert_eq!(report.tracks[0].status, "containerVerified");
        assert_eq!(report.tracks[0].crc32_hex, expected_full_hex);
        assert_eq!(
            report.tracks[0].crc32_skip_null_hex.as_deref(),
            Some(expected_skip_hex.as_str())
        );
        assert_eq!(report.tracks[0].log_crc_status, "matched");
        assert_eq!(report.tracks[0].log_crc_label, "抓轨日志 CRC 吻合");

        assert_eq!(report.tracks[1].status, "containerVerified");
        assert_eq!(report.tracks[1].log_crc_status, "mismatch");
        assert_eq!(report.tracks[1].log_crc_label, "CRC 不一致");
        assert_eq!(report.tracks[1].log_crc_hex.as_deref(), Some("DEADBEEF"));

        assert_eq!(report.tracks[2].status, "corrupted");
        assert_eq!(report.tracks[2].status_label, "容器截断或帧损坏");
        assert_eq!(report.tracks[2].log_crc_status, "noLog");
    }
}
