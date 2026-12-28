use std::borrow::Cow;
use std::cmp::Ordering;
use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{Cursor, Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

use chrono::Utc;
use encoding_rs::{GB18030, SHIFT_JIS, UTF_16BE, UTF_16LE};
use lofty::config::ParseOptions;
use lofty::file::{FileType, TaggedFileExt};
use lofty::picture::PictureType;
use lofty::probe::Probe;
use lofty::tag::{ItemKey, Tag, TagType};
use md5::{Digest, Md5};
use serde::{Deserialize, Serialize};
use walkdir::WalkDir;

use crate::db::Database;
use crate::error::{AppError, AppResult};

const MIN_BOOKLET_IMAGE_BYTES: u64 = 5 * 1024;
const MIN_BOOKLET_PDF_BYTES: u64 = 512;
const MAX_LRC_FILE_BYTES: u64 = 2 * 1024 * 1024;
const MAX_RIP_LOG_FILE_BYTES: u64 = 2 * 1024 * 1024;
const MAX_DSF_ID3_BYTES: u64 = 32 * 1024 * 1024;
const MAX_EMBEDDED_BOOKLET_IMAGE_BYTES: usize = 20 * 1024 * 1024;
const MAX_EMBEDDED_BOOKLET_IMAGES: usize = 24;
const APPLEDOUBLE_MAGIC: [u8; 4] = [0x00, 0x05, 0x16, 0x07];
const PDF_MAGIC: [u8; 5] = *b"%PDF-";
const LRCLIB_BASE_URL: &str = "https://lrclib.net";
const LRCLIB_TIMEOUT_SECS: u64 = 4;
const LRCLIB_POOL_MAX_IDLE_PER_HOST: usize = 4;
const LRCLIB_POOL_IDLE_TIMEOUT_SECS: u64 = 30;
const MAX_LRCLIB_JSON_BYTES: usize = 2 * 1024 * 1024;
const LRCLIB_USER_AGENT: &str = "HiResDesk/9.0.0";
const LRCLIB_DURATION_TOLERANCE_SECS: f64 = 4.0;
pub const LYRICS_CACHE_MISS_TTL_SECS: i64 = 7 * 24 * 60 * 60;

const BOOKLET_SUBDIR_NAMES: &[&str] = &[
    "scans", "scan", "booklet", "artwork", "covers", "cover", "images", "art",
];

const BOOKLET_IMAGE_EXTENSIONS: &[&str] = &["jpg", "jpeg", "png", "webp"];

const LRC_METADATA_KEYS: &[&str] = &[
    "ti", "ar", "al", "au", "by", "re", "ve", "offset", "length", "la", "lr", "tool", "id",
    "hash", "sign", "qq", "total", "composer", "lyricist",
];

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LyricLine {
    pub time_secs: f64,
    pub text: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LyricLineWire {
    #[serde(default, alias = "time_secs", alias = "time")]
    time_secs: Option<f64>,
    #[serde(default, alias = "time_ms")]
    time_ms: Option<f64>,
    #[serde(default)]
    text: String,
}

impl<'de> Deserialize<'de> for LyricLine {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let wire = LyricLineWire::deserialize(deserializer)?;
        let time_secs = wire
            .time_secs
            .filter(|v| v.is_finite())
            .or_else(|| wire.time_ms.filter(|v| v.is_finite()).map(|ms| ms / 1000.0))
            .map(|v| v.max(0.0))
            .unwrap_or(0.0);
        Ok(Self {
            time_secs,
            text: wire.text,
        })
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BookletImageItem {
    pub path: String,
    pub file_name: String,
    pub size_bytes: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BookletPdfItem {
    pub path: String,
    pub file_name: String,
    pub size_bytes: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RipLogItem {
    #[serde(default)]
    pub path: String,
    #[serde(default)]
    pub file_name: String,
    #[serde(default)]
    pub size_bytes: u64,
    #[serde(default)]
    pub encoding: String,
    #[serde(default)]
    pub tool_hint: String,
    #[serde(default)]
    pub ripper: String,
    #[serde(default)]
    pub summary_badge: String,
    #[serde(default)]
    pub content: String,
}

impl RipLogItem {
    /// Synchronize `tool_hint` (Desktop) and `ripper` (Android) so cross-device
    /// JSON consumers always see both populated when either is non-empty.
    pub fn sync_tool_fields(&mut self) {
        if self.tool_hint.trim().is_empty() && !self.ripper.trim().is_empty() {
            self.tool_hint = self.ripper.trim().to_string();
        } else if self.ripper.trim().is_empty() && !self.tool_hint.trim().is_empty() {
            self.ripper = self.tool_hint.trim().to_string();
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AlbumBookletAssets {
    pub booklet_images: Vec<BookletImageItem>,
    pub booklet_pdfs: Vec<BookletPdfItem>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TrackMediaAssets {
    pub track_id: String,
    pub synced_lyrics: Vec<LyricLine>,
    pub plain_lyrics: Option<String>,
    pub lyric_source: Option<String>, // "lrcFile" | "embedded" | "onlineCache"
    pub booklet_images: Vec<BookletImageItem>,
    #[serde(default)]
    pub booklet_pdfs: Vec<BookletPdfItem>,
    #[serde(default)]
    pub lyric_offset_ms: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct LrclibRecord {
    #[serde(default)]
    pub id: Option<u64>,
    #[serde(default, alias = "name")]
    pub track_name: Option<String>,
    #[serde(default)]
    pub artist_name: Option<String>,
    #[serde(default)]
    pub album_name: Option<String>,
    #[serde(default)]
    pub duration: Option<f64>,
    #[serde(default)]
    pub instrumental: Option<bool>,
    #[serde(default)]
    pub plain_lyrics: Option<String>,
    #[serde(default)]
    pub synced_lyrics: Option<String>,
}

/// Automatically detect and decode raw text bytes (e.g. `.lrc` files) into a UTF-8 `String`.
///
/// Detection order:
/// 1. UTF-8 BOM (`EF BB BF`)
/// 2. UTF-16 LE BOM (`FF FE`)
/// 3. UTF-16 BE BOM (`FE FF`)
/// 4. Strict valid UTF-8
/// 5. GB18030 vs Shift-JIS heuristic via `encoding_rs` (preferring whichever decodes without
///    replacement errors, or Shift-JIS when full-width Japanese Kana clearly dominates).
pub fn decode_text_bytes_auto(bytes: &[u8]) -> String {
    if bytes.is_empty() {
        return String::new();
    }
    if let Some(stripped) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        return String::from_utf8_lossy(stripped).into_owned();
    }
    if let Some(stripped) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        let (decoded, _, _) = UTF_16LE.decode(stripped);
        return decoded.into_owned();
    }
    if let Some(stripped) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        let (decoded, _, _) = UTF_16BE.decode(stripped);
        return decoded.into_owned();
    }
    if let Ok(utf8) = std::str::from_utf8(bytes) {
        return utf8.to_string();
    }

    let (gb_text, _, gb_had_errors) = GB18030.decode(bytes);
    let (sjis_text, _, sjis_had_errors) = SHIFT_JIS.decode(bytes);

    if gb_had_errors && !sjis_had_errors {
        return sjis_text.into_owned();
    }
    if !gb_had_errors && sjis_had_errors {
        return gb_text.into_owned();
    }

    // Count only full-width Hiragana/Katakana so GB2312 Chinese bytes (which overlap
    // Shift-JIS half-width Katakana 0xA1..0xDF) never trigger false Japanese detection.
    let sjis_kana = count_fullwidth_kana(&sjis_text);
    let gb_kana = count_fullwidth_kana(&gb_text);
    if !sjis_had_errors && sjis_kana >= 2 && sjis_kana > gb_kana * 2 {
        return sjis_text.into_owned();
    }

    gb_text.into_owned()
}

fn count_fullwidth_kana(s: &str) -> usize {
    s.chars()
        .filter(|&c| {
            ('\u{3040}'..='\u{309F}').contains(&c) || ('\u{30A0}'..='\u{30FF}').contains(&c)
        })
        .count()
}

/// Parse synchronized LRC text (or fallback plain lyrics) into `(synced_lyrics, plain_lyrics)`.
///
/// - Parses `[offset:+/-ms]` metadata tag (standard LRC sign: positive shifts lyrics earlier).
/// - Supports multiple timestamps per line (`[00:12.34][01:45.67]Lyric text`), `[mm:ss.xxx]`,
///   `[mm:ss:xx]`, `[mm:ss]`, and `[hh:mm:ss.xx]` formats.
/// - Skips LRC metadata header lines (`[ti:]`, `[ar:]`, `[al:]`, `[by:]`, etc.).
/// - Strips enhanced LRC inline word timestamps (`<mm:ss.xx>`) while preserving normal text.
/// - Sorts `synced_lyrics` stably by ascending `time_secs`.
/// - If no timestamps exist but non-empty lines exist, returns `(Vec::new(), Some(trimmed_plain))`.
pub fn parse_lrc_text(raw: &str) -> (Vec<LyricLine>, Option<String>) {
    let cleaned_raw = raw.strip_prefix('\u{FEFF}').unwrap_or(raw);
    let mut offset_ms: i64 = 0;
    let mut raw_entries: Vec<(f64, String)> = Vec::new();
    let mut plain_lines: Vec<&str> = Vec::new();

    for raw_line in cleaned_raw.lines() {
        let line_no_cr = raw_line.trim_end_matches('\r');
        let trimmed = line_no_cr.trim();

        if trimmed.is_empty() {
            plain_lines.push("");
            continue;
        }

        let mut cursor = trimmed;
        let mut line_timestamps: Vec<f64> = Vec::new();
        let mut saw_metadata_tag = false;

        while let Some(after_open) = cursor.strip_prefix('[') {
            let Some(close_idx) = after_open.find(']') else {
                break;
            };
            let inside = &after_open[..close_idx];

            if let Some(secs) = parse_lrc_timestamp_body(inside) {
                line_timestamps.push(secs);
                cursor = after_open[close_idx + 1..].trim_start();
            } else if let Some((key, val)) = parse_lrc_metadata_body(inside) {
                if key.eq_ignore_ascii_case("offset") {
                    let numeric = val
                        .strip_suffix("ms")
                        .or_else(|| val.strip_suffix("MS"))
                        .unwrap_or(val)
                        .trim();
                    if let Ok(parsed_offset) = numeric.parse::<i64>() {
                        offset_ms = parsed_offset;
                    }
                }
                saw_metadata_tag = true;
                cursor = after_open[close_idx + 1..].trim_start();
            } else {
                break;
            }
        }

        if !line_timestamps.is_empty() {
            let text = strip_inline_karaoke_tags(cursor).trim().to_string();
            if !text.is_empty() {
                for ts in line_timestamps {
                    raw_entries.push((ts, text.clone()));
                }
            }
            continue;
        }

        if saw_metadata_tag && cursor.is_empty() {
            continue;
        }

        plain_lines.push(line_no_cr.trim_end());
    }

    if !raw_entries.is_empty() {
        let offset_secs = (offset_ms as f64) / 1000.0;
        let mut synced: Vec<LyricLine> = raw_entries
            .into_iter()
            .map(|(ts, text)| {
                let adjusted = (ts - offset_secs).max(0.0);
                let rounded = (adjusted * 1000.0).round() / 1000.0;
                LyricLine {
                    time_secs: rounded,
                    text,
                }
            })
            .collect();

        synced.sort_by(|a, b| a.time_secs.total_cmp(&b.time_secs));
        return (synced, None);
    }

    let Some(start_idx) = plain_lines.iter().position(|line| !line.trim().is_empty()) else {
        return (Vec::new(), None);
    };
    let end_idx = plain_lines
        .iter()
        .rposition(|line| !line.trim().is_empty())
        .unwrap_or(start_idx);

    let trimmed_plain = plain_lines[start_idx..=end_idx].join("\n").trim().to_string();
    if trimmed_plain.is_empty() {
        (Vec::new(), None)
    } else {
        (Vec::new(), Some(trimmed_plain))
    }
}

fn parse_lrc_metadata_body(inside: &str) -> Option<(&str, &str)> {
    let (raw_key, raw_val) = inside.split_once(':')?;
    let key = raw_key.trim();
    let val = raw_val.trim();
    if LRC_METADATA_KEYS
        .iter()
        .any(|cand| cand.eq_ignore_ascii_case(key))
    {
        Some((key, val))
    } else {
        None
    }
}

/// Parse the inner body of an LRC timestamp bracket (without surrounding `[` `]` or `<` `>`).
/// Supports `mm:ss.xx`, `mm:ss.xxx`, `mm:ss:xx`, `mm:ss:xxx`, `mm:ss`, and `hh:mm:ss.xx`.
fn parse_lrc_timestamp_body(body: &str) -> Option<f64> {
    let trimmed = body.trim();
    if trimmed.is_empty() {
        return None;
    }

    let decimal_sep = trimmed.find(['.', ',']);
    if let Some(sep_idx) = decimal_sep {
        let main_part = &trimmed[..sep_idx];
        let frac_part = &trimmed[sep_idx + 1..];

        if frac_part.is_empty()
            || frac_part.len() > 6
            || !frac_part.bytes().all(|b| b.is_ascii_digit())
        {
            return None;
        }
        let frac_num: u64 = frac_part.parse().ok()?;
        let frac_secs = (frac_num as f64) / 10_f64.powi(frac_part.len() as i32);

        let whole_secs = parse_hms_colon_part(main_part)?;
        return Some((whole_secs as f64) + frac_secs);
    }

    let parts: Vec<&str> = trimmed.split(':').collect();
    match parts.as_slice() {
        [mm_str, ss_str] => {
            let mm = parse_ascii_u64(mm_str)?;
            let ss = parse_ascii_u64(ss_str)?;
            if ss >= 60 {
                return None;
            }
            Some((mm * 60 + ss) as f64)
        }
        [mm_str, ss_str, frac_str] => {
            let mm = parse_ascii_u64(mm_str)?;
            let ss = parse_ascii_u64(ss_str)?;
            if ss >= 60 || frac_str.is_empty() || frac_str.len() > 6 {
                return None;
            }
            let frac_num = parse_ascii_u64(frac_str)?;
            let frac_secs = (frac_num as f64) / 10_f64.powi(frac_str.len() as i32);
            Some(((mm * 60 + ss) as f64) + frac_secs)
        }
        _ => None,
    }
}

fn parse_hms_colon_part(main_part: &str) -> Option<u64> {
    let parts: Vec<&str> = main_part.split(':').collect();
    match parts.as_slice() {
        [mm_str, ss_str] => {
            let mm = parse_ascii_u64(mm_str)?;
            let ss = parse_ascii_u64(ss_str)?;
            if ss >= 60 {
                return None;
            }
            mm.checked_mul(60)?.checked_add(ss)
        }
        [hh_str, mm_str, ss_str] => {
            let hh = parse_ascii_u64(hh_str)?;
            let mm = parse_ascii_u64(mm_str)?;
            let ss = parse_ascii_u64(ss_str)?;
            if mm >= 60 || ss >= 60 {
                return None;
            }
            hh.checked_mul(3600)?
                .checked_add(mm.checked_mul(60)?)?
                .checked_add(ss)
        }
        _ => None,
    }
}

fn parse_ascii_u64(s: &str) -> Option<u64> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse::<u64>().ok()
}

fn strip_inline_karaoke_tags(input: &str) -> String {
    if !input.contains('<') {
        return input.to_string();
    }
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(open_idx) = rest.find('<') {
        out.push_str(&rest[..open_idx]);
        let after_open = &rest[open_idx + 1..];
        if let Some(close_idx) = after_open.find('>') {
            let candidate = &after_open[..close_idx];
            if parse_lrc_timestamp_body(candidate).is_some() {
                rest = &after_open[close_idx + 1..];
                continue;
            }
        }
        out.push('<');
        rest = after_open;
    }
    out.push_str(rest);
    out
}

/// Scan `album_folder` and its artwork subfolders (`scans`, `scan`, `booklet`, `artwork`,
/// `covers`, `cover`, `images`, `art`, depth <= 2) for high-res gallery images.
///
/// Filters out `._*` AppleDouble / OS junk files and images smaller than 5 KiB, matches
/// `.jpg`/`.jpeg`/`.png`/`.webp`, deduplicates normalized paths, and sorts naturally by
/// relative path and filename.
pub fn scan_booklet_images(album_folder: &Path) -> Vec<BookletImageItem> {
    if !album_folder.is_dir() {
        return Vec::new();
    }

    let Ok(read_dir) = fs::read_dir(album_folder) else {
        return Vec::new();
    };

    let mut seen_keys: HashSet<String> = HashSet::new();
    let mut collected: Vec<(String, BookletImageItem)> = Vec::new();
    let mut artwork_subdirs: Vec<PathBuf> = Vec::new();

    for entry in read_dir.flatten() {
        let path = entry.path();
        let Ok(file_type) = entry.file_type() else {
            continue;
        };

        if file_type.is_file() {
            maybe_collect_booklet_image(album_folder, &path, &mut seen_keys, &mut collected);
        } else if file_type.is_dir() {
            if let Some(dir_name) = path.file_name().and_then(|n| n.to_str()) {
                if !is_junk_directory_name(dir_name) && is_booklet_subdir_name(dir_name) {
                    artwork_subdirs.push(path);
                }
            }
        }
    }

    for subdir in artwork_subdirs {
        let walker = WalkDir::new(&subdir)
            .min_depth(1)
            .max_depth(2)
            .follow_links(false)
            .into_iter()
            .filter_entry(|entry| {
                if entry.depth() == 0 || !entry.file_type().is_dir() {
                    return true;
                }
                !entry
                    .file_name()
                    .to_str()
                    .map(is_junk_directory_name)
                    .unwrap_or(false)
            });

        for entry in walker.flatten() {
            if entry.file_type().is_file() {
                maybe_collect_booklet_image(
                    album_folder,
                    entry.path(),
                    &mut seen_keys,
                    &mut collected,
                );
            }
        }
    }

    collected.sort_by(|(rel_a, item_a), (rel_b, item_b)| {
        natural_cmp(rel_a, rel_b)
            .then_with(|| natural_cmp(&item_a.file_name, &item_b.file_name))
            .then_with(|| item_a.path.cmp(&item_b.path))
    });

    collected.into_iter().map(|(_, item)| item).collect()
}

fn maybe_collect_booklet_image(
    album_folder: &Path,
    path: &Path,
    seen_keys: &mut HashSet<String>,
    collected: &mut Vec<(String, BookletImageItem)>,
) {
    let Some(file_name) = path.file_name().and_then(|n| n.to_str()) else {
        return;
    };
    if is_junk_filename(file_name) || !is_booklet_image_ext(path) {
        return;
    }

    let Ok(meta) = fs::metadata(path) else {
        return;
    };
    if !meta.is_file() || meta.len() < MIN_BOOKLET_IMAGE_BYTES {
        return;
    }
    if has_appledouble_magic(path) {
        return;
    }

    let dedup_key = normalized_dedup_key(path);
    if !seen_keys.insert(dedup_key) {
        return;
    }

    let rel_sort_key = path
        .strip_prefix(album_folder)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/");

    collected.push((
        rel_sort_key,
        BookletImageItem {
            path: path.to_string_lossy().into_owned(),
            file_name: file_name.to_string(),
            size_bytes: meta.len(),
        },
    ));
}

/// Scan `album_folder` and its artwork subfolders (`scans`, `scan`, `booklet`, `artwork`,
/// `covers`, `cover`, `images`, `art`, depth <= 2) for valid PDF digital booklets.
///
/// Filters out `._*` AppleDouble / OS junk files, files smaller than 512 bytes, and files
/// lacking the `%PDF-` magic header; deduplicates normalized paths and sorts naturally.
pub fn scan_booklet_pdfs(album_folder: &Path) -> Vec<BookletPdfItem> {
    if !album_folder.is_dir() {
        return Vec::new();
    }

    let Ok(read_dir) = fs::read_dir(album_folder) else {
        return Vec::new();
    };

    let mut seen_keys: HashSet<String> = HashSet::new();
    let mut collected: Vec<(String, BookletPdfItem)> = Vec::new();
    let mut artwork_subdirs: Vec<PathBuf> = Vec::new();

    for entry in read_dir.flatten() {
        let path = entry.path();
        let Ok(file_type) = entry.file_type() else {
            continue;
        };

        if file_type.is_file() {
            maybe_collect_booklet_pdf(album_folder, &path, &mut seen_keys, &mut collected);
        } else if file_type.is_dir() {
            if let Some(dir_name) = path.file_name().and_then(|n| n.to_str()) {
                if !is_junk_directory_name(dir_name) && is_booklet_subdir_name(dir_name) {
                    artwork_subdirs.push(path);
                }
            }
        }
    }

    for subdir in artwork_subdirs {
        let walker = WalkDir::new(&subdir)
            .min_depth(1)
            .max_depth(2)
            .follow_links(false)
            .into_iter()
            .filter_entry(|entry| {
                if entry.depth() == 0 || !entry.file_type().is_dir() {
                    return true;
                }
                !entry
                    .file_name()
                    .to_str()
                    .map(is_junk_directory_name)
                    .unwrap_or(false)
            });

        for entry in walker.flatten() {
            if entry.file_type().is_file() {
                maybe_collect_booklet_pdf(
                    album_folder,
                    entry.path(),
                    &mut seen_keys,
                    &mut collected,
                );
            }
        }
    }

    collected.sort_by(|(rel_a, item_a), (rel_b, item_b)| {
        natural_cmp(rel_a, rel_b)
            .then_with(|| natural_cmp(&item_a.file_name, &item_b.file_name))
            .then_with(|| item_a.path.cmp(&item_b.path))
    });

    collected.into_iter().map(|(_, item)| item).collect()
}

fn maybe_collect_booklet_pdf(
    album_folder: &Path,
    path: &Path,
    seen_keys: &mut HashSet<String>,
    collected: &mut Vec<(String, BookletPdfItem)>,
) {
    let Some(file_name) = path.file_name().and_then(|n| n.to_str()) else {
        return;
    };
    if is_junk_filename(file_name) || !is_booklet_pdf_ext(path) {
        return;
    }

    let Ok(meta) = fs::metadata(path) else {
        return;
    };
    if !meta.is_file() || meta.len() < MIN_BOOKLET_PDF_BYTES {
        return;
    }
    if has_appledouble_magic(path) || !has_pdf_magic(path) {
        return;
    }

    let dedup_key = normalized_dedup_key(path);
    if !seen_keys.insert(dedup_key) {
        return;
    }

    let rel_sort_key = path
        .strip_prefix(album_folder)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/");

    collected.push((
        rel_sort_key,
        BookletPdfItem {
            path: path.to_string_lossy().into_owned(),
            file_name: file_name.to_string(),
            size_bytes: meta.len(),
        },
    ));
}

/// Scan an album folder for both high-res booklet scan images and digital `Booklet.pdf` files.
pub fn scan_album_booklets(album_folder: &Path) -> AlbumBookletAssets {
    if !album_folder.is_dir() || is_dap_cache_dir(album_folder) {
        return AlbumBookletAssets::default();
    }
    AlbumBookletAssets {
        booklet_images: scan_booklet_images(album_folder),
        booklet_pdfs: scan_booklet_pdfs(album_folder),
    }
}

fn is_printable_ascii_or_ws(byte: u8) -> bool {
    matches!(byte, b'\t' | b'\n' | b'\r' | 0x20..=0x7E)
}

fn normalize_rip_log_text(raw: &str) -> String {
    raw.strip_prefix('\u{FEFF}')
        .unwrap_or(raw)
        .replace("\r\n", "\n")
        .replace('\r', "\n")
}

/// Detect and decode raw EAC / XLD / CUETools `.log` bytes across UTF-8, UTF-16LE/BE (with
/// or without BOM), GB18030, and Shift-JIS into normalized LF UTF-8 text.
pub fn decode_rip_log_bytes(bytes: &[u8]) -> (String, &'static str) {
    if bytes.is_empty() {
        return (String::new(), "UTF-8");
    }
    if let Some(stripped) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        return (
            normalize_rip_log_text(&String::from_utf8_lossy(stripped)),
            "UTF-8",
        );
    }
    if let Some(stripped) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        let (decoded, _, _) = UTF_16LE.decode(stripped);
        return (normalize_rip_log_text(&decoded), "UTF-16LE");
    }
    if let Some(stripped) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        let (decoded, _, _) = UTF_16BE.decode(stripped);
        return (normalize_rip_log_text(&decoded), "UTF-16BE");
    }

    // BOM-less UTF-16LE / UTF-16BE heuristic (common in Windows EAC rip logs).
    let sample_len = bytes.len().min(256);
    if sample_len >= 4 {
        let pairs = sample_len / 2;
        let mut odd_zero_total = 0usize;
        let mut even_zero_total = 0usize;
        let mut le_ascii_pairs = 0usize;
        let mut be_ascii_pairs = 0usize;
        let mut even_ascii = 0usize;
        let mut odd_ascii = 0usize;

        for i in 0..pairs {
            let even = bytes[i * 2];
            let odd = bytes[i * 2 + 1];
            let even_ok = is_printable_ascii_or_ws(even);
            let odd_ok = is_printable_ascii_or_ws(odd);
            if even_ok {
                even_ascii += 1;
            }
            if odd_ok {
                odd_ascii += 1;
            }
            if odd == 0x00 {
                odd_zero_total += 1;
                if even_ok {
                    le_ascii_pairs += 1;
                }
            }
            if even == 0x00 {
                even_zero_total += 1;
                if odd_ok {
                    be_ascii_pairs += 1;
                }
            }
        }

        let is_utf16le = odd_zero_total * 10 >= pairs * 3
            && le_ascii_pairs * 10 >= odd_zero_total * 8
            && even_ascii * 10 >= pairs * 5
            && le_ascii_pairs > be_ascii_pairs.saturating_mul(2);
        if is_utf16le {
            let (decoded, _, _) = UTF_16LE.decode(bytes);
            return (normalize_rip_log_text(&decoded), "UTF-16LE");
        }

        let is_utf16be = even_zero_total * 10 >= pairs * 3
            && be_ascii_pairs * 10 >= even_zero_total * 8
            && odd_ascii * 10 >= pairs * 5
            && be_ascii_pairs > le_ascii_pairs.saturating_mul(2);
        if is_utf16be {
            let (decoded, _, _) = UTF_16BE.decode(bytes);
            return (normalize_rip_log_text(&decoded), "UTF-16BE");
        }
    }

    if let Ok(utf8) = std::str::from_utf8(bytes) {
        return (normalize_rip_log_text(utf8), "UTF-8");
    }

    let (gb_text, _, gb_had_errors) = GB18030.decode(bytes);
    let (sjis_text, _, sjis_had_errors) = SHIFT_JIS.decode(bytes);

    if gb_had_errors && !sjis_had_errors {
        return (normalize_rip_log_text(&sjis_text), "Shift-JIS");
    }
    if !gb_had_errors && sjis_had_errors {
        return (normalize_rip_log_text(&gb_text), "GB18030");
    }

    let sjis_kana = count_fullwidth_kana(&sjis_text);
    let gb_kana = count_fullwidth_kana(&gb_text);
    if !sjis_had_errors && sjis_kana >= 2 && sjis_kana > gb_kana * 2 {
        return (normalize_rip_log_text(&sjis_text), "Shift-JIS");
    }

    (normalize_rip_log_text(&gb_text), "GB18030")
}

fn detect_rip_log_tool_hint(content: &str) -> &'static str {
    let lower = content.to_ascii_lowercase();
    if lower.contains("exact audio copy") || lower.contains("eac extraction logfile") {
        "EAC"
    } else if lower.contains("x lossless decoder") {
        "XLD"
    } else if lower.contains("cuetools") || lower.contains("ctdb") {
        "CUETools"
    } else {
        "Rip Log"
    }
}

fn rip_log_tool_sort_rank(tool_hint: &str) -> u8 {
    match tool_hint {
        "EAC" => 0,
        "XLD" => 1,
        "CUETools" => 2,
        _ => 3,
    }
}

/// Evaluate whether a line containing an error keyword reports a positive error count or an
/// actual error occurrence (ignoring clean counter lines such as `"Read error : 0"`).
fn line_reports_positive_error(lower_line: &str, keyword: &str) -> bool {
    let Some(pos) = lower_line.find(keyword) else {
        return false;
    };
    let before = lower_line[..pos].trim_end();
    if before.ends_with("no") || before.ends_with("0") {
        return false;
    }
    let after = &lower_line[pos + keyword.len()..];
    if let Some((_, rhs)) = after.split_once(':') {
        let token = rhs.trim().split_whitespace().next().unwrap_or("");
        if let Ok(count) = token.parse::<u64>() {
            return count > 0;
        }
    }
    true
}

fn detect_rip_log_summary_badge(content: &str) -> &'static str {
    let mut has_error = false;
    for raw_line in content.lines() {
        let lower = raw_line.trim().to_ascii_lowercase();
        if lower.is_empty() {
            continue;
        }
        if line_reports_positive_error(&lower, "read error")
            || line_reports_positive_error(&lower, "sync error")
            || line_reports_positive_error(&lower, "suspicious position")
            || lower.contains("there were errors")
            || lower.contains("copy finished with errors")
        {
            has_error = true;
            break;
        }
        if lower.contains("track not present in accuraterip")
            && !lower.contains("0 track")
            && !lower.contains("0 tracks")
        {
            has_error = true;
            break;
        }
    }

    if has_error {
        return "存在异常记录";
    }

    let lower_all = content.to_ascii_lowercase();
    if lower_all.contains("all tracks accurately ripped")
        || lower_all.contains("accurately ripped")
    {
        return "AccurateRip 匹配";
    }
    if lower_all.contains("no errors occurred") || lower_all.contains("end of status report") {
        return "无读取错误";
    }
    ""
}

/// Scan an album directory (or the parent directory of a file path) and its 1-level
/// subdirectories (max depth 2) for EAC / XLD / CUETools `.log` files, decoding each across
/// UTF-8, UTF-16LE/BE (BOM or BOM-less), GB18030, and Shift-JIS.
pub fn read_rip_logs(target_path: &str) -> AppResult<Vec<RipLogItem>> {
    let trimmed = target_path.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }

    let input_path = Path::new(trimmed);
    let root_dir = if input_path.is_dir() {
        input_path.to_path_buf()
    } else if let Some(parent) = input_path.parent().filter(|p| p.is_dir()) {
        parent.to_path_buf()
    } else {
        return Ok(Vec::new());
    };

    if is_dap_cache_dir(&root_dir) {
        return Ok(Vec::new());
    }

    let mut seen_keys: HashSet<String> = HashSet::new();
    let mut items: Vec<RipLogItem> = Vec::new();

    let walker = WalkDir::new(&root_dir)
        .min_depth(1)
        .max_depth(2)
        .follow_links(false)
        .into_iter()
        .filter_entry(|entry| {
            if entry.depth() == 0 {
                return true;
            }
            if entry.file_type().is_dir() {
                return entry
                    .file_name()
                    .to_str()
                    .map(|name| !is_junk_directory_name(name) && !name.starts_with('.'))
                    .unwrap_or(false);
            }
            true
        });

    for entry in walker.flatten() {
        if !entry.file_type().is_file() {
            continue;
        }
        let path = entry.path();
        let Some(file_name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if is_junk_filename(file_name) {
            continue;
        }
        let is_log_ext = path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("log"));
        if !is_log_ext {
            continue;
        }

        let Ok(meta) = fs::metadata(path) else {
            continue;
        };
        let size_bytes = meta.len();
        if !meta.is_file() || size_bytes == 0 || size_bytes > MAX_RIP_LOG_FILE_BYTES {
            continue;
        }
        if has_appledouble_magic(path) {
            continue;
        }

        let dedup_key = normalized_dedup_key(path);
        if !seen_keys.insert(dedup_key) {
            continue;
        }

        let Ok(bytes) = fs::read(path) else {
            continue;
        };
        if bytes.is_empty()
            || bytes.len() as u64 > MAX_RIP_LOG_FILE_BYTES
            || bytes.starts_with(&APPLEDOUBLE_MAGIC)
        {
            continue;
        }

        let (content, encoding) = decode_rip_log_bytes(&bytes);
        let tool_hint = detect_rip_log_tool_hint(&content).to_string();
        let summary_badge = detect_rip_log_summary_badge(&content);

        items.push(RipLogItem {
            path: path.to_string_lossy().into_owned(),
            file_name: file_name.to_string(),
            size_bytes: bytes.len() as u64,
            encoding: encoding.to_string(),
            ripper: tool_hint.clone(),
            tool_hint,
            summary_badge: summary_badge.to_string(),
            content,
        });
    }

    items.sort_by(|a, b| {
        rip_log_tool_sort_rank(&a.tool_hint)
            .cmp(&rip_log_tool_sort_rank(&b.tool_hint))
            .then_with(|| natural_cmp(&a.file_name, &b.file_name))
            .then_with(|| a.path.cmp(&b.path))
    });

    Ok(items)
}

