//! Offline multi-encoding `.lrc` parser (`UTF-8` / `UTF-16` / `GB18030` / `Shift-JIS`),
//! embedded lyrics extractor (including Sony `.dsf` trailing ID3v2 `USLT`/`TXXX`), and
//! high-resolution album booklet/scans/artwork scanner.

use std::borrow::Cow;
use std::cmp::Ordering;
use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{Cursor, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use encoding_rs::{GB18030, SHIFT_JIS, UTF_16BE, UTF_16LE};
use lofty::config::ParseOptions;
use lofty::file::{FileType, TaggedFileExt};
use lofty::picture::PictureType;
use lofty::probe::Probe;
use lofty::tag::{ItemKey, Tag, TagType};
use md5::{Digest, Md5};
use once_cell::sync::Lazy;
use walkdir::WalkDir;

pub use crate::models::{BookletImageItem, BookletPdfItem, LyricLine, RipLogEntry, TrackMediaAssets};

const MIN_BOOKLET_IMAGE_BYTES: u64 = 5 * 1024;
const MIN_BOOKLET_PDF_BYTES: u64 = 256;
const MAX_LRC_FILE_BYTES: u64 = 2 * 1024 * 1024;
const MAX_RIP_LOG_FILE_BYTES: u64 = 512 * 1024;
const MAX_DSF_ID3_BYTES: u64 = 32 * 1024 * 1024;
const MAX_EMBEDDED_BOOKLET_IMAGE_BYTES: usize = 20 * 1024 * 1024;
const MAX_EMBEDDED_BOOKLET_IMAGES: usize = 24;
const MAX_BOOKLET_CACHE_BYTES: u64 = 64 * 1024 * 1024;
pub(crate) const MAX_LRCLIB_JSON_BYTES: usize = 2 * 1024 * 1024;
const APPLEDOUBLE_MAGIC: [u8; 4] = [0x00, 0x05, 0x16, 0x07];

static LRCLIB_HTTP_CLIENT: Lazy<reqwest::Client> = Lazy::new(|| {
    reqwest::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(3))
        .timeout(std::time::Duration::from_secs(4))
        .tcp_nodelay(true)
        .pool_max_idle_per_host(2)
        .user_agent(format!(
            "HiResDesk-AndroidDAP/{}",
            crate::ecosystem::CURRENT_APP_VERSION
        ))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new())
});

const BOOKLET_SUBDIR_NAMES: &[&str] = &[
    "scans", "scan", "booklet", "booklets", "artwork", "covers", "cover", "images", "art",
];

const BOOKLET_IMAGE_EXTENSIONS: &[&str] = &["jpg", "jpeg", "png", "webp"];

const LRC_SUBDIR_NAMES: &[&str] = &["lyrics", "Lyrics", "lrc", "LRC"];

const LRC_METADATA_KEYS: &[&str] = &[
    "ti", "ar", "al", "au", "by", "re", "ve", "offset", "length", "la", "lr", "tool", "id",
    "hash", "sign", "qq", "total", "composer", "lyricist",
];

/// Automatically detect and decode raw text bytes (`UTF-8`, `UTF-16 LE/BE`, `GB18030`, `Shift-JIS`),
/// cleanly stripping any leading UTF-8/UTF-16 BOM (`\u{FEFF}`).
pub fn decode_text_bytes_auto(bytes: &[u8]) -> String {
    decode_text_bytes_with_encoding_label(bytes).0
}

/// Automatically detect and decode raw text bytes, returning `(decoded_text, encoding_label)`.
pub fn decode_text_bytes_with_encoding_label(bytes: &[u8]) -> (String, &'static str) {
    if bytes.is_empty() {
        return (String::new(), "UTF-8");
    }
    if let Some(stripped) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        if let Ok(utf8) = std::str::from_utf8(stripped) {
            return (utf8.trim_start_matches('\u{FEFF}').to_string(), "UTF-8");
        }
        let (gb_text, _) = GB18030.decode_without_bom_handling(stripped);
        return (gb_text.trim_start_matches('\u{FEFF}').to_string(), "GB18030");
    }
    if let Some(stripped) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        let (decoded, _) = UTF_16LE.decode_without_bom_handling(stripped);
        return (decoded.trim_start_matches('\u{FEFF}').to_string(), "UTF-16LE");
    }
    if let Some(stripped) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        let (decoded, _) = UTF_16BE.decode_without_bom_handling(stripped);
        return (decoded.trim_start_matches('\u{FEFF}').to_string(), "UTF-16BE");
    }
    // Detect BOM-less UTF-16LE / UTF-16BE `.lrc` / `.log` files before `std::str::from_utf8`
    // (which silently accepts ASCII + NUL bytes). Check NUL-byte parity across the first
    // 64 bytes so files starting with `\r\n`, spaces, or CJK text decode cleanly.
    if bytes.len() >= 4 {
        let sample_len = bytes.len().min(64) & !1;
        let mut even_nuls = 0usize;
        let mut odd_nuls = 0usize;
        for (idx, &b) in bytes[..sample_len].iter().enumerate() {
            if b == 0 {
                if idx % 2 == 0 {
                    even_nuls += 1;
                } else {
                    odd_nuls += 1;
                }
            }
        }
        if odd_nuls >= 2 && odd_nuls >= even_nuls.saturating_mul(3) {
            let (decoded, _) = UTF_16LE.decode_without_bom_handling(bytes);
            return (decoded.trim_start_matches('\u{FEFF}').to_string(), "UTF-16LE");
        }
        if even_nuls >= 2 && even_nuls >= odd_nuls.saturating_mul(3) {
            let (decoded, _) = UTF_16BE.decode_without_bom_handling(bytes);
            return (decoded.trim_start_matches('\u{FEFF}').to_string(), "UTF-16BE");
        }
    }
    if let Ok(utf8) = std::str::from_utf8(bytes) {
        return (utf8.trim_start_matches('\u{FEFF}').to_string(), "UTF-8");
    }

    let (gb_text, gb_had_errors) = GB18030.decode_without_bom_handling(bytes);
    let (sjis_text, sjis_had_errors) = SHIFT_JIS.decode_without_bom_handling(bytes);

    if gb_had_errors && !sjis_had_errors {
        return (sjis_text.trim_start_matches('\u{FEFF}').to_string(), "Shift-JIS");
    }
    if !gb_had_errors && sjis_had_errors {
        return (gb_text.trim_start_matches('\u{FEFF}').to_string(), "GB18030");
    }

    // Distinguish genuine Japanese Shift-JIS from Chinese GBK/GB18030:
    // GBK Chinese lead bytes `0xB0..0xDF` decode as single-byte half-width katakana (`U+FF61..U+FF9F`)
    // in Shift-JIS, whereas genuine Japanese lyrics use full-width Hiragana/Katakana (`U+3040..U+30FF`).
    let sjis_halfwidth_kana = count_halfwidth_katakana(&sjis_text);
    let sjis_kana = count_fullwidth_kana(&sjis_text);
    let sjis_non_ascii = sjis_text.chars().filter(|c| !c.is_ascii()).count();
    let gb_kana = count_fullwidth_kana(&gb_text);
    if !sjis_had_errors
        && sjis_halfwidth_kana == 0
        && sjis_kana >= 2
        && sjis_kana > gb_kana * 2
        && sjis_kana * 3 >= sjis_non_ascii
    {
        return (sjis_text.trim_start_matches('\u{FEFF}').to_string(), "Shift-JIS");
    }

    (gb_text.trim_start_matches('\u{FEFF}').to_string(), "GB18030")
}

fn count_fullwidth_kana(s: &str) -> usize {
    s.chars()
        .filter(|&c| {
            ('\u{3040}'..='\u{309F}').contains(&c) || ('\u{30A0}'..='\u{30FF}').contains(&c)
        })
        .count()
}

fn count_halfwidth_katakana(s: &str) -> usize {
    s.chars()
        .filter(|&c| ('\u{FF61}'..='\u{FF9F}').contains(&c))
        .count()
}

