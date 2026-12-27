use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::Utc;
use futures_util::stream::{self, StreamExt};
use tauri::{AppHandle, Emitter};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tracing::{error, info, warn};
use url::Url;
use uuid::Uuid;

use crate::artwork::ArtworkService;
use crate::baidu::transfer::TransferOutcome;
use crate::baidu::BaiduService;
use crate::db::Database;
use crate::error::{AppError, AppResult};
use crate::models::{DownloadTask, EnqueueTaskRequest, PipelineUpdatedEvent, TaskStage};
use crate::pipeline::downloader::{
    download_files_resumable, DownloadCandidate, DownloadFileSpec, DownloadOutcome, TaskControl,
};
use crate::pipeline::extractor::{
    discover_archive_groups, extract_and_organize_cancellable, ExtractionOptions,
};

pub const PIPELINE_UPDATED_EVENT: &str = "pipeline:updated";

fn clear_readonly_in_work_dir(dir: &Path) {
    if let Ok(meta) = fs::metadata(dir) {
        let mut perms = meta.permissions();
        if perms.readonly() {
            perms.set_readonly(false);
            let _ = fs::set_permissions(dir, perms);
        }
    }
    if let Ok(rd) = fs::read_dir(dir) {
        for entry in rd.flatten() {
            let p = entry.path();
            if p.is_dir() {
                clear_readonly_in_work_dir(&p);
            } else if let Ok(meta) = entry.metadata() {
                let mut perms = meta.permissions();
                if perms.readonly() {
                    perms.set_readonly(false);
                    let _ = fs::set_permissions(&p, perms);
                }
            }
        }
    }
}

/// Callback invoked after an album finishes extracting and passes audio verification,
/// allowing `audio-library` to scan and import the new folder automatically.
pub type AlbumImportHook = Arc<dyn Fn(PathBuf) -> AppResult<()> + Send + Sync>;

/// Callback invoked after local library import when `task.sync_to_dap` or
/// `settings.auto_sync_downloads_to_dap` is enabled, syncing the extracted album to the connected DAP.
pub type DapSyncHook = Arc<dyn Fn(DownloadTask, PathBuf) -> AppResult<bool> + Send + Sync>;

struct PipelineInner {
    db: Database,
    baidu: BaiduService,
    app_handle: Mutex<Option<AppHandle>>,
    resource_dir: Mutex<Option<PathBuf>>,
    import_hook: Mutex<Option<AlbumImportHook>>,
    dap_sync_hook: Mutex<Option<DapSyncHook>>,
    artwork: Arc<Mutex<Option<Arc<ArtworkService>>>>,
    active_controls: Mutex<HashMap<String, Arc<TaskControl>>>,
    concurrency_sem: Mutex<Arc<Semaphore>>,
    configured_concurrency: Mutex<usize>,
    last_synced_db_concurrency: Mutex<usize>,
    priority_ids: Mutex<HashMap<String, u64>>,
    priority_seq: AtomicU64,
    waiting_tasks: Mutex<HashMap<String, u64>>,
    runner_generations: Mutex<HashMap<String, u64>>,
    runner_gen_seq: AtomicU64,
}

/// Persistent download, verification, smart 7z extraction, cloud cleanup,
/// and local library import pipeline manager.
#[derive(Clone)]
pub struct PipelineManager {
    inner: Arc<PipelineInner>,
}

impl PipelineManager {
    pub fn new(db: Database, baidu: BaiduService) -> Self {
        let max_conc = db
            .get_settings()
            .map(|s| s.max_concurrent_downloads.clamp(1, 3) as usize)
            .unwrap_or(2);

        let manager = Self {
            inner: Arc::new(PipelineInner {
                db,
                baidu,
                app_handle: Mutex::new(None),
                resource_dir: Mutex::new(None),
                import_hook: Mutex::new(None),
                dap_sync_hook: Mutex::new(None),
                artwork: Arc::new(Mutex::new(None)),
                active_controls: Mutex::new(HashMap::new()),
                concurrency_sem: Mutex::new(Arc::new(Semaphore::new(max_conc))),
                configured_concurrency: Mutex::new(max_conc),
                last_synced_db_concurrency: Mutex::new(max_conc),
                priority_ids: Mutex::new(HashMap::new()),
                priority_seq: AtomicU64::new(1),
                waiting_tasks: Mutex::new(HashMap::new()),
                runner_generations: Mutex::new(HashMap::new()),
                runner_gen_seq: AtomicU64::new(1),
            }),
        };

        manager.recover_interrupted_tasks();
        manager
    }

    pub fn db_ref(&self) -> &Database {
        &self.inner.db
    }

    /// Broadcast a full snapshot of all pipeline tasks over `PIPELINE_UPDATED_EVENT`,
    /// always carrying `tasks: Some(all_tasks)` even when `all_tasks` is empty (`Some(vec![])`).
    pub fn emit_all_tasks_snapshot(&self) {
        let handle_opt = self.inner.app_handle.lock().ok().and_then(|g| g.clone());
        if let Some(handle) = handle_opt {
            let payload = self.build_all_tasks_snapshot_event();
            let _ = handle.emit(PIPELINE_UPDATED_EVENT, payload);
        }
    }

    /// Dynamically hot-reload `max_concurrent_downloads` (clamped to `1..=3`) without restarting.
    /// Increasing concurrency adds permits directly to wake queued tasks immediately; decreasing
    /// drains idle surplus permits and swaps in a semaphore bounded to `target`.
    pub fn set_max_concurrency(&self, max: u8) {
        let target = (max.clamp(1, 3)) as usize;
        let db_conc = self
            .inner
            .db
            .get_settings()
            .map(|s| s.max_concurrent_downloads.clamp(1, 3) as usize)
            .unwrap_or(target);

        if let Ok(mut synced_db) = self.inner.last_synced_db_concurrency.lock() {
            *synced_db = db_conc;
        }

        self.apply_concurrency_target(target);
    }

    pub fn max_concurrency(&self) -> usize {
        self.sync_concurrency_from_db_if_changed();
        self.inner
            .configured_concurrency
            .lock()
            .map(|g| *g)
            .unwrap_or(2)
    }

    /// Bump the specified tasks to the front of the download queue.
    /// Tasks in `Paused` or `Failed` transition to `Queued` and spawn their runner immediately;
    /// `Queued` tasks receive high-priority slot acquisition (`0ms` yield) and an updated message.
    pub fn bump_task_priority(&self, task_ids: &[String]) -> AppResult<u32> {
        let mut unique_ids: Vec<String> = Vec::new();
        for raw in task_ids {
            let trimmed = raw.trim();
            if !trimmed.is_empty() && !unique_ids.iter().any(|existing| existing == trimmed) {
                unique_ids.push(trimmed.to_string());
            }
        }
        if unique_ids.is_empty() {
            return Ok(0);
        }

        let batch_len = unique_ids.len() as u64;
        let base_seq = self
            .inner
            .priority_seq
            .fetch_add(batch_len, Ordering::Relaxed);
        let now = Utc::now().timestamp();
        let mut affected = 0u32;

        for (idx, task_id) in unique_ids.iter().enumerate() {
            let Some(mut task) = self.inner.db.get_task(task_id)? else {
                continue;
            };

            if task.stage == TaskStage::Completed {
                continue;
            }

            let prio_rank = base_seq + (batch_len - 1 - idx as u64);

            match task.stage {
                TaskStage::Paused => {
                    if let Ok(mut prio) = self.inner.priority_ids.lock() {
                        prio.insert(task.id.clone(), prio_rank);
                    }

                    let resumed_in_place = self
                        .inner
                        .active_controls
                        .lock()
                        .ok()
                        .and_then(|controls| controls.get(task_id.as_str()).cloned())
                        .map(|ctrl| {
                            ctrl.resume();
                            true
                        })
                        .unwrap_or(false);

                    if resumed_in_place {
                        if let Ok(mut prio) = self.inner.priority_ids.lock() {
                            prio.remove(task_id.as_str());
                        }
                        affected += 1;
                        continue;
                    }

                    task.stage = TaskStage::Queued;
                    task.error_detail = None;
                    task.speed_bytes_per_sec = 0;
                    task.eta_seconds = None;
                    task.message = "已插队置顶，优先等待下载通道...".to_string();
                    task.updated_at = now;
                    self.inner.db.upsert_task(&task)?;
                    self.emit_updated(&task);
                    self.spawn_task_runner(task.id.clone());
                    affected += 1;
                }
                TaskStage::Failed => {
                    if let Ok(mut controls) = self.inner.active_controls.lock() {
                        if let Some(ctrl) = controls.remove(task_id.as_str()) {
                            ctrl.cancel();
                        }
                    }
                    if let Ok(mut prio) = self.inner.priority_ids.lock() {
                        prio.insert(task.id.clone(), prio_rank);
                    }

                    task.stage = TaskStage::Queued;
                    task.error_detail = None;
                    task.speed_bytes_per_sec = 0;
                    task.eta_seconds = None;
                    task.message = "已插队置顶，优先等待下载通道...".to_string();
                    task.updated_at = now;
                    self.inner.db.upsert_task(&task)?;
                    self.emit_updated(&task);
                    self.spawn_task_runner(task.id.clone());
                    affected += 1;
                }
                TaskStage::Queued => {
                    if let Ok(mut prio) = self.inner.priority_ids.lock() {
                        prio.insert(task.id.clone(), prio_rank);
                    }

                    task.message = "已插队置顶，优先等待下载通道...".to_string();
                    task.updated_at = now;
                    self.inner.db.update_task_progress_light(&task)?;
                    self.emit_updated(&task);

                    let has_live_runner = {
                        let waiting = self
                            .inner
                            .waiting_tasks
                            .lock()
                            .map(|m| m.contains_key(task_id.as_str()))
                            .unwrap_or(false);
                        let active = self
                            .inner
                            .active_controls
                            .lock()
                            .map(|m| m.contains_key(task_id.as_str()))
                            .unwrap_or(false);
                        waiting || active
                    };
                    if !has_live_runner {
                        self.spawn_task_runner(task.id.clone());
                    }
                    affected += 1;
                }
                TaskStage::NeedPassword | TaskStage::NeedBaiduLogin => {
                    if let Ok(mut prio) = self.inner.priority_ids.lock() {
                        prio.insert(task.id.clone(), prio_rank);
                    }
                    affected += 1;
                }
                TaskStage::Parsing
                | TaskStage::Transferring
                | TaskStage::FetchingLink
                | TaskStage::Downloading
                | TaskStage::Verifying
                | TaskStage::Extracting
                | TaskStage::Importing
                | TaskStage::Cleaning
                | TaskStage::Completed => {}
            }
        }

        Ok(affected)
    }

