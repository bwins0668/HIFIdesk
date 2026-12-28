//! HiResDesk Android DAP v6.0 — Full-Library Exact & Similar Deduplication + Audiophile Quality
//! Wash Engine (Pure-Rust port of the desktop `src-tauri/src/audio/full_dedup.rs`).
//!
//! Redline #0 guarantee:
//! - Strictly offline library metadata, fast 3-window file fingerprinting, Union-Find (`O(N)`)
//!   clustering, and SQLite/filesystem cleanup governance — zero EQ, zero DSP, zero signal coloration.
//! - Bulk SQLite loading (`list_local_albums`, `list_all_local_tracks`, `load_local_probe_cache_map`)
//!   with zero N+1 queries.
//! - Version-qualifier safety guard strictly isolates `Instrumental` / `Acoustic` / `Remix` /
//!   `Demo` / `Radio Edit` / language editions from plain Studio masters. `Live` recordings are
//!   isolated too, unless [`DedupScanOptions::prefer_original_drop_live`] is set, in which case live
//!   takes are grouped with their studio original (`match_kind == "live_variant"`) and always
//!   ranked behind every non-live member so the studio original is the recommended keep.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use md5::{Digest, Md5};
use crate::SafeRegex;
use once_cell::sync::Lazy;
use regex::Regex;
use serde::{Deserialize, Serialize};
use walkdir::WalkDir;

use crate::audio::scanner::{
    decode_html_entities_text, extract_physical_path_from_uri_or_path, is_junk_directory_name,
    is_junk_filename, is_supported_audio_file, LibraryService,
};
use crate::audio::AudioEngineCoordinator;
use crate::db::Database;
use crate::error::{AppError, AppResult};
use crate::models::{LocalAlbum, LocalTrack};

/// Event name emitted during full-library deduplication scanning.
pub const DEDUP_SCAN_PROGRESS_EVENT: &str = "library:dedup-progress";

/// Minimum standalone file size (bytes) eligible for 3-window binary content fingerprinting.
pub(crate) const MIN_FINGERPRINT_FILE_BYTES: u64 = 4096;

/// Window byte length (32 KiB) sampled at head, midpoint, and tail during fast file hashing.
const FINGERPRINT_WINDOW_BYTES: usize = 32 * 1024;

/// Maximum bucket cardinality for fuzzy 2-gram candidate pairing to bound runtime.
pub(crate) const MAX_FUZZY_BUCKET_LEN: usize = 64;

/// Duration tolerance (seconds) applied when exactly one side of a candidate pair is a live take
/// and [`DedupScanOptions::prefer_original_drop_live`] is enabled.
pub const LIVE_VARIANT_DURATION_TOLERANCE_SECS: f64 = 75.0;

/// Quality tiers: DSD > 24/32-bit hi-res PCM (ranked by rate) > 16-bit lossless > lossy.
const TIER_DSD: u64 = 30_000_000;
const TIER_HIRES_PCM: u64 = 10_000_000;
const TIER_CD_LOSSLESS: u64 = 5_000_000;
const TIER_LOSSY: u64 = 1_000_000;
/// Base score for upsampled / padded sources (below every genuine lossless tier, above lossy).
const TIER_UPSAMPLED: u64 = 4_000_000;

// ============================================================================
// Cancellation Token, Scan Options & Public IPC DTOs
// ============================================================================

/// Thread-safe cooperative cancellation token for full-library deduplication scans.
#[derive(Debug, Clone, Default)]
pub struct DedupScanCancelToken {
    cancelled: Arc<AtomicBool>,
}

impl DedupScanCancelToken {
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

fn default_true() -> bool {
    true
}

/// Scan behaviour switches (JSON camelCase: `includeSimilar`, `preferOriginalDropLive`,
/// `includeStandaloneLive`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DedupScanOptions {
    /// Enable fuzzy 2-gram track matching and tracklist-Jaccard album matching.
    #[serde(default = "default_true")]
    pub include_similar: bool,
    /// Group live takes with their studio original and always recommend the studio original.
    #[serde(default = "default_true")]
    pub prefer_original_drop_live: bool,
    /// Emit ungrouped live tracks / albums as 1-member `"standalone_live"` groups.
    #[serde(default)]
    pub include_standalone_live: bool,
}