/// Parse synchronized LRC text (or fallback plain lyrics) into `(synced_lyrics, plain_lyrics)`.
pub fn parse_lrc_text(raw: &str) -> (Vec<LyricLine>, Option<String>) {
    let cleaned_raw = raw.trim_start_matches('\u{FEFF}');
    let mut offset_ms: i64 = 0;
    let mut raw_entries: Vec<(f64, String)> = Vec::new();
    let mut plain_lines: Vec<&str> = Vec::new();

    for raw_line in cleaned_raw.lines() {
        let line_no_cr = raw_line
            .trim_end_matches('\r')
            .trim_start_matches('\u{FEFF}');
        let trimmed = line_no_cr.trim().trim_start_matches('\u{FEFF}');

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

        // Coalesce bilingual / multi-line timestamps within <= 20ms (`0.020s`) into a single
        // LyricLine cluster joined with "\n" (deduplicating identical text) so original lyrics
        // and translations highlight and center-scroll together as one active card.
        const BILINGUAL_COALESCE_WINDOW_SECS: f64 = 0.020 + 1e-6;
        let mut coalesced: Vec<LyricLine> = Vec::with_capacity(synced.len());
        for line in synced {
            let trimmed = line.text.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Some(last) = coalesced.last_mut() {
                if (line.time_secs - last.time_secs).abs() <= BILINGUAL_COALESCE_WINDOW_SECS {
                    for part in trimmed.lines().map(str::trim).filter(|s| !s.is_empty()) {
                        if !last.text.lines().any(|existing| existing.trim() == part) {
                            last.text.push('\n');
                            last.text.push_str(part);
                        }
                    }
                    continue;
                }
            }
            coalesced.push(LyricLine {
                time_secs: line.time_secs,
                text: trimmed.to_string(),
            });
        }

        return (coalesced, None);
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

/// Return `true` when `folder` is a multi-disc subfolder inside a box-set directory
/// (e.g. `CD1`, `Disc 1`, `[Disc 1]`, `碟1`, `LP1`, `SACD`, `Side A`).
pub fn is_multi_disc_subfolder(folder: &Path) -> bool {
    folder
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(is_multi_disc_subfolder_name)
}

fn strip_enclosing_brackets(mut s: &str) -> &str {
    loop {
        let trimmed = s.trim();
        let unwrapped = trimmed
            .strip_prefix('[')
            .and_then(|r| r.strip_suffix(']'))
            .or_else(|| trimmed.strip_prefix('(').and_then(|r| r.strip_suffix(')')))
            .or_else(|| trimmed.strip_prefix('{').and_then(|r| r.strip_suffix('}')))
            .or_else(|| {
                trimmed
                    .strip_prefix('【')
                    .and_then(|r| r.strip_suffix('】'))
            })
            .or_else(|| {
                trimmed
                    .strip_prefix('（')
                    .and_then(|r| r.strip_suffix('）'))
            });
        match unwrapped {
            Some(inner) if !inner.trim().is_empty() => s = inner,
            _ => return trimmed,
        }
    }
}

fn is_cjk_numeral_char(c: char) -> bool {
    matches!(
        c,
        '一' | '二' | '三' | '四' | '五' | '六' | '七' | '八' | '九' | '十' | '壹' | '贰' | '叁'
    )
}

fn starts_with_disc_number_or_boundary(tail: &str) -> bool {
    let rest = tail.trim_start_matches([' ', '-', '_', '.', '#']);
    if rest.is_empty() {
        return false;
    }
    let digit_bytes = rest.bytes().take_while(|b| b.is_ascii_digit()).count();
    if (1..=3).contains(&digit_bytes) {
        let after = &rest[digit_bytes..];
        return after.is_empty()
            || after.starts_with([' ', '-', '_', ':', '/', ')', ']', '】', '）']);
    }
    let cjk_chars: usize = rest
        .chars()
        .take_while(|&c| is_cjk_numeral_char(c))
        .map(char::len_utf8)
        .sum();
    if cjk_chars > 0 {
        let after = &rest[cjk_chars..];
        return after.is_empty()
            || after.starts_with([' ', '-', '_', ':', '/', ')', ']', '】', '）']);
    }
    false
}

fn is_multi_disc_subfolder_name(raw_name: &str) -> bool {
    let inner = strip_enclosing_brackets(raw_name);
    if inner.is_empty() {
        return false;
    }
    let lower = inner.to_lowercase();

    // Exact format/layer disc subfolders inside box sets (e.g. `SACD`, `CD`, `LP`, `A面`, `B面`)
    if matches!(
        lower.as_str(),
        "sacd"
            | "cd"
            | "lp"
            | "vinyl"
            | "dvd"
            | "bd"
            | "uhqcd"
            | "xrcd"
            | "sacd layer"
            | "cd layer"
            | "hybrid sacd"
            | "a面"
            | "b面"
            | "c面"
            | "d面"
    ) {
        return true;
    }

    // Numbered disc prefixes: `CD1`, `CD 1`, `Disc 1`, `Disk 2`, `碟1`, `盘1`, `LP1`, `SACD 1`, `DVD1`, `BD1`
    for prefix in [
        "disc", "disk", "sacd", "vinyl", "bluray", "blu-ray", "volume", "part", "cd", "lp", "dvd",
        "bd", "vol", "碟", "盘", "盤",
    ] {
        if let Some(tail) = lower.strip_prefix(prefix) {
            if starts_with_disc_number_or_boundary(tail) {
                return true;
            }
        }
    }

    // `第1碟` / `第一碟` / `第2张` / `第1盘`
    if let Some(after_di) = lower.strip_prefix('第') {
        let trimmed = after_di.trim_start();
        let num_bytes = trimmed
            .chars()
            .take_while(|&c| c.is_ascii_digit() || is_cjk_numeral_char(c))
            .map(char::len_utf8)
            .sum::<usize>();
        if num_bytes > 0 {
            let suffix = trimmed[num_bytes..].trim_start();
            if suffix.starts_with(['碟', '盘', '盤', '张', '張', '面']) {
                return true;
            }
        }
    }

    // Vinyl sides: `Side A`, `Side B`, `Side 1`, `Side-A`
    if let Some(after_side) = lower.strip_prefix("side") {
        let sep_trimmed = after_side.trim_start_matches([' ', '-', '_']);
        if sep_trimmed.len() < after_side.len() || sep_trimmed.starts_with(|c: char| c.is_ascii_digit()) {
            let mut chars = sep_trimmed.chars();
            if let Some(first) = chars.next() {
                if first.is_ascii_alphabetic() {
                    let rem = chars.as_str();
                    if rem.is_empty()
                        || rem.starts_with([' ', '-', '_', ':', '/', ')', ']', '】', '）'])
                    {
                        return true;
                    }
                } else if first.is_ascii_digit() {
                    return starts_with_disc_number_or_boundary(sep_trimmed);
                }
            }
        }
    }

    false
}

fn is_safe_boxset_parent_dir(parent_dir: &Path) -> bool {
    if parent_dir.parent().is_none() {
        return false;
    }
    let Some(name) = parent_dir.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    let lower = name.trim().to_ascii_lowercase();
    !matches!(
        lower.as_str(),
        ""
            | "music"
            | "storage"
            | "sdcard"
            | "emulated"
            | "0"
            | "external_sd"
            | "mnt"
            | "downloads"
            | "download"
            | "hiresdesk"
    )
}

fn collect_booklet_images_in_folder(
    base_folder: &Path,
    scope_rank: u8,
    seen_keys: &mut HashSet<String>,
    collected: &mut Vec<(u8, String, BookletImageItem)>,
) {
    let Ok(read_dir) = fs::read_dir(base_folder) else {
        return;
    };

    let mut artwork_subdirs: Vec<PathBuf> = Vec::new();
    for entry in read_dir.flatten() {
        let path = entry.path();
        let Ok(file_type) = entry.file_type() else {
            continue;
        };

        if file_type.is_file() {
            maybe_collect_booklet_image(base_folder, scope_rank, &path, seen_keys, collected);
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
                    base_folder,
                    scope_rank,
                    entry.path(),
                    seen_keys,
                    collected,
                );
            }
        }
    }
}

/// Scan `album_folder` and its artwork subfolders (`scans`, `scan`, `booklet`, `artwork`,
/// `covers`, `cover`, `images`, `art`, depth <= 2) for high-res gallery images.
///
/// When `album_folder` is a multi-disc subfolder (`CD1`, `Disc 1`, `[Disc 1]`, `碟1`, `LP1`,
/// `SACD`, `Side A`), also inspects `parent_dir` and `parent_dir/{scans,artwork,booklet,covers,...}`
/// so multi-disc box sets display complete digital booklets in `NowPlayingStage`.
pub fn scan_booklet_images(album_folder: &Path) -> Vec<BookletImageItem> {
    if !album_folder.is_dir() {
        return Vec::new();
    }

    let mut seen_keys: HashSet<String> = HashSet::new();
    let mut collected: Vec<(u8, String, BookletImageItem)> = Vec::new();

    collect_booklet_images_in_folder(album_folder, 0, &mut seen_keys, &mut collected);

    if is_multi_disc_subfolder(album_folder) {
        if let Some(parent_dir) = album_folder.parent() {
            if parent_dir.is_dir() && is_safe_boxset_parent_dir(parent_dir) {
                collect_booklet_images_in_folder(parent_dir, 1, &mut seen_keys, &mut collected);
            }
        }
    }

    collected.sort_by(|(scope_a, rel_a, item_a), (scope_b, rel_b, item_b)| {
        scope_a
            .cmp(scope_b)
            .then_with(|| natural_cmp(rel_a, rel_b))
            .then_with(|| natural_cmp(&item_a.file_name, &item_b.file_name))
            .then_with(|| item_a.path.cmp(&item_b.path))
    });

    collected.into_iter().map(|(_, _, item)| item).collect()
}

fn maybe_collect_booklet_image(
    album_folder: &Path,
    scope_rank: u8,
    path: &Path,
    seen_keys: &mut HashSet<String>,
    collected: &mut Vec<(u8, String, BookletImageItem)>,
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
        scope_rank,
        rel_sort_key,
        BookletImageItem {
            path: path.to_string_lossy().into_owned(),
            file_name: file_name.to_string(),
            size_bytes: meta.len(),
        },
    ));
}

fn resolve_effective_track_path(track_file_path: &Path) -> Cow<'_, Path> {
    if track_file_path.is_file() {
        return Cow::Borrowed(track_file_path);
    }
    let raw = track_file_path.to_string_lossy();
    let trimmed = raw.trim();
    let mut candidate = if trimmed
        .as_bytes()
        .get(..11)
        .is_some_and(|b| b.eq_ignore_ascii_case(b"sacd-iso://"))
        && trimmed.len() > 11
    {
        &trimmed[11..]
    } else {
        trimmed
    };
    if let Some(idx) = candidate.rfind('#') {
        candidate = &candidate[..idx];
    }
    if let Some(idx) = candidate.rfind('?') {
        candidate = &candidate[..idx];
    }
    let bytes = candidate.as_bytes();
    if bytes.len() >= 3 && bytes[0] == b'/' && bytes[1].is_ascii_alphabetic() && bytes[2] == b':' {
        candidate = &candidate[1..];
    }
    if candidate != raw.as_ref() {
        let p = PathBuf::from(candidate);
        if p.exists() {
            return Cow::Owned(p);
        }
        if let Ok(dec) = urlencoding::decode(candidate) {
            let dp = PathBuf::from(dec.as_ref());
            if dp.exists() {
                return Cow::Owned(dp);
            }
        }
    }
    Cow::Borrowed(track_file_path)
}

/// Optional track identity hints used to match per-track `.lrc` sidecars accurately on sliced
/// `.cue` disc images, multi-disc albums, and `sacd-iso://` virtual tracks without cross-contamination.
#[derive(Debug, Clone, Default)]
pub struct TrackLyricHint<'a> {
    pub title: Option<&'a str>,
    pub artist: Option<&'a str>,
    pub track_no: Option<u32>,
    pub disc_no: Option<u32>,
    pub cue_path: Option<&'a str>,
    pub is_virtual_slice: bool,
}

