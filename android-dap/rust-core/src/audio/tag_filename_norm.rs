//! Safe Preview-Before-Apply Bidirectional `Tag <-> Filename` Normalizer for Android DAP v11.0.
//!
//! Safety guarantees:
//! - Strictly operates ONLY on physical standalone files (`.flac`, `.wav`, `.aiff`, `.aif`,
//!   `.m4a`, `.alac`, `.mp3`, `.ogg`, `.dsf`).
//! - Virtual CUE slices (`cue_path.is_some()` or `start_secs > 0.0`), `sacd-iso://` virtual images,
//!   and `.dff` (DSDIFF) containers are NEVER touched and are surfaced with an explicit skip reason.
//! - `tags_to_filename`: FAT/exFAT illegal character sanitization, intra-folder case-insensitive
//!   collision detection, 2-phase atomic rename (`orig -> .normtmp -> target`) with full rollback,
//!   and single-transaction in-place SQLite migration preserving favorites, playlists, and stats.
//! - `filename_to_tags`: parses common audiophile naming schemes and writes tags via `lofty`
//!   (with Sony `.dsf` ID3v2.3 trailer writeback leaving `0..audio_end` 1-bit DSD bytes 100% intact).

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::audio::sacd_iso::parse_sacd_track_uri;
use crate::audio::scanner::{
    format_audio_cover_uri, normalize_path_key_lexical, stable_md5_id, write_audio_tags,
    AudioTagPatch,
};
use crate::db::Database;
use crate::error::{AppError, AppResult};
use crate::models::{LocalAlbum, LocalTrack};

pub const DEFAULT_TAG_TO_FILENAME_TEMPLATE: &str = "{track:02} {title}";

