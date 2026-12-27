//! Batch Portable Hi-Res DAP orchestration (Local -> DAP album sync, DAP -> Local item import,
//! and DAP multi-album unified artist tagging) with cooperative inter-item cancellation.
//!
//! Redline #1 guarantee (WPD/MTP `IStream` 100% READ-TO-EOF):
//! - Never interrupts or truncates an in-flight WPD `GetStream` / `IStream` transfer or commit.
//! - `DapBatchCancelToken::is_cancelled()` is checked strictly **between complete albums/items**,
//!   after the previous item's stream has 100% finished draining/committing and closed cleanly.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use tracing::warn;

use crate::db::Database;
use crate::error::{AppError, AppResult};
use crate::models::{
    DapAlbum, DapLibrarySnapshot, DapSyncRequest, DapTransport, DapUpdateAlbumRequest, LocalAlbum,
};

use super::DapService;

pub const DAP_BATCH_PROGRESS_EVENT: &str = "dap:batch-progress";

const OP_SYNC_TO_DAP: &str = "syncToDap";
const OP_IMPORT_TO_LOCAL: &str = "importToLocal";
const OP_BATCH_TAG: &str = "batchTag";

/// Thread-safe cooperative cancellation token for batch DAP operations.
///
/// Callers (`lib.rs`) reset the token before spawning a new user-initiated batch task;
/// batch functions intentionally do not reset the token internally so pre-cancelled tokens
/// behave deterministically in tests and race-before-start cancellations are honored.
#[derive(Debug, Clone, Default)]
pub struct DapBatchCancelToken {
    cancelled: Arc<AtomicBool>,
}

impl DapBatchCancelToken {
    pub fn new() -> Self {
        Self {
            cancelled: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn reset(&self) {
        self.cancelled.store(false, Ordering::SeqCst);
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }

    pub(crate) fn flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.cancelled)
    }
}

/// Real-time progress payload emitted on `DAP_BATCH_PROGRESS_EVENT` (`"dap:batch-progress"`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DapBatchProgressEvent {
    pub running: bool,
    pub operation: String,
    pub items_done: u32,
    pub items_total: u32,
    pub bytes_done: u64,
    pub bytes_total: u64,
    pub current_item: String,
    pub progress: f64,
    pub cancelled: bool,
    pub message: String,
}

/// Final summary returned when a batch DAP operation finishes or stops cleanly between items.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DapBatchResult {
    pub operation: String,
    pub succeeded_count: u32,
    pub skipped_count: u32,
    pub failed_count: u32,
    pub bytes_transferred: u64,
    pub cancelled: bool,
    pub message: String,
    pub snapshot: Option<DapLibrarySnapshot>,
}

/// Request payload for applying a unified artist tag across multiple DAP albums.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DapBatchTagRequest {
    pub device_id: String,
    pub album_ids: Vec<String>,
    #[serde(default)]
    pub artist: Option<String>,
    #[serde(default)]
    pub update_embedded_tags: bool,
}