fn extract_sacd_track_no_from_uri(raw: &str) -> Option<u32> {
    let trimmed = raw.trim();
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("sacd-iso://") {
        let mut rest = &trimmed["sacd-iso://".len()..];
        if rest
            .get(..10)
            .is_some_and(|p| p.eq_ignore_ascii_case("localhost/"))
        {
            rest = &rest[9..];
        }
        if rest
            .get(..6)
            .is_some_and(|p| p.eq_ignore_ascii_case("track/"))
        {
            let digits: String = rest[6..].chars().take_while(|c| c.is_ascii_digit()).collect();
            if let Ok(n) = digits.parse::<u32>() {
                if n > 0 {
                    return Some(n);
                }
            }
        }
    }
    for sep in ['#', '?'] {
        if let Some(idx) = trimmed.rfind(sep) {
            for part in trimmed[idx + 1..].split(['&', '#', '?']) {
                if let Some(val) = part
                    .trim()
                    .strip_prefix("track=")
                    .or_else(|| part.trim().strip_prefix("TRACK="))
                    .or_else(|| part.trim().strip_prefix("trackNo="))
                    .or_else(|| part.trim().strip_prefix("t="))
                {
                    let digits: String = val.chars().take_while(|c| c.is_ascii_digit()).collect();
                    if let Ok(n) = digits.parse::<u32>() {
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

fn count_cue_tracks(cue_path: &Path) -> Option<usize> {
    let meta = fs::metadata(cue_path).ok()?;
    if !meta.is_file() || meta.len() == 0 || meta.len() > 512 * 1024 {
        return None;
    }
    let bytes = fs::read(cue_path).ok()?;
    let text = decode_text_bytes_auto(&bytes);
    let mut count = 0usize;
    for line in text.lines() {
        let trimmed = line.trim_start();
        if trimmed
            .get(..6)
            .is_some_and(|p| p.eq_ignore_ascii_case("TRACK "))
            && trimmed[6..]
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_digit())
        {
            count += 1;
        }
    }
    (count > 0).then_some(count)
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ParsedTrackStem {
    disc_no: Option<u32>,
    track_no: Option<u32>,
    title_norm: String,
    full_norm: String,
}

fn normalize_lyric_token(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut prev_space = true;
    for ch in input.chars() {
        let lc = ch.to_lowercase();
        for c in lc {
            if c.is_alphanumeric() {
                out.push(c);
                prev_space = false;
            } else if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        }
    }
    out.trim().to_string()
}

fn parse_disc_prefix_token(s: &str) -> Option<(u32, &str)> {
    let lower = s.to_ascii_lowercase();
    for prefix in ["cd", "disc", "disk", "d"] {
        if let Some(rest) = lower.strip_prefix(prefix) {
            let after_sep = rest.trim_start_matches([' ', '-', '_']);
            let sep_len = rest.len() - after_sep.len();
            let digits_len = after_sep.bytes().take_while(|b| b.is_ascii_digit()).count();
            if (1..=2).contains(&digits_len) {
                let num_start = prefix.len() + sep_len;
                let num_end = num_start + digits_len;
                let disc_no = s[num_start..num_end].parse::<u32>().ok()?;
                let tail = s[num_end..].trim_start();
                if tail.starts_with(['-', '.', '_', ' ']) {
                    let after_dash = tail.trim_start_matches(['-', '.', '_', ' ']);
                    if !after_dash.is_empty() {
                        return Some((disc_no, after_dash));
                    }
                }
            }
        }
    }
    None
}

fn parse_track_stem_parts(raw_stem: &str) -> ParsedTrackStem {
    let trimmed = raw_stem.trim();
    let full_norm = normalize_lyric_token(trimmed);
    let mut rest = trimmed;
    let mut disc_no: Option<u32> = None;
    let mut track_no: Option<u32> = None;

    if let Some((d, tail)) = parse_disc_prefix_token(rest) {
        disc_no = Some(d);
        rest = tail;
    }

    // `Track 03 - Title` / `track03. Title`
    if disc_no.is_none()
        && rest
            .get(..5)
            .is_some_and(|p| p.eq_ignore_ascii_case("track"))
    {
        let after = rest[5..].trim_start_matches([' ', '-', '_', '.']);
        let digits_len = after.bytes().take_while(|b| b.is_ascii_digit()).count();
        if (1..=3).contains(&digits_len) {
            if let Ok(t) = after[..digits_len].parse::<u32>() {
                let tail = after[digits_len..].trim_start_matches(['.', '-', '_', ' ']);
                if t > 0 && !tail.is_empty() {
                    track_no = Some(t);
                    rest = tail;
                }
            }
        }
    }

    // `<disc>-<track> Title` (e.g. `1-03 渡口`, `01-03. Title`, `1-03 - Title`)
    if track_no.is_none() {
        let d_len = rest.bytes().take_while(|b| b.is_ascii_digit()).count();
        if (1..=2).contains(&d_len) && d_len < rest.len() {
            let after_d = &rest[d_len..];
            if let Some(after_sep) = after_d
                .strip_prefix('-')
                .or_else(|| after_d.strip_prefix('.'))
            {
                let t_len = after_sep.bytes().take_while(|b| b.is_ascii_digit()).count();
                if (1..=3).contains(&t_len) {
                    let after_t = &after_sep[t_len..];
                    // Only treat as `disc-track` when followed by a separator (not e.g. `1999-01`)
                    if disc_no.is_none()
                        && d_len <= 2
                        && after_d.starts_with('-')
                        && after_t.starts_with([' ', '.', '_', '-'])
                    {
                        if let (Ok(d), Ok(t)) = (
                            rest[..d_len].parse::<u32>(),
                            after_sep[..t_len].parse::<u32>(),
                        ) {
                            let tail = after_t.trim_start_matches([' ', '.', '_', '-']);
                            if (1..=99).contains(&d) && (1..=999).contains(&t) && !tail.is_empty() {
                                disc_no = Some(d);
                                track_no = Some(t);
                                rest = tail;
                            }
                        }
                    }
                }
            }
        }
    }

    // `<track>. Title` / `<track> - Title` / `<track>_Title` / `<track> Title`
    if track_no.is_none() {
        let t_len = rest.bytes().take_while(|b| b.is_ascii_digit()).count();
        if (1..=3).contains(&t_len) && t_len < rest.len() {
            let after_t = &rest[t_len..];
            if after_t.starts_with(['.', '-', '_', ' ', '、']) {
                if let Ok(t) = rest[..t_len].parse::<u32>() {
                    let tail = after_t.trim_start_matches(['.', '-', '_', ' ', '、']);
                    if (1..=999).contains(&t) && !tail.is_empty() {
                        track_no = Some(t);
                        rest = tail;
                    }
                }
            }
        }
    }

    let title_norm = normalize_lyric_token(rest);
    ParsedTrackStem {
        disc_no,
        track_no,
        title_norm,
        full_norm,
    }
}

fn title_matches_candidate(
    cand_title_norm: &str,
    target_title_norm: &str,
    target_artist_norm: &str,
) -> bool {
    if cand_title_norm.is_empty() || target_title_norm.is_empty() {
        return false;
    }
    if cand_title_norm == target_title_norm {
        return true;
    }
    if !target_artist_norm.is_empty() {
        let artist_title = format!("{target_artist_norm} {target_title_norm}");
        let title_artist = format!("{target_title_norm} {target_artist_norm}");
        if cand_title_norm == artist_title || cand_title_norm == title_artist {
            return true;
        }
    }
    false
}

fn strip_prefix_case_insensitive<'a>(haystack: &'a str, prefix: &str) -> Option<&'a str> {
    if prefix.is_empty() {
        return None;
    }
    let mut h_chars = haystack.char_indices().peekable();
    for p_ch in prefix.chars() {
        let mut p_low = p_ch.to_lowercase();
        let (_, h_ch) = h_chars.next()?;
        let mut h_low = h_ch.to_lowercase();
        loop {
            match (p_low.next(), h_low.next()) {
                (Some(pc), Some(hc)) if pc == hc => continue,
                (None, None) => break,
                _ => return None,
            }
        }
    }
    let next_byte = h_chars.peek().map(|&(idx, _)| idx).unwrap_or(haystack.len());
    Some(&haystack[next_byte..])
}

fn match_stem_track_suffix(cand_stem: &str, base_stem: &str) -> Option<u32> {
    let tail = strip_prefix_case_insensitive(cand_stem.trim(), base_stem.trim())?;
    let first = tail.chars().next()?;
    if !matches!(first, '_' | '-' | ' ' | '.') {
        return None;
    }
    let after_sep = tail.trim_start_matches(['_', '-', ' ', '.']).trim_end();
    if after_sep.is_empty()
        || after_sep.len() > 3
        || !after_sep.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let num = after_sep.parse::<u32>().ok()?;
    (num > 0).then_some(num)
}

fn score_lrc_candidate(
    cand_stem: &str,
    exact_track_stem: Option<&str>,
    exact_cue_stem: Option<&str>,
    allow_stem_match: bool,
    target_disc: Option<u32>,
    target_track: Option<u32>,
    target_title_norm: &str,
    target_artist_norm: &str,
) -> u32 {
    if allow_stem_match {
        if let Some(stem) = exact_track_stem {
            if cand_stem.eq_ignore_ascii_case(stem) {
                return 100;
            }
        }
    }

    // Per-track CUE / virtual-slice matching: `<cue_stem>_<track_no>.lrc` or
    // `<audio_stem>-<track_no>.lrc` (e.g. `11月的蕭邦_3.lrc`, `11月的蕭邦_03.lrc`,
    // `CDImage-03.lrc`). Scores 98 (above whole-disc 95) on exact track match,
    // and 0 on mismatched track digits to prevent cross-track contamination.
    let per_track_stems: [Option<&str>; 2] = if !allow_stem_match || exact_cue_stem.is_some() {
        [exact_cue_stem, exact_track_stem]
    } else {
        [None, None]
    };
    for stem in per_track_stems.into_iter().flatten() {
        if let Some(num) = match_stem_track_suffix(cand_stem, stem) {
            if Some(num) == target_track {
                return 98;
            }
            if target_track.is_some() {
                return 0;
            }
        }
    }

    if allow_stem_match {
        if let Some(cue_stem) = exact_cue_stem {
            if cand_stem.eq_ignore_ascii_case(cue_stem) {
                return 95;
            }
        }
    }

    let cand = parse_track_stem_parts(cand_stem);

    // Cross-contamination guards: conflicting disc/track numbers ALWAYS reject
    if let (Some(cd), Some(td)) = (cand.disc_no, target_disc) {
        if cd != td {
            return 0;
        }
    }
    if let (Some(ct), Some(tt)) = (cand.track_no, target_track) {
        if ct != tt {
            return 0;
        }
    }

    let title_ok =
        title_matches_candidate(&cand.title_norm, target_title_norm, target_artist_norm);
    let full_ok = !target_title_norm.is_empty()
        && title_matches_candidate(&cand.full_norm, target_title_norm, target_artist_norm);

    if title_ok {
        if target_disc.is_some()
            && target_track.is_some()
            && cand.disc_no == target_disc
            && cand.track_no == target_track
        {
            return 90;
        }
        if target_track.is_some() && cand.track_no == target_track {
            return 85;
        }
        if cand.track_no.is_none() && cand.disc_no.is_none() {
            let is_meaningful_title = target_title_norm.chars().count() >= 2
                || target_title_norm.chars().any(|c| !c.is_ascii());
            if !target_artist_norm.is_empty()
                && (cand.full_norm == format!("{target_artist_norm} {target_title_norm}")
                    || cand.full_norm == format!("{target_title_norm} {target_artist_norm}"))
            {
                return 80;
            }
            if is_meaningful_title {
                return 70;
            }
        }
    } else if full_ok && cand.track_no.is_none() && cand.disc_no.is_none() {
        let is_meaningful_title = target_title_norm.chars().count() >= 2
            || target_title_norm.chars().any(|c| !c.is_ascii());
        if is_meaningful_title {
            return 70;
        }
    }

    0
}

fn push_unique_dir(dirs: &mut Vec<PathBuf>, seen: &mut HashSet<String>, dir: &Path) {
    if !dir.is_dir() {
        return;
    }
    let key = normalized_dedup_key(dir);
    if seen.insert(key) {
        dirs.push(dir.to_path_buf());
    }
}

/// Load synchronized/plain lyrics and high-res booklet images for a track.
pub fn load_track_media_assets(
    track_id: &str,
    track_file_path: &Path,
    album_folder_path: Option<&Path>,
) -> TrackMediaAssets {
    load_track_media_assets_for_track(track_id, track_file_path, album_folder_path, None, None)
}

/// Load lyrics and booklet images with an optional `booklet_cache_dir` for extracting embedded
/// supplemental pictures (`Leaflet`/`CoverBack`/`Media`/`Artist`) when no folder scans exist.
pub fn load_track_media_assets_with_cache(
    track_id: &str,
    track_file_path: &Path,
    album_folder_path: Option<&Path>,
    booklet_cache_dir: Option<&Path>,
) -> TrackMediaAssets {
    load_track_media_assets_for_track(
        track_id,
        track_file_path,
        album_folder_path,
        booklet_cache_dir,
        None,
    )
}

/// Load per-track lyrics (with strict `.cue` / `sacd-iso://` / multi-disc sidecar matching)
/// and high-res album booklet images.
pub fn load_track_media_assets_for_track(
    track_id: &str,
    track_file_path: &Path,
    album_folder_path: Option<&Path>,
    booklet_cache_dir: Option<&Path>,
    lyric_hint: Option<&TrackLyricHint<'_>>,
) -> TrackMediaAssets {
    let raw_track_str = track_file_path.to_string_lossy();
    let effective_track = resolve_effective_track_path(track_file_path);
    let track_ref = effective_track.as_ref();

    let mut synced_lyrics = Vec::new();
    let mut plain_lyrics = None;
    let mut lyric_source = None;

    if let Some((synced, plain)) =
        load_sibling_lrc_for_track(&raw_track_str, track_ref, album_folder_path, lyric_hint)
    {
        synced_lyrics = synced;
        plain_lyrics = plain;
        lyric_source = Some("lrcFile".to_string());
    } else if let Some((synced, plain)) = probe_embedded_lyrics(track_ref) {
        synced_lyrics = synced;
        plain_lyrics = plain;
        lyric_source = Some("embedded".to_string());
    }

    let mut booklet_images = album_folder_path
        .or_else(|| track_ref.parent())
        .map(scan_booklet_images)
        .unwrap_or_default();

    let booklet_pdfs = album_folder_path
        .or_else(|| track_ref.parent())
        .map(scan_booklet_pdfs)
        .unwrap_or_default();

    if booklet_images.is_empty() {
        if let Some(cache_root) = booklet_cache_dir {
            booklet_images = extract_embedded_booklet_images(track_ref, cache_root);
        }
    }

    TrackMediaAssets {
        track_id: track_id.to_string(),
        synced_lyrics,
        plain_lyrics,
        lyric_source,
        booklet_images,
        booklet_pdfs,
        lyric_offset_ms: 0,
        can_save_lrc_to_album: false,
    }
}

fn has_pdf_magic(path: &Path) -> bool {
    let Ok(mut file) = File::open(path) else {
        return false;
    };
    let mut header = [0u8; 16];
    let Ok(n) = file.read(&mut header) else {
        return false;
    };
    if n < 5 {
        return false;
    }
    header[..n].windows(5).any(|w| w == b"%PDF-")
}

fn pdf_priority_rank(file_name: &str) -> u8 {
    let lower = file_name.to_ascii_lowercase();
    if lower.contains("booklet") || lower.contains("liner") || file_name.contains("画册") {
        0
    } else {
        1
    }
}

fn maybe_collect_booklet_pdf(
    album_folder: &Path,
    scope_rank: u8,
    path: &Path,
    seen_keys: &mut HashSet<String>,
    collected: &mut Vec<(u8, u8, String, BookletPdfItem)>,
) {
    let Some(file_name) = path.file_name().and_then(|n| n.to_str()) else {
        return;
    };
    if is_junk_filename(file_name) {
        return;
    }
    let is_pdf = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("pdf"));
    if !is_pdf {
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
        pdf_priority_rank(file_name),
        scope_rank,
        rel_sort_key,
        BookletPdfItem {
            path: path.to_string_lossy().into_owned(),
            file_name: file_name.to_string(),
            size_bytes: meta.len(),
        },
    ));
}

fn collect_booklet_pdfs_in_folder(
    base_folder: &Path,
    scope_rank: u8,
    seen_keys: &mut HashSet<String>,
    collected: &mut Vec<(u8, u8, String, BookletPdfItem)>,
) {
    let Ok(read_dir) = fs::read_dir(base_folder) else {
        return;
    };
    let mut subdirs: Vec<PathBuf> = Vec::new();
    for entry in read_dir.flatten() {
        let path = entry.path();
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_file() {
            maybe_collect_booklet_pdf(base_folder, scope_rank, &path, seen_keys, collected);
        } else if ft.is_dir() {
            if let Some(dir_name) = path.file_name().and_then(|n| n.to_str()) {
                if !is_junk_directory_name(dir_name) && is_booklet_subdir_name(dir_name) {
                    subdirs.push(path);
                }
            }
        }
    }
    for subdir in subdirs {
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
                    base_folder,
                    scope_rank,
                    entry.path(),
                    seen_keys,
                    collected,
                );
            }
        }
    }
}

