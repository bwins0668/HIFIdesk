//! Zero-dependency pure-Rust lossless stream MD5 (RFC 1321) & rip-log CRC32 (IEEE 802.3)
//! frame-level integrity verifier.
//!
//! Strictly read-only, offline, cancellable, and bounded-RAM (`< 256 KiB` working buffers):
//! - Zero external crate additions (`Cargo.toml` stays strictly locked at 47 lines).
//! - Verifies FLAC `STREAMINFO` 128-bit MD5 byte-for-byte over decoded native-bit-depth LE PCM.
//! - Verifies WAV / RF64 / AIFF / ALAC / MP3 / OGG declared vs decoded frames and computes PCM CRC32.
//! - Verifies DSF / DFF / SACD ISO container framing & payload readability without full-file buffering.
//! - Cross-checks EAC / XLD `.log` per-track `Copy CRC` / `Test CRC` / `CRC32 hash` against decoded PCM CRC32.

use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use serde::{Deserialize, Serialize};
use symphonia::core::audio::AudioBufferRef;
use symphonia::core::codecs::DecoderOptions;
use symphonia::core::errors::Error as SymphoniaError;
use symphonia::core::formats::FormatOptions;
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;
use symphonia::core::probe::Hint;

use crate::audio::sacd_iso::inspect_sacd_iso;
use crate::audio::scanner::extract_physical_path_from_uri_or_path;
use crate::db::Database;
use crate::error::{AppError, AppResult};
use crate::forensic::media_assets::scan_album_rip_logs;

pub const FORENSIC_INTEGRITY_PROGRESS_EVENT: &str = "forensic:integrity-progress";

// ============================================================================
// Pure-Rust RFC 1321 Streaming MD5 (~75 lines, zero external dependencies)
// ============================================================================

const MD5_S: [u32; 64] = [
    7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22,
    5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20,
    4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23,
    6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
];

const MD5_K: [u32; 64] = [
    0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee, 0xf57c0faf, 0x4787c62a, 0xa8304613, 0xfd469501,
    0x698098d8, 0x8b44f7af, 0xffff5bb1, 0x895cd7be, 0x6b901122, 0xfd987193, 0xa679438e, 0x49b40821,
    0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa, 0xd62f105d, 0x02441453, 0xd8a1e681, 0xe7d3fbc8,
    0x21e1cde6, 0xc33707d6, 0xf4d50d87, 0x455a14ed, 0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a,
    0xfffa3942, 0x8771f681, 0x6d9d6122, 0xfde5380c, 0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70,
    0x289b7ec6, 0xeaa127fa, 0xd4ef3085, 0x04881d05, 0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665,
    0xf4292244, 0x432aff97, 0xab9423a7, 0xfc93a039, 0x655b59c3, 0x8f0ccc92, 0xffeff47d, 0x85845dd1,
    0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1, 0xf7537e82, 0xbd3af235, 0x2ad7d2bb, 0xeb86d391,
];

#[derive(Clone)]
pub struct Rfc1321Md5 {
    state: [u32; 4],
    total_bytes: u64,
    buf: [u8; 64],
    buf_len: usize,
}

impl Default for Rfc1321Md5 {
    fn default() -> Self {
        Self::new()
    }
}

impl Rfc1321Md5 {
    pub fn new() -> Self {
        Self {
            state: [0x6745_2301, 0xefcd_ab89, 0x98ba_dcfe, 0x1032_5476],
            total_bytes: 0,
            buf: [0u8; 64],
            buf_len: 0,
        }
    }