/// Default local cache directory for online-matched and imported `.lrc` lyrics.
pub fn lyrics_cache_dir() -> PathBuf {
    Database::default_data_dir().join("lyrics_cache")
}

/// Load synchronized/plain lyrics and high-res booklet assets (images + PDFs) for a track.
///
/// 1. Checks sibling `<track_stem>.lrc` next to `track_file_path` (`lyric_source = "lrcFile"`).
/// 2. If not found (or empty), probes embedded lyrics via `lofty::probe::Probe::open`
///    checking `ItemKey::Lyrics` across primary and all tags, with Sony `.dsf` trailing ID3v2
///    (`USLT` / `TXXX` `LYRICS`) fallback (`lyric_source = "embedded"`).
/// 3. For tracks cached inside `dap_cache`, isolates booklet discovery from unrelated cached files
///    and extracts embedded liner-note / supplemental pictures (`Leaflet`, `CoverBack`, `Media`,
///    `Artist`, etc., skipping `CoverFront` to prevent duplication) into
///    `%LOCALAPPDATA%\HiResDesk\dap_covers\booklets\<hash>\`.
/// 4. For local library tracks, scans booklet images and PDFs from
///    `album_folder_path.or_else(|| track_file_path.parent())`.
pub fn load_track_media_assets(
    track_id: &str,
    track_file_path: &Path,
    album_folder_path: Option<&Path>,
) -> TrackMediaAssets {
    let mut synced_lyrics = Vec::new();
    let mut plain_lyrics = None;
    let mut lyric_source = None;

    if let Some((synced, plain)) = load_sibling_lrc(track_file_path) {
        synced_lyrics = synced;
        plain_lyrics = plain;
        lyric_source = Some("lrcFile".to_string());
    } else if let Some((synced, plain)) = probe_embedded_lyrics(track_file_path) {
        synced_lyrics = synced;
        plain_lyrics = plain;
        lyric_source = Some("embedded".to_string());
    }

    let (booklet_images, booklet_pdfs) = if is_dap_cache_track(track_file_path) {
        (extract_embedded_booklet_images(track_file_path), Vec::new())
    } else {
        let target_dir = album_folder_path
            .or_else(|| track_file_path.parent())
            .filter(|dir| !is_dap_cache_dir(dir));
        let images = target_dir.map(scan_booklet_images).unwrap_or_default();
        let pdfs = target_dir.map(scan_booklet_pdfs).unwrap_or_default();
        (images, pdfs)
    };

    TrackMediaAssets {
        track_id: track_id.to_string(),
        synced_lyrics,
        plain_lyrics,
        lyric_source,
        booklet_images,
        booklet_pdfs,
        lyric_offset_ms: 0,
    }
}

/// Load track media assets enriched with SQLite lyric offset and cached online/imported lyrics.
pub fn load_track_media_assets_with_db(
    db: &Database,
    track_id: &str,
    track_file_path: &Path,
    album_folder_path: Option<&Path>,
) -> TrackMediaAssets {
    load_track_media_assets_with_db_and_cache_dir(
        db,
        track_id,
        track_file_path,
        album_folder_path,
        &lyrics_cache_dir(),
    )
}

/// Testable variant of [`load_track_media_assets_with_db`] accepting a custom cache directory.
pub fn load_track_media_assets_with_db_and_cache_dir(
    db: &Database,
    track_id: &str,
    track_file_path: &Path,
    album_folder_path: Option<&Path>,
    cache_dir: &Path,
) -> TrackMediaAssets {
    let mut assets = load_track_media_assets(track_id, track_file_path, album_folder_path);
    assets.lyric_offset_ms = db.get_lyric_offset(track_id).unwrap_or(0);

    if assets.synced_lyrics.is_empty() && assets.plain_lyrics.is_none() {
        if let Some((synced, plain)) = load_cached_lrc_for_key(db, track_id, cache_dir) {
            assets.synced_lyrics = synced;
            assets.plain_lyrics = plain;
            assets.lyric_source = Some("onlineCache".to_string());
        }
    }

    assets
}