/// Batch sync multiple local SQLite albums to the connected DAP device, checking cancellation
/// strictly between complete album transfers and aborting immediately on `DiskSpaceInsufficient`.
#[allow(clippy::too_many_arguments)]
pub fn batch_sync_albums_to_dap<F>(
    dap: &DapService,
    db: &Database,
    album_ids: &[String],
    device_id: Option<&str>,
    storage_id: Option<&str>,
    target_root_dir: Option<&str>,
    overwrite_existing: bool,
    cancel: &DapBatchCancelToken,
    on_progress: F,
) -> AppResult<DapBatchResult>
where
    F: Fn(DapBatchProgressEvent),
{
    let deduped_ids = deduplicate_non_empty_ids(album_ids);
    if deduped_ids.is_empty() {
        return Err(AppError::InvalidInput(
            "未选择任何要同步到播放器的本地专辑".to_string(),
        ));
    }

    let mut album_plan: Vec<(String, String, u64)> = Vec::with_capacity(deduped_ids.len());
    let mut bytes_total: u64 = 0;

    for id in deduped_ids {
        match db.get_local_album(&id)? {
            Some(album) => {
                let title = format_local_album_label(&album);
                let est_bytes = estimate_local_album_sync_bytes(db, &album);
                bytes_total = bytes_total.saturating_add(est_bytes);
                album_plan.push((id, title, est_bytes));
            }
            None => {
                album_plan.push((id.clone(), id, 0));
            }
        }
    }

    let items_total = album_plan.len() as u32;
    let device_id_owned = device_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let storage_id_owned = storage_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let target_root_owned = target_root_dir
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    if !cancel.is_cancelled() {
        let first_label = album_plan
            .first()
            .map(|(_, label, _)| label.clone())
            .unwrap_or_default();
        on_progress(DapBatchProgressEvent {
            running: true,
            operation: OP_SYNC_TO_DAP.to_string(),
            items_done: 0,
            items_total,
            bytes_done: 0,
            bytes_total,
            current_item: first_label.clone(),
            progress: 0.0,
            cancelled: false,
            message: format!("准备批量同步 {items_total} 张专辑至播放器..."),
        });
    }

    let mut succeeded_count: u32 = 0;
    let mut skipped_count: u32 = 0;
    let mut failed_count: u32 = 0;
    let mut items_done: u32 = 0;
    let mut bytes_transferred: u64 = 0;
    let mut was_cancelled = false;
    let mut last_snapshot: Option<DapLibrarySnapshot> = None;

    for (idx, (album_id, display_title, _est_bytes)) in album_plan.iter().enumerate() {
        // Redline #1: Check cancellation strictly BEFORE starting the next album transfer.
        if cancel.is_cancelled() {
            was_cancelled = true;
            break;
        }

        let sync_req = DapSyncRequest {
            device_id: device_id_owned.clone(),
            storage_id: storage_id_owned.clone(),
            target_root_dir: target_root_owned.clone(),
            local_album_id: Some(album_id.clone()),
            local_track_ids: None,
            download_task_id: None,
            local_paths: None,
            dest_subfolder_name: None,
            overwrite_existing,
        };

        match dap.sync_to_player_with_cancel(sync_req, Some(cancel.flag())) {
            Ok(sync_res) => {
                bytes_transferred = bytes_transferred.saturating_add(sync_res.bytes_transferred);
                if sync_res.files_copied > 0 {
                    succeeded_count = succeeded_count.saturating_add(1);
                } else {
                    skipped_count = skipped_count.saturating_add(1);
                }
                last_snapshot = Some(sync_res.snapshot);
            }
            Err(AppError::Cancelled) => {
                was_cancelled = true;
                break;
            }
            Err(err) => {
                if is_fatal_batch_error(&err) {
                    let effective_total = bytes_total.max(bytes_transferred);
                    on_progress(DapBatchProgressEvent {
                        running: false,
                        operation: OP_SYNC_TO_DAP.to_string(),
                        items_done,
                        items_total,
                        bytes_done: bytes_transferred,
                        bytes_total: effective_total,
                        current_item: display_title.clone(),
                        progress: calc_progress_pct(items_done, items_total),
                        cancelled: false,
                        message: format!("批量同步中止: {err}"),
                    });
                    return Err(err);
                }
                warn!("Batch DAP sync failed for album '{}': {}", display_title, err);
                failed_count = failed_count.saturating_add(1);
            }
        }

        items_done = (idx + 1) as u32;
        let effective_total = bytes_total.max(bytes_transferred);
        let pct = calc_progress_pct(items_done, items_total);
        on_progress(DapBatchProgressEvent {
            running: true,
            operation: OP_SYNC_TO_DAP.to_string(),
            items_done,
            items_total,
            bytes_done: bytes_transferred,
            bytes_total: effective_total,
            current_item: display_title.clone(),
            progress: pct,
            cancelled: false,
            message: format!(
                "已完成专辑同步 ({items_done}/{items_total}): {display_title}"
            ),
        });
    }

    if last_snapshot.is_none() {
        last_snapshot = dap.get_snapshot().ok();
    }

    let final_total_bytes = bytes_total.max(bytes_transferred);
    let final_pct = if was_cancelled {
        calc_progress_pct(items_done, items_total)
    } else {
        100.0
    };
    let final_message = build_sync_summary_message(
        succeeded_count,
        skipped_count,
        failed_count,
        was_cancelled,
    );

    on_progress(DapBatchProgressEvent {
        running: false,
        operation: OP_SYNC_TO_DAP.to_string(),
        items_done,
        items_total,
        bytes_done: bytes_transferred,
        bytes_total: final_total_bytes,
        current_item: String::new(),
        progress: final_pct,
        cancelled: was_cancelled,
        message: final_message.clone(),
    });

    Ok(DapBatchResult {
        operation: OP_SYNC_TO_DAP.to_string(),
        succeeded_count,
        skipped_count,
        failed_count,
        bytes_transferred,
        cancelled: was_cancelled,
        message: final_message,
        snapshot: last_snapshot,
    })
}