/// Scan `album_folder` and its `Booklet / Scans / Artwork` subfolders (plus multi-disc boxset
/// parent directory) for valid digital liner-note `.pdf` booklets.
pub fn scan_booklet_pdfs(album_folder: &Path) -> Vec<BookletPdfItem> {
    if !album_folder.is_dir() {
        return Vec::new();
    }
    let mut seen_keys = HashSet::new();
    let mut collected = Vec::new();
    collect_booklet_pdfs_in_folder(album_folder, 0, &mut seen_keys, &mut collected);

    if is_multi_disc_subfolder(album_folder) {
        if let Some(parent_dir) = album_folder.parent() {
            if parent_dir.is_dir() && is_safe_boxset_parent_dir(parent_dir) {
                collect_booklet_pdfs_in_folder(parent_dir, 1, &mut seen_keys, &mut collected);
            }
        }
    }

    collected.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| a.1.cmp(&b.1))
            .then_with(|| natural_cmp(&a.2, &b.2))
            .then_with(|| natural_cmp(&a.3.file_name, &b.3.file_name))
    });
    collected.into_iter().map(|(_, _, _, item)| item).collect()
}

fn classify_rip_log_tool(content: &str) -> &'static str {
    let head: String = content.chars().take(1024).collect();
    let lower = head.to_ascii_lowercase();
    if lower.contains("exact audio copy") || lower.contains("eac extraction logfile") {
        "EAC"
    } else if lower.contains("x lossless decoder") || lower.contains("xld extraction logfile") {
        "XLD"
    } else if lower.contains("cueripper") {
        "CUERipper"
    } else if lower.contains("dbpoweramp") {
        "dBpoweramp"
    } else {
        "抓轨日志"
    }
}

fn maybe_collect_rip_log(
    album_folder: &Path,
    scope_rank: u8,
    path: &Path,
    seen_keys: &mut HashSet<String>,
    collected: &mut Vec<(u8, String, RipLogEntry)>,
) {
    let Some(file_name) = path.file_name().and_then(|n| n.to_str()) else {
        return;
    };
    if is_junk_filename(file_name) {
        return;
    }
    let is_log = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("log"));
    if !is_log {
        return;
    }
    let Ok(meta) = fs::metadata(path) else {
        return;
    };
    if !meta.is_file() || meta.len() == 0 {
        return;
    }
    if has_appledouble_magic(path) {
        return;
    }
    let dedup_key = normalized_dedup_key(path);
    if !seen_keys.insert(dedup_key) {
        return;
    }
    let Ok(mut file) = File::open(path) else {
        return;
    };
    let read_cap = meta.len().min(MAX_RIP_LOG_FILE_BYTES) as usize;
    let mut raw = vec![0u8; read_cap];
    let Ok(n) = file.read(&mut raw) else {
        return;
    };
    raw.truncate(n);
    let (decoded, enc_label) = decode_text_bytes_with_encoding_label(&raw);
    let normalized_text = decoded.replace("\r\n", "\n").replace('\r', "\n");
    let trimmed = normalized_text.trim();
    if trimmed.is_empty() {
        return;
    }
    let ripper = classify_rip_log_tool(trimmed);
    let rel_sort_key = path
        .strip_prefix(album_folder)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/");
    let mut content = trimmed.to_string();
    if meta.len() > MAX_RIP_LOG_FILE_BYTES {
        content.push_str("\n\n[已截断：仅显示前 512 KB 日志内容]");
    }
    collected.push((
        scope_rank,
        rel_sort_key,
        RipLogEntry {
            file_name: file_name.to_string(),
            path: path.to_string_lossy().into_owned(),
            size_bytes: meta.len(),
            ripper: ripper.to_string(),
            encoding: enc_label.to_string(),
            content,
        },
    ));
}

fn collect_rip_logs_in_folder(
    base_folder: &Path,
    scope_rank: u8,
    seen_keys: &mut HashSet<String>,
    collected: &mut Vec<(u8, String, RipLogEntry)>,
) {
    let Ok(read_dir) = fs::read_dir(base_folder) else {
        return;
    };
    let mut subdirs = Vec::new();
    for entry in read_dir.flatten() {
        let path = entry.path();
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_file() {
            maybe_collect_rip_log(base_folder, scope_rank, &path, seen_keys, collected);
        } else if ft.is_dir() {
            if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                let lower = name.trim().to_ascii_lowercase();
                if !is_junk_directory_name(name)
                    && (lower == "log"
                        || lower == "logs"
                        || lower == "rip"
                        || lower == "eac"
                        || lower == "xld"
                        || lower.starts_with("cd")
                        || lower.starts_with("disc"))
                {
                    subdirs.push(path);
                }
            }
        }
    }
    for sub in subdirs {
        if let Ok(entries) = fs::read_dir(&sub) {
            for entry in entries.flatten() {
                if entry.file_type().map(|t| t.is_file()).unwrap_or(false) {
                    maybe_collect_rip_log(
                        base_folder,
                        scope_rank,
                        &entry.path(),
                        seen_keys,
                        collected,
                    );
                }
            }
        }
    }
}

/// Discover and auto-decode EAC / XLD / CUERipper `.log` rip logs for a track file or album directory.
pub fn scan_album_rip_logs(folder_or_track_path: &Path) -> Vec<RipLogEntry> {
    let eff = resolve_effective_track_path(folder_or_track_path);
    let album_folder = if eff.is_dir() {
        eff.as_ref()
    } else if let Some(parent) = eff.parent() {
        parent
    } else {
        return Vec::new();
    };
    if !album_folder.is_dir() {
        return Vec::new();
    }

    let mut seen_keys = HashSet::new();
    let mut collected = Vec::new();
    collect_rip_logs_in_folder(album_folder, 0, &mut seen_keys, &mut collected);

    if is_multi_disc_subfolder(album_folder) {
        if let Some(parent_dir) = album_folder.parent() {
            if parent_dir.is_dir() && is_safe_boxset_parent_dir(parent_dir) {
                collect_rip_logs_in_folder(parent_dir, 1, &mut seen_keys, &mut collected);
            }
        }
    }

    collected.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| natural_cmp(&a.1, &b.1))
            .then_with(|| natural_cmp(&a.2.file_name, &b.2.file_name))
    });
    collected.into_iter().map(|(_, _, item)| item).collect()
}