fn build_base_track_assets(
    db: &Database,
    track_id: &str,
    track_file_path: Option<&Path>,
    album_folder_path: Option<&Path>,
) -> TrackMediaAssets {
    let mut assets = if let Some(file_path) = track_file_path {
        load_track_media_assets(track_id, file_path, album_folder_path)
    } else {
        let (booklet_images, booklet_pdfs) = album_folder_path
            .filter(|dir| !is_dap_cache_dir(dir))
            .map(|dir| (scan_booklet_images(dir), scan_booklet_pdfs(dir)))
            .unwrap_or_default();
        TrackMediaAssets {
            track_id: track_id.to_string(),
            synced_lyrics: Vec::new(),
            plain_lyrics: None,
            lyric_source: None,
            booklet_images,
            booklet_pdfs,
            lyric_offset_ms: 0,
        }
    };
    assets.lyric_offset_ms = db.get_lyric_offset(track_id).unwrap_or(0);
    assets
}

fn resolve_cached_lrc_path(cache_dir: &Path, stored: &str) -> Option<PathBuf> {
    let trimmed = stored.trim();
    if trimmed.is_empty() {
        return None;
    }
    let candidate = PathBuf::from(trimmed);
    if candidate.is_absolute() {
        if candidate.is_file() {
            return Some(candidate);
        }
        if let Some(name) = candidate.file_name() {
            let fallback = cache_dir.join(name);
            if fallback.is_file() {
                return Some(fallback);
            }
        }
        Some(candidate)
    } else {
        Some(cache_dir.join(candidate))
    }
}

fn load_lrc_file_parsed(path: &Path) -> Option<(Vec<LyricLine>, Option<String>)> {
    let meta = fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() == 0 || meta.len() > MAX_LRC_FILE_BYTES {
        return None;
    }
    let bytes = fs::read(path).ok()?;
    let decoded = decode_text_bytes_auto(&bytes);
    let (synced, plain) = parse_lrc_text(&decoded);
    if !synced.is_empty() || plain.is_some() {
        Some((synced, plain))
    } else {
        None
    }
}

fn load_cached_lrc_for_key(
    db: &Database,
    lookup_key: &str,
    cache_dir: &Path,
) -> Option<(Vec<LyricLine>, Option<String>)> {
    let key = lookup_key.trim();
    if key.is_empty() {
        return None;
    }
    let (status, cache_file, _) = db.get_lyrics_cache_entry(key).ok()??;
    if status != "hit" {
        return None;
    }
    let stored = cache_file?;
    let path = resolve_cached_lrc_path(cache_dir, &stored)?;
    load_lrc_file_parsed(&path)
}

fn normalize_lrc_utf8_text(raw: &str) -> String {
    raw.strip_prefix('\u{FEFF}')
        .unwrap_or(raw)
        .replace("\r\n", "\n")
        .replace('\r', "\n")
}

/// Atomically write bytes to `dest` via a sibling `.tmp` file + fsync + swap/rename.
/// Never touches any unrelated user file and never leaves a half-written target.
fn write_bytes_atomic(dest: &Path, bytes: &[u8]) -> AppResult<()> {
    let parent = dest
        .parent()
        .ok_or_else(|| AppError::Io("无法确定目标目录".to_string()))?;
    fs::create_dir_all(parent)?;

    let tmp_path = parent.join(format!(".lrc_tmp_{}.tmp", uuid::Uuid::new_v4().simple()));
    {
        let mut file = File::create(&tmp_path)?;
        if let Err(err) = file.write_all(bytes).and_then(|()| file.sync_all()) {
            let _ = fs::remove_file(&tmp_path);
            return Err(AppError::Io(format!("写入临时歌词文件失败: {err}")));
        }
    }

    if dest.exists() {
        let bak_path = parent.join(format!(".lrc_bak_{}.tmp", uuid::Uuid::new_v4().simple()));
        if let Err(err) = fs::rename(dest, &bak_path) {
            let _ = fs::remove_file(&tmp_path);
            return Err(AppError::Io(format!("备份旧歌词文件失败: {err}")));
        }
        if let Err(err) = fs::rename(&tmp_path, dest) {
            let _ = fs::rename(&bak_path, dest);
            let _ = fs::remove_file(&tmp_path);
            return Err(AppError::Io(format!("替换歌词文件失败: {err}")));
        }
        let _ = fs::remove_file(&bak_path);
    } else if let Err(err) = fs::rename(&tmp_path, dest) {
        let _ = fs::remove_file(&tmp_path);
        return Err(AppError::Io(format!("保存歌词文件失败: {err}")));
    }

    Ok(())
}

fn is_lyrics_noise_tag(inner: &str) -> bool {
    let lower = inner.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return true;
    }

    const NOISE_KEYWORDS: &[&str] = &[
        "remaster",
        "flac",
        "wav",
        "dsd",
        "dsf",
        "dff",
        "sacd",
        "shm",
        "xrcd",
        "k2hd",
        "mqa",
        "alac",
        "aiff",
        "ape",
        "mp3",
        "hi-res",
        "hires",
        "lossless",
        "bit",
        "khz",
        "mhz",
        "deluxe",
        "edition",
        "bonus",
        "explicit",
        "mono",
        "stereo",
        "master",
        "母带",
        "无损",
        "首版",
        "日版",
        "重制",
    ];
    if NOISE_KEYWORDS.iter().any(|kw| lower.contains(kw)) {
        return true;
    }

    if let Some((a, b)) = lower.split_once(['-', '/', '_']) {
        let a_trim = a.trim();
        let b_trim = b.trim();
        let is_bit = matches!(a_trim, "16" | "20" | "24" | "32");
        let is_rate = matches!(
            b_trim,
            "44" | "44.1"
                | "48"
                | "88"
                | "88.2"
                | "96"
                | "176"
                | "176.4"
                | "192"
                | "352.8"
                | "384"
        );
        if is_bit && is_rate {
            return true;
        }
    }

    false
}

/// Strip audiophile format/remaster noise brackets such as `[24-96]`, `(Remastered)`,
/// `(2011 Remaster)`, or `【DSD64】` safely along UTF-8 character boundaries.
pub fn clean_lyrics_search_text(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.char_indices().peekable();

    while let Some((idx, ch)) = chars.next() {
        let close_ch = match ch {
            '[' => Some(']'),
            '(' => Some(')'),
            '【' => Some('】'),
            '（' => Some('）'),
            _ => None,
        };

        if let Some(expected_close) = close_ch {
            let content_start = idx + ch.len_utf8();
            let mut depth = 1usize;
            let mut found_end: Option<(usize, usize)> = None;

            for (sub_idx, sub_ch) in input[content_start..].char_indices() {
                let abs_idx = content_start + sub_idx;
                if sub_ch == ch {
                    depth += 1;
                } else if sub_ch == expected_close {
                    depth -= 1;
                    if depth == 0 {
                        found_end = Some((abs_idx, abs_idx + sub_ch.len_utf8()));
                        break;
                    }
                }
            }

            if let Some((inner_end, after_close)) = found_end {
                let inner = &input[content_start..inner_end];
                while let Some(&(next_idx, _)) = chars.peek() {
                    if next_idx < after_close {
                        chars.next();
                    } else {
                        break;
                    }
                }
                if is_lyrics_noise_tag(inner) {
                    out.push(' ');
                } else {
                    out.push_str(&input[idx..after_close]);
                }
                continue;
            }
        }

        out.push(ch);
    }

    let mut collapsed = String::with_capacity(out.len());
    let mut prev_space = true;
    for ch in out.chars() {
        if ch.is_whitespace() {
            if !prev_space {
                collapsed.push(' ');
                prev_space = true;
            }
        } else {
            collapsed.push(ch);
            prev_space = false;
        }
    }
    collapsed
        .trim()
        .trim_end_matches(['-', '/', '|', '·'])
        .trim()
        .to_string()
}

fn normalize_lyrics_compare_key(input: &str) -> String {
    let cleaned = clean_lyrics_search_text(input);
    let mut out = String::with_capacity(cleaned.len());
    let mut prev_space = true;
    for ch in cleaned.chars() {
        if ch.is_alphanumeric() {
            for lc in ch.to_lowercase() {
                out.push(lc);
            }
            prev_space = false;
        } else if !prev_space {
            out.push(' ');
            prev_space = true;
        }
    }
    out.trim().to_string()
}

fn lrclib_record_has_synced(rec: &LrclibRecord) -> bool {
    rec.synced_lyrics
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .is_some_and(|raw| !parse_lrc_text(raw).0.is_empty())
}

fn lrclib_record_has_plain(rec: &LrclibRecord) -> bool {
    rec.plain_lyrics
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .is_some_and(|raw| {
            let (synced, plain) = parse_lrc_text(raw);
            !synced.is_empty() || plain.is_some()
        })
}

fn lrclib_record_best_text(rec: &LrclibRecord) -> Option<String> {
    if let Some(synced) = rec
        .synced_lyrics
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if !parse_lrc_text(synced).0.is_empty() {
            return Some(normalize_lrc_utf8_text(synced));
        }
    }
    if let Some(plain) = rec
        .plain_lyrics
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let (synced, plain_opt) = parse_lrc_text(plain);
        if !synced.is_empty() || plain_opt.is_some() {
            return Some(normalize_lrc_utf8_text(plain));
        }
    }
    None
}

/// Pure offline candidate selector for `lrclib.net` results.
///
/// Enforces `±4.0s` duration tolerance (when `target_duration_secs > 1.0`), excludes
/// instrumental / empty entries, strongly prefers valid `syncedLyrics` over `plainLyrics`,
/// and ranks by title/artist/album similarity plus duration proximity.
pub fn select_best_lrclib_candidate<'a>(
    candidates: &'a [LrclibRecord],
    target_title: &str,
    target_artist: &str,
    target_album: &str,
    target_duration_secs: f64,
) -> Option<&'a LrclibRecord> {
    let norm_title = normalize_lyrics_compare_key(target_title);
    let norm_artist = normalize_lyrics_compare_key(target_artist);
    let norm_album = normalize_lyrics_compare_key(target_album);
    let check_duration = target_duration_secs.is_finite() && target_duration_secs > 1.0;

    let mut best: Option<(f64, f64, usize, &'a LrclibRecord)> = None;

    for (idx, rec) in candidates.iter().enumerate() {
        if rec.instrumental == Some(true) {
            continue;
        }
        let has_synced = lrclib_record_has_synced(rec);
        let has_plain = !has_synced && lrclib_record_has_plain(rec);
        if !has_synced && !has_plain {
            continue;
        }

        let duration_diff = if check_duration {
            match rec.duration {
                Some(d) if d.is_finite() && d > 0.0 => {
                    let diff = (d - target_duration_secs).abs();
                    if diff > LRCLIB_DURATION_TOLERANCE_SECS {
                        continue;
                    }
                    diff
                }
                _ => LRCLIB_DURATION_TOLERANCE_SECS,
            }
        } else {
            0.0
        };

        let mut score = if has_synced { 10_000.0 } else { 0.0 };

        let cand_title = rec
            .track_name
            .as_deref()
            .map(normalize_lyrics_compare_key)
            .unwrap_or_default();
        if !norm_title.is_empty() && !cand_title.is_empty() {
            if cand_title == norm_title {
                score += 500.0;
            } else if cand_title.contains(&norm_title) || norm_title.contains(&cand_title) {
                score += 250.0;
            } else {
                score -= 300.0;
            }
        }

        let cand_artist = rec
            .artist_name
            .as_deref()
            .map(normalize_lyrics_compare_key)
            .unwrap_or_default();
        if !norm_artist.is_empty() && !cand_artist.is_empty() {
            if cand_artist == norm_artist {
                score += 400.0;
            } else if cand_artist.contains(&norm_artist) || norm_artist.contains(&cand_artist) {
                score += 200.0;
            }
        }

        let cand_album = rec
            .album_name
            .as_deref()
            .map(normalize_lyrics_compare_key)
            .unwrap_or_default();
        if !norm_album.is_empty() && !cand_album.is_empty() {
            if cand_album == norm_album {
                score += 150.0;
            } else if cand_album.contains(&norm_album) || norm_album.contains(&cand_album) {
                score += 75.0;
            }
        }

        score += (LRCLIB_DURATION_TOLERANCE_SECS - duration_diff).max(0.0) * 50.0;

        let replace = match best {
            None => true,
            Some((best_score, best_diff, best_idx, _)) => {
                match score.total_cmp(&best_score) {
                    Ordering::Greater => true,
                    Ordering::Less => false,
                    Ordering::Equal => match duration_diff.total_cmp(&best_diff) {
                        Ordering::Less => true,
                        Ordering::Greater => false,
                        Ordering::Equal => idx < best_idx,
                    },
                }
            }
        };
        if replace {
            best = Some((score, duration_diff, idx, rec));
        }
    }

    best.map(|(_, _, _, rec)| rec)
}

fn build_lyrics_meta_lookup_key(artist: &str, title: &str, duration_secs: f64) -> String {
    let norm_artist = normalize_lyrics_compare_key(artist);
    let norm_title = normalize_lyrics_compare_key(title);
    let dur_bucket = if duration_secs.is_finite() && duration_secs > 0.0 {
        duration_secs.round() as u64
    } else {
        0
    };
    let seed = format!("{norm_artist}|{norm_title}|{dur_bucket}");
    format!("lrclib::{}", md5_hex(seed.as_bytes()))
}

/// Asynchronously fetch synchronized or plain lyrics from `lrclib.net` with a hard 4s timeout,
/// 7-day miss TTL caching, and local `lyrics_cache/<md5>.lrc` persistence.
#[allow(clippy::too_many_arguments)]
pub async fn fetch_online_lyrics_lrclib(
    db: &Database,
    track_id: &str,
    track_file_path: Option<&Path>,
    album_folder_path: Option<&Path>,
    title: &str,
    artist: &str,
    album: &str,
    duration_secs: f64,
    force: bool,
) -> AppResult<TrackMediaAssets> {
    fetch_online_lyrics_lrclib_with_cache_dir(
        db,
        track_id,
        track_file_path,
        album_folder_path,
        title,
        artist,
        album,
        duration_secs,
        force,
        &lyrics_cache_dir(),
    )
    .await
}

/// Testable variant of [`fetch_online_lyrics_lrclib`] using a custom `cache_dir`.
#[allow(clippy::too_many_arguments)]
pub async fn fetch_online_lyrics_lrclib_with_cache_dir(
    db: &Database,
    track_id: &str,
    track_file_path: Option<&Path>,
    album_folder_path: Option<&Path>,
    title: &str,
    artist: &str,
    album: &str,
    duration_secs: f64,
    force: bool,
    cache_dir: &Path,
) -> AppResult<TrackMediaAssets> {
    fetch_online_lyrics_lrclib_with_endpoint(
        db,
        track_id,
        track_file_path,
        album_folder_path,
        title,
        artist,
        album,
        duration_secs,
        force,
        cache_dir,
        LRCLIB_BASE_URL,
    )
    .await
}

static LRCLIB_HTTP_CLIENT: OnceLock<Option<reqwest::Client>> = OnceLock::new();
static LRCLIB_LOOPBACK_HTTP_CLIENT: OnceLock<Option<reqwest::Client>> = OnceLock::new();

fn build_lrclib_http_client(is_loopback: bool) -> Option<reqwest::Client> {
    let mut builder = reqwest::Client::builder()
        .pool_max_idle_per_host(LRCLIB_POOL_MAX_IDLE_PER_HOST)
        .pool_idle_timeout(Duration::from_secs(LRCLIB_POOL_IDLE_TIMEOUT_SECS))
        .connect_timeout(Duration::from_secs(LRCLIB_TIMEOUT_SECS))
        .timeout(Duration::from_secs(LRCLIB_TIMEOUT_SECS))
        .user_agent(LRCLIB_USER_AGENT);
    if is_loopback {
        builder = builder.no_proxy();
    }
    builder.build().ok()
}

fn is_loopback_lrclib_url(base_url: &str) -> bool {
    let trimmed = base_url.trim().to_ascii_lowercase();
    trimmed.starts_with("http://127.0.0.1")
        || trimmed.starts_with("https://127.0.0.1")
        || trimmed.starts_with("http://localhost")
        || trimmed.starts_with("https://localhost")
        || trimmed.starts_with("http://[::1]")
        || trimmed.starts_with("https://[::1]")
}

/// Return a process-wide pooled `reqwest::Client` for LRCLIB lookups, reusing idle TCP/TLS
/// sessions across requests. Loopback URLs use a dedicated `.no_proxy()` pool.
pub(crate) fn shared_lrclib_client(is_loopback: bool) -> Option<&'static reqwest::Client> {
    if is_loopback {
        LRCLIB_LOOPBACK_HTTP_CLIENT
            .get_or_init(|| build_lrclib_http_client(true))
            .as_ref()
    } else {
        LRCLIB_HTTP_CLIENT
            .get_or_init(|| build_lrclib_http_client(false))
            .as_ref()
    }
}