    pub fn update(&mut self, mut input: &[u8]) {
        self.total_bytes = self.total_bytes.wrapping_add(input.len() as u64);
        if self.buf_len > 0 {
            let take = (64 - self.buf_len).min(input.len());
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&input[..take]);
            self.buf_len += take;
            input = &input[take..];
            if self.buf_len == 64 {
                let block = self.buf;
                self.compress(&block);
                self.buf_len = 0;
            }
        }
        while input.len() >= 64 {
            let mut block = [0u8; 64];
            block.copy_from_slice(&input[..64]);
            self.compress(&block);
            input = &input[64..];
        }
        if !input.is_empty() {
            self.buf[..input.len()].copy_from_slice(input);
            self.buf_len = input.len();
        }
    }

    pub fn finalize(mut self) -> [u8; 16] {
        let bit_len = self.total_bytes.wrapping_mul(8);
        self.update(&[0x80]);
        let pad_zeros = if self.buf_len <= 56 {
            56 - self.buf_len
        } else {
            120 - self.buf_len
        };
        let zeros = [0u8; 64];
        let mut rem = pad_zeros;
        while rem > 0 {
            let n = rem.min(64);
            self.update(&zeros[..n]);
            rem -= n;
        }
        self.update(&bit_len.to_le_bytes());
        let mut out = [0u8; 16];
        for (i, word) in self.state.iter().enumerate() {
            out[i * 4..(i + 1) * 4].copy_from_slice(&word.to_le_bytes());
        }
        out
    }

    #[inline]
    fn compress(&mut self, block: &[u8; 64]) {
        let mut m = [0u32; 16];
        for i in 0..16 {
            m[i] = u32::from_le_bytes([
                block[i * 4],
                block[i * 4 + 1],
                block[i * 4 + 2],
                block[i * 4 + 3],
            ]);
        }
        let [mut a, mut b, mut c, mut d] = self.state;
        for i in 0..64 {
            let (f, g) = match i {
                0..=15 => ((b & c) | ((!b) & d), i),
                16..=31 => ((d & b) | ((!d) & c), (5 * i + 1) % 16),
                32..=47 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | (!d)), (7 * i) % 16),
            };
            let next_a = a.wrapping_add(f).wrapping_add(MD5_K[i]).wrapping_add(m[g]);
            let rot = next_a.rotate_left(MD5_S[i]);
            a = d;
            d = c;
            c = b;
            b = b.wrapping_add(rot);
        }
        self.state[0] = self.state[0].wrapping_add(a);
        self.state[1] = self.state[1].wrapping_add(b);
        self.state[2] = self.state[2].wrapping_add(c);
        self.state[3] = self.state[3].wrapping_add(d);
    }
}

pub fn md5_hex(bytes: &[u8; 16]) -> String {
    let mut s = String::with_capacity(32);
    for b in bytes {
        use std::fmt::Write;
        let _ = write!(&mut s, "{b:02x}");
    }
    s
}

// ============================================================================
// Pure-Rust IEEE 802.3 Streaming CRC32 (~25 lines, zero external dependencies)
// ============================================================================

const fn build_crc32_table() -> [u32; 256] {
    let mut tbl = [0u32; 256];
    let mut i = 0usize;
    while i < 256 {
        let mut c = i as u32;
        let mut k = 0;
        while k < 8 {
            c = if c & 1 != 0 {
                0xedb8_8320 ^ (c >> 1)
            } else {
                c >> 1
            };
            k += 1;
        }
        tbl[i] = c;
        i += 1;
    }
    tbl
}

const CRC32_TABLE: [u32; 256] = build_crc32_table();

#[derive(Clone, Copy)]
pub struct IeeeCrc32 {
    crc: u32,
}

impl Default for IeeeCrc32 {
    fn default() -> Self {
        Self::new()
    }
}

impl IeeeCrc32 {
    pub const fn new() -> Self {
        Self { crc: 0xffff_ffff }
    }

    #[inline]
    pub fn update(&mut self, bytes: &[u8]) {
        let mut c = self.crc;
        for &b in bytes {
            c = CRC32_TABLE[((c ^ (b as u32)) & 0xff) as usize] ^ (c >> 8);
        }
        self.crc = c;
    }

    #[inline]
    pub const fn finalize(self) -> u32 {
        !self.crc
    }
}

