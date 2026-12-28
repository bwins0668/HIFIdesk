//! Pure-Rust Scarlett Book SACD `.iso` ISO-9660/UDF + `SACDMTOC` 2ch Stereo Area TOC Reader,
//! Zero-Loopback Direct DoP v1.1 / FIR-PCM Streamer, Virtual `.dsf` Reader & Lossless `.dsf` Extractor.
//!
//! Design guarantees:
//! - REDLINE #0 (Zero EQ / Zero Coloration): Direct bit-exact framing from uncompressed SACD
//!   stereo DSD sectors (`L0, R0, L1, R1...`). Zero HTTP server, zero TCP loopback, zero DSP.
//! - Source `.iso` images are opened strictly read-only and never modified.
//! - Per-track lossless `.dsf` extractor writes atomically via `.dsf.part` -> `.dsf`, embeds
//!   ID3v2 metadata trailers cleanly, supports cancellation, and streams 8 KiB superblocks so
//!   4GB RAM devices never bloat memory.

use std::collections::{HashSet, VecDeque};
use std::fs::{self, File};
use std::io::{self, BufWriter, ErrorKind, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::UNIX_EPOCH;

use encoding_rs::{BIG5, EUC_KR, GB18030, SHIFT_JIS};
use lofty::config::WriteOptions;
use lofty::tag::{Accessor, Tag, TagExt, TagType};
use once_cell::sync::Lazy;
use serde::{Deserialize, Serialize};
use tracing::warn;

use crate::audio::dop_stream::{
    dop_pcm_sample_rate, linear_to_dbfs, pack_dsd_msb_quad_to_uac32, pack_dsd_msb_sample_to_dop,
    DopPackingFormat, DsdFir64Filter, DsdFirStateSnapshot, ReadOnlyPdmPeakMeter, BIT_REVERSE_TABLE,
    DOP_MARKER_EVEN, DOP_MARKER_ODD, DSD_SILENCE_MSB,
};
use crate::error::{AppError, AppResult};
pub use crate::models::{SacdExtractProgressEvent, SacdExtractResult, SacdIsoDiscInfo};

/// URI prefix stored in virtual track `cue_path` fields to reference a 1-based SACD ISO track.
pub const SACD_TRACK_URI_PREFIX: &str = "sacd-iso://track/";

/// Default SACD DSD64 sampling frequency (64 × 44.1 kHz = 2,822,400 Hz).
const SACD_DEFAULT_SAMPLE_RATE: u32 = 2_822_400;

/// Logical Sector Number (LSN) of ISO-9660 Primary Volume Descriptor / UDF Anchor recognition.
const ISO9660_PVD_LSN: u32 = 16;

/// Logical Sector Number (LSN) of the primary Scarlett Book Master TOC (`SACDMTOC`).
const MASTER_TOC_LSN: u32 = 510;

/// Upper bound (exclusive) for fallback sector scan locating `TWOCHTOC` / `MULCHTOC`.
const FALLBACK_SCAN_END_LSN: u32 = 768;

/// Standard ISO-9660 / UDF / SACD user payload size per logical sector.
const SECTOR_PAYLOAD_BYTES: usize = 2048;

/// Raw DVD-R / PS3 SACD dump sector size (12-byte header + 2048-byte payload + 4-byte EDC).
const RAW_SECTOR_2064_BYTES: u64 = 2064;
const RAW_SECTOR_2064_HEADER_SKIP: u64 = 12;

const MAX_AREA_TOC_SECTORS: usize = 512;
const DEFAULT_AREA_TOC_SECTORS: usize = 32;
const MAX_SACD_TRACKS: usize = 255;

/// Sony DSF header size: 28B `"DSD "` + 52B `"fmt "` + 12B `"data"`.
const DSF_HEADER_BYTES: usize = 92;
const DSF_BLOCK_SIZE_PER_CHANNEL: usize = 4096;
const DSF_SUPERBLOCK_BYTES: usize = DSF_BLOCK_SIZE_PER_CHANNEL * 2;
const SECTORS_PER_DSF_SUPERBLOCK: usize = 4;
const DSD_BYTES_PER_CHANNEL_PER_SECTOR: usize = SECTOR_PAYLOAD_BYTES / 2;
const DOP_FRAMES_PER_SECTOR: u64 = 512;
const NATIVE_UAC32_FRAMES_PER_SECTOR: u64 = 256; // 1024 B/ch / 4 B/frame (32-bit stereo MSB-first)

/// DSD silence byte in LSB-first bit order (`0x96 = BIT_REVERSE_TABLE[0x69]`).
const DSD_SILENCE_LSB: u8 = BIT_REVERSE_TABLE[DSD_SILENCE_MSB as usize];

const DST_UNSUPPORTED_ERROR_MSG: &str =
    "该 SACD ISO 采用 DST 压缩编码，暂不支持免解压直放或直提，请使用未压缩 DSD 源盘";

const MAX_FILENAME_CHARS: usize = 120;

/// Reverse the bit order of a single DSD byte (`MSB-first <-> LSB-first`) via `BIT_REVERSE_TABLE`.
#[inline]
pub const fn bit_reverse_byte(b: u8) -> u8 {
    BIT_REVERSE_TABLE[b as usize]
}

/// Detected ISO-9660 / UDF volume header signature at LSN 16+.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum IsoFilesystemKind {
    Iso9660,
    Udf,
    RawScarlettBook,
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

/// Lightweight read-only track summary returned by `expand_sacd_iso_tracks_fast`
/// for instant inline accordion expansion in the file manager.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SacdIsoTrackSummary {
    pub track_no: u32,
    pub title: String,
    pub artist: String,
    pub album_title: String,
    pub duration_secs: f64,
    pub sample_rate: u32,
    pub channels: u16,
    pub is_dst: bool,
    pub start_lsn: u32,
    pub length_lsn: u32,
    pub cue_uri: String,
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
    pub filesystem_kind: IsoFilesystemKind,
    pub tracks: Vec<SacdIsoTrackInfo>,
}

impl SacdIsoInfo {
    /// Convert into the shared `crate::models::SacdIsoDiscInfo` wire DTO for JNI/UI callers.
    pub fn to_disc_info(&self) -> SacdIsoDiscInfo {
        SacdIsoDiscInfo {
            iso_path: self.iso_path.clone(),
            album_title: self.album_title.clone(),
            artist: self.artist.clone(),
            catalog_number: self.catalog_number.clone(),
            is_dst: self.is_dst_compressed,
            tracks: self
                .tracks
                .iter()
                .map(|t| crate::models::SacdIsoTrackInfo {
                    track_no: t.track_no,
                    title: t.title.clone(),
                    artist: t.artist.clone(),
                    start_lsn: t.start_lsn,
                    sector_count: t.length_lsn,
                    duration_secs: t.duration_secs,
                    sample_rate: self.sample_rate,
                    channels: 2,
                    is_dst: self.is_dst_compressed,
                })
                .collect(),
        }
    }

    /// Convert into lightweight `SacdIsoTrackSummary` items for inline file-manager expansion.
    pub fn to_track_summaries(&self) -> Vec<SacdIsoTrackSummary> {
        self.tracks
            .iter()
            .map(|t| SacdIsoTrackSummary {
                track_no: t.track_no,
                title: t.title.clone(),
                artist: t.artist.clone(),
                album_title: self.album_title.clone(),
                duration_secs: t.duration_secs,
                sample_rate: self.sample_rate,
                channels: 2,
                is_dst: self.is_dst_compressed,
                start_lsn: t.start_lsn,
                length_lsn: t.length_lsn,
                cue_uri: format_sacd_track_uri(t.track_no),
                isrc: t.isrc.clone(),
            })
            .collect()
    }
}

/// Cooperative cancellation handle for SACD `.iso` -> `.dsf` extraction jobs.
#[derive(Debug, Clone, Default)]
pub struct SacdExtractControl {
    cancelled: Arc<AtomicBool>,
}

impl SacdExtractControl {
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

/// Maximum number of parsed Scarlett Book SACD `.iso` TOC layouts retained in the thread-safe LRU cache.
pub const SACD_TOC_CACHE_MAX_ENTRIES: usize = 8;

/// Cached parsed Scarlett Book SACD `.iso` disc TOC and physical sector layout (`2048` vs `2064`).
/// Shared via `Arc<SacdIsoLayout>` so switching or gaplessly stitching tracks on a SACD `.iso`
/// reuses the 512-sector TOC in `< 0.1ms` with zero duplicate disc sector reads.
#[derive(Debug, Clone)]
pub struct SacdIsoLayout {
    pub info: SacdIsoInfo,
    sector_layout: SectorLayout,
    pub file_len: u64,
}

impl SacdIsoLayout {
    /// Physical sector stride in bytes (`2048` standard ISO or `2064` raw DVD/PS3 dump).
    #[inline]
    pub const fn sector_size(&self) -> u64 {
        self.sector_layout.sector_size
    }

    /// Leading per-sector header skip in bytes (`0` for 2048B sectors, `12` for 2064B sectors).
    #[inline]
    pub const fn header_skip(&self) -> u64 {
        self.sector_layout.header_skip
    }
}

type SacdTocCacheEntry = (PathBuf, u64, i64, Arc<SacdIsoLayout>);

static SACD_TOC_CACHE: Lazy<Mutex<VecDeque<SacdTocCacheEntry>>> =
    Lazy::new(|| Mutex::new(VecDeque::with_capacity(SACD_TOC_CACHE_MAX_ENTRIES)));

fn normalize_iso_cache_key(path: &Path) -> PathBuf {
    let raw = path.to_string_lossy();
    let stripped = raw.strip_prefix(r"\\?\").unwrap_or(&raw);
    if cfg!(windows) {
        PathBuf::from(stripped.replace('/', "\\").to_ascii_lowercase())
    } else {
        PathBuf::from(stripped)
    }
}

fn metadata_mtime_sig(meta: &fs::Metadata) -> i64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| {
            (d.as_secs() as i64)
                .wrapping_mul(1_000_000_000)
                .wrapping_add(d.subsec_nanos() as i64)
        })
        .unwrap_or(0)
}