#[allow(clippy::too_many_arguments)]
async fn fetch_online_lyrics_lrclib_with_endpoint(
    db: &Database,
    track_id: &str,
    track_file_path: Option<&Path>,
    album_folder_path: Option<&Path>,
    title: &str,
    artist: &str,
    album: &str,
    duration_secs: f64,
    force: bool,
    cache_dir: &Path,
    base_url: &str,
) -> AppResult<TrackMediaAssets> {
    let mut base_assets = build_base_track_assets(db, track_id, track_file_path, album_folder_path);

    if !force && (!base_assets.synced_lyrics.is_empty() || base_assets.plain_lyrics.is_some()) {
        return Ok(base_assets);
    }

    let cleaned_title = clean_lyrics_search_text(title);
    let effective_title = if cleaned_title.is_empty() {
        title.trim().to_string()
    } else {
        cleaned_title
    };
    if effective_title.is_empty() {
        return if force {
            Err(AppError::InvalidInput("缺少曲目标题，无法匹配歌词".to_string()))
        } else {
            Ok(base_assets)
        };
    }

    let cleaned_artist = clean_lyrics_search_text(artist);
    let effective_artist = if cleaned_artist.is_empty() {
        artist.trim().to_string()
    } else {
        cleaned_artist
    };

    let cleaned_album = clean_lyrics_search_text(album);
    let effective_album = if cleaned_album.is_empty() {
        album.trim().to_string()
    } else {
        cleaned_album
    };

    let norm_track_id = track_id.trim();
    let meta_key = build_lyrics_meta_lookup_key(&effective_artist, &effective_title, duration_secs);
    let primary_key = if !norm_track_id.is_empty() {
        norm_track_id
    } else {
        meta_key.as_str()
    };

    let now = Utc::now().timestamp();

    if !force {
        if let Some((status, cache_file, updated_at)) = db.get_lyrics_cache_entry(primary_key)? {
            if status == "hit" {
                if let Some(cf) = cache_file.as_deref() {
                    if let Some(path) = resolve_cached_lrc_path(cache_dir, cf) {
                        if let Some((synced, plain)) = load_lrc_file_parsed(&path) {
                            base_assets.synced_lyrics = synced;
                            base_assets.plain_lyrics = plain;
                            base_assets.lyric_source = Some("onlineCache".to_string());
                            return Ok(base_assets);
                        }
                    }
                }
            } else if status == "miss" && now.saturating_sub(updated_at) < LYRICS_CACHE_MISS_TTL_SECS
            {
                return Ok(base_assets);
            }
        }

        if primary_key != meta_key.as_str() {
            if let Some((status, cache_file, updated_at)) = db.get_lyrics_cache_entry(&meta_key)? {
                if status == "hit" {
                    if let Some(cf) = cache_file.as_deref() {
                        if let Some(path) = resolve_cached_lrc_path(cache_dir, cf) {
                            if let Some((synced, plain)) = load_lrc_file_parsed(&path) {
                                let _ = db.set_lyrics_cache_entry(primary_key, "hit", Some(cf), now);
                                base_assets.synced_lyrics = synced;
                                base_assets.plain_lyrics = plain;
                                base_assets.lyric_source = Some("onlineCache".to_string());
                                return Ok(base_assets);
                            }
                        }
                    }
                } else if status == "miss"
                    && now.saturating_sub(updated_at) < LYRICS_CACHE_MISS_TTL_SECS
                {
                    return Ok(base_assets);
                }
            }
        }
    }

    let client = shared_lrclib_client(is_loopback_lrclib_url(base_url))
        .ok_or_else(|| AppError::Network("初始化歌词请求客户端失败".to_string()))?;

    let api_base = base_url.trim_end_matches('/');
    let mut candidates: Vec<LrclibRecord> = Vec::new();
    let mut got_server_response = false;
    let mut direct_synced_hit = false;

    // Step 1: Exact `/api/get` lookup
    let mut get_params: Vec<(&str, String)> = vec![("track_name", effective_title.clone())];
    if !effective_artist.is_empty() {
        get_params.push(("artist_name", effective_artist.clone()));
    }
    if !effective_album.is_empty() {
        get_params.push(("album_name", effective_album.clone()));
    }
    if duration_secs.is_finite() && duration_secs >= 1.0 {
        get_params.push(("duration", (duration_secs.round() as u64).to_string()));
    }

    match client
        .get(format!("{api_base}/api/get"))
        .query(&get_params)
        .send()
        .await
    {
        Ok(resp) => {
            let status = resp.status();
            if status.is_success() {
                got_server_response = true;
                if let Ok(rec) = crate::artwork::read_bounded_json::<LrclibRecord>(
                    resp,
                    MAX_LRCLIB_JSON_BYTES,
                    Duration::from_secs(LRCLIB_TIMEOUT_SECS),
                )
                .await
                {
                    let exact_slice = [rec];
                    if let Some(accepted) = select_best_lrclib_candidate(
                        &exact_slice,
                        &effective_title,
                        &effective_artist,
                        &effective_album,
                        duration_secs,
                    ) {
                        if lrclib_record_has_synced(accepted) {
                            direct_synced_hit = true;
                        }
                        candidates.push(accepted.clone());
                    }
                }
            } else if status.as_u16() == 404 {
                got_server_response = true;
            }
        }
        Err(_) => {
            return Err(AppError::Network("在线歌词服务连接超时或不可达".to_string()));
        }
    }

    // Step 2: Fallback `/api/search` using cleaned title & artist
    if !direct_synced_hit {
        let mut search_params: Vec<(&str, String)> =
            vec![("track_name", effective_title.clone())];
        if !effective_artist.is_empty() {
            search_params.push(("artist_name", effective_artist.clone()));
        }

        match client
            .get(format!("{api_base}/api/search"))
            .query(&search_params)
            .send()
            .await
        {
            Ok(resp) => {
                let status = resp.status();
                if status.is_success() {
                    got_server_response = true;
                    if let Ok(list) = crate::artwork::read_bounded_json::<Vec<LrclibRecord>>(
                        resp,
                        MAX_LRCLIB_JSON_BYTES,
                        Duration::from_secs(LRCLIB_TIMEOUT_SECS),
                    )
                    .await
                    {
                        candidates.extend(list);
                    }
                } else if status.as_u16() == 404 {
                    got_server_response = true;
                }
            }
            Err(_) => {
                if candidates.is_empty() && !got_server_response {
                    return Err(AppError::Network("在线歌词服务连接超时或不可达".to_string()));
                }
            }
        }
    }

    if let Some(best_text) = select_best_lrclib_candidate(
        &candidates,
        &effective_title,
        &effective_artist,
        &effective_album,
        duration_secs,
    )
    .and_then(lrclib_record_best_text)
    {
        let (synced, plain) = parse_lrc_text(&best_text);
        if !synced.is_empty() || plain.is_some() {
            fs::create_dir_all(cache_dir)?;
            let cache_file_name = format!("{}.lrc", md5_hex(primary_key.as_bytes()));
            let dest_path = cache_dir.join(cache_file_name);
            write_bytes_atomic(&dest_path, best_text.as_bytes())?;

            let dest_str = dest_path.to_string_lossy().into_owned();
            db.set_lyrics_cache_entry(primary_key, "hit", Some(&dest_str), now)?;
            if primary_key != meta_key.as_str() {
                let _ = db.set_lyrics_cache_entry(&meta_key, "hit", Some(&dest_str), now);
            }

            base_assets.synced_lyrics = synced;
            base_assets.plain_lyrics = plain;
            base_assets.lyric_source = Some("onlineCache".to_string());
            return Ok(base_assets);
        }
    }

    if got_server_response {
        db.set_lyrics_cache_entry(primary_key, "miss", None, now)?;
        if primary_key != meta_key.as_str() {
            let _ = db.set_lyrics_cache_entry(&meta_key, "miss", None, now);
        }
        Ok(base_assets)
    } else {
        Err(AppError::Network("在线歌词服务暂不可用".to_string()))
    }
}

/// Import a user-selected `.lrc` (or plain lyric text) file into HiResDesk's local lyrics cache
/// for `track_id` without modifying the user's audio file.
pub fn import_local_lrc_for_track(
    db: &Database,
    track_id: &str,
    track_file_path: Option<&Path>,
    album_folder_path: Option<&Path>,
    lrc_path: &Path,
) -> AppResult<TrackMediaAssets> {
    import_local_lrc_for_track_with_cache_dir(
        db,
        track_id,
        track_file_path,
        album_folder_path,
        lrc_path,
        &lyrics_cache_dir(),
    )
}

/// Testable variant of [`import_local_lrc_for_track`] accepting a custom `cache_dir`.
pub fn import_local_lrc_for_track_with_cache_dir(
    db: &Database,
    track_id: &str,
    track_file_path: Option<&Path>,
    album_folder_path: Option<&Path>,
    lrc_path: &Path,
    cache_dir: &Path,
) -> AppResult<TrackMediaAssets> {
    let norm_track_id = track_id.trim();
    if norm_track_id.is_empty() {
        return Err(AppError::InvalidInput("曲目标识不能为空".to_string()));
    }
    if !lrc_path.is_file() {
        return Err(AppError::NotFound("所选歌词文件不存在".to_string()));
    }

    let meta = fs::metadata(lrc_path)?;
    if meta.len() == 0 {
        return Err(AppError::InvalidInput("所选歌词文件为空".to_string()));
    }
    if meta.len() > MAX_LRC_FILE_BYTES {
        return Err(AppError::InvalidInput("歌词文件超过 2 MB 限制".to_string()));
    }

    let raw_bytes = fs::read(lrc_path)?;
    let decoded = decode_text_bytes_auto(&raw_bytes);
    let normalized = normalize_lrc_utf8_text(&decoded);
    let (synced, plain) = parse_lrc_text(&normalized);
    if synced.is_empty() && plain.is_none() {
        return Err(AppError::Parse("歌词内容为空或格式无法解析".to_string()));
    }

    fs::create_dir_all(cache_dir)?;
    let cache_path = cache_dir.join(format!("{}.lrc", md5_hex(norm_track_id.as_bytes())));
    write_bytes_atomic(&cache_path, normalized.as_bytes())?;

    let now = Utc::now().timestamp();
    let cache_path_str = cache_path.to_string_lossy().into_owned();
    db.set_lyrics_cache_entry(norm_track_id, "hit", Some(&cache_path_str), now)?;

    let mut assets = build_base_track_assets(db, norm_track_id, track_file_path, album_folder_path);
    assets.synced_lyrics = synced;
    assets.plain_lyrics = plain;
    assets.lyric_source = Some("onlineCache".to_string());
    Ok(assets)
}

/// Atomically save the cached `.lrc` for `track_id` as `<track_stem>.lrc` next to `track_file_path`.
/// Never modifies or rewrites the user's audio file.
pub fn save_cached_lrc_to_music_dir(
    db: &Database,
    track_id: &str,
    track_file_path: &Path,
) -> AppResult<String> {
    save_cached_lrc_to_music_dir_with_cache_dir(db, track_id, track_file_path, &lyrics_cache_dir())
}

/// Testable variant of [`save_cached_lrc_to_music_dir`] accepting a custom `cache_dir`.
pub fn save_cached_lrc_to_music_dir_with_cache_dir(
    db: &Database,
    track_id: &str,
    track_file_path: &Path,
    cache_dir: &Path,
) -> AppResult<String> {
    let norm_track_id = track_id.trim();
    if norm_track_id.is_empty() {
        return Err(AppError::InvalidInput("曲目标识不能为空".to_string()));
    }

    let parent = track_file_path
        .parent()
        .filter(|p| p.is_dir())
        .ok_or_else(|| AppError::NotFound("音频文件所在目录不存在".to_string()))?;
    if is_dap_cache_dir(parent) {
        return Err(AppError::InvalidInput(
            "便携播放器缓存目录不支持直接写入歌词".to_string(),
        ));
    }

    let stem = track_file_path
        .file_stem()
        .and_then(|s| s.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| AppError::InvalidInput("无法确定音频文件名".to_string()))?;

    let (status, cache_file_opt, _) = db
        .get_lyrics_cache_entry(norm_track_id)?
        .ok_or_else(|| AppError::NotFound("当前曲目没有已缓存的歌词".to_string()))?;
    if status != "hit" {
        return Err(AppError::NotFound("当前曲目没有可保存的缓存歌词".to_string()));
    }
    let stored_cache_file = cache_file_opt
        .ok_or_else(|| AppError::NotFound("歌词缓存文件记录缺失".to_string()))?;
    let cached_path = resolve_cached_lrc_path(cache_dir, &stored_cache_file)
        .filter(|p| p.is_file())
        .ok_or_else(|| AppError::NotFound("缓存歌词文件不存在".to_string()))?;

    let cached_meta = fs::metadata(&cached_path)?;
    if cached_meta.len() == 0 || cached_meta.len() > MAX_LRC_FILE_BYTES {
        return Err(AppError::Parse("缓存歌词文件异常".to_string()));
    }

    let bytes = fs::read(&cached_path)?;
    let decoded = decode_text_bytes_auto(&bytes);
    let normalized = normalize_lrc_utf8_text(&decoded);
    let (synced, plain) = parse_lrc_text(&normalized);
    if synced.is_empty() && plain.is_none() {
        return Err(AppError::Parse("缓存歌词内容无效".to_string()));
    }

    let dest_lrc = parent.join(format!("{stem}.lrc"));
    if track_file_path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| !e.eq_ignore_ascii_case("lrc"))
        && normalized_dedup_key(&dest_lrc) == normalized_dedup_key(track_file_path)
    {
        return Err(AppError::SecurityViolation("拒绝覆写音频源文件".to_string()));
    }

    write_bytes_atomic(&dest_lrc, normalized.as_bytes())?;
    Ok(dest_lrc.to_string_lossy().into_owned())
}

fn load_sibling_lrc(track_file_path: &Path) -> Option<(Vec<LyricLine>, Option<String>)> {
    let lrc_path = find_sibling_lrc_path(track_file_path)?;
    let meta = fs::metadata(&lrc_path).ok()?;
    if meta.len() == 0 || meta.len() > MAX_LRC_FILE_BYTES {
        return None;
    }
    let bytes = fs::read(&lrc_path).ok()?;
    let decoded = decode_text_bytes_auto(&bytes);
    let (synced, plain) = parse_lrc_text(&decoded);
    if !synced.is_empty() || plain.is_some() {
        Some((synced, plain))
    } else {
        None
    }
}

fn find_sibling_lrc_path(track_file_path: &Path) -> Option<PathBuf> {
    let parent = track_file_path.parent()?;
    let stem = track_file_path.file_stem()?.to_str()?;
    if stem.is_empty() {
        return None;
    }

    for ext in ["lrc", "LRC"] {
        let candidate = parent.join(format!("{stem}.{ext}"));
        if candidate.is_file() && !is_ignorable_junk_file(&candidate) {
            return Some(candidate);
        }
    }

    // Avoid enumerating flat `dap_cache` directories with unrelated cached tracks.
    if is_dap_cache_dir(parent) {
        return None;
    }

    let target_name = format!("{stem}.lrc");
    if let Ok(entries) = fs::read_dir(parent) {
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                if !is_junk_filename(name)
                    && name.eq_ignore_ascii_case(&target_name)
                    && !has_appledouble_magic(&path)
                {
                    return Some(path);
                }
            }
        }
    }

    None
}

fn probe_embedded_lyrics(track_file_path: &Path) -> Option<(Vec<LyricLine>, Option<String>)> {
    if !track_file_path.is_file() || is_ignorable_junk_file(track_file_path) {
        return None;
    }

    if let Some(found) = probe_lofty_embedded_lyrics(track_file_path) {
        return Some(found);
    }

    if is_dsf_file(track_file_path) {
        return probe_dsf_trailing_id3_lyrics(track_file_path);
    }

    None
}

fn probe_lofty_embedded_lyrics(track_file_path: &Path) -> Option<(Vec<LyricLine>, Option<String>)> {
    let options = ParseOptions::new()
        .read_properties(false)
        .read_cover_art(false);

    let mut probe = Probe::open(track_file_path).ok()?.options(options);
    if probe.file_type().is_none() {
        probe = probe.guess_file_type().ok()?;
    }
    let tagged = probe.read().ok()?;

    let mut plain_fallback: Option<String> = None;
    let primary = tagged.primary_tag();

    if let Some(tag) = primary {
        if let Some((synced, plain)) = extract_lyrics_from_tag(tag) {
            if !synced.is_empty() {
                return Some((synced, None));
            }
            if plain_fallback.is_none() {
                plain_fallback = plain;
            }
        }
    }

    for tag in tagged.tags() {
        if matches!(primary, Some(p) if std::ptr::eq(p, tag)) {
            continue;
        }
        if let Some((synced, plain)) = extract_lyrics_from_tag(tag) {
            if !synced.is_empty() {
                return Some((synced, None));
            }
            if plain_fallback.is_none() {
                plain_fallback = plain;
            }
        }
    }

    plain_fallback.map(|plain| (Vec::new(), Some(plain)))
}

fn is_dsf_file(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("dsf"))
}

/// Read the raw trailing ID3v2 chunk pointed to by a Sony `.dsf` file's `metadata_pointer`
/// (`header[20..28]`, little-endian u64).
fn read_dsf_trailing_id3v2_bytes(path: &Path) -> Option<Vec<u8>> {
    if !is_dsf_file(path) {
        return None;
    }
    let mut file = File::open(path).ok()?;
    let file_len = file.metadata().ok()?.len();
    if file_len < 28 {
        return None;
    }

    let mut header = [0u8; 28];
    file.read_exact(&mut header).ok()?;
    if &header[0..4] != b"DSD " {
        return None;
    }

    let metadata_pointer = u64::from_le_bytes(header[20..28].try_into().ok()?);
    if metadata_pointer < 28 || metadata_pointer >= file_len {
        return None;
    }

    let trailer_len = file_len - metadata_pointer;
    if !(10..=MAX_DSF_ID3_BYTES).contains(&trailer_len) {
        return None;
    }

    file.seek(SeekFrom::Start(metadata_pointer)).ok()?;
    let mut buf = vec![0u8; trailer_len as usize];
    file.read_exact(&mut buf).ok()?;
    if !buf.starts_with(b"ID3") {
        return None;
    }
    Some(buf)
}

fn parse_dsf_id3v2_tag(id3_bytes: &[u8]) -> Option<Tag> {
    let mut parse_buf = Vec::with_capacity(id3_bytes.len() + 128);
    parse_buf.extend_from_slice(id3_bytes);
    parse_buf.resize(id3_bytes.len() + 128, 0u8);

    let tagged = Probe::with_file_type(Cursor::new(&parse_buf), FileType::Mpeg)
        .options(ParseOptions::new().read_properties(false).read_cover_art(true))
        .read()
        .ok()?;

    tagged
        .tag(TagType::Id3v2)
        .cloned()
        .or_else(|| tagged.primary_tag().cloned())
        .or_else(|| tagged.first_tag().cloned())
}

fn probe_dsf_trailing_id3_lyrics(path: &Path) -> Option<(Vec<LyricLine>, Option<String>)> {
    let id3_bytes = read_dsf_trailing_id3v2_bytes(path)?;
    if let Some(parsed) = parse_id3v2_lyrics_from_bytes(&id3_bytes) {
        return Some(parsed);
    }
    let tag = parse_dsf_id3v2_tag(&id3_bytes)?;
    extract_lyrics_from_tag(&tag)
}

fn decode_synchsafe_u32(bytes: &[u8]) -> u32 {
    ((bytes[0] as u32 & 0x7F) << 21)
        | ((bytes[1] as u32 & 0x7F) << 14)
        | ((bytes[2] as u32 & 0x7F) << 7)
        | (bytes[3] as u32 & 0x7F)
}

fn undo_id3_unsync(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len());
    let mut i = 0;
    while i < data.len() {
        out.push(data[i]);
        if data[i] == 0xFF && i + 1 < data.len() && data[i + 1] == 0x00 {
            i += 2;
        } else {
            i += 1;
        }
    }
    out
}