// ============================================================================
// DTOs
// ============================================================================

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TrackIntegrityReport {
    pub track_id: String,
    pub track_no: u32,
    pub title: String,
    pub file_path: String,
    pub container: String,
    /// `"verified"` | `"decoded_ok"` | `"mismatch"` | `"corrupt"` | `"cancelled"`
    pub status: String,
    /// Human-readable Chinese conclusion (`MD5 校验一致` / `无内嵌 MD5 · 解码完整` / `MD5 不匹配或帧损坏` / `采样帧完整` / `DSD 采样块完整`)
    pub verdict: String,
    pub sample_rate: u32,
    pub bit_depth: u16,
    pub channels: u16,
    pub declared_frames: u64,
    pub decoded_frames: u64,
    pub corrupt_packets: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub embedded_md5: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub computed_md5: Option<String>,
    pub computed_crc32: String,
    pub computed_crc32_no_nulls: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_rip_crc: Option<String>,
    /// `"matched"` | `"mismatch"` | `"none"`
    pub rip_crc_status: String,
    pub rip_crc_label: String,
    pub detail: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AlbumIntegrityReport {
    pub album_id: String,
    pub album_title: String,
    pub total_tracks: u32,
    pub verified_count: u32,
    pub clean_decode_count: u32,
    pub rip_crc_matched_count: u32,
    pub failed_count: u32,
    pub cancelled: bool,
    pub tracks: Vec<TrackIntegrityReport>,
}

// ============================================================================
// FLAC STREAMINFO Parser & EAC/XLD Rip-Log CRC Extractor
// ============================================================================

#[derive(Debug, Clone, Copy)]
struct FlacStreamInfo {
    sample_rate: u32,
    channels: u16,
    bits_per_sample: u16,
    total_samples: u64,
    md5: [u8; 16],
}

fn parse_flac_streaminfo(path: &Path) -> Option<FlacStreamInfo> {
    let mut f = File::open(path).ok()?;
    let mut head = [0u8; 10];
    f.read_exact(&mut head).ok()?;
    // Skip leading ID3v2 tag if present before `fLaC`.
    if &head[..3] == b"ID3" {
        let size = (((head[6] & 0x7f) as u64) << 21)
            | (((head[7] & 0x7f) as u64) << 14)
            | (((head[8] & 0x7f) as u64) << 7)
            | ((head[9] & 0x7f) as u64);
        f.seek(SeekFrom::Start(10 + size)).ok()?;
    } else {
        f.seek(SeekFrom::Start(0)).ok()?;
    }

    let mut magic = [0u8; 4];
    f.read_exact(&mut magic).ok()?;
    if &magic != b"fLaC" {
        return None;
    }

    loop {
        let mut blk = [0u8; 4];
        f.read_exact(&mut blk).ok()?;
        let is_last = (blk[0] & 0x80) != 0;
        let blk_type = blk[0] & 0x7f;
        let len = ((blk[1] as usize) << 16) | ((blk[2] as usize) << 8) | (blk[3] as usize);
        if blk_type == 0 && len >= 34 {
            let mut si = [0u8; 34];
            f.read_exact(&mut si).ok()?;
            let sr = ((si[10] as u32) << 12)
                | ((si[11] as u32) << 4)
                | ((si[12] as u32) >> 4);
            let ch = (((si[12] >> 1) & 0x07) + 1) as u16;
            let bps = ((((si[12] & 0x01) as u16) << 4) | ((si[13] >> 4) as u16)) + 1;
            let total_samples = (((si[13] & 0x0f) as u64) << 32)
                | ((si[14] as u64) << 24)
                | ((si[15] as u64) << 16)
                | ((si[16] as u64) << 8)
                | (si[17] as u64);
            let mut md5 = [0u8; 16];
            md5.copy_from_slice(&si[18..34]);
            return Some(FlacStreamInfo {
                sample_rate: sr,
                channels: ch,
                bits_per_sample: bps,
                total_samples,
                md5,
            });
        }
        if is_last {
            break;
        }
        f.seek(SeekFrom::Current(len as i64)).ok()?;
    }
    None
}

/// Extract per-track 8-hex rip CRC32 hashes from EAC / XLD `.log` content.
pub fn parse_rip_log_track_crcs(log_text: &str) -> HashMap<u32, Vec<String>> {
    let mut map: HashMap<u32, Vec<String>> = HashMap::new();
    let mut current_track: Option<u32> = None;

    for raw_line in log_text.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        let lower = line.to_ascii_lowercase();

        // Detect EAC/XLD track headers: "Track  1", "Track 01", "Track 1:"
        if let Some(rest) = lower.strip_prefix("track") {
            let trimmed = rest.trim_start();
            let digits: String = trimmed.chars().take_while(|c| c.is_ascii_digit()).collect();
            if !digits.is_empty() {
                if let Ok(num) = digits.parse::<u32>() {
                    if (1..=999).contains(&num) {
                        current_track = Some(num);
                        continue;
                    }
                }
            }
        }

        let Some(tno) = current_track else {
            continue;
        };

        let is_crc_line = lower.starts_with("copy crc")
            || lower.starts_with("test crc")
            || lower.starts_with("crc32 hash");
        if is_crc_line {
            if let Some(hex) = extract_last_hex8(line) {
                let entry = map.entry(tno).or_default();
                if !entry.iter().any(|existing| existing == &hex) {
                    entry.push(hex);
                }
            }
        }
    }
    map
}

fn extract_last_hex8(line: &str) -> Option<String> {
    for tok in line.split(|c: char| !c.is_ascii_hexdigit()).rev() {
        if tok.len() == 8 && tok.chars().all(|c| c.is_ascii_hexdigit()) {
            return Some(tok.to_ascii_uppercase());
        }
    }
    None
}

fn load_album_rip_crc_map(folder: &Path) -> HashMap<u32, Vec<String>> {
    let mut combined: HashMap<u32, Vec<String>> = HashMap::new();
    for entry in scan_album_rip_logs(folder) {
        let parsed = parse_rip_log_track_crcs(&entry.content);
        for (tno, crcs) in parsed {
            let dst = combined.entry(tno).or_default();
            for c in crcs {
                if !dst.contains(&c) {
                    dst.push(c);
                }
            }
        }
    }
    combined
}

