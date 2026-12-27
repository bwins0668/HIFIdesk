use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::db::Database;
use crate::error::{AppError, AppResult};
use crate::models::{LocalTrack, Playlist};

/// Maximum Unicode scalar characters allowed in a validated playlist name.
pub const MAX_PLAYLIST_NAME_CHARS: usize = 120;

/// Summary payload returned by batch playlist operations and M3U8 batch exports.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlaylistBatchResult {
    pub playlist_id: Option<String>,
    pub affected_count: u32,
    pub playlists_exported: u32,
    pub output_files: Vec<String>,
}

/// Filter empty and portable-player (`dap::*`) track IDs, deduplicate while preserving
/// first-seen order, and insert all remaining local tracks into `playlist_id` in one transaction.
pub fn batch_add_to_playlist(
    db: &Database,
    playlist_id: &str,
    track_ids: &[String],
) -> AppResult<u32> {
    let pid = validate_playlist_id(playlist_id)?;
    let cleaned = clean_and_dedup_local_track_ids(track_ids);
    db.add_tracks_to_playlist_batch(pid, &cleaned)
}

/// Remove a batch of track IDs from `playlist_id` in a single transaction and compact positions.
pub fn batch_remove_from_playlist(
    db: &Database,
    playlist_id: &str,
    track_ids: &[String],
) -> AppResult<u32> {
    let pid = validate_playlist_id(playlist_id)?;
    let cleaned = clean_and_dedup_ids(track_ids);
    db.remove_tracks_from_playlist_batch(pid, &cleaned)
}

/// Validate a non-empty single-line playlist name (at most 120 characters) and rename `playlist_id`.
pub fn rename_playlist_checked(
    db: &Database,
    playlist_id: &str,
    new_name: &str,
) -> AppResult<Playlist> {
    let pid = validate_playlist_id(playlist_id)?;
    let normalized = sanitize_single_line(new_name);
    if normalized.is_empty() {
        return Err(AppError::InvalidInput("歌单名称不能为空".to_string()));
    }
    if normalized.chars().count() > MAX_PLAYLIST_NAME_CHARS {
        return Err(AppError::InvalidInput(format!(
            "歌单名称不能超过 {} 个字符",
            MAX_PLAYLIST_NAME_CHARS
        )));
    }
    db.rename_playlist(pid, &normalized)
}

/// Deduplicate `ordered_track_ids` preserving order and replace the track ordering of `playlist_id`.
pub fn reorder_playlist(
    db: &Database,
    playlist_id: &str,
    ordered_track_ids: &[String],
) -> AppResult<u32> {
    let pid = validate_playlist_id(playlist_id)?;
    let cleaned = clean_and_dedup_local_track_ids(ordered_track_ids);
    db.replace_playlist_track_order(pid, &cleaned)
}

/// Remove duplicate or orphaned track references in `playlist_id` and re-compact track positions.
pub fn deduplicate_playlist(db: &Database, playlist_id: &str) -> AppResult<u32> {
    let pid = validate_playlist_id(playlist_id)?;
    db.deduplicate_playlist_tracks(pid)
}

/// Delete multiple playlists and their track associations in a single database transaction.
pub fn batch_delete_playlists(db: &Database, playlist_ids: &[String]) -> AppResult<u32> {
    let cleaned = clean_and_dedup_ids(playlist_ids);
    if cleaned.is_empty() {
        return Ok(0);
    }
    db.delete_playlists_batch(&cleaned)
}