    pub fn set_app_handle(&self, handle: AppHandle) {
        if let Ok(mut guard) = self.inner.app_handle.lock() {
            *guard = Some(handle);
        }
    }

    pub fn set_resource_dir(&self, dir: PathBuf) {
        if let Ok(mut guard) = self.inner.resource_dir.lock() {
            *guard = Some(dir);
        }
    }

    pub fn set_import_hook(&self, hook: AlbumImportHook) {
        if let Ok(mut guard) = self.inner.import_hook.lock() {
            *guard = Some(hook);
        }
    }

    pub fn set_dap_sync_hook(&self, hook: DapSyncHook) {
        if let Ok(mut guard) = self.inner.dap_sync_hook.lock() {
            *guard = Some(hook);
        }
    }

    pub fn set_artwork_service(&self, artwork: Arc<ArtworkService>) {
        if let Ok(mut guard) = self.inner.artwork.lock() {
            *guard = Some(artwork);
        }
    }

    /// On startup, transition any task that was mid-flight before a crash/quit
    /// cleanly to `Paused` so the user can resume from `.part` checkpoints.
    fn recover_interrupted_tasks(&self) {
        let Ok(tasks) = self.inner.db.list_tasks() else {
            return;
        };
        let now = Utc::now().timestamp();
        for mut task in tasks {
            let is_inflight = matches!(
                task.stage,
                TaskStage::Queued
                    | TaskStage::Parsing
                    | TaskStage::Transferring
                    | TaskStage::FetchingLink
                    | TaskStage::Downloading
                    | TaskStage::Verifying
                    | TaskStage::Extracting
                    | TaskStage::Importing
                    | TaskStage::Cleaning
            );
            if is_inflight {
                task.stage = TaskStage::Paused;
                task.speed_bytes_per_sec = 0;
                task.eta_seconds = None;
                task.message = "上次退出时任务中断，点击继续即可断点续传".to_string();
                task.updated_at = now;
                let _ = self.inner.db.upsert_task(&task);
            }
        }
    }

    /// Enqueue a new album download & extraction task and immediately schedule execution.
    pub fn enqueue_album(&self, req: EnqueueTaskRequest) -> AppResult<DownloadTask> {
        let share_url = req.share_url.trim().to_string();
        if share_url.is_empty() {
            return Err(AppError::InvalidInput("分享链接不能为空".to_string()));
        }

        let share_pwd = req
            .share_pwd
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| extract_pwd_from_share_url(&share_url));

        let selected_fs_ids = normalize_selected_fs_ids(req.selected_fs_ids);
        let selected_track_names = normalize_selected_track_names(req.selected_track_names);

        // Deduplicate ONLY when share_url AND selected_fs_ids AND selected_track_names all match,
        // so downloading track 1 followed by track 2 from the same share creates distinct tasks!
        if let Ok(existing_tasks) = self.inner.db.list_tasks() {
            if let Some(existing) = existing_tasks.into_iter().find(|t| {
                t.share_url.eq_ignore_ascii_case(&share_url)
                    && normalize_selected_fs_ids(t.selected_fs_ids.clone()) == selected_fs_ids
                    && normalize_selected_track_names(t.selected_track_names.clone())
                        == selected_track_names
            }) {
                match existing.stage {
                    TaskStage::Queued
                    | TaskStage::Parsing
                    | TaskStage::Transferring
                    | TaskStage::FetchingLink
                    | TaskStage::Downloading
                    | TaskStage::Verifying
                    | TaskStage::Extracting
                    | TaskStage::Importing
                    | TaskStage::Cleaning
                    | TaskStage::NeedPassword => {
                        info!("Deduplicated enqueue for already-active task {}", existing.id);
                        return Ok(existing);
                    }
                    TaskStage::Paused | TaskStage::NeedBaiduLogin => {
                        let id = existing.id.clone();
                        self.resume_task(&id)?;
                        if let Ok(Some(resumed)) = self.inner.db.get_task(&id) {
                            return Ok(resumed);
                        }
                        return Ok(existing);
                    }
                    TaskStage::Failed => {
                        let id = existing.id.clone();
                        self.retry_task(&id)?;
                        if let Ok(Some(retried)) = self.inner.db.get_task(&id) {
                            return Ok(retried);
                        }
                        return Ok(existing);
                    }
                    TaskStage::Completed => {
                        // Allow re-downloading only if the previous output folder was deleted from disk
                        if let Some(ref out_dir) = existing.output_dir {
                            if Path::new(out_dir).is_dir() {
                                return Ok(existing);
                            }
                        }
                    }
                }
            }
        }

        let settings = self.inner.db.get_settings()?;
        let raw_target_dir = req
            .target_dir
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or(settings.default_download_dir);
        let target_dir = if raw_target_dir.trim().is_empty() {
            raw_target_dir
        } else {
            normalize_output_dir_path(Path::new(&raw_target_dir))
                .to_string_lossy()
                .into_owned()
        };

        let now = Utc::now().timestamp();
        let task_id = format!("task_{}", Uuid::new_v4().simple());