// ============================================================================
// Native PCM Extraction + Streaming Verification
// ============================================================================

#[inline]
fn f64_to_s32(v: f64) -> i32 {
    if !v.is_finite() {
        return 0;
    }
    let scaled = (v.clamp(-1.0, 1.0) * 2_147_483_648.0).round();
    scaled.clamp(i32::MIN as f64, i32::MAX as f64) as i32
}

fn feed_decoded_buffer_to_hashes(
    decoded: &AudioBufferRef<'_>,
    native_bps: u16,
    md5: &mut Rfc1321Md5,
    crc_full: &mut IeeeCrc32,
    crc_no_nulls: &mut IeeeCrc32,
    scratch: &mut Vec<u8>,
) -> u64 {
    let spec = *decoded.spec();
    let ch = spec.channels.count().max(1);
    let frames = decoded.frames();
    let bps = native_bps.clamp(8, 32) as u32;
    let bytes_per_sample = ((bps + 7) / 8).clamp(1, 4) as usize;
    let shift = 32 - bps;

    scratch.clear();
    scratch.reserve(frames * ch * bytes_per_sample);

    macro_rules! feed_with {
        ($buf:expr, $conv:expr) => {{
            let planes = $buf.planes();
            let p = planes.planes();
            for f in 0..frames {
                for c in 0..ch {
                    let s32: i32 = ($conv)(p[c][f]);
                    let native_val = s32 >> shift;
                    let le = native_val.to_le_bytes();
                    let slice = &le[..bytes_per_sample];
                    scratch.extend_from_slice(slice);
                    if native_val != 0 {
                        crc_no_nulls.update(slice);
                    }
                }
            }
        }};
    }

    match decoded {
        AudioBufferRef::S32(b) => feed_with!(b, |s: i32| s),
        AudioBufferRef::S24(b) => feed_with!(b, |s: symphonia::core::sample::i24| s.inner() << 8),
        AudioBufferRef::S16(b) => feed_with!(b, |s: i16| (s as i32) << 16),
        AudioBufferRef::S8(b) => feed_with!(b, |s: i8| (s as i32) << 24),
        AudioBufferRef::U8(b) => feed_with!(b, |s: u8| ((s as i32) - 128) << 24),
        AudioBufferRef::U16(b) => feed_with!(b, |s: u16| ((s as i32) - 32_768) << 16),
        AudioBufferRef::U24(b) => {
            feed_with!(b, |s: symphonia::core::sample::u24| ((s.inner() as i32) - 8_388_608) << 8)
        }
        AudioBufferRef::U32(b) => feed_with!(b, |s: u32| (s ^ 0x8000_0000) as i32),
        AudioBufferRef::F32(b) => feed_with!(b, |s: f32| f64_to_s32(s as f64)),
        AudioBufferRef::F64(b) => feed_with!(b, |s: f64| f64_to_s32(s)),
    }

    md5.update(scratch);
    crc_full.update(scratch);
    frames as u64
}

