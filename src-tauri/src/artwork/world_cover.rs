use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use futures_util::stream::{self, StreamExt};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tauri::Emitter;
use tracing::{debug, info};

use crate::error::{AppError, AppResult};
use crate::models::{AlbumCoverUpdateResult, LocalAlbum, LocalTrack, OnlineCoverCandidate};
use crate::site::parser::decode_html_entities;

use super::{
    has_cjk_or_korean, has_hangul, has_kana, is_cross_script_artist_pair,
    is_derivative_cover_or_karaoke, is_generic_compilation_or_short_title,
    is_various_artists_label, normalize_album_query, read_bounded_json, regex_or_none,
    rewrite_itunes_artwork_url, score_cover_candidate, short_md5, source_rank, strip_audio_noise,
    text_similarity, wait_musicbrainz_rate_slot, ArtworkService, ARTWORK_HTTP_CHUNK_TIMEOUT,
    MAX_ARTWORK_JSON_BYTES, NETEASE_BROWSER_UA,
};

pub const LIBRARY_COVER_REMATCH_PROGRESS_EVENT: &str = "library:cover-rematch-progress";

const QQMUSIC_SEARCH_URL: &str = "https://u.y.qq.com/cgi-bin/musicu.fcg";
const SINGLE_REMATCH_MIN_SCORE: f32 = 0.56;
const DEFAULT_MISSING_MIN_SCORE: f32 = 0.55;
const DEFAULT_OVERWRITE_MIN_SCORE: f32 = 0.64;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CoverRematchProgressEvent {
    pub running: bool,
    pub done: u32,
    pub total: u32,
    pub updated: u32,
    pub skipped: u32,
    pub failed: u32,
    pub current_album_id: String,
    pub current_album_title: String,
    pub current_artist: String,
    pub matched_source: Option<String>,
    pub matched_score: Option<f32>,
    pub matched_resolution: Option<String>,
    pub cancelled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BatchCoverRematchRequest {
    pub mode: String,
    #[serde(default)]
    pub album_ids: Option<Vec<String>>,
    #[serde(default)]
    pub embed_to_tracks: bool,
    #[serde(default)]
    pub min_score: Option<f32>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BatchCoverRematchSummary {
    pub checked_count: u32,
    pub updated_count: u32,
    pub skipped_count: u32,
    pub failed_count: u32,
    pub cancelled: bool,
}

fn catalog_no_re() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    regex_or_none(
        &RE,
        r"(?i)(?:^|[^A-Za-z0-9])([A-Z]{2,6}|\d{2}[A-Z]{1,4})-(\d{3,6}[A-Z]?)(?:$|[^A-Za-z0-9])",
    )
}

fn release_year_re() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    regex_or_none(&RE, r"(?:^|[^0-9])(19[5-9]\d|20[0-3]\d)(?:$|[^0-9])")
}

fn disc_or_format_leaf_re() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    regex_or_none(
        &RE,
        r"(?i)^[\[\(【（]?\s*(?:(?:bonus\s+)?(?:cd|disc|disk|dvd|bd|sacd)\s*[-_#.]?\s*(?:\d{1,2}|[a-d]|[ivx]{1,4})?|flac|wav|dsd\d*|mqa|alac|ape|aiff|iso|hi-?res|hires|(?:16|24|32)\s*bit|lossless|无损|母带|分轨)\s*[\]\)】）]?$",
    )
}

fn inline_disc_marker_re() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    regex_or_none(
        &RE,
        r"(?i)(?:[\[\(【（]\s*(?:bonus\s+)?(?:cd|disc|disk)\s*[-_#.]?\s*(?:\d{1,2}|[a-d])\s*[\]\)】）]|(?:\s+[-–—/|]\s*|\s+)(?:cd|disc|disk)\s*[-_#.]?\s*(?:\d{1,2}|[a-d])\s*$)",
    )
}

fn leading_track_no_re() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    regex_or_none(&RE, r"^(?:\d{1,2}-)?\d{1,3}\s*[.\-_]\s+(.+)$")
}

fn feat_split_re() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    regex_or_none(&RE, r"(?i)\s+(?:feat\.?|ft\.?|featuring)\s+")
}

struct RematchRunningGuard(Arc<AtomicBool>);

impl Drop for RematchRunningGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

// ============================================================================
// Pure-Rust Image Header Dimension & Aspect-Ratio Inspector (Zero Crates)
// ============================================================================

/// Inspect actual `(width, height)` pixel dimensions directly from PNG, JPEG, or WebP
/// container headers with zero external image decoding crates.
pub fn inspect_image_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    const PNG_SIG: [u8; 8] = [0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A];

    // 1. PNG: 8-byte signature + IHDR chunk (width at 16..20 BE, height at 20..24 BE)
    if bytes.len() >= 24 && bytes[0..8] == PNG_SIG && &bytes[12..16] == b"IHDR" {
        let width = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
        let height = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
        return if width > 0 && height > 0 {
            Some((width, height))
        } else {
            None
        };
    }

    // 2. JPEG: walk 0xFF markers until SOF0..SOF3 / SOF5..SOF7 / SOF9..SOF11 / SOF13..SOF15
    if bytes.len() >= 4 && bytes[0] == 0xFF && bytes[1] == 0xD8 {
        let mut i = 2usize;
        while i + 1 < bytes.len() {
            if bytes[i] != 0xFF {
                i += 1;
                continue;
            }
            // Collapse repeated 0xFF fill padding so bytes[i] is the 0xFF immediately before marker
            while i + 1 < bytes.len() && bytes[i + 1] == 0xFF {
                i += 1;
            }
            if i + 1 >= bytes.len() {
                break;
            }
            let marker = bytes[i + 1];

            // Standalone markers with no length field
            if marker == 0x00
                || marker == 0x01
                || marker == 0xD8
                || (0xD0..=0xD7).contains(&marker)
            {
                i += 2;
                continue;
            }
            // EOI or SOS (entropy-coded scan data follows)
            if marker == 0xD9 || marker == 0xDA {
                break;
            }
            if i + 4 > bytes.len() {
                break;
            }
            let seg_len = ((bytes[i + 2] as usize) << 8) | (bytes[i + 3] as usize);
            if seg_len < 2 {
                break;
            }

            let is_sof = (0xC0..=0xCF).contains(&marker)
                && marker != 0xC4
                && marker != 0xC8
                && marker != 0xCC;
            if is_sof {
                if seg_len >= 7 && i + 9 <= bytes.len() {
                    let height = u16::from_be_bytes([bytes[i + 5], bytes[i + 6]]) as u32;
                    let width = u16::from_be_bytes([bytes[i + 7], bytes[i + 8]]) as u32;
                    if width > 0 && height > 0 {
                        return Some((width, height));
                    }
                }
                return None;
            }

            let Some(next_i) = i.checked_add(2 + seg_len) else {
                break;
            };
            i = next_i;
        }
        return None;
    }

    // 3. WebP: RIFF....WEBP -> VP8X, VP8L, or VP8 keyframe
    if bytes.len() >= 20 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        let chunk_tag = &bytes[12..16];
        if chunk_tag == b"VP8X" && bytes.len() >= 30 {
            let w_minus_1 =
                (bytes[24] as u32) | ((bytes[25] as u32) << 8) | ((bytes[26] as u32) << 16);
            let h_minus_1 =
                (bytes[27] as u32) | ((bytes[28] as u32) << 8) | ((bytes[29] as u32) << 16);
            return Some((w_minus_1 + 1, h_minus_1 + 1));
        } else if chunk_tag == b"VP8L" && bytes.len() >= 25 && bytes[20] == 0x2F {
            let bits = u32::from_le_bytes([bytes[21], bytes[22], bytes[23], bytes[24]]);
            let width = (bits & 0x3FFF) + 1;
            let height = ((bits >> 14) & 0x3FFF) + 1;
            return Some((width, height));
        } else if chunk_tag == b"VP8 " && bytes.len() >= 30 {
            if bytes[23..26] == [0x9D, 0x01, 0x2A] {
                let raw_w = u16::from_le_bytes([bytes[26], bytes[27]]);
                let raw_h = u16::from_le_bytes([bytes[28], bytes[29]]);
                let width = (raw_w & 0x3FFF) as u32;
                let height = (raw_h & 0x3FFF) as u32;
                if width > 0 && height > 0 {
                    return Some((width, height));
                }
            }
        }
        return None;
    }

    None
}

/// Verify downloaded cover artwork dimensions and square-ish sleeve aspect ratio:
/// - Never accepts tiny thumbnails (`< 240px`; requires `>= 280px` for missing covers and `>= 300px`
///   when overwriting an existing cover on disk).
/// - Rejects wide `16:9` banners (`1.78`) or tall posters (`0.56`), requiring `0.72 <= w/h <= 1.38`.
pub fn is_acceptable_sleeve_dimensions(
    width: u32,
    height: u32,
    overwriting_existing: bool,
) -> bool {
    if width < 240 || height < 240 {
        return false;
    }
    let min_dim = width.min(height);
    let min_required = if overwriting_existing { 300 } else { 280 };
    if min_dim < min_required {
        return false;
    }
    let ratio = (width as f32) / (height as f32);
    (0.72..=1.38).contains(&ratio)
}

/// Squareness quality bonus (`+0.03` when `0.78 <= w/h <= 1.28` and `min_dim >= 300`).
pub fn sleeve_squareness_bonus(width: u32, height: u32) -> f32 {
    if width < 300 || height < 300 {
        return 0.0;
    }
    let ratio = (width as f32) / (height as f32);
    if (0.78..=1.28).contains(&ratio) {
        0.03
    } else {
        0.0
    }
}

// ============================================================================
// Deep Local Album Forensics
// ============================================================================

#[derive(Debug, Clone, Default)]
pub struct AlbumForensics {
    pub primary_artist: String,
    pub full_artist: String,
    pub clean_album_title: String,
    pub catalog_no: Option<String>,
    pub release_year: Option<u16>,
    pub rep_track_titles: Vec<String>,
    pub recovered_from_parent: bool,
    pub is_generic_or_ambiguous_title: bool,
}