const SUPPORTED_PHYSICAL_EXTENSIONS: &[&str] = &[
    "flac", "wav", "aiff", "aif", "m4a", "alac", "mp3", "ogg", "dsf",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NormDirection {
    TagsToFilename,
    FilenameToTags,
}

impl NormDirection {
    pub fn parse(raw: &str) -> AppResult<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "tags_to_filename" | "tagstofilename" | "tag_to_filename" | "rename" => {
                Ok(Self::TagsToFilename)
            }
            "filename_to_tags" | "filenametotags" | "filename_to_tag" | "retag" => {
                Ok(Self::FilenameToTags)
            }
            other => Err(AppError::InvalidInput(format!(
                "不支持的规范化方向: {other}（请使用 tags_to_filename 或 filename_to_tags）"
            ))),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::TagsToFilename => "tags_to_filename",
            Self::FilenameToTags => "filename_to_tags",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TagFilenameNormItem {
    pub track_id: String,
    pub disc_no: u32,
    pub track_no: u32,
    pub before_label: String,
    pub after_label: String,
    pub old_path: String,
    pub new_path: String,
    pub parsed_disc_no: Option<u32>,
    pub parsed_track_no: Option<u32>,
    pub parsed_title: Option<String>,
    pub parsed_artist: Option<String>,
    pub will_change: bool,
    pub skipped_reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TagFilenameNormPreview {
    pub album_id: String,
    pub direction: String,
    pub template: String,
    pub total_tracks: usize,
    pub changed_count: usize,
    pub skipped_count: usize,
    pub conflict_count: usize,
    pub items: Vec<TagFilenameNormItem>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TagFilenameNormApplyResult {
    pub album_id: String,
    pub direction: String,
    pub applied_count: usize,
    pub skipped_count: usize,
    pub failed_count: usize,
    pub errors: Vec<String>,
}

fn check_track_eligibility(track: &LocalTrack) -> Result<(PathBuf, String), String> {
    if track.file_path.starts_with("sacd-iso://")
        || parse_sacd_track_uri(track.cue_path.as_deref()).is_some()
    {
        return Err("SACD ISO 虚拟分轨保持只读".to_string());
    }
    if track.cue_path.is_some() || track.start_secs > 0.0 {
        return Err("CUE 整轨虚拟分轨保持只读".to_string());
    }
    let path = PathBuf::from(&track.file_path);
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    if ext == "dff" {
        return Err("DSDIFF (.dff) 容器不支持写回，建议先无损转为 DSF".to_string());
    }
    if !SUPPORTED_PHYSICAL_EXTENSIONS.contains(&ext.as_str()) {
        return Err(format!("不支持的文件格式 (.{ext})"));
    }
    if !path.is_file() {
        return Err("本地源文件不存在或存储未挂载".to_string());
    }
    Ok((path, ext))
}

/// Sanitize a filename stem for strict FAT32 / exFAT / Android SD card compatibility.
pub fn sanitize_exfat_filename_stem(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut prev_space = false;
    for ch in raw.chars() {
        let mapped = match ch {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' | '\0' => '_',
            c if c.is_control() => ' ',
            c => c,
        };
        if mapped.is_whitespace() {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(mapped);
            prev_space = false;
        }
    }
    let trimmed = out.trim().trim_end_matches(['.', ' ']).trim();
    if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
        "Track".to_string()
    } else {
        trimmed.chars().take(160).collect()
    }
}

/// Render a target filename stem from tags using a template such as
/// `"{track:02} {title}"`, `"{track:02} - {artist} - {title}"`, or `"{disc}-{track:02} {title}"`.
pub fn render_filename_from_template(
    template: &str,
    album: &LocalAlbum,
    track: &LocalTrack,
) -> String {
    let tpl = if template.trim().is_empty() {
        DEFAULT_TAG_TO_FILENAME_TEMPLATE
    } else {
        template.trim()
    };
    let track_no = track.track_no.max(1);
    let disc_no = track.disc_no.max(1);
    let title = track.title.trim();
    let artist = if track.artist.trim().is_empty() {
        album.artist.trim()
    } else {
        track.artist.trim()
    };
    let rendered = tpl
        .replace("{track:02}", &format!("{track_no:02}"))
        .replace("{track}", &track_no.to_string())
        .replace("{disc:02}", &format!("{disc_no:02}"))
        .replace("{disc}", &disc_no.to_string())
        .replace("{title}", if title.is_empty() { "Track" } else { title })
        .replace(
            "{artist}",
            if artist.is_empty() {
                "Unknown Artist"
            } else {
                artist
            },
        )
        .replace("{album}", album.title.trim());
    sanitize_exfat_filename_stem(&rendered)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedFilenameTags {
    pub disc_no: Option<u32>,
    pub track_no: Option<u32>,
    pub artist: Option<String>,
    pub title: String,
}

/// Parse common lossless audiophile filename stems into `(disc_no, track_no, artist, title)`:
/// - `1-02 - Glenn Gould - Aria` / `1-02 Aria`
/// - `01 - Artist - Title`
/// - `01. Title` / `01 - Title` / `01 Title` / `01_Title`
/// - `Artist - Title`
pub fn parse_track_metadata_from_filename(stem: &str) -> ParsedFilenameTags {
    let clean = stem.trim();
    if clean.is_empty() {
        return ParsedFilenameTags {
            disc_no: None,
            track_no: None,
            artist: None,
            title: "Track".to_string(),
        };
    }

    // 1. Leading `D-TT` (e.g. `1-02 Title` or `2-03 - Artist - Title`)
    if let Some((disc, track, rest)) = parse_leading_disc_track(clean) {
        let (artist, title) = split_artist_title_suffix(rest);
        return ParsedFilenameTags {
            disc_no: Some(disc),
            track_no: Some(track),
            artist,
            title: if title.is_empty() {
                clean.to_string()
            } else {
                title
            },
        };
    }

    // 2. Leading track number (`01 - Artist - Title`, `01. Title`, `01 Title`, `01_Title`)
    if let Some((track, rest)) = parse_leading_track_no(clean) {
        let (artist, title) = split_artist_title_suffix(rest);
        return ParsedFilenameTags {
            disc_no: None,
            track_no: Some(track),
            artist,
            title: if title.is_empty() {
                clean.to_string()
            } else {
                title
            },
        };
    }

    // 3. `Artist - Title` (no leading track number)
    if let Some((a, t)) = clean.split_once(" - ") {
        let a_trim = a.trim();
        let t_trim = t.trim();
        if !a_trim.is_empty() && !t_trim.is_empty() {
            return ParsedFilenameTags {
                disc_no: None,
                track_no: None,
                artist: Some(a_trim.to_string()),
                title: t_trim.to_string(),
            };
        }
    }

    ParsedFilenameTags {
        disc_no: None,
        track_no: None,
        artist: None,
        title: clean.to_string(),
    }
}

fn parse_leading_disc_track(s: &str) -> Option<(u32, u32, &str)> {
    let bytes = s.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    if i == 0 || i > 2 || i >= bytes.len() || bytes[i] != b'-' {
        return None;
    }
    let disc: u32 = s[..i].parse().ok()?;
    let mut j = i + 1;
    while j < bytes.len() && bytes[j].is_ascii_digit() {
        j += 1;
    }
    if j == i + 1 || j - (i + 1) > 3 {
        return None;
    }
    let track: u32 = s[i + 1..j].parse().ok()?;
    if disc == 0 || track == 0 || j >= bytes.len() {
        return None;
    }
    let next_ch = bytes[j];
    if !matches!(next_ch, b' ' | b'.' | b'-' | b'_') {
        return None;
    }
    let rest = strip_track_separator(&s[j..]);
    if rest.is_empty() {
        return None;
    }
    Some((disc, track, rest))
}

fn parse_leading_track_no(s: &str) -> Option<(u32, &str)> {
    let bytes = s.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    if i == 0 || i > 3 || i >= bytes.len() {
        return None;
    }
    let track: u32 = s[..i].parse().ok()?;
    if track == 0 {
        return None;
    }
    let next_ch = bytes[i];
    if !matches!(next_ch, b' ' | b'.' | b'-' | b'_') {
        return None;
    }
    let rest = strip_track_separator(&s[i..]);
    if rest.is_empty() {
        return None;
    }
    Some((track, rest))
}

fn strip_track_separator(raw: &str) -> &str {
    let mut s = raw.trim_start();
    if let Some(after) = s.strip_prefix('.') {
        s = after.trim_start();
    } else if let Some(after) = s.strip_prefix('-') {
        s = after.trim_start();
    } else if let Some(after) = s.strip_prefix('_') {
        s = after.trim_start();
    }
    s.trim()
}

fn split_artist_title_suffix(rest: &str) -> (Option<String>, String) {
    let trimmed = rest.trim();
    if let Some((a, t)) = trimmed.split_once(" - ") {
        let a_trim = a.trim();
        let t_trim = t.trim();
        if !a_trim.is_empty() && !t_trim.is_empty() {
            return (Some(a_trim.to_string()), t_trim.to_string());
        }
    }
    (None, trimmed.to_string())
}

/// Generate a read-only preview of all planned `Tag <-> Filename` operations for `album_id`.
/// Touches ZERO files on disk and ZERO rows in SQLite.
pub fn preview_album_normalization(
    db: &Database,
    album_id: &str,
    direction: NormDirection,
    template: Option<&str>,
) -> AppResult<TagFilenameNormPreview> {
    let album = db
        .get_local_album(album_id)?
        .ok_or_else(|| AppError::NotFound(format!("未找到专辑: {album_id}")))?;
    let tracks = db.get_album_tracks(album_id)?;
    let eff_template = template
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_TAG_TO_FILENAME_TEMPLATE)
        .to_string();

    let mut items = Vec::with_capacity(tracks.len());
    let mut skipped_count = 0usize;
    let mut conflict_count = 0usize;

    match direction {
        NormDirection::TagsToFilename => {
            // Track every source path in the rename batch so case-only renames or cyclic swaps
            // within the same album are recognized as safe 2-phase renames, not conflicts.
            let mut batch_source_keys: HashSet<String> = HashSet::new();
            for tr in &tracks {
                if let Ok((p, _)) = check_track_eligibility(tr) {
                    batch_source_keys.insert(normalize_path_key_lexical(&p));
                }
            }

            let mut claimed_targets: HashMap<String, usize> = HashMap::new();

            for tr in &tracks {
                let current_name = Path::new(&tr.file_path)
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or(&tr.file_path)
                    .to_string();

                match check_track_eligibility(tr) {
                    Err(reason) => {
                        skipped_count += 1;
                        items.push(TagFilenameNormItem {
                            track_id: tr.id.clone(),
                            disc_no: tr.disc_no.max(1),
                            track_no: tr.track_no.max(1),
                            before_label: current_name.clone(),
                            after_label: current_name,
                            old_path: tr.file_path.clone(),
                            new_path: tr.file_path.clone(),
                            parsed_disc_no: None,
                            parsed_track_no: None,
                            parsed_title: None,
                            parsed_artist: None,
                            will_change: false,
                            skipped_reason: Some(reason),
                        });
                    }
                    Ok((orig_path, ext)) => {
                        let parent = orig_path.parent().unwrap_or_else(|| Path::new("."));
                        let new_stem = render_filename_from_template(&eff_template, &album, tr);
                        let new_name = format!("{new_stem}.{ext}");
                        let new_path = parent.join(&new_name);
                        let new_path_str = new_path.to_string_lossy().into_owned();
                        let new_key = normalize_path_key_lexical(&new_path);
                        let old_key = normalize_path_key_lexical(&orig_path);

                        let is_identical = current_name == new_name;
                        let mut conflict_reason: Option<String> = None;

                        if let Some(&prev_idx) = claimed_targets.get(&new_key) {
                            conflict_reason = Some("与同专辑另一曲目的目标文件名冲突".to_string());
                            if items[prev_idx].skipped_reason.is_none() {
                                items[prev_idx].will_change = false;
                                items[prev_idx].skipped_reason =
                                    Some("与同专辑另一曲目的目标文件名冲突".to_string());
                                conflict_count += 1;
                                skipped_count += 1;
                            }
                        } else if !is_identical
                            && new_key != old_key
                            && new_path.exists()
                            && !batch_source_keys.contains(&new_key)
                        {
                            conflict_reason = Some("目标文件名已在磁盘存在".to_string());
                        }

                        let idx = items.len();
                        claimed_targets.insert(new_key, idx);

                        if let Some(reason) = conflict_reason {
                            conflict_count += 1;
                            skipped_count += 1;
                            items.push(TagFilenameNormItem {
                                track_id: tr.id.clone(),
                                disc_no: tr.disc_no.max(1),
                                track_no: tr.track_no.max(1),
                                before_label: current_name,
                                after_label: new_name,
                                old_path: tr.file_path.clone(),
                                new_path: new_path_str,
                                parsed_disc_no: None,
                                parsed_track_no: None,
                                parsed_title: None,
                                parsed_artist: None,
                                will_change: false,
                                skipped_reason: Some(reason),
                            });
                        } else {
                            items.push(TagFilenameNormItem {
                                track_id: tr.id.clone(),
                                disc_no: tr.disc_no.max(1),
                                track_no: tr.track_no.max(1),
                                before_label: current_name,
                                after_label: new_name,
                                old_path: tr.file_path.clone(),
                                new_path: new_path_str,
                                parsed_disc_no: None,
                                parsed_track_no: None,
                                parsed_title: None,
                                parsed_artist: None,
                                will_change: !is_identical,
                                skipped_reason: None,
                            });
                        }
                    }
                }
            }
        }
        NormDirection::FilenameToTags => {
            for tr in &tracks {
                let current_name = Path::new(&tr.file_path)
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or(&tr.file_path)
                    .to_string();
                let before_tag_label = format!(
                    "#{:02} · {} · {}",
                    tr.track_no.max(1),
                    tr.title.trim(),
                    tr.artist.trim()
                );

                match check_track_eligibility(tr) {
                    Err(reason) => {
                        skipped_count += 1;
                        items.push(TagFilenameNormItem {
                            track_id: tr.id.clone(),
                            disc_no: tr.disc_no.max(1),
                            track_no: tr.track_no.max(1),
                            before_label: before_tag_label.clone(),
                            after_label: before_tag_label,
                            old_path: tr.file_path.clone(),
                            new_path: tr.file_path.clone(),
                            parsed_disc_no: None,
                            parsed_track_no: None,
                            parsed_title: None,
                            parsed_artist: None,
                            will_change: false,
                            skipped_reason: Some(reason),
                        });
                    }
                    Ok((orig_path, _ext)) => {
                        let stem = orig_path
                            .file_stem()
                            .and_then(|s| s.to_str())
                            .unwrap_or(&current_name);
                        let parsed = parse_track_metadata_from_filename(stem);
                        let eff_disc = parsed.disc_no.unwrap_or_else(|| tr.disc_no.max(1));
                        let eff_track = parsed.track_no.unwrap_or_else(|| tr.track_no.max(1));
                        let eff_title = parsed.title.clone();
                        let eff_artist = parsed
                            .artist
                            .clone()
                            .unwrap_or_else(|| tr.artist.clone());

                        let changed = eff_disc != tr.disc_no.max(1)
                            || eff_track != tr.track_no.max(1)
                            || eff_title != tr.title
                            || eff_artist != tr.artist;
                        let after_tag_label = format!(
                            "#{:02} · {} · {}",
                            eff_track,
                            eff_title.trim(),
                            eff_artist.trim()
                        );

                        items.push(TagFilenameNormItem {
                            track_id: tr.id.clone(),
                            disc_no: tr.disc_no.max(1),
                            track_no: tr.track_no.max(1),
                            before_label: before_tag_label,
                            after_label: after_tag_label,
                            old_path: tr.file_path.clone(),
                            new_path: tr.file_path.clone(),
                            parsed_disc_no: Some(eff_disc),
                            parsed_track_no: Some(eff_track),
                            parsed_title: Some(eff_title),
                            parsed_artist: Some(eff_artist),
                            will_change: changed,
                            skipped_reason: None,
                        });
                    }
                }
            }
        }
    }

    let changed_count = items.iter().filter(|i| i.will_change).count();
    Ok(TagFilenameNormPreview {
        album_id: album.id,
        direction: direction.as_str().to_string(),
        template: eff_template,
        total_tracks: items.len(),
        changed_count,
        skipped_count,
        conflict_count,
        items,
    })
}

/// Apply the previewed `Tag <-> Filename` normalization safely with 2-phase collision-free
/// atomic rename + rollback (`tags_to_filename`) or `lofty`/DSF ID3v2.3 writeback (`filename_to_tags`).
pub fn apply_album_normalization(
    db: &Database,
    album_id: &str,
    direction: NormDirection,
    template: Option<&str>,
) -> AppResult<TagFilenameNormApplyResult> {
    let preview = preview_album_normalization(db, album_id, direction, template)?;
    let changing: Vec<TagFilenameNormItem> = preview
        .items
        .iter()
        .filter(|i| i.will_change && i.skipped_reason.is_none())
        .cloned()
        .collect();

    if changing.is_empty() {
        return Ok(TagFilenameNormApplyResult {
            album_id: preview.album_id,
            direction: preview.direction,
            applied_count: 0,
            skipped_count: preview.skipped_count,
            failed_count: 0,
            errors: Vec::new(),
        });
    }

    match direction {
        NormDirection::TagsToFilename => {
            let batch_uuid = Uuid::new_v4().simple().to_string();
            // Phase 1: move every changing file to a unique sibling `.normtmp_*` path.
            let mut staged: Vec<(TagFilenameNormItem, PathBuf, PathBuf, PathBuf)> =
                Vec::with_capacity(changing.len());
            for (idx, item) in changing.into_iter().enumerate() {
                let old_p = PathBuf::from(&item.old_path);
                let new_p = PathBuf::from(&item.new_path);
                let parent = old_p.parent().unwrap_or_else(|| Path::new("."));
                let ext = old_p
                    .extension()
                    .and_then(|e| e.to_str())
                    .unwrap_or("bin");
                let tmp_p = parent.join(format!(".normtmp_{}_{}.{ext}", &batch_uuid[..10], idx));
                if let Err(err) = fs::rename(&old_p, &tmp_p) {
                    // Roll back all already-staged phase-1 renames.
                    for (_, prev_old, prev_tmp, _) in staged.into_iter().rev() {
                        let _ = fs::rename(&prev_tmp, &prev_old);
                    }
                    return Err(AppError::Io(format!(
                        "重命名准备阶段失败 ({}): {err}",
                        old_p.display()
                    )));
                }
                staged.push((item, old_p, tmp_p, new_p));
            }

            // Phase 2: move every `.normtmp_*` to its final target path.
            let mut committed: Vec<(TagFilenameNormItem, PathBuf, PathBuf)> =
                Vec::with_capacity(staged.len());
            let mut phase2_iter = staged.into_iter();
            while let Some((item, old_p, tmp_p, new_p)) = phase2_iter.next() {
                if let Err(err) = fs::rename(&tmp_p, &new_p) {
                    // Roll back current temp, remaining temps, and already-committed phase-2 paths.
                    let _ = fs::rename(&tmp_p, &old_p);
                    for (_, rem_old, rem_tmp, _) in phase2_iter {
                        let _ = fs::rename(&rem_tmp, &rem_old);
                    }
                    for (_, done_old, done_new) in committed.into_iter().rev() {
                        let _ = fs::rename(&done_new, &done_old);
                    }
                    return Err(AppError::Io(format!(
                        "目标文件重命名失败 ({}): {err}",
                        new_p.display()
                    )));
                }
                committed.push((item, old_p, new_p));
            }

            // Phase 3: single-transaction in-place SQLite migration preserving favorites, playlists, stats.
            let db_renames: Vec<(String, String, String, String, String, String)> = committed
                .iter()
                .map(|(item, old_p, new_p)| {
                    let norm_new = normalize_path_key_lexical(new_p);
                    let new_tid = stable_md5_id(&format!("{norm_new}||0"));
                    let old_cover_uri = format_audio_cover_uri(old_p);
                    let new_cover_uri = format_audio_cover_uri(new_p);
                    (
                        item.track_id.clone(),
                        new_tid,
                        item.old_path.clone(),
                        item.new_path.clone(),
                        old_cover_uri,
                        new_cover_uri,
                    )
                })
                .collect();

            if let Err(db_err) = db.update_renamed_track_paths_in_place(album_id, &db_renames) {
                // Roll back disk renames cleanly if SQLite update fails!
                for (_, done_old, done_new) in committed.into_iter().rev() {
                    let _ = fs::rename(&done_new, &done_old);
                }
                return Err(AppError::Database(db_err));
            }

            Ok(TagFilenameNormApplyResult {
                album_id: preview.album_id,
                direction: preview.direction,
                applied_count: committed.len(),
                skipped_count: preview.skipped_count,
                failed_count: 0,
                errors: Vec::new(),
            })
        }
        NormDirection::FilenameToTags => {
            let mut applied_updates: Vec<(String, u32, u32, String, String)> = Vec::new();
            let mut errors: Vec<String> = Vec::new();

            for item in changing {
                let path = PathBuf::from(&item.old_path);
                let patch = AudioTagPatch {
                    title: item.parsed_title.clone(),
                    artist: item.parsed_artist.clone(),
                    album: None,
                    track_no: item.parsed_track_no,
                    disc_no: item.parsed_disc_no,
                };
                match write_audio_tags(&path, &patch) {
                    Ok(true) => {
                        applied_updates.push((
                            item.track_id.clone(),
                            item.parsed_disc_no.unwrap_or(item.disc_no),
                            item.parsed_track_no.unwrap_or(item.track_no),
                            item.parsed_title.unwrap_or_default(),
                            item.parsed_artist.unwrap_or_default(),
                        ));
                    }
                    Ok(false) => {}
                    Err(err) => {
                        errors.push(format!("{}: {err}", item.before_label));
                    }
                }
            }

            if !applied_updates.is_empty() {
                db.update_track_parsed_tags_batch(&applied_updates)
                    .map_err(AppError::Database)?;
            }

            Ok(TagFilenameNormApplyResult {
                album_id: preview.album_id,
                direction: preview.direction,
                applied_count: applied_updates.len(),
                skipped_count: preview.skipped_count,
                failed_count: errors.len(),
                errors,
            })
        }
    }
}