fn verify_dsd_container_file(
    path: &Path,
    ext_lower: &str,
    cancel: &AtomicBool,
) -> AppResult<TrackIntegrityReport> {
    let mut f = File::open(path)?;
    let file_len = f.metadata()?.len();
    let mut head = [0u8; 96];
    let head_read = f.read(&mut head)?;

    let (sample_rate, channels, data_offset, declared_payload_bytes, framing_ok, framing_note) =
        if ext_lower == "dsf" {
            if head_read < 92 || &head[0..4] != b"DSD " || &head[28..32] != b"fmt " || &head[80..84] != b"data" {
                (0, 2, 0u64, 0u64, false, "DSF 容器头标识异常".to_string())
            } else {
                let total_decl = u64::from_le_bytes(head[12..20].try_into().unwrap_or([0; 8]));
                let ch = u32::from_le_bytes(head[52..56].try_into().unwrap_or([2, 0, 0, 0])) as u16;
                let sr = u32::from_le_bytes(head[56..60].try_into().unwrap_or([0; 4]));
                let data_chunk_size = u64::from_le_bytes(head[84..92].try_into().unwrap_or([0; 8]));
                let payload = data_chunk_size.saturating_sub(12);
                let ok = total_decl <= file_len && 92u64.saturating_add(payload) <= file_len && payload > 0;
                let note = if ok {
                    format!("DSF 块头与 {payload} 字节采样载荷完整对齐")
                } else {
                    format!("DSF 文件截断：声明长度 {total_decl} / 载荷 {payload} 超出实际 {file_len} 字节")
                };
                (sr, ch.max(1), 92u64, payload, ok, note)
            }
        } else {
            // DFF (`FRM8` ... `DSD ` chunk)
            if head_read < 16 || &head[0..4] != b"FRM8" || &head[12..16] != b"DSD " {
                (0, 2, 0u64, 0u64, false, "DFF (DSDIFF) FRM8 容器头异常".to_string())
            } else {
                let frm8_size = u64::from_be_bytes(head[4..12].try_into().unwrap_or([0; 8]));
                let expected_total = 12u64.saturating_add(frm8_size);
                let ok = expected_total <= file_len && frm8_size > 16;
                let note = if ok {
                    format!("DFF FRM8 载荷完整 ({expected_total} 字节)")
                } else {
                    format!("DFF 文件截断：声明 {expected_total} 字节，实际 {file_len} 字节")
                };
                (2_822_400, 2, 16u64, frm8_size.saturating_sub(4).min(file_len.saturating_sub(16)), ok, note)
            }
        };

    f.seek(SeekFrom::Start(data_offset))?;
    let mut md5 = Rfc1321Md5::new();
    let mut crc = IeeeCrc32::new();
    let mut buf = vec![0u8; 64 * 1024];
    let mut remaining = declared_payload_bytes;
    let mut read_total = 0u64;
    let mut io_err = false;
    while remaining > 0 {
        if cancel.load(Ordering::Acquire) {
            return Ok(TrackIntegrityReport {
                file_path: path.to_string_lossy().into_owned(),
                container: ext_lower.to_ascii_uppercase(),
                status: "cancelled".to_string(),
                verdict: "已取消校验".to_string(),
                ..Default::default()
            });
        }
        let want = (remaining as usize).min(buf.len());
        match f.read(&mut buf[..want]) {
            Ok(0) => {
                io_err = true;
                break;
            }
            Ok(n) => {
                md5.update(&buf[..n]);
                crc.update(&buf[..n]);
                read_total += n as u64;
                remaining -= n as u64;
            }
            Err(_) => {
                io_err = true;
                break;
            }
        }
    }

    let ok = framing_ok && !io_err && read_total == declared_payload_bytes;
    let crc_hex = format!("{:08X}", crc.finalize());
    let computed_md5 = md5_hex(&md5.finalize());
    Ok(TrackIntegrityReport {
        file_path: path.to_string_lossy().into_owned(),
        container: ext_lower.to_ascii_uppercase(),
        status: if ok { "verified" } else { "corrupt" }.to_string(),
        verdict: if ok {
            "DSD 采样块完整".to_string()
        } else {
            "DSD 块截断或损坏".to_string()
        },
        sample_rate,
        bit_depth: 1,
        channels,
        declared_frames: declared_payload_bytes,
        decoded_frames: read_total,
        corrupt_packets: if ok { 0 } else { 1 },
        embedded_md5: None,
        computed_md5: Some(computed_md5),
        computed_crc32: crc_hex.clone(),
        computed_crc32_no_nulls: crc_hex,
        expected_rip_crc: None,
        rip_crc_status: "none".to_string(),
        rip_crc_label: String::new(),
        detail: framing_note,
        ..Default::default()
    })
}

fn parse_sacd_uri_path_and_track(raw_uri: &str) -> Option<(std::path::PathBuf, u32)> {
    let rest = raw_uri.strip_prefix("sacd-iso://")?;
    let (path_part, frag) = rest.split_once('#')?;
    let tno = frag
        .strip_prefix("track=")
        .or_else(|| frag.strip_prefix("track/"))
        .and_then(|s| s.trim().parse::<u32>().ok())?;
    Some((std::path::PathBuf::from(path_part), tno))
}

