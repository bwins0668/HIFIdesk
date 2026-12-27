//! Cross-platform `.hiresbackup` library & settings export/import (100% compatible with Windows
//! desktop `HiResDesk` `formatVersion: 1`).
//!
//! Security guarantee: NEVER reads `kv_secrets` or download task passwords, ensuring zero Android
//! Keystore TEE / DPAPI secrets or archive passwords can ever leak into exported backup files.

use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use chrono::Utc;
use serde::Deserialize;
use uuid::Uuid;

use crate::db::Database;
use crate::error::{AppError, AppResult};
use crate::models::{LocalTrack, PlayHistoryEntry, TrackPlayStat};
pub use crate::models::{BackupPlaylistEntry, BackupRestoreSummary, LibraryBackupBundle};

const BACKUP_FORMAT_VERSION: u32 = 1;
const MAX_BACKUP_BYTES: u64 = 32 * 1024 * 1024;
const MAX_BACKUP_PLAY_HISTORY: usize = 2_000;

struct LocalTrackIndexEntry {
    id: String,
    is_favorite: bool,
    file_path: String,
    cue_path: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct FormatVersionProbe {
    format_version: u32,
}

fn normalize_path_key(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }

    let mut unified = trimmed.replace('\\', "/").to_lowercase();
    if let Some(rest) = unified.strip_prefix("//?/unc/") {
        unified = format!("//{rest}");
    } else if let Some(rest) = unified.strip_prefix("//?/") {
        unified = rest.to_string();
    }

    let is_unc = unified.starts_with("//");
    let mut collapsed = String::with_capacity(unified.len());
    if is_unc {
        collapsed.push_str("//");
    }

    let body = if is_unc {
        &unified[2..]
    } else {
        unified.as_str()
    };
    let mut prev_slash = is_unc;
    for ch in body.chars() {
        if ch == '/' {
            if !prev_slash {
                collapsed.push('/');
                prev_slash = true;
            }
        } else {
            collapsed.push(ch);
            prev_slash = false;
        }
    }

    while collapsed.len() > 1 && collapsed.ends_with('/') {
        if is_unc && collapsed.len() <= 2 {
            break;
        }
        collapsed.pop();
    }

    collapsed
}

/// Extract last `n` slash-separated segments (lowercased) for cross-platform desktop <-> DAP matching.
fn trailing_segments_key(raw: &str, count: usize) -> Option<String> {
    let norm = normalize_path_key(raw);
    let segs: Vec<&str> = norm.split('/').filter(|s| !s.is_empty()).collect();
    if segs.len() < count || count == 0 {
        return None;
    }
    Some(segs[segs.len() - count..].join("/"))
}

/// Split a track backup key into `(base_file_path, optional_normalized_disc_track_fragment)`.
/// Handles `.cue` / SACD `.iso` composite keys formatted as `<file_path>#track=<disc>.<track>`.
fn split_track_backup_key(raw: &str) -> (&str, Option<String>) {
    let trimmed = raw.trim();
    if let Some(idx) = trimmed.rfind("#track=") {
        let base = &trimmed[..idx];
        let frag = trimmed[idx + "#track=".len()..].trim();
        if let Some((d_str, t_str)) = frag.split_once('.') {
            if let (Ok(d), Ok(t)) = (d_str.trim().parse::<u32>(), t_str.trim().parse::<u32>()) {
                return (base, Some(format!("{}.{}", d.max(1), t.max(1))));
            }
        }
        if !frag.is_empty() {
            return (base, Some(frag.to_ascii_lowercase()));
        }
    }
    (trimmed, None)
}

/// Return true if a track represents a virtual sub-track inside a multi-track `.cue` or SACD `.iso`.
fn is_multi_track_container_track(track: &LocalTrack) -> bool {
    if track.cue_path.as_deref().map(|s| !s.trim().is_empty()).unwrap_or(false) {
        return true;
    }
    if track.start_secs > 0.0 || track.end_secs.is_some() {
        return true;
    }
    track
        .file_path
        .trim()
        .to_ascii_lowercase()
        .ends_with(".iso")
}

/// Format a canonical track backup key for export:
/// - Virtual `.cue` / SACD `.iso` tracks -> `<file_path>#track=<disc>.<track>`
/// - Regular single-file tracks -> `<file_path>` (100% compatible with Windows `formatVersion: 1`).
pub fn format_track_backup_key(track: &LocalTrack) -> String {
    if is_multi_track_container_track(track) {
        format!(
            "{}#track={}.{}",
            track.file_path,
            track.disc_no.max(1),
            track.track_no.max(1)
        )
    } else {
        track.file_path.clone()
    }
}

