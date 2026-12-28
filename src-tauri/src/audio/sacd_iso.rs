//! Pure-Rust Scarlett Book SACD `.iso` direct reader, on-the-fly virtual `.dsf` stream reader,
//! and multi-threaded local HTTP/1.1 byte-range loopback server (`.dsf` + Bit-Exact DoP v1.1 `.wav`).
//!
//! Design guarantees (Redline #0 — Zero EQ / Zero Coloration):
//! - Zero PCM conversion, zero DSP, zero EQ, zero volume scaling, zero dithering.
//! - Direct lossless bit-exact framing from uncompressed SACD stereo DSD sectors
//!   (MSB-first byte-interleaved `L0, R0, L1, R1...`):
//!   - Virtual `.dsf`: 92-byte Sony DSF header (`28B "DSD "` + `52B "fmt "` + `12B "data"`)
//!     followed by `4096B` LSB-first Left / `4096B` LSB-first Right channel blocks via
//!     compile-time 256-entry `BIT_REVERSE_TABLE`, padding any final partial block tail with
//!     DSD silence (`0x69` MSB -> `0x96` LSB).
//!   - Virtual DoP v1.1 `.wav`: 176.4 kHz 24-bit stereo WAV/RF64 packing 2 consecutive
//!     MSB-first bytes per channel with deterministic alternating `0x05` / `0xFA` markers:
//!     `[L1, L0, marker, R1, R0, marker]`.
//! - Source `.iso` images are strictly opened read-only with zero temporary files on disk.

use std::collections::{HashMap, VecDeque};
use std::fs::File;
use std::io::{self, ErrorKind, Read, Seek, SeekFrom, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use encoding_rs::{BIG5, EUC_KR, GB18030, SHIFT_JIS};
use serde::{Deserialize, Serialize};
use tracing::{debug, warn};
use uuid::Uuid;

use crate::audio::dop_stream::{build_dop_wav_header, dop_marker_for_frame, dop_pcm_sample_rate};
use crate::error::{AppError, AppResult};

/// URI prefix stored in virtual track `cue_path` fields to reference a 1-based SACD ISO track.
pub const SACD_TRACK_URI_PREFIX: &str = "sacd-iso://track/";

/// Default SACD DSD64 sampling frequency (64 × 44.1 kHz = 2,822,400 Hz).
const SACD_DEFAULT_SAMPLE_RATE: u32 = 2_822_400;

/// Logical Sector Number (LSN) of the primary Scarlett Book Master TOC (`SACDMTOC`).
const MASTER_TOC_LSN: u32 = 510;

/// Upper bound (exclusive) for fallback sector scan locating `TWOCHTOC` / `MULCHTOC`.
const FALLBACK_SCAN_END_LSN: u32 = 768;

/// Standard ISO-9660 / SACD user payload size per logical sector.
const SECTOR_PAYLOAD_BYTES: usize = 2048;

/// Raw DVD-R / PS3 SACD dump sector size (12-byte header + 2048-byte payload + 4-byte EDC).
const RAW_SECTOR_2064_BYTES: u64 = 2064;
const RAW_SECTOR_2064_HEADER_SKIP: u64 = 12;

/// Maximum Area TOC sectors read into memory during inspection (512 × 2 KiB = 1 MiB).
const MAX_AREA_TOC_SECTORS: usize = 512;

/// Default Area TOC scan window if both `area_1_toc_size` and `TWOCHTOC.size` are zero.
const DEFAULT_AREA_TOC_SECTORS: usize = 32;

/// Maximum tracks per Scarlett Book area.
const MAX_SACD_TRACKS: usize = 255;

/// Sony DSF header size: 28B `"DSD "` + 52B `"fmt "` + 12B `"data"`.
const DSF_HEADER_BYTES: usize = 92;

/// Sony DSF standard block size per channel.
const DSF_BLOCK_SIZE_PER_CHANNEL: usize = 4096;

/// Stereo DSF superblock size (`4096B` Left + `4096B` Right).
const DSF_SUPERBLOCK_BYTES: usize = DSF_BLOCK_SIZE_PER_CHANNEL * 2;

/// Number of 2048-byte stereo SACD sectors required to fill one 8192-byte DSF superblock.
const SECTORS_PER_DSF_SUPERBLOCK: usize = 4;

/// Stereo DSD bytes per channel contained in one 2048-byte SACD audio sector.
const DSD_BYTES_PER_CHANNEL_PER_SECTOR: usize = SECTOR_PAYLOAD_BYTES / 2;

/// Number of DoP v1.1 stereo frames per 2048-byte SACD audio sector (1024 bytes/ch ÷ 2 bytes/frame).
const DOP_FRAMES_PER_SECTOR: u64 = 512;

/// Stereo 24-bit DoP v1.1 bytes per PCM frame (`2 channels × 3 bytes`).
const DOP_STEREO_FRAME_BYTES: u64 = 6;

/// Standard DSD silence byte in MSB-first bit order (`0110_1001`).
const DSD_SILENCE_MSB: u8 = 0x69;

/// DSD silence byte in LSB-first bit order (`1001_0110`, i.e., `BIT_REVERSE_TABLE[0x69]`).
const DSD_SILENCE_LSB: u8 = BIT_REVERSE_TABLE[DSD_SILENCE_MSB as usize];

/// Clear user-facing error returned when opening a DST-compressed SACD ISO for direct playback.
const DST_UNSUPPORTED_ERROR_MSG: &str =
    "该 SACD ISO 采用 DST 压缩编码，暂不支持免解压直放，请使用未压缩 DSD 源盘";

const MAX_HTTP_HEADER_BYTES: usize = 16 * 1024;
const MAX_HTTP_HEADER_READ_DEADLINE: Duration = Duration::from_secs(5);
const MAX_REGISTERED_STREAMS: usize = 32;
const DOP_BATCH_SECTORS: usize = 16;
const TCP_WRITE_POLL_TIMEOUT: Duration = Duration::from_millis(250);

#[inline]
fn be_u16(slice: &[u8], offset: usize) -> u16 {
    u16::from_be_bytes([slice[offset], slice[offset + 1]])
}

#[inline]
fn be_u32(slice: &[u8], offset: usize) -> u32 {
    u32::from_be_bytes([
        slice[offset],
        slice[offset + 1],
        slice[offset + 2],
        slice[offset + 3],
    ])
}

const fn build_bit_reverse_table() -> [u8; 256] {
    let mut table = [0u8; 256];
    let mut i = 0usize;
    while i < 256 {
        table[i] = (i as u8).reverse_bits();
        i += 1;
    }
    table
}

/// Compile-time 256-entry lookup table reversing bit order within each byte (MSB-first <-> LSB-first).
const BIT_REVERSE_TABLE: [u8; 256] = build_bit_reverse_table();

/// Reverse the bit order of a single DSD byte (`MSB-first` <-> `LSB-first`) via `BIT_REVERSE_TABLE`.
#[inline]
pub fn bit_reverse_byte(b: u8) -> u8 {
    BIT_REVERSE_TABLE[b as usize]
}

/// Metadata for a single 2-channel stereo track inside a Scarlett Book SACD `.iso`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SacdIsoTrackInfo {
    pub track_no: u32,
    pub title: String,
    pub artist: String,
    pub start_lsn: u32,
    pub length_lsn: u32,
    pub duration_secs: f64,
    pub isrc: Option<String>,
}

/// Disc-level and 2-channel stereo area metadata parsed from a Scarlett Book SACD `.iso`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SacdIsoInfo {
    pub iso_path: String,
    pub album_title: String,
    pub artist: String,
    pub catalog_number: String,
    pub year: Option<u16>,
    pub sample_rate: u32,
    pub is_dst_compressed: bool,
    pub has_multichannel_area: bool,
    pub tracks: Vec<SacdIsoTrackInfo>,
}

/// Format a virtual SACD ISO track reference URI (e.g., `sacd-iso://track/1`).
pub fn format_sacd_track_uri(track_no: u32) -> String {
    format!("{}{}", SACD_TRACK_URI_PREFIX, track_no)
}

/// Parse a virtual SACD ISO track reference URI into its 1-based track number.
pub fn parse_sacd_track_uri(cue_path: Option<&str>) -> Option<u32> {
    let raw = cue_path?.trim();
    let prefix_len = SACD_TRACK_URI_PREFIX.len();
    let prefix = raw.get(..prefix_len)?;
    if !prefix.eq_ignore_ascii_case(SACD_TRACK_URI_PREFIX) {
        return None;
    }
    let rest = raw[prefix_len..].trim().trim_end_matches('/');
    if rest.is_empty() {
        return None;
    }
    let track_no = rest.parse::<u32>().ok()?;
    (track_no > 0).then_some(track_no)
}

/// Physical sector framing of an SACD `.iso` file (`2048B` standard or `2064B` raw dump).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SectorLayout {
    sector_size: u64,
    header_skip: u64,
}

impl SectorLayout {
    const STANDARD_2048: Self = Self {
        sector_size: SECTOR_PAYLOAD_BYTES as u64,
        header_skip: 0,
    };

    const RAW_2064: Self = Self {
        sector_size: RAW_SECTOR_2064_BYTES,
        header_skip: RAW_SECTOR_2064_HEADER_SKIP,
    };

    #[inline]
    fn sector_payload_offset(self, lsn: u32) -> Option<u64> {
        (lsn as u64)
            .checked_mul(self.sector_size)?
            .checked_add(self.header_skip)
    }

    #[inline]
    fn total_sectors(self, file_len: u64) -> u64 {
        let min_end = self.header_skip + SECTOR_PAYLOAD_BYTES as u64;
        if file_len < min_end {
            return 0;
        }
        let full = file_len / self.sector_size;
        let rem = file_len % self.sector_size;
        if rem >= min_end {
            full + 1
        } else {
            full
        }
    }
}

/// Quickly check whether `path` is a `.iso` file containing a Scarlett Book `"SACDMTOC"`
/// header at LSN 510 (in either 2048-byte or 2064-byte sector layout).
pub fn is_sacd_iso_file(path: &Path) -> bool {
    let has_iso_ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.eq_ignore_ascii_case("iso"))
        .unwrap_or(false);
    if !has_iso_ext {
        return false;
    }

    let Ok(mut file) = File::open(path) else {
        return false;
    };
    let Ok(meta) = file.metadata() else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }

    detect_sector_layout(&mut file, meta.len()).is_some()
}

/// Detect 2048B or 2064B SACD sector layout by verifying `"SACDMTOC"` at LSN 510.
fn detect_sector_layout(file: &mut File, file_len: u64) -> Option<SectorLayout> {
    for layout in [SectorLayout::STANDARD_2048, SectorLayout::RAW_2064] {
        let Some(offset) = layout.sector_payload_offset(MASTER_TOC_LSN) else {
            continue;
        };
        if offset.saturating_add(8) > file_len {
            continue;
        }
        let mut magic = [0u8; 8];
        if read_exact_at(file, offset, &mut magic).is_ok() && &magic == b"SACDMTOC" {
            return Some(layout);
        }
    }
    None
}

/// Inspect a Scarlett Book SACD `.iso` file and return disc metadata + 2-channel stereo tracks.
///
/// Rejects non-SACD `.iso` images cleanly with `AppError::InvalidInput`.
pub fn inspect_sacd_iso(path: &Path) -> AppResult<SacdIsoInfo> {
    let (info, _layout) = inspect_sacd_iso_with_layout(path)?;
    Ok(info)
}