        let task = DownloadTask {
            id: task_id.clone(),
            album_id: req.album_id,
            album_title: req.album_title,
            artist: req.artist,
            cover_url: req.cover_url,
            format_badge: req.format_badge,
            share_url,
            share_pwd,
            unzip_password: req
                .unzip_password
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string),
            target_dir,
            output_dir: None,
            stage: TaskStage::Queued,
            progress: 0.0,
            speed_bytes_per_sec: 0,
            downloaded_bytes: 0,
            total_bytes: 0,
            eta_seconds: None,
            message: "已加入任务队列，等待执行".to_string(),
            error_detail: None,
            cloud_temp_path: None,
            local_archive_paths: Vec::new(),
            selected_fs_ids,
            selected_track_names,
            sync_to_dap: req.sync_to_dap,
            dap_synced: false,
            created_at: now,
            updated_at: now,
        };

        self.inner.db.upsert_task(&task)?;
        self.emit_full_list_updated(&task);
        self.spawn_task_runner(task_id);
        Ok(task)
    }

    pub fn pause_all_tasks(&self) -> AppResult<u32> {
        let tasks = self.inner.db.list_tasks()?;
        let mut count = 0u32;
        for t in tasks {
            if matches!(
                t.stage,
                TaskStage::Queued
                    | TaskStage::Parsing
                    | TaskStage::Transferring
                    | TaskStage::FetchingLink
                    | TaskStage::Downloading
            ) {
                let _ = self.pause_task(&t.id);
                count += 1;
            }
        }
        Ok(count)
    }

    pub fn resume_all_tasks(&self) -> AppResult<u32> {
        let tasks = self.inner.db.list_tasks()?;
        let mut count = 0u32;
        for t in tasks {
            if matches!(t.stage, TaskStage::Paused | TaskStage::Failed) {
                let _ = self.resume_task(&t.id);
                count += 1;
            }
        }
        Ok(count)
    }

    pub fn list_tasks(&self) -> AppResult<Vec<DownloadTask>> {
        let mut tasks = self.inner.db.list_tasks()?;
        for task in &mut tasks {
            normalize_task_output_dir_in_place(task);
        }
        Ok(tasks)
    }

    pub fn get_task(&self, task_id: &str) -> AppResult<Option<DownloadTask>> {
        let mut task = self.inner.db.get_task(task_id)?;
        if let Some(ref mut t) = task {
            normalize_task_output_dir_in_place(t);
        }
        Ok(task)
    }

    pub fn pause_task(&self, task_id: &str) -> AppResult<()> {
        let mut paused_active = false;
        if let Ok(controls) = self.inner.active_controls.lock() {
            if let Some(ctrl) = controls.get(task_id) {
                ctrl.pause();
                paused_active = true;
            }
        }
        if !paused_active {
            self.cancel_waiting_runner_tracking(task_id);
        } else if let Ok(mut prio) = self.inner.priority_ids.lock() {
            prio.remove(task_id);
        }
        if let Some(mut task) = self.inner.db.get_task(task_id)? {
            if !matches!(task.stage, TaskStage::Completed | TaskStage::Failed) {
                task.stage = TaskStage::Paused;
                task.speed_bytes_per_sec = 0;
                task.eta_seconds = None;
                task.message = "任务已暂停（已保存断点）".to_string();
                task.updated_at = Utc::now().timestamp();
                self.inner.db.upsert_task(&task)?;
                self.emit_updated(&task);
            }
        }
        Ok(())
    }

    pub fn resume_task(&self, task_id: &str) -> AppResult<()> {
        let mut task = self
            .inner
            .db
            .get_task(task_id)?
            .ok_or_else(|| AppError::NotFound(format!("任务不存在: {task_id}")))?;

        if task.stage == TaskStage::Completed {
            return Ok(());
        }

        if let Ok(controls) = self.inner.active_controls.lock() {
            if let Some(ctrl) = controls.get(task_id) {
                ctrl.resume();
                return Ok(());
            }
        }

        task.stage = TaskStage::Queued;
        task.error_detail = None;
        task.message = "正在恢复任务...".to_string();
        task.updated_at = Utc::now().timestamp();
        self.inner.db.upsert_task(&task)?;
        self.emit_updated(&task);
        self.spawn_task_runner(task_id.to_string());
        Ok(())
    }

    pub fn retry_task(&self, task_id: &str) -> AppResult<()> {
        let mut task = self
            .inner
            .db
            .get_task(task_id)?
            .ok_or_else(|| AppError::NotFound(format!("任务不存在: {task_id}")))?;

        if let Ok(mut controls) = self.inner.active_controls.lock() {
            if let Some(ctrl) = controls.remove(task_id) {
                ctrl.cancel();
            }
        }

        task.stage = TaskStage::Queued;
        task.error_detail = None;
        task.speed_bytes_per_sec = 0;
        task.eta_seconds = None;
        task.message = "重新排队执行任务...".to_string();
        task.updated_at = Utc::now().timestamp();
        self.inner.db.upsert_task(&task)?;
        self.emit_updated(&task);
        self.spawn_task_runner(task_id.to_string());
        Ok(())
    }

    pub fn cancel_task(&self, task_id: &str) -> AppResult<()> {
        self.cancel_waiting_runner_tracking(task_id);
        if let Ok(mut controls) = self.inner.active_controls.lock() {
            if let Some(ctrl) = controls.remove(task_id) {
                ctrl.cancel();
            }
        }

        let existing = self.inner.db.get_task(task_id)?;
        self.inner.db.delete_task(task_id)?;

        if let Some(task) = existing {
            // Remove temporary download directory for this task.
            // If an async downloader / 7z worker was just signalled via `ctrl.cancel()` and is still
            // unwinding open file handles on Windows, retry asynchronously so `.part` / archive files
            // never remain orphaned on disk.
            let work_dir = task_work_dir(&task);
            if work_dir.exists() {
                clear_readonly_in_work_dir(&work_dir);
                if fs::remove_dir_all(&work_dir).is_err() && work_dir.exists() {
                    let deferred_dir = work_dir.clone();
                    let cleanup_fut = async move {
                        for attempt in 0..8 {
                            tokio::time::sleep(Duration::from_millis(120 + attempt * 100)).await;
                            if !deferred_dir.exists() {
                                break;
                            }
                            clear_readonly_in_work_dir(&deferred_dir);
                            if fs::remove_dir_all(&deferred_dir).is_ok() {
                                break;
                            }
                        }
                    };
                    if let Ok(handle) = tokio::runtime::Handle::try_current() {
                        handle.spawn(cleanup_fut);
                    } else {
                        tauri::async_runtime::spawn(cleanup_fut);
                    }
                }
            }

            // Best-effort cleanup of cloud temporary folder
            if let Some(cloud_dir) = task.cloud_temp_path.clone() {
                let baidu = self.inner.baidu.clone();
                let fut = async move {
                    let _ = baidu.delete_cloud_paths(&[cloud_dir]).await;
                };
                if let Ok(handle) = tokio::runtime::Handle::try_current() {
                    handle.spawn(fut);
                } else {
                    tauri::async_runtime::spawn(fut);
                }
            }

            let mut cancelled_snapshot = task;
            cancelled_snapshot.stage = TaskStage::Failed;
            cancelled_snapshot.message = "任务已取消并移除".to_string();
            self.emit_full_list_updated(&cancelled_snapshot);
        } else {
            self.emit_all_tasks_snapshot();
        }

        Ok(())
    }

    /// Supply a manual archive password for a task paused in `TaskStage::NeedPassword`,
    /// preserving already-downloaded archives and resuming directly at `Extracting`.
    pub fn submit_manual_password(&self, task_id: &str, password: String) -> AppResult<()> {
        let mut task = self
            .inner
            .db
            .get_task(task_id)?
            .ok_or_else(|| AppError::NotFound(format!("任务不存在: {task_id}")))?;

        let clean_pwd = password.trim().to_string();
        task.unzip_password = if clean_pwd.is_empty() {
            None
        } else {
            Some(clean_pwd)
        };
        task.stage = TaskStage::Queued;
        task.error_detail = None;
        task.message = "已收到新解压密码，准备继续解压...".to_string();
        task.updated_at = Utc::now().timestamp();

        self.inner.db.upsert_task(&task)?;
        self.emit_updated(&task);
        self.spawn_task_runner(task_id.to_string());
        Ok(())
    }

    pub fn clear_completed(&self) -> AppResult<u32> {
        let removed = self.inner.db.clear_completed_tasks()?;
        if removed > 0 {
            self.emit_all_tasks_snapshot();
        }
        Ok(removed)
    }

    /// Execute ONLY the local extraction + import + cleanup phases for a task whose
    /// downloaded archive(s) are already present in its work directory.
    /// Used both internally when resuming from `NeedPassword` and in automated integration tests.
    pub async fn run_local_extraction_stage(&self, task_id: &str) -> AppResult<DownloadTask> {
        let mut task = self
            .inner
            .db
            .get_task(task_id)?
            .ok_or_else(|| AppError::NotFound(format!("任务不存在: {task_id}")))?;

        let settings = self.inner.db.get_settings()?;
        let work_dir = task_work_dir(&task);
        let resource_dir = self.inner.resource_dir.lock().ok().and_then(|g| g.clone());

        let has_archives = discover_archive_groups(&work_dir)
            .map(|g| !g.is_empty())
            .unwrap_or(true);

        if has_archives {
            self.update_task(&mut task, |t| {
                t.stage = TaskStage::Extracting;
                t.progress = 0.0;
                t.speed_bytes_per_sec = 0;
                t.eta_seconds = None;
                t.error_detail = None;
                t.message = "正在校验并解压压缩包...".to_string();
            })?;
        } else {
            self.update_task(&mut task, |t| {
                t.stage = TaskStage::Importing;
                t.progress = 85.0;
                t.speed_bytes_per_sec = 0;
                t.eta_seconds = None;
                t.error_detail = None;
                t.message = "检测到裸音频文件，跳过 7z 解压直接归档入库...".to_string();
            })?;
        }

        let is_partial_selection = task
            .selected_fs_ids
            .as_ref()
            .map(|v| !v.is_empty())
            .unwrap_or(false)
            || task
                .selected_track_names
                .as_ref()
                .map(|v| !v.is_empty())
                .unwrap_or(false);

        let opts = ExtractionOptions {
            archive_dir: work_dir.clone(),
            target_root_dir: PathBuf::from(&task.target_dir),
            folder_template: settings.folder_template.clone(),
            artist: task.artist.clone(),
            album: task.album_title.clone(),
            format_badge: task.format_badge.clone(),
            password: task.unzip_password.clone(),
            auto_delete_archives: settings.auto_delete_archives,
            resource_dir,
            selected_track_names: task.selected_track_names.clone(),
            merge_existing_output: is_partial_selection,
        };

        let (extract_ctrl, registered_temp_ctrl) = {
            if let Ok(mut map) = self.inner.active_controls.lock() {
                if let Some(existing) = map.get(task_id).cloned() {
                    (existing, false)
                } else {
                    let fresh = Arc::new(TaskControl::new());
                    map.insert(task_id.to_string(), Arc::clone(&fresh));
                    (fresh, true)
                }
            } else {
                (Arc::new(TaskControl::new()), false)
            }
        };

        struct TempActiveControlGuard<'a> {
            controls: &'a Mutex<HashMap<String, Arc<TaskControl>>>,
            task_id: String,
            ctrl: Arc<TaskControl>,
            armed: bool,
        }

        impl Drop for TempActiveControlGuard<'_> {
            fn drop(&mut self) {
                if self.armed {
                    if let Ok(mut map) = self.controls.lock() {
                        if map
                            .get(&self.task_id)
                            .is_some_and(|c| Arc::ptr_eq(c, &self.ctrl))
                        {
                            map.remove(&self.task_id);
                        }
                    }
                }
            }
        }

        let _temp_ctrl_guard = TempActiveControlGuard {
            controls: &self.inner.active_controls,
            task_id: task_id.to_string(),
            ctrl: Arc::clone(&extract_ctrl),
            armed: registered_temp_ctrl,
        };

        let mgr_progress = self.clone();
        let task_snap_base = task.clone();
        let last_pct = Arc::new(Mutex::new((-1.0_f64, Instant::now() - Duration::from_secs(5))));
        let ctrl_for_blocking = Arc::clone(&extract_ctrl);

        let extract_res = tokio::task::spawn_blocking(move || {
            let mut cur = task_snap_base;
            extract_and_organize_cancellable(
                &opts,
                Some(ctrl_for_blocking.cancelled_flag()),
                |pct, msg| {
                    let mut persist_db = false;
                    let should_emit = last_pct
                        .lock()
                        .map(|mut prev| {
                            if (pct - prev.0).abs() >= 2.0 || pct >= 100.0 {
                                prev.0 = pct;
                                if prev.1.elapsed() >= Duration::from_secs(3) || pct >= 100.0 {
                                    prev.1 = Instant::now();
                                    persist_db = true;
                                }
                                true
                            } else {
                                false
                            }
                        })
                        .unwrap_or(false);
                    if should_emit {
                        cur.stage = TaskStage::Extracting;
                        cur.progress = pct;
                        cur.message = msg;
                        cur.updated_at = Utc::now().timestamp();
                        if persist_db {
                            let _ = mgr_progress.inner.db.update_task_progress_light(&cur);
                        }
                        mgr_progress.emit_updated(&cur);
                    }
                },
            )
        })
        .await
        .map_err(|e| AppError::Internal(format!("解压线程异常退出: {e}")))?;

        let extraction = match extract_res {
            Ok(res) => res,
            Err(AppError::Cancelled) => {
                return Err(AppError::Cancelled);
            }
            Err(_) if extract_ctrl.is_cancelled() => {
                return Err(AppError::Cancelled);
            }
            Err(AppError::WrongArchivePassword(detail)) => {
                // CRITICAL: preserve downloaded archives and transition cleanly to NeedPassword!
                self.update_task(&mut task, |t| {
                    t.stage = TaskStage::NeedPassword;
                    t.progress = 0.0;
                    t.speed_bytes_per_sec = 0;
                    t.eta_seconds = None;
                    t.message = "解压密码错误或需要密码，请输入密码后继续（原压缩包已保留）".to_string();
                    t.error_detail = Some(detail);
                })?;
                return Ok(task);
            }
            Err(err) => {
                self.update_task(&mut task, |t| {
                    t.stage = TaskStage::Failed;
                    t.speed_bytes_per_sec = 0;
                    t.eta_seconds = None;
                    t.message = "解压失败".to_string();
                    t.error_detail = Some(err.to_string());
                })?;
                return Err(err);
            }
        };

        // Import newly extracted album into local Hi-Res library via registered hook.
        // Normalize `output_dir` cleanly (stripping any `\\?\` verbatim UNC prefix and redundant
        // separators) so `task.output_dir` aligns 1:1 with `scanner.rs`'s `LocalAlbum.folder_path`.
        let output_dir = normalize_output_dir_path(&extraction.output_dir);

        // Best-effort download of `task.cover_url` into `<output_dir>/cover.<ext>` when the
        // extracted archive did not include a local folder cover, BEFORE scanning into library.
        let cover_url_trimmed = task.cover_url.trim().to_string();
        if !cover_url_trimmed.is_empty()
            && crate::audio::scanner::find_folder_cover(&output_dir).is_none()
        {
            let artwork_opt = self.inner.artwork.lock().ok().and_then(|g| g.clone());
            if let Some(artwork) = artwork_opt {
                match artwork
                    .save_cover_url_to_folder(&cover_url_trimmed, &output_dir)
                    .await
                {
                    Ok(saved) => {
                        info!(
                            "Auto-saved album cover from task.cover_url to {}",
                            saved.display()
                        );
                    }
                    Err(err) => {
                        warn!(
                            "Non-fatal failure auto-saving task.cover_url for {}: {err}",
                            output_dir.display()
                        );
                    }
                }
            }
        }

        let normalized_output_dir_str = output_dir.to_string_lossy().into_owned();
        self.update_task(&mut task, |t| {
            t.output_dir = Some(normalized_output_dir_str);
            t.stage = TaskStage::Importing;
            t.progress = 95.0;
            t.message = format!(
                "解压完成（{} 个音频文件），正在导入本地 Hi-Res 曲库...",
                extraction.audio_file_count
            );
        })?;

        let hook_opt = self.inner.import_hook.lock().ok().and_then(|g| g.clone());
        if let Some(hook) = hook_opt {
            let dir_for_hook = output_dir.clone();
            let hook_res = tokio::task::spawn_blocking(move || hook(dir_for_hook)).await;
            match hook_res {
                Ok(Ok(())) => {
                    info!("Auto-imported extracted album into library: {}", output_dir.display());
                }
                Ok(Err(e)) => {
                    warn!("Library auto-import hook returned warning for {}: {e}", output_dir.display());
                }
                Err(e) => {
                    warn!("Library auto-import task join error: {e}");
                }
            }
        }

        // Auto-sync extracted album to connected FiiO DAP when enabled on the task or globally
        if task.sync_to_dap || settings.auto_sync_downloads_to_dap {
            let dap_hook_opt = self.inner.dap_sync_hook.lock().ok().and_then(|g| g.clone());
            if let Some(dap_hook) = dap_hook_opt {
                self.update_task(&mut task, |t| {
                    t.progress = 96.5;
                    t.message = "已入库，正在自动同步至播放器...".to_string();
                })?;
                let task_for_dap = task.clone();
                let dir_for_dap = output_dir.clone();
                let dap_res =
                    tokio::task::spawn_blocking(move || dap_hook(task_for_dap, dir_for_dap)).await;
                match dap_res {
                    Ok(Ok(true)) => {
                        task.dap_synced = true;
                        let _ = self.inner.db.mark_task_dap_synced(&task.id, true);
                        info!("Auto-synced completed album for task {} to FiiO DAP", task.id);
                    }
                    Ok(Ok(false)) => {
                        info!(
                            "Auto-sync to DAP skipped for task {} (no connected DAP device)",
                            task.id
                        );
                    }
                    Ok(Err(e)) => {
                        warn!(
                            "Non-fatal DAP auto-sync failure for task {}: {e}",
                            task.id
                        );
                    }
                    Err(e) => {
                        warn!("DAP auto-sync task join error for task {}: {e}", task.id);
                    }
                }
            }
        }

        // Clean up empty local work directory & optional Baidu cloud temp dir
        self.update_task(&mut task, |t| {
            t.stage = TaskStage::Cleaning;
            t.progress = 98.0;
            t.message = "正在清理临时文件...".to_string();
        })?;

        if settings.auto_delete_archives {
            remove_dir_if_empty(&work_dir);
        }

        if settings.auto_clean_cloud_temp {
            if let Some(ref cloud_dir) = task.cloud_temp_path {
                if let Err(e) = self.inner.baidu.delete_cloud_paths(&[cloud_dir.clone()]).await {
                    warn!("Non-fatal failure cleaning Baidu cloud temp dir {cloud_dir}: {e}");
                }
            }
        }

        let dap_synced_now = task.dap_synced;
        self.update_task(&mut task, |t| {
            t.stage = TaskStage::Completed;
            t.progress = 100.0;
            t.speed_bytes_per_sec = 0;
            t.eta_seconds = Some(0);
            t.error_detail = None;
            t.message = if dap_synced_now {
                format!(
                    "完成！已整理入库 {} 个音频文件并同步至播放器",
                    extraction.audio_file_count
                )
            } else {
                format!(
                    "完成！已整理并入库 {} 个音频文件",
                    extraction.audio_file_count
                )
            };
        })?;

        Ok(task)
    }

    fn has_task_priority(&self, task_id: &str) -> bool {
        self.inner
            .priority_ids
            .lock()
            .map(|m| m.contains_key(task_id))
            .unwrap_or(false)
    }

    fn cancel_waiting_runner_tracking(&self, task_id: &str) {
        if let Ok(mut gens) = self.inner.runner_generations.lock() {
            gens.remove(task_id);
        }
        if let Ok(mut waiting) = self.inner.waiting_tasks.lock() {
            waiting.remove(task_id);
        }
        if let Ok(mut prio) = self.inner.priority_ids.lock() {
            prio.remove(task_id);
        }
    }

    fn apply_concurrency_target(&self, target: usize) {
        let target = target.clamp(1, 3);
        if let (Ok(mut cur_conc), Ok(mut sem_guard)) = (
            self.inner.configured_concurrency.lock(),
            self.inner.concurrency_sem.lock(),
        ) {
            let old = *cur_conc;
            if target > old {
                sem_guard.add_permits(target - old);
                *cur_conc = target;
            } else if target < old {
                for _ in 0..(old - target) {
                    if let Ok(idle_permit) = sem_guard.try_acquire() {
                        idle_permit.forget();
                    } else {
                        break;
                    }
                }
                *sem_guard = Arc::new(Semaphore::new(target));
                *cur_conc = target;
            }
        }
    }

    fn sync_concurrency_from_db_if_changed(&self) {
        let Ok(settings) = self.inner.db.get_settings() else {
            return;
        };
        let desired = settings.max_concurrent_downloads.clamp(1, 3) as usize;
        let changed = self
            .inner
            .last_synced_db_concurrency
            .lock()
            .map(|mut last| {
                if *last != desired {
                    *last = desired;
                    true
                } else {
                    false
                }
            })
            .unwrap_or(false);

        if changed {
            self.apply_concurrency_target(desired);
        }
    }

    fn spawn_task_runner(&self, task_id: String) {
        let my_gen = self.inner.runner_gen_seq.fetch_add(1, Ordering::Relaxed);
        if let Ok(mut gens) = self.inner.runner_generations.lock() {
            gens.insert(task_id.clone(), my_gen);
        }
        if let Ok(mut waiting) = self.inner.waiting_tasks.lock() {
            waiting.insert(task_id.clone(), my_gen);
        }

        let mgr = self.clone();
        let fut = async move {
            mgr.execute_task(task_id, my_gen).await;
        };
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(fut);
        } else {
            tauri::async_runtime::spawn(fut);
        }
    }

    fn get_semaphore(&self) -> Arc<Semaphore> {
        self.sync_concurrency_from_db_if_changed();
        self.inner
            .concurrency_sem
            .lock()
            .map(|g| Arc::clone(&g))
            .unwrap_or_else(|_| Arc::new(Semaphore::new(2)))
    }

    async fn acquire_download_permit(
        &self,
        task_id: &str,
        my_gen: u64,
    ) -> Option<OwnedSemaphorePermit> {
        // Priority tasks yield 0ms before acquiring `concurrency_sem`; non-priority Queued tasks
        // yield 35ms so bumped tasks always enter and grab the next freed download slot first.
        if self.has_task_priority(task_id) {
            tokio::task::yield_now().await;
        } else {
            tokio::time::sleep(Duration::from_millis(35)).await;
        }

        let mut yields: u8 = 0;
        loop {
            let still_current = self
                .inner
                .runner_generations
                .lock()
                .map(|g| g.get(task_id).copied() == Some(my_gen))
                .unwrap_or(false);
            if !still_current {
                if let Ok(mut waiting) = self.inner.waiting_tasks.lock() {
                    if waiting.get(task_id).copied() == Some(my_gen) {
                        waiting.remove(task_id);
                    }
                }
                return None;
            }

            let sem = self.get_semaphore();
            let Ok(permit) = Arc::clone(&sem).acquire_owned().await else {
                if let Ok(mut waiting) = self.inner.waiting_tasks.lock() {
                    if waiting.get(task_id).copied() == Some(my_gen) {
                        waiting.remove(task_id);
                    }
                }
                return None;
            };

            let mut superseded = false;
            let mut should_yield_to_priority = false;

            if let (Ok(gens), Ok(mut waiting), Ok(mut prio)) = (
                self.inner.runner_generations.lock(),
                self.inner.waiting_tasks.lock(),
                self.inner.priority_ids.lock(),
            ) {
                if gens.get(task_id).copied() != Some(my_gen) {
                    if waiting.get(task_id).copied() == Some(my_gen) {
                        waiting.remove(task_id);
                    }
                    superseded = true;
                } else {
                    let my_prio = prio.get(task_id).copied().unwrap_or(0);
                    let higher_waiters = waiting
                        .keys()
                        .filter(|other_id| other_id.as_str() != task_id)
                        .filter(|other_id| prio.get(*other_id).copied().unwrap_or(0) > my_prio)
                        .count();

                    if yields < 32 && higher_waiters > sem.available_permits() {
                        should_yield_to_priority = true;
                        yields += 1;
                    } else {
                        waiting.remove(task_id);
                        prio.remove(task_id);
                    }
                }
            }

            if superseded {
                drop(permit);
                return None;
            }

            if !should_yield_to_priority {
                return Some(permit);
            }

            drop(permit);
            tokio::time::sleep(Duration::from_millis(35)).await;
        }
    }

    async fn execute_task(&self, task_id: String, my_gen: u64) {
        let Some(_permit) = self.acquire_download_permit(&task_id, my_gen).await else {
            return;
        };

        let control = Arc::new(TaskControl::new());
        if let Ok(mut map) = self.inner.active_controls.lock() {
            map.insert(task_id.clone(), Arc::clone(&control));
        }

        let run_result = self.execute_task_inner(&task_id, Arc::clone(&control)).await;

        if let Ok(mut map) = self.inner.active_controls.lock() {
            map.remove(&task_id);
        }
        if let Ok(mut gens) = self.inner.runner_generations.lock() {
            if gens.get(&task_id).copied() == Some(my_gen) {
                gens.remove(&task_id);
            }
        }

        if let Err(err) = run_result {
            if matches!(err, AppError::Cancelled) || control.is_cancelled() {
                return;
            }
            error!("Pipeline task {task_id} failed: {err}");
            if let Ok(Some(mut task)) = self.inner.db.get_task(&task_id) {
                if !matches!(
                    task.stage,
                    TaskStage::Paused | TaskStage::NeedPassword | TaskStage::NeedBaiduLogin | TaskStage::Completed
                ) {
                    let _ = self.update_task(&mut task, |t| {
                        t.stage = TaskStage::Failed;
                        t.speed_bytes_per_sec = 0;
                        t.eta_seconds = None;
                        t.message = "任务执行失败".to_string();
                        t.error_detail = Some(err.to_string());
                    });
                }
            }
        }
    }

    async fn execute_task_inner(&self, task_id: &str, control: Arc<TaskControl>) -> AppResult<()> {
        let mut task = match self.inner.db.get_task(task_id)? {
            Some(t) => t,
            None => return Ok(()),
        };

        if task.stage == TaskStage::Completed || task.stage == TaskStage::Paused {
            return Ok(());
        }

        // Fast-path: if all local archive files already exist (e.g. resuming after NeedPassword),
        // skip transfer & download and go straight to extraction!
        let work_dir = task_work_dir(&task);
        let archives_already_ready = !task.local_archive_paths.is_empty()
            && task
                .local_archive_paths
                .iter()
                .all(|p| Path::new(p).is_file());

        if archives_already_ready {
            info!(
                "Task {} already has {} verified local files, jumping directly to extraction",
                task.id,
                task.local_archive_paths.len()
            );
            let _ = self.run_local_extraction_stage(task_id).await?;
            return Ok(());
        }

        // Stage 1: Parsing & validating Baidu configuration
        self.update_task(&mut task, |t| {
            t.stage = TaskStage::Parsing;
            t.progress = 2.0;
            t.message = "正在验证百度开放平台授权与分享链接...".to_string();
        })?;

        // Ensure official OAuth access token is available before doing any cloud work
        self.inner.baidu.ensure_valid_access_token().await?;

        let is_resume_attempt = task.cloud_temp_path.is_some();
        let cloud_temp_dir = task
            .cloud_temp_path
            .clone()
            .unwrap_or_else(|| self.inner.baidu.task_cloud_temp_dir(&task.id));

        self.update_task(&mut task, |t| {
            t.cloud_temp_path = Some(cloud_temp_dir.clone());
            t.stage = TaskStage::Transferring;
            t.progress = 5.0;
            t.message = "正在转存至百度网盘...".to_string();
        })?;

        // Stage 2: Fast-path Transfer via warm WebView2 + xpan verification
        let app_handle = self
            .inner
            .app_handle
            .lock()
            .ok()
            .and_then(|g| g.clone())
            .ok_or_else(|| {
                AppError::Internal("应用窗口未就绪，无法打开百度网盘转存窗口".to_string())
            })?;

        let mgr_status = self.clone();
        let mut status_snap = task.clone();

        let transfer_outcome = self
            .inner
            .baidu
            .transfer_share(
                &app_handle,
                &task.share_url,
                task.share_pwd.as_deref(),
                &cloud_temp_dir,
                task.selected_fs_ids.as_deref(),
                is_resume_attempt,
                Arc::clone(&control),
                move |msg| {
                    status_snap.message = msg;
                    status_snap.updated_at = Utc::now().timestamp();
                    let _ = mgr_status.inner.db.update_task_progress_light(&status_snap);
                    mgr_status.emit_updated(&status_snap);
                },
            )
            .await?;

        let transferred_files = match transfer_outcome {
            TransferOutcome::Transferred {
                files, total_bytes, ..
            } => {
                self.update_task(&mut task, |t| {
                    t.total_bytes = total_bytes;
                    t.stage = TaskStage::FetchingLink;
                    t.progress = 10.0;
                    t.message = format!("已转存 {} 个文件，正在获取下载地址...", files.len());
                })?;
                files
            }
            TransferOutcome::NeedBaiduLogin => {
                self.update_task(&mut task, |t| {
                    t.stage = TaskStage::NeedBaiduLogin;
                    t.speed_bytes_per_sec = 0;
                    t.eta_seconds = None;
                    t.message = "请在内置窗口登录您的百度网盘账号，完成后点击继续".to_string();
                })?;
                return Ok(());
            }
            TransferOutcome::Paused => {
                self.update_task(&mut task, |t| {
                    t.stage = TaskStage::Paused;
                    t.speed_bytes_per_sec = 0;
                    t.eta_seconds = None;
                    t.message = "任务已暂停".to_string();
                })?;
                return Ok(());
            }
            TransferOutcome::Cancelled => {
                return Err(AppError::Cancelled);
            }
        };

        // Stage 3: Fetch official `dlink` metadata via `xpan/multimedia?method=filemetas`
        // and concurrently locate SVIP multi-edge P2SP URLs via `pcs/file?method=locatedownload`.
        let fsids: Vec<u64> = transferred_files.iter().map(|f| f.fs_id).collect();
        let metas = self.inner.baidu.get_file_metas(&fsids).await?;

        let cloud_prefix = format!("{}/", cloud_temp_dir.trim_end_matches('/'));
        let non_dir_metas: Vec<(usize, _)> = metas
            .into_iter()
            .filter(|m| m.isdir == 0)
            .enumerate()
            .collect();

        let baidu_for_locate = self.inner.baidu.clone();
        let app_for_locate = app_handle.clone();
        let mut located_specs: Vec<(usize, DownloadFileSpec)> = stream::iter(non_dir_metas)
            .map(|(idx, meta)| {
                let baidu = baidu_for_locate.clone();
                let handle = app_for_locate.clone();
                let prefix = cloud_prefix.clone();
                async move {
                    let located = baidu
                        .locate_file_download_urls(Some(&handle), &meta.path)
                        .await;
                    let candidate_urls: Vec<DownloadCandidate> = located
                        .into_iter()
                        .map(|u| DownloadCandidate {
                            url: u.url,
                            user_agent: u.user_agent,
                        })
                        .collect();

                    let dlink = match meta.dlink {
                        Some(d) => d,
                        None if !candidate_urls.is_empty() => String::new(),
                        None => {
                            warn!(
                                "File {} (fs_id={}) returned neither dlink nor locatedownload URLs, skipping",
                                meta.filename, meta.fs_id
                            );
                            return None;
                        }
                    };

                    let rel_path = meta
                        .path
                        .strip_prefix(&prefix)
                        .unwrap_or(&meta.filename)
                        .to_string();

                    Some((
                        idx,
                        DownloadFileSpec {
                            fs_id: meta.fs_id,
                            filename: meta.filename,
                            relative_path: rel_path,
                            dlink,
                            size: meta.size,
                            md5: meta.md5,
                            candidate_urls,
                        },
                    ))
                }
            })
            .buffer_unordered(6)
            .filter_map(|opt| async move { opt })
            .collect()
            .await;

        located_specs.sort_by_key(|(idx, _)| *idx);
        let specs: Vec<DownloadFileSpec> = located_specs.into_iter().map(|(_, s)| s).collect();

        if specs.is_empty() {
            return Err(AppError::NotFound(
                "未获取到百度网盘文件下载链接".to_string(),
            ));
        }

        let total_download_bytes: u64 = specs.iter().map(|s| s.size).sum();
        self.update_task(&mut task, |t| {
            t.total_bytes = total_download_bytes;
            t.stage = TaskStage::Downloading;
            t.message = format!("正在下载 {} 个文件...", specs.len());
        })?;

        // Stage 4: Multi-connection resumable download via official `dlink` + `User-Agent: pan.baidu.com`
        let baidu_for_get = self.inner.baidu.clone();
        let baidu_for_ref = self.inner.baidu.clone();
        let mgr_dl = self.clone();
        let mut dl_snap = task.clone();
        let mut last_db_persist = Instant::now();

        let dl_outcome = download_files_resumable(
            self.inner.baidu.download_client(),
            &work_dir,
            &specs,
            Arc::clone(&control),
            move || {
                let b = baidu_for_get.clone();
                async move { b.ensure_valid_access_token().await }
            },
            move || {
                let b = baidu_for_ref.clone();
                async move { b.refresh_access_token().await }
            },
            move |prog| {
                let pct = if prog.total_bytes > 0 {
                    ((prog.downloaded_bytes as f64 / prog.total_bytes as f64) * 100.0).clamp(0.0, 100.0)
                } else {
                    0.0
                };
                dl_snap.stage = TaskStage::Downloading;
                dl_snap.downloaded_bytes = prog.downloaded_bytes;
                dl_snap.total_bytes = prog.total_bytes;
                dl_snap.progress = pct;
                dl_snap.speed_bytes_per_sec = prog.speed_bytes_per_sec;
                dl_snap.eta_seconds = prog.eta_seconds;
                if !prog.current_file.is_empty() {
                    dl_snap.message = format!("正在下载 {}", prog.current_file);
                }
                dl_snap.updated_at = Utc::now().timestamp();

                // Persist to SQLite without DPAPI re-encryption at most every 3s
                if last_db_persist.elapsed() >= Duration::from_secs(3) || pct >= 100.0 {
                    let _ = mgr_dl.inner.db.update_task_progress_light(&dl_snap);
                    last_db_persist = Instant::now();
                }
                mgr_dl.emit_updated(&dl_snap);
            },
        )
        .await?;

        let local_paths = match dl_outcome {
            DownloadOutcome::Completed(paths) => paths,
            DownloadOutcome::Paused => {
                self.update_task(&mut task, |t| {
                    t.stage = TaskStage::Paused;
                    t.speed_bytes_per_sec = 0;
                    t.eta_seconds = None;
                    t.message = "下载已暂停（断点已保存）".to_string();
                })?;
                return Ok(());
            }
            DownloadOutcome::Cancelled => {
                return Err(AppError::Cancelled);
            }
        };

        // Stage 5: Mark verified local archive paths so retries/password prompts never re-download
        self.update_task(&mut task, |t| {
            t.stage = TaskStage::Verifying;
            t.progress = 100.0;
            t.downloaded_bytes = total_download_bytes;
            t.speed_bytes_per_sec = 0;
            t.eta_seconds = None;
            t.local_archive_paths = local_paths
                .iter()
                .map(|p| p.to_string_lossy().to_string())
                .collect();
            t.message = "文件完整性校验通过，准备解压...".to_string();
        })?;

        // Stage 6..9: Extract -> Import -> Clean -> Completed
        let _ = self.run_local_extraction_stage(task_id).await?;
        Ok(())
    }

    fn update_task<F>(&self, task: &mut DownloadTask, mutate: F) -> AppResult<()>
    where
        F: FnOnce(&mut DownloadTask),
    {
        mutate(task);
        task.updated_at = Utc::now().timestamp();
        self.inner.db.update_task_progress_light(task)?;
        self.emit_updated(task);
        Ok(())
    }

    /// Lightweight single-task event emission (0 SQLite queries, 0 DPAPI calls!).
    fn emit_updated(&self, task: &DownloadTask) {
        let handle_opt = self.inner.app_handle.lock().ok().and_then(|g| g.clone());
        if let Some(handle) = handle_opt {
            let payload = PipelineUpdatedEvent {
                task: task.clone(),
                tasks: None,
            };
            let _ = handle.emit(PIPELINE_UPDATED_EVENT, payload);
        }
    }

    fn build_all_tasks_snapshot_event(&self) -> PipelineUpdatedEvent {
        let all_tasks = self.list_tasks().unwrap_or_default();
        let representative_task = all_tasks
            .iter()
            .find(|t| {
                !matches!(
                    t.stage,
                    TaskStage::Completed | TaskStage::NeedPassword | TaskStage::NeedBaiduLogin
                )
            })
            .cloned()
            .or_else(|| all_tasks.first().cloned())
            .unwrap_or_else(sentinel_snapshot_task);

        PipelineUpdatedEvent {
            task: representative_task,
            tasks: Some(all_tasks),
        }
    }

    /// Full-list event emission used only on structural list changes (new task, cancel/delete, clear completed).
    fn emit_full_list_updated(&self, task: &DownloadTask) {
        let handle_opt = self.inner.app_handle.lock().ok().and_then(|g| g.clone());
        if let Some(handle) = handle_opt {
            let tasks = self.list_tasks().unwrap_or_default();
            let payload = PipelineUpdatedEvent {
                task: task.clone(),
                tasks: Some(tasks),
            };
            let _ = handle.emit(PIPELINE_UPDATED_EVENT, payload);
        }
    }
}