/// Normalize a track backup key (either plain path or `<path>#track=<disc>.<track>`).
fn normalize_track_lookup_key(raw: &str) -> String {
    let (base, frag) = split_track_backup_key(raw);
    let norm_base = normalize_path_key(base);
    if norm_base.is_empty() {
        return String::new();
    }
    match frag {
        Some(f) => format!("{norm_base}#track={f}"),
        None => norm_base,
    }
}

/// Extract a trailing `count`-segment normalized key preserving any `#track=<disc>.<track>` fragment.
fn trailing_track_segments_key(raw: &str, count: usize) -> Option<String> {
    let (base, frag) = split_track_backup_key(raw);
    let tail = trailing_segments_key(base, count)?;
    Some(match frag {
        Some(f) => format!("{tail}#track={f}"),
        None => tail,
    })
}

fn atomic_write_bytes(dest_path: &Path, bytes: &[u8]) -> AppResult<()> {
    if dest_path.as_os_str().is_empty() {
        return Err(AppError::InvalidInput("备份目标路径不能为空".to_string()));
    }
    if dest_path.is_dir() {
        return Err(AppError::InvalidInput(format!(
            "备份目标路径不能是文件夹: {}",
            dest_path.display()
        )));
    }

    let parent_opt = dest_path.parent().filter(|p| !p.as_os_str().is_empty());
    if let Some(parent) = parent_opt {
        fs::create_dir_all(parent)?;
    }

    let file_name = dest_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("hiresdesk.hiresbackup");
    let tmp_name = format!(".{file_name}.{}.tmp", Uuid::new_v4().simple());
    let tmp_path = match parent_opt {
        Some(parent) => parent.join(tmp_name),
        None => PathBuf::from(tmp_name),
    };

    let write_res = (|| -> std::io::Result<()> {
        let mut file = File::create(&tmp_path)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        Ok(())
    })();

    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(err.into());
    }

    if let Err(err) = fs::rename(&tmp_path, dest_path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(err.into());
    }

    Ok(())
}

/// Export user settings, favorite albums/tracks, playlists, and optional site rules as pretty JSON
/// (`formatVersion: 1`) atomically to `dest_path`. Never exports secrets or passwords.
pub fn export_backup_to_path(
    db: &Database,
    site_rules_json: Option<String>,
    dest_path: &Path,
) -> AppResult<u64> {
    let settings = db.get_settings()?;

    let mut seen_folders = HashSet::new();
    let mut favorite_album_folders = Vec::new();
    for album in db.list_local_albums(None, None, true)? {
        let key = normalize_path_key(&album.folder_path);
        if !key.is_empty() && seen_folders.insert(key) {
            favorite_album_folders.push(album.folder_path);
        }
    }

    let mut seen_fav_tracks = HashSet::new();
    let mut favorite_track_paths = Vec::new();
    for track in db.list_favorite_tracks()? {
        let backup_key = format_track_backup_key(&track);
        let norm_key = normalize_track_lookup_key(&backup_key);
        if !norm_key.is_empty() && seen_fav_tracks.insert(norm_key) {
            favorite_track_paths.push(backup_key);
        }
    }

    let mut playlists = Vec::new();
    for pl in db.list_playlists()? {
        let mut seen_pl_tracks = HashSet::new();
        let mut track_paths = Vec::new();
        for track in db.get_playlist_tracks(&pl.id)? {
            let backup_key = format_track_backup_key(&track);
            let norm_key = normalize_track_lookup_key(&backup_key);
            if !norm_key.is_empty() && seen_pl_tracks.insert(norm_key) {
                track_paths.push(backup_key);
            }
        }
        playlists.push(BackupPlaylistEntry {
            name: pl.name,
            track_paths,
        });
    }

    let album_play_stats = db.list_album_play_stats()?;
    let track_play_stats = db.export_all_track_play_stats()?;
    let play_history = db.export_all_play_history(MAX_BACKUP_PLAY_HISTORY)?;

    let bundle = LibraryBackupBundle {
        format_version: BACKUP_FORMAT_VERSION,
        exported_at: Utc::now().timestamp(),
        settings,
        favorite_album_folders,
        favorite_track_paths,
        playlists,
        site_rules_json: site_rules_json.filter(|s| !s.trim().is_empty()),
        album_play_stats,
        track_play_stats,
        play_history,
    };

    let mut json_bytes = serde_json::to_vec_pretty(&bundle)?;
    json_bytes.push(b'\n');

    atomic_write_bytes(dest_path, &json_bytes)?;
    Ok(json_bytes.len() as u64)
}