fn verify_sacd_iso_track(raw_uri: &str, cancel: &AtomicBool) -> AppResult<TrackIntegrityReport> {
    let Some((iso_path, track_no)) = parse_sacd_uri_path_and_track(raw_uri) else {
        return Err(AppError::InvalidInput(format!("无效的 SACD ISO URI: {raw_uri}")));
    };
    let info = inspect_sacd_iso(&iso_path)?;
    let tinfo = info
        .tracks
        .iter()
        .find(|t| t.track_no == track_no)
        .ok_or_else(|| AppError::NotFound(format!("SACD ISO 中不存在第 {track_no} 轨")))?;

    let start_byte = (tinfo.start_lsn as u64).saturating_mul(2048);
    let declared_bytes = (tinfo.length_lsn as u64).saturating_mul(2048);
    let mut f = File::open(&iso_path)?;
    let file_len = f.metadata()?.len();
    let bounds_ok = declared_bytes > 0 && start_byte.saturating_add(declared_bytes) <= file_len;
    f.seek(SeekFrom::Start(start_byte))?;

    let mut md5 = Rfc1321Md5::new();
    let mut crc = IeeeCrc32::new();
    let mut buf = vec![0u8; 64 * 1024];
    let mut rem = declared_bytes.min(file_len.saturating_sub(start_byte));
    let mut read_total = 0u64;
    let mut io_err = false;
    while rem > 0 {
        if cancel.load(Ordering::Acquire) {
            return Ok(TrackIntegrityReport {
                file_path: raw_uri.to_string(),
                container: "SACD ISO".to_string(),
                status: "cancelled".to_string(),
                verdict: "已取消校验".to_string(),
                ..Default::default()
            });
        }
        let want = (rem as usize).min(buf.len());
        match f.read(&mut buf[..want]) {
            Ok(0) => {
                io_err = true;
                break;
            }
            Ok(n) => {
                md5.update(&buf[..n]);
                crc.update(&buf[..n]);
                read_total += n as u64;
                rem -= n as u64;
            }
            Err(_) => {
                io_err = true;
                break;
            }
        }
    }

    let ok = bounds_ok && !io_err && read_total == declared_bytes;
    let crc_hex = format!("{:08X}", crc.finalize());
    Ok(TrackIntegrityReport {
        file_path: raw_uri.to_string(),
        track_no,
        container: "SACD ISO".to_string(),
        status: if ok { "verified" } else { "corrupt" }.to_string(),
        verdict: if ok {
            "DSD 采样块完整".to_string()
        } else {
            "DSD 块截断或损坏".to_string()
        },
        sample_rate: 2_822_400,
        bit_depth: 1,
        channels: 2,
        declared_frames: declared_bytes,
        decoded_frames: read_total,
        corrupt_packets: if ok { 0 } else { 1 },
        embedded_md5: None,
        computed_md5: Some(md5_hex(&md5.finalize())),
        computed_crc32: crc_hex.clone(),
        computed_crc32_no_nulls: crc_hex,
        expected_rip_crc: None,
        rip_crc_status: "none".to_string(),
        rip_crc_label: String::new(),
        detail: if ok {
            format!("SACD 扇区 LSN {}..+{} 读取完整", tinfo.start_lsn, tinfo.length_lsn)
        } else {
            "SACD ISO 扇区越界或读取失败".to_string()
        },
        ..Default::default()
    })
}