fn sentinel_snapshot_task() -> DownloadTask {
    let now = Utc::now().timestamp();
    DownloadTask {
        id: "__pipeline_snapshot__".to_string(),
        album_id: String::new(),
        album_title: String::new(),
        artist: String::new(),
        cover_url: String::new(),
        format_badge: String::new(),
        share_url: String::new(),
        share_pwd: None,
        unzip_password: None,
        target_dir: String::new(),
        output_dir: None,
        stage: TaskStage::Paused,
        progress: 0.0,
        speed_bytes_per_sec: 0,
        downloaded_bytes: 0,
        total_bytes: 0,
        eta_seconds: None,
        message: String::new(),
        error_detail: None,
        cloud_temp_path: None,
        local_archive_paths: Vec::new(),
        selected_fs_ids: None,
        selected_track_names: None,
        sync_to_dap: false,
        dap_synced: false,
        created_at: now,
        updated_at: now,
    }
}

fn strip_verbatim_prefix(raw: &str) -> String {
    if let Some(rest) = raw.strip_prefix(r"\\?\") {
        if rest
            .as_bytes()
            .get(..4)
            .is_some_and(|p| p.eq_ignore_ascii_case(b"UNC\\"))
        {
            if let Some(unc_tail) = rest.get(4..) {
                return format!(r"\\{unc_tail}");
            }
        }
        return rest.to_string();
    }
    raw.to_string()
}