/// Batch import selected DAP albums, tracks, or folder entries into a local directory `dest_dir`
/// in per-item steps, checking cancellation strictly between items after each item's stream
/// has 100% drained to EOF.
pub fn batch_import_dap_items_to_local<F>(
    dap: &DapService,
    device_id: &str,
    object_ids: &[String],
    dest_dir: &Path,
    cancel: &DapBatchCancelToken,
    on_progress: F,
) -> AppResult<DapBatchResult>
where
    F: Fn(DapBatchProgressEvent),
{
    let deduped_ids = deduplicate_non_empty_ids(object_ids);
    if deduped_ids.is_empty() {
        return Err(AppError::InvalidInput(
            "未选择任何要导入到本地曲库的项目".to_string(),
        ));
    }

    let base_dest_dir = if dest_dir.as_os_str().is_empty()
        || dest_dir.to_string_lossy().trim().is_empty()
    {
        let settings = dap.inner.db.get_settings().unwrap_or_default();
        PathBuf::from(settings.default_download_dir.trim())
    } else {
        dest_dir.to_path_buf()
    };
    fs::create_dir_all(&base_dest_dir)?;

    let snapshot_opt = dap.get_snapshot().ok();
    let trimmed_dev = device_id.trim();

    let mut item_plan: Vec<(String, String, u64)> = Vec::with_capacity(deduped_ids.len());
    let mut bytes_total: u64 = 0;

    for oid in deduped_ids {
        let (label, est_bytes) = resolve_dap_object_label_and_size(
            snapshot_opt.as_ref(),
            trimmed_dev,
            &oid,
        );
        bytes_total = bytes_total.saturating_add(est_bytes);
        item_plan.push((oid, label, est_bytes));
    }

    let items_total = item_plan.len() as u32;

    if !cancel.is_cancelled() {
        let first_label = item_plan
            .first()
            .map(|(_, label, _)| label.clone())
            .unwrap_or_default();
        on_progress(DapBatchProgressEvent {
            running: true,
            operation: OP_IMPORT_TO_LOCAL.to_string(),
            items_done: 0,
            items_total,
            bytes_done: 0,
            bytes_total,
            current_item: first_label,
            progress: 0.0,
            cancelled: false,
            message: format!("准备从播放器批量回导 {items_total} 个项目..."),
        });
    }

    let mut succeeded_count: u32 = 0;
    let mut skipped_count: u32 = 0;
    let mut failed_count: u32 = 0;
    let mut items_done: u32 = 0;
    let mut bytes_transferred: u64 = 0;
    let mut was_cancelled = false;
    let mut touched_dest_dirs: Vec<PathBuf> = Vec::new();
    let mut seen_dest_keys: HashSet<String> = HashSet::new();

    for (idx, (obj_id, item_label, _est_bytes)) in item_plan.iter().enumerate() {
        // Redline #1: Check cancellation strictly BETWEEN complete items (after previous item's
        // WPD IStream has 100% drained to EOF and closed).
        if cancel.is_cancelled() {
            was_cancelled = true;
            break;
        }

        match import_single_dap_item_to_dir(dap, trimmed_dev, obj_id, &base_dest_dir) {
            Ok((files_imported, bytes_copied, item_dest_dir)) => {
                bytes_transferred = bytes_transferred.saturating_add(bytes_copied);
                if files_imported > 0 {
                    succeeded_count = succeeded_count.saturating_add(1);
                    let dir_key = super::normalize_path_key(&item_dest_dir);
                    if seen_dest_keys.insert(dir_key) {
                        touched_dest_dirs.push(item_dest_dir);
                    }
                } else {
                    skipped_count = skipped_count.saturating_add(1);
                }
            }
            Err(err) => {
                if is_fatal_batch_error(&err) {
                    let effective_total = bytes_total.max(bytes_transferred);
                    on_progress(DapBatchProgressEvent {
                        running: false,
                        operation: OP_IMPORT_TO_LOCAL.to_string(),
                        items_done,
                        items_total,
                        bytes_done: bytes_transferred,
                        bytes_total: effective_total,
                        current_item: item_label.clone(),
                        progress: calc_progress_pct(items_done, items_total),
                        cancelled: false,
                        message: format!("批量回导中止: {err}"),
                    });
                    return Err(err);
                }
                warn!(
                    "Batch DAP import to local failed for item '{}': {}",
                    item_label, err
                );
                failed_count = failed_count.saturating_add(1);
            }
        }

        items_done = (idx + 1) as u32;
        let effective_total = bytes_total.max(bytes_transferred);
        let pct = calc_progress_pct(items_done, items_total);
        on_progress(DapBatchProgressEvent {
            running: true,
            operation: OP_IMPORT_TO_LOCAL.to_string(),
            items_done,
            items_total,
            bytes_done: bytes_transferred,
            bytes_total: effective_total,
            current_item: item_label.clone(),
            progress: pct,
            cancelled: false,
            message: format!(
                "已回导项目 ({items_done}/{items_total}): {item_label}"
            ),
        });
    }

    // Index all imported local folders once so newly imported music is available immediately.
    for dir in &touched_dest_dirs {
        if dir.exists() {
            if let Err(err) = dap.inner.library.scan_album_folder(dir) {
                warn!(
                    "Post-import local library scan warning for {}: {}",
                    dir.display(),
                    err
                );
            }
        }
    }

    let final_total_bytes = bytes_total.max(bytes_transferred);
    let final_pct = if was_cancelled {
        calc_progress_pct(items_done, items_total)
    } else {
        100.0
    };
    let final_message = build_import_summary_message(
        succeeded_count,
        skipped_count,
        failed_count,
        was_cancelled,
    );

    on_progress(DapBatchProgressEvent {
        running: false,
        operation: OP_IMPORT_TO_LOCAL.to_string(),
        items_done,
        items_total,
        bytes_done: bytes_transferred,
        bytes_total: final_total_bytes,
        current_item: String::new(),
        progress: final_pct,
        cancelled: was_cancelled,
        message: final_message.clone(),
    });

    Ok(DapBatchResult {
        operation: OP_IMPORT_TO_LOCAL.to_string(),
        succeeded_count,
        skipped_count,
        failed_count,
        bytes_transferred,
        cancelled: was_cancelled,
        message: final_message,
        snapshot: snapshot_opt,
    })
}