impl AlbumForensics {
    pub fn analyze(album: &LocalAlbum, tracks: &[LocalTrack]) -> Self {
        let norm_raw_title = normalize_fullwidth_ascii(&decode_html_entities(album.title.trim()));
        let norm_raw_artist = normalize_fullwidth_ascii(&decode_html_entities(album.artist.trim()));
        let norm_folder = normalize_fullwidth_ascii(album.folder_path.trim());

        let path_parts = split_path_components(&norm_folder);
        let leaf_dir = path_parts.last().map(String::as_str).unwrap_or("");

        // Climb past generic disc/format subfolders (e.g. .../Artist - Album [CATNO]/FLAC/CD1)
        let mut ancestor_idx: Option<usize> = if path_parts.len() >= 2 {
            Some(path_parts.len() - 2)
        } else {
            None
        };
        if let Some(idx) = ancestor_idx {
            if is_generic_disc_or_format_folder(&path_parts[idx]) && idx >= 1 {
                ancestor_idx = Some(idx - 1);
            }
        }
        let parent_dir = ancestor_idx
            .and_then(|idx| path_parts.get(idx))
            .map(String::as_str)
            .unwrap_or("");

        // 1. Extract catalog number & release year BEFORE bracket noise stripping
        let catalog_no = extract_catalog_number(&norm_raw_title)
            .or_else(|| extract_catalog_number(leaf_dir))
            .or_else(|| extract_catalog_number(parent_dir));

        let release_year = extract_release_year(&norm_raw_title)
            .or_else(|| extract_release_year(leaf_dir))
            .or_else(|| extract_release_year(parent_dir));

        // 2. Disc-subfolder & missing metadata recovery
        let leaf_is_disc_noise = is_generic_disc_or_format_folder(leaf_dir);
        let title_is_disc_noise = is_generic_disc_or_format_folder(&norm_raw_title);
        let title_has_disc_marker =
            inline_disc_marker_re().is_some_and(|re| re.is_match(&norm_raw_title));

        let mut working_artist = if is_unknown_artist_label(&norm_raw_artist) {
            String::new()
        } else {
            norm_raw_artist.clone()
        };

        let mut working_title = if let Some(re) = inline_disc_marker_re() {
            re.replace_all(&norm_raw_title, " ").trim().to_string()
        } else {
            norm_raw_title.clone()
        };
        if let Some(ref cat) = catalog_no {
            working_title = strip_catalog_token(&working_title, cat);
        }
        if is_generic_disc_or_format_folder(&working_title)
            || is_unknown_album_placeholder(&working_title)
        {
            working_title.clear();
        }

        let mut recovered_from_parent = false;

        if (leaf_is_disc_noise || title_is_disc_noise || title_has_disc_marker)
            && !parent_dir.is_empty()
            && !is_root_bucket_folder(parent_dir)
        {
            let mut clean_parent = if let Some(re) = inline_disc_marker_re() {
                re.replace_all(parent_dir, " ").into_owned()
            } else {
                parent_dir.to_string()
            };
            if let Some(ref cat) = catalog_no {
                clean_parent = strip_catalog_token(&clean_parent, cat);
            }
            clean_parent = strip_audio_noise(&clean_parent);

            let (p_artist, p_album) = split_folder_artist_album(&clean_parent);
            if working_title.is_empty() && !p_album.is_empty() {
                working_title = p_album;
                recovered_from_parent = true;
            }
            if working_artist.is_empty() && !p_artist.is_empty() {
                working_artist = p_artist;
                recovered_from_parent = true;
            }
        }

        // Also recover from leaf folder itself if album tags were missing/placeholder
        if (working_title.is_empty() || working_artist.is_empty())
            && !leaf_dir.is_empty()
            && !leaf_is_disc_noise
            && !is_root_bucket_folder(leaf_dir)
        {
            let mut clean_leaf = leaf_dir.to_string();
            if let Some(ref cat) = catalog_no {
                clean_leaf = strip_catalog_token(&clean_leaf, cat);
            }
            clean_leaf = strip_audio_noise(&clean_leaf);
            let (l_artist, l_album) = split_folder_artist_album(&clean_leaf);
            if working_title.is_empty() && !l_album.is_empty() {
                working_title = l_album;
            }
            if working_artist.is_empty() && !l_artist.is_empty() {
                working_artist = l_artist;
            }
        }

        // 3. Majority track artist fallback when album artist is still empty/unknown
        if working_artist.is_empty() {
            if let Some(maj_artist) = majority_track_artist(tracks) {
                working_artist = maj_artist;
            }
        }

        // 4. Multi-artist / Classical credit splitting
        let cleaned_full_artist = strip_audio_noise(&working_artist);
        let (primary_artist, full_artist) = split_primary_artist(&cleaned_full_artist);

        // 5. Final clean album title normalization
        let (_, mut clean_album_title) = normalize_album_query(&full_artist, &working_title);
        if !primary_artist.is_empty() && primary_artist != full_artist {
            let (_, alt_clean) = normalize_album_query(&primary_artist, &clean_album_title);
            if !alt_clean.is_empty() {
                clean_album_title = alt_clean;
            }
        }
        if let Some(ref cat) = catalog_no {
            let stripped = strip_catalog_token(&clean_album_title, cat);
            if !stripped.trim().is_empty() {
                clean_album_title = stripped.trim().to_string();
            }
        }
        if is_unknown_album_placeholder(&clean_album_title)
            || is_generic_disc_or_format_folder(&clean_album_title)
        {
            clean_album_title.clear();
        }

        // 6. Collect up to 3 distinctive non-placeholder track titles
        let rep_track_titles = collect_representative_track_titles(tracks, &clean_album_title);

        let is_generic_or_ambiguous_title = clean_album_title.is_empty()
            || is_unknown_album_placeholder(&clean_album_title)
            || is_numeric_or_date_like_title(&clean_album_title)
            || is_generic_compilation_or_short_title(&clean_album_title);

        Self {
            primary_artist,
            full_artist,
            clean_album_title,
            catalog_no,
            release_year,
            rep_track_titles,
            recovered_from_parent,
            is_generic_or_ambiguous_title,
        }
    }

    pub fn from_artist_album_pair(artist: &str, album: &str) -> Self {
        let dummy = LocalAlbum {
            id: String::new(),
            title: album.to_string(),
            artist: artist.to_string(),
            format_badge: String::new(),
            sample_rate: 0,
            bit_depth: 0,
            cover_path: None,
            cover_updated_at: 0,
            folder_path: String::new(),
            track_count: 0,
            total_duration_secs: 0.0,
            is_favorite: false,
            added_at: 0,
            ..Default::default()
        };
        Self::analyze(&dummy, &[])
    }
}

/// Fold fullwidth ASCII (`Ａ-Ｚ`, `ａ-ｚ`, `０-９`, fullwidth brackets/punctuation) to standard ASCII.
pub fn normalize_fullwidth_ascii(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        if ('\u{FF01}'..='\u{FF5E}').contains(&ch) {
            if let Some(ascii) = char::from_u32((ch as u32) - 0xFEE0) {
                out.push(ascii);
                continue;
            }
        } else if ch == '\u{3000}' {
            out.push(' ');
            continue;
        }
        out.push(ch);
    }
    out
}

/// Extract pressing catalog numbers such as `30DH-427`, `UICZ-8215`, `SICP-30111`, `UCCU-40125`
/// while rejecting audio codec/spec tokens (`DSD-128`, `24BIT-192`, `MP3-320`).
pub fn extract_catalog_number(raw: &str) -> Option<String> {
    if raw.trim().is_empty() {
        return None;
    }
    let normalized = normalize_fullwidth_ascii(raw)
        .replace(['–', '—', '‐', '‑'], "-");

    let Some(re) = catalog_no_re() else {
        return None;
    };
    for cap in re.captures_iter(&normalized) {
        let (Some(prefix_m), Some(number_m)) = (cap.get(1), cap.get(2)) else {
            continue;
        };
        let prefix = prefix_m.as_str().to_ascii_uppercase();
        let number = number_m.as_str().to_ascii_uppercase();
        let is_codec_noise = matches!(
            prefix.as_str(),
            "DSD"
                | "PCM"
                | "FLAC"
                | "WAV"
                | "MP3"
                | "AAC"
                | "ALAC"
                | "APE"
                | "MQA"
                | "ISO"
                | "UTF"
                | "DISC"
                | "DISK"
                | "CD"
                | "DVD"
                | "SACD"
                | "VOL"
                | "PART"
                | "TRACK"
                | "BIT"
                | "KHZ"
                | "MHZ"
                | "HIRES"
                | "HI"
        ) || prefix.ends_with("BIT")
            || prefix.ends_with("KHZ")
            || prefix.ends_with("MHZ")
            || prefix.ends_with("DSD");

        if !is_codec_noise {
            return Some(format!("{prefix}-{number}"));
        }
    }
    None
}

fn extract_release_year(raw: &str) -> Option<u16> {
    let norm = normalize_fullwidth_ascii(raw);
    let re = release_year_re()?;
    for cap in re.captures_iter(&norm) {
        if let Some(m) = cap.get(1) {
            if let Ok(yr) = m.as_str().parse::<u16>() {
                if (1950..=2035).contains(&yr) {
                    return Some(yr);
                }
            }
        }
    }
    None
}

/// Split multi-artist or classical ensemble/soloist credits (`"Steven Isserlis, Connie Shih"`,
/// `"Janoska Ensemble; Julius Darvas"`) into `(primary_artist, full_artist)`, while keeping
/// single-entity comma-named bands (`"Earth, Wind & Fire"`) intact.
pub fn split_primary_artist(artist: &str) -> (String, String) {
    let full = normalize_fullwidth_ascii(artist.trim())
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if full.is_empty() || is_unknown_artist_label(&full) {
        return (String::new(), String::new());
    }

    let without_feat = feat_split_re()
        .and_then(|re| re.split(&full).next())
        .unwrap_or(&full)
        .trim();

    // Preserve famous single-entity band names containing internal commas
    let lower = without_feat.to_ascii_lowercase();
    let comma_band = [
        "earth, wind",
        "crosby, stills",
        "emerson, lake",
        "blood, sweat",
        "peter, paul",
        "dave dee, dozy",
    ]
    .iter()
    .any(|prefix| lower.starts_with(prefix));

    for sep in [";", "；", "、", " / ", "/"] {
        if without_feat.contains(sep) {
            if let Some(first) = without_feat
                .split(sep)
                .map(str::trim)
                .find(|s| !s.is_empty())
            {
                return (first.to_string(), full);
            }
        }
    }

    if !comma_band && without_feat.contains(',') {
        if let Some(first) = without_feat
            .split(',')
            .map(str::trim)
            .find(|s| !s.is_empty())
        {
            return (first.to_string(), full);
        }
    }

    (without_feat.to_string(), full)
}

fn split_path_components(folder_path: &str) -> Vec<String> {
    folder_path
        .split(['/', '\\'])
        .map(str::trim)
        .filter(|seg| {
            !seg.is_empty()
                && *seg != "."
                && *seg != ".."
                && !(seg.len() == 2 && seg.as_bytes()[1] == b':')
        })
        .map(str::to_string)
        .collect()
}

fn is_generic_disc_or_format_folder(name: &str) -> bool {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return false;
    }
    disc_or_format_leaf_re().is_some_and(|re| re.is_match(trimmed))
}