/// Export selected playlists into `dest_dir` as UTF-8 with BOM (`\u{FEFF}#EXTM3U\n`) `.m3u8` files,
/// sanitizing playlist filenames for Windows and disambiguating collisions with ` (2)`, ` (3)`, etc.
pub fn batch_export_playlists_m3u8(
    db: &Database,
    playlist_ids: &[String],
    dest_dir: &Path,
) -> AppResult<PlaylistBatchResult> {
    if dest_dir.as_os_str().is_empty() {
        return Err(AppError::InvalidInput(
            "M3U8 导出目录不能为空".to_string(),
        ));
    }
    if dest_dir.exists() && !dest_dir.is_dir() {
        return Err(AppError::InvalidInput(format!(
            "导出路径不是有效目录: '{}'",
            dest_dir.display()
        )));
    }

    fs::create_dir_all(dest_dir).map_err(|e| {
        AppError::Io(format!(
            "无法创建 M3U8 导出目录 '{}': {}",
            dest_dir.display(),
            e
        ))
    })?;

    let requested_ids = clean_and_dedup_ids(playlist_ids);
    if requested_ids.is_empty() {
        return Ok(PlaylistBatchResult::default());
    }

    let all_playlists = db.list_playlists()?;
    let playlist_map: HashMap<&str, &Playlist> =
        all_playlists.iter().map(|p| (p.id.as_str(), p)).collect();

    let mut used_filenames_lower: HashSet<String> = HashSet::new();
    let mut output_files: Vec<String> = Vec::new();
    let mut exported_ids: Vec<String> = Vec::new();
    let mut total_tracks_written: u32 = 0;

    for pid in &requested_ids {
        let Some(playlist) = playlist_map.get(pid.as_str()).copied() else {
            continue;
        };

        let tracks = db.get_playlist_tracks(&playlist.id)?;
        let dest_path =
            next_available_m3u8_path(dest_dir, &playlist.name, &mut used_filenames_lower);
        let written = write_playlist_m3u8_with_bom(&playlist.name, &tracks, &dest_path)?;

        total_tracks_written = total_tracks_written.saturating_add(written);
        exported_ids.push(playlist.id.clone());
        output_files.push(dest_path.to_string_lossy().into_owned());
    }

    let single_playlist_id = if exported_ids.len() == 1 {
        exported_ids.into_iter().next()
    } else {
        None
    };
    let playlists_exported = output_files.len() as u32;

    Ok(PlaylistBatchResult {
        playlist_id: single_playlist_id,
        affected_count: total_tracks_written,
        playlists_exported,
        output_files,
    })
}

fn validate_playlist_id(playlist_id: &str) -> AppResult<&str> {
    let trimmed = playlist_id.trim();
    if trimmed.is_empty() {
        return Err(AppError::InvalidInput("歌单 ID 不能为空".to_string()));
    }
    Ok(trimmed)
}

fn has_ascii_prefix_ignore_case(input: &str, prefix: &str) -> bool {
    let prefix_bytes = prefix.as_bytes();
    input
        .as_bytes()
        .get(..prefix_bytes.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(prefix_bytes))
}

fn is_dap_track_id(id: &str) -> bool {
    has_ascii_prefix_ignore_case(id, "dap::")
}

fn clean_and_dedup_local_track_ids(raw_ids: &[String]) -> Vec<String> {
    let mut seen: HashSet<String> = HashSet::with_capacity(raw_ids.len());
    let mut out: Vec<String> = Vec::with_capacity(raw_ids.len());
    for raw in raw_ids {
        let trimmed = raw.trim();
        if trimmed.is_empty() || is_dap_track_id(trimmed) {
            continue;
        }
        let owned = trimmed.to_string();
        if seen.insert(owned.clone()) {
            out.push(owned);
        }
    }
    out
}

fn clean_and_dedup_ids(raw_ids: &[String]) -> Vec<String> {
    let mut seen: HashSet<String> = HashSet::with_capacity(raw_ids.len());
    let mut out: Vec<String> = Vec::with_capacity(raw_ids.len());
    for raw in raw_ids {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let owned = trimmed.to_string();
        if seen.insert(owned.clone()) {
            out.push(owned);
        }
    }
    out
}