fn inspect_sacd_iso_with_layout(path: &Path) -> AppResult<(SacdIsoInfo, SectorLayout)> {
    let mut file = File::open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(AppError::InvalidInput(format!(
            "路径 '{}' 不是有效的 SACD ISO 文件",
            path.display()
        )));
    }
    let file_len = meta.len();

    let layout = detect_sector_layout(&mut file, file_len).ok_or_else(|| {
        AppError::InvalidInput(format!(
            "文件 '{}' 不是有效的 Scarlett Book SACD ISO（LSN 510 处未找到 SACDMTOC）",
            path.display()
        ))
    })?;
    let total_sectors = layout.total_sectors(file_len);

    // 1. Parse Master TOC (`SACDMTOC` at LSN 510).
    let mtoc = read_sector(&mut file, layout, MASTER_TOC_LSN)?;
    if &mtoc[0..8] != b"SACDMTOC" {
        return Err(AppError::InvalidInput(format!(
            "文件 '{}' Master TOC 签名校验失败",
            path.display()
        )));
    }

    let album_catalog = extract_ascii_field(&mtoc[24..40]);
    let disc_catalog = extract_ascii_field(&mtoc[86..102]);
    let catalog_number = if !album_catalog.is_empty() {
        album_catalog
    } else {
        disc_catalog
    };

    let area_1_toc_1_start = be_u32(&mtoc, 64);
    let area_1_toc_2_start = be_u32(&mtoc, 68);
    let area_2_toc_1_start = be_u32(&mtoc, 72);
    let area_1_toc_size = be_u16(&mtoc, 82);

    let raw_year = be_u16(&mtoc, 118);
    let year = (1900..=2100).contains(&raw_year).then_some(raw_year);

    // Character set codes for up to 8 Master Text locales at bytes 134..166 (4 bytes each).
    let mut master_charsets = [0u8; 8];
    for (idx, cs) in master_charsets.iter_mut().enumerate() {
        *cs = mtoc[134 + idx * 4 + 2];
    }

    // 2. Parse optional Master Text (`SACDText`) in LSN 511..519 for album title & artist.
    let (mut album_title, mut album_artist) =
        read_master_text(&mut file, layout, total_sectors, &master_charsets);

    // 3. Locate `TWOCHTOC` and detect multichannel area (`area_2_toc_1_start` / `MULCHTOC`).
    let mut has_multichannel_area = area_2_toc_1_start > 0;
    let mut twoch_toc_lsn: Option<u32> = None;

    for candidate in [area_1_toc_1_start, area_1_toc_2_start] {
        if candidate > 0 && (candidate as u64) < total_sectors {
            if let Ok(sec) = read_sector(&mut file, layout, candidate) {
                if &sec[0..8] == b"TWOCHTOC" {
                    twoch_toc_lsn = Some(candidate);
                    break;
                }
            }
        }
    }

    // Fallback scan over sectors 510..768 to locate `TWOCHTOC` (if missing) and detect `MULCHTOC`.
    if twoch_toc_lsn.is_none() || !has_multichannel_area {
        let scan_end = (FALLBACK_SCAN_END_LSN as u64).min(total_sectors) as u32;
        for lsn in MASTER_TOC_LSN..scan_end {
            let mut sig = [0u8; 8];
            let Some(off) = layout.sector_payload_offset(lsn) else {
                break;
            };
            if off.saturating_add(8) > file_len {
                break;
            }
            if read_exact_at(&mut file, off, &mut sig).is_err() {
                break;
            }
            if twoch_toc_lsn.is_none() && &sig == b"TWOCHTOC" {
                twoch_toc_lsn = Some(lsn);
            } else if &sig == b"MULCHTOC" {
                has_multichannel_area = true;
            }
            if twoch_toc_lsn.is_some() && has_multichannel_area {
                break;
            }
        }
    }

    let twoch_lsn = twoch_toc_lsn.ok_or_else(|| {
        if has_multichannel_area {
            AppError::InvalidInput(
                "该 SACD ISO 仅包含多声道区（缺少 2ch TWOCHTOC 立体声区），暂不支持直接播放"
                    .into(),
            )
        } else {
            AppError::InvalidInput(format!(
                "无法在 SACD ISO '{}' 中定位 TWOCHTOC 立体声目录区",
                path.display()
            ))
        }
    })?;

    // 4. Parse `TWOCHTOC` header sector.
    let twoch_sec = read_sector(&mut file, layout, twoch_lsn)?;
    if &twoch_sec[0..8] != b"TWOCHTOC" {
        return Err(AppError::InvalidInput(
            "SACD ISO 立体声目录区 (TWOCHTOC) 签名无效".into(),
        ));
    }

    let twoch_declared_size = be_u16(&twoch_sec, 10);
    let raw_rate_field = be_u32(&twoch_sec, 16);
    let sample_rate = resolve_sacd_sample_rate(raw_rate_field);
    let is_dst_compressed = detect_dst_compression(twoch_sec[20], twoch_sec[21]);
    let declared_track_count = twoch_sec[69] as usize;
    let area_charset = twoch_sec[88 + 2];
    let track_text_offset = be_u16(&twoch_sec, 128);

    // Determine how many contiguous Area TOC sectors to load.
    let available_from_twoch = total_sectors.saturating_sub(twoch_lsn as u64) as usize;
    let mut toc_sector_count = (area_1_toc_size.max(twoch_declared_size)) as usize;
    if toc_sector_count == 0 {
        toc_sector_count = DEFAULT_AREA_TOC_SECTORS;
    }
    if track_text_offset > 0 {
        toc_sector_count = toc_sector_count.max((track_text_offset as usize).saturating_add(4));
    }
    toc_sector_count = toc_sector_count
        .clamp(1, MAX_AREA_TOC_SECTORS)
        .min(available_from_twoch.max(1));

    let mut toc_sectors: Vec<[u8; SECTOR_PAYLOAD_BYTES]> = Vec::with_capacity(toc_sector_count);
    toc_sectors.push(twoch_sec);
    for rel in 1..toc_sector_count {
        let lsn = twoch_lsn.saturating_add(rel as u32);
        match read_sector(&mut file, layout, lsn) {
            Ok(sec) => toc_sectors.push(sec),
            Err(_) => break,
        }
    }

    // 5. Locate `SACDTRL1`, optional `SACDTRL2`, optional `SACDTTxt`/`SACDTTXT`, and `SACD_IGL`.
    let mut trl1_idx: Option<usize> = None;
    let mut trl2_idx: Option<usize> = None;
    let mut ttxt_idx: Option<usize> = None;
    let mut igl_idx: Option<usize> = None;

    for (idx, sec) in toc_sectors.iter().enumerate().skip(1) {
        let sig = &sec[0..8];
        if trl1_idx.is_none() && sig.eq_ignore_ascii_case(b"SACDTRL1") {
            trl1_idx = Some(idx);
        } else if trl2_idx.is_none() && sig.eq_ignore_ascii_case(b"SACDTRL2") {
            trl2_idx = Some(idx);
        } else if ttxt_idx.is_none() && sig.eq_ignore_ascii_case(b"SACDTTXT") {
            ttxt_idx = Some(idx);
        } else if igl_idx.is_none() && sig.eq_ignore_ascii_case(b"SACD_IGL") {
            igl_idx = Some(idx);
        }
    }

    // Also honor explicit `track_text_offset` from `TWOCHTOC` if within loaded TOC sectors.
    if ttxt_idx.is_none() && track_text_offset > 0 {
        let idx = track_text_offset as usize;
        if let Some(sec) = toc_sectors.get(idx) {
            if sec[0..8].eq_ignore_ascii_case(b"SACDTTXT") {
                ttxt_idx = Some(idx);
            }
        }
    }

    let trl1 = trl1_idx
        .and_then(|idx| toc_sectors.get(idx))
        .ok_or_else(|| {
            AppError::InvalidInput(format!(
                "无法在 SACD ISO '{}' 立体声目录区找到音轨偏移表 (SACDTRL1)",
                path.display()
            ))
        })?;

    let trl2 = trl2_idx.and_then(|idx| toc_sectors.get(idx));

    // Determine effective track count (honor `TWOCHTOC.track_count`, or infer from `SACDTRL1`).
    let track_count = if declared_track_count > 0 {
        declared_track_count.min(MAX_SACD_TRACKS)
    } else {
        infer_track_count_from_trl1(trl1)
    };

    if track_count == 0 {
        return Err(AppError::InvalidInput(format!(
            "SACD ISO '{}' 立体声目录区不包含有效音轨",
            path.display()
        )));
    }

    // Parse optional `SACDTTxt` / `SACDTTXT` multi-sector block.
    let preferred_charset = if area_charset != 0 {
        area_charset
    } else {
        master_charsets[0]
    };
    let track_texts = ttxt_idx
        .map(|start_idx| {
            let block = collect_ttxt_block(&toc_sectors, start_idx);
            parse_sacd_ttxt(&block, track_count, preferred_charset)
        })
        .unwrap_or_default();

    // Parse optional `SACD_IGL` ISRC table (spans up to 2 sectors).
    let track_isrcs = igl_idx
        .map(|start_idx| parse_sacd_igl(&toc_sectors, start_idx, track_count))
        .unwrap_or_default();

    // Build final `SacdIsoTrackInfo` list.
    let bytes_per_sec = (sample_rate as f64) * 2.0 / 8.0;
    let mut tracks: Vec<SacdIsoTrackInfo> = Vec::with_capacity(track_count);

    for t in 0..track_count {
        let start_off = 8 + t * 4;
        let len_off = 8 + MAX_SACD_TRACKS * 4 + t * 4;
        let start_lsn = be_u32(trl1, start_off);
        let length_lsn = be_u32(trl1, len_off);

        if length_lsn == 0 {
            continue;
        }

        let trl2_duration = trl2.and_then(|sec| parse_trl2_track_duration(sec, t));
        let duration_secs = trl2_duration.unwrap_or_else(|| {
            if bytes_per_sec > 0.0 {
                (length_lsn as f64 * SECTOR_PAYLOAD_BYTES as f64) / bytes_per_sec
            } else {
                0.0
            }
        });

        let track_no = (t + 1) as u32;
        let (parsed_title, parsed_artist) = track_texts
            .get(t)
            .cloned()
            .unwrap_or((None, None));

        let title = parsed_title
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| format!("Track {:02}", track_no));

        let artist = parsed_artist
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| album_artist.clone());

        let isrc = track_isrcs.get(t).cloned().flatten();

        tracks.push(SacdIsoTrackInfo {
            track_no,
            title,
            artist,
            start_lsn,
            length_lsn,
            duration_secs,
            isrc,
        });
    }

    if tracks.is_empty() {
        return Err(AppError::InvalidInput(format!(
            "SACD ISO '{}' 未解析出任何可播放的立体声音轨",
            path.display()
        )));
    }

    // Fallback album title to ISO filename stem; fallback disc artist to first non-empty track artist.
    if album_title.is_empty() {
        album_title = path
            .file_stem()
            .and_then(|s| s.to_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("SACD Album")
            .to_string();
    }
    if album_artist.is_empty() {
        if let Some(first_artist) = tracks
            .iter()
            .map(|t| t.artist.trim())
            .find(|a| !a.is_empty())
        {
            album_artist = first_artist.to_string();
        }
    }

    let info = SacdIsoInfo {
        iso_path: path.to_string_lossy().into_owned(),
        album_title,
        artist: album_artist,
        catalog_number,
        year,
        sample_rate,
        is_dst_compressed,
        has_multichannel_area,
        tracks,
    };

    Ok((info, layout))
}

/// Resolve DSD sampling frequency from `TWOCHTOC` bytes `16..20`, defaulting to `2_822_400` Hz.
///
/// Supports both synthetic `TWOCHTOC` layouts storing explicit DSD sample rate (e.g. `2_822_400`)
/// in bytes `16..20` AND standard Scarlett Book discs where bytes `16..20` store `max_byte_rate`
/// (`~705_600` bytes/sec) while byte `20` stores `sample_frequency = 0x04` (`64 × 44.1 kHz`).
fn resolve_sacd_sample_rate(raw_16_20: u32) -> u32 {
    match raw_16_20 {
        2_822_400 | 5_644_800 | 11_289_600 | 3_072_000 | 6_144_000 | 12_288_000 => raw_16_20,
        _ => SACD_DEFAULT_SAMPLE_RATE,
    }
}

/// Detect DST lossless compression vs uncompressed DSD from `TWOCHTOC` bytes `20` and `21`.
///
/// Handles both:
/// - Scarlett Book standard (`byte 20 == 0x04` = `64fs` sample_frequency; `byte 21 & 0x0F` is
///   `frame_format`: `0` = DST, `2` = DSD 3-in-14, `3` = DSD 3-in-16).
/// - Simplified layout (`byte 20` directly holds `frame_format`: `0` = DST, `2` or `3` = DSD).
fn detect_dst_compression(byte20: u8, byte21: u8) -> bool {
    if byte20 == 4 {
        // Real Scarlett Book: byte 20 is `sample_frequency = 4` (2.8224 MHz), byte 21 low nibble is `frame_format`.
        let ff = byte21 & 0x0F;
        ff == 0
    } else if byte20 == 2 || byte20 == 3 {
        false
    } else if byte20 == 0 {
        // If byte 21 explicitly signals uncompressed DSD 3-in-14 / 3-in-16, honor it; otherwise DST.
        let ff21 = byte21 & 0x0F;
        !(ff21 == 2 || ff21 == 3)
    } else {
        // Fallback: inspect low nibble of byte 21.
        (byte21 & 0x0F) == 0
    }
}

fn infer_track_count_from_trl1(trl1: &[u8; SECTOR_PAYLOAD_BYTES]) -> usize {
    let mut count = 0usize;
    for t in 0..MAX_SACD_TRACKS {
        let start_off = 8 + t * 4;
        let len_off = 8 + MAX_SACD_TRACKS * 4 + t * 4;
        let start_lsn = be_u32(trl1, start_off);
        let length_lsn = be_u32(trl1, len_off);
        if start_lsn == 0 && length_lsn == 0 {
            break;
        }
        count = t + 1;
    }
    count
}

fn parse_trl2_track_duration(trl2: &[u8; SECTOR_PAYLOAD_BYTES], track_idx: usize) -> Option<f64> {
    if track_idx >= MAX_SACD_TRACKS {
        return None;
    }
    let off = 8 + MAX_SACD_TRACKS * 4 + track_idx * 4;
    let mm = trl2[off];
    let ss = trl2[off + 1];
    let ff = trl2[off + 2];
    if ss >= 60 || ff >= 75 || (mm == 0 && ss == 0 && ff == 0) {
        return None;
    }
    Some((mm as f64) * 60.0 + (ss as f64) + (ff as f64) / 75.0)
}

fn read_master_text(
    file: &mut File,
    layout: SectorLayout,
    total_sectors: u64,
    charsets: &[u8; 8],
) -> (String, String) {
    for locale_idx in 0..8usize {
        let lsn = MASTER_TOC_LSN + 1 + locale_idx as u32;
        if (lsn as u64) >= total_sectors {
            break;
        }
        let Ok(sec) = read_sector(file, layout, lsn) else {
            continue;
        };
        if !sec[0..8].eq_ignore_ascii_case(b"SACDTEXT") {
            continue;
        }
        let charset = charsets[locale_idx];
        let album_title = read_sector_cstr_at_u16(&sec, 16, 48, charset)
            .or_else(|| read_sector_cstr_at_u16(&sec, 32, 48, charset))
            .unwrap_or_default();
        let album_artist = read_sector_cstr_at_u16(&sec, 18, 48, charset)
            .or_else(|| read_sector_cstr_at_u16(&sec, 34, 48, charset))
            .unwrap_or_default();
        if !album_title.is_empty() || !album_artist.is_empty() {
            return (album_title, album_artist);
        }
    }
    (String::new(), String::new())
}

fn read_sector_cstr_at_u16(
    sec: &[u8; SECTOR_PAYLOAD_BYTES],
    ptr_offset: usize,
    min_pos: usize,
    charset: u8,
) -> Option<String> {
    let pos = u16::from_be_bytes(sec[ptr_offset..ptr_offset + 2].try_into().ok()?) as usize;
    if pos < min_pos || pos >= sec.len() {
        return None;
    }
    let slice = &sec[pos..];
    let end = slice.iter().position(|&b| b == 0).unwrap_or(slice.len());
    decode_sacd_text(&slice[..end], charset)
}

fn is_known_toc_signature(sig: &[u8]) -> bool {
    sig.len() >= 8
        && (sig[0..8].eq_ignore_ascii_case(b"SACDTRL1")
            || sig[0..8].eq_ignore_ascii_case(b"SACDTRL2")
            || sig[0..8].eq_ignore_ascii_case(b"SACDTTXT")
            || sig[0..8].eq_ignore_ascii_case(b"SACD_IGL")
            || sig[0..8].eq_ignore_ascii_case(b"SACD_ACC")
            || sig[0..8].eq_ignore_ascii_case(b"SACD_IND")
            || sig[0..8].eq_ignore_ascii_case(b"TWOCHTOC")
            || sig[0..8].eq_ignore_ascii_case(b"MULCHTOC"))
}

fn collect_ttxt_block(toc_sectors: &[[u8; SECTOR_PAYLOAD_BYTES]], start_idx: usize) -> Vec<u8> {
    // u16 offsets inside SACDTTxt address at most 65,535 bytes (32 sectors).
    let max_sectors = 32usize;
    let mut out = Vec::with_capacity(SECTOR_PAYLOAD_BYTES * 2);
    if let Some(first) = toc_sectors.get(start_idx) {
        out.extend_from_slice(first);
    }
    for sec in toc_sectors
        .iter()
        .skip(start_idx + 1)
        .take(max_sectors - 1)
    {
        if is_known_toc_signature(&sec[0..8]) {
            break;
        }
        out.extend_from_slice(sec);
    }
    out
}

#[inline]
fn is_track_text_type(b: u8) -> bool {
    (0x01..=0x07).contains(&b) || (0x81..=0x87).contains(&b)
}