fn is_root_bucket_folder(name: &str) -> bool {
    let lower = name.trim().to_lowercase();
    matches!(
        lower.as_str(),
        "music"
            | "my music"
            | "hires"
            | "hi-res"
            | "hiresdesk"
            | "downloads"
            | "download"
            | "albums"
            | "audio"
            | "lossless"
            | "音乐"
            | "无损音乐"
            | "下载"
    )
}

fn is_unknown_artist_label(artist: &str) -> bool {
    let lower = artist.trim().to_lowercase();
    lower.is_empty()
        || matches!(
            lower.as_str(),
            "unknown artist"
                | "unknown"
                | "未知艺人"
                | "未知艺术家"
                | "未知歌手"
                | "audio cd"
                | "cd-da"
        )
}

fn is_unknown_album_placeholder(album: &str) -> bool {
    let lower = album.trim().to_lowercase();
    lower.is_empty()
        || matches!(
            lower.as_str(),
            "unknown album"
                | "unknown"
                | "untitled"
                | "untitled album"
                | "audio cd"
                | "cd-da"
                | "default album"
                | "未知专辑"
                | "未命名专辑"
                | "默认专辑"
        )
}

fn is_numeric_or_date_like_title(title: &str) -> bool {
    let trimmed = title.trim();
    if trimmed.is_empty() {
        return true;
    }
    let has_digit = trimmed.chars().any(|c| c.is_ascii_digit());
    let all_num_or_sep = trimmed
        .chars()
        .all(|c| c.is_ascii_digit() || matches!(c, '.' | '-' | '/' | '_' | ' '));
    has_digit && all_num_or_sep
}

