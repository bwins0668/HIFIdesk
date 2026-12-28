//! Incremental Parallel Local + MicroSD Music Library Scanner, `lofty` Tag/Cover Writeback,
//! CUE Multi-Track & SACD ISO Indexing, and Safe Permanent Deletion for Android DAP.
//!
//! Constraints (Snapdragon 680 + 4GB RAM):
//! - Parallel file probing is strictly capped at `MAX_SCAN_WORKERS = 3` worker threads so I/O
//!   saturates Internal UFS / MicroSD TF without starving active audio decoding or blowing RAM.
//! - Uses SQLite `(size_bytes, modified_at)` incremental probe caching (`local_file_probe_cache`)
//!   so unchanged tracks skip `lofty` entirely on rescans.
//! - Emits live `"library:scan-progress"` events through `Arc<dyn EventSink>` (zero `tauri`).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{Cursor, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant, UNIX_EPOCH};

use chrono::Utc;
use lofty::config::{ParseOptions, WriteOptions};
use lofty::file::{AudioFile, FileType, TaggedFileExt};
use lofty::picture::{MimeType, Picture, PictureType};
use lofty::probe::Probe;
use lofty::tag::{Accessor, ItemKey, Tag, TagExt, TagType};
use md5::{Digest, Md5};
use crate::SafeRegex;
use regex::Regex;
use serde::{Deserialize, Serialize};
use tracing::{debug, warn};
use walkdir::WalkDir;

use crate::audio::cue::{
    extract_embedded_cuesheet_from_flac, finalize_track_timings,
    parse_cue_file_with_duration_resolver, parse_cue_str, CueSheet,
};
use crate::audio::dop_stream::dsd_tier_label;
use crate::audio::pinyin_sort::{compute_pinyin_sort_key, traditional_to_simplified_char};
use crate::audio::sacd_iso::{
    format_sacd_track_uri, inspect_sacd_iso, is_sacd_iso_file, parse_sacd_track_uri, SacdIsoInfo,
};
use crate::audio::{AudioEngineCoordinator, DeletePlaybackPlan};
use crate::db::{AlbumV3Meta, Database, ScanDirCacheRow};
use crate::error::{AppError, AppResult};
use crate::models::{
    emit_event, AlbumCoverUpdateResult, AlbumPlayStat, AppSettings, EventSink,
    LibraryDeleteResult, LibraryScanProgressEvent, LibraryScanSummary, LocalAlbum, LocalTrack,
    NoopEventSink, NowPlayingDeleteResult, PagedAlbumsResult, PagedTracksResult, Playlist,
    UpdateLocalAlbumMetaRequest,
};

/// Strict maximum parallel probing worker threads for Snapdragon 680 4GB RAM.
pub const MAX_SCAN_WORKERS: usize = 3;

/// Supported local audio file extensions (lowercase, without leading dot).
/// Excludes unsupported compressed formats (`ape`, `wv`, `opus`) so unplayable tracks are not indexed.
pub const SUPPORTED_AUDIO_EXTENSIONS: &[&str] = &[
    "flac", "wav", "aiff", "aif", "dsf", "dff", "m4a", "alac", "mp3", "ogg",
];

/// Lazy embedded artwork URI prefix emitted during scan instead of dumping raw covers to cacheDir.
pub const AUDIO_COVER_URI_PREFIX: &str = "audio-cover://";

/// Virtual cue URI prefix for FLAC embedded `CUESHEET` metadata blocks (not a physical `.cue` file).
pub const EMBEDDED_CUE_URI_PREFIX: &str = "embedded-cue://";

/// Event topic emitted for live scan progress.
pub const LIBRARY_SCAN_PROGRESS_EVENT: &str = "library:scan-progress";

const COVER_STEM_PRIORITY: &[&str] = &[
    "cover", "folder", "front", "album", "artwork", "booklet", "cd", "disc",
];
const COVER_SUBDIR_NAMES: &[&str] = &[
    "artwork", "scans", "scan", "booklet", "covers", "cover", "images", "img", "art",
    "bk", "封面", "图片", "画册", "扫描", "扫描图", "内页",
];
const COVER_EXTENSIONS: &[&str] = &["jpg", "jpeg", "png", "webp", "bmp"];
const MIN_COVER_IMAGE_BYTES: u64 = 512;
const MIN_FALLBACK_IMAGE_BYTES: u64 = 5 * 1024;
const MAX_DSF_ID3_BYTES: u64 = 32 * 1024 * 1024;
const MAX_VALID_COVER_BYTES: usize = 15 * 1024 * 1024;
/// Fingerprint epoch XORed into `scan_dir_cache.dir_mtime_nanos` so v6.0.1 upgrades
/// automatically split mixed/singles folders, isolate per-track embedded/sidecar covers,
/// and re-group multi-disc albums while reusing `local_file_probe_cache`.
const SCANNER_RULE_EPOCH_NANOS_XOR: i64 = 0x6001_0007;

#[derive(Default)]
struct RawDirEntry {
    cue_files: Vec<PathBuf>,
    audio_files: Vec<PathBuf>,
    sacd_iso_files: Vec<PathBuf>,
    /// Deferred `(path, size_bytes, mtime_secs)` signatures materialized into
    /// `discovered_file_sigs` ONLY when a directory misses `scan_dir_cache`.
    file_sigs: Vec<(PathBuf, u64, i64)>,
    dir_mtime_secs: i64,
    dir_mtime_nanos: i64,
    file_count: i64,
    total_bytes: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ScanFileClass {
    Cue,
    Iso,
    SupportedAudio,
    CoverImage,
    Ignored,
}

/// Zero-syscall extension classifier run BEFORE `entry.metadata()` so non-media sidecars
/// (`.lrc`, `.log`, `.txt`, `.pdf`, `.m3u8`, etc.) incur `0` FUSE `stat()` calls.
#[inline]
fn classify_scan_file_path(path: &Path) -> ScanFileClass {
    if is_cue_file(path) {
        ScanFileClass::Cue
    } else if path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("iso"))
    {
        ScanFileClass::Iso
    } else if is_supported_audio_file(path) {
        ScanFileClass::SupportedAudio
    } else if is_cover_image_ext(path) {
        ScanFileClass::CoverImage
    } else {
        ScanFileClass::Ignored
    }
}

fn record_classified_file_into_dir(
    dir_map: &mut BTreeMap<PathBuf, RawDirEntry>,
    parent: &Path,
    file_path: PathBuf,
    class: ScanFileClass,
    md_opt: Option<std::fs::Metadata>,
) -> bool {
    let f_len = md_opt.as_ref().map(|m| m.len()).unwrap_or(0);
    let f_mtime = md_opt
        .as_ref()
        .and_then(metadata_mtime_pair)
        .unwrap_or((0, 0));

    match class {
        ScanFileClass::Cue => {
            if may_have_appledouble_header(&file_path, Some(f_len))
                && has_appledouble_magic(&file_path)
            {
                return false;
            }
            let d = if let Some(existing) = dir_map.get_mut(parent) {
                existing
            } else {
                dir_map.entry(parent.to_path_buf()).or_default()
            };
            d.cue_files.push(file_path);
            d.file_count = d.file_count.saturating_add(1);
            d.total_bytes = d.total_bytes.saturating_add(f_len as i64);
            update_max_mtime(
                &mut d.dir_mtime_secs,
                &mut d.dir_mtime_nanos,
                f_mtime.0,
                f_mtime.1,
            );
            true
        }
        ScanFileClass::Iso => {
            if !is_sacd_iso_file(&file_path) {
                return false;
            }
            let d = if let Some(existing) = dir_map.get_mut(parent) {
                existing
            } else {
                dir_map.entry(parent.to_path_buf()).or_default()
            };
            d.file_sigs.push((file_path.clone(), f_len, f_mtime.0));
            d.sacd_iso_files.push(file_path);
            d.file_count = d.file_count.saturating_add(1);
            d.total_bytes = d.total_bytes.saturating_add(f_len as i64);
            update_max_mtime(
                &mut d.dir_mtime_secs,
                &mut d.dir_mtime_nanos,
                f_mtime.0,
                f_mtime.1,
            );
            true
        }
        ScanFileClass::SupportedAudio => {
            if may_have_appledouble_header(&file_path, Some(f_len))
                && has_appledouble_magic(&file_path)
            {
                return false;
            }
            let d = if let Some(existing) = dir_map.get_mut(parent) {
                existing
            } else {
                dir_map.entry(parent.to_path_buf()).or_default()
            };
            d.file_sigs.push((file_path.clone(), f_len, f_mtime.0));
            d.audio_files.push(file_path);
            d.file_count = d.file_count.saturating_add(1);
            d.total_bytes = d.total_bytes.saturating_add(f_len as i64);
            update_max_mtime(
                &mut d.dir_mtime_secs,
                &mut d.dir_mtime_nanos,
                f_mtime.0,
                f_mtime.1,
            );
            true
        }
        ScanFileClass::CoverImage => {
            // Fold cover images into dir fingerprint so adding/replacing cover.jpg invalidates scan_dir_cache.
            let d = if let Some(existing) = dir_map.get_mut(parent) {
                existing
            } else {
                dir_map.entry(parent.to_path_buf()).or_default()
            };
            d.file_count = d.file_count.saturating_add(1);
            d.total_bytes = d.total_bytes.saturating_add(f_len as i64);
            update_max_mtime(
                &mut d.dir_mtime_secs,
                &mut d.dir_mtime_nanos,
                f_mtime.0,
                f_mtime.1,
            );
            false
        }
        ScanFileClass::Ignored => false,
    }
}

fn walk_subtree_into_map<F>(
    subtree_root: &Path,
    cancel_flag: Option<&AtomicBool>,
    dir_map: &mut BTreeMap<PathBuf, RawDirEntry>,
    on_media_file: &mut F,
) -> (u32, bool)
where
    F: FnMut(&Path, usize),
{
    let mut discovered: u32 = 0;

    for entry in WalkDir::new(subtree_root)
        .follow_links(false)
        .into_iter()
        .filter_entry(|e| {
            if e.depth() == 0 {
                return true;
            }
            let ft = e.file_type();
            if ft.is_symlink() {
                return false;
            }
            let Some(name) = e.file_name().to_str() else {
                return true;
            };
            if ft.is_dir() {
                !is_junk_directory_name(name)
            } else {
                if is_sweepable_orphan_temp_filename(name) {
                    let _ = sweep_stale_orphan_temp_file(e.path(), 600);
                    return false;
                }
                !is_junk_filename(name) && !is_temp_partial_filename(name)
            }
        })
        .flatten()
    {
        if cancel_flag.is_some_and(|f| f.load(Ordering::Relaxed)) {
            return (discovered, true);
        }
        let ft = entry.file_type();
        if ft.is_symlink() {
            continue;
        }
        let path = entry.path();
        if ft.is_dir() {
            if let Ok(md) = entry.metadata() {
                if let Some((ms, mn)) = metadata_mtime_pair(&md) {
                    let d = if let Some(existing) = dir_map.get_mut(path) {
                        existing
                    } else {
                        dir_map.entry(path.to_path_buf()).or_default()
                    };
                    update_max_mtime(&mut d.dir_mtime_secs, &mut d.dir_mtime_nanos, ms, mn);
                }
            }
            continue;
        }
        if !ft.is_file() {
            continue;
        }
        let class = classify_scan_file_path(path);
        if class == ScanFileClass::Ignored {
            continue;
        }
        let Some(parent) = path.parent() else {
            continue;
        };
        let md_opt = entry.metadata().ok();
        if record_classified_file_into_dir(dir_map, parent, path.to_path_buf(), class, md_opt) {
            discovered = discovered.saturating_add(1);
            on_media_file(parent, dir_map.len());
        }
    }

    (discovered, false)
}

fn merge_raw_dir_maps(
    dst: &mut BTreeMap<PathBuf, RawDirEntry>,
    src: BTreeMap<PathBuf, RawDirEntry>,
) {
    for (dir_path, mut entry) in src {
        if let Some(existing) = dst.get_mut(&dir_path) {
            existing.cue_files.append(&mut entry.cue_files);
            existing.audio_files.append(&mut entry.audio_files);
            existing.sacd_iso_files.append(&mut entry.sacd_iso_files);
            existing.file_sigs.append(&mut entry.file_sigs);
            existing.file_count = existing.file_count.saturating_add(entry.file_count);
            existing.total_bytes = existing.total_bytes.saturating_add(entry.total_bytes);
            update_max_mtime(
                &mut existing.dir_mtime_secs,
                &mut existing.dir_mtime_nanos,
                entry.dir_mtime_secs,
                entry.dir_mtime_nanos,
            );
        } else {
            dst.insert(dir_path, entry);
        }
    }
}

/// macOS AppleDouble resource fork magic (`00 05 16 07`).
pub const APPLEDOUBLE_MAGIC: [u8; 4] = [0x00, 0x05, 0x16, 0x07];

/// Summary returned after pruning missing folders and tracks from SQLite.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LibraryPruneResult {
    pub removed_albums: u32,
    pub removed_tracks: u32,
}

/// Summary returned after batch deleting multiple tracks and/or albums.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BatchDeleteSummary {
    pub removed_track_ids: Vec<String>,
    pub removed_album_ids: Vec<String>,
    pub updated_albums: Vec<LocalAlbum>,
    pub files_deleted: u32,
    pub shared_cue_preserved: bool,
    #[serde(default)]
    pub deleted_physical_paths: Vec<String>,
    #[serde(default)]
    pub invalidated_cover_uris: Vec<String>,
}

/// Alias matching the cross-platform `LibraryBatchDeleteResult` naming.
pub type LibraryBatchDeleteResult = BatchDeleteSummary;

/// Single-track metadata and embedded tag update request.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateLocalTrackMetaRequest {
    pub track_id: String,
    pub title: String,
    pub artist: String,
    #[serde(default)]
    pub album_title: Option<String>,
    #[serde(default)]
    pub track_no: Option<u32>,
    #[serde(default)]
    pub disc_no: Option<u32>,
}

/// Single subfolder node inside the indexed library hierarchical folder browser.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LibraryFolderEntry {
    pub path: String,
    pub name: String,
    pub sub_folder_count: u32,
    pub album_count: u32,
    pub track_count: u32,
    pub cover_path: Option<String>,
}

/// Current directory view returned by [`LibraryService::browse_indexed_folders`].
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LibraryFolderView {
    pub current_path: String,
    pub parent_path: Option<String>,
    pub breadcrumbs: Vec<(String, String)>,
    pub sub_folders: Vec<LibraryFolderEntry>,
    pub albums: Vec<LocalAlbum>,
}

/// Partial tag update applied via `lofty` (or Sony DSF ID3v2 trailer).
#[derive(Debug, Clone, Default)]
pub struct AudioTagPatch {
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub track_no: Option<u32>,
    pub disc_no: Option<u32>,
}

impl AudioTagPatch {
    pub fn is_empty(&self) -> bool {
        self.title
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .is_none()
            && self
                .artist
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .is_none()
            && self
                .album
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .is_none()
            && self.track_no.filter(|&n| n > 0).is_none()
            && self.disc_no.filter(|&n| n > 0).is_none()
    }
}

/// Embedded ID3v2 metadata extracted from a Sony `.dsf` trailer.
#[derive(Debug, Clone, Default)]
pub struct DsfId3Tags {
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album_artist: Option<String>,
    pub album: Option<String>,
    pub composer: Option<String>,
    pub label: Option<String>,
    pub catalog_no: Option<String>,
    pub year: Option<i32>,
    pub track_no: Option<u32>,
    pub disc_no: Option<u32>,
    pub has_embedded_cover: bool,
    pub embedded_cover: Option<(Vec<u8>, &'static str)>,
}

#[derive(Debug, Clone)]
pub struct AudioFileMeta {
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album_artist: Option<String>,
    pub album: Option<String>,
    pub composer: Option<String>,
    pub label: Option<String>,
    pub catalog_no: Option<String>,
    pub year: Option<i32>,
    pub track_no: Option<u32>,
    pub disc_no: Option<u32>,
    pub format: String,
    pub sample_rate: u32,
    pub bit_depth: u16,
    pub channels: u16,
    pub duration_secs: f64,
    pub bitrate_kbps: u32,
    pub embedded_cover: Option<(Vec<u8>, &'static str)>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CachedProbeMeta {
    title: Option<String>,
    artist: Option<String>,
    #[serde(default)]
    album_artist: Option<String>,
    album: Option<String>,
    #[serde(default)]
    composer: Option<String>,
    #[serde(default)]
    label: Option<String>,
    #[serde(default)]
    catalog_no: Option<String>,
    #[serde(default)]
    year: Option<i32>,
    track_no: Option<u32>,
    disc_no: Option<u32>,
    format: String,
    sample_rate: u32,
    bit_depth: u16,
    channels: u16,
    duration_secs: f64,
    bitrate_kbps: u32,
    #[serde(default)]
    has_embedded_cover: Option<bool>,
}

impl CachedProbeMeta {
    fn from_audio_meta(meta: &AudioFileMeta, has_embedded_cover: Option<bool>) -> Self {
        Self {
            title: meta.title.clone(),
            artist: meta.artist.clone(),
            album_artist: meta.album_artist.clone(),
            album: meta.album.clone(),
            composer: meta.composer.clone(),
            label: meta.label.clone(),
            catalog_no: meta.catalog_no.clone(),
            year: meta.year,
            track_no: meta.track_no,
            disc_no: meta.disc_no,
            format: meta.format.clone(),
            sample_rate: meta.sample_rate,
            bit_depth: meta.bit_depth,
            channels: meta.channels,
            duration_secs: meta.duration_secs,
            bitrate_kbps: meta.bitrate_kbps,
            has_embedded_cover,
        }
    }

    fn into_audio_meta(self) -> AudioFileMeta {
        AudioFileMeta {
            title: self.title,
            artist: self.artist,
            album_artist: self.album_artist,
            album: self.album,
            composer: self.composer,
            label: self.label,
            catalog_no: self.catalog_no,
            year: self.year,
            track_no: self.track_no,
            disc_no: self.disc_no,
            format: self.format,
            sample_rate: self.sample_rate,
            bit_depth: self.bit_depth,
            channels: self.channels,
            duration_secs: self.duration_secs,
            bitrate_kbps: self.bitrate_kbps,
            embedded_cover: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CachedSacdIsoEntry {
    size_bytes: u64,
    modified_at: i64,
    info: SacdIsoInfo,
}

// ============================================================================
// Junk Detection, HTML Entity Decoding & Binary Audio Header Probing
// ============================================================================

pub fn is_junk_directory_name(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    if lower.starts_with("_hiresdesk_dl_")
        || lower.starts_with("_hiresdesk_staging_")
        || lower.starts_with("_hiresdesk_pwtry_")
    {
        return true;
    }
    matches!(
        lower.as_str(),
        "__macosx"
            | ".spotlight-v100"
            | ".trashes"
            | ".fseventsd"
            | ".temporaryitems"
            | "lost.dir"
            | ".thumbnails"
            | "android"
            | "dcim"
            | "pictures"
            | "movies"
            | "alarms"
            | "notifications"
            | "ringtones"
            | "camera"
            | "system volume information"
    )
}

fn is_temp_partial_filename(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    lower.ends_with(".syncpart")
        || lower.ends_with(".hirespart")
        || lower.ends_with(".pcdlpart")
        || lower.ends_with(".hiresart_tmp")
        || lower.ends_with(".part")
        || lower.ends_with(".tmp")
        || lower.starts_with(".cover_tmp_")
}

#[inline]
fn is_sweepable_orphan_temp_filename(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    lower.starts_with(".cover_tmp_") || lower.ends_with(".hiresart_tmp")
}

/// Remove a stale internal `.cover_tmp_*` or `.hiresart_tmp` temporary file left behind
/// by an interrupted cover writeback or cancelled scan once older than `min_age_secs`.
pub fn sweep_stale_orphan_temp_file(path: &Path, min_age_secs: u64) -> bool {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    if !is_sweepable_orphan_temp_filename(name) {
        return false;
    }
    let Ok(md) = fs::metadata(path) else {
        return false;
    };
    if !md.is_file() {
        return false;
    }
    let Ok(modified) = md.modified() else {
        return false;
    };
    let Ok(age) = std::time::SystemTime::now().duration_since(modified) else {
        return false;
    };
    if age.as_secs() >= min_age_secs {
        fs::remove_file(path).is_ok()
    } else {
        false
    }
}

pub fn is_junk_filename(name: &str) -> bool {
    let trimmed = name.trim();
    if trimmed.starts_with("._") {
        return true;
    }
    let lower = trimmed.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        ".ds_store" | "thumbs.db" | "desktop.ini" | "__macosx" | ".spotlight-v100" | ".trashes"
    )
}

/// Fast non-I/O gate before `File::open` AppleDouble magic sniffing on exFAT TF cards:
/// - `._*` sidecars are already rejected by `is_junk_filename` with zero syscalls.
/// - Normal `.cue` sheets (> 128 B) and normal audio/cover files (> 4 KiB) without `._` prefix
///   never pay a `File::open` + `read(4)` FUSE roundtrip during directory traversal.
#[inline]
pub fn may_have_appledouble_header(path: &Path, known_len: Option<u64>) -> bool {
    if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
        if name.trim().starts_with("._") {
            return true;
        }
    }
    let max_stub_bytes = if is_cue_file(path) { 128 } else { 4_096 };
    let len = known_len.or_else(|| fs::metadata(path).ok().map(|m| m.len()));
    matches!(len, Some(sz) if (4..=max_stub_bytes).contains(&sz))
}

pub fn has_appledouble_magic(path: &Path) -> bool {
    let Ok(mut f) = File::open(path) else {
        return false;
    };
    let mut magic = [0u8; 4];
    f.read_exact(&mut magic).is_ok() && magic == APPLEDOUBLE_MAGIC
}

pub fn is_ignorable_junk_file(path: &Path) -> bool {
    if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
        if is_junk_filename(name) {
            return true;
        }
    }
    may_have_appledouble_header(path, None) && has_appledouble_magic(path)
}

/// Sanitize metadata text by removing embedded NULs and non-whitespace ASCII control chars.
pub fn sanitize_tag_text(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|&c| c != '\0' && (!c.is_ascii_control() || c.is_whitespace()))
        .collect();
    cleaned.trim().to_string()
}

/// Validate image magic bytes (`jpg` / `png` / `webp`).
pub fn detect_valid_image_magic(bytes: &[u8]) -> Option<&'static str> {
    if bytes.len() < 16 || bytes.len() > MAX_VALID_COVER_BYTES {
        return None;
    }
    if bytes.len() >= 3 && bytes[0..3] == [0xFF, 0xD8, 0xFF] {
        return Some("jpg");
    }
    if bytes.len() >= 4 && bytes[0..4] == [0x89, 0x50, 0x4E, 0x47] {
        return Some("png");
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Some("webp");
    }
    None
}

/// Decode common named and numeric HTML entities (e.g. `&#50924;`, `&#xC6EC;`, `&amp;`), running
/// up to two passes so double-escaped site titles decode cleanly.
pub fn decode_html_entities_text(input: &str) -> String {
    let mut cur = input.to_string();
    for _ in 0..2 {
        if !cur.contains('&') {
            break;
        }
        let next = decode_html_entities_once(&cur);
        if next == cur {
            break;
        }
        cur = next;
    }
    cur
}

fn decode_html_entities_once(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let bytes = s.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'&' {
            if let Some(semi_rel) = bytes[i + 1..].iter().take(12).position(|&b| b == b';') {
                let entity = &s[i + 1..i + 1 + semi_rel];
                let decoded = if let Some(hex_str) = entity
                    .strip_prefix("#x")
                    .or_else(|| entity.strip_prefix("#X"))
                {
                    u32::from_str_radix(hex_str, 16)
                        .ok()
                        .and_then(char::from_u32)
                        .map(|c| c.to_string())
                } else if let Some(dec_str) = entity.strip_prefix('#') {
                    dec_str
                        .parse::<u32>()
                        .ok()
                        .and_then(char::from_u32)
                        .map(|c| c.to_string())
                } else {
                    match entity {
                        "amp" => Some("&".to_string()),
                        "lt" => Some("<".to_string()),
                        "gt" => Some(">".to_string()),
                        "quot" => Some("\"".to_string()),
                        "apos" | "#39" => Some("'".to_string()),
                        "nbsp" => Some(" ".to_string()),
                        _ => None,
                    }
                };
                if let Some(repl) = decoded {
                    out.push_str(&repl);
                    i += semi_rel + 2;
                    continue;
                }
            }
        }
        let Some(ch) = s[i..].chars().next() else {
            break;
        };
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

#[derive(Debug, Clone, PartialEq)]
pub struct DsdHeaderInfo {
    pub format: String,
    pub sample_rate: u32,
    pub bit_depth: u16,
    pub channels: u16,
    pub duration_secs: f64,
    pub bitrate_kbps: u32,
    pub title: Option<String>,
    pub artist: Option<String>,
}

pub fn parse_dsf_header(path: &Path) -> Option<DsdHeaderInfo> {
    let mut f = File::open(path).ok()?;
    let mut header = [0u8; 80];
    f.read_exact(&mut header).ok()?;
    if &header[0..4] != b"DSD " {
        return None;
    }
    let dsd_chunk_size = u64::from_le_bytes(header[4..12].try_into().ok()?);
    if dsd_chunk_size < 28 {
        return None;
    }

    let fmt_offset = dsd_chunk_size;
    let mut fmt = [0u8; 52];
    if fmt_offset == 28 {
        fmt.copy_from_slice(&header[28..80]);
    } else {
        f.seek(SeekFrom::Start(fmt_offset)).ok()?;
        f.read_exact(&mut fmt).ok()?;
    }

    if &fmt[0..4] != b"fmt " {
        return None;
    }
    let channels = u32::from_le_bytes(fmt[24..28].try_into().ok()?).max(1);
    let sample_rate = u32::from_le_bytes(fmt[28..32].try_into().ok()?);
    let bits_per_sample = u32::from_le_bytes(fmt[32..36].try_into().ok()?).max(1);
    let sample_count = u64::from_le_bytes(fmt[36..44].try_into().ok()?);
    if sample_rate == 0 {
        return None;
    }

    let duration_secs = (sample_count as f64) / (sample_rate as f64);
    let bitrate_kbps = ((sample_rate as u64)
        .saturating_mul(bits_per_sample as u64)
        .saturating_mul(channels as u64)
        / 1000) as u32;

    Some(DsdHeaderInfo {
        format: dsd_tier_label(sample_rate).to_string(),
        sample_rate,
        bit_depth: bits_per_sample.min(u16::MAX as u32) as u16,
        channels: channels.min(u16::MAX as u32) as u16,
        duration_secs,
        bitrate_kbps,
        title: None,
        artist: None,
    })
}

pub fn parse_dff_header(path: &Path) -> Option<DsdHeaderInfo> {
    let mut f = File::open(path).ok()?;
    let file_len = f.metadata().ok()?.len();
    let mut top = [0u8; 16];
    f.read_exact(&mut top).ok()?;
    if &top[0..4] != b"FRM8" || &top[12..16] != b"DSD " {
        return None;
    }

    let mut sample_rate: u32 = 0;
    let mut channels: u16 = 2;
    let mut dsd_data_bytes: u64 = 0;
    let mut is_dst = false;
    let mut title: Option<String> = None;
    let mut artist: Option<String> = None;

    let mut pos: u64 = 16;
    while pos + 12 <= file_len {
        f.seek(SeekFrom::Start(pos)).ok()?;
        let mut ck = [0u8; 12];
        if f.read_exact(&mut ck).is_err() {
            break;
        }
        let id = &ck[0..4];
        let size = u64::from_be_bytes(ck[4..12].try_into().ok()?);
        let data_start = pos + 12;
        let data_end = data_start.saturating_add(size).min(file_len);

        match id {
            b"PROP" => {
                if size >= 4 {
                    let mut ptype = [0u8; 4];
                    if f.read_exact(&mut ptype).is_ok() && &ptype == b"SND " {
                        let mut sub_pos = data_start + 4;
                        while sub_pos + 12 <= data_end {
                            f.seek(SeekFrom::Start(sub_pos)).ok()?;
                            let mut sub_ck = [0u8; 12];
                            if f.read_exact(&mut sub_ck).is_err() {
                                break;
                            }
                            let sub_id = &sub_ck[0..4];
                            let sub_sz = u64::from_be_bytes(sub_ck[4..12].try_into().ok()?);
                            let sub_data = sub_pos + 12;
                            match sub_id {
                                b"FS  " if sub_sz >= 4 => {
                                    let mut b = [0u8; 4];
                                    if f.read_exact(&mut b).is_ok() {
                                        sample_rate = u32::from_be_bytes(b);
                                    }
                                }
                                b"CHNL" if sub_sz >= 2 => {
                                    let mut b = [0u8; 2];
                                    if f.read_exact(&mut b).is_ok() {
                                        let ch = u16::from_be_bytes(b);
                                        if ch > 0 {
                                            channels = ch;
                                        }
                                    }
                                }
                                b"CMPR" if sub_sz >= 4 => {
                                    let mut b = [0u8; 4];
                                    if f.read_exact(&mut b).is_ok() && &b == b"DST " {
                                        is_dst = true;
                                    }
                                }
                                _ => {}
                            }
                            let padded = sub_sz + (sub_sz & 1);
                            sub_pos = sub_data.saturating_add(padded);
                        }
                    }
                }
            }
            b"DSD " => dsd_data_bytes = size,
            b"DIIN" => {
                let mut sub_pos = data_start;
                while sub_pos + 12 <= data_end {
                    f.seek(SeekFrom::Start(sub_pos)).ok()?;
                    let mut sub_ck = [0u8; 12];
                    if f.read_exact(&mut sub_ck).is_err() {
                        break;
                    }
                    let sub_id = &sub_ck[0..4];
                    let sub_sz = u64::from_be_bytes(sub_ck[4..12].try_into().ok()?);
                    let sub_data = sub_pos + 12;
                    if (sub_id == b"DIAR" || sub_id == b"DITI") && sub_sz >= 4 && sub_sz <= 1024 {
                        let mut len_buf = [0u8; 4];
                        if f.read_exact(&mut len_buf).is_ok() {
                            let str_len = (u32::from_be_bytes(len_buf) as u64).min(sub_sz - 4);
                            let mut text_buf = vec![0u8; str_len as usize];
                            if f.read_exact(&mut text_buf).is_ok() {
                                let text = String::from_utf8_lossy(&text_buf).trim().to_string();
                                if !text.is_empty() {
                                    if sub_id == b"DIAR" {
                                        artist = Some(text);
                                    } else {
                                        title = Some(text);
                                    }
                                }
                            }
                        }
                    }
                    let padded = sub_sz + (sub_sz & 1);
                    sub_pos = sub_data.saturating_add(padded);
                }
            }
            _ => {}
        }

        let padded = size + (size & 1);
        let next_pos = data_start.saturating_add(padded);
        if next_pos <= pos {
            break;
        }
        pos = next_pos;
    }

    if sample_rate == 0 {
        return None;
    }

    let duration_secs = if !is_dst && dsd_data_bytes > 0 && channels > 0 {
        (dsd_data_bytes as f64 * 8.0) / (channels as f64 * sample_rate as f64)
    } else {
        0.0
    };
    let bitrate_kbps = ((sample_rate as u64).saturating_mul(channels as u64) / 1000) as u32;

    Some(DsdHeaderInfo {
        format: dsd_tier_label(sample_rate).to_string(),
        sample_rate,
        bit_depth: 1,
        channels,
        duration_secs,
        bitrate_kbps,
        title,
        artist,
    })
}

#[derive(Debug, Clone, PartialEq)]
pub struct AiffHeaderInfo {
    pub format: String,
    pub sample_rate: u32,
    pub bit_depth: u16,
    pub channels: u16,
    pub num_sample_frames: u32,
    pub duration_secs: f64,
    pub bitrate_kbps: u32,
}

pub fn decode_ieee_extended_80(bytes: [u8; 10]) -> f64 {
    let sign = (bytes[0] & 0x80) != 0;
    let exponent = (((bytes[0] & 0x7F) as u16) << 8) | (bytes[1] as u16);
    let mantissa = u64::from_be_bytes([
        bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7], bytes[8], bytes[9],
    ]);
    if exponent == 0x7FFF {
        return if (mantissa & 0x7FFF_FFFF_FFFF_FFFF) == 0 {
            if sign { f64::NEG_INFINITY } else { f64::INFINITY }
        } else {
            f64::NAN
        };
    }
    if exponent == 0 || mantissa == 0 {
        return 0.0;
    }
    let unbiased_exp = (exponent as i32) - 16_383;
    let significand = (mantissa as f64) * 2.0_f64.powi(-63);
    let value = significand * 2.0_f64.powi(unbiased_exp);
    if sign { -value } else { value }
}

pub fn parse_aiff_header(path: &Path) -> Option<AiffHeaderInfo> {
    let mut f = File::open(path).ok()?;
    let file_len = f.metadata().ok()?.len();
    if file_len < 12 {
        return None;
    }
    let mut top = [0u8; 12];
    f.read_exact(&mut top).ok()?;
    if &top[0..4] != b"FORM" || (&top[8..12] != b"AIFF" && &top[8..12] != b"AIFC") {
        return None;
    }

    let mut pos: u64 = 12;
    while pos.saturating_add(8) <= file_len {
        f.seek(SeekFrom::Start(pos)).ok()?;
        let mut ck = [0u8; 8];
        if f.read_exact(&mut ck).is_err() {
            break;
        }
        let id = &ck[0..4];
        let size = u32::from_be_bytes(ck[4..8].try_into().ok()?) as u64;
        let data_start = pos + 8;

        if id == b"COMM" && size >= 18 && data_start.saturating_add(18) <= file_len {
            let mut comm = [0u8; 18];
            f.read_exact(&mut comm).ok()?;
            let channels = u16::from_be_bytes([comm[0], comm[1]]).max(1);
            let num_sample_frames = u32::from_be_bytes([comm[2], comm[3], comm[4], comm[5]]);
            let mut bit_depth = u16::from_be_bytes([comm[6], comm[7]]);
            if bit_depth == 0 && size >= 22 && data_start.saturating_add(22) <= file_len {
                let mut comp = [0u8; 4];
                if f.read_exact(&mut comp).is_ok() {
                    bit_depth = match &comp {
                        b"in24" => 24,
                        b"in32" | b"fl32" => 32,
                        b"fl64" => 64,
                        _ => 0,
                    };
                }
            }

            let sr_bytes: [u8; 10] = comm[8..18].try_into().ok()?;
            let sample_rate_f64 = decode_ieee_extended_80(sr_bytes);
            if !sample_rate_f64.is_finite()
                || sample_rate_f64 <= 0.0
                || sample_rate_f64 > (u32::MAX as f64)
            {
                return None;
            }
            let sample_rate = sample_rate_f64.round() as u32;
            if sample_rate == 0 {
                return None;
            }

            let duration_secs = (num_sample_frames as f64) / sample_rate_f64;
            let bitrate_kbps = ((sample_rate as u64)
                .saturating_mul(bit_depth as u64)
                .saturating_mul(channels as u64)
                / 1000)
                .min(u32::MAX as u64) as u32;

            return Some(AiffHeaderInfo {
                format: "AIFF".to_string(),
                sample_rate,
                bit_depth,
                channels,
                num_sample_frames,
                duration_secs,
                bitrate_kbps,
            });
        }

        let padded = size.saturating_add(size & 1);
        let next_pos = data_start.saturating_add(padded);
        if next_pos <= pos {
            break;
        }
        pos = next_pos;
    }

    None
}

// ============================================================================
// `lofty` Tag & Embedded Cover Read/Write (FLAC Padding Fix + DSF ID3v2 Trailer)
// ============================================================================

fn parse_id3v2_tag_from_slice(id3_bytes: &[u8]) -> Option<Tag> {
    let chunk_size = u32::try_from(id3_bytes.len()).ok()?;
    let padded_chunk = chunk_size.saturating_add(chunk_size & 1);
    let riff_size = 12u32.checked_add(padded_chunk)?;
    let mut wav_buf = Vec::with_capacity(20 + padded_chunk as usize);
    wav_buf.extend_from_slice(b"RIFF");
    wav_buf.extend_from_slice(&riff_size.to_le_bytes());
    wav_buf.extend_from_slice(b"WAVE");
    wav_buf.extend_from_slice(b"ID3 ");
    wav_buf.extend_from_slice(&chunk_size.to_le_bytes());
    wav_buf.extend_from_slice(id3_bytes);
    if (chunk_size & 1) != 0 {
        wav_buf.push(0);
    }

    let tagged = Probe::with_file_type(Cursor::new(&wav_buf), FileType::Wav)
        .options(ParseOptions::new().read_properties(false))
        .read()
        .ok()?;

    tagged
        .tag(TagType::Id3v2)
        .cloned()
        .or_else(|| tagged.primary_tag().cloned())
        .or_else(|| tagged.first_tag().cloned())
}

/// Read the ID3v2 trailer referenced by a Sony `.dsf` file's `metadata_pointer` (`bytes[20..28]`).
pub fn read_dsf_id3_tags(path: &Path, extract_cover: bool) -> Option<DsfId3Tags> {
    let mut f = File::open(path).ok()?;
    let file_len = f.metadata().ok()?.len();
    if file_len < 28 {
        return None;
    }

    let mut header = [0u8; 28];
    f.read_exact(&mut header).ok()?;
    if &header[0..4] != b"DSD " {
        return None;
    }

    let metadata_pointer = u64::from_le_bytes(header[20..28].try_into().ok()?);
    if metadata_pointer < 28 || metadata_pointer >= file_len {
        return None;
    }

    let trailer_len = file_len - metadata_pointer;
    if trailer_len < 10 || trailer_len > MAX_DSF_ID3_BYTES {
        return None;
    }

    f.seek(SeekFrom::Start(metadata_pointer)).ok()?;
    let mut buf = vec![0u8; trailer_len as usize];
    f.read_exact(&mut buf).ok()?;
    if !buf.starts_with(b"ID3") {
        return None;
    }

    let tag = parse_id3v2_tag_from_slice(&buf)?;
    let title = tag
        .title()
        .map(|s| sanitize_tag_text(s.as_ref()))
        .filter(|s| !s.is_empty());
    let artist = tag
        .artist()
        .map(|s| sanitize_tag_text(s.as_ref()))
        .filter(|s| !s.is_empty());
    let album_artist = tag
        .get_string(&ItemKey::AlbumArtist)
        .map(sanitize_tag_text)
        .filter(|s| !s.is_empty());
    let album = tag
        .album()
        .map(|s| sanitize_tag_text(s.as_ref()))
        .filter(|s| !s.is_empty());
    let composer = tag
        .get_string(&ItemKey::Composer)
        .map(sanitize_tag_text)
        .filter(|s| !s.is_empty());
    let label = tag
        .get_string(&ItemKey::Label)
        .or_else(|| tag.get_string(&ItemKey::Publisher))
        .map(sanitize_tag_text)
        .filter(|s| !s.is_empty());
    let catalog_no = tag
        .get_string(&ItemKey::CatalogNumber)
        .map(sanitize_tag_text)
        .filter(|s| !s.is_empty());
    let year = tag
        .year()
        .map(|y| y as i32)
        .filter(|&y| (1900..=2099).contains(&y))
        .or_else(|| {
            tag.get_string(&ItemKey::RecordingDate)
                .or_else(|| tag.get_string(&ItemKey::OriginalReleaseDate))
                .and_then(|d| extract_release_year("", None, Some(d), None))
        });
    let track_no = tag.track();
    let disc_no = tag.disk();
    let has_embedded_cover = tag.pictures().iter().any(|pic| !pic.data().is_empty());
    let embedded_cover = if extract_cover {
        tag.pictures().first().and_then(|pic| {
            if pic.data().is_empty() {
                return None;
            }
            let pic_ext = detect_embedded_image_ext(pic.data(), pic.mime_type());
            Some((pic.data().to_vec(), pic_ext))
        })
    } else {
        None
    };

    Some(DsfId3Tags {
        title,
        artist,
        album_artist,
        album,
        composer,
        label,
        catalog_no,
        year,
        track_no,
        disc_no,
        has_embedded_cover,
        embedded_cover,
    })
}

fn ensure_flac_has_trailing_padding(path: &Path) -> AppResult<()> {
    let mut file = OpenOptions::new().read(true).write(true).open(path)?;
    let mut hdr = [0u8; 8];
    if file.read_exact(&mut hdr).is_err() || &hdr[0..4] != b"fLaC" {
        return Ok(());
    }
    let is_last = (hdr[4] & 0x80) != 0;
    let block_type = hdr[4] & 0x7F;
    if !is_last || block_type != 0 {
        return Ok(());
    }

    let streaminfo_len = ((hdr[5] as usize) << 16) | ((hdr[6] as usize) << 8) | (hdr[7] as usize);
    let insert_pos = 8usize + streaminfo_len;

    file.seek(SeekFrom::Start(0))?;
    let mut all_bytes = Vec::new();
    file.read_to_end(&mut all_bytes)?;
    if all_bytes.len() < insert_pos {
        return Ok(());
    }

    all_bytes[4] &= 0x7F;
    let padding_block: [u8; 8] = [0x81, 0x00, 0x00, 0x04, 0x00, 0x00, 0x00, 0x00];
    all_bytes.splice(insert_pos..insert_pos, padding_block);

    file.seek(SeekFrom::Start(0))?;
    file.write_all(&all_bytes)?;
    file.set_len(all_bytes.len() as u64)?;
    file.flush()?;
    Ok(())
}

fn apply_patch_to_tag(tag: &mut Tag, patch: &AudioTagPatch) {
    if let Some(title) = patch.title.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        tag.set_title(title.to_string());
    }
    if let Some(artist) = patch
        .artist
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        tag.set_artist(artist.to_string());
    }
    if let Some(album) = patch.album.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        tag.set_album(album.to_string());
    }
    if let Some(track_no) = patch.track_no.filter(|&n| n > 0) {
        tag.set_track(track_no);
    }
    if let Some(disc_no) = patch.disc_no.filter(|&n| n > 0) {
        tag.set_disk(disc_no);
    }
}

/// Write metadata tags into an audio file on disk (`lofty 0.22` + Sony `.dsf` ID3v2 trailer).
pub fn write_audio_tags(path: &Path, patch: &AudioTagPatch) -> AppResult<bool> {
    if patch.is_empty() {
        return Ok(false);
    }
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();

    match ext.as_str() {
        "dff" => Ok(false),
        "dsf" => write_dsf_id3_tags(path, patch),
        "flac" | "wav" | "mp3" | "m4a" | "alac" | "aiff" | "aif" | "ape" | "wv" | "ogg"
        | "opus" => {
            if ext == "flac" {
                ensure_flac_has_trailing_padding(path)?;
            }
            let probe = Probe::open(path)
                .map_err(|e| AppError::Io(format!("无法打开音频文件 {}: {e}", path.display())))?
                .guess_file_type()
                .map_err(|e| AppError::Parse(format!("无法识别音频文件格式 {}: {e}", path.display())))?;
            let mut tagged = probe
                .read()
                .map_err(|e| AppError::Parse(format!("无法读取音频标签 {}: {e}", path.display())))?;
            let required_type = if matches!(ext.as_str(), "wav" | "aiff" | "aif") {
                TagType::Id3v2
            } else {
                tagged.primary_tag_type()
            };
            if tagged.tag(required_type).is_none() {
                tagged.insert_tag(Tag::new(required_type));
            }
            let tag_types: Vec<TagType> = tagged.tags().iter().map(|t| t.tag_type()).collect();
            for tt in tag_types {
                if let Some(tag) = tagged.tag_mut(tt) {
                    apply_patch_to_tag(tag, patch);
                }
            }
            let mut write_opts = WriteOptions::new();
            if matches!(ext.as_str(), "wav" | "aiff" | "aif") {
                write_opts.use_id3v23(true);
            }
            tagged
                .save_to_path(path, write_opts)
                .map_err(|e| AppError::Io(format!("写入音频标签失败 {}: {e}", path.display())))?;
            Ok(true)
        }
        _ => Ok(false),
    }
}

fn compute_dsf_min_audio_end(file: &mut File, dsd_chunk_size: u64, file_len: u64) -> u64 {
    let mut min_audio_end = dsd_chunk_size;
    if dsd_chunk_size.saturating_add(12) <= file_len {
        if file.seek(SeekFrom::Start(dsd_chunk_size)).is_ok() {
            let mut fmt_hdr = [0u8; 12];
            if file.read_exact(&mut fmt_hdr).is_ok() && &fmt_hdr[0..4] == b"fmt " {
                let fmt_size = crate::read_u64_le(&fmt_hdr, 4).unwrap_or(0);
                let data_offset = dsd_chunk_size.saturating_add(fmt_size);
                min_audio_end = data_offset.min(file_len);
                if data_offset.saturating_add(12) <= file_len
                    && file.seek(SeekFrom::Start(data_offset)).is_ok()
                {
                    let mut data_hdr = [0u8; 12];
                    if file.read_exact(&mut data_hdr).is_ok() && &data_hdr[0..4] == b"data" {
                        let data_size = crate::read_u64_le(&data_hdr, 4).unwrap_or(0);
                        let computed_end = data_offset.saturating_add(data_size);
                        if computed_end <= file_len {
                            min_audio_end = computed_end;
                        }
                    }
                }
            }
        }
    }
    min_audio_end
}

fn write_dsf_id3_tags(path: &Path, patch: &AudioTagPatch) -> AppResult<bool> {
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .map_err(|e| AppError::Io(format!("无法打开 DSF 文件 {}: {e}", path.display())))?;
    let file_len = file.metadata()?.len();
    if file_len < 28 {
        return Err(AppError::Parse(format!("无效的 DSF 文件头: {}", path.display())));
    }
    let mut header = [0u8; 28];
    file.read_exact(&mut header)?;
    if &header[0..4] != b"DSD " {
        return Err(AppError::Parse(format!("文件不是 Sony DSF 格式: {}", path.display())));
    }
    let dsd_chunk_size = crate::read_u64_le(&header, 4)
        .ok_or_else(|| AppError::Parse(format!("无效的 DSF 文件头: {}", path.display())))?;
    let metadata_pointer = crate::read_u64_le(&header, 20)
        .ok_or_else(|| AppError::Parse(format!("无效的 DSF 文件头: {}", path.display())))?;
    if dsd_chunk_size < 28 || dsd_chunk_size >= file_len {
        return Err(AppError::Parse(format!("无效的 DSF 头块长度: {}", path.display())));
    }
    let min_audio_end = compute_dsf_min_audio_end(&mut file, dsd_chunk_size, file_len);

    let (audio_end, existing_tag) =
        if metadata_pointer >= min_audio_end && metadata_pointer < file_len {
            let trailer_len = file_len - metadata_pointer;
            if trailer_len <= MAX_DSF_ID3_BYTES {
                file.seek(SeekFrom::Start(metadata_pointer))?;
                let mut existing_buf = vec![0u8; trailer_len as usize];
                file.read_exact(&mut existing_buf)?;
                let parsed = if existing_buf.starts_with(b"ID3") {
                    parse_id3v2_tag_from_slice(&existing_buf)
                } else {
                    None
                };
                (metadata_pointer, parsed)
            } else {
                (file_len, None)
            }
        } else {
            (file_len, None)
        };

    let mut id3v2_tag = existing_tag
        .map(lofty::id3::v2::Id3v2Tag::from)
        .unwrap_or_default();
    if let Some(title) = patch.title.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        id3v2_tag.set_title(title.to_string());
    }
    if let Some(artist) = patch.artist.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        id3v2_tag.set_artist(artist.to_string());
    }
    if let Some(album) = patch.album.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        id3v2_tag.set_album(album.to_string());
    }
    if let Some(track_no) = patch.track_no.filter(|&n| n > 0) {
        id3v2_tag.set_track(track_no);
    }
    if let Some(disc_no) = patch.disc_no.filter(|&n| n > 0) {
        id3v2_tag.set_disk(disc_no);
    }

    let mut write_opts = WriteOptions::new();
    write_opts.use_id3v23(true);
    let mut id3_bytes = Vec::new();
    id3v2_tag
        .dump_to(&mut id3_bytes, write_opts)
        .map_err(|e| AppError::Parse(format!("序列化 DSF ID3v2.3 标签失败: {e}")))?;

    let new_total_size = audio_end
        .checked_add(id3_bytes.len() as u64)
        .ok_or_else(|| AppError::Parse("DSF 文件总大小溢出".to_string()))?;

    file.seek(SeekFrom::Start(audio_end))?;
    file.write_all(&id3_bytes)?;
    file.set_len(new_total_size)?;
    file.seek(SeekFrom::Start(12))?;
    file.write_all(&new_total_size.to_le_bytes())?;
    file.write_all(&audio_end.to_le_bytes())?;
    file.flush()?;
    Ok(true)
}

fn write_dsf_cover(path: &Path, image_bytes: &[u8], mime: &str) -> AppResult<bool> {
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .map_err(|e| AppError::Io(format!("无法打开 DSF 文件 {}: {e}", path.display())))?;
    let file_len = file.metadata()?.len();
    if file_len < 92 {
        return Err(AppError::Parse(format!("无效的 DSF 文件头: {}", path.display())));
    }
    let mut header = [0u8; 28];
    file.read_exact(&mut header)?;
    if &header[0..4] != b"DSD " {
        return Err(AppError::Parse(format!("文件不是 Sony DSF 格式: {}", path.display())));
    }
    let dsd_chunk_size = crate::read_u64_le(&header, 4)
        .ok_or_else(|| AppError::Parse(format!("无效的 DSF 文件头: {}", path.display())))?;
    let metadata_pointer = crate::read_u64_le(&header, 20)
        .ok_or_else(|| AppError::Parse(format!("无效的 DSF 文件头: {}", path.display())))?;
    if dsd_chunk_size < 28 || dsd_chunk_size >= file_len {
        return Err(AppError::Parse(format!("无效的 DSF 头块长度: {}", path.display())));
    }
    let min_audio_end = compute_dsf_min_audio_end(&mut file, dsd_chunk_size, file_len);

    let (audio_end, existing_tag) =
        if metadata_pointer >= min_audio_end && metadata_pointer < file_len {
            let trailer_len = file_len - metadata_pointer;
            if trailer_len <= MAX_DSF_ID3_BYTES {
                file.seek(SeekFrom::Start(metadata_pointer))?;
                let mut existing_buf = vec![0u8; trailer_len as usize];
                file.read_exact(&mut existing_buf)?;
                let parsed = if existing_buf.starts_with(b"ID3") {
                    parse_id3v2_tag_from_slice(&existing_buf)
                } else {
                    None
                };
                (metadata_pointer, parsed)
            } else {
                (file_len, None)
            }
        } else {
            (file_len, None)
        };

    let mut id3_tag = existing_tag
        .map(lofty::id3::v2::Id3v2Tag::from)
        .unwrap_or_default();
    id3_tag.remove_picture_type(PictureType::CoverFront);
    let picture = Picture::new_unchecked(
        PictureType::CoverFront,
        Some(MimeType::from_str(mime)),
        None,
        image_bytes.to_vec(),
    );
    id3_tag.insert(lofty::id3::v2::Frame::Picture(
        lofty::id3::v2::AttachedPictureFrame::new(lofty::TextEncoding::Latin1, picture),
    ));

    let mut write_opts = WriteOptions::new();
    write_opts.use_id3v23(true);
    let mut id3_bytes = Vec::new();
    id3_tag
        .dump_to(&mut id3_bytes, write_opts)
        .map_err(|e| AppError::Parse(format!("序列化 DSF ID3v2.3 APIC 标签失败: {e}")))?;

    let new_total_size = audio_end
        .checked_add(id3_bytes.len() as u64)
        .ok_or_else(|| AppError::Parse("DSF 文件总大小溢出".to_string()))?;

    file.seek(SeekFrom::Start(audio_end))?;
    file.write_all(&id3_bytes)?;
    file.set_len(new_total_size)?;
    file.seek(SeekFrom::Start(12))?;
    file.write_all(&new_total_size.to_le_bytes())?;
    file.write_all(&audio_end.to_le_bytes())?;
    file.flush()?;
    Ok(true)
}

fn detect_embedded_image_ext(bytes: &[u8], mime: Option<&MimeType>) -> &'static str {
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return "webp";
    }
    if bytes.len() >= 4 && bytes[0..4] == [0x89, 0x50, 0x4E, 0x47] {
        return "png";
    }
    if bytes.len() >= 3 && bytes[0..3] == [0xFF, 0xD8, 0xFF] {
        return "jpg";
    }
    match mime {
        Some(MimeType::Png) => "png",
        Some(MimeType::Unknown(s)) if s.to_ascii_lowercase().contains("webp") => "webp",
        _ => "jpg",
    }
}

/// Write an embedded `CoverFront` picture into an audio file on disk using `lofty`
/// (including `.wav` RIFF ID3v2 chunks and Sony `.dsf` ID3v2.3 `APIC` metadata trailers).
pub fn write_audio_cover(path: &Path, image_bytes: &[u8], mime: &str) -> AppResult<bool> {
    if image_bytes.is_empty() {
        return Ok(false);
    }
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();

    if ext == "dsf" {
        return write_dsf_cover(path, image_bytes, mime);
    }

    let supported = matches!(
        ext.as_str(),
        "flac"
            | "wav"
            | "mp3"
            | "m4a"
            | "alac"
            | "ogg"
            | "opus"
            | "wv"
            | "ape"
            | "aiff"
            | "aif"
    );
    if !supported {
        return Ok(false);
    }
    if ext == "flac" {
        ensure_flac_has_trailing_padding(path)?;
    }

    let probe = Probe::open(path)
        .map_err(|e| AppError::Io(format!("无法打开音频文件 {}: {e}", path.display())))?
        .guess_file_type()
        .map_err(|e| AppError::Parse(format!("无法识别音频文件格式 {}: {e}", path.display())))?;
    let mut tagged = probe
        .read()
        .map_err(|e| AppError::Parse(format!("无法读取音频标签 {}: {e}", path.display())))?;

    let target_tag_type = if matches!(ext.as_str(), "wav" | "aiff" | "aif") {
        TagType::Id3v2
    } else {
        tagged.primary_tag_type()
    };
    if tagged.tag(target_tag_type).is_none() {
        tagged.insert_tag(Tag::new(target_tag_type));
    }
    let Some(tag) = tagged.tag_mut(target_tag_type) else {
        return Ok(false);
    };

    tag.remove_picture_type(PictureType::CoverFront);
    let picture = Picture::new_unchecked(
        PictureType::CoverFront,
        Some(MimeType::from_str(mime)),
        Some(String::new()),
        image_bytes.to_vec(),
    );
    tag.push_picture(picture);

    let mut write_opts = WriteOptions::new();
    if matches!(ext.as_str(), "wav" | "aiff" | "aif") {
        write_opts.use_id3v23(true);
    }

    tagged
        .save_to_path(path, write_opts)
        .map_err(|e| AppError::Io(format!("写入音频内嵌封面失败 {}: {e}", path.display())))?;
    Ok(true)
}

/// Extract embedded `CoverFront` (or first picture) from an audio file (`lofty` + `.dsf` ID3v2).
pub fn extract_audio_cover(path: &Path) -> AppResult<Option<(Vec<u8>, &'static str)>> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();

    if ext == "dsf" {
        if let Some(dsf) = read_dsf_id3_tags(path, true) {
            if let Some((bytes, _)) = dsf.embedded_cover {
                if !bytes.is_empty() {
                    let img_ext = detect_embedded_image_ext(&bytes, None);
                    return Ok(Some((bytes, img_ext)));
                }
            }
        }
        return Ok(None);
    }

    let Ok(probe) = Probe::open(path) else {
        return Ok(None);
    };
    let Ok(probe) = probe.guess_file_type() else {
        return Ok(None);
    };
    let Ok(tagged) = probe.read() else {
        return Ok(None);
    };

    let primary_or_first = tagged.primary_tag().or_else(|| tagged.first_tag());
    let chosen = primary_or_first
        .and_then(|tag| tag.get_picture_type(PictureType::CoverFront))
        .or_else(|| {
            tagged
                .tags()
                .iter()
                .find_map(|tag| tag.get_picture_type(PictureType::CoverFront))
        })
        .or_else(|| primary_or_first.and_then(|tag| tag.pictures().first()))
        .or_else(|| tagged.tags().iter().find_map(|tag| tag.pictures().first()));

    if let Some(pic) = chosen {
        if !pic.data().is_empty() {
            let data = pic.data().to_vec();
            let img_ext = detect_embedded_image_ext(&data, pic.mime_type());
            return Ok(Some((data, img_ext)));
        }
    }

    Ok(None)
}

/// Lightweight check for whether an audio file carries embedded cover artwork
/// without copying raw 10 MB picture bytes or writing anything to `cacheDir/covers/`.
pub fn file_has_embedded_cover(path: &Path) -> bool {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();

    if ext == "dsf" {
        return read_dsf_id3_tags(path, false)
            .map(|t| t.has_embedded_cover)
            .unwrap_or(false);
    }

    let Ok(probe) = Probe::open(path) else {
        return false;
    };
    let Ok(probe) = probe.guess_file_type() else {
        return false;
    };
    let Ok(tagged) = probe
        .options(ParseOptions::new().read_properties(false))
        .read()
    else {
        return false;
    };

    tagged
        .tags()
        .iter()
        .any(|tag| tag.pictures().iter().any(|pic| !pic.data().is_empty()))
}

/// Probe an audio file using `lofty`, with custom binary header fallback for `.dsf` / `.dff` / `.aiff`.
pub fn probe_audio_file(path: &Path, extract_cover: bool) -> AudioFileMeta {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();

    let mut meta = AudioFileMeta {
        title: None,
        artist: None,
        album_artist: None,
        album: None,
        composer: None,
        label: None,
        catalog_no: None,
        year: None,
        track_no: None,
        disc_no: None,
        format: ext.to_ascii_uppercase(),
        sample_rate: 0,
        bit_depth: 0,
        channels: 2,
        duration_secs: 0.0,
        bitrate_kbps: 0,
        embedded_cover: None,
    };

    if ext == "dsf" {
        if let Some(dsd) = parse_dsf_header(path) {
            meta.format = dsd.format;
            meta.sample_rate = dsd.sample_rate;
            meta.bit_depth = dsd.bit_depth;
            meta.channels = dsd.channels;
            meta.duration_secs = dsd.duration_secs;
            meta.bitrate_kbps = dsd.bitrate_kbps;
        }
        if let Some(id3) = read_dsf_id3_tags(path, extract_cover) {
            meta.title = id3.title;
            meta.artist = id3.artist;
            meta.album_artist = id3.album_artist;
            meta.album = id3.album;
            meta.composer = id3.composer;
            meta.label = id3.label;
            meta.catalog_no = id3.catalog_no;
            meta.year = id3.year;
            meta.track_no = id3.track_no;
            meta.disc_no = id3.disc_no;
            meta.embedded_cover = id3.embedded_cover;
        }
    } else if ext == "dff" {
        if let Some(dsd) = parse_dff_header(path) {
            meta.format = dsd.format;
            meta.sample_rate = dsd.sample_rate;
            meta.bit_depth = dsd.bit_depth;
            meta.channels = dsd.channels;
            meta.duration_secs = dsd.duration_secs;
            meta.bitrate_kbps = dsd.bitrate_kbps;
            meta.title = dsd.title;
            meta.artist = dsd.artist;
        }
    }

    let mut lofty_set_channels = false;
    if let Ok(probe) = Probe::open(path) {
        if let Ok(tagged) = probe.read() {
            let props = tagged.properties();
            let dur = props.duration().as_secs_f64();
            if meta.duration_secs <= 0.0 && dur > 0.0 {
                meta.duration_secs = dur;
            }
            if meta.sample_rate == 0 {
                meta.sample_rate = props.sample_rate().unwrap_or(0);
            }
            if meta.bit_depth == 0 {
                meta.bit_depth = props.bit_depth().map(u16::from).unwrap_or(0);
            }
            if let Some(ch) = props.channels() {
                if ch > 0 {
                    meta.channels = u16::from(ch);
                    lofty_set_channels = true;
                }
            }
            if meta.bitrate_kbps == 0 {
                meta.bitrate_kbps = props.audio_bitrate().or(props.overall_bitrate()).unwrap_or(0);
            }

            let mut candidate_tags = Vec::new();
            if matches!(ext.as_str(), "wav" | "aiff" | "aif") {
                if let Some(id3) = tagged.tag(TagType::Id3v2) {
                    candidate_tags.push(id3);
                }
            }
            if let Some(primary) = tagged.primary_tag() {
                candidate_tags.push(primary);
            }
            for t in tagged.tags() {
                candidate_tags.push(t);
            }

            for tag in candidate_tags {
                if meta.title.is_none() {
                    meta.title = tag
                        .title()
                        .map(|s| sanitize_tag_text(s.as_ref()))
                        .filter(|s| !s.is_empty());
                }
                if meta.artist.is_none() {
                    meta.artist = tag
                        .artist()
                        .map(|s| sanitize_tag_text(s.as_ref()))
                        .filter(|s| !s.is_empty());
                }
                if meta.album_artist.is_none() {
                    meta.album_artist = tag
                        .get_string(&ItemKey::AlbumArtist)
                        .map(sanitize_tag_text)
                        .filter(|s| !s.is_empty());
                }
                if meta.album.is_none() {
                    meta.album = tag
                        .album()
                        .map(|s| sanitize_tag_text(s.as_ref()))
                        .filter(|s| !s.is_empty());
                }
                if meta.composer.is_none() {
                    meta.composer = tag
                        .get_string(&ItemKey::Composer)
                        .map(sanitize_tag_text)
                        .filter(|s| !s.is_empty());
                }
                if meta.label.is_none() {
                    meta.label = tag
                        .get_string(&ItemKey::Label)
                        .or_else(|| tag.get_string(&ItemKey::Publisher))
                        .map(sanitize_tag_text)
                        .filter(|s| !s.is_empty());
                }
                if meta.catalog_no.is_none() {
                    meta.catalog_no = tag
                        .get_string(&ItemKey::CatalogNumber)
                        .map(sanitize_tag_text)
                        .filter(|s| !s.is_empty());
                }
                if meta.year.is_none() {
                    meta.year = tag
                        .year()
                        .map(|y| y as i32)
                        .filter(|&y| (1900..=2099).contains(&y))
                        .or_else(|| {
                            tag.get_string(&ItemKey::RecordingDate)
                                .or_else(|| tag.get_string(&ItemKey::OriginalReleaseDate))
                                .and_then(|d| extract_release_year("", None, Some(d), None))
                        });
                }
                if meta.track_no.is_none() {
                    meta.track_no = tag.track();
                }
                if meta.disc_no.is_none() {
                    meta.disc_no = tag.disk();
                }
                if extract_cover && meta.embedded_cover.is_none() {
                    if let Some(pic) = tag
                        .get_picture_type(PictureType::CoverFront)
                        .or_else(|| tag.pictures().first())
                    {
                        if !pic.data().is_empty() {
                            let data = pic.data().to_vec();
                            let pic_ext = detect_embedded_image_ext(&data, pic.mime_type());
                            meta.embedded_cover = Some((data, pic_ext));
                        }
                    }
                }
            }
        }
    }

    if (ext == "aiff" || ext == "aif")
        && (meta.sample_rate == 0
            || meta.bit_depth == 0
            || meta.duration_secs <= 0.0
            || meta.bitrate_kbps == 0
            || !lofty_set_channels)
    {
        if let Some(aiff) = parse_aiff_header(path) {
            if meta.sample_rate == 0 {
                meta.sample_rate = aiff.sample_rate;
            }
            if meta.bit_depth == 0 {
                meta.bit_depth = aiff.bit_depth;
            }
            if !lofty_set_channels && aiff.channels > 0 {
                meta.channels = aiff.channels;
            }
            if meta.duration_secs <= 0.0 && aiff.duration_secs > 0.0 {
                meta.duration_secs = aiff.duration_secs;
            }
            if meta.bitrate_kbps == 0 {
                meta.bitrate_kbps = aiff.bitrate_kbps;
            }
            if meta.format.is_empty() || !meta.format.eq_ignore_ascii_case("aiff") {
                meta.format = aiff.format;
            }
        }
    }

    meta.title = meta
        .title
        .map(|s| decode_html_entities_text(&s).trim().to_string())
        .filter(|s| !s.is_empty());
    meta.artist = meta
        .artist
        .map(|s| decode_html_entities_text(&s).trim().to_string())
        .filter(|s| !s.is_empty());
    meta.album_artist = meta
        .album_artist
        .map(|s| decode_html_entities_text(&s).trim().to_string())
        .filter(|s| !s.is_empty());
    meta.album = meta
        .album
        .map(|s| decode_html_entities_text(&s).trim().to_string())
        .filter(|s| !s.is_empty());

    if ext == "alac" {
        meta.format = "ALAC".to_string();
    } else if ext == "aiff" || ext == "aif" {
        meta.format = "AIFF".to_string();
    } else if meta.format.is_empty() {
        meta.format = "AUDIO".to_string();
    }

    meta
}

/// Probe uncached audio files in parallel using scoped OS threads, strictly capped at
/// `MAX_SCAN_WORKERS = 3` (friendly to Snapdragon 680 4GB RAM).
pub fn parallel_probe_uncached_files(
    paths: &[PathBuf],
    cancel_flag: &AtomicBool,
    worker_count: usize,
) -> HashMap<PathBuf, AudioFileMeta> {
    if paths.is_empty() || cancel_flag.load(Ordering::Relaxed) {
        return HashMap::new();
    }

    let threads = worker_count.clamp(1, MAX_SCAN_WORKERS).min(paths.len());
    let next_index = AtomicUsize::new(0);

    let per_worker_results: Vec<Vec<(PathBuf, AudioFileMeta)>> = std::thread::scope(|scope| {
        let mut handles = Vec::with_capacity(threads);
        for _ in 0..threads {
            let next_index_ref = &next_index;
            handles.push(scope.spawn(move || {
                let mut local = Vec::new();
                loop {
                    if cancel_flag.load(Ordering::Relaxed) {
                        break;
                    }
                    let idx = next_index_ref.fetch_add(1, Ordering::Relaxed);
                    if idx >= paths.len() {
                        break;
                    }
                    let path = &paths[idx];
                    let meta = probe_audio_file(path, false);
                    local.push((path.clone(), meta));
                }
                local
            }));
        }

        let mut collected = Vec::with_capacity(threads);
        for handle in handles {
            if let Ok(chunk) = handle.join() {
                collected.push(chunk);
            }
        }
        collected
    });

    let total_probed: usize = per_worker_results.iter().map(Vec::len).sum();
    let mut results = HashMap::with_capacity(total_probed);
    for chunk in per_worker_results {
        for (path, meta) in chunk {
            results.insert(path, meta);
        }
    }
    results
}

pub fn is_supported_audio_file(path: &Path) -> bool {
    if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
        if is_junk_filename(name) {
            return false;
        }
    }
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    let lower = ext.to_ascii_lowercase();
    if lower == "iso" {
        return is_sacd_iso_file(path);
    }
    SUPPORTED_AUDIO_EXTENSIONS.contains(&lower.as_str())
}

pub fn is_cue_file(path: &Path) -> bool {
    if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
        if is_junk_filename(name) {
            return false;
        }
    }
    path.extension()
        .and_then(|e| e.to_str())
        .map(|ext| ext.eq_ignore_ascii_case("cue"))
        .unwrap_or(false)
}

// ============================================================================
// `LibraryService`: Internal + MicroSD Incremental Scanner, Tags & SQLite CRUD
// ============================================================================

#[derive(Clone)]
pub struct LibraryService {
    db: Database,
    covers_dir: PathBuf,
    event_sink: Arc<RwLock<Arc<dyn EventSink>>>,
    cancel_flag: Arc<AtomicBool>,
    scanning_flag: Arc<AtomicBool>,
}

struct ScanProgressGuard<'a> {
    service: &'a LibraryService,
    enabled: bool,
    finished: bool,
}

impl<'a> ScanProgressGuard<'a> {
    fn new(service: &'a LibraryService, enabled: bool) -> Self {
        if enabled {
            service.cancel_flag.store(false, Ordering::SeqCst);
            service.scanning_flag.store(true, Ordering::SeqCst);
        }
        Self {
            service,
            enabled,
            finished: false,
        }
    }
}

impl Drop for ScanProgressGuard<'_> {
    fn drop(&mut self) {
        if self.enabled {
            self.service.scanning_flag.store(false, Ordering::SeqCst);
            if !self.finished {
                self.service.emit_scan_progress(&LibraryScanProgressEvent {
                    running: false,
                    stage: "completed".to_string(),
                    progress: 100.0,
                    eta_seconds: Some(0),
                    ..Default::default()
                });
            }
        }
    }
}

impl LibraryService {
    pub fn new(db: Database) -> Self {
        Self::with_event_sink(db, Arc::new(NoopEventSink), None)
    }

    pub fn with_covers_dir(db: Database, covers_dir: PathBuf) -> Self {
        Self::with_event_sink(db, Arc::new(NoopEventSink), Some(covers_dir))
    }

    pub fn with_event_sink(
        db: Database,
        event_sink: Arc<dyn EventSink>,
        covers_dir: Option<PathBuf>,
    ) -> Self {
        Self {
            db,
            covers_dir: covers_dir.unwrap_or_else(default_covers_dir),
            event_sink: Arc::new(RwLock::new(event_sink)),
            cancel_flag: Arc::new(AtomicBool::new(false)),
            scanning_flag: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn set_event_sink(&self, sink: Arc<dyn EventSink>) {
        if let Ok(mut guard) = self.event_sink.write() {
            *guard = sink;
        }
    }

    pub fn cancel_scan(&self) {
        self.cancel_flag.store(true, Ordering::SeqCst);
    }

    pub fn is_scanning(&self) -> bool {
        self.scanning_flag.load(Ordering::SeqCst)
    }

    fn emit_scan_progress(&self, ev: &LibraryScanProgressEvent) {
        if let Ok(guard) = self.event_sink.read() {
            emit_event(guard.as_ref(), LIBRARY_SCAN_PROGRESS_EVENT, ev);
        }
    }

    /// Collect canonical browse keys for currently mounted removable MicroSD/OTG volumes
    /// (`total_bytes > 0`) so unmounted/ejected `/storage/<vol>` roots are never pruned from SQLite.
    fn collect_mounted_removable_volume_roots(&self) -> HashSet<String> {
        let settings = self.db.get_settings().unwrap_or_default();
        let vols = crate::ecosystem::discover_storage_volumes(
            &settings.default_download_dir,
            &settings.extra_library_dirs,
            settings.preferred_storage_root.as_deref(),
        );
        let mut mounted = HashSet::new();
        for v in vols {
            if v.total_bytes > 0 {
                if let Some(vol_root) = extract_removable_storage_volume_root(&v.root_path) {
                    mounted.insert(browse_path_key(&vol_root));
                }
                let clean_root = clean_browse_path(&v.root_path);
                if !clean_root.is_empty() {
                    mounted.insert(browse_path_key(&clean_root));
                }
            }
        }
        mounted
    }

    /// Prune albums whose directories disappeared and tracks whose audio files were removed externally,
    /// skipping any entries residing on currently offline/unmounted removable MicroSD/OTG volumes.
    pub fn prune_missing_entries(&self) -> AppResult<LibraryPruneResult> {
        let mounted_removable_roots = self.collect_mounted_removable_volume_roots();
        let albums = self.db.list_local_albums(None, None, false)?;
        let mut result = LibraryPruneResult::default();

        for album in albums {
            if is_under_offline_removable_volume(&album.folder_path, &mounted_removable_roots) {
                continue;
            }
            let folder_phys = extract_physical_path_from_uri_or_path(&album.folder_path);
            let folder_present = folder_phys.is_dir()
                || (folder_phys.is_file()
                    && folder_phys
                        .extension()
                        .and_then(|e| e.to_str())
                        .is_some_and(|e| {
                            e.eq_ignore_ascii_case("iso") || e.eq_ignore_ascii_case("cue")
                        }));
            if !folder_present {
                self.cleanup_album_cover_cache(&album.id, album.cover_path.as_deref());
                self.db.delete_local_album(&album.id)?;
                result.removed_albums = result.removed_albums.saturating_add(1);
                result.removed_tracks = result.removed_tracks.saturating_add(album.track_count);
                continue;
            }

            let tracks = self.db.get_album_tracks(&album.id)?;
            for track in tracks {
                if is_under_offline_removable_volume(&track.file_path, &mounted_removable_roots) {
                    continue;
                }
                if !extract_physical_path_from_uri_or_path(&track.file_path).is_file() {
                    if let Some((_, album_removed)) = self.db.delete_local_track(&track.id)? {
                        result.removed_tracks = result.removed_tracks.saturating_add(1);
                        if album_removed {
                            self.cleanup_album_cover_cache(&album.id, album.cover_path.as_deref());
                            result.removed_albums = result.removed_albums.saturating_add(1);
                        }
                    }
                }
            }
        }

        Ok(result)
    }

    /// Scan all configured Internal + MicroSD library roots (`default_download_dir`,
    /// `extra_library_dirs`, `preferred_storage_root`, and all discovered removable MicroSD TF
    /// cards such as `/storage/external_sd` on FiiO M21 or `/storage/<UUID>`).
    pub fn scan_all(&self) -> AppResult<LibraryScanSummary> {
        let settings = self.db.get_settings().unwrap_or_default();
        let mut raw_roots: Vec<PathBuf> = Vec::new();
        if !settings.default_download_dir.trim().is_empty() {
            raw_roots.push(PathBuf::from(settings.default_download_dir.trim()));
        }

        // Automatically include all mounted removable MicroSD TF card roots (scans `CD分轨`,
        // `DSD`, `Music`, `古典纯音`, etc. while skipping Android system directories) plus
        // internal `/storage/emulated/0/Music`.
        let discovered_volumes = crate::ecosystem::discover_storage_volumes(
            &settings.default_download_dir,
            &settings.extra_library_dirs,
            settings.preferred_storage_root.as_deref(),
        );
        for vol in discovered_volumes {
            if vol.is_removable {
                raw_roots.push(PathBuf::from(vol.root_path));
            } else if Path::new(&vol.music_path).is_dir() {
                raw_roots.push(PathBuf::from(vol.music_path));
            }
        }

        if let Some(ref pref) = settings.preferred_storage_root {
            let trimmed = pref.trim();
            if !trimmed.is_empty() {
                let p = PathBuf::from(trimmed);
                if p.is_dir() {
                    raw_roots.push(p);
                }
            }
        }
        for dir in &settings.extra_library_dirs {
            if !dir.trim().is_empty() {
                raw_roots.push(PathBuf::from(dir.trim()));
            }
        }
        self.scan_roots_internal(&raw_roots, true, false)
    }

    /// Scan an explicit list of Internal + MicroSD music directories with live progress emission.
    pub fn scan_roots(&self, raw_roots: &[PathBuf]) -> AppResult<LibraryScanSummary> {
        let single_prefix = raw_roots.len() == 1;
        self.scan_roots_internal(raw_roots, false, single_prefix)
    }

    fn scan_roots_internal(
        &self,
        raw_roots: &[PathBuf],
        prune_ghosts: bool,
        single_folder_prefix: bool,
    ) -> AppResult<LibraryScanSummary> {
        let mut seen = HashSet::new();
        let mut roots = Vec::new();
        for root in raw_roots {
            // Canonicalize root dirs ONCE (never per file inside hot loops!).
            let norm = normalize_path_key(root);
            if seen.insert(norm) && root.exists() {
                roots.push(root.clone());
            }
        }

        let scanned_dirs = roots.len() as u32;
        if !roots.is_empty() {
            self.scan_roots_with_progress(&roots, true, prune_ghosts, single_folder_prefix)?;
        }

        let (albums_count, tracks_count) = self.db.count_library()?;
        Ok(LibraryScanSummary {
            albums_count,
            tracks_count,
            scanned_dirs,
        })
    }

    /// Register a new extra local/MicroSD music directory in settings and scan it immediately.
    pub fn add_library_folder(&self, folder: &str) -> AppResult<LibraryScanSummary> {
        let path = PathBuf::from(folder.trim());
        if !path.is_dir() {
            return Err(AppError::InvalidInput(format!(
                "Directory does not exist: {}",
                folder
            )));
        }
        let mut settings = self.db.get_settings().unwrap_or_default();
        let norm_new = normalize_path_key(&path);
        let already_present = settings
            .extra_library_dirs
            .iter()
            .any(|d| normalize_path_key(Path::new(d)) == norm_new)
            || normalize_path_key(Path::new(&settings.default_download_dir)) == norm_new;

        if !already_present {
            settings
                .extra_library_dirs
                .push(path.to_string_lossy().into_owned());
            self.db.save_settings(&settings)?;
        }

        let scanned = self.scan_roots_with_progress(&[path], true, false, true)?;
        let tracks_count: u32 = scanned.iter().map(|a| a.track_count).sum();
        Ok(LibraryScanSummary {
            albums_count: scanned.len() as u32,
            tracks_count,
            scanned_dirs: 1,
        })
    }

    /// Remove a directory from `extra_library_dirs`.
    pub fn remove_library_folder(&self, folder: &str) -> AppResult<AppSettings> {
        let target_key = normalize_path_key(Path::new(folder.trim()));
        let mut settings = self.db.get_settings().unwrap_or_default();
        settings
            .extra_library_dirs
            .retain(|d| normalize_path_key(Path::new(d)) != target_key);
        self.db.save_settings(&settings)?;
        Ok(settings)
    }

    /// Incrementally scan a single album folder (called after extraction, LAN sync, CUE split, or SACD extract).
    pub fn scan_album_folder(&self, folder: &Path) -> AppResult<Vec<LocalAlbum>> {
        if !folder.exists() {
            return Err(AppError::NotFound(format!(
                "Folder does not exist: {}",
                folder.display()
            )));
        }
        self.scan_roots_with_progress(&[folder.to_path_buf()], false, false, true)
    }

    fn flush_probe_cache_upserts(&self, pending: HashMap<String, (u64, i64, String)>) {
        if pending.is_empty() {
            return;
        }
        let batch: Vec<(String, u64, i64, String)> = pending
            .into_iter()
            .map(|(k, (size_bytes, modified_at, meta_json))| (k, size_bytes, modified_at, meta_json))
            .collect();
        if let Err(err) = self.db.upsert_local_probe_cache_batch(&batch) {
            warn!("Failed persisting local audio probe cache batch: {}", err);
        }
    }

    fn scan_roots_with_progress(
        &self,
        roots: &[PathBuf],
        emit_events: bool,
        prune_ghosts: bool,
        single_folder_prefix: bool,
    ) -> AppResult<Vec<LocalAlbum>> {
        const PREPROBE_BATCH_TARGET: usize = 36;
        const PREPROBE_LOOKAHEAD_DIRS: usize = 24;
        const PREPROBE_MIN_PARALLEL: usize = 6;

        let scan_generation = Utc::now().timestamp_millis().max(1);
        let mut progress_guard = ScanProgressGuard::new(self, emit_events);

        // Defer `local_file_probe_cache` loading strictly until after `scan_dir_cache` filtering:
        // a 0-change hot incremental rescan reads 0 rows and allocates 0 B of `meta_json`.
        let mut persistent_cache: HashMap<String, (u64, i64, String)> = HashMap::new();
        let mut pending_cache_upserts: HashMap<String, (u64, i64, String)> = HashMap::new();

        // Track canonicalized + lexical root keys ONCE (zero per-file canonicalize in hot loops).
        let mut root_keys: Vec<String> = Vec::with_capacity(roots.len() * 2);
        for r in roots {
            let lex = normalize_path_key_lexical(r);
            if !root_keys.contains(&lex) {
                root_keys.push(lex);
            }
            let canon = normalize_path_key(r);
            if !root_keys.contains(&canon) {
                root_keys.push(canon);
            }
        }

        if emit_events {
            let first_label = roots
                .first()
                .and_then(|p| p.file_name().or_else(|| Some(p.as_os_str())))
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default();
            self.emit_scan_progress(&LibraryScanProgressEvent {
                running: true,
                stage: "discovering".to_string(),
                current_dir: first_label,
                ..Default::default()
            });
        }

        let mut raw_dirs: BTreeMap<PathBuf, RawDirEntry> = BTreeMap::new();
        let mut discovered_file_sigs: HashMap<String, (u64, i64)> = HashMap::new();
        let mut discovered_files: u32 = 0;
        let mut last_discover_emit = Instant::now() - Duration::from_millis(200);
        let mut cancelled = false;

        let cancel_opt = if emit_events {
            Some(self.cancel_flag.as_ref())
        } else {
            None
        };

        'discover: for root in roots {
            if emit_events && self.cancel_flag.load(Ordering::Relaxed) {
                cancelled = true;
                break 'discover;
            }
            let Ok(root_md) = fs::symlink_metadata(root) else {
                continue;
            };
            let root_ft = root_md.file_type();
            if root_ft.is_symlink() {
                continue;
            }
            if root_ft.is_file() {
                if let Some(name) = root.file_name().and_then(|n| n.to_str()) {
                    if is_junk_filename(name) || is_temp_partial_filename(name) {
                        continue;
                    }
                }
                let class = classify_scan_file_path(root);
                if class != ScanFileClass::Ignored {
                    if let Some(parent) = root.parent() {
                        if record_classified_file_into_dir(
                            &mut raw_dirs,
                            parent,
                            root.clone(),
                            class,
                            Some(root_md),
                        ) {
                            discovered_files = discovered_files.saturating_add(1);
                        }
                    }
                }
                continue;
            }
            if !root_ft.is_dir() {
                continue;
            }

            // Seed root directory mtime before partitioning immediate children.
            if let Some((ms, mn)) = metadata_mtime_pair(&root_md) {
                let d = raw_dirs.entry(root.clone()).or_default();
                update_max_mtime(&mut d.dir_mtime_secs, &mut d.dir_mtime_nanos, ms, mn);
            }

            let mut top_subdirs: Vec<PathBuf> = Vec::new();
            let Ok(root_entries) = fs::read_dir(root) else {
                continue;
            };
            for child_res in root_entries {
                if emit_events && self.cancel_flag.load(Ordering::Relaxed) {
                    cancelled = true;
                    break 'discover;
                }
                let Ok(child_ent) = child_res else {
                    continue;
                };
                let Ok(ft) = child_ent.file_type() else {
                    continue;
                };
                if ft.is_symlink() {
                    continue;
                }
                let child_path = child_ent.path();
                if let Some(name) = child_ent.file_name().to_str() {
                    if ft.is_dir() {
                        if is_junk_directory_name(name) {
                            continue;
                        }
                    } else {
                        if is_sweepable_orphan_temp_filename(name) {
                            let _ = sweep_stale_orphan_temp_file(&child_path, 600);
                            continue;
                        }
                        if is_junk_filename(name) || is_temp_partial_filename(name) {
                            continue;
                        }
                    }
                }

                if ft.is_dir() {
                    top_subdirs.push(child_path);
                } else if ft.is_file() {
                    let class = classify_scan_file_path(&child_path);
                    if class == ScanFileClass::Ignored {
                        continue;
                    }
                    let md_opt = child_ent.metadata().ok();
                    if record_classified_file_into_dir(
                        &mut raw_dirs,
                        root,
                        child_path,
                        class,
                        md_opt,
                    ) {
                        discovered_files = discovered_files.saturating_add(1);
                        if emit_events && last_discover_emit.elapsed() >= Duration::from_millis(120)
                        {
                            let cur_label = root
                                .file_name()
                                .and_then(|n| n.to_str())
                                .unwrap_or_default()
                                .to_string();
                            self.emit_scan_progress(&LibraryScanProgressEvent {
                                running: true,
                                stage: "discovering".to_string(),
                                dirs_done: 0,
                                dirs_total: raw_dirs.len() as u32,
                                files_done: 0,
                                files_total: discovered_files,
                                albums_indexed: 0,
                                tracks_indexed: 0,
                                progress: 0.0,
                                eta_seconds: None,
                                current_dir: cur_label,
                            });
                            last_discover_emit = Instant::now();
                        }
                    }
                }
            }

            top_subdirs.sort();

            if top_subdirs.len() <= 1 {
                for sub in &top_subdirs {
                    let (_, aborted) = walk_subtree_into_map(
                        sub,
                        cancel_opt,
                        &mut raw_dirs,
                        &mut |parent, dir_count| {
                            discovered_files = discovered_files.saturating_add(1);
                            if emit_events
                                && last_discover_emit.elapsed() >= Duration::from_millis(120)
                            {
                                let cur_label = parent
                                    .file_name()
                                    .and_then(|n| n.to_str())
                                    .unwrap_or_default()
                                    .to_string();
                                self.emit_scan_progress(&LibraryScanProgressEvent {
                                    running: true,
                                    stage: "discovering".to_string(),
                                    dirs_done: 0,
                                    dirs_total: dir_count as u32,
                                    files_done: 0,
                                    files_total: discovered_files,
                                    albums_indexed: 0,
                                    tracks_indexed: 0,
                                    progress: 0.0,
                                    eta_seconds: None,
                                    current_dir: cur_label,
                                });
                                last_discover_emit = Instant::now();
                            }
                        },
                    );
                    if aborted {
                        cancelled = true;
                        break 'discover;
                    }
                }
            } else {
                // Bounded 3-worker parallel subtree enumeration across top-level folders,
                // merged deterministically into `BTreeMap<PathBuf, RawDirEntry>`.
                let worker_count = top_subdirs.len().min(MAX_SCAN_WORKERS).max(1);
                let next_idx = AtomicUsize::new(0);
                let shared_discovered = AtomicU32::new(discovered_files);
                let shared_dirs = AtomicU32::new(raw_dirs.len() as u32);
                let progress_gate = Mutex::new(last_discover_emit);
                let subdirs_ref = &top_subdirs;
                let worker_outputs: Vec<(BTreeMap<PathBuf, RawDirEntry>, bool)> =
                    std::thread::scope(|scope| {
                        let mut handles = Vec::with_capacity(worker_count);
                        for _ in 0..worker_count {
                            let next_idx_ref = &next_idx;
                            let shared_discovered_ref = &shared_discovered;
                            let shared_dirs_ref = &shared_dirs;
                            let progress_gate_ref = &progress_gate;
                            let scanner_ref = self;
                            handles.push(scope.spawn(move || {
                                let mut local_map: BTreeMap<PathBuf, RawDirEntry> = BTreeMap::new();
                                let mut local_aborted = false;
                                let mut prev_local_dirs: usize = 0;
                                loop {
                                    if cancel_opt.is_some_and(|f| f.load(Ordering::Relaxed)) {
                                        local_aborted = true;
                                        break;
                                    }
                                    let idx = next_idx_ref.fetch_add(1, Ordering::Relaxed);
                                    if idx >= subdirs_ref.len() {
                                        break;
                                    }
                                    let (_, aborted) = walk_subtree_into_map(
                                        &subdirs_ref[idx],
                                        cancel_opt,
                                        &mut local_map,
                                        &mut |parent, local_dir_count| {
                                            if local_dir_count > prev_local_dirs {
                                                let delta =
                                                    (local_dir_count - prev_local_dirs) as u32;
                                                prev_local_dirs = local_dir_count;
                                                shared_dirs_ref
                                                    .fetch_add(delta, Ordering::Relaxed);
                                            }
                                            let total_f = shared_discovered_ref
                                                .fetch_add(1, Ordering::Relaxed)
                                                .saturating_add(1);
                                            if emit_events && (total_f & 63) == 0 {
                                                if let Ok(mut last_emit) =
                                                    progress_gate_ref.try_lock()
                                                {
                                                    if last_emit.elapsed()
                                                        >= Duration::from_millis(150)
                                                    {
                                                        *last_emit = Instant::now();
                                                        let cur_label = parent
                                                            .file_name()
                                                            .and_then(|n| n.to_str())
                                                            .unwrap_or_default()
                                                            .to_string();
                                                        scanner_ref.emit_scan_progress(
                                                            &LibraryScanProgressEvent {
                                                                running: true,
                                                                stage: "discovering".to_string(),
                                                                dirs_done: 0,
                                                                dirs_total: shared_dirs_ref
                                                                    .load(Ordering::Relaxed),
                                                                files_done: 0,
                                                                files_total: total_f,
                                                                albums_indexed: 0,
                                                                tracks_indexed: 0,
                                                                progress: 0.0,
                                                                eta_seconds: None,
                                                                current_dir: cur_label,
                                                            },
                                                        );
                                                    }
                                                }
                                            }
                                        },
                                    );
                                    if aborted {
                                        local_aborted = true;
                                        break;
                                    }
                                }
                                (local_map, local_aborted)
                            }));
                        }
                        let mut out = Vec::with_capacity(worker_count);
                        for h in handles {
                            if let Ok(res) = h.join() {
                                out.push(res);
                            }
                        }
                        out
                    });

                discovered_files = shared_discovered.load(Ordering::Relaxed);
                last_discover_emit = *progress_gate.lock().unwrap_or_else(|p| p.into_inner());
                for (local_map, local_aborted) in worker_outputs {
                    if local_aborted {
                        cancelled = true;
                    }
                    merge_raw_dir_maps(&mut raw_dirs, local_map);
                }
                if cancelled {
                    break 'discover;
                }
            }
        }

        if !cancelled {
            // Canonical sort inside every merged directory entry so multi-worker scheduling
            // never alters track order, folder fingerprints, or generated album IDs.
            for entry in raw_dirs.values_mut() {
                entry.cue_files.sort();
                entry.sacd_iso_files.sort();
                entry.audio_files.sort();
                entry.file_sigs.sort_by(|a, b| a.0.cmp(&b.0));
            }
        }

        if cancelled {
            self.flush_probe_cache_upserts(pending_cache_upserts);
            if emit_events {
                self.emit_scan_progress(&LibraryScanProgressEvent {
                    running: false,
                    stage: "cancelled".to_string(),
                    dirs_total: raw_dirs.len() as u32,
                    files_total: discovered_files,
                    eta_seconds: Some(0),
                    ..Default::default()
                });
                progress_guard.finished = true;
            }
            return Ok(Vec::new());
        }

        // Propagate artwork-only subfolder signatures (e.g. `Artwork/front.jpg`) up to parent album dir.
        let mut artwork_sig_bumps: Vec<(PathBuf, i64, i64, i64, i64)> = Vec::new();
        for (dir_path, info) in &raw_dirs {
            if info.cue_files.is_empty()
                && info.audio_files.is_empty()
                && info.sacd_iso_files.is_empty()
                && info.file_count > 0
            {
                let is_art = dir_path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|name| cover_subdir_rank(name).is_some());
                if is_art {
                    if let Some(parent) = dir_path.parent() {
                        artwork_sig_bumps.push((
                            parent.to_path_buf(),
                            info.dir_mtime_secs,
                            info.dir_mtime_nanos,
                            info.file_count,
                            info.total_bytes,
                        ));
                    }
                }
            }
        }
        for (parent, ms, mn, fc, tb) in artwork_sig_bumps {
            if let Some(pd) = raw_dirs.get_mut(&parent) {
                pd.file_count = pd.file_count.saturating_add(fc);
                pd.total_bytes = pd.total_bytes.saturating_add(tb);
                update_max_mtime(&mut pd.dir_mtime_secs, &mut pd.dir_mtime_nanos, ms, mn);
            }
        }

        // Separate into:
        // (A) Folder / Boxset album groups (merging CD1..CDN, Disc 1..N, Disk 1..N, 碟1..N, Vol.1..N into ONE parent LocalAlbum)
        // (B) Standalone `.iso` directories (each `.iso` yields its own isolated LocalAlbum record!)
        #[derive(Default)]
        struct DiscBucket {
            disc_dir: PathBuf,
            disc_hint: Option<u32>,
            cue_files: Vec<PathBuf>,
            audio_files: Vec<PathBuf>,
            file_sigs: Vec<(PathBuf, u64, i64)>,
        }

        #[derive(Default)]
        struct FolderAlbumGroup {
            album_dir: PathBuf,
            explicit_album_id: Option<String>,
            buckets: Vec<DiscBucket>,
            dir_mtime_secs: i64,
            dir_mtime_nanos: i64,
            file_count: i64,
            total_bytes: i64,
            has_merged_disc_subdirs: bool,
            is_sibling_merged: bool,
        }

        struct IsoDirGroup {
            parent_dir: PathBuf,
            iso_files: Vec<PathBuf>,
            file_sigs: Vec<(PathBuf, u64, i64)>,
            dir_mtime_secs: i64,
            dir_mtime_nanos: i64,
            file_count: i64,
            total_bytes: i64,
            shares_dir_with_audio: bool,
        }

        // Identify parent directories containing unrelated audio children (e.g. artist directories)
        // so child-disc-suffix merging never swallows an album into an artist-only root.
        let mut parent_has_unrelated_children: HashSet<PathBuf> = HashSet::new();
        for (dir_path, info) in &raw_dirs {
            if info.cue_files.is_empty() && info.audio_files.is_empty() {
                continue;
            }
            let Some(parent) = dir_path.parent() else {
                continue;
            };
            if is_disc_subfolder(dir_path) {
                continue;
            }
            let matches_parent = dir_path
                .file_name()
                .and_then(|n| n.to_str())
                .and_then(|dir_name| {
                    let (base, disc_opt) = strip_disc_suffix(dir_name);
                    disc_opt?;
                    let base_norm = normalize_work_token(&base);
                    if base_norm.is_empty() {
                        return None;
                    }
                    let parent_name = parent.file_name()?.to_str()?;
                    let parent_norm = normalize_work_token(parent_name);
                    let (_, parent_title) = parse_folder_album_info(parent);
                    let parent_title_norm = normalize_work_token(&parent_title);
                    Some(
                        (!parent_norm.is_empty() && base_norm == parent_norm)
                            || (!parent_title_norm.is_empty()
                                && base_norm.chars().count() >= 2
                                && base_norm == parent_title_norm),
                    )
                })
                .unwrap_or(false);
            if !matches_parent {
                parent_has_unrelated_children.insert(parent.to_path_buf());
            }
        }

        let mut folder_groups_map: BTreeMap<PathBuf, FolderAlbumGroup> = BTreeMap::new();
        let mut iso_dir_groups: Vec<IsoDirGroup> = Vec::new();

        for (dir_path, mut entry) in raw_dirs {
            let has_audio_or_cue = !entry.cue_files.is_empty() || !entry.audio_files.is_empty();
            let has_isos = !entry.sacd_iso_files.is_empty();
            if !has_audio_or_cue && !has_isos {
                continue;
            }
            entry.cue_files.sort();
            entry.audio_files.sort();
            entry.sacd_iso_files.sort();

            if has_isos {
                let iso_sigs = if has_audio_or_cue {
                    entry.file_sigs.clone()
                } else {
                    std::mem::take(&mut entry.file_sigs)
                };
                iso_dir_groups.push(IsoDirGroup {
                    parent_dir: dir_path.clone(),
                    iso_files: entry.sacd_iso_files,
                    file_sigs: iso_sigs,
                    dir_mtime_secs: entry.dir_mtime_secs,
                    dir_mtime_nanos: entry.dir_mtime_nanos,
                    file_count: entry.file_count,
                    total_bytes: entry.total_bytes,
                    shares_dir_with_audio: has_audio_or_cue,
                });
            }

            if has_audio_or_cue {
                let merge_into_parent: Option<(PathBuf, Option<u32>)> =
                    if is_disc_subfolder(&dir_path) {
                        dir_path
                            .parent()
                            .filter(|p| !is_storage_mount_root(p))
                            .map(|p| (p.to_path_buf(), parse_disc_number_from_folder(&dir_path)))
                    } else {
                        dir_path
                            .file_name()
                            .and_then(|n| n.to_str())
                            .and_then(|dir_name| {
                                let (base, disc_opt) = strip_disc_suffix(dir_name);
                                let disc_no = disc_opt?;
                                let base_norm = normalize_work_token(&base);
                                if base_norm.is_empty() {
                                    return None;
                                }
                                let parent = dir_path.parent()?;
                                if is_storage_mount_root(parent)
                                    || is_category_or_artist_root_dir(
                                        parent,
                                        &parent_has_unrelated_children,
                                    )
                                {
                                    return None;
                                }
                                let parent_name = parent.file_name()?.to_str()?;
                                let parent_norm = normalize_work_token(parent_name);
                                let (_, parent_title) = parse_folder_album_info(parent);
                                let parent_title_norm = normalize_work_token(&parent_title);
                                let matches_parent = (!parent_norm.is_empty()
                                    && base_norm == parent_norm)
                                    || (!parent_title_norm.is_empty()
                                        && base_norm.chars().count() >= 2
                                        && base_norm == parent_title_norm);
                                matches_parent.then(|| (parent.to_path_buf(), Some(disc_no)))
                            })
                    };

                let (target_album_dir, is_merged_child, disc_hint) = match merge_into_parent {
                    Some((parent, hint)) => (parent, true, hint),
                    None => (dir_path.clone(), false, None),
                };

                let group = folder_groups_map
                    .entry(target_album_dir.clone())
                    .or_insert_with(|| FolderAlbumGroup {
                        album_dir: target_album_dir,
                        ..Default::default()
                    });

                group.has_merged_disc_subdirs |= is_merged_child;
                group.file_count = group.file_count.saturating_add(entry.file_count);
                group.total_bytes = group.total_bytes.saturating_add(entry.total_bytes);
                update_max_mtime(
                    &mut group.dir_mtime_secs,
                    &mut group.dir_mtime_nanos,
                    entry.dir_mtime_secs,
                    entry.dir_mtime_nanos,
                );
                group.buckets.push(DiscBucket {
                    disc_dir: dir_path,
                    disc_hint,
                    cue_files: entry.cue_files,
                    audio_files: entry.audio_files,
                    file_sigs: entry.file_sigs,
                });
            }
        }

        // Sibling multi-disc folder merge: group single-bucket folders sharing the same parent_dir
        // where `strip_disc_suffix(folder_name)` yields `(clean_base, Some(disc_no))` with non-empty
        // `clean_base` and >= 2 siblings share `(parent_dir_norm, normalize_work_token(&clean_base))`
        // with distinct `disc_no`s.
        let mut sibling_candidates: BTreeMap<(String, String), Vec<(PathBuf, u32)>> = BTreeMap::new();
        for (album_dir, group) in &folder_groups_map {
            if group.buckets.len() != 1 || group.has_merged_disc_subdirs {
                continue;
            }
            let Some(parent_dir) = album_dir.parent() else {
                continue;
            };
            let Some(folder_name) = album_dir.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            let (clean_base, disc_opt) = strip_disc_suffix(folder_name);
            let Some(disc_no) = disc_opt else {
                continue;
            };
            if clean_base.trim().is_empty() {
                continue;
            }
            let base_norm = normalize_work_token(&clean_base);
            if base_norm.is_empty() {
                continue;
            }
            let parent_norm = normalize_path_key_lexical(parent_dir);
            sibling_candidates
                .entry((parent_norm, base_norm))
                .or_default()
                .push((album_dir.clone(), disc_no));
        }

        for ((parent_norm, base_norm), mut members) in sibling_candidates {
            if members.len() < 2 {
                continue;
            }
            let distinct_discs: HashSet<u32> = members.iter().map(|(_, d)| *d).collect();
            if distinct_discs.len() != members.len() {
                continue;
            }
            members.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)));

            let lowest_dir = members[0].0.clone();
            let merged_album_id =
                stable_md5_id(&format!("multidisc|{}|{}", parent_norm, base_norm));
            let mut merged = FolderAlbumGroup {
                album_dir: lowest_dir.clone(),
                explicit_album_id: Some(merged_album_id),
                buckets: Vec::with_capacity(members.len()),
                dir_mtime_secs: 0,
                dir_mtime_nanos: 0,
                file_count: 0,
                total_bytes: 0,
                has_merged_disc_subdirs: true,
                is_sibling_merged: true,
            };

            for (member_dir, disc_no) in members {
                if let Some(mut g) = folder_groups_map.remove(&member_dir) {
                    merged.file_count = merged.file_count.saturating_add(g.file_count);
                    merged.total_bytes = merged.total_bytes.saturating_add(g.total_bytes);
                    update_max_mtime(
                        &mut merged.dir_mtime_secs,
                        &mut merged.dir_mtime_nanos,
                        g.dir_mtime_secs,
                        g.dir_mtime_nanos,
                    );
                    for mut b in g.buckets.drain(..) {
                        b.disc_hint = Some(disc_no);
                        merged.buckets.push(b);
                    }
                }
            }

            if !merged.buckets.is_empty() {
                folder_groups_map.insert(lowest_dir, merged);
            }
        }

        // Sort disc buckets inside each merged boxset group by numeric disc hint then path.
        let mut ordered_folder_groups: Vec<FolderAlbumGroup> = folder_groups_map
            .into_values()
            .map(|mut g| {
                g.buckets.sort_by(|a, b| {
                    a.disc_hint
                        .unwrap_or(u32::MAX)
                        .cmp(&b.disc_hint.unwrap_or(u32::MAX))
                        .then_with(|| a.disc_dir.cmp(&b.disc_dir))
                });
                g
            })
            .collect();

        // Fold parent dir cover metadata into parent-merged boxset fingerprints.
        for g in &mut ordered_folder_groups {
            if g.has_merged_disc_subdirs && !g.is_sibling_merged {
                if let Ok(md) = fs::metadata(&g.album_dir) {
                    if let Some((ms, mn)) = metadata_mtime_pair(&md) {
                        update_max_mtime(&mut g.dir_mtime_secs, &mut g.dir_mtime_nanos, ms, mn);
                    }
                }
                if let Some(parent_cover) = find_folder_cover(&g.album_dir) {
                    if let Ok(md) = fs::metadata(&parent_cover) {
                        g.file_count = g.file_count.saturating_add(1);
                        g.total_bytes = g.total_bytes.saturating_add(md.len() as i64);
                        if let Some((ms, mn)) = metadata_mtime_pair(&md) {
                            update_max_mtime(
                                &mut g.dir_mtime_secs,
                                &mut g.dir_mtime_nanos,
                                ms,
                                mn,
                            );
                        }
                    }
                }
            }
        }

        let total_groups = (ordered_folder_groups.len() + iso_dir_groups.len()) as u32;
        let total_files: u32 = ordered_folder_groups
            .iter()
            .flat_map(|g| g.buckets.iter())
            .map(|b| (b.cue_files.len() + b.audio_files.len()) as u32)
            .sum::<u32>()
            + iso_dir_groups
                .iter()
                .map(|ig| ig.iso_files.len() as u32)
                .sum::<u32>();

        let mut indexed_albums = Vec::new();
        let mut live_album_ids: HashSet<String> = HashSet::new();
        let mut dirs_done: u32 = 0;
        let mut files_done: u32 = 0;
        let mut albums_indexed: u32 = 0;
        let mut tracks_indexed: u32 = 0;
        let index_started = Instant::now();
        let mut last_index_emit = Instant::now() - Duration::from_millis(200);
        let mut preprobed_until: usize = 0;
        let no_cancel = AtomicBool::new(false);
        let effective_cancel: &AtomicBool = if emit_events {
            self.cancel_flag.as_ref()
        } else {
            &no_cancel
        };

        if emit_events && total_groups > 0 {
            self.emit_scan_progress(&LibraryScanProgressEvent {
                running: true,
                stage: "indexing".to_string(),
                dirs_total: total_groups,
                files_total: total_files,
                ..Default::default()
            });
        }

        // Batch-load `scan_dir_cache` + existing album rows via the WAL read pool in 2 queries
        // (collapses 3 x 1,947 = 5,841 per-directory SQLite queries into O(1) RAM lookups!).
        let scan_dir_cache_map = self
            .db
            .load_all_scan_dir_cache_map()
            .unwrap_or_default();
        let all_existing_albums = self
            .db
            .list_local_albums(None, None, false)
            .unwrap_or_default();
        let mut existing_by_id: HashMap<String, LocalAlbum> =
            HashMap::with_capacity(all_existing_albums.len());
        let mut existing_by_folder: HashMap<String, Vec<LocalAlbum>> =
            HashMap::with_capacity(all_existing_albums.len());
        for alb in all_existing_albums {
            existing_by_folder
                .entry(alb.folder_path.clone())
                .or_default()
                .push(alb.clone());
            existing_by_id.insert(alb.id.clone(), alb);
        }
        let mut pending_dir_cache_upserts: Vec<ScanDirCacheRow> = Vec::new();

        // Precompute scan_dir_cache hits for folder groups to avoid unnecessary pre-probing!
        let mut folder_cache_hits: Vec<bool> = Vec::with_capacity(ordered_folder_groups.len());
        for group in &ordered_folder_groups {
            let dir_cache_key = normalize_path_key_lexical(&group.album_dir);
            let folder_str = group.album_dir.to_string_lossy();
            let cache_hit = scan_dir_cache_map.get(&dir_cache_key).is_some_and(|row| {
                row.dir_mtime_secs == group.dir_mtime_secs
                    && row.dir_mtime_nanos == epoch_tagged_dir_nanos(group.dir_mtime_nanos)
                    && row.file_count == group.file_count
                    && row.total_bytes == group.total_bytes
            });
            if cache_hit {
                if let Some(ref eid) = group.explicit_album_id {
                    if existing_by_id.contains_key(eid) {
                        folder_cache_hits.push(true);
                        continue;
                    }
                } else if existing_by_folder
                    .get(folder_str.as_ref())
                    .is_some_and(|list| list.iter().any(|a| !a.id.starts_with("iso_")))
                {
                    folder_cache_hits.push(true);
                    continue;
                }
            }
            // Populate `discovered_file_sigs` lazily ONLY for cache-miss directories
            for bucket in &group.buckets {
                for (p, sz, mt) in &bucket.file_sigs {
                    discovered_file_sigs.insert(normalize_path_key_lexical(p), (*sz, *mt));
                }
            }
            folder_cache_hits.push(false);
        }

        // Load `local_file_probe_cache` strictly on demand ONLY for cache-miss folder groups
        // (0 rows read / 0 B meta_json allocated when every directory hits `scan_dir_cache`).
        let miss_group_count = folder_cache_hits.iter().filter(|&&hit| !hit).count();
        if miss_group_count > 0 {
            if single_folder_prefix && roots.len() == 1 {
                let prefix_str = roots[0].to_string_lossy().into_owned();
                if let Ok(scoped) = self.db.load_local_probe_cache_for_prefix(&prefix_str) {
                    persistent_cache.reserve(scoped.len());
                    for (k, entry) in scoped {
                        persistent_cache.insert(k, entry.into_tuple());
                    }
                }
            } else {
                let mut miss_paths: Vec<String> = Vec::new();
                let mut seen_miss: HashSet<String> = HashSet::new();
                for (grp_idx, group) in ordered_folder_groups.iter().enumerate() {
                    if folder_cache_hits[grp_idx] {
                        continue;
                    }
                    for bucket in &group.buckets {
                        for p in &bucket.audio_files {
                            let norm = normalize_path_key_lexical(p);
                            if seen_miss.insert(norm.clone()) {
                                miss_paths.push(norm);
                            }
                            let raw = p.to_string_lossy().into_owned();
                            if seen_miss.insert(raw.clone()) {
                                miss_paths.push(raw);
                            }
                        }
                        for (p, _, _) in &bucket.file_sigs {
                            let norm = normalize_path_key_lexical(p);
                            if seen_miss.insert(norm.clone()) {
                                miss_paths.push(norm);
                            }
                        }
                    }
                }
                if !miss_paths.is_empty() {
                    if let Ok(scoped) = self.db.load_local_probe_cache_for_paths(&miss_paths) {
                        persistent_cache = scoped;
                    }
                }
            }
        }

        for grp_idx in 0..ordered_folder_groups.len() {
            if emit_events && self.cancel_flag.load(Ordering::Relaxed) {
                cancelled = true;
                break;
            }

            let group = &ordered_folder_groups[grp_idx];
            let dir_file_count: u32 = group
                .buckets
                .iter()
                .map(|b| (b.cue_files.len() + b.audio_files.len()) as u32)
                .sum();
            let dir_label = group
                .album_dir
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or_default()
                .to_string();

            if folder_cache_hits[grp_idx] {
                // FAST PATH: 0 changes in scan_dir_cache -> 0 SQLite queries/writes, 0 cover scan, 0 lofty probes!
                if let Some(ref eid) = group.explicit_album_id {
                    if let Some(alb) = existing_by_id.get(eid) {
                        live_album_ids.insert(alb.id.clone());
                        albums_indexed = albums_indexed.saturating_add(1);
                        tracks_indexed = tracks_indexed.saturating_add(alb.track_count);
                        indexed_albums.push(alb.clone());
                    }
                } else {
                    let folder_str = group.album_dir.to_string_lossy();
                    if let Some(existing) = existing_by_folder.get(folder_str.as_ref()) {
                        for alb in existing.iter().filter(|a| !a.id.starts_with("iso_")) {
                            live_album_ids.insert(alb.id.clone());
                            albums_indexed = albums_indexed.saturating_add(1);
                            tracks_indexed = tracks_indexed.saturating_add(alb.track_count);
                            indexed_albums.push(alb.clone());
                        }
                    }
                }
                dirs_done = dirs_done.saturating_add(1);
                files_done = files_done.saturating_add(dir_file_count);
                continue;
            }

            if grp_idx >= preprobed_until {
                let mut uncached_entries: Vec<(PathBuf, String, u64, i64)> = Vec::new();
                let mut seen_batch_keys: HashSet<String> = HashSet::new();
                let mut lookahead_idx = grp_idx;

                while lookahead_idx < ordered_folder_groups.len()
                    && uncached_entries.len() < PREPROBE_BATCH_TARGET
                    && (lookahead_idx - grp_idx) < PREPROBE_LOOKAHEAD_DIRS
                {
                    if emit_events && self.cancel_flag.load(Ordering::Relaxed) {
                        cancelled = true;
                        break;
                    }
                    if !folder_cache_hits[lookahead_idx] {
                        for bucket in &ordered_folder_groups[lookahead_idx].buckets {
                            for audio_path in &bucket.audio_files {
                                let norm_key = normalize_path_key_lexical(audio_path);
                                let sig = discovered_file_sigs
                                    .get(&norm_key)
                                    .copied()
                                    .or_else(|| file_size_and_mtime(audio_path));
                                if let Some((size_bytes, modified_at)) = sig {
                                    let is_cached = persistent_cache.get(&norm_key).is_some_and(
                                        |(c_size, c_mtime, _)| {
                                            *c_size == size_bytes && *c_mtime == modified_at
                                        },
                                    );
                                    if !is_cached && seen_batch_keys.insert(norm_key.clone()) {
                                        uncached_entries.push((
                                            audio_path.clone(),
                                            norm_key,
                                            size_bytes,
                                            modified_at,
                                        ));
                                    }
                                }
                            }
                        }
                    }
                    lookahead_idx += 1;
                }
                preprobed_until = lookahead_idx;

                if cancelled {
                    break;
                }

                if uncached_entries.len() >= PREPROBE_MIN_PARALLEL {
                    for chunk in uncached_entries.chunks(PREPROBE_BATCH_TARGET) {
                        if emit_events && self.cancel_flag.load(Ordering::Relaxed) {
                            cancelled = true;
                            break;
                        }
                        let chunk_paths: Vec<PathBuf> =
                            chunk.iter().map(|(p, _, _, _)| p.clone()).collect();
                        // Strictly capped at 3 worker threads for 4GB RAM Snapdragon 680.
                        let mut probed_map = parallel_probe_uncached_files(
                            &chunk_paths,
                            effective_cancel,
                            MAX_SCAN_WORKERS,
                        );
                        for (path, norm_key, size_bytes, modified_at) in chunk {
                            if let Some(probed) = probed_map.remove(path) {
                                let dto = CachedProbeMeta::from_audio_meta(&probed, None);
                                if let Ok(json) = serde_json::to_string(&dto) {
                                    let entry = (*size_bytes, *modified_at, json);
                                    persistent_cache.insert(norm_key.clone(), entry.clone());
                                    pending_cache_upserts.insert(norm_key.clone(), entry);
                                }
                            }
                        }
                        if pending_cache_upserts.len() >= 200 {
                            let to_flush = std::mem::take(&mut pending_cache_upserts);
                            self.flush_probe_cache_upserts(to_flush);
                        }
                    }
                    if cancelled || (emit_events && self.cancel_flag.load(Ordering::Relaxed)) {
                        cancelled = true;
                        break;
                    }
                }
            }

            let bucket_refs: Vec<(&Path, Option<u32>, &[PathBuf], &[PathBuf])> = group
                .buckets
                .iter()
                .map(|b| {
                    (
                        b.disc_dir.as_path(),
                        b.disc_hint,
                        b.cue_files.as_slice(),
                        b.audio_files.as_slice(),
                    )
                })
                .collect();

            let is_parent_with_children =
                parent_has_unrelated_children.contains(&group.album_dir);

            match self.index_album_group_with_cache(
                &group.album_dir,
                group.explicit_album_id.as_deref(),
                &bucket_refs,
                group.has_merged_disc_subdirs,
                is_parent_with_children,
                scan_generation,
                &discovered_file_sigs,
                &mut persistent_cache,
                &mut pending_cache_upserts,
            ) {
                Ok(albums) => {
                    if !albums.is_empty() {
                        for album in albums {
                            live_album_ids.insert(album.id.clone());
                            albums_indexed = albums_indexed.saturating_add(1);
                            tracks_indexed = tracks_indexed.saturating_add(album.track_count);
                            indexed_albums.push(album);
                        }
                        let cache_row = ScanDirCacheRow {
                            dir_path: normalize_path_key_lexical(&group.album_dir),
                            dir_mtime_secs: group.dir_mtime_secs,
                            dir_mtime_nanos: epoch_tagged_dir_nanos(group.dir_mtime_nanos),
                            file_count: group.file_count,
                            total_bytes: group.total_bytes,
                            last_scan_generation: scan_generation,
                            cached_sacd_json: None,
                        };
                        pending_dir_cache_upserts.push(cache_row);
                        if pending_dir_cache_upserts.len() >= 64 {
                            let batch = std::mem::take(&mut pending_dir_cache_upserts);
                            let _ = self.db.put_scan_dir_cache_batch(&batch);
                        }
                    }
                }
                Err(err) => {
                    warn!(
                        "Failed indexing album group '{}': {}",
                        group.album_dir.display(),
                        err
                    );
                }
            }

            dirs_done = dirs_done.saturating_add(1);
            files_done = files_done.saturating_add(dir_file_count);

            if pending_cache_upserts.len() >= 200 {
                let to_flush = std::mem::take(&mut pending_cache_upserts);
                self.flush_probe_cache_upserts(to_flush);
            }

            if emit_events
                && (dirs_done == total_groups
                    || last_index_emit.elapsed() >= Duration::from_millis(100))
            {
                let progress = if total_files > 0 {
                    ((files_done as f64 / total_files as f64) * 100.0).clamp(0.0, 100.0)
                } else {
                    100.0
                };
                let elapsed = index_started.elapsed().as_secs_f64();
                let eta_seconds = if files_done >= total_files {
                    Some(0)
                } else if files_done >= 3 && elapsed >= 0.5 {
                    let rate = (files_done as f64) / elapsed;
                    if rate > 0.01 {
                        Some((((total_files - files_done) as f64) / rate).ceil() as u64)
                    } else {
                        None
                    }
                } else {
                    None
                };

                self.emit_scan_progress(&LibraryScanProgressEvent {
                    running: true,
                    stage: "indexing".to_string(),
                    dirs_done,
                    dirs_total: total_groups,
                    files_done,
                    files_total: total_files,
                    albums_indexed,
                    tracks_indexed,
                    progress,
                    eta_seconds,
                    current_dir: dir_label,
                });
                last_index_emit = Instant::now();
            }
        }

        // Index standalone SACD `.iso` directories: each distinct `.iso` produces its own LocalAlbum record!
        if !cancelled {
            for ig in &iso_dir_groups {
                if emit_events && self.cancel_flag.load(Ordering::Relaxed) {
                    cancelled = true;
                    break;
                }
                let dir_key = if ig.shares_dir_with_audio {
                    format!("iso-dir|{}", normalize_path_key_lexical(&ig.parent_dir))
                } else {
                    normalize_path_key_lexical(&ig.parent_dir)
                };
                let folder_str = ig.parent_dir.to_string_lossy();
                let cached_row = scan_dir_cache_map.get(&dir_key).cloned();
                let iso_dir_cache_hit = cached_row.as_ref().is_some_and(|row| {
                    row.dir_mtime_secs == ig.dir_mtime_secs
                        && row.dir_mtime_nanos == epoch_tagged_dir_nanos(ig.dir_mtime_nanos)
                        && row.file_count == ig.file_count
                        && row.total_bytes == ig.total_bytes
                });

                if iso_dir_cache_hit {
                    let existing_isos: Vec<LocalAlbum> = existing_by_folder
                        .get(folder_str.as_ref())
                        .into_iter()
                        .flatten()
                        .filter(|a| a.id.starts_with("iso_"))
                        .cloned()
                        .collect();
                    let expected_ids: HashSet<String> = ig
                        .iso_files
                        .iter()
                        .map(|p| make_iso_album_id(p))
                        .collect();
                    let all_present = expected_ids
                        .iter()
                        .all(|eid| existing_isos.iter().any(|a| &a.id == eid));
                    if all_present && !existing_isos.is_empty() {
                        for alb in existing_isos {
                            if expected_ids.contains(&alb.id) {
                                live_album_ids.insert(alb.id.clone());
                                albums_indexed = albums_indexed.saturating_add(1);
                                tracks_indexed = tracks_indexed.saturating_add(alb.track_count);
                                indexed_albums.push(alb);
                            }
                        }
                        dirs_done = dirs_done.saturating_add(1);
                        files_done = files_done.saturating_add(ig.iso_files.len() as u32);
                        continue;
                    }
                }

                // Populate `discovered_file_sigs` lazily only on ISO cache miss
                for (p, sz, mt) in &ig.file_sigs {
                    discovered_file_sigs.insert(normalize_path_key_lexical(p), (*sz, *mt));
                }

                // Load cached SacdIsoInfo JSON map so unchanged ISOs avoid full re-parsing.
                let mut sacd_cache_map: HashMap<String, CachedSacdIsoEntry> = cached_row
                    .as_ref()
                    .and_then(|r| r.cached_sacd_json.as_deref())
                    .and_then(|json| serde_json::from_str(json).ok())
                    .unwrap_or_default();
                let mut sacd_cache_dirty = false;
                let allow_folder_cover_fallback =
                    ig.iso_files.len() == 1 && !ig.shares_dir_with_audio;

                for iso_path in &ig.iso_files {
                    if emit_events && self.cancel_flag.load(Ordering::Relaxed) {
                        cancelled = true;
                        break;
                    }
                    match self.index_single_sacd_iso(
                        &ig.parent_dir,
                        iso_path,
                        allow_folder_cover_fallback,
                        scan_generation,
                        &discovered_file_sigs,
                        &mut sacd_cache_map,
                        &mut sacd_cache_dirty,
                    ) {
                        Ok(Some(album)) => {
                            live_album_ids.insert(album.id.clone());
                            albums_indexed = albums_indexed.saturating_add(1);
                            tracks_indexed = tracks_indexed.saturating_add(album.track_count);
                            indexed_albums.push(album);
                        }
                        Ok(None) => {}
                        Err(err) => {
                            warn!(
                                "Failed indexing SACD ISO '{}': {}",
                                iso_path.display(),
                                err
                            );
                        }
                    }
                }

                let cached_sacd_json = if sacd_cache_dirty || !sacd_cache_map.is_empty() {
                    serde_json::to_string(&sacd_cache_map).ok()
                } else {
                    cached_row.and_then(|r| r.cached_sacd_json)
                };
                let cache_row = ScanDirCacheRow {
                    dir_path: dir_key,
                    dir_mtime_secs: ig.dir_mtime_secs,
                    dir_mtime_nanos: epoch_tagged_dir_nanos(ig.dir_mtime_nanos),
                    file_count: ig.file_count,
                    total_bytes: ig.total_bytes,
                    last_scan_generation: scan_generation,
                    cached_sacd_json,
                };
                pending_dir_cache_upserts.push(cache_row);
                if pending_dir_cache_upserts.len() >= 64 {
                    let batch = std::mem::take(&mut pending_dir_cache_upserts);
                    let _ = self.db.put_scan_dir_cache_batch(&batch);
                }

                dirs_done = dirs_done.saturating_add(1);
                files_done = files_done.saturating_add(ig.iso_files.len() as u32);
            }
        }

        if !pending_dir_cache_upserts.is_empty() {
            let _ = self.db.put_scan_dir_cache_batch(&pending_dir_cache_upserts);
        }
        self.flush_probe_cache_upserts(pending_cache_upserts);

        // Prune ghost albums under actively scanned roots on full `scan_all` (e.g. deleted dirs,
        // deleted standalone `.iso` files, or pre-v3 unmerged `CD1/CD2/CD3` child rows),
        // strictly skipping any album on an offline/unmounted removable MicroSD/OTG volume.
        if prune_ghosts && !cancelled {
            let mounted_removable_roots = self.collect_mounted_removable_volume_roots();
            if let Ok(all_db_albums) = self.db.list_all_album_folders() {
                for (alb_id, alb_folder) in all_db_albums {
                    if live_album_ids.contains(&alb_id) {
                        continue;
                    }
                    if is_under_offline_removable_volume(&alb_folder, &mounted_removable_roots) {
                        continue;
                    }
                    let alb_key = normalize_path_key_lexical(Path::new(&alb_folder));
                    let under_scanned_root = root_keys
                        .iter()
                        .any(|rk| is_same_or_ancestor_key(rk, &alb_key));
                    if under_scanned_root {
                        let existing_cover = self
                            .db
                            .get_local_album(&alb_id)
                            .ok()
                            .flatten()
                            .and_then(|a| a.cover_path);
                        self.cleanup_album_cover_cache(&alb_id, existing_cover.as_deref());
                        let _ = self.db.delete_local_album(&alb_id);
                    }
                }
            }
        }

        if emit_events {
            let final_progress = if cancelled {
                if total_files > 0 {
                    ((files_done as f64 / total_files as f64) * 100.0).clamp(0.0, 100.0)
                } else {
                    0.0
                }
            } else {
                100.0
            };
            self.emit_scan_progress(&LibraryScanProgressEvent {
                running: false,
                stage: if cancelled { "cancelled" } else { "completed" }.to_string(),
                dirs_done,
                dirs_total: total_groups,
                files_done,
                files_total: total_files,
                albums_indexed,
                tracks_indexed,
                progress: final_progress,
                eta_seconds: Some(0),
                current_dir: String::new(),
            });
            progress_guard.finished = true;
        }

        Ok(indexed_albums)
    }

    #[allow(clippy::too_many_arguments)]
    fn index_album_group_with_cache(
        &self,
        album_dir: &Path,
        explicit_album_id: Option<&str>,
        buckets: &[(&Path, Option<u32>, &[PathBuf], &[PathBuf])],
        has_merged_disc_subdirs: bool,
        is_parent_with_children: bool,
        scan_generation: i64,
        discovered_file_sigs: &HashMap<String, (u64, i64)>,
        persistent_cache: &mut HashMap<String, (u64, i64, String)>,
        pending_cache_upserts: &mut HashMap<String, (u64, i64, String)>,
    ) -> AppResult<Vec<LocalAlbum>> {
        const MAX_COVER_PROBE_FILES_PER_FOLDER: usize = 4;

        let folder_str = album_dir.to_string_lossy().into_owned();
        let existing_non_iso: Vec<LocalAlbum> = self
            .db
            .list_local_albums_by_folder(&folder_str)?
            .into_iter()
            .filter(|a| !a.id.starts_with("iso_"))
            .collect();
        let mut existing_by_id: HashMap<String, LocalAlbum> = existing_non_iso
            .iter()
            .cloned()
            .map(|a| (a.id.clone(), a))
            .collect();
        if let Some(eid) = explicit_album_id {
            if !existing_by_id.contains_key(eid) {
                if let Some(found) = self.db.get_local_album(eid)? {
                    existing_by_id.insert(eid.to_string(), found);
                }
            }
        }

        let mut probe_cache: HashMap<PathBuf, AudioFileMeta> = HashMap::new();
        let mut get_meta = |p: &Path,
                            persistent_cache: &mut HashMap<String, (u64, i64, String)>,
                            pending_cache_upserts: &mut HashMap<String, (u64, i64, String)>|
         -> AudioFileMeta {
            if let Some(cached) = probe_cache.get(p) {
                return cached.clone();
            }

            let norm_key = normalize_path_key_lexical(p);
            let file_sig = discovered_file_sigs
                .get(&norm_key)
                .copied()
                .or_else(|| file_size_and_mtime(p));

            if let Some((size_bytes, modified_at)) = file_sig {
                if let Some((c_size, c_mtime, c_json)) = persistent_cache.get(&norm_key) {
                    if *c_size == size_bytes && *c_mtime == modified_at {
                        if let Ok(parsed) = serde_json::from_str::<CachedProbeMeta>(c_json) {
                            let meta = parsed.into_audio_meta();
                            probe_cache.insert(p.to_path_buf(), meta.clone());
                            return meta;
                        }
                    }
                }
            }

            let probed = probe_audio_file(p, false);
            if let Some((size_bytes, modified_at)) = file_sig {
                let dto = CachedProbeMeta::from_audio_meta(&probed, None);
                if let Ok(json) = serde_json::to_string(&dto) {
                    let entry = (size_bytes, modified_at, json);
                    persistent_cache.insert(norm_key.clone(), entry.clone());
                    pending_cache_upserts.insert(norm_key, entry);
                }
            }
            probe_cache.insert(p.to_path_buf(), probed.clone());
            probed
        };

        struct PreparedCueSheet {
            bucket_idx: usize,
            disc_hint: Option<u32>,
            sheet: CueSheet,
            cue_uri: String,
            clean_album_title: Option<String>,
            norm_album_key: String,
        }

        struct PreparedStandaloneTrack {
            bucket_idx: usize,
            disc_dir: PathBuf,
            disc_hint: Option<u32>,
            audio_path: PathBuf,
            norm_audio_key: String,
            audio_meta: AudioFileMeta,
            fname_track_no: Option<u32>,
            fname_title: String,
            fallback_order: u32,
            clean_album_tag: Option<String>,
            tag_disc_from_album: Option<u32>,
            norm_album_key: Option<String>,
        }

        let mut all_sheets: Vec<PreparedCueSheet> = Vec::new();
        let mut all_standalone: Vec<PreparedStandaloneTrack> = Vec::new();

        for (bucket_idx, (disc_dir, disc_hint, cue_files, audio_files)) in
            buckets.iter().enumerate()
        {
            let mut bucket_sheets: Vec<(CueSheet, String)> = Vec::new();
            let mut cue_claimed_keys: HashSet<String> = HashSet::new();

            for cue_path in *cue_files {
                let parsed = parse_cue_file_with_duration_resolver(cue_path, |audio_path| {
                    if audio_path.is_file() {
                        let meta = get_meta(audio_path, persistent_cache, pending_cache_upserts);
                        (meta.duration_secs > 0.0).then_some(meta.duration_secs)
                    } else {
                        None
                    }
                });

                match parsed {
                    Ok(sheet) => {
                        if sheet.tracks.iter().any(|t| t.audio_file.is_file()) {
                            for f in &sheet.referenced_files {
                                if f.is_file() {
                                    cue_claimed_keys.insert(normalize_path_key_lexical(f));
                                }
                            }
                            let cue_uri = sheet.cue_path.to_string_lossy().into_owned();
                            bucket_sheets.push((sheet, cue_uri));
                        }
                    }
                    Err(err) => warn!("Failed to parse CUE '{}': {}", cue_path.display(), err),
                }
            }

            for audio_path in *audio_files {
                let is_flac = audio_path
                    .extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| e.eq_ignore_ascii_case("flac"));
                if !is_flac {
                    continue;
                }
                let norm_key = normalize_path_key_lexical(audio_path);
                if cue_claimed_keys.contains(&norm_key) {
                    continue;
                }
                if let Ok(Some(cue_text)) = extract_embedded_cuesheet_from_flac(audio_path) {
                    if let Ok(mut sheet) = parse_cue_str(&cue_text, audio_path, disc_dir) {
                        for ct in &mut sheet.tracks {
                            ct.audio_file = audio_path.to_path_buf();
                        }
                        sheet.referenced_files = vec![audio_path.to_path_buf()];
                        let meta = get_meta(audio_path, persistent_cache, pending_cache_upserts);
                        let mut dur_map = HashMap::new();
                        dur_map.insert(
                            audio_path.to_path_buf(),
                            (meta.duration_secs > 0.0).then_some(meta.duration_secs),
                        );
                        finalize_track_timings(&mut sheet.tracks, &dur_map);

                        let worth_slicing = sheet.tracks.len() >= 2
                            || sheet.tracks.first().is_some_and(|t| t.start_secs > 0.0);
                        if worth_slicing {
                            cue_claimed_keys.insert(norm_key);
                            let embedded_uri = format!(
                                "{EMBEDDED_CUE_URI_PREFIX}{}",
                                audio_path.to_string_lossy()
                            );
                            bucket_sheets.push((sheet, embedded_uri));
                        }
                    }
                }
            }

            for (sheet, cue_uri) in bucket_sheets {
                let raw_sheet_title = sheet
                    .album_title
                    .as_deref()
                    .map(|s| decode_html_entities_text(s).trim().to_string())
                    .filter(|s| !s.is_empty());
                let clean_album_title = raw_sheet_title.as_deref().map(|raw| {
                    let (stripped, disc_opt) = strip_disc_suffix(raw);
                    if disc_opt.is_some() && !stripped.trim().is_empty() {
                        stripped
                    } else {
                        raw.to_string()
                    }
                });
                let fallback_stem = sheet
                    .cue_path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or_default();
                let (stripped_stem, _) = strip_disc_suffix(fallback_stem);
                let stem_for_key = if stripped_stem.trim().is_empty() {
                    fallback_stem
                } else {
                    stripped_stem.as_str()
                };
                let norm_album_key = clean_album_title
                    .as_deref()
                    .map(normalize_work_token)
                    .filter(|k| !k.is_empty())
                    .unwrap_or_else(|| normalize_work_token(stem_for_key));

                all_sheets.push(PreparedCueSheet {
                    bucket_idx,
                    disc_hint: *disc_hint,
                    sheet,
                    cue_uri,
                    clean_album_title,
                    norm_album_key,
                });
            }

            let mut fallback_track_counter: u32 = 0;
            for audio_path in *audio_files {
                let norm_audio_key = normalize_path_key_lexical(audio_path);
                if cue_claimed_keys.contains(&norm_audio_key) {
                    continue;
                }
                fallback_track_counter += 1;
                let audio_meta = get_meta(audio_path, persistent_cache, pending_cache_upserts);
                let (fname_track_no, fname_title) = parse_filename_track_info(audio_path);
                let (clean_album_tag, tag_disc_from_album, norm_album_key) =
                    clean_standalone_album_tag(audio_meta.album.as_deref());

                all_standalone.push(PreparedStandaloneTrack {
                    bucket_idx,
                    disc_dir: (*disc_dir).to_path_buf(),
                    disc_hint: *disc_hint,
                    audio_path: audio_path.clone(),
                    norm_audio_key,
                    audio_meta,
                    fname_track_no,
                    fname_title,
                    fallback_order: fallback_track_counter,
                    clean_album_tag,
                    tag_disc_from_album,
                    norm_album_key,
                });
            }
        }

        if all_sheets.is_empty() && all_standalone.is_empty() {
            return Ok(Vec::new());
        }

        let (dir_artist, dir_title_raw) = parse_folder_album_info(album_dir);
        let dir_title_norm = normalize_work_token(&dir_title_raw);
        let is_shared_folder = !has_merged_disc_subdirs
            && (is_shared_or_singles_dir(album_dir) || is_parent_with_children);

        let distinct_cue_keys: HashSet<&str> = all_sheets
            .iter()
            .map(|s| s.norm_album_key.as_str())
            .filter(|k| !k.is_empty())
            .collect();
        let distinct_standalone_keys: HashSet<&str> = all_standalone
            .iter()
            .filter_map(|t| t.norm_album_key.as_deref())
            .filter(|k| !k.is_empty())
            .collect();
        let mut all_distinct_keys: HashSet<&str> = distinct_cue_keys.clone();
        all_distinct_keys.extend(distinct_standalone_keys.iter().copied());

        // Decide whether the entire folder group represents ONE cohesive single album/boxset,
        // or must be partitioned into distinct albums and individual singles (`单曲`).
        let is_cohesive_whole_folder = if has_merged_disc_subdirs {
            true
        } else if is_shared_folder || all_distinct_keys.len() > 1 {
            false
        } else if !all_sheets.is_empty() && !all_standalone.is_empty() {
            let cue_key = all_sheets[0].norm_album_key.as_str();
            !cue_key.is_empty()
                && all_standalone
                    .iter()
                    .all(|t| t.norm_album_key.as_deref() == Some(cue_key))
        } else if all_sheets.is_empty() && distinct_standalone_keys.len() == 1 {
            let the_key = distinct_standalone_keys.iter().next().copied().unwrap_or("");
            let tagged_count = all_standalone
                .iter()
                .filter(|t| t.norm_album_key.is_some())
                .count();
            if tagged_count == all_standalone.len() {
                true
            } else {
                (!dir_title_norm.is_empty() && dir_title_norm == the_key)
                    || tagged_count * 4 >= all_standalone.len() * 3
            }
        } else if all_sheets.is_empty()
            && distinct_standalone_keys.is_empty()
            && all_standalone.len() >= 2
        {
            // Untagged standalone files in a leaf folder: detect multi-artist loose singles dumps
            // while keeping numbered rips, single-artist folders, and folders with priority cover.jpg together.
            let numbered_count = all_standalone
                .iter()
                .filter(|t| t.fname_track_no.is_some() || t.audio_meta.track_no.is_some())
                .count();
            let any_album_artist = all_standalone
                .iter()
                .any(|t| t.audio_meta.album_artist.as_deref().is_some_and(|s| !s.trim().is_empty()));
            let has_priority_cover = folder_has_priority_album_cover(album_dir);
            if numbered_count * 2 < all_standalone.len()
                && !any_album_artist
                && !has_priority_cover
            {
                let mut artist_counts: HashMap<String, usize> = HashMap::new();
                for t in &all_standalone {
                    let eff_art = t
                        .audio_meta
                        .artist
                        .clone()
                        .or_else(|| split_untagged_artist_title(&t.fname_title).map(|(a, _)| a));
                    if let Some(a) = eff_art {
                        let k = normalize_artist_key_t2s(&a);
                        if !k.is_empty() && k != "unknown artist" {
                            *artist_counts.entry(k).or_insert(0) += 1;
                        }
                    }
                }
                let top_cnt = artist_counts.values().copied().max().unwrap_or(0);
                !(artist_counts.len() >= 2 && top_cnt * 4 < all_standalone.len() * 3)
            } else {
                true
            }
        } else {
            // Single CUE group (with <= 1 normalized key) or 1 untagged file in a non-shared leaf folder.
            all_sheets.len() <= 1 || !distinct_cue_keys.is_empty()
        };

        enum PartitionUnit {
            WholeFolder,
            CueSubGroup {
                sheet_indices: Vec<usize>,
            },
            TaggedSubAlbum {
                sub_key: String,
                album_title: String,
                track_indices: Vec<usize>,
            },
            SingleTrack {
                track_index: usize,
            },
        }

        let units: Vec<PartitionUnit> = if is_cohesive_whole_folder {
            vec![PartitionUnit::WholeFolder]
        } else {
            let mut list: Vec<PartitionUnit> = Vec::new();

            // 1. Partition CUE sheets by normalized album key so unrelated `.cue` masters in `/CD整轨/` never merge.
            let mut cue_group_order: Vec<String> = Vec::new();
            let mut cue_groups: HashMap<String, Vec<usize>> = HashMap::new();
            for (idx, ps) in all_sheets.iter().enumerate() {
                let key = if ps.norm_album_key.is_empty() {
                    format!("cue_raw|{idx}|{}", normalize_path_key_lexical(Path::new(&ps.cue_uri)))
                } else {
                    ps.norm_album_key.clone()
                };
                if !cue_groups.contains_key(&key) {
                    cue_group_order.push(key.clone());
                }
                cue_groups.entry(key).or_default().push(idx);
            }
            for key in cue_group_order {
                if let Some(sheet_indices) = cue_groups.remove(&key) {
                    list.push(PartitionUnit::CueSubGroup { sheet_indices });
                }
            }

            // 2. Partition standalone tracks into tagged sub-albums vs individual singles.
            let mut tagged_order: Vec<String> = Vec::new();
            let mut tagged_buckets: HashMap<String, Vec<usize>> = HashMap::new();
            let mut untagged_indices: Vec<usize> = Vec::new();

            for (idx, st) in all_standalone.iter().enumerate() {
                if let Some(ref norm_alb) = st.norm_album_key {
                    if !tagged_buckets.contains_key(norm_alb) {
                        tagged_order.push(norm_alb.clone());
                    }
                    tagged_buckets.entry(norm_alb.clone()).or_default().push(idx);
                } else {
                    untagged_indices.push(idx);
                }
            }

            for norm_alb in tagged_order {
                let Some(indices) = tagged_buckets.remove(&norm_alb) else {
                    continue;
                };
                let sample_title = all_standalone[indices[0]]
                    .clean_album_tag
                    .clone()
                    .unwrap_or_else(|| norm_alb.clone());
                let generic_title = is_generic_compilation_album_title(&sample_title);

                // Check if distinct artists without a shared AlbumArtist collide on the same (disc, track_no)
                // (e.g. two different artists' Track 01 singles sharing the same title/album name).
                let shared_aa = {
                    let aas: HashSet<String> = indices
                        .iter()
                        .filter_map(|&i| all_standalone[i].audio_meta.album_artist.as_deref())
                        .map(normalize_artist_key_t2s)
                        .filter(|k| !k.is_empty())
                        .collect();
                    aas.len() == 1
                };
                let has_artist_track_collision = if shared_aa || indices.len() < 2 {
                    false
                } else {
                    let mut slot_artists: HashMap<(u32, u32), String> = HashMap::new();
                    let mut collision = false;
                    for &i in &indices {
                        let st = &all_standalone[i];
                        let d = st
                            .disc_hint
                            .or(st.audio_meta.disc_no.filter(|&x| x > 0))
                            .or(st.tag_disc_from_album)
                            .unwrap_or(1);
                        let tn = st.audio_meta.track_no.or(st.fname_track_no).unwrap_or(1);
                        let art_k = st
                            .audio_meta
                            .artist
                            .as_deref()
                            .map(normalize_artist_key_t2s)
                            .unwrap_or_default();
                        if let Some(prev_art) = slot_artists.get(&(d, tn)) {
                            if !prev_art.is_empty() && !art_k.is_empty() && prev_art != &art_k {
                                collision = true;
                                break;
                            }
                        } else {
                            slot_artists.insert((d, tn), art_k);
                        }
                    }
                    collision
                };

                if generic_title || has_artist_track_collision {
                    let mut sub_order: Vec<String> = Vec::new();
                    let mut sub_map: HashMap<String, (String, Vec<usize>)> = HashMap::new();
                    for i in indices {
                        let st = &all_standalone[i];
                        let art_k = st
                            .audio_meta
                            .album_artist
                            .as_deref()
                            .or(st.audio_meta.artist.as_deref())
                            .map(normalize_artist_key_t2s)
                            .filter(|k| !k.is_empty())
                            .unwrap_or_else(|| format!("track_{i}"));
                        let composite_key = format!("{art_k}::{norm_alb}");
                        let title = st
                            .clean_album_tag
                            .clone()
                            .unwrap_or_else(|| sample_title.clone());
                        if !sub_map.contains_key(&composite_key) {
                            sub_order.push(composite_key.clone());
                        }
                        sub_map
                            .entry(composite_key)
                            .or_insert_with(|| (title, Vec::new()))
                            .1
                            .push(i);
                    }
                    for ck in sub_order {
                        if let Some((alb_title, sub_indices)) = sub_map.remove(&ck) {
                            list.push(PartitionUnit::TaggedSubAlbum {
                                sub_key: ck,
                                album_title: alb_title,
                                track_indices: sub_indices,
                            });
                        }
                    }
                } else {
                    list.push(PartitionUnit::TaggedSubAlbum {
                        sub_key: norm_alb,
                        album_title: sample_title,
                        track_indices: indices,
                    });
                }
            }

            for idx in untagged_indices {
                list.push(PartitionUnit::SingleTrack { track_index: idx });
            }

            list
        };

        let check_embedded_cover = |p: &Path,
                                    persistent_cache: &mut HashMap<String, (u64, i64, String)>,
                                    pending_cache_upserts: &mut HashMap<
                                        String,
                                        (u64, i64, String),
                                    >|
         -> bool {
            let norm_key = normalize_path_key_lexical(p);
            let sig = discovered_file_sigs
                .get(&norm_key)
                .copied()
                .or_else(|| file_size_and_mtime(p));
            let cached_flag = sig.and_then(|(sz, mt)| {
                persistent_cache.get(&norm_key).and_then(|(csz, cmt, json)| {
                    if *csz == sz && *cmt == mt {
                        serde_json::from_str::<CachedProbeMeta>(json)
                            .ok()
                            .and_then(|m| m.has_embedded_cover)
                    } else {
                        None
                    }
                })
            });

            match cached_flag {
                Some(flag) => flag,
                None => {
                    let found = file_has_embedded_cover(p);
                    if let Some((sz, mt)) = sig {
                        if let Some((csz, cmt, json)) = persistent_cache.get(&norm_key).cloned() {
                            if csz == sz && cmt == mt {
                                if let Ok(mut parsed) =
                                    serde_json::from_str::<CachedProbeMeta>(&json)
                                {
                                    if parsed.has_embedded_cover != Some(found) {
                                        parsed.has_embedded_cover = Some(found);
                                        if let Ok(updated_json) = serde_json::to_string(&parsed) {
                                            let entry = (sz, mt, updated_json);
                                            persistent_cache.insert(norm_key.clone(), entry.clone());
                                            pending_cache_upserts.insert(norm_key, entry);
                                        }
                                    }
                                }
                            }
                        }
                    }
                    found
                }
            }
        };

        let multi_bucket = buckets.len() > 1;
        let has_disc_hint = buckets.iter().any(|(_, hint, _, _)| hint.is_some());
        let folder_name = album_dir
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default();

        let mut emitted_albums: Vec<LocalAlbum> = Vec::with_capacity(units.len());
        let mut emitted_ids: HashSet<String> = HashSet::with_capacity(units.len());

        for unit in units {
            let (
                album_id,
                existing_album,
                allow_folder_wide_cover,
                is_single_unit,
                sheet_slice,
                standalone_slice,
                forced_album_title,
            ): (
                String,
                Option<LocalAlbum>,
                bool,
                bool,
                Vec<usize>,
                Vec<usize>,
                Option<String>,
            ) = match unit {
                PartitionUnit::WholeFolder => {
                    let (id, existing) = if let Some(eid) = explicit_album_id {
                        let ex = existing_by_id
                            .get(eid)
                            .cloned()
                            .or_else(|| {
                                (existing_non_iso.len() == 1)
                                    .then(|| existing_non_iso[0].clone())
                            });
                        (eid.to_string(), ex)
                    } else if existing_non_iso.len() == 1
                        && !existing_non_iso[0].id.starts_with("single_")
                        && !existing_non_iso[0].id.starts_with("subalb_")
                        && !existing_non_iso[0].id.starts_with("cuealb_")
                    {
                        (
                            existing_non_iso[0].id.clone(),
                            Some(existing_non_iso[0].clone()),
                        )
                    } else {
                        let id = stable_md5_id(&normalize_path_key_lexical(album_dir));
                        let ex = existing_by_id.get(&id).cloned();
                        (id, ex)
                    };
                    (
                        id,
                        existing,
                        true,
                        false,
                        (0..all_sheets.len()).collect(),
                        (0..all_standalone.len()).collect(),
                        None,
                    )
                }
                PartitionUnit::CueSubGroup { sheet_indices } => {
                    let first_uri = &all_sheets[sheet_indices[0]].cue_uri;
                    let id = format!(
                        "cuealb_{}",
                        stable_md5_id(&format!(
                            "cuealbum|{}",
                            normalize_path_key_lexical(Path::new(first_uri))
                        ))
                    );
                    let ex = existing_by_id.get(&id).cloned();
                    (id, ex, false, false, sheet_indices, Vec::new(), None)
                }
                PartitionUnit::TaggedSubAlbum {
                    sub_key,
                    album_title,
                    track_indices,
                } => {
                    let id = format!(
                        "subalb_{}",
                        stable_md5_id(&format!(
                            "subalbum|{}|{}",
                            normalize_path_key_lexical(album_dir),
                            sub_key
                        ))
                    );
                    let ex = existing_by_id.get(&id).cloned();
                    (
                        id,
                        ex,
                        false,
                        false,
                        Vec::new(),
                        track_indices,
                        Some(album_title),
                    )
                }
                PartitionUnit::SingleTrack { track_index } => {
                    let norm_key = &all_standalone[track_index].norm_audio_key;
                    let id = format!("single_{}", stable_md5_id(&format!("single|{norm_key}")));
                    let ex = existing_by_id.get(&id).cloned();
                    (id, ex, false, true, Vec::new(), vec![track_index], None)
                }
            };

            let mut tracks: Vec<LocalTrack> = Vec::new();
            let mut inferred_album_title: Option<String> = forced_album_title;
            let mut collected_album_artists: Vec<String> = Vec::new();
            let mut collected_track_artists: Vec<String> = Vec::new();
            let mut cue_album_performer: Option<String> = None;
            let mut cue_date: Option<String> = None;
            let mut tag_year: Option<i32> = None;
            let mut album_composer: Option<String> = None;
            let mut album_label: Option<String> = None;
            let mut album_catalog_no: Option<String> = None;
            let mut track_composers: HashMap<String, String> = HashMap::new();
            let mut used_cue = false;
            let mut per_track_sidecar_covers: HashMap<String, String> = HashMap::new();

            let multiple_sheets_in_unit = sheet_slice.len() > 1;
            for (local_sheet_idx, &s_idx) in sheet_slice.iter().enumerate() {
                let ps = &all_sheets[s_idx];
                let sheet = &ps.sheet;
                let cue_uri = &ps.cue_uri;
                used_cue = true;

                if inferred_album_title.is_none() {
                    inferred_album_title = ps.clean_album_title.clone().or_else(|| {
                        sheet
                            .album_title
                            .as_deref()
                            .map(|s| decode_html_entities_text(s).trim().to_string())
                            .filter(|s| !s.is_empty())
                    });
                }
                if cue_album_performer.is_none() {
                    cue_album_performer = sheet
                        .album_performer
                        .as_deref()
                        .map(|s| decode_html_entities_text(s).trim().to_string())
                        .filter(|s| !s.is_empty());
                }
                if cue_date.is_none() {
                    cue_date = sheet
                        .date
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                }
                if album_composer.is_none() {
                    album_composer = sheet
                        .composer
                        .as_deref()
                        .map(|s| decode_html_entities_text(s).trim().to_string())
                        .filter(|s| !s.is_empty());
                }
                if album_label.is_none() {
                    album_label = sheet
                        .label
                        .as_deref()
                        .map(|s| decode_html_entities_text(s).trim().to_string())
                        .filter(|s| !s.is_empty());
                }
                if album_catalog_no.is_none() {
                    album_catalog_no = sheet
                        .catalog
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                }

                let disc_no = if let Some(hint) = ps.disc_hint {
                    hint
                } else if sheet.disc_no > 1 {
                    sheet.disc_no
                } else if multiple_sheets_in_unit {
                    (local_sheet_idx + 1) as u32
                } else if multi_bucket {
                    (ps.bucket_idx + 1) as u32
                } else {
                    1
                };

                let cue_sidecar_cover = find_iso_sibling_cover(&sheet.cue_path)
                    .or_else(|| {
                        sheet
                            .referenced_files
                            .first()
                            .and_then(|rf| find_stem_sidecar_cover_file(rf))
                    })
                    .map(|p| p.to_string_lossy().into_owned());

                for ct in &sheet.tracks {
                    if !ct.audio_file.is_file() {
                        continue;
                    }
                    let audio_meta =
                        get_meta(&ct.audio_file, persistent_cache, pending_cache_upserts);
                    if let Some(ref aa) = audio_meta.album_artist {
                        collected_album_artists.push(aa.clone());
                    }
                    if tag_year.is_none() {
                        tag_year = audio_meta.year;
                    }
                    if album_composer.is_none() {
                        album_composer = ct
                            .composer
                            .as_deref()
                            .map(|s| decode_html_entities_text(s).trim().to_string())
                            .filter(|s| !s.is_empty())
                            .or_else(|| audio_meta.composer.clone());
                    }
                    if album_label.is_none() {
                        album_label = audio_meta.label.clone();
                    }
                    if album_catalog_no.is_none() {
                        album_catalog_no = audio_meta.catalog_no.clone();
                    }
                    if inferred_album_title.is_none() {
                        inferred_album_title = audio_meta.album.clone();
                    }

                    let track_id = stable_md5_id(&format!(
                        "{}|{}|{}|{}",
                        normalize_path_key_lexical(&ct.audio_file),
                        normalize_path_key_lexical(Path::new(cue_uri)),
                        disc_no,
                        ct.track_no
                    ));
                    if let Some(comp) = ct
                        .composer
                        .as_deref()
                        .map(|s| decode_html_entities_text(s).trim().to_string())
                        .filter(|s| !s.is_empty())
                        .or_else(|| audio_meta.composer.clone())
                    {
                        track_composers.insert(track_id.clone(), comp);
                    }
                    if let Some(ref sc) = cue_sidecar_cover {
                        per_track_sidecar_covers.insert(track_id.clone(), sc.clone());
                    }
                    let track_title = decode_html_entities_text(&ct.title).trim().to_string();
                    let track_artist = ct
                        .performer
                        .as_deref()
                        .map(|s| decode_html_entities_text(s).trim().to_string())
                        .filter(|s| !s.is_empty())
                        .or_else(|| {
                            sheet
                                .album_performer
                                .as_deref()
                                .map(|s| decode_html_entities_text(s).trim().to_string())
                                .filter(|s| !s.is_empty())
                        })
                        .or_else(|| audio_meta.artist.clone())
                        .unwrap_or_else(|| "Unknown Artist".to_string());
                    collected_track_artists.push(track_artist.clone());

                    tracks.push(LocalTrack {
                        id: track_id,
                        album_id: album_id.clone(),
                        disc_no,
                        track_no: ct.track_no,
                        title: if track_title.is_empty() {
                            ct.title.clone()
                        } else {
                            track_title
                        },
                        artist: track_artist,
                        file_path: ct.audio_file.to_string_lossy().into_owned(),
                        cue_path: Some(cue_uri.clone()),
                        cover_path: None,
                        start_secs: ct.start_secs,
                        end_secs: ct.end_secs,
                        duration_secs: ct.duration_secs,
                        format: audio_meta.format,
                        sample_rate: audio_meta.sample_rate,
                        bit_depth: audio_meta.bit_depth,
                        channels: audio_meta.channels,
                        bitrate_kbps: audio_meta.bitrate_kbps,
                        is_favorite: false,
                    });
                }
            }

            for &st_idx in &standalone_slice {
                let st = &all_standalone[st_idx];
                let audio_meta = &st.audio_meta;
                if let Some(ref aa) = audio_meta.album_artist {
                    collected_album_artists.push(aa.clone());
                }
                if tag_year.is_none() {
                    tag_year = audio_meta.year;
                }
                if album_composer.is_none() {
                    album_composer = audio_meta.composer.clone();
                }
                if album_label.is_none() {
                    album_label = audio_meta.label.clone();
                }
                if album_catalog_no.is_none() {
                    album_catalog_no = audio_meta.catalog_no.clone();
                }
                if inferred_album_title.is_none() {
                    inferred_album_title =
                        st.clean_album_tag.clone().or_else(|| audio_meta.album.clone());
                }

                let track_no = if is_single_unit {
                    audio_meta.track_no.or(st.fname_track_no).unwrap_or(1)
                } else {
                    audio_meta
                        .track_no
                        .or(st.fname_track_no)
                        .unwrap_or(st.fallback_order)
                };
                let disc_no = if let Some(hint) = st.disc_hint {
                    hint
                } else if let Some(tag_disc) = audio_meta.disc_no.filter(|&d| d > 0) {
                    tag_disc
                } else if let Some(alb_disc) = st.tag_disc_from_album {
                    alb_disc
                } else if multi_bucket {
                    (st.bucket_idx + 1) as u32
                } else {
                    1
                };

                // Cleanly parse `Artist - Title.wav` for untagged loose files lacking both TITLE and ARTIST tags.
                let (parsed_fn_artist, parsed_fn_title) = if audio_meta.title.is_none()
                    && audio_meta.artist.is_none()
                    && audio_meta.album_artist.is_none()
                    && st.fname_track_no.is_none()
                {
                    match split_untagged_artist_title(&st.fname_title) {
                        Some((a, t)) => (Some(a), t),
                        None => (None, st.fname_title.clone()),
                    }
                } else {
                    (None, st.fname_title.clone())
                };

                let title = audio_meta.title.clone().unwrap_or(parsed_fn_title);
                let artist = audio_meta
                    .artist
                    .clone()
                    .or_else(|| audio_meta.album_artist.clone())
                    .or(parsed_fn_artist)
                    .or_else(|| {
                        (!is_shared_folder)
                            .then(|| dir_artist.clone())
                            .flatten()
                    })
                    .unwrap_or_else(|| "Unknown Artist".to_string());
                collected_track_artists.push(artist.clone());

                let track_id = stable_md5_id(&format!("{}||0", st.norm_audio_key));
                if let Some(ref comp) = audio_meta.composer {
                    if !comp.trim().is_empty() {
                        track_composers.insert(track_id.clone(), comp.clone());
                    }
                }
                if let Some(sidecar) = find_stem_sidecar_cover_file(&st.audio_path) {
                    per_track_sidecar_covers
                        .insert(track_id.clone(), sidecar.to_string_lossy().into_owned());
                } else if !allow_folder_wide_cover {
                    if let Some(ref alb_t) = inferred_album_title {
                        if let Some(alb_sc) = find_named_cover_in_dir(&st.disc_dir, alb_t) {
                            per_track_sidecar_covers
                                .insert(track_id.clone(), alb_sc.to_string_lossy().into_owned());
                        }
                    }
                }

                tracks.push(LocalTrack {
                    id: track_id,
                    album_id: album_id.clone(),
                    disc_no,
                    track_no,
                    title,
                    artist,
                    file_path: st.audio_path.to_string_lossy().into_owned(),
                    cue_path: None,
                    cover_path: None,
                    start_secs: 0.0,
                    end_secs: None,
                    duration_secs: audio_meta.duration_secs,
                    format: audio_meta.format.clone(),
                    sample_rate: audio_meta.sample_rate,
                    bit_depth: audio_meta.bit_depth,
                    channels: audio_meta.channels,
                    bitrate_kbps: audio_meta.bitrate_kbps,
                    is_favorite: false,
                });
            }

            if tracks.is_empty() {
                continue;
            }

            tracks.sort_by(|a, b| {
                a.disc_no
                    .cmp(&b.disc_no)
                    .then_with(|| a.track_no.cmp(&b.track_no))
                    .then_with(|| a.title.cmp(&b.title))
            });

            let unique_discs: HashSet<u32> = tracks.iter().map(|t| t.disc_no.max(1)).collect();
            let disc_count = unique_discs.len().max(1) as u32;
            let mut dir_title = dir_title_raw.clone();
            if buckets.len() > 1 || has_disc_hint || disc_count > 1 {
                if let Some(ref mut inferred) = inferred_album_title {
                    let (stripped, disc_opt) = strip_disc_suffix(inferred);
                    if disc_opt.is_some() && !stripped.trim().is_empty() {
                        *inferred = stripped;
                    }
                }
                let (stripped_dir, disc_opt) = strip_disc_suffix(&dir_title);
                if disc_opt.is_some() && !stripped_dir.trim().is_empty() {
                    dir_title = stripped_dir;
                }
            }

            let album_title = if is_single_unit {
                inferred_album_title.unwrap_or_else(|| tracks[0].title.clone())
            } else {
                inferred_album_title.unwrap_or(dir_title)
            };
            let effective_dir_artist = if allow_folder_wide_cover {
                dir_artist.as_deref()
            } else {
                None
            };
            let album_artist = if is_single_unit {
                tracks[0].artist.clone()
            } else {
                resolve_album_artist(
                    &collected_album_artists,
                    &collected_track_artists,
                    cue_album_performer.as_deref(),
                    None,
                    effective_dir_artist,
                )
            };

            let edition = if allow_folder_wide_cover {
                extract_edition_suffix(folder_name, &album_title).unwrap_or_default()
            } else {
                String::new()
            };
            let release_year = if allow_folder_wide_cover {
                extract_release_year(folder_name, tag_year, cue_date.as_deref(), None)
            } else {
                tag_year.filter(|&y| (1900..=2099).contains(&y)).or_else(|| {
                    extract_release_year("", None, cue_date.as_deref(), None)
                })
            };
            let work_key = compute_work_key(&album_artist, &album_title);

            let source_type = if is_single_unit {
                "single"
            } else if has_merged_disc_subdirs || disc_count > 1 {
                "boxset"
            } else if used_cue {
                "cue"
            } else {
                "folder"
            };

            // Strictly isolated cover resolution:
            // - Folder-wide `find_folder_cover` is ONLY allowed for cohesive whole-folder albums.
            // - Previous `existing_album.cover_path` is ONLY kept when it is a physical cover image
            //   (not a stale `audio-cover://` pointing to another track, and for split units strictly
            //   matching `self.covers_dir/{album_id}.*`).
            let mut disk_cover: Option<PathBuf> = if allow_folder_wide_cover {
                let mut dc = find_folder_cover(album_dir);
                if dc.is_none() {
                    for (disc_dir, _, _, _) in buckets {
                        if *disc_dir != album_dir {
                            dc = find_folder_cover(disc_dir);
                            if dc.is_some() {
                                break;
                            }
                        }
                    }
                }
                dc
            } else {
                None
            };
            if disk_cover.is_none() && tracks.len() == 1 {
                if let Some(sc) = per_track_sidecar_covers.get(&tracks[0].id) {
                    disk_cover = Some(PathBuf::from(sc));
                }
            }

            let existing_valid_cover = if disk_cover.is_none() {
                existing_album
                    .as_ref()
                    .and_then(|a| a.cover_path.as_deref())
                    .filter(|p| {
                        let trimmed = p.trim();
                        if trimmed.is_empty() || is_audio_cover_uri(trimmed) {
                            return false;
                        }
                        let path_obj = Path::new(trimmed);
                        if !is_valid_cover_image_file(path_obj, MIN_COVER_IMAGE_BYTES) {
                            return false;
                        }
                        if allow_folder_wide_cover {
                            true
                        } else {
                            path_obj
                                .file_stem()
                                .and_then(|s| s.to_str())
                                .is_some_and(|stem| stem == album_id)
                        }
                    })
                    .map(str::to_string)
            } else {
                None
            };

            let mut own_embedded_uri_by_file: HashMap<String, String> = HashMap::new();
            let mut first_embedded_source: Option<PathBuf> = None;

            if disk_cover.is_none() && existing_valid_cover.is_none() {
                let mut probed_keys_in_unit: HashSet<String> = HashSet::new();
                let mut negative_probes: usize = 0;

                for track in &tracks {
                    // Preserve the <= 4 negative-probe cap on completely coverless cohesive folders,
                    // while ALWAYS probing every track once any embedded cover is detected or in split units
                    // so Track A never blindly inherits Track B's embedded `audio-cover://`!
                    if allow_folder_wide_cover
                        && first_embedded_source.is_none()
                        && negative_probes >= MAX_COVER_PROBE_FILES_PER_FOLDER
                    {
                        break;
                    }
                    if track.file_path.starts_with("sacd-iso://")
                        || parse_sacd_track_uri(track.cue_path.as_deref()).is_some()
                    {
                        continue;
                    }
                    let p = Path::new(&track.file_path);
                    let norm_key = normalize_path_key_lexical(p);
                    if !probed_keys_in_unit.insert(norm_key.clone()) {
                        continue;
                    }

                    if check_embedded_cover(p, persistent_cache, pending_cache_upserts) {
                        let uri = format_audio_cover_uri(p);
                        own_embedded_uri_by_file.insert(norm_key, uri);
                        if first_embedded_source.is_none() {
                            first_embedded_source = Some(p.to_path_buf());
                        }
                    } else {
                        negative_probes += 1;
                    }
                }
            }

            let unit_sidecar_fallback = if disk_cover.is_none() && existing_valid_cover.is_none() {
                tracks
                    .iter()
                    .find_map(|t| per_track_sidecar_covers.get(&t.id).cloned())
            } else {
                None
            };

            let album_cover_path = self.resolve_album_cover(
                disk_cover
                    .as_ref()
                    .map(|p| p.to_string_lossy().into_owned())
                    .or_else(|| existing_valid_cover.clone())
                    .or(unit_sidecar_fallback),
                first_embedded_source.as_deref(),
            );
            let cover_updated_at = album_cover_path
                .as_deref()
                .map(|p| {
                    if is_audio_cover_uri(p) {
                        decode_audio_cover_uri(p)
                            .map(|decoded| file_mtime_secs(Path::new(&decoded)))
                            .unwrap_or(0)
                    } else {
                        file_mtime_secs(Path::new(p))
                    }
                })
                .unwrap_or(0);

            for track in &mut tracks {
                let norm_key = normalize_path_key_lexical(Path::new(&track.file_path));
                let own_sidecar = per_track_sidecar_covers.get(&track.id).cloned();
                let own_embedded = own_embedded_uri_by_file.get(&norm_key).cloned();
                track.cover_path = if let Some(sc) = own_sidecar {
                    Some(sc)
                } else if existing_valid_cover.is_some() {
                    existing_valid_cover.clone()
                } else if disk_cover.is_some() && allow_folder_wide_cover {
                    disk_cover.as_ref().map(|p| p.to_string_lossy().into_owned())
                } else if let Some(emb) = own_embedded {
                    Some(emb)
                } else if !is_single_unit {
                    album_cover_path.clone()
                } else {
                    None
                };
            }

            let rep_sample_rate = tracks.iter().map(|t| t.sample_rate).max().unwrap_or(0);
            let rep_bit_depth = tracks.iter().map(|t| t.bit_depth).max().unwrap_or(0);
            let rep_format = tracks.first().map(|t| t.format.as_str()).unwrap_or("AUDIO");
            let rep_file_path = tracks
                .first()
                .map(|t| t.file_path.as_str())
                .unwrap_or("");
            let format_badge = build_album_format_badge(rep_format, rep_sample_rate, rep_bit_depth);
            let res_tier =
                classify_res_tier(rep_format, rep_sample_rate, rep_bit_depth, false, used_cue);
            let container = classify_container(rep_format, rep_file_path);
            let total_duration_secs: f64 = tracks.iter().map(|t| t.duration_secs.max(0.0)).sum();

            let is_favorite = existing_album.as_ref().map(|a| a.is_favorite).unwrap_or(false);
            let added_at = existing_album
                .as_ref()
                .map(|a| a.added_at)
                .unwrap_or_else(|| Utc::now().timestamp());

            let album = LocalAlbum {
                id: album_id.clone(),
                title: album_title,
                artist: album_artist.clone(),
                format_badge,
                sample_rate: rep_sample_rate,
                bit_depth: rep_bit_depth,
                cover_path: album_cover_path,
                cover_updated_at,
                folder_path: folder_str.clone(),
                track_count: tracks.len() as u32,
                total_duration_secs,
                is_favorite,
                added_at,
            };

            let v3_meta = AlbumV3Meta {
                album_artist: &album_artist,
                edition: &edition,
                release_year,
                disc_count,
                source_type,
                work_key: &work_key,
                res_tier,
                container,
                composer: album_composer.as_deref().unwrap_or(""),
                label: album_label.as_deref().unwrap_or(""),
                catalog_no: album_catalog_no.as_deref().unwrap_or(""),
                scan_generation,
            };

            self.db
                .upsert_local_album_v3(&album, &v3_meta)
                .map_err(AppError::Database)?;
            self.db
                .replace_album_tracks_v3(&album_id, &tracks, &album_artist)
                .map_err(AppError::Database)?;
            self.db
                .set_album_track_composers(
                    &album_id,
                    &track_composers,
                    album_composer.as_deref().unwrap_or(""),
                )
                .map_err(AppError::Database)?;

            emitted_ids.insert(album_id);
            emitted_albums.push(album);
        }

        // Remove any superseded non-ISO album rows in `album_dir` and merged `disc_dir`s
        // AFTER `replace_album_tracks_v3` has migrated tracks (preserving favorites & playlists).
        if !emitted_ids.is_empty() {
            let mut cleaned_ids: HashSet<String> = HashSet::new();
            for old in &existing_non_iso {
                if !emitted_ids.contains(&old.id) && cleaned_ids.insert(old.id.clone()) {
                    self.cleanup_album_cover_cache(&old.id, old.cover_path.as_deref());
                    let _ = self.db.delete_local_album(&old.id);
                }
            }
            if has_merged_disc_subdirs || explicit_album_id.is_some() {
                for (disc_dir, _, _, _) in buckets {
                    let disc_folder_str = disc_dir.to_string_lossy();
                    if let Ok(old_albums) = self.db.list_local_albums_by_folder(&disc_folder_str) {
                        for old in old_albums {
                            if !emitted_ids.contains(&old.id)
                                && !old.id.starts_with("iso_")
                                && cleaned_ids.insert(old.id.clone())
                            {
                                self.cleanup_album_cover_cache(&old.id, old.cover_path.as_deref());
                                let _ = self.db.delete_local_album(&old.id);
                            }
                        }
                    }
                }
            }
        }

        Ok(emitted_albums)
    }

    #[allow(clippy::too_many_arguments)]
    fn index_single_sacd_iso(
        &self,
        parent_dir: &Path,
        iso_path: &Path,
        allow_folder_cover_fallback: bool,
        scan_generation: i64,
        discovered_file_sigs: &HashMap<String, (u64, i64)>,
        sacd_cache_map: &mut HashMap<String, CachedSacdIsoEntry>,
        sacd_cache_dirty: &mut bool,
    ) -> AppResult<Option<LocalAlbum>> {
        if !is_sacd_iso_file(iso_path) {
            return Ok(None);
        }

        let iso_norm_key = normalize_path_key_lexical(iso_path);
        let iso_sig = discovered_file_sigs
            .get(&iso_norm_key)
            .copied()
            .or_else(|| file_size_and_mtime(iso_path));

        let info = if let Some((sz, mt)) = iso_sig {
            if let Some(cached) = sacd_cache_map.get(&iso_norm_key) {
                if cached.size_bytes == sz && cached.modified_at == mt {
                    cached.info.clone()
                } else {
                    match inspect_sacd_iso(iso_path) {
                        Ok(parsed) => {
                            sacd_cache_map.insert(
                                iso_norm_key.clone(),
                                CachedSacdIsoEntry {
                                    size_bytes: sz,
                                    modified_at: mt,
                                    info: parsed.clone(),
                                },
                            );
                            *sacd_cache_dirty = true;
                            parsed
                        }
                        Err(err) => {
                            debug!("Ignoring non-playable SACD ISO '{}': {}", iso_path.display(), err);
                            return Ok(None);
                        }
                    }
                }
            } else {
                match inspect_sacd_iso(iso_path) {
                    Ok(parsed) => {
                        sacd_cache_map.insert(
                            iso_norm_key.clone(),
                            CachedSacdIsoEntry {
                                size_bytes: sz,
                                modified_at: mt,
                                info: parsed.clone(),
                            },
                        );
                        *sacd_cache_dirty = true;
                        parsed
                    }
                    Err(err) => {
                        debug!("Ignoring non-playable SACD ISO '{}': {}", iso_path.display(), err);
                        return Ok(None);
                    }
                }
            }
        } else {
            match inspect_sacd_iso(iso_path) {
                Ok(parsed) => parsed,
                Err(err) => {
                    debug!("Ignoring non-playable SACD ISO '{}': {}", iso_path.display(), err);
                    return Ok(None);
                }
            }
        };

        if info.tracks.is_empty() {
            return Ok(None);
        }

        let album_id = make_iso_album_id(iso_path);
        let folder_str = parent_dir.to_string_lossy().into_owned();
        let existing_album = self.db.get_local_album(&album_id)?;

        let iso_stem = iso_path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("SACD")
            .to_string();
        let (stem_artist, stem_title) = parse_stem_album_info(&iso_stem);

        let raw_title = decode_html_entities_text(&info.album_title).trim().to_string();
        let album_title = if !raw_title.is_empty() {
            raw_title
        } else {
            stem_title
        };
        let raw_artist = decode_html_entities_text(&info.artist).trim().to_string();

        let track_format = if info.is_dst_compressed {
            "SACD DST".to_string()
        } else {
            "DSD64".to_string()
        };
        let iso_path_str = iso_path.to_string_lossy().into_owned();

        let mut collected_track_artists: Vec<String> = Vec::with_capacity(info.tracks.len());
        let mut tracks: Vec<LocalTrack> = Vec::with_capacity(info.tracks.len());
        for t in info.tracks {
            let track_uri = format_sacd_track_uri(t.track_no);
            let track_id = stable_md5_id(&format!("{}|1|{}", iso_norm_key, track_uri));
            let title = decode_html_entities_text(&t.title).trim().to_string();
            let artist = decode_html_entities_text(&t.artist).trim().to_string();
            let effective_artist = if !artist.is_empty() {
                artist
            } else if !raw_artist.is_empty() {
                raw_artist.clone()
            } else {
                stem_artist
                    .clone()
                    .unwrap_or_else(|| "Unknown Artist".to_string())
            };
            collected_track_artists.push(effective_artist.clone());
            tracks.push(LocalTrack {
                id: track_id,
                album_id: album_id.clone(),
                disc_no: 1,
                track_no: t.track_no,
                title: if title.is_empty() {
                    format!("Track {:02}", t.track_no)
                } else {
                    title
                },
                artist: effective_artist,
                file_path: iso_path_str.clone(),
                cue_path: Some(track_uri),
                cover_path: None,
                start_secs: 0.0,
                end_secs: None,
                duration_secs: t.duration_secs,
                format: track_format.clone(),
                sample_rate: info.sample_rate,
                bit_depth: 1,
                channels: 2,
                bitrate_kbps: 5645,
                is_favorite: false,
            });
        }

        let album_artist = resolve_album_artist(
            &[],
            &collected_track_artists,
            None,
            (!raw_artist.is_empty()).then_some(raw_artist.as_str()),
            stem_artist.as_deref(),
        );

        let edition = extract_edition_suffix(&iso_stem, &album_title)
            .unwrap_or_else(|| "SACD".to_string());
        let release_year = extract_release_year(&iso_stem, None, None, info.year);
        let work_key = compute_work_key(&album_artist, &album_title);

        // Match sibling `<iso_stem>.jpg/.jpeg/.png/.webp` cover FIRST before falling back.
        let sibling_cover = find_iso_sibling_cover(iso_path).or_else(|| {
            if allow_folder_cover_fallback {
                find_folder_cover(parent_dir)
            } else {
                None
            }
        });
        let cover_path = sibling_cover
            .map(|p| p.to_string_lossy().into_owned())
            .or_else(|| {
                existing_album
                    .as_ref()
                    .and_then(|a| a.cover_path.clone())
                    .filter(|p| {
                        let trimmed = p.trim();
                        if trimmed.is_empty() {
                            return false;
                        }
                        if is_audio_cover_uri(trimmed) {
                            decode_audio_cover_uri(trimmed)
                                .is_some_and(|decoded| Path::new(&decoded).is_file())
                        } else {
                            is_valid_cover_image_file(Path::new(trimmed), MIN_COVER_IMAGE_BYTES)
                        }
                    })
            });
        let cover_updated_at = cover_path
            .as_deref()
            .filter(|p| !is_audio_cover_uri(p))
            .map(|p| file_mtime_secs(Path::new(p)))
            .unwrap_or(0);
        for track in &mut tracks {
            track.cover_path = cover_path.clone();
        }

        let format_badge = build_album_format_badge(&track_format, info.sample_rate, 1);
        let res_tier = classify_res_tier(&track_format, info.sample_rate, 1, true, false);
        let container = classify_container(&track_format, &iso_path_str);
        let total_duration_secs: f64 = tracks.iter().map(|t| t.duration_secs.max(0.0)).sum();
        let is_favorite = existing_album.as_ref().map(|a| a.is_favorite).unwrap_or(false);
        let added_at = existing_album
            .as_ref()
            .map(|a| a.added_at)
            .unwrap_or_else(|| Utc::now().timestamp());

        let album = LocalAlbum {
            id: album_id.clone(),
            title: album_title,
            artist: album_artist.clone(),
            format_badge,
            sample_rate: info.sample_rate,
            bit_depth: 1,
            cover_path,
            cover_updated_at,
            folder_path: folder_str,
            track_count: tracks.len() as u32,
            total_duration_secs,
            is_favorite,
            added_at,
        };

        let v3_meta = AlbumV3Meta {
            album_artist: &album_artist,
            edition: &edition,
            release_year,
            disc_count: 1,
            source_type: "sacd_iso",
            work_key: &work_key,
            res_tier,
            container,
            composer: "",
            label: "",
            catalog_no: info.catalog_number.trim(),
            scan_generation,
        };

        self.db
            .upsert_local_album_v3(&album, &v3_meta)
            .map_err(AppError::Database)?;
        self.db
            .replace_album_tracks_v3(&album_id, &tracks, &album_artist)
            .map_err(AppError::Database)?;
        Ok(Some(album))
    }

    fn resolve_album_cover(
        &self,
        disk_or_existing_cover: Option<String>,
        embedded_cover_audio_path: Option<&Path>,
    ) -> Option<String> {
        if let Some(cover) = disk_or_existing_cover {
            return Some(cover);
        }

        // Emit lazy `audio-cover://<encoded_audio_path>` URI instead of dumping raw 10 MB
        // 4000x4000 embedded images into `cacheDir/covers/`. ThumbDiskCache decodes & downsamples on demand.
        if let Some(audio_path) = embedded_cover_audio_path {
            return Some(format_audio_cover_uri(audio_path));
        }

        None
    }

    /// Update an album's metadata, optionally rename its folder on disk, and write `lofty` tags.
    pub fn update_album_meta(&self, req: UpdateLocalAlbumMetaRequest) -> AppResult<LocalAlbum> {
        let title = decode_html_entities_text(req.title.trim()).trim().to_string();
        let artist = decode_html_entities_text(req.artist.trim()).trim().to_string();
        if title.is_empty() {
            return Err(AppError::InvalidInput("专辑名称不能为空".to_string()));
        }
        if artist.is_empty() {
            return Err(AppError::InvalidInput("艺人名称不能为空".to_string()));
        }

        let album = self
            .db
            .get_local_album(&req.album_id)?
            .ok_or_else(|| AppError::NotFound(format!("未找到本地专辑: {}", req.album_id)))?;
        let tracks = self.db.get_album_tracks(&req.album_id)?;

        let old_folder = PathBuf::from(&album.folder_path);
        let mut did_rename: Option<(PathBuf, PathBuf)> = None;
        let mut new_folder_path: Option<String> = None;
        let mut new_cover_path: Option<String> = None;
        let mut track_path_updates: Vec<(String, String, Option<String>)> = Vec::new();

        if req.rename_folder {
            if !old_folder.is_dir() {
                return Err(AppError::NotFound(format!(
                    "专辑目录不存在，无法重命名: {}",
                    old_folder.display()
                )));
            }

            let settings = self.db.get_settings().unwrap_or_default();
            let other_album_folders: Vec<PathBuf> = self
                .db
                .list_all_album_folders()?
                .into_iter()
                .filter(|(id, _)| id != &album.id)
                .map(|(_, folder)| PathBuf::from(folder))
                .collect();
            if is_protected_directory(&old_folder, &settings, &other_album_folders) {
                return Err(AppError::SecurityViolation(
                    "当前专辑位于曲库根目录或受保护目录，不允许直接重命名文件夹".to_string(),
                ));
            }

            let parent = old_folder.parent().ok_or_else(|| {
                AppError::InvalidInput(format!("无法确定专辑父目录: {}", old_folder.display()))
            })?;

            let raw_name = req
                .new_folder_name
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(decode_html_entities_text)
                .unwrap_or_else(|| format!("{artist} - {title}"));
            let safe_name = sanitize_folder_name(&raw_name);
            let target_folder = parent.join(&safe_name);

            let same_dir_ci = normalize_path_key(&old_folder) == normalize_path_key(&target_folder);
            let exact_same = old_folder.as_os_str() == target_folder.as_os_str();

            if !same_dir_ci && target_folder.exists() {
                return Err(AppError::InvalidInput(format!(
                    "目标文件夹已存在，拒绝覆盖重命名: {}",
                    target_folder.display()
                )));
            }

            if !exact_same {
                rename_dir_retry(&old_folder, &target_folder)?;
                did_rename = Some((old_folder.clone(), target_folder.clone()));
                new_folder_path = Some(target_folder.to_string_lossy().into_owned());

                for t in &tracks {
                    let rebased_file = rebase_path_prefix(&t.file_path, &old_folder, &target_folder);
                    let rebased_cue = t.cue_path.as_deref().map(|cp| {
                        if parse_sacd_track_uri(Some(cp)).is_some() || cp.starts_with("sacd-iso://") {
                            cp.to_string()
                        } else if let Some(inner) = cp.strip_prefix(EMBEDDED_CUE_URI_PREFIX) {
                            format!(
                                "{EMBEDDED_CUE_URI_PREFIX}{}",
                                rebase_path_prefix(inner, &old_folder, &target_folder)
                            )
                        } else {
                            rebase_path_prefix(cp, &old_folder, &target_folder)
                        }
                    });
                    track_path_updates.push((t.id.clone(), rebased_file, rebased_cue));
                }

                if let Some(ref cp) = album.cover_path {
                    if is_audio_cover_uri(cp) {
                        if let Some(decoded) = decode_audio_cover_uri(cp) {
                            let rebased = rebase_path_prefix(&decoded, &old_folder, &target_folder);
                            new_cover_path = Some(format_audio_cover_uri(Path::new(&rebased)));
                        } else {
                            new_cover_path = Some(cp.clone());
                        }
                    } else {
                        new_cover_path = Some(rebase_path_prefix(cp, &old_folder, &target_folder));
                    }
                }
            }
        }

        if req.update_embedded_tags {
            let patch = AudioTagPatch {
                title: None,
                artist: Some(artist.clone()),
                album: Some(title.clone()),
                track_no: None,
                disc_no: None,
            };

            let effective_paths: Vec<String> = if !track_path_updates.is_empty() {
                track_path_updates.iter().map(|(_, fp, _)| fp.clone()).collect()
            } else {
                tracks.iter().map(|t| t.file_path.clone()).collect()
            };

            let mut seen_files = HashSet::new();
            for fp in effective_paths {
                let p = Path::new(&fp);
                if p.extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| e.eq_ignore_ascii_case("iso"))
                {
                    continue;
                }
                if !p.is_file() || !seen_files.insert(normalize_path_key(p)) {
                    continue;
                }
                if let Err(err) = write_audio_tags(p, &patch) {
                    warn!("Non-fatal failure updating embedded tags for {}: {err}", p.display());
                }
            }
        }

        match self.db.update_local_album_meta_and_folder(
            &album.id,
            &title,
            &artist,
            new_folder_path.as_deref(),
            new_cover_path.as_deref(),
            &track_path_updates,
        ) {
            Ok(updated) => Ok(updated),
            Err(err) => {
                if let Some((ref old_dir, ref new_dir)) = did_rename {
                    let _ = rename_dir_retry(new_dir, old_dir);
                }
                Err(err)
            }
        }
    }

    /// Update a single track's metadata (`TITLE`, `ARTIST`, `ALBUM`, `TRACKNUMBER`, `DISCNUMBER`),
    /// writing embedded tags via `lofty` (and `write_dsf_id3_tags` for `.dsf`) on standalone audio
    /// files and persisting updated track/album state into SQLite.
    pub fn update_track_meta(&self, req: UpdateLocalTrackMetaRequest) -> AppResult<LocalTrack> {
        let track_id = req.track_id.trim();
        if track_id.is_empty() {
            return Err(AppError::InvalidInput("曲目 ID 不能为空".to_string()));
        }
        let title = sanitize_tag_text(&decode_html_entities_text(req.title.trim()));
        let artist = sanitize_tag_text(&decode_html_entities_text(req.artist.trim()));
        if title.is_empty() {
            return Err(AppError::InvalidInput("曲目名称不能为空".to_string()));
        }
        if artist.is_empty() {
            return Err(AppError::InvalidInput("艺人名称不能为空".to_string()));
        }
        let clean_album_title = req
            .album_title
            .as_deref()
            .map(|s| sanitize_tag_text(&decode_html_entities_text(s.trim())))
            .filter(|s| !s.is_empty());

        let target = self
            .db
            .get_local_track(track_id)?
            .ok_or_else(|| AppError::NotFound(format!("未找到本地曲目: {track_id}")))?;
        let mut album_tracks = self.db.get_album_tracks(&target.album_id)?;

        let new_track_no = req
            .track_no
            .filter(|&n| n > 0)
            .unwrap_or(target.track_no)
            .max(1);
        let new_disc_no = req
            .disc_no
            .filter(|&n| n > 0)
            .unwrap_or(target.disc_no)
            .max(1);

        let target_file_path = Path::new(&target.file_path);
        let target_file_key = normalize_path_key(target_file_path);
        let file_shared_by_siblings = album_tracks.iter().any(|s| {
            s.id != target.id && normalize_path_key(Path::new(&s.file_path)) == target_file_key
        });
        let is_readonly_virtual_image = target.file_path.starts_with("sacd-iso://")
            || parse_sacd_track_uri(target.cue_path.as_deref()).is_some()
            || target
                .cue_path
                .as_deref()
                .is_some_and(|c| c.starts_with(EMBEDDED_CUE_URI_PREFIX))
            || target_file_path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("iso"))
            || file_shared_by_siblings
            || target.start_secs > 0.0
            || target.end_secs.is_some();

        if !is_readonly_virtual_image && target_file_path.is_file() {
            let patch = AudioTagPatch {
                title: Some(title.clone()),
                artist: Some(artist.clone()),
                album: clean_album_title.clone(),
                track_no: Some(new_track_no),
                disc_no: Some(new_disc_no),
            };
            match write_audio_tags(target_file_path, &patch) {
                Ok(true) => {
                    // Refresh `local_file_probe_cache` immediately so same-second rescans
                    // never overwrite edited tags with stale pre-edit cached metadata.
                    if let Some((sz, mt)) = file_size_and_mtime(target_file_path) {
                        let refreshed = probe_audio_file(target_file_path, false);
                        let dto = CachedProbeMeta::from_audio_meta(&refreshed, None);
                        if let Ok(json) = serde_json::to_string(&dto) {
                            let batch = vec![(target_file_key, sz, mt, json)];
                            let _ = self.db.upsert_local_probe_cache_batch(&batch);
                        }
                    }
                }
                Ok(false) => {}
                Err(err) => {
                    warn!(
                        "Non-fatal failure updating embedded tags for {}: {err}",
                        target_file_path.display()
                    );
                }
            }
        }

        if let Some(ref new_alb_title) = clean_album_title {
            if let Some(mut album) = self.db.get_local_album(&target.album_id)? {
                if album.title != *new_alb_title {
                    album.title = new_alb_title.clone();
                    self.db.upsert_local_album(&album)?;
                }
            }
        }

        for t in &mut album_tracks {
            if t.id == target.id {
                t.title = title.clone();
                t.artist = artist.clone();
                t.track_no = new_track_no;
                t.disc_no = new_disc_no;
            }
        }
        album_tracks.sort_by(|a, b| {
            a.disc_no
                .cmp(&b.disc_no)
                .then_with(|| a.track_no.cmp(&b.track_no))
                .then_with(|| a.title.cmp(&b.title))
        });

        self.db
            .replace_album_tracks(&target.album_id, &album_tracks)?;

        self.db
            .get_local_track(track_id)?
            .ok_or_else(|| AppError::NotFound(format!("更新后未能读取本地曲目: {track_id}")))
    }

    /// Persist cover image bytes into the album folder (falling back to cover cache) and
    /// optionally embed into every supported track via `lofty`.
    pub fn apply_album_cover_bytes(
        &self,
        album_id: &str,
        image_bytes: &[u8],
        embed_into_tracks: bool,
    ) -> AppResult<AlbumCoverUpdateResult> {
        self.apply_album_cover_bytes_with_opts(album_id, image_bytes, true, embed_into_tracks)
    }

    /// Persist cover image bytes while strictly honoring `write_to_folder` (`false` saves strictly
    /// to `self.covers_dir` without mutating the user's album folder) and optionally embed into
    /// every supported audio track (including `.wav` RIFF ID3v2 and `.dsf` ID3v2.3 `APIC`).
    pub fn apply_album_cover_bytes_with_opts(
        &self,
        album_id: &str,
        image_bytes: &[u8],
        write_to_folder: bool,
        embed_into_tracks: bool,
    ) -> AppResult<AlbumCoverUpdateResult> {
        let ext = detect_valid_image_magic(image_bytes)
            .ok_or_else(|| AppError::InvalidInput("无效的封面图片数据（仅支持 JPG/PNG/WebP）".into()))?;
        let mime = match ext {
            "png" => "image/png",
            "webp" => "image/webp",
            _ => "image/jpeg",
        };
        let album = self
            .db
            .get_local_album(album_id)?
            .ok_or_else(|| AppError::NotFound(format!("未找到本地专辑: {album_id}")))?;
        let album_dir = Path::new(&album.folder_path);

        let folder_is_shared = is_shared_or_singles_dir(album_dir)
            || self
                .db
                .list_local_albums_by_folder(&album.folder_path)
                .map(|v| v.len() > 1)
                .unwrap_or(false);

        let mut written_to_folder = false;
        let final_path = if write_to_folder && !folder_is_shared && album_dir.is_dir() {
            let dest = album_dir.join(format!("cover.{ext}"));
            if write_file_atomic(&dest, image_bytes).is_ok() {
                written_to_folder = true;
                dest
            } else {
                fs::create_dir_all(&self.covers_dir)?;
                let cache_dest = self.covers_dir.join(format!("{album_id}.{ext}"));
                write_file_atomic(&cache_dest, image_bytes)?;
                cache_dest
            }
        } else {
            fs::create_dir_all(&self.covers_dir)?;
            let cache_dest = self.covers_dir.join(format!("{album_id}.{ext}"));
            write_file_atomic(&cache_dest, image_bytes)?;
            cache_dest
        };

        let mut embedded_tracks_updated: u32 = 0;
        if embed_into_tracks {
            let tracks = self.db.get_album_tracks(album_id)?;
            let mut seen = HashSet::new();
            for t in tracks {
                if t.file_path.starts_with("sacd-iso://")
                    || parse_sacd_track_uri(t.cue_path.as_deref()).is_some()
                {
                    continue;
                }
                let p = Path::new(&t.file_path);
                if p.extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| e.eq_ignore_ascii_case("iso"))
                {
                    continue;
                }
                if !p.is_file() || !seen.insert(normalize_path_key(p)) {
                    continue;
                }
                if let Ok(true) = write_audio_cover(p, image_bytes, mime) {
                    embedded_tracks_updated = embedded_tracks_updated.saturating_add(1);
                }
            }
        }

        let now = Utc::now().timestamp();
        let cover_str = final_path.to_string_lossy().into_owned();
        self.db
            .update_local_album_cover(album_id, Some(&cover_str), now)?;

        Ok(AlbumCoverUpdateResult {
            album_id: album_id.to_string(),
            cover_path: Some(cover_str),
            cover_updated_at: now,
            written_to_folder,
            embedded_tracks_updated,
        })
    }

    // ========================================================================
    // Library Query, Pagination (30,000+ Tracks Safe), Favorites & Playlists
    // ========================================================================

    pub fn list_albums(
        &self,
        filter: Option<&str>,
        query: Option<&str>,
    ) -> AppResult<Vec<LocalAlbum>> {
        let norm = filter
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty() && s != "all");
        let (fmt_filter, fav_only) = match norm.as_deref() {
            Some("favorites") | Some("favorite") => (None, true),
            Some(other) => (Some(other), false),
            None => (None, false),
        };
        self.list_albums_filtered(fmt_filter, query, fav_only)
    }

    pub fn list_albums_filtered(
        &self,
        format_filter: Option<&str>,
        query: Option<&str>,
        favorites_only: bool,
    ) -> AppResult<Vec<LocalAlbum>> {
        let norm_fmt = format_filter
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty() && s != "all");

        let effective_fmt = match norm_fmt.as_deref() {
            Some("hires") | Some("hi-res") => Some("hires"),
            other => other,
        };

        self.db
            .list_local_albums(effective_fmt, query, favorites_only)
    }

    pub fn list_albums_paged(
        &self,
        format_filter: Option<&str>,
        query: Option<&str>,
        favorites_only: bool,
        offset: u32,
        limit: u32,
    ) -> AppResult<PagedAlbumsResult> {
        let (items, total) =
            self.db
                .list_albums_paged(format_filter, query, favorites_only, offset, limit)?;
        Ok(PagedAlbumsResult {
            items,
            total,
            offset,
            limit,
        })
    }

    pub fn list_tracks_paged(
        &self,
        query: Option<&str>,
        format_filter: Option<&str>,
        offset: u32,
        limit: u32,
    ) -> AppResult<PagedTracksResult> {
        let (items, total) = self
            .db
            .list_tracks_paged(query, format_filter, offset, limit)?;
        Ok(PagedTracksResult {
            items,
            total,
            offset,
            limit,
        })
    }

    pub fn get_album(&self, album_id: &str) -> AppResult<Option<LocalAlbum>> {
        self.db.get_local_album(album_id)
    }

    pub fn get_album_tracks(&self, album_id: &str) -> AppResult<Vec<LocalTrack>> {
        self.db.get_album_tracks(album_id)
    }

    pub fn get_track(&self, track_id: &str) -> AppResult<Option<LocalTrack>> {
        self.db.get_local_track(track_id)
    }

    pub fn list_favorite_tracks(&self) -> AppResult<Vec<LocalTrack>> {
        self.db.list_favorite_tracks()
    }

    pub fn toggle_album_favorite(&self, album_id: &str) -> AppResult<bool> {
        self.db.toggle_album_favorite(album_id)
    }

    pub fn toggle_track_favorite(&self, track_id: &str) -> AppResult<bool> {
        self.db.toggle_track_favorite(track_id)
    }

    pub fn list_playlists(&self) -> AppResult<Vec<Playlist>> {
        self.db.list_playlists()
    }

    pub fn create_playlist(&self, name: &str) -> AppResult<Playlist> {
        self.db.create_playlist(name)
    }

    pub fn rename_playlist(&self, playlist_id: &str, new_name: &str) -> AppResult<()> {
        self.db.rename_playlist(playlist_id, new_name)
    }

    pub fn delete_playlist(&self, playlist_id: &str) -> AppResult<()> {
        self.db.delete_playlist(playlist_id)
    }

    pub fn add_to_playlist(&self, playlist_id: &str, track_id: &str) -> AppResult<()> {
        self.db.add_to_playlist(playlist_id, track_id)
    }

    pub fn remove_from_playlist(&self, playlist_id: &str, track_id: &str) -> AppResult<()> {
        self.db.remove_from_playlist(playlist_id, track_id)
    }

    pub fn get_playlist_tracks(&self, playlist_id: &str) -> AppResult<Vec<LocalTrack>> {
        self.db.get_playlist_tracks(playlist_id)
    }

    pub fn list_album_play_stats(&self) -> AppResult<Vec<AlbumPlayStat>> {
        self.db.list_album_play_stats()
    }

    /// Browse the indexed music library hierarchically by volume roots and directory segments
    /// in memory (`< 3ms` for 2,000+ albums, zero filesystem `stat`/`canonicalize` syscalls).
    pub fn browse_indexed_folders(&self, path: Option<&str>) -> AppResult<LibraryFolderView> {
        let all_albums = self.db.list_local_albums(None, None, false)?;
        let settings = self.db.get_settings().unwrap_or_default();

        let requested = path.map(clean_browse_path).unwrap_or_default();
        let requested_key = if requested.is_empty() {
            String::new()
        } else {
            browse_path_key(&requested)
        };

        // Collect configured custom roots (for non-`/storage/...` mounts and desktop host tests).
        let mut configured_roots: Vec<String> = Vec::new();
        let mut push_cfg_root = |raw: &str| {
            let c = clean_browse_path(raw);
            if !c.is_empty() && c != "/" && !c.starts_with("/storage/") && !c.starts_with("/sdcard")
            {
                let k = browse_path_key(&c);
                if !configured_roots.iter().any(|r| browse_path_key(r) == k) {
                    configured_roots.push(c);
                }
            }
        };
        if let Some(ref pref) = settings.preferred_storage_root {
            push_cfg_root(pref);
        }
        push_cfg_root(&settings.default_download_dir);
        for extra in &settings.extra_library_dirs {
            push_cfg_root(extra);
        }
        // Prefer shallower configured volume roots when one configured dir sits inside another.
        configured_roots.sort_by_key(|r| r.len());

        // Normalized `(clean_folder_path, folder_key, album)` triples.
        // Prefix-filter early when browsing a specific folder path to avoid unnecessary allocations.
        let mut prepared: Vec<(String, String, LocalAlbum)> = Vec::new();
        let mut uncategorized_parents_by_mount: BTreeMap<String, Vec<String>> = BTreeMap::new();

        for album in all_albums {
            let clean = clean_browse_path(&album.folder_path);
            if clean.is_empty() {
                continue;
            }
            let key = browse_path_key(&clean);
            if !requested_key.is_empty() && !is_same_or_ancestor_key(&requested_key, &key) {
                continue;
            }
            if detect_explicit_volume_root(&clean, &configured_roots).is_none() {
                let mount_bucket = first_mount_token(&key);
                let parent_for_lca = parent_browse_path(&clean).unwrap_or_else(|| clean.clone());
                uncategorized_parents_by_mount
                    .entry(mount_bucket)
                    .or_default()
                    .push(parent_for_lca);
            }
            prepared.push((clean, key, album));
        }

        let mut inferred_roots: Vec<String> = Vec::new();
        for (_bucket, parents) in uncategorized_parents_by_mount {
            let lca = longest_common_browse_dir(&parents);
            if !lca.is_empty() {
                inferred_roots.push(lca);
            }
        }

        // Map every album to its resolved `(vol_root_path, vol_display_name)`.
        let mut volume_order: Vec<(String, String, String)> = Vec::new(); // (vol_key, vol_path, vol_name)
        let mut seen_vol_keys: HashSet<String> = HashSet::new();
        for (clean, _key, _album) in &prepared {
            let (v_path, v_name) =
                resolve_album_volume_root(clean, &configured_roots, &inferred_roots);
            let v_key = browse_path_key(&v_path);
            if seen_vol_keys.insert(v_key.clone()) {
                volume_order.push((v_key, v_path, v_name));
            }
        }
        volume_order.sort_by(|a, b| {
            volume_sort_rank(&a.1)
                .cmp(&volume_sort_rank(&b.1))
                .then_with(|| a.2.to_lowercase().cmp(&b.2.to_lowercase()))
        });

        // 1. Virtual root (`""` / `None`): list all indexed storage volume roots.
        if requested.is_empty() {
            let mut sub_folders = Vec::with_capacity(volume_order.len());
            for (v_key, v_path, v_name) in &volume_order {
                let mut album_count: u32 = 0;
                let mut track_count: u32 = 0;
                let mut cover_path: Option<String> = None;
                let mut child_has_deeper: HashSet<String> = HashSet::new();

                for (alb_clean, alb_key, alb) in &prepared {
                    if !is_same_or_ancestor_key(v_key, alb_key) {
                        continue;
                    }
                    album_count = album_count.saturating_add(1);
                    track_count = track_count.saturating_add(alb.track_count);
                    if cover_path.is_none() {
                        cover_path = alb
                            .cover_path
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_string);
                    }
                    let rel_segs = relative_segments_after(v_path, alb_clean);
                    if rel_segs.len() >= 2 {
                        child_has_deeper.insert(browse_path_key(&rel_segs[0]));
                    }
                }

                if album_count > 0 {
                    sub_folders.push(LibraryFolderEntry {
                        path: v_path.clone(),
                        name: v_name.clone(),
                        sub_folder_count: child_has_deeper.len() as u32,
                        album_count,
                        track_count,
                        cover_path,
                    });
                }
            }

            return Ok(LibraryFolderView {
                current_path: String::new(),
                parent_path: None,
                breadcrumbs: vec![(String::new(), "全部存储".to_string())],
                sub_folders,
                albums: Vec::new(),
            });
        }

        // 2. Specific directory view (`requested`).
        let cur_key = browse_path_key(&requested);

        // Precompute which child paths `requested/<seg>` have strictly deeper descendants
        // (`rel_segs.len() >= 2`), distinguishing intermediate folders / box-sets (`sub_folders`)
        // from pure leaf album folders directly inside `requested` (`albums`).
        struct SubAccum {
            path: String,
            name: String,
            grandchild_containers: HashSet<String>,
            album_count: u32,
            track_count: u32,
            cover_path: Option<String>,
        }

        let mut child_has_deeper: HashSet<String> = HashSet::new();
        for (alb_clean, alb_key, _) in &prepared {
            if !is_same_or_ancestor_key(&cur_key, alb_key) || *alb_key == cur_key {
                continue;
            }
            let rel_segs = relative_segments_after(&requested, alb_clean);
            if rel_segs.len() >= 2 {
                child_has_deeper.insert(browse_path_key(&rel_segs[0]));
            }
        }

        let mut sub_map: HashMap<String, SubAccum> = HashMap::new();
        let mut direct_albums: Vec<LocalAlbum> = Vec::new();

        for (alb_clean, alb_key, alb) in &prepared {
            if !is_same_or_ancestor_key(&cur_key, alb_key) {
                continue;
            }
            if *alb_key == cur_key {
                direct_albums.push(alb.clone());
                continue;
            }
            let rel_segs = relative_segments_after(&requested, alb_clean);
            if rel_segs.is_empty() {
                direct_albums.push(alb.clone());
                continue;
            }
            let seg0 = &rel_segs[0];
            let seg0_key = browse_path_key(seg0);
            if rel_segs.len() == 1 && !child_has_deeper.contains(&seg0_key) {
                // Pure leaf album folder directly inside `requested` -> render as playable album!
                direct_albums.push(alb.clone());
            } else {
                let child_full = join_browse_path(&requested, seg0);
                let acc = sub_map.entry(seg0_key).or_insert_with(|| SubAccum {
                    path: child_full,
                    name: seg0.clone(),
                    grandchild_containers: HashSet::new(),
                    album_count: 0,
                    track_count: 0,
                    cover_path: None,
                });
                acc.album_count = acc.album_count.saturating_add(1);
                acc.track_count = acc.track_count.saturating_add(alb.track_count);
                if acc.cover_path.is_none() {
                    acc.cover_path = alb
                        .cover_path
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                }
                if rel_segs.len() >= 3 {
                    acc.grandchild_containers
                        .insert(browse_path_key(&rel_segs[1]));
                }
            }
        }

        let mut sub_folders: Vec<LibraryFolderEntry> = sub_map
            .into_values()
            .map(|acc| LibraryFolderEntry {
                path: acc.path,
                name: acc.name,
                sub_folder_count: acc.grandchild_containers.len() as u32,
                album_count: acc.album_count,
                track_count: acc.track_count,
                cover_path: acc.cover_path,
            })
            .collect();
        sub_folders.sort_by(|a, b| {
            let ka = compute_pinyin_sort_key(&a.name);
            let kb = compute_pinyin_sort_key(&b.name);
            ka.cmp(&kb)
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
                .then_with(|| a.path.cmp(&b.path))
        });

        direct_albums.sort_by(|a, b| {
            let ta = compute_pinyin_sort_key(&a.title);
            let tb = compute_pinyin_sort_key(&b.title);
            ta.cmp(&tb)
                .then_with(|| {
                    compute_pinyin_sort_key(&a.artist).cmp(&compute_pinyin_sort_key(&b.artist))
                })
                .then_with(|| a.title.to_lowercase().cmp(&b.title.to_lowercase()))
        });

        // Resolve volume root for `requested` to build `parent_path` & `breadcrumbs`.
        let matched_vol: Option<(String, String)> = volume_order
            .iter()
            .find(|(v_key, _, _)| is_same_or_ancestor_key(v_key, &cur_key))
            .map(|(_, vp, vn)| (vp.clone(), vn.clone()))
            .or_else(|| detect_explicit_volume_root(&requested, &configured_roots));

        let mut breadcrumbs: Vec<(String, String)> =
            vec![(String::new(), "全部存储".to_string())];

        let parent_path = if let Some((vol_path, vol_name)) = matched_vol {
            let vol_key = browse_path_key(&vol_path);
            breadcrumbs.push((vol_path.clone(), vol_name));
            if cur_key == vol_key {
                Some(String::new())
            } else {
                let tail_segs = relative_segments_after(&vol_path, &requested);
                let mut running = vol_path.clone();
                for seg in &tail_segs {
                    running = join_browse_path(&running, seg);
                    breadcrumbs.push((running.clone(), seg.clone()));
                }
                parent_browse_path(&requested).or(Some(vol_path))
            }
        } else {
            let segs: Vec<&str> = requested.split('/').filter(|s| !s.is_empty()).collect();
            let leading_slash = requested.starts_with('/');
            let mut running = String::new();
            for (idx, seg) in segs.iter().enumerate() {
                if idx == 0 {
                    running = if leading_slash {
                        format!("/{seg}")
                    } else {
                        (*seg).to_string()
                    };
                } else {
                    running = format!("{running}/{seg}");
                }
                breadcrumbs.push((running.clone(), (*seg).to_string()));
            }
            match parent_browse_path(&requested) {
                Some(p) if !p.is_empty() && p != "/" => Some(p),
                _ => Some(String::new()),
            }
        };

        Ok(LibraryFolderView {
            current_path: requested,
            parent_path,
            breadcrumbs,
            sub_folders,
            albums: direct_albums,
        })
    }

    // ========================================================================
    // Safe Permanent Library Deletion (Albums & Tracks)
    // ========================================================================

    fn cleanup_album_cover_cache(&self, album_id: &str, cover_path: Option<&str>) {
        if self.covers_dir.is_dir() {
            let prefix = format!("{album_id}.");
            if let Ok(entries) = fs::read_dir(&self.covers_dir) {
                for entry in entries.flatten() {
                    let p = entry.path();
                    if !p.is_file() {
                        continue;
                    }
                    let matches_id = p
                        .file_name()
                        .and_then(|n| n.to_str())
                        .map(|n| n.starts_with(&prefix))
                        .unwrap_or(false)
                        || p.file_stem()
                            .and_then(|s| s.to_str())
                            .map(|s| s == album_id)
                            .unwrap_or(false);
                    if matches_id {
                        let _ = remove_file_retry(&p);
                    }
                }
            }
        }

        if let Some(cp) = cover_path.map(str::trim).filter(|s| !s.is_empty()) {
            if !is_audio_cover_uri(cp) {
                let cp_path = Path::new(cp);
                if cp_path.is_file() {
                    let covers_key = normalize_path_key(&self.covers_dir);
                    let cp_key = normalize_path_key(cp_path);
                    if cp_key != covers_key && is_same_or_ancestor_key(&covers_key, &cp_key) {
                        let _ = remove_file_retry(cp_path);
                    }
                }
            }
        }
    }

    fn collect_album_delete_target_paths(
        album: &LocalAlbum,
        tracks: &[LocalTrack],
        top_shared_dir: bool,
    ) -> Vec<PathBuf> {
        let mut target_paths: Vec<PathBuf> = Vec::with_capacity(tracks.len() + 1);
        let mut seen_keys: HashSet<String> = HashSet::new();

        let mut push_unique_path = |p: PathBuf| {
            if p.as_os_str().is_empty() {
                return;
            }
            let key = normalize_path_key(&p);
            if !key.is_empty() && seen_keys.insert(key) {
                target_paths.push(p);
            }
        };

        if !top_shared_dir {
            push_unique_path(PathBuf::from(&album.folder_path));
        }

        for track in tracks {
            let phys = extract_physical_path_from_uri_or_path(&track.file_path);
            if !phys.as_os_str().is_empty() {
                push_unique_path(phys);
            }
            if let Some(cue) = track.cue_path.as_deref().filter(|s| {
                let t = s.trim();
                !t.is_empty()
                    && !t.starts_with(EMBEDDED_CUE_URI_PREFIX)
                    && !has_sacd_iso_uri_prefix(t)
                    && parse_sacd_track_uri(Some(t)).is_none()
            }) {
                push_unique_path(PathBuf::from(cue.trim()));
            }
        }

        target_paths
    }

    fn delete_album_core(
        &self,
        album: &LocalAlbum,
        tracks: &[LocalTrack],
        delete_files: bool,
        settings: &AppSettings,
        other_album_folders: &[PathBuf],
    ) -> AppResult<LibraryDeleteResult> {
        let album_dir = Path::new(&album.folder_path);
        let protected_dir = is_protected_directory(album_dir, settings, other_album_folders);
        let top_shared_dir = protected_dir || is_top_level_shared_storage_dir(album_dir);

        let mut files_deleted: u32 = 0;
        let mut folder_removed = false;
        let mut deleted_physical_paths: Vec<String> = Vec::new();
        let mut seen_deleted_paths: HashSet<String> = HashSet::new();
        let mut invalidated_cover_uris: Vec<String> = Vec::new();
        let mut seen_invalidated_covers: HashSet<String> = HashSet::new();

        if let Some(cp) = album.cover_path.as_deref() {
            push_unique_string(
                &mut invalidated_cover_uris,
                &mut seen_invalidated_covers,
                cp.to_string(),
            );
        }
        for track in tracks {
            if let Some(cp) = track.cover_path.as_deref() {
                push_unique_string(
                    &mut invalidated_cover_uris,
                    &mut seen_invalidated_covers,
                    cp.to_string(),
                );
            }
            let phys = extract_physical_path_from_uri_or_path(&track.file_path);
            if !phys.as_os_str().is_empty() {
                push_unique_string(
                    &mut invalidated_cover_uris,
                    &mut seen_invalidated_covers,
                    format_audio_cover_uri(&phys),
                );
            }
        }

        if delete_files {
            let mut seen_keys: HashSet<String> = HashSet::new();
            let mut files_to_delete: Vec<PathBuf> = Vec::new();
            let mut track_stems_lower: HashSet<String> = HashSet::new();

            let mut queue_unlink = |p: PathBuf| {
                let key = normalize_path_key(&p);
                if !key.is_empty() && seen_keys.insert(key) {
                    files_to_delete.push(p);
                }
            };

            // 1. Known audio files (including normalized `sacd-iso://` `.iso` paths) & physical `.cue` sheets
            let mut merged_disc_subdirs: Vec<PathBuf> = Vec::new();
            let mut seen_disc_subdirs: HashSet<String> = HashSet::new();
            let mut known_audio_keys: HashSet<String> = HashSet::new();
            let album_dir_lex = normalize_path_key_lexical(album_dir);
            let album_parent_lex = album_dir.parent().map(normalize_path_key_lexical);
            for track in tracks {
                let phys = extract_physical_path_from_uri_or_path(&track.file_path);
                if !phys.as_os_str().is_empty() {
                    let phys_key = normalize_path_key(&phys);
                    if !phys_key.is_empty() {
                        known_audio_keys.insert(phys_key);
                    }
                    if let Some(stem) = phys.file_stem().and_then(|s| s.to_str()) {
                        track_stems_lower.insert(stem.to_ascii_lowercase());
                    }
                    if let Some(parent) = phys.parent() {
                        let parent_lex = normalize_path_key_lexical(parent);
                        if parent_lex != album_dir_lex {
                            let is_child_disc = is_same_or_ancestor_key(&album_dir_lex, &parent_lex)
                                && (is_disc_subfolder(parent) || dir_has_disc_suffix(parent));
                            let is_sibling_disc = !is_child_disc
                                && album_parent_lex.as_deref().is_some_and(|ap| {
                                    parent
                                        .parent()
                                        .is_some_and(|pp| normalize_path_key_lexical(pp) == ap)
                                })
                                && dir_has_disc_suffix(parent);
                            if (is_child_disc || is_sibling_disc)
                                && !is_protected_directory(parent, settings, other_album_folders)
                                && !is_top_level_shared_storage_dir(parent)
                                && !is_storage_mount_root(parent)
                                && seen_disc_subdirs.insert(parent_lex)
                            {
                                merged_disc_subdirs.push(parent.to_path_buf());
                            }
                        }
                    }
                    queue_unlink(phys);
                }
                if let Some(cue) = track.cue_path.as_deref().filter(|s| {
                    let t = s.trim();
                    !t.is_empty()
                        && !t.starts_with(EMBEDDED_CUE_URI_PREFIX)
                        && !has_sacd_iso_uri_prefix(t)
                        && parse_sacd_track_uri(Some(t)).is_none()
                }) {
                    let p = PathBuf::from(cue.trim());
                    if let Some(stem) = p.file_stem().and_then(|s| s.to_str()) {
                        track_stems_lower.insert(stem.to_ascii_lowercase());
                    }
                    queue_unlink(p);
                }
            }

            // 2. Album's own cover file if stored inside `album_dir` or any safe merged disc dir
            if let Some(cp) = album
                .cover_path
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty() && !is_audio_cover_uri(s))
            {
                let cp_path = PathBuf::from(cp);
                let cp_key = normalize_path_key(&cp_path);
                let in_album_dir = !protected_dir && album_dir.is_dir() && {
                    let album_dir_key = normalize_path_key(album_dir);
                    cp_key != album_dir_key && is_same_or_ancestor_key(&album_dir_key, &cp_key)
                };
                let in_merged_disc = merged_disc_subdirs.iter().any(|disc_dir| {
                    if !disc_dir.is_dir() {
                        return false;
                    }
                    let disc_key = normalize_path_key(disc_dir);
                    cp_key != disc_key && is_same_or_ancestor_key(&disc_key, &cp_key)
                });
                if in_album_dir || in_merged_disc {
                    queue_unlink(cp_path);
                }
            }

            // 3. Sidecars (`.cue`/`.log`/`.m3u8`/`.m3u`/`.lrc`) & cover images inside `album_dir`
            //    (plus any merged multi-disc subfolders/sibling disc folders).
            let mut dirs_to_clean: Vec<(PathBuf, bool, bool)> =
                vec![(album_dir.to_path_buf(), protected_dir, top_shared_dir)];
            for disc_dir in &merged_disc_subdirs {
                // Only clean sidecars/covers in a merged disc folder if it has no audio files
                // belonging to another album or unindexed tracks outside `known_audio_keys`.
                let has_foreign_audio = disc_dir.is_dir()
                    && fs::read_dir(disc_dir)
                        .ok()
                        .into_iter()
                        .flatten()
                        .flatten()
                        .any(|ent| {
                            let ep = ent.path();
                            ep.is_file()
                                && is_supported_audio_file(&ep)
                                && !(may_have_appledouble_header(&ep, None)
                                    && has_appledouble_magic(&ep))
                                && !known_audio_keys.contains(&normalize_path_key(&ep))
                        });
                if !has_foreign_audio {
                    dirs_to_clean.push((disc_dir.clone(), false, false));
                }
            }
            let mut artwork_subdirs: Vec<PathBuf> = Vec::new();
            for (scan_dir, dir_protected, dir_top_shared) in &dirs_to_clean {
                if !scan_dir.is_dir() {
                    continue;
                }
                if let Ok(entries) = fs::read_dir(scan_dir) {
                    for entry in entries.flatten() {
                        let p = entry.path();
                        if p.is_file() {
                            let ext_lower = p
                                .extension()
                                .and_then(|e| e.to_str())
                                .map(|s| s.to_ascii_lowercase())
                                .unwrap_or_default();
                            let stem_lower = p
                                .file_stem()
                                .and_then(|s| s.to_str())
                                .map(|s| s.to_ascii_lowercase())
                                .unwrap_or_default();

                            let is_sidecar = matches!(
                                ext_lower.as_str(),
                                "cue" | "log" | "m3u8" | "m3u" | "lrc" | "accurip" | "ffp" | "md5"
                            );
                            if is_sidecar {
                                if !*dir_protected || track_stems_lower.contains(&stem_lower) {
                                    queue_unlink(p);
                                }
                            } else if !*dir_protected && is_cover_image_ext(&p) {
                                let is_priority_cover_stem = COVER_STEM_PRIORITY
                                    .iter()
                                    .any(|c| c.eq_ignore_ascii_case(&stem_lower))
                                    || stem_lower == "back";
                                if !*dir_top_shared || is_priority_cover_stem {
                                    queue_unlink(p);
                                }
                            }
                        } else if !*dir_top_shared && p.is_dir() {
                            let is_art_sub = p
                                .file_name()
                                .and_then(|n| n.to_str())
                                .is_some_and(|name| cover_subdir_rank(name).is_some());
                            if is_art_sub {
                                for sub_ent in WalkDir::new(&p)
                                    .min_depth(1)
                                    .max_depth(2)
                                    .follow_links(false)
                                    .into_iter()
                                    .flatten()
                                {
                                    if sub_ent.file_type().is_file()
                                        && is_cover_image_ext(sub_ent.path())
                                    {
                                        queue_unlink(sub_ent.into_path());
                                    }
                                }
                                artwork_subdirs.push(p);
                            }
                        }
                    }
                }
            }

            for file_path in files_to_delete {
                if remove_file_retry(&file_path)? {
                    files_deleted = files_deleted.saturating_add(1);
                    let path_str = file_path.to_string_lossy().into_owned();
                    if is_cover_image_ext(&file_path) {
                        push_unique_string(
                            &mut invalidated_cover_uris,
                            &mut seen_invalidated_covers,
                            path_str.clone(),
                        );
                    }
                    push_unique_string(
                        &mut deleted_physical_paths,
                        &mut seen_deleted_paths,
                        path_str,
                    );
                }
            }

            // 4. Remove known artwork subfolders and safe merged disc folders ONLY if now empty
            for art_sub in &artwork_subdirs {
                if !art_sub.is_dir() {
                    continue;
                }
                if let Ok(sub_dirs) = fs::read_dir(art_sub) {
                    for nested in sub_dirs.flatten() {
                        let np = nested.path();
                        if np.is_dir() {
                            clean_os_junk_if_otherwise_empty(&np);
                            let _ = remove_empty_dir_retry(&np);
                        }
                    }
                }
                clean_os_junk_if_otherwise_empty(art_sub);
                let _ = remove_empty_dir_retry(art_sub);
            }

            for disc_sub in &merged_disc_subdirs {
                if disc_sub.is_dir()
                    && !is_protected_directory(disc_sub, settings, other_album_folders)
                    && !is_top_level_shared_storage_dir(disc_sub)
                {
                    clean_os_junk_if_otherwise_empty(disc_sub);
                    let _ = remove_empty_dir_retry(disc_sub);
                }
            }

            if !protected_dir && album_dir.is_dir() {
                // 5. Remove `album_dir` strictly via `fs::remove_dir` ONLY if now empty
                //    (non-music PDFs, `.rar` backups, or unrelated subfolders remain 100% safe!).
                if !top_shared_dir {
                    clean_os_junk_if_otherwise_empty(album_dir);
                }
                if (!top_shared_dir || is_dir_empty(album_dir)) && remove_empty_dir_retry(album_dir)
                {
                    folder_removed = true;
                    if is_disc_subfolder(album_dir) {
                        if let Some(parent) = album_dir.parent() {
                            if parent.is_dir()
                                && !is_protected_directory(parent, settings, other_album_folders)
                                && !is_top_level_shared_storage_dir(parent)
                            {
                                clean_os_junk_if_otherwise_empty(parent);
                                let _ = remove_empty_dir_retry(parent);
                            }
                        }
                    }
                }
            }
        }

        self.cleanup_album_cover_cache(&album.id, album.cover_path.as_deref());
        self.db.delete_local_album(&album.id)?;

        Ok(LibraryDeleteResult {
            deleted_album_id: Some(album.id.clone()),
            deleted_track_id: None,
            album_removed: true,
            files_deleted,
            folder_removed,
            shared_cue_preserved: false,
            updated_album: None,
            deleted_physical_paths,
            invalidated_cover_uris,
        })
    }

    fn delete_album_with_playback(
        &self,
        album_id: &str,
        extra_track_id: Option<&str>,
        delete_files: bool,
        audio: Option<&AudioEngineCoordinator>,
    ) -> AppResult<(LibraryDeleteResult, Vec<String>, Option<LocalTrack>)> {
        let album = self
            .db
            .get_local_album(album_id)?
            .ok_or_else(|| AppError::NotFound(format!("Local album '{album_id}' not found")))?;
        let tracks = self.db.get_album_tracks(album_id)?;

        let settings = self.db.get_settings().unwrap_or_default();
        let other_album_folders: Vec<PathBuf> = self
            .db
            .list_all_album_folders()?
            .into_iter()
            .filter(|(id, _)| id != album_id)
            .map(|(_, folder)| PathBuf::from(folder))
            .collect();

        let album_dir = Path::new(&album.folder_path);
        let protected_dir = is_protected_directory(album_dir, &settings, &other_album_folders);
        let top_shared_dir = protected_dir || is_top_level_shared_storage_dir(album_dir);
        let target_paths = Self::collect_album_delete_target_paths(&album, &tracks, top_shared_dir);

        // Deterministically fence playback & close file handles BEFORE unlinking on disk.
        let playback_plan = audio.map(|aud| {
            aud.fence_and_prepare_delete(Some(album_id), extra_track_id, &target_paths, true)
        });
        let plan_removed_ids = playback_plan
            .as_ref()
            .map(|p| p.removed_track_ids.clone())
            .unwrap_or_default();

        let result =
            self.delete_album_core(&album, &tracks, delete_files, &settings, &other_album_folders)?;

        // Complete playback transition (advance to next track or clear idle state) AFTER unlink & DB delete.
        let advanced = match (audio, playback_plan) {
            (Some(aud), Some(plan)) => aud.complete_delete_playback_transition(plan),
            _ => None,
        };

        Ok((result, plan_removed_ids, advanced))
    }

    /// Permanently delete an album from the local library (and optionally from disk).
    ///
    /// Safety invariant: when `delete_files == true`, NEVER invoke recursive `remove_dir_all` on
    /// user directories (which could wipe non-music PDFs or `.rar` backups inside top-level shared
    /// folders such as `/storage/external_sd/散曲合集`). Instead, unlink only the album's known
    /// audio files, `.cue`/`.log`/`.m3u8`/`.lrc` sidecars, and cover image files, then remove
    /// known artwork subfolders and `album_dir` strictly via `fs::remove_dir` (succeeds ONLY when
    /// the directory is genuinely empty).
    pub fn delete_album(
        &self,
        album_id: &str,
        delete_files: bool,
        audio: Option<&AudioEngineCoordinator>,
    ) -> AppResult<LibraryDeleteResult> {
        let (res, _, _) = self.delete_album_with_playback(album_id, None, delete_files, audio)?;
        Ok(res)
    }

    fn clean_empty_disc_subfolder(
        dir: &Path,
        settings: &AppSettings,
        other_album_folders: &[PathBuf],
        files_deleted: &mut u32,
        deleted_physical_paths: &mut Vec<String>,
        seen_deleted_paths: &mut HashSet<String>,
        invalidated_cover_uris: &mut Vec<String>,
        seen_invalidated_covers: &mut HashSet<String>,
    ) -> bool {
        if !dir.is_dir()
            || (!is_disc_subfolder(dir) && !dir_has_disc_suffix(dir))
            || is_protected_directory(dir, settings, other_album_folders)
            || is_top_level_shared_storage_dir(dir)
            || dir_contains_supported_audio(dir)
        {
            return false;
        }

        if let Ok(entries) = fs::read_dir(dir) {
            for entry in entries.flatten() {
                let p = entry.path();
                if p.is_file() {
                    let ext_lower = p
                        .extension()
                        .and_then(|e| e.to_str())
                        .map(|s| s.to_ascii_lowercase())
                        .unwrap_or_default();
                    let is_sidecar = matches!(
                        ext_lower.as_str(),
                        "cue" | "log" | "m3u8" | "m3u" | "lrc" | "accurip" | "ffp" | "md5"
                    );
                    let is_cov = is_cover_image_ext(&p);
                    if (is_sidecar || is_cov) && matches!(remove_file_retry(&p), Ok(true)) {
                        *files_deleted = files_deleted.saturating_add(1);
                        let p_str = p.to_string_lossy().into_owned();
                        if is_cov {
                            push_unique_string(
                                invalidated_cover_uris,
                                seen_invalidated_covers,
                                p_str.clone(),
                            );
                        }
                        push_unique_string(deleted_physical_paths, seen_deleted_paths, p_str);
                    }
                } else if p.is_dir()
                    && p.file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|name| cover_subdir_rank(name).is_some())
                {
                    for sub_ent in WalkDir::new(&p)
                        .min_depth(1)
                        .max_depth(2)
                        .follow_links(false)
                        .into_iter()
                        .flatten()
                    {
                        if sub_ent.file_type().is_file()
                            && is_cover_image_ext(sub_ent.path())
                            && matches!(remove_file_retry(sub_ent.path()), Ok(true))
                        {
                            *files_deleted = files_deleted.saturating_add(1);
                            let sp_str = sub_ent.path().to_string_lossy().into_owned();
                            push_unique_string(
                                invalidated_cover_uris,
                                seen_invalidated_covers,
                                sp_str.clone(),
                            );
                            push_unique_string(deleted_physical_paths, seen_deleted_paths, sp_str);
                        }
                    }
                    clean_os_junk_if_otherwise_empty(&p);
                    let _ = remove_empty_dir_retry(&p);
                }
            }
        }

        clean_os_junk_if_otherwise_empty(dir);
        remove_empty_dir_retry(dir)
    }

    fn delete_track_core(
        &self,
        track: &LocalTrack,
        album_opt: Option<&LocalAlbum>,
        siblings: &[LocalTrack],
        delete_files: bool,
    ) -> AppResult<LibraryDeleteResult> {
        let phys_path = extract_physical_path_from_uri_or_path(&track.file_path);
        let is_virtual_slice = is_virtual_cue_or_iso_track(track);
        let track_file_key = normalize_path_key(&phys_path);
        let track_file_lex_key = normalize_path_key_lexical(&phys_path);
        let file_shared_by_siblings = siblings.iter().any(|s| {
            s.id != track.id
                && normalize_path_key(&extract_physical_path_from_uri_or_path(&s.file_path))
                    == track_file_key
        });

        let mut files_deleted: u32 = 0;
        let mut folder_removed = false;
        let mut shared_cue_preserved = false;
        let mut deleted_physical_paths: Vec<String> = Vec::new();
        let mut seen_deleted_paths: HashSet<String> = HashSet::new();
        let mut invalidated_cover_uris: Vec<String> = Vec::new();
        let mut seen_invalidated_covers: HashSet<String> = HashSet::new();

        let deleted_audio_cover_uri = if !phys_path.as_os_str().is_empty() {
            Some(format_audio_cover_uri(&phys_path))
        } else {
            None
        };

        if delete_files {
            if is_virtual_slice || file_shared_by_siblings {
                shared_cue_preserved = true;
            } else if !phys_path.as_os_str().is_empty() {
                if remove_file_retry(&phys_path)? {
                    files_deleted = files_deleted.saturating_add(1);
                    push_unique_string(
                        &mut deleted_physical_paths,
                        &mut seen_deleted_paths,
                        phys_path.to_string_lossy().into_owned(),
                    );
                }

                if let Some(ref cover_uri) = deleted_audio_cover_uri {
                    push_unique_string(
                        &mut invalidated_cover_uris,
                        &mut seen_invalidated_covers,
                        cover_uri.clone(),
                    );
                }
                let raw_cover_uri = format_audio_cover_uri(Path::new(&track.file_path));
                push_unique_string(
                    &mut invalidated_cover_uris,
                    &mut seen_invalidated_covers,
                    raw_cover_uri,
                );

                // Unlink matching `<track_stem>.lrc` ONLY if no surviving sibling (or remaining audio file on disk)
                // shares the same stem in the same directory.
                let sibling_shares_stem = match (
                    phys_path.parent(),
                    phys_path.file_stem().and_then(|s| s.to_str()),
                ) {
                    (Some(parent), Some(stem)) if !stem.is_empty() => {
                        let parent_key = normalize_path_key(parent);
                        siblings.iter().any(|sib| {
                            if sib.id == track.id {
                                return false;
                            }
                            let sib_phys = extract_physical_path_from_uri_or_path(&sib.file_path);
                            let same_parent = sib_phys
                                .parent()
                                .is_some_and(|p| normalize_path_key(p) == parent_key);
                            let same_stem = sib_phys
                                .file_stem()
                                .and_then(|s| s.to_str())
                                .is_some_and(|s| s.eq_ignore_ascii_case(stem));
                            same_parent && same_stem
                        })
                    }
                    _ => true,
                };

                if !sibling_shares_stem && !other_audio_file_in_dir_shares_stem(&phys_path) {
                    for lrc_path in find_matching_lrc_files(&phys_path) {
                        if let Ok(true) = remove_file_retry(&lrc_path) {
                            files_deleted = files_deleted.saturating_add(1);
                            push_unique_string(
                                &mut deleted_physical_paths,
                                &mut seen_deleted_paths,
                                lrc_path.to_string_lossy().into_owned(),
                            );
                        }
                    }
                }
            }
        }

        let album_removed = self
            .db
            .delete_local_track(&track.id)?
            .map(|(_, removed)| removed)
            .unwrap_or(false);

        if album_removed {
            if let Some(cp) = album_opt.and_then(|a| a.cover_path.as_deref()) {
                push_unique_string(
                    &mut invalidated_cover_uris,
                    &mut seen_invalidated_covers,
                    cp.to_string(),
                );
            }
            self.cleanup_album_cover_cache(
                &track.album_id,
                album_opt.and_then(|a| a.cover_path.as_deref()),
            );

            // NEVER remove album directory or files when deleting the last virtual `.cue`/`.iso` slice!
            if delete_files && !is_virtual_slice && !shared_cue_preserved {
                if let Some(album) = album_opt {
                    let settings = self.db.get_settings().unwrap_or_default();
                    let other_album_folders: Vec<PathBuf> = self
                        .db
                        .list_all_album_folders()?
                        .into_iter()
                        .filter(|(id, _)| id != &album.id)
                        .map(|(_, folder)| PathBuf::from(folder))
                        .collect();
                    let album_dir = Path::new(&album.folder_path);

                    // If the last track resided inside a `CD1..CDN` disc subfolder of `album_dir`,
                    // clean that empty disc subfolder first so `album_dir` can also be removed cleanly.
                    if let Some(track_parent) = phys_path.parent() {
                        if normalize_path_key_lexical(track_parent)
                            != normalize_path_key_lexical(album_dir)
                        {
                            let _ = Self::clean_empty_disc_subfolder(
                                track_parent,
                                &settings,
                                &other_album_folders,
                                &mut files_deleted,
                                &mut deleted_physical_paths,
                                &mut seen_deleted_paths,
                                &mut invalidated_cover_uris,
                                &mut seen_invalidated_covers,
                            );
                        }
                    }

                    let protected_dir =
                        is_protected_directory(album_dir, &settings, &other_album_folders);
                    let top_shared_dir = protected_dir || is_top_level_shared_storage_dir(album_dir);
                    if album_dir.is_dir() && !top_shared_dir {
                        // Unlink remaining sidecars & cover images if no audio files remain, then rmdir if empty
                        if !dir_contains_supported_audio(album_dir) {
                            if let Ok(entries) = fs::read_dir(album_dir) {
                                for entry in entries.flatten() {
                                    let p = entry.path();
                                    if p.is_file() {
                                        let ext_lower = p
                                            .extension()
                                            .and_then(|e| e.to_str())
                                            .map(|s| s.to_ascii_lowercase())
                                            .unwrap_or_default();
                                        let is_cov = is_cover_image_ext(&p);
                                        if matches!(
                                            ext_lower.as_str(),
                                            "cue" | "log" | "m3u8" | "m3u" | "lrc" | "accurip" | "ffp" | "md5"
                                        ) || is_cov
                                        {
                                            if let Ok(true) = remove_file_retry(&p) {
                                                files_deleted = files_deleted.saturating_add(1);
                                                let p_str = p.to_string_lossy().into_owned();
                                                if is_cov {
                                                    push_unique_string(
                                                        &mut invalidated_cover_uris,
                                                        &mut seen_invalidated_covers,
                                                        p_str.clone(),
                                                    );
                                                }
                                                push_unique_string(
                                                    &mut deleted_physical_paths,
                                                    &mut seen_deleted_paths,
                                                    p_str,
                                                );
                                            }
                                        }
                                    } else if p.is_dir()
                                        && p.file_name().and_then(|n| n.to_str()).is_some_and(
                                            |name| cover_subdir_rank(name).is_some(),
                                        )
                                    {
                                        for sub_ent in WalkDir::new(&p)
                                            .min_depth(1)
                                            .max_depth(2)
                                            .follow_links(false)
                                            .into_iter()
                                            .flatten()
                                        {
                                            if sub_ent.file_type().is_file()
                                                && is_cover_image_ext(sub_ent.path())
                                                && matches!(
                                                    remove_file_retry(sub_ent.path()),
                                                    Ok(true)
                                                )
                                            {
                                                files_deleted = files_deleted.saturating_add(1);
                                                let sp_str =
                                                    sub_ent.path().to_string_lossy().into_owned();
                                                push_unique_string(
                                                    &mut invalidated_cover_uris,
                                                    &mut seen_invalidated_covers,
                                                    sp_str.clone(),
                                                );
                                                push_unique_string(
                                                    &mut deleted_physical_paths,
                                                    &mut seen_deleted_paths,
                                                    sp_str,
                                                );
                                            }
                                        }
                                        clean_os_junk_if_otherwise_empty(&p);
                                        let _ = remove_empty_dir_retry(&p);
                                    } else if p.is_dir() && is_disc_subfolder(&p) {
                                        let _ = Self::clean_empty_disc_subfolder(
                                            &p,
                                            &settings,
                                            &other_album_folders,
                                            &mut files_deleted,
                                            &mut deleted_physical_paths,
                                            &mut seen_deleted_paths,
                                            &mut invalidated_cover_uris,
                                            &mut seen_invalidated_covers,
                                        );
                                    }
                                }
                            }
                            clean_os_junk_if_otherwise_empty(album_dir);
                            if remove_empty_dir_retry(album_dir) {
                                folder_removed = true;
                                if is_disc_subfolder(album_dir) {
                                    if let Some(parent) = album_dir.parent() {
                                        if parent.is_dir()
                                            && !is_protected_directory(
                                                parent,
                                                &settings,
                                                &other_album_folders,
                                            )
                                            && !is_top_level_shared_storage_dir(parent)
                                        {
                                            clean_os_junk_if_otherwise_empty(parent);
                                            let _ = remove_empty_dir_retry(parent);
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        } else {
            // Album survives (`!album_removed`):
            // 1. Clean empty disc subfolder / sibling disc folder if this was its last audio track.
            if delete_files && !is_virtual_slice && !shared_cue_preserved {
                if let Some(track_parent) = phys_path.parent() {
                    if track_parent.is_dir()
                        && (is_disc_subfolder(track_parent) || dir_has_disc_suffix(track_parent))
                    {
                        let settings = self.db.get_settings().unwrap_or_default();
                        let other_album_folders: Vec<PathBuf> = self
                            .db
                            .list_all_album_folders()?
                            .into_iter()
                            .filter(|(id, _)| id != &track.album_id)
                            .map(|(_, folder)| PathBuf::from(folder))
                            .collect();
                        let _ = Self::clean_empty_disc_subfolder(
                            track_parent,
                            &settings,
                            &other_album_folders,
                            &mut files_deleted,
                            &mut deleted_physical_paths,
                            &mut seen_deleted_paths,
                            &mut invalidated_cover_uris,
                            &mut seen_invalidated_covers,
                        );
                    }
                }
            }

            // 2. Heal dangling `audio-cover://` (or deleted disc cover) on the surviving album.
            if let Some(album) = album_opt {
                if let Some(old_cover) = album
                    .cover_path
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    let matches_deleted_track_cover = deleted_audio_cover_uri
                        .as_deref()
                        .is_some_and(|u| old_cover == u)
                        || old_cover == format_audio_cover_uri(Path::new(&track.file_path))
                        || decode_audio_cover_uri(old_cover).is_some_and(|decoded| {
                            let dec_phys = extract_physical_path_from_uri_or_path(&decoded);
                            normalize_path_key(&dec_phys) == track_file_key
                                || normalize_path_key_lexical(&dec_phys) == track_file_lex_key
                        });

                    let cover_file_was_unlinked = !is_audio_cover_uri(old_cover)
                        && !Path::new(old_cover).is_file()
                        && deleted_physical_paths.iter().any(|p| {
                            normalize_path_key(Path::new(p))
                                == normalize_path_key(Path::new(old_cover))
                        });

                    if (matches_deleted_track_cover && !file_shared_by_siblings)
                        || cover_file_was_unlinked
                    {
                        push_unique_string(
                            &mut invalidated_cover_uris,
                            &mut seen_invalidated_covers,
                            old_cover.to_string(),
                        );

                        let replacement_cover: Option<String> =
                            find_folder_cover(Path::new(&album.folder_path))
                                .map(|p| p.to_string_lossy().into_owned())
                                .or_else(|| {
                                    let surviving = self
                                        .db
                                        .get_album_tracks(&album.id)
                                        .unwrap_or_default();
                                    let mut checked_dirs: HashSet<String> = HashSet::new();
                                    checked_dirs.insert(normalize_path_key_lexical(Path::new(
                                        &album.folder_path,
                                    )));
                                    for sib in &surviving {
                                        let sib_phys =
                                            extract_physical_path_from_uri_or_path(&sib.file_path);
                                        if let Some(sib_dir) = sib_phys.parent() {
                                            if checked_dirs
                                                .insert(normalize_path_key_lexical(sib_dir))
                                            {
                                                if let Some(cov) = find_folder_cover(sib_dir) {
                                                    return Some(
                                                        cov.to_string_lossy().into_owned(),
                                                    );
                                                }
                                            }
                                        }
                                    }
                                    let mut probed_keys: HashSet<String> = HashSet::new();
                                    for sib in &surviving {
                                        if has_sacd_iso_uri_prefix(&sib.file_path)
                                            || parse_sacd_track_uri(sib.cue_path.as_deref())
                                                .is_some()
                                        {
                                            continue;
                                        }
                                        let sib_phys =
                                            extract_physical_path_from_uri_or_path(&sib.file_path);
                                        if sib_phys.as_os_str().is_empty()
                                            || sib_phys
                                                .extension()
                                                .and_then(|e| e.to_str())
                                                .is_some_and(|e| e.eq_ignore_ascii_case("iso"))
                                        {
                                            continue;
                                        }
                                        let key = normalize_path_key(&sib_phys);
                                        if !probed_keys.insert(key) {
                                            continue;
                                        }
                                        if sib_phys.is_file() && file_has_embedded_cover(&sib_phys) {
                                            return Some(format_audio_cover_uri(&sib_phys));
                                        }
                                    }
                                    None
                                });

                        self.db.update_album_cover_path(
                            &album.id,
                            replacement_cover.as_deref(),
                            Utc::now().timestamp(),
                        )?;
                    }
                }
            }
        }

        let updated_album = if album_removed {
            None
        } else {
            self.db.get_local_album(&track.album_id)?
        };

        Ok(LibraryDeleteResult {
            deleted_album_id: if album_removed {
                Some(track.album_id.clone())
            } else {
                None
            },
            deleted_track_id: Some(track.id.clone()),
            album_removed,
            files_deleted,
            folder_removed,
            shared_cue_preserved,
            updated_album,
            deleted_physical_paths,
            invalidated_cover_uris,
        })
    }

    fn delete_track_with_playback(
        &self,
        track_id: &str,
        delete_files: bool,
        audio: Option<&AudioEngineCoordinator>,
    ) -> AppResult<(LibraryDeleteResult, Vec<String>, Option<LocalTrack>)> {
        let track = self
            .db
            .get_local_track(track_id)?
            .ok_or_else(|| AppError::NotFound(format!("Local track '{track_id}' not found")))?;
        let album_opt = self.db.get_local_album(&track.album_id)?;
        let siblings = self.db.get_album_tracks(&track.album_id)?;

        let phys_path = extract_physical_path_from_uri_or_path(&track.file_path);
        let is_virtual_slice = is_virtual_cue_or_iso_track(&track);
        let track_file_key = normalize_path_key(&phys_path);
        let file_shared_by_siblings = siblings.iter().any(|s| {
            s.id != track.id
                && normalize_path_key(&extract_physical_path_from_uri_or_path(&s.file_path))
                    == track_file_key
        });

        let target_paths = if !is_virtual_slice
            && !file_shared_by_siblings
            && !phys_path.as_os_str().is_empty()
        {
            vec![phys_path]
        } else {
            Vec::new()
        };

        // Deterministically fence playback & close file handles BEFORE unlinking on disk.
        let playback_plan = audio
            .map(|aud| aud.fence_and_prepare_delete(None, Some(track_id), &target_paths, true));
        let plan_removed_ids = playback_plan
            .as_ref()
            .map(|p| p.removed_track_ids.clone())
            .unwrap_or_default();

        let result = self.delete_track_core(&track, album_opt.as_ref(), &siblings, delete_files)?;

        // Complete playback transition AFTER unlink & DB update.
        let advanced = match (audio, playback_plan) {
            (Some(aud), Some(plan)) => aud.complete_delete_playback_transition(plan),
            _ => None,
        };

        Ok((result, plan_removed_ids, advanced))
    }

    /// Permanently delete a single track from the local library (and optionally its disk file).
    ///
    /// CRITICAL SAFETY INVARIANT: When `track` is a virtual slice of a `.cue` sheet or SACD `.iso`
    /// image (`track.cue_path.is_some()`, `track.file_path.starts_with("sacd-iso://")`, or
    /// `track.start_secs > 0.0 || track.end_secs.is_some()`), single-track deletion MUST NEVER
    /// unlink the monolithic `.flac`/`.wav`/`.iso`, `.cue`, or album directory — EVEN WHEN
    /// `siblings.len() == 1` (the last remaining virtual track)!
    pub fn delete_track(
        &self,
        track_id: &str,
        delete_files: bool,
        audio: Option<&AudioEngineCoordinator>,
    ) -> AppResult<LibraryDeleteResult> {
        let (res, _, _) = self.delete_track_with_playback(track_id, delete_files, audio)?;
        Ok(res)
    }

    fn merge_delete_playback_plan(
        merged: &mut Option<DeletePlaybackPlan>,
        incoming: DeletePlaybackPlan,
    ) {
        match merged {
            None => *merged = Some(incoming),
            Some(acc) => {
                if incoming.was_active {
                    acc.was_active = true;
                    acc.was_playing |= incoming.was_playing;
                    acc.next_queue_index = incoming.next_queue_index;
                }
                if incoming.next_queue_rev.is_some() {
                    acc.next_queue_rev = incoming.next_queue_rev;
                }
                let mut seen: HashSet<String> = acc.removed_track_ids.iter().cloned().collect();
                for tid in incoming.removed_track_ids {
                    if seen.insert(tid.clone()) {
                        acc.removed_track_ids.push(tid);
                    }
                }
            }
        }
    }

    /// Batch delete multiple tracks and/or whole albums safely, fencing playback once BEFORE
    /// unlinking and completing playback transition once AFTER all disk unlinks & DB updates.
    pub fn delete_batch(
        &self,
        track_ids: &[String],
        album_ids: &[String],
        delete_files: bool,
        audio: Option<&AudioEngineCoordinator>,
    ) -> AppResult<BatchDeleteSummary> {
        let mut summary = BatchDeleteSummary::default();
        let mut seen_albums: HashSet<String> = HashSet::new();
        let mut removed_album_set: HashSet<String> = HashSet::new();
        let mut removed_track_set: HashSet<String> = HashSet::new();
        let mut tracks_removed_via_album: HashSet<String> = HashSet::new();
        let mut touched_album_ids: Vec<String> = Vec::new();
        let mut touched_album_set: HashSet<String> = HashSet::new();
        let mut seen_deleted_paths: HashSet<String> = HashSet::new();
        let mut seen_invalidated_covers: HashSet<String> = HashSet::new();

        // 1. Snapshot all valid target albums and individual tracks up-front.
        let mut planned_albums: Vec<(LocalAlbum, Vec<LocalTrack>)> = Vec::new();
        for raw_aid in album_ids {
            let aid = raw_aid.trim();
            if aid.is_empty() || !seen_albums.insert(aid.to_string()) {
                continue;
            }
            let Some(album) = self.db.get_local_album(aid)? else {
                continue;
            };
            let alb_tracks = self.db.get_album_tracks(aid)?;
            for t in &alb_tracks {
                tracks_removed_via_album.insert(t.id.clone());
            }
            planned_albums.push((album, alb_tracks));
        }

        let mut planned_track_ids: Vec<String> = Vec::new();
        let mut seen_tracks: HashSet<String> = HashSet::new();
        let mut track_ids_already_via_album: Vec<String> = Vec::new();
        for raw_tid in track_ids {
            let tid = raw_tid.trim();
            if tid.is_empty() || !seen_tracks.insert(tid.to_string()) {
                continue;
            }
            if tracks_removed_via_album.contains(tid) {
                track_ids_already_via_album.push(tid.to_string());
                continue;
            }
            if self.db.get_local_track(tid)?.is_some() {
                planned_track_ids.push(tid.to_string());
            }
        }

        // 2. Fence playback for ALL targets BEFORE unlinking any file on disk.
        let settings = self.db.get_settings().unwrap_or_default();
        let mut merged_plan: Option<DeletePlaybackPlan> = None;
        if let Some(aud) = audio {
            let all_folders = self.db.list_all_album_folders()?;
            for (album, alb_tracks) in &planned_albums {
                let other_album_folders: Vec<PathBuf> = all_folders
                    .iter()
                    .filter(|(id, _)| id != &album.id)
                    .map(|(_, folder)| PathBuf::from(folder))
                    .collect();
                let album_dir = Path::new(&album.folder_path);
                let top_shared_dir =
                    is_protected_directory(album_dir, &settings, &other_album_folders)
                        || is_top_level_shared_storage_dir(album_dir);
                let target_paths =
                    Self::collect_album_delete_target_paths(album, alb_tracks, top_shared_dir);
                let plan = aud.fence_and_prepare_delete(Some(&album.id), None, &target_paths, true);
                Self::merge_delete_playback_plan(&mut merged_plan, plan);
            }

            for tid in &planned_track_ids {
                if let Some(track) = self.db.get_local_track(tid)? {
                    let siblings = self.db.get_album_tracks(&track.album_id)?;
                    let phys_path = extract_physical_path_from_uri_or_path(&track.file_path);
                    let is_virtual_slice = is_virtual_cue_or_iso_track(&track);
                    let track_file_key = normalize_path_key(&phys_path);
                    let file_shared_by_siblings = siblings.iter().any(|s| {
                        s.id != track.id
                            && normalize_path_key(&extract_physical_path_from_uri_or_path(
                                &s.file_path,
                            )) == track_file_key
                    });
                    let target_paths = if !is_virtual_slice
                        && !file_shared_by_siblings
                        && !phys_path.as_os_str().is_empty()
                    {
                        vec![phys_path]
                    } else {
                        Vec::new()
                    };
                    let plan = aud.fence_and_prepare_delete(None, Some(tid), &target_paths, true);
                    Self::merge_delete_playback_plan(&mut merged_plan, plan);
                }
            }
        }

        // 3. Delete whole albums first so child tracks don't duplicate work.
        for (album, alb_tracks) in &planned_albums {
            let other_album_folders: Vec<PathBuf> = self
                .db
                .list_all_album_folders()?
                .into_iter()
                .filter(|(id, _)| id != &album.id)
                .map(|(_, folder)| PathBuf::from(folder))
                .collect();
            let res = self.delete_album_core(
                album,
                alb_tracks,
                delete_files,
                &settings,
                &other_album_folders,
            )?;
            summary.files_deleted = summary.files_deleted.saturating_add(res.files_deleted);
            summary.shared_cue_preserved |= res.shared_cue_preserved;
            for p in res.deleted_physical_paths {
                push_unique_string(
                    &mut summary.deleted_physical_paths,
                    &mut seen_deleted_paths,
                    p,
                );
            }
            for c in res.invalidated_cover_uris {
                push_unique_string(
                    &mut summary.invalidated_cover_uris,
                    &mut seen_invalidated_covers,
                    c,
                );
            }
            if removed_album_set.insert(album.id.clone()) {
                summary.removed_album_ids.push(album.id.clone());
            }
        }

        for tid in track_ids_already_via_album {
            if removed_track_set.insert(tid.clone()) {
                summary.removed_track_ids.push(tid);
            }
        }

        // 4. Delete individual tracks (preserving monolithic `.cue` / SACD `.iso` images).
        for tid in planned_track_ids {
            let Some(existing_track) = self.db.get_local_track(&tid)? else {
                continue;
            };
            let album_opt = self.db.get_local_album(&existing_track.album_id)?;
            let siblings = self.db.get_album_tracks(&existing_track.album_id)?;
            let parent_album_id = existing_track.album_id.clone();
            let res =
                self.delete_track_core(&existing_track, album_opt.as_ref(), &siblings, delete_files)?;
            summary.files_deleted = summary.files_deleted.saturating_add(res.files_deleted);
            summary.shared_cue_preserved |= res.shared_cue_preserved;
            for p in res.deleted_physical_paths {
                push_unique_string(
                    &mut summary.deleted_physical_paths,
                    &mut seen_deleted_paths,
                    p,
                );
            }
            for c in res.invalidated_cover_uris {
                push_unique_string(
                    &mut summary.invalidated_cover_uris,
                    &mut seen_invalidated_covers,
                    c,
                );
            }
            if removed_track_set.insert(tid.clone()) {
                summary.removed_track_ids.push(tid);
            }
            if res.album_removed {
                if removed_album_set.insert(parent_album_id.clone()) {
                    summary.removed_album_ids.push(parent_album_id);
                }
            } else if touched_album_set.insert(parent_album_id.clone()) {
                touched_album_ids.push(parent_album_id);
            }
        }

        for aid in touched_album_ids {
            if removed_album_set.contains(&aid) {
                continue;
            }
            if let Some(updated) = self.db.get_local_album(&aid)? {
                summary.updated_albums.push(updated);
            }
        }

        // 5. Complete playback transition ONCE AFTER all unlinks & DB updates.
        if let (Some(aud), Some(mut plan)) = (audio, merged_plan) {
            if plan.was_active {
                let remaining_len = aud.queue_len();
                plan.next_queue_index = if remaining_len == 0 {
                    None
                } else {
                    Some(plan.next_queue_index.unwrap_or(0).min(remaining_len - 1))
                };
            }
            let _ = aud.complete_delete_playback_transition(plan);
        }

        Ok(summary)
    }

    fn find_indexed_track_by_physical_path(&self, phys_path: &Path) -> Option<LocalTrack> {
        let target_key = normalize_path_key(phys_path);
        let target_lex_key = normalize_path_key_lexical(phys_path);
        if target_key.is_empty() && target_lex_key.is_empty() {
            return None;
        }

        let matches_target = |cand: &LocalTrack| -> bool {
            let cand_phys = extract_physical_path_from_uri_or_path(&cand.file_path);
            let cand_key = normalize_path_key(&cand_phys);
            let cand_lex = normalize_path_key_lexical(&cand_phys);
            (!target_key.is_empty() && cand_key == target_key)
                || (!target_lex_key.is_empty() && cand_lex == target_lex_key)
        };

        let phys_str = phys_path.to_string_lossy();
        if let Ok(candidates) = self.db.list_tracks_by_folder_prefix(&phys_str, 32) {
            if let Some(found) = candidates.into_iter().find(matches_target) {
                return Some(found);
            }
        }

        if let Some(parent) = phys_path.parent() {
            let parent_str = parent.to_string_lossy();
            if let Ok(candidates) = self.db.list_tracks_by_folder_prefix(&parent_str, 512) {
                if let Some(found) = candidates.into_iter().find(matches_target) {
                    return Some(found);
                }
            }
        }

        None
    }

    fn invalidate_adhoc_caches(
        &self,
        phys_path: &Path,
        waveform_cache_key_128: Option<&str>,
    ) {
        if let Some(parent_dir) = phys_path.parent() {
            let dir_lex = normalize_path_key_lexical(parent_dir);
            let mut dir_keys: Vec<String> = Vec::with_capacity(3);
            if !dir_lex.is_empty() {
                dir_keys.push(dir_lex.clone());
                dir_keys.push(format!("iso-dir|{dir_lex}"));
            }
            let raw_dir = parent_dir.to_string_lossy().into_owned();
            if !raw_dir.is_empty() && !dir_keys.iter().any(|k| k == &raw_dir) {
                dir_keys.push(raw_dir);
            }
            for key in dir_keys {
                if self.db.get_scan_dir_cache(&key).ok().flatten().is_some() {
                    let _ = self.db.put_scan_dir_cache(&ScanDirCacheRow {
                        dir_path: key,
                        dir_mtime_secs: -1,
                        dir_mtime_nanos: -1,
                        file_count: -1,
                        total_bytes: -1,
                        last_scan_generation: 0,
                        cached_sacd_json: None,
                    });
                }
            }
        }

        if let Some(wf_key) = waveform_cache_key_128 {
            if let Ok(Some(mut row)) = self.db.get_waveform_cache(wf_key) {
                row.bars_json = "[]".to_string();
                row.mtime_secs = -1;
                row.size_bytes = -1;
                row.updated_at = 1;
                let _ = self.db.put_waveform_cache(&row);
            }
        }
    }

    /// Permanently delete the currently playing local target (indexed SQLite track/album OR
    /// unindexed ad-hoc filesystem track played from `DualStorageScreen`), fencing open audio
    /// file handles BEFORE disk unlink and auto-advancing playback AFTER unlink & DB cleanup.
    pub fn delete_now_playing_target(
        &self,
        track_id: Option<&str>,
        file_path: Option<&str>,
        cue_path: Option<&str>,
        scope: &str,
        delete_files: bool,
        audio: &AudioEngineCoordinator,
    ) -> AppResult<NowPlayingDeleteResult> {
        let normalized_scope = match scope.trim() {
            s if s.eq_ignore_ascii_case("wholeAlbumImage")
                || s.eq_ignore_ascii_case("whole_album")
                || s.eq_ignore_ascii_case("wholeAlbum")
                || s.eq_ignore_ascii_case("album") =>
            {
                "wholeAlbumImage"
            }
            _ => "singleTrack",
        };

        let track_id_clean = track_id.map(str::trim).filter(|s| !s.is_empty());
        let file_path_clean = file_path.map(str::trim).filter(|s| !s.is_empty());
        let cue_path_clean = cue_path.map(str::trim).filter(|s| !s.is_empty());

        // Guard 1: Reject cloud streams, HTTP auditions, and staged cloud_stream cache files.
        if file_path_clean.is_some_and(is_cloud_or_audition_path)
            || cue_path_clean.is_some_and(is_cloud_or_audition_path)
        {
            return Err(AppError::InvalidInput(
                "CLOUD_OR_AUDITION_NOT_DELETABLE: 云端试听或在线流媒体曲目无法执行本地删除"
                    .to_string(),
            ));
        }

        // Guard 2: Resolve indexed SQLite track first (by `track_id`, else by normalized `file_path`).
        let mut resolved_track: Option<LocalTrack> = if let Some(tid) = track_id_clean {
            self.db.get_local_track(tid)?
        } else {
            None
        };

        if resolved_track.is_none() {
            if let Some(fp) = file_path_clean {
                if cue_path_clean.is_none() || normalized_scope == "wholeAlbumImage" {
                    let phys = extract_physical_path_from_uri_or_path(fp);
                    if !phys.as_os_str().is_empty() {
                        resolved_track = self.find_indexed_track_by_physical_path(&phys);
                    }
                }
            }
        }

        // Branch A: Indexed SQLite track / album deletion.
        if let Some(track) = resolved_track {
            if is_cloud_or_audition_path(&track.file_path) {
                return Err(AppError::InvalidInput(
                    "CLOUD_OR_AUDITION_NOT_DELETABLE: 云端试听或在线流媒体曲目无法执行本地删除"
                        .to_string(),
                ));
            }

            let siblings = self.db.get_album_tracks(&track.album_id)?;
            let phys_path = extract_physical_path_from_uri_or_path(&track.file_path);
            let track_file_key = normalize_path_key(&phys_path);
            let file_shared_by_siblings = siblings.iter().any(|s| {
                s.id != track.id
                    && normalize_path_key(&extract_physical_path_from_uri_or_path(&s.file_path))
                        == track_file_key
            });
            let is_virtual = is_virtual_cue_or_iso_track(&track) || file_shared_by_siblings;

            if normalized_scope == "singleTrack" && is_virtual {
                return Err(AppError::InvalidInput(
                    "VIRTUAL_IMAGE_REQUIRES_ALBUM_SCOPE: 当前为整轨母带镜像，无法物理单删单轨，请选择删除整张专辑镜像"
                        .to_string(),
                ));
            }

            if normalized_scope == "wholeAlbumImage" {
                let extra_tid = track_id_clean.filter(|&tid| tid != track.id);
                let album_track_ids: Vec<String> = siblings.iter().map(|t| t.id.clone()).collect();
                let (res, plan_removed_ids, advanced) = self.delete_album_with_playback(
                    &track.album_id,
                    extra_tid,
                    delete_files,
                    Some(audio),
                )?;

                let mut removed_track_ids: Vec<String> = Vec::new();
                let mut seen_tids: HashSet<String> = HashSet::new();
                for tid in plan_removed_ids.into_iter().chain(album_track_ids) {
                    push_unique_string(&mut removed_track_ids, &mut seen_tids, tid);
                }

                return Ok(NowPlayingDeleteResult {
                    scope: normalized_scope.to_string(),
                    removed_track_ids,
                    removed_album_ids: vec![track.album_id],
                    updated_album: None,
                    deleted_physical_paths: res.deleted_physical_paths,
                    invalidated_cover_uris: res.invalidated_cover_uris,
                    files_deleted: res.files_deleted,
                    folder_removed: res.folder_removed,
                    shared_cue_preserved: res.shared_cue_preserved,
                    advanced_to_track: advanced,
                });
            }

            // Standalone singleTrack indexed deletion.
            let (res, plan_removed_ids, advanced) =
                self.delete_track_with_playback(&track.id, delete_files, Some(audio))?;

            let mut removed_track_ids: Vec<String> = Vec::new();
            let mut seen_tids: HashSet<String> = HashSet::new();
            for tid in plan_removed_ids {
                push_unique_string(&mut removed_track_ids, &mut seen_tids, tid);
            }
            push_unique_string(&mut removed_track_ids, &mut seen_tids, track.id);
            if let Some(tid) = track_id_clean {
                push_unique_string(&mut removed_track_ids, &mut seen_tids, tid.to_string());
            }

            let removed_album_ids = if res.album_removed {
                vec![track.album_id]
            } else {
                Vec::new()
            };

            return Ok(NowPlayingDeleteResult {
                scope: normalized_scope.to_string(),
                removed_track_ids,
                removed_album_ids,
                updated_album: res.updated_album,
                deleted_physical_paths: res.deleted_physical_paths,
                invalidated_cover_uris: res.invalidated_cover_uris,
                files_deleted: res.files_deleted,
                folder_removed: res.folder_removed,
                shared_cue_preserved: res.shared_cue_preserved,
                advanced_to_track: advanced,
            });
        }

        // Branch B: Unindexed ad-hoc filesystem track (`adhoc-*` / `iso-exp-*` from `DualStorageScreen`).
        let raw_fp = file_path_clean.ok_or_else(|| {
            AppError::InvalidInput("缺少要删除的本地文件路径".to_string())
        })?;
        let phys_path = extract_physical_path_from_uri_or_path(raw_fp);
        if phys_path.as_os_str().is_empty() {
            return Err(AppError::InvalidInput("无效的本地文件路径".to_string()));
        }

        let settings = self.db.get_settings().unwrap_or_default();
        validate_adhoc_delete_path(&phys_path, &settings)?;

        let is_virtual_adhoc = cue_path_clean.is_some()
            || has_sacd_iso_uri_prefix(raw_fp)
            || phys_path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("iso") || e.eq_ignore_ascii_case("cue"));

        if normalized_scope == "singleTrack" && is_virtual_adhoc {
            return Err(AppError::InvalidInput(
                "VIRTUAL_IMAGE_REQUIRES_ALBUM_SCOPE: 当前为整轨镜像，无法物理单删单轨".to_string(),
            ));
        }

        let optional_cue_file: Option<PathBuf> = if normalized_scope == "wholeAlbumImage" {
            cue_path_clean.and_then(|c| {
                if c.starts_with(EMBEDDED_CUE_URI_PREFIX)
                    || has_sacd_iso_uri_prefix(c)
                    || parse_sacd_track_uri(Some(c)).is_some()
                {
                    return None;
                }
                let p = PathBuf::from(c);
                if p.is_file()
                    && normalize_path_key(&p) != normalize_path_key(&phys_path)
                    && validate_adhoc_delete_path(&p, &settings).is_ok()
                {
                    Some(p)
                } else {
                    None
                }
            })
        } else {
            None
        };

        let mut target_paths: Vec<PathBuf> = vec![phys_path.clone()];
        if let Some(ref cue_pb) = optional_cue_file {
            target_paths.push(cue_pb.clone());
        }

        // Capture 128-bar waveform cache key BEFORE unlinking so we can invalidate any cached row.
        let wf_id = crate::forensic::waveform::build_waveform_cache_key(
            &phys_path,
            cue_path_clean,
            None,
            None,
        );
        let wf_cache_key_128 = format!(
            "{}|{}|{}|{}|{}|{}|128",
            wf_id.file_path,
            wf_id.cue_path,
            wf_id.start_ms,
            wf_id.end_ms,
            wf_id.mtime_secs,
            wf_id.size_bytes
        );

        // Fence open playback handles BEFORE disk unlink.
        let plan = audio.fence_and_prepare_delete(None, track_id_clean, &target_paths, true);

        let mut files_deleted: u32 = 0;
        let mut folder_removed = false;
        let mut deleted_physical_paths: Vec<String> = Vec::new();
        let mut seen_deleted_paths: HashSet<String> = HashSet::new();
        let mut invalidated_cover_uris: Vec<String> = Vec::new();
        let mut seen_invalidated_covers: HashSet<String> = HashSet::new();

        push_unique_string(
            &mut invalidated_cover_uris,
            &mut seen_invalidated_covers,
            format_audio_cover_uri(&phys_path),
        );

        if delete_files {
            if remove_file_retry(&phys_path)? {
                files_deleted = files_deleted.saturating_add(1);
                push_unique_string(
                    &mut deleted_physical_paths,
                    &mut seen_deleted_paths,
                    phys_path.to_string_lossy().into_owned(),
                );
            }

            if let Some(ref cue_pb) = optional_cue_file {
                if remove_file_retry(cue_pb)? {
                    files_deleted = files_deleted.saturating_add(1);
                    push_unique_string(
                        &mut deleted_physical_paths,
                        &mut seen_deleted_paths,
                        cue_pb.to_string_lossy().into_owned(),
                    );
                }
            }

            if !other_audio_file_in_dir_shares_stem(&phys_path) {
                for lrc_path in find_matching_lrc_files(&phys_path) {
                    if let Ok(true) = remove_file_retry(&lrc_path) {
                        files_deleted = files_deleted.saturating_add(1);
                        push_unique_string(
                            &mut deleted_physical_paths,
                            &mut seen_deleted_paths,
                            lrc_path.to_string_lossy().into_owned(),
                        );
                    }
                }
            }

            // Clean empty parent directory ONLY if it was a leaf album/disc directory and not protected.
            if let Some(parent_dir) = phys_path.parent() {
                let other_album_folders: Vec<PathBuf> = self
                    .db
                    .list_all_album_folders()?
                    .into_iter()
                    .map(|(_, folder)| PathBuf::from(folder))
                    .collect();
                if parent_dir.is_dir()
                    && !is_protected_directory(parent_dir, &settings, &other_album_folders)
                    && !is_top_level_shared_storage_dir(parent_dir)
                    && !is_storage_mount_root(parent_dir)
                {
                    clean_os_junk_if_otherwise_empty(parent_dir);
                    if remove_empty_dir_retry(parent_dir) {
                        folder_removed = true;
                        if is_disc_subfolder(parent_dir) {
                            if let Some(grand_parent) = parent_dir.parent() {
                                if grand_parent.is_dir()
                                    && !is_protected_directory(
                                        grand_parent,
                                        &settings,
                                        &other_album_folders,
                                    )
                                    && !is_top_level_shared_storage_dir(grand_parent)
                                    && !is_storage_mount_root(grand_parent)
                                {
                                    clean_os_junk_if_otherwise_empty(grand_parent);
                                    let _ = remove_empty_dir_retry(grand_parent);
                                }
                            }
                        }
                    }
                }
            }
        }

        self.invalidate_adhoc_caches(&phys_path, Some(&wf_cache_key_128));

        let mut removed_track_ids: Vec<String> = Vec::new();
        let mut seen_tids: HashSet<String> = HashSet::new();
        for tid in &plan.removed_track_ids {
            push_unique_string(&mut removed_track_ids, &mut seen_tids, tid.clone());
        }
        if let Some(tid) = track_id_clean {
            push_unique_string(&mut removed_track_ids, &mut seen_tids, tid.to_string());
        }

        let advanced = audio.complete_delete_playback_transition(plan);

        Ok(NowPlayingDeleteResult {
            scope: normalized_scope.to_string(),
            removed_track_ids,
            removed_album_ids: Vec::new(),
            updated_album: None,
            deleted_physical_paths,
            invalidated_cover_uris,
            files_deleted,
            folder_removed,
            shared_cue_preserved: false,
            advanced_to_track: advanced,
        })
    }
}

// ============================================================================
// Helper Functions
// ============================================================================

fn default_covers_dir() -> PathBuf {
    Database::default_data_dir().join("covers")
}

fn sanitize_folder_name(raw: &str) -> String {
    let mut cleaned = String::with_capacity(raw.len().min(120));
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
    let truncated: String = trimmed.chars().take(120).collect();
    let final_str = truncated.trim().trim_end_matches(['.', ' ']);
    if final_str.is_empty() {
        "Album".to_string()
    } else {
        final_str.to_string()
    }
}

/// Pure lexical path key normalization (ZERO `fs::canonicalize` syscalls in hot scan loops!).
pub fn normalize_path_key_lexical(path: &Path) -> String {
    let s = path.to_string_lossy();
    let stripped = s.strip_prefix(r"\\?\").unwrap_or(&s);
    let mut normalized = stripped.replace('\\', "/");
    while normalized.contains("//") {
        normalized = normalized.replace("//", "/");
    }
    if normalized.len() > 1 && !(normalized.len() == 3 && normalized.ends_with(":/")) {
        while normalized.ends_with('/') && normalized.len() > 1 {
            normalized.pop();
        }
    }
    if cfg!(target_os = "windows") {
        normalized.to_ascii_lowercase()
    } else {
        normalized
    }
}

fn normalize_path_key(path: &Path) -> String {
    let canonical = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    normalize_path_key_lexical(&canonical)
}

pub fn is_audio_cover_uri(s: &str) -> bool {
    s.starts_with(AUDIO_COVER_URI_PREFIX)
}

/// Percent-encode a local audio file path into a lazy `audio-cover://<encoded_path>` URI
/// (UTF-8 RFC 3986 percent-encoding, directly compatible with Android `Uri.decode`).
pub fn format_audio_cover_uri(audio_path: &Path) -> String {
    use std::fmt::Write;
    let raw = audio_path.to_string_lossy();
    let mut encoded = String::with_capacity(AUDIO_COVER_URI_PREFIX.len() + raw.len() * 2);
    encoded.push_str(AUDIO_COVER_URI_PREFIX);
    for b in raw.as_bytes() {
        let is_unreserved = b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~');
        if is_unreserved {
            encoded.push(*b as char);
        } else {
            let _ = write!(&mut encoded, "%{b:02X}");
        }
    }
    encoded
}

/// Decode a lazy `audio-cover://<encoded_path>` URI back into a local filesystem path string.
pub fn decode_audio_cover_uri(uri: &str) -> Option<String> {
    let rest = uri.strip_prefix(AUDIO_COVER_URI_PREFIX)?;
    let bytes = rest.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_nibble(bytes[i + 1]), hex_nibble(bytes[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).ok()
}

#[inline]
fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn metadata_mtime_pair(md: &fs::Metadata) -> Option<(i64, i64)> {
    let dur = md.modified().ok()?.duration_since(UNIX_EPOCH).ok()?;
    Some((dur.as_secs() as i64, dur.subsec_nanos() as i64))
}

#[inline]
fn update_max_mtime(cur_secs: &mut i64, cur_nanos: &mut i64, secs: i64, nanos: i64) {
    if secs > *cur_secs || (secs == *cur_secs && nanos > *cur_nanos) {
        *cur_secs = secs;
        *cur_nanos = nanos;
    }
}

#[inline]
fn epoch_tagged_dir_nanos(raw_nanos: i64) -> i64 {
    raw_nanos ^ SCANNER_RULE_EPOCH_NANOS_XOR
}

fn is_storage_mount_root(candidate: &Path) -> bool {
    if candidate.parent().is_none() {
        return true;
    }
    let clean = clean_browse_path(&candidate.to_string_lossy());
    if clean.is_empty() || clean == "/" {
        return true;
    }
    let lower = clean.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "/storage"
            | "/storage/emulated"
            | "/storage/emulated/0"
            | "/storage/emulated/0/music"
            | "/sdcard"
            | "/sdcard/music"
    ) {
        return true;
    }
    if lower.starts_with("/storage/") {
        let segs = lower.split('/').filter(|s| !s.is_empty()).count();
        if segs <= 2 || (segs == 3 && lower.ends_with("/music")) {
            return true;
        }
    }
    false
}

fn make_iso_album_id(iso_path: &Path) -> String {
    format!(
        "iso_{}",
        stable_md5_id(&format!("iso|{}", normalize_path_key_lexical(iso_path)))
    )
}

fn find_iso_sibling_cover(iso_path: &Path) -> Option<PathBuf> {
    let parent = iso_path.parent()?;
    let stem = iso_path.file_stem()?.to_str()?;
    if stem.is_empty() {
        return None;
    }
    for ext in COVER_EXTENSIONS {
        let cand = parent.join(format!("{stem}.{ext}"));
        if is_valid_cover_image_file(&cand, MIN_COVER_IMAGE_BYTES) {
            return Some(cand);
        }
    }
    // Case-insensitive match fallback on Android/Linux for e.g. `Album.JPG`
    if let Ok(entries) = fs::read_dir(parent) {
        for entry in entries.flatten() {
            let p = entry.path();
            if !is_cover_image_ext(&p) || !is_valid_cover_image_file(&p, MIN_COVER_IMAGE_BYTES) {
                continue;
            }
            if p.file_stem()
                .and_then(|s| s.to_str())
                .is_some_and(|s| s.eq_ignore_ascii_case(stem))
            {
                return Some(p);
            }
        }
    }
    None
}

fn parse_stem_album_info(raw_stem: &str) -> (Option<String>, String) {
    let decoded = decode_html_entities_text(raw_stem);
    let trimmed = decoded.trim();
    let cleaned = strip_trailing_square_brackets(trimmed);
    let cleaned = if cleaned.is_empty() {
        trimmed.to_string()
    } else {
        cleaned
    };
    if let Some((left, right)) = cleaned.split_once(" - ") {
        let artist = left.trim();
        let title = right.trim();
        if !artist.is_empty() && !title.is_empty() {
            if FOLDER_PURE_DATE_RE.is_match(artist) {
                return (None, title.to_string());
            }
            if let Some(caps) = FOLDER_ARTIST_YEAR_RE.captures(artist) {
                if let Some(m) = caps.get(1) {
                    let a = m.as_str().trim().trim_end_matches(['.', '-', '_', ' ']);
                    if !a.is_empty() && !(a.eq_ignore_ascii_case("the") && !artist.contains('.')) {
                        return (Some(a.to_string()), title.to_string());
                    }
                }
            }
            return (Some(artist.to_string()), title.to_string());
        }
    }
    (None, cleaned)
}

fn normalize_artist_key_t2s(raw: &str) -> String {
    raw.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .map(traditional_to_simplified_char)
        .flat_map(char::to_lowercase)
        .collect()
}

fn pick_canonical_display(
    spellings: &HashMap<String, usize>,
    preferred_key: &str,
) -> Option<String> {
    spellings
        .iter()
        .max_by(|(a_str, a_cnt), (b_str, b_cnt)| {
            a_cnt
                .cmp(b_cnt)
                .then_with(|| {
                    let a_is_simp = a_str.to_lowercase() == preferred_key;
                    let b_is_simp = b_str.to_lowercase() == preferred_key;
                    a_is_simp.cmp(&b_is_simp)
                })
                .then_with(|| b_str.cmp(a_str))
        })
        .map(|(s, _)| s.clone())
}

static ARTIST_COLLAB_DELIM_RE: SafeRegex =
    SafeRegex::new(|| Regex::new(r"[&/、,;×＆／，；]").ok());
static ARTIST_COLLAB_WORD_RE: SafeRegex =
    SafeRegex::new(|| Regex::new(r"(?i)(?:featuring|feat\.?|ft\.?|with)").ok());

fn trim_unbalanced_edge_parens(raw: &str) -> &str {
    let mut s = raw.trim();
    loop {
        let before = s;
        let open_ascii = s.matches('(').count();
        let close_ascii = s.matches(')').count();
        if open_ascii > close_ascii && s.ends_with('(') {
            s = s[..s.len() - 1].trim_end();
        } else if close_ascii > open_ascii && s.ends_with(')') {
            s = s[..s.len() - 1].trim_end();
        } else if open_ascii > close_ascii && s.starts_with('(') {
            s = s[1..].trim_start();
        } else if close_ascii > open_ascii && s.starts_with(')') {
            s = s[1..].trim_start();
        }

        let open_cn = s.matches('（').count();
        let close_cn = s.matches('）').count();
        if open_cn > close_cn && s.ends_with('（') {
            s = s.trim_end_matches('（').trim_end();
        } else if close_cn > open_cn && s.ends_with('）') {
            s = s.trim_end_matches('）').trim_end();
        } else if open_cn > close_cn && s.starts_with('（') {
            s = s.trim_start_matches('（').trim_start();
        } else if close_cn > open_cn && s.starts_with('）') {
            s = s.trim_start_matches('）').trim_start();
        }

        if s == before {
            break;
        }
    }
    s
}

fn split_collaboration_artists(raw: &str) -> Vec<String> {
    let mut marked = String::with_capacity(raw.len() + 8);
    let mut last_end = 0usize;
    for m in ARTIST_COLLAB_WORD_RE.find_iter(raw) {
        let prev_is_ascii_alpha = raw[..m.start()]
            .chars()
            .next_back()
            .is_some_and(|c| c.is_ascii_alphabetic());
        let next_is_ascii_alpha = raw[m.end()..]
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic());
        if !prev_is_ascii_alpha && !next_is_ascii_alpha {
            marked.push_str(&raw[last_end..m.start()]);
            marked.push('\u{001F}');
            last_end = m.end();
        }
    }
    marked.push_str(&raw[last_end..]);

    let mut out = Vec::new();
    for chunk in marked.split('\u{001F}') {
        for part in ARTIST_COLLAB_DELIM_RE.split(chunk) {
            let cleaned = trim_unbalanced_edge_parens(part);
            if !cleaned.is_empty() && !cleaned.eq_ignore_ascii_case("unknown artist") {
                out.push(cleaned.to_string());
            }
        }
    }
    out
}

/// Resolve album artist preferring `ItemKey::AlbumArtist` (`TPE2`), then CUE/SACD disc performer,
/// then T2S-normalized >= 60% full track artist or >= 60% primary/lead collaboration artist,
/// then `dir_artist`, before falling back to `"Various Artists"` / `"Unknown Artist"`.
pub fn resolve_album_artist(
    album_artists: &[String],
    track_artists: &[String],
    cue_performer: Option<&str>,
    sacd_artist: Option<&str>,
    dir_artist: Option<&str>,
) -> String {
    fn most_frequent_non_unknown(values: &[String]) -> Option<String> {
        let mut counts: HashMap<String, (usize, HashMap<String, usize>)> = HashMap::new();
        for raw in values {
            let trimmed = raw.trim();
            if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("unknown artist") {
                continue;
            }
            let key = normalize_artist_key_t2s(trimmed);
            if key.is_empty() {
                continue;
            }
            let entry = counts.entry(key).or_insert_with(|| (0, HashMap::new()));
            entry.0 += 1;
            *entry.1.entry(trimmed.to_string()).or_insert(0) += 1;
        }
        counts
            .into_iter()
            .max_by(|(ka, (ca, _)), (kb, (cb, _))| ca.cmp(cb).then_with(|| kb.cmp(ka)))
            .and_then(|(k, (_, spellings))| pick_canonical_display(&spellings, &k))
    }

    if let Some(aa) = most_frequent_non_unknown(album_artists) {
        return aa;
    }
    if let Some(cp) = cue_performer
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("unknown artist"))
    {
        return cp.to_string();
    }
    if let Some(sa) = sacd_artist
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("unknown artist"))
    {
        return sa.to_string();
    }

    let valid_dir_artist = dir_artist
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("unknown artist"));

    let valid_tracks: Vec<&str> = track_artists
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("unknown artist"))
        .collect();

    let total_valid = valid_tracks.len();
    if total_valid == 0 {
        return valid_dir_artist.unwrap_or("Unknown Artist").to_string();
    }

    // Pass 1: T2S-normalized full artist >= 60% of valid tracks.
    let mut full_counts: HashMap<String, (usize, HashMap<String, usize>)> = HashMap::new();
    for &trimmed in &valid_tracks {
        let key = normalize_artist_key_t2s(trimmed);
        if key.is_empty() {
            continue;
        }
        let entry = full_counts.entry(key).or_insert_with(|| (0, HashMap::new()));
        entry.0 += 1;
        *entry.1.entry(trimmed.to_string()).or_insert(0) += 1;
    }

    if let Some((top_key, (top_count, top_spellings))) = full_counts
        .iter()
        .max_by(|(ka, (ca, _)), (kb, (cb, _))| ca.cmp(cb).then_with(|| kb.cmp(ka)))
    {
        if top_count * 100 >= total_valid * 60 {
            if let Some(display) = pick_canonical_display(top_spellings, top_key) {
                return display;
            }
        }
    }

    // Pass 2: Split collaborations and check for a single primary/lead artist on >= 60% of valid tracks.
    let mut collab_stats: HashMap<String, (usize, usize, HashMap<String, usize>)> = HashMap::new();
    for &trimmed in &valid_tracks {
        let parts = split_collaboration_artists(trimmed);
        let mut seen_on_track: HashSet<String> = HashSet::new();
        for (idx, part) in parts.into_iter().enumerate() {
            let key = normalize_artist_key_t2s(&part);
            if key.is_empty() {
                continue;
            }
            if seen_on_track.insert(key.clone()) {
                let entry = collab_stats
                    .entry(key)
                    .or_insert_with(|| (0, 0, HashMap::new()));
                entry.0 += 1;
                if idx == 0 {
                    entry.1 += 1;
                }
                *entry.2.entry(part).or_insert(0) += 1;
            }
        }
    }

    let qualifying: Vec<(&String, &(usize, usize, HashMap<String, usize>))> = collab_stats
        .iter()
        .filter(|(_, (cnt, _, _))| cnt * 100 >= total_valid * 60)
        .collect();

    let chosen_collab_key: Option<&String> = if qualifying.len() == 1 {
        Some(qualifying[0].0)
    } else if qualifying.len() > 1 {
        let lead_qualifying: Vec<&String> = qualifying
            .iter()
            .filter(|(_, (_, lead_cnt, _))| lead_cnt * 100 >= total_valid * 60)
            .map(|(k, _)| *k)
            .collect();
        if lead_qualifying.len() == 1 {
            Some(lead_qualifying[0])
        } else {
            None
        }
    } else {
        None
    };

    if let Some(key) = chosen_collab_key {
        if let Some((_, full_spellings)) = full_counts.get(key) {
            if let Some(display) = pick_canonical_display(full_spellings, key) {
                return display;
            }
        }
        if let Some((_, _, spellings)) = collab_stats.get(key) {
            if let Some(display) = pick_canonical_display(spellings, key) {
                return display;
            }
        }
    }

    // Pass 3: Check `dir_artist` before falling back to `"Various Artists"`.
    if let Some(da) = valid_dir_artist {
        return da.to_string();
    }
    if full_counts.len() > 2 {
        return "Various Artists".to_string();
    }
    if let Some((k, (_, spellings))) = full_counts
        .into_iter()
        .max_by(|(ka, (ca, _)), (kb, (cb, _))| ca.cmp(cb).then_with(|| kb.cmp(ka)))
    {
        if let Some(display) = pick_canonical_display(&spellings, &k) {
            return display;
        }
    }

    "Unknown Artist".to_string()
}

static DISC_NUMBER_EXTRACT_RE: SafeRegex = SafeRegex::new(|| {
    Regex::new(
        r"(?i)^[\[\(【（\{]?\s*(?:(?:cd|disc|disk|lp|dvd|bd|sacd|vol(?:ume)?\.?)\s*[-_.#]?\s*(\d{1,3})|碟\s*(\d{1,3})|第\s*(\d{1,3}|[一二两兩三四五六七八九十]+)\s*[碟盘辑]|side\s*[-_]?\s*([a-h]|\d+))(?:$|[^A-Za-z0-9])",
    )
    .ok()
});

fn parse_cn_numeral(s: &str) -> Option<u32> {
    let trimmed = s.trim();
    if let Ok(n) = trimmed.parse::<u32>() {
        return (n > 0 && n <= 99).then_some(n);
    }
    let digit = |c: char| -> Option<u32> {
        match c {
            '一' => Some(1),
            '二' | '两' | '兩' => Some(2),
            '三' => Some(3),
            '四' => Some(4),
            '五' => Some(5),
            '六' => Some(6),
            '七' => Some(7),
            '八' => Some(8),
            '九' => Some(9),
            _ => None,
        }
    };
    let chars: Vec<char> = trimmed.chars().collect();
    match chars.as_slice() {
        ['十'] => Some(10),
        [c] => digit(*c),
        ['十', b] => digit(*b).map(|d| 10 + d),
        [a, '十'] => digit(*a).map(|d| d * 10),
        [a, '十', b] => Some(digit(*a)? * 10 + digit(*b)?),
        _ => None,
    }
}

/// Extract the 1-based disc number from a multi-disc boxset subfolder name
/// (`CD1`..`CDN`, `CD 1`, `Disc 2`, `Disk 3`, `碟1`, `Vol.2`, `Side A` -> 1, `Side B` -> 2).
pub fn parse_disc_number_from_folder(dir: &Path) -> Option<u32> {
    let name = dir.file_name()?.to_str()?.trim();
    let caps = DISC_NUMBER_EXTRACT_RE.captures(name)?;
    if let Some(m) = caps.get(1).or_else(|| caps.get(2)) {
        return m.as_str().parse::<u32>().ok().filter(|&n| n > 0);
    }
    if let Some(m) = caps.get(3) {
        return parse_cn_numeral(m.as_str());
    }
    if let Some(m) = caps.get(4) {
        let s = m.as_str().to_ascii_uppercase();
        if let Ok(n) = s.parse::<u32>() {
            return (n > 0).then_some(n);
        }
        if s.len() == 1 {
            let b = s.as_bytes()[0];
            if (b'A'..=b'H').contains(&b) {
                return Some((b - b'A' + 1) as u32);
            }
        }
    }
    None
}

static RELEASE_YEAR_BRACKET_RE: SafeRegex = SafeRegex::new(|| {
    Regex::new(
        r"[\(\[【（\{]\s*((?:19|20)\d{2})(?:[.\-/](?:0?[1-9]|1[0-2])(?:[.\-/](?:0?[1-9]|[12]\d|3[01]))?)?\s*[\)\]】）\}]",
    )
    .ok()
});
static RELEASE_YEAR_MONTH_RE: SafeRegex = SafeRegex::new(|| {
    Regex::new(
        r"(?:^|[^0-9])((?:19|20)\d{2})[.\-/](?:0?[1-9]|1[0-2])(?:[.\-/](?:0?[1-9]|[12]\d|3[01]))?(?:$|[^0-9])",
    )
    .ok()
});
static RELEASE_YEAR_WORD_RE: SafeRegex =
    SafeRegex::new(|| Regex::new(r"(?:^|[^0-9])((?:19|20)\d{2})(?:$|[^0-9])").ok());

/// Extract a valid release year (`1900..=2099`) from tags, SACD disc info, CUE `REM DATE`, or folder name
/// (supporting `YYYY`, `(YYYY)`, `(YYYY.MM)`, and `YYYY.MM` / `YYYY-MM`).
pub fn extract_release_year(
    folder_name: &str,
    tag_year: Option<i32>,
    cue_date: Option<&str>,
    sacd_year: Option<u16>,
) -> Option<i32> {
    if let Some(y) = tag_year.filter(|&y| (1900..=2099).contains(&y)) {
        return Some(y);
    }
    if let Some(y) = sacd_year.map(i32::from).filter(|&y| (1900..=2099).contains(&y)) {
        return Some(y);
    }
    if let Some(d) = cue_date {
        if let Some(y) = RELEASE_YEAR_MONTH_RE
            .captures(d)
            .or_else(|| RELEASE_YEAR_WORD_RE.captures(d))
            .and_then(|c| c.get(1))
            .and_then(|m| m.as_str().parse::<i32>().ok())
            .filter(|&y| (1900..=2099).contains(&y))
        {
            return Some(y);
        }
    }
    if let Some(y) = RELEASE_YEAR_BRACKET_RE
        .captures(folder_name)
        .and_then(|c| c.get(1))
        .and_then(|m| m.as_str().parse::<i32>().ok())
        .filter(|&y| (1900..=2099).contains(&y))
    {
        return Some(y);
    }
    if let Some(y) = RELEASE_YEAR_MONTH_RE
        .captures(folder_name)
        .and_then(|c| c.get(1))
        .and_then(|m| m.as_str().parse::<i32>().ok())
        .filter(|&y| (1900..=2099).contains(&y))
    {
        return Some(y);
    }
    RELEASE_YEAR_WORD_RE
        .captures(folder_name)
        .and_then(|c| c.get(1))
        .and_then(|m| m.as_str().parse::<i32>().ok())
        .filter(|&y| (1900..=2099).contains(&y))
}

static WORK_KEY_BRACKET_RE: SafeRegex =
    SafeRegex::new(|| Regex::new(r"[\(\[【（\{][^\)\]】）\}]*[\)\]】）\}]").ok());
static WORK_KEY_EDITION_TOKENS_RE: SafeRegex = SafeRegex::new(|| {
    Regex::new(
        r"(?i)(?:^|[\s_\-]+)(?:flac|wav|aiff|dsd\d*|dsf|dff|alac|m4a|mp3|ogg|sacd|shm[\s_-]*sacd|shm[\s_-]*cd|uhqcd|hqcd|xrcd\d*|k2[\s_-]*hd|mqa|24k\s*gold|lp|hi[\s_-]*res|dxd|remaster(?:ed)?|deluxe|boxset|limited|first[\s_-]*press(?:ing)?|1st[\s_-]*press(?:ing)?|jp[\s_-]*(?:1st|first)[\s_-]*press(?:ing)?|\d+cd|(?:cd|disc|disk|dvd|lp|碟)\s*\d+|\d+bit|\d+(?:\.\d+)?khz|日首版|日本首版|首版|头版|日版|日本版|港版|台版|美版|欧版|母带版|复刻版?|典藏版?|黑胶|黑膠|现场|現場|精选|精選)+(?:$|[\s_\-]+)",
    )
    .ok()
});

fn normalize_work_key_part(raw: &str) -> String {
    let decoded = decode_html_entities_text(raw);
    let mut stripped_tokens = WORK_KEY_BRACKET_RE.replace_all(&decoded, " ").into_owned();
    for _ in 0..8 {
        let next = WORK_KEY_EDITION_TOKENS_RE
            .replace_all(&stripped_tokens, " ")
            .into_owned();
        if next == stripped_tokens {
            break;
        }
        stripped_tokens = next;
    }
    let mut out = String::with_capacity(stripped_tokens.len());
    for ch in stripped_tokens.chars() {
        let simp = traditional_to_simplified_char(ch);
        if simp.is_alphanumeric() {
            for lc in simp.to_lowercase() {
                out.push(lc);
            }
        }
    }
    out
}

fn normalize_work_token(raw: &str) -> String {
    let norm = normalize_work_key_part(raw);
    if !norm.is_empty() {
        return norm;
    }
    let decoded = decode_html_entities_text(raw);
    let mut out = String::with_capacity(decoded.len());
    for ch in decoded.chars() {
        let simp = traditional_to_simplified_char(ch);
        if simp.is_alphanumeric() {
            for lc in simp.to_lowercase() {
                out.push(lc);
            }
        }
    }
    out
}

/// Compute a normalized cross-edition work key linking multiple masterings
/// (e.g. `16/44.1 CD`, `24/96 Hi-Res`, `DSD64 SACD`, Traditional/Simplified titles) for A/B compare.
pub fn compute_work_key(artist: &str, title: &str) -> String {
    let norm_title = normalize_work_key_part(title);
    let raw_artist = artist.trim();
    let norm_artist = if raw_artist.eq_ignore_ascii_case("unknown artist")
        || raw_artist.eq_ignore_ascii_case("various artists")
    {
        String::new()
    } else {
        normalize_work_key_part(raw_artist)
    };
    if norm_artist.is_empty() {
        norm_title
    } else {
        format!("{norm_artist}::{norm_title}")
    }
}

/// Classify resolution tier for the SQLite v3 Dual-layer Spec Matrix filter.
pub fn classify_res_tier(
    format: &str,
    sample_rate: u32,
    bit_depth: u16,
    is_sacd_iso: bool,
    is_cue: bool,
) -> &'static str {
    let upper = format.trim().to_ascii_uppercase();
    if is_sacd_iso || upper.starts_with("SACD") {
        return "sacd_iso";
    }
    if upper.starts_with("DSD") || upper == "DSF" || upper == "DFF" {
        return if sample_rate >= 11_289_600 {
            "dsd256_plus"
        } else if sample_rate >= 5_644_800 {
            "dsd128"
        } else {
            "dsd64"
        };
    }
    if is_cue && sample_rate <= 48_000 && bit_depth <= 16 {
        return "cue";
    }
    if sample_rate >= 352_800 {
        "dxd"
    } else if sample_rate >= 176_400 {
        "ultra"
    } else if sample_rate >= 88_200 || bit_depth >= 24 {
        "hires"
    } else {
        "cd"
    }
}

/// Classify audio container for the SQLite v3 Dual-layer Spec Matrix filter.
pub fn classify_container(format: &str, file_path: &str) -> &'static str {
    let upper = format.trim().to_ascii_uppercase();
    let ext = Path::new(file_path)
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    if upper.contains("DST") {
        return "sacd_dst";
    }
    if upper.starts_with("DSD")
        || upper == "DSF"
        || upper == "DFF"
        || matches!(ext.as_str(), "dsf" | "dff" | "iso")
    {
        return "dsf_dff";
    }
    if upper == "FLAC" || ext == "flac" {
        return "flac";
    }
    if matches!(upper.as_str(), "WAV" | "AIFF" | "AIF")
        || matches!(ext.as_str(), "wav" | "aiff" | "aif")
    {
        return "wav_aiff";
    }
    if matches!(upper.as_str(), "ALAC" | "M4A") || matches!(ext.as_str(), "alac" | "m4a") {
        return "alac_m4a";
    }
    "lossy"
}

fn is_same_or_ancestor_key(ancestor: &str, descendant: &str) -> bool {
    if ancestor == "/" {
        return descendant.starts_with('/');
    }
    let a = ancestor.trim_end_matches('/');
    let d = descendant.trim_end_matches('/');
    if a.is_empty() || d.is_empty() {
        return false;
    }
    a == d || (d.len() > a.len() && d.starts_with(a) && d.as_bytes()[a.len()] == b'/')
}

/// Returns `true` if `candidate` MUST NEVER be removed via `remove_dir_all`.
pub fn is_protected_directory(
    candidate: &Path,
    settings: &AppSettings,
    other_album_folders: &[PathBuf],
) -> bool {
    let resolved = fs::canonicalize(candidate).unwrap_or_else(|_| candidate.to_path_buf());
    if candidate.parent().is_none() || resolved.parent().is_none() {
        return true;
    }

    let cand_key = normalize_path_key(candidate);
    if cand_key.is_empty() {
        return true;
    }

    // Protect Android Internal / MicroSD top-level roots (`/storage`, `/storage/emulated/0`, `/storage/<UUID>`, `/storage/.../Music`)
    if cand_key == "/storage"
        || cand_key == "/storage/emulated"
        || cand_key == "/storage/emulated/0"
        || cand_key == "/storage/emulated/0/Music"
        || cand_key == "/sdcard"
        || cand_key == "/sdcard/Music"
    {
        return true;
    }
    if cand_key.starts_with("/storage/") {
        let segs = cand_key.split('/').filter(|s| !s.is_empty()).count();
        if segs <= 2 {
            return true;
        }
        if segs == 3 && cand_key.ends_with("/Music") {
            return true;
        }
    }

    let depth = if cfg!(target_os = "windows") {
        cand_key.split('/').filter(|s| !s.is_empty()).count()
    } else {
        resolved.components().count()
    };
    if depth <= 2 {
        return true;
    }

    if !settings.default_download_dir.trim().is_empty() {
        let default_key = normalize_path_key(Path::new(settings.default_download_dir.trim()));
        if is_same_or_ancestor_key(&cand_key, &default_key) {
            return true;
        }
    }
    if let Some(pref) = settings
        .preferred_storage_root
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let pref_key = normalize_path_key(Path::new(pref));
        if is_same_or_ancestor_key(&cand_key, &pref_key) {
            return true;
        }
    }
    for extra in &settings.extra_library_dirs {
        let trimmed = extra.trim();
        if trimmed.is_empty() {
            continue;
        }
        let extra_key = normalize_path_key(Path::new(trimmed));
        if is_same_or_ancestor_key(&cand_key, &extra_key) {
            return true;
        }
    }
    for custom in &settings.dap_custom_roots {
        let trimmed = custom.trim();
        if trimmed.is_empty() {
            continue;
        }
        let custom_key = normalize_path_key(Path::new(trimmed));
        if is_same_or_ancestor_key(&cand_key, &custom_key) {
            return true;
        }
    }

    for other in other_album_folders {
        if other.as_os_str().is_empty() {
            continue;
        }
        let other_key = normalize_path_key(other);
        if is_same_or_ancestor_key(&cand_key, &other_key) {
            return true;
        }
    }

    false
}

const SACD_ISO_URI_PREFIX: &str = "sacd-iso://";

#[inline]
fn has_sacd_iso_uri_prefix(raw: &str) -> bool {
    let trimmed = raw.trim();
    trimmed
        .as_bytes()
        .get(..SACD_ISO_URI_PREFIX.len())
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(SACD_ISO_URI_PREFIX.as_bytes()))
}

fn strip_uri_fragment_and_query(s: &str, aggressive_uri: bool) -> &str {
    // Handle `.iso#...` / `.iso?...` first so ISO filenames containing `#` (e.g. `C# Minor.iso#track=1`)
    // preserve their full filename before the `.iso` extension.
    let lower = s.to_ascii_lowercase();
    if let Some(pos) = lower.rfind(".iso#").or_else(|| lower.rfind(".iso?")) {
        return &s[..pos + 4];
    }

    let Some(cut) = s.find(['#', '?']) else {
        return s;
    };

    if aggressive_uri {
        return &s[..cut];
    }

    let head = &s[..cut];
    let head_ext_is_media = Path::new(head)
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| {
            let e = ext.to_ascii_lowercase();
            e == "iso" || e == "cue" || SUPPORTED_AUDIO_EXTENSIONS.contains(&e.as_str())
        });
    if head_ext_is_media || (!head.is_empty() && Path::new(head).exists()) {
        head
    } else {
        s
    }
}

/// Safely normalize a stored `file_path` or URI (including `sacd-iso:///path/to/disc.iso#track=1`,
/// `sacd-iso://?path=/path/to/disc.iso#1`, `embedded-cue:///path/to/image.flac#track=2`, or
/// `?track=1` query suffixes) to its physical filesystem [`PathBuf`], preserving leading `/`
/// and keeping legitimate `#`/`?` characters in ordinary audio filenames intact.
pub fn extract_physical_path_from_uri_or_path(raw: &str) -> PathBuf {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return PathBuf::new();
    }

    if has_sacd_iso_uri_prefix(trimmed) {
        let mut rest = &trimmed[SACD_ISO_URI_PREFIX.len()..];
        if let Some(after_q) = rest.strip_prefix("?path=") {
            rest = after_q;
        }
        let stripped = strip_uri_fragment_and_query(rest, true);
        return PathBuf::from(stripped);
    }

    if trimmed
        .as_bytes()
        .get(..EMBEDDED_CUE_URI_PREFIX.len())
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(EMBEDDED_CUE_URI_PREFIX.as_bytes()))
    {
        let mut rest = &trimmed[EMBEDDED_CUE_URI_PREFIX.len()..];
        if let Some(after_q) = rest.strip_prefix("?path=") {
            rest = after_q;
        }
        let stripped = strip_uri_fragment_and_query(rest, true);
        return PathBuf::from(stripped);
    }

    let raw_path = Path::new(trimmed);
    if raw_path.exists() {
        return raw_path.to_path_buf();
    }

    PathBuf::from(strip_uri_fragment_and_query(trimmed, false))
}

/// If `raw_path` resides on an Android removable storage mount (`/storage/<vol>` where `<vol>`
/// is neither `"emulated"` nor `"self"`, or `/mnt/media_rw/<vol>`), return its canonical mount
/// root (e.g. `"/storage/external_sd"` or `"/storage/1234-5678"`).
fn extract_removable_storage_volume_root(raw_path: &str) -> Option<String> {
    let phys = extract_physical_path_from_uri_or_path(raw_path);
    let clean = clean_browse_path(&phys.to_string_lossy());
    if let Some(rest) = clean.strip_prefix("/storage/") {
        let vol = rest.split('/').next().unwrap_or_default();
        if !vol.is_empty()
            && !vol.eq_ignore_ascii_case("emulated")
            && !vol.eq_ignore_ascii_case("self")
        {
            return Some(format!("/storage/{vol}"));
        }
    }
    if let Some(rest) = clean.strip_prefix("/mnt/media_rw/") {
        let vol = rest.split('/').next().unwrap_or_default();
        if !vol.is_empty() {
            return Some(format!("/mnt/media_rw/{vol}"));
        }
    }
    None
}

#[inline]
fn is_under_offline_removable_volume(
    raw_path: &str,
    mounted_removable_roots: &HashSet<String>,
) -> bool {
    let Some(vol_root) = extract_removable_storage_volume_root(raw_path) else {
        return false;
    };
    !mounted_removable_roots.contains(&browse_path_key(&vol_root))
}

fn push_unique_string(out: &mut Vec<String>, seen: &mut HashSet<String>, value: String) {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return;
    }
    if seen.insert(trimmed.to_string()) {
        out.push(trimmed.to_string());
    }
}

fn is_cloud_or_audition_path(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    lower.starts_with("baidu://")
        || lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.starts_with("dap-pending://")
        || lower.contains("/cloud_stream/")
        || lower.contains("\\cloud_stream\\")
}

fn is_android_storage_file_key(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    if lower.starts_with("/storage/emulated/0/") {
        return lower.len() > "/storage/emulated/0/".len();
    }
    if lower.starts_with("/storage/") && !lower.starts_with("/storage/emulated") {
        let segs = lower.split('/').filter(|s| !s.is_empty()).count();
        return segs >= 3;
    }
    if lower.starts_with("/sdcard/") {
        return lower.len() > "/sdcard/".len();
    }
    false
}

fn is_strictly_inside_root(root_path: &Path, cand_resolved_key: &str, cand_lex_key: &str) -> bool {
    let root_resolved_key = normalize_path_key(root_path);
    if !root_resolved_key.is_empty()
        && cand_resolved_key != root_resolved_key
        && is_same_or_ancestor_key(&root_resolved_key, cand_resolved_key)
    {
        return true;
    }
    let root_lex_key = normalize_path_key_lexical(root_path);
    !root_lex_key.is_empty()
        && cand_lex_key != root_lex_key
        && is_same_or_ancestor_key(&root_lex_key, cand_lex_key)
}

fn validate_adhoc_delete_path(path: &Path, settings: &AppSettings) -> AppResult<()> {
    if path
        .components()
        .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err(AppError::SecurityViolation(format!(
            "拒绝包含路径穿越组件的路径: {}",
            path.display()
        )));
    }

    let lex_clean = clean_browse_path(&path.to_string_lossy());
    let lex_lower = lex_clean.to_ascii_lowercase();
    if lex_clean.is_empty()
        || lex_clean == "/"
        || path.parent().is_none()
        || matches!(
            lex_lower.as_str(),
            "/storage" | "/storage/emulated" | "/storage/emulated/0" | "/sdcard"
        )
    {
        return Err(AppError::SecurityViolation(format!(
            "禁止删除受保护根目录: {}",
            path.display()
        )));
    }

    let meta = fs::symlink_metadata(path).map_err(|_| {
        AppError::NotFound(format!("本地文件不存在: {}", path.display()))
    })?;
    if !meta.is_file() {
        return Err(AppError::InvalidInput(format!(
            "目标路径不是普通文件: {}",
            path.display()
        )));
    }

    let resolved = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let resolved_key = normalize_path_key_lexical(&resolved);
    let lex_key = normalize_path_key_lexical(path);

    let mut allowed = is_android_storage_file_key(&resolved_key);
    if !allowed && !settings.default_download_dir.trim().is_empty() {
        allowed = is_strictly_inside_root(
            Path::new(settings.default_download_dir.trim()),
            &resolved_key,
            &lex_key,
        );
    }
    if !allowed {
        if let Some(pref) = settings
            .preferred_storage_root
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            allowed = is_strictly_inside_root(Path::new(pref), &resolved_key, &lex_key);
        }
    }
    if !allowed {
        for extra in &settings.extra_library_dirs {
            let trimmed = extra.trim();
            if !trimmed.is_empty()
                && is_strictly_inside_root(Path::new(trimmed), &resolved_key, &lex_key)
            {
                allowed = true;
                break;
            }
        }
    }
    if !allowed {
        for custom in &settings.dap_custom_roots {
            let trimmed = custom.trim();
            if !trimmed.is_empty()
                && is_strictly_inside_root(Path::new(trimmed), &resolved_key, &lex_key)
            {
                allowed = true;
                break;
            }
        }
    }
    #[cfg(test)]
    if !allowed {
        let tmp_root = std::env::temp_dir();
        if !tmp_root.as_os_str().is_empty()
            && is_strictly_inside_root(&tmp_root, &resolved_key, &lex_key)
        {
            allowed = true;
        }
    }

    if !allowed {
        return Err(AppError::SecurityViolation(format!(
            "目标文件位于允许的本地媒体存储范围之外: {}",
            path.display()
        )));
    }

    Ok(())
}

fn find_matching_lrc_files(audio_path: &Path) -> Vec<PathBuf> {
    let Some(parent) = audio_path.parent() else {
        return Vec::new();
    };
    let Some(stem) = audio_path.file_stem().and_then(|s| s.to_str()) else {
        return Vec::new();
    };
    if stem.is_empty() || !parent.is_dir() {
        return Vec::new();
    }

    let exact = parent.join(format!("{stem}.lrc"));
    if exact.is_file() {
        return vec![exact];
    }

    let mut matches = Vec::new();
    if let Ok(entries) = fs::read_dir(parent) {
        for entry in entries.flatten() {
            let p = entry.path();
            if !p.is_file() {
                continue;
            }
            let is_lrc = p
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("lrc"));
            let same_stem = p
                .file_stem()
                .and_then(|s| s.to_str())
                .is_some_and(|s| s.eq_ignore_ascii_case(stem));
            if is_lrc && same_stem {
                matches.push(p);
            }
        }
    }
    matches
}

fn other_audio_file_in_dir_shares_stem(deleted_audio_path: &Path) -> bool {
    let Some(parent) = deleted_audio_path.parent() else {
        return false;
    };
    let Some(stem) = deleted_audio_path.file_stem().and_then(|s| s.to_str()) else {
        return false;
    };
    if stem.is_empty() || !parent.is_dir() {
        return false;
    }
    let deleted_key = normalize_path_key(deleted_audio_path);
    let Ok(entries) = fs::read_dir(parent) else {
        return false;
    };
    for entry in entries.flatten() {
        let p = entry.path();
        if !p.is_file() || !is_supported_audio_file(&p) {
            continue;
        }
        if normalize_path_key(&p) == deleted_key {
            continue;
        }
        if p.file_stem()
            .and_then(|s| s.to_str())
            .is_some_and(|s| s.eq_ignore_ascii_case(stem))
        {
            return true;
        }
    }
    false
}

/// Returns `true` when `track` is a virtual slice of a `.cue` sheet or SACD `.iso` disc image.
///
/// Single-track deletion MUST NEVER unlink the backing monolithic audio/ISO file, `.cue`, or folder.
pub fn is_virtual_cue_or_iso_track(track: &LocalTrack) -> bool {
    let phys = extract_physical_path_from_uri_or_path(&track.file_path);
    track
        .cue_path
        .as_deref()
        .is_some_and(|s| !s.trim().is_empty())
        || has_sacd_iso_uri_prefix(&track.file_path)
        || parse_sacd_track_uri(track.cue_path.as_deref()).is_some()
        || track.start_secs > 0.0
        || track.end_secs.is_some()
        || phys
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("iso"))
}

/// Returns `true` for top-level shared storage category directories (e.g. `/storage/external_sd/散曲合集`
/// where `segs <= 3`, `/storage/emulated/0/散曲合集` where `segs <= 4`, or `/sdcard/散曲合集`)
/// that frequently contain non-music PDFs or `.rar` backups alongside loose audio files.
fn is_top_level_shared_storage_dir(candidate: &Path) -> bool {
    let clean = clean_browse_path(&candidate.to_string_lossy());
    if clean.starts_with("/storage/emulated/0") {
        let segs = clean.split('/').filter(|s| !s.is_empty()).count();
        return segs <= 4;
    }
    if clean.starts_with("/storage/") {
        let segs = clean.split('/').filter(|s| !s.is_empty()).count();
        return segs <= 3;
    }
    if clean.starts_with("/sdcard") {
        let segs = clean.split('/').filter(|s| !s.is_empty()).count();
        return segs <= 2;
    }
    false
}

fn clear_readonly_file(path: &Path) {
    if let Ok(meta) = fs::metadata(path) {
        let mut perms = meta.permissions();
        if perms.readonly() {
            perms.set_readonly(false);
            let _ = fs::set_permissions(path, perms);
        }
    }
}

fn is_retryable_delete_error(err: &std::io::Error) -> bool {
    err.kind() == std::io::ErrorKind::PermissionDenied
        || matches!(err.raw_os_error(), Some(32) | Some(5))
}

fn remove_file_retry(path: &Path) -> AppResult<bool> {
    if fs::symlink_metadata(path).is_err() {
        return Ok(false);
    }
    const MAX_RETRIES: usize = 6;
    for attempt in 0..=MAX_RETRIES {
        match fs::remove_file(path) {
            Ok(()) => return Ok(true),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(err) if is_retryable_delete_error(&err) && attempt < MAX_RETRIES => {
                clear_readonly_file(path);
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(err) => {
                return Err(AppError::Io(format!(
                    "无法删除文件 {}: {}",
                    path.display(),
                    err
                )));
            }
        }
    }
    Ok(false)
}

/// Remove a directory strictly via `fs::remove_dir` (NEVER `remove_dir_all`), returning `true`
/// only if the directory was empty and removed, and `false` if non-empty or already absent.
fn remove_empty_dir_retry(dir: &Path) -> bool {
    if fs::symlink_metadata(dir).is_err() {
        return false;
    }
    const MAX_RETRIES: usize = 4;
    for attempt in 0..=MAX_RETRIES {
        match fs::remove_dir(dir) {
            Ok(()) => return true,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return false,
            Err(err) if is_retryable_delete_error(&err) && attempt < MAX_RETRIES => {
                clear_readonly_file(dir);
                std::thread::sleep(Duration::from_millis(40));
            }
            Err(_) => return false,
        }
    }
    false
}

/// If `dir` contains exclusively ignorable OS metadata junk files (`.DS_Store`, `Thumbs.db`,
/// `desktop.ini`, `._*`) and ZERO user files or subdirectories, unlink those junk files so
/// `fs::remove_dir` can cleanly remove the empty directory.
fn clean_os_junk_if_otherwise_empty(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut junk_files = Vec::new();
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_file() && is_ignorable_junk_file(&p) {
            junk_files.push(p);
        } else {
            return;
        }
    }
    for jf in junk_files {
        let _ = remove_file_retry(&jf);
    }
}

fn clean_browse_path(raw: &str) -> String {
    let replaced = raw.trim().replace('\\', "/");
    if replaced.is_empty() {
        return String::new();
    }
    let stripped = replaced.strip_prefix("//?/").unwrap_or(&replaced);
    let leading_slash = stripped.starts_with('/');
    let parts: Vec<&str> = stripped.split('/').filter(|s| !s.is_empty()).collect();
    if parts.is_empty() {
        return if leading_slash {
            "/".to_string()
        } else {
            String::new()
        };
    }
    if leading_slash {
        format!("/{}", parts.join("/"))
    } else {
        parts.join("/")
    }
}

fn browse_path_key(clean_path: &str) -> String {
    if cfg!(target_os = "windows") {
        clean_path.to_ascii_lowercase()
    } else {
        clean_path.to_string()
    }
}

fn join_browse_path(base: &str, seg: &str) -> String {
    if base.is_empty() {
        seg.to_string()
    } else if base == "/" {
        format!("/{seg}")
    } else {
        format!("{}/{seg}", base.trim_end_matches('/'))
    }
}

fn parent_browse_path(clean_path: &str) -> Option<String> {
    if clean_path.is_empty() || clean_path == "/" {
        return None;
    }
    if !clean_path.contains('/') {
        return None;
    }
    match clean_path.rfind('/') {
        Some(0) => Some("/".to_string()),
        Some(idx) => Some(clean_path[..idx].to_string()),
        None => None,
    }
}

fn relative_segments_after(ancestor: &str, descendant: &str) -> Vec<String> {
    let anc_segs: Vec<&str> = ancestor.split('/').filter(|s| !s.is_empty()).collect();
    let desc_segs: Vec<&str> = descendant.split('/').filter(|s| !s.is_empty()).collect();
    if desc_segs.len() <= anc_segs.len() {
        return Vec::new();
    }
    desc_segs[anc_segs.len()..]
        .iter()
        .map(|s| (*s).to_string())
        .collect()
}

fn first_mount_token(path_key: &str) -> String {
    path_key
        .split('/')
        .find(|s| !s.is_empty())
        .unwrap_or("root")
        .to_string()
}

fn longest_common_browse_dir(paths: &[String]) -> String {
    let Some(first) = paths.first() else {
        return String::new();
    };
    let leading_slash = first.starts_with('/');
    let mut common: Vec<&str> = first.split('/').filter(|s| !s.is_empty()).collect();
    for p in &paths[1..] {
        let segs: Vec<&str> = p.split('/').filter(|s| !s.is_empty()).collect();
        let mut matched = 0usize;
        while matched < common.len() && matched < segs.len() {
            let eq = if cfg!(target_os = "windows") {
                common[matched].eq_ignore_ascii_case(segs[matched])
            } else {
                common[matched] == segs[matched]
            };
            if !eq {
                break;
            }
            matched += 1;
        }
        common.truncate(matched);
        if common.is_empty() {
            break;
        }
    }
    if common.is_empty() {
        if leading_slash {
            "/".to_string()
        } else {
            String::new()
        }
    } else if leading_slash {
        format!("/{}", common.join("/"))
    } else {
        common.join("/")
    }
}

fn friendly_browse_volume_label(vol_seg: &str) -> String {
    let lower = vol_seg.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "external_sd" | "sdcard1" | "extsdcard" | "ext_sd" | "sdcard_ext" | "tfcard"
    ) {
        format!("TF 卡 ({vol_seg})")
    } else if matches!(lower.as_str(), "udisk" | "usbotg" | "usb_storage") {
        format!("USB 存储 ({vol_seg})")
    } else {
        format!("MicroSD ({vol_seg})")
    }
}

fn detect_explicit_volume_root(
    clean_path: &str,
    configured_roots: &[String],
) -> Option<(String, String)> {
    if clean_path == "/storage/emulated/0" || clean_path.starts_with("/storage/emulated/0/") {
        return Some(("/storage/emulated/0".to_string(), "内置存储".to_string()));
    }
    if clean_path == "/sdcard" || clean_path.starts_with("/sdcard/") {
        return Some(("/sdcard".to_string(), "内置存储".to_string()));
    }
    if let Some(rest) = clean_path.strip_prefix("/storage/") {
        let vol = rest.split('/').next().unwrap_or_default();
        if !vol.is_empty() && vol != "emulated" && vol != "self" {
            let root = format!("/storage/{vol}");
            return Some((root, friendly_browse_volume_label(vol)));
        }
    }

    let key = browse_path_key(clean_path);
    for cfg in configured_roots {
        let cfg_key = browse_path_key(cfg);
        if is_same_or_ancestor_key(&cfg_key, &key) {
            let label = cfg
                .rsplit('/')
                .find(|s| !s.is_empty())
                .unwrap_or(cfg.as_str())
                .to_string();
            return Some((cfg.clone(), label));
        }
    }
    None
}

fn resolve_album_volume_root(
    clean_path: &str,
    configured_roots: &[String],
    inferred_roots: &[String],
) -> (String, String) {
    if let Some(found) = detect_explicit_volume_root(clean_path, configured_roots) {
        return found;
    }
    let key = browse_path_key(clean_path);
    for inf in inferred_roots {
        let inf_key = browse_path_key(inf);
        if is_same_or_ancestor_key(&inf_key, &key) {
            let label = inf
                .rsplit('/')
                .find(|s| !s.is_empty())
                .unwrap_or(inf.as_str())
                .to_string();
            return (inf.clone(), label);
        }
    }
    let fallback = parent_browse_path(clean_path).unwrap_or_else(|| clean_path.to_string());
    let label = fallback
        .rsplit('/')
        .find(|s| !s.is_empty())
        .unwrap_or(fallback.as_str())
        .to_string();
    (fallback, label)
}

fn volume_sort_rank(vol_path: &str) -> u8 {
    if vol_path.starts_with("/storage/") && !vol_path.starts_with("/storage/emulated") {
        0 // Removable MicroSD / OTG first on DAPs
    } else if vol_path == "/storage/emulated/0" || vol_path == "/sdcard" {
        1
    } else {
        2
    }
}

fn dir_contains_supported_audio(dir: &Path) -> bool {
    WalkDir::new(dir)
        .follow_links(false)
        .into_iter()
        .filter_entry(|e| {
            e.depth() == 0
                || !e.file_type().is_dir()
                || !e
                    .file_name()
                    .to_str()
                    .map(is_junk_directory_name)
                    .unwrap_or(false)
        })
        .flatten()
        .any(|e| {
            e.file_type().is_file()
                && is_supported_audio_file(e.path())
                && !(may_have_appledouble_header(e.path(), None)
                    && has_appledouble_magic(e.path()))
        })
}

fn is_dir_empty(dir: &Path) -> bool {
    fs::read_dir(dir)
        .map(|mut it| it.next().is_none())
        .unwrap_or(false)
}

pub(crate) fn stable_md5_id(input: &str) -> String {
    let mut hasher = Md5::new();
    hasher.update(input.as_bytes());
    hex::encode(hasher.finalize())
}

fn file_mtime_secs(path: &Path) -> i64 {
    fs::metadata(path)
        .ok()
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn file_size_and_mtime(path: &Path) -> Option<(u64, i64)> {
    let meta = fs::metadata(path).ok()?;
    let size = meta.len();
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    Some((size, mtime))
}

fn write_file_atomic(dest: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let Some(parent) = dest.parent() else {
        return fs::write(dest, bytes);
    };
    let tmp_name = format!(".cover_tmp_{}", uuid::Uuid::new_v4().simple());
    let tmp_path = parent.join(tmp_name);
    if let Err(err) = fs::write(&tmp_path, bytes) {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }
    if dest.exists() {
        let _ = fs::remove_file(dest);
    }
    if let Err(err) = fs::rename(&tmp_path, dest) {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }
    Ok(())
}

fn rename_dir_retry(old_dir: &Path, new_dir: &Path) -> AppResult<()> {
    const MAX_RETRIES: usize = 5;
    for attempt in 0..=MAX_RETRIES {
        match fs::rename(old_dir, new_dir) {
            Ok(()) => return Ok(()),
            Err(err) if is_retryable_delete_error(&err) && attempt < MAX_RETRIES => {
                std::thread::sleep(Duration::from_millis(60));
            }
            Err(err) => {
                return Err(AppError::Io(format!(
                    "无法重命名专辑文件夹 {} -> {}: {}",
                    old_dir.display(),
                    new_dir.display(),
                    err
                )));
            }
        }
    }
    Ok(())
}

fn rebase_path_prefix(path_str: &str, old_dir: &Path, new_dir: &Path) -> String {
    let path = Path::new(path_str);
    if let Ok(rel) = path.strip_prefix(old_dir) {
        return new_dir.join(rel).to_string_lossy().into_owned();
    }
    let old_key = normalize_path_key(old_dir);
    let path_key = normalize_path_key(path);
    if is_same_or_ancestor_key(&old_key, &path_key) {
        if old_key == path_key {
            return new_dir.to_string_lossy().into_owned();
        }
        let norm_orig = path_str.replace('\\', "/");
        let norm_old = old_dir
            .to_string_lossy()
            .replace('\\', "/")
            .trim_end_matches('/')
            .to_string();
        if norm_orig.len() > norm_old.len() {
            let prefix_chars = norm_old.chars().count();
            let orig_prefix: String = norm_orig.chars().take(prefix_chars).collect();
            if orig_prefix.eq_ignore_ascii_case(&norm_old) {
                let tail: String = norm_orig.chars().skip(prefix_chars).collect();
                let rel_str = tail.trim_start_matches('/');
                if !rel_str.is_empty() {
                    let mut out = new_dir.to_path_buf();
                    for seg in rel_str.split('/').filter(|s| !s.is_empty()) {
                        out.push(seg);
                    }
                    return out.to_string_lossy().into_owned();
                }
            }
        }
    }
    path_str.to_string()
}

fn is_cover_image_ext(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| {
            let lower = e.to_ascii_lowercase();
            COVER_EXTENSIONS.contains(&lower.as_str())
        })
        .unwrap_or(false)
}

fn cover_subdir_rank(name: &str) -> Option<usize> {
    let norm: String = name
        .trim()
        .chars()
        .map(traditional_to_simplified_char)
        .collect();
    COVER_SUBDIR_NAMES
        .iter()
        .position(|cand| cand.eq_ignore_ascii_case(&norm))
}

/// Validate that `path` is a real image file (`>= min_bytes.max(512)` bytes) with a valid
/// JPEG, PNG, WebP, or BMP magic header (rejecting 0-byte, AppleDouble, and HTML files).
pub fn is_valid_cover_image_file(path: &Path, min_bytes: u64) -> bool {
    let Ok(md) = fs::metadata(path) else {
        return false;
    };
    if !md.is_file() || md.len() < min_bytes.max(MIN_COVER_IMAGE_BYTES) {
        return false;
    }
    let Ok(mut f) = File::open(path) else {
        return false;
    };
    let mut hdr = [0u8; 12];
    if f.read_exact(&mut hdr).is_err() {
        return false;
    }
    if hdr[0..4] == APPLEDOUBLE_MAGIC {
        return false;
    }
    // JPEG: FF D8 FF
    if hdr[0..3] == [0xFF, 0xD8, 0xFF] {
        return true;
    }
    // PNG: 89 50 4E 47 0D 0A 1A 0A
    if hdr[0..8] == [0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A] {
        return true;
    }
    // WEBP: RIFF....WEBP
    if &hdr[0..4] == b"RIFF" && &hdr[8..12] == b"WEBP" {
        return true;
    }
    // BMP: 42 4D
    if hdr[0..2] == [0x42, 0x4D] {
        return true;
    }
    false
}

fn find_priority_cover_in_list(files: &[PathBuf]) -> Option<PathBuf> {
    for stem in COVER_STEM_PRIORITY {
        for ext in COVER_EXTENSIONS {
            if let Some(found) = files.iter().find(|p| {
                let s_ok = p
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .map(|s| s.eq_ignore_ascii_case(stem))
                    .unwrap_or(false);
                let e_ok = p
                    .extension()
                    .and_then(|e| e.to_str())
                    .map(|e| e.eq_ignore_ascii_case(ext))
                    .unwrap_or(false);
                s_ok && e_ok && is_valid_cover_image_file(p, MIN_COVER_IMAGE_BYTES)
            }) {
                return Some(found.clone());
            }
        }
    }
    None
}

fn largest_valid_image(files: &[PathBuf], min_bytes: u64) -> Option<PathBuf> {
    let mut best: Option<(u64, PathBuf)> = None;
    for p in files {
        if !is_cover_image_ext(p) || !is_valid_cover_image_file(p, min_bytes) {
            continue;
        }
        let len = fs::metadata(p).map(|m| m.len()).unwrap_or(0);
        let replace = match &best {
            None => true,
            Some((best_len, best_path)) => len > *best_len || (len == *best_len && p < best_path),
        };
        if replace {
            best = Some((len, p.clone()));
        }
    }
    best.map(|(_, p)| p)
}

pub fn find_folder_cover(dir: &Path) -> Option<PathBuf> {
    let entries: Vec<PathBuf> = fs::read_dir(dir)
        .ok()?
        .filter_map(|e| e.ok().map(|ent| ent.path()))
        .collect();

    let mut root_files: Vec<PathBuf> = entries
        .iter()
        .filter(|p| {
            p.is_file()
                && !p
                    .file_name()
                    .and_then(|n| n.to_str())
                    .map(is_junk_filename)
                    .unwrap_or(false)
        })
        .cloned()
        .collect();
    root_files.sort();

    if let Some(found) = find_priority_cover_in_list(&root_files) {
        return Some(found);
    }

    let mut artwork_subdirs: Vec<(usize, PathBuf)> = entries
        .iter()
        .filter(|p| p.is_dir())
        .filter_map(|p| {
            let name = p.file_name()?.to_str()?;
            let rank = cover_subdir_rank(name)?;
            Some((rank, p.clone()))
        })
        .collect();
    artwork_subdirs.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));

    for (_, sub) in artwork_subdirs {
        let mut sub_files: Vec<PathBuf> = WalkDir::new(&sub)
            .min_depth(1)
            .max_depth(2)
            .follow_links(false)
            .into_iter()
            .flatten()
            .filter(|e| {
                e.file_type().is_file()
                    && !e
                        .file_name()
                        .to_str()
                        .map(is_junk_filename)
                        .unwrap_or(false)
                    && is_cover_image_ext(e.path())
            })
            .map(|e| e.into_path())
            .collect();
        sub_files.sort();

        if let Some(found) = find_priority_cover_in_list(&sub_files) {
            return Some(found);
        }
        if let Some(largest) = largest_valid_image(&sub_files, MIN_FALLBACK_IMAGE_BYTES) {
            return Some(largest);
        }
    }

    // Exclude per-track sidecar images (`<track_stem>.jpg`) when 2+ audio/cue/iso files share `dir`
    // so Track B's sidecar artwork is never promoted to a folder-wide album cover for Track A!
    let media_stems: HashSet<String> = root_files
        .iter()
        .filter(|p| {
            is_supported_audio_file(p)
                || is_cue_file(p)
                || p.extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| e.eq_ignore_ascii_case("iso"))
        })
        .filter_map(|p| p.file_stem().and_then(|s| s.to_str()))
        .map(|s| s.trim().to_lowercase())
        .filter(|s| !s.is_empty())
        .collect();

    if media_stems.len() >= 2 {
        let dir_stem_lower = dir
            .file_name()
            .and_then(|n| n.to_str())
            .map(|s| s.trim().to_lowercase())
            .unwrap_or_default();
        let non_track_images: Vec<PathBuf> = root_files
            .into_iter()
            .filter(|p| {
                let stem_lower = p
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .map(|s| s.trim().to_lowercase())
                    .unwrap_or_default();
                stem_lower == dir_stem_lower || !media_stems.contains(&stem_lower)
            })
            .collect();
        largest_valid_image(&non_track_images, MIN_FALLBACK_IMAGE_BYTES)
    } else {
        largest_valid_image(&root_files, MIN_FALLBACK_IMAGE_BYTES)
    }
}

fn folder_has_priority_album_cover(dir: &Path) -> bool {
    let Ok(rd) = fs::read_dir(dir) else {
        return false;
    };
    let mut root_files = Vec::new();
    for entry in rd.flatten() {
        let p = entry.path();
        if p.is_file() {
            root_files.push(p);
        } else if p.is_dir()
            && p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|name| cover_subdir_rank(name).is_some())
        {
            return true;
        }
    }
    find_priority_cover_in_list(&root_files).is_some()
}

/// Match a per-track sidecar cover file (`<audio_stem>.{jpg,jpeg,png,webp,bmp}`) strictly matching
/// `audio_path`'s stem (ignoring generic folder-wide stems like `cover`, `folder`, `front`).
pub fn find_stem_sidecar_cover_file(audio_path: &Path) -> Option<PathBuf> {
    let parent = audio_path.parent()?;
    let stem = audio_path.file_stem()?.to_str()?.trim();
    if stem.is_empty()
        || COVER_STEM_PRIORITY
            .iter()
            .any(|c| c.eq_ignore_ascii_case(stem))
        || stem.eq_ignore_ascii_case("back")
    {
        return None;
    }
    find_named_cover_in_dir(parent, stem)
}

fn find_named_cover_in_dir(dir: &Path, stem: &str) -> Option<PathBuf> {
    let trimmed = stem.trim();
    if trimmed.is_empty() {
        return None;
    }
    for ext in COVER_EXTENSIONS {
        let cand = dir.join(format!("{trimmed}.{ext}"));
        if is_valid_cover_image_file(&cand, MIN_COVER_IMAGE_BYTES) {
            return Some(cand);
        }
    }
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            let p = entry.path();
            if !is_cover_image_ext(&p) || !is_valid_cover_image_file(&p, MIN_COVER_IMAGE_BYTES) {
                continue;
            }
            if p.file_stem()
                .and_then(|s| s.to_str())
                .is_some_and(|s| s.trim().eq_ignore_ascii_case(trimmed))
            {
                return Some(p);
            }
        }
    }
    None
}

fn clean_standalone_album_tag(raw: Option<&str>) -> (Option<String>, Option<u32>, Option<String>) {
    let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return (None, None, None);
    };
    let lower_t2s: String = s
        .chars()
        .map(traditional_to_simplified_char)
        .flat_map(char::to_lowercase)
        .collect();
    if matches!(
        lower_t2s.trim(),
        "unknown album"
            | "unknown"
            | "未知专辑"
            | "未知"
            | "单曲"
            | "散曲"
            | "散曲合集"
            | "单曲合集"
            | "single"
            | "singles"
            | "无专辑"
    ) {
        return (None, None, None);
    }
    let (stripped, disc_opt) = strip_disc_suffix(s);
    let clean = if disc_opt.is_some() && !stripped.trim().is_empty() {
        stripped
    } else {
        s.to_string()
    };
    let norm = normalize_work_token(&clean);
    if norm.is_empty() {
        (None, None, None)
    } else {
        (Some(clean), disc_opt, Some(norm))
    }
}

fn is_generic_compilation_album_title(title: &str) -> bool {
    let norm: String = title
        .trim()
        .chars()
        .map(traditional_to_simplified_char)
        .flat_map(char::to_lowercase)
        .collect();
    matches!(
        norm.as_str(),
        "greatest hits"
            | "best"
            | "best of"
            | "the best"
            | "collection"
            | "anthology"
            | "精选"
            | "精选集"
            | "精选辑"
            | "新歌+精选"
            | "同名专辑"
            | "合集"
            | "选集"
            | "试音碟"
    )
}

fn split_untagged_artist_title(stem: &str) -> Option<(String, String)> {
    let (left_raw, right_raw) = stem.split_once(" - ")?;
    let left = left_raw.trim();
    let right = right_raw.trim();
    if left.is_empty()
        || right.is_empty()
        || left.chars().all(|c| c.is_ascii_digit())
        || FOLDER_PURE_DATE_RE.is_match(left)
    {
        return None;
    }
    Some((left.to_string(), right.to_string()))
}

static DISC_SUBFOLDER_RE: SafeRegex = SafeRegex::new(|| {
    Regex::new(
        r"(?i)^[\[\(【（\{]?\s*(?:(?:(?:cd|disc|disk|lp|dvd|bd|sacd)\s*[-_.#]?\s*\d+|vol(?:ume)?\.?\s*[-_#]?\s*\d+|碟\s*\d+|第\s*[0-9一二两兩三四五六七八九十]+\s*[碟盘辑]|side\s*[-_]?\s*(?:[a-h]|\d+))(?:$|[^A-Za-z0-9])|(?:cd|disc|disk|sacd)\s*[\]\)】）\}]?$)",
    )
    .ok()
});

pub fn is_disc_subfolder(dir: &Path) -> bool {
    let Some(name) = dir.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    let trimmed = name.trim();
    !trimmed.is_empty() && DISC_SUBFOLDER_RE.is_match(trimmed)
}

static STRIP_DISC_EXACT_LATIN_99_RE: SafeRegex = SafeRegex::new(|| {
    Regex::new(r"(?i)^(?:cd|disc|disk)\s*[-_.#]?\s*0?([1-9]\d?)(?:\s*(?:of|/)\s*\d{1,2})?$").ok()
});
static STRIP_DISC_EXACT_LATIN_9_RE: SafeRegex = SafeRegex::new(|| {
    Regex::new(r"(?i)^(?:dvd|lp|part|pt\.?)\s*[-_.#]?\s*0?([1-9])(?:\s*(?:of|/)\s*\d{1,2})?$").ok()
});
static STRIP_DISC_EXACT_CJK_DIE_RE: SafeRegex =
    SafeRegex::new(|| Regex::new(r"^碟\s*[-_.#]?\s*0?([1-9]\d?)$").ok());
static STRIP_DISC_EXACT_CJK_DI_RE: SafeRegex = SafeRegex::new(|| {
    Regex::new(r"^第\s*([0-9]{1,2}|[一二两兩三四五六七八九十]+)\s*[碟盘辑张張盤輯]$").ok()
});
static STRIP_DISC_EXACT_CJK_PIAN_BRACKETED_RE: SafeRegex =
    SafeRegex::new(|| Regex::new(r"^([上中下])(?:篇|册|卷|集|碟)?$").ok());

static STRIP_DISC_TAIL_LATIN_99_RE: SafeRegex = SafeRegex::new(|| {
    Regex::new(r"(?i)(?:cd|disc|disk)\s*[-_.#]?\s*0?([1-9]\d?)(?:\s*(?:of|/)\s*\d{1,2})?$").ok()
});
static STRIP_DISC_TAIL_LATIN_9_RE: SafeRegex = SafeRegex::new(|| {
    Regex::new(r"(?i)(?:dvd|lp|part|pt\.?)\s*[-_.#]?\s*0?([1-9])(?:\s*(?:of|/)\s*\d{1,2})?$").ok()
});
static STRIP_DISC_TAIL_CJK_DIE_RE: SafeRegex =
    SafeRegex::new(|| Regex::new(r"碟\s*[-_.#]?\s*0?([1-9]\d?)$").ok());
static STRIP_DISC_TAIL_CJK_DI_RE: SafeRegex = SafeRegex::new(|| {
    Regex::new(r"第\s*([0-9]{1,2}|[一二两兩三四五六七八九十]+)\s*[碟盘辑张張盤輯]$").ok()
});
static STRIP_DISC_TAIL_CJK_PIAN_RE: SafeRegex =
    SafeRegex::new(|| Regex::new(r"([上中下])篇$").ok());

static STRIP_DISC_TRAILING_BRACKET_RE: SafeRegex = SafeRegex::new(|| {
    Regex::new(r"(\([^()]*\)|\[[^\[\]]*\]|【[^【】]*】|（[^（）]*）|\{[^{}]*\})$").ok()
});
static STRIP_DISC_RANGE_PREFIX_RE: SafeRegex = SafeRegex::new(|| {
    Regex::new(
        r"(?i)(?:(?:cd|disc|disk|dvd|lp|part|pt\.?)\s*[-_.#]?\s*\d{1,2}|碟\s*\d{1,2}|第\s*(?:[0-9]{1,2}|[一二两兩三四五六七八九十]+)\s*[碟盘辑张張盤輯])\s*[-~+&–—到至]\s*$",
    )
    .ok()
});
static TRAILING_ONE_SQUARE_TAG_RE: SafeRegex =
    SafeRegex::new(|| Regex::new(r"\s*(?:\[[^\[\]]*\]|【[^【】]*】)$").ok());
static TRAILING_ONE_PAREN_TAG_RE: SafeRegex =
    SafeRegex::new(|| Regex::new(r"\s*(?:\(([^()]*)\)|（([^（）]*)）)$").ok());
static FORMAT_TAG_HINT_RE: SafeRegex = SafeRegex::new(|| {
    Regex::new(
        r"(?i)(?:wav|flac|cue|ape|dsd\d*|dsf|dff|sacd|mqa|alac|aiff|mp3|hi[\s_-]*res|lossless|\d{2}\s*[-/]\s*(?:44(?:\.1)?|48|88(?:\.2)?|96|176(?:\.4)?|192|352(?:\.8)?|384)|\d+bit|\d+(?:\.\d+)?khz|无损|無損|整轨|整軌|分轨|分軌|抓轨|抓軌|母带|母帶)",
    )
    .ok()
});
static TRAILING_BARE_FORMAT_TOKEN_RE: SafeRegex = SafeRegex::new(|| {
    Regex::new(
        r"(?i)[\s\-_+]+(?:wav\+cue|flac\+cue|ape\+cue|wav|flac|aiff|alac|ape|mp3|dsd\d*|dsf|dff|sacd|mqa|hi[\s_-]*res|lossless|24bit|16bit|\d{2}-\d{2,3}|无损|無損|整轨|整軌|分轨|分軌)$",
    )
    .ok()
});

fn parse_exact_bracketed_disc_marker(inner: &str) -> Option<u32> {
    let trimmed = inner.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(caps) = STRIP_DISC_EXACT_LATIN_99_RE.captures(trimmed) {
        return caps
            .get(1)
            .and_then(|m| m.as_str().parse::<u32>().ok())
            .filter(|&n| (1..=99).contains(&n));
    }
    if let Some(caps) = STRIP_DISC_EXACT_LATIN_9_RE.captures(trimmed) {
        return caps
            .get(1)
            .and_then(|m| m.as_str().parse::<u32>().ok())
            .filter(|&n| (1..=9).contains(&n));
    }
    if let Some(caps) = STRIP_DISC_EXACT_CJK_DIE_RE.captures(trimmed) {
        return caps
            .get(1)
            .and_then(|m| m.as_str().parse::<u32>().ok())
            .filter(|&n| (1..=99).contains(&n));
    }
    if let Some(caps) = STRIP_DISC_EXACT_CJK_DI_RE.captures(trimmed) {
        return caps
            .get(1)
            .and_then(|m| parse_cn_numeral(m.as_str()))
            .filter(|&n| (1..=99).contains(&n));
    }
    if let Some(caps) = STRIP_DISC_EXACT_CJK_PIAN_BRACKETED_RE.captures(trimmed) {
        return match caps.get(1).map(|m| m.as_str()) {
            Some("上") => Some(1),
            Some("中") => Some(2),
            Some("下") => Some(3),
            _ => None,
        };
    }
    None
}

fn trim_disc_prefix_separators(prefix: &str) -> String {
    let mut s = prefix.trim_end();
    let had_adjacent_dot = prefix.ends_with('.');
    loop {
        let before = s;
        s = s.trim_end_matches(|c: char| {
            c.is_whitespace() || matches!(c, '-' | '_' | '–' | '—' | '·' | ':' | '：' | ',' | '/')
        });
        if had_adjacent_dot && s.ends_with('.') && !s.ends_with("..") {
            let without_dot = &s[..s.len() - 1];
            let mut rev_chars = without_dot.chars().rev();
            let _last = rev_chars.next();
            let looks_like_acronym = rev_chars.next() == Some('.');
            if !looks_like_acronym {
                s = without_dot;
            }
        }
        if s == before {
            break;
        }
    }
    s.trim().to_string()
}

fn try_match_unbracketed_disc_tail(work: &str) -> Option<(String, u32)> {
    // 1. Latin CD1..CD99 / Disc 1..99 / Disk 1..99
    if let Some(caps) = STRIP_DISC_TAIL_LATIN_99_RE.captures(work) {
        let full = caps.get(0)?;
        let prefix = &work[..full.start()];
        let prev_is_alnum = prefix
            .chars()
            .next_back()
            .is_some_and(|c| c.is_ascii_alphanumeric());
        if !prev_is_alnum && !STRIP_DISC_RANGE_PREFIX_RE.is_match(prefix) {
            if let Some(n) = caps
                .get(1)
                .and_then(|m| m.as_str().parse::<u32>().ok())
                .filter(|&n| (1..=99).contains(&n))
            {
                return Some((trim_disc_prefix_separators(prefix), n));
            }
        }
    }

    // 2. Latin DVD1..9 / LP1..9 / Part 1..9 / Pt.1..9
    if let Some(caps) = STRIP_DISC_TAIL_LATIN_9_RE.captures(work) {
        let full = caps.get(0)?;
        let prefix = &work[..full.start()];
        let prev_is_alnum = prefix
            .chars()
            .next_back()
            .is_some_and(|c| c.is_ascii_alphanumeric());
        if !prev_is_alnum && !STRIP_DISC_RANGE_PREFIX_RE.is_match(prefix) {
            if let Some(n) = caps
                .get(1)
                .and_then(|m| m.as_str().parse::<u32>().ok())
                .filter(|&n| (1..=9).contains(&n))
            {
                return Some((trim_disc_prefix_separators(prefix), n));
            }
        }
    }

    // 3. CJK 第1碟 / 第一碟
    if let Some(caps) = STRIP_DISC_TAIL_CJK_DI_RE.captures(work) {
        let full = caps.get(0)?;
        let prefix = &work[..full.start()];
        if !STRIP_DISC_RANGE_PREFIX_RE.is_match(prefix) {
            if let Some(n) = caps
                .get(1)
                .and_then(|m| parse_cn_numeral(m.as_str()))
                .filter(|&n| (1..=99).contains(&n))
            {
                return Some((trim_disc_prefix_separators(prefix), n));
            }
        }
    }

    // 4. CJK 碟1..99
    if let Some(caps) = STRIP_DISC_TAIL_CJK_DIE_RE.captures(work) {
        let full = caps.get(0)?;
        let prefix = &work[..full.start()];
        if !STRIP_DISC_RANGE_PREFIX_RE.is_match(prefix) {
            if let Some(n) = caps
                .get(1)
                .and_then(|m| m.as_str().parse::<u32>().ok())
                .filter(|&n| (1..=99).contains(&n))
            {
                return Some((trim_disc_prefix_separators(prefix), n));
            }
        }
    }

    // 5. CJK 上篇 / 中篇 / 下篇
    if let Some(caps) = STRIP_DISC_TAIL_CJK_PIAN_RE.captures(work) {
        let full = caps.get(0)?;
        let prefix = &work[..full.start()];
        if !STRIP_DISC_RANGE_PREFIX_RE.is_match(prefix) {
            let n = match caps.get(1).map(|m| m.as_str()) {
                Some("上") => Some(1),
                Some("中") => Some(2),
                Some("下") => Some(3),
                _ => None,
            };
            if let Some(d) = n {
                return Some((trim_disc_prefix_separators(prefix), d));
            }
        }
    }

    None
}

/// Strip trailing or bracketed multi-disc markers (`CD1..CD99`, `(CD 1)`, `[CD1]`, `【CD1】`,
/// `Disc 1..99`, `Disk 1..99`, `DVD1..9`, `LP1..9`, `碟1..99`, `第1碟/第一碟`, `Part 1..9`,
/// `Pt.1..9`, `上篇/中篇/下篇`, `(上)/(中)/(下)`), peeling trailing format/tag blocks like
/// `【Wyman】【WAV+CUE】` / `[WAV+CUE]` / `[24-96]` first, while guarding against false
/// positives (`U2`, `MP3`, `DSD64..512`, `ABBA`, `24-96`, `3CD`, `CD1-CD2`).
pub fn strip_disc_suffix(raw: &str) -> (String, Option<u32>) {
    let decoded = decode_html_entities_text(raw);
    let trimmed = decoded.trim();
    if trimmed.is_empty() {
        return (String::new(), None);
    }

    let mut work = trimmed;
    for _ in 0..8 {
        // Step A: Trailing balanced bracket pair containing a disc marker (e.g. `(CD 1)`, `[CD1]`, `【CD1】`, `(上)`).
        if let Some(m) = STRIP_DISC_TRAILING_BRACKET_RE.find(work) {
            let bracketed = m.as_str();
            let mut chars = bracketed.chars();
            let first_len = chars.next().map(char::len_utf8).unwrap_or(0);
            let last_len = chars.next_back().map(char::len_utf8).unwrap_or(0);
            if bracketed.len() >= first_len + last_len {
                let inner = &bracketed[first_len..bracketed.len() - last_len];
                if let Some(disc_no) = parse_exact_bracketed_disc_marker(inner) {
                    let prefix = &work[..m.start()];
                    if !STRIP_DISC_RANGE_PREFIX_RE.is_match(prefix) {
                        return (trim_disc_prefix_separators(prefix), Some(disc_no));
                    }
                }
            }
        }

        // Step B: Trailing unbracketed disc marker (e.g. `CD1`, `Disc 2`, `碟1`, `第一碟`, `上篇`).
        if let Some((clean_base, disc_no)) = try_match_unbracketed_disc_tail(work) {
            return (clean_base, Some(disc_no));
        }

        // Step C: Peel one trailing tag/format block (e.g. `【WAV+CUE】`, `【Wyman】`, `[24-96]`, `(FLAC)`, `WAV`)
        // to uncover a disc marker directly preceding it.
        if let Some(m) = TRAILING_ONE_SQUARE_TAG_RE.find(work) {
            let head = work[..m.start()].trim_end();
            if !head.is_empty() && head.len() < work.len() {
                work = head;
                continue;
            }
        }
        if let Some(caps) = TRAILING_ONE_PAREN_TAG_RE.captures(work) {
            if let Some(full) = caps.get(0) {
                let inner = caps
                    .get(1)
                    .or_else(|| caps.get(2))
                    .map(|m| m.as_str())
                    .unwrap_or_default();
                if FORMAT_TAG_HINT_RE.is_match(inner) {
                    let head = work[..full.start()].trim_end();
                    if !head.is_empty() && head.len() < work.len() {
                        work = head;
                        continue;
                    }
                }
            }
        }
        if let Some(m) = TRAILING_BARE_FORMAT_TOKEN_RE.find(work) {
            let head = work[..m.start()].trim_end();
            if !head.is_empty() && head.len() < work.len() {
                work = head;
                continue;
            }
        }

        break;
    }

    (trimmed.to_string(), None)
}

fn dir_has_disc_suffix(dir: &Path) -> bool {
    dir.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|name| strip_disc_suffix(name).1.is_some())
}

fn strip_trailing_square_brackets(raw: &str) -> String {
    let mut cur = raw.trim();
    for _ in 0..8 {
        let Some(m) = TRAILING_ONE_SQUARE_TAG_RE.find(cur) else {
            break;
        };
        let head = cur[..m.start()].trim();
        if head.is_empty() {
            break;
        }
        cur = head;
    }
    cur.to_string()
}

fn is_cjk_char(ch: char) -> bool {
    ('\u{4E00}'..='\u{9FFF}').contains(&ch)
        || ('\u{3400}'..='\u{4DBF}').contains(&ch)
        || ('\u{F900}'..='\u{FAFF}').contains(&ch)
}

fn is_generic_category_dir_name(name: &str) -> bool {
    let stripped = strip_enclosing_brackets_scanner(name);
    let norm: String = stripped
        .trim()
        .chars()
        .map(traditional_to_simplified_char)
        .flat_map(char::to_lowercase)
        .collect();
    matches!(
        norm.as_str(),
        "music"
            | "音乐"
            | "单曲"
            | "散曲"
            | "散曲合集"
            | "单曲合集"
            | "精选单曲"
            | "无损单曲"
            | "无损音乐"
            | "我的音乐"
            | "my music"
            | "singles"
            | "single"
            | "misc"
            | "other"
            | "others"
            | "cd分轨"
            | "cd整轨"
            | "dsd"
            | "古典纯音"
            | "自购cd抓轨"
            | "音乐库与cd整轨"
            | "lossless"
            | "hi-res"
            | "hires"
            | "downloads"
            | "download"
            | "baidunetdisk"
            | "百度网盘"
            | "qqmusic"
            | "netease"
            | "cloudmusic"
            | "kugou"
            | "kuwo"
            | "流行"
            | "华语"
            | "粤语"
            | "欧美"
            | "日韩"
            | "flac"
            | "wav"
            | "sacd"
            | "iso"
            | "albums"
            | "tmp"
            | "temp"
    )
}

fn strip_enclosing_brackets_scanner(mut s: &str) -> &str {
    loop {
        let trimmed = s.trim();
        let unwrapped = trimmed
            .strip_prefix('[')
            .and_then(|r| r.strip_suffix(']'))
            .or_else(|| trimmed.strip_prefix('(').and_then(|r| r.strip_suffix(')')))
            .or_else(|| trimmed.strip_prefix('{').and_then(|r| r.strip_suffix('}')))
            .or_else(|| trimmed.strip_prefix('【').and_then(|r| r.strip_suffix('】')))
            .or_else(|| trimmed.strip_prefix('（').and_then(|r| r.strip_suffix('）')));
        match unwrapped {
            Some(inner) if !inner.trim().is_empty() => s = inner,
            _ => return trimmed,
        }
    }
}

/// Returns `true` when `dir` is a storage root or shared category / singles collection folder
/// (`单曲`, `散曲合集`, `Music`, `Download`, `CD整轨`, etc.) where files must not be merged into one album
/// and folder-wide `cover.jpg` must not be shared across unrelated songs.
pub fn is_shared_or_singles_dir(dir: &Path) -> bool {
    if is_storage_mount_root(dir) {
        return true;
    }
    dir.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(is_generic_category_dir_name)
}

static FOLDER_PURE_DATE_RE: SafeRegex = SafeRegex::new(|| {
    Regex::new(r"^(?:19|20)\d{2}(?:[.\-/](?:0?[1-9]|1[0-2])(?:[.\-/](?:0?[1-9]|[12]\d|3[01]))?)?$")
        .ok()
});
static FOLDER_ARTIST_YEAR_RE: SafeRegex = SafeRegex::new(|| {
    Regex::new(
        r"^(.+?)[.\s]+((?:19|20)\d{2})(?:[.\-/](?:0?[1-9]|1[0-2])(?:[.\-/](?:0?[1-9]|[12]\d|3[01]))?)?$",
    )
    .ok()
});
static PARENT_PINYIN_PREFIX_RE: SafeRegex =
    SafeRegex::new(|| Regex::new(r"^([A-Za-z])\s*[-_.]\s*(.+)$").ok());

fn strip_optional_pinyin_prefix(name: &str) -> String {
    if let Some(caps) = PARENT_PINYIN_PREFIX_RE.captures(name) {
        let letter = caps.get(1).and_then(|m| m.as_str().chars().next());
        let rest = caps.get(2).map(|m| m.as_str().trim()).unwrap_or_default();
        if let (Some(prefix_ch), Some(first_rest)) = (letter, rest.chars().next()) {
            let rest_is_non_ascii = !first_rest.is_ascii();
            let rest_matches_initial =
                first_rest.eq_ignore_ascii_case(&prefix_ch) && rest.len() >= 4;
            if rest_is_non_ascii || rest_matches_initial {
                return rest.to_string();
            }
        }
    }
    name.to_string()
}

fn is_category_or_artist_root_dir(
    parent: &Path,
    parent_has_unrelated_children: &HashSet<PathBuf>,
) -> bool {
    if parent_has_unrelated_children.contains(parent) {
        return true;
    }
    let Some(raw_name) = parent.file_name().and_then(|n| n.to_str()) else {
        return true;
    };
    let name = raw_name.trim();
    if name.is_empty()
        || name.starts_with('.')
        || is_junk_directory_name(name)
        || is_generic_category_dir_name(name)
    {
        return true;
    }
    if let Some(caps) = PARENT_PINYIN_PREFIX_RE.captures(name) {
        let letter = caps.get(1).and_then(|m| m.as_str().chars().next());
        let rest = caps.get(2).map(|m| m.as_str().trim()).unwrap_or_default();
        if let (Some(prefix_ch), Some(first_rest)) = (letter, rest.chars().next()) {
            if !first_rest.is_ascii()
                || (first_rest.eq_ignore_ascii_case(&prefix_ch) && rest.len() >= 4)
            {
                return true;
            }
        }
    }
    false
}

/// Infer artist name from `dir.parent()` when the parent is neither a mount root nor a generic
/// category folder, stripping optional Pinyin initial prefixes (e.g. `R-容祖儿（Joey Yung）` -> `容祖儿`).
pub fn infer_artist_from_parent_dir(dir: &Path) -> Option<String> {
    let parent = dir.parent()?;
    if is_storage_mount_root(parent) {
        return None;
    }
    let raw_name = parent.file_name()?.to_str()?.trim();
    if raw_name.is_empty() || raw_name.starts_with('.') || is_junk_directory_name(raw_name) {
        return None;
    }
    let decoded = decode_html_entities_text(raw_name);
    let trimmed = decoded.trim();
    if trimmed.is_empty()
        || is_generic_category_dir_name(trimmed)
        || FOLDER_PURE_DATE_RE.is_match(trimmed)
        || trimmed.chars().all(|c| c.is_ascii_digit())
    {
        return None;
    }

    let without_pinyin = strip_optional_pinyin_prefix(trimmed);
    let without_tags = strip_trailing_square_brackets(&without_pinyin);
    let candidate = without_tags.trim();
    if candidate.is_empty()
        || is_generic_category_dir_name(candidate)
        || (candidate.is_ascii() && candidate.len() <= 1)
    {
        return None;
    }

    // Prefer primary CJK name before `（...）` / `(...)` when CJK prefix has >= 2 CJK chars.
    if let Some(paren_idx) = candidate.find(['（', '(']) {
        let prefix = candidate[..paren_idx].trim();
        let cjk_count = prefix.chars().filter(|&c| is_cjk_char(c)).count();
        if cjk_count >= 2 {
            return Some(prefix.to_string());
        }
    }

    Some(candidate.to_string())
}

fn parse_filename_track_info(path: &Path) -> (Option<u32>, String) {
    let raw_stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("Unknown Track")
        .trim();
    let decoded_stem = decode_html_entities_text(raw_stem);
    let stem = decoded_stem.trim();

    let digits_len = stem.bytes().take_while(|b| b.is_ascii_digit()).count();
    if digits_len > 0 && digits_len <= 3 {
        if let Ok(num) = stem[..digits_len].parse::<u32>() {
            let rest = stem[digits_len..].trim_start_matches(['.', '-', '_', ' ']);
            if !rest.is_empty() {
                return (Some(num), rest.to_string());
            }
            return (Some(num), stem.to_string());
        }
    }
    (None, stem.to_string())
}

fn parse_folder_album_info(dir: &Path) -> (Option<String>, String) {
    let raw_folder_name = dir
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("Unknown Album")
        .trim();
    let decoded_folder = decode_html_entities_text(raw_folder_name);
    let folder_name = decoded_folder.trim();

    let (after_disc, disc_opt) = strip_disc_suffix(folder_name);
    let base = if disc_opt.is_some() && !after_disc.trim().is_empty() {
        after_disc
    } else {
        folder_name.to_string()
    };
    let cleaned = strip_trailing_square_brackets(&base);
    let cleaned = if cleaned.is_empty() {
        folder_name.to_string()
    } else {
        cleaned
    };

    if let Some((left_raw, right_raw)) = cleaned.split_once(" - ") {
        let left = left_raw.trim();
        let right = right_raw.trim();
        if !left.is_empty() && !right.is_empty() {
            if FOLDER_PURE_DATE_RE.is_match(left) {
                return (infer_artist_from_parent_dir(dir), right.to_string());
            }
            if let Some(caps) = FOLDER_ARTIST_YEAR_RE.captures(left) {
                if let Some(artist_m) = caps.get(1) {
                    let artist = artist_m
                        .as_str()
                        .trim()
                        .trim_end_matches(['.', '-', '_', ' ']);
                    if !artist.is_empty()
                        && !(artist.eq_ignore_ascii_case("the") && !left.contains('.'))
                    {
                        return (Some(artist.to_string()), right.to_string());
                    }
                }
            }
            return (Some(left.to_string()), right.to_string());
        }
    }

    (infer_artist_from_parent_dir(dir), cleaned)
}

static EDITION_SHM_SACD_RE: SafeRegex =
    SafeRegex::new(|| Regex::new(r"(?i)(?:^|[^A-Za-z0-9])shm[\s_-]*sacd(?:$|[^A-Za-z0-9])").ok());
static EDITION_SHM_CD_RE: SafeRegex =
    SafeRegex::new(|| Regex::new(r"(?i)(?:^|[^A-Za-z0-9])shm[\s_-]*cd(?:$|[^A-Za-z0-9])").ok());
static EDITION_SACD_RE: SafeRegex =
    SafeRegex::new(|| Regex::new(r"(?i)(?:^|[^A-Za-z0-9])sacd(?:$|[^A-Za-z0-9])").ok());
static EDITION_XRCD24_RE: SafeRegex =
    SafeRegex::new(|| Regex::new(r"(?i)(?:^|[^A-Za-z0-9])xrcd[\s_-]*24(?:$|[^A-Za-z0-9])").ok());
static EDITION_XRCD_RE: SafeRegex =
    SafeRegex::new(|| Regex::new(r"(?i)(?:^|[^A-Za-z0-9])xrcd2?(?:$|[^A-Za-z0-9])").ok());
static EDITION_K2HD_RE: SafeRegex =
    SafeRegex::new(|| Regex::new(r"(?i)(?:^|[^A-Za-z0-9])k2[\s_-]*hd(?:$|[^A-Za-z0-9])").ok());
static EDITION_MQA_RE: SafeRegex =
    SafeRegex::new(|| Regex::new(r"(?i)(?:^|[^A-Za-z0-9])mqa(?:$|[^A-Za-z0-9])").ok());
static EDITION_JP_FIRST_PRESS_RE: SafeRegex = SafeRegex::new(|| {
    Regex::new(r"(?i)(?:^|[^A-Za-z0-9])jp[\s_-]*(?:1st|first)[\s_-]*press(?:ing)?(?:$|[^A-Za-z0-9])")
        .ok()
});
static EDITION_FIRST_PRESS_RE: SafeRegex = SafeRegex::new(|| {
    Regex::new(r"(?i)(?:^|[^A-Za-z0-9])(?:first|1st)[\s_-]*press(?:ing)?(?:$|[^A-Za-z0-9])").ok()
});
static EDITION_REMASTER_RE: SafeRegex =
    SafeRegex::new(|| Regex::new(r"(?i)(?:^|[^A-Za-z0-9])remaster(?:ed)?(?:$|[^A-Za-z0-9])").ok());

pub fn extract_edition_suffix(folder_name: &str, album_title: &str) -> Option<String> {
    let decoded_folder = decode_html_entities_text(folder_name);
    let folder = decoded_folder.trim();
    if folder.is_empty() {
        return None;
    }
    let decoded_title = decode_html_entities_text(album_title);
    let title = decoded_title.trim();
    let title_lower = title.to_ascii_lowercase();
    let title_has_jp_first = title.contains("日首版")
        || title.contains("日本首版")
        || EDITION_JP_FIRST_PRESS_RE.is_match(title);

    if EDITION_SHM_SACD_RE.is_match(folder) && !title_lower.contains("shm-sacd") {
        return Some("SHM-SACD".to_string());
    }
    if EDITION_SHM_CD_RE.is_match(folder) && !title_lower.contains("shm-cd") {
        return Some("SHM-CD".to_string());
    }
    if EDITION_SACD_RE.is_match(folder) && !title_lower.contains("sacd") {
        return Some("SACD".to_string());
    }
    if EDITION_XRCD24_RE.is_match(folder) && !title_lower.contains("xrcd24") {
        return Some("XRCD24".to_string());
    }
    if EDITION_XRCD_RE.is_match(folder) && !title_lower.contains("xrcd") {
        return Some("XRCD".to_string());
    }
    if EDITION_K2HD_RE.is_match(folder) && !title_lower.contains("k2hd") {
        return Some("K2HD".to_string());
    }
    if EDITION_MQA_RE.is_match(folder) && !title_lower.contains("mqa") {
        return Some("MQA".to_string());
    }
    if folder.to_ascii_lowercase().contains("uhqcd") && !title_lower.contains("uhqcd") {
        return Some("UHQCD".to_string());
    }
    if folder.to_ascii_lowercase().contains("hqcd") && !title_lower.contains("hqcd") {
        return Some("HQCD".to_string());
    }
    if (folder.contains("24K Gold") || folder.to_ascii_lowercase().contains("24k gold"))
        && !title_lower.contains("24k gold")
    {
        return Some("24K Gold".to_string());
    }
    if (folder.contains("日首版")
        || folder.contains("日本首版")
        || EDITION_JP_FIRST_PRESS_RE.is_match(folder))
        && !title_has_jp_first
    {
        return Some("日首版".to_string());
    }
    if (folder.contains("首版") || folder.contains("头版"))
        && !title.contains("首版")
        && !title.contains("头版")
        && !EDITION_FIRST_PRESS_RE.is_match(title)
    {
        return Some(if folder.contains("头版") { "头版" } else { "首版" }.to_string());
    }
    if (folder.contains("日版") || folder.contains("日本版"))
        && !title.contains("日版")
        && !title.contains("日本版")
        && !title_has_jp_first
    {
        return Some("日版".to_string());
    }
    if folder.contains("港版") && !title.contains("港版") {
        return Some("港版".to_string());
    }
    if folder.contains("台版") && !title.contains("台版") {
        return Some("台版".to_string());
    }
    if folder.contains("美版") && !title.contains("美版") {
        return Some("美版".to_string());
    }
    if folder.contains("欧版") && !title.contains("欧版") {
        return Some("欧版".to_string());
    }
    if EDITION_FIRST_PRESS_RE.is_match(folder)
        && !EDITION_FIRST_PRESS_RE.is_match(title)
        && !title.contains("首版")
    {
        return Some("First Press".to_string());
    }
    if folder.contains("母带版") && !title.contains("母带版") {
        return Some("母带版".to_string());
    }
    if folder.contains("复刻") && !title.contains("复刻") {
        return Some("复刻".to_string());
    }
    if folder.contains("典藏") && !title.contains("典藏") {
        return Some("典藏".to_string());
    }
    if (folder.contains("黑胶") || folder.contains("黑膠"))
        && !title.contains("黑胶")
        && !title.contains("黑膠")
    {
        return Some("黑胶".to_string());
    }
    if folder.to_ascii_lowercase().contains("boxset") && !title_lower.contains("boxset") {
        return Some("Boxset".to_string());
    }
    if folder.to_ascii_lowercase().contains("deluxe") && !title_lower.contains("deluxe") {
        return Some("Deluxe".to_string());
    }
    if (folder.contains("现场") || folder.contains("現場"))
        && !title.contains("现场")
        && !title.contains("現場")
    {
        return Some("现场".to_string());
    }
    if folder.to_ascii_lowercase().contains("dxd") && !title_lower.contains("dxd") {
        return Some("DXD".to_string());
    }
    if EDITION_REMASTER_RE.is_match(folder) && !title_lower.contains("remaster") {
        return Some("Remaster".to_string());
    }
    None
}

pub fn build_album_format_badge(format: &str, sample_rate: u32, bit_depth: u16) -> String {
    let upper = format.trim().to_ascii_uppercase();
    if upper.starts_with("SACD") {
        return upper;
    }
    if upper.starts_with("DSD") || upper == "DSF" || upper == "DFF" {
        return dsd_tier_label(sample_rate).to_string();
    }
    let display_fmt = if upper == "AIF" {
        "AIFF".to_string()
    } else {
        upper
    };
    let mut parts = Vec::new();
    if !display_fmt.is_empty() {
        parts.push(display_fmt);
    }
    if bit_depth > 0 && sample_rate > 0 {
        let khz = if sample_rate % 1000 == 0 {
            format!("{}kHz", sample_rate / 1000)
        } else {
            format!("{:.1}kHz", sample_rate as f64 / 1000.0)
        };
        parts.push(format!("{}bit/{}", bit_depth, khz));
    } else if sample_rate > 0 {
        let khz = if sample_rate % 1000 == 0 {
            format!("{}kHz", sample_rate / 1000)
        } else {
            format!("{:.1}kHz", sample_rate as f64 / 1000.0)
        };
        parts.push(khz);
    }
    if parts.is_empty() {
        "AUDIO".to_string()
    } else {
        parts.join(" ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn make_test_jpg(len: usize) -> Vec<u8> {
        let mut buf = vec![0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10, b'J', b'F', b'I', b'F'];
        buf.resize(len.max(2048), 0x5A);
        buf
    }

    fn write_test_flac(path: &Path) {
        let mut buf = Vec::with_capacity(64);
        buf.extend_from_slice(b"fLaC");
        buf.push(0x80);
        buf.extend_from_slice(&[0x00, 0x00, 34]);
        buf.extend_from_slice(&4096u16.to_be_bytes());
        buf.extend_from_slice(&4096u16.to_be_bytes());
        buf.extend_from_slice(&[0u8; 6]);
        let packed: u64 =
            ((96_000u64 & 0xF_FFFF) << 44) | (1u64 << 41) | ((23u64 & 0x1F) << 36) | 96_000;
        buf.extend_from_slice(&packed.to_be_bytes());
        buf.extend_from_slice(&[0u8; 16]);
        fs::write(path, &buf).unwrap();
    }

    fn write_test_wav(path: &Path) {
        let channels: u16 = 2;
        let sample_rate: u32 = 44_100;
        let bits_per_sample: u16 = 16;
        let block_align = channels * (bits_per_sample / 8);
        let byte_rate = sample_rate * (block_align as u32);
        let data_bytes: u32 = 176_400; // 1.0 sec
        let riff_size: u32 = 36 + data_bytes;

        let mut out = Vec::with_capacity((44 + data_bytes) as usize);
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&riff_size.to_le_bytes());
        out.extend_from_slice(b"WAVE");
        out.extend_from_slice(b"fmt ");
        out.extend_from_slice(&16u32.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&channels.to_le_bytes());
        out.extend_from_slice(&sample_rate.to_le_bytes());
        out.extend_from_slice(&byte_rate.to_le_bytes());
        out.extend_from_slice(&block_align.to_le_bytes());
        out.extend_from_slice(&bits_per_sample.to_le_bytes());
        out.extend_from_slice(b"data");
        out.extend_from_slice(&data_bytes.to_le_bytes());
        out.resize(44 + data_bytes as usize, 0);
        fs::write(path, out).unwrap();
    }

    fn write_test_dsf(path: &Path) {
        let block_size = 4096u32;
        let data_payload_size = (block_size as u64) * 2;
        let data_chunk_size = 12u64 + data_payload_size;
        let total_file_size = 28u64 + 52u64 + data_chunk_size;

        let mut buf = Vec::with_capacity(total_file_size as usize);
        buf.extend_from_slice(b"DSD ");
        buf.extend_from_slice(&28u64.to_le_bytes());
        buf.extend_from_slice(&total_file_size.to_le_bytes());
        buf.extend_from_slice(&0u64.to_le_bytes());
        buf.extend_from_slice(b"fmt ");
        buf.extend_from_slice(&52u64.to_le_bytes());
        buf.extend_from_slice(&1u32.to_le_bytes());
        buf.extend_from_slice(&0u32.to_le_bytes());
        buf.extend_from_slice(&2u32.to_le_bytes());
        buf.extend_from_slice(&2u32.to_le_bytes());
        buf.extend_from_slice(&2_822_400u32.to_le_bytes());
        buf.extend_from_slice(&1u32.to_le_bytes());
        buf.extend_from_slice(&32_768u64.to_le_bytes());
        buf.extend_from_slice(&block_size.to_le_bytes());
        buf.extend_from_slice(&0u32.to_le_bytes());
        buf.extend_from_slice(b"data");
        buf.extend_from_slice(&data_chunk_size.to_le_bytes());
        buf.resize(total_file_size as usize, 0x96);
        fs::write(path, buf).unwrap();
    }

    #[test]
    fn cue_and_sacd_iso_last_sibling_delete_track_never_unlinks_master_image() {
        let tmp = TempDir::new().unwrap();
        let covers_dir = tmp.path().join("covers");
        let cue_dir = tmp.path().join("music").join("CD Image Album");
        fs::create_dir_all(&cue_dir).unwrap();

        let wav_path = cue_dir.join("CDImage.wav");
        let cue_path = cue_dir.join("CDImage.cue");
        write_test_wav(&wav_path);
        fs::write(
            &cue_path,
            "PERFORMER \"Artist\"\nTITLE \"Master CD\"\nFILE \"CDImage.wav\" WAVE\n  TRACK 01 AUDIO\n    TITLE \"T1\"\n    INDEX 01 00:00:00\n  TRACK 02 AUDIO\n    TITLE \"T2\"\n    INDEX 01 00:00:30\n",
        )
        .unwrap();

        let db = Database::new_in_memory().unwrap();
        let lib = LibraryService::with_covers_dir(db.clone(), covers_dir);
        let scanned = lib.scan_album_folder(&cue_dir).unwrap();
        assert_eq!(scanned.len(), 1);
        let tracks = lib.get_album_tracks(&scanned[0].id).unwrap();
        assert_eq!(tracks.len(), 2);

        // Delete track 1, then delete track 2 (the LAST remaining virtual sibling!) with delete_files=true
        let r1 = lib.delete_track(&tracks[0].id, true, None).unwrap();
        assert!(r1.shared_cue_preserved);
        assert_eq!(r1.files_deleted, 0);
        assert!(wav_path.is_file() && cue_path.is_file());

        let r2 = lib.delete_track(&tracks[1].id, true, None).unwrap();
        assert!(r2.album_removed);
        assert!(
            r2.shared_cue_preserved,
            "last virtual CUE sibling must still set shared_cue_preserved=true"
        );
        assert_eq!(r2.files_deleted, 0);
        assert!(!r2.folder_removed);
        assert!(
            wav_path.is_file() && cue_path.is_file() && cue_dir.is_dir(),
            "monolithic WAV, CUE, and directory MUST survive last-sibling virtual track deletion"
        );

        // Also verify SACD ISO single last virtual track preservation
        let iso_dir = tmp.path().join("music").join("SACD Rip");
        fs::create_dir_all(&iso_dir).unwrap();
        let iso_file = iso_dir.join("master.iso");
        fs::write(&iso_file, vec![0xAAu8; 4096]).unwrap();

        db.upsert_local_album(&LocalAlbum {
            id: "alb_sacd".to_string(),
            title: "SACD Master".to_string(),
            artist: "Artist".to_string(),
            format_badge: "DSD64".to_string(),
            sample_rate: 2_822_400,
            bit_depth: 1,
            folder_path: iso_dir.to_string_lossy().into_owned(),
            track_count: 1,
            total_duration_secs: 180.0,
            ..Default::default()
        })
        .unwrap();
        db.replace_album_tracks(
            "alb_sacd",
            &[LocalTrack {
                id: "tr_sacd_last".to_string(),
                album_id: "alb_sacd".to_string(),
                disc_no: 1,
                track_no: 1,
                title: "SACD Track 1".to_string(),
                artist: "Artist".to_string(),
                file_path: iso_file.to_string_lossy().into_owned(),
                cue_path: Some("sacd-iso://track/1".to_string()),
                duration_secs: 180.0,
                format: "DSD64".to_string(),
                sample_rate: 2_822_400,
                bit_depth: 1,
                channels: 2,
                ..Default::default()
            }],
        )
        .unwrap();

        let r_iso = lib.delete_track("tr_sacd_last", true, None).unwrap();
        assert!(r_iso.album_removed);
        assert!(r_iso.shared_cue_preserved);
        assert_eq!(r_iso.files_deleted, 0);
        assert!(iso_file.is_file() && iso_dir.is_dir());
    }

    #[test]
    fn safe_delete_album_preserves_pdfs_and_rar_backups_and_removes_empty_album_dir() {
        let tmp = TempDir::new().unwrap();
        let db = Database::new_in_memory().unwrap();
        let lib = LibraryService::with_covers_dir(db.clone(), tmp.path().join("covers"));

        // 1. Mixed folder containing audio + sidecars + non-music PDF & RAR backup
        let mixed_dir = tmp.path().join("root").join("散曲合集");
        fs::create_dir_all(&mixed_dir).unwrap();
        let flac1 = mixed_dir.join("01 Song.flac");
        let lrc1 = mixed_dir.join("01 Song.lrc");
        let log1 = mixed_dir.join("rip.log");
        let cover1 = mixed_dir.join("cover.jpg");
        let pdf_doc = mixed_dir.join("Booklet_Scan.pdf");
        let rar_bak = mixed_dir.join("MasterBackup.rar");
        write_test_flac(&flac1);
        fs::write(&lrc1, "[00:00.00] lyric").unwrap();
        fs::write(&log1, "EAC log").unwrap();
        fs::write(&cover1, make_test_jpg(6000)).unwrap();
        fs::write(&pdf_doc, b"%PDF-1.7 user document").unwrap();
        fs::write(&rar_bak, b"Rar!\x1a\x07\x00 archive").unwrap();

        let scanned_mixed = lib.scan_album_folder(&mixed_dir).unwrap();
        let mixed_res = lib.delete_album(&scanned_mixed[0].id, true, None).unwrap();
        assert!(!mixed_res.folder_removed);
        assert!(!flac1.exists() && !lrc1.exists() && !log1.exists() && !cover1.exists());
        assert!(
            pdf_doc.is_file() && rar_bak.is_file(),
            "non-music PDF and RAR backup MUST never be deleted by delete_album"
        );

        // 2. Dedicated album folder with Artwork subfolder & OS junk -> cleanly removed via rmdir
        let clean_dir = tmp.path().join("root").join("Miles Davis - Kind of Blue");
        let art_sub = clean_dir.join("Artwork");
        fs::create_dir_all(&art_sub).unwrap();
        write_test_flac(&clean_dir.join("01 So What.flac"));
        fs::write(clean_dir.join("cover.jpg"), make_test_jpg(6000)).unwrap();
        fs::write(art_sub.join("front.jpg"), make_test_jpg(6000)).unwrap();
        fs::write(clean_dir.join(".DS_Store"), &[0x01, 0x02]).unwrap();

        let scanned_clean = lib.scan_album_folder(&clean_dir).unwrap();
        let clean_res = lib.delete_album(&scanned_clean[0].id, true, None).unwrap();
        assert!(clean_res.folder_removed);
        assert!(!clean_dir.exists());
    }

    #[test]
    fn batch_delete_and_single_track_tag_editor_for_flac_wav_and_dsf() {
        let tmp = TempDir::new().unwrap();
        let db = Database::new_in_memory().unwrap();
        let lib = LibraryService::with_covers_dir(db.clone(), tmp.path().join("covers"));

        let album_dir = tmp.path().join("music").join("HiRes Trio");
        fs::create_dir_all(&album_dir).unwrap();
        let flac_p = album_dir.join("01 TrackA.flac");
        let wav_p = album_dir.join("02 TrackB.wav");
        let dsf_p = album_dir.join("03 TrackC.dsf");
        write_test_flac(&flac_p);
        write_test_wav(&wav_p);
        write_test_dsf(&dsf_p);

        let albums = lib.scan_album_folder(&album_dir).unwrap();
        let alb_id = albums[0].id.clone();
        let tracks = lib.get_album_tracks(&alb_id).unwrap();
        assert_eq!(tracks.len(), 3);

        // Favorite + playlist link must survive update_track_meta
        lib.toggle_track_favorite(&tracks[2].id).unwrap();
        let pl = lib.create_playlist("DSD Test").unwrap();
        lib.add_to_playlist(&pl.id, &tracks[2].id).unwrap();

        for (idx, tr) in tracks.iter().enumerate() {
            let new_no = (idx as u32) + 5;
            let updated = lib
                .update_track_meta(UpdateLocalTrackMetaRequest {
                    track_id: tr.id.clone(),
                    title: format!("Edited Title {new_no}"),
                    artist: "Edited Artist".to_string(),
                    album_title: Some("Edited Master Album".to_string()),
                    track_no: Some(new_no),
                    disc_no: Some(2),
                })
                .unwrap();
            assert_eq!(updated.title, format!("Edited Title {new_no}"));
            assert_eq!(updated.artist, "Edited Artist");
            assert_eq!(updated.track_no, new_no);
            assert_eq!(updated.disc_no, 2);

            let probed = probe_audio_file(Path::new(&tr.file_path), false);
            assert_eq!(probed.title.as_deref(), Some(updated.title.as_str()));
            assert_eq!(probed.artist.as_deref(), Some("Edited Artist"));
            assert_eq!(probed.album.as_deref(), Some("Edited Master Album"));
            assert_eq!(probed.track_no, Some(new_no));
            assert_eq!(probed.disc_no, Some(2));
        }

        assert_eq!(lib.list_favorite_tracks().unwrap().len(), 1);
        assert_eq!(lib.get_playlist_tracks(&pl.id).unwrap().len(), 1);
        assert_eq!(
            lib.get_album(&alb_id).unwrap().unwrap().title,
            "Edited Master Album"
        );

        // Batch delete 1 track -> updated_albums should reflect 2 remaining tracks
        let batch = lib
            .delete_batch(&[tracks[0].id.clone()], &[], true, None)
            .unwrap();
        assert_eq!(batch.removed_track_ids, vec![tracks[0].id.clone()]);
        assert!(batch.removed_album_ids.is_empty());
        assert_eq!(batch.updated_albums.len(), 1);
        assert_eq!(batch.updated_albums[0].track_count, 2);
        assert_eq!(batch.files_deleted, 1);
        assert!(!flac_p.exists());
    }

    #[test]
    fn scan_never_mutates_rip_folder_caps_cover_probes_at_two_and_inherits_boxset_cover() {
        // 1. Box-set disc subfolder recognition
        for matching in [
            "[disc 1]",
            "(disc 1)",
            "cd 1",
            "碟1",
            "碟2",
            "lp1",
            "vol.1",
            "vol 1",
            "sacd",
            "side a",
            "side b",
        ] {
            assert!(
                is_disc_subfolder(&PathBuf::from(matching)),
                "must recognize box-set disc subfolder: {matching}"
            );
        }
        for non_matching in ["Disco Elysium", "Volbeat", "Sidebar"] {
            assert!(
                !is_disc_subfolder(&PathBuf::from(non_matching)),
                "must not false-match album name: {non_matching}"
            );
        }

        let tmp = TempDir::new().unwrap();
        let covers_dir = tmp.path().join("covers");
        let db = Database::new_in_memory().unwrap();
        let lib = LibraryService::with_covers_dir(db.clone(), covers_dir.clone());

        // 2. Track 1 has no cover, Track 2 has embedded cover -> extracted to covers_dir, NEVER rip_dir!
        let rip_dir = tmp.path().join("Archival Rip");
        fs::create_dir_all(&rip_dir).unwrap();
        let t1 = rip_dir.join("01 Intro.flac");
        let t2 = rip_dir.join("02 Main.dsf");
        write_test_flac(&t1);
        write_test_dsf(&t2);
        let jpg = make_test_jpg(3000);
        assert!(write_audio_cover(&t2, &jpg, "image/jpeg").unwrap());

        let scanned = lib.scan_album_folder(&rip_dir).unwrap();
        assert_eq!(scanned.len(), 1);
        assert!(
            !rip_dir.join("cover.jpg").exists(),
            "scan MUST NEVER write unsolicited cover.jpg into user rip folder"
        );
        let resolved_cover = scanned[0].cover_path.as_ref().unwrap();
        assert!(
            is_audio_cover_uri(resolved_cover),
            "scan must emit lazy audio-cover:// URI instead of dumping raw embedded cover into cacheDir: {resolved_cover}"
        );
        assert_eq!(
            decode_audio_cover_uri(resolved_cover).as_deref(),
            Some(t2.to_string_lossy().as_ref())
        );
        assert!(
            !covers_dir.exists() || is_dir_empty(&covers_dir),
            "scan MUST NOT dump raw embedded cover bytes into covers_dir"
        );

        // 3. Coverless 6-track folder probes embedded cover on at most 4 tracks!
        let coverless_dir = tmp.path().join("Coverless 6 Tracks");
        fs::create_dir_all(&coverless_dir).unwrap();
        for i in 1..=6 {
            write_test_flac(&coverless_dir.join(format!("{i:02} Track.flac")));
        }
        let _ = lib.scan_roots(&[coverless_dir]).unwrap();
        let cache_map = db.load_local_probe_cache_map().unwrap();
        let negative_cover_probes = cache_map
            .values()
            .filter(|(_, _, json)| {
                serde_json::from_str::<CachedProbeMeta>(json)
                    .ok()
                    .is_some_and(|m| m.has_embedded_cover == Some(false))
            })
            .count();
        // 1 from `01 Intro.flac` above + 4 from `Coverless 6 Tracks` = 5 total (<= 4 in coverless folder!)
        assert_eq!(negative_cover_probes, 5);
    }

    #[test]
    fn v3_boxset_merge_unsupported_exts_work_key_album_artist_and_spec_matrix() {
        // 1. Unsupported codecs removed from SUPPORTED_AUDIO_EXTENSIONS
        for bad in ["ape", "wv", "opus"] {
            assert!(
                !SUPPORTED_AUDIO_EXTENSIONS.contains(&bad),
                "{bad} must not be in SUPPORTED_AUDIO_EXTENSIONS"
            );
        }

        // 2. Disc number extraction
        assert_eq!(parse_disc_number_from_folder(Path::new("CD1")), Some(1));
        assert_eq!(parse_disc_number_from_folder(Path::new("CD 3")), Some(3));
        assert_eq!(parse_disc_number_from_folder(Path::new("Disc 2")), Some(2));
        assert_eq!(parse_disc_number_from_folder(Path::new("Disk 4")), Some(4));
        assert_eq!(parse_disc_number_from_folder(Path::new("碟2")), Some(2));
        assert_eq!(parse_disc_number_from_folder(Path::new("Vol.3")), Some(3));
        assert_eq!(parse_disc_number_from_folder(Path::new("Side B")), Some(2));
        assert_eq!(parse_disc_number_from_folder(Path::new("Disco Elysium")), None);

        // 3. Multi-disc boxset merge: `王菲  - 阿菲正传 3CD WAV/{CD1,CD2,CD3}` -> ONE album!
        let tmp = TempDir::new().unwrap();
        let db = Database::new_in_memory().unwrap();
        let lib = LibraryService::with_covers_dir(db.clone(), tmp.path().join("covers"));
        let box_root = tmp.path().join("王菲  - 阿菲正传 3CD WAV");
        for d in 1..=3 {
            let sub = box_root.join(format!("CD{d}"));
            fs::create_dir_all(&sub).unwrap();
            write_test_wav(&sub.join(format!("01 Track D{d}.wav")));
        }

        let merged = lib.scan_album_folder(&box_root).unwrap();
        assert_eq!(merged.len(), 1, "3CD boxset must merge into ONE parent album");
        assert_eq!(merged[0].folder_path, box_root.to_string_lossy().as_ref());
        assert_eq!(merged[0].track_count, 3);
        let tracks = lib.get_album_tracks(&merged[0].id).unwrap();
        let discs: Vec<u32> = tracks.iter().map(|t| t.disc_no).collect();
        assert_eq!(discs, vec![1, 2, 3]);

        // Re-scan unchanged boxset hits scan_dir_cache cleanly!
        let rescan = lib.scan_album_folder(&box_root).unwrap();
        assert_eq!(rescan.len(), 1);
        assert_eq!(rescan[0].id, merged[0].id);

        // 4. Album artist fallback resolution
        assert_eq!(
            resolve_album_artist(
                &["Miles Davis Quintet".to_string()],
                &["A".to_string(), "B".to_string(), "C".to_string()],
                None,
                None,
                None,
            ),
            "Miles Davis Quintet"
        );
        assert_eq!(
            resolve_album_artist(
                &[],
                &["Artist A".to_string(), "Artist B".to_string(), "Artist C".to_string()],
                None,
                None,
                None,
            ),
            "Various Artists"
        );

        // 5. Edition, year & cross-edition work_key normalization
        assert_eq!(
            extract_release_year("王菲 - 阿菲正傳 (2009) [SHM-SACD]", None, None, None),
            Some(2009)
        );
        assert_eq!(
            compute_work_key("王菲", "阿菲正傳 (2009) [SHM-SACD]"),
            compute_work_key("王菲", "阿菲正传 3CD WAV")
        );

        // 6. Spec Matrix classification
        assert_eq!(classify_res_tier("FLAC", 44_100, 16, false, false), "cd");
        assert_eq!(classify_res_tier("FLAC", 96_000, 24, false, false), "hires");
        assert_eq!(classify_res_tier("FLAC", 192_000, 24, false, false), "ultra");
        assert_eq!(classify_res_tier("WAV", 352_800, 24, false, false), "dxd");
        assert_eq!(classify_res_tier("DSD64", 2_822_400, 1, false, false), "dsd64");
        assert_eq!(classify_res_tier("DSD128", 5_644_800, 1, false, false), "dsd128");
        assert_eq!(classify_res_tier("DSD256", 11_289_600, 1, false, false), "dsd256_plus");
        assert_eq!(classify_res_tier("SACD DST", 2_822_400, 1, true, false), "sacd_iso");
        assert_eq!(classify_container("SACD DST", "/SACD/a.iso"), "sacd_dst");
        assert_eq!(classify_container("AIFF", "/a.aiff"), "wav_aiff");
        assert_eq!(classify_container("FLAC", "/a.flac"), "flac");
        assert_eq!(classify_container("MP3", "/a.mp3"), "lossy");

        // 7. Standalone ISO album IDs are isolated and sibling cover matches first
        let sacd_dir = tmp.path().join("SACD");
        fs::create_dir_all(&sacd_dir).unwrap();
        let iso_a = sacd_dir.join("AlbumA.iso");
        let iso_b = sacd_dir.join("AlbumB.iso");
        let cov_b = sacd_dir.join("AlbumB.png");
        fs::write(&cov_b, make_test_jpg(2048)).unwrap();
        assert_ne!(make_iso_album_id(&iso_a), make_iso_album_id(&iso_b));
        assert_eq!(find_iso_sibling_cover(&iso_a), None);
        assert_eq!(find_iso_sibling_cover(&iso_b), Some(cov_b));

        // 8. audio-cover:// URI round-trip
        let sample_path = Path::new("/storage/emulated/0/Music/王菲 - 01.flac");
        let uri = format_audio_cover_uri(sample_path);
        assert!(is_audio_cover_uri(&uri));
        assert_eq!(
            decode_audio_cover_uri(&uri).as_deref(),
            Some("/storage/emulated/0/Music/王菲 - 01.flac")
        );
    }

    #[test]
    fn browse_indexed_folders_groups_volumes_and_nested_directories_in_memory() {
        let tmp = TempDir::new().unwrap();
        let db = Database::new_in_memory().unwrap();
        let lib = LibraryService::with_covers_dir(db.clone(), tmp.path().join("covers"));

        let sample_albums = [
            (
                "a1",
                "Cerulean Verge",
                "WENDY",
                "/storage/emulated/0/Music/WENDY - Cerulean Verge",
                5,
            ),
            (
                "a2",
                "Beethoven 9",
                "Karajan",
                "/storage/external_sd/古典纯音/Karajan - Beethoven 9",
                4,
            ),
            (
                "a3",
                "Mozart CD1",
                "Bohm",
                "/storage/external_sd/古典纯音/Mozart Box/CD1",
                12,
            ),
            (
                "a4",
                "Mozart CD2",
                "Bohm",
                "/storage/external_sd/古典纯音/Mozart Box/CD2",
                10,
            ),
        ];

        for (id, title, artist, folder, tc) in sample_albums {
            db.upsert_local_album(&LocalAlbum {
                id: id.to_string(),
                title: title.to_string(),
                artist: artist.to_string(),
                format_badge: "FLAC 24bit/96kHz".to_string(),
                sample_rate: 96_000,
                bit_depth: 24,
                cover_path: Some(format!("{folder}/cover.jpg")),
                folder_path: folder.to_string(),
                track_count: tc,
                ..Default::default()
            })
            .unwrap();
        }

        let root_view = lib.browse_indexed_folders(None).unwrap();
        assert_eq!(root_view.current_path, "");
        assert_eq!(root_view.parent_path, None);
        assert_eq!(root_view.sub_folders.len(), 2);
        assert_eq!(root_view.sub_folders[0].path, "/storage/external_sd");
        assert_eq!(root_view.sub_folders[0].album_count, 3);
        assert_eq!(root_view.sub_folders[0].track_count, 26);

        let sd_view = lib
            .browse_indexed_folders(Some("/storage/external_sd"))
            .unwrap();
        assert_eq!(sd_view.parent_path.as_deref(), Some(""));
        assert_eq!(sd_view.sub_folders.len(), 1);
        assert_eq!(sd_view.sub_folders[0].name, "古典纯音");
        assert_eq!(sd_view.sub_folders[0].sub_folder_count, 1);

        let classical_view = lib
            .browse_indexed_folders(Some("/storage/external_sd/古典纯音"))
            .unwrap();
        assert_eq!(
            classical_view.parent_path.as_deref(),
            Some("/storage/external_sd")
        );
        assert_eq!(classical_view.sub_folders.len(), 1);
        assert_eq!(classical_view.sub_folders[0].name, "Mozart Box");
        assert_eq!(classical_view.albums.len(), 1);
        assert_eq!(classical_view.albums[0].title, "Beethoven 9");

        let box_view = lib
            .browse_indexed_folders(Some("/storage/external_sd/古典纯音/Mozart Box"))
            .unwrap();
        assert!(box_view.sub_folders.is_empty());
        assert_eq!(box_view.albums.len(), 2);
    }

    #[test]
    fn extract_physical_path_normalizes_sacd_iso_uris_and_preserves_hash_filenames() {
        assert_eq!(
            extract_physical_path_from_uri_or_path("sacd-iso:///storage/external_sd/SACD/disc.iso"),
            PathBuf::from("/storage/external_sd/SACD/disc.iso")
        );
        assert_eq!(
            extract_physical_path_from_uri_or_path(
                "sacd-iso:///storage/external_sd/SACD/disc.iso#track=3"
            ),
            PathBuf::from("/storage/external_sd/SACD/disc.iso")
        );
        assert_eq!(
            extract_physical_path_from_uri_or_path(
                "sacd-iso:///storage/external_sd/SACD/disc.iso?track=3#stereo"
            ),
            PathBuf::from("/storage/external_sd/SACD/disc.iso")
        );
        assert_eq!(
            extract_physical_path_from_uri_or_path(
                "sacd-iso:///storage/external_sd/SACD/C# Minor.iso#track=1"
            ),
            PathBuf::from("/storage/external_sd/SACD/C# Minor.iso")
        );
        assert_eq!(
            extract_physical_path_from_uri_or_path(
                "/storage/emulated/0/Music/01 Prelude in C# Minor.flac"
            ),
            PathBuf::from("/storage/emulated/0/Music/01 Prelude in C# Minor.flac")
        );
        assert_eq!(
            extract_physical_path_from_uri_or_path("   "),
            PathBuf::new()
        );
    }

    #[test]
    fn delete_track_unlinks_lrc_cleans_empty_disc_subfolder_and_heals_dangling_audio_cover() {
        let tmp = TempDir::new().unwrap();
        let db = Database::new_in_memory().unwrap();
        let lib = LibraryService::with_covers_dir(db.clone(), tmp.path().join("covers"));

        let box_root = tmp.path().join("music").join("MultiDisc Boxset");
        let cd1 = box_root.join("CD1");
        let cd2 = box_root.join("CD2");
        fs::create_dir_all(&cd1).unwrap();
        fs::create_dir_all(&cd2).unwrap();

        let t1_path = cd1.join("01 DiscOne.dsf");
        let t1_lrc = cd1.join("01 DiscOne.lrc");
        let cd1_log = cd1.join("disc1.log");
        let t2_path = cd2.join("01 DiscTwo.dsf");
        let t2_lrc = cd2.join("01 DiscTwo.lrc");
        let shared_flac = cd2.join("02 Shared.flac");
        let shared_wav = cd2.join("02 Shared.wav");
        let shared_lrc = cd2.join("02 Shared.lrc");

        write_test_dsf(&t1_path);
        write_test_dsf(&t2_path);
        write_test_flac(&shared_flac);
        write_test_wav(&shared_wav);
        let jpg = make_test_jpg(3000);
        assert!(write_audio_cover(&t1_path, &jpg, "image/jpeg").unwrap());
        assert!(write_audio_cover(&t2_path, &jpg, "image/jpeg").unwrap());
        fs::write(&t1_lrc, "[00:01.00] disc one").unwrap();
        fs::write(&cd1_log, "EAC rip log").unwrap();
        fs::write(&t2_lrc, "[00:01.00] disc two").unwrap();
        fs::write(&shared_lrc, "[00:01.00] shared stem").unwrap();

        let albums = lib.scan_album_folder(&box_root).unwrap();
        assert_eq!(albums.len(), 1);
        let alb = &albums[0];
        let old_cover = alb.cover_path.clone().unwrap();
        assert_eq!(old_cover, format_audio_cover_uri(&t1_path));

        let tracks = lib.get_album_tracks(&alb.id).unwrap();
        let t1 = tracks
            .iter()
            .find(|t| normalize_path_key(Path::new(&t.file_path)) == normalize_path_key(&t1_path))
            .unwrap();

        let res = lib.delete_track(&t1.id, true, None).unwrap();
        assert!(!res.album_removed);
        assert!(!t1_path.exists());
        assert!(!t1_lrc.exists(), "matching .lrc must be unlinked");
        assert!(!cd1.exists(), "empty CD1 disc subfolder must be removed via rmdir");
        assert!(cd2.is_dir() && t2_path.is_file() && t2_lrc.is_file());
        assert!(res
            .deleted_physical_paths
            .iter()
            .any(|p| normalize_path_key(Path::new(p)) == normalize_path_key(&t1_path)));
        assert!(res
            .deleted_physical_paths
            .iter()
            .any(|p| normalize_path_key(Path::new(p)) == normalize_path_key(&t1_lrc)));
        assert!(res.invalidated_cover_uris.contains(&old_cover));

        let healed = res.updated_album.expect("surviving album should be returned");
        assert_eq!(
            healed.cover_path.as_deref(),
            Some(format_audio_cover_uri(&t2_path).as_str()),
            "dangling audio-cover:// must heal to surviving sibling with embedded cover"
        );

        // Deleting `02 Shared.flac` must preserve `02 Shared.lrc` because `02 Shared.wav` shares the stem!
        let remaining_tracks = lib.get_album_tracks(&alb.id).unwrap();
        let shared_t = remaining_tracks
            .iter()
            .find(|t| {
                normalize_path_key(Path::new(&t.file_path)) == normalize_path_key(&shared_flac)
            })
            .unwrap();
        let res_shared = lib.delete_track(&shared_t.id, true, None).unwrap();
        assert!(!shared_flac.exists());
        assert!(
            shared_lrc.is_file(),
            "shared-stem .lrc must be preserved when sibling audio file shares stem"
        );
        assert_eq!(res_shared.files_deleted, 1);
    }

    #[test]
    fn delete_now_playing_target_guards_cloud_virtual_and_deletes_indexed_and_adhoc() {
        let tmp = TempDir::new().unwrap();
        let db = Database::new_in_memory().unwrap();
        let lib = LibraryService::with_covers_dir(db.clone(), tmp.path().join("covers"));
        let audio = AudioEngineCoordinator::new(db.clone());

        // 1. Guard 1: reject cloud / audition URLs & staged cloud_stream paths
        for bad in [
            "baidu://fs/12345",
            "http://example.com/a.flac",
            "https://example.com/a.flac",
            "dap-pending://task-1",
            "/storage/emulated/0/cache/cloud_stream/01.flac",
            r"C:\cache\cloud_stream\01.flac",
        ] {
            let err = lib
                .delete_now_playing_target(None, Some(bad), None, "singleTrack", true, &audio)
                .unwrap_err();
            assert!(
                matches!(err, AppError::InvalidInput(_)),
                "expected InvalidInput for cloud/audition path: {bad}"
            );
        }

        // 2. Guard 2 (Path safety): reject traversal and protected roots for unindexed ad-hoc paths
        for bad_path in [
            "/storage/emulated/0/../etc/passwd",
            "/",
            "/storage",
            "/storage/emulated/0",
        ] {
            let err = lib
                .delete_now_playing_target(
                    Some("adhoc-bad"),
                    Some(bad_path),
                    None,
                    "singleTrack",
                    true,
                    &audio,
                )
                .unwrap_err();
            assert!(
                matches!(err, AppError::SecurityViolation(_)),
                "expected SecurityViolation for unsafe path: {bad_path}"
            );
        }

        // 3. Indexed standalone album: delete playing Track 1 -> unlinks file & .lrc, advances to Track 2
        let alb_dir = tmp.path().join("music").join("NowPlaying Album");
        fs::create_dir_all(&alb_dir).unwrap();
        let wav1 = alb_dir.join("01 First.wav");
        let lrc1 = alb_dir.join("01 First.lrc");
        let wav2 = alb_dir.join("02 Second.wav");
        write_test_wav(&wav1);
        write_test_wav(&wav2);
        fs::write(&lrc1, "[00:00.00] hello").unwrap();

        let scanned = lib.scan_album_folder(&alb_dir).unwrap();
        let tracks = lib.get_album_tracks(&scanned[0].id).unwrap();
        assert_eq!(tracks.len(), 2);

        audio.play_queue(tracks.clone(), 0).unwrap();
        let np_res = lib
            .delete_now_playing_target(
                Some(&tracks[0].id),
                Some(&tracks[0].file_path),
                None,
                "singleTrack",
                true,
                &audio,
            )
            .unwrap();
        assert_eq!(np_res.scope, "singleTrack");
        assert!(!wav1.exists() && !lrc1.exists());
        assert!(wav2.is_file());
        assert_eq!(
            np_res.advanced_to_track.as_ref().map(|t| t.id.as_str()),
            Some(tracks[1].id.as_str())
        );
        assert_eq!(np_res.updated_album.as_ref().map(|a| a.track_count), Some(1));
        assert!(np_res.removed_album_ids.is_empty());

        // 4. Virtual CUE indexed track: singleTrack MUST fail with VIRTUAL_IMAGE_REQUIRES_ALBUM_SCOPE;
        //    wholeAlbumImage deletes monolithic WAV + CUE + album cleanly.
        let cue_dir = tmp.path().join("music").join("Virtual CUE Album");
        fs::create_dir_all(&cue_dir).unwrap();
        let cue_wav = cue_dir.join("Image.wav");
        let cue_file = cue_dir.join("Image.cue");
        write_test_wav(&cue_wav);
        fs::write(
            &cue_file,
            "PERFORMER \"Art\"\nTITLE \"Virt\"\nFILE \"Image.wav\" WAVE\n  TRACK 01 AUDIO\n    TITLE \"T1\"\n    INDEX 01 00:00:00\n  TRACK 02 AUDIO\n    TITLE \"T2\"\n    INDEX 01 00:00:30\n",
        )
        .unwrap();
        let cue_scanned = lib.scan_album_folder(&cue_dir).unwrap();
        let cue_tracks = lib.get_album_tracks(&cue_scanned[0].id).unwrap();

        let err_virt = lib
            .delete_now_playing_target(
                Some(&cue_tracks[0].id),
                Some(&cue_tracks[0].file_path),
                cue_tracks[0].cue_path.as_deref(),
                "singleTrack",
                true,
                &audio,
            )
            .unwrap_err();
        assert!(
            err_virt
                .to_string()
                .contains("VIRTUAL_IMAGE_REQUIRES_ALBUM_SCOPE"),
            "virtual CUE singleTrack must require album scope: {err_virt}"
        );
        assert!(cue_wav.is_file() && cue_file.is_file());

        let whole_res = lib
            .delete_now_playing_target(
                Some(&cue_tracks[0].id),
                Some(&cue_tracks[0].file_path),
                cue_tracks[0].cue_path.as_deref(),
                "wholeAlbumImage",
                true,
                &audio,
            )
            .unwrap();
        assert_eq!(whole_res.scope, "wholeAlbumImage");
        assert_eq!(whole_res.removed_album_ids, vec![cue_scanned[0].id.clone()]);
        assert!(!cue_wav.exists() && !cue_file.exists() && !cue_dir.exists());

        // 5. Legacy `sacd-iso://` URI album deletion unlinks physical `.iso`
        let iso_dir = tmp.path().join("music").join("Legacy ISO");
        fs::create_dir_all(&iso_dir).unwrap();
        let iso_file = iso_dir.join("legacy.iso");
        fs::write(&iso_file, vec![0x55u8; 4096]).unwrap();
        let legacy_uri = format!("sacd-iso://{}#track=1", iso_file.to_string_lossy());
        db.upsert_local_album(&LocalAlbum {
            id: "alb_legacy_iso".to_string(),
            title: "Legacy SACD".to_string(),
            artist: "Artist".to_string(),
            format_badge: "SACD".to_string(),
            sample_rate: 2_822_400,
            bit_depth: 1,
            folder_path: iso_dir.to_string_lossy().into_owned(),
            track_count: 1,
            total_duration_secs: 60.0,
            ..Default::default()
        })
        .unwrap();
        db.replace_album_tracks(
            "alb_legacy_iso",
            &[LocalTrack {
                id: "tr_legacy_iso_1".to_string(),
                album_id: "alb_legacy_iso".to_string(),
                disc_no: 1,
                track_no: 1,
                title: "Track 1".to_string(),
                artist: "Artist".to_string(),
                file_path: legacy_uri,
                cue_path: Some("sacd-iso://track/1".to_string()),
                duration_secs: 60.0,
                format: "DSD64".to_string(),
                sample_rate: 2_822_400,
                bit_depth: 1,
                channels: 2,
                ..Default::default()
            }],
        )
        .unwrap();
        let iso_del = lib.delete_album("alb_legacy_iso", true, Some(&audio)).unwrap();
        assert!(!iso_file.exists(), "legacy sacd-iso:// physical .iso must be unlinked");
        assert!(iso_del.folder_removed);

        // 6. Unindexed ad-hoc filesystem file deletion (plus virtual .iso singleTrack reject)
        let adhoc_dir = tmp.path().join("adhoc_root").join("Leaf Album");
        fs::create_dir_all(&adhoc_dir).unwrap();
        let adhoc_wav = adhoc_dir.join("01 Loose.wav");
        let adhoc_lrc = adhoc_dir.join("01 Loose.lrc");
        write_test_wav(&adhoc_wav);
        fs::write(&adhoc_lrc, "[00:00.00] loose").unwrap();

        let adhoc_iso_dir = tmp.path().join("adhoc_root").join("ISO Loose");
        fs::create_dir_all(&adhoc_iso_dir).unwrap();
        let adhoc_iso = adhoc_iso_dir.join("disc.iso");
        fs::write(&adhoc_iso, vec![0x11u8; 2048]).unwrap();

        let err_adhoc_iso = lib
            .delete_now_playing_target(
                Some("iso-exp-1"),
                Some(&adhoc_iso.to_string_lossy()),
                Some("sacd-iso://track/1"),
                "singleTrack",
                true,
                &audio,
            )
            .unwrap_err();
        assert!(err_adhoc_iso
            .to_string()
            .contains("VIRTUAL_IMAGE_REQUIRES_ALBUM_SCOPE"));
        assert!(adhoc_iso.is_file());

        let adhoc_res = lib
            .delete_now_playing_target(
                Some("adhoc-loose-1"),
                Some(&adhoc_wav.to_string_lossy()),
                None,
                "singleTrack",
                true,
                &audio,
            )
            .unwrap();
        assert_eq!(adhoc_res.scope, "singleTrack");
        assert_eq!(adhoc_res.files_deleted, 2);
        assert!(adhoc_res.folder_removed);
        assert!(!adhoc_wav.exists() && !adhoc_lrc.exists() && !adhoc_dir.exists());
    }

    #[test]
    fn v5_strip_disc_suffix_markers_and_false_positive_guards() {
        assert_eq!(
            strip_disc_suffix("1314 容祖儿演唱会 CD1"),
            ("1314 容祖儿演唱会".to_string(), Some(1))
        );
        assert_eq!(
            strip_disc_suffix("群星.2012 - CONCERT YY 黄伟文作品展演唱会 CD6【Wyman】【WAV+CUE】"),
            ("群星.2012 - CONCERT YY 黄伟文作品展演唱会".to_string(), Some(6))
        );
        assert_eq!(
            strip_disc_suffix("2001.12 - H2O＋容祖儿隆重登场演唱会 CD2 [WAV+CUE] [24-96]"),
            ("2001.12 - H2O＋容祖儿隆重登场演唱会".to_string(), Some(2))
        );
        assert_eq!(
            strip_disc_suffix("Live Album (CD 12)"),
            ("Live Album".to_string(), Some(12))
        );
        assert_eq!(
            strip_disc_suffix("Live Album [CD1]"),
            ("Live Album".to_string(), Some(1))
        );
        assert_eq!(
            strip_disc_suffix("Live Album【CD3】"),
            ("Live Album".to_string(), Some(3))
        );
        assert_eq!(
            strip_disc_suffix("Symphonies Disc 14"),
            ("Symphonies".to_string(), Some(14))
        );
        assert_eq!(
            strip_disc_suffix("Symphonies Disk 2"),
            ("Symphonies".to_string(), Some(2))
        );
        assert_eq!(
            strip_disc_suffix("Concert DVD2"),
            ("Concert".to_string(), Some(2))
        );
        assert_eq!(
            strip_disc_suffix("Classic LP3"),
            ("Classic".to_string(), Some(3))
        );
        assert_eq!(
            strip_disc_suffix("精选合集 碟2"),
            ("精选合集".to_string(), Some(2))
        );
        assert_eq!(
            strip_disc_suffix("红楼梦 第1碟"),
            ("红楼梦".to_string(), Some(1))
        );
        assert_eq!(
            strip_disc_suffix("红楼梦 第一碟"),
            ("红楼梦".to_string(), Some(1))
        );
        assert_eq!(
            strip_disc_suffix("Anthology Part 2"),
            ("Anthology".to_string(), Some(2))
        );
        assert_eq!(
            strip_disc_suffix("Anthology Pt.3"),
            ("Anthology".to_string(), Some(3))
        );
        assert_eq!(
            strip_disc_suffix("金庸原声 上篇"),
            ("金庸原声".to_string(), Some(1))
        );
        assert_eq!(
            strip_disc_suffix("金庸原声 中篇"),
            ("金庸原声".to_string(), Some(2))
        );
        assert_eq!(
            strip_disc_suffix("金庸原声 下篇"),
            ("金庸原声".to_string(), Some(3))
        );
        assert_eq!(
            strip_disc_suffix("金庸原声 (上)"),
            ("金庸原声".to_string(), Some(1))
        );
        assert_eq!(
            strip_disc_suffix("金庸原声 (中)"),
            ("金庸原声".to_string(), Some(2))
        );
        assert_eq!(
            strip_disc_suffix("金庸原声 (下)"),
            ("金庸原声".to_string(), Some(3))
        );

        // False positive guards
        for fp in [
            "U2",
            "MP3",
            "DSD64",
            "DSD128",
            "DSD256",
            "DSD512",
            "ABBA",
            "24-96",
            "王菲 - 阿菲正传 3CD WAV",
            "Album CD1-CD2",
            "我在路上",
        ] {
            assert_eq!(
                strip_disc_suffix(fp),
                (fp.to_string(), None),
                "must guard against false positive: {fp}"
            );
        }

        // WORK_KEY_EDITION_TOKENS_RE strips disc markers
        assert_eq!(
            compute_work_key("容祖儿", "1314 容祖儿演唱会 CD1"),
            compute_work_key("容祖儿", "1314 容祖儿演唱会 CD3")
        );
    }

    #[test]
    fn v5_sibling_and_child_multidisc_merge_smart_artist_covers_and_temp_skip() {
        let tmp = TempDir::new().unwrap();
        let db = Database::new_in_memory().unwrap();
        let lib = LibraryService::with_covers_dir(db.clone(), tmp.path().join("covers"));

        let artist_root = tmp.path().join("CD分轨").join("R-容祖儿（Joey Yung）");
        // 1. Sibling multi-disc concert CD1..CD3 with 0-byte corrupt cover on CD1 and valid BK cover on CD2
        let cd1 = artist_root.join("1314 容祖儿演唱会 CD1");
        let cd2 = artist_root.join("1314 容祖儿演唱会 CD2");
        let cd3 = artist_root.join("1314 容祖儿演唱会 CD3");
        let cd2_bk = cd2.join("BK");
        fs::create_dir_all(&cd1).unwrap();
        fs::create_dir_all(&cd2_bk).unwrap();
        fs::create_dir_all(&cd3).unwrap();
        write_test_wav(&cd1.join("01 Opening.wav"));
        write_test_wav(&cd2.join("01 Encore.wav"));
        write_test_wav(&cd3.join("01 Finale.wav"));
        fs::write(cd1.join("cover.jpg"), &[]).unwrap(); // 0-byte corrupt cover -> must be rejected!
        let valid_bk_cover = cd2_bk.join("01_scan.bmp");
        let mut bmp_bytes = vec![0x42u8, 0x4D];
        bmp_bytes.resize(6000, 0x22);
        fs::write(&valid_bk_cover, &bmp_bytes).unwrap();

        // 2. Date-prefixed album under Pinyin artist folder: `1999.09 - 未知`
        let date_alb = artist_root.join("1999.09 - 未知 [港版]");
        fs::create_dir_all(&date_alb).unwrap();
        write_test_flac(&date_alb.join("01 Unknown.flac"));
        fs::write(date_alb.join("cover.jpg"), b"<html>404 Not Found</html>").unwrap();

        // 3. `群星.2012 - CONCERT YY ... CD1..CD2` sibling multi-disc merge
        let yy_root = tmp.path().join("CD分轨");
        let yy1 = yy_root.join("群星.2012 - CONCERT YY 黄伟文作品展演唱会 CD1【Wyman】【WAV+CUE】");
        let yy2 = yy_root.join("群星.2012 - CONCERT YY 黄伟文作品展演唱会 CD2【Wyman】【WAV+CUE】");
        fs::create_dir_all(&yy1).unwrap();
        fs::create_dir_all(&yy2).unwrap();
        write_test_wav(&yy1.join("01 Track1.wav"));
        write_test_wav(&yy2.join("01 Track2.wav"));

        // 4. Child disc subfolder matching parent normalized base
        let child_box = yy_root.join("陈奕迅 - 演唱会");
        let child_d1 = child_box.join("陈奕迅 - 演唱会 CD1");
        let child_d2 = child_box.join("陈奕迅 - 演唱会 CD2");
        fs::create_dir_all(&child_d1).unwrap();
        fs::create_dir_all(&child_d2).unwrap();
        write_test_wav(&child_d1.join("01 SongA.wav"));
        write_test_wav(&child_d2.join("01 SongB.wav"));

        // 5. Temp work dirs & partial sync files MUST be skipped in WalkDir
        let dl_tmp = yy_root.join("_hiresdesk_dl_task1");
        let stg_tmp = yy_root.join("_hiresdesk_staging_task2");
        let pw_tmp = yy_root.join("_hiresdesk_pwtry_task3");
        fs::create_dir_all(&dl_tmp).unwrap();
        fs::create_dir_all(&stg_tmp).unwrap();
        fs::create_dir_all(&pw_tmp).unwrap();
        write_test_wav(&dl_tmp.join("01 Skip.wav"));
        write_test_wav(&stg_tmp.join("01 Skip.wav"));
        write_test_wav(&pw_tmp.join("01 Skip.wav"));
        write_test_wav(&date_alb.join("02 Partial.flac.syncpart"));
        write_test_wav(&date_alb.join("03 Partial.wav.hirespart"));

        let summary = lib.scan_roots(&[yy_root.clone()]).unwrap();
        assert_eq!(summary.albums_count, 4, "expected 4 merged/clean albums");

        let albums = lib.list_albums_filtered(None, None, false).unwrap();
        // Verify sibling merge for `1314 容祖儿演唱会 CD1..CD3`
        let expected_1314_id = stable_md5_id(&format!(
            "multidisc|{}|{}",
            normalize_path_key_lexical(&artist_root),
            normalize_work_token("1314 容祖儿演唱会")
        ));
        let alb_1314 = albums
            .iter()
            .find(|a| a.id == expected_1314_id)
            .expect("1314 sibling multi-disc album must exist with deterministic ID");
        assert_eq!(alb_1314.title, "1314 容祖儿演唱会");
        assert_eq!(alb_1314.artist, "容祖儿");
        assert_eq!(alb_1314.track_count, 3);
        assert_eq!(alb_1314.folder_path, cd1.to_string_lossy().as_ref());
        assert_eq!(
            alb_1314.cover_path.as_deref(),
            Some(valid_bk_cover.to_string_lossy().as_ref()),
            "must skip 0-byte CD1 cover.jpg and discover valid BMP inside CD2/BK/"
        );
        let tracks_1314 = lib.get_album_tracks(&alb_1314.id).unwrap();
        let discs_1314: Vec<u32> = tracks_1314.iter().map(|t| t.disc_no).collect();
        assert_eq!(discs_1314, vec![1, 2, 3]);

        // Verify date-prefixed album artist inference & HTML cover rejection
        let alb_1999 = albums
            .iter()
            .find(|a| a.title == "未知")
            .expect("1999.09 - 未知 album must parse title cleanly");
        assert_eq!(alb_1999.artist, "容祖儿");
        assert_eq!(alb_1999.cover_path, None, "HTML cover must be rejected");
        assert_eq!(alb_1999.track_count, 1, "syncpart/hirespart files must be skipped");
        assert_eq!(extract_release_year("1999.09 - 未知", None, None, None), Some(1999));

        // Verify `群星.2012 - CONCERT YY ...` sibling merge
        let alb_yy = albums
            .iter()
            .find(|a| a.title == "CONCERT YY 黄伟文作品展演唱会")
            .expect("CONCERT YY sibling album must merge cleanly");
        assert_eq!(alb_yy.artist, "群星");
        assert_eq!(alb_yy.track_count, 2);

        // Verify SQL hires filter delegation returns only Hi-Res album (`date_alb` has 24/96 FLAC)
        let hires = lib.list_albums_filtered(Some("hires"), None, false).unwrap();
        assert_eq!(hires.len(), 1);
        assert_eq!(hires[0].id, alb_1999.id);

        // Verify safe deletion of sibling-merged album removes CD1..CD3 without deleting sibling `1999.09 - 未知`!
        let del = lib.delete_album(&alb_1314.id, true, None).unwrap();
        assert!(del.folder_removed);
        assert!(!cd1.exists() && !cd2.exists() && !cd3.exists());
        assert!(date_alb.is_dir(), "sibling album MUST remain untouched");
    }

    #[test]
    fn v5_resolve_album_artist_t2s_and_lead_collaboration_and_cover_magic() {
        // 1. T2S + >= 60% full artist
        assert_eq!(
            resolve_album_artist(
                &[],
                &[
                    "周杰倫".to_string(),
                    "周杰伦".to_string(),
                    "周杰伦".to_string(),
                    "费玉清".to_string(),
                    "温岚".to_string(),
                ],
                None,
                None,
                None,
            ),
            "周杰伦"
        );

        // 2. Collaboration splitting -> >= 60% lead artist
        assert_eq!(
            resolve_album_artist(
                &[],
                &[
                    "周杰伦".to_string(),
                    "周杰伦&梁心颐".to_string(),
                    "周杰倫 / 温岚".to_string(),
                    "周杰伦 feat. 费玉清".to_string(),
                    "其他歌手".to_string(),
                ],
                None,
                None,
                None,
            ),
            "周杰伦"
        );

        // 3. `dir_artist` preferred before `"Various Artists"`
        assert_eq!(
            resolve_album_artist(
                &[],
                &["A".to_string(), "B".to_string(), "C".to_string()],
                None,
                None,
                Some("群星"),
            ),
            "群星"
        );

        // 4. `infer_artist_from_parent_dir`
        assert_eq!(
            infer_artist_from_parent_dir(Path::new("/storage/external_sd/R-容祖儿（Joey Yung）/1999.09 - 未知")),
            Some("容祖儿".to_string())
        );
        assert_eq!(
            infer_artist_from_parent_dir(Path::new("/storage/external_sd/CD分轨/1999.09 - 未知")),
            None
        );

        // 5. `is_valid_cover_image_file` magic validation
        let tmp = TempDir::new().unwrap();
        let zero_p = tmp.path().join("zero.jpg");
        let html_p = tmp.path().join("html.jpg");
        let ad_p = tmp.path().join("ad.jpg");
        let png_p = tmp.path().join("ok.png");
        let webp_p = tmp.path().join("ok.webp");
        let bmp_p = tmp.path().join("ok.bmp");
        fs::write(&zero_p, &[]).unwrap();
        fs::write(&html_p, vec![b'<'; 1024]).unwrap();
        let mut ad_buf = APPLEDOUBLE_MAGIC.to_vec();
        ad_buf.resize(1024, 0);
        fs::write(&ad_p, ad_buf).unwrap();
        let mut png_buf = vec![0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A];
        png_buf.resize(1024, 0);
        fs::write(&png_p, png_buf).unwrap();
        let mut webp_buf = b"RIFF1234WEBP".to_vec();
        webp_buf.resize(1024, 0);
        fs::write(&webp_p, webp_buf).unwrap();
        let mut bmp_buf = vec![0x42, 0x4D];
        bmp_buf.resize(1024, 0);
        fs::write(&bmp_p, bmp_buf).unwrap();

        assert!(!is_valid_cover_image_file(&zero_p, 512));
        assert!(!is_valid_cover_image_file(&html_p, 512));
        assert!(!is_valid_cover_image_file(&ad_p, 512));
        assert!(is_valid_cover_image_file(&png_p, 512));
        assert!(is_valid_cover_image_file(&webp_p, 512));
        assert!(is_valid_cover_image_file(&bmp_p, 512));
    }

    #[test]
    fn v7_prune_preserves_offline_removable_microsd_and_virtual_sacd_embedded_cue_uris() {
        assert_eq!(SCANNER_RULE_EPOCH_NANOS_XOR, 0x6001_0007);

        let tmp = TempDir::new().unwrap();
        let db = Database::new_in_memory().unwrap();
        let lib = LibraryService::with_covers_dir(db.clone(), tmp.path().join("covers"));

        // 1. Existing album directory holding virtual `sacd-iso://` and `embedded-cue://` tracks
        let live_dir = tmp.path().join("virtual_containers");
        fs::create_dir_all(&live_dir).unwrap();
        let iso_file = live_dir.join("master.iso");
        let flac_file = live_dir.join("image.flac");
        fs::write(&iso_file, vec![0x69u8; 4096]).unwrap();
        write_test_flac(&flac_file);

        let iso_str = iso_file.to_string_lossy().into_owned();
        let flac_str = flac_file.to_string_lossy().into_owned();

        db.upsert_local_album(&LocalAlbum {
            id: "alb_virtual_keep".to_string(),
            title: "Virtual URI Master".to_string(),
            artist: "Keith Jarrett".to_string(),
            format_badge: "DSD64".to_string(),
            sample_rate: 2_822_400,
            bit_depth: 1,
            folder_path: live_dir.to_string_lossy().into_owned(),
            track_count: 3,
            total_duration_secs: 360.0,
            ..Default::default()
        })
        .unwrap();
        db.replace_album_tracks(
            "alb_virtual_keep",
            &[
                LocalTrack {
                    id: "tr_sacd_uri_1".to_string(),
                    album_id: "alb_virtual_keep".to_string(),
                    disc_no: 1,
                    track_no: 1,
                    title: "Part I".to_string(),
                    artist: "Keith Jarrett".to_string(),
                    file_path: format!("sacd-iso://{iso_str}#track=1"),
                    cue_path: Some("sacd-iso://track/1".to_string()),
                    duration_secs: 120.0,
                    format: "DSD64".to_string(),
                    sample_rate: 2_822_400,
                    bit_depth: 1,
                    channels: 2,
                    ..Default::default()
                },
                LocalTrack {
                    id: "tr_sacd_uri_2".to_string(),
                    album_id: "alb_virtual_keep".to_string(),
                    disc_no: 1,
                    track_no: 2,
                    title: "Part IIa".to_string(),
                    artist: "Keith Jarrett".to_string(),
                    file_path: format!("sacd-iso://?path={iso_str}#2"),
                    cue_path: Some("sacd-iso://track/2".to_string()),
                    duration_secs: 120.0,
                    format: "DSD64".to_string(),
                    sample_rate: 2_822_400,
                    bit_depth: 1,
                    channels: 2,
                    ..Default::default()
                },
                LocalTrack {
                    id: "tr_emb_cue_3".to_string(),
                    album_id: "alb_virtual_keep".to_string(),
                    disc_no: 1,
                    track_no: 3,
                    title: "Part IIb".to_string(),
                    artist: "Keith Jarrett".to_string(),
                    file_path: format!("embedded-cue://{flac_str}#track=3"),
                    cue_path: Some(format!("embedded-cue://{flac_str}")),
                    duration_secs: 120.0,
                    format: "FLAC".to_string(),
                    sample_rate: 96_000,
                    bit_depth: 24,
                    channels: 2,
                    ..Default::default()
                },
            ],
        )
        .unwrap();

        // 2. Album on an unmounted/ejected removable MicroSD card `/storage/9C33-6BBD/...`
        db.upsert_local_album(&LocalAlbum {
            id: "alb_offline_sd".to_string(),
            title: "Kind of Blue (MicroSD)".to_string(),
            artist: "Miles Davis".to_string(),
            format_badge: "DSD64".to_string(),
            sample_rate: 2_822_400,
            bit_depth: 1,
            folder_path: "/storage/9C33-6BBD/DSD/Miles Davis - Kind of Blue".to_string(),
            track_count: 1,
            total_duration_secs: 540.0,
            is_favorite: true,
            ..Default::default()
        })
        .unwrap();
        db.replace_album_tracks(
            "alb_offline_sd",
            &[LocalTrack {
                id: "tr_offline_sd_1".to_string(),
                album_id: "alb_offline_sd".to_string(),
                disc_no: 1,
                track_no: 1,
                title: "So What".to_string(),
                artist: "Miles Davis".to_string(),
                file_path: "/storage/9C33-6BBD/DSD/Miles Davis - Kind of Blue/01 So What.dsf"
                    .to_string(),
                duration_secs: 540.0,
                format: "DSD64".to_string(),
                sample_rate: 2_822_400,
                bit_depth: 1,
                channels: 2,
                is_favorite: true,
                ..Default::default()
            }],
        )
        .unwrap();
        let pl = lib.create_playlist("MicroSD Reference").unwrap();
        lib.add_to_playlist(&pl.id, "tr_offline_sd_1").unwrap();

        // 3. Deleted local album on a mounted local temp dir -> MUST still be pruned
        let missing_local_dir = tmp.path().join("deleted_internal_album");
        db.upsert_local_album(&LocalAlbum {
            id: "alb_deleted_local".to_string(),
            title: "Deleted Internal".to_string(),
            artist: "Artist".to_string(),
            format_badge: "FLAC".to_string(),
            sample_rate: 44_100,
            bit_depth: 16,
            folder_path: missing_local_dir.to_string_lossy().into_owned(),
            track_count: 1,
            total_duration_secs: 100.0,
            ..Default::default()
        })
        .unwrap();

        let pruned = lib.prune_missing_entries().unwrap();
        assert_eq!(pruned.removed_albums, 1);
        assert!(db.get_local_album("alb_deleted_local").unwrap().is_none());

        // Offline MicroSD album, track, favorite, and playlist entry MUST remain 100% intact!
        assert!(db.get_local_album("alb_offline_sd").unwrap().is_some());
        assert!(db.get_local_track("tr_offline_sd_1").unwrap().is_some());
        assert_eq!(lib.get_playlist_tracks(&pl.id).unwrap().len(), 1);

        // Virtual `sacd-iso://` & `embedded-cue://` tracks with live physical backing files MUST survive!
        assert_eq!(lib.get_album_tracks("alb_virtual_keep").unwrap().len(), 3);
    }
}
