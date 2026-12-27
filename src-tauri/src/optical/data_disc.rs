//! Read-only inspection of Hi-Res Data Optical Discs (`DVD-R / BD-R / Data CD` containing
//! `FLAC / WAV / AIFF / DSF / DFF / APE / M4A / .cue / SACD .iso`) and Mixed-Mode / Enhanced-CD
//! data-session artwork with eject-safe local cover staging (`%LOCALAPPDATA%\HiResDesk\optical_covers`).

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};

use md5::{Digest, Md5};
use serde::{Deserialize, Serialize};
use tracing::{debug, warn};
use uuid::Uuid;
use walkdir::WalkDir;

use crate::audio::cue::{parse_cue_file_with_duration_resolver, CueSheet};
use crate::audio::mpv::dsd_tier_label;
use crate::audio::sacd_iso::{format_sacd_track_uri, inspect_sacd_iso, is_sacd_iso_file};
use crate::audio::scanner::{
    has_appledouble_magic, is_cue_file, is_junk_directory_name, is_junk_filename,
    probe_audio_file, AudioFileMeta, SUPPORTED_AUDIO_EXTENSIONS,
};
use crate::dap::tags::{detect_valid_image_magic, extract_audio_cover};
use crate::db::Database;
use crate::error::{AppError, AppResult};
use crate::site::parser::decode_html_entities;

const ARTWORK_MAX_WALK_DEPTH: usize = 4;
const AUDIO_MAX_WALK_DEPTH: usize = 5;
const MIN_ARTWORK_IMAGE_BYTES: u64 = 4 * 1024;
const HIGH_RES_COVER_PREFER_BYTES: u64 = 32 * 1024;
const MAX_STAGEABLE_IMAGE_BYTES: u64 = 15 * 1024 * 1024;
const MAX_BOOKLET_IMAGES: usize = 32;
const APPLEDOUBLE_CHECK_MAX_BYTES: u64 = 262_144;
const SACD_SECTOR_PAYLOAD_BYTES: u64 = 2048;
const DEFAULT_FALLBACK_ALBUM_TITLE: &str = "Hi-Res 数据光盘";
const DEFAULT_FALLBACK_ARTIST: &str = "Unknown Artist";

const ARTWORK_EXTENSIONS: &[&str] = &["jpg", "jpeg", "png", "webp"];
const PRIMARY_COVER_STEMS: &[&str] = &["cover", "folder", "front", "album", "cd", "disc"];

/// Metadata and playback locator for a single audio track or virtual `.cue` / SACD `.iso` track
/// discovered on a read-only Data Optical Disc (`DVD-R`, `BD-R`, `Data CD`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DataDiscAudioTrack {
    pub track_no: u32,
    pub disc_no: u32,
    pub title: String,
    pub artist: String,
    pub album_title: String,
    pub file_path: String,
    pub cue_path: Option<String>,
    pub start_secs: f64,
    pub end_secs: Option<f64>,
    pub duration_secs: f64,
    pub format: String,
    pub sample_rate: u32,
    pub bit_depth: u16,
    pub channels: u16,
    pub bitrate_kbps: u32,
    pub size_bytes: u64,
}

/// Aggregated disc-level metadata, format summary, eject-safe cached artwork paths,
/// and ordered track list produced by scanning a Hi-Res Data Optical Disc.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DataDiscScanResult {
    pub disc_id: String,
    pub volume_label: String,
    pub album_title: String,
    pub artist: String,
    pub format_badge: String,
    pub sample_rate: u32,
    pub bit_depth: u16,
    pub total_bytes: u64,
    pub total_duration_secs: f64,
    pub cover_path: Option<String>,
    pub booklet_images: Vec<String>,
    pub tracks: Vec<DataDiscAudioTrack>,
}

/// Query the optical disc volume label (e.g. `"CHOPIN_HIRES_DVD"`) via Win32
/// `GetVolumeInformationW` on Windows, trimmed and cleaned of control characters,
/// falling back to the directory's non-temporary file name when scanning mounted directories.
pub fn query_volume_label(root_path: &Path) -> Option<String> {
    #[cfg(windows)]
    {
        if let Some(label) = query_windows_volume_label(root_path) {
            return Some(label);
        }
    }

    directory_fallback_volume_label(root_path)
}