fn strip_catalog_token(input: &str, catalog_no: &str) -> String {
    let clean_cat = catalog_no.trim();
    if clean_cat.is_empty() {
        return input.split_whitespace().collect::<Vec<_>>().join(" ");
    }
    let mut out = input.to_string();
    for pat in [
        format!("[{clean_cat}]"),
        format!("({clean_cat})"),
        format!("【{clean_cat}】"),
        format!("（{clean_cat}）"),
        clean_cat.to_string(),
    ] {
        let lower_pat = pat.to_ascii_lowercase();
        if lower_pat.is_empty() {
            continue;
        }
        loop {
            let lower_out = out.to_ascii_lowercase();
            let Some(pos) = lower_out.find(&lower_pat) else {
                break;
            };
            let end = pos + lower_pat.len();
            if end <= out.len() && out.is_char_boundary(pos) && out.is_char_boundary(end) {
                out.replace_range(pos..end, " ");
            } else {
                break;
            }
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn split_folder_artist_album(clean_folder: &str) -> (String, String) {
    let trimmed = clean_folder.trim();
    for sep in [" - ", " – ", " — "] {
        if let Some((left, right)) = trimmed.split_once(sep) {
            let a = left.trim();
            let b = right.trim();
            if !a.is_empty() && !b.is_empty() {
                return (a.to_string(), b.to_string());
            }
        }
    }
    if has_cjk_or_korean(trimmed) {
        if let Some((left, right)) = trimmed.split_once('-') {
            let a = left.trim();
            let b = right.trim();
            if !a.is_empty() && !b.is_empty() {
                return (a.to_string(), b.to_string());
            }
        }
    }
    (String::new(), trimmed.to_string())
}

fn majority_track_artist(tracks: &[LocalTrack]) -> Option<String> {
    let mut counts: HashMap<String, (usize, String)> = HashMap::new();
    for t in tracks {
        let norm = normalize_fullwidth_ascii(&decode_html_entities(t.artist.trim()));
        if is_unknown_artist_label(&norm) {
            continue;
        }
        let key = norm.to_lowercase();
        let entry = counts.entry(key).or_insert_with(|| (0, norm));
        entry.0 += 1;
    }
    counts
        .into_values()
        .max_by_key(|(count, _)| *count)
        .map(|(_, display)| display)
}

fn collect_representative_track_titles(
    tracks: &[LocalTrack],
    clean_album_title: &str,
) -> Vec<String> {
    let album_lower = clean_album_title.trim().to_lowercase();
    let mut primary = Vec::new();
    let mut secondary = Vec::new();
    let mut seen = HashSet::new();

    for track in tracks {
        let raw = normalize_fullwidth_ascii(&decode_html_entities(track.title.trim()));
        let stripped = if let Some(cap) = leading_track_no_re().and_then(|re| re.captures(&raw)) {
            let rest = cap.get(1).map(|m| m.as_str().trim()).unwrap_or("");
            if rest.chars().any(|c| c.is_alphabetic() || has_cjk_or_korean(&c.to_string())) {
                rest.to_string()
            } else {
                raw
            }
        } else {
            raw
        };

        let clean = strip_audio_noise(&stripped);
        if is_placeholder_track_title(&clean) {
            continue;
        }

        let key = clean.to_lowercase();
        if !seen.insert(key.clone()) {
            continue;
        }

        if !album_lower.is_empty() && key == album_lower {
            secondary.push(clean);
        } else {
            primary.push(clean);
        }
        if primary.len() >= 3 {
            break;
        }
    }

    for fallback in secondary {
        if primary.len() >= 3 {
            break;
        }
        primary.push(fallback);
    }
    primary
}

fn is_placeholder_track_title(title: &str) -> bool {
    let trimmed = title.trim();
    if trimmed.is_empty() {
        return true;
    }
    let lower = trimmed.to_lowercase();
    if lower.starts_with("track ")
        || lower.starts_with("track_")
        || lower.starts_with("track-")
        || lower == "track"
        || lower.starts_with("audio track")
        || lower.starts_with("untitled")
        || lower.starts_with("unknown")
        || lower.contains("未知曲目")
        || lower.contains("未命名")
    {
        return true;
    }
    if let Some(rest) = lower.strip_prefix("track") {
        if !rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit()) {
            return true;
        }
    }
    if trimmed.chars().all(|c| c.is_ascii_digit() || c.is_whitespace()) {
        return true;
    }
    !has_cjk_or_korean(trimmed) && trimmed.chars().filter(|c| c.is_alphanumeric()).count() < 2
}

fn strip_em_tags(input: &str) -> String {
    input
        .replace("<em>", "")
        .replace("</em>", "")
        .replace("<EM>", "")
        .replace("</EM>", "")
}

// ============================================================================
// World-Class 6-Source Search Federation + Precision Rematch Engine
// ============================================================================

pub(crate) fn parse_qqmusic_album_response(json: &Value) -> Vec<OnlineCoverCandidate> {
    let Some(list) = json
        .get("req_0")
        .and_then(|r| r.get("data"))
        .and_then(|d| d.get("body"))
        .and_then(|b| b.get("album"))
        .and_then(|a| a.get("list"))
        .and_then(Value::as_array)
    else {
        return Vec::new();
    };

    let mut out = Vec::new();
    for item in list {
        let Some(mid) = item
            .get("albumMID")
            .or_else(|| item.get("albummid"))
            .or_else(|| item.get("album_mid"))
            .or_else(|| item.get("mid"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| {
                !s.is_empty()
                    && s.chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
            })
        else {
            continue;
        };

        let title = item
            .get("albumName")
            .or_else(|| item.get("albumname"))
            .or_else(|| item.get("name"))
            .or_else(|| item.get("title"))
            .and_then(Value::as_str)
            .map(|s| decode_html_entities(&strip_em_tags(s.trim())))
            .unwrap_or_default();

        let artist = item
            .get("singerName")
            .or_else(|| item.get("singername"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| {
                item.get("singer_list")
                    .or_else(|| item.get("singer"))
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|s| {
                                s.get("name")
                                    .or_else(|| s.get("title"))
                                    .and_then(Value::as_str)
                            })
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .collect::<Vec<_>>()
                            .join(", ")
                    })
                    .filter(|s| !s.is_empty())
            })
            .map(|s| decode_html_entities(&strip_em_tags(&s)))
            .unwrap_or_default();

        out.push(OnlineCoverCandidate {
            id: format!("qqmusic:{mid}"),
            source: "qqmusic".to_string(),
            title,
            artist,
            image_url: format!("https://y.gtimg.cn/music/photo_new/T002R800x800M000{mid}.jpg"),
            preview_url: format!("https://y.gtimg.cn/music/photo_new/T002R300x300M000{mid}.jpg"),
            width: 800,
            height: 800,
            score: 0.0,
        });
    }
    out
}

#[cfg(test)]
pub(crate) type MockBatchResolver =
    Arc<dyn Fn(&LocalAlbum) -> Vec<(OnlineCoverCandidate, Vec<u8>, String)> + Send + Sync>;

enum BatchProvider {
    Live,
    #[cfg(test)]
    Mock(MockBatchResolver),
}

impl ArtworkService {
    /// QQ Music official public desktop album search (`search_type = 2`, `800x800` GTImg artwork).
    pub(crate) async fn search_qqmusic_source(&self, query: &str) -> Vec<OnlineCoverCandidate> {
        if query.trim().is_empty() {
            return Vec::new();
        }
        let payload = serde_json::json!({
            "req_0": {
                "module": "music.search.SearchCgiService",
                "method": "DoSearchForQQMusicDesktop",
                "param": {
                    "num_per_page": 8,
                    "page_num": 1,
                    "query": query,
                    "search_type": 2
                }
            }
        });

        let resp = match self
            .client
            .post(QQMUSIC_SEARCH_URL)
            .timeout(Duration::from_secs(6))
            .header(reqwest::header::REFERER, "https://y.qq.com/")
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .header(reqwest::header::USER_AGENT, NETEASE_BROWSER_UA)
            .json(&payload)
            .send()
            .await
        {
            Ok(r) if r.status().is_success() => r,
            Ok(r) => {
                debug!("QQ Music album search HTTP {} for '{}'", r.status(), query);
                return Vec::new();
            }
            Err(err) => {
                debug!("QQ Music album search failed for '{}': {err}", query);
                return Vec::new();
            }
        };

        match read_bounded_json::<Value>(
            resp,
            MAX_ARTWORK_JSON_BYTES,
            ARTWORK_HTTP_CHUNK_TIMEOUT,
        )
        .await
        {
            Ok(json) => parse_qqmusic_album_response(&json),
            Err(err) => {
                debug!("QQ Music JSON parse failed: {err}");
                Vec::new()
            }
        }
    }

    /// MusicBrainz Catalog-Number / Release CAA `front-1200` lookup, strictly gated by
    /// `wait_musicbrainz_rate_slot()`.
    pub(crate) async fn search_musicbrainz_by_catno_or_release(
        &self,
        catalog_no: &str,
        target_artist: &str,
        target_album: &str,
    ) -> Vec<OnlineCoverCandidate> {
        let clean_cat = catalog_no.trim();
        if clean_cat.is_empty() {
            return Vec::new();
        }
        let escaped_cat: String = clean_cat
            .chars()
            .filter(|c| !matches!(c, '"' | '\\'))
            .collect();
        if escaped_cat.is_empty() {
            return Vec::new();
        }

        let mb_query = format!("catno:\"{escaped_cat}\"");
        wait_musicbrainz_rate_slot().await;

        let url = format!(
            "https://musicbrainz.org/ws/2/release/?query={}&fmt=json&limit=4",
            urlencoding::encode(&mb_query)
        );
        let resp = match self
            .client
            .get(&url)
            .header(reqwest::header::ACCEPT, "application/json")
            .timeout(Duration::from_secs(7))
            .send()
            .await
        {
            Ok(r) if r.status().is_success() => r,
            Ok(r) => {
                debug!(
                    "MusicBrainz catno search HTTP {} for '{}'",
                    r.status(),
                    clean_cat
                );
                return Vec::new();
            }
            Err(err) => {
                debug!("MusicBrainz catno search failed for '{}': {err}", clean_cat);
                return Vec::new();
            }
        };

        let Ok(json) = read_bounded_json::<Value>(
            resp,
            MAX_ARTWORK_JSON_BYTES,
            ARTWORK_HTTP_CHUNK_TIMEOUT,
        )
        .await
        else {
            return Vec::new();
        };
        let Some(releases) = json.get("releases").and_then(Value::as_array) else {
            return Vec::new();
        };

        let compact_target_cat: String = clean_cat
            .chars()
            .filter(|c| c.is_ascii_alphanumeric())
            .map(|c| c.to_ascii_uppercase())
            .collect();

        let mut pending = Vec::new();
        for rel in releases.iter().take(4) {
            let Some(mbid) = rel
                .get("id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };

            let caa_front_opt = rel
                .get("cover-art-archive")
                .and_then(|caa| caa.get("front"))
                .and_then(Value::as_bool);
            if caa_front_opt == Some(false) {
                continue;
            }

            let title = rel
                .get("title")
                .and_then(Value::as_str)
                .map(|s| decode_html_entities(s.trim()))
                .unwrap_or_default();

            let artist = rel
                .get("artist-credit")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|ac| {
                            ac.get("name").and_then(Value::as_str).or_else(|| {
                                ac.get("artist")
                                    .and_then(|a| a.get("name"))
                                    .and_then(Value::as_str)
                            })
                        })
                        .collect::<Vec<_>>()
                        .join(", ")
                })
                .map(|s| decode_html_entities(s.trim()))
                .unwrap_or_default();

            let exact_cat_in_label = rel
                .get("label-info")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter().any(|li| {
                        li.get("catalog-number")
                            .and_then(Value::as_str)
                            .map(|cn| {
                                let comp: String = cn
                                    .chars()
                                    .filter(|c| c.is_ascii_alphanumeric())
                                    .map(|c| c.to_ascii_uppercase())
                                    .collect();
                                !comp.is_empty() && comp == compact_target_cat
                            })
                            .unwrap_or(false)
                    })
                })
                .unwrap_or(true);

            pending.push((
                mbid.to_string(),
                title,
                artist,
                caa_front_opt == Some(true),
                exact_cat_in_label,
            ));
        }

        let client = self.client.clone();
        let t_artist = target_artist.to_string();
        let t_album = target_album.to_string();

        stream::iter(pending)
            .map(move |(mbid, title, artist, verified_front, exact_cat)| {
                let c = client.clone();
                let ta = t_artist.clone();
                let tb = t_album.clone();
                async move {
                    let image_url =
                        format!("https://coverartarchive.org/release/{mbid}/front-1200");
                    let preview_url =
                        format!("https://coverartarchive.org/release/{mbid}/front-250");

                    if !verified_front {
                        let exists = c
                            .head(&image_url)
                            .timeout(Duration::from_secs(4))
                            .send()
                            .await
                            .map(|r| r.status().is_success())
                            .unwrap_or(false);
                        if !exists {
                            return None;
                        }
                    }

                    let base = score_cover_candidate(&ta, &tb, &artist, &title, 1200, "musicbrainz");
                    let artist_ok = ta.trim().is_empty()
                        || is_various_artists_label(&ta)
                        || text_similarity(&ta, &artist) >= 0.35
                        || is_cross_script_artist_pair(&ta, &artist)
                        || (!tb.trim().is_empty() && text_similarity(&tb, &title) >= 0.55);

                    let boosted = if exact_cat && artist_ok {
                        (base.max(0.84) + 0.12).clamp(0.0, 0.99)
                    } else {
                        base
                    };

                    Some(OnlineCoverCandidate {
                        id: format!("musicbrainz:rel:{mbid}"),
                        source: "musicbrainz".to_string(),
                        title,
                        artist,
                        image_url,
                        preview_url,
                        width: 1200,
                        height: 1200,
                        score: boosted,
                    })
                }
            })
            .buffer_unordered(3)
            .filter_map(|opt| async move { opt })
            .collect()
            .await
    }

    /// Apple Music / iTunes Track-Assisted Album Disambiguation:
    /// resolves exact official album sleeves even when local album tags are date-like (`"1999.09"`),
    /// generic (`"Best"` / `"精选"` / `"Unknown Album"`), or abbreviated.
    pub(crate) async fn search_itunes_by_track_hint(
        &self,
        forensics: &AlbumForensics,
    ) -> Vec<OnlineCoverCandidate> {
        let Some(rep_track) = forensics.rep_track_titles.first() else {
            return Vec::new();
        };
        let term = if forensics.primary_artist.is_empty() {
            rep_track.clone()
        } else {
            format!("{} {}", forensics.primary_artist, rep_track)
        };
        if term.trim().is_empty() {
            return Vec::new();
        }

        let mut batches = Vec::new();
        if has_hangul(&term) {
            let (kr, us) = tokio::join!(
                self.fetch_itunes_songs_with_country(&term, Some("kr")),
                self.fetch_itunes_songs_with_country(&term, None),
            );
            batches.push(kr);
            batches.push(us);
        } else if has_kana(&term) {
            let (jp, us) = tokio::join!(
                self.fetch_itunes_songs_with_country(&term, Some("jp")),
                self.fetch_itunes_songs_with_country(&term, None),
            );
            batches.push(jp);
            batches.push(us);
        } else if has_cjk_or_korean(&term) {
            let (hk, jp, us) = tokio::join!(
                self.fetch_itunes_songs_with_country(&term, Some("hk")),
                self.fetch_itunes_songs_with_country(&term, Some("jp")),
                self.fetch_itunes_songs_with_country(&term, None),
            );
            batches.push(hk);
            batches.push(jp);
            batches.push(us);
        } else {
            let (us, gb) = tokio::join!(
                self.fetch_itunes_songs_with_country(&term, None),
                self.fetch_itunes_songs_with_country(&term, Some("gb")),
            );
            batches.push(us);
            batches.push(gb);
        }

        let mut by_col: HashMap<String, OnlineCoverCandidate> = HashMap::new();
        for batch in batches {
            for item in batch {
                let Some(art100) = item
                    .get("artworkUrl100")
                    .or_else(|| item.get("artworkUrl60"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                else {
                    continue;
                };

                let col_name = item
                    .get("collectionName")
                    .and_then(Value::as_str)
                    .map(|s| decode_html_entities(s.trim()))
                    .unwrap_or_default();
                let artist_name = item
                    .get("artistName")
                    .and_then(Value::as_str)
                    .map(|s| decode_html_entities(s.trim()))
                    .unwrap_or_default();
                let track_name = item
                    .get("trackName")
                    .and_then(Value::as_str)
                    .map(|s| decode_html_entities(s.trim()))
                    .unwrap_or_default();

                if col_name.is_empty()
                    || is_derivative_cover_or_karaoke(&col_name)
                    || is_derivative_cover_or_karaoke(&artist_name)
                    || is_derivative_cover_or_karaoke(&track_name)
                {
                    continue;
                }

                let (_, clean_track_cand) = normalize_album_query(&artist_name, &track_name);
                let track_sim = text_similarity(rep_track, &track_name)
                    .max(text_similarity(rep_track, &clean_track_cand));
                if track_sim < 0.62 {
                    continue;
                }

                let artist_sim = if forensics.primary_artist.is_empty() {
                    0.0
                } else {
                    text_similarity(&forensics.primary_artist, &artist_name)
                        .max(text_similarity(&forensics.full_artist, &artist_name))
                };

                if !forensics.primary_artist.is_empty()
                    && !is_various_artists_label(&forensics.primary_artist)
                {
                    let cross_ok =
                        is_cross_script_artist_pair(&forensics.primary_artist, &artist_name)
                            && track_sim >= 0.88;
                    if artist_sim < 0.45 && !cross_ok {
                        continue;
                    }
                } else if track_sim < 0.88 {
                    continue;
                }

                let image_url = rewrite_itunes_artwork_url(art100, "1200x1200bb.jpg");
                let preview_url = rewrite_itunes_artwork_url(art100, "300x300bb.jpg");
                let col_id = item
                    .get("collectionId")
                    .and_then(Value::as_u64)
                    .map(|n| n.to_string())
                    .unwrap_or_else(|| short_md5(&image_url));

                let direct_score = score_cover_candidate(
                    &forensics.primary_artist,
                    &forensics.clean_album_title,
                    &artist_name,
                    &col_name,
                    1200,
                    "itunes",
                );
                let studio_bonus = if col_name.to_ascii_lowercase().ends_with(" - single") {
                    0.0
                } else {
                    0.05
                };
                let eff_artist = if forensics.primary_artist.is_empty() {
                    0.70
                } else {
                    artist_sim.max(0.72)
                };
                let track_verified_score =
                    (0.44 * eff_artist + 0.36 * track_sim + studio_bonus + 0.06).clamp(0.0, 0.88);
                let final_score = direct_score.max(track_verified_score);

                let cand = OnlineCoverCandidate {
                    id: format!("itunes:{col_id}"),
                    source: "itunes".to_string(),
                    title: col_name,
                    artist: artist_name,
                    image_url,
                    preview_url,
                    width: 1200,
                    height: 1200,
                    score: final_score,
                };

                match by_col.get(&cand.id) {
                    Some(existing) if existing.score >= cand.score => {}
                    _ => {
                        by_col.insert(cand.id.clone(), cand);
                    }
                }
            }
        }

        by_col.into_values().collect()
    }

    async fn fetch_itunes_songs_with_country(&self, term: &str, country: Option<&str>) -> Vec<Value> {
        let encoded = urlencoding::encode(term);
        let url = match country {
            Some(cc) => format!(
                "https://itunes.apple.com/search?term={encoded}&entity=song&limit=6&country={cc}"
            ),
            None => format!("https://itunes.apple.com/search?term={encoded}&entity=song&limit=6"),
        };

        let resp = match self
            .client
            .get(&url)
            .timeout(Duration::from_secs(7))
            .send()
            .await
        {
            Ok(r) if r.status().is_success() => r,
            _ => return Vec::new(),
        };

        read_bounded_json::<Value>(
            resp,
            MAX_ARTWORK_JSON_BYTES,
            ARTWORK_HTTP_CHUNK_TIMEOUT,
        )
        .await
        .ok()
        .and_then(|v| v.get("results").and_then(Value::as_array).cloned())
        .unwrap_or_default()
    }

    /// World-class precision cover search for a local library album (or arbitrary artist/album pair):
    /// combines 6-source concurrent search with `AlbumForensics` (disc-subfolder parent recovery,
    /// catalog-number MusicBrainz CAA lookup, classical multi-artist credit splitting, and
    /// Apple Music track-assisted disambiguation).
    pub async fn search_precision_covers_for_album(
        &self,
        album_id: Option<&str>,
        artist: &str,
        album: &str,
        custom_query: Option<&str>,
    ) -> AppResult<Vec<OnlineCoverCandidate>> {
        if let Some(cq) = custom_query.map(str::trim).filter(|s| !s.is_empty()) {
            return self.search_online_covers(artist, album, Some(cq)).await;
        }

        let forensics = if let Some(id) = album_id.map(str::trim).filter(|s| !s.is_empty()) {
            if let Some(mut local_album) = self.db.get_local_album(id)? {
                let tracks = self.db.get_album_tracks(id).unwrap_or_default();
                let caller_artist = artist.trim();
                if !caller_artist.is_empty()
                    && caller_artist != local_album.artist.trim()
                    && !is_unknown_artist_label(caller_artist)
                {
                    local_album.artist = caller_artist.to_string();
                }
                let caller_album = album.trim();
                if !caller_album.is_empty()
                    && caller_album != local_album.title.trim()
                    && !is_generic_disc_or_format_folder(caller_album)
                {
                    local_album.title = caller_album.to_string();
                }
                AlbumForensics::analyze(&local_album, &tracks)
            } else {
                AlbumForensics::from_artist_album_pair(artist, album)
            }
        } else {
            AlbumForensics::from_artist_album_pair(artist, album)
        };

        self.execute_forensic_cover_search(&forensics).await
    }

    pub(crate) async fn execute_forensic_cover_search(
        &self,
        forensics: &AlbumForensics,
    ) -> AppResult<Vec<OnlineCoverCandidate>> {
        let effective_query = match (
            forensics.primary_artist.is_empty(),
            forensics.clean_album_title.is_empty(),
        ) {
            (false, false) => format!(
                "{} {}",
                forensics.primary_artist, forensics.clean_album_title
            ),
            (true, false) => forensics.clean_album_title.clone(),
            (false, true) => forensics.primary_artist.clone(),
            (true, true) => String::new(),
        };

        let mut by_url: HashMap<String, OnlineCoverCandidate> = HashMap::new();

        let run_eager_track_hint =
            !forensics.rep_track_titles.is_empty() && forensics.is_generic_or_ambiguous_title;

        let catno_fut = async {
            if let Some(ref catno) = forensics.catalog_no {
                self.search_musicbrainz_by_catno_or_release(
                    catno,
                    &forensics.primary_artist,
                    &forensics.clean_album_title,
                )
                .await
            } else {
                Vec::new()
            }
        };

        let eager_track_fut = async {
            if run_eager_track_hint {
                self.search_itunes_by_track_hint(forensics).await
            } else {
                Vec::new()
            }
        };

        if !effective_query.trim().is_empty() {
            let (site_res, itunes_res, netease_res, qq_res, deezer_res, mb_res, cat_res, trk_res) = tokio::join!(
                self.search_cached_site_source(
                    &forensics.primary_artist,
                    &forensics.clean_album_title,
                    None
                ),
                self.search_itunes_source(&effective_query),
                self.search_netease_source(&effective_query, &forensics.primary_artist),
                self.search_qqmusic_source(&effective_query),
                self.search_deezer_source(&effective_query),
                self.search_musicbrainz_source(
                    &forensics.primary_artist,
                    &forensics.clean_album_title,
                    &effective_query,
                    false
                ),
                catno_fut,
                eager_track_fut,
            );

            for c in site_res {
                merge_forensic_candidate(&mut by_url, forensics, c, false);
            }
            for c in itunes_res {
                merge_forensic_candidate(&mut by_url, forensics, c, false);
            }
            for c in netease_res {
                merge_forensic_candidate(&mut by_url, forensics, c, false);
            }
            for c in qq_res {
                merge_forensic_candidate(&mut by_url, forensics, c, false);
            }
            for c in deezer_res {
                merge_forensic_candidate(&mut by_url, forensics, c, false);
            }
            for c in mb_res {
                merge_forensic_candidate(&mut by_url, forensics, c, false);
            }
            for c in cat_res {
                merge_forensic_candidate(&mut by_url, forensics, c, true);
            }
            for c in trk_res {
                merge_forensic_candidate(&mut by_url, forensics, c, true);
            }
        } else {
            let (cat_res, trk_res) = tokio::join!(catno_fut, eager_track_fut);
            for c in cat_res {
                merge_forensic_candidate(&mut by_url, forensics, c, true);
            }
            for c in trk_res {
                merge_forensic_candidate(&mut by_url, forensics, c, true);
            }
        }

        // Fallback track-assisted disambiguation when primary album search top score < 0.68
        let top_score = by_url
            .values()
            .map(|c| c.score)
            .fold(0.0f32, f32::max);
        if !run_eager_track_hint && !forensics.rep_track_titles.is_empty() && top_score < 0.68 {
            for c in self.search_itunes_by_track_hint(forensics).await {
                merge_forensic_candidate(&mut by_url, forensics, c, true);
            }
        }

        let mut results: Vec<OnlineCoverCandidate> = by_url.into_values().collect();
        results.sort_by(|a, b| {
            b.score
                .partial_cmp(&a.score)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| b.width.cmp(&a.width))
                .then_with(|| source_rank(&a.source).cmp(&source_rank(&b.source)))
        });
        results.truncate(18);
        Ok(results)
    }

    /// High-precision 1-click single-album cover rematch:
    /// runs full `AlbumForensics` + 6-source search, validates downloaded image magic bytes,
    /// actual pixel dimensions (`min_dim >= 280`), and sleeve squareness (`0.72..=1.38`).
    pub async fn rematch_single_album_cover(
        &self,
        album_id: &str,
        embed_to_tracks: bool,
    ) -> AppResult<AlbumCoverUpdateResult> {
        let clean_id = album_id.trim();
        if clean_id.is_empty() {
            return Err(AppError::InvalidInput("专辑 ID 不能为空".to_string()));
        }

        let album = self
            .db
            .get_local_album(clean_id)?
            .ok_or_else(|| AppError::NotFound(format!("未找到本地专辑: {clean_id}")))?;

        let candidates = self
            .search_precision_covers_for_album(Some(clean_id), &album.artist, &album.title, None)
            .await?;

        for cand in candidates
            .into_iter()
            .filter(|c| c.score >= SINGLE_REMATCH_MIN_SCORE)
            .take(6)
        {
            let Ok((bytes, ext)) = self.download_image_bytes(&cand.image_url).await else {
                continue;
            };

            let Some((w, h)) = inspect_image_dimensions(&bytes) else {
                debug!(
                    "Single cover rematch skipped candidate {} ({}): unreadable image header dimensions",
                    cand.id, cand.image_url
                );
                continue;
            };

            let min_dim = w.min(h);
            let ratio = (w as f32) / (h as f32);
            if min_dim < 280 || !(0.72..=1.38).contains(&ratio) {
                debug!(
                    "Single cover rematch rejected candidate {} ({}x{}, ratio={:.2})",
                    cand.id, w, h, ratio
                );
                continue;
            }

            let res = self
                .apply_cover_bytes_to_local_album(
                    clean_id,
                    &bytes,
                    &ext,
                    embed_to_tracks,
                    &cand.source,
                )
                .await?;
            info!(
                "High-precision rematched cover for '{}' via {} ({}x{}, score={:.2})",
                album.title, cand.source, w, h, cand.score
            );
            return Ok(res);
        }

        Err(AppError::NotFound(format!(
            "未能为专辑「{}」找到满足高精度阈值与尺寸校验的在线封面",
            album.title
        )))
    }

    /// Signal an active `batch_rematch_covers` job to stop cleanly after in-flight album checks.
    pub fn cancel_cover_rematch(&self) -> bool {
        self.rematch_cancel.store(true, Ordering::SeqCst);
        self.rematch_running.load(Ordering::SeqCst)
    }

    /// Batch High-Precision Cover Re-Matching across `"missing_only"`, `"selected"`, or `"all_overwrite"`
    /// with live `library:cover-rematch-progress` telemetry, `>= 1000x1000` downgrade protection,
    /// aspect-ratio banner filtering, and `buffer_unordered(2)` concurrency.
    pub async fn batch_rematch_covers(
        &self,
        req: BatchCoverRematchRequest,
    ) -> AppResult<BatchCoverRematchSummary> {
        self.batch_rematch_covers_inner(req, BatchProvider::Live)
            .await
    }

    async fn batch_rematch_covers_inner(
        &self,
        req: BatchCoverRematchRequest,
        provider: BatchProvider,
    ) -> AppResult<BatchCoverRematchSummary> {
        let mode = req.mode.trim().to_ascii_lowercase();
        if !matches!(mode.as_str(), "missing_only" | "selected" | "all_overwrite") {
            return Err(AppError::InvalidInput(format!(
                "不支持的封面重匹配模式: {}",
                req.mode
            )));
        }

        if self
            .rematch_running
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return Err(AppError::InvalidInput(
                "已有批量封面高精度重匹配任务正在运行".to_string(),
            ));
        }
        let _guard = RematchRunningGuard(Arc::clone(&self.rematch_running));
        self.rematch_cancel.store(false, Ordering::SeqCst);

        let work_albums: Vec<LocalAlbum> = match mode.as_str() {
            "missing_only" => self
                .db
                .list_local_albums(None, None, false)?
                .into_iter()
                .filter(|alb| !album_has_cover_on_disk(alb))
                .collect(),
            "selected" => {
                let ids = req.album_ids.unwrap_or_default();
                let mut seen = HashSet::with_capacity(ids.len());
                let mut list = Vec::with_capacity(ids.len());
                for raw_id in ids {
                    let clean = raw_id.trim();
                    if !clean.is_empty() && seen.insert(clean.to_string()) {
                        if let Some(alb) = self.db.get_local_album(clean)? {
                            list.push(alb);
                        }
                    }
                }
                list
            }
            "all_overwrite" => self.db.list_local_albums(None, None, false)?,
            _ => Vec::new(),
        };

        let total = work_albums.len() as u32;
        if total == 0 {
            self.emit_cover_rematch_progress(&CoverRematchProgressEvent {
                running: false,
                done: 0,
                total: 0,
                updated: 0,
                skipped: 0,
                failed: 0,
                current_album_id: String::new(),
                current_album_title: String::new(),
                current_artist: String::new(),
                matched_source: None,
                matched_score: None,
                matched_resolution: None,
                cancelled: false,
            });
            return Ok(BatchCoverRematchSummary::default());
        }

        self.emit_cover_rematch_progress(&CoverRematchProgressEvent {
            running: true,
            done: 0,
            total,
            updated: 0,
            skipped: 0,
            failed: 0,
            current_album_id: work_albums[0].id.clone(),
            current_album_title: work_albums[0].title.clone(),
            current_artist: work_albums[0].artist.clone(),
            matched_source: None,
            matched_score: None,
            matched_resolution: None,
            cancelled: false,
        });

        let done_c = Arc::new(AtomicU32::new(0));
        let updated_c = Arc::new(AtomicU32::new(0));
        let skipped_c = Arc::new(AtomicU32::new(0));
        let failed_c = Arc::new(AtomicU32::new(0));
        let latest_match: Arc<Mutex<(Option<String>, Option<f32>, Option<String>)>> =
            Arc::new(Mutex::new((None, None, None)));

        let provider = Arc::new(provider);
        let embed_to_tracks = req.embed_to_tracks;
        let explicit_min_score = req.min_score.map(|s| s.clamp(0.30, 0.99));
        let is_selected_mode = mode == "selected";
        let svc = self.clone();

        stream::iter(work_albums)
            .map(|album| {
                let svc = svc.clone();
                let provider = Arc::clone(&provider);
                let done_c = Arc::clone(&done_c);
                let updated_c = Arc::clone(&updated_c);
                let skipped_c = Arc::clone(&skipped_c);
                let failed_c = Arc::clone(&failed_c);
                let latest_match = Arc::clone(&latest_match);

                async move {
                    if svc.rematch_cancel.load(Ordering::SeqCst) {
                        return;
                    }

                    let existing_dims = inspect_existing_album_cover(&album);
                    let has_existing_cover = existing_dims.0;
                    let existing_is_hi_res = matches!(
                        existing_dims.1,
                        Some((ew, eh)) if ew >= 1000 && eh >= 1000
                    );

                    let effective_min_score = explicit_min_score.unwrap_or(if has_existing_cover {
                        DEFAULT_OVERWRITE_MIN_SCORE
                    } else {
                        DEFAULT_MISSING_MIN_SCORE
                    });

                    enum Outcome {
                        Updated {
                            source: String,
                            score: f32,
                            resolution: String,
                        },
                        Skipped,
                        Failed,
                        Cancelled,
                    }

                    let outcome = match provider.as_ref() {
                        BatchProvider::Live => {
                            match svc
                                .search_precision_covers_for_album(
                                    Some(&album.id),
                                    &album.artist,
                                    &album.title,
                                    None,
                                )
                                .await
                            {
                                Ok(candidates) => {
                                    if svc.rematch_cancel.load(Ordering::SeqCst) {
                                        Outcome::Cancelled
                                    } else if candidates.is_empty() {
                                        Outcome::Failed
                                    } else {
                                        let qualifying: Vec<OnlineCoverCandidate> = candidates
                                            .into_iter()
                                            .filter(|c| c.score >= effective_min_score)
                                            .take(5)
                                            .collect();

                                        if qualifying.is_empty() {
                                            Outcome::Skipped
                                        } else {
                                            let mut applied: Option<(String, f32, String)> = None;
                                            let mut rejected_by_quality_guard = false;

                                            for cand in qualifying {
                                                if svc.rematch_cancel.load(Ordering::SeqCst) {
                                                    break;
                                                }
                                                let Ok((bytes, ext)) =
                                                    svc.download_image_bytes(&cand.image_url).await
                                                else {
                                                    continue;
                                                };
                                                let Some((w, h)) = inspect_image_dimensions(&bytes)
                                                else {
                                                    rejected_by_quality_guard = true;
                                                    continue;
                                                };
                                                if !is_acceptable_sleeve_dimensions(
                                                    w,
                                                    h,
                                                    has_existing_cover,
                                                ) {
                                                    rejected_by_quality_guard = true;
                                                    continue;
                                                }
                                                if existing_is_hi_res
                                                    && !is_selected_mode
                                                    && (w < 500 || h < 500)
                                                {
                                                    rejected_by_quality_guard = true;
                                                    continue;
                                                }
                                                if svc.rematch_cancel.load(Ordering::SeqCst) {
                                                    break;
                                                }
                                                if svc
                                                    .apply_cover_bytes_to_local_album(
                                                        &album.id,
                                                        &bytes,
                                                        &ext,
                                                        embed_to_tracks,
                                                        &cand.source,
                                                    )
                                                    .await
                                                    .is_ok()
                                                {
                                                    let adj_score = (cand.score
                                                        + sleeve_squareness_bonus(w, h))
                                                    .clamp(0.0, 1.0);
                                                    applied = Some((
                                                        cand.source,
                                                        adj_score,
                                                        format!("{w}x{h}"),
                                                    ));
                                                    break;
                                                }
                                            }

                                            if let Some((source, score, resolution)) = applied {
                                                Outcome::Updated {
                                                    source,
                                                    score,
                                                    resolution,
                                                }
                                            } else if svc.rematch_cancel.load(Ordering::SeqCst) {
                                                Outcome::Cancelled
                                            } else if rejected_by_quality_guard || has_existing_cover
                                            {
                                                Outcome::Skipped
                                            } else {
                                                Outcome::Failed
                                            }
                                        }
                                    }
                                }
                                Err(_) => Outcome::Failed,
                            }
                        }
                        #[cfg(test)]
                        BatchProvider::Mock(resolver) => {
                            let mock_items = resolver(&album);
                            if mock_items.is_empty() {
                                if svc.rematch_cancel.load(Ordering::SeqCst) {
                                    Outcome::Cancelled
                                } else {
                                    Outcome::Failed
                                }
                            } else {
                                let qualifying: Vec<(OnlineCoverCandidate, Vec<u8>, String)> =
                                    mock_items
                                        .into_iter()
                                        .filter(|(c, _, _)| c.score >= effective_min_score)
                                        .take(5)
                                        .collect();

                                if qualifying.is_empty() {
                                    Outcome::Skipped
                                } else {
                                    let mut applied: Option<(String, f32, String)> = None;
                                    let mut rejected_by_quality_guard = false;

                                    for (cand, bytes, ext) in qualifying {
                                        if ArtworkService::validate_image_bytes(&bytes).is_err() {
                                            continue;
                                        }
                                        let Some((w, h)) = inspect_image_dimensions(&bytes) else {
                                            rejected_by_quality_guard = true;
                                            continue;
                                        };
                                        if !is_acceptable_sleeve_dimensions(
                                            w,
                                            h,
                                            has_existing_cover,
                                        ) {
                                            rejected_by_quality_guard = true;
                                            continue;
                                        }
                                        if existing_is_hi_res
                                            && !is_selected_mode
                                            && (w < 500 || h < 500)
                                        {
                                            rejected_by_quality_guard = true;
                                            continue;
                                        }
                                        if svc
                                            .apply_cover_bytes_to_local_album(
                                                &album.id,
                                                &bytes,
                                                &ext,
                                                embed_to_tracks,
                                                &cand.source,
                                            )
                                            .await
                                            .is_ok()
                                        {
                                            let adj_score =
                                                (cand.score + sleeve_squareness_bonus(w, h))
                                                    .clamp(0.0, 1.0);
                                            applied = Some((
                                                cand.source,
                                                adj_score,
                                                format!("{w}x{h}"),
                                            ));
                                            break;
                                        }
                                    }

                                    if let Some((source, score, resolution)) = applied {
                                        Outcome::Updated {
                                            source,
                                            score,
                                            resolution,
                                        }
                                    } else if rejected_by_quality_guard || has_existing_cover {
                                        Outcome::Skipped
                                    } else {
                                        Outcome::Failed
                                    }
                                }
                            }
                        }
                    };

                    let (ev_source, ev_score, ev_res) = match outcome {
                        Outcome::Cancelled => return,
                        Outcome::Updated {
                            source,
                            score,
                            resolution,
                        } => {
                            updated_c.fetch_add(1, Ordering::SeqCst);
                            let triple =
                                (Some(source), Some(score), Some(resolution));
                            if let Ok(mut guard) = latest_match.lock() {
                                *guard = triple.clone();
                            }
                            triple
                        }
                        Outcome::Skipped => {
                            skipped_c.fetch_add(1, Ordering::SeqCst);
                            latest_match
                                .lock()
                                .map(|g| g.clone())
                                .unwrap_or((None, None, None))
                        }
                        Outcome::Failed => {
                            failed_c.fetch_add(1, Ordering::SeqCst);
                            latest_match
                                .lock()
                                .map(|g| g.clone())
                                .unwrap_or((None, None, None))
                        }
                    };

                    let done = done_c.fetch_add(1, Ordering::SeqCst) + 1;
                    let updated = updated_c.load(Ordering::SeqCst);
                    let skipped = skipped_c.load(Ordering::SeqCst);
                    let failed = failed_c.load(Ordering::SeqCst);
                    let cancelled = svc.rematch_cancel.load(Ordering::SeqCst);

                    svc.emit_cover_rematch_progress(&CoverRematchProgressEvent {
                        running: true,
                        done,
                        total,
                        updated,
                        skipped,
                        failed,
                        current_album_id: album.id,
                        current_album_title: album.title,
                        current_artist: album.artist,
                        matched_source: ev_source,
                        matched_score: ev_score,
                        matched_resolution: ev_res,
                        cancelled,
                    });
                }
            })
            .buffer_unordered(2)
            .collect::<Vec<()>>()
            .await;

        let final_done = done_c.load(Ordering::SeqCst);
        let final_updated = updated_c.load(Ordering::SeqCst);
        let final_skipped = skipped_c.load(Ordering::SeqCst);
        let final_failed = failed_c.load(Ordering::SeqCst);
        let was_cancelled = self.rematch_cancel.load(Ordering::SeqCst);
        let (last_src, last_score, last_res) = latest_match
            .lock()
            .map(|g| g.clone())
            .unwrap_or((None, None, None));

        self.emit_cover_rematch_progress(&CoverRematchProgressEvent {
            running: false,
            done: final_done,
            total,
            updated: final_updated,
            skipped: final_skipped,
            failed: final_failed,
            current_album_id: String::new(),
            current_album_title: String::new(),
            current_artist: String::new(),
            matched_source: last_src,
            matched_score: last_score,
            matched_resolution: last_res,
            cancelled: was_cancelled,
        });

        Ok(BatchCoverRematchSummary {
            checked_count: final_done,
            updated_count: final_updated,
            skipped_count: final_skipped,
            failed_count: final_failed,
            cancelled: was_cancelled,
        })
    }

    pub(crate) fn emit_cover_rematch_progress(&self, payload: &CoverRematchProgressEvent) {
        if let Ok(guard) = self.app_handle.lock() {
            if let Some(ref handle) = *guard {
                let _ = handle.emit(LIBRARY_COVER_REMATCH_PROGRESS_EVENT, payload);
            }
        }
    }
}