/// Batch update the artist tag across multiple DAP albums sequentially, checking cancellation
/// strictly between complete album updates.
pub fn batch_update_dap_albums_artist<F>(
    dap: &DapService,
    req: &DapBatchTagRequest,
    cancel: &DapBatchCancelToken,
    on_progress: F,
) -> AppResult<DapBatchResult>
where
    F: Fn(DapBatchProgressEvent),
{
    let deduped_album_ids = deduplicate_non_empty_ids(&req.album_ids);
    if deduped_album_ids.is_empty() {
        return Err(AppError::InvalidInput(
            "未选择任何要批量修改的播放器专辑".to_string(),
        ));
    }

    let normalized_artist = req
        .artist
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    if normalized_artist.is_none() {
        return Err(AppError::InvalidInput(
            "艺术家名称不能为空".to_string(),
        ));
    }

    let mut initial_snapshot = dap.get_snapshot()?;
    let effective_device_id = if !req.device_id.trim().is_empty() {
        req.device_id.trim().to_string()
    } else {
        initial_snapshot
            .device
            .as_ref()
            .map(|d| d.device_id.clone())
            .unwrap_or_default()
    };

    let any_matched = deduped_album_ids.iter().any(|aid| {
        initial_snapshot
            .albums
            .iter()
            .any(|a| &a.id == aid && (effective_device_id.is_empty() || a.device_id == effective_device_id))
    });
    if !any_matched && !effective_device_id.is_empty() {
        if let Ok(rescanned) = dap.scan_library(Some(&effective_device_id)) {
            initial_snapshot = rescanned;
        }
    }

    let mut album_entries: Vec<(String, Option<DapAlbum>)> =
        Vec::with_capacity(deduped_album_ids.len());
    for aid in deduped_album_ids {
        let found = initial_snapshot
            .albums
            .iter()
            .find(|a| {
                a.id == aid
                    && (effective_device_id.is_empty() || a.device_id == effective_device_id)
            })
            .or_else(|| initial_snapshot.albums.iter().find(|a| a.id == aid))
            .cloned();
        album_entries.push((aid, found));
    }

    if album_entries.iter().all(|(_, opt)| opt.is_none()) {
        return Err(AppError::NotFound(
            "在当前播放器曲库中未找到所选专辑".to_string(),
        ));
    }

    let items_total = album_entries.len() as u32;

    if !cancel.is_cancelled() {
        let first_label = album_entries
            .first()
            .map(|(aid, opt)| {
                opt.as_ref()
                    .map(format_dap_album_label)
                    .unwrap_or_else(|| aid.clone())
            })
            .unwrap_or_default();
        on_progress(DapBatchProgressEvent {
            running: true,
            operation: OP_BATCH_TAG.to_string(),
            items_done: 0,
            items_total,
            bytes_done: 0,
            bytes_total: 0,
            current_item: first_label,
            progress: 0.0,
            cancelled: false,
            message: format!("准备批量统一 {items_total} 张播放器专辑艺术家..."),
        });
    }

    let mut succeeded_count: u32 = 0;
    let mut skipped_count: u32 = 0;
    let mut failed_count: u32 = 0;
    let mut items_done: u32 = 0;
    let mut was_cancelled = false;
    let mut last_snapshot: Option<DapLibrarySnapshot> = Some(initial_snapshot);

    for (idx, (aid, opt_album)) in album_entries.into_iter().enumerate() {
        // Redline #1: Check cancellation strictly BETWEEN complete album tag updates.
        if cancel.is_cancelled() {
            was_cancelled = true;
            break;
        }

        let Some(album) = opt_album else {
            failed_count = failed_count.saturating_add(1);
            items_done = (idx + 1) as u32;
            on_progress(DapBatchProgressEvent {
                running: true,
                operation: OP_BATCH_TAG.to_string(),
                items_done,
                items_total,
                bytes_done: 0,
                bytes_total: 0,
                current_item: aid.clone(),
                progress: calc_progress_pct(items_done, items_total),
                cancelled: false,
                message: format!("未找到播放器专辑 ({items_done}/{items_total}): {aid}"),
            });
            continue;
        };

        let display_label = format_dap_album_label(&album);
        let target_dev_id = if effective_device_id.is_empty() {
            album.device_id.clone()
        } else {
            effective_device_id.clone()
        };

        let update_req = DapUpdateAlbumRequest {
            device_id: target_dev_id,
            album_id: album.id.clone(),
            folder_object_id: album.folder_object_id.clone(),
            new_folder_name: None,
            album_title: None,
            artist: normalized_artist.clone(),
            update_embedded_tags: req.update_embedded_tags,
        };

        match dap.update_album(update_req) {
            Ok(mod_res) => {
                if mod_res.updated_count > 0 || mod_res.tags_written || mod_res.renamed {
                    succeeded_count = succeeded_count.saturating_add(1);
                } else {
                    skipped_count = skipped_count.saturating_add(1);
                }
                last_snapshot = Some(mod_res.snapshot);
            }
            Err(err) => {
                if is_fatal_batch_error(&err) {
                    on_progress(DapBatchProgressEvent {
                        running: false,
                        operation: OP_BATCH_TAG.to_string(),
                        items_done,
                        items_total,
                        bytes_done: 0,
                        bytes_total: 0,
                        current_item: display_label,
                        progress: calc_progress_pct(items_done, items_total),
                        cancelled: false,
                        message: format!("批量修改艺术家中止: {err}"),
                    });
                    return Err(err);
                }
                warn!(
                    "Batch DAP update_album failed for '{}': {}",
                    display_label, err
                );
                failed_count = failed_count.saturating_add(1);
            }
        }

        items_done = (idx + 1) as u32;
        on_progress(DapBatchProgressEvent {
            running: true,
            operation: OP_BATCH_TAG.to_string(),
            items_done,
            items_total,
            bytes_done: 0,
            bytes_total: 0,
            current_item: display_label.clone(),
            progress: calc_progress_pct(items_done, items_total),
            cancelled: false,
            message: format!(
                "已更新专辑艺术家 ({items_done}/{items_total}): {display_label}"
            ),
        });
    }

    let final_pct = if was_cancelled {
        calc_progress_pct(items_done, items_total)
    } else {
        100.0
    };
    let final_message = build_tag_summary_message(
        succeeded_count,
        skipped_count,
        failed_count,
        was_cancelled,
    );

    on_progress(DapBatchProgressEvent {
        running: false,
        operation: OP_BATCH_TAG.to_string(),
        items_done,
        items_total,
        bytes_done: 0,
        bytes_total: 0,
        current_item: String::new(),
        progress: final_pct,
        cancelled: was_cancelled,
        message: final_message.clone(),
    });

    Ok(DapBatchResult {
        operation: OP_BATCH_TAG.to_string(),
        succeeded_count,
        skipped_count,
        failed_count,
        bytes_transferred: 0,
        cancelled: was_cancelled,
        message: final_message,
        snapshot: last_snapshot,
    })
}

