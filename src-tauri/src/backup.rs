use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use chrono::Utc;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::db::Database;
use crate::error::{AppError, AppResult};
use crate::models::AppSettings;

const BACKUP_FORMAT_VERSION: u32 = 1;
const MAX_BACKUP_BYTES: u64 = 32 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupPlaylistEntry {
    pub name: String,
    #[serde(default)]
    pub track_paths: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LibraryBackupBundle {
    pub format_version: u32,
    #[serde(default)]
    pub exported_at: i64,
    pub settings: AppSettings,
    #[serde(default)]
    pub favorite_album_folders: Vec<String>,
    #[serde(default)]
    pub favorite_track_paths: Vec<String>,
    #[serde(default)]
    pub playlists: Vec<BackupPlaylistEntry>,
    #[serde(default)]
    pub site_rules_json: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupRestoreSummary {
    pub restored_favorites: u32,
    pub restored_playlists: u32,
    pub restored_tracks_linked: u32,
    pub settings_restored: bool,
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

    let parent_opt = dest_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty());
    if let Some(parent) = parent_opt {
        fs::create_dir_all(parent)?;
    }

    let file_name = dest_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("hiresdesk-backup.json");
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

/// Exports user settings, favorite albums/tracks, playlists, and optional site
/// rules as pretty-printed JSON (`format_version: 1`) atomically to `dest_path`.
///
/// Security guarantee: never reads `kv_secrets` or download task passwords, so
/// DPAPI-encrypted credentials and archive passwords are never exported.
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
        let key = normalize_path_key(&track.file_path);
        if !key.is_empty() && seen_fav_tracks.insert(key) {
            favorite_track_paths.push(track.file_path);
        }
    }

    let mut playlists = Vec::new();
    for pl in db.list_playlists()? {
        let mut seen_pl_tracks = HashSet::new();
        let mut track_paths = Vec::new();
        for track in db.get_playlist_tracks(&pl.id)? {
            let key = normalize_path_key(&track.file_path);
            if !key.is_empty() && seen_pl_tracks.insert(key) {
                track_paths.push(track.file_path);
            }
        }
        playlists.push(BackupPlaylistEntry {
            name: pl.name,
            track_paths,
        });
    }

    let bundle = LibraryBackupBundle {
        format_version: BACKUP_FORMAT_VERSION,
        exported_at: Utc::now().timestamp(),
        settings,
        favorite_album_folders,
        favorite_track_paths,
        playlists,
        site_rules_json: site_rules_json.filter(|s| !s.trim().is_empty()),
    };

    let mut json_bytes = serde_json::to_vec_pretty(&bundle)?;
    json_bytes.push(b'\n');

    atomic_write_bytes(dest_path, &json_bytes)?;
    Ok(json_bytes.len() as u64)
}