#[cfg(windows)]
fn query_windows_volume_label(root_path: &Path) -> Option<String> {
    use windows::core::PCWSTR;
    use windows::Win32::Storage::FileSystem::GetVolumeInformationW;

    let raw = root_path.to_string_lossy();
    let stripped = raw.strip_prefix(r"\\?\").unwrap_or(&raw).trim();
    if stripped.is_empty() {
        return None;
    }

    let mut normalized = stripped.replace('/', "\\");
    if normalized.len() == 2 && normalized.as_bytes()[1] == b':' {
        normalized.push('\\');
    } else if !normalized.ends_with('\\') {
        normalized.push('\\');
    }

    let wide: Vec<u16> = normalized
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let mut vol_name = [0u16; 261];
    let ok = unsafe {
        GetVolumeInformationW(
            PCWSTR(wide.as_ptr()),
            Some(&mut vol_name),
            None,
            None,
            None,
            None,
        )
        .is_ok()
    };
    if !ok {
        return None;
    }

    let nul_pos = vol_name
        .iter()
        .position(|&c| c == 0)
        .unwrap_or(vol_name.len());
    clean_volume_label_str(&String::from_utf16_lossy(&vol_name[..nul_pos]))
}

fn directory_fallback_volume_label(root_path: &Path) -> Option<String> {
    let raw_name = root_path.file_name()?.to_str()?.trim();
    // Skip ephemeral `tempfile::TempDir` random folder names (`.tmpXXXXXX`) so untagged discs
    // without a volume label cleanly fall back to `DEFAULT_FALLBACK_ALBUM_TITLE`.
    if raw_name.is_empty() || raw_name.starts_with(".tmp") {
        return None;
    }
    clean_volume_label_str(raw_name)
}

fn clean_volume_label_str(raw: &str) -> Option<String> {
    let cleaned: String = raw
        .chars()
        .filter(|&c| !c.is_control())
        .collect();
    let collapsed = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    let trimmed = collapsed.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

/// Directory used to stage non-locking copies of optical disc cover art and booklet scans:
/// `%LOCALAPPDATA%\HiResDesk\optical_covers`.
fn optical_session_covers_dir() -> PathBuf {
    Database::default_data_dir().join("optical_covers")
}

#[derive(Debug, Clone)]
struct DiscArtworkCandidate {
    path: PathBuf,
    rel_key: String,
    stem_lower: String,
    depth: usize,
    size_bytes: u64,
    detected_ext: &'static str,
}

/// Walk `root_path` up to depth 4 (skipping junk files `._*`, `__MACOSX`, system folders),
/// discover valid `.jpg/.jpeg/.png/.webp` artwork (`>= 4 KiB`), prioritize primary cover stems
/// (`cover`, `folder`, `front`, `album`, `cd`, `disc`), collect up to 32 naturally-sorted
/// booklet/scan images, and copy all returned artwork into
/// `%LOCALAPPDATA%\HiResDesk\optical_covers\session_<md5>.jpg` (or `.png`/`.webp`) so WebView2
/// `asset://` NEVER holds an OS filesystem lock on `G:\` when ejecting the disc.
pub fn find_disc_session_artwork(root_path: &Path) -> (Option<PathBuf>, Vec<PathBuf>) {
    let cache_dir = optical_session_covers_dir();
    find_disc_session_artwork_in_cache(root_path, &cache_dir)
}

fn find_disc_session_artwork_in_cache(
    root_path: &Path,
    cache_dir: &Path,
) -> (Option<PathBuf>, Vec<PathBuf>) {
    if !root_path.exists() || !root_path.is_dir() {
        return (None, Vec::new());
    }

    let mut candidates: Vec<DiscArtworkCandidate> = Vec::new();

    for entry in WalkDir::new(root_path)
        .max_depth(ARTWORK_MAX_WALK_DEPTH)
        .follow_links(false)
        .into_iter()
        .filter_entry(|e| should_visit_disc_entry(e.depth(), e.file_type().is_dir(), e.file_name().to_str()))
        .flatten()
    {
        if !entry.file_type().is_file() {
            continue;
        }
        let path = entry.path();
        if !has_supported_artwork_extension(path) {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        let size_bytes = meta.len();
        if !(MIN_ARTWORK_IMAGE_BYTES..=MAX_STAGEABLE_IMAGE_BYTES).contains(&size_bytes) {
            continue;
        }
        let Some(detected_ext) = sniff_valid_image_header(path) else {
            continue;
        };

        let stem_lower = path
            .file_stem()
            .and_then(|s| s.to_str())
            .map(|s| s.trim().to_ascii_lowercase())
            .unwrap_or_default();
        let rel_key = relative_display_key(root_path, path);

        candidates.push(DiscArtworkCandidate {
            path: path.to_path_buf(),
            rel_key,
            stem_lower,
            depth: entry.depth(),
            size_bytes,
            detected_ext,
        });
    }

    if candidates.is_empty() {
        return (None, Vec::new());
    }

    let primary_idx = select_primary_cover_index(&candidates);
    let primary_cover = primary_idx.and_then(|idx| {
        let cand = &candidates[idx];
        stage_disc_image_file_to_cache(&cand.path, cand.detected_ext, "session", cache_dir)
    });

    let mut remaining: Vec<&DiscArtworkCandidate> = candidates
        .iter()
        .enumerate()
        .filter_map(|(idx, cand)| (Some(idx) != primary_idx).then_some(cand))
        .collect();

    remaining.sort_by(|a, b| natural_cmp(&a.rel_key, &b.rel_key));

    let mut booklet_images = Vec::new();
    let mut seen_staged = HashSet::new();
    if let Some(ref primary) = primary_cover {
        seen_staged.insert(normalize_path_key(primary));
    }

    for cand in remaining {
        if booklet_images.len() >= MAX_BOOKLET_IMAGES {
            break;
        }
        if let Some(staged) =
            stage_disc_image_file_to_cache(&cand.path, cand.detected_ext, "session_booklet", cache_dir)
        {
            if seen_staged.insert(normalize_path_key(&staged)) {
                booklet_images.push(staged);
            }
        }
    }

    (primary_cover, booklet_images)
}

fn select_primary_cover_index(candidates: &[DiscArtworkCandidate]) -> Option<usize> {
    if candidates.is_empty() {
        return None;
    }

    // Tier 1: Exact case-insensitive stem match against `PRIMARY_COVER_STEMS`
    // (`cover`, `folder`, `front`, `album`, `cd`, `disc`).
    let mut best_exact: Option<(usize, bool, usize, u64, usize)> = None;
    for (idx, cand) in candidates.iter().enumerate() {
        if let Some(stem_rank) = PRIMARY_COVER_STEMS
            .iter()
            .position(|&s| cand.stem_lower == s)
        {
            let is_tiny = cand.size_bytes < HIGH_RES_COVER_PREFER_BYTES;
            let key = (stem_rank, is_tiny, cand.depth, cand.size_bytes, idx);
            let replace = match best_exact {
                None => true,
                Some((b_rank, b_tiny, b_depth, b_size, b_idx)) => {
                    (key.0, key.1, key.2) < (b_rank, b_tiny, b_depth)
                        || ((key.0, key.1, key.2) == (b_rank, b_tiny, b_depth)
                            && (cand.size_bytes > b_size
                                || (cand.size_bytes == b_size
                                    && natural_cmp(&cand.rel_key, &candidates[b_idx].rel_key)
                                        == Ordering::Less)))
                }
            };
            if replace {
                best_exact = Some(key);
            }
        }
    }
    if let Some((_, _, _, _, idx)) = best_exact {
        return Some(idx);
    }

    // Tier 2: Partial / composite stem containing a priority cover token (e.g. `front_cover`,
    // `00_cover`, `album_front`), excluding back/tray/inlay scans.
    let mut best_partial: Option<(usize, bool, usize, u64, usize)> = None;
    for (idx, cand) in candidates.iter().enumerate() {
        if is_back_or_tray_stem(&cand.stem_lower) {
            continue;
        }
        if let Some(stem_rank) = PRIMARY_COVER_STEMS
            .iter()
            .position(|&token| stem_contains_word_token(&cand.stem_lower, token))
        {
            let is_tiny = cand.size_bytes < HIGH_RES_COVER_PREFER_BYTES;
            let key = (stem_rank, is_tiny, cand.depth, cand.size_bytes, idx);
            let replace = match best_partial {
                None => true,
                Some((b_rank, b_tiny, b_depth, b_size, b_idx)) => {
                    (key.0, key.1, key.2) < (b_rank, b_tiny, b_depth)
                        || ((key.0, key.1, key.2) == (b_rank, b_tiny, b_depth)
                            && (cand.size_bytes > b_size
                                || (cand.size_bytes == b_size
                                    && natural_cmp(&cand.rel_key, &candidates[b_idx].rel_key)
                                        == Ordering::Less)))
                }
            };
            if replace {
                best_partial = Some(key);
            }
        }
    }
    if let Some((_, _, _, _, idx)) = best_partial {
        return Some(idx);
    }

    // Tier 3: Fallback to largest high-res non-back image (or overall largest if all are back/tray).
    let pick_largest = |skip_back: bool| -> Option<usize> {
        let mut best: Option<(bool, u64, usize, usize)> = None;
        for (idx, cand) in candidates.iter().enumerate() {
            if skip_back && is_back_or_tray_stem(&cand.stem_lower) {
                continue;
            }
            let is_high_res = cand.size_bytes >= HIGH_RES_COVER_PREFER_BYTES;
            let replace = match best {
                None => true,
                Some((b_hi, b_size, b_depth, b_idx)) => {
                    (is_high_res && !b_hi)
                        || (is_high_res == b_hi
                            && (cand.size_bytes > b_size
                                || (cand.size_bytes == b_size
                                    && (cand.depth < b_depth
                                        || (cand.depth == b_depth
                                            && natural_cmp(
                                                &cand.rel_key,
                                                &candidates[b_idx].rel_key,
                                            ) == Ordering::Less)))))
                }
            };
            if replace {
                best = Some((is_high_res, cand.size_bytes, cand.depth, idx));
            }
        }
        best.map(|(_, _, _, idx)| idx)
    };

    pick_largest(true).or_else(|| pick_largest(false))
}

fn is_back_or_tray_stem(stem_lower: &str) -> bool {
    ["back", "rear", "tray", "inlay", "matrix", "obi"]
        .iter()
        .any(|tok| stem_contains_word_token(stem_lower, tok))
}

fn stem_contains_word_token(stem_lower: &str, token: &str) -> bool {
    if stem_lower == token {
        return true;
    }
    stem_lower
        .split(|c: char| !c.is_ascii_alphabetic())
        .any(|seg| seg == token)
}

fn has_supported_artwork_extension(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| {
            ARTWORK_EXTENSIONS
                .iter()
                .any(|cand| cand.eq_ignore_ascii_case(ext))
        })
}

fn sniff_valid_image_header(path: &Path) -> Option<&'static str> {
    let mut f = File::open(path).ok()?;
    let mut hdr = [0u8; 16];
    let n = f.read(&mut hdr).ok()?;
    if n < 4 {
        return None;
    }
    if hdr[0..4] == [0x00, 0x05, 0x16, 0x07] {
        return None;
    }
    if hdr[0..3] == [0xFF, 0xD8, 0xFF] {
        return Some("jpg");
    }
    if hdr[0..4] == [0x89, 0x50, 0x4E, 0x47] {
        return Some("png");
    }
    if n >= 12 && &hdr[0..4] == b"RIFF" && &hdr[8..12] == b"WEBP" {
        return Some("webp");
    }
    None
}

fn stage_disc_image_file_to_cache(
    src_path: &Path,
    fallback_ext: &'static str,
    prefix: &str,
    cache_dir: &Path,
) -> Option<PathBuf> {
    let bytes = fs::read(src_path).ok()?;
    let ext = detect_valid_image_magic(&bytes).unwrap_or(fallback_ext);
    stage_disc_image_bytes_to_cache(&bytes, ext, prefix, cache_dir)
}

fn stage_disc_image_bytes_to_cache(
    bytes: &[u8],
    ext: &'static str,
    prefix: &str,
    cache_dir: &Path,
) -> Option<PathBuf> {
    if bytes.len() < 1024 || (bytes.len() as u64) > MAX_STAGEABLE_IMAGE_BYTES {
        return None;
    }
    let verified_ext = detect_valid_image_magic(bytes).unwrap_or(match ext {
        "png" => "png",
        "webp" => "webp",
        _ => "jpg",
    });
    if fs::create_dir_all(cache_dir).is_err() {
        return None;
    }

    let digest = md5_hex(bytes);
    let dest = cache_dir.join(format!("{prefix}_{digest}.{verified_ext}"));
    let already_valid = fs::metadata(&dest)
        .map(|m| m.is_file() && m.len() == bytes.len() as u64)
        .unwrap_or(false);
    if already_valid {
        return Some(dest);
    }

    if write_file_atomic(&dest, bytes).is_ok() {
        Some(dest)
    } else {
        None
    }
}

fn write_file_atomic(dest: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let Some(parent) = dest.parent() else {
        return fs::write(dest, bytes);
    };
    let tmp_path = parent.join(format!(".opt_cover_tmp_{}", Uuid::new_v4().simple()));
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

/// Scan a read-only Data Optical Disc (`DVD-R / BD-R / Data CD` mounted at `root_path`)
/// for `.cue` sheets, Scarlett Book SACD `.iso` images, and standalone lossless/audio files
/// (`SUPPORTED_AUDIO_EXTENSIONS`), returning deterministic `datadisc-<16hex>` identity,
/// aggregated Hi-Res specs, sorted track list, and eject-safe cached cover/booklet paths.
pub fn scan_data_optical_disc(root_path: &Path) -> AppResult<DataDiscScanResult> {
    let cache_dir = optical_session_covers_dir();
    scan_data_optical_disc_in_cache(root_path, &cache_dir)
}

fn scan_data_optical_disc_in_cache(
    root_path: &Path,
    cache_dir: &Path,
) -> AppResult<DataDiscScanResult> {
    if !root_path.exists() || !root_path.is_dir() {
        return Err(AppError::NotFound(format!(
            "数据光盘路径不存在或尚未就绪: {}",
            root_path.display()
        )));
    }

    let volume_label = query_volume_label(root_path).unwrap_or_default();

    // 1. Discover eject-safe folder/session cover and booklet scans (depth <= 4).
    let (session_cover, booklet_paths) = find_disc_session_artwork_in_cache(root_path, cache_dir);

    // 2. Walk `root_path` up to max depth 5 for `.cue`, SACD `.iso`, and standalone audio files.
    let mut cue_files: Vec<PathBuf> = Vec::new();
    let mut sacd_iso_files: Vec<PathBuf> = Vec::new();
    let mut audio_files: Vec<PathBuf> = Vec::new();

    for entry in WalkDir::new(root_path)
        .max_depth(AUDIO_MAX_WALK_DEPTH)
        .follow_links(false)
        .into_iter()
        .filter_entry(|e| should_visit_disc_entry(e.depth(), e.file_type().is_dir(), e.file_name().to_str()))
        .flatten()
    {
        if !entry.file_type().is_file() {
            continue;
        }
        let path = entry.path();
        let file_len = entry.metadata().map(|m| m.len()).unwrap_or(0);
        if file_len == 0 {
            continue;
        }

        if is_cue_file(path) {
            if file_len <= APPLEDOUBLE_CHECK_MAX_BYTES && has_appledouble_magic(path) {
                debug!("Skipping AppleDouble junk CUE on optical disc '{}'", path.display());
                continue;
            }
            cue_files.push(path.to_path_buf());
        } else if path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("iso"))
        {
            if is_sacd_iso_file(path) {
                sacd_iso_files.push(path.to_path_buf());
            }
        } else if has_supported_audio_extension(path) {
            if file_len <= APPLEDOUBLE_CHECK_MAX_BYTES && has_appledouble_magic(path) {
                debug!(
                    "Skipping AppleDouble junk audio file on optical disc '{}'",
                    path.display()
                );
                continue;
            }
            audio_files.push(path.to_path_buf());
        }
    }

    cue_files.sort_by(|a, b| {
        natural_cmp(
            &relative_display_key(root_path, a),
            &relative_display_key(root_path, b),
        )
    });
    sacd_iso_files.sort_by(|a, b| {
        natural_cmp(
            &relative_display_key(root_path, a),
            &relative_display_key(root_path, b),
        )
    });
    audio_files.sort_by(|a, b| {
        natural_cmp(
            &relative_display_key(root_path, a),
            &relative_display_key(root_path, b),
        )
    });

    let need_embedded_cover = session_cover.is_none();
    let mut embedded_cover_candidate: Option<(Vec<u8>, &'static str)> = None;
    let mut probe_cache: HashMap<PathBuf, (AudioFileMeta, u64)> = HashMap::new();

    let mut probe_cached = |p: &Path, want_cover: bool| -> (AudioFileMeta, u64) {
        if let Some(existing) = probe_cache.get(p) {
            if !want_cover || existing.0.embedded_cover.is_some() {
                return existing.clone();
            }
        }
        let size_bytes = fs::metadata(p).map(|m| m.len()).unwrap_or(0);
        let mut meta = probe_audio_file(p, want_cover);
        if meta.bitrate_kbps == 0 {
            if meta.duration_secs > 0.0 && size_bytes > 0 {
                meta.bitrate_kbps =
                    ((size_bytes as f64 * 8.0) / (meta.duration_secs * 1000.0)).round() as u32;
            } else if meta.sample_rate > 0 && meta.bit_depth > 0 && meta.channels > 0 {
                meta.bitrate_kbps = ((meta.sample_rate as u64)
                    .saturating_mul(meta.bit_depth as u64)
                    .saturating_mul(meta.channels as u64)
                    / 1000) as u32;
            }
        }
        let pair = (meta, size_bytes);
        probe_cache.insert(p.to_path_buf(), pair.clone());
        pair
    };

    let mut physical_counted_files: HashMap<String, u64> = HashMap::new();
    let mut record_physical_file = |p: &Path| -> u64 {
        let len = fs::metadata(p).map(|m| m.len()).unwrap_or(0);
        if len > 0 {
            physical_counted_files
                .entry(normalize_path_key(p))
                .or_insert(len);
        }
        len
    };

    // 3. Parse `.cue` sheets and claim underlying monolithic audio images.
    let mut parsed_sheets: Vec<CueSheet> = Vec::new();
    let mut cue_claimed_keys: HashSet<String> = HashSet::new();

    for cue_path in &cue_files {
        let parsed = parse_cue_file_with_duration_resolver(cue_path, |audio_path| {
            if audio_path.is_file() {
                let (meta, _) = probe_cached(audio_path, false);
                (meta.duration_secs > 0.0).then_some(meta.duration_secs)
            } else {
                None
            }
        });

        match parsed {
            Ok(sheet) => {
                let has_existing = sheet.tracks.iter().any(|t| t.audio_file.is_file());
                if has_existing {
                    record_physical_file(cue_path);
                    for referenced in &sheet.referenced_files {
                        if referenced.is_file() {
                            record_physical_file(referenced);
                            cue_claimed_keys.insert(normalize_path_key(referenced));
                        }
                    }
                    parsed_sheets.push(sheet);
                }
            }
            Err(err) => {
                warn!(
                    "Failed parsing CUE sheet '{}' on optical disc: {}",
                    cue_path.display(),
                    err
                );
            }
        }
    }

    let mut tracks: Vec<DataDiscAudioTrack> = Vec::new();
    let mut tag_album_candidates: Vec<String> = Vec::new();
    let mut cue_album_candidates: Vec<String> = Vec::new();
    let mut artist_candidates: Vec<String> = Vec::new();
    let mut folder_artist_fallback: Option<String> = None;

    // 4. Emit split tracks from valid `.cue` sheets.
    let multi_sheets = parsed_sheets.len() > 1;
    for (sheet_idx, sheet) in parsed_sheets.iter().enumerate() {
        let sheet_cue_album = sheet
            .album_title
            .as_deref()
            .map(clean_decoded_text)
            .filter(|s| !s.is_empty());
        if let Some(ref ca) = sheet_cue_album {
            cue_album_candidates.push(ca.clone());
        }

        let sheet_performer = sheet
            .album_performer
            .as_deref()
            .map(clean_decoded_text)
            .filter(|s| !s.is_empty());
        if let Some(ref sp) = sheet_performer {
            artist_candidates.push(sp.clone());
        }

        let folder_disc = infer_disc_number_from_ancestors(root_path, &sheet.cue_path);
        let disc_no = if sheet.disc_no > 1 {
            sheet.disc_no
        } else if let Some(fd) = folder_disc {
            fd
        } else if multi_sheets {
            (sheet_idx + 1) as u32
        } else {
            1
        };

        if folder_artist_fallback.is_none() {
            folder_artist_fallback = infer_folder_artist(root_path, &sheet.cue_path);
        }

        let cue_path_str = sheet.cue_path.to_string_lossy().into_owned();

        for ct in &sheet.tracks {
            if !ct.audio_file.is_file() {
                continue;
            }
            let want_cover = need_embedded_cover && embedded_cover_candidate.is_none();
            let (audio_meta, file_len) = probe_cached(&ct.audio_file, want_cover);
            if embedded_cover_candidate.is_none() {
                embedded_cover_candidate = audio_meta.embedded_cover.clone();
            }
            if let Some(ref tag_alb) = audio_meta.album {
                if !tag_alb.trim().is_empty() {
                    tag_album_candidates.push(tag_alb.trim().to_string());
                }
            }

            let track_title = {
                let cleaned = clean_decoded_text(&ct.title);
                if cleaned.is_empty() {
                    format!("Track {:02}", ct.track_no)
                } else {
                    cleaned
                }
            };
            let track_artist = ct
                .performer
                .as_deref()
                .map(clean_decoded_text)
                .filter(|s| !s.is_empty())
                .or_else(|| sheet_performer.clone())
                .or_else(|| audio_meta.artist.clone())
                .unwrap_or_default();
            if !track_artist.is_empty() {
                artist_candidates.push(track_artist.clone());
            }

            let track_album = audio_meta
                .album
                .clone()
                .or_else(|| sheet_cue_album.clone())
                .unwrap_or_default();

            let est_track_bytes = if audio_meta.duration_secs > 0.0
                && ct.duration_secs > 0.0
                && file_len > 0
            {
                let ratio = (ct.duration_secs / audio_meta.duration_secs).clamp(0.0, 1.0);
                ((file_len as f64) * ratio).round() as u64
            } else {
                file_len
            };

            tracks.push(DataDiscAudioTrack {
                track_no: ct.track_no,
                disc_no,
                title: track_title,
                artist: track_artist,
                album_title: track_album,
                file_path: ct.audio_file.to_string_lossy().into_owned(),
                cue_path: Some(cue_path_str.clone()),
                start_secs: ct.start_secs,
                end_secs: ct.end_secs,
                duration_secs: ct.duration_secs.max(0.0),
                format: audio_meta.format,
                sample_rate: audio_meta.sample_rate,
                bit_depth: audio_meta.bit_depth,
                channels: audio_meta.channels,
                bitrate_kbps: audio_meta.bitrate_kbps,
                size_bytes: est_track_bytes,
            });
        }
    }

    // 5. Emit standalone non-CUE-claimed lossless/audio files.
    let mut per_disc_track_counters: HashMap<u32, u32> = HashMap::new();
    for t in &tracks {
        let entry = per_disc_track_counters.entry(t.disc_no).or_insert(0);
        *entry = (*entry).max(t.track_no);
    }

    for audio_path in &audio_files {
        if cue_claimed_keys.contains(&normalize_path_key(audio_path)) {
            continue;
        }
        let file_len = record_physical_file(audio_path);
        let want_cover = need_embedded_cover && embedded_cover_candidate.is_none();
        let (audio_meta, _) = probe_cached(audio_path, want_cover);
        if embedded_cover_candidate.is_none() {
            embedded_cover_candidate = audio_meta.embedded_cover.clone();
        }
        if let Some(ref tag_alb) = audio_meta.album {
            if !tag_alb.trim().is_empty() {
                tag_album_candidates.push(tag_alb.trim().to_string());
            }
        }
        if let Some(ref tag_art) = audio_meta.artist {
            if !tag_art.trim().is_empty() {
                artist_candidates.push(tag_art.trim().to_string());
            }
        }
        if folder_artist_fallback.is_none() {
            folder_artist_fallback = infer_folder_artist(root_path, audio_path);
        }

        let disc_no = audio_meta
            .disc_no
            .filter(|&d| d > 0)
            .or_else(|| infer_disc_number_from_ancestors(root_path, audio_path))
            .unwrap_or(1);

        let (fname_track_no, fname_title) = parse_filename_track_info(audio_path);
        let counter = per_disc_track_counters.entry(disc_no).or_insert(0);
        *counter = counter.saturating_add(1);
        let fallback_no = *counter;

        let track_no = audio_meta
            .track_no
            .filter(|&n| n > 0)
            .or(fname_track_no.filter(|&n| n > 0))
            .unwrap_or(fallback_no);
        if track_no > *counter {
            *counter = track_no;
        }

        let title = audio_meta
            .title
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(fname_title);
        let artist = audio_meta.artist.unwrap_or_default();
        let album_title = audio_meta.album.unwrap_or_default();

        tracks.push(DataDiscAudioTrack {
            track_no,
            disc_no,
            title,
            artist,
            album_title,
            file_path: audio_path.to_string_lossy().into_owned(),
            cue_path: None,
            start_secs: 0.0,
            end_secs: None,
            duration_secs: audio_meta.duration_secs.max(0.0),
            format: audio_meta.format,
            sample_rate: audio_meta.sample_rate,
            bit_depth: audio_meta.bit_depth,
            channels: audio_meta.channels,
            bitrate_kbps: audio_meta.bitrate_kbps,
            size_bytes: file_len,
        });
    }

    // 6. Emit Scarlett Book SACD `.iso` stereo tracks.
    let multi_isos = sacd_iso_files.len() > 1;
    for (iso_idx, iso_path) in sacd_iso_files.iter().enumerate() {
        match inspect_sacd_iso(iso_path) {
            Ok(info) => {
                record_physical_file(iso_path);
                let iso_album = clean_decoded_text(&info.album_title);
                if !iso_album.is_empty() {
                    tag_album_candidates.push(iso_album.clone());
                }
                let iso_artist = clean_decoded_text(&info.artist);
                if !iso_artist.is_empty() {
                    artist_candidates.push(iso_artist.clone());
                }
                if folder_artist_fallback.is_none() {
                    folder_artist_fallback = infer_folder_artist(root_path, iso_path);
                }

                let disc_no = infer_disc_number_from_ancestors(root_path, iso_path)
                    .unwrap_or_else(|| if multi_isos { (iso_idx + 1) as u32 } else { 1 });

                let track_format = if info.is_dst_compressed {
                    "SACD DST".to_string()
                } else {
                    dsd_tier_label(info.sample_rate).to_string()
                };
                let bitrate_kbps =
                    (((info.sample_rate as u64).saturating_mul(2) + 500) / 1000) as u32;
                let iso_path_str = iso_path.to_string_lossy().into_owned();

                for st in info.tracks {
                    let track_title = {
                        let cleaned = clean_decoded_text(&st.title);
                        if cleaned.is_empty() {
                            format!("Track {:02}", st.track_no)
                        } else {
                            cleaned
                        }
                    };
                    let track_artist = {
                        let cleaned = clean_decoded_text(&st.artist);
                        if cleaned.is_empty() {
                            iso_artist.clone()
                        } else {
                            cleaned
                        }
                    };
                    if !track_artist.is_empty() {
                        artist_candidates.push(track_artist.clone());
                    }

                    tracks.push(DataDiscAudioTrack {
                        track_no: st.track_no,
                        disc_no,
                        title: track_title,
                        artist: track_artist,
                        album_title: iso_album.clone(),
                        file_path: iso_path_str.clone(),
                        cue_path: Some(format_sacd_track_uri(st.track_no)),
                        start_secs: 0.0,
                        end_secs: None,
                        duration_secs: st.duration_secs.max(0.0),
                        format: track_format.clone(),
                        sample_rate: info.sample_rate,
                        bit_depth: 1,
                        channels: 2,
                        bitrate_kbps,
                        size_bytes: (st.length_lsn as u64)
                            .saturating_mul(SACD_SECTOR_PAYLOAD_BYTES),
                    });
                }
            }
            Err(err) => {
                warn!(
                    "Skipping invalid or non-stereo SACD ISO '{}' on optical disc: {}",
                    iso_path.display(),
                    err
                );
            }
        }
    }

    if tracks.is_empty() {
        return Err(AppError::NotFound(format!(
            "数据光盘 '{}' 中未发现可播放的音频文件、CUE 分轨表或 SACD ISO 镜像",
            root_path.display()
        )));
    }

    // 7. Sort tracks strictly by `(disc_no, track_no, file_path)`.
    tracks.sort_by(|a, b| {
        a.disc_no
            .cmp(&b.disc_no)
            .then_with(|| a.track_no.cmp(&b.track_no))
            .then_with(|| a.file_path.cmp(&b.file_path))
            .then_with(|| a.start_secs.total_cmp(&b.start_secs))
    });

    // 8. Aggregate disc-level `album_title` (tags -> .cue -> volume_label -> "Hi-Res 数据光盘")
    //    and `artist`, then backfill any blank track fields.
    let album_title = select_dominant_string(&tag_album_candidates)
        .or_else(|| select_dominant_string(&cue_album_candidates))
        .or_else(|| (!volume_label.trim().is_empty()).then(|| volume_label.trim().to_string()))
        .unwrap_or_else(|| DEFAULT_FALLBACK_ALBUM_TITLE.to_string());

    let artist = select_dominant_string(&artist_candidates)
        .or(folder_artist_fallback)
        .unwrap_or_else(|| DEFAULT_FALLBACK_ARTIST.to_string());

    for track in &mut tracks {
        if track.album_title.trim().is_empty() {
            track.album_title = album_title.clone();
        }
        if track.artist.trim().is_empty() {
            track.artist = artist.clone();
        }
    }

    // 9. Resolve non-locking `cover_path` (session folder cover -> lofty/DSF embedded cover -> cached).
    let cover_path_buf = if let Some(folder_cover) = session_cover {
        Some(folder_cover)
    } else {
        if embedded_cover_candidate.is_none() {
            let mut checked_files = HashSet::new();
            for track in &tracks {
                let p = Path::new(&track.file_path);
                if p.extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| e.eq_ignore_ascii_case("iso"))
                {
                    continue;
                }
                if !checked_files.insert(normalize_path_key(p)) {
                    continue;
                }
                if let Ok(Some(extracted)) = extract_audio_cover(p) {
                    embedded_cover_candidate = Some(extracted);
                    break;
                }
            }
        }
        embedded_cover_candidate.and_then(|(bytes, ext)| {
            stage_disc_image_bytes_to_cache(&bytes, ext, "session", cache_dir)
        })
    };

    let cover_path = cover_path_buf.map(|p| p.to_string_lossy().into_owned());
    let booklet_images = booklet_paths
        .into_iter()
        .map(|p| p.to_string_lossy().into_owned())
        .collect();

    // 10. Compute max `sample_rate` / `bit_depth`, crisp `format_badge`, `total_bytes`,
    //     `total_duration_secs`, and deterministic 16-hex-char `disc_id`.
    let sample_rate = tracks.iter().map(|t| t.sample_rate).max().unwrap_or(0);
    let bit_depth = tracks.iter().map(|t| t.bit_depth).max().unwrap_or(0);
    let format_badge = build_data_disc_format_badge(&tracks, sample_rate, bit_depth);

    let total_bytes: u64 = {
        let sum_physical: u64 = physical_counted_files.values().copied().sum();
        if sum_physical > 0 {
            sum_physical
        } else {
            tracks.iter().map(|t| t.size_bytes).sum()
        }
    };
    let total_duration_secs: f64 = tracks.iter().map(|t| t.duration_secs.max(0.0)).sum();
    let disc_id = compute_data_disc_id(root_path, &volume_label, &tracks);

    Ok(DataDiscScanResult {
        disc_id,
        volume_label,
        album_title,
        artist,
        format_badge,
        sample_rate,
        bit_depth,
        total_bytes,
        total_duration_secs,
        cover_path,
        booklet_images,
        tracks,
    })
}

/// Build a crisp audiophile format badge such as `"FLAC · 24bit / 192kHz"` or `"DSD64 · 2.8MHz"`.
fn build_data_disc_format_badge(
    tracks: &[DataDiscAudioTrack],
    max_sample_rate: u32,
    max_bit_depth: u16,
) -> String {
    let rep_track = tracks
        .iter()
        .max_by(|a, b| {
            a.sample_rate
                .cmp(&b.sample_rate)
                .then_with(|| a.bit_depth.cmp(&b.bit_depth))
                .then_with(|| a.bitrate_kbps.cmp(&b.bitrate_kbps))
        })
        .or_else(|| tracks.first());

    let raw_fmt = rep_track
        .map(|t| t.format.trim().to_ascii_uppercase())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "AUDIO".to_string());

    let is_dsd = raw_fmt.starts_with("DSD")
        || raw_fmt == "DSF"
        || raw_fmt == "DFF"
        || raw_fmt.starts_with("SACD");

    if is_dsd {
        let rep_sr = rep_track
            .map(|t| t.sample_rate)
            .filter(|&sr| sr > 0)
            .unwrap_or(max_sample_rate);
        let tier = if raw_fmt.starts_with("SACD") {
            raw_fmt
        } else {
            dsd_tier_label(rep_sr).to_string()
        };
        if rep_sr > 0 {
            let mhz = (rep_sr as f64) / 1_000_000.0;
            return format!("{tier} · {mhz:.1}MHz");
        }
        return tier;
    }

    let display_fmt = if raw_fmt == "AIF" {
        "AIFF".to_string()
    } else {
        raw_fmt
    };

    if max_bit_depth > 0 && max_sample_rate > 0 {
        format!(
            "{} · {}bit / {}",
            display_fmt,
            max_bit_depth,
            format_pcm_khz(max_sample_rate)
        )
    } else if max_sample_rate > 0 {
        format!("{} · {}", display_fmt, format_pcm_khz(max_sample_rate))
    } else {
        display_fmt
    }
}