fn lookup_sacd_toc_cache(key: &Path, file_len: u64, mtime_sig: i64) -> Option<Arc<SacdIsoLayout>> {
    let mut guard = SACD_TOC_CACHE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let pos = guard
        .iter()
        .position(|(p, sz, mt, _)| p == key && *sz == file_len && *mt == mtime_sig)?;
    let entry = guard.remove(pos)?;
    let layout = Arc::clone(&entry.3);
    guard.push_back(entry);
    Some(layout)
}

fn store_sacd_toc_cache(
    key: PathBuf,
    file_len: u64,
    mtime_sig: i64,
    layout: Arc<SacdIsoLayout>,
) {
    let mut guard = SACD_TOC_CACHE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    guard.retain(|(p, _, _, _)| p != &key);
    while guard.len() >= SACD_TOC_CACHE_MAX_ENTRIES {
        guard.pop_front();
    }
    guard.push_back((key, file_len, mtime_sig, layout));
}

/// Clear the in-memory Scarlett Book SACD `.iso` TOC LRU cache.
pub fn clear_sacd_toc_cache() {
    let mut guard = SACD_TOC_CACHE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    guard.clear();
}

/// Open `path` ONCE and resolve its parsed `Arc<SacdIsoLayout>`, hitting the bounded 8-ISO
/// `(path, size, mtime)` LRU cache in `< 0.1ms` with zero sector I/O when already cached.
fn open_sacd_iso_with_cached_layout(path: &Path) -> AppResult<(File, Arc<SacdIsoLayout>)> {
    let mut file = File::open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(AppError::InvalidInput(format!(
            "路径 '{}' 不是有效的 SACD ISO 文件",
            path.display()
        )));
    }
    let file_len = meta.len();
    let mtime_sig = metadata_mtime_sig(&meta);
    let cache_key = normalize_iso_cache_key(path);

    if let Some(cached) = lookup_sacd_toc_cache(&cache_key, file_len, mtime_sig) {
        return Ok((file, cached));
    }

    let (info, sector_layout) = parse_sacd_iso_from_open_file(path, &mut file, file_len)?;
    let layout_arc = Arc::new(SacdIsoLayout {
        info,
        sector_layout,
        file_len,
    });
    store_sacd_toc_cache(cache_key, file_len, mtime_sig, Arc::clone(&layout_arc));
    Ok((file, layout_arc))
}

/// Inspect a Scarlett Book SACD `.iso` using the bounded 8-ISO `(path, size, mtime)` LRU cache.
pub fn inspect_sacd_iso_cached(path: &Path) -> AppResult<Arc<SacdIsoLayout>> {
    let (_file, layout) = open_sacd_iso_with_cached_layout(path)?;
    Ok(layout)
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
    let file_len = meta.len();
    let mtime_sig = metadata_mtime_sig(&meta);
    let cache_key = normalize_iso_cache_key(path);
    if lookup_sacd_toc_cache(&cache_key, file_len, mtime_sig).is_some() {
        return true;
    }

    detect_sector_layout(&mut file, file_len).is_some()
}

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

/// Probe ISO-9660 (`CD001`) / UDF (`BEA01` / `NSR02` / `NSR03`) volume descriptors at LSN 16..24.
fn probe_iso_filesystem_kind(
    file: &mut File,
    layout: SectorLayout,
    total_sectors: u64,
) -> IsoFilesystemKind {
    let mut saw_iso9660 = false;
    let scan_end = (ISO9660_PVD_LSN as u64 + 8).min(total_sectors) as u32;
    for lsn in ISO9660_PVD_LSN..scan_end {
        let Ok(sec) = read_sector(file, layout, lsn) else {
            break;
        };
        let std_id = &sec[1..6];
        if std_id == b"NSR02" || std_id == b"NSR03" || std_id == b"BEA01" {
            return IsoFilesystemKind::Udf;
        }
        if std_id == b"CD001" {
            saw_iso9660 = true;
        }
    }
    if saw_iso9660 {
        IsoFilesystemKind::Iso9660
    } else {
        IsoFilesystemKind::RawScarlettBook
    }
}

/// Inspect a Scarlett Book SACD `.iso` file and return disc metadata + 2-channel stereo tracks.
/// Uses the bounded 8-entry `(path, size, mtime)` LRU cache for `< 0.1ms` repeat lookups.
pub fn inspect_sacd_iso(path: &Path) -> AppResult<SacdIsoInfo> {
    let layout = inspect_sacd_iso_cached(path)?;
    Ok(layout.info.clone())
}

/// Fast read-only (`< 3ms`) container track expansion helper for instant inline accordion
/// expansion in the file manager. Hits the in-memory TOC LRU cache first; on cache miss, parses
/// ONLY Master TOC / Area TOC headers via batched reads with zero audio sector decoding.
pub fn expand_sacd_iso_tracks_fast(iso_path: &Path) -> Result<Vec<SacdIsoTrackSummary>, String> {
    let mut file = File::open(iso_path)
        .map_err(|e| format!("无法打开 SACD ISO '{}': {e}", iso_path.display()))?;
    let meta = file
        .metadata()
        .map_err(|e| format!("无法读取 SACD ISO 元数据 '{}': {e}", iso_path.display()))?;
    if !meta.is_file() {
        return Err(format!("路径 '{}' 不是有效的 SACD ISO 文件", iso_path.display()));
    }
    let file_len = meta.len();
    let mtime_sig = metadata_mtime_sig(&meta);
    let cache_key = normalize_iso_cache_key(iso_path);

    if let Some(cached) = lookup_sacd_toc_cache(&cache_key, file_len, mtime_sig) {
        return Ok(cached.info.to_track_summaries());
    }

    let (info, _sector_layout) =
        parse_sacd_iso_from_open_file_inner(iso_path, &mut file, file_len, false)
            .map_err(|e| e.to_string())?;
    Ok(info.to_track_summaries())
}

fn parse_sacd_iso_from_open_file(
    path: &Path,
    file: &mut File,
    file_len: u64,
) -> AppResult<(SacdIsoInfo, SectorLayout)> {
    parse_sacd_iso_from_open_file_inner(path, file, file_len, true)
}

fn read_toc_sectors_batched(
    file: &mut File,
    layout: SectorLayout,
    start_lsn: u32,
    first_sec: [u8; SECTOR_PAYLOAD_BYTES],
    sector_count: usize,
) -> Vec<[u8; SECTOR_PAYLOAD_BYTES]> {
    let mut toc_sectors = Vec::with_capacity(sector_count);
    toc_sectors.push(first_sec);
    if sector_count <= 1 {
        return toc_sectors;
    }

    let tail_count = sector_count - 1;
    let first_tail_lsn = start_lsn.saturating_add(1);
    let stride = layout.sector_size as usize;
    let raw_len = (tail_count - 1) * stride + SECTOR_PAYLOAD_BYTES;

    if let Some(start_off) = layout.sector_payload_offset(first_tail_lsn) {
        let mut raw_buf = vec![0u8; raw_len];
        if read_exact_at(file, start_off, &mut raw_buf).is_ok() {
            for rel in 0..tail_count {
                let src_off = rel * stride;
                let mut sec = [0u8; SECTOR_PAYLOAD_BYTES];
                sec.copy_from_slice(&raw_buf[src_off..src_off + SECTOR_PAYLOAD_BYTES]);
                toc_sectors.push(sec);
            }
            return toc_sectors;
        }
    }

    for rel in 1..sector_count {
        let lsn = start_lsn.saturating_add(rel as u32);
        match read_sector(file, layout, lsn) {
            Ok(sec) => toc_sectors.push(sec),
            Err(_) => break,
        }
    }
    toc_sectors
}

