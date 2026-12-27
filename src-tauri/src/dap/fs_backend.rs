use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::time::UNIX_EPOCH;

use tracing::{debug, warn};
use walkdir::WalkDir;

use crate::audio::scanner::probe_audio_file;
use crate::dap::tags::{write_audio_cover, write_audio_tags, AudioTagPatch};
use crate::dap::{
    compute_album_avg_bitrate, contains_portable_dap_hint, cover_filename_priority,
    dap_track_meta_cache_key, estimate_unprobed_track_bitrate_and_duration,
    format_badge_from_tracks, infer_filename_metadata, infer_folder_metadata,
    is_appledouble_or_hidden_junk, is_dap_audio_filename, is_dap_cover_image_filename,
    is_dap_cover_subdir, is_skipped_android_dir, normalize_path_key, parse_spec_hint_for_track,
    sanitize_dap_entry_name, stable_dap_id, validate_new_file_name, SyncFileItem,
};
use crate::error::{AppError, AppResult};
use crate::models::{
    CachedDapTrackMeta, DapAlbum, DapDeviceInfo, DapFolderEntry, DapStorageInfo, DapStorageKind,
    DapTrack, DapTransport, DapUpdateAlbumRequest, DapUpdateTrackRequest,
};

pub struct FsScanOutput {
    pub albums: Vec<DapAlbum>,
    pub tracks: Vec<DapTrack>,
    pub total_music_bytes: u64,
    pub hidden_junk_count: u32,
    pub hidden_junk_bytes: u64,
    pub junk_object_ids: Vec<String>,
}

const FS_PATH_PREFIX: &str = "fs_path::";
const FS_STORAGE_PREFIX: &str = "fs_storage::";
const FIIO_MARKER_FILE: &str = ".hiresdesk-fiio.json";
const COPY_BUF_SIZE: usize = 256 * 1024;
const MAX_SCAN_DEPTH: usize = 10;

/// Deterministic device ID for a removable Windows drive letter (e.g. `E:\` -> `fs:drive:E`).
pub fn drive_device_id(drive_letter: char) -> String {
    format!("fs:drive:{}", drive_letter.to_ascii_uppercase())
}

/// Deterministic device ID for a user-bound custom DAP directory.
pub fn custom_folder_device_id(path: &Path) -> String {
    format!("fs:custom:{}", stable_dap_id(&normalize_path_key(path)))
}

/// Deterministic storage ID for any filesystem DAP device.
pub fn fs_storage_id(device_id: &str) -> String {
    format!("{FS_STORAGE_PREFIX}{device_id}")
}

/// Encode a path relative to the filesystem DAP root into an object ID.
pub fn encode_fs_object_id(rel_path: &str) -> String {
    let cleaned = rel_path.replace('\\', "/");
    let trimmed = cleaned.trim_matches('/');
    format!("{FS_PATH_PREFIX}{trimmed}")
}

/// Resolve an object ID safely within `root_path`, preventing path traversal outside `root_path`.
pub fn resolve_fs_object_path(
    root_path: &Path,
    storage_id: &str,
    object_id: Option<&str>,
) -> AppResult<(PathBuf, String)> {
    let Some(raw_id) = object_id.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok((root_path.to_path_buf(), String::new()));
    };

    if raw_id == storage_id || raw_id.eq_ignore_ascii_case("DEVICE") {
        return Ok((root_path.to_path_buf(), String::new()));
    }

    let rel = raw_id.strip_prefix(FS_PATH_PREFIX).ok_or_else(|| {
        AppError::InvalidInput(format!("无效的文件系统对象 ID: {raw_id}"))
    })?;

    if rel.trim().is_empty() {
        return Ok((root_path.to_path_buf(), String::new()));
    }

    let mut clean_segments = Vec::new();
    let mut resolved = root_path.to_path_buf();
    for comp in Path::new(rel).components() {
        match comp {
            Component::Normal(seg) => {
                let s = seg.to_string_lossy();
                if s.is_empty() || s == "." || s == ".." {
                    return Err(AppError::SecurityViolation(format!(
                        "非法路径段: {raw_id}"
                    )));
                }
                clean_segments.push(s.into_owned());
                resolved.push(seg);
            }
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(AppError::SecurityViolation(format!(
                    "拒绝访问越界路径: {raw_id}"
                )));
            }
        }
    }

    Ok((resolved, clean_segments.join("/")))
}

/// Discover both removable drives (TF card readers) and user-bound custom DAP folders.
pub fn list_fs_devices(custom_roots: &[String], preferred_id: Option<&str>) -> Vec<DapDeviceInfo> {
    let mut devices = Vec::new();
    let mut covered_roots: HashSet<String> = HashSet::new();

    // 1. Removable drives on Windows (TF / MicroSD card readers)
    for drive in enumerate_removable_drives() {
        let root_path = PathBuf::from(&drive.root_str);
        if !root_path.is_dir() {
            continue;
        }
        covered_roots.insert(normalize_path_key(&root_path));

        let dev_id = drive_device_id(drive.letter);
        let storage_id = fs_storage_id(&dev_id);
        let has_marker = root_path.join(FIIO_MARKER_FILE).is_file();
        let has_music_dir = root_path.join("Music").is_dir()
            || root_path.join("MUSIC").is_dir()
            || root_path.join("music").is_dir();
        let has_dap_hint = contains_portable_dap_hint(&drive.volume_label);
        let label_display = if drive.volume_label.trim().is_empty() {
            format!("可移动存储 ({}:)", drive.letter)
        } else {
            format!("{} ({}:)", drive.volume_label.trim(), drive.letter)
        };

        let is_matched = has_marker
            || has_music_dir
            || has_dap_hint
            || preferred_id.is_some_and(|p| p.eq_ignore_ascii_case(&dev_id));

        let used_bytes = drive.total_bytes.saturating_sub(drive.free_bytes);
        devices.push(DapDeviceInfo {
            device_id: dev_id,
            name: label_display.clone(),
            model: if has_dap_hint || has_marker {
                "便携播放器存储卡".to_string()
            } else if has_music_dir {
                "音乐存储卡".to_string()
            } else {
                "Removable Storage".to_string()
            },
            manufacturer: if has_dap_hint || has_marker {
                "Portable DAP".to_string()
            } else {
                "USB Card Reader".to_string()
            },
            transport: DapTransport::Filesystem,
            is_fiio_matched: is_matched,
            connected: true,
            root_path_hint: Some(drive.root_str.clone()),
            storages: vec![DapStorageInfo {
                storage_id,
                name: label_display,
                kind: DapStorageKind::SdCard,
                file_system: drive.file_system,
                total_bytes: drive.total_bytes,
                free_bytes: drive.free_bytes,
                used_bytes,
                read_only: drive.read_only,
            }],
        });
    }

    // 2. User-bound custom directories (`settings.dap_custom_roots`)
    let mut seen_custom = HashSet::new();
    for raw_root in custom_roots {
        let trimmed = raw_root.trim();
        if trimmed.is_empty() {
            continue;
        }
        let path = PathBuf::from(trimmed);
        if !path.is_dir() {
            continue;
        }
        let norm_key = normalize_path_key(&path);
        if !seen_custom.insert(norm_key.clone()) {
            continue;
        }
        if covered_roots.contains(&norm_key) {
            // If user explicitly bound a removable drive root, mark that drive as matched
            if let Some(existing) = devices.iter_mut().find(|d| {
                d.root_path_hint
                    .as_deref()
                    .is_some_and(|h| normalize_path_key(Path::new(h)) == norm_key)
            }) {
                existing.is_fiio_matched = true;
            }
            continue;
        }

        let dev_id = custom_folder_device_id(&path);
        let storage_id = fs_storage_id(&dev_id);
        let folder_label = path
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|s| !s.trim().is_empty())
            .map(|s| s.to_string())
            .unwrap_or_else(|| trimmed.to_string());

        let (total_bytes, free_bytes, file_system, read_only) = query_path_disk_info(&path);
        let used_bytes = total_bytes.saturating_sub(free_bytes);
        let display_name = format!("存储目录 · {folder_label}");

        devices.push(DapDeviceInfo {
            device_id: dev_id,
            name: display_name,
            model: "存储目录模式".to_string(),
            manufacturer: "Local Storage".to_string(),
            transport: DapTransport::Filesystem,
            is_fiio_matched: true,
            connected: true,
            root_path_hint: Some(path.to_string_lossy().into_owned()),
            storages: vec![DapStorageInfo {
                storage_id,
                name: folder_label,
                kind: DapStorageKind::CustomFolder,
                file_system,
                total_bytes,
                free_bytes,
                used_bytes,
                read_only,
            }],
        });
    }

    devices
}