/// Build a deterministic private cache key (MD5 hex) for a track's online lyrics & offset lookup.
pub fn build_track_lyric_cache_key(
    track_id: &str,
    raw_track_path: &str,
    track_no: Option<u32>,
    title: Option<&str>,
    artist: Option<&str>,
) -> String {
    let tid = track_id.trim();
    if !tid.is_empty() && !tid.starts_with("adhoc-") {
        return md5_hex(format!("tid:{tid}").as_bytes());
    }
    let raw = format!(
        "p:{}|t:{}|ti:{}|ar:{}",
        raw_track_path.trim().replace('\\', "/").to_ascii_lowercase(),
        track_no.unwrap_or(0),
        title.unwrap_or("").trim().to_ascii_lowercase(),
        artist.unwrap_or("").trim().to_ascii_lowercase(),
    );
    md5_hex(raw.as_bytes())
}

pub fn lyrics_cache_file_path(files_dir: &Path, cache_key: &str) -> PathBuf {
    files_dir.join("lyrics_cache").join(format!("{cache_key}.lrc"))
}

/// Load previously matched online lyrics from `<files_dir>/lyrics_cache/<key>.lrc` if present.
pub fn load_cached_online_lyrics(
    files_dir: &Path,
    cache_key: &str,
) -> Option<(Vec<LyricLine>, Option<String>)> {
    let path = lyrics_cache_file_path(files_dir, cache_key);
    let meta = fs::metadata(&path).ok()?;
    if !meta.is_file() || meta.len() == 0 || meta.len() > MAX_LRC_FILE_BYTES {
        return None;
    }
    let bytes = fs::read(&path).ok()?;
    let (synced, plain) = decode_lrc_bytes_with_gb18030_fallback(&bytes);
    if !synced.is_empty() || plain.is_some() {
        Some((synced, plain))
    } else {
        None
    }
}

/// Clean edition/format brackets (`[24-96]`, `(SACD)`, `(Remastered)`, `Disc 1`) before querying `lrclib.net`.
pub fn clean_lyric_search_term(raw: &str) -> String {
    let mut s = raw.trim().to_string();
    // Strip leading track numbers like "01. " or "03 - "
    let bytes = s.as_bytes();
    let dlen = bytes.iter().take_while(|b| b.is_ascii_digit()).count();
    if (1..=3).contains(&dlen) && dlen < s.len() {
        let rest = &s[dlen..];
        if rest.starts_with(['.', '-', '_', ' ']) {
            let trimmed_rest = rest.trim_start_matches(['.', '-', '_', ' ']);
            if !trimmed_rest.is_empty() {
                s = trimmed_rest.to_string();
            }
        }
    }
    let mut out = String::with_capacity(s.len());
    let mut depth = 0u32;
    for ch in s.chars() {
        match ch {
            '[' | '(' | '【' | '（' => {
                depth = depth.saturating_add(1);
            }
            ']' | ')' | '】' | '）' => {
                if depth > 0 {
                    depth -= 1;
                }
            }
            _ if depth == 0 => out.push(ch),
            _ => {}
        }
    }
    let collapsed = out.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        s
    } else {
        collapsed
    }
}

#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct LrclibRecord {
    #[serde(default)]
    track_name: Option<String>,
    #[serde(default)]
    artist_name: Option<String>,
    #[serde(default)]
    duration: Option<f64>,
    #[serde(default)]
    synced_lyrics: Option<String>,
    #[serde(default)]
    plain_lyrics: Option<String>,
}

fn score_lrclib_candidate(
    rec: &LrclibRecord,
    target_title_norm: &str,
    target_artist_norm: &str,
    target_duration_secs: Option<f64>,
) -> Option<(i32, String)> {
    let synced = rec
        .synced_lyrics
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let plain = rec
        .plain_lyrics
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let chosen = synced.or(plain)?;

    let mut score: i32 = if synced.is_some() { 100 } else { 20 };

    if let (Some(target_dur), Some(cand_dur)) = (target_duration_secs, rec.duration) {
        if target_dur > 5.0 && cand_dur > 5.0 {
            let diff = (target_dur - cand_dur).abs();
            if diff > 25.0 {
                return None;
            } else if diff <= 3.0 {
                score += 60;
            } else if diff <= 8.0 {
                score += 30;
            }
        }
    }

    let cand_title_norm = rec
        .track_name
        .as_deref()
        .map(normalize_lyric_token)
        .unwrap_or_default();
    let cand_artist_norm = rec
        .artist_name
        .as_deref()
        .map(normalize_lyric_token)
        .unwrap_or_default();

    if !target_title_norm.is_empty() && cand_title_norm == target_title_norm {
        score += 40;
    }
    if !target_artist_norm.is_empty() && cand_artist_norm == target_artist_norm {
        score += 30;
    }

    Some((score, chosen.to_string()))
}

/// Query open synced lyrics (`lrclib.net`) with a strict `4s` total timeout, caching any match
/// atomically into `<files_dir>/lyrics_cache/<cache_key>.lrc` (offline/timeout returns `Ok(None)`).
pub async fn fetch_online_lyrics_lrclib(
    files_dir: &Path,
    cache_key: &str,
    title: &str,
    artist: &str,
    album: Option<&str>,
    duration_secs: Option<f64>,
) -> Option<(Vec<LyricLine>, Option<String>)> {
    let clean_title = clean_lyric_search_term(title);
    if clean_title.is_empty() {
        return None;
    }
    let clean_artist = clean_lyric_search_term(artist);
    let clean_album = album.map(clean_lyric_search_term).filter(|s| !s.is_empty());

    let client = &*LRCLIB_HTTP_CLIENT;

    let target_title_norm = normalize_lyric_token(&clean_title);
    let target_artist_norm = normalize_lyric_token(&clean_artist);

    let fetch_fut = async {
        // 1. Exact `/api/get` lookup when artist is available
        if !clean_artist.is_empty() {
            let mut params: Vec<(&str, String)> = vec![
                ("track_name", clean_title.clone()),
                ("artist_name", clean_artist.clone()),
            ];
            if let Some(ref alb) = clean_album {
                params.push(("album_name", alb.clone()));
            }
            if let Some(dur) = duration_secs.filter(|&d| d.is_finite() && d > 5.0) {
                params.push(("duration", (dur.round() as u64).to_string()));
            }
            if let Ok(resp) = client
                .get("https://lrclib.net/api/get")
                .query(&params)
                .send()
                .await
            {
                if resp.status().is_success() {
                    if let Ok(raw) = crate::read_http_bytes_bounded(
                        resp,
                        MAX_LRCLIB_JSON_BYTES,
                        "LRCLIB 歌词 JSON",
                    )
                    .await
                    {
                        if let Ok(rec) = serde_json::from_slice::<LrclibRecord>(&raw) {
                            if let Some((_, text)) = score_lrclib_candidate(
                                &rec,
                                &target_title_norm,
                                &target_artist_norm,
                                duration_secs,
                            ) {
                                if rec
                                    .synced_lyrics
                                    .as_deref()
                                    .is_some_and(|s| !s.trim().is_empty())
                                {
                                    return Some(text);
                                }
                            }
                        }
                    }
                }
            }
        }

        // 2. Fallback `/api/search` query
        let mut search_params: Vec<(&str, String)> = vec![("track_name", clean_title.clone())];
        if !clean_artist.is_empty() {
            search_params.push(("artist_name", clean_artist.clone()));
        }
        if let Ok(resp) = client
            .get("https://lrclib.net/api/search")
            .query(&search_params)
            .send()
            .await
        {
            if resp.status().is_success() {
                if let Ok(raw) = crate::read_http_bytes_bounded(
                    resp,
                    MAX_LRCLIB_JSON_BYTES,
                    "LRCLIB 歌词检索 JSON",
                )
                .await
                {
                    if let Ok(records) = serde_json::from_slice::<Vec<LrclibRecord>>(&raw) {
                        let best = records
                            .iter()
                            .filter_map(|r| {
                                score_lrclib_candidate(
                                    r,
                                    &target_title_norm,
                                    &target_artist_norm,
                                    duration_secs,
                                )
                            })
                            .max_by_key(|(score, _)| *score);
                        if let Some((_, text)) = best {
                            return Some(text);
                        }
                    }
                }
            }
        }
        None
    };

    let matched_text = tokio::time::timeout(std::time::Duration::from_secs(4), fetch_fut)
        .await
        .ok()??;

    let (synced, plain) = parse_lrc_text(&matched_text);
    if synced.is_empty() && plain.is_none() {
        return None;
    }

    let cache_path = lyrics_cache_file_path(files_dir, cache_key);
    let _ = write_file_atomic_unique(&cache_path, matched_text.as_bytes());
    Some((synced, plain))
}

/// Atomically write `bytes` to `dest` via a PID+counter unique temporary sibling file, removing
/// the temporary file immediately on any write/rename failure so concurrent writers never race
/// and exFAT MicroSD cards never see truncated `.lrc` files or orphaned `.tmp` debris.
pub(crate) fn write_file_atomic_unique(dest: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)?;
    }
    let parent = dest.parent().unwrap_or_else(|| Path::new("."));
    let base_name = dest
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("lyrics.lrc");
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_path = parent.join(format!(".{base_name}.{}.{seq}.tmp", std::process::id()));

    let write_res = (|| -> std::io::Result<()> {
        let mut f = fs::File::create(&tmp_path)?;
        f.write_all(bytes)?;
        let _ = f.sync_all();
        Ok(())
    })();

    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }

    if let Err(err) = fs::rename(&tmp_path, dest) {
        // Windows / some exFAT mounts reject rename-over-existing; fall back safely without
        // leaving orphaned `.tmp` debris behind.
        if dest.exists() {
            let _ = fs::remove_file(dest);
            if fs::rename(&tmp_path, dest).is_ok() {
                return Ok(());
            }
        }
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }
    Ok(())
}

