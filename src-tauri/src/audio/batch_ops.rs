//! Local Library Batch Operations, Dry-Run Folder Rename Preview/Execution,
//! and Duplicate Audiophile Edition Grouping (`v4.0 Batch Master`).
//!
//! Redline #0: Pure library metadata, filesystem, and SQLite batch governance —
//! zero EQ, zero DSP, zero playback signal coloration.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use walkdir::WalkDir;

use crate::audio::mpv::AudioService;
use crate::audio::sacd_iso::parse_sacd_track_uri;
use crate::audio::scanner::{
    is_junk_directory_name, is_junk_filename, is_protected_directory, LibraryService,
};
use crate::db::Database;
use crate::error::{AppError, AppResult};
use crate::models::{LocalAlbum, LocalTrack, UpdateLocalAlbumMetaRequest};
use crate::pipeline::batch_queue::{normalize_album_match_key, score_format_spec};
use crate::pipeline::extractor::{is_audio_file, render_folder_template, sanitize_windows_filename};
use crate::site::parser::decode_html_entities;

// ============================================================================
// IPC Data Structures
// ============================================================================

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BatchDeleteSummary {
    pub deleted_albums: u32,
    pub deleted_tracks: u32,
    pub files_deleted: u32,
    pub freed_bytes: u64,
    pub shared_cue_preserved: u32,
    pub deleted_album_ids: Vec<String>,
    pub deleted_track_ids: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BatchRenameRequest {
    pub album_ids: Vec<String>,
    #[serde(default)]
    pub override_artist: Option<String>,
    #[serde(default)]
    pub folder_template: Option<String>,
    #[serde(default)]
    pub rename_folders: bool,
    #[serde(default)]
    pub update_embedded_tags: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BatchRenamePreviewItem {
    pub album_id: String,
    pub current_title: String,
    pub current_artist: String,
    pub next_artist: String,
    pub current_folder: String,
    pub next_folder: String,
    pub will_rename_folder: bool,
    pub conflict: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BatchRenameResult {
    pub updated_albums: u32,
    pub renamed_folders: u32,
    pub updated_tags_count: u32,
    pub skipped_conflicts: u32,
    pub errors: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DuplicateEditionMember {
    pub album: LocalAlbum,
    pub quality_score: u32,
    pub total_bytes: u64,
    pub recommended_keep: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DuplicateEditionGroup {
    pub group_key: String,
    pub normalized_title: String,
    pub artist: String,
    pub editions: Vec<DuplicateEditionMember>,
}

// ============================================================================
// Batch Album & Track Deletion
// ============================================================================

/// Delete multiple local albums cleanly, optionally deleting their audio files on disk.
///
/// - Deduplicates `album_ids` while preserving caller order.
/// - Snapshots folder audio file byte sizes prior to deletion when `delete_files == true`,
///   counting only bytes of files actually removed from disk (never double-counting shared files).
/// - Delegates each album to `library.delete_album(&id, delete_files, Some(audio))`, skipping
///   stale `AppError::NotFound` entries without aborting the remaining batch.
pub fn batch_delete_albums(
    library: &LibraryService,
    audio: &AudioService,
    album_ids: &[String],
    delete_files: bool,
) -> AppResult<BatchDeleteSummary> {
    let unique_ids = deduplicate_ids(album_ids);
    if unique_ids.is_empty() {
        return Ok(BatchDeleteSummary::default());
    }

    let all_albums = library.list_albums(None, None)?;
    let album_map: HashMap<String, LocalAlbum> = all_albums
        .iter()
        .map(|a| (a.id.clone(), a.clone()))
        .collect();
    let all_folder_keys: HashMap<String, String> = all_albums
        .iter()
        .map(|a| (normalize_path_key(Path::new(&a.folder_path)), a.id.clone()))
        .collect();

    let mut summary = BatchDeleteSummary::default();
    let mut counted_freed_keys: HashSet<String> = HashSet::new();

    for album_id in unique_ids {
        let album_opt = album_map.get(&album_id);
        let tracks = library.get_album_tracks(&album_id).unwrap_or_default();
        let track_ids_for_album: Vec<String> = tracks.iter().map(|t| t.id.clone()).collect();
        let track_count_for_album: u32 = if !tracks.is_empty() {
            tracks.len() as u32
        } else {
            album_opt.map(|a| a.track_count).unwrap_or(0)
        };

        let pre_candidates = if delete_files {
            if let Some(album) = album_opt {
                snapshot_album_audio_candidates(
                    Path::new(&album.folder_path),
                    &album.id,
                    &tracks,
                    &all_folder_keys,
                )
            } else {
                Vec::new()
            }
        } else {
            Vec::new()
        };

        match library.delete_album(&album_id, delete_files, Some(audio)) {
            Ok(res) => {
                summary.deleted_albums = summary.deleted_albums.saturating_add(1);
                summary.deleted_tracks =
                    summary.deleted_tracks.saturating_add(track_count_for_album);
                summary.files_deleted = summary.files_deleted.saturating_add(res.files_deleted);
                if res.shared_cue_preserved {
                    summary.shared_cue_preserved = summary.shared_cue_preserved.saturating_add(1);
                }
                summary.deleted_album_ids.push(album_id);
                summary.deleted_track_ids.extend(track_ids_for_album);

                if delete_files {
                    for (path, norm_key, size_bytes) in pre_candidates {
                        if !path.exists() && counted_freed_keys.insert(norm_key) {
                            summary.freed_bytes = summary.freed_bytes.saturating_add(size_bytes);
                        }
                    }
                }
            }
            Err(AppError::NotFound(_)) => {
                continue;
            }
            Err(err) => {
                return Err(err);
            }
        }
    }

    Ok(summary)
}

/// Delete multiple local tracks cleanly, preserving shared monolithic `.cue` / `.iso` backing
/// images whenever sibling tracks still reference them.
///
/// - Deduplicates `track_ids` while preserving caller order.
/// - Counts freed file bytes strictly for standalone (non-shared) backing files that were
///   physically deleted from disk.
pub fn batch_delete_tracks(
    library: &LibraryService,
    audio: &AudioService,
    track_ids: &[String],
    delete_files: bool,
) -> AppResult<BatchDeleteSummary> {
    let unique_ids = deduplicate_ids(track_ids);
    if unique_ids.is_empty() {
        return Ok(BatchDeleteSummary::default());
    }

    let mut summary = BatchDeleteSummary::default();
    let mut counted_freed_keys: HashSet<String> = HashSet::new();
    let mut recorded_album_ids: HashSet<String> = HashSet::new();

    for track_id in unique_ids {
        let Some(track) = library.get_track(&track_id)? else {
            continue;
        };

        let track_path = PathBuf::from(&track.file_path);
        let track_file_key = normalize_path_key(&track_path);
        let physical_cue_path: Option<PathBuf> = track
            .cue_path
            .as_deref()
            .filter(|s| !s.trim().is_empty() && parse_sacd_track_uri(Some(s)).is_none())
            .map(PathBuf::from);

        let (file_shared_by_siblings, cue_shared_by_siblings, file_size, cue_size) =
            if delete_files {
                let siblings = library
                    .get_album_tracks(&track.album_id)
                    .unwrap_or_default();
                let file_shared = siblings.iter().any(|s| {
                    s.id != track.id
                        && normalize_path_key(Path::new(&s.file_path)) == track_file_key
                });
                let cue_shared = physical_cue_path.as_ref().is_some_and(|cp| {
                    let ck = normalize_path_key(cp);
                    siblings.iter().any(|s| {
                        s.id != track.id
                            && s.cue_path
                                .as_deref()
                                .filter(|raw| parse_sacd_track_uri(Some(raw)).is_none())
                                .is_some_and(|scp| normalize_path_key(Path::new(scp)) == ck)
                    })
                });

                let f_bytes = if !file_shared {
                    fs::metadata(&track_path).map(|m| m.len()).unwrap_or(0)
                } else {
                    0
                };
                let c_bytes = if !file_shared && !cue_shared {
                    physical_cue_path
                        .as_ref()
                        .and_then(|cp| fs::metadata(cp).ok().map(|m| m.len()))
                        .unwrap_or(0)
                } else {
                    0
                };
                (file_shared, cue_shared, f_bytes, c_bytes)
            } else {
                (false, false, 0, 0)
            };

        match library.delete_track(&track_id, delete_files, Some(audio)) {
            Ok(res) => {
                summary.deleted_tracks = summary.deleted_tracks.saturating_add(1);
                summary.deleted_track_ids.push(track_id);
                summary.files_deleted = summary.files_deleted.saturating_add(res.files_deleted);

                if res.shared_cue_preserved {
                    summary.shared_cue_preserved = summary.shared_cue_preserved.saturating_add(1);
                }

                if res.album_removed {
                    let removed_album_id = res
                        .deleted_album_id
                        .unwrap_or_else(|| track.album_id.clone());
                    if recorded_album_ids.insert(removed_album_id.clone()) {
                        summary.deleted_albums = summary.deleted_albums.saturating_add(1);
                        summary.deleted_album_ids.push(removed_album_id);
                    }
                }

                if delete_files && !file_shared_by_siblings && !res.shared_cue_preserved {
                    if !track_path.exists() && counted_freed_keys.insert(track_file_key) {
                        summary.freed_bytes = summary.freed_bytes.saturating_add(file_size);
                    }
                    if !cue_shared_by_siblings {
                        if let Some(cp) = physical_cue_path {
                            let ck = normalize_path_key(&cp);
                            if !cp.exists() && counted_freed_keys.insert(ck) {
                                summary.freed_bytes = summary.freed_bytes.saturating_add(cue_size);
                            }
                        }
                    }
                }
            }
            Err(AppError::NotFound(_)) => {
                continue;
            }
            Err(err) => {
                return Err(err);
            }
        }
    }

    Ok(summary)
}

// ============================================================================
// Batch Album Metadata & Template Folder Rename (Dry-Run Preview + Execute)
// ============================================================================

/// Compute a side-effect-free dry-run preview for batch artist normalization and
/// template-driven sibling folder renaming.
///
/// Detects collisions both against existing different folders on disk AND duplicate
/// target paths produced within the same batch (`conflict: Some(...)`).
pub fn preview_batch_album_rename(
    db: &Database,
    req: &BatchRenameRequest,
) -> AppResult<Vec<BatchRenamePreviewItem>> {
    let unique_ids = deduplicate_ids(&req.album_ids);
    if unique_ids.is_empty() {
        return Ok(Vec::new());
    }

    let settings = db.get_settings().unwrap_or_default();
    let effective_template = req
        .folder_template
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| {
            let configured = settings.folder_template.trim();
            if configured.is_empty() {
                "{artist} - {album}".to_string()
            } else {
                configured.to_string()
            }
        });

    let override_artist_clean = req
        .override_artist
        .as_deref()
        .map(|s| decode_html_entities(s.trim()).trim().to_string())
        .filter(|s| !s.is_empty());

    let all_album_folders = db.list_all_album_folders()?;
    let mut items: Vec<BatchRenamePreviewItem> = Vec::with_capacity(unique_ids.len());
    // Maps normalized target folder path -> first claiming album's display title.
    let mut claimed_targets: HashMap<String, String> = HashMap::with_capacity(unique_ids.len());

    for album_id in unique_ids {
        let Some(album) = db.get_local_album(&album_id)? else {
            continue;
        };

        let decoded_title = decode_html_entities(album.title.trim()).trim().to_string();
        let current_title = if decoded_title.is_empty() {
            album.title.trim().to_string()
        } else {
            decoded_title
        };
        let current_artist = album.artist.clone();
        let next_artist = override_artist_clean.clone().unwrap_or_else(|| {
            let decoded = decode_html_entities(album.artist.trim()).trim().to_string();
            if decoded.is_empty() {
                "Unknown Artist".to_string()
            } else {
                decoded
            }
        });

        let current_folder = album.folder_path.clone();

        if current_title.is_empty() {
            items.push(BatchRenamePreviewItem {
                album_id,
                current_title,
                current_artist,
                next_artist,
                current_folder: current_folder.clone(),
                next_folder: current_folder,
                will_rename_folder: false,
                conflict: Some("专辑名称为空，无法应用修改".to_string()),
            });
            continue;
        }

        if !req.rename_folders {
            let stay_key = normalize_path_key(Path::new(&current_folder));
            if !stay_key.is_empty() {
                claimed_targets
                    .entry(stay_key)
                    .or_insert_with(|| current_title.clone());
            }
            items.push(BatchRenamePreviewItem {
                album_id,
                current_title,
                current_artist,
                next_artist,
                current_folder: current_folder.clone(),
                next_folder: current_folder,
                will_rename_folder: false,
                conflict: None,
            });
            continue;
        }

        let old_folder = PathBuf::from(&album.folder_path);
        if !old_folder.is_dir() {
            items.push(BatchRenamePreviewItem {
                album_id,
                current_title,
                current_artist,
                next_artist,
                current_folder: current_folder.clone(),
                next_folder: current_folder,
                will_rename_folder: false,
                conflict: Some(format!("原专辑目录不存在: {}", old_folder.display())),
            });
            continue;
        }

        let other_folders: Vec<PathBuf> = all_album_folders
            .iter()
            .filter(|(id, _)| id != &album.id)
            .map(|(_, folder)| PathBuf::from(folder))
            .collect();

        if is_protected_directory(&old_folder, &settings, &other_folders) {
            let old_key = normalize_path_key(&old_folder);
            if !old_key.is_empty() {
                claimed_targets
                    .entry(old_key)
                    .or_insert_with(|| current_title.clone());
            }
            items.push(BatchRenamePreviewItem {
                album_id,
                current_title,
                current_artist,
                next_artist,
                current_folder: current_folder.clone(),
                next_folder: current_folder,
                will_rename_folder: false,
                conflict: Some(
                    "当前专辑位于曲库根目录或受保护目录，不允许直接重命名文件夹".to_string(),
                ),
            });
            continue;
        }

        let Some(parent) = old_folder.parent() else {
            items.push(BatchRenamePreviewItem {
                album_id,
                current_title,
                current_artist,
                next_artist,
                current_folder: current_folder.clone(),
                next_folder: current_folder,
                will_rename_folder: false,
                conflict: Some(format!("无法确定专辑父目录: {}", old_folder.display())),
            });
            continue;
        };

        let sibling_name = render_sibling_folder_name(
            &effective_template,
            &next_artist,
            &current_title,
            &album.format_badge,
        );
        let target_folder = parent.join(&sibling_name);
        let next_folder = target_folder.to_string_lossy().into_owned();

        let old_key = normalize_path_key(&old_folder);
        let target_key = normalize_path_key(&target_folder);
        let same_dir_ci = old_key == target_key;
        let exact_same = old_folder.as_os_str() == target_folder.as_os_str();
        let will_rename_folder = !exact_same;

        let conflict = if let Some(existing_owner) = claimed_targets.get(&target_key) {
            Some(format!(
                "与本批次中「{}」的目标目录路径重名冲突: {}",
                existing_owner,
                target_folder.display()
            ))
        } else if !same_dir_ci && target_folder.exists() {
            Some(format!(
                "目标文件夹已存在，拒绝覆盖: {}",
                target_folder.display()
            ))
        } else {
            if !target_key.is_empty() {
                claimed_targets.insert(target_key, current_title.clone());
            }
            None
        };

        items.push(BatchRenamePreviewItem {
            album_id,
            current_title,
            current_artist,
            next_artist,
            current_folder,
            next_folder,
            will_rename_folder,
            conflict,
        });
    }

    Ok(items)
}

/// Execute a batch album artist/folder rename operation based on `preview_batch_album_rename`,
/// automatically skipping conflicting items and applying each valid item via `library.update_album_meta`.
pub fn execute_batch_album_rename(
    library: &LibraryService,
    db: &Database,
    req: &BatchRenameRequest,
) -> AppResult<BatchRenameResult> {
    let previews = preview_batch_album_rename(db, req)?;
    let mut result = BatchRenameResult::default();

    for item in previews {
        if item.conflict.is_some() {
            result.skipped_conflicts = result.skipped_conflicts.saturating_add(1);
            continue;
        }

        let do_rename = req.rename_folders && item.will_rename_folder;
        let new_folder_name = if do_rename {
            Path::new(&item.next_folder)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
        } else {
            None
        };

        let meta_req = UpdateLocalAlbumMetaRequest {
            album_id: item.album_id.clone(),
            title: item.current_title.clone(),
            artist: item.next_artist.clone(),
            rename_folder: do_rename,
            new_folder_name,
            update_embedded_tags: req.update_embedded_tags,
            ..Default::default()
        };

        match library.update_album_meta(meta_req) {
            Ok(updated) => {
                result.updated_albums = result.updated_albums.saturating_add(1);
                if do_rename {
                    result.renamed_folders = result.renamed_folders.saturating_add(1);
                }
                if req.update_embedded_tags {
                    let tagged_files = count_taggable_album_files(db, &updated.id);
                    result.updated_tags_count =
                        result.updated_tags_count.saturating_add(tagged_files);
                }
            }
            Err(err) => {
                result
                    .errors
                    .push(format!("{}: {}", item.current_title, err));
            }
        }
    }

    Ok(result)
}

// ============================================================================
// Duplicate Audiophile Edition Scanner
// ============================================================================

/// Scan the local library for duplicate pressings / multi-resolution editions of the same album.
///
/// - Groups `db.list_local_albums(None, None, false)?` by
///   `(normalize_album_match_key(&a.artist), normalize_album_match_key(&a.title))`,
///   skipping albums with empty normalized titles.
/// - Retains groups with `>= 2` albums.
/// - Computes each member's `quality_score` via `score_format_spec` and audio folder byte size.
/// - Sorts each group's `editions` descending by `(quality_score, total_bytes, added_at)` and
///   marks index `0` with `recommended_keep = true`.
pub fn scan_duplicate_album_groups(db: &Database) -> AppResult<Vec<DuplicateEditionGroup>> {
    let albums = db.list_local_albums(None, None, false)?;
    if albums.len() < 2 {
        return Ok(Vec::new());
    }

    let all_folder_keys: HashMap<String, String> = albums
        .iter()
        .map(|a| (normalize_path_key(Path::new(&a.folder_path)), a.id.clone()))
        .collect();

    let mut grouped: BTreeMap<(String, String), Vec<LocalAlbum>> = BTreeMap::new();
    for album in albums {
        let norm_title = normalize_album_match_key(&album.title);
        if norm_title.is_empty() {
            continue;
        }
        let norm_artist = normalize_album_match_key(&album.artist);
        grouped
            .entry((norm_artist, norm_title))
            .or_default()
            .push(album);
    }

    let mut groups: Vec<DuplicateEditionGroup> = Vec::new();
    for ((norm_artist, norm_title), group_albums) in grouped {
        if group_albums.len() < 2 {
            continue;
        }

        let mut editions: Vec<DuplicateEditionMember> = group_albums
            .into_iter()
            .map(|album| {
                let quality_score =
                    score_format_spec(&album.format_badge, album.sample_rate, album.bit_depth);
                let total_bytes = measure_duplicate_member_bytes(db, &album, &all_folder_keys);
                DuplicateEditionMember {
                    album,
                    quality_score,
                    total_bytes,
                    recommended_keep: false,
                }
            })
            .collect();

        editions.sort_by(|a, b| {
            b.quality_score
                .cmp(&a.quality_score)
                .then_with(|| b.total_bytes.cmp(&a.total_bytes))
                .then_with(|| b.album.added_at.cmp(&a.album.added_at))
                .then_with(|| a.album.id.cmp(&b.album.id))
        });

        if let Some(best) = editions.first_mut() {
            best.recommended_keep = true;
        }

        let display_artist = editions
            .first()
            .map(|m| m.album.artist.clone())
            .unwrap_or_else(|| norm_artist.clone());
        let group_key = format!("{norm_artist}::{norm_title}");

        groups.push(DuplicateEditionGroup {
            group_key,
            normalized_title: norm_title,
            artist: display_artist,
            editions,
        });
    }

    // Order duplicate groups deterministically by recoverable non-recommended disk bytes descending.
    groups.sort_by(|a, b| {
        let rec_a: u64 = a
            .editions
            .iter()
            .filter(|e| !e.recommended_keep)
            .map(|e| e.total_bytes)
            .sum();
        let rec_b: u64 = b
            .editions
            .iter()
            .filter(|e| !e.recommended_keep)
            .map(|e| e.total_bytes)
            .sum();
        rec_b
            .cmp(&rec_a)
            .then_with(|| b.editions.len().cmp(&a.editions.len()))
            .then_with(|| a.group_key.cmp(&b.group_key))
    });

    Ok(groups)
}

// ============================================================================
// Internal Pure Helpers
// ============================================================================

fn deduplicate_ids(ids: &[String]) -> Vec<String> {
    let mut seen = HashSet::with_capacity(ids.len());
    ids.iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .filter_map(|s| {
            let owned = s.to_string();
            seen.insert(owned.clone()).then_some(owned)
        })
        .collect()
}

fn resolve_best_canonical(path: &Path) -> PathBuf {
    if let Ok(canon) = fs::canonicalize(path) {
        return canon;
    }
    if let (Some(parent), Some(name)) = (path.parent(), path.file_name()) {
        if !parent.as_os_str().is_empty() {
            return resolve_best_canonical(parent).join(name);
        }
    }
    path.to_path_buf()
}

fn normalize_path_key(path: &Path) -> String {
    if path.as_os_str().is_empty() {
        return String::new();
    }
    let resolved = resolve_best_canonical(path);
    let s = resolved.to_string_lossy();
    let stripped = s.strip_prefix(r"\\?\").unwrap_or(&s);
    let mut normalized = stripped.replace('\\', "/");
    if normalized.len() > 1 && !(normalized.len() == 3 && normalized.ends_with(":/")) {
        while normalized.ends_with('/') && normalized.len() > 1 {
            normalized.pop();
        }
    }
    if cfg!(target_os = "windows") {
        normalized.to_ascii_lowercase()
    } else {
        normalized
    }
}

/// Render `template` into a single Windows-safe sibling directory name matching
/// `LibraryService::update_album_meta`'s exact sanitization semantics.
fn render_sibling_folder_name(
    template: &str,
    artist: &str,
    album_title: &str,
    format_badge: &str,
) -> String {
    let rendered_path = render_folder_template(template, artist, album_title, format_badge);
    let joined = rendered_path
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join(" - ");
    let decoded = decode_html_entities(&joined);
    sanitize_windows_filename(&decoded)
}

/// Snapshot `(path, norm_key, size_bytes)` for all audio/CUE/ISO files associated with `album_id`
/// (both inside `album_dir`, excluding nested folders owned by other indexed albums, and directly
/// referenced by `tracks`) before deletion runs.
fn snapshot_album_audio_candidates(
    album_dir: &Path,
    album_id: &str,
    tracks: &[LocalTrack],
    all_folder_keys: &HashMap<String, String>,
) -> Vec<(PathBuf, String, u64)> {
    let mut seen_keys = HashSet::new();
    let mut candidates = Vec::new();

    let mut record_file = |p: PathBuf, known_len: Option<u64>| {
        let len = match known_len {
            Some(l) => l,
            None => match fs::metadata(&p) {
                Ok(m) if m.is_file() => m.len(),
                _ => return,
            },
        };
        if len == 0 {
            return;
        }
        let key = normalize_path_key(&p);
        if key.is_empty() || !seen_keys.insert(key.clone()) {
            return;
        }
        candidates.push((p, key, len));
    };

    for track in tracks {
        if !track.file_path.trim().is_empty() {
            record_file(PathBuf::from(&track.file_path), None);
        }
        if let Some(cue) = track
            .cue_path
            .as_deref()
            .filter(|s| !s.trim().is_empty() && parse_sacd_track_uri(Some(s)).is_none())
        {
            record_file(PathBuf::from(cue), None);
        }
    }

    if album_dir.is_dir() {
        for entry in WalkDir::new(album_dir)
            .follow_links(false)
            .into_iter()
            .filter_entry(|e| {
                if e.depth() == 0 {
                    return true;
                }
                let ft = e.file_type();
                if let Some(name) = e.file_name().to_str() {
                    if ft.is_dir() && is_junk_directory_name(name) {
                        return false;
                    }
                    if ft.is_file() && is_junk_filename(name) {
                        return false;
                    }
                }
                if ft.is_dir() {
                    let sub_key = normalize_path_key(e.path());
                    if let Some(owner_id) = all_folder_keys.get(&sub_key) {
                        if owner_id != album_id {
                            return false;
                        }
                    }
                }
                true
            })
            .flatten()
        {
            if entry.file_type().is_file() && is_audio_file(entry.path()) {
                let known_len = entry.metadata().ok().map(|m| m.len());
                record_file(entry.into_path(), known_len);
            }
        }
    }

    candidates
}

fn measure_duplicate_member_bytes(
    db: &Database,
    album: &LocalAlbum,
    all_folder_keys: &HashMap<String, String>,
) -> u64 {
    let album_dir = Path::new(&album.folder_path);
    let mut seen_keys = HashSet::new();
    let mut total: u64 = 0;

    if album_dir.is_dir() {
        for entry in WalkDir::new(album_dir)
            .max_depth(4)
            .follow_links(false)
            .into_iter()
            .filter_entry(|e| {
                if e.depth() == 0 {
                    return true;
                }
                let ft = e.file_type();
                if let Some(name) = e.file_name().to_str() {
                    if ft.is_dir() && is_junk_directory_name(name) {
                        return false;
                    }
                    if ft.is_file() && is_junk_filename(name) {
                        return false;
                    }
                }
                if ft.is_dir() {
                    let sub_key = normalize_path_key(e.path());
                    if let Some(owner_id) = all_folder_keys.get(&sub_key) {
                        if owner_id != &album.id {
                            return false;
                        }
                    }
                }
                true
            })
            .flatten()
        {
            if entry.file_type().is_file() && is_audio_file(entry.path()) {
                let key = normalize_path_key(entry.path());
                if !key.is_empty() && seen_keys.insert(key) {
                    let len = entry.metadata().map(|m| m.len()).unwrap_or(0);
                    total = total.saturating_add(len);
                }
            }
        }
    }

    if total == 0 {
        if let Ok(tracks) = db.get_album_tracks(&album.id) {
            for track in tracks {
                let p = Path::new(&track.file_path);
                if let Ok(meta) = fs::metadata(p) {
                    if meta.is_file() {
                        let key = normalize_path_key(p);
                        if !key.is_empty() && seen_keys.insert(key) {
                            total = total.saturating_add(meta.len());
                        }
                    }
                }
            }
        }
    }

    total
}

fn count_taggable_album_files(db: &Database, album_id: &str) -> u32 {
    let Ok(tracks) = db.get_album_tracks(album_id) else {
        return 0;
    };
    let mut seen = HashSet::new();
    let mut count: u32 = 0;
    for track in tracks {
        let p = Path::new(&track.file_path);
        if p.extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("iso"))
        {
            continue;
        }
        if !p.is_file() {
            continue;
        }
        let key = normalize_path_key(p);
        if !key.is_empty() && seen.insert(key) {
            count = count.saturating_add(1);
        }
    }
    count
}

// ============================================================================
// Unit Tests
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::File;
    use std::io::Write;
    use tempfile::TempDir;

    fn write_test_pcm_wav(path: &Path, sample_rate: u32, bits_per_sample: u16, frames: u32) -> u64 {
        let channels: u16 = 2;
        let bytes_per_sample = (bits_per_sample / 8) as u32;
        let block_align = channels * (bits_per_sample / 8);
        let byte_rate = sample_rate * (channels as u32) * bytes_per_sample;
        let data_size = frames * (channels as u32) * bytes_per_sample;
        let riff_size = 36 + data_size;

        let mut f = File::create(path).expect("create test wav");
        f.write_all(b"RIFF").unwrap();
        f.write_all(&riff_size.to_le_bytes()).unwrap();
        f.write_all(b"WAVE").unwrap();
        f.write_all(b"fmt ").unwrap();
        f.write_all(&16u32.to_le_bytes()).unwrap();
        f.write_all(&1u16.to_le_bytes()).unwrap();
        f.write_all(&channels.to_le_bytes()).unwrap();
        f.write_all(&sample_rate.to_le_bytes()).unwrap();
        f.write_all(&byte_rate.to_le_bytes()).unwrap();
        f.write_all(&block_align.to_le_bytes()).unwrap();
        f.write_all(&bits_per_sample.to_le_bytes()).unwrap();
        f.write_all(b"data").unwrap();
        f.write_all(&data_size.to_le_bytes()).unwrap();
        f.write_all(&vec![0u8; data_size as usize]).unwrap();

        (44 + data_size) as u64
    }

    #[test]
    fn batch_delete_albums_deduplicates_measures_bytes_and_skips_missing() {
        let tmp = TempDir::new().unwrap();
        let db = Database::new_in_memory().unwrap();
        let lib = LibraryService::with_covers_dir(db.clone(), tmp.path().join("covers"));
        let audio = AudioService::new(db.clone());

        let root = tmp.path().join("library_root");
        let dir1 = root.join("Miles Davis - Kind of Blue");
        let dir2 = root.join("Bill Evans - Waltz for Debby");
        fs::create_dir_all(&dir1).unwrap();
        fs::create_dir_all(&dir2).unwrap();

        let bytes1 = write_test_pcm_wav(&dir1.join("01 - So What.wav"), 96_000, 24, 960);
        let bytes2 = write_test_pcm_wav(&dir2.join("01 - My Foolish Heart.wav"), 44_100, 16, 441);

        let a1 = lib.scan_album_folder(&dir1).unwrap().remove(0);
        let a2 = lib.scan_album_folder(&dir2).unwrap().remove(0);

        let ids = vec![
            a1.id.clone(),
            "missing-album-id".to_string(),
            a1.id.clone(),
            a2.id.clone(),
        ];

        let summary = batch_delete_albums(&lib, &audio, &ids, true).unwrap();
        assert_eq!(summary.deleted_albums, 2);
        assert_eq!(summary.deleted_tracks, 2);
        assert_eq!(summary.freed_bytes, bytes1 + bytes2);
        assert_eq!(summary.deleted_album_ids, vec![a1.id, a2.id]);
        assert_eq!(summary.deleted_track_ids.len(), 2);
        assert!(!dir1.exists());
        assert!(!dir2.exists());
    }

    #[test]
    fn batch_delete_tracks_preserves_shared_cue_and_counts_only_standalone_bytes() {
        let tmp = TempDir::new().unwrap();
        let db = Database::new_in_memory().unwrap();
        let lib = LibraryService::with_covers_dir(db.clone(), tmp.path().join("covers"));
        let audio = AudioService::new(db.clone());

        let root = tmp.path().join("library_root");
        let cue_dir = root.join("Keith Jarrett - The Koln Concert");
        fs::create_dir_all(&cue_dir).unwrap();
        let cue_wav = cue_dir.join("CDImage.wav");
        write_test_pcm_wav(&cue_wav, 44_100, 16, 44_100 * 4);
        let cue_file = cue_dir.join("CDImage.cue");
        fs::write(
            &cue_file,
            "PERFORMER \"Keith Jarrett\"\nTITLE \"The Koln Concert\"\nFILE \"CDImage.wav\" WAVE\n  TRACK 01 AUDIO\n    TITLE \"Part I\"\n    INDEX 01 00:00:00\n  TRACK 02 AUDIO\n    TITLE \"Part IIa\"\n    INDEX 01 00:02:00\n",
        )
        .unwrap();

        let standalone_dir = root.join("John Coltrane - Blue Train");
        fs::create_dir_all(&standalone_dir).unwrap();
        let s1_path = standalone_dir.join("01 - Blue Train.wav");
        let s2_path = standalone_dir.join("02 - Moment's Notice.wav");
        let s1_bytes = write_test_pcm_wav(&s1_path, 96_000, 24, 960);
        write_test_pcm_wav(&s2_path, 96_000, 24, 960);

        let cue_album = lib.scan_album_folder(&cue_dir).unwrap().remove(0);
        let standalone_album = lib.scan_album_folder(&standalone_dir).unwrap().remove(0);

        let cue_tracks = lib.get_album_tracks(&cue_album.id).unwrap();
        assert_eq!(cue_tracks.len(), 2);
        let standalone_tracks = lib.get_album_tracks(&standalone_album.id).unwrap();
        assert_eq!(standalone_tracks.len(), 2);

        let req_ids = vec![
            cue_tracks[0].id.clone(),
            cue_tracks[0].id.clone(),
            standalone_tracks[0].id.clone(),
            "nonexistent-track".to_string(),
        ];

        let summary = batch_delete_tracks(&lib, &audio, &req_ids, true).unwrap();
        assert_eq!(summary.deleted_tracks, 2);
        assert_eq!(summary.deleted_albums, 0);
        assert_eq!(summary.shared_cue_preserved, 1);
        assert_eq!(summary.freed_bytes, s1_bytes);
        assert!(cue_wav.exists(), "shared CUE image must be preserved");
        assert!(cue_file.exists(), "shared CUE sheet must be preserved");
        assert!(!s1_path.exists(), "standalone track 1 must be deleted");
        assert!(s2_path.exists(), "standalone track 2 must remain");
    }

    #[test]
    fn preview_and_execute_batch_rename_detects_disk_and_intra_batch_collisions() {
        let tmp = TempDir::new().unwrap();
        let db = Database::new_in_memory().unwrap();
        let lib = LibraryService::with_covers_dir(db.clone(), tmp.path().join("covers"));

        let root = tmp.path().join("library_root");
        let dir_a1 = root.join("Raw1 - Kind of Blue");
        let dir_a2 = root.join("Raw2 - Kind of Blue");
        let dir_a3 = root.join("Orig - Waltz for Debby");
        let dir_a4 = root.join("Orig - Blue Train");
        let preexisting_collision = root.join("Miles Davis - Waltz for Debby");
        for d in [&dir_a1, &dir_a2, &dir_a3, &dir_a4, &preexisting_collision] {
            fs::create_dir_all(d).unwrap();
        }

        write_test_pcm_wav(&dir_a1.join("01.wav"), 44_100, 16, 441);
        write_test_pcm_wav(&dir_a2.join("01.wav"), 96_000, 24, 960);
        write_test_pcm_wav(&dir_a3.join("01.wav"), 44_100, 16, 441);
        write_test_pcm_wav(&dir_a4.join("01.wav"), 96_000, 24, 960);

        let a1 = lib.scan_album_folder(&dir_a1).unwrap().remove(0);
        let a2 = lib.scan_album_folder(&dir_a2).unwrap().remove(0);
        let a3 = lib.scan_album_folder(&dir_a3).unwrap().remove(0);
        let a4 = lib.scan_album_folder(&dir_a4).unwrap().remove(0);

        let req = BatchRenameRequest {
            album_ids: vec![a1.id.clone(), a2.id.clone(), a3.id.clone(), a4.id.clone()],
            override_artist: Some("  Miles Davis  ".to_string()),
            folder_template: Some("{artist} - {album}".to_string()),
            rename_folders: true,
            update_embedded_tags: false,
        };

        let preview = preview_batch_album_rename(&db, &req).unwrap();
        assert_eq!(preview.len(), 4);
        assert!(preview[0].conflict.is_none());
        assert!(preview[0].will_rename_folder);
        assert!(
            preview[1].conflict.is_some(),
            "duplicate target path in batch must report conflict"
        );
        assert!(
            preview[2].conflict.is_some(),
            "existing folder on disk must report conflict"
        );
        assert!(preview[3].conflict.is_none());
        assert!(preview[3].will_rename_folder);

        let exec = execute_batch_album_rename(&lib, &db, &req).unwrap();
        assert_eq!(exec.updated_albums, 2);
        assert_eq!(exec.renamed_folders, 2);
        assert_eq!(exec.skipped_conflicts, 2);
        assert!(exec.errors.is_empty());

        assert!(root.join("Miles Davis - Kind of Blue").is_dir());
        assert!(dir_a2.is_dir(), "conflicting second album untouched");
        assert!(dir_a3.is_dir(), "disk-colliding third album untouched");
        assert!(root.join("Miles Davis - Blue Train").is_dir());
    }

    #[test]
    fn scan_duplicate_album_groups_scores_sorts_and_marks_recommended_keep() {
        let tmp = TempDir::new().unwrap();
        let db = Database::new_in_memory().unwrap();

        let root = tmp.path().join("dups");
        let cd_dir = root.join("kob_cd");
        let hires_dir = root.join("kob_24_192");
        let sacd_dir = root.join("kob_dsd64");
        let unique_dir = root.join("unique_album");
        for d in [&cd_dir, &hires_dir, &sacd_dir, &unique_dir] {
            fs::create_dir_all(d).unwrap();
        }

        let cd_bytes = write_test_pcm_wav(&cd_dir.join("01.wav"), 44_100, 16, 400);
        let hires_bytes = write_test_pcm_wav(&hires_dir.join("01.wav"), 192_000, 24, 800);
        fs::write(sacd_dir.join("01.dsf"), vec![0x69u8; 12_000]).unwrap();
        write_test_pcm_wav(&unique_dir.join("01.wav"), 44_100, 16, 400);

        let mk_album = |id: &str,
                        title: &str,
                        artist: &str,
                        badge: &str,
                        sr: u32,
                        bd: u16,
                        dir: &Path,
                        added_at: i64| LocalAlbum {
            id: id.to_string(),
            title: title.to_string(),
            artist: artist.to_string(),
            format_badge: badge.to_string(),
            sample_rate: sr,
            bit_depth: bd,
            cover_path: None,
            cover_updated_at: 0,
            folder_path: dir.to_string_lossy().into_owned(),
            track_count: 1,
            total_duration_secs: 10.0,
            is_favorite: false,
            added_at,
            ..Default::default()
        };

        db.upsert_local_album(&mk_album(
            "kob-cd",
            "Kind of Blue [FLAC 16bit/44.1kHz]",
            "Miles Davis",
            "FLAC 16bit/44.1kHz",
            44_100,
            16,
            &cd_dir,
            100,
        ))
        .unwrap();
        db.upsert_local_album(&mk_album(
            "kob-hires",
            "Kind of Blue (24-192 Remaster)",
            "Miles Davis",
            "FLAC 24bit/192kHz",
            192_000,
            24,
            &hires_dir,
            200,
        ))
        .unwrap();
        db.upsert_local_album(&mk_album(
            "kob-dsd",
            "Kind of Blue [SACD DSD64]",
            "Miles Davis",
            "DSD64",
            2_822_400,
            1,
            &sacd_dir,
            150,
        ))
        .unwrap();
        db.upsert_local_album(&mk_album(
            "unique-1",
            "Waltz for Debby",
            "Bill Evans",
            "FLAC 24bit/96kHz",
            96_000,
            24,
            &unique_dir,
            300,
        ))
        .unwrap();
        db.upsert_local_album(&mk_album(
            "empty-norm",
            "[FLAC]",
            "Miles Davis",
            "FLAC",
            44_100,
            16,
            &tmp.path().join("empty_norm_dir"),
            400,
        ))
        .unwrap();

        let groups = scan_duplicate_album_groups(&db).unwrap();
        assert_eq!(groups.len(), 1);
        let grp = &groups[0];
        assert_eq!(grp.normalized_title, "kind of blue");
        assert_eq!(grp.artist, "Miles Davis");
        assert_eq!(grp.editions.len(), 3);

        assert_eq!(grp.editions[0].album.id, "kob-dsd");
        assert_eq!(grp.editions[0].quality_score, 800);
        assert_eq!(grp.editions[0].total_bytes, 12_000);
        assert!(grp.editions[0].recommended_keep);

        assert_eq!(grp.editions[1].album.id, "kob-hires");
        assert_eq!(grp.editions[1].quality_score, 720);
        assert_eq!(grp.editions[1].total_bytes, hires_bytes);
        assert!(!grp.editions[1].recommended_keep);

        assert_eq!(grp.editions[2].album.id, "kob-cd");
        assert_eq!(grp.editions[2].quality_score, 400);
        assert_eq!(grp.editions[2].total_bytes, cd_bytes);
        assert!(!grp.editions[2].recommended_keep);
    }
}