/// Safely enumerate all confirmed AppleDouble (`._*`) & OS hidden junk object IDs on a filesystem DAP.
pub fn find_fs_junk_objects(root_path: &Path) -> AppResult<Vec<String>> {
    if !root_path.is_dir() {
        return Err(AppError::NotFound(format!(
            "播放器目录不存在或已断开: {}",
            root_path.display()
        )));
    }
    let mut junk_ids = Vec::new();
    let mut walker = WalkDir::new(root_path)
        .follow_links(false)
        .max_depth(MAX_SCAN_DEPTH)
        .into_iter();
    while let Some(entry_res) = walker.next() {
        let Ok(entry) = entry_res else {
            continue;
        };
        let depth = entry.depth();
        if depth == 0 {
            continue;
        }
        let Some(fname) = entry.file_name().to_str() else {
            continue;
        };
        if entry.file_type().is_dir() {
            if fname.eq_ignore_ascii_case("__MACOSX") {
                if let Ok(rel) = entry.path().strip_prefix(root_path) {
                    let rel_str = path_to_forward_slash(rel);
                    if !rel_str.is_empty() {
                        junk_ids.push(encode_fs_object_id(&rel_str));
                    }
                }
                walker.skip_current_dir();
                continue;
            }
            if depth <= 2 && is_skipped_android_dir(fname) {
                walker.skip_current_dir();
            }
            continue;
        }
        if entry.file_type().is_file() && is_appledouble_or_hidden_junk(fname) {
            if let Ok(rel) = entry.path().strip_prefix(root_path) {
                let rel_str = path_to_forward_slash(rel);
                if !rel_str.is_empty() {
                    junk_ids.push(encode_fs_object_id(&rel_str));
                }
            }
        }
    }
    Ok(junk_ids)
}