fn sanitize_lrc_filename_stem(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.trim().chars() {
        match ch {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => out.push('_'),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    let trimmed = out.trim_matches(['.', ' ']).to_string();
    if trimmed.is_empty() {
        "lyrics".to_string()
    } else {
        trimmed
    }
}

/// Write a cached online `.lrc` file as a sibling `.lrc` inside the track's album directory
/// without ever modifying or touching the lossless audio source file itself.
pub fn save_cached_lrc_to_album_dir(
    files_dir: &Path,
    cache_key: &str,
    track_file_path: &Path,
    album_folder_path: Option<&Path>,
    is_virtual_slice: bool,
    track_no: Option<u32>,
    title: Option<&str>,
) -> crate::error::AppResult<PathBuf> {
    let cache_path = lyrics_cache_file_path(files_dir, cache_key);
    if !cache_path.is_file() {
        return Err(crate::error::AppError::NotFound(
            "尚未缓存可写入的在线歌词文件".to_string(),
        ));
    }
    let effective_track = resolve_effective_track_path(track_file_path);
    let target_dir = if let Some(p) = effective_track.parent().filter(|d| d.is_dir()) {
        p.to_path_buf()
    } else if let Some(a) = album_folder_path.filter(|d| d.is_dir()) {
        a.to_path_buf()
    } else {
        return Err(crate::error::AppError::NotFound(
            "无法定位可写入的专辑目录".to_string(),
        ));
    };

    let stem = if !is_virtual_slice {
        effective_track
            .file_stem()
            .and_then(|s| s.to_str())
            .map(sanitize_lrc_filename_stem)
            .unwrap_or_else(|| "lyrics".to_string())
    } else {
        let safe_title = title
            .map(sanitize_lrc_filename_stem)
            .unwrap_or_else(|| "track".to_string());
        if let Some(tno) = track_no.filter(|&n| n > 0) {
            format!("{tno:02} - {safe_title}")
        } else {
            safe_title
        }
    };

    let dest_path = target_dir.join(format!("{stem}.lrc"));
    let content = fs::read(&cache_path)?;
    write_file_atomic_unique(&dest_path, &content)?;
    Ok(dest_path)
}

fn decode_lrc_bytes_with_gb18030_fallback(bytes: &[u8]) -> (Vec<LyricLine>, Option<String>) {
    let decoded = decode_text_bytes_auto(bytes);
    let (synced, plain) = parse_lrc_text(&decoded);
    if !synced.is_empty() || plain.is_some() {
        return (synced, plain);
    }
    // If UTF-8 failed and auto-detection produced no lyrics, force direct GB18030 decode
    if std::str::from_utf8(bytes).is_err() {
        let stripped = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
        let (gb_cow, _) = GB18030.decode_without_bom_handling(stripped);
        return parse_lrc_text(gb_cow.trim_start_matches('\u{FEFF}'));
    }
    (Vec::new(), None)
}

fn load_sibling_lrc_for_track(
    raw_track_str: &str,
    track_file_path: &Path,
    album_folder_path: Option<&Path>,
    lyric_hint: Option<&TrackLyricHint<'_>>,
) -> Option<(Vec<LyricLine>, Option<String>)> {
    let lrc_path =
        find_sibling_lrc_path_for_track(raw_track_str, track_file_path, album_folder_path, lyric_hint)?;
    let meta = fs::metadata(&lrc_path).ok()?;
    if meta.len() == 0 || meta.len() > MAX_LRC_FILE_BYTES {
        return None;
    }
    let bytes = fs::read(&lrc_path).ok()?;
    if bytes.is_empty() || bytes.starts_with(&APPLEDOUBLE_MAGIC) {
        return None;
    }
    let (synced, plain) = decode_lrc_bytes_with_gb18030_fallback(&bytes);
    if !synced.is_empty() || plain.is_some() {
        Some((synced, plain))
    } else {
        None
    }
}

fn find_sibling_lrc_path_for_track(
    raw_track_str: &str,
    track_file_path: &Path,
    album_folder_path: Option<&Path>,
    lyric_hint: Option<&TrackLyricHint<'_>>,
) -> Option<PathBuf> {
    let raw_cue = lyric_hint.and_then(|h| h.cue_path).map(str::trim);
    let sacd_track_from_uri = extract_sacd_track_no_from_uri(raw_track_str)
        .or_else(|| raw_cue.and_then(extract_sacd_track_no_from_uri));
    let is_sacd_virtual = sacd_track_from_uri.is_some()
        || raw_track_str.to_ascii_lowercase().starts_with("sacd-iso://")
        || raw_cue.is_some_and(|c| c.to_ascii_lowercase().starts_with("sacd-iso://"));

    let cue_file_path: Option<PathBuf> = raw_cue
        .filter(|c| {
            !c.is_empty()
                && !c
                    .get(..11)
                    .is_some_and(|p| p.eq_ignore_ascii_case("sacd-iso://"))
                && !c
                    .get(..15)
                    .is_some_and(|p| p.eq_ignore_ascii_case("embedded-cue://"))
        })
        .map(PathBuf::from);
    let cue_track_count = cue_file_path.as_deref().and_then(count_cue_tracks);
    let is_single_track_cue = cue_track_count == Some(1);
    let is_multi_track_cue = cue_track_count.is_some_and(|c| c > 1);

    let is_virtual_slice = is_sacd_virtual
        || is_multi_track_cue
        || (lyric_hint.is_some_and(|h| h.is_virtual_slice) && !is_single_track_cue);
    let allow_stem_match = !is_virtual_slice;

    let file_stem = track_file_path
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty() && !is_junk_filename(s));
    let cue_stem = cue_file_path
        .as_deref()
        .and_then(|p| p.file_stem())
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty() && !is_junk_filename(s));

    let parsed_file_stem = if allow_stem_match {
        file_stem.map(parse_track_stem_parts)
    } else {
        None
    };

    let target_disc = lyric_hint
        .and_then(|h| h.disc_no)
        .filter(|&d| d > 0)
        .or_else(|| parsed_file_stem.as_ref().and_then(|p| p.disc_no));
    let target_track = lyric_hint
        .and_then(|h| h.track_no)
        .filter(|&t| t > 0)
        .or(sacd_track_from_uri)
        .or_else(|| parsed_file_stem.as_ref().and_then(|p| p.track_no));
    let target_title_norm = lyric_hint
        .and_then(|h| h.title)
        .map(normalize_lyric_token)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            parsed_file_stem
                .as_ref()
                .map(|p| p.title_norm.clone())
                .filter(|s| !s.is_empty())
        })
        .unwrap_or_default();
    let target_artist_norm = lyric_hint
        .and_then(|h| h.artist)
        .map(normalize_lyric_token)
        .unwrap_or_default();

    // Fast O(1) direct lookups for standalone non-CUE tracks (exact file stem scores 100).
    // For CUE tracks (including single-track CUE), fall through to candidate scoring so
    // per-track `<cue_stem>_<track_no>.lrc` (98) outranks whole-disc `<cue_stem>.lrc` (95).
    if allow_stem_match && cue_stem.is_none() {
        let mut quick_dirs: Vec<PathBuf> = Vec::new();
        let mut quick_seen: HashSet<String> = HashSet::new();
        if let Some(p) = track_file_path.parent() {
            push_unique_dir(&mut quick_dirs, &mut quick_seen, p);
        }
        for dir in &quick_dirs {
            if let Some(stem) = file_stem {
                for ext in ["lrc", "LRC", "Lrc"] {
                    let cand = dir.join(format!("{stem}.{ext}"));
                    if cand.is_file() && !has_appledouble_magic(&cand) {
                        return Some(cand);
                    }
                }
            }
            for sub in LRC_SUBDIR_NAMES {
                let sub_dir = dir.join(sub);
                if !sub_dir.is_dir() {
                    continue;
                }
                if let Some(stem) = file_stem {
                    for ext in ["lrc", "LRC"] {
                        let cand = sub_dir.join(format!("{stem}.{ext}"));
                        if cand.is_file() && !has_appledouble_magic(&cand) {
                            return Some(cand);
                        }
                    }
                }
            }
        }
    }

    // Collect deduplicated candidate search directories (+ `lyrics/` / `lrc/` subfolders)
    let mut search_dirs: Vec<PathBuf> = Vec::new();
    let mut seen_dirs: HashSet<String> = HashSet::new();
    let mut base_dirs: Vec<&Path> = Vec::new();
    if let Some(p) = track_file_path.parent() {
        base_dirs.push(p);
    }
    if let Some(cp) = cue_file_path.as_deref().and_then(|p| p.parent()) {
        base_dirs.push(cp);
    }
    if let Some(af) = album_folder_path {
        base_dirs.push(af);
    }

    for base in base_dirs {
        push_unique_dir(&mut search_dirs, &mut seen_dirs, base);
        for sub in LRC_SUBDIR_NAMES {
            let sub_dir = base.join(sub);
            push_unique_dir(&mut search_dirs, &mut seen_dirs, &sub_dir);
        }
    }

    // Score every `.lrc` candidate strictly without cross-contaminating other tracks
    let mut best: Option<(u32, usize, PathBuf)> = None;
    for (dir_rank, dir) in search_dirs.iter().enumerate() {
        let Ok(entries) = fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
                continue;
            };
            if !ext.eq_ignore_ascii_case("lrc") {
                continue;
            }
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if is_junk_filename(name) || has_appledouble_magic(&path) {
                continue;
            }
            let Some(cand_stem) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };

            let score = score_lrc_candidate(
                cand_stem,
                file_stem,
                cue_stem,
                allow_stem_match,
                target_disc,
                target_track,
                &target_title_norm,
                &target_artist_norm,
            );
            if score == 0 {
                continue;
            }

            let replace = match &best {
                None => true,
                Some((best_score, best_dir_rank, best_path)) => {
                    score > *best_score
                        || (score == *best_score && dir_rank < *best_dir_rank)
                        || (score == *best_score
                            && dir_rank == *best_dir_rank
                            && path < *best_path)
                }
            };
            if replace {
                best = Some((score, dir_rank, path));
            }
        }
    }

    best.map(|(_, _, p)| p)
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
    let rest = &payload[4..];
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

fn md5_hex(bytes: &[u8]) -> String {
    let mut hasher = Md5::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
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

fn normalize_booklet_cache_base(cache_root: &Path) -> PathBuf {
    let already_booklets = cache_root
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.eq_ignore_ascii_case("booklets"));
    if already_booklets {
        cache_root.to_path_buf()
    } else {
        cache_root.join("booklets")
    }
}

fn dir_size_and_latest_mtime(dir: &Path) -> (u64, SystemTime) {
    let mut total_bytes: u64 = 0;
    let mut latest_mtime = fs::metadata(dir)
        .ok()
        .and_then(|m| m.modified().ok())
        .unwrap_or(UNIX_EPOCH);

    for entry in WalkDir::new(dir).follow_links(false).into_iter().flatten() {
        let ft = entry.file_type();
        if ft.is_symlink() {
            continue;
        }
        if let Ok(meta) = entry.metadata() {
            if let Ok(mtime) = meta.modified() {
                if mtime > latest_mtime {
                    latest_mtime = mtime;
                }
            }
            if ft.is_file() {
                total_bytes = total_bytes.saturating_add(meta.len());
            }
        }
    }
    (total_bytes, latest_mtime)
}

