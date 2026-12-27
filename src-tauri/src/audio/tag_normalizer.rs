//! Safe Local Tag <-> Filename Bidirectional Normalizer (`v11.0`).
//!
//! Redline #0: Pure metadata & filename hygiene — NEVER touches audio samples (including Sony
//! `.dsf` 1-bit DSD payloads), NEVER breaks SQLite `track.id` identity, favorites, playlists,
//! play history, or lyric timeline offsets.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use once_cell::sync::Lazy;
use regex::Regex;
use uuid::Uuid;

use crate::dap::tags::{write_audio_tags, AudioTagPatch};
use crate::db::Database;
use crate::error::{AppError, AppResult};
use crate::models::{
    LocalTrack, TagFilenameApplyRequest, TagFilenameApplyResult, TagFilenameDiffItem,
    TagFilenamePreviewRequest, TagFilenamePreviewResult,
};

const DIR_TAGS_TO_FILENAME: &str = "tagsToFilename";
const DIR_FILENAME_TO_TAGS: &str = "filenameToTags";
const DEFAULT_TAGS_TO_FILENAME_TEMPLATE: &str = "{track:02} {title}";
const SKIP_VIRTUAL_TRACK_REASON: &str = "虚拟分轨跳过物理改名与写签";
const SKIP_DFF_TAG_WRITE_REASON: &str = "DFF 不支持内嵌标签，请先无损重封装为 DSF";
const CONFLICT_DUPLICATE_IN_DIR: &str = "目标文件名与同目录其他曲目冲突";
const CONFLICT_EXISTING_FILE_ON_DISK: &str = "目标文件名与目录中已存在的其他文件冲突";

const MAX_STEM_CHARS: usize = 180;

#[derive(Debug, Clone, Default)]
struct ParsedFilenameMeta {
    disc_no: Option<u32>,
    track_no: Option<u32>,
    artist: Option<String>,
    title: Option<String>,
}

// Precompiled filename parsing regexes (never unwrap in prod via `Regex::new(...).ok()`).
static RE_DISC_TRACK_ARTIST_TITLE: Lazy<Option<Regex>> = Lazy::new(|| {
    Regex::new(r"^\s*(?:(?:[Cc][Dd]|[Dd][Ii][Ss][Cc])\s*)?(\d{1,2})[-._](\d{1,3})\s+[-–—]\s+(.+?)\s+[-–—]\s+(.+?)\s*$").ok()
});
static RE_DISC_TRACK_DASH_TITLE: Lazy<Option<Regex>> = Lazy::new(|| {
    Regex::new(r"^\s*(?:(?:[Cc][Dd]|[Dd][Ii][Ss][Cc])\s*)?(\d{1,2})[-._](\d{1,3})\s+[-–—]\s+(.+?)\s*$").ok()
});
static RE_DISC_TRACK_SPACE_TITLE: Lazy<Option<Regex>> = Lazy::new(|| {
    Regex::new(r"^\s*(?:(?:[Cc][Dd]|[Dd][Ii][Ss][Cc])\s*)?(\d{1,2})[-._](\d{1,3})\s+(.+?)\s*$").ok()
});
static RE_TRACK_ARTIST_TITLE: Lazy<Option<Regex>> = Lazy::new(|| {
    Regex::new(r"^\s*(\d{1,3})\s+[-–—]\s+(.+?)\s+[-–—]\s+(.+?)\s*$").ok()
});
static RE_TRACK_DOT_ARTIST_TITLE: Lazy<Option<Regex>> = Lazy::new(|| {
    Regex::new(r"^\s*(\d{1,3})\.\s+(.+?)\s+[-–—]\s+(.+?)\s*$").ok()
});
static RE_TRACK_DOT_TITLE: Lazy<Option<Regex>> =
    Lazy::new(|| Regex::new(r"^\s*(\d{1,3})\.\s+(.+?)\s*$").ok());
static RE_TRACK_DASH_TITLE: Lazy<Option<Regex>> =
    Lazy::new(|| Regex::new(r"^\s*(\d{1,3})\s+[-–—]\s+(.+?)\s*$").ok());
static RE_TRACK_SPACE_TITLE: Lazy<Option<Regex>> =
    Lazy::new(|| Regex::new(r"^\s*(\d{1,3})\s+(.+?)\s*$").ok());

fn normalize_direction(raw: &str) -> AppResult<&'static str> {
    match raw.trim() {
        "tagsToFilename" | "tags_to_filename" | "TAGS_TO_FILENAME" => Ok(DIR_TAGS_TO_FILENAME),
        "filenameToTags" | "filename_to_tags" | "FILENAME_TO_TAGS" => Ok(DIR_FILENAME_TO_TAGS),
        other => Err(AppError::InvalidInput(format!(
            "不支持的整理方向 '{other}'，仅支持 tagsToFilename 或 filenameToTags"
        ))),
    }
}

fn is_virtual_track(track: &LocalTrack) -> bool {
    if track
        .cue_path
        .as_deref()
        .is_some_and(|c| !c.trim().is_empty())
    {
        return true;
    }
    let lower_path = track.file_path.trim().to_ascii_lowercase();
    lower_path.starts_with("sacd-iso://") || lower_path.ends_with(".iso")
}

fn is_remote_url(path: &str) -> bool {
    let lower = path.trim().to_ascii_lowercase();
    lower.starts_with("http://") || lower.starts_with("https://")
}

fn is_supported_tag_write_ext(ext: &str) -> bool {
    matches!(
        ext,
        "flac" | "wav" | "aiff" | "aif" | "m4a" | "alac" | "dsf" | "mp3" | "ogg" | "opus" | "wv" | "ape"
    )
}