/// Scan a filesystem DAP root directory into `DapAlbum`s and `DapTrack`s.
pub fn scan_fs_library(
    device: &DapDeviceInfo,
    root_path: &Path,
    cached_meta: &HashMap<String, CachedDapTrackMeta>,
) -> AppResult<FsScanOutput> {
    if !root_path.is_dir() {
        return Err(AppError::NotFound(format!(
            "播放器目录不存在或已断开: {}",
            root_path.display()
        )));
    }

    let storage = device.storages.first().ok_or_else(|| {
        AppError::NotFound(format!("设备 {} 无可用存储卷", device.name))
    })?;
    let storage_id = storage.storage_id.clone();
    let storage_name = storage.name.clone();
    let storage_kind = storage.kind;
    let can_delete = !storage.read_only;

    // Group discovered audio files by their parent directory (relative to root_path).
    let mut dir_audio_files: BTreeMap<String, Vec<(PathBuf, String)>> = BTreeMap::new();
    let mut hidden_junk_count: u32 = 0;
    let mut hidden_junk_bytes: u64 = 0;
    let mut junk_object_ids: Vec<String> = Vec::new();

    let mut walker = WalkDir::new(root_path)
        .follow_links(false)
        .max_depth(MAX_SCAN_DEPTH)
        .into_iter();

    while let Some(entry_res) = walker.next() {
        let Ok(entry) = entry_res else {
            continue;
        };
        let depth = entry.depth();
        if depth == 0 {
            continue;
        }
        let path = entry.path();
        let Some(fname) = entry.file_name().to_str() else {
            continue;
        };

        if entry.file_type().is_dir() {
            if fname.eq_ignore_ascii_case("__MACOSX") {
                if let Ok(rel) = path.strip_prefix(root_path) {
                    let rel_str = path_to_forward_slash(rel);
                    if !rel_str.is_empty() {
                        let mut fcount: u32 = 0;
                        let mut fbytes: u64 = 0;
                        for sub in WalkDir::new(path).follow_links(false).into_iter().flatten() {
                            if sub.file_type().is_file() {
                                fcount = fcount.saturating_add(1);
                                fbytes = fbytes.saturating_add(
                                    sub.metadata().map(|m| m.len()).unwrap_or(0),
                                );
                            }
                        }
                        hidden_junk_count = hidden_junk_count.saturating_add(fcount.max(1));
                        hidden_junk_bytes = hidden_junk_bytes.saturating_add(fbytes);
                        junk_object_ids.push(encode_fs_object_id(&rel_str));
                    }
                }
                walker.skip_current_dir();
                continue;
            }
            if depth <= 2 && is_skipped_android_dir(fname) {
                debug!("Skipping non-music dir '{}' at depth {}", fname, depth);
                walker.skip_current_dir();
            }
            continue;
        }

        if !entry.file_type().is_file() {
            continue;
        }

        if is_appledouble_or_hidden_junk(fname) {
            let sz = entry.metadata().map(|m| m.len()).unwrap_or(0);
            hidden_junk_count = hidden_junk_count.saturating_add(1);
            hidden_junk_bytes = hidden_junk_bytes.saturating_add(sz);
            if let Ok(rel) = path.strip_prefix(root_path) {
                let rel_str = path_to_forward_slash(rel);
                if !rel_str.is_empty() {
                    junk_object_ids.push(encode_fs_object_id(&rel_str));
                }
            }
            continue;
        }

        if !is_dap_audio_filename(fname) {
            continue;
        }
        let Ok(rel_file) = path.strip_prefix(root_path) else {
            continue;
        };
        let rel_dir = rel_file
            .parent()
            .map(|p| path_to_forward_slash(p))
            .unwrap_or_default();
        let rel_file_str = path_to_forward_slash(rel_file);
        dir_audio_files
            .entry(rel_dir)
            .or_default()
            .push((path.to_path_buf(), rel_file_str));
    }

    let mut albums = Vec::new();
    let mut tracks = Vec::new();
    let mut total_music_bytes: u64 = 0;

    for (rel_dir, mut file_list) in dir_audio_files {
        file_list.sort_by(|a, b| a.1.to_ascii_lowercase().cmp(&b.1.to_ascii_lowercase()));

        let folder_object_id = if rel_dir.is_empty() {
            storage_id.clone()
        } else {
            encode_fs_object_id(&rel_dir)
        };
        let parent_object_id = if rel_dir.is_empty() {
            storage_id.clone()
        } else if let Some((parent_rel, _)) = rel_dir.rsplit_once('/') {
            encode_fs_object_id(parent_rel)
        } else {
            storage_id.clone()
        };

        let folder_name = if rel_dir.is_empty() {
            storage_name.clone()
        } else {
            rel_dir
                .rsplit('/')
                .next()
                .unwrap_or(&storage_name)
                .to_string()
        };

        let (dir_artist, dir_album, dir_format_hint) = infer_folder_metadata(&folder_name);
        let album_id =
            stable_dap_id(&format!("{}|{}|{}", device.device_id, storage_id, folder_object_id));

        let mut album_tracks = Vec::with_capacity(file_list.len());
        let mut inferred_album_title: Option<String> = None;
        let mut inferred_artist: Option<String> = None;
        let mut cached_album_cover: Option<(String, i64)> = None;
        let mut album_bytes: u64 = 0;

        for (idx, (abs_path, rel_file_str)) in file_list.into_iter().enumerate() {
            let file_name = abs_path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("Unknown")
                .to_string();
            let fs_meta = fs::metadata(&abs_path).ok();
            let size_bytes = fs_meta.as_ref().map(|m| m.len()).unwrap_or(0);
            let modified_at = fs_meta
                .as_ref()
                .and_then(|m| m.modified().ok())
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_secs() as i64)
                .unwrap_or(0);

            let probed = probe_audio_file(&abs_path, false);
            let (fname_track, fname_title, fname_fmt) = infer_filename_metadata(&file_name);

            if inferred_album_title.is_none() {
                inferred_album_title = probed.album.clone();
            }
            if inferred_artist.is_none() {
                inferred_artist = probed.artist.clone();
            }

            let artist = probed
                .artist
                .or_else(|| dir_artist.clone())
                .unwrap_or_else(|| "Unknown Artist".to_string());
            let album_title = probed
                .album
                .unwrap_or_else(|| dir_album.clone());
            let format = if probed.format.trim().is_empty() {
                fname_fmt
            } else {
                probed.format
            };

            let mut sample_rate = probed.sample_rate;
            let mut bit_depth = probed.bit_depth;
            let mut channels = probed.channels;
            let mut duration_secs = probed.duration_secs;
            let mut bitrate_kbps = probed.bitrate_kbps;

            let cache_key = dap_track_meta_cache_key(
                &device.device_id,
                &rel_file_str,
                size_bytes,
                modified_at,
            );
            if let Some(cached) = cached_meta.get(&cache_key) {
                if sample_rate == 0 && cached.sample_rate > 0 {
                    sample_rate = cached.sample_rate;
                }
                if bit_depth == 0 && cached.bit_depth > 0 {
                    bit_depth = cached.bit_depth;
                }
                if channels == 0 && cached.channels > 0 {
                    channels = cached.channels;
                }
                if duration_secs <= 0.0 && cached.duration_secs > 0.0 {
                    duration_secs = cached.duration_secs;
                }
                if bitrate_kbps == 0 && cached.bitrate_kbps > 0 {
                    bitrate_kbps = cached.bitrate_kbps;
                }
                if cached_album_cover.is_none() {
                    if let Some(ref cov) = cached.cover_path {
                        if Path::new(cov).is_file() {
                            let mtime = fs::metadata(cov)
                                .ok()
                                .and_then(|m| m.modified().ok())
                                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                                .map(|d| d.as_secs() as i64)
                                .unwrap_or(0);
                            cached_album_cover = Some((cov.clone(), mtime));
                        }
                    }
                }
            }

            if sample_rate == 0 && bit_depth == 0 {
                if let Some((hsr, hbd)) = parse_spec_hint_for_track(
                    &rel_file_str,
                    &folder_name,
                    &artist,
                    &album_title,
                    &file_name,
                ) {
                    sample_rate = hsr;
                    bit_depth = hbd;
                }
            }
            if size_bytes > 0 && (bitrate_kbps == 0 || duration_secs <= 0.0) {
                let (est_sr, est_bd, est_br, est_dur) =
                    estimate_unprobed_track_bitrate_and_duration(
                        &format,
                        size_bytes,
                        sample_rate,
                        bit_depth,
                        channels,
                        duration_secs,
                    );
                if sample_rate == 0 && est_sr > 0 {
                    sample_rate = est_sr;
                }
                if bit_depth == 0 && est_bd > 0 {
                    bit_depth = est_bd;
                }
                if bitrate_kbps == 0 && est_br > 0 {
                    bitrate_kbps = est_br;
                }
                if duration_secs <= 0.0 && est_dur > 0.0 {
                    duration_secs = est_dur;
                }
            }

            let object_id = encode_fs_object_id(&rel_file_str);
            let track_id = stable_dap_id(&format!("{}|{}", device.device_id, object_id));
            let track_no = probed
                .track_no
                .or(fname_track)
                .unwrap_or((idx + 1) as u32);
            let disc_no = probed.disc_no.unwrap_or(1);
            let title = probed.title.unwrap_or(fname_title);

            album_bytes = album_bytes.saturating_add(size_bytes);
            total_music_bytes = total_music_bytes.saturating_add(size_bytes);

            album_tracks.push(DapTrack {
                id: track_id,
                device_id: device.device_id.clone(),
                storage_id: storage_id.clone(),
                storage_name: storage_name.clone(),
                object_id,
                parent_object_id: folder_object_id.clone(),
                album_id: album_id.clone(),
                album_title,
                title,
                artist,
                file_name,
                relative_path: rel_file_str,
                disc_no,
                track_no,
                duration_secs,
                size_bytes,
                format,
                sample_rate,
                bit_depth,
                channels,
                bitrate_kbps,
                modified_at,
                can_delete,
            });
        }

        album_tracks.sort_by(|a, b| {
            a.disc_no
                .cmp(&b.disc_no)
                .then_with(|| a.track_no.cmp(&b.track_no))
                .then_with(|| {
                    a.file_name
                        .to_ascii_lowercase()
                        .cmp(&b.file_name.to_ascii_lowercase())
                })
        });

        let final_album_title = inferred_album_title.unwrap_or(dir_album);
        let final_artist = inferred_artist
            .or(dir_artist)
            .unwrap_or_else(|| "Unknown Artist".to_string());

        for tr in &mut album_tracks {
            if tr.album_title.trim().is_empty() {
                tr.album_title = final_album_title.clone();
            }
        }

        let (format_badge, sample_rate, bit_depth) =
            format_badge_from_tracks(&album_tracks, dir_format_hint.as_deref());
        let bitrate_kbps = compute_album_avg_bitrate(&album_tracks);
        let total_duration_secs: f64 = album_tracks
            .iter()
            .map(|t| t.duration_secs.max(0.0))
            .sum();

        let album_abs_dir = if rel_dir.is_empty() {
            root_path.to_path_buf()
        } else {
            let mut p = root_path.to_path_buf();
            for seg in rel_dir.split('/').filter(|s| !s.is_empty()) {
                p.push(seg);
            }
            p
        };
        let (cover_path, cover_updated_at) = find_fs_album_cover(&album_abs_dir)
            .map(|(p, mtime)| (Some(p.to_string_lossy().into_owned()), mtime))
            .or_else(|| cached_album_cover.map(|(p, mtime)| (Some(p), mtime)))
            .unwrap_or((None, 0));

        albums.push(DapAlbum {
            id: album_id,
            device_id: device.device_id.clone(),
            storage_id: storage_id.clone(),
            storage_name: storage_name.clone(),
            storage_kind,
            folder_object_id,
            parent_object_id,
            title: final_album_title,
            artist: final_artist,
            folder_name,
            relative_path: rel_dir,
            format_badge,
            sample_rate,
            bit_depth,
            bitrate_kbps,
            track_count: album_tracks.len() as u32,
            total_bytes: album_bytes,
            total_duration_secs,
            cover_path,
            cover_thumb_path: None,
            cover_updated_at,
        });

        tracks.extend(album_tracks);
    }

    albums.sort_by(|a, b| {
        a.artist
            .to_ascii_lowercase()
            .cmp(&b.artist.to_ascii_lowercase())
            .then_with(|| a.title.to_ascii_lowercase().cmp(&b.title.to_ascii_lowercase()))
    });

    Ok(FsScanOutput {
        albums,
        tracks,
        total_music_bytes,
        hidden_junk_count,
        hidden_junk_bytes,
        junk_object_ids,
    })
}