impl Default for DedupScanOptions {
    fn default() -> Self {
        Self {
            include_similar: true,
            prefer_original_drop_live: true,
            include_standalone_live: false,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DedupScanProgressEvent {
    pub running: bool,
    pub stage: String,
    pub done: u32,
    pub total: u32,
    pub groups_found: u32,
    pub recoverable_bytes: u64,
    pub progress: f64,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DedupTrackMember {
    pub track: LocalTrack,
    pub album_title: String,
    pub folder_path: String,
    pub size_bytes: u64,
    pub quality_score: u64,
    pub recommended_keep: bool,
    pub shared_backing: bool,
    pub has_cover: bool,
    /// Live take detected from track title, album title or folder name.
    pub is_live: bool,
    /// Genuine lossless/DSD master (not lossy, not tagged upsample / 升频 / padded).
    pub is_native_master: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DedupTrackGroup {
    pub group_key: String,
    pub display_title: String,
    pub display_artist: String,
    /// `"exact"` | `"upgrade"` | `"similar"` | `"live_variant"` | `"standalone_live"`
    pub match_kind: String,
    pub similarity: f32,
    pub recoverable_bytes: u64,
    pub members: Vec<DedupTrackMember>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DedupAlbumMember {
    pub album: LocalAlbum,
    pub quality_score: u64,
    pub total_bytes: u64,
    pub recommended_keep: bool,
    /// Live edition detected from album title or folder name.
    pub is_live: bool,
    /// Genuine lossless/DSD master (not lossy, not tagged upsample / 升频 / padded).
    pub is_native_master: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DedupAlbumGroup {
    pub group_key: String,
    pub normalized_title: String,
    pub display_title: String,
    pub artist: String,
    /// `"exact"` | `"upgrade"` | `"similar"` | `"live_variant"` | `"standalone_live"`
    pub match_kind: String,
    pub similarity: f32,
    pub recoverable_bytes: u64,
    pub editions: Vec<DedupAlbumMember>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FullLibraryDedupReport {
    pub track_groups: Vec<DedupTrackGroup>,
    pub album_groups: Vec<DedupAlbumGroup>,
    pub scanned_tracks: u32,
    pub scanned_albums: u32,
    pub track_recoverable_bytes: u64,
    pub album_recoverable_bytes: u64,
    pub include_similar: bool,
    pub prefer_original_drop_live: bool,
    pub include_standalone_live: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DedupCleanupPair {
    pub delete_id: String,
    #[serde(default)]
    pub keep_id: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DedupCleanupRequest {
    /// `"tracks"` | `"albums"`
    pub target_kind: String,
    pub items: Vec<DedupCleanupPair>,
    #[serde(default)]
    pub delete_files: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DedupCleanupResult {
    pub deleted_tracks: u32,
    pub deleted_albums: u32,
    pub files_deleted: u32,
    pub freed_bytes: u64,
    pub migrated_favorites: u32,
    pub migrated_playlist_entries: u32,
    /// `1` when the library service preserved a shared CUE/ISO backing file, else `0`.
    #[serde(default)]
    pub shared_cue_preserved: u32,
    pub deleted_track_ids: Vec<String>,
    pub deleted_album_ids: Vec<String>,
}

// ============================================================================
// Audiophile Quality Scoring
// ============================================================================

#[inline]
fn lossy_tier_score(bitrate_kbps: u32) -> u64 {
    TIER_LOSSY.saturating_add((bitrate_kbps.min(2_000) as u64) * 100)
}

/// Lossless PCM scoring: 24/32-bit sources form the hi-res tier ranked primarily by sample rate;
/// 16-bit (or unknown depth) lossless sits in the CD tier.
#[inline]
fn pcm_lossless_tier_score(bit_depth: u16, sample_rate: u32, bitrate_kbps: u32) -> u64 {
    let sr = sample_rate.min(1_536_000) as u64;
    let br = bitrate_kbps.min(20_000) as u64;
    if bit_depth >= 24 {
        let bd_bonus: u64 = if bit_depth >= 32 { 2_000 } else { 1_000 };
        TIER_HIRES_PCM
            .saturating_add(sr.saturating_mul(10))
            .saturating_add(bd_bonus)
            .saturating_add(br)
    } else {
        TIER_CD_LOSSLESS.saturating_add(sr).saturating_add(br)
    }
}

/// Ranking score with the upsample / padded penalty applied (relative order among upsampled
/// sources is preserved, but every upsampled source ranks below genuine lossless).
#[inline]
fn rank_quality_score(quality_score: u64, is_upsampled: bool) -> u64 {
    if is_upsampled {
        TIER_UPSAMPLED.saturating_add(quality_score / 100)
    } else {
        quality_score
    }
}

/// Compute an audiophile resolution & codec tier score for a single [`LocalTrack`].
///
/// Tier hierarchy (strictly ordered, never overlapping):
/// - DSD (`DSD512 > DSD256 > DSD128 > DSD64`): `30_000_000 + dsd_rate`
/// - Hi-res PCM (`>= 24-bit`): `10_000_000 + sample_rate * 10 + depth_bonus + kbps`
/// - 16-bit lossless: `5_000_000 + sample_rate + kbps`
/// - Lossy (`MP3`, `AAC`, `M4A`, `OGG`, `OPUS`, `WMA`): `1_000_000 + kbps * 100`
pub fn compute_audiophile_track_quality_score(track: &LocalTrack) -> u64 {
    let fmt_upper = resolve_effective_format_upper(&track.format, &track.file_path);

    if is_dsd_format_or_rate(&fmt_upper, track.sample_rate) {
        let dsd_sr = infer_dsd_sample_rate(&fmt_upper, track.sample_rate);
        return TIER_DSD.saturating_add(dsd_sr as u64);
    }

    if is_lossy_format_label(&fmt_upper) {
        return lossy_tier_score(track.bitrate_kbps);
    }

    if is_lossless_pcm_format_label(&fmt_upper) || track.bit_depth >= 16 {
        return pcm_lossless_tier_score(track.bit_depth, track.sample_rate, track.bitrate_kbps);
    }

    lossy_tier_score(track.bitrate_kbps)
}

/// Compute an audiophile resolution & codec tier score for a [`LocalAlbum`].
pub fn compute_audiophile_album_quality_score(album: &LocalAlbum) -> u64 {
    let badge_upper = album.format_badge.trim().to_ascii_uppercase();

    if is_dsd_format_or_rate(&badge_upper, album.sample_rate) {
        let dsd_sr = infer_dsd_sample_rate(&badge_upper, album.sample_rate);
        return TIER_DSD.saturating_add(dsd_sr as u64);
    }

    if is_lossy_badge_label(&badge_upper) {
        let parsed_kbps = parse_kbps_from_badge(&badge_upper).unwrap_or(0);
        return lossy_tier_score(parsed_kbps);
    }

    let (parsed_bd, parsed_sr) = parse_pcm_bits_and_rate(&badge_upper);
    let sr = if album.sample_rate > 0 {
        album.sample_rate
    } else {
        parsed_sr
    };
    let mut bd = if album.bit_depth > 0 {
        album.bit_depth
    } else {
        parsed_bd
    };
    if bd == 0 && sr > 0 {
        bd = if sr > 48_000 { 24 } else { 16 };
    }

    if is_lossless_badge_label(&badge_upper) || bd > 0 || sr > 0 {
        let eff_bd = if bd > 0 { bd } else { 16 };
        let eff_sr = if sr > 0 { sr } else { 44_100 };
        return pcm_lossless_tier_score(eff_bd, eff_sr, 0);
    }

    0
}

// ============================================================================
// Live / Upsample Detection
// ============================================================================

/// Latin phrases that mark a live recording anywhere in a label (word-boundary safe, so
/// `alive` / `deliver` / `oliver` / `concerto` never match).
const LIVE_LATIN_PHRASES: &[&str] = &[
    "live at",
    "live in",
    "live from",
    "live version",
    "live ver",
    "live edition",
    "live recording",
    "in concert",
    "concert",
    "unplugged",
];

/// CJK phrases (matched after Traditional/Shinjitai folding, plus unfolded `館` variants).
const LIVE_CJK_PHRASES: &[&str] = &[
    "现场", "现场版", "演唱会", "音乐会", "武道馆", "武道館", "红馆", "红館", "拉阔", "ライブ",
];

static RE_LIVE_SEGMENT: SafeRegex = SafeRegex::new(|| {
    Regex::new(r"^live(?:\s*'?\d{2,4}(?:\s*-\s*\d{2,4})?)?$").ok()
});

/// Returns `true` when a track title, album title or folder name denotes a live recording.
///
/// Matches `live`, `现场`, `现场版`, `演唱会`, `音乐会`, `concert`, `武道馆`, `红馆`, `拉阔`,
/// `unplugged` on word / phrase boundaries (UTF-8 char-boundary safe). A bare `live` token only
/// counts as a qualifier — bracketed (`(Live)`, `[Live at Budokan]`), as a trailing suffix
/// (`晴天 - Live`), as a delimiter-separated segment (`Artist - Live - 2004`) or as a leading
/// `Live at/in/from ...` phrase — so studio titles like `Live Forever` are not flagged.
pub fn is_live_label(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return false;
    }
    let folded = fold_cjk_and_fullwidth(trimmed);
    if LIVE_CJK_PHRASES.iter().any(|p| folded.contains(p)) {
        return true;
    }
    if contains_word_or_phrase(&folded, LIVE_LATIN_PHRASES) {
        return true;
    }
    if has_cjk_adjacent_live_token(&folded) {
        return true;
    }
    let (_base, qualifier) = normalize_title_and_qualifier(trimmed);
    if qualifier_has_live_tag(&qualifier) {
        return true;
    }
    folded
        .split(|c: char| matches!(c, '-' | '_' | '|' | '/' | '(' | ')' | '[' | ']' | '{' | '}' | ',' | '~'))
        .map(str::trim)
        .any(|seg| !seg.is_empty() && RE_LIVE_SEGMENT.is_match(seg))
}

/// Returns `true` when a label is tagged as an upsampled / padded (fake hi-res) source.
pub fn is_upsampled_label(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return false;
    }
    let folded = fold_cjk_and_fullwidth(trimmed);
    contains_word_or_phrase(
        &folded,
        &[
            "upsample",
            "upsampled",
            "upsampling",
            "up-sample",
            "up-sampled",
            "up sampled",
            "upscaled",
            "upconvert",
            "upconverted",
            "padded",
            "zero padded",
            "fake hi-res",
            "fake hires",
        ],
    ) || folded.contains("升频")
        || folded.contains("升頻")
        || folded.contains("伪hi-res")
        || folded.contains("假hi-res")
}

/// `live` glued to CJK text (`晴天live版`): ASCII word boundaries on both sides and at least one
/// neighbour is a non-ASCII (multi-byte UTF-8) character.
fn has_cjk_adjacent_live_token(folded: &str) -> bool {
    let bytes = folded.as_bytes();
    let mut from = 0usize;
    while let Some(rel) = folded.get(from..).and_then(|t| t.find("live")) {
        let start = from + rel;
        let end = start + 4;
        let left = if start == 0 { None } else { Some(bytes[start - 1]) };
        let right = bytes.get(end).copied();
        let left_ok = left.map_or(true, |b| !b.is_ascii_alphanumeric());
        let right_ok = right.map_or(true, |b| !b.is_ascii_alphanumeric());
        let touches_non_ascii =
            left.is_some_and(|b| b >= 0x80) || right.is_some_and(|b| b >= 0x80);
        if left_ok && right_ok && touches_non_ascii {
            return true;
        }
        from = end;
    }
    false
}

#[inline]
fn qualifier_has_live_tag(qualifier: &str) -> bool {
    qualifier
        .split('+')
        .any(|t| t == "live" || t == "unplugged")
}

/// Build the version-qualifier isolation key used for bucketing.
///
/// - `prefer_original_drop_live == true`: `live` / `unplugged` are removed so live takes can be
///   grouped with the studio original (instrumental / remix / demo / acoustic / radio edit /
///   language variants stay isolated).
/// - `prefer_original_drop_live == false`: any live take (detected from title, album or folder)
///   carries an explicit `live` tag so it never merges with a studio master.
fn isolation_qualifier_key(raw_qualifier: &str, is_live: bool, prefer_original_drop_live: bool) -> String {
    let mut tags: Vec<&str> = raw_qualifier
        .split('+')
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .filter(|t| !(prefer_original_drop_live && (*t == "live" || *t == "unplugged")))
        .collect();
    if !prefer_original_drop_live && is_live && !tags.contains(&"live") {
        tags.push("live");
    }
    tags.sort_unstable();
    tags.dedup();
    tags.join("+")
}

/// Last path segment of a folder / file path (`/` or `\` separated), or empty.
fn path_leaf_name(raw: &str) -> String {
    let normalized = raw.trim().replace('\\', "/");
    normalized
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap_or("")
        .to_string()
}

/// Parent folder leaf of a (possibly URI-wrapped) track file path.
fn track_parent_folder_name(file_path: &str) -> String {
    let phys = extract_physical_path_from_uri_or_path(file_path);
    phys.parent()
        .and_then(|p| p.file_name())
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn track_file_stem(file_path: &str) -> String {
    let phys = extract_physical_path_from_uri_or_path(file_path);
    phys.file_stem()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn hex_digest(digest: &[u8; 16]) -> String {
    let mut out = String::with_capacity(32);
    for b in digest {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

// ============================================================================
// Core Full-Library Deduplication & Quality Wash Scanner
// ============================================================================

/// Backward-compatible wrapper: [`scan_full_library_dedup_with_options`] with
/// `include_similar` and the remaining [`DedupScanOptions`] defaults.
pub fn scan_full_library_dedup<F>(
    db: &Database,
    include_similar: bool,
    cancel: &DedupScanCancelToken,
    on_progress: F,
) -> AppResult<FullLibraryDedupReport>
where
    F: Fn(DedupScanProgressEvent),
{
    let opts = DedupScanOptions {
        include_similar,
        ..DedupScanOptions::default()
    };
    scan_full_library_dedup_with_options(db, opts, cancel, on_progress)
}

/// Scan the entire local library for exact byte duplicates, multi-resolution upgrade/wash
/// candidates, live variants and (optionally) fuzzy similar tracks and albums.
pub fn scan_full_library_dedup_with_options<F>(
    db: &Database,
    opts: DedupScanOptions,
    cancel: &DedupScanCancelToken,
    on_progress: F,
) -> AppResult<FullLibraryDedupReport>
where
    F: Fn(DedupScanProgressEvent),
{
    check_cancel(cancel, &on_progress, 0, 0)?;

    on_progress(DedupScanProgressEvent {
        running: true,
        stage: "loading".to_string(),
        done: 0,
        total: 0,
        groups_found: 0,
        recoverable_bytes: 0,
        progress: 5.0,
        message: "正在批量读取本地曲库索引与文件大小缓存...".to_string(),
    });

    // Bulk SQLite reads (strictly zero N+1 SQLite queries; 2-column probe size map skips 25 MB meta_json)
    let albums = db.list_local_albums(None, None, false)?;
    let tracks = db.list_all_local_tracks(None, None)?;
    let raw_probe_sizes = db.load_probe_file_sizes_map().unwrap_or_default();

    let scanned_tracks = tracks.len().min(u32::MAX as usize) as u32;
    let scanned_albums = albums.len().min(u32::MAX as usize) as u32;

    check_cancel(cancel, &on_progress, 0, scanned_tracks)?;

    let mut probe_size_map: HashMap<String, u64> =
        HashMap::with_capacity(raw_probe_sizes.len().saturating_mul(2));
    for (raw_path, sz) in raw_probe_sizes {
        if sz > 0 {
            let fast_key = fast_lexical_path_key(&raw_path);
            if !fast_key.is_empty() {
                probe_size_map.insert(fast_key, sz);
            }
            probe_size_map.insert(raw_path, sz);
        }
    }

    let album_map: HashMap<&str, &LocalAlbum> =
        albums.iter().map(|a| (a.id.as_str(), a)).collect();

    // Count physical backing file sharing & total duration per physical path
    let mut backing_track_counts: HashMap<String, usize> = HashMap::with_capacity(tracks.len());
    let mut backing_total_durations: HashMap<String, f64> = HashMap::with_capacity(tracks.len());
    let track_backing_keys: Vec<String> = tracks
        .iter()
        .map(|t| {
            let key = fast_lexical_path_key(&t.file_path);
            if !key.is_empty() && !is_virtual_sacd_uri(&t.file_path) {
                *backing_track_counts.entry(key.clone()).or_insert(0) += 1;
                let dur = clean_duration(t.duration_secs);
                if dur > 0.0 {
                    *backing_total_durations.entry(key.clone()).or_insert(0.0) += dur;
                }
            }
            key
        })
        .collect();

    // Resolve physical bytes once per distinct backing file (probe_cache first -> fs::metadata fallback)
    let mut backing_physical_bytes: HashMap<String, u64> =
        HashMap::with_capacity(backing_track_counts.len());
    for (idx, track) in tracks.iter().enumerate() {
        let bkey = &track_backing_keys[idx];
        if bkey.is_empty() || is_virtual_sacd_uri(&track.file_path) {
            continue;
        }
        if backing_physical_bytes.contains_key(bkey) {
            continue;
        }
        let size = lookup_physical_file_size(&track.file_path, bkey, &probe_size_map);
        backing_physical_bytes.insert(bkey.clone(), size);
    }

    on_progress(DedupScanProgressEvent {
        running: true,
        stage: "normalizing".to_string(),
        done: 0,
        total: scanned_tracks,
        groups_found: 0,
        recoverable_bytes: 0,
        progress: 22.0,
        message: "正在标准化艺人/曲名繁简变体并提取录音版本标签...".to_string(),
    });

    // Precompute normalized metadata, version qualifiers, live flags, quality scores, byte slices
    let mut prepared_tracks: Vec<PreparedTrack> = Vec::with_capacity(tracks.len());
    let mut album_flag_cache: HashMap<String, (bool, bool)> = HashMap::new();
    for (idx, track) in tracks.into_iter().enumerate() {
        if idx % 2048 == 0 {
            check_cancel(cancel, &on_progress, idx as u32, scanned_tracks)?;
        }

        let bkey = track_backing_keys[idx].clone();
        let shared_count = if bkey.is_empty() {
            0
        } else {
            backing_track_counts.get(&bkey).copied().unwrap_or(0)
        };
        let is_virtual = is_virtual_sacd_uri(&track.file_path);
        let shared_backing = is_virtual || shared_count > 1;
        let phys_bytes = if is_virtual || bkey.is_empty() {
            0
        } else {
            backing_physical_bytes.get(&bkey).copied().unwrap_or(0)
        };

        let size_bytes = if !shared_backing {
            phys_bytes
        } else if phys_bytes == 0 {
            0
        } else {
            let tot_dur = backing_total_durations.get(&bkey).copied().unwrap_or(0.0);
            let tr_dur = clean_duration(track.duration_secs);
            if tot_dur > 0.0 && tr_dur > 0.0 {
                (((phys_bytes as f64) * (tr_dur / tot_dur)).round() as u64).min(phys_bytes)
            } else if shared_count > 0 {
                phys_bytes / (shared_count as u64)
            } else {
                0
            }
        };

        let album_opt = album_map.get(track.album_id.as_str()).copied();
        let album_title = album_opt.map(|a| a.title.clone()).unwrap_or_default();
        let folder_path = album_opt.map(|a| a.folder_path.clone()).unwrap_or_default();
        let has_cover = track
            .cover_path
            .as_deref()
            .is_some_and(|p| !p.trim().is_empty())
            || album_opt
                .and_then(|a| a.cover_path.as_deref())
                .is_some_and(|p| !p.trim().is_empty());

        let (album_live, album_upsampled) = if album_opt.is_some() {
            *album_flag_cache
                .entry(track.album_id.clone())
                .or_insert_with(|| {
                    let folder_label = if folder_path.trim().is_empty() {
                        track_parent_folder_name(&track.file_path)
                    } else {
                        path_leaf_name(&folder_path)
                    };
                    (
                        is_live_label(&album_title) || is_live_label(&folder_label),
                        is_upsampled_label(&album_title) || is_upsampled_label(&folder_label),
                    )
                })
        } else {
            let folder_label = track_parent_folder_name(&track.file_path);
            (is_live_label(&folder_label), is_upsampled_label(&folder_label))
        };
        let is_live = album_live || is_live_label(&track.title);
        let is_upsampled = album_upsampled
            || is_upsampled_label(&track.title)
            || is_upsampled_label(&track_file_stem(&track.file_path));

        let artist_profile = normalize_artist_profile(&track.artist);
        let (raw_norm_title, raw_qualifier) = normalize_title_and_qualifier(&track.title);
        let norm_title =
            strip_redundant_leading_artist(&raw_norm_title, &artist_profile.full_norm);
        let qualifier =
            isolation_qualifier_key(&raw_qualifier, is_live, opts.prefer_original_drop_live);
        let quality_score = compute_audiophile_track_quality_score(&track);
        let rank_score = rank_quality_score(quality_score, is_upsampled);
        let is_native_master = !is_upsampled && quality_score >= TIER_CD_LOSSLESS;
        let dur_secs = clean_duration(track.duration_secs);

        prepared_tracks.push(PreparedTrack {
            track,
            album_title,
            folder_path,
            backing_key: bkey,
            physical_bytes: phys_bytes,
            size_bytes,
            quality_score,
            rank_score,
            shared_backing,
            has_cover,
            artist_profile,
            norm_title,
            qualifier,
            dur_secs,
            is_live,
            is_native_master,
        });
    }

    check_cancel(cancel, &on_progress, scanned_tracks, scanned_tracks)?;

    on_progress(DedupScanProgressEvent {
        running: true,
        stage: "clustering_tracks".to_string(),
        done: scanned_tracks,
        total: scanned_tracks,
        groups_found: 0,
        recoverable_bytes: 0,
        progress: 50.0,
        message: "正在执行文件指纹与多规格音源聚类分析...".to_string(),
    });

    let (track_groups, track_recoverable_bytes) = cluster_library_tracks(
        &prepared_tracks,
        &backing_track_counts,
        &opts,
        cancel,
        &on_progress,
    )?;

    check_cancel(cancel, &on_progress, scanned_tracks, scanned_tracks)?;

    on_progress(DedupScanProgressEvent {
        running: true,
        stage: "clustering_albums".to_string(),
        done: scanned_tracks,
        total: scanned_tracks,
        groups_found: track_groups.len() as u32,
        recoverable_bytes: track_recoverable_bytes,
        progress: 82.0,
        message: "正在聚类重复与可洗版多版本专辑...".to_string(),
    });

    let (album_groups, album_recoverable_bytes) = cluster_library_albums(
        albums,
        &prepared_tracks,
        &opts,
        cancel,
        &on_progress,
    )?;

    let total_groups = (track_groups.len() + album_groups.len()).min(u32::MAX as usize) as u32;
    let headline_recoverable = track_recoverable_bytes.max(album_recoverable_bytes);

    on_progress(DedupScanProgressEvent {
        running: false,
        stage: "completed".to_string(),
        done: scanned_tracks,
        total: scanned_tracks,
        groups_found: total_groups,
        recoverable_bytes: headline_recoverable,
        progress: 100.0,
        message: format!(
            "去重扫描完成：发现 {} 组曲目，{} 组多版本专辑",
            track_groups.len(),
            album_groups.len()
        ),
    });

    Ok(FullLibraryDedupReport {
        track_groups,
        album_groups,
        scanned_tracks,
        scanned_albums,
        track_recoverable_bytes,
        album_recoverable_bytes,
        include_similar: opts.include_similar,
        prefer_original_drop_live: opts.prefer_original_drop_live,
        include_standalone_live: opts.include_standalone_live,
    })
}

// ============================================================================
// Seamless Upgrade Migration & Physical/DB Cleanup Execution
// ============================================================================

/// Execute deduplication cleanup for `"tracks"` or `"albums"`.
///
/// - Only ids listed in `req.items` are deleted; ids the user unchecked are simply absent.
/// - Any id that appears as a `keep_id` anywhere in the request, or whose `delete_id == keep_id`,
///   is never deleted.
/// - Favorites and playlist membership migrate to the keep target before deletion (album mode
///   matches tracks by normalized title / qualifier, then disc+track number).
/// - Physical bytes are measured before deletion and summed for the paths the library service
///   reports as deleted.
pub fn execute_dedup_cleanup(
    lib: &LibraryService,
    db: &Database,
    audio: &AudioEngineCoordinator,
    req: &DedupCleanupRequest,
) -> AppResult<DedupCleanupResult> {
    let kind = req.target_kind.trim().to_ascii_lowercase();
    if kind != "tracks" && kind != "albums" {
        return Err(AppError::InvalidInput(format!(
            "无效的去重清理类型 '{}': 仅支持 'tracks' 或 'albums'",
            req.target_kind
        )));
    }
    let tracks_mode = kind == "tracks";

    // Collect protected keep_ids (ignoring self-referential delete_id == keep_id)
    let mut protected_keep_ids: HashSet<String> = HashSet::new();
    for pair in &req.items {
        let del = pair.delete_id.trim();
        if let Some(keep) = pair
            .keep_id
            .as_deref()
            .map(str::trim)
            .filter(|k| !k.is_empty())
        {
            if keep != del {
                protected_keep_ids.insert(keep.to_string());
            }
        }
    }

    // Deduplicate delete_ids while never deleting a self-kept or protected keep_id
    let mut seen_deletes: HashSet<String> = HashSet::with_capacity(req.items.len());
    let mut cleaned_pairs: Vec<(String, Option<String>)> = Vec::with_capacity(req.items.len());
    for pair in &req.items {
        let del = pair.delete_id.trim();
        if del.is_empty() {
            continue;
        }
        let keep_opt = pair
            .keep_id
            .as_deref()
            .map(str::trim)
            .filter(|k| !k.is_empty())
            .map(str::to_string);
        if keep_opt.as_deref() == Some(del) || protected_keep_ids.contains(del) {
            continue;
        }
        let del_owned = del.to_string();
        if seen_deletes.insert(del_owned.clone()) {
            cleaned_pairs.push((del_owned, keep_opt));
        }
    }

    // Album mode with physical deletion: never delete an album folder that physically contains a
    // protected keep album folder (nested editions such as `Album/24-96`).
    if !tracks_mode && req.delete_files && !protected_keep_ids.is_empty() {
        let mut keep_folder_keys: Vec<String> = Vec::with_capacity(protected_keep_ids.len());
        for kid in &protected_keep_ids {
            if let Some(ka) = db.get_local_album(kid)? {
                let k = fast_lexical_path_key(&ka.folder_path);
                if !k.is_empty() {
                    keep_folder_keys.push(k);
                }
            }
        }
        let mut retained: Vec<(String, Option<String>)> = Vec::with_capacity(cleaned_pairs.len());
        for (del_aid, keep_opt) in cleaned_pairs {
            let contains_keep = match db.get_local_album(&del_aid)? {
                Some(da) => {
                    let dk = fast_lexical_path_key(&da.folder_path);
                    !dk.is_empty() && {
                        let prefix = format!("{dk}/");
                        keep_folder_keys.iter().any(|k| k.starts_with(&prefix))
                    }
                }
                None => false,
            };
            if !contains_keep {
                retained.push((del_aid, keep_opt));
            }
        }
        cleaned_pairs = retained;
    }

    if cleaned_pairs.is_empty() {
        return Ok(DedupCleanupResult::default());
    }

    let has_any_keep = cleaned_pairs.iter().any(|(_, k)| k.is_some());
    let playlists = if has_any_keep {
        db.list_playlists()?
    } else {
        Vec::new()
    };
    let mut playlist_members: HashMap<String, HashSet<String>> =
        HashMap::with_capacity(playlists.len());
    for pl in &playlists {
        let pts = db.get_playlist_tracks(&pl.id)?;
        let set: HashSet<String> = pts.into_iter().map(|t| t.id).collect();
        playlist_members.insert(pl.id.clone(), set);
    }

    let mut migrated_favorites: u32 = 0;
    let mut migrated_playlist_entries: u32 = 0;
    let mut touched_playlists: HashSet<String> = HashSet::new();
    let mut newly_favorited_tracks: HashSet<String> = HashSet::new();

    if tracks_mode {
        for (del_id, keep_opt) in &cleaned_pairs {
            let Some(keep_id) = keep_opt.as_ref() else {
                continue;
            };
            let (Some(del_track), Some(keep_track)) =
                (db.get_local_track(del_id)?, db.get_local_track(keep_id)?)
            else {
                continue;
            };

            if del_track.is_favorite
                && !keep_track.is_favorite
                && newly_favorited_tracks.insert(keep_id.clone())
            {
                db.set_tracks_favorite_batch(std::slice::from_ref(keep_id), true)?;
                migrated_favorites = migrated_favorites.saturating_add(1);
            }

            let added = migrate_playlist_membership(
                db,
                &playlists,
                del_id,
                keep_id,
                &mut playlist_members,
                &mut touched_playlists,
            )?;
            migrated_playlist_entries = migrated_playlist_entries.saturating_add(added);
        }
    } else {
        let mut newly_favorited_albums: HashSet<String> = HashSet::new();

        for (del_aid, keep_opt) in &cleaned_pairs {
            let Some(keep_aid) = keep_opt.as_ref() else {
                continue;
            };
            let (Some(del_album), Some(keep_album)) =
                (db.get_local_album(del_aid)?, db.get_local_album(keep_aid)?)
            else {
                continue;
            };

            if del_album.is_favorite
                && !keep_album.is_favorite
                && newly_favorited_albums.insert(keep_aid.clone())
            {
                db.set_albums_favorite_batch(std::slice::from_ref(keep_aid), true)?;
                migrated_favorites = migrated_favorites.saturating_add(1);
            }

            let del_tracks = db.get_album_tracks(del_aid)?;
            let keep_tracks = db.get_album_tracks(keep_aid)?;
            if del_tracks.is_empty() || keep_tracks.is_empty() {
                continue;
            }
            let keep_norm: Vec<(String, String, &LocalTrack)> = keep_tracks
                .iter()
                .map(|kt| {
                    let (nt, q) = normalize_title_and_qualifier(&kt.title);
                    (nt, q, kt)
                })
                .collect();

            for dt in &del_tracks {
                let Some(matched_kt) = find_matching_keep_album_track(dt, &keep_norm) else {
                    continue;
                };
                if matched_kt.id == dt.id {
                    continue;
                }

                if dt.is_favorite
                    && !matched_kt.is_favorite
                    && newly_favorited_tracks.insert(matched_kt.id.clone())
                {
                    db.set_tracks_favorite_batch(std::slice::from_ref(&matched_kt.id), true)?;
                    migrated_favorites = migrated_favorites.saturating_add(1);
                }

                let added = migrate_playlist_membership(
                    db,
                    &playlists,
                    &dt.id,
                    &matched_kt.id,
                    &mut playlist_members,
                    &mut touched_playlists,
                )?;
                migrated_playlist_entries = migrated_playlist_entries.saturating_add(added);
            }
        }
    }

    let delete_ids: Vec<String> = cleaned_pairs.into_iter().map(|(d, _)| d).collect();

    // Measure physical bytes before anything is removed from disk.
    let size_index = if req.delete_files {
        build_cleanup_size_index(db, &delete_ids, tracks_mode)?
    } else {
        HashMap::new()
    };

    let summary = if tracks_mode {
        lib.delete_batch(&delete_ids, &[], req.delete_files, Some(audio))?
    } else {
        lib.delete_batch(&[], &delete_ids, req.delete_files, Some(audio))?
    };

    for pid in touched_playlists {
        let _ = db.deduplicate_playlist(&pid);
    }

    let freed_bytes = if req.delete_files {
        sum_freed_bytes(&size_index, &summary.deleted_physical_paths)
    } else {
        0
    };

    Ok(DedupCleanupResult {
        deleted_tracks: summary.removed_track_ids.len().min(u32::MAX as usize) as u32,
        deleted_albums: summary.removed_album_ids.len().min(u32::MAX as usize) as u32,
        files_deleted: summary.files_deleted,
        freed_bytes,
        migrated_favorites,
        migrated_playlist_entries,
        shared_cue_preserved: u32::from(summary.shared_cue_preserved),
        deleted_track_ids: summary.removed_track_ids,
        deleted_album_ids: summary.removed_album_ids,
    })
}

/// Add `keep_id` to every playlist that contains `del_id` but not yet `keep_id`.
fn migrate_playlist_membership(
    db: &Database,
    playlists: &[crate::models::Playlist],
    del_id: &str,
    keep_id: &str,
    playlist_members: &mut HashMap<String, HashSet<String>>,
    touched: &mut HashSet<String>,
) -> AppResult<u32> {
    let mut added_total: u32 = 0;
    for pl in playlists {
        let contains_del = playlist_members
            .get(&pl.id)
            .is_some_and(|s| s.contains(del_id));
        let contains_keep = playlist_members
            .get(&pl.id)
            .is_some_and(|s| s.contains(keep_id));
        if contains_del && !contains_keep {
            let added = db.add_tracks_to_playlist_batch(&pl.id, &[keep_id.to_string()])?;
            if added > 0 {
                playlist_members
                    .entry(pl.id.clone())
                    .or_default()
                    .insert(keep_id.to_string());
                touched.insert(pl.id.clone());
                added_total = added_total.saturating_add(added);
            }
        }
    }
    Ok(added_total)
}

fn index_cleanup_track_files(index: &mut HashMap<String, u64>, t: &LocalTrack) {
    let phys = extract_physical_path_from_uri_or_path(&t.file_path);
    index_file_size(index, &phys);
    if let Some(cue) = t.cue_path.as_deref().map(str::trim).filter(|c| !c.is_empty()) {
        index_file_size(index, Path::new(cue));
    }
}

fn index_file_size(index: &mut HashMap<String, u64>, path: &Path) {
    let key = fast_lexical_path_key(&path.to_string_lossy());
    if key.is_empty() || index.contains_key(&key) {
        return;
    }
    if let Ok(md) = fs::metadata(path) {
        if md.is_file() {
            index.insert(key, md.len());
        }
    }
}

/// Snapshot `path_key -> bytes` for every physical file a cleanup may remove.
pub(crate) fn build_cleanup_size_index(
    db: &Database,
    delete_ids: &[String],
    tracks_mode: bool,
) -> AppResult<HashMap<String, u64>> {
    let mut index: HashMap<String, u64> = HashMap::new();

    if tracks_mode {
        for id in delete_ids {
            if let Some(t) = db.get_local_track(id)? {
                index_cleanup_track_files(&mut index, &t);
            }
        }
    } else {
        let delete_set: HashSet<&str> = delete_ids.iter().map(String::as_str).collect();
        let mut visited_dirs: HashSet<String> = HashSet::new();
        for aid in delete_ids {
            let Some(album) = db.get_local_album(aid)? else {
                continue;
            };
            for t in db.get_album_tracks(aid)? {
                index_cleanup_track_files(&mut index, &t);
            }
            let dir_raw = album.folder_path.trim();
            if dir_raw.is_empty() {
                continue;
            }
            let dir_key = fast_lexical_path_key(dir_raw);
            if dir_key.is_empty() || !visited_dirs.insert(dir_key) {
                continue;
            }
            let dir = Path::new(dir_raw);
            if !dir.is_dir() || crate::audio::scanner::is_shared_or_singles_dir(dir) {
                continue;
            }
            let has_surviving_sibling = db
                .list_local_albums_by_folder(&album.folder_path)
                .map(|siblings| {
                    siblings
                        .iter()
                        .any(|s| !delete_set.contains(s.id.as_str()))
                })
                .unwrap_or(false);
            if has_surviving_sibling {
                continue;
            }
            for entry in WalkDir::new(dir)
                .max_depth(4)
                .follow_links(false)
                .into_iter()
                .flatten()
            {
                let ft = entry.file_type();
                if ft.is_symlink() || !ft.is_file() {
                    continue;
                }
                let key = fast_lexical_path_key(&entry.path().to_string_lossy());
                if key.is_empty() || index.contains_key(&key) {
                    continue;
                }
                if let Ok(md) = entry.metadata() {
                    index.insert(key, md.len());
                }
            }
        }
    }
    Ok(index)
}

/// Sum pre-measured bytes for every reported deleted path (exact file match, or every indexed
/// file underneath a reported deleted directory), counting each file once.
fn sum_freed_bytes(size_index: &HashMap<String, u64>, deleted_paths: &[String]) -> u64 {
    let mut counted: HashSet<&str> = HashSet::new();
    let mut total: u64 = 0;
    for raw in deleted_paths {
        let key = fast_lexical_path_key(raw);
        if key.is_empty() {
            continue;
        }
        if let Some((k, sz)) = size_index.get_key_value(&key) {
            if counted.insert(k.as_str()) {
                total = total.saturating_add(*sz);
            }
            continue;
        }
        let prefix = format!("{key}/");
        for (k, sz) in size_index {
            if k.starts_with(&prefix) && counted.insert(k.as_str()) {
                total = total.saturating_add(*sz);
            }
        }
    }
    total
}

// ============================================================================
// Internal Clustering Structures & Algorithms
// ============================================================================

#[derive(Debug, Clone)]
pub(crate) struct ArtistProfile {
    pub(crate) full_norm: String,
    pub(crate) primary_artist: String,
    pub(crate) entities: Vec<String>,
    pub(crate) is_unknown: bool,
}

#[derive(Debug, Clone)]
struct PreparedTrack {
    track: LocalTrack,
    album_title: String,
    folder_path: String,
    backing_key: String,
    physical_bytes: u64,
    size_bytes: u64,
    quality_score: u64,
    /// `quality_score` with the upsample / padded penalty applied (ranking only).
    rank_score: u64,
    shared_backing: bool,
    has_cover: bool,
    artist_profile: ArtistProfile,
    norm_title: String,
    /// Version-qualifier isolation key (see [`isolation_qualifier_key`]).
    qualifier: String,
    dur_secs: f64,
    is_live: bool,
    is_native_master: bool,
}

fn build_track_member(pt: &PreparedTrack) -> DedupTrackMember {
    DedupTrackMember {
        track: pt.track.clone(),
        album_title: pt.album_title.clone(),
        folder_path: pt.folder_path.clone(),
        size_bytes: pt.size_bytes,
        quality_score: pt.quality_score,
        recommended_keep: false,
        shared_backing: pt.shared_backing,
        has_cover: pt.has_cover,
        is_live: pt.is_live,
        is_native_master: pt.is_native_master,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MergeOrigin {
    ByteExact,
    CanonicalMeta,
    Similar,
}

#[derive(Debug, Clone, Copy)]
struct SpanningEdge {
    a: usize,
    origin: MergeOrigin,
    similarity: f32,
}

struct DisjointSet {
    parent: Vec<usize>,
    rank: Vec<u8>,
}

impl DisjointSet {
    fn new(n: usize) -> Self {
        Self {
            parent: (0..n).collect(),
            rank: vec![0; n],
        }
    }

    #[inline]
    fn find(&mut self, mut x: usize) -> usize {
        while self.parent[x] != x {
            self.parent[x] = self.parent[self.parent[x]];
            x = self.parent[x];
        }
        x
    }

    #[inline]
    fn union(&mut self, a: usize, b: usize) -> bool {
        let ra = self.find(a);
        let rb = self.find(b);
        if ra == rb {
            return false;
        }
        if self.rank[ra] < self.rank[rb] {
            self.parent[ra] = rb;
        } else if self.rank[ra] > self.rank[rb] {
            self.parent[rb] = ra;
        } else {
            self.parent[rb] = ra;
            self.rank[ra] = self.rank[ra].saturating_add(1);
        }
        true
    }
}

fn check_cancel<F>(
    cancel: &DedupScanCancelToken,
    on_progress: &F,
    done: u32,
    total: u32,
) -> AppResult<()>
where
    F: Fn(DedupScanProgressEvent),
{
    if cancel.is_cancelled() {
        on_progress(DedupScanProgressEvent {
            running: false,
            stage: "cancelled".to_string(),
            done,
            total,
            groups_found: 0,
            recoverable_bytes: 0,
            progress: 0.0,
            message: "去重扫描已取消".to_string(),
        });
        return Err(AppError::Cancelled);
    }
    Ok(())
}

fn cluster_library_tracks<F>(
    tracks: &[PreparedTrack],
    backing_track_counts: &HashMap<String, usize>,
    opts: &DedupScanOptions,
    cancel: &DedupScanCancelToken,
    on_progress: &F,
) -> AppResult<(Vec<DedupTrackGroup>, u64)>
where
    F: Fn(DedupScanProgressEvent),
{
    let n = tracks.len();
    if n == 0 {
        return Ok((Vec::new(), 0));
    }

    let total_u32 = n.min(u32::MAX as usize) as u32;
    let mut uf = DisjointSet::new(n);
    let mut spanning_edges: Vec<SpanningEdge> = Vec::new();
    let mut hash_by_root_hint: HashMap<usize, [u8; 16]> = HashMap::new();

    // ------------------------------------------------------------------------
    // Block 1: Fast Exact File Fingerprint (size_bytes > 4096 + 3-window MD5)
    // ------------------------------------------------------------------------
    let mut by_size: HashMap<u64, Vec<usize>> = HashMap::new();
    for (idx, item) in tracks.iter().enumerate() {
        if !item.shared_backing
            && item.size_bytes > MIN_FINGERPRINT_FILE_BYTES
            && !item.backing_key.is_empty()
        {
            by_size.entry(item.size_bytes).or_default().push(idx);
        }
    }

    let mut path_hash_cache: HashMap<String, Option<(u64, [u8; 16])>> = HashMap::new();
    for (_sz, bucket) in by_size {
        if bucket.len() < 2 {
            continue;
        }
        check_cancel(cancel, on_progress, total_u32, total_u32)?;

        let mut by_hash: HashMap<(u64, [u8; 16]), Vec<usize>> = HashMap::new();
        for idx in bucket {
            let item = &tracks[idx];
            let fp_entry = path_hash_cache
                .entry(item.backing_key.clone())
                .or_insert_with(|| compute_three_window_md5(Path::new(&item.track.file_path)));
            if let Some(sig) = *fp_entry {
                by_hash.entry(sig).or_default().push(idx);
            }
        }

        for ((_actual_len, digest), same_files) in by_hash {
            if same_files.len() < 2 {
                continue;
            }
            // Group by version qualifier so synthetic test files with conflicting Live vs Studio
            // qualifiers never collapse while untagged / differently-named copies merge 100%.
            let mut by_qual: HashMap<&str, Vec<usize>> = HashMap::new();
            for idx in same_files {
                by_qual
                    .entry(tracks[idx].qualifier.as_str())
                    .or_default()
                    .push(idx);
            }
            for (_qual, q_group) in by_qual {
                if q_group.len() < 2 {
                    continue;
                }
                let anchor = q_group[0];
                hash_by_root_hint.insert(anchor, digest);
                for &other in &q_group[1..] {
                    if uf.union(anchor, other) {
                        spanning_edges.push(SpanningEdge {
                            a: anchor,
                            origin: MergeOrigin::ByteExact,
                            similarity: 1.0,
                        });
                    }
                }
            }
        }
    }

    // ------------------------------------------------------------------------
    // Block 2a: Exact Canonical (norm_artist, norm_title, qualifier)
    // ------------------------------------------------------------------------
    check_cancel(cancel, on_progress, total_u32, total_u32)?;
    let mut exact_meta_buckets: HashMap<(String, String, String), Vec<usize>> =
        HashMap::with_capacity(n);
    for (idx, item) in tracks.iter().enumerate() {
        if item.norm_title.is_empty()
            || item.artist_profile.is_unknown
            || is_generic_placeholder_title(&item.norm_title)
        {
            continue;
        }
        exact_meta_buckets
            .entry((
                item.artist_profile.full_norm.clone(),
                item.norm_title.clone(),
                item.qualifier.clone(),
            ))
            .or_default()
            .push(idx);
    }

    for (_key, mut bucket) in exact_meta_buckets {
        if bucket.len() < 2 {
            continue;
        }
        let live_tol = if opts.prefer_original_drop_live {
            LIVE_VARIANT_DURATION_TOLERANCE_SECS
        } else {
            0.0
        };
        merge_canonical_track_bucket(
            &mut bucket,
            tracks,
            3.5,
            live_tol,
            false,
            &mut uf,
            &mut spanning_edges,
        );
    }

    // ------------------------------------------------------------------------
    // Block 2b: Unknown/Empty Artist + Specific Title (>= 3 CJK or >= 6 Latin) & |dur| <= 1.5s
    // ------------------------------------------------------------------------
    let mut title_only_buckets: HashMap<(String, String), Vec<usize>> = HashMap::new();
    for (idx, item) in tracks.iter().enumerate() {
        if !is_specific_title_for_unknown_artist(&item.norm_title) {
            continue;
        }
        title_only_buckets
            .entry((item.norm_title.clone(), item.qualifier.clone()))
            .or_default()
            .push(idx);
    }

    for (_key, mut bucket) in title_only_buckets {
        if bucket.len() < 2 {
            continue;
        }
        let has_unknown = bucket.iter().any(|&i| tracks[i].artist_profile.is_unknown);
        if !has_unknown {
            continue;
        }
        merge_canonical_track_bucket(
            &mut bucket,
            tracks,
            1.5,
            0.0,
            true,
            &mut uf,
            &mut spanning_edges,
        );
    }

    // ------------------------------------------------------------------------
    // Block 3: Similar Track Scan (when include_similar == true)
    // ------------------------------------------------------------------------
    if opts.include_similar {
        check_cancel(cancel, on_progress, total_u32, total_u32)?;
        let mut fuzzy_blocks: HashMap<String, Vec<usize>> = HashMap::with_capacity(n * 2);

        for (idx, item) in tracks.iter().enumerate() {
            if item.norm_title.is_empty() || is_generic_placeholder_title(&item.norm_title) {
                continue;
            }
            // Key A: exact (norm_title, qualifier) across varying artist credits ("周杰伦" vs "周杰伦 feat. 费玉清")
            fuzzy_blocks
                .entry(format!("t::{}::{}", item.qualifier, item.norm_title))
                .or_default()
                .push(idx);

            // Key B: (primary_artist_prefix, distinctive_title_2grams, qualifier)
            if !item.artist_profile.is_unknown && !item.artist_profile.primary_artist.is_empty() {
                let artist_prefix = take_char_prefix(&item.artist_profile.primary_artist, 6);
                for gram in representative_title_shingles(&item.norm_title) {
                    fuzzy_blocks
                        .entry(format!("ag::{}::{}::{}", item.qualifier, artist_prefix, gram))
                        .or_default()
                        .push(idx);
                }
            }
        }

        let mut tested_pairs: HashSet<(usize, usize)> = HashSet::new();
        for (_bkey, indices) in fuzzy_blocks {
            if indices.len() < 2 || indices.len() > MAX_FUZZY_BUCKET_LEN {
                continue;
            }
            for pos_a in 0..indices.len() {
                let i = indices[pos_a];
                for &j in &indices[(pos_a + 1)..] {
                    let pair = if i < j { (i, j) } else { (j, i) };
                    if pair.0 == pair.1 || !tested_pairs.insert(pair) {
                        continue;
                    }
                    if uf.find(i) == uf.find(j) {
                        continue;
                    }

                    let ta = &tracks[i];
                    let tb = &tracks[j];
                    if ta.qualifier != tb.qualifier {
                        continue;
                    }
                    if has_conflicting_number_tokens(&ta.norm_title, &tb.norm_title) {
                        continue;
                    }

                    let both_durs_pos = ta.dur_secs > 0.0 && tb.dur_secs > 0.0;
                    let dur_delta = (ta.dur_secs - tb.dur_secs).abs();
                    let live_mix = opts.prefer_original_drop_live && ta.is_live != tb.is_live;
                    let dur_limit = if live_mix {
                        LIVE_VARIANT_DURATION_TOLERANCE_SECS
                    } else {
                        4.0
                    };
                    if both_durs_pos && dur_delta > dur_limit {
                        continue;
                    }

                    let title_sim = text_similarity(&ta.norm_title, &tb.norm_title);
                    if title_sim < 0.85 {
                        continue;
                    }
                    let artist_sim =
                        compute_artist_similarity(&ta.artist_profile, &tb.artist_profile);

                    let matched = (title_sim >= 0.85 && artist_sim >= 0.70)
                        || (title_sim >= 0.92 && both_durs_pos && dur_delta <= 1.2);
                    if !matched {
                        continue;
                    }

                    let blended = if artist_sim >= 0.70 {
                        0.70 * title_sim + 0.30 * artist_sim
                    } else {
                        0.92 * title_sim
                    };
                    let sim = (((blended * 100.0).round() / 100.0).clamp(0.85, 0.97)) as f32;

                    if uf.union(i, j) {
                        spanning_edges.push(SpanningEdge {
                            a: i,
                            origin: MergeOrigin::Similar,
                            similarity: sim,
                        });
                    }
                }
            }
        }
    }

    // ------------------------------------------------------------------------
    // Assemble, Score, Rank & Compute Recoverable Bytes for Track Groups
    // ------------------------------------------------------------------------
    let mut components: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for idx in 0..n {
        let root = uf.find(idx);
        components.entry(root).or_default().push(idx);
    }

    #[derive(Default)]
    struct EdgeSummary {
        has_meta: bool,
        has_similar: bool,
        min_similar: Option<f32>,
    }

    let mut edge_summaries: HashMap<usize, EdgeSummary> = HashMap::new();
    for edge in spanning_edges {
        let root = uf.find(edge.a);
        let entry = edge_summaries.entry(root).or_default();
        match edge.origin {
            MergeOrigin::ByteExact => {}
            MergeOrigin::CanonicalMeta => {
                entry.has_meta = true;
            }
            MergeOrigin::Similar => {
                entry.has_similar = true;
                entry.min_similar = Some(
                    entry
                        .min_similar
                        .map_or(edge.similarity, |prev| prev.min(edge.similarity)),
                );
            }
        }
    }

    let mut used_group_keys: HashSet<String> = HashSet::new();
    let mut track_groups: Vec<DedupTrackGroup> = Vec::new();
    let mut non_kept_standalone_paths: HashMap<String, u64> = HashMap::new();
    let mut non_kept_shared_counts: HashMap<String, usize> = HashMap::new();
    let mut shared_physical_lookup: HashMap<String, u64> = HashMap::new();

    let mut standalone_live_indices: Vec<usize> = Vec::new();

    for (root, member_indices) in components {
        if member_indices.len() < 2 {
            if opts.include_standalone_live {
                if let Some(&only) = member_indices.first() {
                    if tracks[only].is_live {
                        standalone_live_indices.push(only);
                    }
                }
            }
            continue;
        }

        let mut members_with_idx: Vec<(usize, DedupTrackMember)> = member_indices
            .into_iter()
            .map(|idx| (idx, build_track_member(&tracks[idx])))
            .collect();

        // Sort: (prefer_original_drop_live: non-live before live) -> rank_score (quality with
        // upsample penalty) desc -> !shared_backing -> size_bytes -> is_favorite -> has_cover -> id
        members_with_idx.sort_by(|(ia, a), (ib, b)| {
            let live_ord = if opts.prefer_original_drop_live {
                a.is_live.cmp(&b.is_live)
            } else {
                std::cmp::Ordering::Equal
            };
            let ra = tracks[*ia].rank_score;
            let rb = tracks[*ib].rank_score;
            live_ord
                .then_with(|| rb.cmp(&ra))
                .then_with(|| (!b.shared_backing).cmp(&(!a.shared_backing)))
                .then_with(|| b.size_bytes.cmp(&a.size_bytes))
                .then_with(|| b.track.is_favorite.cmp(&a.track.is_favorite))
                .then_with(|| b.has_cover.cmp(&a.has_cover))
                .then_with(|| a.track.id.cmp(&b.track.id))
        });

        if let Some((_, best)) = members_with_idx.first_mut() {
            best.recommended_keep = true;
        }

        let leader_idx = members_with_idx[0].0;
        let leader_pt = &tracks[leader_idx];
        let summary = edge_summaries.remove(&root).unwrap_or_default();

        let all_same_spec = members_with_idx
            .iter()
            .all(|(_, m)| same_track_audio_spec(&leader_pt.track, &m.track));
        let max_dur_delta = max_positive_duration_spread(&members_with_idx, tracks);

        let has_live_member = members_with_idx.iter().any(|(_, m)| m.is_live);
        let has_studio_member = members_with_idx.iter().any(|(_, m)| !m.is_live);
        let mixed_live = opts.prefer_original_drop_live && has_live_member && has_studio_member;

        let (match_kind, similarity) = if mixed_live && (summary.has_meta || summary.has_similar) {
            (
                "live_variant".to_string(),
                summary.min_similar.unwrap_or(0.95).clamp(0.80, 0.97),
            )
        } else if summary.has_similar {
            (
                "similar".to_string(),
                summary.min_similar.unwrap_or(0.90).clamp(0.85, 0.97),
            )
        } else if !summary.has_meta {
            ("exact".to_string(), 1.0_f32)
        } else if all_same_spec {
            let sim = if max_dur_delta <= 1.5 { 1.0_f32 } else { 0.99_f32 };
            ("exact".to_string(), sim)
        } else {
            ("upgrade".to_string(), 0.98_f32)
        };

        // Track recoverable bytes at both group level & physical library level
        for (orig_idx, member) in &members_with_idx {
            if !member.recommended_keep {
                let pt = &tracks[*orig_idx];
                if !member.shared_backing {
                    if !pt.backing_key.is_empty() {
                        non_kept_standalone_paths.insert(pt.backing_key.clone(), member.size_bytes);
                    }
                } else if !pt.backing_key.is_empty() && pt.physical_bytes > 0 {
                    *non_kept_shared_counts
                        .entry(pt.backing_key.clone())
                        .or_insert(0) += 1;
                    shared_physical_lookup.insert(pt.backing_key.clone(), pt.physical_bytes);
                }
            }
        }

        let members: Vec<DedupTrackMember> =
            members_with_idx.into_iter().map(|(_, m)| m).collect();

        let group_recoverable: u64 = members
            .iter()
            .filter(|m| !m.recommended_keep && !m.shared_backing)
            .map(|m| m.size_bytes)
            .sum();

        let display_title = members
            .iter()
            .map(|m| m.track.title.trim())
            .find(|t| !t.is_empty())
            .unwrap_or("Unknown Title")
            .to_string();

        let display_artist = members
            .iter()
            .map(|m| m.track.artist.trim())
            .find(|a| !a.is_empty() && !is_unknown_artist_str(a))
            .or_else(|| members.first().map(|m| m.track.artist.trim()))
            .filter(|a| !a.is_empty())
            .unwrap_or("Unknown Artist")
            .to_string();

        let base_key = if let Some(digest) = hash_by_root_hint.get(&root) {
            if leader_pt.norm_title.is_empty() {
                format!("hash::{}", hex_digest(digest))
            } else {
                format!(
                    "track::{}::{}::{}",
                    leader_pt.artist_profile.full_norm, leader_pt.norm_title, leader_pt.qualifier
                )
            }
        } else {
            format!(
                "track::{}::{}::{}",
                leader_pt.artist_profile.full_norm, leader_pt.norm_title, leader_pt.qualifier
            )
        };
        let group_key = disambiguate_group_key(base_key, &members[0].track.id, &mut used_group_keys);

        track_groups.push(DedupTrackGroup {
            group_key,
            display_title,
            display_artist,
            match_kind,
            similarity,
            recoverable_bytes: group_recoverable,
            members,
        });
    }

    // Ungrouped live takes as 1-member "standalone_live" groups (recommended for removal).
    for idx in standalone_live_indices {
        let pt = &tracks[idx];
        let member = build_track_member(pt);
        if !pt.shared_backing {
            if !pt.backing_key.is_empty() {
                non_kept_standalone_paths.insert(pt.backing_key.clone(), pt.size_bytes);
            }
        } else if !pt.backing_key.is_empty() && pt.physical_bytes > 0 {
            *non_kept_shared_counts
                .entry(pt.backing_key.clone())
                .or_insert(0) += 1;
            shared_physical_lookup.insert(pt.backing_key.clone(), pt.physical_bytes);
        }
        let group_recoverable = if pt.shared_backing { 0 } else { pt.size_bytes };
        let display_title = {
            let t = pt.track.title.trim();
            if t.is_empty() { "Unknown Title" } else { t }
        }
        .to_string();
        let display_artist = {
            let a = pt.track.artist.trim();
            if a.is_empty() { "Unknown Artist" } else { a }
        }
        .to_string();
        let base_key = format!(
            "live::{}::{}::{}",
            pt.artist_profile.full_norm, pt.norm_title, pt.qualifier
        );
        let group_key = disambiguate_group_key(base_key, &pt.track.id, &mut used_group_keys);
        track_groups.push(DedupTrackGroup {
            group_key,
            display_title,
            display_artist,
            match_kind: "standalone_live".to_string(),
            similarity: 1.0,
            recoverable_bytes: group_recoverable,
            members: vec![member],
        });
    }

    // Sort groups descending: recoverable_bytes -> members.len() -> similarity -> group_key
    track_groups.sort_by(|a, b| {
        b.recoverable_bytes
            .cmp(&a.recoverable_bytes)
            .then_with(|| b.members.len().cmp(&a.members.len()))
            .then_with(|| b.similarity.total_cmp(&a.similarity))
            .then_with(|| a.group_key.cmp(&b.group_key))
    });

    let mut track_recoverable_bytes: u64 = non_kept_standalone_paths.values().copied().sum();
    for (bkey, non_kept_cnt) in non_kept_shared_counts {
        let total_cnt = backing_track_counts.get(&bkey).copied().unwrap_or(0);
        if total_cnt > 0 && non_kept_cnt >= total_cnt {
            if let Some(&phys) = shared_physical_lookup.get(&bkey) {
                track_recoverable_bytes = track_recoverable_bytes.saturating_add(phys);
            }
        }
    }

    Ok((track_groups, track_recoverable_bytes))
}

fn merge_canonical_track_bucket(
    bucket: &mut [usize],
    tracks: &[PreparedTrack],
    max_dur_delta: f64,
    live_dur_delta: f64,
    require_one_unknown_artist: bool,
    uf: &mut DisjointSet,
    spanning_edges: &mut Vec<SpanningEdge>,
) {
    // Sort by duration ascending so positive-duration items only compare within a narrow sliding window (`O(K log K)`).
    bucket.sort_by(|&a, &b| {
        tracks[a]
            .dur_secs
            .total_cmp(&tracks[b].dur_secs)
            .then_with(|| tracks[a].track.id.cmp(&tracks[b].track.id))
    });

    let mut zero_dur_indices: Vec<usize> = Vec::new();
    let mut pos_dur_indices: Vec<usize> = Vec::new();
    for &idx in bucket.iter() {
        if tracks[idx].dur_secs <= 0.0 {
            zero_dur_indices.push(idx);
        } else {
            pos_dur_indices.push(idx);
        }
    }

    // 1. Sliding window over positive-duration tracks (wider window only for live-vs-studio pairs)
    let window = max_dur_delta.max(live_dur_delta);
    for start in 0..pos_dur_indices.len() {
        let i = pos_dur_indices[start];
        let ti = &tracks[i];
        for &j in &pos_dur_indices[(start + 1)..] {
            let tj = &tracks[j];
            let delta = tj.dur_secs - ti.dur_secs;
            if delta > window {
                break;
            }
            let allowed = if live_dur_delta > 0.0 && ti.is_live != tj.is_live {
                window
            } else {
                max_dur_delta
            };
            if delta > allowed {
                continue;
            }
            if require_one_unknown_artist
                && !ti.artist_profile.is_unknown
                && !tj.artist_profile.is_unknown
            {
                continue;
            }
            if uf.union(i, j) {
                spanning_edges.push(SpanningEdge {
                    a: i,
                    origin: MergeOrigin::CanonicalMeta,
                    similarity: 1.0,
                });
            }
        }
    }

    // 2. Tracks with missing/zero duration (e.g. unprobed metadata rows)
    if !zero_dur_indices.is_empty() && !require_one_unknown_artist {
        let anchor = zero_dur_indices[0];
        for &z in &zero_dur_indices[1..] {
            if uf.union(anchor, z) {
                spanning_edges.push(SpanningEdge {
                    a: anchor,
                    origin: MergeOrigin::CanonicalMeta,
                    similarity: 1.0,
                });
            }
        }
        if let Some(&first_pos) = pos_dur_indices.first() {
            if uf.union(anchor, first_pos) {
                spanning_edges.push(SpanningEdge {
                    a: anchor,
                    origin: MergeOrigin::CanonicalMeta,
                    similarity: 1.0,
                });
            }
        }
    } else if zero_dur_indices.len() >= 2 && require_one_unknown_artist {
        for pos_a in 0..zero_dur_indices.len() {
            let i = zero_dur_indices[pos_a];
            for &j in &zero_dur_indices[(pos_a + 1)..] {
                if !tracks[i].artist_profile.is_unknown && !tracks[j].artist_profile.is_unknown {
                    continue;
                }
                if uf.union(i, j) {
                    spanning_edges.push(SpanningEdge {
                        a: i,
                        origin: MergeOrigin::CanonicalMeta,
                        similarity: 1.0,
                    });
                }
            }
        }
    }
}

fn max_positive_duration_spread(
    members: &[(usize, DedupTrackMember)],
    tracks: &[PreparedTrack],
) -> f64 {
    let mut min_d = f64::INFINITY;
    let mut max_d = 0.0_f64;
    let mut count = 0usize;
    for (idx, _) in members {
        let d = tracks[*idx].dur_secs;
        if d > 0.0 {
            min_d = min_d.min(d);
            max_d = max_d.max(d);
            count += 1;
        }
    }
    if count >= 2 {
        (max_d - min_d).max(0.0)
    } else {
        0.0
    }
}

fn cluster_library_albums<F>(
    albums: Vec<LocalAlbum>,
    tracks: &[PreparedTrack],
    opts: &DedupScanOptions,
    cancel: &DedupScanCancelToken,
    on_progress: &F,
) -> AppResult<(Vec<DedupAlbumGroup>, u64)>
where
    F: Fn(DedupScanProgressEvent),
{
    let m = albums.len();
    if m == 0 {
        return Ok((Vec::new(), 0));
    }

    let total_u32 = tracks.len().min(u32::MAX as usize) as u32;
    let all_folder_keys: HashMap<String, String> = albums
        .iter()
        .map(|a| (fast_lexical_path_key(&a.folder_path), a.id.clone()))
        .filter(|(k, _)| !k.is_empty())
        .collect();

    // Aggregate track backing bytes & normalized track title sets per album_id in O(T)
    let mut album_backing_files: HashMap<&str, HashMap<&str, u64>> = HashMap::with_capacity(m);
    let mut album_track_titles: HashMap<&str, HashSet<String>> = HashMap::with_capacity(m);

    for pt in tracks {
        let aid = pt.track.album_id.as_str();
        if !pt.backing_key.is_empty() && pt.physical_bytes > 0 {
            album_backing_files
                .entry(aid)
                .or_default()
                .insert(pt.backing_key.as_str(), pt.physical_bytes);
        }
        if !pt.norm_title.is_empty() {
            let key = if pt.qualifier.is_empty() {
                pt.norm_title.clone()
            } else {
                format!("{}::{}", pt.norm_title, pt.qualifier)
            };
            album_track_titles.entry(aid).or_default().insert(key);
        }
    }

    struct PreparedAlbum {
        album: LocalAlbum,
        artist_profile: ArtistProfile,
        norm_title: String,
        qualifier: String,
        quality_score: u64,
        total_bytes: u64,
        track_titles: HashSet<String>,
        folder_key: String,
        rank_score: u64,
        is_live: bool,
        is_native_master: bool,
    }

    let mut prepared_albums: Vec<PreparedAlbum> = Vec::with_capacity(m);
    for album in albums {
        let artist_profile = normalize_artist_profile(&album.artist);
        let (raw_norm_title, raw_qualifier) = normalize_title_and_qualifier(&album.title);
        let norm_title =
            strip_redundant_leading_artist(&raw_norm_title, &artist_profile.full_norm);
        let folder_label = path_leaf_name(&album.folder_path);
        let is_live = is_live_label(&album.title) || is_live_label(&folder_label);
        let is_upsampled = is_upsampled_label(&album.title)
            || is_upsampled_label(&folder_label)
            || is_upsampled_label(&album.format_badge);
        let qualifier =
            isolation_qualifier_key(&raw_qualifier, is_live, opts.prefer_original_drop_live);
        let quality_score = compute_audiophile_album_quality_score(&album);
        let rank_score = rank_quality_score(quality_score, is_upsampled);
        let is_native_master = !is_upsampled && quality_score >= TIER_CD_LOSSLESS;

        let track_sum_bytes: u64 = album_backing_files
            .get(album.id.as_str())
            .map(|files| files.values().copied().sum())
            .unwrap_or(0);
        let total_bytes = if track_sum_bytes > 0 {
            track_sum_bytes
        } else {
            measure_album_folder_audio_bytes(&album, &all_folder_keys)
        };

        let track_titles = album_track_titles
            .remove(album.id.as_str())
            .unwrap_or_default();
        let folder_key = fast_lexical_path_key(&album.folder_path);

        prepared_albums.push(PreparedAlbum {
            album,
            artist_profile,
            norm_title,
            qualifier,
            quality_score,
            total_bytes,
            track_titles,
            folder_key,
            rank_score,
            is_live,
            is_native_master,
        });
    }

    let mut uf = DisjointSet::new(m);
    let mut spanning_edges: Vec<SpanningEdge> = Vec::new();

    // Step 1: Exact (norm_artist, norm_title, qualifier)
    let mut exact_buckets: HashMap<(String, String, String), Vec<usize>> =
        HashMap::with_capacity(m);
    for (idx, pa) in prepared_albums.iter().enumerate() {
        if pa.norm_title.is_empty() {
            continue;
        }
        exact_buckets
            .entry((
                pa.artist_profile.full_norm.clone(),
                pa.norm_title.clone(),
                pa.qualifier.clone(),
            ))
            .or_default()
            .push(idx);
    }

    for (_key, bucket) in exact_buckets {
        if bucket.len() < 2 {
            continue;
        }
        let anchor = bucket[0];
        for &other in &bucket[1..] {
            if uf.union(anchor, other) {
                spanning_edges.push(SpanningEdge {
                    a: anchor,
                    origin: MergeOrigin::CanonicalMeta,
                    similarity: 1.0,
                });
            }
        }
    }

    // Step 2: Similar Album Scan (when include_similar == true)
    if opts.include_similar {
        check_cancel(cancel, on_progress, total_u32, total_u32)?;
        let mut album_blocks: HashMap<String, Vec<usize>> = HashMap::with_capacity(m * 2);
        for (idx, pa) in prepared_albums.iter().enumerate() {
            if pa.norm_title.is_empty() {
                continue;
            }
            if !pa.artist_profile.is_unknown && !pa.artist_profile.full_norm.is_empty() {
                album_blocks
                    .entry(format!("a::{}::{}", pa.qualifier, pa.artist_profile.full_norm))
                    .or_default()
                    .push(idx);
            }
            if !pa.artist_profile.is_unknown && !pa.artist_profile.primary_artist.is_empty() {
                album_blocks
                    .entry(format!(
                        "p::{}::{}",
                        pa.qualifier, pa.artist_profile.primary_artist
                    ))
                    .or_default()
                    .push(idx);
            }
            album_blocks
                .entry(format!("t::{}::{}", pa.qualifier, pa.norm_title))
                .or_default()
                .push(idx);
        }

        let mut tested: HashSet<(usize, usize)> = HashSet::new();
        for (_bkey, indices) in album_blocks {
            if indices.len() < 2 || indices.len() > MAX_FUZZY_BUCKET_LEN {
                continue;
            }
            for pos_a in 0..indices.len() {
                let i = indices[pos_a];
                for &j in &indices[(pos_a + 1)..] {
                    let pair = if i < j { (i, j) } else { (j, i) };
                    if pair.0 == pair.1 || !tested.insert(pair) {
                        continue;
                    }
                    if uf.find(i) == uf.find(j) {
                        continue;
                    }

                    let aa = &prepared_albums[i];
                    let ab = &prepared_albums[j];
                    if aa.qualifier != ab.qualifier {
                        continue;
                    }
                    if has_conflicting_number_tokens(&aa.norm_title, &ab.norm_title) {
                        continue;
                    }

                    let artist_sim =
                        compute_artist_similarity(&aa.artist_profile, &ab.artist_profile);
                    let one_artist_unknown =
                        aa.artist_profile.is_unknown || ab.artist_profile.is_unknown;
                    let title_sim = text_similarity(&aa.norm_title, &ab.norm_title);
                    let track_jaccard =
                        compute_tracklist_jaccard(&aa.track_titles, &ab.track_titles);

                    let artist_ok = artist_sim >= 0.70 || (one_artist_unknown && track_jaccard >= 0.65);
                    if !artist_ok {
                        continue;
                    }
                    if title_sim < 0.84 && track_jaccard < 0.65 {
                        continue;
                    }

                    let raw_sim = title_sim.max(track_jaccard);
                    let sim = (((raw_sim * 100.0).round() / 100.0).clamp(0.84, 0.97)) as f32;
                    if uf.union(i, j) {
                        spanning_edges.push(SpanningEdge {
                            a: i,
                            origin: MergeOrigin::Similar,
                            similarity: sim,
                        });
                    }
                }
            }
        }
    }

    let mut components: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for idx in 0..m {
        let root = uf.find(idx);
        components.entry(root).or_default().push(idx);
    }

    let mut similar_by_root: HashMap<usize, f32> = HashMap::new();
    for edge in spanning_edges {
        if edge.origin == MergeOrigin::Similar {
            let root = uf.find(edge.a);
            similar_by_root
                .entry(root)
                .and_modify(|prev| *prev = prev.min(edge.similarity))
                .or_insert(edge.similarity);
        }
    }

    let mut used_group_keys: HashSet<String> = HashSet::new();
    let mut album_groups: Vec<DedupAlbumGroup> = Vec::new();

    let mut standalone_live_albums: Vec<usize> = Vec::new();

    for (root, indices) in components {
        if indices.len() < 2 {
            if opts.include_standalone_live {
                if let Some(&only) = indices.first() {
                    if prepared_albums[only].is_live {
                        standalone_live_albums.push(only);
                    }
                }
            }
            continue;
        }

        let mut editions_with_idx: Vec<(usize, DedupAlbumMember)> = indices
            .into_iter()
            .map(|idx| {
                let pa = &prepared_albums[idx];
                (
                    idx,
                    DedupAlbumMember {
                        album: pa.album.clone(),
                        quality_score: pa.quality_score,
                        total_bytes: pa.total_bytes,
                        recommended_keep: false,
                        is_live: pa.is_live,
                        is_native_master: pa.is_native_master,
                    },
                )
            })
            .collect();

        // 4.e) Rank descending: (quality_score, total_bytes, is_favorite, cover_path.is_some(), added_at)
        editions_with_idx.sort_by(|(ia, a), (ib, b)| {
            let live_ord = if opts.prefer_original_drop_live {
                a.is_live.cmp(&b.is_live)
            } else {
                std::cmp::Ordering::Equal
            };
            let ra = prepared_albums[*ia].rank_score;
            let rb = prepared_albums[*ib].rank_score;
            let a_cov = a
                .album
                .cover_path
                .as_deref()
                .is_some_and(|p| !p.trim().is_empty());
            let b_cov = b
                .album
                .cover_path
                .as_deref()
                .is_some_and(|p| !p.trim().is_empty());
            live_ord
                .then_with(|| rb.cmp(&ra))
                .then_with(|| b.total_bytes.cmp(&a.total_bytes))
                .then_with(|| b.album.is_favorite.cmp(&a.album.is_favorite))
                .then_with(|| b_cov.cmp(&a_cov))
                .then_with(|| b.album.added_at.cmp(&a.album.added_at))
                .then_with(|| a.album.id.cmp(&b.album.id))
        });

        if let Some((_, best)) = editions_with_idx.first_mut() {
            best.recommended_keep = true;
        }

        let leader_pa = &prepared_albums[editions_with_idx[0].0];
        let kept_folder_key = &leader_pa.folder_key;

        let mut seen_non_kept_folders: HashSet<String> = HashSet::new();
        let mut recoverable_bytes: u64 = 0;
        for (orig_idx, ed) in &editions_with_idx {
            if !ed.recommended_keep {
                let fkey = &prepared_albums[*orig_idx].folder_key;
                if fkey.is_empty()
                    || (fkey != kept_folder_key && seen_non_kept_folders.insert(fkey.clone()))
                {
                    recoverable_bytes = recoverable_bytes.saturating_add(ed.total_bytes);
                }
            }
        }

        let editions: Vec<DedupAlbumMember> =
            editions_with_idx.into_iter().map(|(_, e)| e).collect();

        let mixed_live = opts.prefer_original_drop_live
            && editions.iter().any(|e| e.is_live)
            && editions.iter().any(|e| !e.is_live);
        let (match_kind, similarity) = if mixed_live {
            (
                "live_variant".to_string(),
                similar_by_root
                    .get(&root)
                    .copied()
                    .unwrap_or(0.95)
                    .clamp(0.80, 0.97),
            )
        } else if let Some(&sim) = similar_by_root.get(&root) {
            ("similar".to_string(), sim.clamp(0.84, 0.97))
        } else if editions
            .iter()
            .any(|e| e.quality_score != editions[0].quality_score)
        {
            ("upgrade".to_string(), 0.98_f32)
        } else {
            ("exact".to_string(), 1.0_f32)
        };

        let normalized_title = leader_pa.norm_title.clone();
        let display_title = editions[0].album.title.clone();
        let artist = editions
            .iter()
            .map(|e| e.album.artist.trim())
            .find(|a| !a.is_empty() && !is_unknown_artist_str(a))
            .unwrap_or_else(|| editions[0].album.artist.trim())
            .to_string();

        let base_key = format!(
            "album::{}::{}::{}",
            leader_pa.artist_profile.full_norm, normalized_title, leader_pa.qualifier
        );
        let group_key =
            disambiguate_group_key(base_key, &editions[0].album.id, &mut used_group_keys);

        album_groups.push(DedupAlbumGroup {
            group_key,
            normalized_title,
            display_title,
            artist,
            match_kind,
            similarity,
            recoverable_bytes,
            editions,
        });
    }

    // Ungrouped live albums as 1-edition "standalone_live" groups (recommended for removal).
    for idx in standalone_live_albums {
        let pa = &prepared_albums[idx];
        let edition = DedupAlbumMember {
            album: pa.album.clone(),
            quality_score: pa.quality_score,
            total_bytes: pa.total_bytes,
            recommended_keep: false,
            is_live: pa.is_live,
            is_native_master: pa.is_native_master,
        };
        let base_key = format!(
            "live_album::{}::{}::{}",
            pa.artist_profile.full_norm, pa.norm_title, pa.qualifier
        );
        let group_key = disambiguate_group_key(base_key, &pa.album.id, &mut used_group_keys);
        album_groups.push(DedupAlbumGroup {
            group_key,
            normalized_title: pa.norm_title.clone(),
            display_title: pa.album.title.clone(),
            artist: pa.album.artist.trim().to_string(),
            match_kind: "standalone_live".to_string(),
            similarity: 1.0,
            recoverable_bytes: pa.total_bytes,
            editions: vec![edition],
        });
    }

    album_groups.sort_by(|a, b| {
        b.recoverable_bytes
            .cmp(&a.recoverable_bytes)
            .then_with(|| b.editions.len().cmp(&a.editions.len()))
            .then_with(|| b.similarity.total_cmp(&a.similarity))
            .then_with(|| a.group_key.cmp(&b.group_key))
    });

    let album_recoverable_bytes: u64 = album_groups.iter().map(|g| g.recoverable_bytes).sum();
    Ok((album_groups, album_recoverable_bytes))
}

fn find_matching_keep_album_track<'a>(
    del_track: &LocalTrack,
    keep_tracks: &'a [(String, String, &'a LocalTrack)],
) -> Option<&'a LocalTrack> {
    let (del_norm, del_qual) = normalize_title_and_qualifier(&del_track.title);
    let del_dur = clean_duration(del_track.duration_secs);

    // 1. Exact (norm_title, qualifier), preferring identical (disc_no, track_no)
    if !del_norm.is_empty() {
        let mut exact_hit: Option<&LocalTrack> = None;
        for (k_norm, k_qual, kt) in keep_tracks {
            if k_norm == &del_norm && k_qual == &del_qual {
                if kt.disc_no == del_track.disc_no && kt.track_no == del_track.track_no {
                    return Some(*kt);
                }
                if exact_hit.is_none() {
                    exact_hit = Some(*kt);
                }
            }
        }
        if exact_hit.is_some() {
            return exact_hit;
        }

        // 2. High-confidence fuzzy title match with identical qualifier
        let mut best_fuzzy: Option<(f64, &LocalTrack)> = None;
        for (k_norm, k_qual, kt) in keep_tracks {
            if k_qual != &del_qual || k_norm.is_empty() {
                continue;
            }
            if has_conflicting_number_tokens(&del_norm, k_norm) {
                continue;
            }
            let sim = text_similarity(&del_norm, k_norm);
            if sim >= 0.85 {
                let replace = match best_fuzzy {
                    None => true,
                    Some((prev_sim, _)) => sim > prev_sim,
                };
                if replace {
                    best_fuzzy = Some((sim, *kt));
                }
            }
        }
        if let Some((_, kt)) = best_fuzzy {
            return Some(kt);
        }
    }

    // 3. Same (disc_no, track_no) with compatible duration & qualifier
    for (_k_norm, k_qual, kt) in keep_tracks {
        if kt.disc_no == del_track.disc_no && kt.track_no == del_track.track_no && k_qual == &del_qual
        {
            let k_dur = clean_duration(kt.duration_secs);
            if del_dur <= 0.0 || k_dur <= 0.0 || (del_dur - k_dur).abs() <= 6.0 {
                return Some(*kt);
            }
        }
    }

    None
}

// ============================================================================
// Normalization, CJK Variant Folding & Version-Qualifier Safety Guard
// ============================================================================

/// Fast `O(1)` BMP lookup table mapping Traditional Chinese & Japanese Shinjitai characters
/// to canonical Simplified Chinese codepoints (`U+0000..=U+FFFF`).
static CJK_FOLD_BMP: Lazy<Box<[u16]>> = Lazy::new(|| {
    let mut table = vec![0u16; 65536].into_boxed_slice();
    for (idx, slot) in table.iter_mut().enumerate() {
        *slot = idx as u16;
    }
    for &(from, to) in CJK_VARIANT_PAIRS {
        let f = from as u32;
        let t = to as u32;
        if f <= 0xFFFF && t <= 0xFFFF {
            table[f as usize] = t as u16;
        }
    }
    table
});

const CJK_VARIANT_PAIRS: &[(char, char)] = &[
    // Core brief requirements & high-frequency artist/title CJK Traditional + Shinjitai variants
    ('倫', '伦'),
    ('恵', '惠'),
    ('陳', '陈'),
    ('鄧', '邓'),
    ('麗', '丽'),
    ('張', '张'),
    ('國', '国'),
    ('榮', '荣'),
    ('譚', '谭'),
    ('詠', '咏'),
    ('龍', '龙'),
    ('樂', '乐'),
    ('楽', '乐'),
    ('愛', '爱'),
    ('戀', '恋'),
    ('風', '风'),
    ('夢', '梦'),
    ('語', '语'),
    ('選', '选'),
    ('輯', '辑'),
    ('島', '岛'),
    ('嶋', '岛'),
    ('桜', '樱'),
    ('櫻', '樱'),
    ('沢', '泽'),
    ('澤', '泽'),
    ('浜', '滨'),
    ('濱', '滨'),
    // Prolific Mandarin / Cantonese / Japanese audiophile artists & titles
    ('傑', '杰'),
    ('學', '学'),
    ('劉', '刘'),
    ('華', '华'),
    ('艷', '艳'),
    ('豔', '艳'),
    ('謝', '谢'),
    ('鋒', '锋'),
    ('憶', '忆'),
    ('蓮', '莲'),
    ('齊', '齐'),
    ('賢', '贤'),
    ('費', '费'),
    ('羅', '罗'),
    ('盧', '卢'),
    ('達', '达'),
    ('黃', '黄'),
    ('駒', '驹'),
    ('蘇', '苏'),
    ('綠', '绿'),
    ('孫', '孙'),
    ('靜', '静'),
    ('蕭', '萧'),
    ('騰', '腾'),
    ('亞', '亚'),
    ('軒', '轩'),
    ('楊', '杨'),
    ('鄭', '郑'),
    ('許', '许'),
    ('關', '关'),
    ('葉', '叶'),
    ('鄺', '邝'),
    ('雲', '云'),
    ('呂', '吕'),
    ('趙', '赵'),
    ('傳', '传'),
    ('伝', '传'),
    ('恆', '恒'),
    ('實', '实'),
    ('実', '实'),
    ('倉', '仓'),
    ('歩', '步'),
    ('讓', '让'),
    ('譲', '让'),
    ('徳', '德'),
    ('進', '进'),
    ('帶', '带'),
    ('帯', '带'),
    ('謙', '谦'),
    ('強', '强'),
    ('嫻', '娴'),
    ('樺', '桦'),
    ('葦', '苇'),
    ('韓', '韩'),
    ('寶', '宝'),
    ('儀', '仪'),
    ('瑪', '玛'),
    ('鵬', '鹏'),
    ('龔', '龚'),
    ('閻', '阎'),
    ('維', '维'),
    ('蔣', '蒋'),
    ('為', '为'),
    ('爲', '为'),
    ('會', '会'),
    ('場', '场'),
    ('現', '现'),
    ('粵', '粤'),
    ('臺', '台'),
    ('灣', '湾'),
    ('專', '专'),
    ('紀', '纪'),
    ('錄', '录'),
    ('録', '录'),
    ('響', '响'),
    ('發', '发'),
    ('発', '发'),
    ('髮', '发'),
    ('燒', '烧'),
    ('試', '试'),
    ('聽', '听'),
    ('聴', '听'),
    ('聲', '声'),
    ('韻', '韵'),
    ('歲', '岁'),
    ('歳', '岁'),
    ('時', '时'),
    ('間', '间'),
    ('開', '开'),
    ('門', '门'),
    ('問', '问'),
    ('聞', '闻'),
    ('見', '见'),
    ('觀', '观'),
    ('観', '观'),
    ('視', '视'),
    ('覺', '觉'),
    ('覚', '觉'),
    ('親', '亲'),
    ('歡', '欢'),
    ('歓', '欢'),
    ('傷', '伤'),
    ('難', '难'),
    ('離', '离'),
    ('遠', '远'),
    ('長', '长'),
    ('東', '东'),
    ('紅', '红'),
    ('藍', '蓝'),
    ('黒', '黑'),
    ('銀', '银'),
    ('鐵', '铁'),
    ('鋼', '钢'),
    ('協', '协'),
    ('詞', '词'),
    ('詩', '诗'),
    ('畫', '画'),
    ('書', '书'),
    ('寫', '写'),
    ('讀', '读'),
    ('說', '说'),
    ('説', '说'),
    ('話', '话'),
    ('請', '请'),
    ('誰', '谁'),
    ('識', '识'),
    ('認', '认'),
    ('記', '记'),
    ('懷', '怀'),
    ('懐', '怀'),
    ('動', '动'),
    ('靈', '灵'),
    ('霊', '灵'),
    ('體', '体'),
    ('頭', '头'),
    ('臉', '脸'),
    ('淚', '泪'),
    ('飛', '飞'),
    ('鳥', '鸟'),
    ('魚', '鱼'),
    ('馬', '马'),
    ('車', '车'),
    ('鎮', '镇'),
    ('鄉', '乡'),
    ('園', '园'),
    ('樹', '树'),
    ('霧', '雾'),
    ('電', '电'),
    ('陽', '阳'),
    ('陰', '阴'),
    ('曉', '晓'),
    ('暁', '晓'),
    ('節', '节'),
    ('運', '运'),
    ('緣', '缘'),
    ('縁', '缘'),
    ('無', '无'),
    ('虛', '虚'),
    ('對', '对'),
    ('対', '对'),
    ('錯', '错'),
    ('壞', '坏'),
    ('壊', '坏'),
    ('醜', '丑'),
    ('惡', '恶'),
    ('悪', '恶'),
    ('舊', '旧'),
    ('宮', '宫'),
    ('樓', '楼'),
    ('閣', '阁'),
    ('橋', '桥'),
    ('廟', '庙'),
    ('鐘', '钟'),
    ('簫', '箫'),
    ('箏', '筝'),
    ('團', '团'),
    ('団', '团'),
    ('隊', '队'),
    ('獨', '独'),
    ('純', '纯'),
    ('創', '创'),
    ('編', '编'),
    ('數', '数'),
    ('擬', '拟'),
    ('膠', '胶'),
    ('盤', '盘'),
    ('際', '际'),
    ('歐', '欧'),
    ('漢', '汉'),
    ('當', '当'),
    ('搖', '摇'),
    ('滾', '滚'),
    ('調', '调'),
    ('謠', '谣'),
    ('輕', '轻'),
    ('遊', '游'),
    ('戲', '戏'),
    ('戯', '戏'),
    ('兒', '儿'),
    ('禪', '禅'),
    ('來', '来'),
    ('歸', '归'),
    ('帰', '归'),
    ('還', '还'),
    ('轉', '转'),
    ('転', '转'),
    ('願', '愿'),
    ('壽', '寿'),
    ('財', '财'),
    ('貴', '贵'),
    ('貧', '贫'),
    ('窮', '穷'),
    ('鹹', '咸'),
    ('熱', '热'),
    ('溫', '温'),
    ('涼', '凉'),
    ('塵', '尘'),
    ('鑽', '钻'),
    ('鏈', '链'),
    ('環', '环'),
    ('劍', '剑'),
    ('剣', '剑'),
    ('槍', '枪'),
    ('戰', '战'),
    ('戦', '战'),
    ('爭', '争'),
    ('勝', '胜'),
    ('敗', '败'),
    ('俠', '侠'),
    ('滄', '沧'),
    ('棧', '栈'),
    ('簡', '简'),
    ('單', '单'),
    ('単', '单'),
    ('捲', '卷'),
    ('雙', '双'),
    ('殤', '殇'),
    ('楓', '枫'),
    ('後', '后'),
    ('擱', '搁'),
    ('淺', '浅'),
    ('軌', '轨'),
    ('跡', '迹'),
    ('斷', '断'),
    ('約', '约'),
    ('蘭', '兰'),
    ('煙', '烟'),
    ('顏', '颜'),
    ('偉', '伟'),
    ('氣', '气'),
    ('気', '气'),
    ('誇', '夸'),
    ('絲', '丝'),
    ('掛', '挂'),
    ('輪', '轮'),
    ('講', '讲'),
    ('闋', '阕'),
    ('償', '偿'),
    ('繼', '继'),
    ('續', '续'),
    ('過', '过'),
    ('闊', '阔'),
    ('輝', '辉'),
    ('猶', '犹'),
    ('萬', '万'),
    ('與', '与'),
    ('兩', '两'),
    ('嚴', '严'),
    ('喪', '丧'),
    ('豐', '丰'),
    ('臨', '临'),
    ('舉', '举'),
    ('義', '义'),
    ('習', '习'),
    ('買', '买'),
    ('亂', '乱'),
    ('乾', '干'),
    ('產', '产'),
    ('畝', '亩'),
    ('億', '亿'),
    ('僅', '仅'),
    ('從', '从'),
    ('們', '们'),
    ('眾', '众'),
    ('優', '优'),
    ('夥', '伙'),
    ('傘', '伞'),
    ('偽', '伪'),
    ('餘', '余'),
    ('價', '价'),
    ('側', '侧'),
    ('偵', '侦'),
    ('僑', '侨'),
    ('儂', '侬'),
    ('係', '系'),
    ('倆', '俩'),
    ('個', '个'),
    ('倖', '幸'),
    ('倣', '仿'),
    ('値', '值'),
    ('備', '备'),
    ('傢', '家'),
    ('傭', '佣'),
    ('債', '债'),
    ('傾', '倾'),
    ('僕', '仆'),
    ('僥', '侥'),
    ('儉', '俭'),
    ('儔', '俦'),
    ('儕', '侪'),
    ('儘', '尽'),
    ('儲', '储'),
    ('儷', '俪'),
    ('儺', '傩'),
    ('兌', '兑'),
    ('黨', '党'),
    ('內', '内'),
    ('冊', '册'),
    ('軍', '军'),
    ('農', '农'),
    ('塚', '冢'),
    ('沖', '冲'),
    ('決', '决'),
    ('況', '况'),
    ('凍', '冻'),
    ('淨', '净'),
    ('減', '减'),
    ('湊', '凑'),
    ('凜', '凛'),
    ('幾', '几'),
    ('鳳', '凤'),
    ('憑', '凭'),
    ('凱', '凯'),
    ('擊', '击'),
    ('鑿', '凿'),
    ('芻', '刍'),
    ('則', '则'),
    ('剛', '刚'),
    ('刪', '删'),
    ('別', '别'),
    ('剮', '剐'),
    ('劑', '剂'),
    ('剎', '刹'),
    ('剝', '剥'),
    ('劇', '剧'),
    ('剷', '铲'),
    ('劃', '划'),
    ('劊', '刽'),
    ('勸', '劝'),
    ('辦', '办'),
    ('務', '务'),
    ('勵', '励'),
    ('勁', '劲'),
    ('勞', '劳'),
    ('勢', '势'),
    ('勳', '勋'),
];

#[inline]
pub(crate) fn fold_cjk_and_fullwidth(raw: &str) -> String {
    let decoded = decode_html_entities_text(raw);
    let mut out = String::with_capacity(decoded.len());
    for ch in decoded.chars() {
        let mapped = match ch {
            '\u{3000}' | '\t' | '\r' | '\n' => ' ',
            '\u{FF01}'..='\u{FF5E}' => char::from_u32((ch as u32) - 0xFEE0).unwrap_or(ch),
            '【' | '〔' | '〖' => '[',
            '】' | '〕' | '〗' => ']',
            '﹙' => '(',
            '﹚' => ')',
            '《' | '〈' => '<',
            '》' | '〉' => '>',
            '“' | '”' | '〃' => '"',
            '‘' | '’' | '′' | '`' => '\'',
            '–' | '—' | '―' | '−' | '‐' | '‑' => '-',
            '·' | '・' | '•' => ' ',
            '、' => ',',
            _ => {
                let cp = ch as u32;
                if (0x2E80..=0xFAFF).contains(&cp) {
                    char::from_u32(CJK_FOLD_BMP[cp as usize] as u32).unwrap_or(ch)
                } else {
                    ch
                }
            }
        };
        if mapped.is_ascii() {
            out.push(mapped.to_ascii_lowercase());
        } else {
            for lc in mapped.to_lowercase() {
                out.push(lc);
            }
        }
    }
    out
}

static RE_LEADING_TRACK_NO: SafeRegex = SafeRegex::new(|| {
    Regex::new(
        r"(?i)^\s*(?:(?:(?:cd|disc|disk)\s*\d{1,2}\s*[-_./\s]\s*\d{1,3}|[0-9]{1,2}\s*[-_]\s*[0-9]{2,3}|\[\s*\d{1,3}\s*\]|\(\s*\d{1,3}\s*\)|track\s*\d{1,3})\s*(?:[-_.:)\]\s]+)|[0-9]{1,3}\s*[._:]\s*|[0-9]{1,3}\s+-\s+|0[0-9]\s*-\s*|0[0-9]\s+)(.+)$",
    )
    .ok()
});

static RE_BRACKET_SEGMENT: SafeRegex = SafeRegex::new(|| {
    Regex::new(r"\(([^()]*)\)|\[([^\[\]]*)\]|\{([^{}]*)\}").ok()
});

static RE_FORMAT_OR_EDITION_NOISE: SafeRegex = SafeRegex::new(|| {
    Regex::new(
        r"(?i)(?:\b(?:dsd\s*(?:1024|512|256|128|64)?|sacd|shm[-\s]?sacd|shm[-\s]?cd|xrcd(?:24|2)?|k2hd|uhqcd|hqcd|blu[-\s]?spec(?:\s*cd2?)?|mqa|flac|wav|wave|aiff|aif|alac|ape|wavpack|wv|mp3|aac|m4a|ogg|opus|wma|pcm|hi[-\s]?res|hires|lossless|remaster(?:ed)?(?:\s*\d{4})?|\d{4}\s*remaster(?:ed)?|deluxe\s+edition|expanded\s+edition|special\s+edition|anniversary\s+edition|collector'?s\s+edition|limited\s+edition|first\s+press|jp\s+press|\d{2}\s*[-/]\s*(?:44\.1|44|48|88\.2|88|96|176\.4|176|192|352\.8|352|384|705\.6|768)(?:\s*k(?:hz)?)?|(?:16|24|32)\s*[-]?\s*bit|(?:44\.1|44|48|88\.2|88|96|176\.4|176|192|352\.8|352|384|705\.6|768)\s*khz|(?:128|192|256|320)\s*k(?:bps)?)\b|(?:无损|高解析|母带版?|数字重制|数码重制|重制版|日首版|港首版|德首版|美首版|首版|日版|港版|台版|豪华版|典藏版))",
    )
    .ok()
});

static RE_TRAILING_QUALIFIER_SUFFIX: SafeRegex = SafeRegex::new(|| {
    Regex::new(
        r"(?i)(?:(?:\s*[-/:|]\s*|\s+)(?:live(?:\s+(?:in|at|from)\b.*|\s*\d{2,4})?|in\s+concert|concert|unplugged|acoustic(?:\s+ver(?:sion)?\.?)?|instrumental|inst\.?|karaoke|off[-\s]?vocal|vocal\s+off|demo(?:\s+ver(?:sion)?\.?)?|remix|club\s+mix|radio\s+edit|japanese\s+ver(?:sion)?\.?|english\s+ver(?:sion)?\.?)|(?:\s*[-/:|]?\s*)(?:现场版|现场|演唱会版?|不插电版?|伴奏版?|纯音乐伴奏|卡拉ok版?|混音版|粤语版|粤语|国语版|国语|日语版|日文版|英语版|英文版))\s*$",
    )
    .ok()
});

static RE_ARTIST_SPLIT: SafeRegex = SafeRegex::new(|| {
    Regex::new(
        r"(?i)(?:\s+(?:feat\.?|featuring|ft\.?|with|vs\.?|x|×|and)\s+|\s*[/&,;×]\s*)",
    )
    .ok()
});

static RE_KBPS_NUM: SafeRegex = SafeRegex::new(|| {
    Regex::new(r"(?i)(?:^|[^0-9])(\d{2,4})\s*k(?:bps)?(?:$|[^a-z0-9])").ok()
});

static RE_BADGE_PAIR: SafeRegex = SafeRegex::new(|| {
    Regex::new(
        r"(?i)(?:^|[^0-9])(32|24|16)\s*(?:bit)?\s*[-_/]\s*(768|705\.6|384|352\.8|192|176\.4|96|88\.2|48|44\.1|44)",
    )
    .ok()
});

static RE_BADGE_BITS: SafeRegex = SafeRegex::new(|| {
    Regex::new(r"(?i)(?:^|[^0-9])(32|24|16)\s*[-]?\s*bit(?:$|[^a-z0-9])").ok()
});

static RE_BADGE_KHZ: SafeRegex = SafeRegex::new(|| {
    Regex::new(
        r"(?i)(?:^|[^0-9.])(768|705\.6|384|352\.8|192|176\.4|96|88\.2|48|44\.1)\s*k(?:hz)?(?:$|[^a-z0-9])",
    )
    .ok()
});

fn extract_qualifiers_from_segment(seg: &str, tags: &mut BTreeMap<&'static str, ()>) {
    let s = seg.trim();
    if s.is_empty() {
        return;
    }

    if contains_word_or_phrase(s, &["live", "concert"])
        || s.contains("现场")
        || s.contains("演唱会")
        || s.contains("音乐会")
        || s.contains("武道馆")
    {
        tags.insert("live", ());
    }
    if contains_word_or_phrase(s, &["unplugged"]) || s.contains("不插电") {
        tags.insert("unplugged", ());
    }
    if contains_word_or_phrase(s, &["acoustic"]) {
        tags.insert("acoustic", ());
    }
    if contains_word_or_phrase(
        s,
        &[
            "instrumental",
            "inst",
            "karaoke",
            "off vocal",
            "off-vocal",
            "vocal off",
            "backing track",
        ],
    ) || s.contains("伴奏")
        || s.contains("卡拉ok")
        || s.contains("无人声")
    {
        tags.insert("instrumental", ());
    }
    if contains_word_or_phrase(s, &["demo"]) || s.contains("小样") {
        tags.insert("demo", ());
    }
    if contains_word_or_phrase(s, &["remix", "re-mix", "club mix", "extended mix", "bootleg"])
        || s.contains("混音")
        || s.contains("dj版")
    {
        tags.insert("remix", ());
    }
    if contains_word_or_phrase(s, &["radio edit", "radio ver", "radio version"]) {
        tags.insert("radio_edit", ());
    }
    if s.contains("粤语") || s.contains("广东话") || contains_word_or_phrase(s, &["cantonese"])
    {
        tags.insert("lang_yue", ());
    }
    if s.contains("国语") || s.contains("普通话") || contains_word_or_phrase(s, &["mandarin"])
    {
        tags.insert("lang_cmn", ());
    }
    if contains_word_or_phrase(s, &["japanese ver", "japanese version", "jp ver"])
        || s.contains("日语版")
        || s.contains("日文版")
    {
        tags.insert("lang_ja", ());
    }
    if contains_word_or_phrase(s, &["english ver", "english version", "eng ver"])
        || s.contains("英语版")
        || s.contains("英文版")
    {
        tags.insert("lang_en", ());
    }
}

fn contains_word_or_phrase(haystack: &str, phrases: &[&str]) -> bool {
    let bytes = haystack.as_bytes();
    for &phrase in phrases {
        if phrase.is_empty() {
            continue;
        }
        let mut search_from = 0usize;
        while search_from < haystack.len() && haystack.is_char_boundary(search_from) {
            let Some(tail) = haystack.get(search_from..) else {
                break;
            };
            let Some(rel) = tail.find(phrase) else {
                break;
            };
            let start = search_from + rel;
            let end = start + phrase.len();
            let left_ok =
                start == 0 || !bytes[start - 1].is_ascii_alphanumeric();
            let right_ok =
                end >= bytes.len() || !bytes[end].is_ascii_alphanumeric();
            if left_ok && right_ok {
                return true;
            }
            let step = haystack
                .get(start..)
                .and_then(|s| s.chars().next())
                .map_or(phrase.len().max(1), char::len_utf8);
            search_from = start + step;
        }
    }
    false
}

/// Normalize a track or album title into `(canonical_base_title, version_qualifier)`.
///
/// - Decodes HTML entities, folds fullwidth ASCII & CJK Traditional/Shinjitai variants.
/// - Strips leading track/disc numbers (`01.`, `1-02`, `CD1-03`).
/// - Extracts and isolates version qualifiers (`live`, `instrumental`, `acoustic`, `unplugged`,
///   `demo`, `remix`, `radio_edit`, `lang_yue`, `lang_cmn`, `lang_ja`, `lang_en`).
/// - Strips format/remaster/edition noise (`[24-96]`, `(Hi-Res)`, `[FLAC]`, `(Remastered 2023)`,
///   `SACD`, `XRCD`, `Deluxe Edition`).
pub(crate) fn normalize_title_and_qualifier(raw: &str) -> (String, String) {
    let folded = fold_cjk_and_fullwidth(raw);
    let trimmed = folded.trim();
    if trimmed.is_empty() {
        return (String::new(), String::new());
    }

    // Strip leading track numbers when remainder is non-empty
    let mut working = if let Some(caps) = RE_LEADING_TRACK_NO.captures(trimmed) {
        let rest = caps.get(1).map(|m| m.as_str().trim()).unwrap_or("");
        if rest.is_empty() {
            trimmed.to_string()
        } else {
            rest.to_string()
        }
    } else {
        trimmed.to_string()
    };

    let mut qualifiers: BTreeMap<&'static str, ()> = BTreeMap::new();

    // Inspect and selectively strip bracketed segments `(...)` / `[...]` / `{...}`
    let mut rebuilt = String::with_capacity(working.len());
    let mut last_end = 0usize;
    let mut had_brackets = false;
    for caps in RE_BRACKET_SEGMENT.captures_iter(&working) {
        had_brackets = true;
        let Some(m) = caps.get(0) else {
            continue;
        };
        if let Some(before) = working.get(last_end..m.start()) {
            rebuilt.push_str(before);
        }
        let inner = caps
            .get(1)
            .or_else(|| caps.get(2))
            .or_else(|| caps.get(3))
            .map(|g| g.as_str().trim())
            .unwrap_or("");

        let before_q = qualifiers.len();
        extract_qualifiers_from_segment(inner, &mut qualifiers);
        let found_qualifier = qualifiers.len() > before_q
            || inner.eq_ignore_ascii_case("live")
            || inner.contains("伴奏")
            || inner.contains("现场");
        let is_noise = found_qualifier || is_bracket_format_or_edition_noise(inner);

        if is_noise {
            rebuilt.push(' ');
        } else {
            rebuilt.push(' ');
            rebuilt.push_str(inner);
            rebuilt.push(' ');
        }
        last_end = m.end();
    }
    if had_brackets {
        if let Some(after) = working.get(last_end..) {
            rebuilt.push_str(after);
        }
        if !collapse_alnum_text(&rebuilt).is_empty() {
            working = rebuilt;
        }
    }

    // Extract & strip trailing unbracketed version qualifiers (`晴天 - Live`, `晴天 伴奏`, etc.)
    loop {
        let Some(m) = RE_TRAILING_QUALIFIER_SUFFIX.find(&working) else {
            break;
        };
        let prefix = working.get(..m.start()).unwrap_or("").trim();
        if collapse_alnum_text(prefix).is_empty() {
            break;
        }
        extract_qualifiers_from_segment(m.as_str(), &mut qualifiers);
        working = prefix.to_string();
    }

    // Strip unbracketed audio format / remaster / edition keywords (`SACD`, `XRCD`, `Deluxe Edition`, etc.)
    let stripped_noise = RE_FORMAT_OR_EDITION_NOISE.replace_all(&working, " ");
    let clean_base = collapse_alnum_text(&stripped_noise);
    let final_base = if clean_base.is_empty() {
        collapse_alnum_text(&working)
    } else {
        clean_base
    };

    let qualifier_str = qualifiers.keys().copied().collect::<Vec<_>>().join("+");
    (final_base, qualifier_str)
}

fn is_bracket_format_or_edition_noise(inner: &str) -> bool {
    let t = inner.trim();
    if t.is_empty() {
        return true;
    }
    if RE_FORMAT_OR_EDITION_NOISE.is_match(t) {
        return true;
    }
    // Disc / CD markers like `(Disc 1)`, `[CD2]` are NOT noise if they distinguish Disc 1 vs Disc 2,
    // so keep `disc 1` / `cd 2` in the title to avoid merging multi-disc albums!
    // Pure year brackets like `(2023)` or `[1994]` on remasters:
    if t.len() == 4 && t.bytes().all(|b| b.is_ascii_digit()) {
        return true;
    }
    false
}

fn collapse_alnum_text(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut prev_space = true;
    for ch in input.chars() {
        if ch.is_alphanumeric() {
            out.push(ch);
            prev_space = false;
        } else if !prev_space {
            out.push(' ');
            prev_space = true;
        }
    }
    out.trim().to_string()
}

pub(crate) fn strip_redundant_leading_artist(norm_title: &str, norm_artist: &str) -> String {
    if norm_title.is_empty() || norm_artist.is_empty() {
        return norm_title.to_string();
    }
    if let Some(rest) = norm_title.strip_prefix(norm_artist) {
        let trimmed = rest.trim();
        if !trimmed.is_empty() && rest.starts_with(' ') {
            return trimmed.to_string();
        }
    }
    norm_title.to_string()
}

pub(crate) fn normalize_artist_profile(raw_artist: &str) -> ArtistProfile {
    let folded = fold_cjk_and_fullwidth(raw_artist);
    let cleaned_brackets = RE_FORMAT_OR_EDITION_NOISE.replace_all(&folded, " ");
    let mut entities: Vec<String> = Vec::new();
    for part in RE_ARTIST_SPLIT.split(&cleaned_brackets) {
        let norm = collapse_alnum_text(part);
        if !norm.is_empty() && !entities.contains(&norm) {
            entities.push(norm);
        }
    }

    let full_norm = collapse_alnum_text(&cleaned_brackets);
    let is_unknown = full_norm.is_empty() || is_unknown_artist_str(&full_norm);
    let primary_artist = entities
        .first()
        .cloned()
        .unwrap_or_else(|| full_norm.clone());

    ArtistProfile {
        full_norm,
        primary_artist,
        entities,
        is_unknown,
    }
}

pub(crate) fn is_unknown_artist_str(s: &str) -> bool {
    let folded = fold_cjk_and_fullwidth(s);
    let norm = collapse_alnum_text(&folded);
    matches!(
        norm.as_str(),
        ""
            | "unknown artist"
            | "unknown"
            | "未知歌手"
            | "未知艺人"
            | "未知艺术家"
            | "未知"
    )
}

pub(crate) fn is_generic_placeholder_title(norm_title: &str) -> bool {
    if norm_title.is_empty() || norm_title == "unknown" || norm_title == "unknown title" {
        return true;
    }
    if let Some(rest) = norm_title
        .strip_prefix("track")
        .or_else(|| norm_title.strip_prefix("audiotrack"))
    {
        let t = rest.trim();
        if !t.is_empty() && t.bytes().all(|b| b.is_ascii_digit()) {
            return true;
        }
    }
    false
}

pub(crate) fn is_specific_title_for_unknown_artist(norm_title: &str) -> bool {
    if is_generic_placeholder_title(norm_title) {
        return false;
    }
    let mut cjk_chars = 0usize;
    let mut latin_chars = 0usize;
    for ch in norm_title.chars() {
        if is_cjk_like_char(ch) {
            cjk_chars += 1;
        } else if ch.is_ascii_alphanumeric() || ch.is_alphabetic() {
            latin_chars += 1;
        }
    }
    cjk_chars >= 3 || latin_chars >= 6
}

#[inline]
fn is_cjk_like_char(ch: char) -> bool {
    let cp = ch as u32;
    (0x2E80..=0x9FFF).contains(&cp)
        || (0x3040..=0x30FF).contains(&cp)
        || (0xAC00..=0xD7AF).contains(&cp)
        || (0xF900..=0xFAFF).contains(&cp)
}

// ============================================================================
// Similarity Metrics (Character-2gram Dice + Token Jaccard) & Number Guards
// ============================================================================

pub(crate) fn text_similarity(a: &str, b: &str) -> f64 {
    if a == b {
        return if a.is_empty() { 0.0 } else { 1.0 };
    }
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }

    let dice = char_bigram_dice(a, b);
    let jaccard = token_and_cjk_jaccard(a, b);
    (0.65 * dice + 0.35 * jaccard).clamp(0.0, 1.0)
}

fn char_bigram_dice(a: &str, b: &str) -> f64 {
    let ca: Vec<char> = a.chars().filter(|c| !c.is_whitespace()).collect();
    let cb: Vec<char> = b.chars().filter(|c| !c.is_whitespace()).collect();
    if ca.is_empty() || cb.is_empty() {
        return 0.0;
    }
    if ca.len() == 1 || cb.len() == 1 {
        return if ca == cb { 1.0 } else { 0.0 };
    }

    let mut ga: Vec<(char, char)> = ca.windows(2).map(|w| (w[0], w[1])).collect();
    let mut gb: Vec<(char, char)> = cb.windows(2).map(|w| (w[0], w[1])).collect();
    ga.sort_unstable();
    gb.sort_unstable();

    let mut ia = 0usize;
    let mut ib = 0usize;
    let mut inter = 0usize;
    while ia < ga.len() && ib < gb.len() {
        match ga[ia].cmp(&gb[ib]) {
            std::cmp::Ordering::Equal => {
                inter += 1;
                ia += 1;
                ib += 1;
            }
            std::cmp::Ordering::Less => ia += 1,
            std::cmp::Ordering::Greater => ib += 1,
        }
    }

    (2.0 * (inter as f64)) / ((ga.len() + gb.len()) as f64)
}

fn token_and_cjk_jaccard(a: &str, b: &str) -> f64 {
    let mut ta = extract_hybrid_tokens(a);
    let mut tb = extract_hybrid_tokens(b);
    if ta.is_empty() || tb.is_empty() {
        return 0.0;
    }
    ta.sort_unstable();
    ta.dedup();
    tb.sort_unstable();
    tb.dedup();

    let mut ia = 0usize;
    let mut ib = 0usize;
    let mut inter = 0usize;
    while ia < ta.len() && ib < tb.len() {
        match ta[ia].cmp(&tb[ib]) {
            std::cmp::Ordering::Equal => {
                inter += 1;
                ia += 1;
                ib += 1;
            }
            std::cmp::Ordering::Less => ia += 1,
            std::cmp::Ordering::Greater => ib += 1,
        }
    }

    let union = ta.len() + tb.len() - inter;
    if union == 0 {
        0.0
    } else {
        (inter as f64) / (union as f64)
    }
}

fn extract_hybrid_tokens(s: &str) -> Vec<String> {
    let mut tokens: Vec<String> = Vec::new();
    for word in s.split_whitespace() {
        let chars: Vec<char> = word.chars().collect();
        let all_cjk = !chars.is_empty() && chars.iter().all(|&c| is_cjk_like_char(c));
        if all_cjk {
            if chars.len() <= 2 {
                tokens.push(word.to_string());
                for ch in chars {
                    tokens.push(ch.to_string());
                }
            } else {
                for win in chars.windows(2) {
                    let mut g = String::with_capacity(8);
                    g.push(win[0]);
                    g.push(win[1]);
                    tokens.push(g);
                }
            }
        } else {
            tokens.push(word.to_string());
        }
    }
    tokens
}

pub(crate) fn compute_artist_similarity(a: &ArtistProfile, b: &ArtistProfile) -> f64 {
    if a.is_unknown || b.is_unknown {
        return 0.0;
    }
    if a.full_norm == b.full_norm {
        return 1.0;
    }

    let mut best = text_similarity(&a.full_norm, &b.full_norm);

    // Same primary lead artist ("周杰伦" vs "周杰伦 feat. 费玉清", "Taylor Swift" vs "Taylor Swift & Ed Sheeran")
    if !a.primary_artist.is_empty() && a.primary_artist == b.primary_artist {
        best = best.max(0.88);
    }

    // Multi-artist entity overlap ("费玉清 / 周杰伦" vs "周杰伦")
    for ea in &a.entities {
        for eb in &b.entities {
            if ea == eb {
                best = best.max(0.85);
            } else {
                let esim = text_similarity(ea, eb);
                if esim >= 0.85 {
                    best = best.max(esim * 0.90);
                }
            }
        }
    }

    best.clamp(0.0, 1.0)
}

pub(crate) fn compute_tracklist_jaccard(a: &HashSet<String>, b: &HashSet<String>) -> f64 {
    if a.len() < 2 || b.len() < 2 {
        return 0.0;
    }
    let inter = a.intersection(b).count();
    let union = a.len() + b.len() - inter;
    if union == 0 {
        0.0
    } else {
        (inter as f64) / (union as f64)
    }
}

/// Prevent fuzzy merging of numbered volumes, discs, or classical movements
/// (e.g. `Op. 28 No. 1` vs `Op. 28 No. 2`, `Greatest Hits Vol. 1` vs `Vol. 2`, `CD 1` vs `CD 2`).
pub(crate) fn has_conflicting_number_tokens(a: &str, b: &str) -> bool {
    if a == b {
        return false;
    }
    let na = extract_sequence_numbers(a);
    let nb = extract_sequence_numbers(b);
    !na.is_empty() && !nb.is_empty() && na != nb
}

fn extract_sequence_numbers(s: &str) -> Vec<String> {
    let mut nums: Vec<String> = Vec::new();
    for tok in s.split_whitespace() {
        if tok.bytes().all(|b| b.is_ascii_digit()) {
            let trimmed = tok.trim_start_matches('0');
            nums.push(if trimmed.is_empty() {
                "0".to_string()
            } else {
                trimmed.to_string()
            });
            continue;
        }
        if let Some(roman_val) = parse_small_roman_token(tok) {
            nums.push(roman_val.to_string());
        }
    }
    nums
}

fn parse_small_roman_token(tok: &str) -> Option<u8> {
    match tok {
        "ii" => Some(2),
        "iii" => Some(3),
        "iv" => Some(4),
        "vi" => Some(6),
        "vii" => Some(7),
        "viii" => Some(8),
        "ix" => Some(9),
        _ => None,
    }
}

pub(crate) fn take_char_prefix(s: &str, max_chars: usize) -> String {
    s.chars()
        .filter(|c| !c.is_whitespace())
        .take(max_chars)
        .collect()
}

pub(crate) fn representative_title_shingles(norm_title: &str) -> Vec<String> {
    let compact: Vec<char> = norm_title.chars().filter(|c| !c.is_whitespace()).collect();
    if compact.is_empty() {
        return Vec::new();
    }
    if compact.len() <= 2 {
        return vec![compact.into_iter().collect()];
    }

    let mut out: Vec<String> = Vec::with_capacity(3);
    let positions = [0usize, (compact.len() - 2) / 2, compact.len() - 2];
    for pos in positions {
        let mut s = String::with_capacity(8);
        s.push(compact[pos]);
        s.push(compact[pos + 1]);
        if !out.contains(&s) {
            out.push(s);
        }
    }
    out
}

// ============================================================================
// File Fingerprinting, Format Helpers & Path Utilities
// ============================================================================

/// Fast 3-window MD5 content hash (`head 32 KiB` + `mid 32 KiB` + `tail 32 KiB` + exact byte length).
pub(crate) fn compute_three_window_md5(path: &Path) -> Option<(u64, [u8; 16])> {
    let mut f = File::open(path).ok()?;
    let file_len = f.metadata().ok()?.len();
    if file_len <= MIN_FINGERPRINT_FILE_BYTES {
        return None;
    }

    let mut hasher = Md5::new();
    hasher.update(file_len.to_le_bytes());

    let full_threshold = (FINGERPRINT_WINDOW_BYTES * 3) as u64;
    if file_len <= full_threshold {
        let mut buf = Vec::with_capacity(file_len as usize);
        f.read_to_end(&mut buf).ok()?;
        hasher.update(&buf);
    } else {
        let mut win = vec![0u8; FINGERPRINT_WINDOW_BYTES];

        // Head 32 KiB
        f.seek(SeekFrom::Start(0)).ok()?;
        f.read_exact(&mut win).ok()?;
        hasher.update(&win);

        // Middle 32 KiB
        let mid_offset = (file_len / 2).saturating_sub((FINGERPRINT_WINDOW_BYTES / 2) as u64);
        f.seek(SeekFrom::Start(mid_offset)).ok()?;
        f.read_exact(&mut win).ok()?;
        hasher.update(&win);

        // Tail 32 KiB
        let tail_offset = file_len - (FINGERPRINT_WINDOW_BYTES as u64);
        f.seek(SeekFrom::Start(tail_offset)).ok()?;
        f.read_exact(&mut win).ok()?;
        hasher.update(&win);
    }

    let raw = hasher.finalize();
    let mut digest = [0u8; 16];
    digest.copy_from_slice(&raw);
    Some((file_len, digest))
}

fn resolve_effective_format_upper(format: &str, file_path: &str) -> String {
    let trimmed = format.trim();
    if !trimmed.is_empty() && !trimmed.eq_ignore_ascii_case("audio") {
        return trimmed.to_ascii_uppercase();
    }
    Path::new(file_path)
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_uppercase())
        .unwrap_or_default()
}

fn is_dsd_format_or_rate(fmt_upper: &str, sample_rate: u32) -> bool {
    sample_rate >= 2_822_400
        || fmt_upper.contains("DSD")
        || fmt_upper.contains("DSF")
        || fmt_upper.contains("DFF")
        || fmt_upper.contains("SACD")
}

fn infer_dsd_sample_rate(fmt_upper: &str, sample_rate: u32) -> u32 {
    if sample_rate >= 2_822_400 {
        return sample_rate;
    }
    if fmt_upper.contains("1024") {
        45_158_400
    } else if fmt_upper.contains("512") {
        22_579_200
    } else if fmt_upper.contains("256") {
        11_289_600
    } else if fmt_upper.contains("128") {
        5_644_800
    } else {
        2_822_400
    }
}

fn is_lossless_pcm_format_label(fmt_upper: &str) -> bool {
    matches!(
        fmt_upper,
        "FLAC" | "WAV" | "WAVE" | "AIFF" | "AIF" | "ALAC" | "APE" | "WV" | "WAVPACK" | "PCM"
    ) || fmt_upper.contains("FLAC")
        || fmt_upper.contains("WAV")
        || fmt_upper.contains("AIFF")
        || fmt_upper.contains("ALAC")
        || fmt_upper.contains("APE")
        || fmt_upper.contains("PCM")
}

fn is_lossy_format_label(fmt_upper: &str) -> bool {
    if fmt_upper.contains("ALAC") {
        return false;
    }
    matches!(
        fmt_upper,
        "MP3" | "AAC" | "M4A" | "OGG" | "OPUS" | "WMA"
    ) || fmt_upper.contains("MP3")
        || fmt_upper.contains("AAC")
        || fmt_upper.contains("OGG")
        || fmt_upper.contains("OPUS")
        || fmt_upper.contains("WMA")
}

fn is_lossy_badge_label(badge_upper: &str) -> bool {
    if badge_upper.contains("ALAC") || badge_upper.contains("FLAC") || badge_upper.contains("WAV") {
        return false;
    }
    badge_upper.contains("MP3")
        || badge_upper.contains("AAC")
        || badge_upper.contains("M4A")
        || badge_upper.contains("OGG")
        || badge_upper.contains("OPUS")
        || badge_upper.contains("WMA")
}

fn is_lossless_badge_label(badge_upper: &str) -> bool {
    badge_upper.contains("FLAC")
        || badge_upper.contains("WAV")
        || badge_upper.contains("AIFF")
        || badge_upper.contains("AIF")
        || badge_upper.contains("ALAC")
        || badge_upper.contains("APE")
        || badge_upper.contains("WV")
        || badge_upper.contains("PCM")
        || badge_upper.contains("HI-RES")
        || badge_upper.contains("HIRES")
        || badge_upper.contains("MQA")
        || badge_upper.contains("XRCD")
        || badge_upper.contains("K2HD")
}

fn parse_kbps_from_badge(badge_upper: &str) -> Option<u32> {
    RE_KBPS_NUM
        .captures(badge_upper)
        .and_then(|c| c.get(1))
        .and_then(|m| m.as_str().parse::<u32>().ok())
}

fn parse_pcm_bits_and_rate(badge_upper: &str) -> (u16, u32) {
    if let Some(caps) = RE_BADGE_PAIR.captures(badge_upper) {
        let bits = caps
            .get(1)
            .and_then(|m| m.as_str().parse::<u16>().ok())
            .unwrap_or(0);
        let rate = caps
            .get(2)
            .map(|m| khz_token_to_hz(m.as_str()))
            .unwrap_or(0);
        return (bits, rate);
    }

    let bits = RE_BADGE_BITS
        .captures(badge_upper)
        .and_then(|c| c.get(1))
        .and_then(|m| m.as_str().parse::<u16>().ok())
        .unwrap_or(0);
    let rate = RE_BADGE_KHZ
        .captures(badge_upper)
        .and_then(|c| c.get(1))
        .map(|m| khz_token_to_hz(m.as_str()))
        .unwrap_or(0);
    (bits, rate)
}

fn khz_token_to_hz(tok: &str) -> u32 {
    match tok {
        "44" | "44.1" => 44_100,
        "48" => 48_000,
        "88.2" => 88_200,
        "96" => 96_000,
        "176.4" => 176_400,
        "192" => 192_000,
        "352.8" => 352_800,
        "384" => 384_000,
        "705.6" => 705_600,
        "768" => 768_000,
        _ => tok
            .parse::<f64>()
            .ok()
            .map(|v| (v * 1000.0).round() as u32)
            .unwrap_or(0),
    }
}

fn canonical_track_codec(track: &LocalTrack) -> String {
    let fmt = resolve_effective_format_upper(&track.format, &track.file_path);
    if is_dsd_format_or_rate(&fmt, track.sample_rate) {
        return format!("DSD:{}", infer_dsd_sample_rate(&fmt, track.sample_rate));
    }
    if fmt == "AIF" || fmt == "AIFF" {
        return "AIFF".to_string();
    }
    if fmt == "WAVE" || fmt == "WAV" {
        return "WAV".to_string();
    }
    if fmt == "WAVPACK" || fmt == "WV" {
        return "WV".to_string();
    }
    fmt
}

fn same_track_audio_spec(a: &LocalTrack, b: &LocalTrack) -> bool {
    let ca = canonical_track_codec(a);
    let cb = canonical_track_codec(b);
    if ca != cb || a.sample_rate != b.sample_rate || a.bit_depth != b.bit_depth {
        return false;
    }
    if is_lossy_format_label(&ca)
        && a.bitrate_kbps > 0
        && b.bitrate_kbps > 0
        && a.bitrate_kbps.abs_diff(b.bitrate_kbps) >= 32
    {
        return false;
    }
    true
}

#[inline]
fn clean_duration(d: f64) -> f64 {
    if d.is_finite() && d > 0.0 {
        d
    } else {
        0.0
    }
}

#[inline]
fn is_virtual_sacd_uri(raw: &str) -> bool {
    raw.trim()
        .as_bytes()
        .get(..11)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b"sacd-iso://"))
}

fn fast_lexical_path_key(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if is_virtual_sacd_uri(trimmed) {
        return trimmed.to_ascii_lowercase();
    }
    let stripped = trimmed.strip_prefix(r"\\?\").unwrap_or(trimmed);
    let mut normalized = stripped.replace('\\', "/");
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

fn canonical_path_key(path: &Path) -> String {
    if path.as_os_str().is_empty() {
        return String::new();
    }
    let resolved = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    fast_lexical_path_key(&resolved.to_string_lossy())
}

fn lookup_physical_file_size(
    raw_file_path: &str,
    fast_key: &str,
    probe_size_map: &HashMap<String, u64>,
) -> u64 {
    if let Some(&sz) = probe_size_map.get(fast_key) {
        if sz > 0 {
            return sz;
        }
    }
    if let Some(&sz) = probe_size_map.get(raw_file_path) {
        if sz > 0 {
            return sz;
        }
    }
    let p = Path::new(raw_file_path);
    let canon_key = canonical_path_key(p);
    if !canon_key.is_empty() {
        if let Some(&sz) = probe_size_map.get(&canon_key) {
            if sz > 0 {
                return sz;
            }
        }
    }
    fs::metadata(p).map(|m| m.len()).unwrap_or(0)
}

fn measure_album_folder_audio_bytes(
    album: &LocalAlbum,
    all_folder_keys: &HashMap<String, String>,
) -> u64 {
    let album_dir = Path::new(&album.folder_path);
    if !album_dir.is_dir() {
        return 0;
    }

    let mut seen_keys: HashSet<String> = HashSet::new();
    let mut total: u64 = 0;

    for entry in WalkDir::new(album_dir)
        .max_depth(4)
        .follow_links(false)
        .into_iter()
        .filter_entry(|e| {
            if e.depth() == 0 {
                return true;
            }
            if let Some(name) = e.file_name().to_str() {
                if e.file_type().is_dir() && is_junk_directory_name(name) {
                    return false;
                }
                if e.file_type().is_file() && is_junk_filename(name) {
                    return false;
                }
            }
            if e.file_type().is_dir() {
                let sub_key = fast_lexical_path_key(&e.path().to_string_lossy());
                if let Some(owner_id) = all_folder_keys.get(&sub_key) {
                    if owner_id != &album.id {
                        return false;
                    }
                }
            }
            true
        })
        .flatten()
    {
        if entry.file_type().is_file() && is_supported_audio_file(entry.path()) {
            let key = fast_lexical_path_key(&entry.path().to_string_lossy());
            if !key.is_empty() && seen_keys.insert(key) {
                let len = entry.metadata().map(|m| m.len()).unwrap_or(0);
                total = total.saturating_add(len);
            }
        }
    }

    total
}

fn disambiguate_group_key(
    base: String,
    fallback_id: &str,
    used: &mut HashSet<String>,
) -> String {
    if used.insert(base.clone()) {
        return base;
    }
    let with_id = format!("{base}::{fallback_id}");
    if used.insert(with_id.clone()) {
        return with_id;
    }
    let mut n = 2u32;
    loop {
        let cand = format!("{base}#{n}");
        if used.insert(cand.clone()) {
            return cand;
        }
        n = n.saturating_add(1);
    }
}


// ============================================================================
// Unit Tests
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn make_album(id: &str, title: &str, artist: &str, badge: &str, folder: &Path) -> LocalAlbum {
        LocalAlbum {
            id: id.to_string(),
            title: title.to_string(),
            artist: artist.to_string(),
            format_badge: badge.to_string(),
            sample_rate: 0,
            bit_depth: 0,
            cover_path: None,
            cover_updated_at: 0,
            folder_path: folder.to_string_lossy().into_owned(),
            track_count: 1,
            total_duration_secs: 269.0,
            is_favorite: false,
            added_at: 1_735_000_000,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn make_track(
        id: &str,
        album_id: &str,
        track_no: u32,
        title: &str,
        artist: &str,
        file_path: &Path,
        duration_secs: f64,
        format: &str,
        sample_rate: u32,
        bit_depth: u16,
        bitrate_kbps: u32,
    ) -> LocalTrack {
        LocalTrack {
            id: id.to_string(),
            album_id: album_id.to_string(),
            disc_no: 1,
            track_no,
            title: title.to_string(),
            artist: artist.to_string(),
            file_path: file_path.to_string_lossy().into_owned(),
            cue_path: None,
            start_secs: 0.0,
            end_secs: None,
            duration_secs,
            format: format.to_string(),
            sample_rate,
            bit_depth,
            channels: 2,
            bitrate_kbps,
            is_favorite: false,
            cover_path: None,
        }
    }

    fn write_patterned_file(path: &Path, byte_len: usize, seed: u8) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        let mut buf = Vec::with_capacity(byte_len);
        let mut state: u32 = (seed as u32)
            .wrapping_mul(2_654_435_761)
            .wrapping_add(0x9E37_79B9)
            .max(1);
        for i in 0..byte_len {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            buf.push(((state & 0xFF) as u8).wrapping_add((i & 0xFF) as u8));
        }
        fs::write(path, &buf).unwrap();
    }

    fn insert_album(db: &Database, album: &LocalAlbum, tracks: &[LocalTrack]) {
        db.upsert_local_album(album).unwrap();
        db.replace_album_tracks(&album.id, tracks).unwrap();
    }

    /// Resolve the persisted track id for `title` inside `album_id`.
    fn track_id_by_title(db: &Database, album_id: &str, title: &str) -> String {
        db.get_album_tracks(album_id)
            .unwrap()
            .into_iter()
            .find(|t| t.title == title)
            .map(|t| t.id)
            .unwrap_or_else(|| panic!("track '{title}' not found in album {album_id}"))
    }

    fn scan(db: &Database, opts: DedupScanOptions) -> FullLibraryDedupReport {
        scan_full_library_dedup_with_options(db, opts, &DedupScanCancelToken::new(), |_| {})
            .unwrap()
    }

    fn group_containing<'a>(report: &'a FullLibraryDedupReport, track_id: &str) -> Option<&'a DedupTrackGroup> {
        report
            .track_groups
            .iter()
            .find(|g| g.members.iter().any(|m| m.track.id == track_id))
    }

    #[test]
    fn live_label_detection_is_word_boundary_and_utf8_safe() {
        for live in [
            "晴天 (Live)",
            "Hotel California - Live",
            "Live at Budokan",
            "[Live in Tokyo 1998]",
            "MTV Unplugged",
            "2004 无与伦比演唱会",
            "現場版",
            "维也纳新年音乐会",
            "武道館ライブ 武道館",
            "红馆 1999",
            "拉阔音乐会",
            "The Concert in Central Park",
            "Artist - Live - 2004",
            "晴天live版",
        ] {
            assert!(is_live_label(live), "expected live: {live}");
        }
        for studio in [
            "Alive",
            "Still Alive",
            "Deliver Me",
            "Oliver Twist",
            "Live Forever",
            "Piano Concerto No. 1",
            "叶惠美",
            "",
            "晴天",
            "Delivery",
        ] {
            assert!(!is_live_label(studio), "expected studio: {studio}");
        }
        assert!(is_upsampled_label("Album [24-96 Upsampled]"));
        assert!(is_upsampled_label("某专辑 升频版"));
        assert!(!is_upsampled_label("Samples of Love"));
    }

    #[test]
    fn quality_tiers_dsd_gt_hires_by_rate_gt_cd_gt_lossy_and_upsample_penalty() {
        let p = Path::new("/music/x.flac");
        let dsd = make_track("d", "a", 1, "t", "a", Path::new("/m/x.dsf"), 1.0, "DSF", 2_822_400, 1, 0);
        let h192 = make_track("h192", "a", 1, "t", "a", p, 1.0, "FLAC", 192_000, 24, 4_000);
        let h96 = make_track("h96", "a", 1, "t", "a", p, 1.0, "FLAC", 96_000, 24, 3_000);
        let h48_32 = make_track("h48", "a", 1, "t", "a", p, 1.0, "FLAC", 48_000, 32, 2_000);
        let cd = make_track("cd", "a", 1, "t", "a", p, 1.0, "FLAC", 44_100, 16, 900);
        let mp3 = make_track("mp3", "a", 1, "t", "a", Path::new("/m/x.mp3"), 1.0, "MP3", 44_100, 0, 320);
        let s = compute_audiophile_track_quality_score;
        assert!(s(&dsd) > s(&h192));
        assert!(s(&h192) > s(&h96));
        assert!(s(&h96) > s(&h48_32));
        assert!(s(&h48_32) > s(&cd));
        assert!(s(&cd) > s(&mp3));
        assert!(rank_quality_score(s(&h96), true) < s(&cd));
        assert!(rank_quality_score(s(&h96), true) > s(&mp3));
    }

    #[test]
    fn studio_16_44_is_kept_over_live_24_48_when_preferring_original() {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        let studio_dir = root.join("Jay - Ye Hui Mei");
        let live_dir = root.join("Jay - 2004 Incomparable Concert");

        let studio_album = make_album("alb-studio", "叶惠美", "周杰伦", "FLAC 16/44.1", &studio_dir);
        let live_album = make_album("alb-live", "2004 无与伦比演唱会", "周杰伦", "FLAC 24/48", &live_dir);
        let studio_track = make_track(
            "trk-studio", "alb-studio", 1, "晴天", "周杰伦",
            &studio_dir.join("01 晴天.flac"), 269.0, "FLAC", 44_100, 16, 950,
        );
        let live_track = make_track(
            "trk-live", "alb-live", 1, "晴天 (Live)", "周杰伦",
            &live_dir.join("01 晴天 (Live).flac"), 301.0, "FLAC", 48_000, 24, 2_300,
        );
        let db = Database::new_in_memory().unwrap();
        insert_album(&db, &studio_album, &[studio_track]);
        insert_album(&db, &live_album, &[live_track]);
        let studio_id = track_id_by_title(&db, "alb-studio", "晴天");
        let live_id = track_id_by_title(&db, "alb-live", "晴天 (Live)");

        // prefer_original_drop_live = true -> one live_variant group, studio first & kept.
        let report = scan(
            &db,
            DedupScanOptions {
                include_similar: false,
                prefer_original_drop_live: true,
                include_standalone_live: false,
            },
        );
        assert!(report.prefer_original_drop_live);
        assert!(!report.include_standalone_live);
        let group = group_containing(&report, &studio_id).expect("studio + live grouped");
        assert_eq!(group.match_kind, "live_variant");
        assert_eq!(group.members.len(), 2);
        assert_eq!(group.members[0].track.id, studio_id);
        assert!(group.members[0].recommended_keep);
        assert!(!group.members[0].is_live);
        assert!(group.members[0].is_native_master);
        assert_eq!(group.members[1].track.id, live_id);
        assert!(!group.members[1].recommended_keep);
        assert!(group.members[1].is_live);

        // prefer_original_drop_live = false -> live never merges with the studio master.
        let isolated = scan(
            &db,
            DedupScanOptions {
                include_similar: true,
                prefer_original_drop_live: false,
                include_standalone_live: false,
            },
        );
        assert!(group_containing(&isolated, &studio_id).is_none());
        assert!(group_containing(&isolated, &live_id).is_none());

        // include_standalone_live -> the ungrouped live take is a 1-member removal candidate.
        let standalone = scan(
            &db,
            DedupScanOptions {
                include_similar: true,
                prefer_original_drop_live: false,
                include_standalone_live: true,
            },
        );
        assert!(standalone.include_standalone_live);
        let sg = group_containing(&standalone, &live_id).expect("standalone live group");
        assert_eq!(sg.match_kind, "standalone_live");
        assert_eq!(sg.members.len(), 1);
        assert!(!sg.members[0].recommended_keep);
        assert!(sg.members[0].is_live);
        assert!(group_containing(&standalone, &studio_id).is_none());
        let live_album_group = standalone
            .album_groups
            .iter()
            .find(|g| g.editions.iter().any(|e| e.album.id == "alb-live"))
            .expect("standalone live album group");
        assert_eq!(live_album_group.match_kind, "standalone_live");
        assert!(!live_album_group.editions[0].recommended_keep);
        assert!(live_album_group.editions[0].is_live);
    }

    #[test]
    fn instrumental_and_remix_variants_never_merge_with_studio() {
        let dir = TempDir::new().unwrap();
        let root = dir.path().join("Album");
        let album = make_album("alb-1", "叶惠美", "周杰伦", "FLAC 16/44.1", &root);
        let tracks = vec![
            make_track("t-1", "alb-1", 1, "晴天", "周杰伦", &root.join("01.flac"), 269.0, "FLAC", 44_100, 16, 950),
            make_track("t-2", "alb-1", 2, "晴天 (伴奏)", "周杰伦", &root.join("02.flac"), 269.0, "FLAC", 44_100, 16, 950),
            make_track("t-3", "alb-1", 3, "晴天 - Instrumental", "周杰伦", &root.join("03.flac"), 269.5, "FLAC", 44_100, 16, 950),
            make_track("t-4", "alb-1", 4, "晴天 (Remix)", "周杰伦", &root.join("04.flac"), 270.0, "FLAC", 44_100, 16, 950),
        ];
        let db = Database::new_in_memory().unwrap();
        insert_album(&db, &album, &tracks);
        let studio_id = track_id_by_title(&db, "alb-1", "晴天");
        let inst_a = track_id_by_title(&db, "alb-1", "晴天 (伴奏)");
        let inst_b = track_id_by_title(&db, "alb-1", "晴天 - Instrumental");
        let remix = track_id_by_title(&db, "alb-1", "晴天 (Remix)");

        for prefer in [true, false] {
            let report = scan(
                &db,
                DedupScanOptions {
                    include_similar: true,
                    prefer_original_drop_live: prefer,
                    include_standalone_live: false,
                },
            );
            assert!(group_containing(&report, &studio_id).is_none(), "prefer={prefer}");
            assert!(group_containing(&report, &remix).is_none(), "prefer={prefer}");
            // Both instrumental spellings may group with each other, never with studio/remix.
            if let Some(g) = group_containing(&report, &inst_a) {
                assert!(g.members.iter().all(|m| m.track.id == inst_a || m.track.id == inst_b));
            }
        }
    }

    #[test]
    fn byte_identical_files_cluster_as_exact_despite_different_tags() {
        let dir = TempDir::new().unwrap();
        let a_dir = dir.path().join("Rip A");
        let b_dir = dir.path().join("Rip B");
        let a_file = a_dir.join("track01.flac");
        let b_file = b_dir.join("totally different name.flac");
        write_patterned_file(&a_file, 200 * 1024, 7);
        write_patterned_file(&b_file, 200 * 1024, 7);
        // Different content, same size: must NOT match.
        let c_file = b_dir.join("other.flac");
        write_patterned_file(&c_file, 200 * 1024, 9);

        let album_a = make_album("alb-a", "Some Album", "Artist One", "FLAC 16/44.1", &a_dir);
        let album_b = make_album("alb-b", "Another Album", "Somebody Else", "FLAC 16/44.1", &b_dir);
        let db = Database::new_in_memory().unwrap();
        insert_album(
            &db,
            &album_a,
            &[make_track("x-1", "alb-a", 1, "Morning Light", "Artist One", &a_file, 0.0, "FLAC", 44_100, 16, 900)],
        );
        insert_album(
            &db,
            &album_b,
            &[
                make_track("x-2", "alb-b", 1, "Evening Rain", "Somebody Else", &b_file, 0.0, "FLAC", 44_100, 16, 900),
                make_track("x-3", "alb-b", 2, "Unrelated", "Somebody Else", &c_file, 0.0, "FLAC", 44_100, 16, 900),
            ],
        );
        let a_id = track_id_by_title(&db, "alb-a", "Morning Light");
        let b_id = track_id_by_title(&db, "alb-b", "Evening Rain");
        let c_id = track_id_by_title(&db, "alb-b", "Unrelated");

        let report = scan(&db, DedupScanOptions::default());
        let g = group_containing(&report, &a_id).expect("md5 exact group");
        assert_eq!(g.match_kind, "exact");
        assert_eq!(g.members.len(), 2);
        assert!(g.members.iter().any(|m| m.track.id == b_id));
        assert_eq!(g.members.iter().filter(|m| m.recommended_keep).count(), 1);
        assert_eq!(g.recoverable_bytes, 200 * 1024);
        assert!(group_containing(&report, &c_id).is_none());

        // Cancel token aborts with AppError::Cancelled.
        let token = DedupScanCancelToken::new();
        token.cancel();
        let err = scan_full_library_dedup(&db, true, &token, |_| {}).unwrap_err();
        assert!(matches!(err, AppError::Cancelled));
    }

    #[test]
    fn cleanup_protects_keep_ids_and_unlisted_ids_and_migrates_favorite_and_playlist() {
        let dir = TempDir::new().unwrap();
        let root = dir.path().join("Dup Album");
        let album = make_album("alb-c", "Dup Album", "Artist", "FLAC 16/44.1", &root);
        let tracks = vec![
            make_track("c-keep", "alb-c", 1, "Keep Me", "Artist", &root.join("01.flac"), 200.0, "FLAC", 96_000, 24, 3_000),
            make_track("c-del", "alb-c", 2, "Delete Me", "Artist", &root.join("02.flac"), 200.0, "FLAC", 44_100, 16, 900),
            make_track("c-unlisted", "alb-c", 3, "Unchecked", "Artist", &root.join("03.flac"), 200.0, "FLAC", 44_100, 16, 900),
            make_track("c-self", "alb-c", 4, "Self Kept", "Artist", &root.join("04.flac"), 200.0, "FLAC", 44_100, 16, 900),
        ];
        let db = Database::new_in_memory().unwrap();
        insert_album(&db, &album, &tracks);
        let keep_id = track_id_by_title(&db, "alb-c", "Keep Me");
        let del_id = track_id_by_title(&db, "alb-c", "Delete Me");
        let unlisted_id = track_id_by_title(&db, "alb-c", "Unchecked");
        let self_id = track_id_by_title(&db, "alb-c", "Self Kept");

        db.set_track_favorite(&del_id, true).unwrap();
        let pl = db.create_playlist("Dedup Migration").unwrap();
        db.add_to_playlist(&pl.id, &del_id).unwrap();

        let lib = LibraryService::new(db.clone());
        let audio = AudioEngineCoordinator::new(db.clone());

        // Invalid target kind is rejected.
        let bad = DedupCleanupRequest {
            target_kind: "folders".to_string(),
            items: vec![],
            delete_files: false,
        };
        assert!(matches!(
            execute_dedup_cleanup(&lib, &db, &audio, &bad),
            Err(AppError::InvalidInput(_))
        ));

        let req = DedupCleanupRequest {
            target_kind: "tracks".to_string(),
            items: vec![
                DedupCleanupPair {
                    delete_id: del_id.clone(),
                    keep_id: Some(keep_id.clone()),
                },
                // keep_id of another pair -> protected, never deleted.
                DedupCleanupPair {
                    delete_id: keep_id.clone(),
                    keep_id: None,
                },
                // delete_id == keep_id -> never deleted.
                DedupCleanupPair {
                    delete_id: self_id.clone(),
                    keep_id: Some(self_id.clone()),
                },
            ],
            delete_files: false,
        };
        let res = execute_dedup_cleanup(&lib, &db, &audio, &req).unwrap();

        assert_eq!(res.deleted_track_ids, vec![del_id.clone()]);
        assert_eq!(res.deleted_tracks, 1);
        assert_eq!(res.files_deleted, 0);
        assert_eq!(res.freed_bytes, 0);
        assert_eq!(res.migrated_favorites, 1);
        assert_eq!(res.migrated_playlist_entries, 1);

        assert!(db.get_local_track(&del_id).unwrap().is_none());
        let kept = db.get_local_track(&keep_id).unwrap().expect("keep survives");
        assert!(kept.is_favorite);
        assert!(db.get_local_track(&unlisted_id).unwrap().is_some());
        assert!(db.get_local_track(&self_id).unwrap().is_some());
        let pl_ids: Vec<String> = db
            .get_playlist_tracks(&pl.id)
            .unwrap()
            .into_iter()
            .map(|t| t.id)
            .collect();
        assert_eq!(pl_ids, vec![keep_id.clone()]);
    }

    #[test]
    fn scan_options_serde_defaults_and_camel_case() {
        let opts: DedupScanOptions = serde_json::from_str("{}").unwrap();
        assert_eq!(opts, DedupScanOptions::default());
        assert!(opts.include_similar && opts.prefer_original_drop_live && !opts.include_standalone_live);
        let v = serde_json::to_value(DedupScanOptions::default()).unwrap();
        assert!(v.get("preferOriginalDropLive").is_some());
        assert!(v.get("includeStandaloneLive").is_some());
        assert_eq!(DEDUP_SCAN_PROGRESS_EVENT, "library:dedup-progress");
    }
}