/// Validate and restore a `.hiresbackup` bundle (`formatVersion == 1`, <= 32 MiB) into `db`.
///
/// Matches albums & tracks primarily by exact normalized path, with automatic cross-platform
/// fallback (album folder basename / `album_folder/track_filename`) so Windows desktop backups
/// restore seamlessly onto Android MicroSD / Internal storage.
pub fn import_backup_from_path(
    db: &Database,
    src_path: &Path,
) -> AppResult<(BackupRestoreSummary, Option<String>)> {
    if src_path.as_os_str().is_empty() {
        return Err(AppError::InvalidInput("备份文件路径不能为空".to_string()));
    }

    let meta = fs::metadata(src_path).map_err(|err| {
        if err.kind() == std::io::ErrorKind::NotFound {
            AppError::NotFound(format!("未找到备份文件: {}", src_path.display()))
        } else {
            AppError::Io(err.to_string())
        }
    })?;

    if !meta.is_file() {
        return Err(AppError::InvalidInput(format!(
            "备份路径不是有效文件: {}",
            src_path.display()
        )));
    }

    if meta.len() > MAX_BACKUP_BYTES {
        return Err(AppError::InvalidInput(format!(
            "备份文件过大（{} 字节），最大仅支持 32 MiB",
            meta.len()
        )));
    }

    let mut raw = Vec::with_capacity(meta.len().min(MAX_BACKUP_BYTES) as usize);
    File::open(src_path)?
        .take(MAX_BACKUP_BYTES + 1)
        .read_to_end(&mut raw)?;
    if raw.len() as u64 > MAX_BACKUP_BYTES {
        return Err(AppError::InvalidInput(
            "备份文件超过 32 MiB 大小限制".to_string(),
        ));
    }

    let json_slice = raw.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(&raw);

    let probe: FormatVersionProbe = serde_json::from_slice(json_slice)
        .map_err(|err| AppError::Parse(format!("备份文件格式无效或缺少 formatVersion: {err}")))?;
    if probe.format_version != BACKUP_FORMAT_VERSION {
        return Err(AppError::InvalidInput(format!(
            "不支持的备份格式版本: {}（当前仅支持版本 {}）",
            probe.format_version, BACKUP_FORMAT_VERSION
        )));
    }

    let mut bundle: LibraryBackupBundle = serde_json::from_slice(json_slice)
        .map_err(|err| AppError::Parse(format!("解析备份内容失败: {err}")))?;

    // Preserve local Android storage directories when importing a backup exported from Windows (`C:\...`)
    let current_settings = db.get_settings()?;
    if is_windows_drive_path(&bundle.settings.default_download_dir) {
        bundle.settings.default_download_dir = current_settings.default_download_dir;
    }
    bundle
        .settings
        .extra_library_dirs
        .retain(|d| !is_windows_drive_path(d));
    if bundle
        .settings
        .preferred_storage_root
        .as_deref()
        .map(is_windows_drive_path)
        .unwrap_or(false)
    {
        bundle.settings.preferred_storage_root = current_settings.preferred_storage_root;
    }

    let mut summary = BackupRestoreSummary::default();
    db.save_settings(&bundle.settings)?;
    summary.settings_restored = true;

    // Single batched query for albums and single batched query for all tracks (eliminating N+1 restores).
    let all_albums = db.list_local_albums(None, None, false)?;
    let all_tracks = db.list_all_local_tracks(None, None)?;

    let mut album_by_folder: HashMap<String, (String, bool)> =
        HashMap::with_capacity(all_albums.len());
    let mut album_by_tail2: HashMap<String, Option<String>> =
        HashMap::with_capacity(all_albums.len());
    let mut album_by_tail1: HashMap<String, Option<String>> =
        HashMap::with_capacity(all_albums.len());

    for album in all_albums {
        let folder_key = normalize_path_key(&album.folder_path);
        if !folder_key.is_empty() {
            album_by_folder
                .entry(folder_key.clone())
                .or_insert_with(|| (album.id, album.is_favorite));
            if let Some(tail2) = trailing_segments_key(&album.folder_path, 2) {
                album_by_tail2
                    .entry(tail2)
                    .and_modify(|slot| *slot = None)
                    .or_insert_with(|| Some(folder_key.clone()));
            }
            if let Some(tail1) = trailing_segments_key(&album.folder_path, 1) {
                album_by_tail1
                    .entry(tail1)
                    .and_modify(|slot| *slot = None)
                    .or_insert_with(|| Some(folder_key));
            }
        }
    }

    let mut track_by_key: HashMap<String, LocalTrackIndexEntry> =
        HashMap::with_capacity(all_tracks.len());
    let mut track_by_tail3: HashMap<String, Option<String>> =
        HashMap::with_capacity(all_tracks.len());
    let mut track_by_tail2: HashMap<String, Option<String>> =
        HashMap::with_capacity(all_tracks.len());

    for track in all_tracks {
        let formatted_key = format_track_backup_key(&track);
        let norm_key = normalize_track_lookup_key(&formatted_key);
        if norm_key.is_empty() {
            continue;
        }
        track_by_key
            .entry(norm_key.clone())
            .or_insert_with(|| LocalTrackIndexEntry {
                id: track.id,
                is_favorite: track.is_favorite,
                file_path: track.file_path,
                cue_path: track.cue_path,
            });

        if let Some(tail3) = trailing_track_segments_key(&formatted_key, 3) {
            track_by_tail3
                .entry(tail3)
                .and_modify(|slot| *slot = None)
                .or_insert_with(|| Some(norm_key.clone()));
        }
        if let Some(tail2) = trailing_track_segments_key(&formatted_key, 2) {
            track_by_tail2
                .entry(tail2)
                .and_modify(|slot| *slot = None)
                .or_insert_with(|| Some(norm_key));
        }
    }

    // Restore favorite albums (exact path -> unique Artist/Album -> unique folder basename fallback)
    for folder in &bundle.favorite_album_folders {
        let resolved_key = {
            let exact = normalize_path_key(folder);
            if !exact.is_empty() && album_by_folder.contains_key(&exact) {
                Some(exact)
            } else {
                trailing_segments_key(folder, 2)
                    .and_then(|t| album_by_tail2.get(&t).and_then(|opt| opt.clone()))
                    .or_else(|| {
                        trailing_segments_key(folder, 1)
                            .and_then(|t| album_by_tail1.get(&t).and_then(|opt| opt.clone()))
                    })
            }
        };
        if let Some(key) = resolved_key {
            if let Some((album_id, is_favorite)) = album_by_folder.get_mut(&key) {
                if !*is_favorite {
                    db.set_album_favorite(album_id, true)?;
                    *is_favorite = true;
                    summary.restored_favorites += 1;
                }
            }
        }
    }

    // Restore favorite tracks (exact key -> unique 3-segment Artist/Album/File -> unique 2-segment fallback)
    for track_path in &bundle.favorite_track_paths {
        let resolved_key =
            resolve_track_key(track_path, &track_by_key, &track_by_tail3, &track_by_tail2);
        if let Some(key) = resolved_key {
            if let Some(entry) = track_by_key.get_mut(&key) {
                if !entry.is_favorite {
                    db.set_track_favorite(&entry.id, true)?;
                    entry.is_favorite = true;
                    summary.restored_favorites += 1;
                }
            }
        }
    }

    // Restore playlists idempotently using a single transaction per playlist (zero N+1 inserts)
    let mut existing_playlists: HashMap<String, String> = HashMap::new();
    for pl in db.list_playlists()? {
        let key = pl.name.trim().to_lowercase();
        if !key.is_empty() {
            existing_playlists.entry(key).or_insert(pl.id);
        }
    }

    let mut playlist_track_ids: HashMap<String, HashSet<String>> = HashMap::new();
    let mut counted_playlists: HashSet<String> = HashSet::new();

    for entry in &bundle.playlists {
        let name = entry.name.trim();
        if name.is_empty() {
            continue;
        }
        let name_key = name.to_lowercase();

        let (playlist_id, created_now) = if let Some(existing_id) = existing_playlists.get(&name_key)
        {
            (existing_id.clone(), false)
        } else {
            let created = db.create_playlist(name)?;
            existing_playlists.insert(name_key, created.id.clone());
            playlist_track_ids.insert(created.id.clone(), HashSet::new());
            (created.id, true)
        };

        if !playlist_track_ids.contains_key(&playlist_id) {
            let current_ids: HashSet<String> = db
                .get_playlist_tracks(&playlist_id)?
                .into_iter()
                .map(|t| t.id)
                .collect();
            playlist_track_ids.insert(playlist_id.clone(), current_ids);
        }

        let mut pending_track_ids: Vec<String> = Vec::new();
        if let Some(existing_ids) = playlist_track_ids.get_mut(&playlist_id) {
            for track_path in &entry.track_paths {
                let Some(key) =
                    resolve_track_key(track_path, &track_by_key, &track_by_tail3, &track_by_tail2)
                else {
                    continue;
                };
                if let Some(info) = track_by_key.get(&key) {
                    if existing_ids.insert(info.id.clone()) {
                        pending_track_ids.push(info.id.clone());
                    }
                }
            }
        }

        let linked_here = if pending_track_ids.is_empty() {
            0
        } else {
            let added = db.add_tracks_to_playlist_batch(&playlist_id, &pending_track_ids)?;
            summary.restored_tracks_linked = summary.restored_tracks_linked.saturating_add(added);
            added
        };

        if (created_now || linked_here > 0) && counted_playlists.insert(playlist_id) {
            summary.restored_playlists += 1;
        }
    }

    // Restore album play stats, track play stats, and playback history idempotently
    let restored_album_stats = db.restore_album_play_stats_batch(&bundle.album_play_stats)?;

    let remapped_track_stats: Vec<TrackPlayStat> = bundle
        .track_play_stats
        .iter()
        .map(|stat| {
            let mut next = stat.clone();
            if !next.file_path.trim().is_empty() {
                if let Some(key) = resolve_track_key(
                    &next.file_path,
                    &track_by_key,
                    &track_by_tail3,
                    &track_by_tail2,
                ) {
                    if let Some(info) = track_by_key.get(&key) {
                        next.track_key = info.id.clone();
                        next.file_path = info.file_path.clone();
                        next.cue_path = info.cue_path.clone();
                    }
                }
            }
            next
        })
        .collect();
    let restored_track_stats = db.restore_track_play_stats_batch(&remapped_track_stats)?;
    summary.restored_play_stats = restored_album_stats.saturating_add(restored_track_stats);

    let remapped_history: Vec<PlayHistoryEntry> = bundle
        .play_history
        .iter()
        .map(|entry| {
            let mut next = entry.clone();
            if !next.file_path.trim().is_empty() {
                if let Some(key) = resolve_track_key(
                    &next.file_path,
                    &track_by_key,
                    &track_by_tail3,
                    &track_by_tail2,
                ) {
                    if let Some(info) = track_by_key.get(&key) {
                        next.track_key = info.id.clone();
                        next.file_path = info.file_path.clone();
                        next.cue_path = info.cue_path.clone();
                    }
                }
            }
            next
        })
        .collect();
    summary.restored_history_entries = db.restore_play_history_batch(&remapped_history)?;

    let site_rules_json = bundle.site_rules_json.filter(|s| !s.trim().is_empty());
    Ok((summary, site_rules_json))
}