/// Browse immediate entries of a folder on a filesystem DAP device.
pub fn browse_fs_folder(
    root_path: &Path,
    storage_id: &str,
    parent_object_id: Option<&str>,
) -> AppResult<Vec<DapFolderEntry>> {
    let (target_dir, parent_rel) = resolve_fs_object_path(root_path, storage_id, parent_object_id)?;
    if !target_dir.is_dir() {
        return Err(AppError::NotFound(format!(
            "目录不存在: {}",
            target_dir.display()
        )));
    }

    let actual_parent_id = if parent_rel.is_empty() {
        storage_id.to_string()
    } else {
        encode_fs_object_id(&parent_rel)
    };

    let mut entries = Vec::new();
    let rd = fs::read_dir(&target_dir)
        .map_err(|e| AppError::Io(format!("读取目录失败 {}: {e}", target_dir.display())))?;

    for item in rd.flatten() {
        let path = item.path();
        let Some(name) = item.file_name().to_str().map(|s| s.to_string()) else {
            continue;
        };
        let lower = name.to_ascii_lowercase();
        if lower == "$recycle.bin" || lower == "system volume information" {
            continue;
        }
        let meta = item.metadata().ok();
        let is_dir = meta.as_ref().map(|m| m.is_dir()).unwrap_or(false);
        let size_bytes = if is_dir {
            0
        } else {
            meta.as_ref().map(|m| m.len()).unwrap_or(0)
        };
        let modified_at = meta
            .as_ref()
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        let rel = if parent_rel.is_empty() {
            name.clone()
        } else {
            format!("{parent_rel}/{name}")
        };
        let is_audio = !is_dir && is_dap_audio_filename(&name);
        let object_id = encode_fs_object_id(&rel);

        let _ = path;
        entries.push(DapFolderEntry {
            object_id,
            parent_object_id: actual_parent_id.clone(),
            storage_id: storage_id.to_string(),
            name,
            relative_path: rel,
            is_dir,
            is_audio,
            size_bytes,
            modified_at,
        });
    }

    entries.sort_by(|a, b| {
        b.is_dir
            .cmp(&a.is_dir)
            .then_with(|| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()))
    });

    Ok(entries)
}

/// Create a subfolder on a filesystem DAP device.
pub fn create_fs_folder(
    root_path: &Path,
    storage_id: &str,
    parent_object_id: Option<&str>,
    folder_name: &str,
) -> AppResult<DapFolderEntry> {
    let clean_name = sanitize_dap_entry_name(folder_name)?;
    let (parent_dir, parent_rel) = resolve_fs_object_path(root_path, storage_id, parent_object_id)?;
    if !parent_dir.is_dir() {
        return Err(AppError::NotFound(format!(
            "父目录不存在: {}",
            parent_dir.display()
        )));
    }

    let target_dir = parent_dir.join(&clean_name);
    fs::create_dir_all(&target_dir)
        .map_err(|e| AppError::Io(format!("创建目录失败 {}: {e}", target_dir.display())))?;

    let actual_parent_id = if parent_rel.is_empty() {
        storage_id.to_string()
    } else {
        encode_fs_object_id(&parent_rel)
    };
    let rel = if parent_rel.is_empty() {
        clean_name.clone()
    } else {
        format!("{parent_rel}/{clean_name}")
    };
    let modified_at = fs::metadata(&target_dir)
        .ok()
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);

    Ok(DapFolderEntry {
        object_id: encode_fs_object_id(&rel),
        parent_object_id: actual_parent_id,
        storage_id: storage_id.to_string(),
        name: clean_name,
        relative_path: rel,
        is_dir: true,
        is_audio: false,
        size_bytes: 0,
        modified_at,
    })
}