/// Normalize a completed album directory path so `task.output_dir` matches `scanner.rs`'s
/// `LocalAlbum.folder_path` format (no Windows `\\?\` / `\\?\UNC\` verbatim prefix, native
/// separators, no `.` segments or trailing slashes except root).
pub fn normalize_output_dir_path(path: &Path) -> PathBuf {
    let needs_canonicalize = !path.is_absolute()
        || path
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir));
    let base = if needs_canonicalize {
        fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
    } else {
        path.to_path_buf()
    };

    let raw = base.to_string_lossy();
    let stripped = strip_verbatim_prefix(raw.as_ref());

    let mut normalized = PathBuf::new();
    for comp in Path::new(&stripped).components() {
        match comp {
            std::path::Component::CurDir => {}
            other => normalized.push(other.as_os_str()),
        }
    }

    if normalized.as_os_str().is_empty() {
        PathBuf::from(stripped)
    } else {
        normalized
    }
}

fn normalize_task_output_dir_in_place(task: &mut DownloadTask) {
    if let Some(out_dir) = task.output_dir.as_mut() {
        let trimmed = out_dir.trim();
        if !trimmed.is_empty() {
            let normalized = normalize_output_dir_path(Path::new(trimmed))
                .to_string_lossy()
                .into_owned();
            *out_dir = normalized;
        }
    }
}