fn decode_id3_frame_size(major: u8, size_bytes: &[u8], body: &[u8], data_start: usize) -> usize {
    let raw_be = u32::from_be_bytes([size_bytes[0], size_bytes[1], size_bytes[2], size_bytes[3]])
        as usize;
    if major != 4 {
        return raw_be;
    }
    if (size_bytes[0] | size_bytes[1] | size_bytes[2] | size_bytes[3]) & 0x80 != 0 {
        return raw_be;
    }
    let synch = decode_synchsafe_u32(size_bytes) as usize;
    if synch == raw_be {
        return synch;
    }
    let synch_ok = data_start.checked_add(synch).is_some_and(|end| {
        end == body.len()
            || (end < body.len()
                && (body[end] == 0
                    || body[end].is_ascii_uppercase()
                    || body[end].is_ascii_digit()))
    });
    if synch_ok {
        synch
    } else {
        raw_be
    }
}

fn split_id3_nul_terminated(encoding: u8, data: &[u8]) -> Option<(&[u8], &[u8])> {
    match encoding {
        1 | 2 => {
            let mut i = 0;
            while i + 1 < data.len() {
                if data[i] == 0 && data[i + 1] == 0 {
                    return Some((&data[..i], &data[i + 2..]));
                }
                i += 2;
            }
            None
        }
        _ => {
            let pos = data.iter().position(|&b| b == 0)?;
            Some((&data[..pos], &data[pos + 1..]))
        }
    }
}

fn trim_trailing_utf16_nuls(mut raw: &[u8]) -> &[u8] {
    while raw.len() >= 2 && raw[raw.len() - 2] == 0 && raw[raw.len() - 1] == 0 {
        raw = &raw[..raw.len() - 2];
    }
    raw
}

fn trim_trailing_ascii_nuls(mut raw: &[u8]) -> &[u8] {
    while let Some(&0) = raw.last() {
        raw = &raw[..raw.len() - 1];
    }
    raw
}

fn decode_id3_text_bytes(encoding: u8, raw: &[u8], bom_hint: Option<&[u8]>) -> String {
    match encoding {
        1 => {
            let trimmed = trim_trailing_utf16_nuls(raw);
            if trimmed.is_empty() {
                return String::new();
            }
            if trimmed.starts_with(&[0xFF, 0xFE]) || trimmed.starts_with(&[0xFE, 0xFF]) {
                return decode_text_bytes_auto(trimmed);
            }
            if bom_hint.is_some_and(|h| h.starts_with(&[0xFE, 0xFF])) {
                let (decoded, _, _) = UTF_16BE.decode(trimmed);
                decoded.into_owned()
            } else {
                let (decoded, _, _) = UTF_16LE.decode(trimmed);
                decoded.into_owned()
            }
        }
        2 => {
            let trimmed = trim_trailing_utf16_nuls(raw);
            if trimmed.is_empty() {
                return String::new();
            }
            if trimmed.starts_with(&[0xFF, 0xFE]) || trimmed.starts_with(&[0xFE, 0xFF]) {
                decode_text_bytes_auto(trimmed)
            } else {
                let (decoded, _, _) = UTF_16BE.decode(trimmed);
                decoded.into_owned()
            }
        }
        3 => {
            let trimmed = trim_trailing_ascii_nuls(raw);
            decode_text_bytes_auto(trimmed)
        }
        _ => {
            // ID3v2 encoding 0: ISO-8859-1 per spec, frequently UTF-8 / GB18030 / Shift-JIS in CJK rips.
            let trimmed = trim_trailing_ascii_nuls(raw);
            if trimmed.is_empty() {
                return String::new();
            }
            if trimmed.starts_with(&[0xEF, 0xBB, 0xBF])
                || trimmed.starts_with(&[0xFF, 0xFE])
                || trimmed.starts_with(&[0xFE, 0xFF])
                || std::str::from_utf8(trimmed).is_ok()
            {
                return decode_text_bytes_auto(trimmed);
            }
            let (_, _, gb_had_errors) = GB18030.decode(trimmed);
            let (_, _, sjis_had_errors) = SHIFT_JIS.decode(trimmed);
            if gb_had_errors && sjis_had_errors {
                // True ISO-8859-1 accented bytes (e.g. `café`)
                trimmed.iter().map(|&b| b as char).collect()
            } else {
                decode_text_bytes_auto(trimmed)
            }
        }
    }
}

fn extract_id3_uslt_lyrics(payload: &[u8]) -> Option<(Vec<LyricLine>, Option<String>)> {
    if payload.len() < 5 {
        return None;
    }
    let encoding = payload[0];
    let rest = &payload[4..]; // skip encoding (1 byte) + language (3 bytes)
    let (desc_hint, text_bytes) = match split_id3_nul_terminated(encoding, rest) {
        Some((desc, text)) => (Some(desc), text),
        None => (None, rest),
    };
    let decoded = decode_id3_text_bytes(encoding, text_bytes, desc_hint);
    let cleaned = sanitize_embedded_lyric_text(&decoded, false);
    if cleaned.is_empty() {
        return None;
    }
    let (synced, plain) = parse_lrc_text(&cleaned);
    if !synced.is_empty() || plain.is_some() {
        Some((synced, plain))
    } else {
        None
    }
}

fn extract_id3_txxx_lyrics(payload: &[u8]) -> Option<(Vec<LyricLine>, Option<String>)> {
    if payload.len() < 2 {
        return None;
    }
    let encoding = payload[0];
    let (desc_bytes, val_bytes) = split_id3_nul_terminated(encoding, &payload[1..])?;
    let desc = decode_id3_text_bytes(encoding, desc_bytes, None);
    let desc_trimmed = desc.trim();

    let is_unsynced_key = desc_trimmed.eq_ignore_ascii_case("UNSYNCEDLYRICS")
        || desc_trimmed.eq_ignore_ascii_case("UNSYNCED LYRICS");
    let is_lyrics_key = is_unsynced_key
        || desc_trimmed.eq_ignore_ascii_case("LYRICS")
        || desc_trimmed.eq_ignore_ascii_case("SYNCEDLYRICS")
        || desc_trimmed.eq_ignore_ascii_case("SYNCED LYRICS")
        || desc_trimmed.eq_ignore_ascii_case("LYRICS_SYNCED")
        || desc_trimmed.eq_ignore_ascii_case("LRC");

    if !is_lyrics_key {
        return None;
    }

    let decoded = decode_id3_text_bytes(encoding, val_bytes, Some(desc_bytes));
    let cleaned = sanitize_embedded_lyric_text(&decoded, is_unsynced_key);
    if cleaned.is_empty() {
        return None;
    }
    let (synced, plain) = parse_lrc_text(&cleaned);
    if !synced.is_empty() || plain.is_some() {
        Some((synced, plain))
    } else {
        None
    }
}

/// Safely parse `USLT` / `TXXX` (`LYRICS`, `UNSYNCEDLYRICS`, `SYNCEDLYRICS`, `LRC`) frames
/// directly from a raw ID3v2.2 / ID3v2.3 / ID3v2.4 chunk.
fn parse_id3v2_lyrics_from_bytes(id3_bytes: &[u8]) -> Option<(Vec<LyricLine>, Option<String>)> {
    if id3_bytes.len() < 10 || &id3_bytes[0..3] != b"ID3" {
        return None;
    }
    let major = id3_bytes[3];
    let flags = id3_bytes[5];
    if (id3_bytes[6] | id3_bytes[7] | id3_bytes[8] | id3_bytes[9]) & 0x80 != 0 {
        return None;
    }

    let tag_body_size = decode_synchsafe_u32(&id3_bytes[6..10]) as usize;
    let raw_end = 10usize.saturating_add(tag_body_size).min(id3_bytes.len());
    let raw_body = &id3_bytes[10..raw_end];

    let body: Cow<'_, [u8]> = if major <= 3 && (flags & 0x80) != 0 {
        Cow::Owned(undo_id3_unsync(raw_body))
    } else {
        Cow::Borrowed(raw_body)
    };

    let mut pos = 0usize;
    if (flags & 0x40) != 0 && major == 3 && body.len() >= 4 {
        let ext_sz = u32::from_be_bytes([body[0], body[1], body[2], body[3]]) as usize;
        if let Some(next) = 4usize.checked_add(ext_sz) {
            if next <= body.len() {
                pos = next;
            }
        }
    } else if (flags & 0x40) != 0
        && major == 4
        && body.len() >= 4
        && (body[0] | body[1] | body[2] | body[3]) & 0x80 == 0
    {
        let ext_sz = decode_synchsafe_u32(&body[0..4]) as usize;
        if ext_sz >= 6 && ext_sz <= body.len() {
            pos = ext_sz;
        }
    }

    let mut plain_fallback: Option<String> = None;

    if major == 2 {
        while pos + 6 <= body.len() {
            let fid = &body[pos..pos + 3];
            if fid[0] == 0
                || !fid
                    .iter()
                    .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
            {
                break;
            }
            let frame_size = ((body[pos + 3] as usize) << 16)
                | ((body[pos + 4] as usize) << 8)
                | (body[pos + 5] as usize);
            if frame_size == 0 {
                break;
            }
            let data_start = pos + 6;
            let Some(data_end) = data_start.checked_add(frame_size) else {
                break;
            };
            if data_end > body.len() {
                break;
            }
            pos = data_end;

            let extracted = match fid {
                b"ULT" => extract_id3_uslt_lyrics(&body[data_start..data_end]),
                b"TXX" => extract_id3_txxx_lyrics(&body[data_start..data_end]),
                _ => None,
            };
            if let Some((synced, plain)) = extracted {
                if !synced.is_empty() {
                    return Some((synced, None));
                }
                if plain_fallback.is_none() {
                    plain_fallback = plain;
                }
            }
        }
    } else if major == 3 || major == 4 {
        while pos + 10 <= body.len() {
            let fid = &body[pos..pos + 4];
            if fid[0] == 0
                || !fid
                    .iter()
                    .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
            {
                break;
            }
            let frame_size =
                decode_id3_frame_size(major, &body[pos + 4..pos + 8], body.as_ref(), pos + 10);
            if frame_size == 0 {
                break;
            }
            let flags_lo = body[pos + 9];
            let data_start = pos + 10;
            let Some(data_end) = data_start.checked_add(frame_size) else {
                break;
            };
            if data_end > body.len() {
                break;
            }
            pos = data_end;

            if (major == 3 && (flags_lo & 0xC0) != 0) || (major == 4 && (flags_lo & 0x0C) != 0) {
                continue;
            }

            let raw_payload = &body[data_start..data_end];
            let frame_buf: Cow<'_, [u8]> =
                if major == 4 && ((flags_lo & 0x02) != 0 || (flags & 0x80) != 0) {
                    Cow::Owned(undo_id3_unsync(raw_payload))
                } else {
                    Cow::Borrowed(raw_payload)
                };
            let mut payload = frame_buf.as_ref();

            if major == 3 && (flags_lo & 0x20) != 0 {
                if payload.is_empty() {
                    continue;
                }
                payload = &payload[1..];
            } else if major == 4 {
                if (flags_lo & 0x40) != 0 {
                    if payload.is_empty() {
                        continue;
                    }
                    payload = &payload[1..];
                }
                if (flags_lo & 0x01) != 0 {
                    if payload.len() < 4 {
                        continue;
                    }
                    payload = &payload[4..];
                }
            }

            let extracted = match fid {
                b"USLT" => extract_id3_uslt_lyrics(payload),
                b"TXXX" => extract_id3_txxx_lyrics(payload),
                _ => None,
            };
            if let Some((synced, plain)) = extracted {
                if !synced.is_empty() {
                    return Some((synced, None));
                }
                if plain_fallback.is_none() {
                    plain_fallback = plain;
                }
            }
        }
    }

    plain_fallback.map(|plain| (Vec::new(), Some(plain)))
}

fn find_dap_cache_root(track_file_path: &Path) -> Option<PathBuf> {
    let mut cur = track_file_path.parent();
    while let Some(dir) = cur {
        if dir
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|name| name.eq_ignore_ascii_case("dap_cache"))
        {
            return Some(dir.to_path_buf());
        }
        cur = dir.parent();
    }
    None
}

fn is_dap_cache_dir(dir: &Path) -> bool {
    dir.components().any(|comp| {
        matches!(
            comp,
            Component::Normal(name)
                if name.to_str().is_some_and(|s| s.eq_ignore_ascii_case("dap_cache"))
        )
    })
}

fn is_dap_cache_track(track_file_path: &Path) -> bool {
    find_dap_cache_root(track_file_path).is_some()
}

fn md5_hex(bytes: &[u8]) -> String {
    let mut hasher = Md5::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}

fn strip_verbatim_path(path: &Path) -> PathBuf {
    let raw = path.to_string_lossy();
    if let Some(rest) = raw.strip_prefix(r"\\?\") {
        if rest
            .as_bytes()
            .get(..4)
            .is_some_and(|p| p.eq_ignore_ascii_case(b"UNC\\"))
        {
            if let Some(unc_tail) = rest.get(4..) {
                return PathBuf::from(format!(r"\\{unc_tail}"));
            }
        }
        return PathBuf::from(rest);
    }
    path.to_path_buf()
}

fn detect_valid_image_magic(bytes: &[u8]) -> Option<&'static str> {
    if bytes.len() < 16 || bytes.len() > MAX_EMBEDDED_BOOKLET_IMAGE_BYTES {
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

fn booklet_picture_rank_and_label(pic_type: PictureType) -> Option<(u8, &'static str)> {
    match pic_type {
        PictureType::Leaflet => Some((0, "leaflet")),
        PictureType::CoverBack => Some((1, "back_cover")),
        PictureType::Media => Some((2, "media")),
        PictureType::Illustration => Some((3, "illustration")),
        PictureType::LeadArtist | PictureType::Artist | PictureType::Band => Some((4, "artist")),
        PictureType::RecordingLocation
        | PictureType::DuringRecording
        | PictureType::DuringPerformance => Some((5, "recording")),
        _ => None,
    }
}

fn collect_embedded_booklet_candidates(
    tags: &[&Tag],
) -> Vec<(u8, &'static str, &'static str, Vec<u8>)> {
    let mut seen_hashes: HashSet<String> = HashSet::new();
    let mut candidates: Vec<(u8, &'static str, &'static str, Vec<u8>)> = Vec::new();

    for tag in tags {
        for pic in tag.pictures() {
            if candidates.len() >= MAX_EMBEDDED_BOOKLET_IMAGES {
                break;
            }
            let Some((rank, label)) = booklet_picture_rank_and_label(pic.pic_type()) else {
                continue;
            };
            let data = pic.data();
            let Some(ext) = detect_valid_image_magic(data) else {
                continue;
            };
            if !seen_hashes.insert(md5_hex(data)) {
                continue;
            }
            candidates.push((rank, label, ext, data.to_vec()));
        }
    }

    candidates.sort_by_key(|(rank, _, _, _)| *rank);
    candidates
}

fn resolve_dap_booklet_cache_dir(track_file_path: &Path) -> PathBuf {
    let size_bytes = fs::metadata(track_file_path).map(|m| m.len()).unwrap_or(0);
    let key = format!("{}|{}", normalized_dedup_key(track_file_path), size_bytes);
    let hash = md5_hex(key.as_bytes());

    let base_data_dir = find_dap_cache_root(track_file_path)
        .and_then(|cache_root| cache_root.parent().map(strip_verbatim_path))
        .unwrap_or_else(crate::db::Database::default_data_dir);

    base_data_dir
        .join("dap_covers")
        .join("booklets")
        .join(hash)
}

/// Extract embedded supplemental liner-note / booklet pictures (skipping `CoverFront`) from a
/// cached portable-player track into `%LOCALAPPDATA%\HiResDesk\dap_covers\booklets\<hash>\`.
fn extract_embedded_booklet_images(track_file_path: &Path) -> Vec<BookletImageItem> {
    if !track_file_path.is_file() || is_ignorable_junk_file(track_file_path) {
        return Vec::new();
    }

    let mut candidates = Vec::new();

    let options = ParseOptions::new()
        .read_properties(false)
        .read_cover_art(true);
    if let Ok(probe) = Probe::open(track_file_path) {
        let probe = probe.options(options);
        let ready_probe = if probe.file_type().is_none() {
            probe.guess_file_type().ok()
        } else {
            Some(probe)
        };
        if let Some(Ok(tagged)) = ready_probe.map(Probe::read) {
            let mut ordered_tags: Vec<&Tag> = Vec::new();
            let primary = tagged.primary_tag();
            if let Some(tag) = primary {
                ordered_tags.push(tag);
            }
            for tag in tagged.tags() {
                if matches!(primary, Some(p) if std::ptr::eq(p, tag)) {
                    continue;
                }
                ordered_tags.push(tag);
            }
            candidates = collect_embedded_booklet_candidates(&ordered_tags);
        }
    }

    if candidates.is_empty() && is_dsf_file(track_file_path) {
        if let Some(id3_bytes) = read_dsf_trailing_id3v2_bytes(track_file_path) {
            if let Some(tag) = parse_dsf_id3v2_tag(&id3_bytes) {
                candidates = collect_embedded_booklet_candidates(&[&tag]);
            }
        }
    }

    if candidates.is_empty() {
        return Vec::new();
    }

    let booklet_dir = resolve_dap_booklet_cache_dir(track_file_path);
    if fs::create_dir_all(&booklet_dir).is_err() {
        return Vec::new();
    }

    let mut items = Vec::with_capacity(candidates.len());
    for (idx, (_, label, ext, bytes)) in candidates.into_iter().enumerate() {
        let file_name = format!("{:02}_{}.{ext}", idx + 1, label);
        let dest_path = booklet_dir.join(&file_name);
        let size_bytes = bytes.len() as u64;

        let already_cached = fs::metadata(&dest_path)
            .map(|m| m.is_file() && m.len() == size_bytes)
            .unwrap_or(false);
        if !already_cached && fs::write(&dest_path, &bytes).is_err() {
            continue;
        }

        items.push(BookletImageItem {
            path: dest_path.to_string_lossy().into_owned(),
            file_name,
            size_bytes,
        });
    }

    items
}

fn extract_lyrics_from_tag(tag: &Tag) -> Option<(Vec<LyricLine>, Option<String>)> {
    let mut plain_fallback: Option<String> = None;

    for raw in tag.get_strings(&ItemKey::Lyrics) {
        let cleaned = sanitize_embedded_lyric_text(raw, false);
        if cleaned.is_empty() {
            continue;
        }
        let (synced, plain) = parse_lrc_text(&cleaned);
        if !synced.is_empty() {
            return Some((synced, None));
        }
        if plain_fallback.is_none() {
            plain_fallback = plain;
        }
    }

    for item in tag.items() {
        let ItemKey::Unknown(key) = item.key() else {
            continue;
        };
        let is_unsynced_key = key.eq_ignore_ascii_case("UNSYNCEDLYRICS")
            || key.eq_ignore_ascii_case("UNSYNCED LYRICS");
        let is_synced_key = key.eq_ignore_ascii_case("LYRICS")
            || key.eq_ignore_ascii_case("SYNCEDLYRICS")
            || key.eq_ignore_ascii_case("SYNCED LYRICS")
            || key.eq_ignore_ascii_case("LYRICS_SYNCED")
            || key.eq_ignore_ascii_case("LRC");

        if !is_unsynced_key && !is_synced_key {
            continue;
        }

        let Some(raw) = item.value().text() else {
            continue;
        };
        let cleaned = sanitize_embedded_lyric_text(raw, is_unsynced_key);
        if cleaned.is_empty() {
            continue;
        }
        let (synced, plain) = parse_lrc_text(&cleaned);
        if !synced.is_empty() {
            return Some((synced, None));
        }
        if plain_fallback.is_none() {
            plain_fallback = plain;
        }
    }

    plain_fallback.map(|plain| (Vec::new(), Some(plain)))
}

fn sanitize_embedded_lyric_text(raw: &str, strip_lang_prefix: bool) -> String {
    let without_nuls = raw.replace('\0', "");
    let mut text = without_nuls.strip_prefix('\u{FEFF}').unwrap_or(&without_nuls);

    // Some Vorbis taggers store `UNSYNCEDLYRICS` with an ISO-639-2 prefix like `eng||...` / `xxx||...`.
    if strip_lang_prefix {
        let bytes = text.as_bytes();
        if bytes.len() >= 5
            && bytes[0].is_ascii_alphabetic()
            && bytes[1].is_ascii_alphabetic()
            && bytes[2].is_ascii_alphabetic()
            && bytes[3] == b'|'
            && bytes[4] == b'|'
        {
            text = &text[5..];
        }
    }

    text.trim().to_string()
}

fn is_booklet_subdir_name(name: &str) -> bool {
    let trimmed = name.trim();
    BOOKLET_SUBDIR_NAMES
        .iter()
        .any(|cand| cand.eq_ignore_ascii_case(trimmed))
}

fn is_booklet_image_ext(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| {
            BOOKLET_IMAGE_EXTENSIONS
                .iter()
                .any(|cand| cand.eq_ignore_ascii_case(ext))
        })
        .unwrap_or(false)
}