fn parse_sacd_ttxt(
    block: &[u8],
    track_count: usize,
    charset: u8,
) -> Vec<(Option<String>, Option<String>)> {
    let mut results = vec![(None, None); track_count];
    if block.len() < 8 + track_count * 2 {
        return results;
    }

    let mut positions = Vec::with_capacity(track_count);
    for t in 0..track_count {
        let off = 8 + t * 2;
        let pos = u16::from_be_bytes([block[off], block[off + 1]]) as usize;
        positions.push(pos);
    }

    for t in 0..track_count {
        let pos = positions[t];
        if pos < 8 + track_count * 2 || pos >= block.len() {
            continue;
        }

        // Upper bound for this track's text record is the next strictly greater track offset.
        let end = positions
            .iter()
            .copied()
            .filter(|&p| p > pos && p <= block.len())
            .min()
            .unwrap_or(block.len());

        let slice = &block[pos..end];
        results[t] = parse_ttxt_track_record(slice, charset);
    }

    results
}

fn parse_ttxt_track_record(slice: &[u8], charset: u8) -> (Option<String>, Option<String>) {
    if slice.is_empty() {
        return (None, None);
    }

    let mut cur = 0usize;
    let mut structured_items = false;

    if slice.len() >= 6 && slice[0] == 0 && slice[1] == 0 && slice[2] == 0 {
        // Standard Scarlett Book 4-byte item header (`00 00 00 <count/reserved>`).
        cur = 4;
        structured_items = true;
    } else if slice.len() >= 7
        && slice[0] > 0
        && slice[1] == 0
        && slice[2] == 0
        && slice[3] == 0
        && is_track_text_type(slice[4])
    {
        // Alternate 4-byte header (`<count> 00 00 00`) regardless of item pad byte (0x00 or 0x20).
        cur = 4;
        structured_items = true;
    } else if slice.len() >= 4
        && (1..=31).contains(&slice[0])
        && is_track_text_type(slice[1])
    {
        // Compact 1-byte item count header (`<count> <item_type> <pad_byte> <cstr...> 0x00`).
        cur = 1;
        structured_items = true;
    } else if slice.len() >= 3
        && slice[2] != 0
        && (((0x01..=0x07).contains(&slice[0]) && !is_track_text_type(slice[1]))
            || ((0x81..=0x87).contains(&slice[0]) && (slice[1] == 0x00 || slice[1] == 0x20)))
    {
        // Direct typed items without count header: `[item_type, pad_byte, cstr..., 0x00]`.
        cur = 0;
        structured_items = true;
    }

    if !structured_items {
        // Fallback: plain NUL-terminated title string directly at `pos`.
        let end = slice.iter().position(|&b| b == 0).unwrap_or(slice.len());
        let title = decode_sacd_text(&slice[..end], charset);
        return (title, None);
    }

    let mut title: Option<String> = None;
    let mut performer: Option<String> = None;

    while cur < slice.len() {
        let item_type = slice[cur];
        if !is_track_text_type(item_type) {
            break;
        }
        // Unconditionally skip the 2-byte Scarlett Book item prefix `[item_type, pad_byte]`
        // (pad_byte is 0x00 in spec, or 0x20 / non-zero reserved byte on some real discs).
        if cur + 2 > slice.len() {
            break;
        }
        cur += 2;
        let str_len = slice[cur..]
            .iter()
            .position(|&b| b == 0)
            .unwrap_or(slice.len() - cur);
        let text = decode_sacd_text(&slice[cur..cur + str_len], charset);
        cur += str_len;
        if cur < slice.len() && slice[cur] == 0 {
            cur += 1; // NUL terminator
        }

        match item_type {
            0x01 if title.is_none() => title = text,
            0x02 if performer.is_none() => performer = text,
            _ => {}
        }

        // Skip up to 3 bytes of 4-byte alignment padding between items of the same track.
        let mut pad_skipped = 0usize;
        while cur < slice.len() && slice[cur] == 0 && pad_skipped < 3 {
            cur += 1;
            pad_skipped += 1;
        }
        if cur < slice.len() && slice[cur] == 0 {
            break;
        }
    }

    (title, performer)
}

fn parse_sacd_igl(
    toc_sectors: &[[u8; SECTOR_PAYLOAD_BYTES]],
    start_idx: usize,
    track_count: usize,
) -> Vec<Option<String>> {
    let mut buf = Vec::with_capacity(SECTOR_PAYLOAD_BYTES * 2);
    if let Some(s0) = toc_sectors.get(start_idx) {
        buf.extend_from_slice(s0);
    }
    if let Some(s1) = toc_sectors.get(start_idx + 1) {
        if !is_known_toc_signature(&s1[0..8]) {
            buf.extend_from_slice(s1);
        }
    }

    let mut out = vec![None; track_count];
    for (t, slot) in out.iter_mut().enumerate() {
        let off = 8 + t * 12;
        if off + 12 > buf.len() {
            break;
        }
        let raw = extract_ascii_field(&buf[off..off + 12]);
        let valid = raw.len() >= 5
            && raw.bytes().all(|b| b.is_ascii_alphanumeric())
            && raw.bytes().any(|b| b != b'0');
        if valid {
            *slot = Some(raw);
        }
    }
    out
}

fn extract_ascii_field(bytes: &[u8]) -> String {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    let cleaned: String = bytes[..end]
        .iter()
        .filter(|&&b| (0x20..=0x7E).contains(&b))
        .map(|&b| b as char)
        .collect();
    cleaned.trim().to_string()
}

/// Decode raw Scarlett Book text bytes into clean UTF-8 (handling UTF-8, GB18030, Latin-1,
/// Shift-JIS, Big5, and EUC-KR).
fn decode_sacd_text(raw: &[u8], charset: u8) -> Option<String> {
    let end = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
    let bytes = &raw[..end];
    if bytes.is_empty() {
        return None;
    }

    let decoded = if bytes.is_ascii() {
        String::from_utf8_lossy(bytes).into_owned()
    } else {
        match charset {
            3 => {
                // MusicShiftJIS
                let (s, _, had_err) = SHIFT_JIS.decode(bytes);
                if !had_err {
                    s.into_owned()
                } else if let Ok(u) = std::str::from_utf8(bytes) {
                    u.to_string()
                } else {
                    s.into_owned()
                }
            }
            4 => {
                // KSC 5601-1987 (EUC-KR)
                let (s, _, had_err) = EUC_KR.decode(bytes);
                if !had_err {
                    s.into_owned()
                } else if let Ok(u) = std::str::from_utf8(bytes) {
                    u.to_string()
                } else {
                    s.into_owned()
                }
            }
            5 => {
                // GB 2312-80 / GB18030
                let (s, _, had_err) = GB18030.decode(bytes);
                if !had_err {
                    s.into_owned()
                } else if let Ok(u) = std::str::from_utf8(bytes) {
                    u.to_string()
                } else {
                    s.into_owned()
                }
            }
            6 => {
                // Big5
                let (s, _, had_err) = BIG5.decode(bytes);
                if !had_err {
                    s.into_owned()
                } else if let Ok(u) = std::str::from_utf8(bytes) {
                    u.to_string()
                } else {
                    s.into_owned()
                }
            }
            2 | 7 => {
                // ISO 8859-1 (Latin-1), also tolerating non-standard UTF-8 payloads.
                if let Ok(u) = std::str::from_utf8(bytes) {
                    u.to_string()
                } else {
                    bytes.iter().map(|&b| b as char).collect()
                }
            }
            _ => {
                // Unspecified / ISO-646: strict UTF-8 -> GB18030 (when valid CJK) -> Latin-1.
                if let Ok(u) = std::str::from_utf8(bytes) {
                    u.to_string()
                } else {
                    let (gb, _, gb_had_err) = GB18030.decode(bytes);
                    if !gb_had_err && contains_cjk_char(&gb) {
                        gb.into_owned()
                    } else {
                        bytes.iter().map(|&b| b as char).collect()
                    }
                }
            }
        }
    };

    let cleaned: String = decoded
        .chars()
        .filter(|&c| !c.is_control() || c == ' ')
        .collect();
    let trimmed = cleaned.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

fn contains_cjk_char(s: &str) -> bool {
    s.chars().any(|c| {
        ('\u{3000}'..='\u{303F}').contains(&c)
            || ('\u{3400}'..='\u{9FFF}').contains(&c)
            || ('\u{FF00}'..='\u{FFEF}').contains(&c)
    })
}

fn read_exact_at(file: &mut File, offset: u64, buf: &mut [u8]) -> AppResult<()> {
    file.seek(SeekFrom::Start(offset))?;
    file.read_exact(buf)?;
    Ok(())
}

fn read_sector(
    file: &mut File,
    layout: SectorLayout,
    lsn: u32,
) -> AppResult<[u8; SECTOR_PAYLOAD_BYTES]> {
    let offset = layout
        .sector_payload_offset(lsn)
        .ok_or_else(|| AppError::InvalidInput(format!("SACD 扇区偏移溢出: LSN {}", lsn)))?;
    let mut buf = [0u8; SECTOR_PAYLOAD_BYTES];
    read_exact_at(file, offset, &mut buf)?;
    Ok(buf)
}

/// Validate that a track's `[start_lsn .. start_lsn + length_lsn)` sectors fit within the ISO file.
fn validate_track_sector_bounds(
    file_len: u64,
    layout: SectorLayout,
    track: &SacdIsoTrackInfo,
) -> AppResult<()> {
    if track.length_lsn == 0 {
        return Err(AppError::InvalidInput(format!(
            "SACD 第 {} 轨扇区长度为 0，无法读取",
            track.track_no
        )));
    }
    let last_lsn = track
        .start_lsn
        .checked_add(track.length_lsn - 1)
        .ok_or_else(|| AppError::InvalidInput("SACD 音轨扇区范围溢出".into()))?;
    let last_end = layout
        .sector_payload_offset(last_lsn)
        .and_then(|o| o.checked_add(SECTOR_PAYLOAD_BYTES as u64))
        .ok_or_else(|| AppError::InvalidInput("SACD 音轨字节范围溢出".into()))?;
    if last_end > file_len {
        return Err(AppError::InvalidInput(format!(
            "SACD 第 {} 轨扇区范围 ({}..+{}) 超出 ISO 文件长度 ({} 字节)",
            track.track_no, track.start_lsn, track.length_lsn, file_len
        )));
    }
    Ok(())
}

/// Build an exact 92-byte Sony DSF header (`28B "DSD "` + `52B "fmt "` + `12B "data"`).
fn build_virtual_dsf_header(
    sample_rate: u32,
    length_lsn: u32,
) -> AppResult<([u8; DSF_HEADER_BYTES], u64, u64)> {
    let bytes_per_channel = (length_lsn as u64)
        .checked_mul(DSD_BYTES_PER_CHANNEL_PER_SECTOR as u64)
        .ok_or_else(|| AppError::InvalidInput("SACD DSF 字节长度溢出".into()))?;
    let sample_count = bytes_per_channel
        .checked_mul(8)
        .ok_or_else(|| AppError::InvalidInput("SACD DSF 采样点数溢出".into()))?;
    let num_blocks = bytes_per_channel.div_ceil(DSF_BLOCK_SIZE_PER_CHANNEL as u64);
    let data_payload_bytes = num_blocks
        .checked_mul(DSF_SUPERBLOCK_BYTES as u64)
        .ok_or_else(|| AppError::InvalidInput("SACD DSF 数据块大小溢出".into()))?;
    let data_chunk_size = 12u64
        .checked_add(data_payload_bytes)
        .ok_or_else(|| AppError::InvalidInput("SACD DSF data 块头溢出".into()))?;
    let total_file_size = (DSF_HEADER_BYTES as u64)
        .checked_add(data_payload_bytes)
        .ok_or_else(|| AppError::InvalidInput("SACD DSF 总文件大小溢出".into()))?;

    let mut hdr = [0u8; DSF_HEADER_BYTES];
    // "DSD " chunk (28 bytes): [0..4] magic, [4..12] chunk_size=28, [12..20] total_file_size, [20..28] metadata_ptr=0
    hdr[0..4].copy_from_slice(b"DSD ");
    hdr[4..12].copy_from_slice(&28u64.to_le_bytes());
    hdr[12..20].copy_from_slice(&total_file_size.to_le_bytes());
    hdr[20..28].copy_from_slice(&0u64.to_le_bytes());

    // "fmt " chunk (52 bytes at 28..80)
    hdr[28..32].copy_from_slice(b"fmt ");
    hdr[32..40].copy_from_slice(&52u64.to_le_bytes());
    hdr[40..44].copy_from_slice(&1u32.to_le_bytes()); // format_version = 1
    hdr[44..48].copy_from_slice(&0u32.to_le_bytes()); // format_id = 0 (DSD raw)
    hdr[48..52].copy_from_slice(&2u32.to_le_bytes()); // channel_type = 2 (stereo)
    hdr[52..56].copy_from_slice(&2u32.to_le_bytes()); // channel_num = 2
    hdr[56..60].copy_from_slice(&sample_rate.to_le_bytes());
    hdr[60..64].copy_from_slice(&1u32.to_le_bytes()); // bits_per_sample = 1 (LSB-first)
    hdr[64..72].copy_from_slice(&sample_count.to_le_bytes());
    hdr[72..76].copy_from_slice(&(DSF_BLOCK_SIZE_PER_CHANNEL as u32).to_le_bytes());
    hdr[76..80].copy_from_slice(&0u32.to_le_bytes()); // reserved = 0

    // "data" chunk header (12 bytes at 80..92)
    hdr[80..84].copy_from_slice(b"data");
    hdr[84..92].copy_from_slice(&data_chunk_size.to_le_bytes());

    Ok((hdr, data_payload_bytes, total_file_size))
}

/// Render a single 8192-byte stereo DSF superblock (`4096B` LSB-first Left + `4096B` LSB-first Right)
/// directly from up to 4 contiguous SACD stereo DSD sectors, padding any final partial block tail
/// with `0x96` (`BIT_REVERSE_TABLE[0x69]`).
fn render_dsf_superblock(
    file: &mut File,
    layout: SectorLayout,
    start_lsn: u32,
    length_lsn: u32,
    sb_idx: u64,
    out: &mut [u8; DSF_SUPERBLOCK_BYTES],
) -> io::Result<()> {
    let rel_sec_start = sb_idx.saturating_mul(SECTORS_PER_DSF_SUPERBLOCK as u64);
    let remaining_sectors = (length_lsn as u64).saturating_sub(rel_sec_start);
    let avail_sectors = remaining_sectors.min(SECTORS_PER_DSF_SUPERBLOCK as u64) as usize;

    let (left_block, right_block) = out.split_at_mut(DSF_BLOCK_SIZE_PER_CHANNEL);

    if avail_sectors > 0 {
        let first_lsn = start_lsn.saturating_add(rel_sec_start as u32);
        let read_start = layout
            .sector_payload_offset(first_lsn)
            .ok_or_else(|| io::Error::new(ErrorKind::InvalidInput, "SACD sector offset overflow"))?;
        let stride = layout.sector_size as usize;
        let raw_len = (avail_sectors - 1) * stride + SECTOR_PAYLOAD_BYTES;
        let mut raw_buf =
            [DSD_SILENCE_MSB; SECTORS_PER_DSF_SUPERBLOCK * (RAW_SECTOR_2064_BYTES as usize)];
        let raw_slice = &mut raw_buf[..raw_len];
        file.seek(SeekFrom::Start(read_start))?;
        file.read_exact(raw_slice)?;

        for s in 0..avail_sectors {
            let payload = &raw_slice[s * stride..s * stride + SECTOR_PAYLOAD_BYTES];
            let dst_base = s * DSD_BYTES_PER_CHANNEL_PER_SECTOR;
            for i in 0..DSD_BYTES_PER_CHANNEL_PER_SECTOR {
                left_block[dst_base + i] = BIT_REVERSE_TABLE[payload[i * 2] as usize];
                right_block[dst_base + i] = BIT_REVERSE_TABLE[payload[i * 2 + 1] as usize];
            }
        }
    }

    if avail_sectors < SECTORS_PER_DSF_SUPERBLOCK {
        let tail_start = avail_sectors * DSD_BYTES_PER_CHANNEL_PER_SECTOR;
        left_block[tail_start..DSF_BLOCK_SIZE_PER_CHANNEL].fill(DSD_SILENCE_LSB);
        right_block[tail_start..DSF_BLOCK_SIZE_PER_CHANNEL].fill(DSD_SILENCE_LSB);
    }

    Ok(())
}

/// On-the-fly random-access virtual `.dsf` reader backed directly by a Scarlett Book SACD `.iso`.
///
/// Implements `std::io::Read + std::io::Seek` with O(1) superblock seeking and zero temporary files.
#[derive(Debug)]
pub struct SacdVirtualDsfReader {
    file: File,
    layout: SectorLayout,
    track: SacdIsoTrackInfo,
    header: [u8; DSF_HEADER_BYTES],
    data_payload_bytes: u64,
    total_len: u64,
    pos: u64,
    cached_block_idx: Option<u64>,
    cached_block: Box<[u8; DSF_SUPERBLOCK_BYTES]>,
}

impl SacdVirtualDsfReader {
    /// Open an uncompressed stereo SACD track as a standard virtual `.dsf` byte stream.
    ///
    /// Rejects DST-compressed SACD ISOs cleanly with `AppError::InvalidInput`.
    pub fn open(iso_path: &Path, track_no: u32) -> AppResult<Self> {
        let (info, layout) = inspect_sacd_iso_with_layout(iso_path)?;
        if info.is_dst_compressed {
            return Err(AppError::InvalidInput(DST_UNSUPPORTED_ERROR_MSG.into()));
        }

        let track = info
            .tracks
            .into_iter()
            .find(|t| t.track_no == track_no)
            .ok_or_else(|| {
                AppError::NotFound(format!(
                    "SACD ISO '{}' 中未找到第 {} 轨",
                    iso_path.display(),
                    track_no
                ))
            })?;

        let file = File::open(iso_path)?;
        let file_len = file.metadata()?.len();
        validate_track_sector_bounds(file_len, layout, &track)?;

        let (header, data_payload_bytes, total_len) =
            build_virtual_dsf_header(info.sample_rate, track.length_lsn)?;

        Ok(Self {
            file,
            layout,
            track,
            header,
            data_payload_bytes,
            total_len,
            pos: 0,
            cached_block_idx: None,
            cached_block: Box::new([DSD_SILENCE_LSB; DSF_SUPERBLOCK_BYTES]),
        })
    }

    /// Total length in bytes of the virtual `.dsf` stream (`92B header + audio superblocks`).
    pub fn total_len(&self) -> u64 {
        self.total_len
    }

    /// Return `(header_bytes, audio_data_bytes)` of the virtual `.dsf` stream (`header + data == total_len`).
    pub fn dsd_header_and_data_size(&self) -> (u64, u64) {
        (DSF_HEADER_BYTES as u64, self.data_payload_bytes)
    }

    /// Track metadata for this virtual `.dsf` stream.
    pub fn track_info(&self) -> &SacdIsoTrackInfo {
        &self.track
    }
}

impl Read for SacdVirtualDsfReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() || self.pos >= self.total_len {
            return Ok(0);
        }

        let mut written = 0usize;
        let header_len = DSF_HEADER_BYTES as u64;

        while written < buf.len() && self.pos < self.total_len {
            if self.pos < header_len {
                let hdr_off = self.pos as usize;
                let avail = DSF_HEADER_BYTES - hdr_off;
                let to_copy = avail.min(buf.len() - written);
                buf[written..written + to_copy]
                    .copy_from_slice(&self.header[hdr_off..hdr_off + to_copy]);
                written += to_copy;
                self.pos += to_copy as u64;
            } else {
                let data_pos = self.pos - header_len;
                let sb_idx = data_pos / (DSF_SUPERBLOCK_BYTES as u64);
                let sb_off = (data_pos % (DSF_SUPERBLOCK_BYTES as u64)) as usize;

                if self.cached_block_idx != Some(sb_idx) {
                    render_dsf_superblock(
                        &mut self.file,
                        self.layout,
                        self.track.start_lsn,
                        self.track.length_lsn,
                        sb_idx,
                        &mut self.cached_block,
                    )?;
                    self.cached_block_idx = Some(sb_idx);
                }

                let sb_avail = DSF_SUPERBLOCK_BYTES - sb_off;
                let stream_rem = (self.total_len - self.pos) as usize;
                let to_copy = sb_avail.min(stream_rem).min(buf.len() - written);
                buf[written..written + to_copy]
                    .copy_from_slice(&self.cached_block[sb_off..sb_off + to_copy]);
                written += to_copy;
                self.pos += to_copy as u64;
            }
        }

        Ok(written)
    }
}