/// Deterministic local staging/download working directory for a task.
pub fn task_work_dir(task: &DownloadTask) -> PathBuf {
    PathBuf::from(&task.target_dir).join(format!("_hiresdesk_dl_{}", task.id))
}

/// Extract 4-char Baidu share extraction code (`?pwd=XXXX` or `&pwd=XXXX`) from a share URL.
pub fn extract_pwd_from_share_url(share_url: &str) -> Option<String> {
    let parsed = Url::parse(share_url.trim()).ok()?;
    for (k, v) in parsed.query_pairs() {
        if k.eq_ignore_ascii_case("pwd") {
            let code = v.trim();
            if !code.is_empty() {
                return Some(code.to_string());
            }
        }
    }
    None
}

fn normalize_selected_fs_ids(raw: Option<Vec<u64>>) -> Option<Vec<u64>> {
    let mut ids = raw?;
    ids.sort_unstable();
    ids.dedup();
    if ids.is_empty() {
        None
    } else {
        Some(ids)
    }
}

fn normalize_selected_track_names(raw: Option<Vec<String>>) -> Option<Vec<String>> {
    let mut names: Vec<String> = raw?
        .into_iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    names.sort_by(|a, b| a.to_ascii_lowercase().cmp(&b.to_ascii_lowercase()));
    names.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
    if names.is_empty() {
        None
    } else {
        Some(names)
    }
}