fn normalize_dir_key(path: &Path) -> String {
    let raw = path.to_string_lossy();
    let stripped = raw.strip_prefix(r"\\?\").unwrap_or(&raw);
    stripped
        .replace('\\', "/")
        .trim_end_matches('/')
        .to_ascii_lowercase()
}

fn is_windows_reserved_stem(stem: &str) -> bool {
    let upper = stem.trim().to_ascii_uppercase();
    matches!(
        upper.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

/// Sanitize a rendered filename stem for Windows/NTFS/exFAT compatibility:
/// - Replaces `\ / : * ? " < > |` and ASCII control chars with spaces.
/// - Collapses repeated whitespace and strips trailing dots/spaces.
/// - Escapes Windows reserved device names (`CON`, `NUL`, etc.).
pub(crate) fn sanitize_filename_stem(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut prev_space = false;
    for ch in raw.chars() {
        let illegal = matches!(ch, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
            || ch.is_control();
        let c = if illegal || ch.is_whitespace() {
            ' '
        } else {
            ch
        };
        if c == ' ' {
            if !prev_space && !out.is_empty() {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(c);
            prev_space = false;
        }
    }
    let trimmed = out
        .trim()
        .trim_end_matches(|c| c == '.' || c == ' ')
        .trim_start_matches(' ');
    let mut bounded: String = trimmed.chars().take(MAX_STEM_CHARS).collect();
    bounded = bounded
        .trim_end_matches(|c| c == '.' || c == ' ')
        .to_string();
    if is_windows_reserved_stem(&bounded) {
        bounded.push_str("_track");
    }
    bounded
}

fn render_filename_template(
    template: &str,
    track: &LocalTrack,
    album_title: &str,
    album_artist: &str,
    fallback_stem: &str,
) -> String {
    let effective_tpl = if template.trim().is_empty() {
        DEFAULT_TAGS_TO_FILENAME_TEMPLATE
    } else {
        template.trim()
    };

    let disc = track.disc_no.max(1);
    let trk = track.track_no;
    let title = if track.title.trim().is_empty() {
        fallback_stem
    } else {
        track.title.trim()
    };
    let artist = if !track.artist.trim().is_empty() {
        track.artist.trim()
    } else {
        album_artist.trim()
    };
    let album = album_title.trim();

    let rendered = effective_tpl
        .replace("{track:02}", &format!("{trk:02}"))
        .replace("{track}", &trk.to_string())
        .replace("{disc:02}", &format!("{disc:02}"))
        .replace("{disc}", &disc.to_string())
        .replace("{title}", title)
        .replace("{artist}", artist)
        .replace("{album}", album);

    sanitize_filename_stem(&rendered)
}

fn clean_parsed_field(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn normalize_pattern_key(pattern: &str) -> String {
    pattern
        .trim()
        .replace("{track:02}", "{track}")
        .replace("{disc:02}", "{disc}")
}

fn try_disc_track_artist_title(stem: &str) -> Option<ParsedFilenameMeta> {
    let caps = RE_DISC_TRACK_ARTIST_TITLE.as_ref()?.captures(stem)?;
    let disc = caps.get(1)?.as_str().parse::<u32>().ok()?;
    let track = caps.get(2)?.as_str().parse::<u32>().ok()?;
    let artist = clean_parsed_field(caps.get(3)?.as_str())?;
    let title = clean_parsed_field(caps.get(4)?.as_str())?;
    Some(ParsedFilenameMeta {
        disc_no: Some(disc.max(1)),
        track_no: Some(track),
        artist: Some(artist),
        title: Some(title),
    })
}

fn try_disc_track_title(stem: &str) -> Option<ParsedFilenameMeta> {
    if let Some(caps) = RE_DISC_TRACK_DASH_TITLE.as_ref().and_then(|re| re.captures(stem)) {
        let disc = caps.get(1)?.as_str().parse::<u32>().ok()?;
        let track = caps.get(2)?.as_str().parse::<u32>().ok()?;
        let title = clean_parsed_field(caps.get(3)?.as_str())?;
        return Some(ParsedFilenameMeta {
            disc_no: Some(disc.max(1)),
            track_no: Some(track),
            artist: None,
            title: Some(title),
        });
    }
    let caps = RE_DISC_TRACK_SPACE_TITLE.as_ref()?.captures(stem)?;
    let disc = caps.get(1)?.as_str().parse::<u32>().ok()?;
    let track = caps.get(2)?.as_str().parse::<u32>().ok()?;
    let raw_title = caps.get(3)?.as_str().trim();
    let title = clean_parsed_field(raw_title.trim_start_matches(['-', '–', '—', '.']).trim())?;
    Some(ParsedFilenameMeta {
        disc_no: Some(disc.max(1)),
        track_no: Some(track),
        artist: None,
        title: Some(title),
    })
}

fn try_track_artist_title(stem: &str) -> Option<ParsedFilenameMeta> {
    let caps = RE_TRACK_ARTIST_TITLE.as_ref()?.captures(stem)?;
    let track = caps.get(1)?.as_str().parse::<u32>().ok()?;
    let artist = clean_parsed_field(caps.get(2)?.as_str())?;
    let title = clean_parsed_field(caps.get(3)?.as_str())?;
    Some(ParsedFilenameMeta {
        disc_no: None,
        track_no: Some(track),
        artist: Some(artist),
        title: Some(title),
    })
}

fn try_track_dot_artist_title(stem: &str) -> Option<ParsedFilenameMeta> {
    let caps = RE_TRACK_DOT_ARTIST_TITLE.as_ref()?.captures(stem)?;
    let track = caps.get(1)?.as_str().parse::<u32>().ok()?;
    let artist = clean_parsed_field(caps.get(2)?.as_str())?;
    let title = clean_parsed_field(caps.get(3)?.as_str())?;
    Some(ParsedFilenameMeta {
        disc_no: None,
        track_no: Some(track),
        artist: Some(artist),
        title: Some(title),
    })
}

fn try_track_dot_title(stem: &str) -> Option<ParsedFilenameMeta> {
    let caps = RE_TRACK_DOT_TITLE.as_ref()?.captures(stem)?;
    let track = caps.get(1)?.as_str().parse::<u32>().ok()?;
    let title = clean_parsed_field(caps.get(2)?.as_str())?;
    Some(ParsedFilenameMeta {
        disc_no: None,
        track_no: Some(track),
        artist: None,
        title: Some(title),
    })
}

fn try_track_dash_title(stem: &str) -> Option<ParsedFilenameMeta> {
    let caps = RE_TRACK_DASH_TITLE.as_ref()?.captures(stem)?;
    let track = caps.get(1)?.as_str().parse::<u32>().ok()?;
    let title = clean_parsed_field(caps.get(2)?.as_str())?;
    Some(ParsedFilenameMeta {
        disc_no: None,
        track_no: Some(track),
        artist: None,
        title: Some(title),
    })
}

fn try_track_space_title(stem: &str) -> Option<ParsedFilenameMeta> {
    let caps = RE_TRACK_SPACE_TITLE.as_ref()?.captures(stem)?;
    let track = caps.get(1)?.as_str().parse::<u32>().ok()?;
    let raw_title = caps.get(2)?.as_str().trim();
    let title = clean_parsed_field(raw_title.trim_start_matches(['-', '–', '—']).trim())?;
    Some(ParsedFilenameMeta {
        disc_no: None,
        track_no: Some(track),
        artist: None,
        title: Some(title),
    })
}

fn parse_filename_stem(stem: &str, pattern: &str) -> Option<ParsedFilenameMeta> {
    let norm = normalize_pattern_key(pattern);
    if norm.is_empty() || norm.eq_ignore_ascii_case("auto") {
        return try_disc_track_artist_title(stem)
            .or_else(|| try_disc_track_title(stem))
            .or_else(|| try_track_artist_title(stem))
            .or_else(|| try_track_dot_artist_title(stem))
            .or_else(|| try_track_dot_title(stem))
            .or_else(|| try_track_dash_title(stem))
            .or_else(|| try_track_space_title(stem));
    }

    match norm.as_str() {
        "{disc}-{track} - {artist} - {title}" => try_disc_track_artist_title(stem),
        "{disc}-{track} {title}" | "{disc}-{track} - {title}" => try_disc_track_title(stem),
        "{track} - {artist} - {title}" => try_track_artist_title(stem),
        "{track}. {artist} - {title}" => try_track_dot_artist_title(stem),
        "{track}. {title}" => try_track_dot_title(stem),
        "{track} - {title}" => try_track_dash_title(stem),
        "{track} {title}" => try_track_space_title(stem),
        _ => try_disc_track_artist_title(stem)
            .or_else(|| try_disc_track_title(stem))
            .or_else(|| try_track_artist_title(stem))
            .or_else(|| try_track_dot_artist_title(stem))
            .or_else(|| try_track_dot_title(stem))
            .or_else(|| try_track_dash_title(stem))
            .or_else(|| try_track_space_title(stem)),
    }
}

fn is_blank_or_default_title(title: &str, stem: &str) -> bool {
    let t = title.trim();
    if t.is_empty() || t.eq_ignore_ascii_case(stem.trim()) {
        return true;
    }
    let lower = t.to_ascii_lowercase();
    if matches!(lower.as_str(), "unknown" | "untitled" | "未知曲目" | "未知标题") {
        return true;
    }
    // Generic rip placeholders like "Track 01" or "AudioTrack 1"
    if let Some(rest) = lower
        .strip_prefix("track ")
        .or_else(|| lower.strip_prefix("audiotrack "))
    {
        return rest.trim().chars().all(|c| c.is_ascii_digit());
    }
    false
}

fn is_blank_or_default_artist(artist: &str) -> bool {
    let t = artist.trim();
    if t.is_empty() {
        return true;
    }
    let lower = t.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "unknown"
            | "unknown artist"
            | "未知艺人"
            | "未知艺术家"
            | "various"
            | "n/a"
            | "none"
    )
}

/// Preview a `tagsToFilename` or `filenameToTags` normalization pass for an album without
/// modifying any files on disk or rows in SQLite.
pub fn preview_tag_filename(
    db: &Database,
    req: &TagFilenamePreviewRequest,
) -> AppResult<TagFilenamePreviewResult> {
    let direction = normalize_direction(&req.direction)?;
    let album = db
        .get_local_album(&req.album_id)?
        .ok_or_else(|| AppError::NotFound(format!("未找到本地专辑: {}", req.album_id)))?;
    let tracks = db.get_album_tracks(&req.album_id)?;

    let effective_template = if req.template.trim().is_empty() {
        if direction == DIR_TAGS_TO_FILENAME {
            DEFAULT_TAGS_TO_FILENAME_TEMPLATE.to_string()
        } else {
            "auto".to_string()
        }
    } else {
        req.template.trim().to_string()
    };

    let mut items: Vec<TagFilenameDiffItem> = Vec::with_capacity(tracks.len());

    for track in &tracks {
        let path = Path::new(&track.file_path);
        let old_file_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_string();
        let old_stem = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_string();
        let ext_raw = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("");
        let ext_lower = ext_raw.to_ascii_lowercase();

        let mut item = TagFilenameDiffItem {
            track_id: track.id.clone(),
            file_path: track.file_path.clone(),
            old_file_name: old_file_name.clone(),
            new_file_name: old_file_name.clone(),
            old_disc_no: track.disc_no,
            new_disc_no: track.disc_no,
            old_track_no: track.track_no,
            new_track_no: track.track_no,
            old_title: track.title.clone(),
            new_title: track.title.clone(),
            old_artist: track.artist.clone(),
            new_artist: track.artist.clone(),
            changed: false,
            skipped: false,
            skip_reason: None,
            conflict_error: None,
        };

        if is_virtual_track(track) {
            item.skipped = true;
            item.skip_reason = Some(SKIP_VIRTUAL_TRACK_REASON.to_string());
            items.push(item);
            continue;
        }

        if is_remote_url(&track.file_path) || !path.is_file() {
            item.skipped = true;
            item.skip_reason = Some("源文件不存在或非本地音频文件".to_string());
            items.push(item);
            continue;
        }

        if direction == DIR_TAGS_TO_FILENAME {
            let stem = render_filename_template(
                &effective_template,
                track,
                &album.title,
                &album.artist,
                &old_stem,
            );
            if stem.is_empty() {
                item.skipped = true;
                item.skip_reason = Some("标签内容为空，无法生成合法文件名".to_string());
                items.push(item);
                continue;
            }
            let new_file_name = if ext_raw.is_empty() {
                stem
            } else {
                format!("{stem}.{ext_raw}")
            };
            item.changed = new_file_name != old_file_name;
            item.new_file_name = new_file_name;
            items.push(item);
        } else {
            // `filenameToTags`
            if ext_lower == "dff" {
                item.skipped = true;
                item.skip_reason = Some(SKIP_DFF_TAG_WRITE_REASON.to_string());
                items.push(item);
                continue;
            }
            if !is_supported_tag_write_ext(&ext_lower) {
                item.skipped = true;
                item.skip_reason = Some("当前格式暂不支持内嵌标签写入".to_string());
                items.push(item);
                continue;
            }
            let Some(parsed) = parse_filename_stem(&old_stem, &effective_template) else {
                item.skipped = true;
                item.skip_reason = Some("文件名无法匹配所选解析规则".to_string());
                items.push(item);
                continue;
            };

            if let Some(d) = parsed.disc_no.filter(|&v| v > 0) {
                if !req.only_fill_empty || item.old_disc_no == 0 {
                    item.new_disc_no = d;
                }
            }
            if let Some(t) = parsed.track_no.filter(|&v| v > 0) {
                if !req.only_fill_empty || item.old_track_no == 0 {
                    item.new_track_no = t;
                }
            }
            if let Some(title) = parsed.title {
                if !req.only_fill_empty || is_blank_or_default_title(&item.old_title, &old_stem) {
                    item.new_title = title;
                }
            }
            if let Some(artist) = parsed.artist {
                if !req.only_fill_empty || is_blank_or_default_artist(&item.old_artist) {
                    item.new_artist = artist;
                }
            }

            item.changed = item.new_disc_no != item.old_disc_no
                || item.new_track_no != item.old_track_no
                || item.new_title != item.old_title
                || item.new_artist != item.old_artist;
            items.push(item);
        }
    }

    if direction == DIR_TAGS_TO_FILENAME {
        detect_tags_to_filename_conflicts(&mut items);
    }

    let changeable_count = items
        .iter()
        .filter(|i| !i.skipped && i.changed && i.conflict_error.is_none())
        .count() as u32;
    let skipped_count = items.iter().filter(|i| i.skipped).count() as u32;
    let conflict_count = items.iter().filter(|i| i.conflict_error.is_some()).count() as u32;

    Ok(TagFilenamePreviewResult {
        album_id: album.id,
        album_title: album.title,
        direction: direction.to_string(),
        template: effective_template,
        changeable_count,
        skipped_count,
        conflict_count,
        items,
    })
}

fn detect_tags_to_filename_conflicts(items: &mut [TagFilenameDiffItem]) {
    // Group non-skipped items by parent folder (case-insensitive on Windows).
    let mut target_counts: HashMap<(String, String), usize> = HashMap::new();
    let mut participating_old_names: HashMap<String, HashSet<String>> = HashMap::new();

    for item in items.iter().filter(|i| !i.skipped) {
        let parent = Path::new(&item.file_path)
            .parent()
            .unwrap_or_else(|| Path::new(""));
        let dir_key = normalize_dir_key(parent);
        let new_key = item.new_file_name.to_ascii_lowercase();
        *target_counts.entry((dir_key.clone(), new_key)).or_insert(0) += 1;
        if item.changed {
            participating_old_names
                .entry(dir_key)
                .or_default()
                .insert(item.old_file_name.to_ascii_lowercase());
        }
    }

    for item in items.iter_mut().filter(|i| !i.skipped) {
        let path = Path::new(&item.file_path);
        let parent = path.parent().unwrap_or_else(|| Path::new(""));
        let dir_key = normalize_dir_key(parent);
        let new_key = item.new_file_name.to_ascii_lowercase();

        if target_counts
            .get(&(dir_key.clone(), new_key.clone()))
            .copied()
            .unwrap_or(0)
            > 1
        {
            item.conflict_error = Some(CONFLICT_DUPLICATE_IN_DIR.to_string());
            continue;
        }

        if item.changed {
            let target_path = parent.join(&item.new_file_name);
            let is_vacating_peer = participating_old_names
                .get(&dir_key)
                .is_some_and(|set| set.contains(&new_key));
            if !is_vacating_peer && target_path.exists() {
                item.conflict_error = Some(CONFLICT_EXISTING_FILE_ON_DISK.to_string());
            }
        }
    }
}

/// Execute `tagsToFilename` (2-phase collision-safe rename + SQLite in-place path update)
/// or `filenameToTags` (atomic embedded tag writeback + SQLite in-place metadata update).
pub fn apply_tag_filename(
    db: &Database,
    req: &TagFilenameApplyRequest,
) -> AppResult<TagFilenameApplyResult> {
    let direction = normalize_direction(&req.direction)?;
    let preview = preview_tag_filename(
        db,
        &TagFilenamePreviewRequest {
            album_id: req.album_id.clone(),
            direction: direction.to_string(),
            template: req.template.clone(),
            only_fill_empty: req.only_fill_empty,
        },
    )?;

    let filter_set: Option<HashSet<&str>> = req
        .track_ids
        .as_ref()
        .map(|ids| ids.iter().map(String::as_str).collect());

    let selected: Vec<&TagFilenameDiffItem> = preview
        .items
        .iter()
        .filter(|item| {
            filter_set
                .as_ref()
                .is_none_or(|set| set.contains(item.track_id.as_str()))
        })
        .collect();

    if let Some(conflict_item) = selected.iter().find(|i| i.conflict_error.is_some()) {
        let reason = conflict_item
            .conflict_error
            .as_deref()
            .unwrap_or(CONFLICT_DUPLICATE_IN_DIR);
        return Err(AppError::InvalidInput(format!(
            "存在文件名冲突（{}）：{reason}",
            conflict_item.new_file_name
        )));
    }

    let skipped_count = selected.iter().filter(|i| i.skipped).count() as u32;
    let changing: Vec<&TagFilenameDiffItem> = selected
        .iter()
        .copied()
        .filter(|i| !i.skipped && i.changed)
        .collect();

    if changing.is_empty() {
        return Ok(TagFilenameApplyResult {
            album_id: preview.album_id,
            direction: direction.to_string(),
            updated_count: 0,
            skipped_count,
            preserved_track_ids: 0,
        });
    }

    if direction == DIR_TAGS_TO_FILENAME {
        apply_tags_to_filename(db, &preview.album_id, &changing, skipped_count)
    } else {
        apply_filename_to_tags(
            db,
            &preview.album_id,
            &preview.template,
            req.only_fill_empty,
            &changing,
            skipped_count,
        )
    }
}

struct RenameStep {
    track_id: String,
    old_path: PathBuf,
    tmp_path: PathBuf,
    new_path: PathBuf,
}

fn rollback_two_phase_renames(
    phase2_done: &[usize],
    phase1_done: &[usize],
    steps: &[RenameStep],
) {
    for &idx in phase2_done.iter().rev() {
        let step = &steps[idx];
        let _ = fs::rename(&step.new_path, &step.tmp_path);
    }
    for &idx in phase1_done.iter().rev() {
        let step = &steps[idx];
        let _ = fs::rename(&step.tmp_path, &step.old_path);
    }
}

fn apply_tags_to_filename(
    db: &Database,
    album_id: &str,
    changing: &[&TagFilenameDiffItem],
    skipped_count: u32,
) -> AppResult<TagFilenameApplyResult> {
    // Re-validate subset collisions: when a caller selects a subset of tracks, make sure no
    // selected target collides with an unselected peer still occupying that filename on disk.
    let mut moving_old_by_dir: HashMap<String, HashSet<String>> = HashMap::new();
    let mut seen_targets: HashSet<(String, String)> = HashSet::new();

    for item in changing {
        let parent = Path::new(&item.file_path)
            .parent()
            .unwrap_or_else(|| Path::new(""));
        let dir_key = normalize_dir_key(parent);
        moving_old_by_dir
            .entry(dir_key.clone())
            .or_default()
            .insert(item.old_file_name.to_ascii_lowercase());
        if !seen_targets.insert((dir_key, item.new_file_name.to_ascii_lowercase())) {
            return Err(AppError::InvalidInput(format!(
                "目标文件名重复冲突: {}",
                item.new_file_name
            )));
        }
    }

    let batch_uid = Uuid::new_v4().simple().to_string();
    let mut steps: Vec<RenameStep> = Vec::with_capacity(changing.len());

    for (i, item) in changing.iter().enumerate() {
        let old_path = PathBuf::from(&item.file_path);
        let parent = old_path.parent().unwrap_or_else(|| Path::new("."));
        let dir_key = normalize_dir_key(parent);
        let new_path = parent.join(&item.new_file_name);
        let new_key = item.new_file_name.to_ascii_lowercase();
        let vacating = moving_old_by_dir
            .get(&dir_key)
            .is_some_and(|set| set.contains(&new_key));
        if !vacating && new_path.exists() {
            return Err(AppError::InvalidInput(format!(
                "目标文件已存在，已取消执行以避免覆盖: {}",
                new_path.display()
            )));
        }
        let tmp_name = format!(".__hires_norm_{batch_uid}_{i}.tmp");
        let tmp_path = parent.join(tmp_name);
        steps.push(RenameStep {
            track_id: item.track_id.clone(),
            old_path,
            tmp_path,
            new_path,
        });
    }

    // Phase 1: Move every source file to a unique temporary sibling path.
    let mut phase1_done: Vec<usize> = Vec::with_capacity(steps.len());
    for (idx, step) in steps.iter().enumerate() {
        if let Err(err) = fs::rename(&step.old_path, &step.tmp_path) {
            rollback_two_phase_renames(&[], &phase1_done, &steps);
            return Err(AppError::Io(format!(
                "重命名暂存阶段失败（已自动回滚）{}: {err}",
                step.old_path.display()
            )));
        }
        phase1_done.push(idx);
    }

    // Phase 2: Move every staged temporary file to its final normalized filename.
    let mut phase2_done: Vec<usize> = Vec::with_capacity(steps.len());
    for (idx, step) in steps.iter().enumerate() {
        if let Err(err) = fs::rename(&step.tmp_path, &step.new_path) {
            rollback_two_phase_renames(&phase2_done, &phase1_done, &steps);
            return Err(AppError::Io(format!(
                "重命名提交阶段失败（已自动回滚）{}: {err}",
                step.new_path.display()
            )));
        }
        phase2_done.push(idx);
    }

    // Phase 3: Update SQLite `local_tracks.file_path` in-place (100% preserving `track.id`,
    // favorites, playlists, play stats, and lyric offsets) + invalidate probe cache.
    let db_updates: Vec<(String, String)> = steps
        .iter()
        .map(|s| {
            (
                s.track_id.clone(),
                s.new_path.to_string_lossy().into_owned(),
            )
        })
        .collect();
    let mut cache_paths: Vec<String> = Vec::with_capacity(steps.len() * 2);
    for s in &steps {
        cache_paths.push(s.old_path.to_string_lossy().into_owned());
        cache_paths.push(s.new_path.to_string_lossy().into_owned());
    }

    let updated_count = match db.update_tracks_file_paths_in_place(&db_updates) {
        Ok(n) => n,
        Err(err) => {
            rollback_two_phase_renames(&phase2_done, &phase1_done, &steps);
            return Err(err);
        }
    };
    let _ = db.invalidate_probe_cache_paths(&cache_paths);

    Ok(TagFilenameApplyResult {
        album_id: album_id.to_string(),
        direction: DIR_TAGS_TO_FILENAME.to_string(),
        updated_count,
        skipped_count,
        preserved_track_ids: updated_count,
    })
}

fn apply_filename_to_tags(
    db: &Database,
    album_id: &str,
    template: &str,
    only_fill_empty: bool,
    changing: &[&TagFilenameDiffItem],
    skipped_count: u32,
) -> AppResult<TagFilenameApplyResult> {
    let mut db_updates: Vec<(String, u32, u32, String, String)> = Vec::with_capacity(changing.len());
    let mut cache_paths: Vec<String> = Vec::with_capacity(changing.len());

    for item in changing {
        let stem = Path::new(&item.file_path)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("");
        let parsed = parse_filename_stem(stem, template);
        let parsed_has_title = parsed.as_ref().and_then(|p| p.title.as_ref()).is_some();
        let parsed_has_artist = parsed.as_ref().and_then(|p| p.artist.as_ref()).is_some();
        let parsed_has_track = parsed
            .as_ref()
            .and_then(|p| p.track_no)
            .is_some_and(|n| n > 0);
        let parsed_has_disc = parsed
            .as_ref()
            .and_then(|p| p.disc_no)
            .is_some_and(|n| n > 0);

        let patch = AudioTagPatch {
            title: ((item.new_title != item.old_title || (!only_fill_empty && parsed_has_title))
                && !item.new_title.trim().is_empty())
            .then(|| item.new_title.clone()),
            artist: ((item.new_artist != item.old_artist
                || (!only_fill_empty && parsed_has_artist))
                && !item.new_artist.trim().is_empty())
            .then(|| item.new_artist.clone()),
            album: None,
            track_no: (item.new_track_no > 0
                && (item.new_track_no != item.old_track_no || !only_fill_empty || parsed_has_track))
                .then_some(item.new_track_no),
            disc_no: (item.new_disc_no > 0
                && (item.new_disc_no != item.old_disc_no || (!only_fill_empty && parsed_has_disc)))
                .then_some(item.new_disc_no),
        };

        if !patch.is_empty() {
            if let Err(err) = write_audio_tags(Path::new(&item.file_path), &patch) {
                // Flush already-written tracks so SQLite never drifts from on-disk tags.
                if !db_updates.is_empty() {
                    let _ = db.invalidate_probe_cache_paths(&cache_paths);
                    let _ = db.update_tracks_tags_in_place(album_id, &db_updates);
                }
                return Err(err);
            }
        }

        cache_paths.push(item.file_path.clone());
        db_updates.push((
            item.track_id.clone(),
            item.new_disc_no,
            item.new_track_no,
            item.new_title.clone(),
            item.new_artist.clone(),
        ));
    }

    let _ = db.invalidate_probe_cache_paths(&cache_paths);
    let updated_count = db.update_tracks_tags_in_place(album_id, &db_updates)?;

    Ok(TagFilenameApplyResult {
        album_id: album_id.to_string(),
        direction: DIR_FILENAME_TO_TAGS.to_string(),
        updated_count,
        skipped_count,
        preserved_track_ids: updated_count,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dap::tags::read_dsf_id3_tags;
    use crate::models::LocalAlbum;
    use lofty::file::TaggedFileExt;
    use lofty::probe::Probe;
    use lofty::tag::Accessor;
    use md5::{Digest, Md5};
    use tempfile::TempDir;

    fn make_minimal_flac_with_marker(path: &Path, marker_byte: u8) -> Vec<u8> {
        let mut buf = Vec::with_capacity(96);
        buf.extend_from_slice(b"fLaC");
        // STREAMINFO (34 bytes, NOT last -> 0x00)
        buf.push(0x00);
        buf.extend_from_slice(&[0x00, 0x00, 34]);
        buf.extend_from_slice(&4096u16.to_be_bytes());
        buf.extend_from_slice(&4096u16.to_be_bytes());
        buf.extend_from_slice(&[0u8; 6]);
        let packed: u64 =
            ((96_000u64 & 0xF_FFFF) << 44) | (1u64 << 41) | ((23u64 & 0x1F) << 36) | 96_000;
        buf.extend_from_slice(&packed.to_be_bytes());
        buf.extend_from_slice(&[marker_byte; 16]);
        // Trailing PADDING block (last=0x81, 16 bytes)
        buf.push(0x81);
        buf.extend_from_slice(&[0x00, 0x00, 16]);
        buf.extend_from_slice(&[0u8; 16]);
        fs::write(path, &buf).unwrap();
        buf
    }

    fn make_synthetic_dsf(path: &Path, dsd_payload_len: usize) -> (Vec<u8>, u64) {
        let dsd_chunk_size: u64 = 28;
        let fmt_chunk_size: u64 = 52;
        let data_chunk_size: u64 = 12 + dsd_payload_len as u64;
        let total_audio_size: u64 = dsd_chunk_size + fmt_chunk_size + data_chunk_size;

        let mut buf = Vec::with_capacity(total_audio_size as usize);
        // 1. DSD chunk (28 bytes)
        buf.extend_from_slice(b"DSD ");
        buf.extend_from_slice(&dsd_chunk_size.to_le_bytes());
        buf.extend_from_slice(&total_audio_size.to_le_bytes());
        buf.extend_from_slice(&0u64.to_le_bytes()); // metadata_pointer = 0 initially

        // 2. fmt chunk (52 bytes)
        buf.extend_from_slice(b"fmt ");
        buf.extend_from_slice(&fmt_chunk_size.to_le_bytes());
        buf.extend_from_slice(&1u32.to_le_bytes()); // format version
        buf.extend_from_slice(&0u32.to_le_bytes()); // format ID (DSD raw)
        buf.extend_from_slice(&2u32.to_le_bytes()); // channel type (stereo)
        buf.extend_from_slice(&2u32.to_le_bytes()); // channels
        buf.extend_from_slice(&2_822_400u32.to_le_bytes()); // DSD64 sample rate
        buf.extend_from_slice(&1u32.to_le_bytes()); // bits per sample
        buf.extend_from_slice(&(dsd_payload_len as u64 * 4).to_le_bytes()); // sample count per ch
        buf.extend_from_slice(&4096u32.to_le_bytes()); // block size per channel
        buf.extend_from_slice(&0u32.to_le_bytes()); // reserved

        // 3. data chunk (12 + payload bytes)
        buf.extend_from_slice(b"data");
        buf.extend_from_slice(&data_chunk_size.to_le_bytes());
        for i in 0..dsd_payload_len {
            buf.push(((i.wrapping_mul(73) ^ (i >> 3)) & 0xFF) as u8);
        }

        fs::write(path, &buf).unwrap();
        (buf, total_audio_size)
    }

    fn md5_hex(bytes: &[u8]) -> String {
        let mut h = Md5::new();
        h.update(bytes);
        hex::encode(h.finalize())
    }

    #[test]
    fn tags_to_filename_two_phase_swap_preserves_track_ids_favorites_playlists_and_play_stats() {
        let tmp = TempDir::new().unwrap();
        let db = Database::new_in_memory().unwrap();

        let p1 = tmp.path().join("01 Alpha.flac");
        let p2 = tmp.path().join("02 Beta.flac");
        let bytes_a = make_minimal_flac_with_marker(&p1, 0xAA);
        let bytes_b = make_minimal_flac_with_marker(&p2, 0xBB);

        let album = LocalAlbum {
            id: "alb-swap-1".to_string(),
            title: "Swap Master".to_string(),
            artist: "Reference Ensemble".to_string(),
            format_badge: "FLAC 24/96".to_string(),
            sample_rate: 96_000,
            bit_depth: 24,
            folder_path: tmp.path().to_string_lossy().into_owned(),
            track_count: 3,
            total_duration_secs: 600.0,
            ..Default::default()
        };
        db.upsert_local_album(&album).unwrap();

        // Direct cycle swap:
        // - `01 Alpha.flac` (id = trk-a) has tags `track=2, title="Beta"` -> target `02 Beta.flac`
        // - `02 Beta.flac` (id = trk-b) has tags `track=1, title="Alpha"` -> target `01 Alpha.flac`
        // - Virtual CUE track (`trk-cue`) MUST be skipped cleanly.
        let tracks = vec![
            LocalTrack {
                id: "trk-a".to_string(),
                album_id: album.id.clone(),
                disc_no: 1,
                track_no: 2,
                title: "Beta".to_string(),
                artist: "Reference Ensemble".to_string(),
                file_path: p1.to_string_lossy().into_owned(),
                format: "FLAC".to_string(),
                sample_rate: 96_000,
                bit_depth: 24,
                channels: 2,
                duration_secs: 200.0,
                ..Default::default()
            },
            LocalTrack {
                id: "trk-b".to_string(),
                album_id: album.id.clone(),
                disc_no: 1,
                track_no: 1,
                title: "Alpha".to_string(),
                artist: "Reference Ensemble".to_string(),
                file_path: p2.to_string_lossy().into_owned(),
                format: "FLAC".to_string(),
                sample_rate: 96_000,
                bit_depth: 24,
                channels: 2,
                duration_secs: 200.0,
                ..Default::default()
            },
            LocalTrack {
                id: "trk-cue".to_string(),
                album_id: album.id.clone(),
                disc_no: 1,
                track_no: 3,
                title: "Virtual Cue Track".to_string(),
                artist: "Reference Ensemble".to_string(),
                file_path: p1.to_string_lossy().into_owned(),
                cue_path: Some(tmp.path().join("disc.cue").to_string_lossy().into_owned()),
                format: "FLAC".to_string(),
                sample_rate: 96_000,
                bit_depth: 24,
                channels: 2,
                duration_secs: 200.0,
                ..Default::default()
            },
        ];
        db.replace_album_tracks(&album.id, &tracks).unwrap();

        // Populate favorites, playlist membership, play count, and lyric offset on `trk-a` / `trk-b`
        assert!(db.toggle_track_favorite("trk-a").unwrap());
        let playlist = db.create_playlist("Reference Swap List").unwrap();
        db.add_to_playlist(&playlist.id, "trk-a").unwrap();
        db.add_to_playlist(&playlist.id, "trk-b").unwrap();
        db.record_track_play("trk-a", &album.id).unwrap();
        db.record_track_play("trk-a", &album.id).unwrap();
        db.set_lyric_offset("trk-a", 420).unwrap();

        // Preview MUST show 2 changeable, 1 skipped (CUE), 0 conflicts (cycle swap is valid!).
        let preview = preview_tag_filename(
            &db,
            &TagFilenamePreviewRequest {
                album_id: album.id.clone(),
                direction: "tagsToFilename".to_string(),
                template: "{track:02} {title}".to_string(),
                only_fill_empty: false,
            },
        )
        .unwrap();
        assert_eq!(preview.changeable_count, 2);
        assert_eq!(preview.skipped_count, 1);
        assert_eq!(preview.conflict_count, 0);
        let cue_item = preview.items.iter().find(|i| i.track_id == "trk-cue").unwrap();
        assert!(cue_item.skipped);
        assert_eq!(cue_item.skip_reason.as_deref(), Some(SKIP_VIRTUAL_TRACK_REASON));

        // Execute 2-phase swap rename
        let applied = apply_tag_filename(
            &db,
            &TagFilenameApplyRequest {
                album_id: album.id.clone(),
                direction: "tagsToFilename".to_string(),
                template: "{track:02} {title}".to_string(),
                only_fill_empty: false,
                track_ids: None,
            },
        )
        .unwrap();
        assert_eq!(applied.updated_count, 2);
        assert_eq!(applied.skipped_count, 1);
        assert_eq!(applied.preserved_track_ids, 2);

        // Verify disk contents actually swapped without clobbering!
        assert_eq!(fs::read(&p2).unwrap(), bytes_a);
        assert_eq!(fs::read(&p1).unwrap(), bytes_b);

        // Verify `track.id`, favorites, playlists, play stats, and lyric offsets survived 100%!
        let trk_a = db.get_local_track("trk-a").unwrap().unwrap();
        let trk_b = db.get_local_track("trk-b").unwrap().unwrap();
        assert_eq!(PathBuf::from(&trk_a.file_path), p2);
        assert_eq!(PathBuf::from(&trk_b.file_path), p1);
        assert!(trk_a.is_favorite);

        let pl_tracks = db.get_playlist_tracks(&playlist.id).unwrap();
        let pl_ids: Vec<&str> = pl_tracks.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(pl_ids, vec!["trk-a", "trk-b"]);

        let history = db.get_play_history().unwrap();
        let stat_a = history
            .track_stats
            .iter()
            .find(|s| s.track_id == "trk-a")
            .expect("play stat for trk-a must survive rename");
        assert_eq!(stat_a.play_count, 2);
        assert_eq!(db.get_lyric_offset("trk-a").unwrap(), 420);

        // Verify duplicate target conflict detection rejects apply cleanly.
        let dup_preview = preview_tag_filename(
            &db,
            &TagFilenamePreviewRequest {
                album_id: album.id.clone(),
                direction: "tagsToFilename".to_string(),
                template: "{artist}".to_string(),
                only_fill_empty: false,
            },
        )
        .unwrap();
        assert_eq!(dup_preview.conflict_count, 2);
        assert!(apply_tag_filename(
            &db,
            &TagFilenameApplyRequest {
                album_id: album.id.clone(),
                direction: "tagsToFilename".to_string(),
                template: "{artist}".to_string(),
                only_fill_empty: false,
                track_ids: None,
            },
        )
        .is_err());
    }

    #[test]
    fn filename_to_tags_updates_flac_and_dsf_without_touching_1bit_dsd_payload() {
        let tmp = TempDir::new().unwrap();
        let db = Database::new_in_memory().unwrap();

        let flac_path = tmp.path().join("01 - Miles Davis - So What.flac");
        let dsf_path = tmp.path().join("02 - Bill Evans - Blue in Green.dsf");
        let dff_path = tmp.path().join("03 - Freddie Freeloader.dff");

        make_minimal_flac_with_marker(&flac_path, 0x33);
        let (dsf_before, audio_end) = make_synthetic_dsf(&dsf_path, 8192);
        fs::write(&dff_path, b"FRM8\x00\x00\x00\x00\x00\x00\x00\x10DSD ").unwrap();

        let dsd_payload_hash_before = md5_hex(&dsf_before[28..audio_end as usize]);

        let album = LocalAlbum {
            id: "alb-fn2tags".to_string(),
            title: "Kind of Blue".to_string(),
            artist: "Miles Davis".to_string(),
            format_badge: "DSD64".to_string(),
            sample_rate: 2_822_400,
            bit_depth: 1,
            folder_path: tmp.path().to_string_lossy().into_owned(),
            track_count: 3,
            total_duration_secs: 900.0,
            ..Default::default()
        };
        db.upsert_local_album(&album).unwrap();

        let tracks = vec![
            LocalTrack {
                id: "trk-flac".to_string(),
                album_id: album.id.clone(),
                disc_no: 1,
                track_no: 0,
                title: String::new(),
                artist: String::new(),
                file_path: flac_path.to_string_lossy().into_owned(),
                format: "FLAC".to_string(),
                sample_rate: 96_000,
                bit_depth: 24,
                channels: 2,
                ..Default::default()
            },
            LocalTrack {
                id: "trk-dsf".to_string(),
                album_id: album.id.clone(),
                disc_no: 1,
                track_no: 0,
                title: String::new(),
                artist: String::new(),
                file_path: dsf_path.to_string_lossy().into_owned(),
                format: "DSF".to_string(),
                sample_rate: 2_822_400,
                bit_depth: 1,
                channels: 2,
                ..Default::default()
            },
            LocalTrack {
                id: "trk-dff".to_string(),
                album_id: album.id.clone(),
                disc_no: 1,
                track_no: 0,
                title: String::new(),
                artist: String::new(),
                file_path: dff_path.to_string_lossy().into_owned(),
                format: "DFF".to_string(),
                sample_rate: 2_822_400,
                bit_depth: 1,
                channels: 2,
                ..Default::default()
            },
        ];
        db.replace_album_tracks(&album.id, &tracks).unwrap();

        let preview = preview_tag_filename(
            &db,
            &TagFilenamePreviewRequest {
                album_id: album.id.clone(),
                direction: "filenameToTags".to_string(),
                template: "auto".to_string(),
                only_fill_empty: false,
            },
        )
        .unwrap();
        assert_eq!(preview.changeable_count, 2);
        assert_eq!(preview.skipped_count, 1);
        let dff_item = preview.items.iter().find(|i| i.track_id == "trk-dff").unwrap();
        assert!(dff_item.skipped);
        assert_eq!(dff_item.skip_reason.as_deref(), Some(SKIP_DFF_TAG_WRITE_REASON));

        let applied = apply_tag_filename(
            &db,
            &TagFilenameApplyRequest {
                album_id: album.id.clone(),
                direction: "filenameToTags".to_string(),
                template: "auto".to_string(),
                only_fill_empty: false,
                track_ids: None,
            },
        )
        .unwrap();
        assert_eq!(applied.updated_count, 2);
        assert_eq!(applied.skipped_count, 1);

        // 1. Assert 100% bit-exact invariance of `.dsf` `[28..audio_end)` 1-bit DSD payload!
        let dsf_after = fs::read(&dsf_path).unwrap();
        assert!(dsf_after.len() as u64 > audio_end);
        let metadata_ptr = u64::from_le_bytes(dsf_after[20..28].try_into().unwrap());
        assert_eq!(metadata_ptr, audio_end);
        let dsd_payload_hash_after = md5_hex(&dsf_after[28..metadata_ptr as usize]);
        assert_eq!(
            dsd_payload_hash_after, dsd_payload_hash_before,
            "1-bit DSD audio payload [28..data_end) MUST be 100% bit-exact after ID3v2 tag writeback"
        );

        // 2. Assert updated ID3v2 tags in `.dsf`
        let dsf_tags = read_dsf_id3_tags(&dsf_path, false).expect("DSF ID3v2 trailer");
        assert_eq!(dsf_tags.title.as_deref(), Some("Blue in Green"));
        assert_eq!(dsf_tags.artist.as_deref(), Some("Bill Evans"));
        assert_eq!(dsf_tags.track_no, Some(2));

        // 3. Assert updated VorbisComment tags in `.flac`
        let flac_tagged = Probe::open(&flac_path).unwrap().read().unwrap();
        let flac_tag = flac_tagged.primary_tag().expect("FLAC primary tag");
        assert_eq!(flac_tag.title().as_deref(), Some("So What"));
        assert_eq!(flac_tag.artist().as_deref(), Some("Miles Davis"));
        assert_eq!(flac_tag.track(), Some(1));

        // 4. Assert SQLite tracks updated in-place preserving IDs
        let db_dsf = db.get_local_track("trk-dsf").unwrap().unwrap();
        assert_eq!(db_dsf.title, "Blue in Green");
        assert_eq!(db_dsf.artist, "Bill Evans");
        assert_eq!(db_dsf.track_no, 2);

        let db_flac = db.get_local_track("trk-flac").unwrap().unwrap();
        assert_eq!(db_flac.title, "So What");
        assert_eq!(db_flac.artist, "Miles Davis");
        assert_eq!(db_flac.track_no, 1);
    }
}