impl Seek for SacdVirtualDsfReader {
    fn seek(&mut self, style: SeekFrom) -> io::Result<u64> {
        let new_pos: Option<u64> = match style {
            SeekFrom::Start(offset) => Some(offset),
            SeekFrom::Current(delta) => self.pos.checked_add_signed(delta),
            SeekFrom::End(delta) => self.total_len.checked_add_signed(delta),
        };

        let Some(pos) = new_pos else {
            return Err(io::Error::new(
                ErrorKind::InvalidInput,
                "invalid seek to a negative or overflowing position",
            ));
        };

        self.pos = pos;
        Ok(self.pos)
    }
}

// ============================================================================
// Multi-Threaded HTTP/1.1 Loopback Stream Server (`.dsf` + DoP v1.1 `.wav`)
// ============================================================================

#[derive(Debug, Clone)]
struct SacdDsfStreamSpec {
    iso_path: PathBuf,
    layout: SectorLayout,
    start_lsn: u32,
    length_lsn: u32,
    header: [u8; DSF_HEADER_BYTES],
    total_len: u64,
}

impl SacdDsfStreamSpec {
    fn stream_range<W: Write>(
        &self,
        start: u64,
        end_inclusive: u64,
        writer: &mut W,
    ) -> AppResult<u64> {
        if self.total_len == 0 || start > end_inclusive || end_inclusive >= self.total_len {
            return Err(AppError::InvalidInput(format!(
                "Invalid virtual DSF byte range {}..={} for stream of {} bytes",
                start, end_inclusive, self.total_len
            )));
        }

        let mut written = 0u64;
        let mut cursor = start;
        let header_len = DSF_HEADER_BYTES as u64;

        if cursor < header_len {
            let hdr_start = cursor as usize;
            let hdr_end_excl = end_inclusive.saturating_add(1).min(header_len) as usize;
            let slice = &self.header[hdr_start..hdr_end_excl];
            writer.write_all(slice)?;
            let n = slice.len() as u64;
            written += n;
            cursor += n;
        }

        if cursor > end_inclusive {
            return Ok(written);
        }

        let data_start = cursor - header_len;
        let data_end_excl = (end_inclusive - header_len) + 1;
        let first_sb = data_start / (DSF_SUPERBLOCK_BYTES as u64);
        let last_sb = (data_end_excl - 1) / (DSF_SUPERBLOCK_BYTES as u64);

        let mut file = File::open(&self.iso_path)?;
        let mut sb_buf = Box::new([DSD_SILENCE_LSB; DSF_SUPERBLOCK_BYTES]);

        for sb_idx in first_sb..=last_sb {
            render_dsf_superblock(
                &mut file,
                self.layout,
                self.start_lsn,
                self.length_lsn,
                sb_idx,
                &mut sb_buf,
            )?;

            let sb_start_byte = sb_idx * (DSF_SUPERBLOCK_BYTES as u64);
            let sb_end_excl = sb_start_byte + (DSF_SUPERBLOCK_BYTES as u64);
            let slice_start = data_start.saturating_sub(sb_start_byte) as usize;
            let slice_end = (data_end_excl.min(sb_end_excl) - sb_start_byte) as usize;
            let out_slice = &sb_buf[slice_start..slice_end];
            writer.write_all(out_slice)?;
            written += out_slice.len() as u64;
        }

        Ok(written)
    }
}

#[derive(Debug, Clone)]
struct SacdDopWavStreamSpec {
    iso_path: PathBuf,
    layout: SectorLayout,
    start_lsn: u32,
    wav_header: Vec<u8>,
    total_virtual_bytes: u64,
}

impl SacdDopWavStreamSpec {
    fn open(iso_path: &Path, track_no: u32) -> AppResult<Self> {
        let (info, layout) = inspect_sacd_iso_with_layout(iso_path)?;
        if info.is_dst_compressed {
            return Err(AppError::InvalidInput(DST_UNSUPPORTED_ERROR_MSG.into()));
        }

        let track = info
            .tracks
            .into_iter()
            .find(|t| t.track_no == track_no)
            .ok_or_else(|| {
                AppError::NotFound(format!(
                    "SACD ISO '{}' 中未找到第 {} 轨",
                    iso_path.display(),
                    track_no
                ))
            })?;

        let file = File::open(iso_path)?;
        let file_len = file.metadata()?.len();
        validate_track_sector_bounds(file_len, layout, &track)?;

        let dop_pcm_rate = dop_pcm_sample_rate(info.sample_rate)?;
        let total_dop_frames = (track.length_lsn as u64)
            .checked_mul(DOP_FRAMES_PER_SECTOR)
            .ok_or_else(|| AppError::InvalidInput("SACD DoP 帧数溢出".into()))?;
        let wav_header = build_dop_wav_header(2, dop_pcm_rate, total_dop_frames)?;
        let pcm_data_bytes = total_dop_frames
            .checked_mul(DOP_STEREO_FRAME_BYTES)
            .ok_or_else(|| AppError::InvalidInput("SACD DoP 数据字节数溢出".into()))?;
        let total_virtual_bytes = (wav_header.len() as u64)
            .checked_add(pcm_data_bytes)
            .ok_or_else(|| AppError::InvalidInput("SACD DoP WAV 虚拟流大小溢出".into()))?;

        Ok(Self {
            iso_path: iso_path.to_path_buf(),
            layout,
            start_lsn: track.start_lsn,
            wav_header,
            total_virtual_bytes,
        })
    }

    fn stream_range<W: Write>(
        &self,
        start: u64,
        end_inclusive: u64,
        writer: &mut W,
    ) -> AppResult<u64> {
        if self.total_virtual_bytes == 0
            || start > end_inclusive
            || end_inclusive >= self.total_virtual_bytes
        {
            return Err(AppError::InvalidInput(format!(
                "Invalid virtual SACD DoP WAV byte range {}..={} for stream of {} bytes",
                start, end_inclusive, self.total_virtual_bytes
            )));
        }

        let mut written = 0u64;
        let mut cursor = start;
        let header_len = self.wav_header.len() as u64;

        if cursor < header_len {
            let hdr_start = cursor as usize;
            let hdr_end_excl = end_inclusive.saturating_add(1).min(header_len) as usize;
            let slice = &self.wav_header[hdr_start..hdr_end_excl];
            writer.write_all(slice)?;
            let n = slice.len() as u64;
            written += n;
            cursor += n;
        }

        if cursor > end_inclusive {
            return Ok(written);
        }

        let data_start = cursor - header_len;
        let data_end_excl = (end_inclusive - header_len) + 1;
        let first_frame = data_start / DOP_STEREO_FRAME_BYTES;
        let last_frame_excl = (data_end_excl - 1) / DOP_STEREO_FRAME_BYTES + 1;

        let mut file = File::open(&self.iso_path)?;
        let max_batch_frames = (DOP_BATCH_SECTORS as u64) * DOP_FRAMES_PER_SECTOR;
        let mut raw_buf: Vec<u8> = Vec::with_capacity(
            (DOP_BATCH_SECTORS + 1) * (self.layout.sector_size as usize),
        );
        let mut pcm_buf: Vec<u8> =
            Vec::with_capacity((max_batch_frames * DOP_STEREO_FRAME_BYTES) as usize);

        let stride = self.layout.sector_size as usize;

        let mut batch_start = first_frame;
        while batch_start < last_frame_excl {
            let batch_frames = (last_frame_excl - batch_start).min(max_batch_frames);
            let batch_end = batch_start + batch_frames;

            let first_rel_sec = batch_start / DOP_FRAMES_PER_SECTOR;
            let last_rel_sec = (batch_end - 1) / DOP_FRAMES_PER_SECTOR;
            let sec_count = (last_rel_sec - first_rel_sec + 1) as usize;

            let disk_offset = ((self.start_lsn as u64) + first_rel_sec) * self.layout.sector_size
                + self.layout.header_skip;
            let read_len = (sec_count - 1) * stride + SECTOR_PAYLOAD_BYTES;
            raw_buf.resize(read_len, DSD_SILENCE_MSB);
            read_exact_at(&mut file, disk_offset, &mut raw_buf)?;

            pcm_buf.clear();
            for frame_idx in batch_start..batch_end {
                let rel_sec = (frame_idx / DOP_FRAMES_PER_SECTOR - first_rel_sec) as usize;
                let in_sec_off = ((frame_idx % DOP_FRAMES_PER_SECTOR) as usize) * 4;
                let base = rel_sec * stride + in_sec_off;

                let l0 = raw_buf[base];
                let r0 = raw_buf[base + 1];
                let l1 = raw_buf[base + 2];
                let r1 = raw_buf[base + 3];
                let marker = dop_marker_for_frame(frame_idx);

                // Bit-Exact DoP v1.1 24-bit LE stereo frame: [L1, L0, marker, R1, R0, marker].
                pcm_buf.push(l1);
                pcm_buf.push(l0);
                pcm_buf.push(marker);
                pcm_buf.push(r1);
                pcm_buf.push(r0);
                pcm_buf.push(marker);
            }

            let batch_data_start = batch_start * DOP_STEREO_FRAME_BYTES;
            let batch_data_end_excl = batch_end * DOP_STEREO_FRAME_BYTES;
            let slice_start = data_start.saturating_sub(batch_data_start) as usize;
            let slice_end = (data_end_excl.min(batch_data_end_excl) - batch_data_start) as usize;

            let out_slice = &pcm_buf[slice_start..slice_end];
            writer.write_all(out_slice)?;
            written += out_slice.len() as u64;

            batch_start = batch_end;
        }

        Ok(written)
    }
}