/// Verify a single local audio track's frame-level stream integrity (FLAC MD5, PCM/DSD completeness,
/// and optional EAC/XLD `.log` CRC32 cross-check).
pub fn verify_track_integrity(
    raw_file_path: &str,
    track_no_hint: Option<u32>,
    album_folder_hint: Option<&str>,
    cancel: &AtomicBool,
) -> AppResult<TrackIntegrityReport> {
    if raw_file_path.starts_with("sacd-iso://") {
        return verify_sacd_iso_track(raw_file_path, cancel);
    }

    let phys_path = extract_physical_path_from_uri_or_path(raw_file_path);
    if !phys_path.is_file() {
        return Err(AppError::NotFound(format!(
            "待校验音频文件不存在: {}",
            phys_path.display()
        )));
    }

    let ext_lower = phys_path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if ext_lower == "dsf" || ext_lower == "dff" {
        let mut rep = verify_dsd_container_file(&phys_path, &ext_lower, cancel)?;
        rep.file_path = raw_file_path.to_string();
        rep.track_no = track_no_hint.unwrap_or(0);
        return Ok(rep);
    }

    let flac_info = if ext_lower == "flac" {
        parse_flac_streaminfo(&phys_path)
    } else {
        None
    };

    let file = File::open(&phys_path)?;
    let mss = MediaSourceStream::new(Box::new(file), Default::default());
    let mut hint = Hint::new();
    if !ext_lower.is_empty() {
        hint.with_extension(&ext_lower);
    }
    let probed = symphonia::default::get_probe()
        .format(
            &hint,
            mss,
            &FormatOptions {
                enable_gapless: true,
                ..Default::default()
            },
            &MetadataOptions::default(),
        )
        .map_err(|e| AppError::Parse(format!("无法解析音频容器: {e}")))?;

    let mut format = probed.format;
    let track = format
        .default_track()
        .ok_or_else(|| AppError::Parse("文件中未找到音轨".to_string()))?;
    let track_id = track.id;
    let params = track.codec_params.clone();

    let sample_rate = flac_info
        .map(|s| s.sample_rate)
        .or(params.sample_rate)
        .unwrap_or(44_100);
    let bit_depth = flac_info
        .map(|s| s.bits_per_sample)
        .or_else(|| params.bits_per_sample.map(|b| b as u16))
        .unwrap_or(16);
    let channels = flac_info
        .map(|s| s.channels)
        .or_else(|| params.channels.map(|c| c.count() as u16))
        .unwrap_or(2);
    let declared_frames = flac_info
        .map(|s| s.total_samples)
        .or(params.n_frames)
        .unwrap_or(0);

    let mut decoder = symphonia::default::get_codecs()
        .make(&params, &DecoderOptions { verify: true })
        .map_err(|e| AppError::Parse(format!("无法初始化无损解码器: {e}")))?;

    let mut md5 = Rfc1321Md5::new();
    let mut crc_full = IeeeCrc32::new();
    let mut crc_no_nulls = IeeeCrc32::new();
    let mut scratch = Vec::with_capacity(64 * 1024);
    let mut decoded_frames = 0u64;
    let mut corrupt_packets = 0u32;

    loop {
        if cancel.load(Ordering::Acquire) {
            return Ok(TrackIntegrityReport {
                file_path: raw_file_path.to_string(),
                track_no: track_no_hint.unwrap_or(0),
                container: ext_lower.to_ascii_uppercase(),
                status: "cancelled".to_string(),
                verdict: "已取消校验".to_string(),
                sample_rate,
                bit_depth,
                channels,
                declared_frames,
                decoded_frames,
                ..Default::default()
            });
        }
        let packet = match format.next_packet() {
            Ok(p) => p,
            Err(SymphoniaError::IoError(ref ioe))
                if ioe.kind() == std::io::ErrorKind::UnexpectedEof =>
            {
                break;
            }
            Err(SymphoniaError::ResetRequired) => {
                decoder.reset();
                continue;
            }
            Err(_) => {
                corrupt_packets += 1;
                break;
            }
        };
        if packet.track_id() != track_id {
            continue;
        }
        match decoder.decode(&packet) {
            Ok(decoded) => {
                decoded_frames += feed_decoded_buffer_to_hashes(
                    &decoded,
                    bit_depth,
                    &mut md5,
                    &mut crc_full,
                    &mut crc_no_nulls,
                    &mut scratch,
                );
            }
            Err(SymphoniaError::DecodeError(_)) => {
                corrupt_packets += 1;
            }
            Err(_) => {
                corrupt_packets += 1;
                break;
            }
        }
    }

    let computed_md5_bytes = md5.finalize();
    let computed_md5_str = md5_hex(&computed_md5_bytes);
    let crc_full_hex = format!("{:08X}", crc_full.finalize());
    let crc_no_nulls_hex = format!("{:08X}", crc_no_nulls.finalize());

    let truncated = declared_frames > 0 && decoded_frames != declared_frames;

    let (embedded_md5_opt, status, verdict, detail) = if let Some(si) = flac_info {
        let has_md5 = si.md5.iter().any(|&b| b != 0);
        let embedded_hex = if has_md5 {
            Some(md5_hex(&si.md5))
        } else {
            None
        };
        if corrupt_packets > 0 || truncated {
            (
                embedded_hex,
                "corrupt".to_string(),
                "MD5 不匹配或帧损坏".to_string(),
                format!(
                    "检测到 {corrupt_packets} 处损坏帧，已解码 {decoded_frames} / 声明 {declared_frames} 帧"
                ),
            )
        } else if has_md5 {
            if computed_md5_bytes == si.md5 {
                (
                    embedded_hex,
                    "verified".to_string(),
                    "MD5 校验一致".to_string(),
                    format!("FLAC STREAMINFO 128-bit MD5 与逐帧 PCM 解码完全一致 ({decoded_frames} 帧)"),
                )
            } else {
                (
                    embedded_hex,
                    "mismatch".to_string(),
                    "MD5 不匹配或帧损坏".to_string(),
                    format!("STREAMINFO MD5 与实测 PCM MD5 不一致 ({decoded_frames} 帧)"),
                )
            }
        } else {
            (
                None,
                "decoded_ok".to_string(),
                "无内嵌 MD5 · 解码完整".to_string(),
                format!("FLAC 文件头未写入 MD5，全部 {decoded_frames} 帧无错解码"),
            )
        }
    } else if corrupt_packets > 0 || truncated || decoded_frames == 0 {
        (
            None,
            "corrupt".to_string(),
            "文件截断或帧损坏".to_string(),
            format!(
                "已解码 {decoded_frames} / 声明 {declared_frames} 帧，异常包 {corrupt_packets}"
            ),
        )
    } else {
        (
            None,
            "decoded_ok".to_string(),
            "采样帧完整".to_string(),
            format!("全部 {decoded_frames} 采样帧逐帧无损读取通过"),
        )
    };

    // Optional EAC / XLD `.log` CRC32 cross-check
    let mut expected_rip_crc: Option<String> = None;
    let mut rip_crc_status = "none".to_string();
    let mut rip_crc_label = String::new();
    let folder_opt = album_folder_hint
        .map(Path::new)
        .filter(|p| p.is_dir())
        .or_else(|| phys_path.parent());
    if let (Some(tno), Some(folder)) = (track_no_hint.filter(|&n| n > 0), folder_opt) {
        let crc_map = load_album_rip_crc_map(folder);
        if let Some(expected_list) = crc_map.get(&tno) {
            if let Some(primary) = expected_list.first() {
                expected_rip_crc = Some(primary.clone());
                let matched = expected_list
                    .iter()
                    .any(|e| e == &crc_full_hex || e == &crc_no_nulls_hex);
                if matched {
                    rip_crc_status = "matched".to_string();
                    rip_crc_label = "抓轨 CRC 吻合".to_string();
                } else {
                    rip_crc_status = "mismatch".to_string();
                    rip_crc_label = "CRC 不一致".to_string();
                }
            }
        }
    }

    Ok(TrackIntegrityReport {
        track_id: String::new(),
        track_no: track_no_hint.unwrap_or(0),
        title: phys_path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_string(),
        file_path: raw_file_path.to_string(),
        container: ext_lower.to_ascii_uppercase(),
        status,
        verdict,
        sample_rate,
        bit_depth,
        channels,
        declared_frames,
        decoded_frames,
        corrupt_packets,
        embedded_md5: embedded_md5_opt,
        computed_md5: Some(computed_md5_str),
        computed_crc32: crc_full_hex,
        computed_crc32_no_nulls: crc_no_nulls_hex,
        expected_rip_crc,
        rip_crc_status,
        rip_crc_label,
        detail,
    })
}