// ============================================================================
// Internal Helpers
// ============================================================================

fn deduplicate_non_empty_ids(raw_ids: &[String]) -> Vec<String> {
    let mut seen = HashSet::with_capacity(raw_ids.len());
    let mut out = Vec::with_capacity(raw_ids.len());
    for raw in raw_ids {
        let trimmed = raw.trim();
        if !trimmed.is_empty() && seen.insert(trimmed.to_string()) {
            out.push(trimmed.to_string());
        }
    }
    out
}

fn calc_progress_pct(items_done: u32, items_total: u32) -> f64 {
    if items_total == 0 {
        0.0
    } else {
        ((items_done as f64 / items_total as f64) * 100.0).clamp(0.0, 100.0)
    }
}

fn format_local_album_label(album: &LocalAlbum) -> String {
    let artist = album.artist.trim();
    let title = album.title.trim();
    if !artist.is_empty() && !title.is_empty() {
        format!("{artist} - {title}")
    } else if !title.is_empty() {
        title.to_string()
    } else {
        album.id.clone()
    }
}

fn format_dap_album_label(album: &DapAlbum) -> String {
    let artist = album.artist.trim();
    let title = album.title.trim();
    if !artist.is_empty() && !title.is_empty() {
        format!("{artist} - {title}")
    } else if !title.is_empty() {
        title.to_string()
    } else if !album.folder_name.trim().is_empty() {
        album.folder_name.trim().to_string()
    } else {
        album.id.clone()
    }
}

fn estimate_local_album_sync_bytes(db: &Database, album: &LocalAlbum) -> u64 {
    let mut total: u64 = 0;
    let mut seen_paths: HashSet<String> = HashSet::new();

    if let Ok(tracks) = db.get_album_tracks(&album.id) {
        for track in &tracks {
            let audio_path = Path::new(&track.file_path);
            let key = super::normalize_path_key(audio_path);
            if seen_paths.insert(key) {
                if let Ok(meta) = fs::metadata(audio_path) {
                    if meta.is_file() {
                        total = total.saturating_add(meta.len());
                    }
                }
            }
            if let Some(ref cue) = track.cue_path {
                let cue_path = Path::new(cue);
                let cue_key = super::normalize_path_key(cue_path);
                if seen_paths.insert(cue_key) {
                    if let Ok(meta) = fs::metadata(cue_path) {
                        if meta.is_file() {
                            total = total.saturating_add(meta.len());
                        }
                    }
                }
            }
        }
    }

    let album_dir = Path::new(&album.folder_path);
    if let Ok(rd) = fs::read_dir(album_dir) {
        for entry in rd.flatten() {
            let p = entry.path();
            let Some(fname) = p.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if super::is_dap_companion_filename(fname) {
                let key = super::normalize_path_key(&p);
                if seen_paths.insert(key) {
                    if let Ok(meta) = entry.metadata() {
                        if meta.is_file() {
                            total = total.saturating_add(meta.len());
                        }
                    }
                }
            }
        }
    }

    total
}