fn resolve_track_key(
    track_path: &str,
    track_by_key: &HashMap<String, LocalTrackIndexEntry>,
    track_by_tail3: &HashMap<String, Option<String>>,
    track_by_tail2: &HashMap<String, Option<String>>,
) -> Option<String> {
    let exact = normalize_track_lookup_key(track_path);
    if !exact.is_empty() && track_by_key.contains_key(&exact) {
        return Some(exact);
    }
    trailing_track_segments_key(track_path, 3)
        .and_then(|tail3| track_by_tail3.get(&tail3).and_then(|opt| opt.clone()))
        .or_else(|| {
            trailing_track_segments_key(track_path, 2)
                .and_then(|tail2| track_by_tail2.get(&tail2).and_then(|opt| opt.clone()))
        })
}

fn is_windows_drive_path(path: &str) -> bool {
    let b = path.trim().as_bytes();
    (b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':') || path.trim().starts_with(r"\\")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{AppSettings, DownloadTask, LocalAlbum, LocalTrack, TaskStage};

    fn seed_album_and_tracks(db: &Database, folder: &str, track1_path: &str, track2_path: &str) {
        let now = Utc::now().timestamp();
        let album = LocalAlbum {
            id: "alb-1".to_string(),
            title: "Kind of Blue".to_string(),
            artist: "Miles Davis".to_string(),
            format_badge: "FLAC 24bit/192kHz".to_string(),
            sample_rate: 192_000,
            bit_depth: 24,
            cover_path: None,
            cover_updated_at: 0,
            folder_path: folder.to_string(),
            track_count: 2,
            total_duration_secs: 900.0,
            is_favorite: false,
            added_at: now,
        };
        db.upsert_local_album(&album).unwrap();

        let tracks = vec![
            LocalTrack {
                id: "tr-1".to_string(),
                album_id: "alb-1".to_string(),
                disc_no: 1,
                track_no: 1,
                title: "So What".to_string(),
                artist: "Miles Davis".to_string(),
                file_path: track1_path.to_string(),
                cue_path: None,
                start_secs: 0.0,
                end_secs: None,
                duration_secs: 562.0,
                format: "FLAC".to_string(),
                sample_rate: 192_000,
                bit_depth: 24,
                channels: 2,
                bitrate_kbps: 4800,
                is_favorite: false,
                cover_path: None,
            },
            LocalTrack {
                id: "tr-2".to_string(),
                album_id: "alb-1".to_string(),
                disc_no: 1,
                track_no: 2,
                title: "Freddie Freeloader".to_string(),
                artist: "Miles Davis".to_string(),
                file_path: track2_path.to_string(),
                cue_path: None,
                start_secs: 0.0,
                end_secs: None,
                duration_secs: 338.0,
                format: "FLAC".to_string(),
                sample_rate: 192_000,
                bit_depth: 24,
                channels: 2,
                bitrate_kbps: 4600,
                is_favorite: false,
                cover_path: None,
            },
        ];
        db.replace_album_tracks("alb-1", &tracks).unwrap();
    }

    #[test]
    fn test_cross_platform_windows_to_android_backup_roundtrip_and_zero_secrets() {
        let dir = tempfile::tempdir().unwrap();
        let backup_path = dir.path().join("desktop.hiresbackup");

        let db1 = Database::new_in_memory().unwrap();
        let now = Utc::now().timestamp();

        db1.set_secret("baidu_bduss", "SENSITIVE_BDUSS_SECRET_999")
            .unwrap();
        let task = DownloadTask {
            id: "task-secret".to_string(),
            album_id: "a1".to_string(),
            album_title: "Secret".to_string(),
            artist: "Artist".to_string(),
            cover_url: String::new(),
            format_badge: "FLAC".to_string(),
            share_url: "https://pan.baidu.com/s/1secret".to_string(),
            share_pwd: Some("PWD_SHARE_777".to_string()),
            unzip_password: Some("UNZIP_PASS_888".to_string()),
            target_dir: r"C:\Music".to_string(),
            output_dir: None,
            stage: TaskStage::Completed,
            progress: 100.0,
            speed_bytes_per_sec: 0,
            downloaded_bytes: 0,
            total_bytes: 0,
            eta_seconds: None,
            message: String::new(),
            error_detail: None,
            cloud_temp_path: None,
            local_archive_paths: vec![],
            selected_fs_ids: None,
            selected_track_names: None,
            sync_to_dap: false,
            dap_synced: false,
            imported_album_ids: Vec::new(),
            created_at: now,
            updated_at: now,
        };
        db1.upsert_task(&task).unwrap();

        let mut settings = AppSettings::default();
        settings.default_download_dir = r"C:\Music\HiResDesk".to_string();
        settings.ram_preload_max_mb = 64;
        db1.save_settings(&settings).unwrap();

        seed_album_and_tracks(
            &db1,
            r"C:\Music\Kind of Blue",
            r"C:\Music\Kind of Blue\01 So What.flac",
            r"C:\Music\Kind of Blue\02 Freddie Freeloader.flac",
        );
        db1.toggle_album_favorite("alb-1").unwrap();
        db1.toggle_track_favorite("tr-1").unwrap();
        let pl = db1.create_playlist("深夜试音").unwrap();
        db1.add_to_playlist(&pl.id, "tr-1").unwrap();
        db1.add_to_playlist(&pl.id, "tr-2").unwrap();

        let written = export_backup_to_path(&db1, None, &backup_path).unwrap();
        let raw_text = fs::read_to_string(&backup_path).unwrap();
        assert_eq!(written, raw_text.len() as u64);
        assert!(!raw_text.contains("SENSITIVE_BDUSS_SECRET_999"));
        assert!(!raw_text.contains("PWD_SHARE_777"));
        assert!(!raw_text.contains("UNZIP_PASS_888"));

        // Restore onto Android MicroSD paths!
        let db2 = Database::new_in_memory().unwrap();
        seed_album_and_tracks(
            &db2,
            "/storage/1234-ABCD/Music/Kind of Blue",
            "/storage/1234-ABCD/Music/Kind of Blue/01 So What.flac",
            "/storage/1234-ABCD/Music/Kind of Blue/02 Freddie Freeloader.flac",
        );

        let (summary, _) = import_backup_from_path(&db2, &backup_path).unwrap();
        assert!(summary.settings_restored);
        assert_eq!(summary.restored_favorites, 2);
        assert_eq!(summary.restored_playlists, 1);
        assert_eq!(summary.restored_tracks_linked, 2);
        assert!(db2.get_local_album("alb-1").unwrap().unwrap().is_favorite);
        assert!(db2.get_local_track("tr-1").unwrap().unwrap().is_favorite);

        // Android default_download_dir must NOT be overwritten by Windows `C:\Music\HiResDesk`
        let s2 = db2.get_settings().unwrap();
        assert!(!s2.default_download_dir.starts_with("C:"));
    }

    #[test]
    fn test_cue_and_sacd_iso_composite_keys_and_3_segment_tail_fallback() {
        let dir = tempfile::tempdir().unwrap();
        let backup_path = dir.path().join("cue_iso.hiresbackup");
        let now = Utc::now().timestamp();

        let seed_sacd_and_dup_cd1 = |db: &Database, root: &str| {
            let alb_iso = LocalAlbum {
                id: "alb-iso".to_string(),
                title: "Cantate Domino".to_string(),
                artist: "Proprius".to_string(),
                format_badge: "DSD64 ISO".to_string(),
                sample_rate: 2_822_400,
                bit_depth: 1,
                cover_path: None,
                cover_updated_at: 0,
                folder_path: format!("{root}/Proprius/Cantate Domino"),
                track_count: 2,
                total_duration_secs: 420.0,
                is_favorite: false,
                added_at: now,
            };
            db.upsert_local_album(&alb_iso).unwrap();
            db.replace_album_tracks(
                "alb-iso",
                &[
                    LocalTrack {
                        id: "iso-1".to_string(),
                        album_id: "alb-iso".to_string(),
                        disc_no: 1,
                        track_no: 1,
                        title: "Cantate Domino".to_string(),
                        artist: "Proprius".to_string(),
                        file_path: format!("{root}/Proprius/Cantate Domino/album.iso"),
                        cue_path: None,
                        start_secs: 0.0,
                        end_secs: Some(180.0),
                        duration_secs: 180.0,
                        format: "SACD ISO".to_string(),
                        sample_rate: 2_822_400,
                        bit_depth: 1,
                        channels: 2,
                        bitrate_kbps: 5644,
                        is_favorite: false,
                        cover_path: None,
                    },
                    LocalTrack {
                        id: "iso-2".to_string(),
                        album_id: "alb-iso".to_string(),
                        disc_no: 1,
                        track_no: 2,
                        title: "Advent".to_string(),
                        artist: "Proprius".to_string(),
                        file_path: format!("{root}/Proprius/Cantate Domino/album.iso"),
                        cue_path: None,
                        start_secs: 180.0,
                        end_secs: Some(420.0),
                        duration_secs: 240.0,
                        format: "SACD ISO".to_string(),
                        sample_rate: 2_822_400,
                        bit_depth: 1,
                        channels: 2,
                        bitrate_kbps: 5644,
                        is_favorite: false,
                        cover_path: None,
                    },
                ],
            )
            .unwrap();

            // Two different boxsets that both have `CD1/01.flac` -> 2-segment tail is ambiguous,
            // 3-segment tail (`AlbumA/CD1/01.flac` vs `AlbumB/CD1/01.flac`) resolves uniquely!
            for (id, alb_name) in [("alb-a", "AlbumA"), ("alb-b", "AlbumB")] {
                let alb = LocalAlbum {
                    id: id.to_string(),
                    title: alb_name.to_string(),
                    artist: "Artist".to_string(),
                    format_badge: "FLAC".to_string(),
                    sample_rate: 96_000,
                    bit_depth: 24,
                    cover_path: None,
                    cover_updated_at: 0,
                    folder_path: format!("{root}/{alb_name}"),
                    track_count: 1,
                    total_duration_secs: 200.0,
                    is_favorite: false,
                    added_at: now,
                };
                db.upsert_local_album(&alb).unwrap();
                db.replace_album_tracks(
                    id,
                    &[LocalTrack {
                        id: format!("{id}-t1"),
                        album_id: id.to_string(),
                        disc_no: 1,
                        track_no: 1,
                        title: format!("{alb_name} Track 1"),
                        artist: "Artist".to_string(),
                        file_path: format!("{root}/{alb_name}/CD1/01.flac"),
                        cue_path: None,
                        start_secs: 0.0,
                        end_secs: None,
                        duration_secs: 200.0,
                        format: "FLAC".to_string(),
                        sample_rate: 96_000,
                        bit_depth: 24,
                        channels: 2,
                        bitrate_kbps: 2400,
                        is_favorite: false,
                        cover_path: None,
                    }],
                )
                .unwrap();
            }
        };

        let db1 = Database::new_in_memory().unwrap();
        seed_sacd_and_dup_cd1(&db1, "D:/Library");
        db1.set_track_favorite("iso-1", true).unwrap();
        db1.set_track_favorite("iso-2", true).unwrap();
        db1.set_track_favorite("alb-b-t1", true).unwrap();
        let pl = db1.create_playlist("SACD Picks").unwrap();
        db1.add_to_playlist(&pl.id, "iso-2").unwrap();

        export_backup_to_path(&db1, None, &backup_path).unwrap();
        let raw_text = fs::read_to_string(&backup_path).unwrap();
        assert!(raw_text.contains("album.iso#track=1.1"));
        assert!(raw_text.contains("album.iso#track=1.2"));

        let db2 = Database::new_in_memory().unwrap();
        seed_sacd_and_dup_cd1(&db2, "/storage/ABCD-1234/Music");

        let (summary, _) = import_backup_from_path(&db2, &backup_path).unwrap();
        assert_eq!(summary.restored_favorites, 3);
        assert_eq!(summary.restored_tracks_linked, 1);
        assert!(db2.get_local_track("iso-1").unwrap().unwrap().is_favorite);
        assert!(db2.get_local_track("iso-2").unwrap().unwrap().is_favorite);
        assert!(!db2.get_local_track("alb-a-t1").unwrap().unwrap().is_favorite);
        assert!(db2.get_local_track("alb-b-t1").unwrap().unwrap().is_favorite);
        let pl_tracks = db2.get_playlist_tracks(&db2.list_playlists().unwrap()[0].id).unwrap();
        assert_eq!(pl_tracks.len(), 1);
        assert_eq!(pl_tracks[0].id, "iso-2");
    }

    #[test]
    fn test_play_stats_history_roundtrip_preferred_storage_root_sanitization_and_idempotency() {
        let dir = tempfile::tempdir().unwrap();
        let backup_path = dir.path().join("full_stats.hiresbackup");

        let db1 = Database::new_in_memory().unwrap();
        let mut s1 = AppSettings::default();
        s1.default_download_dir = r"D:\HiResMusic".to_string();
        s1.preferred_storage_root = Some(r"D:\HiResMusic".to_string());
        db1.save_settings(&s1).unwrap();

        seed_album_and_tracks(
            &db1,
            r"D:\HiResMusic\Kind of Blue",
            r"D:\HiResMusic\Kind of Blue\01 So What.flac",
            r"D:\HiResMusic\Kind of Blue\02 Freddie Freeloader.flac",
        );
        db1.record_album_play("alb-1").unwrap();
        db1.record_album_play("alb-1").unwrap();
        db1.record_track_play_event(
            "tr-1",
            r"D:\HiResMusic\Kind of Blue\01 So What.flac",
            None,
            "So What",
            "Miles Davis",
            "Kind of Blue",
            192_000,
            24,
            "FLAC",
            562.0,
            false,
        )
        .unwrap();

        export_backup_to_path(&db1, None, &backup_path).unwrap();

        let db2 = Database::new_in_memory().unwrap();
        let mut s2_initial = AppSettings::default();
        s2_initial.preferred_storage_root = Some("/storage/1234-ABCD".to_string());
        db2.save_settings(&s2_initial).unwrap();

        seed_album_and_tracks(
            &db2,
            "/storage/1234-ABCD/Music/Kind of Blue",
            "/storage/1234-ABCD/Music/Kind of Blue/01 So What.flac",
            "/storage/1234-ABCD/Music/Kind of Blue/02 Freddie Freeloader.flac",
        );

        let (summary, _) = import_backup_from_path(&db2, &backup_path).unwrap();
        assert!(summary.settings_restored);
        assert_eq!(summary.restored_play_stats, 2);
        assert_eq!(summary.restored_history_entries, 1);

        let s2 = db2.get_settings().unwrap();
        assert_eq!(
            s2.preferred_storage_root.as_deref(),
            Some("/storage/1234-ABCD")
        );

        let alb_stats = db2.list_album_play_stats().unwrap();
        assert_eq!(alb_stats.len(), 1);
        assert_eq!(alb_stats[0].play_count, 2);

        let tr_stats = db2.export_all_track_play_stats().unwrap();
        assert_eq!(tr_stats.len(), 1);
        assert_eq!(
            tr_stats[0].file_path,
            "/storage/1234-ABCD/Music/Kind of Blue/01 So What.flac"
        );
        assert_eq!(tr_stats[0].play_count, 1);

        let hist = db2.export_all_play_history(100).unwrap();
        assert_eq!(hist.len(), 1);
        assert_eq!(
            hist[0].file_path,
            "/storage/1234-ABCD/Music/Kind of Blue/01 So What.flac"
        );

        // Re-importing the exact same backup must be idempotent (0 new stats/history rows)
        let (summary_again, _) = import_backup_from_path(&db2, &backup_path).unwrap();
        assert_eq!(summary_again.restored_play_stats, 0);
        assert_eq!(summary_again.restored_history_entries, 0);
        assert_eq!(db2.list_album_play_stats().unwrap()[0].play_count, 2);
        assert_eq!(db2.export_all_play_history(100).unwrap().len(), 1);
    }
}