fn format_pcm_khz(sample_rate: u32) -> String {
    if sample_rate % 1000 == 0 {
        format!("{}kHz", sample_rate / 1000)
    } else {
        format!("{:.1}kHz", (sample_rate as f64) / 1000.0)
    }
}

/// Compute a drive-letter-independent deterministic 16-hex-char identifier:
/// `format!("datadisc-{}", &md5_hex_digest[..16])`.
fn compute_data_disc_id(
    root_path: &Path,
    volume_label: &str,
    tracks: &[DataDiscAudioTrack],
) -> String {
    let mut hasher = Md5::new();
    hasher.update(b"hiresdesk-datadisc-v1\n");
    hasher.update(volume_label.trim().to_ascii_uppercase().as_bytes());
    hasher.update(b"\n");

    for track in tracks {
        let rel_file = relative_hash_key(root_path, Path::new(&track.file_path));
        let rel_cue = track
            .cue_path
            .as_deref()
            .map(|cp| {
                if cp.starts_with("sacd-iso://") {
                    cp.to_ascii_lowercase()
                } else {
                    relative_hash_key(root_path, Path::new(cp))
                }
            })
            .unwrap_or_default();

        let line = format!(
            "{}|{}|{}|{}|{}\n",
            track.disc_no, track.track_no, rel_file, rel_cue, track.size_bytes
        );
        hasher.update(line.as_bytes());
    }

    let full_hex = hex::encode(hasher.finalize());
    format!("datadisc-{}", &full_hex[..16])
}