/// Cancellable track-by-track integrity audit for an entire local album.
pub fn verify_album_integrity<F>(
    db: &Database,
    album_id: &str,
    cancel: &AtomicBool,
    mut on_progress: F,
) -> AppResult<AlbumIntegrityReport>
where
    F: FnMut(u32, u32, &str),
{
    let album = db
        .get_local_album(album_id)?
        .ok_or_else(|| AppError::NotFound(format!("未找到专辑: {album_id}")))?;
    let tracks = db.get_album_tracks(album_id)?;

    // Deduplicate physical paths for monolithic CUE images so we don't hash the same 600 MB image 12 times.
    let mut seen_phys: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut targets = Vec::new();
    for tr in tracks {
        let key = if tr.file_path.starts_with("sacd-iso://") {
            tr.file_path.clone()
        } else {
            extract_physical_path_from_uri_or_path(&tr.file_path)
                .to_string_lossy()
                .to_ascii_lowercase()
        };
        if seen_phys.insert(key) {
            targets.push(tr);
        }
    }

    let total = targets.len() as u32;
    let mut results = Vec::with_capacity(targets.len());
    let mut verified_count = 0u32;
    let mut clean_decode_count = 0u32;
    let mut rip_crc_matched_count = 0u32;
    let mut failed_count = 0u32;
    let mut cancelled = false;

    for (idx, tr) in targets.iter().enumerate() {
        if cancel.load(Ordering::Acquire) {
            cancelled = true;
            break;
        }
        on_progress(idx as u32, total, &tr.title);
        let tno_hint = if tr.cue_path.is_some() {
            None
        } else {
            Some(tr.track_no)
        };
        let mut rep = match verify_track_integrity(
            &tr.file_path,
            tno_hint,
            Some(&album.folder_path),
            cancel,
        ) {
            Ok(r) => r,
            Err(err) => TrackIntegrityReport {
                file_path: tr.file_path.clone(),
                status: "corrupt".to_string(),
                verdict: "文件读取或解码失败".to_string(),
                corrupt_packets: 1,
                detail: err.to_string(),
                ..Default::default()
            },
        };
        rep.track_id = tr.id.clone();
        rep.track_no = tr.track_no;
        rep.title = tr.title.clone();

        if rep.status == "cancelled" {
            cancelled = true;
            break;
        }
        match rep.status.as_str() {
            "verified" => verified_count += 1,
            "decoded_ok" => clean_decode_count += 1,
            _ => failed_count += 1,
        }
        if rep.rip_crc_status == "matched" {
            rip_crc_matched_count += 1;
        }
        results.push(rep);
    }
    on_progress(results.len() as u32, total, "");

    Ok(AlbumIntegrityReport {
        album_id: album.id,
        album_title: album.title,
        total_tracks: total,
        verified_count,
        clean_decode_count,
        rip_crc_matched_count,
        failed_count,
        cancelled,
        tracks: results,
    })
}