fn prune_booklet_cache_lru(booklets_base: &Path, protect_dir: Option<&Path>, max_bytes: u64) {
    let Ok(read_dir) = fs::read_dir(booklets_base) else {
        return;
    };
    let mut subdirs: Vec<(PathBuf, u64, SystemTime, bool)> = Vec::new();
    let mut total_bytes: u64 = 0;

    for entry in read_dir.flatten() {
        let path = entry.path();
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if !ft.is_dir() {
            continue;
        }
        let (bytes, latest_mtime) = dir_size_and_latest_mtime(&path);
        total_bytes = total_bytes.saturating_add(bytes);
        let is_protected = protect_dir
            .is_some_and(|p| p == path || (p.file_name().is_some() && p.file_name() == path.file_name()));
        subdirs.push((path, bytes, latest_mtime, is_protected));
    }

    if total_bytes <= max_bytes {
        return;
    }

    subdirs.sort_by(|a, b| a.2.cmp(&b.2).then_with(|| a.0.cmp(&b.0)));

    for (sub_path, bytes, _, is_protected) in subdirs {
        if total_bytes <= max_bytes {
            break;
        }
        if is_protected {
            continue;
        }
        if fs::remove_dir_all(&sub_path).is_ok() {
            total_bytes = total_bytes.saturating_sub(bytes);
        }
    }
}