fn remove_dir_if_empty(dir: &Path) {
    if !dir.is_dir() {
        return;
    }
    if let Ok(mut rd) = fs::read_dir(dir) {
        if rd.next().is_none() {
            let _ = fs::remove_dir(dir);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn normalize_output_dir_path_strips_verbatim_prefixes_and_trailing_slashes() {
        assert_eq!(
            strip_verbatim_prefix(r"\\?\E:\Music\HiResDesk\Album"),
            r"E:\Music\HiResDesk\Album"
        );
        assert_eq!(
            strip_verbatim_prefix(r"\\?\UNC\nas01\music\Album"),
            r"\\nas01\music\Album"
        );
        assert_eq!(
            strip_verbatim_prefix(r"\\?\unc\nas01\music\Album"),
            r"\\nas01\music\Album"
        );

        #[cfg(windows)]
        {
            assert_eq!(
                normalize_output_dir_path(Path::new(r"\\?\E:\Music\HiResDesk\Artist - Album\")),
                PathBuf::from(r"E:\Music\HiResDesk\Artist - Album")
            );
            assert_eq!(
                normalize_output_dir_path(Path::new("E:/Music/HiResDesk/./Artist - Album/")),
                PathBuf::from(r"E:\Music\HiResDesk\Artist - Album")
            );
            assert_eq!(
                normalize_output_dir_path(Path::new(r"\\?\UNC\nas01\music\Album\")),
                PathBuf::from(r"\\nas01\music\Album")
            );
            assert_eq!(
                normalize_output_dir_path(Path::new(r"C:\")),
                PathBuf::from(r"C:\")
            );
        }

        let tmp = TempDir::new().expect("tempdir");
        let canon = fs::canonicalize(tmp.path()).expect("canonicalize tempdir");
        let normalized = normalize_output_dir_path(&canon);
        let norm_str = normalized.to_string_lossy();
        assert!(
            !norm_str.starts_with(r"\\?\"),
            "Normalized path must not retain verbatim prefix: {norm_str}"
        );
        assert!(normalized.is_dir());
    }

    #[tokio::test]
    async fn direct_aiff_and_aif_download_completes_with_normalized_output_dir() {
        let tmp = TempDir::new().expect("tempdir");
        let target_root = tmp.path().join("MusicLibrary");
        fs::create_dir_all(&target_root).unwrap();

        let db = Database::new_in_memory().unwrap();
        let baidu = BaiduService::new(db.clone()).unwrap();
        let manager = PipelineManager::new(db.clone(), baidu);

        let imported_dirs: Arc<Mutex<Vec<PathBuf>>> = Arc::new(Mutex::new(Vec::new()));
        let imported_clone = Arc::clone(&imported_dirs);
        manager.set_import_hook(Arc::new(move |dir: PathBuf| {
            imported_clone.lock().unwrap().push(dir);
            Ok(())
        }));

        // Deliberately pass a canonicalized (verbatim `\\?\` on Windows) target_dir to verify
        // `task.output_dir` is stripped & normalized cleanly on completion.
        let verbatim_target = fs::canonicalize(&target_root).unwrap_or(target_root.clone());
        let now = Utc::now().timestamp();
        let task_id = "task_direct_aiff_norm".to_string();
        let mut task = DownloadTask {
            id: task_id.clone(),
            album_id: "alb_aiff".to_string(),
            album_title: "Pure Master AIFF".to_string(),
            artist: "Studio Test".to_string(),
            cover_url: String::new(),
            format_badge: "AIFF 24-96".to_string(),
            share_url: "https://pan.baidu.com/s/1AiffTest".to_string(),
            share_pwd: None,
            unzip_password: None,
            target_dir: verbatim_target.to_string_lossy().into_owned(),
            output_dir: None,
            stage: TaskStage::Verifying,
            progress: 100.0,
            speed_bytes_per_sec: 0,
            downloaded_bytes: 128,
            total_bytes: 128,
            eta_seconds: None,
            message: String::new(),
            error_detail: None,
            cloud_temp_path: None,
            local_archive_paths: Vec::new(),
            selected_fs_ids: None,
            selected_track_names: None,
            sync_to_dap: false,
            dap_synced: false,
            created_at: now,
            updated_at: now,
        };

        let work_dir = task_work_dir(&task);
        fs::create_dir_all(&work_dir).unwrap();
        let track1 = work_dir.join("01 - Master.aiff");
        let track2 = work_dir.join("02 - Encore.aif");
        fs::write(&track1, b"FORM\x00\x00\x00\x10AIFF_DUMMY_PAYLOAD").unwrap();
        fs::write(&track2, b"FORM\x00\x00\x00\x10AIFF_DUMMY_PAYLOAD").unwrap();
        task.local_archive_paths = vec![
            track1.to_string_lossy().into_owned(),
            track2.to_string_lossy().into_owned(),
        ];
        db.upsert_task(&task).unwrap();

        let completed = manager.run_local_extraction_stage(&task_id).await.unwrap();
        assert_eq!(completed.stage, TaskStage::Completed);

        let out_str = completed.output_dir.expect("output_dir should be set");
        assert!(
            !out_str.starts_with(r"\\?\"),
            "output_dir must strip verbatim prefix: {out_str}"
        );
        let out_dir = PathBuf::from(&out_str);
        assert!(out_dir.join("01 - Master.aiff").is_file());
        assert!(out_dir.join("02 - Encore.aif").is_file());

        let imported = imported_dirs.lock().unwrap();
        assert_eq!(imported.len(), 1);
        assert_eq!(imported[0], out_dir);
    }

    fn make_stub_task(id: &str, stage: TaskStage, target_dir: &Path) -> DownloadTask {
        let now = Utc::now().timestamp();
        DownloadTask {
            id: id.to_string(),
            album_id: format!("alb_{id}"),
            album_title: format!("Album {id}"),
            artist: "Test Artist".to_string(),
            cover_url: String::new(),
            format_badge: "FLAC 24-96".to_string(),
            share_url: format!("https://pan.baidu.com/s/1Stub{id}"),
            share_pwd: None,
            unzip_password: None,
            target_dir: target_dir.to_string_lossy().into_owned(),
            output_dir: None,
            stage,
            progress: 0.0,
            speed_bytes_per_sec: 0,
            downloaded_bytes: 0,
            total_bytes: 1024,
            eta_seconds: None,
            message: String::new(),
            error_detail: if stage == TaskStage::Failed {
                Some("network timeout".to_string())
            } else {
                None
            },
            cloud_temp_path: None,
            local_archive_paths: Vec::new(),
            selected_fs_ids: None,
            selected_track_names: None,
            sync_to_dap: false,
            dap_synced: false,
            created_at: now,
            updated_at: now,
        }
    }

    #[test]
    fn snapshot_event_emits_empty_tasks_array_on_clear_completed_and_cancel() {
        let tmp = TempDir::new().expect("tempdir");
        let db = Database::new_in_memory().unwrap();
        let baidu = BaiduService::new(db.clone()).unwrap();
        let manager = PipelineManager::new(db, baidu);

        assert!(manager.db_ref().list_tasks().unwrap().is_empty());

        let done_task = make_stub_task("done_only", TaskStage::Completed, tmp.path());
        manager.db_ref().upsert_task(&done_task).unwrap();
        assert_eq!(manager.list_tasks().unwrap().len(), 1);

        let removed = manager.clear_completed().unwrap();
        assert_eq!(removed, 1);
        assert!(manager.list_tasks().unwrap().is_empty());

        manager.emit_all_tasks_snapshot();
        let ev = manager.build_all_tasks_snapshot_event();
        assert_eq!(ev.tasks.as_ref().map(Vec::len), Some(0));
        assert!(!matches!(
            ev.task.stage,
            TaskStage::Completed | TaskStage::NeedPassword | TaskStage::NeedBaiduLogin
        ));
        let json = serde_json::to_value(&ev).unwrap();
        assert_eq!(json.get("tasks"), Some(&serde_json::json!([])));

        let paused_task = make_stub_task("cancel_only", TaskStage::Paused, tmp.path());
        manager.db_ref().upsert_task(&paused_task).unwrap();
        manager.cancel_task("cancel_only").unwrap();
        assert!(manager.list_tasks().unwrap().is_empty());

        let ev_after_cancel = manager.build_all_tasks_snapshot_event();
        assert_eq!(ev_after_cancel.tasks.as_ref().map(Vec::len), Some(0));
    }

    #[tokio::test]
    async fn dynamic_set_max_concurrency_clamps_and_hot_reloads_semaphore() {
        use std::sync::atomic::AtomicUsize;

        let db = Database::new_in_memory().unwrap();
        let baidu = BaiduService::new(db.clone()).unwrap();
        let manager = PipelineManager::new(db, baidu);

        manager.set_max_concurrency(0);
        assert_eq!(manager.max_concurrency(), 1);
        manager.set_max_concurrency(99);
        assert_eq!(manager.max_concurrency(), 3);
        manager.set_max_concurrency(1);
        assert_eq!(manager.max_concurrency(), 1);

        let sem = manager.get_semaphore();
        let held = Arc::clone(&sem).acquire_owned().await.unwrap();

        let acquired = Arc::new(AtomicUsize::new(0));
        let mut join_handles = Vec::new();
        for _ in 0..2 {
            let sem_c = Arc::clone(&sem);
            let acq_c = Arc::clone(&acquired);
            join_handles.push(tokio::spawn(async move {
                let _p = sem_c.acquire_owned().await.unwrap();
                acq_c.fetch_add(1, Ordering::SeqCst);
            }));
        }

        tokio::time::sleep(Duration::from_millis(20)).await;
        assert_eq!(acquired.load(Ordering::SeqCst), 0);

        // Hot-reload concurrency 1 -> 3 while `held` is still active: both waiters must wake up!
        manager.set_max_concurrency(3);
        assert_eq!(manager.max_concurrency(), 3);

        for h in join_handles {
            tokio::time::timeout(Duration::from_millis(500), h)
                .await
                .expect("waiter should wake immediately on set_max_concurrency(3)")
                .unwrap();
        }
        assert_eq!(acquired.load(Ordering::SeqCst), 2);
        drop(held);

        manager.set_max_concurrency(2);
        assert_eq!(manager.max_concurrency(), 2);
        assert_eq!(manager.get_semaphore().available_permits(), 2);
    }

    #[tokio::test]
    async fn bump_task_priority_transitions_paused_failed_and_preempts_freed_slot() {
        let tmp = TempDir::new().expect("tempdir");
        let db = Database::new_in_memory().unwrap();
        let baidu = BaiduService::new(db.clone()).unwrap();
        let manager = PipelineManager::new(db, baidu);
        manager.set_max_concurrency(1);

        // Hold the sole download slot so spawned runners park cleanly before touching Baidu OAuth
        let held_slot = manager.get_semaphore().acquire_owned().await.unwrap();

        manager
            .db_ref()
            .upsert_task(&make_stub_task("t_queued", TaskStage::Paused, tmp.path()))
            .unwrap();
        manager
            .db_ref()
            .upsert_task(&make_stub_task("t_paused", TaskStage::Paused, tmp.path()))
            .unwrap();
        manager
            .db_ref()
            .upsert_task(&make_stub_task("t_failed", TaskStage::Failed, tmp.path()))
            .unwrap();
        manager
            .db_ref()
            .upsert_task(&make_stub_task("t_done", TaskStage::Completed, tmp.path()))
            .unwrap();

        manager.resume_task("t_queued").unwrap();

        let bumped = manager
            .bump_task_priority(&[
                "t_paused".to_string(),
                "t_failed".to_string(),
                "t_paused".to_string(),
                "t_done".to_string(),
            ])
            .unwrap();
        assert_eq!(bumped, 2);

        for id in ["t_paused", "t_failed"] {
            let reloaded = manager.get_task(id).unwrap().unwrap();
            assert_eq!(reloaded.stage, TaskStage::Queued);
            assert_eq!(reloaded.error_detail, None);
            assert_eq!(reloaded.message, "已插队置顶，优先等待下载通道...");
        }

        let bumped_queued = manager
            .bump_task_priority(&["t_queued".to_string()])
            .unwrap();
        assert_eq!(bumped_queued, 1);
        assert_eq!(
            manager.get_task("t_queued").unwrap().unwrap().message,
            "已插队置顶，优先等待下载通道..."
        );

        for id in ["t_queued", "t_paused", "t_failed"] {
            manager.cancel_task(id).unwrap();
        }
        drop(held_slot);
        tokio::task::yield_now().await;

        // Verify priority waiter grabs the next freed slot ahead of an already-waiting non-priority task
        let slot = manager.get_semaphore().acquire_owned().await.unwrap();
        let order: Arc<Mutex<Vec<&'static str>>> = Arc::new(Mutex::new(Vec::new()));

        {
            let mut gens = manager.inner.runner_generations.lock().unwrap();
            let mut waiting = manager.inner.waiting_tasks.lock().unwrap();
            gens.insert("w_normal".to_string(), 101);
            waiting.insert("w_normal".to_string(), 101);
        }
        let mgr_norm = manager.clone();
        let ord_norm = Arc::clone(&order);
        let h_norm = tokio::spawn(async move {
            if let Some(p) = mgr_norm.acquire_download_permit("w_normal", 101).await {
                ord_norm.lock().unwrap().push("normal");
                drop(p);
            }
        });

        // Let non-priority waiter finish its 35ms yield and park at the front of the semaphore queue
        tokio::time::sleep(Duration::from_millis(55)).await;

        {
            let mut gens = manager.inner.runner_generations.lock().unwrap();
            let mut waiting = manager.inner.waiting_tasks.lock().unwrap();
            let mut prio = manager.inner.priority_ids.lock().unwrap();
            gens.insert("w_prio".to_string(), 102);
            waiting.insert("w_prio".to_string(), 102);
            prio.insert("w_prio".to_string(), 99);
        }
        let mgr_prio = manager.clone();
        let ord_prio = Arc::clone(&order);
        let h_prio = tokio::spawn(async move {
            if let Some(p) = mgr_prio.acquire_download_permit("w_prio", 102).await {
                ord_prio.lock().unwrap().push("priority");
                drop(p);
            }
        });

        tokio::time::sleep(Duration::from_millis(10)).await;
        drop(slot);

        h_prio.await.unwrap();
        h_norm.await.unwrap();
        assert_eq!(*order.lock().unwrap(), vec!["priority", "normal"]);
    }
}