fn sanitize_single_line(raw: &str) -> String {
    raw.chars()
        .map(|c| {
            if c == '\r' || c == '\n' || c == '\t' {
                ' '
            } else if c.is_control() {
                '\0'
            } else {
                c
            }
        })
        .filter(|&c| c != '\0')
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn sanitize_playlist_filename(raw: &str) -> String {
    let mut cleaned = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if ch.is_control() {
            continue;
        }
        match ch {
            '<' | '>' | '"' | '/' | '\\' | '|' | '?' | '*' => cleaned.push('_'),
            ':' => cleaned.push_str(" - "),
            _ => cleaned.push(ch),
        }
    }

    let collapsed = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut trimmed = collapsed
        .trim_matches(|c: char| c == ' ' || c == '\t')
        .trim_end_matches(['.', ' '])
        .to_string();

    if trimmed.is_empty() {
        return "Playlist".to_string();
    }

    let stem_upper = trimmed.split('.').next().unwrap_or("").to_ascii_uppercase();
    let is_reserved = matches!(
        stem_upper.as_str(),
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
    );
    if is_reserved {
        trimmed.push('_');
    }

    if trimmed.chars().count() > MAX_PLAYLIST_NAME_CHARS {
        trimmed = trimmed
            .chars()
            .take(MAX_PLAYLIST_NAME_CHARS)
            .collect::<String>()
            .trim_end_matches(['.', ' '])
            .to_string();
    }

    if trimmed.is_empty() {
        "Playlist".to_string()
    } else {
        trimmed
    }
}

fn next_available_m3u8_path(
    dest_dir: &Path,
    playlist_name: &str,
    used_lower: &mut HashSet<String>,
) -> PathBuf {
    let stem = sanitize_playlist_filename(playlist_name);
    let base_file_name = format!("{stem}.m3u8");
    let base_lower = base_file_name.to_lowercase();
    let base_path = dest_dir.join(&base_file_name);

    if !used_lower.contains(&base_lower) && !base_path.exists() {
        used_lower.insert(base_lower);
        return base_path;
    }

    let mut suffix: u32 = 2;
    loop {
        let candidate_name = format!("{stem} ({suffix}).m3u8");
        let candidate_lower = candidate_name.to_lowercase();
        let candidate_path = dest_dir.join(&candidate_name);
        if !used_lower.contains(&candidate_lower) && !candidate_path.exists() {
            used_lower.insert(candidate_lower);
            return candidate_path;
        }
        suffix = suffix.saturating_add(1);
    }
}

fn write_playlist_m3u8_with_bom(
    playlist_name: &str,
    tracks: &[LocalTrack],
    dest_path: &Path,
) -> AppResult<u32> {
    let mut out = String::with_capacity(tracks.len().saturating_mul(128).saturating_add(64));
    out.push_str("\u{FEFF}#EXTM3U\n");

    let clean_name = sanitize_single_line(playlist_name);
    if !clean_name.is_empty() {
        let _ = writeln!(out, "#PLAYLIST:{clean_name}");
    }

    let mut written: u32 = 0;
    for track in tracks {
        let clean_path = track.file_path.replace(['\r', '\n'], " ").trim().to_string();
        if clean_path.is_empty()
            || has_ascii_prefix_ignore_case(&clean_path, "sacd-iso://")
            || is_dap_track_id(&clean_path)
        {
            continue;
        }

        let dur_secs: i64 = if track.duration_secs.is_finite() && track.duration_secs >= 0.0 {
            track.duration_secs.round() as i64
        } else {
            -1
        };

        let artist = sanitize_single_line(&track.artist);
        let title = sanitize_single_line(&track.title);
        let display = match (artist.is_empty(), title.is_empty()) {
            (false, false) => format!("{artist} - {title}"),
            (true, false) => title,
            (false, true) => artist,
            (true, true) => Path::new(&clean_path)
                .file_stem()
                .and_then(|s| s.to_str())
                .map(sanitize_single_line)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "Unknown Track".to_string()),
        };

        let _ = writeln!(out, "#EXTINF:{dur_secs},{display}");
        out.push_str(&clean_path);
        out.push('\n');

        written = written.saturating_add(1);
    }

    write_bytes_atomic(dest_path, out.as_bytes())?;
    Ok(written)
}