/// Update embedded audio tags and/or rename a track file on a filesystem DAP device.
pub fn update_fs_track(
    root_path: &Path,
    storage_id: &str,
    req: &DapUpdateTrackRequest,
) -> AppResult<(bool, bool)> {
    let (file_path, _) = resolve_fs_object_path(root_path, storage_id, Some(&req.object_id))?;
    if !file_path.is_file() {
        return Err(AppError::NotFound(format!(
            "曲目文件不存在: {}",
            file_path.display()
        )));
    }

    let patch = AudioTagPatch {
        title: req.title.clone(),
        artist: req.artist.clone(),
        album: req.album.clone(),
        track_no: req.track_no,
        disc_no: req.disc_no,
    };

    let tags_written = if !patch.is_empty() {
        write_audio_tags(&file_path, &patch)?
    } else {
        false
    };

    let mut renamed = false;
    if let Some(requested_name) = req
        .new_file_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let current_name = file_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default();
        let target_name = validate_new_file_name(current_name, requested_name)?;
        if target_name != current_name {
            let parent = file_path
                .parent()
                .ok_or_else(|| AppError::Io("无法获取曲目父目录".to_string()))?;
            let new_path = parent.join(&target_name);
            safe_rename_path(&file_path, &new_path)?;
            renamed = true;
        }
    }

    Ok((tags_written, renamed))
}

/// Update an album folder (batch update embedded tags on its audio tracks and/or rename the folder).
pub fn update_fs_album(
    root_path: &Path,
    storage_id: &str,
    req: &DapUpdateAlbumRequest,
) -> AppResult<(u32, bool, bool)> {
    let (folder_path, rel_dir) =
        resolve_fs_object_path(root_path, storage_id, Some(&req.folder_object_id))?;
    if !folder_path.is_dir() {
        return Err(AppError::NotFound(format!(
            "专辑目录不存在: {}",
            folder_path.display()
        )));
    }

    let mut updated_count: u32 = 0;
    let mut tags_written = false;

    if req.update_embedded_tags {
        let patch = AudioTagPatch {
            title: None,
            artist: req.artist.clone(),
            album: req.album_title.clone(),
            track_no: None,
            disc_no: None,
        };
        if !patch.is_empty() {
            let rd = fs::read_dir(&folder_path)?;
            for entry in rd.flatten() {
                let p = entry.path();
                if !p.is_file() {
                    continue;
                }
                let Some(fname) = p.file_name().and_then(|n| n.to_str()) else {
                    continue;
                };
                if !is_dap_audio_filename(fname) {
                    continue;
                }
                match write_audio_tags(&p, &patch) {
                    Ok(true) => {
                        tags_written = true;
                        updated_count = updated_count.saturating_add(1);
                    }
                    Ok(false) => {}
                    Err(e) => {
                        warn!("Failed writing album tags to {}: {e}", p.display());
                    }
                }
            }
        }
    }

    let mut renamed = false;
    if let Some(requested_folder) = req
        .new_folder_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if rel_dir.is_empty() {
            return Err(AppError::SecurityViolation(
                "不允许重命名存储根目录".to_string(),
            ));
        }
        let clean_name = sanitize_dap_entry_name(requested_folder)?;
        let current_name = folder_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default();
        if clean_name != current_name {
            let parent = folder_path
                .parent()
                .ok_or_else(|| AppError::Io("无法获取专辑父目录".to_string()))?;
            let new_path = parent.join(&clean_name);
            safe_rename_path(&folder_path, &new_path)?;
            renamed = true;
            if updated_count == 0 {
                updated_count = 1;
            }
        }
    }

    Ok((updated_count, tags_written, renamed))
}

/// Detect the highest-priority album cover image inside `album_dir` or its immediate
/// `Artwork`/`Scans`/`Covers` subfolder.
fn find_fs_album_cover(album_dir: &Path) -> Option<(PathBuf, i64)> {
    let rd = fs::read_dir(album_dir).ok()?;
    let mut candidates: Vec<(u8, String, PathBuf, i64)> = Vec::new();

    for entry in rd.flatten() {
        let path = entry.path();
        let Some(fname) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let Ok(meta) = entry.metadata() else {
            continue;
        };

        if meta.is_file() {
            if meta.len() > 0 && is_dap_cover_image_filename(fname) {
                let mtime = meta
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map(|d| d.as_secs() as i64)
                    .unwrap_or(0);
                candidates.push((
                    cover_filename_priority(fname, false),
                    fname.to_ascii_lowercase(),
                    path,
                    mtime,
                ));
            }
        } else if meta.is_dir() && is_dap_cover_subdir(fname) {
            if let Ok(sub_rd) = fs::read_dir(&path) {
                for sub_entry in sub_rd.flatten() {
                    let sub_path = sub_entry.path();
                    let Some(sub_name) = sub_path.file_name().and_then(|n| n.to_str()) else {
                        continue;
                    };
                    let Ok(sub_meta) = sub_entry.metadata() else {
                        continue;
                    };
                    if sub_meta.is_file()
                        && sub_meta.len() > 0
                        && is_dap_cover_image_filename(sub_name)
                    {
                        let mtime = sub_meta
                            .modified()
                            .ok()
                            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                            .map(|d| d.as_secs() as i64)
                            .unwrap_or(0);
                        candidates.push((
                            cover_filename_priority(sub_name, true),
                            sub_name.to_ascii_lowercase(),
                            sub_path,
                            mtime,
                        ));
                    }
                }
            }
        }
    }

    candidates.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    candidates.into_iter().next().map(|(_, _, p, mtime)| (p, mtime))
}