fn extract_embedded_booklet_images(
    track_file_path: &Path,
    cache_root: &Path,
) -> Vec<BookletImageItem> {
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

    let size_bytes = fs::metadata(track_file_path).map(|m| m.len()).unwrap_or(0);
    let key = format!("{}|{}", normalized_dedup_key(track_file_path), size_bytes);
    let booklets_base = normalize_booklet_cache_base(cache_root);
    let booklet_dir = booklets_base.join(md5_hex(key.as_bytes()));
    if fs::create_dir_all(&booklet_dir).is_err() {
        return Vec::new();
    }

    let mut items = Vec::with_capacity(candidates.len());
    for (idx, (_, label, ext, bytes)) in candidates.into_iter().enumerate() {
        let file_name = format!("{:02}_{}.{ext}", idx + 1, label);
        let dest_path = booklet_dir.join(&file_name);
        let len_u64 = bytes.len() as u64;
        let already_cached = fs::metadata(&dest_path)
            .map(|m| m.is_file() && m.len() == len_u64)
            .unwrap_or(false);
        if !already_cached && fs::write(&dest_path, &bytes).is_err() {
            continue;
        }
        items.push(BookletImageItem {
            path: dest_path.to_string_lossy().into_owned(),
            file_name,
            size_bytes: len_u64,
        });
    }
    if !items.is_empty() {
        let _ = fs::write(booklet_dir.join(".lru"), b"");
        prune_booklet_cache_lru(&booklets_base, Some(&booklet_dir), MAX_BOOKLET_CACHE_BYTES);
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

    #[test]
    fn test_decode_text_utf8_gb18030_shift_jis() {
        assert_eq!(decode_text_bytes_auto("高解析母带".as_bytes()), "高解析母带");
        let (gb, _, _) = GB18030.encode("[00:12.34]渡口 - 蔡琴");
        assert_eq!(decode_text_bytes_auto(&gb), "[00:12.34]渡口 - 蔡琴");
        let (sjis, _, _) = SHIFT_JIS.encode("[00:15.00]さくら舞い散る夜の空へ");
        assert_eq!(decode_text_bytes_auto(&sjis), "[00:15.00]さくら舞い散る夜の空へ");
    }

    #[test]
    fn test_parse_lrc_and_scan_booklets() {
        let raw = "[offset:+500]\n[00:12.34][01:00.00]Chorus\n[00:05.00]Verse";
        let (synced, plain) = parse_lrc_text(raw);
        assert!(plain.is_none());
        assert_eq!(synced.len(), 3);
        assert_eq!(synced[0].time_secs, 4.5);
        assert_eq!(synced[1].time_secs, 11.84);
        assert_eq!(synced[2].time_secs, 59.5);

        let dir = tempdir().unwrap();
        let scans = dir.path().join("Scans");
        fs::create_dir_all(&scans).unwrap();
        let img = vec![0xFFu8; 6 * 1024];
        fs::write(scans.join("Page 10.png"), &img).unwrap();
        fs::write(scans.join("Page 2.png"), &img).unwrap();
        fs::write(scans.join("._Page 2.png"), &img).unwrap();
        let items = scan_booklet_images(dir.path());
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].file_name, "Page 2.png");
        assert_eq!(items[1].file_name, "Page 10.png");
    }

    #[test]
    fn test_multi_disc_parent_booklet_discovery_and_sibling_isolation() {
        let dir = tempdir().unwrap();
        let box_root = dir.path().join("Karajan - Beethoven 9 Symphonies");
        let parent_scans = box_root.join("Scans");
        let parent_booklet = box_root.join("Booklet");
        let cd2_dir = box_root.join("CD2");
        fs::create_dir_all(&parent_scans).unwrap();
        fs::create_dir_all(&parent_booklet).unwrap();
        fs::create_dir_all(&cd2_dir).unwrap();

        let img = vec![0xFFu8; 6 * 1024];
        fs::write(box_root.join("box_front.jpg"), &img).unwrap();
        fs::write(parent_scans.join("scan_01.jpg"), &img).unwrap();
        fs::write(parent_booklet.join("booklet_02.png"), &img).unwrap();
        // Sibling disc image inside CD2 must NOT leak when scanning CD1 / Disc 1 / 碟1 / etc.
        fs::write(cd2_dir.join("cd2_disc_label.jpg"), &img).unwrap();

        for sub_name in [
            "CD1",
            "Disc 1",
            "[Disc 1]",
            "碟1",
            "LP1",
            "SACD",
            "Side A",
        ] {
            let sub_dir = box_root.join(sub_name);
            fs::create_dir_all(&sub_dir).unwrap();
            assert!(
                is_multi_disc_subfolder(&sub_dir),
                "expected '{sub_name}' to be recognized as multi-disc subfolder"
            );

            let items = scan_booklet_images(&sub_dir);
            let names: Vec<&str> = items.iter().map(|b| b.file_name.as_str()).collect();
            assert!(names.contains(&"box_front.jpg"), "missing parent cover for {sub_name}");
            assert!(names.contains(&"scan_01.jpg"), "missing parent Scans for {sub_name}");
            assert!(
                names.contains(&"booklet_02.png"),
                "missing parent Booklet for {sub_name}"
            );
            assert!(
                !names.contains(&"cd2_disc_label.jpg"),
                "sibling CD2 image leaked into {sub_name}"
            );
        }

        // Non-disc ordinary album folders must not false-positive
        assert!(!is_multi_disc_subfolder(Path::new("/music/ACDC - Back in Black")));
        assert!(!is_multi_disc_subfolder(Path::new("/music/Disco Classics")));
        assert!(!is_multi_disc_subfolder(Path::new("/music/Sideways OST")));
    }

    #[test]
    fn test_gb18030_external_lrc_and_utf8_bom_timestamp_parsing() {
        let dir = tempdir().unwrap();
        let album_dir = dir.path().join("蔡琴 - 机遇");
        fs::create_dir_all(&album_dir).unwrap();

        // 1. GBK / GB18030 external .lrc (including Cantonese/Traditional GBK chars)
        let track1 = album_dir.join("01 月光小夜曲.flac");
        fs::write(&track1, b"fLaC_dummy").unwrap();
        let gb_lrc_text = "[ti:月光小夜曲]\n[00:08.50]月亮在我窗前徜徉\n[00:16.20]投进了爱的光芒 妳在何方\n";
        let (gb_bytes, _, _) = GB18030.encode(gb_lrc_text);
        fs::write(album_dir.join("01 月光小夜曲.lrc"), &gb_bytes).unwrap();

        let assets1 = load_track_media_assets("t1", &track1, Some(&album_dir));
        assert_eq!(assets1.lyric_source.as_deref(), Some("lrcFile"));
        assert_eq!(assets1.synced_lyrics.len(), 2);
        assert_eq!(assets1.synced_lyrics[0].time_secs, 8.5);
        assert_eq!(assets1.synced_lyrics[0].text, "月亮在我窗前徜徉");
        assert!(assets1.synced_lyrics[1].text.contains("妳在何方"));

        // 2. UTF-8 with BOM (`\u{FEFF}`) immediately before first `[mm:ss.xx]` timestamp
        let track2 = album_dir.join("02 六月茉莉.flac");
        fs::write(&track2, b"fLaC_dummy").unwrap();
        let mut bom_lrc = vec![0xEF, 0xBB, 0xBF];
        bom_lrc.extend_from_slice("[00:03.25]六月茉莉真正美\n\u{FEFF}[00:09.75]郎君生做真古锥\n".as_bytes());
        fs::write(album_dir.join("02 六月茉莉.lrc"), &bom_lrc).unwrap();

        let assets2 = load_track_media_assets("t2", &track2, Some(&album_dir));
        assert_eq!(assets2.lyric_source.as_deref(), Some("lrcFile"));
        assert_eq!(assets2.synced_lyrics.len(), 2);
        assert_eq!(assets2.synced_lyrics[0].time_secs, 3.25);
        assert_eq!(assets2.synced_lyrics[0].text, "六月茉莉真正美");
        assert_eq!(assets2.synced_lyrics[1].time_secs, 9.75);
    }

    #[test]
    fn test_cue_and_multidisc_lrc_matching_without_cross_contamination() {
        let dir = tempdir().unwrap();
        let album_dir = dir.path().join("Test Album");
        fs::create_dir_all(&album_dir).unwrap();

        let cue_img = album_dir.join("Album.flac");
        fs::write(&cue_img, b"fLaC_dummy").unwrap();
        let cue_file = album_dir.join("Album.cue");
        fs::write(
            &cue_file,
            "FILE \"Album.flac\" WAVE\n  TRACK 01 AUDIO\n    TITLE \"First\"\n  TRACK 03 AUDIO\n    TITLE \"渡口\"\n",
        )
        .unwrap();

        // Disc-level image `.lrc` MUST NOT leak into multi-track CUE tracks
        fs::write(album_dir.join("Album.lrc"), "[00:01.00]Wrong Disc Lyric\n").unwrap();
        fs::write(album_dir.join("03. 渡口.lrc"), "[00:05.00]让我与你握别\n").unwrap();
        fs::write(album_dir.join("1-03 渡口.lrc"), "[00:05.00]第一碟渡口\n").unwrap();
        fs::write(album_dir.join("2-03 渡口.lrc"), "[00:05.00]第二碟渡口\n").unwrap();
        fs::write(album_dir.join("03. Other Song.lrc"), "[00:01.00]Wrong Title\n").unwrap();

        let hint_t1 = TrackLyricHint {
            title: Some("First"),
            artist: Some("Artist"),
            track_no: Some(1),
            disc_no: Some(1),
            cue_path: Some(cue_file.to_str().unwrap()),
            is_virtual_slice: true,
        };
        let a1 = load_track_media_assets_for_track("t1", &cue_img, Some(&album_dir), None, Some(&hint_t1));
        assert!(a1.synced_lyrics.is_empty(), "Album.lrc must not leak into track 1");

        let hint_d1t3 = TrackLyricHint {
            title: Some("渡口"),
            artist: Some("蔡琴"),
            track_no: Some(3),
            disc_no: Some(1),
            cue_path: Some(cue_file.to_str().unwrap()),
            is_virtual_slice: true,
        };
        let a3_d1 = load_track_media_assets_for_track("t3d1", &cue_img, Some(&album_dir), None, Some(&hint_d1t3));
        assert_eq!(a3_d1.synced_lyrics[0].text, "第一碟渡口");

        let hint_d2t3 = TrackLyricHint {
            title: Some("渡口"),
            artist: Some("蔡琴"),
            track_no: Some(3),
            disc_no: Some(2),
            cue_path: Some(cue_file.to_str().unwrap()),
            is_virtual_slice: true,
        };
        let a3_d2 = load_track_media_assets_for_track("t3d2", &cue_img, Some(&album_dir), None, Some(&hint_d2t3));
        assert_eq!(a3_d2.synced_lyrics[0].text, "第二碟渡口");

        // Single-track CUE allows exact `<cue_stem>.lrc` match
        let single_dir = dir.path().join("Single");
        fs::create_dir_all(&single_dir).unwrap();
        let single_wav = single_dir.join("audio.wav");
        fs::write(&single_wav, b"RIFF_dummy").unwrap();
        let single_cue = single_dir.join("ExactSingle.cue");
        fs::write(
            &single_cue,
            "FILE \"audio.wav\" WAVE\n  TRACK 01 AUDIO\n    TITLE \"Only One\"\n",
        )
        .unwrap();
        fs::write(single_dir.join("ExactSingle.lrc"), "[00:02.00]Single CUE Matched\n").unwrap();
        let hint_single = TrackLyricHint {
            title: Some("Only One"),
            artist: None,
            track_no: Some(1),
            disc_no: Some(1),
            cue_path: Some(single_cue.to_str().unwrap()),
            is_virtual_slice: true,
        };
        let a_single = load_track_media_assets_for_track(
            "ts",
            &single_wav,
            Some(&single_dir),
            None,
            Some(&hint_single),
        );
        assert_eq!(a_single.synced_lyrics[0].text, "Single CUE Matched");
    }

    #[test]
    fn test_bilingual_lrc_timestamp_coalescing() {
        let raw = "\
[00:12.340]Original Lyric
[00:12.340]中文翻译
[00:12.360]Romaji Line
[00:12.360]中文翻译
[00:12.361]Next Distinct Line
[00:30.00][01:00.00]Chorus EN
[00:30.00][01:00.00]副歌中文
";
        let (synced, plain) = parse_lrc_text(raw);
        assert!(plain.is_none());
        assert_eq!(synced.len(), 4);
        assert_eq!(synced[0].time_secs, 12.34);
        assert_eq!(synced[0].text, "Original Lyric\n中文翻译\nRomaji Line");
        assert_eq!(synced[1].time_secs, 12.361);
        assert_eq!(synced[1].text, "Next Distinct Line");
        assert_eq!(synced[2].time_secs, 30.0);
        assert_eq!(synced[2].text, "Chorus EN\n副歌中文");
        assert_eq!(synced[3].time_secs, 60.0);
        assert_eq!(synced[3].text, "Chorus EN\n副歌中文");
    }

    #[test]
    fn test_cue_per_track_stem_lrc_matching() {
        assert_eq!(
            score_lrc_candidate(
                "11月的蕭邦_3",
                Some("CDImage"),
                Some("11月的蕭邦"),
                false,
                Some(1),
                Some(3),
                "夜曲",
                "周杰伦",
            ),
            98
        );
        assert_eq!(
            score_lrc_candidate(
                "11月的蕭邦_03",
                Some("CDImage"),
                Some("11月的蕭邦"),
                false,
                Some(1),
                Some(3),
                "夜曲",
                "周杰伦",
            ),
            98
        );
        assert_eq!(
            score_lrc_candidate(
                "cdimage-03",
                Some("CDImage"),
                Some("11月的蕭邦"),
                false,
                Some(1),
                Some(3),
                "夜曲",
                "周杰伦",
            ),
            98
        );
        assert_eq!(
            score_lrc_candidate(
                "11月的蕭邦_03",
                Some("CDImage"),
                Some("11月的蕭邦"),
                false,
                Some(1),
                Some(1),
                "夜曲",
                "周杰伦",
            ),
            0
        );

        let dir = tempdir().unwrap();
        let album_dir = dir.path().join("Chopin");
        fs::create_dir_all(&album_dir).unwrap();

        let img = album_dir.join("CDImage.flac");
        fs::write(&img, b"fLaC_dummy").unwrap();
        let cue = album_dir.join("11月的蕭邦.cue");
        fs::write(
            &cue,
            "FILE \"CDImage.flac\" WAVE\n  TRACK 01 AUDIO\n    TITLE \"T1\"\n  TRACK 02 AUDIO\n    TITLE \"T2\"\n  TRACK 03 AUDIO\n    TITLE \"T3\"\n",
        )
        .unwrap();

        fs::write(album_dir.join("11月的蕭邦.lrc"), "[00:01.00]Whole Disc\n").unwrap();
        fs::write(album_dir.join("CDImage-01.lrc"), "[00:01.00]Track One Lyric\n").unwrap();
        fs::write(album_dir.join("11月的蕭邦_02.lrc"), "[00:01.00]Track Two Lyric\n").unwrap();
        fs::write(album_dir.join("11月的蕭邦_3.lrc"), "[00:01.00]Track Three Lyric\n").unwrap();

        let mk_hint = |tno| TrackLyricHint {
            title: Some("Other"),
            artist: None,
            track_no: Some(tno),
            disc_no: Some(1),
            cue_path: Some(cue.to_str().unwrap()),
            is_virtual_slice: true,
        };

        let a1 = load_track_media_assets_for_track("t1", &img, Some(&album_dir), None, Some(&mk_hint(1)));
        assert_eq!(a1.synced_lyrics[0].text, "Track One Lyric");

        let a2 = load_track_media_assets_for_track("t2", &img, Some(&album_dir), None, Some(&mk_hint(2)));
        assert_eq!(a2.synced_lyrics[0].text, "Track Two Lyric");

        let a3 = load_track_media_assets_for_track("t3", &img, Some(&album_dir), None, Some(&mk_hint(3)));
        assert_eq!(a3.synced_lyrics[0].text, "Track Three Lyric");

        // Track 4 has no per-track file -> must NOT pick whole-disc or tracks 1-3
        let a4 = load_track_media_assets_for_track("t4", &img, Some(&album_dir), None, Some(&mk_hint(4)));
        assert!(a4.synced_lyrics.is_empty());

        // Single-track CUE: per-track `<cue_stem>_01.lrc` (98) beats whole-disc `<cue_stem>.lrc` (95)
        let sdir = dir.path().join("SingleCue");
        fs::create_dir_all(&sdir).unwrap();
        let swav = sdir.join("disc.wav");
        fs::write(&swav, b"RIFF_dummy").unwrap();
        let scue = sdir.join("SingleRecital.cue");
        fs::write(
            &scue,
            "FILE \"disc.wav\" WAVE\n  TRACK 01 AUDIO\n    TITLE \"Only\"\n",
        )
        .unwrap();
        fs::write(sdir.join("SingleRecital.lrc"), "[00:01.00]Whole Disc 95\n").unwrap();
        fs::write(sdir.join("SingleRecital_01.lrc"), "[00:01.00]Per Track 98\n").unwrap();
        let shint = TrackLyricHint {
            title: Some("Only"),
            artist: None,
            track_no: Some(1),
            disc_no: Some(1),
            cue_path: Some(scue.to_str().unwrap()),
            is_virtual_slice: true,
        };
        let asingle = load_track_media_assets_for_track("s1", &swav, Some(&sdir), None, Some(&shint));
        assert_eq!(asingle.synced_lyrics[0].text, "Per Track 98");
    }

    #[test]
    fn test_bomless_utf16_le_and_be_lrc_decoding() {
        let sample = "\r\n  [00:05.00]一生所爱\r\n[00:10.50]苦海翻起爱恨\r\n";

        let mut le_bytes = Vec::new();
        for unit in sample.encode_utf16() {
            le_bytes.extend_from_slice(&unit.to_le_bytes());
        }
        let (le_synced, le_plain) = decode_lrc_bytes_with_gb18030_fallback(&le_bytes);
        assert!(le_plain.is_none());
        assert_eq!(le_synced.len(), 2);
        assert_eq!(le_synced[0].time_secs, 5.0);
        assert_eq!(le_synced[0].text, "一生所爱");
        assert_eq!(le_synced[1].time_secs, 10.5);
        assert_eq!(le_synced[1].text, "苦海翻起爱恨");

        let mut be_bytes = Vec::new();
        for unit in sample.encode_utf16() {
            be_bytes.extend_from_slice(&unit.to_be_bytes());
        }
        let (be_synced, be_plain) = decode_lrc_bytes_with_gb18030_fallback(&be_bytes);
        assert!(be_plain.is_none());
        assert_eq!(be_synced.len(), 2);
        assert_eq!(be_synced[0].text, "一生所爱");
        assert_eq!(be_synced[1].text, "苦海翻起爱恨");
    }

    #[test]
    fn test_booklet_cache_normalization_and_lru_pruning() {
        let dir = tempdir().unwrap();
        let cache_root = dir.path().join("cache");
        let booklets_root = cache_root.join("booklets");
        assert_eq!(normalize_booklet_cache_base(&cache_root), booklets_root);
        assert_eq!(normalize_booklet_cache_base(&booklets_root), booklets_root);

        fs::create_dir_all(&booklets_root).unwrap();
        let d_old = booklets_root.join("aaa_old");
        let d_mid = booklets_root.join("bbb_mid");
        let d_new = booklets_root.join("ccc_new");

        fs::create_dir_all(&d_old).unwrap();
        fs::write(d_old.join("01_leaflet.jpg"), vec![0xAAu8; 2000]).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(30));

        fs::create_dir_all(&d_mid).unwrap();
        fs::write(d_mid.join("01_leaflet.jpg"), vec![0xBBu8; 2000]).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(30));

        fs::create_dir_all(&d_new).unwrap();
        fs::write(d_new.join("01_leaflet.jpg"), vec![0xCCu8; 2000]).unwrap();

        prune_booklet_cache_lru(&booklets_root, Some(&d_new), 4500);
        assert!(!d_old.exists(), "oldest booklet cache dir should be pruned");
        assert!(d_mid.exists(), "second newest booklet cache dir should remain");
        assert!(d_new.exists(), "protected newest booklet cache dir must remain");
    }
}