#[derive(Debug)]
enum SacdRegisteredStream {
    Dsf(SacdDsfStreamSpec),
    DopWav(SacdDopWavStreamSpec),
}

impl SacdRegisteredStream {
    fn total_len(&self) -> u64 {
        match self {
            SacdRegisteredStream::Dsf(spec) => spec.total_len,
            SacdRegisteredStream::DopWav(spec) => spec.total_virtual_bytes,
        }
    }

    fn content_type(&self) -> &'static str {
        match self {
            SacdRegisteredStream::Dsf(_) => "audio/dsf",
            SacdRegisteredStream::DopWav(_) => "audio/wav",
        }
    }

    fn stream_range<W: Write>(
        &self,
        start: u64,
        end_inclusive: u64,
        writer: &mut W,
    ) -> AppResult<u64> {
        match self {
            SacdRegisteredStream::Dsf(spec) => spec.stream_range(start, end_inclusive, writer),
            SacdRegisteredStream::DopWav(spec) => spec.stream_range(start, end_inclusive, writer),
        }
    }
}

#[derive(Clone)]
struct RegisteredSacdEntry {
    stream: Arc<SacdRegisteredStream>,
    cancelled: Arc<AtomicBool>,
}

#[derive(Default)]
struct RegistryState {
    entries: HashMap<String, RegisteredSacdEntry>,
    order: VecDeque<String>,
}

struct SacdLoopbackServerInner {
    listen_addr: SocketAddr,
    registry: Arc<RwLock<RegistryState>>,
    shutdown: Arc<AtomicBool>,
    token_seq: AtomicU64,
    accept_thread: Mutex<Option<JoinHandle<()>>>,
    worker_threads: Arc<Mutex<Vec<JoinHandle<()>>>>,
}

impl Drop for SacdLoopbackServerInner {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::SeqCst);
        {
            let mut guard = self
                .registry
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            for entry in guard.entries.values() {
                entry.cancelled.store(true, Ordering::SeqCst);
            }
            guard.entries.clear();
            guard.order.clear();
        }
        let _ = TcpStream::connect_timeout(&self.listen_addr, Duration::from_millis(100));
        if let Ok(mut guard) = self.accept_thread.lock() {
            if let Some(handle) = guard.take() {
                let _ = handle.join();
            }
        }
        let workers = {
            let mut guard = self
                .worker_threads
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            std::mem::take(&mut *guard)
        };
        for worker in workers {
            let _ = worker.join();
        }
    }
}

/// Ephemeral `127.0.0.1:0` multi-threaded HTTP/1.1 byte-range server for live SACD `.iso`
/// track playback (virtual `.dsf` and Bit-Exact DoP v1.1 `176.4 kHz` 24-bit stereo `.wav`).
#[derive(Clone)]
pub struct SacdLoopbackServer {
    inner: Arc<SacdLoopbackServerInner>,
}

impl std::fmt::Debug for SacdLoopbackServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SacdLoopbackServer")
            .field("listen_addr", &self.inner.listen_addr)
            .finish()
    }
}

impl SacdLoopbackServer {
    /// Bind an ephemeral loopback listener (`127.0.0.1:0`) and start the background accept loop.
    pub fn new() -> AppResult<Self> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let listen_addr = listener.local_addr()?;
        let registry = Arc::new(RwLock::new(RegistryState::default()));
        let shutdown = Arc::new(AtomicBool::new(false));
        let worker_threads: Arc<Mutex<Vec<JoinHandle<()>>>> = Arc::new(Mutex::new(Vec::new()));

        let accept_registry = Arc::clone(&registry);
        let accept_shutdown = Arc::clone(&shutdown);
        let accept_workers = Arc::clone(&worker_threads);

        let handle = thread::Builder::new()
            .name("hiresdesk-sacd-http".to_string())
            .spawn(move || {
                run_accept_loop(listener, accept_registry, accept_shutdown, accept_workers);
            })
            .map_err(|e| AppError::Io(format!("Failed to spawn SACD HTTP thread: {}", e)))?;

        debug!("SacdLoopbackServer bound on http://{}", listen_addr);

        Ok(Self {
            inner: Arc::new(SacdLoopbackServerInner {
                listen_addr,
                registry,
                shutdown,
                token_seq: AtomicU64::new(1),
                accept_thread: Mutex::new(Some(handle)),
                worker_threads,
            }),
        })
    }

    /// Loopback socket address bound by this server.
    pub fn listen_addr(&self) -> SocketAddr {
        self.inner.listen_addr
    }

    /// Register a 1-based SACD ISO track as a live virtual `.dsf` HTTP loopback URL
    /// (`http://127.0.0.1:<port>/sacd/<token>.dsf`).
    pub fn register_track_dsf(&self, iso_path: &Path, track_no: u32) -> AppResult<String> {
        let reader = SacdVirtualDsfReader::open(iso_path, track_no)?;
        let spec = SacdDsfStreamSpec {
            iso_path: iso_path.to_path_buf(),
            layout: reader.layout,
            start_lsn: reader.track.start_lsn,
            length_lsn: reader.track.length_lsn,
            header: reader.header,
            total_len: reader.total_len,
        };

        let seq = self.inner.token_seq.fetch_add(1, Ordering::Relaxed);
        let route_name = format!("{}-{}.dsf", seq, Uuid::new_v4().simple());
        self.insert_entry(route_name.clone(), Arc::new(SacdRegisteredStream::Dsf(spec)));

        Ok(format!(
            "http://127.0.0.1:{}/sacd/{}",
            self.inner.listen_addr.port(),
            route_name
        ))
    }

    /// Register a 1-based SACD ISO track as a live Bit-Exact DoP v1.1 `176.4 kHz` 24-bit stereo
    /// WAV/RF64 HTTP loopback URL (`http://127.0.0.1:<port>/sacd/<token>_dop.wav`).
    pub fn register_track_dop_wav(&self, iso_path: &Path, track_no: u32) -> AppResult<String> {
        let spec = SacdDopWavStreamSpec::open(iso_path, track_no)?;

        let seq = self.inner.token_seq.fetch_add(1, Ordering::Relaxed);
        let route_name = format!("{}-{}_dop.wav", seq, Uuid::new_v4().simple());
        self.insert_entry(
            route_name.clone(),
            Arc::new(SacdRegisteredStream::DopWav(spec)),
        );

        Ok(format!(
            "http://127.0.0.1:{}/sacd/{}",
            self.inner.listen_addr.port(),
            route_name
        ))
    }

    /// Remove all registered virtual SACD streams from the loopback server, abort stalled readers,
    /// and reap finished connection worker threads.
    pub fn clear(&self) {
        {
            let mut guard = self
                .inner
                .registry
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            for entry in guard.entries.values() {
                entry.cancelled.store(true, Ordering::SeqCst);
            }
            guard.entries.clear();
            guard.order.clear();
        }
        reap_finished_workers(&self.inner.worker_threads);
    }

    fn insert_entry(&self, key: String, stream: Arc<SacdRegisteredStream>) {
        let mut guard = self
            .inner
            .registry
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.entries.insert(
            key.clone(),
            RegisteredSacdEntry {
                stream,
                cancelled: Arc::new(AtomicBool::new(false)),
            },
        );
        guard.order.push_back(key);
        while guard.order.len() > MAX_REGISTERED_STREAMS {
            if let Some(evicted) = guard.order.pop_front() {
                if let Some(old) = guard.entries.remove(&evicted) {
                    old.cancelled.store(true, Ordering::SeqCst);
                }
            }
        }
    }
}

fn reap_finished_workers(workers: &Mutex<Vec<JoinHandle<()>>>) {
    let mut guard = workers
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut i = 0usize;
    while i < guard.len() {
        if guard[i].is_finished() {
            let finished = guard.swap_remove(i);
            let _ = finished.join();
        } else {
            i += 1;
        }
    }
}