/// Write `cover.<ext>` into a filesystem DAP album folder (removing conflicting `cover.*` files
/// with a different extension) and optionally embed the artwork into its audio tracks.
pub fn set_fs_album_cover(
    root_path: &Path,
    storage_id: &str,
    folder_object_id: &str,
    image_bytes: &[u8],
    ext: &str,
    mime: &str,
    embed_to_tracks: bool,
) -> AppResult<(PathBuf, bool, u32)> {
    let (folder_path, _) =
        resolve_fs_object_path(root_path, storage_id, Some(folder_object_id))?;
    if !folder_path.is_dir() {
        return Err(AppError::NotFound(format!(
            "专辑目录不存在: {}",
            folder_path.display()
        )));
    }

    let target_name = format!("cover.{ext}");
    let target_path = folder_path.join(&target_name);

    // Atomic write to `cover.<ext>` BEFORE pruning old `cover.*` files with other extensions
    // so a failed cover write never leaves the album without its existing cover.
    let tmp_path = folder_path.join(format!(".hrd_cov_{}.tmp", uuid::Uuid::new_v4().simple()));
    let write_res: AppResult<()> = (|| {
        let mut f = File::create(&tmp_path).map_err(|e| {
            AppError::Io(format!("创建临时封面文件失败 {}: {e}", tmp_path.display()))
        })?;
        f.write_all(image_bytes)?;
        f.sync_all()?;
        Ok(())
    })();
    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }
    if target_path.exists() {
        clear_fs_readonly(&target_path);
        let _ = fs::remove_file(&target_path);
    }
    fs::rename(&tmp_path, &target_path).map_err(|e| {
        let _ = fs::remove_file(&tmp_path);
        AppError::Io(format!("保存专辑封面失败 {}: {e}", target_path.display()))
    })?;

    // Remove conflicting old `cover.*` image files with another extension only after commit.
    if let Ok(rd) = fs::read_dir(&folder_path) {
        for entry in rd.flatten() {
            let p = entry.path();
            if !p.is_file() {
                continue;
            }
            let Some(fname) = p.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            let is_old_cover = Path::new(fname)
                .file_stem()
                .and_then(|s| s.to_str())
                .is_some_and(|s| s.eq_ignore_ascii_case("cover"))
                && is_dap_cover_image_filename(fname);
            if is_old_cover && !fname.eq_ignore_ascii_case(&target_name) {
                clear_fs_readonly(&p);
                let _ = fs::remove_file(&p);
            }
        }
    }

    let mut embedded_tracks_updated: u32 = 0;
    if embed_to_tracks {
        if let Ok(rd) = fs::read_dir(&folder_path) {
            for entry in rd.flatten() {
                let p = entry.path();
                if !p.is_file() {
                    continue;
                }
                let Some(fname) = p.file_name().and_then(|n| n.to_str()) else {
                    continue;
                };
                if !is_dap_audio_filename(fname) {
                    continue;
                }
                match write_audio_cover(&p, image_bytes, mime) {
                    Ok(true) => {
                        embedded_tracks_updated = embedded_tracks_updated.saturating_add(1);
                    }
                    Ok(false) => {}
                    Err(e) => {
                        warn!("Failed embedding cover into {}: {e}", p.display());
                    }
                }
            }
        }
    }

    Ok((target_path, true, embedded_tracks_updated))
}

fn clear_fs_readonly(path: &Path) {
    if let Ok(meta) = fs::metadata(path) {
        let mut perms = meta.permissions();
        if perms.readonly() {
            perms.set_readonly(false);
            let _ = fs::set_permissions(path, perms);
        }
    }
}

fn clear_fs_readonly_recursive(path: &Path) {
    if fs::symlink_metadata(path).is_err() {
        return;
    }
    if path.is_file() {
        clear_fs_readonly(path);
        return;
    }
    for entry in WalkDir::new(path).follow_links(false).into_iter().flatten() {
        clear_fs_readonly(entry.path());
    }
}

fn is_retryable_fs_delete_err(err: &std::io::Error) -> bool {
    err.kind() == std::io::ErrorKind::PermissionDenied
        || err.kind() == std::io::ErrorKind::DirectoryNotEmpty
        || matches!(err.raw_os_error(), Some(32) | Some(33) | Some(5) | Some(145))
}

fn remove_fs_file_retry(path: &Path) -> AppResult<bool> {
    if fs::symlink_metadata(path).is_err() {
        return Ok(false);
    }
    clear_fs_readonly(path);
    for attempt in 0..=8 {
        match fs::remove_file(path) {
            Ok(()) => return Ok(true),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(e) if is_retryable_fs_delete_err(&e) && attempt < 8 => {
                clear_fs_readonly(path);
                std::thread::sleep(std::time::Duration::from_millis(45 + attempt * 25));
            }
            Err(e) => {
                return Err(AppError::Io(format!(
                    "删除文件失败 {}: {e}",
                    path.display()
                )));
            }
        }
    }
    Ok(false)
}

fn remove_fs_dir_all_retry(dir: &Path) -> AppResult<bool> {
    if fs::symlink_metadata(dir).is_err() {
        return Ok(false);
    }
    clear_fs_readonly_recursive(dir);
    for attempt in 0..=8 {
        match fs::remove_dir_all(dir) {
            Ok(()) => return Ok(true),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(e) if is_retryable_fs_delete_err(&e) && attempt < 8 => {
                clear_fs_readonly_recursive(dir);
                std::thread::sleep(std::time::Duration::from_millis(45 + attempt * 25));
            }
            Err(e) => {
                return Err(AppError::Io(format!(
                    "删除目录失败 {}: {e}",
                    dir.display()
                )));
            }
        }
    }
    Ok(false)
}

/// Safely delete selected files or folders from a filesystem DAP device (with root protection,
/// readonly clearing, transient Windows sharing/delete-pending retry, and ghost-item idempotence).
pub fn delete_fs_items(
    root_path: &Path,
    storage_id: &str,
    object_ids: &[String],
) -> AppResult<(u32, u64)> {
    let root_key = normalize_path_key(root_path);
    let mut targets: Vec<(PathBuf, String)> = Vec::new();

    for oid in object_ids {
        let trimmed = oid.trim();
        if trimmed.is_empty()
            || trimmed == storage_id
            || trimmed.eq_ignore_ascii_case("DEVICE")
            || trimmed == FS_PATH_PREFIX
        {
            return Err(AppError::SecurityViolation(
                "安全保护：禁止删除设备或存储根目录".to_string(),
            ));
        }
        let (path, rel) = resolve_fs_object_path(root_path, storage_id, Some(trimmed))?;
        if rel.is_empty() || normalize_path_key(&path) == root_key {
            return Err(AppError::SecurityViolation(
                "安全保护：禁止删除设备或存储根目录".to_string(),
            ));
        }
        targets.push((path, rel));
    }

    // Delete deeper paths first so mixed parent+child selections never report false errors.
    targets.sort_by(|a, b| b.1.len().cmp(&a.1.len()));

    let mut deleted_count: u32 = 0;
    let mut freed_bytes: u64 = 0;
    let mut seen = HashSet::new();

    for (path, _) in targets {
        let key = normalize_path_key(&path);
        if !seen.insert(key) || !path.exists() {
            continue;
        }
        if path.is_file() {
            let len = fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
            if remove_fs_file_retry(&path)? {
                deleted_count = deleted_count.saturating_add(1);
                freed_bytes = freed_bytes.saturating_add(len);
            }
        } else if path.is_dir() {
            let mut dir_bytes = 0u64;
            let mut dir_files = 0u32;
            for entry in WalkDir::new(&path).follow_links(false).into_iter().flatten() {
                if entry.file_type().is_file() {
                    dir_files = dir_files.saturating_add(1);
                    dir_bytes = dir_bytes.saturating_add(
                        entry.metadata().map(|m| m.len()).unwrap_or(0),
                    );
                }
            }
            if remove_fs_dir_all_retry(&path)? {
                deleted_count = deleted_count.saturating_add(dir_files.max(1));
                freed_bytes = freed_bytes.saturating_add(dir_bytes);
            }
        }
    }

    Ok((deleted_count, freed_bytes))
}