fn resolve_dap_object_label_and_size(
    snapshot: Option<&DapLibrarySnapshot>,
    device_id: &str,
    object_id: &str,
) -> (String, u64) {
    if let Some(snap) = snapshot {
        if let Some(alb) = snap.albums.iter().find(|a| {
            a.folder_object_id == object_id && (device_id.is_empty() || a.device_id == device_id)
        }) {
            return (format_dap_album_label(alb), alb.total_bytes);
        }
        if let Some(track) = snap.tracks.iter().find(|t| {
            t.object_id == object_id && (device_id.is_empty() || t.device_id == device_id)
        }) {
            let label = if !track.file_name.trim().is_empty() {
                track.file_name.trim().to_string()
            } else if !track.title.trim().is_empty() {
                track.title.trim().to_string()
            } else {
                object_id.to_string()
            };
            return (label, track.size_bytes);
        }
    }
    (object_id.to_string(), 0)
}

fn choose_batch_item_import_dest_dir(
    dap: &DapService,
    base_dest_dir: &Path,
    obj_id: &str,
) -> PathBuf {
    if let Ok(snap) = dap.inner.snapshot.lock() {
        if let Some(alb) = snap.albums.iter().find(|a| a.folder_object_id == obj_id) {
            if let Ok(clean) = super::sanitize_dap_entry_name(&alb.folder_name) {
                if base_dest_dir
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.eq_ignore_ascii_case(&clean))
                {
                    return base_dest_dir.to_path_buf();
                }
                return base_dest_dir.join(clean);
            }
        }

        if let Some(track) = snap.tracks.iter().find(|t| t.object_id == obj_id) {
            let parent_folder = snap
                .albums
                .iter()
                .find(|a| a.id == track.album_id)
                .map(|a| a.folder_name.trim())
                .filter(|s| !s.is_empty())
                .map(str::to_string);

            let folder_label = parent_folder.unwrap_or_else(|| {
                let artist = track.artist.trim();
                let album_title = track.album_title.trim();
                if !artist.is_empty() && !album_title.is_empty() {
                    format!("{artist} - {album_title}")
                } else if !album_title.is_empty() {
                    album_title.to_string()
                } else {
                    "播放器导入".to_string()
                }
            });

            if let Ok(clean) = super::sanitize_dap_entry_name(&folder_label) {
                if base_dest_dir
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.eq_ignore_ascii_case(&clean))
                {
                    return base_dest_dir.to_path_buf();
                }
                return base_dest_dir.join(clean);
            }
        }
    }
    base_dest_dir.to_path_buf()
}

fn import_single_dap_item_to_dir(
    dap: &DapService,
    device_id: &str,
    obj_id: &str,
    base_dest_dir: &Path,
) -> AppResult<(u32, u64, PathBuf)> {
    let _guard = dap.lock_io()?;
    let explicit_dev = if device_id.is_empty() {
        None
    } else {
        Some(device_id)
    };
    let device = dap.resolve_device_locked(explicit_dev)?;
    fs::create_dir_all(base_dest_dir)?;

    let item_dest_dir = choose_batch_item_import_dest_dir(dap, base_dest_dir, obj_id);
    fs::create_dir_all(&item_dest_dir)?;

    let single_ids = [obj_id.to_string()];
    let (files_imported, bytes_copied) = match device.transport {
        DapTransport::WpdMtp => {
            let pnp_id = super::wpd::decode_wpd_pnp_id(&device.device_id).ok_or_else(|| {
                AppError::InvalidInput(format!("无效的 WPD 设备 ID: {}", device.device_id))
            })?;
            super::wpd::import_wpd_items_to_local(pnp_id, &single_ids, &item_dest_dir)?
        }
        DapTransport::Filesystem => {
            let root = super::device_root_path(&device)?;
            let storage_id = super::fs_backend::fs_storage_id(&device.device_id);
            super::fs_backend::import_fs_items_to_local(
                &root,
                &storage_id,
                &single_ids,
                &item_dest_dir,
            )?
        }
        DapTransport::LanWifi => {
            return Err(AppError::InvalidInput(
                "无线连接模式暂不支持此操作".to_string(),
            ));
        }
    };

    Ok((files_imported, bytes_copied, item_dest_dir))
}

fn is_fatal_batch_error(err: &AppError) -> bool {
    if matches!(
        err,
        AppError::DiskSpaceInsufficient { .. }
            | AppError::SecurityViolation(_)
            | AppError::LanPinRequired(_)
    ) {
        return true;
    }

    let msg = err.to_string();
    let lower = msg.to_ascii_lowercase();
    lower.contains("0x80070141")
        || lower.contains("80070141")
        || lower.contains("0x8007001f")
        || lower.contains("device_unreachable")
        || msg.contains("无法连接至设备")
        || msg.contains("无法连接到设备")
        || msg.contains("未检测到已连接的便携播放器")
        || msg.contains("指定播放器设备未连接")
        || msg.contains("未挂载可用存储卷")
        || msg.contains("未找到指定存储卷")
        || msg.contains("只读模式")
        || msg.contains("无效的 WPD 设备 ID")
        || msg.contains("播放器目录不存在或已断开")
        || msg.contains("无线连接模式暂不支持")
}