fn run_accept_loop(
    listener: TcpListener,
    registry: Arc<RwLock<RegistryState>>,
    shutdown: Arc<AtomicBool>,
    workers: Arc<Mutex<Vec<JoinHandle<()>>>>,
) {
    loop {
        if shutdown.load(Ordering::SeqCst) {
            break;
        }
        match listener.accept() {
            Ok((stream, _peer)) => {
                if shutdown.load(Ordering::SeqCst) {
                    let _ = stream.shutdown(std::net::Shutdown::Both);
                    break;
                }
                reap_finished_workers(&workers);
                let conn_registry = Arc::clone(&registry);
                let conn_shutdown = Arc::clone(&shutdown);
                match thread::Builder::new()
                    .name("hiresdesk-sacd-conn".to_string())
                    .spawn(move || handle_http_connection(stream, conn_registry, conn_shutdown))
                {
                    Ok(worker) => {
                        let mut guard = workers
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        guard.push(worker);
                    }
                    Err(err) => {
                        warn!("Failed to spawn SACD HTTP connection handler: {}", err);
                    }
                }
            }
            Err(ref e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(err) => {
                if shutdown.load(Ordering::SeqCst) {
                    break;
                }
                warn!("SacdLoopbackServer accept error: {}", err);
                thread::sleep(Duration::from_millis(10));
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ByteRangeParse {
    Full,
    Partial { start: u64, end_inclusive: u64 },
    Unsatisfiable,
}

fn parse_http_range_header(header: Option<&str>, total_len: u64) -> ByteRangeParse {
    let Some(raw) = header else {
        return ByteRangeParse::Full;
    };
    if total_len == 0 {
        return ByteRangeParse::Unsatisfiable;
    }

    let trimmed = raw.trim();
    let Some(spec) = trimmed
        .get(..6)
        .filter(|prefix| prefix.eq_ignore_ascii_case("bytes="))
        .map(|_| trimmed[6..].trim())
    else {
        return ByteRangeParse::Full;
    };

    if spec.contains(',') {
        return ByteRangeParse::Unsatisfiable;
    }

    let Some((start_str, end_str)) = spec.split_once('-') else {
        return ByteRangeParse::Unsatisfiable;
    };
    let start_str = start_str.trim();
    let end_str = end_str.trim();

    match (start_str.is_empty(), end_str.is_empty()) {
        (true, true) => ByteRangeParse::Unsatisfiable,
        (true, false) => {
            let Ok(suffix) = end_str.parse::<u64>() else {
                return ByteRangeParse::Unsatisfiable;
            };
            if suffix == 0 {
                return ByteRangeParse::Unsatisfiable;
            }
            let start = total_len.saturating_sub(suffix);
            ByteRangeParse::Partial {
                start,
                end_inclusive: total_len - 1,
            }
        }
        (false, true) => {
            let Ok(start) = start_str.parse::<u64>() else {
                return ByteRangeParse::Unsatisfiable;
            };
            if start >= total_len {
                return ByteRangeParse::Unsatisfiable;
            }
            ByteRangeParse::Partial {
                start,
                end_inclusive: total_len - 1,
            }
        }
        (false, false) => {
            let (Ok(start), Ok(end)) = (start_str.parse::<u64>(), end_str.parse::<u64>()) else {
                return ByteRangeParse::Unsatisfiable;
            };
            if start >= total_len || start > end {
                return ByteRangeParse::Unsatisfiable;
            }
            ByteRangeParse::Partial {
                start,
                end_inclusive: end.min(total_len - 1),
            }
        }
    }
}

fn find_header_end(buf: &[u8]) -> Option<usize> {
    if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
        return Some(pos);
    }
    buf.windows(2).position(|w| w == b"\n\n")
}

#[derive(Debug, PartialEq, Eq)]
enum HttpHeaderReadOutcome {
    Headers(String),
    TooLarge,
    IncompleteOrTimeout,
}

fn read_http_request_headers(stream: &mut TcpStream) -> HttpHeaderReadOutcome {
    read_http_request_headers_with_deadline(stream, MAX_HTTP_HEADER_READ_DEADLINE)
}

fn read_http_request_headers_with_deadline(
    stream: &mut TcpStream,
    total_deadline: Duration,
) -> HttpHeaderReadOutcome {
    let deadline = Instant::now() + total_deadline;
    let mut buf = Vec::with_capacity(512);
    let mut tmp = [0u8; 1024];

    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return HttpHeaderReadOutcome::IncompleteOrTimeout;
        }
        let _ = stream.set_read_timeout(Some(remaining.max(Duration::from_millis(1))));

        match stream.read(&mut tmp) {
            Ok(0) => break,
            Ok(n) => {
                buf.extend_from_slice(&tmp[..n]);
                if let Some(end) = find_header_end(&buf) {
                    if end > MAX_HTTP_HEADER_BYTES {
                        return HttpHeaderReadOutcome::TooLarge;
                    }
                    return HttpHeaderReadOutcome::Headers(
                        String::from_utf8_lossy(&buf[..end]).into_owned(),
                    );
                }
                if buf.len() > MAX_HTTP_HEADER_BYTES {
                    return HttpHeaderReadOutcome::TooLarge;
                }
            }
            Err(ref e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(_) => return HttpHeaderReadOutcome::IncompleteOrTimeout,
        }
    }

    match find_header_end(&buf) {
        Some(end) if end > MAX_HTTP_HEADER_BYTES => HttpHeaderReadOutcome::TooLarge,
        Some(end) => {
            HttpHeaderReadOutcome::Headers(String::from_utf8_lossy(&buf[..end]).into_owned())
        }
        None if buf.len() > MAX_HTTP_HEADER_BYTES => HttpHeaderReadOutcome::TooLarge,
        None => HttpHeaderReadOutcome::IncompleteOrTimeout,
    }
}

fn write_simple_response(
    stream: &mut TcpStream,
    status: &str,
    extra_headers: &[(&str, &str)],
) -> io::Result<()> {
    let mut resp = format!("HTTP/1.1 {}\r\n", status);
    for (k, v) in extra_headers {
        resp.push_str(k);
        resp.push_str(": ");
        resp.push_str(v);
        resp.push_str("\r\n");
    }
    resp.push_str("Content-Length: 0\r\nConnection: close\r\n\r\n");
    stream.write_all(resp.as_bytes())?;
    stream.flush()
}

struct InterruptibleTcpWriter<'a> {
    stream: &'a mut TcpStream,
    shutdown: &'a AtomicBool,
    cancelled: &'a AtomicBool,
}

impl Write for InterruptibleTcpWriter<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        loop {
            if self.shutdown.load(Ordering::Relaxed) || self.cancelled.load(Ordering::Relaxed) {
                return Err(io::Error::new(
                    ErrorKind::ConnectionAborted,
                    "SACD loopback stream cancelled",
                ));
            }
            match self.stream.write(buf) {
                Ok(0) => {
                    return Err(io::Error::new(
                        ErrorKind::WriteZero,
                        "SACD HTTP client closed socket",
                    ));
                }
                Ok(n) => return Ok(n),
                Err(ref e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(ref e)
                    if e.kind() == ErrorKind::WouldBlock || e.kind() == ErrorKind::TimedOut =>
                {
                    continue;
                }
                Err(e) => return Err(e),
            }
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        loop {
            if self.shutdown.load(Ordering::Relaxed) || self.cancelled.load(Ordering::Relaxed) {
                return Err(io::Error::new(
                    ErrorKind::ConnectionAborted,
                    "SACD loopback stream cancelled",
                ));
            }
            match self.stream.flush() {
                Ok(()) => return Ok(()),
                Err(ref e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(ref e)
                    if e.kind() == ErrorKind::WouldBlock || e.kind() == ErrorKind::TimedOut =>
                {
                    continue;
                }
                Err(e) => return Err(e),
            }
        }
    }
}

fn handle_http_connection(
    mut stream: TcpStream,
    registry: Arc<RwLock<RegistryState>>,
    shutdown: Arc<AtomicBool>,
) {
    let _ = stream.set_read_timeout(Some(MAX_HTTP_HEADER_READ_DEADLINE));
    let _ = stream.set_write_timeout(Some(TCP_WRITE_POLL_TIMEOUT));
    let _ = stream.set_nodelay(true);

    let raw_headers = match read_http_request_headers(&mut stream) {
        HttpHeaderReadOutcome::Headers(headers) => headers,
        HttpHeaderReadOutcome::TooLarge => {
            let _ = write_simple_response(
                &mut stream,
                "431 Request Header Fields Too Large",
                &[],
            );
            let _ = stream.shutdown(std::net::Shutdown::Write);
            let _ = stream.set_read_timeout(Some(Duration::from_millis(50)));
            let mut drain = [0u8; 1024];
            let mut drained = 0usize;
            while drained < 64 * 1024 {
                match stream.read(&mut drain) {
                    Ok(0) => break,
                    Ok(n) => drained += n,
                    Err(_) => break,
                }
            }
            let _ = stream.shutdown(std::net::Shutdown::Both);
            return;
        }
        HttpHeaderReadOutcome::IncompleteOrTimeout => {
            let _ = stream.shutdown(std::net::Shutdown::Both);
            return;
        }
    };

    let mut lines = raw_headers.lines();
    let Some(request_line) = lines.next().map(str::trim) else {
        let _ = write_simple_response(&mut stream, "400 Bad Request", &[]);
        let _ = stream.shutdown(std::net::Shutdown::Both);
        return;
    };

    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let raw_target = parts.next().unwrap_or("");

    if method != "GET" && method != "HEAD" {
        let _ = write_simple_response(
            &mut stream,
            "405 Method Not Allowed",
            &[("Allow", "GET, HEAD")],
        );
        let _ = stream.shutdown(std::net::Shutdown::Both);
        return;
    }

    let path_only = raw_target.split('?').next().unwrap_or("");
    let Some(route_name) = path_only
        .strip_prefix("/sacd/")
        .filter(|name| !name.is_empty() && !name.contains('/'))
    else {
        let _ = write_simple_response(&mut stream, "404 Not Found", &[]);
        let _ = stream.shutdown(std::net::Shutdown::Both);
        return;
    };

    let registered = {
        let guard = registry
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.entries.get(route_name).cloned()
    };

    let Some(registered) = registered else {
        let _ = write_simple_response(&mut stream, "404 Not Found", &[]);
        let _ = stream.shutdown(std::net::Shutdown::Both);
        return;
    };

    let entry = registered.stream;
    let cancelled = registered.cancelled;

    let mut range_header: Option<&str> = None;
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            if name.trim().eq_ignore_ascii_case("range") {
                range_header = Some(value.trim());
                break;
            }
        }
    }

    let total = entry.total_len();
    let content_type = entry.content_type();
    let is_head = method == "HEAD";

    match parse_http_range_header(range_header, total) {
        ByteRangeParse::Unsatisfiable => {
            let content_range = format!("bytes */{}", total);
            let _ = write_simple_response(
                &mut stream,
                "416 Range Not Satisfiable",
                &[("Content-Range", &content_range)],
            );
        }
        ByteRangeParse::Full => {
            let resp_headers = format!(
                "HTTP/1.1 200 OK\r\n\
                 Content-Type: {}\r\n\
                 Accept-Ranges: bytes\r\n\
                 Content-Length: {}\r\n\
                 Cache-Control: no-store\r\n\
                 Connection: close\r\n\
                 \r\n",
                content_type, total
            );
            let mut writer = InterruptibleTcpWriter {
                stream: &mut stream,
                shutdown: &shutdown,
                cancelled: &cancelled,
            };
            if writer.write_all(resp_headers.as_bytes()).is_ok() {
                if !is_head && total > 0 {
                    if let Err(err) = entry.stream_range(0, total - 1, &mut writer) {
                        debug!("SACD HTTP full stream ended early: {}", err);
                    }
                }
                let _ = writer.flush();
            }
        }
        ByteRangeParse::Partial {
            start,
            end_inclusive,
        } => {
            let content_len = (end_inclusive - start) + 1;
            let resp_headers = format!(
                "HTTP/1.1 206 Partial Content\r\n\
                 Content-Type: {}\r\n\
                 Accept-Ranges: bytes\r\n\
                 Content-Range: bytes {}-{}/{}\r\n\
                 Content-Length: {}\r\n\
                 Cache-Control: no-store\r\n\
                 Connection: close\r\n\
                 \r\n",
                content_type, start, end_inclusive, total, content_len
            );
            let mut writer = InterruptibleTcpWriter {
                stream: &mut stream,
                shutdown: &shutdown,
                cancelled: &cancelled,
            };
            if writer.write_all(resp_headers.as_bytes()).is_ok() {
                if !is_head {
                    if let Err(err) = entry.stream_range(start, end_inclusive, &mut writer) {
                        debug!("SACD HTTP partial stream ended early: {}", err);
                    }
                }
                let _ = writer.flush();
            }
        }
    }

    let _ = stream.shutdown(std::net::Shutdown::Both);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    struct TempDirGuard {
        path: PathBuf,
    }

    impl TempDirGuard {
        fn new(prefix: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "hiresdesk_sacd_test_{}_{}",
                prefix,
                Uuid::new_v4().simple()
            ));
            fs::create_dir_all(&path).expect("create temp dir");
            Self { path }
        }

        fn path(&self) -> &Path {
            &self.path
        }
    }

    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    struct SyntheticTrackSpec<'a> {
        title: &'a [u8],
        performer: &'a [u8],
        start_lsn: u32,
        length_lsn: u32,
        trl2_duration: Option<(u8, u8, u8)>,
        isrc: Option<&'a str>,
        sectors: Vec<[u8; SECTOR_PAYLOAD_BYTES]>,
    }

    fn write_sector_in_buf(
        image: &mut [u8],
        layout: SectorLayout,
        lsn: u32,
        payload: &[u8; SECTOR_PAYLOAD_BYTES],
    ) {
        let off = layout.sector_payload_offset(lsn).unwrap() as usize;
        image[off..off + SECTOR_PAYLOAD_BYTES].copy_from_slice(payload);
    }

    #[allow(clippy::too_many_arguments)]
    fn write_synthetic_sacd_iso(
        path: &Path,
        layout: SectorLayout,
        album_title: &[u8],
        album_artist: &[u8],
        catalog: &str,
        year: u16,
        frame_format_byte20: u8,
        frame_format_byte21: u8,
        include_multichannel: bool,
        ttxt_charset: u8,
        tracks: &[SyntheticTrackSpec<'_>],
    ) {
        let area1_lsn: u32 = 544;
        let max_audio_end = tracks
            .iter()
            .map(|t| t.start_lsn + t.length_lsn)
            .max()
            .unwrap_or(560);
        let total_sectors = max_audio_end.max(580) as usize;
        let mut image = vec![0u8; total_sectors * (layout.sector_size as usize)];

        // 1. SACDMTOC at LSN 510
        let mut mtoc = [0u8; SECTOR_PAYLOAD_BYTES];
        mtoc[0..8].copy_from_slice(b"SACDMTOC");
        mtoc[8] = 1;
        mtoc[9] = 20;
        let cat_bytes = catalog.as_bytes();
        let cat_len = cat_bytes.len().min(16);
        mtoc[24..24 + cat_len].copy_from_slice(&cat_bytes[..cat_len]);
        mtoc[64..68].copy_from_slice(&area1_lsn.to_be_bytes());
        if include_multichannel {
            mtoc[72..76].copy_from_slice(&570u32.to_be_bytes());
        }
        mtoc[82..84].copy_from_slice(&8u16.to_be_bytes());
        mtoc[118..120].copy_from_slice(&year.to_be_bytes());
        mtoc[126] = 1;
        mtoc[134 + 2] = ttxt_charset;
        write_sector_in_buf(&mut image, layout, MASTER_TOC_LSN, &mtoc);

        // 2. SACDText at LSN 511
        if !album_title.is_empty() || !album_artist.is_empty() {
            let mut mtext = [0u8; SECTOR_PAYLOAD_BYTES];
            mtext[0..8].copy_from_slice(b"SACDText");
            let mut cur = 48usize;
            if !album_title.is_empty() {
                mtext[16..18].copy_from_slice(&(cur as u16).to_be_bytes());
                mtext[cur..cur + album_title.len()].copy_from_slice(album_title);
                cur += album_title.len() + 1;
            }
            if !album_artist.is_empty() {
                mtext[18..20].copy_from_slice(&(cur as u16).to_be_bytes());
                mtext[cur..cur + album_artist.len()].copy_from_slice(album_artist);
            }
            write_sector_in_buf(&mut image, layout, MASTER_TOC_LSN + 1, &mtext);
        }

        // 3. TWOCHTOC at area1_lsn
        let mut twoch = [0u8; SECTOR_PAYLOAD_BYTES];
        twoch[0..8].copy_from_slice(b"TWOCHTOC");
        twoch[10..12].copy_from_slice(&6u16.to_be_bytes());
        twoch[16..20].copy_from_slice(&SACD_DEFAULT_SAMPLE_RATE.to_be_bytes());
        twoch[20] = frame_format_byte20;
        twoch[21] = frame_format_byte21;
        twoch[32] = 2;
        twoch[69] = tracks.len() as u8;
        twoch[88 + 2] = ttxt_charset;
        twoch[128..130].copy_from_slice(&3u16.to_be_bytes());
        write_sector_in_buf(&mut image, layout, area1_lsn, &twoch);

        // 4. SACDTRL1 at area1_lsn + 1
        let mut trl1 = [0u8; SECTOR_PAYLOAD_BYTES];
        trl1[0..8].copy_from_slice(b"SACDTRL1");
        for (i, tr) in tracks.iter().enumerate() {
            let s_off = 8 + i * 4;
            let l_off = 8 + MAX_SACD_TRACKS * 4 + i * 4;
            trl1[s_off..s_off + 4].copy_from_slice(&tr.start_lsn.to_be_bytes());
            trl1[l_off..l_off + 4].copy_from_slice(&tr.length_lsn.to_be_bytes());
        }
        write_sector_in_buf(&mut image, layout, area1_lsn + 1, &trl1);

        // 5. SACDTRL2 at area1_lsn + 2
        let mut trl2 = [0u8; SECTOR_PAYLOAD_BYTES];
        trl2[0..8].copy_from_slice(b"SACDTRL2");
        for (i, tr) in tracks.iter().enumerate() {
            if let Some((mm, ss, ff)) = tr.trl2_duration {
                let d_off = 8 + MAX_SACD_TRACKS * 4 + i * 4;
                trl2[d_off] = mm;
                trl2[d_off + 1] = ss;
                trl2[d_off + 2] = ff;
            }
        }
        write_sector_in_buf(&mut image, layout, area1_lsn + 2, &trl2);

        // 6. SACDTTxt at area1_lsn + 3
        let mut ttxt = [0u8; SECTOR_PAYLOAD_BYTES];
        ttxt[0..8].copy_from_slice(b"SACDTTxt");
        let mut cur = (8 + tracks.len() * 2 + 3) & !3;
        for (i, tr) in tracks.iter().enumerate() {
            if tr.title.is_empty() && tr.performer.is_empty() {
                continue;
            }
            let p_off = 8 + i * 2;
            ttxt[p_off..p_off + 2].copy_from_slice(&(cur as u16).to_be_bytes());
            // 4-byte Scarlett Book track item header
            ttxt[cur..cur + 4].copy_from_slice(&[0x00, 0x00, 0x00, 0x02]);
            cur += 4;
            if !tr.title.is_empty() {
                ttxt[cur] = 0x01;
                ttxt[cur + 1] = 0x00;
                cur += 2;
                ttxt[cur..cur + tr.title.len()].copy_from_slice(tr.title);
                cur += tr.title.len() + 1;
            }
            if !tr.performer.is_empty() {
                ttxt[cur] = 0x02;
                ttxt[cur + 1] = 0x00;
                cur += 2;
                ttxt[cur..cur + tr.performer.len()].copy_from_slice(tr.performer);
                cur += tr.performer.len() + 1;
            }
            cur = (cur + 3) & !3;
        }
        write_sector_in_buf(&mut image, layout, area1_lsn + 3, &ttxt);

        // 7. SACD_IGL at area1_lsn + 4
        let mut igl = [0u8; SECTOR_PAYLOAD_BYTES];
        igl[0..8].copy_from_slice(b"SACD_IGL");
        for (i, tr) in tracks.iter().enumerate() {
            if let Some(code) = tr.isrc {
                let off = 8 + i * 12;
                let b = code.as_bytes();
                let n = b.len().min(12);
                igl[off..off + n].copy_from_slice(&b[..n]);
            }
        }
        write_sector_in_buf(&mut image, layout, area1_lsn + 4, &igl);

        // 8. Optional MULCHTOC at LSN 570
        if include_multichannel {
            let mut mch = [0u8; SECTOR_PAYLOAD_BYTES];
            mch[0..8].copy_from_slice(b"MULCHTOC");
            write_sector_in_buf(&mut image, layout, 570, &mch);
        }

        // 9. Audio sectors
        for tr in tracks {
            for (rel, sec) in tr.sectors.iter().enumerate() {
                write_sector_in_buf(&mut image, layout, tr.start_lsn + rel as u32, sec);
            }
        }

        fs::write(path, &image).expect("write synthetic SACD ISO");
    }

    fn http_request(url: &str, method: &str, range: Option<&str>) -> (String, Vec<u8>) {
        let rest = url
            .strip_prefix("http://")
            .expect("url must start with http://");
        let (host_port, path) = rest.split_once('/').expect("url must contain path");
        let mut stream = TcpStream::connect(host_port).expect("connect to loopback SACD server");
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .expect("set read timeout");

        let mut req = format!("{} /{} HTTP/1.1\r\nHost: {}\r\n", method, path, host_port);
        if let Some(r) = range {
            req.push_str(&format!("Range: {}\r\n", r));
        }
        req.push_str("Connection: close\r\n\r\n");

        stream.write_all(req.as_bytes()).expect("write HTTP request");
        stream.flush().expect("flush HTTP request");

        let mut raw = Vec::new();
        stream.read_to_end(&mut raw).expect("read HTTP response");

        let sep = raw
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .expect("HTTP response must have CRLFCRLF separator");
        let header_str = String::from_utf8(raw[..sep].to_vec()).expect("valid UTF-8 headers");
        let body = raw[sep + 4..].to_vec();
        (header_str, body)
    }

    #[test]
    fn uri_helpers_roundtrip_and_rejection() {
        assert_eq!(SACD_TRACK_URI_PREFIX, "sacd-iso://track/");
        assert_eq!(format_sacd_track_uri(1), "sacd-iso://track/1");
        assert_eq!(format_sacd_track_uri(12), "sacd-iso://track/12");

        assert_eq!(parse_sacd_track_uri(Some("sacd-iso://track/1")), Some(1));
        assert_eq!(parse_sacd_track_uri(Some("SACD-ISO://TRACK/07")), Some(7));
        assert_eq!(parse_sacd_track_uri(Some("  sacd-iso://track/3/ ")), Some(3));
        assert_eq!(parse_sacd_track_uri(Some("sacd-iso://track/0")), None);
        assert_eq!(parse_sacd_track_uri(Some("sacd-iso://track/abc")), None);
        assert_eq!(parse_sacd_track_uri(Some("/music/album.cue")), None);
        assert_eq!(parse_sacd_track_uri(None), None);
    }

    #[test]
    fn decode_sacd_text_handles_utf8_latin1_and_gb18030() {
        assert_eq!(
            decode_sacd_text("夜曲 Nocturne".as_bytes(), 0).as_deref(),
            Some("夜曲 Nocturne")
        );
        // ISO-8859-1 Latin-1 "Café" (0xE9 = 'é')
        assert_eq!(
            decode_sacd_text(&[b'C', b'a', b'f', 0xE9], 0).as_deref(),
            Some("Café")
        );
        assert_eq!(
            decode_sacd_text(&[b'C', b'a', b'f', 0xE9], 2).as_deref(),
            Some("Café")
        );
        // GB18030 Chinese
        let (gb_bytes, _, _) = GB18030.encode("四季协奏曲");
        assert_eq!(
            decode_sacd_text(&gb_bytes, 0).as_deref(),
            Some("四季协奏曲")
        );
        assert_eq!(
            decode_sacd_text(&gb_bytes, 5).as_deref(),
            Some("四季协奏曲")
        );
    }

    #[test]
    fn bit_reverse_lookup_matches_hardware_and_silence() {
        for b in 0u8..=255 {
            assert_eq!(bit_reverse_byte(b), b.reverse_bits());
        }
        assert_eq!(bit_reverse_byte(0x69), 0x96);
        assert_eq!(bit_reverse_byte(0x96), 0x69);
    }

    #[test]
    fn inspect_2048_and_2064_layouts_and_non_sacd_rejection() {
        let dir = TempDirGuard::new("inspect");

        // Non-SACD ISO must be rejected cleanly.
        let fake_iso = dir.path().join("data.iso");
        fs::write(&fake_iso, vec![0u8; 520 * 2048]).expect("write fake iso");
        assert!(!is_sacd_iso_file(&fake_iso));
        assert!(matches!(
            inspect_sacd_iso(&fake_iso),
            Err(AppError::InvalidInput(_))
        ));

        // 2048B ISO with UTF-8 titles, SACDTRL2 duration, ISRC, and multichannel area.
        let iso_2048 = dir.path().join("kind_of_blue.iso");
        let tracks_2048 = vec![
            SyntheticTrackSpec {
                title: "So What".as_bytes(),
                performer: "Miles Davis".as_bytes(),
                start_lsn: 600,
                length_lsn: 4,
                trl2_duration: Some((9, 22, 15)),
                isrc: Some("USSM15900113"),
                sectors: vec![[0xAAu8; SECTOR_PAYLOAD_BYTES]; 4],
            },
            SyntheticTrackSpec {
                title: &[],
                performer: &[],
                start_lsn: 604,
                length_lsn: 8,
                trl2_duration: None,
                isrc: None,
                sectors: vec![[0x55u8; SECTOR_PAYLOAD_BYTES]; 8],
            },
        ];
        write_synthetic_sacd_iso(
            &iso_2048,
            SectorLayout::STANDARD_2048,
            "Kind of Blue".as_bytes(),
            "Miles Davis".as_bytes(),
            "CS 64935",
            1999,
            2,
            0,
            true,
            0,
            &tracks_2048,
        );

        assert!(is_sacd_iso_file(&iso_2048));
        let info = inspect_sacd_iso(&iso_2048).expect("inspect 2048B SACD ISO");
        assert_eq!(info.album_title, "Kind of Blue");
        assert_eq!(info.artist, "Miles Davis");
        assert_eq!(info.catalog_number, "CS 64935");
        assert_eq!(info.year, Some(1999));
        assert_eq!(info.sample_rate, 2_822_400);
        assert!(!info.is_dst_compressed);
        assert!(info.has_multichannel_area);
        assert_eq!(info.tracks.len(), 2);
        assert_eq!(info.tracks[0].title, "So What");
        assert_eq!(info.tracks[0].artist, "Miles Davis");
        assert_eq!(info.tracks[0].isrc.as_deref(), Some("USSM15900113"));
        assert!((info.tracks[0].duration_secs - (9.0 * 60.0 + 22.0 + 15.0 / 75.0)).abs() < 1e-6);
        assert_eq!(info.tracks[1].title, "Track 02");
        assert_eq!(info.tracks[1].artist, "Miles Davis");
        let expected_t2_dur = (8.0 * 2048.0) / (2_822_400.0 * 2.0 / 8.0);
        assert!((info.tracks[1].duration_secs - expected_t2_dur).abs() < 1e-6);

        // 2064B raw dump ISO with GB18030 Chinese track title and fallback album title from stem.
        let iso_2064 = dir.path().join("试音碟.iso");
        let (gb_title, _, _) = GB18030.encode("月光奏鸣曲");
        let (gb_artist, _, _) = GB18030.encode("贝多芬");
        let tracks_2064 = vec![SyntheticTrackSpec {
            title: &gb_title,
            performer: &gb_artist,
            start_lsn: 600,
            length_lsn: 2,
            trl2_duration: None,
            isrc: None,
            sectors: vec![[0x69u8; SECTOR_PAYLOAD_BYTES]; 2],
        }];
        write_synthetic_sacd_iso(
            &iso_2064,
            SectorLayout::RAW_2064,
            &[],
            &[],
            "CN-SACD-001",
            2020,
            4,
            3, // Real Scarlett Book: byte 20 = 4 (64fs), byte 21 = 3 (DSD 3-in-16)
            false,
            5, // GB18030
            &tracks_2064,
        );

        assert!(is_sacd_iso_file(&iso_2064));
        let info_2064 = inspect_sacd_iso(&iso_2064).expect("inspect 2064B SACD ISO");
        assert_eq!(info_2064.album_title, "试音碟");
        assert_eq!(info_2064.artist, "贝多芬");
        assert!(!info_2064.is_dst_compressed);
        assert!(!info_2064.has_multichannel_area);
        assert_eq!(info_2064.tracks[0].title, "月光奏鸣曲");
        assert_eq!(info_2064.tracks[0].artist, "贝多芬");
    }

    #[test]
    fn dst_compressed_iso_is_detected_and_rejected() {
        let dir = TempDirGuard::new("dst");
        let dst_iso = dir.path().join("dst_compressed.iso");
        let tracks = vec![SyntheticTrackSpec {
            title: b"DST Track",
            performer: b"Ensemble",
            start_lsn: 600,
            length_lsn: 4,
            trl2_duration: Some((4, 0, 0)),
            isrc: None,
            sectors: vec![[0u8; SECTOR_PAYLOAD_BYTES]; 4],
        }];
        write_synthetic_sacd_iso(
            &dst_iso,
            SectorLayout::STANDARD_2048,
            b"DST Album",
            b"Ensemble",
            "DST-01",
            2005,
            0, // frame_format = 0 => DST
            0,
            false,
            0,
            &tracks,
        );

        let info = inspect_sacd_iso(&dst_iso).expect("inspect DST ISO");
        assert!(info.is_dst_compressed);

        let err = SacdVirtualDsfReader::open(&dst_iso, 1).unwrap_err();
        match err {
            AppError::InvalidInput(msg) => assert_eq!(msg, DST_UNSUPPORTED_ERROR_MSG),
            other => panic!("expected InvalidInput for DST ISO, got {:?}", other),
        }
    }

    #[test]
    fn virtual_dsf_reader_bit_exact_framing_tail_padding_and_seek() {
        let dir = TempDirGuard::new("dsf_reader");
        let iso = dir.path().join("five_sectors.iso");

        // 5 sectors = 5120 bytes/channel -> 2 DSF superblocks (4096B full + 1024B audio + 3072B 0x96 tail).
        let mut sectors = Vec::with_capacity(5);
        for s in 0..5usize {
            let mut sec = [0u8; SECTOR_PAYLOAD_BYTES];
            for i in 0..DSD_BYTES_PER_CHANNEL_PER_SECTOR {
                sec[i * 2] = ((s * 37 + i) & 0xFF) as u8; // Left MSB-first
                sec[i * 2 + 1] = ((s * 73 + i + 0x80) & 0xFF) as u8; // Right MSB-first
            }
            sectors.push(sec);
        }

        let tracks = vec![SyntheticTrackSpec {
            title: b"Bit Exact Track",
            performer: b"Reference",
            start_lsn: 600,
            length_lsn: 5,
            trl2_duration: None,
            isrc: None,
            sectors: sectors.clone(),
        }];
        write_synthetic_sacd_iso(
            &iso,
            SectorLayout::STANDARD_2048,
            b"Reference Master",
            b"Reference",
            "REF-01",
            2024,
            3,
            0,
            false,
            0,
            &tracks,
        );

        let mut reader = SacdVirtualDsfReader::open(&iso, 1).expect("open virtual DSF reader");
        assert_eq!(reader.dsd_header_and_data_size(), (92, 16_384));
        assert_eq!(reader.total_len(), 92 + 16_384);
        assert_eq!(reader.track_info().track_no, 1);
        assert_eq!(reader.track_info().title, "Bit Exact Track");

        let mut all = Vec::new();
        reader.read_to_end(&mut all).expect("read full virtual DSF");
        assert_eq!(all.len(), 92 + 16_384);

        // Validate DSF header fields
        assert_eq!(&all[0..4], b"DSD ");
        assert_eq!(u64::from_le_bytes(all[4..12].try_into().unwrap()), 28);
        assert_eq!(
            u64::from_le_bytes(all[12..20].try_into().unwrap()),
            92 + 16_384
        );
        assert_eq!(u64::from_le_bytes(all[20..28].try_into().unwrap()), 0);
        assert_eq!(&all[28..32], b"fmt ");
        assert_eq!(u32::from_le_bytes(all[48..52].try_into().unwrap()), 2); // channel_type = 2
        assert_eq!(u32::from_le_bytes(all[52..56].try_into().unwrap()), 2); // channel_num = 2
        assert_eq!(
            u32::from_le_bytes(all[56..60].try_into().unwrap()),
            2_822_400
        );
        assert_eq!(u32::from_le_bytes(all[60..64].try_into().unwrap()), 1); // bits_per_sample = 1
        assert_eq!(
            u64::from_le_bytes(all[64..72].try_into().unwrap()),
            5 * 1024 * 8
        );
        assert_eq!(u32::from_le_bytes(all[72..76].try_into().unwrap()), 4096);
        assert_eq!(&all[80..84], b"data");
        assert_eq!(
            u64::from_le_bytes(all[84..92].try_into().unwrap()),
            12 + 16_384
        );

        // Superblock 0: sectors 0..4
        let sb0_left = &all[92..92 + 4096];
        let sb0_right = &all[92 + 4096..92 + 8192];
        for s in 0..4usize {
            for i in 0..1024usize {
                assert_eq!(
                    sb0_left[s * 1024 + i],
                    bit_reverse_byte(sectors[s][i * 2])
                );
                assert_eq!(
                    sb0_right[s * 1024 + i],
                    bit_reverse_byte(sectors[s][i * 2 + 1])
                );
            }
        }

        // Superblock 1: sector 4 + 3072B silence padding (0x96)
        let sb1_left = &all[92 + 8192..92 + 8192 + 4096];
        let sb1_right = &all[92 + 8192 + 4096..92 + 16_384];
        for i in 0..1024usize {
            assert_eq!(sb1_left[i], bit_reverse_byte(sectors[4][i * 2]));
            assert_eq!(sb1_right[i], bit_reverse_byte(sectors[4][i * 2 + 1]));
        }
        assert!(sb1_left[1024..].iter().all(|&b| b == 0x96));
        assert!(sb1_right[1024..].iter().all(|&b| b == 0x96));

        // Verify SeekFrom::Start, Current, End
        let end_pos = reader.seek(SeekFrom::End(-16)).expect("seek from end");
        assert_eq!(end_pos, 92 + 16_384 - 16);
        let mut tail = [0u8; 16];
        reader.read_exact(&mut tail).expect("read tail");
        assert_eq!(&tail[..], &all[all.len() - 16..]);

        let mid = reader.seek(SeekFrom::Start(92 + 4090)).expect("seek mid");
        assert_eq!(mid, 92 + 4090);
        let mut cross = [0u8; 20];
        reader.read_exact(&mut cross).expect("read across L/R block boundary");
        assert_eq!(&cross[..], &all[92 + 4090..92 + 4110]);
        assert_eq!(
            reader.seek(SeekFrom::Current(-10)).expect("seek back"),
            92 + 4100
        );
    }

    #[test]
    fn loopback_server_serves_bit_exact_dsf_and_dop_wav_with_http_ranges() {
        let dir = TempDirGuard::new("http_loopback");
        let iso = dir.path().join("loopback_2064.iso");

        let mut sectors = Vec::with_capacity(2);
        for s in 0..2usize {
            let mut sec = [0u8; SECTOR_PAYLOAD_BYTES];
            for i in 0..SECTOR_PAYLOAD_BYTES {
                sec[i] = ((s * 131 + i * 7 + 19) & 0xFF) as u8;
            }
            sectors.push(sec);
        }

        let tracks = vec![SyntheticTrackSpec {
            title: b"HTTP Track",
            performer: b"Loopback",
            start_lsn: 600,
            length_lsn: 2,
            trl2_duration: None,
            isrc: None,
            sectors: sectors.clone(),
        }];
        write_synthetic_sacd_iso(
            &iso,
            SectorLayout::RAW_2064,
            b"Loopback Disc",
            b"Loopback",
            "LB-01",
            2025,
            2,
            0,
            false,
            0,
            &tracks,
        );

        let server = SacdLoopbackServer::new().expect("start SacdLoopbackServer");

        // 1. Virtual `.dsf` loopback endpoint
        let dsf_url = server
            .register_track_dsf(&iso, 1)
            .expect("register track dsf");
        assert!(dsf_url.contains("/sacd/") && dsf_url.ends_with(".dsf"));

        let mut expected_dsf = Vec::new();
        SacdVirtualDsfReader::open(&iso, 1)
            .expect("open reader")
            .read_to_end(&mut expected_dsf)
            .expect("read expected DSF");

        let (dsf_hdr, dsf_body) = http_request(&dsf_url, "GET", None);
        assert!(dsf_hdr.starts_with("HTTP/1.1 200 OK"));
        assert!(dsf_hdr.contains("Accept-Ranges: bytes"));
        assert_eq!(dsf_body, expected_dsf);

        let (dsf_part_hdr, dsf_part_body) = http_request(&dsf_url, "GET", Some("bytes=85-150"));
        assert!(dsf_part_hdr.starts_with("HTTP/1.1 206 Partial Content"));
        assert_eq!(dsf_part_body, &expected_dsf[85..=150]);

        // 2. Virtual DoP v1.1 `_dop.wav` loopback endpoint
        let dop_url = server
            .register_track_dop_wav(&iso, 1)
            .expect("register track dop wav");
        assert!(dop_url.contains("/sacd/") && dop_url.ends_with("_dop.wav"));

        let (dop_head_hdr, dop_head_body) = http_request(&dop_url, "HEAD", None);
        assert!(dop_head_hdr.starts_with("HTTP/1.1 200 OK"));
        assert!(dop_head_body.is_empty());

        let (dop_hdr, dop_body) = http_request(&dop_url, "GET", None);
        assert!(dop_hdr.starts_with("HTTP/1.1 200 OK"));
        // 2 sectors * 512 DoP frames * 6 bytes + 44-byte WAV header = 6188 bytes
        assert_eq!(dop_body.len(), 44 + 2 * 512 * 6);
        assert_eq!(&dop_body[0..4], b"RIFF");
        assert_eq!(u16::from_le_bytes(dop_body[22..24].try_into().unwrap()), 2);
        assert_eq!(
            u32::from_le_bytes(dop_body[24..28].try_into().unwrap()),
            176_400
        );
        assert_eq!(u16::from_le_bytes(dop_body[34..36].try_into().unwrap()), 24);

        // Verify bit-exact DoP frame packing [L1, L0, marker, R1, R0, marker] across both sectors.
        let pcm = &dop_body[44..];
        for frame_idx in 0..(2 * 512usize) {
            let sec = &sectors[frame_idx / 512];
            let off = (frame_idx % 512) * 4;
            let l0 = sec[off];
            let r0 = sec[off + 1];
            let l1 = sec[off + 2];
            let r1 = sec[off + 3];
            let marker = if (frame_idx & 1) == 0 { 0x05u8 } else { 0xFAu8 };
            assert_eq!(
                &pcm[frame_idx * 6..frame_idx * 6 + 6],
                &[l1, l0, marker, r1, r0, marker][..],
                "DoP frame {} mismatch",
                frame_idx
            );
        }

        // Unaligned partial byte range spanning sector 0 -> sector 1 boundary.
        let boundary = 44 + 512 * 6;
        let range_spec = format!("bytes={}-{}", boundary - 7, boundary + 11);
        let (part_hdr, part_body) = http_request(&dop_url, "GET", Some(&range_spec));
        assert!(part_hdr.starts_with("HTTP/1.1 206 Partial Content"));
        assert_eq!(part_body, &dop_body[boundary - 7..=boundary + 11]);

        // Odd-frame Range start (frame 1 = byte 50..=55 -> marker MUST start on 0xFA, then 0x05 on frame 2).
        let (odd_hdr, odd_body) = http_request(&dop_url, "GET", Some("bytes=50-61"));
        assert!(odd_hdr.starts_with("HTTP/1.1 206 Partial Content"));
        assert!(odd_hdr.contains(&format!("Content-Range: bytes 50-61/{}\r\n", dop_body.len())));
        assert!(odd_hdr.contains("Content-Length: 12\r\n"));
        assert_eq!(odd_body[2], 0xFA);
        assert_eq!(odd_body[5], 0xFA);
        assert_eq!(odd_body[8], 0x05);
        assert_eq!(odd_body[11], 0x05);
        assert_eq!(odd_body, &dop_body[50..=61]);

        // Partial 2-sector track (< 4 sectors per DSF superblock) MUST pad unused DSF superblock
        // tail exclusively with 0x96 (LSB-first 0x69 zero-DC DSD silence), NEVER 0x00!
        let dsf_data = &expected_dsf[DSF_HEADER_BYTES..];
        assert_eq!(dsf_data.len(), DSF_SUPERBLOCK_BYTES);
        let valid_per_ch = 2 * DSD_BYTES_PER_CHANNEL_PER_SECTOR;
        assert!(dsf_data[valid_per_ch..DSF_BLOCK_SIZE_PER_CHANNEL]
            .iter()
            .all(|&b| b == DSD_SILENCE_LSB));
        assert!(
            dsf_data[DSF_BLOCK_SIZE_PER_CHANNEL + valid_per_ch..DSF_SUPERBLOCK_BYTES]
                .iter()
                .all(|&b| b == DSD_SILENCE_LSB)
        );

        // Unsatisfiable range returns 416.
        let (unsat_hdr, _) = http_request(&dop_url, "GET", Some("bytes=9999999-"));
        assert!(unsat_hdr.starts_with("HTTP/1.1 416 Range Not Satisfiable"));

        // After clear(), previously registered routes immediately return 404.
        server.clear();
        let (cleared_hdr, _) = http_request(&dop_url, "GET", None);
        assert!(cleared_hdr.starts_with("HTTP/1.1 404 Not Found"));
    }

    #[test]
    fn loopback_server_returns_431_for_oversized_headers_and_enforces_slowloris_deadline() {
        let server = SacdLoopbackServer::new().expect("start SacdLoopbackServer");
        let addr = server.listen_addr();

        // 1. Oversized header where `\r\n\r\n` arrives inside the chunk crossing MAX_HTTP_HEADER_BYTES.
        let mut client = TcpStream::connect(addr).expect("connect for 431 crossing-chunk test");
        client
            .set_read_timeout(Some(Duration::from_secs(5)))
            .expect("set read timeout");
        let pad = "x".repeat(MAX_HTTP_HEADER_BYTES + 128);
        let req = format!(
            "GET /sacd/test.dsf HTTP/1.1\r\nHost: {addr}\r\nX-Big: {pad}\r\n\r\n"
        );
        client.write_all(req.as_bytes()).expect("write oversized request");
        client.flush().expect("flush oversized request");
        let mut resp = Vec::new();
        client.read_to_end(&mut resp).expect("read 431 response");
        let resp_text = String::from_utf8_lossy(&resp);
        assert_eq!(
            resp_text,
            "HTTP/1.1 431 Request Header Fields Too Large\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        );

        // 2. Oversized header without `\r\n\r\n` terminator also returns 431 immediately.
        let mut client2 = TcpStream::connect(addr).expect("connect for 431 unterminated test");
        client2
            .set_read_timeout(Some(Duration::from_secs(5)))
            .expect("set read timeout");
        let unterminated = format!(
            "GET /sacd/test.dsf HTTP/1.1\r\nHost: {addr}\r\nX-Junk: {}",
            "y".repeat(MAX_HTTP_HEADER_BYTES + 2048)
        );
        client2
            .write_all(unterminated.as_bytes())
            .expect("write unterminated oversized request");
        let _ = client2.shutdown(std::net::Shutdown::Write);
        let mut resp2 = Vec::new();
        client2.read_to_end(&mut resp2).expect("read 431 response 2");
        assert!(String::from_utf8_lossy(&resp2)
            .starts_with("HTTP/1.1 431 Request Header Fields Too Large\r\n"));

        // 3. Slowloris total deadline aborts a drip client sending 1 byte every 45ms.
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind slowloris test listener");
        let test_addr = listener.local_addr().expect("listener local_addr");
        let drip_thread = thread::spawn(move || {
            let mut s = TcpStream::connect(test_addr).expect("connect slowloris client");
            for _ in 0..20 {
                if s.write_all(b"A").is_err() {
                    break;
                }
                thread::sleep(Duration::from_millis(45));
            }
        });
        let (mut server_stream, _) = listener.accept().expect("accept slowloris client");
        let started = Instant::now();
        let outcome =
            read_http_request_headers_with_deadline(&mut server_stream, Duration::from_millis(160));
        let elapsed = started.elapsed();
        drop(server_stream);
        let _ = drip_thread.join();
        assert_eq!(outcome, HttpHeaderReadOutcome::IncompleteOrTimeout);
        assert!(
            elapsed < Duration::from_secs(1),
            "Slowloris client should be cut off at cumulative deadline, took {:?}",
            elapsed
        );
    }

    #[test]
    fn clear_reaps_finished_worker_threads() {
        let server = SacdLoopbackServer::new().expect("start SacdLoopbackServer");
        let url = format!("http://{}/sacd/nonexistent.dsf", server.listen_addr());
        let (hdr, _) = http_request(&url, "GET", None);
        assert!(hdr.starts_with("HTTP/1.1 404 Not Found"));

        let wait_start = Instant::now();
        loop {
            let done = {
                let guard = server
                    .inner
                    .worker_threads
                    .lock()
                    .unwrap_or_else(|p| p.into_inner());
                !guard.is_empty() && guard.iter().all(|h| h.is_finished())
            };
            if done || wait_start.elapsed() >= Duration::from_secs(2) {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }

        let before = server
            .inner
            .worker_threads
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .len();
        assert!(
            before >= 1,
            "expected at least one finished worker handle queued before clear()"
        );

        server.clear();

        let after = server
            .inner
            .worker_threads
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .len();
        assert_eq!(after, 0, "clear() must reap all finished worker threads");
    }

    #[test]
    fn parse_ttxt_track_record_handles_nonzero_pad_and_one_byte_count_and_skips_zero_length_tracks() {
        // 1. Standard 4-byte header with 0x20 space pad bytes after item_type.
        let mut std_space_pad = vec![0x00, 0x00, 0x00, 0x02, 0x01, 0x20];
        std_space_pad.extend_from_slice(b"So What\0");
        std_space_pad.extend_from_slice(&[0x02, 0x20]);
        std_space_pad.extend_from_slice(b"Miles Davis\0");
        assert_eq!(
            parse_ttxt_track_record(&std_space_pad, 0),
            (Some("So What".to_string()), Some("Miles Davis".to_string()))
        );

        // 2. Alternate 4-byte header (`<count> 00 00 00`) with 0x20 pad bytes.
        let mut alt_space_pad = vec![0x02, 0x00, 0x00, 0x00, 0x01, 0x20];
        alt_space_pad.extend_from_slice(b"Freddie Freeloader\0");
        alt_space_pad.extend_from_slice(&[0x02, 0x20]);
        alt_space_pad.extend_from_slice(b"Miles Davis\0");
        assert_eq!(
            parse_ttxt_track_record(&alt_space_pad, 0),
            (
                Some("Freddie Freeloader".to_string()),
                Some("Miles Davis".to_string())
            )
        );

        // 3. Compact 1-byte item count header with non-zero pad byte (0x20).
        let mut compact_count = vec![0x02, 0x01, 0x20];
        compact_count.extend_from_slice(b"Blue in Green\0");
        compact_count.extend_from_slice(&[0x02, 0x20]);
        compact_count.extend_from_slice(b"Bill Evans\0");
        assert_eq!(
            parse_ttxt_track_record(&compact_count, 0),
            (
                Some("Blue in Green".to_string()),
                Some("Bill Evans".to_string())
            )
        );

        // 4. Direct typed items without count header using 0x20 pad byte.
        let mut direct_space_pad = vec![0x01, 0x20];
        direct_space_pad.extend_from_slice(b"Flamenco Sketches\0");
        direct_space_pad.extend_from_slice(&[0x02, 0x20]);
        direct_space_pad.extend_from_slice(b"Miles Davis\0");
        assert_eq!(
            parse_ttxt_track_record(&direct_space_pad, 0),
            (
                Some("Flamenco Sketches".to_string()),
                Some("Miles Davis".to_string())
            )
        );

        // 5. `inspect_sacd_iso` skips zero-length tracks even when `start_lsn > 0`.
        let dir = TempDirGuard::new("zero_len_track");
        let iso = dir.path().join("skip_zero_len.iso");
        let tracks = vec![
            SyntheticTrackSpec {
                title: b"Stub Zero Length",
                performer: b"Ensemble",
                start_lsn: 600,
                length_lsn: 0,
                trl2_duration: None,
                isrc: None,
                sectors: Vec::new(),
            },
            SyntheticTrackSpec {
                title: b"Real Track",
                performer: b"Ensemble",
                start_lsn: 600,
                length_lsn: 4,
                trl2_duration: Some((1, 0, 0)),
                isrc: None,
                sectors: vec![[0x69u8; SECTOR_PAYLOAD_BYTES]; 4],
            },
        ];
        write_synthetic_sacd_iso(
            &iso,
            SectorLayout::STANDARD_2048,
            b"Zero Len Test",
            b"Ensemble",
            "ZL-01",
            2025,
            2,
            0,
            false,
            0,
            &tracks,
        );
        let info = inspect_sacd_iso(&iso).expect("inspect SACD ISO with zero-length track");
        assert_eq!(info.tracks.len(), 1);
        assert_eq!(info.tracks[0].title, "Real Track");
        assert_eq!(info.tracks[0].length_lsn, 4);
    }
}