/// Validates and restores a `LibraryBackupBundle` (`format_version == 1`, <= 32 MiB)
/// into `db`, returning `(BackupRestoreSummary, Option<String>)` with optional
/// `site_rules_json` for the caller to import into `SiteService`.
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

    let probe: FormatVersionProbe = serde_json::from_slice(json_slice).map_err(|err| {
        AppError::Parse(format!("备份文件格式无效或缺少 formatVersion: {err}"))
    })?;
    if probe.format_version != BACKUP_FORMAT_VERSION {
        return Err(AppError::InvalidInput(format!(
            "不支持的备份格式版本: {}（当前仅支持版本 {}）",
            probe.format_version, BACKUP_FORMAT_VERSION
        )));
    }

    let bundle: LibraryBackupBundle = serde_json::from_slice(json_slice)
        .map_err(|err| AppError::Parse(format!("解析备份内容失败: {err}")))?;

    let mut summary = BackupRestoreSummary::default();

    db.save_settings(&bundle.settings)?;
    summary.settings_restored = true;

    // Build case-insensitive normalized path indices for all existing albums & tracks.
    let all_albums = db.list_local_albums(None, None, false)?;
    let mut album_by_folder: HashMap<String, (String, bool)> =
        HashMap::with_capacity(all_albums.len());
    let mut track_by_path: HashMap<String, (String, bool)> = HashMap::new();

    for album in all_albums {
        let folder_key = normalize_path_key(&album.folder_path);
        if !folder_key.is_empty() {
            album_by_folder
                .entry(folder_key)
                .or_insert_with(|| (album.id.clone(), album.is_favorite));
        }

        for track in db.get_album_tracks(&album.id)? {
            let track_key = normalize_path_key(&track.file_path);
            if !track_key.is_empty() {
                track_by_path
                    .entry(track_key)
                    .or_insert_with(|| (track.id, track.is_favorite));
            }
        }
    }

    // Restore favorite albums without toggling already-favorited albums off.
    for folder in &bundle.favorite_album_folders {
        let key = normalize_path_key(folder);
        if key.is_empty() {
            continue;
        }
        if let Some((album_id, is_favorite)) = album_by_folder.get_mut(&key) {
            if !*is_favorite {
                let now_fav = db.toggle_album_favorite(album_id)?;
                *is_favorite = now_fav;
                if now_fav {
                    summary.restored_favorites += 1;
                }
            }
        }
    }

    // Restore favorite tracks without toggling already-favorited tracks off.
    for track_path in &bundle.favorite_track_paths {
        let key = normalize_path_key(track_path);
        if key.is_empty() {
            continue;
        }
        if let Some((track_id, is_favorite)) = track_by_path.get_mut(&key) {
            if !*is_favorite {
                let now_fav = db.toggle_track_favorite(track_id)?;
                *is_favorite = now_fav;
                if now_fav {
                    summary.restored_favorites += 1;
                }
            }
        }
    }

    // Recreate missing playlists or merge matched tracks cleanly into existing ones.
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

        let mut linked_here = 0u32;
        if let Some(existing_ids) = playlist_track_ids.get_mut(&playlist_id) {
            for track_path in &entry.track_paths {
                let key = normalize_path_key(track_path);
                if key.is_empty() {
                    continue;
                }
                if let Some((track_id, _)) = track_by_path.get(&key) {
                    if existing_ids.insert(track_id.clone()) {
                        db.add_to_playlist(&playlist_id, track_id)?;
                        linked_here += 1;
                        summary.restored_tracks_linked += 1;
                    }
                }
            }
        }

        if (created_now || linked_here > 0) && counted_playlists.insert(playlist_id) {
            summary.restored_playlists += 1;
        }
    }

    let site_rules_json = bundle.site_rules_json.filter(|s| !s.trim().is_empty());
    Ok((summary, site_rules_json))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{DownloadTask, LocalAlbum, LocalTrack, TaskStage};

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
            ..Default::default()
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
                ..Default::default()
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
                ..Default::default()
            },
        ];
        db.replace_album_tracks("alb-1", &tracks).unwrap();
    }

    #[test]
    fn normalize_path_key_handles_slashes_case_and_unc() {
        assert_eq!(
            normalize_path_key(r"C:\Music\Miles Davis - Kind of Blue\"),
            "c:/music/miles davis - kind of blue"
        );
        assert_eq!(
            normalize_path_key("c:/MUSIC//Miles Davis - Kind of Blue/"),
            "c:/music/miles davis - kind of blue"
        );
        assert_eq!(
            normalize_path_key(r"\\?\C:\Music\Album"),
            "c:/music/album"
        );
        assert_eq!(
            normalize_path_key(r"\\NAS\HiRes\\Album\"),
            "//nas/hires/album"
        );
        assert_eq!(
            normalize_path_key(r"\\?\UNC\NAS\HiRes\Album"),
            "//nas/hires/album"
        );
        assert_eq!(normalize_path_key("   "), "");
    }

    #[test]
    fn export_and_import_roundtrip_excludes_secrets_and_is_idempotent() {
        let dir = tempfile::tempdir().unwrap();
        let backup_path = dir.path().join("hiresdesk-backup.json");

        let db1 = Database::new_in_memory().unwrap();
        let now = Utc::now().timestamp();

        // Populate sensitive DPAPI secret & task passwords that MUST NEVER be exported.
        db1.set_secret("baidu_refresh_token", "SENSITIVE_OAUTH_SECRET_999")
            .unwrap();
        let task = DownloadTask {
            id: "task-secret".to_string(),
            album_id: "a1".to_string(),
            album_title: "Secret Album".to_string(),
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
            created_at: now,
            updated_at: now,
        };
        db1.upsert_task(&task).unwrap();

        let mut settings = AppSettings::default();
        settings.wasapi_exclusive = true;
        settings.max_concurrent_downloads = 4;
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

        let rules = Some(r#"{"version":1,"baseUrl":"https://example.invalid"}"#.to_string());
        let written = export_backup_to_path(&db1, rules.clone(), &backup_path).unwrap();
        let raw_text = fs::read_to_string(&backup_path).unwrap();
        assert_eq!(written, raw_text.len() as u64);
        assert!(raw_text.contains("\"formatVersion\": 1"));
        assert!(!raw_text.contains("SENSITIVE_OAUTH_SECRET_999"));
        assert!(!raw_text.contains("PWD_SHARE_777"));
        assert!(!raw_text.contains("UNZIP_PASS_888"));

        // Import into a fresh DB with differently cased / slash-styled paths.
        let db2 = Database::new_in_memory().unwrap();
        seed_album_and_tracks(
            &db2,
            "c:/music/KIND OF BLUE/",
            "c:/music/KIND OF BLUE/01 so what.flac",
            "c:/music/KIND OF BLUE/02 FREDDIE FREELOADER.FLAC",
        );

        let (summary, restored_rules) = import_backup_from_path(&db2, &backup_path).unwrap();
        assert!(summary.settings_restored);
        assert_eq!(summary.restored_favorites, 2);
        assert_eq!(summary.restored_playlists, 1);
        assert_eq!(summary.restored_tracks_linked, 2);
        assert_eq!(restored_rules, rules);

        let loaded_settings = db2.get_settings().unwrap();
        assert!(loaded_settings.wasapi_exclusive);
        assert_eq!(loaded_settings.max_concurrent_downloads, 4);

        assert!(db2.get_local_album("alb-1").unwrap().unwrap().is_favorite);
        assert!(db2.get_local_track("tr-1").unwrap().unwrap().is_favorite);
        assert!(!db2.get_local_track("tr-2").unwrap().unwrap().is_favorite);

        let playlists = db2.list_playlists().unwrap();
        assert_eq!(playlists.len(), 1);
        assert_eq!(playlists[0].name, "深夜试音");
        let pl_tracks = db2.get_playlist_tracks(&playlists[0].id).unwrap();
        assert_eq!(pl_tracks.len(), 2);
        assert_eq!(pl_tracks[0].id, "tr-1");
        assert_eq!(pl_tracks[1].id, "tr-2");

        // Re-importing the exact same backup must be idempotent (no un-favoriting or duplicate playlists).
        let (summary_again, _) = import_backup_from_path(&db2, &backup_path).unwrap();
        assert!(summary_again.settings_restored);
        assert_eq!(summary_again.restored_favorites, 0);
        assert_eq!(summary_again.restored_playlists, 0);
        assert_eq!(summary_again.restored_tracks_linked, 0);
        assert!(db2.get_local_album("alb-1").unwrap().unwrap().is_favorite);
        assert!(db2.get_local_track("tr-1").unwrap().unwrap().is_favorite);
        assert_eq!(db2.list_playlists().unwrap().len(), 1);
        assert_eq!(db2.get_playlist_tracks(&playlists[0].id).unwrap().len(), 2);
    }

    #[test]
    fn import_rejects_bad_version_and_oversized_files() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::new_in_memory().unwrap();

        let bad_ver_path = dir.path().join("bad-version.json");
        fs::write(&bad_ver_path, r#"{"formatVersion": 99}"#).unwrap();
        let err = import_backup_from_path(&db, &bad_ver_path).unwrap_err();
        assert!(matches!(err, AppError::InvalidInput(_)));

        let oversized_path = dir.path().join("oversized.json");
        let file = File::create(&oversized_path).unwrap();
        file.set_len(MAX_BACKUP_BYTES + 1).unwrap();
        drop(file);
        let err = import_backup_from_path(&db, &oversized_path).unwrap_err();
        assert!(matches!(err, AppError::InvalidInput(_)));
    }
}