fn should_visit_disc_entry(depth: usize, is_dir: bool, name_opt: Option<&str>) -> bool {
    if depth == 0 {
        return true;
    }
    let Some(name) = name_opt else {
        return true;
    };
    if is_dir {
        if is_junk_directory_name(name) {
            return false;
        }
        let lower = name.trim().to_ascii_lowercase();
        !matches!(lower.as_str(), "$recycle.bin" | "system volume information")
    } else {
        !is_junk_filename(name)
    }
}

fn has_supported_audio_extension(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    let lower = ext.to_ascii_lowercase();
    SUPPORTED_AUDIO_EXTENSIONS.contains(&lower.as_str())
}

fn clean_decoded_text(raw: &str) -> String {
    decode_html_entities(raw).trim().to_string()
}

fn select_dominant_string(candidates: &[String]) -> Option<String> {
    let mut counts: HashMap<String, (usize, usize, String)> = HashMap::new();
    for (order, item) in candidates.iter().enumerate() {
        let trimmed = item.trim();
        if trimmed.is_empty() {
            continue;
        }
        let key = trimmed.to_lowercase();
        let entry = counts
            .entry(key)
            .or_insert_with(|| (0, order, trimmed.to_string()));
        entry.0 += 1;
    }
    counts
        .into_values()
        .max_by(|a, b| a.0.cmp(&b.0).then_with(|| b.1.cmp(&a.1)))
        .map(|(_, _, display)| display)
}