/// Sync a batch of local files to a filesystem DAP device with skip-identical-size optimization
/// and streaming progress callbacks.
pub fn sync_files_to_fs<F>(
    root_path: &Path,
    target_rel_dir: &str,
    files: &[SyncFileItem],
    overwrite_existing: bool,
    mut on_progress: F,
) -> AppResult<(u32, u32, u64)>
where
    F: FnMut(&str, u32, u64),
{
    let dest_root = if target_rel_dir.trim().is_empty() {
        root_path.to_path_buf()
    } else {
        let mut p = root_path.to_path_buf();
        for seg in target_rel_dir.split('/').filter(|s| !s.trim().is_empty()) {
            let clean = sanitize_dap_entry_name(seg)?;
            p.push(clean);
        }
        p
    };
    fs::create_dir_all(&dest_root)
        .map_err(|e| AppError::Io(format!("无法创建目标同步目录 {}: {e}", dest_root.display())))?;

    let mut files_copied: u32 = 0;
    let mut files_skipped: u32 = 0;
    let mut bytes_transferred: u64 = 0;
    let mut buf = vec![0u8; COPY_BUF_SIZE];

    for (idx, item) in files.iter().enumerate() {
        let mut dest_path = dest_root.clone();
        for seg in item.rel_path.split('/').filter(|s| !s.trim().is_empty()) {
            let clean = sanitize_dap_entry_name(seg)?;
            dest_path.push(clean);
        }
        if let Some(parent) = dest_path.parent() {
            fs::create_dir_all(parent)?;
        }

        let display_name = dest_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(&item.rel_path)
            .to_string();

        if !overwrite_existing && dest_path.is_file() {
            if let Ok(existing_meta) = fs::metadata(&dest_path) {
                if existing_meta.len() == item.size_bytes {
                    files_skipped = files_skipped.saturating_add(1);
                    on_progress(&display_name, (idx + 1) as u32, bytes_transferred);
                    continue;
                }
            }
        }

        let tmp_name = format!(
            ".hrd_sync_{}.tmp",
            uuid::Uuid::new_v4().simple()
        );
        let tmp_path = dest_path
            .parent()
            .unwrap_or(&dest_root)
            .join(&tmp_name);

        let copy_res: AppResult<u64> = (|| {
            let mut src = File::open(&item.src_path).map_err(|e| {
                AppError::Io(format!("无法打开源文件 {}: {e}", item.src_path.display()))
            })?;
            let mut dst = File::create(&tmp_path).map_err(|e| {
                AppError::Io(format!("无法创建目标文件 {}: {e}", tmp_path.display()))
            })?;
            let mut copied_this_file = 0u64;
            loop {
                let n = src.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                dst.write_all(&buf[..n])?;
                copied_this_file = copied_this_file.saturating_add(n as u64);
                on_progress(
                    &display_name,
                    idx as u32,
                    bytes_transferred.saturating_add(copied_this_file),
                );
            }
            dst.flush()?;
            Ok(copied_this_file)
        })();

        match copy_res {
            Ok(copied_this_file) => {
                if dest_path.exists() {
                    let _ = fs::remove_file(&dest_path);
                }
                fs::rename(&tmp_path, &dest_path).map_err(|e| {
                    let _ = fs::remove_file(&tmp_path);
                    AppError::Io(format!(
                        "重命名同步文件失败 {}: {e}",
                        dest_path.display()
                    ))
                })?;
                bytes_transferred = bytes_transferred.saturating_add(copied_this_file);
                files_copied = files_copied.saturating_add(1);
                on_progress(&display_name, (idx + 1) as u32, bytes_transferred);
            }
            Err(err) => {
                let _ = fs::remove_file(&tmp_path);
                return Err(err);
            }
        }
    }

    Ok((files_copied, files_skipped, bytes_transferred))
}

/// Import selected files or folders from a filesystem DAP device into a local destination folder.
pub fn import_fs_items_to_local(
    root_path: &Path,
    storage_id: &str,
    object_ids: &[String],
    dest_dir: &Path,
) -> AppResult<(u32, u64)> {
    fs::create_dir_all(dest_dir)?;

    let mut files_imported: u32 = 0;
    let mut bytes_copied: u64 = 0;

    for oid in object_ids {
        let (src_path, _) = resolve_fs_object_path(root_path, storage_id, Some(oid))?;
        if !src_path.exists() {
            return Err(AppError::NotFound(format!(
                "播放器文件不存在: {}",
                src_path.display()
            )));
        }

        if src_path.is_file() {
            let fname = src_path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("imported_track");
            let clean = sanitize_dap_entry_name(fname)?;
            let target = dest_dir.join(clean);
            let n = fs::copy(&src_path, &target)?;
            files_imported = files_imported.saturating_add(1);
            bytes_copied = bytes_copied.saturating_add(n);
        } else if src_path.is_dir() {
            let dir_name = src_path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("Player_Album");
            let clean_dir = sanitize_dap_entry_name(dir_name)?;
            let target_base = if dest_dir
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.eq_ignore_ascii_case(&clean_dir))
            {
                dest_dir.to_path_buf()
            } else {
                dest_dir.join(&clean_dir)
            };
            fs::create_dir_all(&target_base)?;

            for entry in WalkDir::new(&src_path).follow_links(false).into_iter().flatten() {
                let p = entry.path();
                if !entry.file_type().is_file() {
                    continue;
                }
                if let Some(fname) = p.file_name().and_then(|n| n.to_str()) {
                    if is_appledouble_or_hidden_junk(fname) {
                        continue;
                    }
                }
                let Ok(rel) = p.strip_prefix(&src_path) else {
                    continue;
                };
                if rel.components().any(|c| {
                    c.as_os_str()
                        .to_str()
                        .is_some_and(|s| s.eq_ignore_ascii_case("__MACOSX"))
                }) {
                    continue;
                }
                let target = target_base.join(rel);
                if let Some(parent) = target.parent() {
                    fs::create_dir_all(parent)?;
                }
                let n = fs::copy(p, &target)?;
                files_imported = files_imported.saturating_add(1);
                bytes_copied = bytes_copied.saturating_add(n);
            }
        }
    }

    Ok((files_imported, bytes_copied))
}