fn write_bytes_atomic(dest_path: &Path, bytes: &[u8]) -> AppResult<()> {
    if dest_path.as_os_str().is_empty() {
        return Err(AppError::InvalidInput(
            "M3U8 目标文件路径不能为空".to_string(),
        ));
    }

    let parent = dest_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));

    fs::create_dir_all(parent).map_err(|e| {
        AppError::Io(format!(
            "无法创建父目录 '{}': {}",
            parent.display(),
            e
        ))
    })?;

    let file_name = dest_path
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|n| !n.is_empty())
        .unwrap_or("playlist.m3u8");
    let tmp_path = parent.join(format!(".{}.{}.tmp", file_name, Uuid::new_v4().simple()));

    if let Err(err) = fs::write(&tmp_path, bytes) {
        let _ = fs::remove_file(&tmp_path);
        return Err(AppError::Io(format!(
            "写入临时文件 '{}' 失败: {}",
            tmp_path.display(),
            err
        )));
    }

    if let Err(first_err) = fs::rename(&tmp_path, dest_path) {
        if dest_path.exists() {
            let _ = fs::remove_file(dest_path);
            if let Err(second_err) = fs::rename(&tmp_path, dest_path) {
                let _ = fs::remove_file(&tmp_path);
                return Err(AppError::Io(format!(
                    "覆盖写入 '{}' 失败: {}",
                    dest_path.display(),
                    second_err
                )));
            }
        } else {
            let _ = fs::remove_file(&tmp_path);
            return Err(AppError::Io(format!(
                "移动临时文件至 '{}' 失败: {}",
                dest_path.display(),
                first_err
            )));
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::session_store::parse_m3u_file;
    use crate::models::LocalAlbum;

    fn seed_test_db() -> Database {
        let db = Database::new_in_memory().expect("in-memory db");
        let album = LocalAlbum {
            id: "alb-1".to_string(),
            title: "Kind of Blue".to_string(),
            artist: "Miles Davis".to_string(),
            format_badge: "FLAC 24/96".to_string(),
            sample_rate: 96_000,
            bit_depth: 24,
            cover_path: None,
            cover_updated_at: 0,
            folder_path: r"E:\Music\Kind of Blue".to_string(),
            track_count: 4,
            total_duration_secs: 1200.0,
            is_favorite: false,
            added_at: 1_735_000_000,
            ..Default::default()
        };
        db.upsert_local_album(&album).expect("upsert album");

        let tracks = vec![
            LocalTrack {
                id: "t1".to_string(),
                album_id: "alb-1".to_string(),
                disc_no: 1,
                track_no: 1,
                title: "So What".to_string(),
                artist: "Miles Davis".to_string(),
                file_path: r"E:\Music\Kind of Blue\01 - So What.flac".to_string(),
                cue_path: None,
                start_secs: 0.0,
                end_secs: None,
                duration_secs: 562.4,
                format: "FLAC".to_string(),
                sample_rate: 96_000,
                bit_depth: 24,
                channels: 2,
                bitrate_kbps: 2800,
                is_favorite: false,
                cover_path: None,
                ..Default::default()
            },
            LocalTrack {
                id: "t2".to_string(),
                album_id: "alb-1".to_string(),
                disc_no: 1,
                track_no: 2,
                title: "Freddie Freeloader".to_string(),
                artist: "Miles Davis".to_string(),
                file_path: r"E:\Music\Kind of Blue\02 - Freddie Freeloader.flac".to_string(),
                cue_path: None,
                start_secs: 0.0,
                end_secs: None,
                duration_secs: 586.2,
                format: "FLAC".to_string(),
                sample_rate: 96_000,
                bit_depth: 24,
                channels: 2,
                bitrate_kbps: 2800,
                is_favorite: false,
                cover_path: None,
                ..Default::default()
            },
            LocalTrack {
                id: "t3".to_string(),
                album_id: "alb-1".to_string(),
                disc_no: 1,
                track_no: 3,
                title: "Blue in Green".to_string(),
                artist: "Miles Davis".to_string(),
                file_path: r"E:\Music\Kind of Blue\SACD.iso".to_string(),
                cue_path: Some("sacd-iso://track/3".to_string()),
                start_secs: 0.0,
                end_secs: None,
                duration_secs: 337.0,
                format: "DSD64".to_string(),
                sample_rate: 2_822_400,
                bit_depth: 1,
                channels: 2,
                bitrate_kbps: 5645,
                is_favorite: false,
                cover_path: None,
                ..Default::default()
            },
            LocalTrack {
                id: "t4-virtual-uri".to_string(),
                album_id: "alb-1".to_string(),
                disc_no: 1,
                track_no: 4,
                title: "Synthetic Virtual".to_string(),
                artist: "Miles Davis".to_string(),
                file_path: "sacd-iso://track/4".to_string(),
                cue_path: Some("sacd-iso://track/4".to_string()),
                start_secs: 0.0,
                end_secs: None,
                duration_secs: 200.0,
                format: "DSD64".to_string(),
                sample_rate: 2_822_400,
                bit_depth: 1,
                channels: 2,
                bitrate_kbps: 5645,
                is_favorite: false,
                cover_path: None,
                ..Default::default()
            },
        ];
        db.replace_album_tracks("alb-1", &tracks)
            .expect("insert tracks");
        db
    }

    #[test]
    fn test_batch_add_reorder_remove_rename_and_delete_playlists() {
        let db = seed_test_db();
        let pl = db.create_playlist("Jazz Night").expect("create playlist");

        let added = batch_add_to_playlist(
            &db,
            &pl.id,
            &[
                "  ".to_string(),
                "dap::dev1::obj99".to_string(),
                "t2".to_string(),
                "t1".to_string(),
                "t2".to_string(),
                "DAP::dev1::obj100".to_string(),
                "t3".to_string(),
            ],
        )
        .expect("batch add");
        assert_eq!(added, 3);

        let ordered_before: Vec<String> = db
            .get_playlist_tracks(&pl.id)
            .expect("get tracks")
            .into_iter()
            .map(|t| t.id)
            .collect();
        assert_eq!(ordered_before, vec!["t2", "t1", "t3"]);

        // Rename validation: empty & > 120 chars fail; valid 120-char CJK succeeds.
        assert!(rename_playlist_checked(&db, &pl.id, "   \n\t  ").is_err());
        let too_long = "爵".repeat(MAX_PLAYLIST_NAME_CHARS + 1);
        assert!(rename_playlist_checked(&db, &pl.id, &too_long).is_err());

        let exact_120 = "爵".repeat(MAX_PLAYLIST_NAME_CHARS);
        let renamed_120 = rename_playlist_checked(&db, &pl.id, &exact_120).expect("120 chars ok");
        assert_eq!(renamed_120.name, exact_120);

        let renamed =
            rename_playlist_checked(&db, &pl.id, "  深夜爵士精选  ").expect("rename valid");
        assert_eq!(renamed.name, "深夜爵士精选");
        assert_eq!(renamed.track_count, 3);

        // Reorder playlist preserving unspecified tracks
        reorder_playlist(
            &db,
            &pl.id,
            &["t3".to_string(), "t1".to_string(), "t3".to_string()],
        )
        .expect("reorder");
        let ordered_after: Vec<String> = db
            .get_playlist_tracks(&pl.id)
            .expect("get tracks after reorder")
            .into_iter()
            .map(|t| t.id)
            .collect();
        assert_eq!(ordered_after, vec!["t3", "t1", "t2"]);

        let deduped = deduplicate_playlist(&db, &pl.id).expect("deduplicate");
        assert_eq!(deduped, 0);

        let removed =
            batch_remove_from_playlist(&db, &pl.id, &["t1".to_string(), "t1".to_string()])
                .expect("batch remove");
        assert_eq!(removed, 1);
        let remaining: Vec<String> = db
            .get_playlist_tracks(&pl.id)
            .expect("remaining tracks")
            .into_iter()
            .map(|t| t.id)
            .collect();
        assert_eq!(remaining, vec!["t3", "t2"]);

        let pl2 = db.create_playlist("Second").expect("create pl2");
        let deleted =
            batch_delete_playlists(&db, &[pl.id.clone(), pl2.id.clone(), pl.id.clone()])
                .expect("batch delete");
        assert_eq!(deleted, 2);
        assert!(db.list_playlists().expect("list empty").is_empty());
    }

    #[test]
    fn test_batch_export_playlists_m3u8_bom_collision_and_sacd_handling() {
        let db = seed_test_db();
        let pl1 = db
            .create_playlist("深夜/爵士:精选?")
            .expect("create pl1");
        let pl2 = db
            .create_playlist("深夜_爵士 - 精选_")
            .expect("create pl2 with colliding sanitized stem");

        batch_add_to_playlist(
            &db,
            &pl1.id,
            &[
                "t1".to_string(),
                "t3".to_string(),
                "t4-virtual-uri".to_string(),
            ],
        )
        .expect("add tracks pl1");
        batch_add_to_playlist(&db, &pl2.id, &["t2".to_string()]).expect("add tracks pl2");

        let temp = tempfile::tempdir().expect("tempdir");
        let export_dir = temp.path().join("ExportedPlaylists");

        let res = batch_export_playlists_m3u8(&db, &[pl1.id.clone(), pl2.id.clone()], &export_dir)
            .expect("batch export m3u8");
        assert_eq!(res.playlists_exported, 2);
        assert_eq!(res.affected_count, 3); // t1 + t3 (ISO path) in pl1, t2 in pl2; t4-virtual-uri skipped
        assert_eq!(res.output_files.len(), 2);
        assert!(res.playlist_id.is_none());

        let file1 = PathBuf::from(&res.output_files[0]);
        let file2 = PathBuf::from(&res.output_files[1]);
        assert_eq!(
            file1.file_name().and_then(|s| s.to_str()),
            Some("深夜_爵士 - 精选_.m3u8")
        );
        assert_eq!(
            file2.file_name().and_then(|s| s.to_str()),
            Some("深夜_爵士 - 精选_ (2).m3u8")
        );

        let raw1 = fs::read(&file1).expect("read file1 bytes");
        assert!(raw1.starts_with(&[0xEF, 0xBB, 0xBF, b'#', b'E', b'X', b'T', b'M', b'3', b'U']));
        let text1 = String::from_utf8(raw1).expect("valid utf8");
        assert!(text1.contains("#EXTINF:562,Miles Davis - So What\n"));
        assert!(text1.contains(r"E:\Music\Kind of Blue\01 - So What.flac"));
        assert!(text1.contains("#EXTINF:337,Miles Davis - Blue in Green\n"));
        assert!(text1.contains(r"E:\Music\Kind of Blue\SACD.iso"));
        assert!(!text1.contains("sacd-iso://"));

        // Verify parse_m3u_file round-trips the BOM-prefixed exported M3U8 cleanly.
        let (parsed_name, parsed_paths) = parse_m3u_file(&file1).expect("parse exported m3u8");
        assert_eq!(parsed_name, "深夜/爵士:精选?");
        assert_eq!(parsed_paths.len(), 2);

        // Exporting pl2 alone into the same folder disambiguates against existing files on disk -> ` (3)`.
        let res_single =
            batch_export_playlists_m3u8(&db, std::slice::from_ref(&pl2.id), &export_dir)
                .expect("single export");
        assert_eq!(res_single.playlists_exported, 1);
        assert_eq!(res_single.playlist_id.as_deref(), Some(pl2.id.as_str()));
        let file3 = PathBuf::from(&res_single.output_files[0]);
        assert_eq!(
            file3.file_name().and_then(|s| s.to_str()),
            Some("深夜_爵士 - 精选_ (3).m3u8")
        );
    }
}