fn parse_filename_track_info(path: &Path) -> (Option<u32>, String) {
    let raw_stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("Unknown Track")
        .trim();
    let decoded = decode_html_entities(raw_stem);
    let stem = decoded.trim();

    let digits_len = stem.bytes().take_while(|b| b.is_ascii_digit()).count();
    if (1..=3).contains(&digits_len) {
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

fn infer_disc_number_from_ancestors(root_path: &Path, file_path: &Path) -> Option<u32> {
    let rel = file_path.strip_prefix(root_path).ok()?;
    let parent = rel.parent()?;
    for comp in parent.components() {
        let Some(name) = comp.as_os_str().to_str() else {
            continue;
        };
        if let Some(disc_no) = parse_disc_folder_number(name) {
            return Some(disc_no);
        }
    }
    None
}

fn parse_disc_folder_number(folder_name: &str) -> Option<u32> {
    let lower = folder_name.trim().to_ascii_lowercase();
    for prefix in ["disc", "disk", "cd", "dvd", "bd"] {
        if let Some(rest) = lower.strip_prefix(prefix) {
            let trimmed = rest.trim_start_matches([' ', '_', '-', '#']);
            let digits_len = trimmed.bytes().take_while(|b| b.is_ascii_digit()).count();
            if (1..=2).contains(&digits_len) {
                let tail = trimmed[digits_len..].trim();
                if tail.is_empty() || tail.starts_with(['-', '_', '(', '[']) {
                    if let Ok(n) = trimmed[..digits_len].parse::<u32>() {
                        if n > 0 {
                            return Some(n);
                        }
                    }
                }
            }
        }
    }
    None
}

fn infer_folder_artist(root_path: &Path, file_path: &Path) -> Option<String> {
    let rel = file_path.strip_prefix(root_path).ok()?;
    let parent = rel.parent()?;
    for comp in parent.components() {
        let Some(raw_seg) = comp.as_os_str().to_str() else {
            continue;
        };
        if parse_disc_folder_number(raw_seg).is_some() {
            continue;
        }
        let decoded = decode_html_entities(raw_seg);
        let seg = decoded.trim();
        if let Some((left, right)) = seg.split_once(" - ") {
            let artist = left.trim();
            if !artist.is_empty() && !right.trim().is_empty() {
                return Some(artist.to_string());
            }
        }
    }
    None
}

fn relative_display_key(root_path: &Path, path: &Path) -> String {
    path.strip_prefix(root_path)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/")
}

fn relative_hash_key(root_path: &Path, path: &Path) -> String {
    relative_display_key(root_path, path)
        .trim_matches('/')
        .to_ascii_lowercase()
}

fn normalize_path_key(path: &Path) -> String {
    let canonical = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let raw = canonical.to_string_lossy();
    let stripped = raw.strip_prefix(r"\\?\").unwrap_or(&raw);
    let slash = stripped.replace('\\', "/");
    if cfg!(windows) {
        slash.to_ascii_lowercase()
    } else {
        slash
    }
}

fn md5_hex(bytes: &[u8]) -> String {
    let mut hasher = Md5::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}

/// Natural lexicographical comparison (case-insensitive text + numeric run magnitude)
/// forming a strict total order for booklet page filenames (`Page 2.jpg` < `Page 10.jpg`).
fn natural_cmp(a: &str, b: &str) -> Ordering {
    let mut rem_a = a;
    let mut rem_b = b;

    while !rem_a.is_empty() && !rem_b.is_empty() {
        let a_digit = rem_a.as_bytes()[0].is_ascii_digit();
        let b_digit = rem_b.as_bytes()[0].is_ascii_digit();

        if a_digit && b_digit {
            let a_len = rem_a.bytes().take_while(|c| c.is_ascii_digit()).count();
            let b_len = rem_b.bytes().take_while(|c| c.is_ascii_digit()).count();
            let a_num = &rem_a[..a_len];
            let b_num = &rem_b[..b_len];

            let a_sig = a_num.trim_start_matches('0');
            let b_sig = b_num.trim_start_matches('0');

            match a_sig.len().cmp(&b_sig.len()) {
                Ordering::Equal => match a_sig.cmp(b_sig) {
                    Ordering::Equal => match a_len.cmp(&b_len) {
                        Ordering::Equal => {}
                        non_eq => return non_eq,
                    },
                    non_eq => return non_eq,
                },
                non_eq => return non_eq,
            }

            rem_a = &rem_a[a_len..];
            rem_b = &rem_b[b_len..];
        } else {
            let mut chars_a = rem_a.chars();
            let mut chars_b = rem_b.chars();
            let (Some(ca), Some(cb)) = (chars_a.next(), chars_b.next()) else {
                break;
            };

            let la = ca.to_ascii_lowercase();
            let lb = cb.to_ascii_lowercase();
            match la.cmp(&lb) {
                Ordering::Equal => {}
                non_eq => return non_eq,
            }
            rem_a = chars_a.as_str();
            rem_b = chars_b.as_str();
        }
    }

    match (rem_a.is_empty(), rem_b.is_empty()) {
        (true, true) => a.cmp(b),
        (true, false) => Ordering::Less,
        (false, true) => Ordering::Greater,
        (false, false) => a.cmp(b),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dap::tags::write_audio_cover;
    use tempfile::TempDir;

    fn make_valid_jpeg(size_bytes: usize, seed: u8) -> Vec<u8> {
        let mut buf = vec![0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10, b'J', b'F', b'I', b'F', 0x00];
        buf.resize(size_bytes.max(16), seed);
        buf
    }

    fn make_valid_png(size_bytes: usize, seed: u8) -> Vec<u8> {
        let mut buf = vec![0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A];
        buf.resize(size_bytes.max(16), seed);
        buf
    }

    fn write_minimal_flac(path: &Path, sample_rate: u32, bit_depth: u8, total_samples: u64) {
        let mut buf = Vec::with_capacity(64);
        buf.extend_from_slice(b"fLaC");
        buf.push(0x80); // last-metadata-block + STREAMINFO (0)
        buf.extend_from_slice(&[0x00, 0x00, 34]);
        buf.extend_from_slice(&4096u16.to_be_bytes());
        buf.extend_from_slice(&4096u16.to_be_bytes());
        buf.extend_from_slice(&[0u8; 6]);
        let bps_minus_one = (bit_depth.saturating_sub(1) as u64) & 0x1F;
        let packed: u64 = ((sample_rate as u64 & 0xF_FFFF) << 44)
            | (1u64 << 41) // 2 channels (channels - 1 = 1)
            | (bps_minus_one << 36)
            | (total_samples & 0xF_FFFF_FFFF);
        buf.extend_from_slice(&packed.to_be_bytes());
        buf.extend_from_slice(&[0u8; 16]);
        fs::write(path, &buf).unwrap();
    }

    fn write_minimal_dsf(path: &Path, sample_rate: u32, sample_count: u64) {
        let mut buf = vec![0u8; 92 + 8192];
        let total_size = buf.len() as u64;
        buf[0..4].copy_from_slice(b"DSD ");
        buf[4..12].copy_from_slice(&28u64.to_le_bytes());
        buf[12..20].copy_from_slice(&total_size.to_le_bytes());
        buf[20..28].copy_from_slice(&0u64.to_le_bytes());

        buf[28..32].copy_from_slice(b"fmt ");
        buf[32..40].copy_from_slice(&52u64.to_le_bytes());
        buf[40..44].copy_from_slice(&1u32.to_le_bytes());
        buf[44..48].copy_from_slice(&0u32.to_le_bytes());
        buf[48..52].copy_from_slice(&2u32.to_le_bytes());
        buf[52..56].copy_from_slice(&2u32.to_le_bytes());
        buf[56..60].copy_from_slice(&sample_rate.to_le_bytes());
        buf[60..64].copy_from_slice(&1u32.to_le_bytes());
        buf[64..72].copy_from_slice(&sample_count.to_le_bytes());
        buf[72..76].copy_from_slice(&4096u32.to_le_bytes());

        buf[80..84].copy_from_slice(b"data");
        buf[84..92].copy_from_slice(&(12u64 + 8192).to_le_bytes());
        fs::write(path, &buf).unwrap();
    }

    #[test]
    fn volume_label_cleaning_and_directory_fallback() {
        let tmp = TempDir::new().unwrap();
        // Raw `.tmp*` directory yields None so untagged discs fall back to "Hi-Res 数据光盘".
        assert_eq!(query_volume_label(tmp.path()), None);

        let named_disc = tmp.path().join("CHOPIN_HIRES_DVD");
        fs::create_dir_all(&named_disc).unwrap();
        assert_eq!(
            query_volume_label(&named_disc).as_deref(),
            Some("CHOPIN_HIRES_DVD")
        );
        assert_eq!(
            clean_volume_label_str("  CHOPIN_HIRES_DVD \0\r\n").as_deref(),
            Some("CHOPIN_HIRES_DVD")
        );
    }

    #[test]
    fn session_artwork_prioritizes_cover_stems_sorts_booklets_and_stages_outside_disc() {
        let tmp = TempDir::new().unwrap();
        let disc_root = tmp.path().join("ENHANCED_CD");
        let cache_dir = tmp.path().join("optical_covers_cache");
        fs::create_dir_all(disc_root.join("__MACOSX")).unwrap();
        fs::create_dir_all(disc_root.join("Scans")).unwrap();

        // Junk & undersized images that must be skipped
        let mut appledouble = vec![0x00, 0x05, 0x16, 0x07];
        appledouble.resize(8 * 1024, 0x11);
        fs::write(disc_root.join("__MACOSX").join("cover.jpg"), &appledouble).unwrap();
        fs::write(disc_root.join("._front.jpg"), &make_valid_jpeg(8 * 1024, 0x22)).unwrap();
        fs::write(disc_root.join("tiny_thumb.jpg"), &make_valid_jpeg(2 * 1024, 0x33)).unwrap();

        // Valid primary cover + naturally ordered booklet pages
        fs::write(disc_root.join("front.jpg"), &make_valid_jpeg(40 * 1024, 0x44)).unwrap();
        fs::write(
            disc_root.join("Scans").join("Page 10.jpg"),
            &make_valid_jpeg(48 * 1024, 0x55),
        )
        .unwrap();
        fs::write(
            disc_root.join("Scans").join("Page 2.jpg"),
            &make_valid_jpeg(46 * 1024, 0x66),
        )
        .unwrap();
        fs::write(
            disc_root.join("Scans").join("Page 1.png"),
            &make_valid_png(45 * 1024, 0x77),
        )
        .unwrap();

        let (cover_opt, booklets) = find_disc_session_artwork_in_cache(&disc_root, &cache_dir);
        let cover = cover_opt.expect("expected staged primary cover");
        assert!(cover.starts_with(&cache_dir));
        assert!(
            cover
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("session_") && n.ends_with(".jpg"))
        );
        assert_eq!(fs::metadata(&cover).unwrap().len(), 40 * 1024);

        assert_eq!(booklets.len(), 3);
        for b in &booklets {
            assert!(b.starts_with(&cache_dir));
            assert!(!b.starts_with(&disc_root));
        }
        // Page 1.png (45 KB), Page 2.jpg (46 KB), Page 10.jpg (48 KB) in natural order!
        assert_eq!(fs::metadata(&booklets[0]).unwrap().len(), 45 * 1024);
        assert_eq!(fs::metadata(&booklets[1]).unwrap().len(), 46 * 1024);
        assert_eq!(fs::metadata(&booklets[2]).unwrap().len(), 48 * 1024);
    }

    #[test]
    fn scan_data_disc_handles_hires_flac_cue_dsd_embedded_cover_and_deterministic_id() {
        let tmp = TempDir::new().unwrap();
        let cache_dir = tmp.path().join("optical_covers");

        // Case A: 24-bit / 192kHz CUE + monolithic FLAC + embedded PNG cover on mount A vs mount B
        let mount_a = tmp.path().join("mount_g").join("CHOPIN_HIRES_DVD");
        let mount_b = tmp.path().join("mount_h").join("CHOPIN_HIRES_DVD");
        for root in [&mount_a, &mount_b] {
            fs::create_dir_all(root).unwrap();
            let flac_path = root.join("CDImage.flac");
            write_minimal_flac(&flac_path, 192_000, 24, 192_000 * 120);
            let embedded_png = make_valid_png(6 * 1024, 0x9A);
            assert!(write_audio_cover(&flac_path, &embedded_png, "image/png").unwrap());

            let cue_text = r#"PERFORMER "Maurizio Pollini"
TITLE "Chopin: 4 Ballades"
FILE "CDImage.flac" WAVE
  TRACK 01 AUDIO
    TITLE "Ballade No. 1 in G minor, Op. 23"
    INDEX 01 00:00:00
  TRACK 02 AUDIO
    TITLE "Ballade No. 2 in F major, Op. 38"
    INDEX 01 01:00:00
"#;
            fs::write(root.join("CDImage.cue"), cue_text).unwrap();
        }

        let res_a = scan_data_optical_disc_in_cache(&mount_a, &cache_dir).unwrap();
        let res_b = scan_data_optical_disc_in_cache(&mount_b, &cache_dir).unwrap();

        assert_eq!(res_a.disc_id, res_b.disc_id);
        assert!(res_a.disc_id.starts_with("datadisc-"));
        assert_eq!(res_a.disc_id.len(), "datadisc-".len() + 16);
        assert_eq!(res_a.volume_label, "CHOPIN_HIRES_DVD");
        assert_eq!(res_a.album_title, "Chopin: 4 Ballades");
        assert_eq!(res_a.artist, "Maurizio Pollini");
        assert_eq!(res_a.sample_rate, 192_000);
        assert_eq!(res_a.bit_depth, 24);
        assert_eq!(res_a.format_badge, "FLAC · 24bit / 192kHz");
        assert_eq!(res_a.tracks.len(), 2);
        assert!((res_a.total_duration_secs - 120.0).abs() < 0.05);

        let staged_cover = PathBuf::from(res_a.cover_path.as_deref().expect("embedded cover staged"));
        assert!(staged_cover.starts_with(&cache_dir));
        assert!(staged_cover.is_file());

        // Case B: Untagged DSD64 `.dsf` on unlabeled temp root -> fallback title & DSD64 badge
        let dsd_disc = TempDir::new().unwrap();
        write_minimal_dsf(&dsd_disc.path().join("01 - Nocturne Op.9 No.2.dsf"), 2_822_400, 2_822_400 * 10);
        let dsd_res = scan_data_optical_disc_in_cache(dsd_disc.path(), &cache_dir).unwrap();
        assert_eq!(dsd_res.album_title, "Hi-Res 数据光盘");
        assert_eq!(dsd_res.format_badge, "DSD64 · 2.8MHz");
        assert_eq!(dsd_res.sample_rate, 2_822_400);
        assert_eq!(dsd_res.bit_depth, 1);
        assert_eq!(dsd_res.tracks.len(), 1);
        assert_eq!(dsd_res.tracks[0].track_no, 1);
        assert_eq!(dsd_res.tracks[0].title, "Nocturne Op.9 No.2");
    }
}