fn build_sync_summary_message(
    succeeded: u32,
    skipped: u32,
    failed: u32,
    cancelled: bool,
) -> String {
    if cancelled {
        format!(
            "批量同步已安全停止：已完成 {succeeded} 张，跳过 {skipped} 张，失败 {failed} 张"
        )
    } else if failed > 0 {
        format!(
            "批量同步完成：成功 {succeeded} 张，跳过 {skipped} 张，失败 {failed} 张"
        )
    } else if skipped > 0 {
        format!("批量同步完成：已同步 {succeeded} 张专辑（跳过已存在 {skipped} 张）")
    } else {
        format!("批量同步完成：已将 {succeeded} 张专辑同步至播放器")
    }
}

fn build_import_summary_message(
    succeeded: u32,
    skipped: u32,
    failed: u32,
    cancelled: bool,
) -> String {
    if cancelled {
        format!(
            "批量回导已安全停止：已回导 {succeeded} 项，跳过 {skipped} 项，失败 {failed} 项"
        )
    } else if failed > 0 {
        format!(
            "批量回导完成：成功 {succeeded} 项，跳过 {skipped} 项，失败 {failed} 项"
        )
    } else {
        format!("批量回导完成：成功导入 {succeeded} 项至本地目录")
    }
}

fn build_tag_summary_message(
    succeeded: u32,
    skipped: u32,
    failed: u32,
    cancelled: bool,
) -> String {
    if cancelled {
        format!(
            "批量统一艺术家已安全停止：已更新 {succeeded} 张，未变更 {skipped} 张，失败 {failed} 张"
        )
    } else if failed > 0 {
        format!(
            "批量统一艺术家完成：成功 {succeeded} 张，未变更 {skipped} 张，失败 {failed} 张"
        )
    } else {
        format!("批量统一艺术家完成：已更新 {succeeded} 张播放器专辑")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use tempfile::TempDir;

    use crate::audio::scanner::LibraryService;
    use crate::audio::AudioService;

    fn write_minimal_flac(path: &Path, sample_rate: u32, bits_per_sample: u8, total_samples: u64) {
        let mut buf = Vec::with_capacity(64);
        buf.extend_from_slice(b"fLaC");
        buf.push(0x80);
        buf.extend_from_slice(&[0x00, 0x00, 34]);
        buf.extend_from_slice(&4096u16.to_be_bytes());
        buf.extend_from_slice(&4096u16.to_be_bytes());
        buf.extend_from_slice(&[0u8; 6]);
        let packed: u64 = ((sample_rate as u64 & 0xF_FFFF) << 44)
            | (1u64 << 41)
            | (((bits_per_sample.saturating_sub(1) as u64) & 0x1F) << 36)
            | (total_samples & 0xF_FFFF_FFFF);
        buf.extend_from_slice(&packed.to_be_bytes());
        buf.extend_from_slice(&[0u8; 16]);
        fs::write(path, &buf).expect("write minimal test flac");
    }

    #[test]
    fn cancel_token_lifecycle() {
        let tok = DapBatchCancelToken::new();
        assert!(!tok.is_cancelled());
        let cloned = tok.clone();
        tok.cancel();
        assert!(tok.is_cancelled());
        assert!(cloned.is_cancelled());
        cloned.reset();
        assert!(!tok.is_cancelled());
        assert!(!cloned.is_cancelled());
    }

    #[test]
    fn batch_sync_import_and_tag_with_inter_item_cancellation() {
        let tmp = TempDir::new().unwrap();
        let local_root = tmp.path().join("LocalLib");
        let dap_root = tmp.path().join("DapSd");
        let import_dest = tmp.path().join("ImportedOut");
        let cache_dir = tmp.path().join("dap_cache");
        let covers_dir = tmp.path().join("covers");

        fs::create_dir_all(&local_root).unwrap();
        fs::create_dir_all(&dap_root).unwrap();
        fs::create_dir_all(&cache_dir).unwrap();

        let alb1_dir = local_root.join("Artist One - Album Alpha [24-96]");
        let alb2_dir = local_root.join("Artist Two - Album Beta [24-96]");
        let alb3_dir = local_root.join("Artist Three - Album Gamma [24-96]");
        for dir in [&alb1_dir, &alb2_dir, &alb3_dir] {
            fs::create_dir_all(dir).unwrap();
            write_minimal_flac(&dir.join("01 - Track One.flac"), 96_000, 24, 96_000 * 10);
            write_minimal_flac(&dir.join("02 - Track Two.flac"), 96_000, 24, 96_000 * 10);
        }

        let db = Database::new_in_memory().unwrap();
        let library = LibraryService::with_covers_dir(db.clone(), covers_dir);
        let scanned_local = library.scan_album_folder(&local_root).unwrap();
        assert_eq!(scanned_local.len(), 3);

        let audio = Arc::new(AudioService::new(db.clone()));
        let dap = DapService::with_cache_dir(db.clone(), library, audio, cache_dir);
        let snap0 = dap.bind_custom_folder(&dap_root.to_string_lossy()).unwrap();
        let dev_id = snap0.device.as_ref().unwrap().device_id.clone();

        let all_ids: Vec<String> = vec![
            scanned_local[0].id.clone(),
            scanned_local[0].id.clone(), // duplicate should be deduplicated
            scanned_local[1].id.clone(),
            scanned_local[2].id.clone(),
        ];

        // 1) Pre-cancelled token transfers 0 albums deterministically
        let pre_cancel = DapBatchCancelToken::new();
        pre_cancel.cancel();
        let pre_res = batch_sync_albums_to_dap(
            &dap,
            &db,
            &all_ids,
            Some(&dev_id),
            None,
            Some("Music"),
            false,
            &pre_cancel,
            |_| {},
        )
        .unwrap();
        assert!(pre_res.cancelled);
        assert_eq!(pre_res.succeeded_count, 0);
        assert_eq!(pre_res.bytes_transferred, 0);

        // 2) Cancel strictly BETWEEN album 1 and album 2 (after album 1 completes 100%)
        let mid_cancel = DapBatchCancelToken::new();
        let mid_cancel_cb = mid_cancel.clone();
        let events = Mutex::new(Vec::new());
        let mid_res = batch_sync_albums_to_dap(
            &dap,
            &db,
            &all_ids,
            Some(&dev_id),
            None,
            Some("Music"),
            false,
            &mid_cancel,
            |ev| {
                if ev.items_done == 1 && ev.running {
                    mid_cancel_cb.cancel();
                }
                events.lock().unwrap().push(ev);
            },
        )
        .unwrap();
        assert!(mid_res.cancelled);
        assert_eq!(mid_res.succeeded_count, 1);
        assert!(mid_res.bytes_transferred > 0);
        let recorded = events.lock().unwrap();
        assert!(recorded.first().unwrap().running);
        assert!(!recorded.last().unwrap().running);
        assert!(recorded.last().unwrap().cancelled);
        drop(recorded);

        // 3) Sync all 3 albums (1 existing skipped, 2 newly copied)
        let full_cancel = DapBatchCancelToken::new();
        let full_res = batch_sync_albums_to_dap(
            &dap,
            &db,
            &all_ids,
            Some(&dev_id),
            None,
            Some("Music"),
            false,
            &full_cancel,
            |_| {},
        )
        .unwrap();
        assert!(!full_res.cancelled);
        assert_eq!(full_res.succeeded_count, 2);
        assert_eq!(full_res.skipped_count, 1);
        assert_eq!(full_res.failed_count, 0);
        let snap_after_sync = full_res.snapshot.expect("snapshot returned");
        assert_eq!(snap_after_sync.albums.len(), 3);

        // 4) Batch update unified artist across 2 DAP albums
        let dap_album_ids = vec![
            snap_after_sync.albums[0].id.clone(),
            snap_after_sync.albums[1].id.clone(),
        ];
        let tag_cancel = DapBatchCancelToken::new();
        let tag_res = batch_update_dap_albums_artist(
            &dap,
            &DapBatchTagRequest {
                device_id: dev_id.clone(),
                album_ids: dap_album_ids.clone(),
                artist: Some("Miles Davis Quintet".to_string()),
                update_embedded_tags: true,
            },
            &tag_cancel,
            |_| {},
        )
        .unwrap();
        assert!(!tag_res.cancelled);
        assert_eq!(tag_res.succeeded_count, 2);
        let snap_after_tag = tag_res.snapshot.expect("updated snapshot");
        for aid in &dap_album_ids {
            let updated_alb = snap_after_tag.albums.iter().find(|a| &a.id == aid).unwrap();
            assert_eq!(updated_alb.artist, "Miles Davis Quintet");
        }

        // 5) Batch import DAP album folders to custom dest_dir with mid-batch cancel after item 1
        let folder_oids: Vec<String> = snap_after_tag
            .albums
            .iter()
            .map(|a| a.folder_object_id.clone())
            .collect();
        let imp_cancel = DapBatchCancelToken::new();
        let imp_cancel_cb = imp_cancel.clone();
        let imp_res = batch_import_dap_items_to_local(
            &dap,
            &dev_id,
            &folder_oids,
            &import_dest,
            &imp_cancel,
            |ev| {
                if ev.items_done == 1 && ev.running {
                    imp_cancel_cb.cancel();
                }
            },
        )
        .unwrap();
        assert!(imp_res.cancelled);
        assert_eq!(imp_res.succeeded_count, 1);
        assert!(imp_res.bytes_transferred > 0);
        assert!(import_dest.is_dir());
    }
}