/// Rename a file or directory safely, handling case-only renames on case-insensitive Windows FS.
fn safe_rename_path(from: &Path, to: &Path) -> AppResult<()> {
    let same_case_insensitive = from
        .to_string_lossy()
        .eq_ignore_ascii_case(&to.to_string_lossy());

    if !same_case_insensitive && to.exists() {
        return Err(AppError::InvalidInput(format!(
            "目标名称已存在: {}",
            to.file_name()
                .and_then(|n| n.to_str())
                .unwrap_or_default()
        )));
    }

    if same_case_insensitive {
        let parent = from
            .parent()
            .ok_or_else(|| AppError::Io("无法获取父目录".to_string()))?;
        let tmp = parent.join(format!(".hrd_rename_{}", uuid::Uuid::new_v4().simple()));
        fs::rename(from, &tmp)?;
        if let Err(err) = fs::rename(&tmp, to) {
            let _ = fs::rename(&tmp, from);
            return Err(AppError::Io(format!("重命名失败: {err}")));
        }
        return Ok(());
    }

    fs::rename(from, to).map_err(|e| AppError::Io(format!("重命名失败: {e}")))
}

fn path_to_forward_slash(path: &Path) -> String {
    path.to_string_lossy()
        .replace('\\', "/")
        .trim_matches('/')
        .to_string()
}

// ============================================================================
// Native Windows Removable Drive & Disk Space Queries
// ============================================================================

struct RemovableDriveInfo {
    letter: char,
    root_str: String,
    volume_label: String,
    file_system: String,
    total_bytes: u64,
    free_bytes: u64,
    read_only: bool,
}

#[cfg(windows)]
fn enumerate_removable_drives() -> Vec<RemovableDriveInfo> {
    use windows::core::PCWSTR;
    use windows::Win32::Storage::FileSystem::{
        GetDiskFreeSpaceExW, GetDriveTypeW, GetLogicalDriveStringsW, GetVolumeInformationW,
    };

    const DRIVE_REMOVABLE: u32 = 2;
    const FILE_READ_ONLY_VOLUME: u32 = 0x0008_0000;

    let mut out = Vec::new();
    let needed = unsafe { GetLogicalDriveStringsW(None) };
    if needed == 0 {
        return out;
    }

    let mut buf = vec![0u16; (needed as usize) + 2];
    let written = unsafe { GetLogicalDriveStringsW(Some(&mut buf)) };
    if written == 0 {
        return out;
    }

    let slice = &buf[..(written as usize).min(buf.len())];
    for chunk in slice.split(|&ch| ch == 0) {
        if chunk.is_empty() {
            continue;
        }
        let root_str = String::from_utf16_lossy(chunk);
        let Some(letter) = root_str.chars().next().filter(|c| c.is_ascii_alphabetic()) else {
            continue;
        };

        let wide_root: Vec<u16> = chunk.iter().copied().chain(std::iter::once(0)).collect();
        let drive_type = unsafe { GetDriveTypeW(PCWSTR(wide_root.as_ptr())) };
        if drive_type != DRIVE_REMOVABLE {
            continue;
        }

        let mut vol_name = vec![0u16; 260];
        let mut fs_name = vec![0u16; 64];
        let mut fs_flags: u32 = 0;
        let vol_ok = unsafe {
            GetVolumeInformationW(
                PCWSTR(wide_root.as_ptr()),
                Some(&mut vol_name),
                None,
                None,
                Some(&mut fs_flags),
                Some(&mut fs_name),
            )
            .is_ok()
        };

        // Unmounted card reader slots fail both GetVolumeInformationW and GetDiskFreeSpaceExW.
        let mut free_avail: u64 = 0;
        let mut total_bytes: u64 = 0;
        let space_ok = unsafe {
            GetDiskFreeSpaceExW(
                PCWSTR(wide_root.as_ptr()),
                Some(&mut free_avail),
                Some(&mut total_bytes),
                None,
            )
            .is_ok()
        };

        if !vol_ok && !space_ok {
            continue;
        }

        let volume_label = utf16_nul_to_string(&vol_name);
        let file_system = {
            let s = utf16_nul_to_string(&fs_name);
            if s.is_empty() {
                "FAT32/exFAT".to_string()
            } else {
                s
            }
        };

        out.push(RemovableDriveInfo {
            letter: letter.to_ascii_uppercase(),
            root_str,
            volume_label,
            file_system,
            total_bytes,
            free_bytes: free_avail,
            read_only: (fs_flags & FILE_READ_ONLY_VOLUME) != 0,
        });
    }

    out
}

#[cfg(not(windows))]
fn enumerate_removable_drives() -> Vec<RemovableDriveInfo> {
    Vec::new()
}

#[cfg(windows)]
pub fn query_path_disk_info(path: &Path) -> (u64, u64, String, bool) {
    use windows::core::PCWSTR;
    use windows::Win32::Storage::FileSystem::{GetDiskFreeSpaceExW, GetVolumeInformationW};

    const FILE_READ_ONLY_VOLUME: u32 = 0x0008_0000;

    let mut path_str = path.to_string_lossy().into_owned();
    if let Some(stripped) = path_str.strip_prefix(r"\\?\") {
        path_str = stripped.to_string();
    }
    let wide_path: Vec<u16> = path_str.encode_utf16().chain(std::iter::once(0)).collect();

    let mut free_avail: u64 = 0;
    let mut total_bytes: u64 = 0;
    let _ = unsafe {
        GetDiskFreeSpaceExW(
            PCWSTR(wide_path.as_ptr()),
            Some(&mut free_avail),
            Some(&mut total_bytes),
            None,
        )
    };

    let mut file_system = "NTFS".to_string();
    let mut read_only = false;

    if path_str.len() >= 2 && path_str.as_bytes()[1] == b':' {
        let drive_root = format!("{}\\", &path_str[..2]);
        let wide_root: Vec<u16> = drive_root
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let mut fs_name = vec![0u16; 64];
        let mut fs_flags: u32 = 0;
        if unsafe {
            GetVolumeInformationW(
                PCWSTR(wide_root.as_ptr()),
                None,
                None,
                None,
                Some(&mut fs_flags),
                Some(&mut fs_name),
            )
            .is_ok()
        } {
            let parsed_fs = utf16_nul_to_string(&fs_name);
            if !parsed_fs.is_empty() {
                file_system = parsed_fs;
            }
            read_only = (fs_flags & FILE_READ_ONLY_VOLUME) != 0;
        }
    }

    (total_bytes, free_avail, file_system, read_only)
}

#[cfg(not(windows))]
pub fn query_path_disk_info(_path: &Path) -> (u64, u64, String, bool) {
    (0, 0, "POSIX".to_string(), false)
}

#[cfg(windows)]
fn utf16_nul_to_string(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end]).trim().to_string()
}