fn is_booklet_pdf_ext(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("pdf"))
}

fn has_pdf_magic(path: &Path) -> bool {
    let Ok(mut file) = File::open(path) else {
        return false;
    };
    let mut magic = [0u8; 5];
    file.read_exact(&mut magic).is_ok() && magic == PDF_MAGIC
}

fn is_junk_directory_name(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "__macosx" | ".spotlight-v100" | ".trashes" | ".fseventsd" | ".temporaryitems"
    )
}

fn is_junk_filename(name: &str) -> bool {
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

fn has_appledouble_magic(path: &Path) -> bool {
    let Ok(mut file) = File::open(path) else {
        return false;
    };
    let mut magic = [0u8; 4];
    file.read_exact(&mut magic).is_ok() && magic == APPLEDOUBLE_MAGIC
}

fn is_ignorable_junk_file(path: &Path) -> bool {
    if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
        if is_junk_filename(name) {
            return true;
        }
    }
    has_appledouble_magic(path)
}

fn normalized_dedup_key(path: &Path) -> String {
    let resolved = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let raw = resolved.to_string_lossy();
    let stripped = raw.strip_prefix(r"\\?\").unwrap_or(&raw);
    let slash = stripped.replace('\\', "/");
    #[cfg(windows)]
    {
        slash.to_ascii_lowercase()
    }
    #[cfg(not(windows))]
    {
        slash
    }
}

/// Natural lexicographical comparison (case-insensitive text, arbitrary-precision numeric runs)
/// forming a strict total order suitable for `slice::sort_by`.
fn natural_cmp(a: &str, b: &str) -> Ordering {
    let mut rem_a = a;
    let mut rem_b = b;

    while !rem_a.is_empty() && !rem_b.is_empty() {
        let a_digit = rem_a.as_bytes()[0].is_ascii_digit();
        let b_digit = rem_b.as_bytes()[0].is_ascii_digit();

        if a_digit && b_digit {
            let a_end = rem_a
                .bytes()
                .position(|byte| !byte.is_ascii_digit())
                .unwrap_or(rem_a.len());
            let b_end = rem_b
                .bytes()
                .position(|byte| !byte.is_ascii_digit())
                .unwrap_or(rem_b.len());

            let trim_a = rem_a[..a_end].trim_start_matches('0');
            let trim_b = rem_b[..b_end].trim_start_matches('0');

            let cmp = trim_a
                .len()
                .cmp(&trim_b.len())
                .then_with(|| trim_a.cmp(trim_b));
            if cmp != Ordering::Equal {
                return cmp;
            }

            rem_a = &rem_a[a_end..];
            rem_b = &rem_b[b_end..];
        } else {
            let mut chars_a = rem_a.chars();
            let mut chars_b = rem_b.chars();
            let (Some(ca), Some(cb)) = (chars_a.next(), chars_b.next()) else {
                break;
            };

            let cmp = ca.to_lowercase().cmp(cb.to_lowercase());
            if cmp != Ordering::Equal {
                return cmp;
            }

            rem_a = chars_a.as_str();
            rem_b = chars_b.as_str();
        }
    }

    rem_b
        .is_empty()
        .cmp(&rem_a.is_empty())
        .then_with(|| a.cmp(b))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn write_test_flac_with_lyrics(path: &Path, lyrics: &str) {
        let mut buf = Vec::new();
        buf.extend_from_slice(b"fLaC");

        // Block 0: STREAMINFO (not last, 34 bytes)
        buf.push(0x00);
        buf.extend_from_slice(&[0x00, 0x00, 34]);
        buf.extend_from_slice(&4096u16.to_be_bytes());
        buf.extend_from_slice(&4096u16.to_be_bytes());
        buf.extend_from_slice(&[0u8; 6]);
        let sample_rate: u64 = 44_100;
        let channels: u64 = 2;
        let bits_per_sample: u64 = 16;
        let total_samples: u64 = 44_100;
        let packed = (sample_rate << 44)
            | ((channels - 1) << 41)
            | ((bits_per_sample - 1) << 36)
            | total_samples;
        buf.extend_from_slice(&packed.to_be_bytes());
        buf.extend_from_slice(&[0u8; 16]);

        // Block 4: VORBIS_COMMENT (last block = 0x80 | 0x04)
        let vendor = b"HiResDesk";
        let comment = format!("LYRICS={lyrics}");
        let mut vc = Vec::new();
        vc.extend_from_slice(&(vendor.len() as u32).to_le_bytes());
        vc.extend_from_slice(vendor);
        vc.extend_from_slice(&1u32.to_le_bytes());
        vc.extend_from_slice(&(comment.len() as u32).to_le_bytes());
        vc.extend_from_slice(comment.as_bytes());

        let vc_len = vc.len();
        buf.push(0x84);
        buf.push(((vc_len >> 16) & 0xFF) as u8);
        buf.push(((vc_len >> 8) & 0xFF) as u8);
        buf.push((vc_len & 0xFF) as u8);
        buf.extend_from_slice(&vc);

        let mut file = File::create(path).expect("create test flac");
        file.write_all(&buf).expect("write test flac");
    }

    #[test]
    fn decode_text_bytes_auto_handles_boms_utf8_gb18030_and_shift_jis() {
        let mut utf8_bom = vec![0xEF, 0xBB, 0xBF];
        utf8_bom.extend_from_slice("月光奏鸣曲".as_bytes());
        assert_eq!(decode_text_bytes_auto(&utf8_bom), "月光奏鸣曲");

        let sample = "高解析无损音乐";
        let mut utf16le = vec![0xFF, 0xFE];
        for unit in sample.encode_utf16() {
            utf16le.extend_from_slice(&unit.to_le_bytes());
        }
        assert_eq!(decode_text_bytes_auto(&utf16le), sample);

        let mut utf16be = vec![0xFE, 0xFF];
        for unit in sample.encode_utf16() {
            utf16be.extend_from_slice(&unit.to_be_bytes());
        }
        assert_eq!(decode_text_bytes_auto(&utf16be), sample);

        assert_eq!(
            decode_text_bytes_auto("Pure UTF-8 歌词".as_bytes()),
            "Pure UTF-8 歌词"
        );

        let (gb_bytes, _, _) = GB18030.encode("[00:12.34]渡口 - 蔡琴");
        assert_eq!(decode_text_bytes_auto(&gb_bytes), "[00:12.34]渡口 - 蔡琴");

        let (sjis_bytes, _, _) = SHIFT_JIS.encode("[00:15.00]さくら舞い散る夜の空へ");
        assert_eq!(
            decode_text_bytes_auto(&sjis_bytes),
            "[00:15.00]さくら舞い散る夜の空へ"
        );
    }

    #[test]
    fn parse_lrc_text_handles_offsets_multi_timestamps_and_sorting() {
        let raw = "\u{FEFF}[ti:Demo Track]\n\
                   [ar:Demo Artist]\n\
                   [al:Demo Album]\n\
                   [by:HiResDesk]\n\
                   [offset:+500]\n\
                   [00:12.34][01:45.67]Chorus line\n\
                   [00:08:50]First line\n\
                   [00:20.125]<00:20.125>Enhanced <00:20.600>line\n\
                   [00:00.20]Clamped intro\n";

        let (synced, plain) = parse_lrc_text(raw);
        assert!(plain.is_none());
        assert_eq!(synced.len(), 5);
        assert_eq!(synced[0].time_secs, 0.0);
        assert_eq!(synced[0].text, "Clamped intro");
        assert_eq!(synced[1].time_secs, 8.0);
        assert_eq!(synced[1].text, "First line");
        assert_eq!(synced[2].time_secs, 11.84);
        assert_eq!(synced[2].text, "Chorus line");
        assert_eq!(synced[3].time_secs, 19.625);
        assert_eq!(synced[3].text, "Enhanced line");
        assert_eq!(synced[4].time_secs, 105.17);
        assert_eq!(synced[4].text, "Chorus line");
    }

    #[test]
    fn parse_lrc_text_falls_back_to_plain_lyrics_when_no_timestamps() {
        let raw = "[ti:Unstamped]\n\nVerse 1\nLine A\n\n[Chorus]\nLine B\n\n";
        let (synced, plain) = parse_lrc_text(raw);
        assert!(synced.is_empty());
        assert_eq!(
            plain.as_deref(),
            Some("Verse 1\nLine A\n\n[Chorus]\nLine B")
        );

        let only_headers = "[ti:Only Headers]\n[ar:Nobody]\n";
        let (synced_empty, plain_empty) = parse_lrc_text(only_headers);
        assert!(synced_empty.is_empty());
        assert!(plain_empty.is_none());
    }

    #[test]
    fn scan_booklet_images_filters_junk_small_files_and_sorts_naturally() {
        let dir = tempdir().expect("tempdir");
        let root = dir.path();
        let scans = root.join("Scans");
        let nested = scans.join("Booklet");
        let too_deep = nested.join("Deep");
        let ignored_dir = root.join("Bonus");

        fs::create_dir_all(&too_deep).unwrap();
        fs::create_dir_all(&ignored_dir).unwrap();

        let valid_payload = vec![0xFFu8; 6 * 1024];
        let small_payload = vec![0xFFu8; 2 * 1024];
        let mut appledouble_payload = vec![0x00, 0x05, 0x16, 0x07];
        appledouble_payload.resize(6 * 1024, 0x11);

        fs::write(root.join("cover.jpg"), &valid_payload).unwrap();
        fs::write(root.join("tiny.png"), &small_payload).unwrap();
        fs::write(root.join("._cover.jpg"), &valid_payload).unwrap();
        fs::write(root.join("spoof.jpg"), &appledouble_payload).unwrap();
        fs::write(root.join("notes.txt"), &valid_payload).unwrap();

        fs::write(scans.join("Page 10.png"), &valid_payload).unwrap();
        fs::write(scans.join("Page 2.png"), &valid_payload).unwrap();
        fs::write(scans.join("Page 1.webp"), &valid_payload).unwrap();
        fs::write(nested.join("liner_1.jpeg"), &valid_payload).unwrap();
        fs::write(too_deep.join("ignored_deep.jpg"), &valid_payload).unwrap();
        fs::write(ignored_dir.join("ignored_other.jpg"), &valid_payload).unwrap();

        let items = scan_booklet_images(root);
        let names: Vec<&str> = items.iter().map(|item| item.file_name.as_str()).collect();
        assert_eq!(
            names,
            vec![
                "cover.jpg",
                "liner_1.jpeg",
                "Page 1.webp",
                "Page 2.png",
                "Page 10.png",
            ]
        );
    }

    #[test]
    fn load_track_media_assets_prefers_lrc_then_falls_back_to_embedded() {
        let dir = tempdir().expect("tempdir");
        let root = dir.path();
        let scans = root.join("Artwork");
        fs::create_dir_all(&scans).unwrap();
        fs::write(scans.join("01.jpg"), vec![0xAAu8; 6 * 1024]).unwrap();

        let track_path = root.join("01. Test Track.flac");
        write_test_flac_with_lyrics(&track_path, "[00:05.00]Embedded line");

        // Without sibling .lrc -> loads embedded lyrics + booklet images
        let embedded_assets = load_track_media_assets("trk-1", &track_path, Some(root));
        assert_eq!(embedded_assets.track_id, "trk-1");
        assert_eq!(embedded_assets.lyric_source.as_deref(), Some("embedded"));
        assert_eq!(embedded_assets.synced_lyrics.len(), 1);
        assert_eq!(embedded_assets.synced_lyrics[0].time_secs, 5.0);
        assert_eq!(embedded_assets.synced_lyrics[0].text, "Embedded line");
        assert_eq!(embedded_assets.booklet_images.len(), 1);

        // With sibling .lrc -> prefers .lrc file over embedded lyrics
        let lrc_path = root.join("01. Test Track.lrc");
        fs::write(&lrc_path, "[00:02.50]External LRC line").unwrap();

        let lrc_assets = load_track_media_assets("trk-1", &track_path, None);
        assert_eq!(lrc_assets.lyric_source.as_deref(), Some("lrcFile"));
        assert_eq!(lrc_assets.synced_lyrics.len(), 1);
        assert_eq!(lrc_assets.synced_lyrics[0].time_secs, 2.5);
        assert_eq!(lrc_assets.synced_lyrics[0].text, "External LRC line");
        assert_eq!(lrc_assets.booklet_images.len(), 1);
    }

    fn write_test_flac_with_lyrics_and_pictures(
        path: &Path,
        lyrics: &str,
        pictures: &[(u32, &str, &[u8])],
    ) {
        let mut buf = Vec::new();
        buf.extend_from_slice(b"fLaC");

        // Block 0: STREAMINFO (not last, 34 bytes)
        buf.push(0x00);
        buf.extend_from_slice(&[0x00, 0x00, 34]);
        buf.extend_from_slice(&4096u16.to_be_bytes());
        buf.extend_from_slice(&4096u16.to_be_bytes());
        buf.extend_from_slice(&[0u8; 6]);
        let sample_rate: u64 = 96_000;
        let channels: u64 = 2;
        let bits_per_sample: u64 = 24;
        let total_samples: u64 = 96_000;
        let packed = (sample_rate << 44)
            | ((channels - 1) << 41)
            | ((bits_per_sample - 1) << 36)
            | total_samples;
        buf.extend_from_slice(&packed.to_be_bytes());
        buf.extend_from_slice(&[0u8; 16]);

        // Block 4: VORBIS_COMMENT
        let vendor = b"HiResDesk";
        let comment = format!("LYRICS={lyrics}");
        let mut vc = Vec::new();
        vc.extend_from_slice(&(vendor.len() as u32).to_le_bytes());
        vc.extend_from_slice(vendor);
        vc.extend_from_slice(&1u32.to_le_bytes());
        vc.extend_from_slice(&(comment.len() as u32).to_le_bytes());
        vc.extend_from_slice(comment.as_bytes());

        let vc_header = if pictures.is_empty() { 0x84 } else { 0x04 };
        let vc_len = vc.len();
        buf.push(vc_header);
        buf.push(((vc_len >> 16) & 0xFF) as u8);
        buf.push(((vc_len >> 8) & 0xFF) as u8);
        buf.push((vc_len & 0xFF) as u8);
        buf.extend_from_slice(&vc);

        // Block 6: PICTURE blocks
        for (idx, (pic_type, mime, data)) in pictures.iter().enumerate() {
            let mut pic_block = Vec::new();
            pic_block.extend_from_slice(&pic_type.to_be_bytes());
            pic_block.extend_from_slice(&(mime.len() as u32).to_be_bytes());
            pic_block.extend_from_slice(mime.as_bytes());
            pic_block.extend_from_slice(&0u32.to_be_bytes()); // description len
            pic_block.extend_from_slice(&0u32.to_be_bytes()); // width
            pic_block.extend_from_slice(&0u32.to_be_bytes()); // height
            pic_block.extend_from_slice(&0u32.to_be_bytes()); // depth
            pic_block.extend_from_slice(&0u32.to_be_bytes()); // colors
            pic_block.extend_from_slice(&(data.len() as u32).to_be_bytes());
            pic_block.extend_from_slice(data);

            let is_last = idx + 1 == pictures.len();
            buf.push(if is_last { 0x86 } else { 0x06 });
            let plen = pic_block.len();
            buf.push(((plen >> 16) & 0xFF) as u8);
            buf.push(((plen >> 8) & 0xFF) as u8);
            buf.push((plen & 0xFF) as u8);
            buf.extend_from_slice(&pic_block);
        }

        let mut file = File::create(path).expect("create test flac with pictures");
        file.write_all(&buf).expect("write test flac with pictures");
    }

    fn encode_synchsafe_u32(val: u32) -> [u8; 4] {
        [
            ((val >> 21) & 0x7F) as u8,
            ((val >> 14) & 0x7F) as u8,
            ((val >> 7) & 0x7F) as u8,
            (val & 0x7F) as u8,
        ]
    }

    fn build_id3v23_frame(id: &[u8; 4], payload: &[u8]) -> Vec<u8> {
        let mut frame = Vec::with_capacity(10 + payload.len());
        frame.extend_from_slice(id);
        frame.extend_from_slice(&(payload.len() as u32).to_be_bytes());
        frame.extend_from_slice(&[0u8, 0u8]);
        frame.extend_from_slice(payload);
        frame
    }

    fn write_test_dsf_with_id3v23(path: &Path, frames: &[Vec<u8>]) {
        let mut id3_body = Vec::new();
        for f in frames {
            id3_body.extend_from_slice(f);
        }
        let mut id3 = Vec::with_capacity(10 + id3_body.len());
        id3.extend_from_slice(b"ID3");
        id3.push(3); // ID3v2.3
        id3.push(0);
        id3.push(0); // flags
        id3.extend_from_slice(&encode_synchsafe_u32(id3_body.len() as u32));
        id3.extend_from_slice(&id3_body);

        // Minimal valid Sony DSF container: DSD chunk (28) + fmt chunk (52) + data chunk (20) + ID3v2
        let dsd_chunk_size: u64 = 28;
        let fmt_chunk_size: u64 = 52;
        let data_chunk_size: u64 = 20;
        let metadata_pointer: u64 = dsd_chunk_size + fmt_chunk_size + data_chunk_size;
        let total_size: u64 = metadata_pointer + (id3.len() as u64);

        let mut dsf = Vec::with_capacity(total_size as usize);
        dsf.extend_from_slice(b"DSD ");
        dsf.extend_from_slice(&dsd_chunk_size.to_le_bytes());
        dsf.extend_from_slice(&total_size.to_le_bytes());
        dsf.extend_from_slice(&metadata_pointer.to_le_bytes());

        // fmt chunk (52 bytes)
        dsf.extend_from_slice(b"fmt ");
        dsf.extend_from_slice(&fmt_chunk_size.to_le_bytes());
        dsf.extend_from_slice(&1u32.to_le_bytes()); // format version
        dsf.extend_from_slice(&0u32.to_le_bytes()); // format ID (DSD raw)
        dsf.extend_from_slice(&2u32.to_le_bytes()); // channel type (stereo)
        dsf.extend_from_slice(&2u32.to_le_bytes()); // channel num
        dsf.extend_from_slice(&2_822_400u32.to_le_bytes()); // DSD64 sample rate
        dsf.extend_from_slice(&1u32.to_le_bytes()); // bits per sample
        dsf.extend_from_slice(&2_822_400u64.to_le_bytes()); // sample count
        dsf.extend_from_slice(&4096u32.to_le_bytes()); // block size per channel
        dsf.extend_from_slice(&0u32.to_le_bytes()); // reserved

        // data chunk (20 bytes = 12 header + 8 payload)
        dsf.extend_from_slice(b"data");
        dsf.extend_from_slice(&data_chunk_size.to_le_bytes());
        dsf.extend_from_slice(&[0x69u8; 8]);

        // trailing ID3v2 chunk at metadata_pointer
        dsf.extend_from_slice(&id3);

        fs::write(path, &dsf).expect("write test dsf");
    }

    #[test]
    fn dsf_trailing_id3v2_extracts_uslt_and_txxx_lyrics_across_encodings() {
        let dir = tempdir().expect("tempdir");

        // 1. USLT frame with UTF-16LE BOM synced LRC
        let mut uslt_utf16 = vec![1u8]; // UTF-16 with BOM
        uslt_utf16.extend_from_slice(b"zho");
        uslt_utf16.extend_from_slice(&[0x00, 0x00]); // empty descriptor
        uslt_utf16.extend_from_slice(&[0xFF, 0xFE]); // UTF-16LE BOM
        for unit in "[00:03.50]DSD 月光曲\n[00:10.00]无损母带".encode_utf16() {
            uslt_utf16.extend_from_slice(&unit.to_le_bytes());
        }
        let dsf_uslt = dir.path().join("01. DSD Track.dsf");
        write_test_dsf_with_id3v23(&dsf_uslt, &[build_id3v23_frame(b"USLT", &uslt_utf16)]);

        let uslt_assets = load_track_media_assets("dsf-1", &dsf_uslt, None);
        assert_eq!(uslt_assets.lyric_source.as_deref(), Some("embedded"));
        assert_eq!(uslt_assets.synced_lyrics.len(), 2);
        assert_eq!(uslt_assets.synced_lyrics[0].time_secs, 3.5);
        assert_eq!(uslt_assets.synced_lyrics[0].text, "DSD 月光曲");
        assert_eq!(uslt_assets.synced_lyrics[1].time_secs, 10.0);
        assert_eq!(uslt_assets.synced_lyrics[1].text, "无损母带");

        // 2. TXXX (LYRICS) frame encoded with GB18030 under ID3 encoding byte 0
        let (gb_lyrics, _, _) = GB18030.encode("[00:12.00]渡口 - 蔡琴");
        let mut txxx_gb = vec![0u8];
        txxx_gb.extend_from_slice(b"LYRICS\0");
        txxx_gb.extend_from_slice(&gb_lyrics);
        let dsf_txxx = dir.path().join("02. TXXX Track.dsf");
        write_test_dsf_with_id3v23(&dsf_txxx, &[build_id3v23_frame(b"TXXX", &txxx_gb)]);

        let txxx_assets = load_track_media_assets("dsf-2", &dsf_txxx, None);
        assert_eq!(txxx_assets.lyric_source.as_deref(), Some("embedded"));
        assert_eq!(txxx_assets.synced_lyrics.len(), 1);
        assert_eq!(txxx_assets.synced_lyrics[0].time_secs, 12.0);
        assert_eq!(txxx_assets.synced_lyrics[0].text, "渡口 - 蔡琴");

        // 3. USLT frame with true ISO-8859-1 accented plain lyrics
        let mut uslt_latin1 = vec![0u8];
        uslt_latin1.extend_from_slice(b"fra");
        uslt_latin1.push(0); // empty descriptor
        uslt_latin1.extend_from_slice(&[b'C', b'a', b'f', 0xE9, b' ', b'd', b'e', b' ', b'F', b'l', b'o', b'r', b'e']);
        let dsf_latin1 = dir.path().join("03. Latin1 Track.dsf");
        write_test_dsf_with_id3v23(&dsf_latin1, &[build_id3v23_frame(b"USLT", &uslt_latin1)]);

        let latin1_assets = load_track_media_assets("dsf-3", &dsf_latin1, None);
        assert_eq!(latin1_assets.lyric_source.as_deref(), Some("embedded"));
        assert!(latin1_assets.synced_lyrics.is_empty());
        assert_eq!(latin1_assets.plain_lyrics.as_deref(), Some("Café de Flore"));
    }

    #[test]
    fn dap_cache_isolates_unrelated_images_and_extracts_embedded_booklets() {
        let dir = tempdir().expect("tempdir");
        let dap_cache = dir.path().join("dap_cache");
        let unrelated_scans = dap_cache.join("scans");
        fs::create_dir_all(&unrelated_scans).unwrap();

        // Populate unrelated images in `dap_cache` that MUST NEVER pollute track booklet images
        let mut stranger_jpg = vec![0xFF, 0xD8, 0xFF, 0xE0];
        stranger_jpg.resize(6 * 1024, 0x11);
        fs::write(dap_cache.join("unrelated_cover.jpg"), &stranger_jpg).unwrap();
        fs::write(unrelated_scans.join("unrelated_page.jpg"), &stranger_jpg).unwrap();

        // Prepare valid embedded image payloads
        let mut front_jpg = vec![0xFF, 0xD8, 0xFF, 0xE0];
        front_jpg.resize(6 * 1024, 0x22);
        let mut leaflet_png = vec![0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A];
        leaflet_png.resize(6 * 1024, 0x33);
        let mut back_jpg = vec![0xFF, 0xD8, 0xFF, 0xE1];
        back_jpg.resize(6 * 1024, 0x44);
        let mut artist_webp = b"RIFF\x24\x00\x00\x00WEBP".to_vec();
        artist_webp.resize(6 * 1024, 0x55);

        // Case A: Cached FLAC with ONLY CoverFront -> booklet_images must be empty (no duplication, no dap_cache scan)
        let cover_only_flac = dap_cache.join("aaaa_01. CoverOnly.flac");
        write_test_flac_with_lyrics_and_pictures(
            &cover_only_flac,
            "[00:01.00]Cover only track",
            &[(3, "image/jpeg", &front_jpg)],
        );
        let assets_a = load_track_media_assets("dap::a", &cover_only_flac, None);
        assert_eq!(assets_a.lyric_source.as_deref(), Some("embedded"));
        assert_eq!(assets_a.synced_lyrics.len(), 1);
        assert!(
            assets_a.booklet_images.is_empty(),
            "CoverFront-only dap_cache track must not duplicate cover or scan dap_cache"
        );

        // Case B: Cached FLAC with CoverFront + Leaflet (5) + CoverBack (4) + Artist (8)
        let rich_flac = dap_cache.join("bbbb_02. RichBooklet.flac");
        write_test_flac_with_lyrics_and_pictures(
            &rich_flac,
            "[00:04.00]Booklet line",
            &[
                (3, "image/jpeg", &front_jpg),
                (8, "image/webp", &artist_webp),
                (5, "image/png", &leaflet_png),
                (4, "image/jpeg", &back_jpg),
            ],
        );
        let assets_b = load_track_media_assets("dap::b", &rich_flac, None);
        assert_eq!(assets_b.lyric_source.as_deref(), Some("embedded"));
        assert_eq!(assets_b.booklet_images.len(), 3);
        let names: Vec<&str> = assets_b
            .booklet_images
            .iter()
            .map(|i| i.file_name.as_str())
            .collect();
        assert_eq!(names, vec!["01_leaflet.png", "02_back_cover.jpg", "03_artist.webp"]);
        for item in &assets_b.booklet_images {
            let p = Path::new(&item.path);
            assert!(p.is_file());
            let path_norm = item.path.replace('\\', "/").to_ascii_lowercase();
            assert!(
                path_norm.contains("/dap_covers/booklets/"),
                "Expected booklet under dap_covers/booklets/, got {}",
                item.path
            );
        }
        assert_eq!(fs::read(&assets_b.booklet_images[0].path).unwrap(), leaflet_png);
        assert_eq!(fs::read(&assets_b.booklet_images[1].path).unwrap(), back_jpg);
        assert_eq!(fs::read(&assets_b.booklet_images[2].path).unwrap(), artist_webp);

        // Case C: Cached DSF inside uppercase `DAP_CACHE` with trailing ID3v2 USLT + APIC Leaflet
        let upper_dir = tempdir().expect("tempdir upper");
        let upper_cache = upper_dir.path().join("DAP_CACHE");
        fs::create_dir_all(&upper_cache).unwrap();
        fs::write(upper_cache.join("pollute.jpg"), &stranger_jpg).unwrap();

        let mut uslt_utf8 = vec![3u8]; // UTF-8
        uslt_utf8.extend_from_slice(b"eng\0");
        uslt_utf8.extend_from_slice(b"[00:07.25]Cached DSF lyric");

        let mut apic_leaflet = vec![0u8]; // ISO-8859-1 encoding
        apic_leaflet.extend_from_slice(b"image/png\0");
        apic_leaflet.push(5u8); // PictureType::Leaflet
        apic_leaflet.push(0u8); // empty description
        apic_leaflet.extend_from_slice(&leaflet_png);

        let cached_dsf = upper_cache.join("cccc_03. Cached.dsf");
        write_test_dsf_with_id3v23(
            &cached_dsf,
            &[
                build_id3v23_frame(b"USLT", &uslt_utf8),
                build_id3v23_frame(b"APIC", &apic_leaflet),
            ],
        );

        let assets_c = load_track_media_assets("dap::c", &cached_dsf, None);
        assert_eq!(assets_c.lyric_source.as_deref(), Some("embedded"));
        assert_eq!(assets_c.synced_lyrics.len(), 1);
        assert_eq!(assets_c.synced_lyrics[0].time_secs, 7.25);
        assert_eq!(assets_c.synced_lyrics[0].text, "Cached DSF lyric");
        assert_eq!(assets_c.booklet_images.len(), 1);
        assert_eq!(assets_c.booklet_images[0].file_name, "01_leaflet.png");
        assert_eq!(fs::read(&assets_c.booklet_images[0].path).unwrap(), leaflet_png);
    }

    fn make_valid_pdf_bytes(size: usize) -> Vec<u8> {
        let mut buf = b"%PDF-1.7\n%HiResDesk Test Booklet\n".to_vec();
        buf.resize(size.max(600), b' ');
        buf.extend_from_slice(b"\n%%EOF\n");
        buf
    }

    #[test]
    fn scan_booklet_pdfs_validates_magic_subfolders_and_rejects_fake_or_appledouble() {
        let dir = tempdir().expect("tempdir");
        let root = dir.path();
        let booklet_sub = root.join("Booklet");
        let nested_sub = booklet_sub.join("Disc1");
        let too_deep = nested_sub.join("TooDeep");
        let unrelated_dir = root.join("Extras");

        fs::create_dir_all(&too_deep).unwrap();
        fs::create_dir_all(&unrelated_dir).unwrap();

        let valid_pdf = make_valid_pdf_bytes(1024);
        let tiny_pdf = b"%PDF-1.7\nshort\n".to_vec();
        let fake_pdf = vec![b'P'; 1024];
        let mut appledouble_pdf = vec![0x00, 0x05, 0x16, 0x07, b'-'];
        appledouble_pdf.resize(1024, 0x22);

        fs::write(root.join("Digital Booklet.pdf"), &valid_pdf).unwrap();
        fs::write(root.join("tiny.pdf"), &tiny_pdf).unwrap();
        fs::write(root.join("fake.pdf"), &fake_pdf).unwrap();
        fs::write(root.join("._Digital Booklet.pdf"), &valid_pdf).unwrap();
        fs::write(root.join("appledouble.pdf"), &appledouble_pdf).unwrap();
        fs::write(booklet_sub.join("Page 10.pdf"), &valid_pdf).unwrap();
        fs::write(booklet_sub.join("Page 2.pdf"), &valid_pdf).unwrap();
        fs::write(nested_sub.join("Liner Notes.PDF"), &valid_pdf).unwrap();
        fs::write(too_deep.join("IgnoredDeep.pdf"), &valid_pdf).unwrap();
        fs::write(unrelated_dir.join("IgnoredOther.pdf"), &valid_pdf).unwrap();

        let pdfs = scan_booklet_pdfs(root);
        let names: Vec<&str> = pdfs.iter().map(|p| p.file_name.as_str()).collect();
        assert_eq!(
            names,
            vec![
                "Liner Notes.PDF",
                "Page 2.pdf",
                "Page 10.pdf",
                "Digital Booklet.pdf",
            ]
        );

        let album_booklets = scan_album_booklets(root);
        assert_eq!(album_booklets.booklet_pdfs.len(), 4);

        let track_path = root.join("01. Track.flac");
        write_test_flac_with_lyrics(&track_path, "[00:01.00]Line");
        let assets = load_track_media_assets("trk-pdf", &track_path, Some(root));
        assert_eq!(assets.booklet_pdfs.len(), 4);

        // dap_cache folders must never scan booklet PDFs
        let dap_cache = root.join("dap_cache");
        fs::create_dir_all(&dap_cache).unwrap();
        fs::write(dap_cache.join("leak.pdf"), &valid_pdf).unwrap();
        let dap_track = dap_cache.join("cached.flac");
        write_test_flac_with_lyrics(&dap_track, "[00:01.00]Cached");
        let dap_assets = load_track_media_assets("dap::pdf", &dap_track, Some(&dap_cache));
        assert!(dap_assets.booklet_pdfs.is_empty());
        assert!(scan_album_booklets(&dap_cache).booklet_pdfs.is_empty());
    }

    #[test]
    fn select_best_lrclib_candidate_enforces_4s_tolerance_and_synced_priority() {
        assert_eq!(
            clean_lyrics_search_text("Hotel California [24-96] (2013 Remastered)"),
            "Hotel California"
        );
        assert_eq!(
            clean_lyrics_search_text("渡口 【DSD64】 (母带版)"),
            "渡口"
        );

        let plain_exact = LrclibRecord {
            id: Some(1),
            track_name: Some("Hotel California".to_string()),
            artist_name: Some("Eagles".to_string()),
            album_name: Some("Hotel California".to_string()),
            duration: Some(391.0),
            instrumental: Some(false),
            plain_lyrics: Some("On a dark desert highway".to_string()),
            synced_lyrics: None,
        };
        let synced_within_tolerance = LrclibRecord {
            id: Some(2),
            track_name: Some("Hotel California".to_string()),
            artist_name: Some("Eagles".to_string()),
            album_name: Some("Hotel California".to_string()),
            duration: Some(394.5), // +3.5s (within ±4.0s)
            instrumental: Some(false),
            plain_lyrics: Some("On a dark desert highway".to_string()),
            synced_lyrics: Some("[00:52.00]On a dark desert highway".to_string()),
        };
        let synced_out_of_tolerance = LrclibRecord {
            id: Some(3),
            track_name: Some("Hotel California".to_string()),
            artist_name: Some("Eagles".to_string()),
            album_name: Some("Hotel California".to_string()),
            duration: Some(396.0), // +5.0s (outside ±4.0s)
            instrumental: Some(false),
            plain_lyrics: Some("Live extended".to_string()),
            synced_lyrics: Some("[00:52.00]Live extended".to_string()),
        };
        let instrumental_rec = LrclibRecord {
            id: Some(4),
            track_name: Some("Hotel California".to_string()),
            artist_name: Some("Eagles".to_string()),
            album_name: Some("Hotel California".to_string()),
            duration: Some(391.0),
            instrumental: Some(true),
            plain_lyrics: Some("Should be skipped".to_string()),
            synced_lyrics: Some("[00:01.00]Should be skipped".to_string()),
        };

        // 1. Synced within ±4.0s beats exact-duration plain lyrics
        let candidates_1 = [
            instrumental_rec.clone(),
            plain_exact.clone(),
            synced_within_tolerance.clone(),
            synced_out_of_tolerance.clone(),
        ];
        let picked = select_best_lrclib_candidate(
            &candidates_1,
            "Hotel California [24-96]",
            "Eagles",
            "Hotel California",
            391.0,
        )
        .expect("must pick synced within tolerance");
        assert_eq!(picked.id, Some(2));

        // 2. When synced candidate exceeds ±4.0s, falls back to plain within tolerance
        let candidates_2 = [synced_out_of_tolerance.clone(), plain_exact.clone()];
        let picked_fallback = select_best_lrclib_candidate(
            &candidates_2,
            "Hotel California",
            "Eagles",
            "Hotel California",
            391.0,
        )
        .expect("must fall back to plain within tolerance");
        assert_eq!(picked_fallback.id, Some(1));

        // 3. All candidates outside ±4.0s -> None
        let candidates_3 = [synced_out_of_tolerance];
        assert!(select_best_lrclib_candidate(
            &candidates_3,
            "Hotel California",
            "Eagles",
            "Hotel California",
            391.0,
        )
        .is_none());
    }

    #[test]
    fn lyric_offsets_import_local_lrc_and_atomic_save_preserve_audio_file() {
        let dir = tempdir().expect("tempdir");
        let music_dir = dir.path().join("Album");
        let cache_dir = dir.path().join("lyrics_cache");
        fs::create_dir_all(&music_dir).unwrap();

        let db = Database::new_in_memory().expect("in-memory db");

        // Create minimal audio file WITHOUT embedded lyrics and record exact original bytes
        let audio_path = music_dir.join("01 - Moonlight.flac");
        let original_audio_bytes = b"fLaC_ORIGINAL_LOSSLESS_AUDIO_PAYLOAD_DO_NOT_MODIFY".to_vec();
        fs::write(&audio_path, &original_audio_bytes).unwrap();

        // Create GB18030 external .lrc to import
        let external_lrc = dir.path().join("imported_gb18030.lrc");
        let (gb_bytes, _, _) = GB18030.encode("[00:04.50]月光下的旋律\r\n[00:12.00]无损母带");
        fs::write(&external_lrc, &gb_bytes).unwrap();

        // Persist clamped offset
        assert_eq!(db.set_lyric_offset("trk-moon", 45_000).unwrap(), 30_000);
        assert_eq!(db.set_lyric_offset("trk-moon", -50_000).unwrap(), -30_000);
        assert_eq!(db.set_lyric_offset("trk-moon", 1_250).unwrap(), 1_250);

        // Import local .lrc -> decoded to UTF-8 cache + recorded as "hit"
        let imported = import_local_lrc_for_track_with_cache_dir(
            &db,
            "trk-moon",
            Some(&audio_path),
            Some(&music_dir),
            &external_lrc,
            &cache_dir,
        )
        .expect("import local lrc");
        assert_eq!(imported.lyric_source.as_deref(), Some("onlineCache"));
        assert_eq!(imported.lyric_offset_ms, 1_250);
        assert_eq!(imported.synced_lyrics.len(), 2);
        assert_eq!(imported.synced_lyrics[0].time_secs, 4.5);
        assert_eq!(imported.synced_lyrics[0].text, "月光下的旋律");

        // Reload via load_track_media_assets_with_db_and_cache_dir hits cache & offset
        let reloaded = load_track_media_assets_with_db_and_cache_dir(
            &db,
            "trk-moon",
            &audio_path,
            Some(&music_dir),
            &cache_dir,
        );
        assert_eq!(reloaded.lyric_source.as_deref(), Some("onlineCache"));
        assert_eq!(reloaded.lyric_offset_ms, 1_250);
        assert_eq!(reloaded.synced_lyrics.len(), 2);

        // Save cached .lrc atomically into music directory
        let saved_lrc_str =
            save_cached_lrc_to_music_dir_with_cache_dir(&db, "trk-moon", &audio_path, &cache_dir)
                .expect("save cached lrc to music dir");
        let saved_lrc_path = PathBuf::from(&saved_lrc_str);
        assert_eq!(saved_lrc_path, music_dir.join("01 - Moonlight.lrc"));
        assert!(saved_lrc_path.is_file());
        let saved_content = fs::read_to_string(&saved_lrc_path).expect("read saved UTF-8 lrc");
        assert!(saved_content.contains("[00:04.50]月光下的旋律"));
        assert!(!saved_content.contains('\r'));

        // Audio file MUST remain byte-for-byte untouched!
        assert_eq!(fs::read(&audio_path).unwrap(), original_audio_bytes);

        // Subsequent load now finds sibling lrcFile directly + still preserves lyric_offset_ms
        let after_save = load_track_media_assets_with_db_and_cache_dir(
            &db,
            "trk-moon",
            &audio_path,
            Some(&music_dir),
            &cache_dir,
        );
        assert_eq!(after_save.lyric_source.as_deref(), Some("lrcFile"));
        assert_eq!(after_save.lyric_offset_ms, 1_250);

        // Re-saving overwrites existing .lrc atomically without leaving .tmp files behind
        save_cached_lrc_to_music_dir_with_cache_dir(&db, "trk-moon", &audio_path, &cache_dir)
            .expect("atomic overwrite existing lrc");
        let leftovers: Vec<String> = fs::read_dir(&music_dir)
            .unwrap()
            .flatten()
            .filter_map(|e| e.file_name().to_str().map(str::to_string))
            .filter(|n| n.ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "leftover tmp files: {leftovers:?}");
        assert_eq!(fs::read(&audio_path).unwrap(), original_audio_bytes);

        // Reject oversized (>2 MiB) LRC import
        let huge_lrc = dir.path().join("huge.lrc");
        fs::write(&huge_lrc, vec![b'A'; (MAX_LRC_FILE_BYTES as usize) + 16]).unwrap();
        assert!(import_local_lrc_for_track_with_cache_dir(
            &db,
            "trk-moon",
            Some(&audio_path),
            Some(&music_dir),
            &huge_lrc,
            &cache_dir,
        )
        .is_err());
    }

    #[tokio::test]
    async fn fetch_online_lyrics_lrclib_handles_search_fallback_hit_cache_and_miss_ttl() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let dir = tempdir().expect("tempdir");
        let cache_dir = dir.path().join("lyrics_cache");
        let db = Database::new_in_memory().expect("in-memory db");

        // 1. 7-day miss TTL must short-circuit without touching network
        let now = Utc::now().timestamp();
        db.set_lyrics_cache_entry("trk-miss-cached", "miss", None, now - 60)
            .unwrap();
        let miss_res = fetch_online_lyrics_lrclib_with_endpoint(
            &db,
            "trk-miss-cached",
            None,
            None,
            "Nonexistent Song",
            "Unknown Artist",
            "Unknown Album",
            200.0,
            false,
            &cache_dir,
            "http://127.0.0.1:1",
        )
        .await
        .expect("recent miss cache should short-circuit without network");
        assert!(miss_res.synced_lyrics.is_empty());
        assert!(miss_res.plain_lyrics.is_none());

        // 2. Local mock lrclib.net server: /api/get returns 404 -> /api/search returns candidates
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind mock");
        let addr = listener.local_addr().expect("local addr");
        let server = tokio::spawn(async move {
            for _ in 0..2 {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let mut req_buf = [0u8; 4096];
                let n = sock.read(&mut req_buf).await.unwrap_or(0);
                let req_str = String::from_utf8_lossy(&req_buf[..n]);
                let resp = if req_str.starts_with("GET /api/get") {
                    "HTTP/1.1 404 Not Found\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}"
                        .to_string()
                } else {
                    let body = serde_json::json!([
                        {
                            "id": 10,
                            "trackName": "Blue in Green",
                            "artistName": "Miles Davis",
                            "albumName": "Kind of Blue",
                            "duration": 337.0,
                            "instrumental": false,
                            "plainLyrics": "Plain fallback line"
                        },
                        {
                            "id": 11,
                            "trackName": "Blue in Green",
                            "artistName": "Miles Davis",
                            "albumName": "Kind of Blue",
                            "duration": 339.5,
                            "instrumental": false,
                            "syncedLyrics": "[00:08.50]Synced line from lrclib"
                        }
                    ])
                    .to_string();
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    )
                };
                let _ = sock.write_all(resp.as_bytes()).await;
                let _ = sock.shutdown().await;
            }
        });

        let fetched = fetch_online_lyrics_lrclib_with_endpoint(
            &db,
            "trk-big",
            None,
            None,
            "Blue in Green [24-192] (Remastered)",
            "Miles Davis",
            "Kind of Blue",
            337.0,
            false,
            &cache_dir,
            &format!("http://{addr}"),
        )
        .await
        .expect("fetch via mock lrclib");
        let _ = server.await;

        assert_eq!(fetched.lyric_source.as_deref(), Some("onlineCache"));
        assert_eq!(fetched.synced_lyrics.len(), 1);
        assert_eq!(fetched.synced_lyrics[0].time_secs, 8.5);
        assert_eq!(fetched.synced_lyrics[0].text, "Synced line from lrclib");

        // 3. Subsequent non-forced call serves directly from SQLite + cache_dir even with dead endpoint
        let cached_again = fetch_online_lyrics_lrclib_with_endpoint(
            &db,
            "trk-big",
            None,
            None,
            "Blue in Green",
            "Miles Davis",
            "Kind of Blue",
            337.0,
            false,
            &cache_dir,
            "http://127.0.0.1:1",
        )
        .await
        .expect("serve from hit cache without network");
        assert_eq!(cached_again.lyric_source.as_deref(), Some("onlineCache"));
        assert_eq!(cached_again.synced_lyrics.len(), 1);
    }

    #[test]
    fn read_rip_logs_decodes_multi_encoding_skips_appledouble_and_detects_summaries() {
        let dir = tempdir().expect("tempdir");
        let root = dir.path();
        let logs_sub = root.join("Logs");
        let deep_sub = logs_sub.join("TooDeep");
        fs::create_dir_all(&deep_sub).unwrap();

        // 1. UTF-16LE with BOM (EAC AccurateRip match)
        let eac_bom_text = "Exact Audio Copy V1.6 from 23. October 2020\r\n\
            EAC extraction logfile from 12. May 2025\r\n\
            All tracks accurately ripped\r\n\
            No errors occurred\r\n\
            End of status report\r\n";
        let mut eac_utf16le_bom = vec![0xFF, 0xFE];
        for unit in eac_bom_text.encode_utf16() {
            eac_utf16le_bom.extend_from_slice(&unit.to_le_bytes());
        }
        fs::write(root.join("01_eac_bom.log"), &eac_utf16le_bom).unwrap();

        // 2. BOM-less UTF-16LE (EAC clean, no AccurateRip line)
        let eac_nobom_text = "Exact Audio Copy V1.3\r\n\
            Used drive : PLEXTOR DVDR PX-891SAF\r\n\
            No errors occurred\r\n\
            End of status report\r\n";
        let mut eac_utf16le_nobom = Vec::new();
        for unit in eac_nobom_text.encode_utf16() {
            eac_utf16le_nobom.extend_from_slice(&unit.to_le_bytes());
        }
        fs::write(logs_sub.join("02_eac_nobom.LOG"), &eac_utf16le_nobom).unwrap();

        // 3. UTF-16BE with BOM (CUETools with suspicious position error)
        let cue_be_text = "CUETools DB verify log\r\n\
            Suspicious position 0:02:14\r\n\
            End of status report\r\n";
        let mut cue_utf16be_bom = vec![0xFE, 0xFF];
        for unit in cue_be_text.encode_utf16() {
            cue_utf16be_bom.extend_from_slice(&unit.to_be_bytes());
        }
        fs::write(root.join("03_cuetools_be.log"), &cue_utf16be_bom).unwrap();

        // 4. UTF-8 XLD log with "Read error : 0" (clean) + AccurateRip match
        let xld_utf8_clean = "X Lossless Decoder version 20240101\n\
            All track statistics\n\
                Read error                           : 0\n\
                Sync error                           : 0\n\
            All tracks accurately ripped\n\
            No errors occurred\n";
        fs::write(root.join("04_xld_utf8.log"), xld_utf8_clean.as_bytes()).unwrap();

        // 5. GB18030 Chinese rip log with positive Read error count
        let (gb_log, _, _) = GB18030.encode(
            "专辑抓轨记录：蔡琴 - 民歌蔡琴\r\nRead error : 2\r\nEnd of status report\r\n",
        );
        fs::write(logs_sub.join("05_gb18030_err.log"), &gb_log).unwrap();

        // 6. Files that MUST be skipped: AppleDouble `._*`, AppleDouble magic, empty, oversized, too deep
        fs::write(root.join("._01_eac_bom.log"), &eac_utf16le_bom).unwrap();
        let mut spoofed_appledouble = APPLEDOUBLE_MAGIC.to_vec();
        spoofed_appledouble.extend_from_slice(b"Exact Audio Copy spoofed resource fork");
        fs::write(root.join("spoof.log"), &spoofed_appledouble).unwrap();
        fs::write(root.join("empty.log"), b"").unwrap();
        fs::write(root.join(".DS_Store"), b"junk").unwrap();
        fs::write(
            root.join("huge.log"),
            vec![b'X'; (MAX_RIP_LOG_FILE_BYTES as usize) + 64],
        )
        .unwrap();
        fs::write(deep_sub.join("too_deep.log"), b"Exact Audio Copy too deep").unwrap();

        // Pass a file path inside root to verify parent directory resolution as well.
        let dummy_track = root.join("01.flac");
        fs::write(&dummy_track, b"fLaC").unwrap();

        let logs = read_rip_logs(dummy_track.to_str().unwrap()).expect("read rip logs");
        assert_eq!(logs.len(), 5);

        // EAC logs sorted first, then XLD, then CUETools, then generic Rip Log.
        let names: Vec<&str> = logs.iter().map(|l| l.file_name.as_str()).collect();
        assert_eq!(
            names,
            vec![
                "01_eac_bom.log",
                "02_eac_nobom.LOG",
                "04_xld_utf8.log",
                "03_cuetools_be.log",
                "05_gb18030_err.log",
            ]
        );

        assert_eq!(logs[0].encoding, "UTF-16LE");
        assert_eq!(logs[0].tool_hint, "EAC");
        assert_eq!(logs[0].summary_badge, "AccurateRip 匹配");
        assert!(!logs[0].content.contains('\r'));
        assert!(!logs[0].content.starts_with('\u{FEFF}'));

        assert_eq!(logs[1].encoding, "UTF-16LE");
        assert_eq!(logs[1].tool_hint, "EAC");
        assert_eq!(logs[1].summary_badge, "无读取错误");
        assert!(logs[1].content.contains("PLEXTOR DVDR"));

        assert_eq!(logs[2].encoding, "UTF-8");
        assert_eq!(logs[2].tool_hint, "XLD");
        assert_eq!(logs[2].summary_badge, "AccurateRip 匹配");

        assert_eq!(logs[3].encoding, "UTF-16BE");
        assert_eq!(logs[3].tool_hint, "CUETools");
        assert_eq!(logs[3].summary_badge, "存在异常记录");

        assert_eq!(logs[4].encoding, "GB18030");
        assert_eq!(logs[4].tool_hint, "Rip Log");
        assert_eq!(logs[4].summary_badge, "存在异常记录");
        assert!(logs[4].content.contains("民歌蔡琴"));
    }

    #[tokio::test]
    async fn shared_lrclib_client_reuses_pool_and_rejects_oversized_chunked_json() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let remote_a = shared_lrclib_client(false).expect("remote lrclib client");
        let remote_b = shared_lrclib_client(false).expect("remote lrclib client second call");
        assert!(std::ptr::eq(remote_a, remote_b));

        let loop_a = shared_lrclib_client(true).expect("loopback lrclib client");
        let loop_b = shared_lrclib_client(true).expect("loopback lrclib client second call");
        assert!(std::ptr::eq(loop_a, loop_b));
        assert!(!std::ptr::eq(remote_a, loop_a));

        assert!(is_loopback_lrclib_url("http://127.0.0.1:8080"));
        assert!(is_loopback_lrclib_url("http://localhost:8080"));
        assert!(is_loopback_lrclib_url("http://[::1]:8080"));
        assert!(!is_loopback_lrclib_url("https://lrclib.net"));

        let dir = tempdir().expect("tempdir");
        let cache_dir = dir.path().join("lyrics_cache");
        let db = Database::new_in_memory().expect("in-memory db");

        // Loopback mock server emitting chunked JSON > MAX_LRCLIB_JSON_BYTES without Content-Length
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind mock");
        let addr = listener.local_addr().expect("local addr");
        let server = tokio::spawn(async move {
            for _ in 0..3 {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let mut req_buf = [0u8; 2048];
                let n = sock.read(&mut req_buf).await.unwrap_or(0);
                let req_str = String::from_utf8_lossy(&req_buf[..n]);
                let hdr = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n";
                if sock.write_all(hdr.as_bytes()).await.is_ok() {
                    let prefix: &[u8] = if req_str.starts_with("GET /api/search") {
                        b"[{\"id\":2,\"trackName\":\"Big\",\"plainLyrics\":\""
                    } else {
                        b"{\"id\":1,\"trackName\":\"Big\",\"plainLyrics\":\""
                    };
                    let _ = sock
                        .write_all(format!("{:x}\r\n", prefix.len()).as_bytes())
                        .await;
                    let _ = sock.write_all(prefix).await;
                    let _ = sock.write_all(b"\r\n").await;

                    let chunk = vec![b'x'; 32 * 1024];
                    let len_line = format!("{:x}\r\n", chunk.len());
                    // 70 * 32 KiB = 2.24 MiB > 2 MiB MAX_LRCLIB_JSON_BYTES
                    for _ in 0..70 {
                        if sock.write_all(len_line.as_bytes()).await.is_err()
                            || sock.write_all(&chunk).await.is_err()
                            || sock.write_all(b"\r\n").await.is_err()
                        {
                            break;
                        }
                    }

                    let suffix: &[u8] = if req_str.starts_with("GET /api/search") {
                        b"\"}]"
                    } else {
                        b"\"}"
                    };
                    let _ = sock
                        .write_all(format!("{:x}\r\n", suffix.len()).as_bytes())
                        .await;
                    let _ = sock.write_all(suffix).await;
                    let _ = sock.write_all(b"\r\n0\r\n\r\n").await;
                }
                let _ = sock.shutdown().await;
            }
        });

        let res = fetch_online_lyrics_lrclib_with_endpoint(
            &db,
            "trk-oversized",
            None,
            None,
            "Big",
            "Artist",
            "Album",
            180.0,
            true,
            &cache_dir,
            &format!("http://{addr}"),
        )
        .await
        .expect("oversized chunked lrclib responses must fail cleanly as cache miss");
        assert!(res.synced_lyrics.is_empty());
        assert!(res.plain_lyrics.is_none());

        // Direct bounded JSON verification against the 3rd chunked response with a 2 KiB cap
        let resp = loop_a
            .get(format!("http://{addr}/direct-cap-check"))
            .send()
            .await
            .expect("send direct cap check");
        let err = crate::artwork::read_bounded_json::<LrclibRecord>(
            resp,
            2048,
            Duration::from_secs(LRCLIB_TIMEOUT_SECS),
        )
        .await
        .expect_err("oversized chunked LrclibRecord must be rejected");
        assert!(err.contains("exceeded limit"), "unexpected error: {err}");

        let _ = server.await;
    }
}