fn merge_forensic_candidate(
    by_url: &mut HashMap<String, OnlineCoverCandidate>,
    forensics: &AlbumForensics,
    mut cand: OnlineCoverCandidate,
    pre_scored: bool,
) {
    if cand.image_url.trim().is_empty() {
        return;
    }
    if !pre_scored || cand.score <= 0.0 {
        let s_primary = score_cover_candidate(
            &forensics.primary_artist,
            &forensics.clean_album_title,
            &cand.artist,
            &cand.title,
            cand.width,
            &cand.source,
        );
        let s_full = if !forensics.full_artist.is_empty()
            && forensics.full_artist != forensics.primary_artist
        {
            score_cover_candidate(
                &forensics.full_artist,
                &forensics.clean_album_title,
                &cand.artist,
                &cand.title,
                cand.width,
                &cand.source,
            )
        } else {
            0.0
        };
        cand.score = cand.score.max(s_primary).max(s_full);
    }

    let url_key = cand.image_url.trim().to_ascii_lowercase();
    match by_url.get(&url_key) {
        Some(existing) if existing.score >= cand.score => {}
        _ => {
            by_url.insert(url_key, cand);
        }
    }
}

fn album_has_cover_on_disk(album: &LocalAlbum) -> bool {
    album
        .cover_path
        .as_deref()
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(|p| Path::new(p).is_file())
        .unwrap_or(false)
}