fn parse_sacd_iso_from_open_file_inner(
    path: &Path,
    file: &mut File,
    file_len: u64,
    probe_fs: bool,
) -> AppResult<(SacdIsoInfo, SectorLayout)> {
    let layout = detect_sector_layout(file, file_len).ok_or_else(|| {
        AppError::InvalidInput(format!(
            "文件 '{}' 不是有效的 Scarlett Book SACD ISO（LSN 510 处未找到 SACDMTOC）",
            path.display()
        ))
    })?;
    let total_sectors = layout.total_sectors(file_len);
    let filesystem_kind = if probe_fs {
        probe_iso_filesystem_kind(file, layout, total_sectors)
    } else {
        IsoFilesystemKind::RawScarlettBook
    };

    let mtoc = read_sector(file, layout, MASTER_TOC_LSN)?;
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

    let area_1_toc_1_start = crate::read_u32_be(&mtoc, 64).unwrap_or(0);
    let area_1_toc_2_start = crate::read_u32_be(&mtoc, 68).unwrap_or(0);
    let area_2_toc_1_start = crate::read_u32_be(&mtoc, 72).unwrap_or(0);
    let area_1_toc_size = crate::read_u16_be(&mtoc, 82).unwrap_or(0);

    let raw_year = crate::read_u16_be(&mtoc, 118).unwrap_or(0);
    let year = (1900..=2100).contains(&raw_year).then_some(raw_year);

    let mut master_charsets = [0u8; 8];
    for (idx, cs) in master_charsets.iter_mut().enumerate() {
        *cs = mtoc[134 + idx * 4 + 2];
    }

    let (mut album_title, mut album_artist) =
        read_master_text(file, layout, total_sectors, &master_charsets);

    let mut has_multichannel_area = area_2_toc_1_start > 0;
    let mut twoch_toc_lsn: Option<u32> = None;

    for candidate in [area_1_toc_1_start, area_1_toc_2_start] {
        if candidate > 0 && (candidate as u64) < total_sectors {
            if let Ok(sec) = read_sector(file, layout, candidate) {
                if &sec[0..8] == b"TWOCHTOC" {
                    twoch_toc_lsn = Some(candidate);
                    break;
                }
            }
        }
    }

    let needs_fallback_scan = twoch_toc_lsn.is_none() || (probe_fs && !has_multichannel_area);
    if needs_fallback_scan {
        let scan_end = (FALLBACK_SCAN_END_LSN as u64).min(total_sectors) as u32;
        for lsn in MASTER_TOC_LSN..scan_end {
            let mut sig = [0u8; 8];
            let Some(off) = layout.sector_payload_offset(lsn) else {
                break;
            };
            if off.saturating_add(8) > file_len {
                break;
            }
            if read_exact_at(file, off, &mut sig).is_err() {
                break;
            }
            if twoch_toc_lsn.is_none() && &sig == b"TWOCHTOC" {
                twoch_toc_lsn = Some(lsn);
            } else if &sig == b"MULCHTOC" {
                has_multichannel_area = true;
            }
            if twoch_toc_lsn.is_some() && (!probe_fs || has_multichannel_area) {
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

    let twoch_sec = read_sector(file, layout, twoch_lsn)?;
    if &twoch_sec[0..8] != b"TWOCHTOC" {
        return Err(AppError::InvalidInput(
            "SACD ISO 立体声目录区 (TWOCHTOC) 签名无效".into(),
        ));
    }

    let twoch_declared_size = crate::read_u16_be(&twoch_sec, 10).unwrap_or(0);
    let raw_rate_field = crate::read_u32_be(&twoch_sec, 16).unwrap_or(0);
    let sample_rate = resolve_sacd_sample_rate(raw_rate_field);
    let is_dst_compressed = detect_dst_compression(twoch_sec[20], twoch_sec[21]);
    let area_track_start = crate::read_u32_be(&twoch_sec, 48).unwrap_or(0);
    let area_track_end = crate::read_u32_be(&twoch_sec, 52).unwrap_or(0);
    let declared_track_count = twoch_sec[69] as usize;
    let area_charset = twoch_sec[88 + 2];
    let track_text_offset = crate::read_u16_be(&twoch_sec, 128).unwrap_or(0);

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

    let toc_sectors =
        read_toc_sectors_batched(file, layout, twoch_lsn, twoch_sec, toc_sector_count);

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

    let track_isrcs = igl_idx
        .map(|start_idx| parse_sacd_igl(&toc_sectors, start_idx, track_count))
        .unwrap_or_default();

    let bytes_per_sec = (sample_rate as f64) * 2.0 / 8.0;
    let mut tracks: Vec<SacdIsoTrackInfo> = Vec::with_capacity(track_count);

    let first_non_empty_raw_start = (0..track_count).find_map(|t| {
        let s_off = 8 + t * 4;
        let l_off = 8 + MAX_SACD_TRACKS * 4 + t * 4;
        let s = crate::read_u32_be(trl1, s_off)?;
        let l = crate::read_u32_be(trl1, l_off)?;
        (l > 0).then_some(s)
    });
    let trl1_is_area_relative = area_track_start > twoch_lsn
        && first_non_empty_raw_start.is_some_and(|s| s < area_track_start);
    let has_valid_area_bounds =
        area_track_start > twoch_lsn && area_track_end >= area_track_start;

    for t in 0..track_count {
        let start_off = 8 + t * 4;
        let len_off = 8 + MAX_SACD_TRACKS * 4 + t * 4;
        let (Some(raw_start_lsn), Some(mut length_lsn)) = (
            crate::read_u32_be(trl1, start_off),
            crate::read_u32_be(trl1, len_off),
        ) else {
            break;
        };
        if length_lsn == 0 {
            continue;
        }
        let start_lsn = if trl1_is_area_relative {
            match area_track_start.checked_add(raw_start_lsn) {
                Some(v) => v,
                None => continue,
            }
        } else {
            raw_start_lsn
        };
        if has_valid_area_bounds {
            if start_lsn < area_track_start || start_lsn > area_track_end {
                continue;
            }
            let max_in_area = (area_track_end - start_lsn).saturating_add(1);
            if length_lsn > max_in_area {
                length_lsn = max_in_area;
            }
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
        let (parsed_title, parsed_artist) =
            track_texts.get(t).cloned().unwrap_or((None, None));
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
        filesystem_kind,
        tracks,
    };

    Ok((info, layout))
}

fn resolve_sacd_sample_rate(raw_16_20: u32) -> u32 {
    match raw_16_20 {
        2_822_400 | 5_644_800 | 11_289_600 | 3_072_000 | 6_144_000 | 12_288_000 => raw_16_20,
        _ => SACD_DEFAULT_SAMPLE_RATE,
    }
}

fn detect_dst_compression(byte20: u8, byte21: u8) -> bool {
    if byte20 == 4 {
        !matches!(byte21 & 0x0F, 2 | 3)
    } else if byte20 == 2 || byte20 == 3 {
        false
    } else if byte20 == 0 {
        !matches!(byte21 & 0x0F, 2 | 3)
    } else {
        (byte21 & 0x0F) == 0
    }
}

fn infer_track_count_from_trl1(trl1: &[u8; SECTOR_PAYLOAD_BYTES]) -> usize {
    let mut count = 0usize;
    for t in 0..MAX_SACD_TRACKS {
        let start_off = 8 + t * 4;
        let len_off = 8 + MAX_SACD_TRACKS * 4 + t * 4;
        let (Some(start_lsn), Some(length_lsn)) = (
            crate::read_u32_be(trl1, start_off),
            crate::read_u32_be(trl1, len_off),
        ) else {
            break;
        };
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
    let first_lsn = MASTER_TOC_LSN + 1;
    let max_avail = total_sectors.saturating_sub(first_lsn as u64).min(8) as usize;
    if max_avail == 0 {
        return (String::new(), String::new());
    }

    let stride = layout.sector_size as usize;
    let raw_len = (max_avail - 1) * stride + SECTOR_PAYLOAD_BYTES;
    let mut batch_buf = vec![0u8; raw_len];
    let batch_ok = layout
        .sector_payload_offset(first_lsn)
        .map(|off| read_exact_at(file, off, &mut batch_buf).is_ok())
        .unwrap_or(false);

    for locale_idx in 0..max_avail {
        let sec: [u8; SECTOR_PAYLOAD_BYTES] = if batch_ok {
            let src_off = locale_idx * stride;
            let mut s = [0u8; SECTOR_PAYLOAD_BYTES];
            s.copy_from_slice(&batch_buf[src_off..src_off + SECTOR_PAYLOAD_BYTES]);
            s
        } else {
            let lsn = first_lsn + locale_idx as u32;
            match read_sector(file, layout, lsn) {
                Ok(s) => s,
                Err(_) => continue,
            }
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
        let end = positions
            .iter()
            .copied()
            .filter(|&p| p > pos && p <= block.len())
            .min()
            .unwrap_or(block.len());
        results[t] = parse_ttxt_track_record(&block[pos..end], charset);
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
        cur = 4;
        structured_items = true;
    } else if slice.len() >= 7
        && slice[0] > 0
        && slice[1] == 0
        && slice[2] == 0
        && slice[3] == 0
        && is_track_text_type(slice[4])
        && slice[5] == 0
    {
        cur = 4;
        structured_items = true;
    } else if slice.len() >= 3 && is_track_text_type(slice[0]) && slice[1] == 0 && slice[2] != 0 {
        cur = 0;
        structured_items = true;
    }

    if !structured_items {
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
        cur += 1;
        if cur < slice.len() && slice[cur] == 0 {
            cur += 1;
        }
        if cur >= slice.len() {
            break;
        }
        let str_len = slice[cur..]
            .iter()
            .position(|&b| b == 0)
            .unwrap_or(slice.len() - cur);
        let text = decode_sacd_text(&slice[cur..cur + str_len], charset);
        cur += str_len;
        if cur < slice.len() && slice[cur] == 0 {
            cur += 1;
        }

        match item_type {
            0x01 if title.is_none() => title = text,
            0x02 if performer.is_none() => performer = text,
            _ => {}
        }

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
                if let Ok(u) = std::str::from_utf8(bytes) {
                    u.to_string()
                } else {
                    bytes.iter().map(|&b| b as char).collect()
                }
            }
            _ => {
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

fn build_virtual_dsf_header(
    sample_rate: u32,
    length_lsn: u32,
    metadata_bytes_len: u64,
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
    let audio_end = (DSF_HEADER_BYTES as u64)
        .checked_add(data_payload_bytes)
        .ok_or_else(|| AppError::InvalidInput("SACD DSF 音频末尾偏移溢出".into()))?;
    let metadata_ptr = if metadata_bytes_len > 0 { audio_end } else { 0 };
    let total_file_size = audio_end
        .checked_add(metadata_bytes_len)
        .ok_or_else(|| AppError::InvalidInput("SACD DSF 总文件大小溢出".into()))?;

    let mut hdr = [0u8; DSF_HEADER_BYTES];
    hdr[0..4].copy_from_slice(b"DSD ");
    hdr[4..12].copy_from_slice(&28u64.to_le_bytes());
    hdr[12..20].copy_from_slice(&total_file_size.to_le_bytes());
    hdr[20..28].copy_from_slice(&metadata_ptr.to_le_bytes());

    hdr[28..32].copy_from_slice(b"fmt ");
    hdr[32..40].copy_from_slice(&52u64.to_le_bytes());
    hdr[40..44].copy_from_slice(&1u32.to_le_bytes());
    hdr[44..48].copy_from_slice(&0u32.to_le_bytes());
    hdr[48..52].copy_from_slice(&2u32.to_le_bytes());
    hdr[52..56].copy_from_slice(&2u32.to_le_bytes());
    hdr[56..60].copy_from_slice(&sample_rate.to_le_bytes());
    hdr[60..64].copy_from_slice(&1u32.to_le_bytes());
    hdr[64..72].copy_from_slice(&sample_count.to_le_bytes());
    hdr[72..76].copy_from_slice(&(DSF_BLOCK_SIZE_PER_CHANNEL as u32).to_le_bytes());
    hdr[76..80].copy_from_slice(&0u32.to_le_bytes());

    hdr[80..84].copy_from_slice(b"data");
    hdr[84..92].copy_from_slice(&data_chunk_size.to_le_bytes());

    Ok((hdr, data_payload_bytes, total_file_size))
}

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
        let mut raw_buf = [0u8; SECTORS_PER_DSF_SUPERBLOCK * (RAW_SECTOR_2064_BYTES as usize)];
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
    pub fn open(iso_path: &Path, track_no: u32) -> AppResult<Self> {
        let (file, cached) = open_sacd_iso_with_cached_layout(iso_path)?;
        let info = &cached.info;
        let layout = cached.sector_layout;
        if info.is_dst_compressed {
            return Err(AppError::InvalidInput(DST_UNSUPPORTED_ERROR_MSG.into()));
        }

        let track = info
            .tracks
            .iter()
            .find(|t| t.track_no == track_no)
            .cloned()
            .ok_or_else(|| {
                AppError::InvalidInput(format!(
                    "SACD ISO '{}' 中未找到第 {} 轨",
                    iso_path.display(),
                    track_no
                ))
            })?;

        validate_track_sector_bounds(cached.file_len, layout, &track)?;

        let (header, data_payload_bytes, total_len) =
            build_virtual_dsf_header(info.sample_rate, track.length_lsn, 0)?;

        Ok(Self {
            file,
            layout,
            track,
            header,
            data_payload_bytes,
            total_len,
            pos: 0,
            cached_block_idx: None,
            cached_block: Box::new([0u8; DSF_SUPERBLOCK_BYTES]),
        })
    }

    pub fn total_len(&self) -> u64 {
        self.total_len
    }

    pub fn dsd_header_and_data_size(&self) -> (u64, u64) {
        (DSF_HEADER_BYTES as u64, self.data_payload_bytes)
    }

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
                let stream_rem = self.total_len - self.pos;
                let to_copy = (sb_avail as u64)
                    .min(stream_rem)
                    .min((buf.len() - written) as u64) as usize;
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
        self.pos = pos.min(self.total_len);
        Ok(self.pos)
    }
}

// ============================================================================
// Zero-Loopback Direct SACD Track Streamer (DoP v1.1 or 64-Tap FIR PCM)
// ============================================================================

/// Output delivery mode for `SacdDirectTrackStream`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SacdDirectMode {
    /// Bit-exact DoP v1.1 (176.4 kHz 24-bit packed LE or 32-bit MSB-aligned LE).
    Dop(DopPackingFormat),
    /// Optional 64-tap linear-phase FIR DSD->PCM fallback (88.2 / 176.4 kHz 24-bit or 32-bit).
    PcmFir64 {
        target_rate: u32,
        prefer_32bit: bool,
    },
    /// Raw native 32-bit MSB-first stereo DSD output (`8 B/frame` at `dsd_sr / 32`) for UAC2.
    NativeUac32,
}

/// Direct zero-HTTP, zero-TCP SACD `.iso` stereo track decoder writing straight into `&mut [u8]`.
#[derive(Debug)]
pub struct SacdDirectTrackStream {
    file: File,
    layout: SectorLayout,
    track: SacdIsoTrackInfo,
    source_sample_rate: u32,
    output_sample_rate: u32,
    mode: SacdDirectMode,
    fir: Option<DsdFir64Filter>,
    current_frame: u64,
    total_frames: u64,
    next_marker_is_fa: bool,
    cached_rel_sec: Option<u64>,
    cached_sec_buf: [u8; SECTOR_PAYLOAD_BYTES],
    pdm_meter: ReadOnlyPdmPeakMeter,
    last_peaks_dbfs: (f32, f32),
}

impl SacdDirectTrackStream {
    pub fn open(iso_path: &Path, track_no: u32, mode: SacdDirectMode) -> AppResult<Self> {
        let (file, cached) = open_sacd_iso_with_cached_layout(iso_path)?;
        let info = &cached.info;
        let layout = cached.sector_layout;
        if info.is_dst_compressed {
            return Err(AppError::InvalidInput(DST_UNSUPPORTED_ERROR_MSG.into()));
        }

        let track = info
            .tracks
            .iter()
            .find(|t| t.track_no == track_no)
            .cloned()
            .ok_or_else(|| {
                AppError::InvalidInput(format!(
                    "SACD ISO '{}' 中未找到第 {} 轨",
                    iso_path.display(),
                    track_no
                ))
            })?;

        validate_track_sector_bounds(cached.file_len, layout, &track)?;

        let (output_sample_rate, total_frames, fir) = match mode {
            SacdDirectMode::Dop(_) => {
                let dop_rate = dop_pcm_sample_rate(info.sample_rate)?;
                let total = (track.length_lsn as u64)
                    .checked_mul(DOP_FRAMES_PER_SECTOR)
                    .ok_or_else(|| AppError::InvalidInput("SACD DoP 帧数溢出".into()))?;
                (dop_rate, total, None)
            }
            SacdDirectMode::PcmFir64 { target_rate, .. } => {
                let filter = DsdFir64Filter::new(info.sample_rate, target_rate, 2)?;
                let bytes_per_ch =
                    (track.length_lsn as u64) * (DSD_BYTES_PER_CHANNEL_PER_SECTOR as u64);
                let total = bytes_per_ch / (filter.decimation_bytes() as u64);
                let out_sr = filter.output_sample_rate();
                (out_sr, total, Some(filter))
            }
            SacdDirectMode::NativeUac32 => {
                if info.sample_rate == 0 || info.sample_rate % 32 != 0 {
                    return Err(AppError::InvalidInput(format!(
                        "SACD Native UAC32 不支持的采样率: {} Hz",
                        info.sample_rate
                    )));
                }
                let out_sr = info.sample_rate / 32;
                let total = (track.length_lsn as u64)
                    .checked_mul(NATIVE_UAC32_FRAMES_PER_SECTOR)
                    .ok_or_else(|| AppError::InvalidInput("SACD Native UAC32 帧数溢出".into()))?;
                (out_sr, total, None)
            }
        };

        Ok(Self {
            file,
            layout,
            track,
            source_sample_rate: info.sample_rate,
            output_sample_rate,
            mode,
            fir,
            current_frame: 0,
            total_frames,
            next_marker_is_fa: false,
            cached_rel_sec: None,
            cached_sec_buf: [0u8; SECTOR_PAYLOAD_BYTES],
            pdm_meter: ReadOnlyPdmPeakMeter::default(),
            last_peaks_dbfs: (-96.0, -96.0),
        })
    }

    pub fn track_info(&self) -> &SacdIsoTrackInfo {
        &self.track
    }

    pub fn source_sample_rate(&self) -> u32 {
        self.source_sample_rate
    }

    pub fn output_sample_rate(&self) -> u32 {
        self.output_sample_rate
    }

    pub fn num_taps(&self) -> usize {
        self.fir.as_ref().map(|f| f.num_taps()).unwrap_or(0)
    }

    pub fn channels(&self) -> u16 {
        2
    }

    pub fn is_dop(&self) -> bool {
        matches!(self.mode, SacdDirectMode::Dop(_))
    }

    pub fn is_native_dsd(&self) -> bool {
        matches!(self.mode, SacdDirectMode::NativeUac32)
    }

    pub fn mode(&self) -> SacdDirectMode {
        self.mode
    }

    pub fn is_eof(&self) -> bool {
        self.current_frame >= self.total_frames
    }

    pub fn duration_secs(&self) -> f64 {
        if self.output_sample_rate == 0 {
            self.track.duration_secs
        } else {
            (self.total_frames as f64) / (self.output_sample_rate as f64)
        }
    }

    pub fn current_position_secs(&self) -> f64 {
        if self.output_sample_rate == 0 {
            0.0
        } else {
            (self.current_frame as f64) / (self.output_sample_rate as f64)
        }
    }

    pub fn last_peaks_dbfs(&self) -> (f32, f32) {
        self.last_peaks_dbfs
    }

    /// True when the next emitted DoP wire frame will carry `0xFA` (`DOP_MARKER_ODD`);
    /// false when it will carry `0x05` (`DOP_MARKER_EVEN`).
    #[inline]
    pub fn next_marker_is_fa(&self) -> bool {
        self.next_marker_is_fa
    }

    /// Explicitly set the next wire-frame DoP marker parity (`false => 0x05`, `true => 0xFA`)
    /// so gapless SACD track stitches preserve uninterrupted `0x05, 0xFA` alternation.
    #[inline]
    pub fn set_next_marker_is_fa(&mut self, next_is_fa: bool) {
        self.next_marker_is_fa = next_is_fa;
    }

    /// Snapshot live FIR shift-register history (in `PcmFir64` mode) or DoP wire parity
    /// (in `Dop` mode) so consecutive live SACD tracks stay click-free across boundaries.
    pub fn take_fir_state(&self) -> Option<DsdFirStateSnapshot> {
        if let Some(fir) = self.fir.as_ref() {
            let mut snap = fir.take_fir_state()?;
            snap.next_marker_is_fa = self.next_marker_is_fa;
            Some(snap)
        } else if self.is_dop() {
            Some(DsdFirStateSnapshot {
                dsd_sample_rate: self.source_sample_rate,
                output_sample_rate: self.output_sample_rate,
                channels: 2,
                filter_bytes: 0,
                history: Vec::new(),
                decimation_phase_bytes: 0,
                next_marker_is_fa: self.next_marker_is_fa,
            })
        } else {
            None
        }
    }

    /// Restore a previously captured `DsdFirStateSnapshot` onto this stream before pulling
    /// frames so consecutive live SACD tracks preserve continuous FIR history / DoP parity.
    pub fn restore_fir_state(&mut self, snapshot: DsdFirStateSnapshot) {
        self.next_marker_is_fa = snapshot.next_marker_is_fa;
        if let Some(fir) = self.fir.as_mut() {
            fir.restore_fir_state(snapshot);
        }
    }

    /// Drain remaining FIR group-delay tail frames using pure `0x69` DSD silence in `PcmFir64`
    /// mode (matching the stream's `prefer_32bit` wire width). Returns empty `Vec` for DoP /
    /// Native UAC32 modes which have zero FIR group delay.
    pub fn flush_tail_frames(&mut self) -> Vec<u8> {
        match self.mode {
            SacdDirectMode::PcmFir64 { prefer_32bit, .. } => self
                .fir
                .as_mut()
                .map(|fir| fir.flush_tail_frames_with_format(prefer_32bit))
                .unwrap_or_default(),
            SacdDirectMode::Dop(_) | SacdDirectMode::NativeUac32 => Vec::new(),
        }
    }

    /// Seek to an exact frame index while preserving continuous wire-frame DoP `0x05`/`0xFA` parity
    /// and pre-rolling the linear-phase FIR shift register in `PcmFir64` mode to avoid step clicks.
    pub fn seek_frame(&mut self, frame_idx: u64) -> u64 {
        self.current_frame = frame_idx.min(self.total_frames);
        if let Some(fir) = self.fir.as_mut() {
            fir.reset();
        }
        if matches!(self.mode, SacdDirectMode::PcmFir64 { .. }) {
            self.preroll_fir_at_current_pos();
        }
        self.current_frame
    }

    /// Pre-roll the linear-phase FIR shift register with up to `filter_bytes` stereo DSD bytes
    /// immediately preceding the target frame position (clamped to track byte 0 at
    /// `track.start_lsn`, zero-padded with `0x69` DSD silence before byte 0) so mid-note seeks
    /// produce zero step clicks and match continuous sequential playback bit-for-bit.
    fn preroll_fir_at_current_pos(&mut self) {
        let Some((step, fb)) = self
            .fir
            .as_ref()
            .map(|f| (f.decimation_bytes(), f.filter_bytes()))
        else {
            return;
        };
        let base_dsd_byte = self.current_frame.saturating_mul(step as u64);
        if base_dsd_byte == 0 || fb == 0 {
            return;
        }

        let track_total_bytes =
            (self.track.length_lsn as u64).saturating_mul(DSD_BYTES_PER_CHANNEL_PER_SECTOR as u64);
        let target_byte = base_dsd_byte.min(track_total_bytes);
        let start_byte = target_byte.saturating_sub(fb as u64);
        let count = (target_byte - start_byte) as usize;
        if count == 0 {
            return;
        }

        let mut pre_l = vec![DSD_SILENCE_MSB; fb];
        let mut pre_r = vec![DSD_SILENCE_MSB; fb];
        let pad = fb - count;

        for k in 0..count {
            let byte_idx = start_byte + (k as u64);
            let rel_sec = byte_idx / (DSD_BYTES_PER_CHANNEL_PER_SECTOR as u64);
            let in_sec = ((byte_idx % (DSD_BYTES_PER_CHANNEL_PER_SECTOR as u64)) as usize) * 2;
            if self.ensure_rel_sector(rel_sec).is_err() {
                if let Some(fir) = self.fir.as_mut() {
                    fir.reset();
                }
                return;
            }
            pre_l[pad + k] = self.cached_sec_buf[in_sec];
            pre_r[pad + k] = self.cached_sec_buf[in_sec + 1];
        }

        if let Some(fir) = self.fir.as_mut() {
            let snap = DsdFirStateSnapshot {
                dsd_sample_rate: fir.dsd_sample_rate(),
                output_sample_rate: fir.output_sample_rate(),
                channels: fir.channels(),
                filter_bytes: fb,
                history: vec![pre_l, pre_r],
                decimation_phase_bytes: 0,
                next_marker_is_fa: false,
            };
            fir.restore_fir_state(snap);
        }
    }

    pub fn seek_secs(&mut self, secs: f64) -> f64 {
        let clamped = if secs.is_finite() && secs > 0.0 {
            secs.min(self.duration_secs())
        } else {
            0.0
        };
        let target = (clamped * self.output_sample_rate as f64).round() as u64;
        self.seek_frame(target);
        self.current_position_secs()
    }

    fn ensure_rel_sector(&mut self, rel_sec: u64) -> AppResult<()> {
        if self.cached_rel_sec == Some(rel_sec) {
            return Ok(());
        }
        let lsn = self.track.start_lsn.saturating_add(rel_sec as u32);
        let offset = self
            .layout
            .sector_payload_offset(lsn)
            .ok_or_else(|| AppError::InvalidInput("SACD 扇区偏移溢出".into()))?;
        read_exact_at(&mut self.file, offset, &mut self.cached_sec_buf)?;
        self.cached_rel_sec = Some(rel_sec);
        Ok(())
    }

    /// Pull bit-exact DoP v1.1 or 64-tap FIR PCM bytes directly into `out`.
    pub fn pull_bytes(&mut self, out: &mut [u8]) -> AppResult<usize> {
        if self.is_eof() {
            return Ok(0);
        }

        match self.mode {
            SacdDirectMode::Dop(packing) => {
                let bps = packing.bytes_per_sample();
                let frame_bytes = 2 * bps;
                if out.len() < frame_bytes {
                    return Ok(0);
                }
                let max_frames = out.len() / frame_bytes;
                let rem = (self.total_frames - self.current_frame) as usize;
                let count = max_frames.min(rem).min(4096);
                if count == 0 {
                    return Ok(0);
                }

                self.pdm_meter.reset_chunk();
                let mut offset = 0usize;

                for _ in 0..count {
                    let frame_idx = self.current_frame;
                    let rel_sec = frame_idx / DOP_FRAMES_PER_SECTOR;
                    let in_sec = ((frame_idx % DOP_FRAMES_PER_SECTOR) as usize) * 4;
                    self.ensure_rel_sector(rel_sec)?;

                    let l0 = self.cached_sec_buf[in_sec];
                    let r0 = self.cached_sec_buf[in_sec + 1];
                    let l1 = self.cached_sec_buf[in_sec + 2];
                    let r1 = self.cached_sec_buf[in_sec + 3];
                    let marker = if self.next_marker_is_fa {
                        DOP_MARKER_ODD
                    } else {
                        DOP_MARKER_EVEN
                    };
                    self.next_marker_is_fa = !self.next_marker_is_fa;

                    offset += pack_dsd_msb_sample_to_dop(
                        marker,
                        l0,
                        l1,
                        packing,
                        &mut out[offset..offset + bps],
                    );
                    offset += pack_dsd_msb_sample_to_dop(
                        marker,
                        r0,
                        r1,
                        packing,
                        &mut out[offset..offset + bps],
                    );
                    self.pdm_meter.observe_stereo_pair(l0, l1, r0, r1);
                    self.current_frame += 1;
                }

                self.last_peaks_dbfs = self.pdm_meter.peaks_dbfs();
                Ok(offset)
            }
            SacdDirectMode::PcmFir64 { prefer_32bit, .. } => {
                let bps = if prefer_32bit { 4usize } else { 3usize };
                let frame_bytes = 2 * bps;
                if out.len() < frame_bytes {
                    return Ok(0);
                }
                let max_frames = out.len() / frame_bytes;
                let rem = (self.total_frames - self.current_frame) as usize;
                let count = max_frames.min(rem).min(2048);
                if count == 0 {
                    return Ok(0);
                }

                let step = self
                    .fir
                    .as_ref()
                    .map(|f| f.decimation_bytes())
                    .unwrap_or(2)
                    .min(32);
                let mut l_bytes = [DSD_SILENCE_MSB; 32];
                let mut r_bytes = [DSD_SILENCE_MSB; 32];
                let mut peak_l: f32 = 0.0;
                let mut peak_r: f32 = 0.0;
                let mut offset = 0usize;

                for _ in 0..count {
                    let base_byte = self.current_frame * (step as u64);
                    for k in 0..step {
                        let byte_idx = base_byte + k as u64;
                        let rel_sec = byte_idx / (DSD_BYTES_PER_CHANNEL_PER_SECTOR as u64);
                        let in_sec = ((byte_idx % (DSD_BYTES_PER_CHANNEL_PER_SECTOR as u64))
                            as usize)
                            * 2;
                        self.ensure_rel_sector(rel_sec)?;
                        l_bytes[k] = self.cached_sec_buf[in_sec];
                        r_bytes[k] = self.cached_sec_buf[in_sec + 1];
                    }

                    let (sl, sr) = {
                        let Some(fir) = self.fir.as_mut() else {
                            return Err(AppError::Internal(
                                "SACD ISO DSD-to-PCM FIR decimator not initialized".into(),
                            ));
                        };
                        (
                            fir.decimate_channel_sample_i32(0, &l_bytes[..step]),
                            fir.decimate_channel_sample_i32(1, &r_bytes[..step]),
                        )
                    };
                    let nl = (sl.unsigned_abs() as f32) / 2_147_483_648.0;
                    let nr = (sr.unsigned_abs() as f32) / 2_147_483_648.0;
                    if nl > peak_l {
                        peak_l = nl;
                    }
                    if nr > peak_r {
                        peak_r = nr;
                    }

                    write_s32_or_s24(sl, prefer_32bit, &mut out[offset..offset + bps]);
                    offset += bps;
                    write_s32_or_s24(sr, prefer_32bit, &mut out[offset..offset + bps]);
                    offset += bps;
                    self.current_frame += 1;
                }

                self.last_peaks_dbfs = (linear_to_dbfs(peak_l), linear_to_dbfs(peak_r));
                Ok(offset)
            }
            SacdDirectMode::NativeUac32 => {
                const FRAME_BYTES: usize = 8; // 32-bit MSB-first L + 32-bit MSB-first R
                if out.len() < FRAME_BYTES {
                    return Ok(0);
                }
                let max_frames = out.len() / FRAME_BYTES;
                let rem = (self.total_frames - self.current_frame) as usize;
                let count = max_frames.min(rem).min(4096);
                if count == 0 {
                    return Ok(0);
                }

                self.pdm_meter.reset_chunk();
                let mut offset = 0usize;

                for _ in 0..count {
                    let frame_idx = self.current_frame;
                    let rel_sec = frame_idx / NATIVE_UAC32_FRAMES_PER_SECTOR;
                    let in_sec = ((frame_idx % NATIVE_UAC32_FRAMES_PER_SECTOR) as usize) * 8;
                    self.ensure_rel_sector(rel_sec)?;

                    // SACD sectors are chronological MSB-first interleaved stereo:
                    // [L0, R0, L1, R1, L2, R2, L3, R3] -> [L0, L1, L2, L3, R0, R1, R2, R3].
                    let l0 = self.cached_sec_buf[in_sec];
                    let r0 = self.cached_sec_buf[in_sec + 1];
                    let l1 = self.cached_sec_buf[in_sec + 2];
                    let r1 = self.cached_sec_buf[in_sec + 3];
                    let l2 = self.cached_sec_buf[in_sec + 4];
                    let r2 = self.cached_sec_buf[in_sec + 5];
                    let l3 = self.cached_sec_buf[in_sec + 6];
                    let r3 = self.cached_sec_buf[in_sec + 7];

                    offset += pack_dsd_msb_quad_to_uac32(
                        l0,
                        l1,
                        l2,
                        l3,
                        &mut out[offset..offset + 4],
                    );
                    offset += pack_dsd_msb_quad_to_uac32(
                        r0,
                        r1,
                        r2,
                        r3,
                        &mut out[offset..offset + 4],
                    );

                    self.pdm_meter.observe_stereo_pair(l0, l1, r0, r1);
                    self.pdm_meter.observe_stereo_pair(l2, l3, r2, r3);
                    self.current_frame += 1;
                }

                self.last_peaks_dbfs = self.pdm_meter.peaks_dbfs();
                Ok(offset)
            }
        }
    }
}

#[inline]
fn write_s32_or_s24(s32: i32, prefer_32bit: bool, dst: &mut [u8]) {
    if prefer_32bit {
        dst[..4].copy_from_slice(&s32.to_le_bytes());
    } else {
        let b = s32.to_le_bytes();
        dst[0] = b[1];
        dst[1] = b[2];
        dst[2] = b[3];
    }
}

// ============================================================================
// Lossless Per-Track `.dsf` Extractor with Progress Callback & Cancellation
// ============================================================================

fn sanitize_dsf_filename(raw: &str, fallback: &str) -> String {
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
    let collapsed = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    let trimmed = collapsed.trim().trim_end_matches(['.', ' ']);
    let truncated: String = trimmed.chars().take(MAX_FILENAME_CHARS).collect();
    let final_str = truncated.trim().trim_end_matches(['.', ' ']);
    if final_str.is_empty() {
        fallback.to_string()
    } else {
        final_str.to_string()
    }
}

fn build_dsf_id3_trailer(
    album_title: &str,
    album_artist: &str,
    year: Option<u16>,
    track: &SacdIsoTrackInfo,
) -> Vec<u8> {
    let mut tag = Tag::new(TagType::Id3v2);
    if !track.title.trim().is_empty() {
        tag.set_title(track.title.trim().to_string());
    }
    let artist = if !track.artist.trim().is_empty() {
        track.artist.trim()
    } else {
        album_artist.trim()
    };
    if !artist.is_empty() {
        tag.set_artist(artist.to_string());
    }
    if !album_title.trim().is_empty() {
        tag.set_album(album_title.trim().to_string());
    }
    if track.track_no > 0 {
        tag.set_track(track.track_no);
    }
    tag.set_disk(1);
    if let Some(y) = year {
        tag.set_year(y as u32);
    }

    let mut out = Vec::new();
    if let Err(err) = tag.dump_to(&mut out, WriteOptions::default()) {
        warn!("Skipping ID3v2 trailer for extracted SACD track {}: {}", track.track_no, err);
        out.clear();
    }
    out
}

/// Extract uncompressed 2ch Stereo Area tracks from a Scarlett Book SACD `.iso` into standard
/// standalone bit-exact `.dsf` files with embedded ID3v2 tags, atomic `.dsf.part` -> `.dsf`
/// commits, cooperative cancellation, and live progress callback.
///
/// Source `.iso` is opened strictly read-only and never modified.
pub fn extract_sacd_iso_to_dsf<F>(
    iso_path: &Path,
    output_dir: Option<&Path>,
    track_numbers: Option<&[u32]>,
    control: &SacdExtractControl,
    on_progress: F,
) -> AppResult<SacdExtractResult>
where
    F: Fn(SacdExtractProgressEvent),
{
    let (mut iso_file, cached) = open_sacd_iso_with_cached_layout(iso_path)?;
    let info = &cached.info;
    let layout = cached.sector_layout;
    let iso_len = cached.file_len;
    if info.is_dst_compressed {
        return Err(AppError::InvalidInput(DST_UNSUPPORTED_ERROR_MSG.into()));
    }

    let iso_path_str = iso_path.to_string_lossy().into_owned();
    let iso_dir = iso_path.parent().unwrap_or_else(|| Path::new("."));
    let safe_album = sanitize_dsf_filename(&info.album_title, "SACD Album");
    let target_dir = output_dir
        .map(Path::to_path_buf)
        .unwrap_or_else(|| iso_dir.join(format!("{safe_album} [SACD DSF]")));
    let output_dir_str = target_dir.to_string_lossy().into_owned();

    let filter_set: Option<HashSet<u32>> =
        track_numbers.map(|nums| nums.iter().copied().collect());
    let selected_tracks: Vec<SacdIsoTrackInfo> = info
        .tracks
        .iter()
        .filter(|t| {
            filter_set
                .as_ref()
                .map(|set| set.contains(&t.track_no))
                .unwrap_or(true)
        })
        .cloned()
        .collect();

    if selected_tracks.is_empty() {
        return Err(AppError::InvalidInput(
            "未选择任何有效的 SACD 立体声音轨进行提取".into(),
        ));
    }

    let tracks_total = selected_tracks.len() as u32;
    if control.is_cancelled() {
        on_progress(SacdExtractProgressEvent {
            running: false,
            iso_path: iso_path_str.clone(),
            current_track: String::new(),
            tracks_done: 0,
            tracks_total,
            progress: 0.0,
            cancelled: true,
            message: "SACD DSF 提取已取消".to_string(),
        });
        return Ok(SacdExtractResult {
            iso_path: iso_path_str,
            output_dir: output_dir_str,
            files_written: Vec::new(),
            tracks_extracted: 0,
            bytes_written: 0,
            cancelled: true,
        });
    }

    fs::create_dir_all(&target_dir).map_err(|e| {
        AppError::Io(format!(
            "无法创建 SACD DSF 输出目录 '{}': {e}",
            target_dir.display()
        ))
    })?;

    for track in &selected_tracks {
        validate_track_sector_bounds(iso_len, layout, track)?;
    }

    on_progress(SacdExtractProgressEvent {
        running: true,
        iso_path: iso_path_str.clone(),
        current_track: String::new(),
        tracks_done: 0,
        tracks_total,
        progress: 0.0,
        cancelled: false,
        message: format!("准备无损提取 SACD 2ch 立体声区（共 {} 首 DSF）", tracks_total),
    });

    let mut used_names = HashSet::new();
    let mut files_written = Vec::with_capacity(selected_tracks.len());
    let mut bytes_written: u64 = 0;
    let mut tracks_done: u32 = 0;
    let mut cancelled = false;
    let mut sb_buf = Box::new([0u8; DSF_SUPERBLOCK_BYTES]);

    for track in &selected_tracks {
        if control.is_cancelled() {
            cancelled = true;
            break;
        }

        let fallback = format!("Track {:02}", track.track_no);
        let safe_title = sanitize_dsf_filename(&track.title, &fallback);
        let base = format!("{:02} - {}", track.track_no, safe_title);
        let mut filename = format!("{base}.dsf");
        let mut suffix = 2u32;
        while !used_names.insert(filename.to_ascii_lowercase()) {
            filename = format!("{base} ({suffix}).dsf");
            suffix += 1;
        }

        let final_path = target_dir.join(&filename);
        let mut part_os = final_path.as_os_str().to_os_string();
        part_os.push(".part");
        let part_path = PathBuf::from(part_os);

        on_progress(SacdExtractProgressEvent {
            running: true,
            iso_path: iso_path_str.clone(),
            current_track: track.title.clone(),
            tracks_done,
            tracks_total,
            progress: (tracks_done as f64 / tracks_total as f64).clamp(0.0, 1.0),
            cancelled: false,
            message: format!(
                "正在无损提取 {:02}/{}: {}",
                tracks_done + 1,
                tracks_total,
                track.title
            ),
        });

        let id3_trailer =
            build_dsf_id3_trailer(&info.album_title, &info.artist, info.year, track);
        let (header, data_payload_bytes, total_file_size) = build_virtual_dsf_header(
            info.sample_rate,
            track.length_lsn,
            id3_trailer.len() as u64,
        )?;
        let num_superblocks = data_payload_bytes / (DSF_SUPERBLOCK_BYTES as u64);

        struct SacdPartCleanupGuard<'a> {
            path: &'a Path,
            committed: bool,
        }
        impl Drop for SacdPartCleanupGuard<'_> {
            fn drop(&mut self) {
                if !self.committed {
                    let _ = fs::remove_file(self.path);
                }
            }
        }

        // Declared BEFORE `writer` so reverse drop order closes the file descriptor first and
        // unlinks `.dsf.part` on any I/O, sync, length mismatch, or cancellation exit.
        let mut part_guard = SacdPartCleanupGuard {
            path: &part_path,
            committed: false,
        };
        let out_file = File::create(&part_path).map_err(|e| {
            AppError::Io(format!(
                "无法创建临时 DSF 文件 '{}': {e}",
                part_path.display()
            ))
        })?;
        let mut writer = BufWriter::with_capacity(64 * 1024, out_file);
        writer.write_all(&header)?;

        let progress_stride = (num_superblocks / 20).max(128);
        for sb_idx in 0..num_superblocks {
            if control.is_cancelled() {
                cancelled = true;
                break;
            }
            render_dsf_superblock(
                &mut iso_file,
                layout,
                track.start_lsn,
                track.length_lsn,
                sb_idx,
                &mut sb_buf,
            )?;
            writer.write_all(&*sb_buf)?;
            if sb_idx > 0 && sb_idx % progress_stride == 0 {
                let intra = (sb_idx as f64) / (num_superblocks as f64);
                let overall = ((tracks_done as f64 + intra) / (tracks_total as f64)).clamp(0.0, 1.0);
                on_progress(SacdExtractProgressEvent {
                    running: true,
                    iso_path: iso_path_str.clone(),
                    current_track: track.title.clone(),
                    tracks_done,
                    tracks_total,
                    progress: overall,
                    cancelled: false,
                    message: format!(
                        "正在无损提取 {:02}/{}: {} ({:.0}%)",
                        tracks_done + 1,
                        tracks_total,
                        track.title,
                        intra * 100.0
                    ),
                });
            }
        }

        if cancelled {
            drop(writer);
            break;
        }

        if !id3_trailer.is_empty() {
            writer.write_all(&id3_trailer)?;
        }

        writer.flush()?;
        let synced_file = writer
            .into_inner()
            .map_err(|e| AppError::Io(format!("刷新 DSF 缓冲区失败: {}", e.error())))?;
        synced_file.sync_all().map_err(|e| {
            AppError::Io(format!(
                "落盘同步 DSF 临时文件 '{}' 失败: {e}",
                part_path.display()
            ))
        })?;
        let actual_len = synced_file.metadata().map(|m| m.len()).unwrap_or(0);
        drop(synced_file);
        if actual_len != total_file_size {
            return Err(AppError::Io(format!(
                "DSF 临时文件长度校验不匹配（预期 {total_file_size} 字节，实际 {actual_len} 字节）"
            )));
        }

        if final_path.exists() {
            let _ = fs::remove_file(&final_path);
        }
        fs::rename(&part_path, &final_path).map_err(|e| {
            AppError::Io(format!(
                "提交 DSF 文件 '{}' -> '{}' 失败: {e}",
                part_path.display(),
                final_path.display()
            ))
        })?;
        part_guard.committed = true;

        files_written.push(final_path.to_string_lossy().into_owned());
        bytes_written = bytes_written.saturating_add(total_file_size);
        tracks_done += 1;
    }

    on_progress(SacdExtractProgressEvent {
        running: false,
        iso_path: iso_path_str.clone(),
        current_track: String::new(),
        tracks_done,
        tracks_total,
        progress: if cancelled {
            (tracks_done as f64 / tracks_total as f64).clamp(0.0, 1.0)
        } else {
            1.0
        },
        cancelled,
        message: if cancelled {
            format!("SACD DSF 提取已取消（已完成 {}/{} 首）", tracks_done, tracks_total)
        } else {
            format!("SACD DSF 无损提取完成：共生成 {} 首 DSF 曲目", tracks_done)
        },
    });

    Ok(SacdExtractResult {
        iso_path: iso_path_str,
        output_dir: output_dir_str,
        files_written,
        tracks_extracted: tracks_done,
        bytes_written,
        cancelled,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::dop_stream::parse_dsd_source;
    use tempfile::TempDir;

    fn build_synthetic_sacd_iso(path: &Path) {
        let total_sectors = 524usize;
        let mut img = vec![0u8; total_sectors * SECTOR_PAYLOAD_BYTES];

        // ISO-9660 PVD at LSN 16
        let pvd = &mut img[16 * SECTOR_PAYLOAD_BYTES..(17 * SECTOR_PAYLOAD_BYTES)];
        pvd[0] = 1;
        pvd[1..6].copy_from_slice(b"CD001");

        // SACDMTOC at LSN 510
        let mtoc = &mut img[510 * SECTOR_PAYLOAD_BYTES..511 * SECTOR_PAYLOAD_BYTES];
        mtoc[0..8].copy_from_slice(b"SACDMTOC");
        mtoc[64..68].copy_from_slice(&512u32.to_be_bytes()); // area_1_toc_1_start
        mtoc[82..84].copy_from_slice(&4u16.to_be_bytes()); // area_1_toc_size
        mtoc[118..120].copy_from_slice(&2024u16.to_be_bytes()); // year

        // TWOCHTOC at LSN 512
        let twoch = &mut img[512 * SECTOR_PAYLOAD_BYTES..513 * SECTOR_PAYLOAD_BYTES];
        twoch[0..8].copy_from_slice(b"TWOCHTOC");
        twoch[10..12].copy_from_slice(&4u16.to_be_bytes());
        twoch[16..20].copy_from_slice(&2_822_400u32.to_be_bytes());
        twoch[20] = 4; // 64fs
        twoch[21] = 2; // uncompressed DSD
        twoch[69] = 1; // 1 track

        // SACDTRL1 at LSN 513
        let trl1 = &mut img[513 * SECTOR_PAYLOAD_BYTES..514 * SECTOR_PAYLOAD_BYTES];
        trl1[0..8].copy_from_slice(b"SACDTRL1");
        trl1[8..12].copy_from_slice(&516u32.to_be_bytes()); // track 1 start_lsn
        trl1[8 + 255 * 4..8 + 255 * 4 + 4].copy_from_slice(&4u32.to_be_bytes()); // length_lsn = 4

        // Fill audio sectors 516..520 with deterministic stereo pattern (L=0xAA, R=0x55)
        for sec in 516..520usize {
            let s = &mut img[sec * SECTOR_PAYLOAD_BYTES..(sec + 1) * SECTOR_PAYLOAD_BYTES];
            for pair in s.chunks_exact_mut(2) {
                pair[0] = 0xAA;
                pair[1] = 0x55;
            }
        }

        fs::write(path, &img).unwrap();
    }

    #[test]
    fn sacd_iso_inspect_direct_dop_and_dsf_extraction() {
        let tmp = TempDir::new().unwrap();
        let iso = tmp.path().join("ReferenceSACD.iso");
        build_synthetic_sacd_iso(&iso);

        assert!(is_sacd_iso_file(&iso));
        let info = inspect_sacd_iso(&iso).unwrap();
        assert_eq!(info.filesystem_kind, IsoFilesystemKind::Iso9660);
        assert_eq!(info.sample_rate, 2_822_400);
        assert!(!info.is_dst_compressed);
        assert_eq!(info.tracks.len(), 1);
        assert_eq!(info.tracks[0].start_lsn, 516);
        assert_eq!(info.tracks[0].length_lsn, 4);

        // Direct DoP v1.1 streaming (zero TCP)
        let mut dop = SacdDirectTrackStream::open(
            &iso,
            1,
            SacdDirectMode::Dop(DopPackingFormat::Packed24Le),
        )
        .unwrap();
        let mut out = [0u8; 12];
        assert_eq!(dop.pull_bytes(&mut out).unwrap(), 12);
        assert_eq!(&out[0..6], &[0xAA, 0xAA, 0x05, 0x55, 0x55, 0x05]);
        assert_eq!(&out[6..12], &[0xAA, 0xAA, 0xFA, 0x55, 0x55, 0xFA]);

        // Seeking after an odd single-frame read preserves continuous 0x05 / 0xFA wire parity!
        let mut one_frame = [0u8; 6];
        assert_eq!(dop.pull_bytes(&mut one_frame).unwrap(), 6);
        assert_eq!(one_frame[2], 0x05);
        assert!(dop.next_marker_is_fa());
        dop.seek_frame(0); // even frame index, but wire expects 0xFA next!
        assert_eq!(dop.pull_bytes(&mut one_frame).unwrap(), 6);
        assert_eq!(one_frame[2], 0xFA);
        assert!(!dop.next_marker_is_fa());

        // Cached SACD TOC reuses exact `Arc<SacdIsoLayout>` across track opens
        let c1 = inspect_sacd_iso_cached(&iso).unwrap();
        let c2 = inspect_sacd_iso_cached(&iso).unwrap();
        assert!(Arc::ptr_eq(&c1, &c2), "SACD TOC LRU cache must reuse parsed layout");

        // Lossless .dsf extraction with progress callback
        let out_dir = tmp.path().join("extracted");
        let ctrl = SacdExtractControl::new();
        let res = extract_sacd_iso_to_dsf(&iso, Some(&out_dir), None, &ctrl, |_| {}).unwrap();
        assert!(!res.cancelled);
        assert_eq!(res.tracks_extracted, 1);
        assert_eq!(res.files_written.len(), 1);

        let dsf_path = PathBuf::from(&res.files_written[0]);
        let parsed_dsf = parse_dsd_source(&dsf_path).unwrap();
        assert_eq!(parsed_dsf.dsd_sample_rate, 2_822_400);
        assert_eq!(parsed_dsf.channels, 2);
        assert_eq!(parsed_dsf.total_dop_frames, 4 * 512);
    }

    #[test]
    fn sacd_iso_native_uac32_fir_snapshot_and_fast_expand() {
        let tmp = TempDir::new().unwrap();
        let iso = tmp.path().join("FastExpandSACD.iso");
        build_synthetic_sacd_iso(&iso);

        // Cold fast expansion (zero audio sector decoding, skips FS probe)
        clear_sacd_toc_cache();
        let cold_tracks = expand_sacd_iso_tracks_fast(&iso).unwrap();
        assert_eq!(cold_tracks.len(), 1);
        assert_eq!(cold_tracks[0].track_no, 1);
        assert_eq!(cold_tracks[0].sample_rate, 2_822_400);
        assert_eq!(cold_tracks[0].channels, 2);
        assert!(!cold_tracks[0].is_dst);
        assert_eq!(cold_tracks[0].start_lsn, 516);
        assert_eq!(cold_tracks[0].length_lsn, 4);
        assert_eq!(cold_tracks[0].cue_uri, "sacd-iso://track/1");

        // Warm fast expansion hits TOC LRU cache
        let _ = inspect_sacd_iso_cached(&iso).unwrap();
        let warm_tracks = expand_sacd_iso_tracks_fast(&iso).unwrap();
        assert_eq!(warm_tracks, cold_tracks);

        // NativeUac32 mode: 8 B/frame MSB-first stereo @ dsd_sr / 32 (88,200 Hz for DSD64)
        let mut native =
            SacdDirectTrackStream::open(&iso, 1, SacdDirectMode::NativeUac32).unwrap();
        assert!(native.is_native_dsd());
        assert!(!native.is_dop());
        assert_eq!(native.output_sample_rate(), 88_200);
        assert_eq!(native.total_frames, 4 * NATIVE_UAC32_FRAMES_PER_SECTOR);
        assert!(native.take_fir_state().is_none());
        assert!(native.flush_tail_frames().is_empty());

        let mut uac_buf = [0u8; 16];
        assert_eq!(native.pull_bytes(&mut uac_buf).unwrap(), 16);
        assert_eq!(
            &uac_buf[0..8],
            &[0xAA, 0xAA, 0xAA, 0xAA, 0x55, 0x55, 0x55, 0x55]
        );
        assert_eq!(
            &uac_buf[8..16],
            &[0xAA, 0xAA, 0xAA, 0xAA, 0x55, 0x55, 0x55, 0x55]
        );

        // DoP snapshot carries wire parity; flush_tail_frames is empty
        let mut dop = SacdDirectTrackStream::open(
            &iso,
            1,
            SacdDirectMode::Dop(DopPackingFormat::Packed24Le),
        )
        .unwrap();
        let mut one = [0u8; 6];
        assert_eq!(dop.pull_bytes(&mut one).unwrap(), 6);
        let dop_snap = dop.take_fir_state().unwrap();
        assert!(dop_snap.next_marker_is_fa);
        assert!(dop.flush_tail_frames().is_empty());
        let mut dop2 = SacdDirectTrackStream::open(
            &iso,
            1,
            SacdDirectMode::Dop(DopPackingFormat::Packed24Le),
        )
        .unwrap();
        dop2.restore_fir_state(dop_snap);
        assert!(dop2.next_marker_is_fa());

        // PcmFir64 snapshot/restore & tail flush
        let mut fir_a = SacdDirectTrackStream::open(
            &iso,
            1,
            SacdDirectMode::PcmFir64 {
                target_rate: 176_400,
                prefer_32bit: true,
            },
        )
        .unwrap();
        let mut pcm_buf = vec![0u8; 64 * 8];
        assert!(fir_a.pull_bytes(&mut pcm_buf).unwrap() > 0);
        let fir_snap = fir_a.take_fir_state().unwrap();
        assert_eq!(fir_snap.channels, 2);
        assert_eq!(fir_snap.dsd_sample_rate, 2_822_400);
        assert_eq!(fir_snap.output_sample_rate, 176_400);
        assert!(!fir_snap.history.is_empty());

        let mut fir_b = SacdDirectTrackStream::open(
            &iso,
            1,
            SacdDirectMode::PcmFir64 {
                target_rate: 176_400,
                prefer_32bit: true,
            },
        )
        .unwrap();
        fir_b.restore_fir_state(fir_snap.clone());
        assert_eq!(fir_b.take_fir_state().unwrap(), fir_snap);

        let tail = fir_b.flush_tail_frames();
        assert!(!tail.is_empty());
        assert_eq!(tail.len() % 8, 0);
    }

    #[test]
    fn sacd_iso_pcm_fir_seek_preroll_matches_sequential_playback_bit_for_bit() {
        let tmp = TempDir::new().unwrap();
        let iso = tmp.path().join("SeekPrerollSACD.iso");
        build_synthetic_sacd_iso(&iso);

        // Overwrite audio sectors 516..520 with strong asymmetric stereo PDM signal
        // (L heavily positive biased, R heavily negative biased with per-byte variation)
        // so a cold 0x69 reset on seek would produce a large step transient.
        let mut img = fs::read(&iso).unwrap();
        for sec in 516..520usize {
            let s = &mut img[sec * SECTOR_PAYLOAD_BYTES..(sec + 1) * SECTOR_PAYLOAD_BYTES];
            for i in 0..DSD_BYTES_PER_CHANNEL_PER_SECTOR {
                let phase = (sec - 516) * DSD_BYTES_PER_CHANNEL_PER_SECTOR + i;
                s[i * 2] = if phase % 5 == 0 { 0xFE } else { 0xFF };
                s[i * 2 + 1] = if phase % 7 == 0 { 0x01 } else { 0x00 };
            }
        }
        fs::write(&iso, &img).unwrap();
        clear_sacd_toc_cache();

        let mode = SacdDirectMode::PcmFir64 {
            target_rate: 176_400,
            prefer_32bit: true,
        };
        let mut seq = SacdDirectTrackStream::open(&iso, 1, mode).unwrap();
        let mut full_pcm = vec![0u8; 700 * 8];
        let mut filled = 0usize;
        while filled < full_pcm.len() {
            let n = seq.pull_bytes(&mut full_pcm[filled..]).unwrap();
            assert!(n > 0);
            filled += n;
        }

        let mut seeker = SacdDirectTrackStream::open(&iso, 1, mode).unwrap();
        // 1. Mid-note seek crossing a sector boundary within the 32-byte FIR pre-roll window
        //    (frame 515 -> byte 1030; pre-roll reads bytes 998..1030 spanning rel_sec 0 and 1).
        assert_eq!(seeker.seek_frame(515), 515);
        let mut chunk = vec![0u8; 32 * 8];
        assert_eq!(seeker.pull_bytes(&mut chunk).unwrap(), chunk.len());
        assert_eq!(
            &chunk[..],
            &full_pcm[515 * 8..(515 + 32) * 8],
            "cross-sector FIR pre-roll seek must match sequential decode bit-for-bit"
        );

        // 2. Near-start seek (< filter_bytes from track byte 0): clamped to track.start_lsn
        //    with 0x69 DSD silence padding before byte 0.
        assert_eq!(seeker.seek_frame(5), 5);
        assert_eq!(seeker.pull_bytes(&mut chunk).unwrap(), chunk.len());
        assert_eq!(
            &chunk[..],
            &full_pcm[5 * 8..(5 + 32) * 8],
            "near-start FIR pre-roll seek must match sequential decode bit-for-bit"
        );

        // 3. Seek back to frame 0 matches cold start from byte 0.
        assert_eq!(seeker.seek_frame(0), 0);
        assert_eq!(seeker.pull_bytes(&mut chunk).unwrap(), chunk.len());
        assert_eq!(&chunk[..], &full_pcm[0..32 * 8]);
    }
}