fn inspect_existing_album_cover(album: &LocalAlbum) -> (bool, Option<(u32, u32)>) {
    let Some(path_str) = album
        .cover_path
        .as_deref()
        .map(str::trim)
        .filter(|p| !p.is_empty())
    else {
        return (false, None);
    };
    let path = PathBuf::from(path_str);
    if !path.is_file() {
        return (false, None);
    }
    let dims = fs::read(&path)
        .ok()
        .and_then(|bytes| inspect_image_dimensions(&bytes));
    (true, dims)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Database;
    use tempfile::TempDir;

    fn build_png_with_dims(width: u32, height: u32, total_len: usize) -> Vec<u8> {
        let mut buf = Vec::with_capacity(total_len.max(1024));
        buf.extend_from_slice(&[0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A]);
        buf.extend_from_slice(&13u32.to_be_bytes());
        buf.extend_from_slice(b"IHDR");
        buf.extend_from_slice(&width.to_be_bytes());
        buf.extend_from_slice(&height.to_be_bytes());
        buf.extend_from_slice(&[8, 6, 0, 0, 0]);
        buf.resize(total_len.max(1024), 0x42);
        buf
    }

    fn build_jpeg_sof0_with_dims(width: u16, height: u16, total_len: usize) -> Vec<u8> {
        let mut buf = Vec::with_capacity(total_len.max(1024));
        // SOI
        buf.extend_from_slice(&[0xFF, 0xD8]);
        // APP0 JFIF segment (length = 16)
        buf.extend_from_slice(&[0xFF, 0xE0, 0x00, 0x10]);
        buf.extend_from_slice(&[b'J', b'F', b'I', b'F', 0, 1, 1, 0, 0, 1, 0, 1, 0, 0]);
        // Repeated 0xFF padding before SOF0 marker
        buf.extend_from_slice(&[0xFF, 0xFF, 0xC0]);
        // SOF0 segment length = 17, precision = 8, height BE, width BE
        buf.extend_from_slice(&17u16.to_be_bytes());
        buf.push(8);
        buf.extend_from_slice(&height.to_be_bytes());
        buf.extend_from_slice(&width.to_be_bytes());
        buf.extend_from_slice(&[3, 1, 0x22, 0, 2, 0x11, 1, 3, 0x11, 1]);
        buf.resize(total_len.max(1024), 0x7A);
        buf
    }

    fn build_webp_vp8x_with_dims(width: u32, height: u32, total_len: usize) -> Vec<u8> {
        let mut buf = Vec::with_capacity(total_len.max(1024));
        buf.extend_from_slice(b"RIFF");
        buf.extend_from_slice(&2048u32.to_le_bytes());
        buf.extend_from_slice(b"WEBP");
        buf.extend_from_slice(b"VP8X");
        buf.extend_from_slice(&10u32.to_le_bytes());
        buf.extend_from_slice(&[0x10, 0x00, 0x00, 0x00]); // flags + reserved (20..24)
        let w1 = width.saturating_sub(1);
        let h1 = height.saturating_sub(1);
        buf.extend_from_slice(&[
            (w1 & 0xFF) as u8,
            ((w1 >> 8) & 0xFF) as u8,
            ((w1 >> 16) & 0xFF) as u8,
        ]);
        buf.extend_from_slice(&[
            (h1 & 0xFF) as u8,
            ((h1 >> 8) & 0xFF) as u8,
            ((h1 >> 16) & 0xFF) as u8,
        ]);
        buf.resize(total_len.max(1024), 0x55);
        buf
    }

    fn sample_track(id: &str, album_id: &str, no: u32, title: &str, artist: &str) -> LocalTrack {
        LocalTrack {
            id: id.to_string(),
            album_id: album_id.to_string(),
            disc_no: 1,
            track_no: no,
            title: title.to_string(),
            artist: artist.to_string(),
            file_path: format!(r"E:\Music\{id}.flac"),
            cue_path: None,
            start_secs: 0.0,
            end_secs: None,
            duration_secs: 240.0,
            format: "FLAC".to_string(),
            sample_rate: 96_000,
            bit_depth: 24,
            channels: 2,
            bitrate_kbps: 2800,
            is_favorite: false,
            cover_path: None,
            ..Default::default()
        }
    }

    #[test]
    fn inspect_image_dimensions_parses_png_jpeg_sof0_webp_vp8x_and_filters_banners() {
        let png_1200 = build_png_with_dims(1200, 1200, 2048);
        assert_eq!(inspect_image_dimensions(&png_1200), Some((1200, 1200)));

        let jpg_1000 = build_jpeg_sof0_with_dims(1000, 1000, 2048);
        assert_eq!(inspect_image_dimensions(&jpg_1000), Some((1000, 1000)));

        let webp_800 = build_webp_vp8x_with_dims(800, 800, 2048);
        assert_eq!(inspect_image_dimensions(&webp_800), Some((800, 800)));

        // VP8L lossless WebP check
        let mut vp8l = Vec::new();
        vp8l.extend_from_slice(b"RIFF");
        vp8l.extend_from_slice(&1024u32.to_le_bytes());
        vp8l.extend_from_slice(b"WEBP");
        vp8l.extend_from_slice(b"VP8L");
        vp8l.extend_from_slice(&16u32.to_le_bytes());
        vp8l.push(0x2F);
        let packed_600: u32 = (600 - 1) | ((600 - 1) << 14);
        vp8l.extend_from_slice(&packed_600.to_le_bytes());
        vp8l.resize(1024, 0);
        assert_eq!(inspect_image_dimensions(&vp8l), Some((600, 600)));

        // VP8 lossy keyframe WebP check
        let mut vp8 = Vec::new();
        vp8.extend_from_slice(b"RIFF");
        vp8.extend_from_slice(&1024u32.to_le_bytes());
        vp8.extend_from_slice(b"WEBP");
        vp8.extend_from_slice(b"VP8 ");
        vp8.extend_from_slice(&20u32.to_le_bytes());
        vp8.extend_from_slice(&[0x10, 0x00, 0x00]); // 3-byte keyframe tag
        vp8.extend_from_slice(&[0x9D, 0x01, 0x2A]); // VP8 start code
        vp8.extend_from_slice(&500u16.to_le_bytes());
        vp8.extend_from_slice(&500u16.to_le_bytes());
        vp8.resize(1024, 0);
        assert_eq!(inspect_image_dimensions(&vp8), Some((500, 500)));

        // Aspect-ratio & minimum resolution sleeve filter
        assert!(is_acceptable_sleeve_dimensions(1200, 1200, true));
        assert!(sleeve_squareness_bonus(1200, 1200) > 0.0);
        assert!(
            !is_acceptable_sleeve_dimensions(1920, 1080, true),
            "16:9 wide banner must be rejected"
        );
        assert!(
            !is_acceptable_sleeve_dimensions(1920, 1080, false),
            "16:9 wide banner must be rejected even for missing covers"
        );
        assert!(
            !is_acceptable_sleeve_dimensions(200, 200, false),
            "Tiny <240px thumbnail must be rejected"
        );
    }

    #[test]
    fn album_forensics_recovers_disc_subfolder_catalog_no_and_splits_classical_credits() {
        let album = LocalAlbum {
            id: "alb_alan_cd1".to_string(),
            title: "CD1".to_string(),
            artist: "Unknown Artist".to_string(),
            format_badge: "FLAC 24bit/96kHz".to_string(),
            sample_rate: 96_000,
            bit_depth: 24,
            cover_path: None,
            cover_updated_at: 0,
            folder_path: "/Library/HiRes/谭咏麟 - 倾听好时光 [UICZ-8215]/CD1".to_string(),
            track_count: 3,
            total_duration_secs: 720.0,
            is_favorite: false,
            added_at: 1_700_000_000,
            ..Default::default()
        };
        let tracks = vec![
            sample_track("t1", "alb_alan_cd1", 1, "Track 01", "Unknown Artist"),
            sample_track("t2", "alb_alan_cd1", 2, "02 - 讲不出再见", "谭咏麟"),
            sample_track("t3", "alb_alan_cd1", 3, "一生中最爱", "谭咏麟"),
        ];

        let forensics = AlbumForensics::analyze(&album, &tracks);
        assert!(forensics.recovered_from_parent);
        assert_eq!(forensics.primary_artist, "谭咏麟");
        assert_eq!(forensics.clean_album_title, "倾听好时光");
        assert_eq!(forensics.catalog_no.as_deref(), Some("UICZ-8215"));
        assert_eq!(
            forensics.rep_track_titles,
            vec!["讲不出再见".to_string(), "一生中最爱".to_string()]
        );

        // Early Sony CD catalog number + fullwidth ASCII normalization
        assert_eq!(
            extract_catalog_number("山口百恵 - 百恵神話 ［３０ＤＨ－４２７］"),
            Some("30DH-427".to_string())
        );
        assert_eq!(extract_catalog_number("[DSD-128] [24BIT-192]"), None);

        // Classical multi-artist credit splitting
        let (p1, f1) = split_primary_artist("Steven Isserlis, Connie Shih");
        assert_eq!(p1, "Steven Isserlis");
        assert_eq!(f1, "Steven Isserlis, Connie Shih");

        let (p2, f2) = split_primary_artist("Janoska Ensemble; Julius Darvas");
        assert_eq!(p2, "Janoska Ensemble");
        assert_eq!(f2, "Janoska Ensemble; Julius Darvas");

        // Band name with internal comma must not break
        let (p3, _) = split_primary_artist("Earth, Wind & Fire");
        assert_eq!(p3, "Earth, Wind & Fire");

        // Multibyte CJK & fullwidth bracket catalog stripping never panics on char boundaries
        assert_eq!(
            strip_catalog_token("山口百恵 - 百恵神話 【30dh-427】 （30DH-427）", "30DH-427"),
            "山口百恵 - 百恵神話"
        );
        assert_eq!(
            strip_catalog_token("音乐库测试专辑", ""),
            "音乐库测试专辑"
        );
    }

    #[test]
    fn qqmusic_response_parser_extracts_800x800_and_300x300_urls() {
        let payload = serde_json::json!({
            "req_0": {
                "data": {
                    "body": {
                        "album": {
                            "list": [
                                {
                                    "albumMID": "002fRO0N4FftzY",
                                    "albumName": "<em>倾听好时光</em>",
                                    "singer_list": [{ "name": "谭咏麟" }]
                                }
                            ]
                        }
                    }
                }
            }
        });
        let hits = parse_qqmusic_album_response(&payload);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].source, "qqmusic");
        assert_eq!(hits[0].title, "倾听好时光");
        assert_eq!(hits[0].artist, "谭咏麟");
        assert_eq!(
            hits[0].image_url,
            "https://y.gtimg.cn/music/photo_new/T002R800x800M000002fRO0N4FftzY.jpg"
        );
        assert_eq!(
            hits[0].preview_url,
            "https://y.gtimg.cn/music/photo_new/T002R300x300M000002fRO0N4FftzY.jpg"
        );
    }

    #[tokio::test]
    async fn batch_rematch_covers_enforces_thresholds_hires_protection_and_cancellation() {
        let tmp = TempDir::new().unwrap();
        let db = Database::new_in_memory().unwrap();

        // Album 1: Already has a 1200x1200 cover -> must NOT be downgraded to 400x400 in all_overwrite
        let dir1 = tmp.path().join("alb1");
        fs::create_dir_all(&dir1).unwrap();
        let existing_1200_path = dir1.join("cover.png");
        let existing_1200_bytes = build_png_with_dims(1200, 1200, 2048);
        fs::write(&existing_1200_path, &existing_1200_bytes).unwrap();

        let alb1 = LocalAlbum {
            id: "alb_1".to_string(),
            title: "Masterpiece One".to_string(),
            artist: "Artist One".to_string(),
            format_badge: "FLAC".to_string(),
            sample_rate: 96_000,
            bit_depth: 24,
            cover_path: Some(existing_1200_path.to_string_lossy().into_owned()),
            cover_updated_at: 100,
            folder_path: dir1.to_string_lossy().into_owned(),
            track_count: 1,
            total_duration_secs: 200.0,
            is_favorite: false,
            added_at: 300,
            ..Default::default()
        };

        // Album 2: Missing cover -> high-score 1000x1000 JPEG updates cleanly
        let dir2 = tmp.path().join("alb2");
        fs::create_dir_all(&dir2).unwrap();
        let alb2 = LocalAlbum {
            id: "alb_2".to_string(),
            title: "Masterpiece Two".to_string(),
            artist: "Artist Two".to_string(),
            format_badge: "FLAC".to_string(),
            sample_rate: 96_000,
            bit_depth: 24,
            cover_path: None,
            cover_updated_at: 0,
            folder_path: dir2.to_string_lossy().into_owned(),
            track_count: 1,
            total_duration_secs: 200.0,
            is_favorite: false,
            added_at: 200,
            ..Default::default()
        };

        // Album 3: Missing cover -> low-confidence candidate (0.50 < 0.76 strict threshold) is skipped
        let dir3 = tmp.path().join("alb3");
        fs::create_dir_all(&dir3).unwrap();
        let alb3 = LocalAlbum {
            id: "alb_3".to_string(),
            title: "Masterpiece Three".to_string(),
            artist: "Artist Three".to_string(),
            format_badge: "FLAC".to_string(),
            sample_rate: 96_000,
            bit_depth: 24,
            cover_path: None,
            cover_updated_at: 0,
            folder_path: dir3.to_string_lossy().into_owned(),
            track_count: 1,
            total_duration_secs: 200.0,
            is_favorite: false,
            added_at: 100,
            ..Default::default()
        };

        db.upsert_local_album(&alb1).unwrap();
        db.upsert_local_album(&alb2).unwrap();
        db.upsert_local_album(&alb3).unwrap();

        let svc = ArtworkService::new(db.clone()).unwrap();

        // 1) Test threshold + >=1000x1000 downgrade protection in `all_overwrite` with min_score = 0.76
        let resolver: MockBatchResolver = Arc::new(|album: &LocalAlbum| match album.id.as_str() {
            "alb_1" => vec![(
                OnlineCoverCandidate {
                    id: "qq:1".to_string(),
                    source: "qqmusic".to_string(),
                    title: album.title.clone(),
                    artist: album.artist.clone(),
                    image_url: "https://y.gtimg.cn/1.jpg".to_string(),
                    preview_url: "https://y.gtimg.cn/1s.jpg".to_string(),
                    width: 400,
                    height: 400,
                    score: 0.92,
                },
                build_png_with_dims(400, 400, 1500),
                "png".to_string(),
            )],
            "alb_2" => vec![(
                OnlineCoverCandidate {
                    id: "it:2".to_string(),
                    source: "itunes".to_string(),
                    title: album.title.clone(),
                    artist: album.artist.clone(),
                    image_url: "https://is1-ssl.mzstatic.com/2.jpg".to_string(),
                    preview_url: "https://is1-ssl.mzstatic.com/2s.jpg".to_string(),
                    width: 1000,
                    height: 1000,
                    score: 0.94,
                },
                build_jpeg_sof0_with_dims(1000, 1000, 2048),
                "jpg".to_string(),
            )],
            "alb_3" => vec![(
                OnlineCoverCandidate {
                    id: "dz:3".to_string(),
                    source: "deezer".to_string(),
                    title: "Wrong Match".to_string(),
                    artist: "Other".to_string(),
                    image_url: "https://cdn-images.dzcdn.net/3.jpg".to_string(),
                    preview_url: "https://cdn-images.dzcdn.net/3s.jpg".to_string(),
                    width: 1000,
                    height: 1000,
                    score: 0.50,
                },
                build_jpeg_sof0_with_dims(1000, 1000, 2048),
                "jpg".to_string(),
            )],
            _ => Vec::new(),
        });

        let summary = svc
            .batch_rematch_covers_inner(
                BatchCoverRematchRequest {
                    mode: "all_overwrite".to_string(),
                    album_ids: None,
                    embed_to_tracks: false,
                    min_score: Some(0.76),
                },
                BatchProvider::Mock(resolver),
            )
            .await
            .unwrap();

        assert_eq!(summary.checked_count, 3);
        assert_eq!(summary.updated_count, 1);
        assert_eq!(summary.skipped_count, 2);
        assert_eq!(summary.failed_count, 0);
        assert!(!summary.cancelled);

        // Existing 1200x1200 cover on alb_1 must remain completely untouched
        assert_eq!(fs::read(&existing_1200_path).unwrap(), existing_1200_bytes);
        // alb_2 must now have cover.jpg written on disk
        assert!(dir2.join("cover.jpg").is_file());
        // alb_3 must remain None
        assert!(db.get_local_album("alb_3").unwrap().unwrap().cover_path.is_none());

        // 2) Test mid-batch cancellation via `cancel_cover_rematch()`
        for i in 4..=8 {
            let d = tmp.path().join(format!("alb{i}"));
            fs::create_dir_all(&d).unwrap();
            db.upsert_local_album(&LocalAlbum {
                id: format!("alb_{i}"),
                title: format!("Album {i}"),
                artist: "Artist".to_string(),
                format_badge: "FLAC".to_string(),
                sample_rate: 44_100,
                bit_depth: 16,
                cover_path: None,
                cover_updated_at: 0,
                folder_path: d.to_string_lossy().into_owned(),
                track_count: 1,
                total_duration_secs: 180.0,
                is_favorite: false,
                added_at: i as i64,
                ..Default::default()
            })
            .unwrap();
        }

        let svc_for_cancel = svc.clone();
        let cancel_resolver: MockBatchResolver = Arc::new(move |album: &LocalAlbum| {
            let active = svc_for_cancel.cancel_cover_rematch();
            assert!(active, "cancel_cover_rematch must report active running batch");
            vec![(
                OnlineCoverCandidate {
                    id: format!("it:{}", album.id),
                    source: "itunes".to_string(),
                    title: album.title.clone(),
                    artist: album.artist.clone(),
                    image_url: "https://is1-ssl.mzstatic.com/c.jpg".to_string(),
                    preview_url: "https://is1-ssl.mzstatic.com/cs.jpg".to_string(),
                    width: 1200,
                    height: 1200,
                    score: 0.96,
                },
                build_png_with_dims(1200, 1200, 1500),
                "png".to_string(),
            )]
        });

        let cancel_summary = svc
            .batch_rematch_covers_inner(
                BatchCoverRematchRequest {
                    mode: "missing_only".to_string(),
                    album_ids: None,
                    embed_to_tracks: false,
                    min_score: None,
                },
                BatchProvider::Mock(cancel_resolver),
            )
            .await
            .unwrap();

        assert!(cancel_summary.cancelled);
        assert!(
            cancel_summary.checked_count <= 2,
            "Batch with buffer_unordered(2) must stop promptly after cancel, checked {}",
            cancel_summary.checked_count
        );
    }
}
