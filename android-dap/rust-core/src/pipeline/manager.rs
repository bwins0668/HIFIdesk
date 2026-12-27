use std::collections::{HashMap, HashSet};
use std::fs;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use chrono::Utc;
use futures_util::stream::{self, StreamExt};
use tokio::sync::{Notify, Semaphore};
use tracing::{error, info, warn};
use url::Url;
use uuid::Uuid;

use crate::baidu::transfer::TransferOutcome;
use crate::baidu::BaiduService;
use crate::db::Database;
use crate::error::{AppError, AppResult};
use crate::models::{
    emit_event, DownloadTask, EnqueueTaskRequest, EventSink, NoopEventSink, PipelineUpdatedEvent,
    TaskStage,
};
use crate::pipeline::downloader::{
    check_disk_space_for_download, download_files_resumable_with_refresh,
    get_available_disk_space, DownloadCandidate, DownloadFileSpec, DownloadOutcome, TaskControl,
    MIN_PRE_TRANSFER_FREE_BYTES,
};
use crate::pipeline::extractor::{
    discover_archive_groups, extract_and_organize, sanitize_archive_password, ExtractionOptions,
};

pub const PIPELINE_UPDATED_EVENT: &str = "pipeline:updated";

/// Maximum time to wait for a cancelled download/extract worker to exit before removing temp files.
const CANCEL_AWAIT_TIMEOUT: Duration = Duration::from_secs(5);

/// Bounded timeout (4 seconds) awaiting post-extraction `cover.jpg` download/save
/// BEFORE `import_hook(output_dir)` scans the extracted album into SQLite.
pub const COVER_SAVE_TIMEOUT: Duration = Duration::from_secs(4);

/// Callback invoked after an album finishes extracting and passes audio verification,
/// scanning the extracted folder directly into the user's MicroSD/Internal `/Music` library.
pub type AlbumImportHook = Arc<dyn Fn(PathBuf) -> AppResult<()> + Send + Sync>;

/// Synchronous post-extract cover hook `(cover_url, output_dir)` (awaited via `spawn_blocking`
/// up to `COVER_SAVE_TIMEOUT` before `import_hook` runs).
pub type CoverSaveHook = Arc<dyn Fn(String, PathBuf) + Send + Sync>;

/// Boxed future returned by [`AsyncCoverSaveHook`].
pub type BoxCoverSaveFuture = Pin<Box<dyn Future<Output = AppResult<()>> + Send + 'static>>;

/// Awaited asynchronous post-extract cover hook `(cover_url, output_dir) -> Future<AppResult<()>>`.
/// When registered, `run_local_extraction_stage` awaits this future (bounded by 4s
/// `COVER_SAVE_TIMEOUT`) BEFORE invoking `import_hook(output_dir)`, guaranteeing `cover.jpg`
/// is already present on disk when SQLite indexes the newly imported album.
pub type AsyncCoverSaveHook = Arc<dyn Fn(String, PathBuf) -> BoxCoverSaveFuture + Send + Sync>;

struct ActiveTaskEntry {
    control: Arc<TaskControl>,
    finished: Arc<(Mutex<bool>, Condvar)>,
    done_notify: Arc<Notify>,
}

impl ActiveTaskEntry {
    fn new(control: Arc<TaskControl>) -> Self {
        Self {
            control,
            finished: Arc::new((Mutex::new(false), Condvar::new())),
            done_notify: Arc::new(Notify::new()),
        }
    }

    fn mark_finished(&self) {
        if let Ok(mut done) = self.finished.0.lock() {
            *done = true;
            self.finished.1.notify_all();
        }
        self.done_notify.notify_waiters();
    }

    fn wait_finished_sync(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let Ok(mut done) = self.finished.0.lock() else {
            return false;
        };
        while !*done {
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            let wait_res = self.finished.1.wait_timeout(done, deadline - now);
            match wait_res {
                Ok((guard, _)) => done = guard,
                Err(_) => return false,
            }
        }
        true
    }

    async fn wait_finished_async(&self, timeout: Duration) -> bool {
        let check_done = || self.finished.0.lock().map(|g| *g).unwrap_or(true);
        if check_done() {
            return true;
        }
        let notified = self.done_notify.notified();
        if check_done() {
            return true;
        }
        tokio::time::timeout(timeout, notified).await.is_ok()
    }
}

struct ActiveTaskGuard {
    inner: Arc<PipelineInner>,
    task_id: String,
    entry: Arc<ActiveTaskEntry>,
}

impl Drop for ActiveTaskGuard {
    fn drop(&mut self) {
        if let Ok(mut map) = self.inner.active_tasks.lock() {
            if map
                .get(&self.task_id)
                .is_some_and(|cur| Arc::ptr_eq(cur, &self.entry))
            {
                map.remove(&self.task_id);
            }
        }
        self.entry.mark_finished();
    }
}

struct PipelineInner {
    db: Database,
    baidu: BaiduService,
    event_sink: Mutex<Arc<dyn EventSink>>,
    native_lib_dir: Mutex<Option<PathBuf>>,
    runtime_handle: Mutex<Option<tokio::runtime::Handle>>,
    import_hook: Mutex<Option<AlbumImportHook>>,
    cover_hook: Mutex<Option<CoverSaveHook>>,
    async_cover_hook: Mutex<Option<AsyncCoverSaveHook>>,
    active_tasks: Mutex<HashMap<String, Arc<ActiveTaskEntry>>>,
    /// Strict 4GB RAM concurrency cap: max 1 active download simultaneously.
    download_sem: Arc<Semaphore>,
    /// Strict 4GB RAM concurrency cap: max 1 active extraction simultaneously.
    extract_sem: Arc<Semaphore>,
}

/// Persistent download, verification, Android W^X-safe dual-engine extraction,
/// cloud cleanup, and local MicroSD/Internal library import pipeline manager.
#[derive(Clone)]
pub struct PipelineManager {
    inner: Arc<PipelineInner>,
}

impl PipelineManager {
    pub fn new(db: Database, baidu: BaiduService) -> Self {
        Self::with_event_sink(db, baidu, Arc::new(NoopEventSink))
    }

    pub fn with_event_sink(
        db: Database,
        baidu: BaiduService,
        event_sink: Arc<dyn EventSink>,
    ) -> Self {
        let rt_handle = tokio::runtime::Handle::try_current().ok();
        let manager = Self {
            inner: Arc::new(PipelineInner {
                db,
                baidu,
                event_sink: Mutex::new(event_sink),
                native_lib_dir: Mutex::new(None),
                runtime_handle: Mutex::new(rt_handle),
                import_hook: Mutex::new(None),
                cover_hook: Mutex::new(None),
                async_cover_hook: Mutex::new(None),
                active_tasks: Mutex::new(HashMap::new()),
                download_sem: Arc::new(Semaphore::new(1)),
                extract_sem: Arc::new(Semaphore::new(1)),
            }),
        };

        manager.recover_interrupted_tasks();
        manager
    }

    pub fn set_event_sink(&self, sink: Arc<dyn EventSink>) {
        if let Ok(mut guard) = self.inner.event_sink.lock() {
            *guard = sink;
        }
    }

    /// Set Android `ApplicationInfo.nativeLibraryDir` so `extractor` locates `lib7zz.so`.
    pub fn set_native_lib_dir(&self, dir: PathBuf) {
        if let Ok(mut guard) = self.inner.native_lib_dir.lock() {
            *guard = Some(dir);
        }
    }

    /// Register a Tokio runtime handle so synchronous JNI entrypoints can spawn tasks safely.
    pub fn set_runtime_handle(&self, handle: tokio::runtime::Handle) {
        if let Ok(mut guard) = self.inner.runtime_handle.lock() {
            *guard = Some(handle);
        }
    }

    pub fn set_import_hook(&self, hook: AlbumImportHook) {
        if let Ok(mut guard) = self.inner.import_hook.lock() {
            *guard = Some(hook);
        }
    }

    pub fn set_cover_hook(&self, hook: CoverSaveHook) {
        if let Ok(mut guard) = self.inner.cover_hook.lock() {
            *guard = Some(hook);
        }
    }

    /// Register an awaited asynchronous cover save hook (`(cover_url, output_dir) -> BoxCoverSaveFuture`)
    /// that completes (up to 4s `COVER_SAVE_TIMEOUT`) BEFORE `import_hook(output_dir)` scans SQLite.
    pub fn set_async_cover_hook(&self, hook: AsyncCoverSaveHook) {
        if let Ok(mut guard) = self.inner.async_cover_hook.lock() {
            *guard = Some(hook);
        }
    }

    /// Ergonomic helper wrapping any `Fn(String, PathBuf) -> Future<Output = AppResult<()>>`
    /// into [`AsyncCoverSaveHook`] without manual `Box::pin` boilerplate at call sites.
    pub fn set_async_cover_hook_fn<F, Fut>(&self, hook: F)
    where
        F: Fn(String, PathBuf) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = AppResult<()>> + Send + 'static,
    {
        self.set_async_cover_hook(Arc::new(move |cover_url, output_dir| {
            Box::pin(hook(cover_url, output_dir))
        }));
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
            imported_album_ids: Vec::new(),
            created_at: now,
            updated_at: now,
        };

        self.inner.db.upsert_task(&task)?;
        self.emit_full_list_updated(&task);
        self.spawn_task_runner(task_id);
        Ok(task)
    }

    pub fn pause_all(&self) -> AppResult<u32> {
        let tasks = self.inner.db.list_tasks()?;
        let mut count = 0u32;
        let mut last_touched: Option<DownloadTask> = None;
        for t in tasks {
            if matches!(
                t.stage,
                TaskStage::Queued
                    | TaskStage::Parsing
                    | TaskStage::Transferring
                    | TaskStage::FetchingLink
                    | TaskStage::Downloading
            ) {
                if self.pause_task(&t.id).is_ok() {
                    count += 1;
                    last_touched = self.inner.db.get_task(&t.id).ok().flatten().or(Some(t));
                }
            }
        }
        if let Some(ref anchor) = last_touched {
            self.emit_full_list_updated(anchor);
        } else if let Ok(all) = self.inner.db.list_tasks() {
            if let Some(first) = all.first() {
                self.emit_full_list_updated(first);
            }
        }
        Ok(count)
    }

    pub fn resume_all(&self) -> AppResult<u32> {
        let tasks = self.inner.db.list_tasks()?;
        let mut count = 0u32;
        let mut last_touched: Option<DownloadTask> = None;
        for t in tasks {
            if matches!(
                t.stage,
                TaskStage::Paused | TaskStage::Failed | TaskStage::NeedBaiduLogin
            ) {
                if self.resume_task(&t.id).is_ok() {
                    count += 1;
                    last_touched = self.inner.db.get_task(&t.id).ok().flatten().or(Some(t));
                }
            }
        }
        if let Some(ref anchor) = last_touched {
            self.emit_full_list_updated(anchor);
        } else if let Ok(all) = self.inner.db.list_tasks() {
            if let Some(first) = all.first() {
                self.emit_full_list_updated(first);
            }
        }
        Ok(count)
    }

    pub fn list_tasks(&self) -> AppResult<Vec<DownloadTask>> {
        let mut tasks = self.inner.db.list_tasks()?;
        for task in &mut tasks {
            self.enrich_task_in_place(task);
        }
        Ok(tasks)
    }

    pub fn get_task(&self, task_id: &str) -> AppResult<Option<DownloadTask>> {
        let mut task = self.inner.db.get_task(task_id)?;
        if let Some(ref mut t) = task {
            self.enrich_task_in_place(t);
        }
        Ok(task)
    }

    fn enrich_task_in_place(&self, task: &mut DownloadTask) {
        normalize_task_output_dir_in_place(task);
        if task.stage == TaskStage::Completed && task.imported_album_ids.is_empty() {
            if let Some(out_dir) = task.output_dir.clone() {
                let trimmed = out_dir.trim();
                if !trimmed.is_empty() {
                    let (resolved_dir, ids) =
                        self.resolve_imported_albums_for_dir(Path::new(trimmed));
                    if !ids.is_empty() {
                        task.imported_album_ids = ids;
                    }
                    if let Some(dir) = resolved_dir {
                        task.output_dir = Some(dir);
                    }
                }
            }
        }
    }

    pub fn pause_task(&self, task_id: &str) -> AppResult<()> {
        if let Ok(mut tasks) = self.inner.active_tasks.lock() {
            if let Some(entry) = tasks.get(task_id) {
                entry.control.pause();
            }
            tasks.remove(task_id);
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

        if let Ok(mut tasks) = self.inner.active_tasks.lock() {
            if let Some(entry) = tasks.get(task_id) {
                if !entry.control.is_paused() && !entry.control.is_cancelled() {
                    return Ok(());
                }
            }
            if let Some(old_entry) = tasks.remove(task_id) {
                old_entry.control.pause();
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

        // Cancel and await previous worker before starting a fresh retry runner
        self.cancel_and_await_task_sync(task_id);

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
        self.delete_task_with_files(task_id, false)
    }

    fn take_and_cancel_active(&self, task_id: &str) -> Option<Arc<ActiveTaskEntry>> {
        let entry = self
            .inner
            .active_tasks
            .lock()
            .ok()
            .and_then(|mut map| map.remove(task_id));
        if let Some(ref e) = entry {
            e.control.cancel();
        }
        entry
    }

    fn cancel_and_await_task_sync(&self, task_id: &str) {
        if let Some(entry) = self.take_and_cancel_active(task_id) {
            let finished = if tokio::runtime::Handle::try_current()
                .map(|h| h.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread)
                .unwrap_or(false)
            {
                tokio::task::block_in_place(|| entry.wait_finished_sync(CANCEL_AWAIT_TIMEOUT))
            } else {
                entry.wait_finished_sync(CANCEL_AWAIT_TIMEOUT)
            };
            if !finished {
                warn!(
                    "Timed out after {:?} waiting for cancelled task {} worker to exit before cleanup",
                    CANCEL_AWAIT_TIMEOUT, task_id
                );
            }
        }
    }

    async fn cancel_and_await_task_async(&self, task_id: &str) {
        if let Some(entry) = self.take_and_cancel_active(task_id) {
            if !entry.wait_finished_async(CANCEL_AWAIT_TIMEOUT).await {
                warn!(
                    "Timed out after {:?} waiting for cancelled task {} worker to exit before cleanup",
                    CANCEL_AWAIT_TIMEOUT, task_id
                );
            }
        }
    }

    fn finish_delete_task_after_cancel(
        &self,
        task_id: &str,
        delete_output_files: bool,
    ) -> AppResult<()> {
        let existing = self.inner.db.get_task(task_id)?;
        self.inner.db.delete_task(task_id)?;

        if let Some(task) = existing {
            let work_dir = task_work_dir(&task);
            if work_dir.exists() {
                let _ = fs::remove_dir_all(&work_dir);
            }

            if delete_output_files {
                if let Some(ref raw_out) = task.output_dir {
                    let trimmed_out = raw_out.trim();
                    if !trimmed_out.is_empty() {
                        let out_path = normalize_output_dir_path(Path::new(trimmed_out));
                        let target_root = normalize_output_dir_path(Path::new(task.target_dir.trim()));
                        if is_safe_deletable_output_dir(&out_path, &target_root) {
                            let _ = self.prune_local_albums_under(&out_path);
                            if out_path.exists() {
                                let _ = fs::remove_dir_all(&out_path);
                            }
                            prune_empty_ancestors_up_to(&out_path, &target_root);
                        } else {
                            warn!(
                                "Skipped deleting unsafe output_dir {} (target_root={})",
                                out_path.display(),
                                target_root.display()
                            );
                        }
                    }
                }
            }

            if let Some(cloud_dir) = task.cloud_temp_path.clone() {
                let normalized_dir = self
                    .inner
                    .baidu
                    .oauth()
                    .normalize_cloud_temp_path(&cloud_dir);
                let baidu = self.inner.baidu.clone();
                self.spawn_background(async move {
                    let _ = baidu.delete_cloud_paths(&[normalized_dir]).await;
                });
            }

            let mut deleted_snapshot = task;
            deleted_snapshot.stage = TaskStage::Failed;
            deleted_snapshot.message = if delete_output_files {
                "任务及本地输出文件已移除".to_string()
            } else {
                "任务已取消并移除".to_string()
            };
            self.emit_full_list_updated(&deleted_snapshot);
        }

        Ok(())
    }

    /// Remove a pipeline task from SQLite after cancelling AND awaiting any active download or
    /// extraction worker BEFORE deleting staging `.part` archives + Baidu cloud temp dir.
    /// When `delete_output_files` is `true`, safely deletes the task's extracted `output_dir`
    /// and prunes matching SQLite `local_albums` entries without ever deleting root `target_dir`.
    pub fn delete_task_with_files(
        &self,
        task_id: &str,
        delete_output_files: bool,
    ) -> AppResult<()> {
        self.cancel_and_await_task_sync(task_id);
        self.finish_delete_task_after_cancel(task_id, delete_output_files)
    }

    /// Non-blocking async variant of [`Self::delete_task_with_files`] that awaits active worker
    /// termination cleanly on Tokio before deleting `.part` and temp directories.
    pub async fn delete_task_with_files_async(
        &self,
        task_id: &str,
        delete_output_files: bool,
    ) -> AppResult<()> {
        self.cancel_and_await_task_async(task_id).await;
        self.finish_delete_task_after_cancel(task_id, delete_output_files)
    }

    /// Supply a manual archive password for a task paused in `TaskStage::NeedPassword`,
    /// preserving already-downloaded archives and resuming directly at `Extracting`.
    pub fn submit_manual_password(&self, task_id: &str, password: String) -> AppResult<()> {
        let mut task = self
            .inner
            .db
            .get_task(task_id)?
            .ok_or_else(|| AppError::NotFound(format!("任务不存在: {task_id}")))?;

        let clean_pwd = sanitize_archive_password(&password);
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
        let completed_tasks: Vec<DownloadTask> = self
            .inner
            .db
            .list_tasks()
            .ok()
            .map(|list| {
                list.into_iter()
                    .filter(|t| t.stage == TaskStage::Completed)
                    .collect()
            })
            .unwrap_or_default();
        let last_completed = completed_tasks.first().cloned();
        let removed = self.inner.db.clear_completed_tasks()?;
        for task in &completed_tasks {
            let work_dir = task_work_dir(task);
            if work_dir.exists() {
                if let Err(e) = fs::remove_dir_all(&work_dir) {
                    warn!(
                        "Non-fatal failure removing work_dir {} during clear_completed: {e}",
                        work_dir.display()
                    );
                }
            }
        }
        if removed > 0 {
            if let Ok(tasks) = self.inner.db.list_tasks() {
                if let Some(first) = tasks.first() {
                    self.emit_full_list_updated(first);
                } else if let Some(ref anchor) = last_completed {
                    self.emit_full_list_updated(anchor);
                }
            }
        }
        Ok(removed)
    }

    /// Remove orphaned `_hiresdesk_dl_<id>` working directories across `roots` whose `<id>`
    /// does not correspond to an active, paused, or password-waiting task in SQLite.
    pub fn sweep_orphan_work_dirs(&self, roots: &[PathBuf]) -> usize {
        let mut kept_ids: HashSet<String> = match self.inner.db.list_tasks() {
            Ok(tasks) => tasks
                .into_iter()
                .filter(|t| {
                    matches!(
                        t.stage,
                        TaskStage::Queued
                            | TaskStage::Parsing
                            | TaskStage::Transferring
                            | TaskStage::FetchingLink
                            | TaskStage::Downloading
                            | TaskStage::Verifying
                            | TaskStage::Extracting
                            | TaskStage::Importing
                            | TaskStage::Cleaning
                            | TaskStage::Paused
                            | TaskStage::NeedPassword
                    )
                })
                .map(|t| t.id)
                .collect(),
            Err(err) => {
                warn!("sweep_orphan_work_dirs skipped: failed reading SQLite tasks: {err}");
                return 0;
            }
        };

        if let Ok(active) = self.inner.active_tasks.lock() {
            for id in active.keys() {
                kept_ids.insert(id.clone());
            }
        }

        let mut visited_roots: HashSet<String> = HashSet::new();
        let mut removed = 0usize;

        for root in roots {
            if !root.is_dir() {
                continue;
            }
            let root_key = fs::canonicalize(root)
                .map(|p| path_comparison_key(&p))
                .unwrap_or_else(|_| path_comparison_key(root));
            if !visited_roots.insert(root_key) {
                continue;
            }

            let Ok(entries) = fs::read_dir(root) else {
                continue;
            };
            for entry in entries.flatten() {
                let Ok(ft) = entry.file_type() else {
                    continue;
                };
                if !ft.is_dir() || ft.is_symlink() {
                    continue;
                }
                let path = entry.path();
                let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                    continue;
                };
                let Some(task_id) = name.strip_prefix("_hiresdesk_dl_") else {
                    continue;
                };
                if task_id.is_empty() || !kept_ids.contains(task_id) {
                    if fs::remove_dir_all(&path).is_ok() {
                        info!("Swept orphan pipeline work_dir: {}", path.display());
                        removed += 1;
                    }
                }
            }
        }

        removed
    }

    /// Execute ONLY the local extraction + import + cleanup phases under the 1-slot
    /// extraction semaphore (`max 1 active extraction` for 4GB RAM).
    pub async fn run_local_extraction_stage(&self, task_id: &str) -> AppResult<DownloadTask> {
        self.run_local_extraction_stage_with_control(task_id, None)
            .await
    }

    async fn run_local_extraction_stage_with_control(
        &self,
        task_id: &str,
        control: Option<Arc<TaskControl>>,
    ) -> AppResult<DownloadTask> {
        let is_cancelled = || control.as_ref().is_some_and(|c| c.is_cancelled());

        let _extract_permit = self
            .inner
            .extract_sem
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| AppError::Internal("解压并发信号量已关闭".to_string()))?;

        if is_cancelled() {
            return Err(AppError::Cancelled);
        }

        let mut task = self
            .inner
            .db
            .get_task(task_id)?
            .ok_or_else(|| AppError::NotFound(format!("任务不存在: {task_id}")))?;

        let settings = self.inner.db.get_settings()?;
        let work_dir = task_work_dir(&task);
        let native_lib_dir = self
            .inner
            .native_lib_dir
            .lock()
            .ok()
            .and_then(|g| g.clone());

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
                t.message = "检测到裸音频文件，跳过解压直接归档入库...".to_string();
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

        let cancel_flag = control
            .as_ref()
            .map(|c| Arc::new(AtomicBool::new(c.is_cancelled())));
        let cancel_watcher = match (control.as_ref(), cancel_flag.as_ref()) {
            (Some(ctrl), Some(flag)) => {
                let ctrl_w = Arc::clone(ctrl);
                let flag_w = Arc::clone(flag);
                Some(tokio::spawn(async move {
                    loop {
                        let notified = ctrl_w.notified();
                        if ctrl_w.is_cancelled() {
                            flag_w.store(true, Ordering::SeqCst);
                            break;
                        }
                        tokio::select! {
                            _ = notified => {}
                            _ = tokio::time::sleep(Duration::from_millis(40)) => {}
                        }
                    }
                }))
            }
            _ => None,
        };

        let opts = ExtractionOptions {
            archive_dir: work_dir.clone(),
            target_root_dir: PathBuf::from(&task.target_dir),
            folder_template: settings.folder_template.clone(),
            artist: task.artist.clone(),
            album: task.album_title.clone(),
            format_badge: task.format_badge.clone(),
            password: task.unzip_password.clone(),
            auto_delete_archives: settings.auto_delete_archives,
            native_lib_dir,
            selected_track_names: task.selected_track_names.clone(),
            merge_existing_output: is_partial_selection,
            cancel_flag,
        };

        let mgr_progress = self.clone();
        let task_snap_base = task.clone();
        let last_pct = Arc::new(Mutex::new((
            -1.0_f64,
            Instant::now() - Duration::from_secs(5),
        )));

        let extract_join = tokio::task::spawn_blocking(move || {
            let mut cur = task_snap_base;
            extract_and_organize(&opts, |pct, msg| {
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
            })
        })
        .await;
        if let Some(watcher) = cancel_watcher {
            watcher.abort();
        }
        let extract_res =
            extract_join.map_err(|e| AppError::Internal(format!("解压线程异常退出: {e}")))?;

        let extraction = match extract_res {
            Ok(res) => res,
            Err(AppError::Cancelled) => return Err(AppError::Cancelled),
            Err(AppError::WrongArchivePassword(detail)) | Err(AppError::NeedPassword(detail)) => {
                if is_cancelled() {
                    return Err(AppError::Cancelled);
                }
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
                if is_cancelled() {
                    return Err(AppError::Cancelled);
                }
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

        if is_cancelled() {
            return Err(AppError::Cancelled);
        }

        let output_dir = normalize_output_dir_path(&extraction.output_dir);

        // Awaited post-extract cover save (bounded to 4s `COVER_SAVE_TIMEOUT`) BEFORE library scan
        // so `cover.jpg` is ALREADY written inside `output_dir` when `import_hook` indexes SQLite!
        let cover_url_trimmed = task.cover_url.trim().to_string();
        if !cover_url_trimmed.is_empty() {
            let async_cover_opt = self
                .inner
                .async_cover_hook
                .lock()
                .ok()
                .and_then(|g| g.clone());
            if let Some(async_hook) = async_cover_opt {
                let fut = async_hook(cover_url_trimmed, output_dir.clone());
                match tokio::time::timeout(COVER_SAVE_TIMEOUT, fut).await {
                    Ok(Ok(())) => {
                        info!(
                            "Awaited cover.jpg save completed before SQLite import: {}",
                            output_dir.display()
                        );
                    }
                    Ok(Err(err)) => {
                        warn!(
                            "Post-extract async cover hook skipped for {}: {err}",
                            output_dir.display()
                        );
                    }
                    Err(_) => {
                        warn!(
                            "Post-extract async cover hook timed out after {:?} for {}; proceeding to import",
                            COVER_SAVE_TIMEOUT,
                            output_dir.display()
                        );
                    }
                }
            } else {
                let cover_hook_opt = self.inner.cover_hook.lock().ok().and_then(|g| g.clone());
                if let Some(cover_hook) = cover_hook_opt {
                    let dir_for_cover = output_dir.clone();
                    if tokio::time::timeout(
                        COVER_SAVE_TIMEOUT,
                        tokio::task::spawn_blocking(move || {
                            cover_hook(cover_url_trimmed, dir_for_cover)
                        }),
                    )
                    .await
                    .is_err()
                    {
                        warn!(
                            "Post-extract sync cover hook timed out after {:?} for {}",
                            COVER_SAVE_TIMEOUT,
                            output_dir.display()
                        );
                    }
                }
            }
        }

        if is_cancelled() {
            return Err(AppError::Cancelled);
        }

        let normalized_output_dir_str = output_dir.to_string_lossy().into_owned();
        self.update_task(&mut task, |t| {
            t.output_dir = Some(normalized_output_dir_str.clone());
            t.stage = TaskStage::Importing;
            t.progress = 95.0;
            t.message = format!(
                "解压完成（{} 个音频文件），正在导入本地曲库...",
                extraction.audio_file_count
            );
        })?;

        // Scan directly into user's MicroSD/Internal `/Music` library via registered import_hook
        let hook_opt = self.inner.import_hook.lock().ok().and_then(|g| g.clone());
        if let Some(hook) = hook_opt {
            let dir_for_hook = output_dir.clone();
            let hook_res = tokio::task::spawn_blocking(move || hook(dir_for_hook)).await;
            match hook_res {
                Ok(Ok(())) => {
                    info!(
                        "Auto-imported extracted album into library: {}",
                        output_dir.display()
                    );
                }
                Ok(Err(e)) => {
                    warn!(
                        "Library auto-import hook returned warning for {}: {e}",
                        output_dir.display()
                    );
                }
                Err(e) => {
                    warn!("Library auto-import task join error: {e}");
                }
            }
        }

        // Exact imported album resolution: match the exact `folder_path` and `LocalAlbum.id`s
        // stored in SQLite `local_albums` (handling `/sdcard` <-> `/storage/emulated/0` symlinks
        // and multi-disc `CD1`/`CD2` subdirectories) and propagate top-level `cover.jpg` to child discs.
        let (resolved_dir_opt, imported_album_ids) =
            self.resolve_imported_albums_for_dir(&output_dir);
        let resolved_output_dir_str = resolved_dir_opt.unwrap_or(normalized_output_dir_str);

        self.update_task(&mut task, |t| {
            t.output_dir = Some(resolved_output_dir_str.clone());
            t.imported_album_ids = imported_album_ids.clone();
            t.stage = TaskStage::Cleaning;
            t.progress = 98.0;
            t.message = "正在整理入库...".to_string();
        })?;

        if settings.auto_delete_archives && work_dir.exists() {
            if let Err(e) = fs::remove_dir_all(&work_dir) {
                warn!(
                    "Non-fatal failure removing completed task work_dir {}: {e}",
                    work_dir.display()
                );
            }
        }

        if settings.auto_clean_cloud_temp {
            if let Some(ref cloud_dir) = task.cloud_temp_path {
                let normalized_dir = self
                    .inner
                    .baidu
                    .oauth()
                    .normalize_cloud_temp_path(cloud_dir);
                if let Err(e) = self
                    .inner
                    .baidu
                    .delete_cloud_paths(&[normalized_dir])
                    .await
                {
                    warn!("Non-fatal failure cleaning Baidu cloud temp dir {cloud_dir}: {e}");
                }
            }
        }

        self.update_task(&mut task, |t| {
            t.stage = TaskStage::Completed;
            t.progress = 100.0;
            t.speed_bytes_per_sec = 0;
            t.eta_seconds = Some(0);
            t.error_detail = None;
            t.message = format!(
                "完成！已整理并入库 {} 个音频文件",
                extraction.audio_file_count
            );
        })?;

        Ok(task)
    }

    fn spawn_background<F>(&self, fut: F)
    where
        F: std::future::Future<Output = ()> + Send + 'static,
    {
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(fut);
            return;
        }
        if let Ok(guard) = self.inner.runtime_handle.lock() {
            if let Some(ref handle) = *guard {
                handle.spawn(fut);
                return;
            }
        }
        std::thread::spawn(move || {
            if let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                rt.block_on(fut);
            }
        });
    }

    fn spawn_task_runner(&self, task_id: String) {
        let mgr = self.clone();
        self.spawn_background(async move {
            mgr.execute_task(task_id).await;
        });
    }

    async fn execute_task(&self, task_id: String) {
        let control = Arc::new(TaskControl::new());
        let entry = Arc::new(ActiveTaskEntry::new(Arc::clone(&control)));
        if let Ok(mut map) = self.inner.active_tasks.lock() {
            map.insert(task_id.clone(), Arc::clone(&entry));
        }
        let _active_guard = ActiveTaskGuard {
            inner: Arc::clone(&self.inner),
            task_id: task_id.clone(),
            entry,
        };

        let run_result = self.execute_task_inner(&task_id, Arc::clone(&control)).await;

        if let Err(err) = run_result {
            if matches!(err, AppError::Cancelled) || control.is_cancelled() {
                return;
            }
            error!("Pipeline task {task_id} failed: {err}");

            let is_unrecoverable = matches!(
                err,
                AppError::DiskSpaceInsufficient { .. }
                    | AppError::SecurityViolation(_)
                    | AppError::NotFound(_)
                    | AppError::InvalidInput(_)
            );

            if let Ok(Some(mut task)) = self.inner.db.get_task(&task_id) {
                // Free Baidu cloud quota immediately on unrecoverable failures (e.g. insufficient
                // disk space / security violation / empty link), while preserving it for retryable
                // transient network drops.
                if is_unrecoverable {
                    if let Some(cloud_dir) = task.cloud_temp_path.clone() {
                        let normalized_dir = self
                            .inner
                            .baidu
                            .oauth()
                            .normalize_cloud_temp_path(&cloud_dir);
                        let baidu = self.inner.baidu.clone();
                        self.spawn_background(async move {
                            let _ = baidu.delete_cloud_paths(&[normalized_dir]).await;
                        });
                        task.cloud_temp_path = None;
                    }
                }

                if !matches!(
                    task.stage,
                    TaskStage::Paused
                        | TaskStage::NeedPassword
                        | TaskStage::NeedBaiduLogin
                        | TaskStage::Completed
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
        // skip download semaphore and go directly to the 1-slot extraction semaphore!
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
            let _ = self
                .run_local_extraction_stage_with_control(task_id, Some(control))
                .await?;
            return Ok(());
        }

        // Acquire the 1-slot download semaphore (max 1 active download simultaneously for 4GB RAM).
        // Released right before extraction so 1 download + 1 extraction can overlap cleanly!
        let dl_permit = self
            .inner
            .download_sem
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| AppError::Internal("下载并发信号量已关闭".to_string()))?;

        if control.is_cancelled() {
            return Err(AppError::Cancelled);
        }
        if control.is_paused() {
            return Ok(());
        }

        // Stage 1: Parsing & validating Baidu credentials (Zero-AppKey BDUSS or OAuth token)
        self.update_task(&mut task, |t| {
            t.stage = TaskStage::Parsing;
            t.progress = 2.0;
            t.message = "正在验证百度网盘登录凭证与分享链接...".to_string();
        })?;

        if let Err(err) = self.inner.baidu.oauth().ensure_download_auth_ready().await {
            if err.is_baidu_auth() {
                self.update_task(&mut task, |t| {
                    t.stage = TaskStage::NeedBaiduLogin;
                    t.speed_bytes_per_sec = 0;
                    t.eta_seconds = None;
                    t.message = "请先完成百度网盘授权登录后继续".to_string();
                    t.error_detail = Some(err.to_string());
                })?;
                return Ok(());
            }
            return Err(err);
        }

        // Pre-flight POSIX `statvfs` free-space guard BEFORE cloud transfer starts so we never
        // waste Baidu cloud quota or time when MicroSD / internal UFS storage is already full.
        let target_dir_path = PathBuf::from(&task.target_dir);
        if task.total_bytes > 0 {
            check_disk_space_for_download(&target_dir_path, task.total_bytes)?;
        } else {
            let avail_bytes = get_available_disk_space(&target_dir_path)?;
            if avail_bytes < MIN_PRE_TRANSFER_FREE_BYTES {
                return Err(AppError::DiskSpaceInsufficient {
                    required_bytes: MIN_PRE_TRANSFER_FREE_BYTES,
                    available_bytes: avail_bytes,
                });
            }
        }

        let (cloud_temp_dir, is_resume_attempt) = match task.cloud_temp_path.as_deref() {
            Some(existing_raw) if !existing_raw.trim().is_empty() => {
                let normalized = self
                    .inner
                    .baidu
                    .oauth()
                    .normalize_cloud_temp_path(existing_raw);
                let was_migrated = normalized != existing_raw.trim();
                if was_migrated {
                    info!(
                        "Auto-migrated legacy cloud_temp_path for task {}: {} -> {}",
                        task.id, existing_raw, normalized
                    );
                }
                (normalized, !was_migrated)
            }
            _ => (self.inner.baidu.task_cloud_temp_dir(&task.id), false),
        };

        self.update_task(&mut task, |t| {
            t.cloud_temp_path = Some(cloud_temp_dir.clone());
            t.stage = TaskStage::Transferring;
            t.progress = 5.0;
            t.message = "正在转存至百度网盘应用目录...".to_string();
        })?;

        // Stage 2: Pure-Rust PAN_WEB_HTTP transfer
        let mgr_status = self.clone();
        let mut status_snap = task.clone();

        let transfer_res = self
            .inner
            .baidu
            .transfer_share(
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
            .await;

        let transfer_outcome = match transfer_res {
            Ok(outcome) => outcome,
            Err(AppError::NeedBaiduLogin(detail)) | Err(AppError::BaiduAuthRequired(detail)) => {
                self.update_task(&mut task, |t| {
                    t.stage = TaskStage::NeedBaiduLogin;
                    t.speed_bytes_per_sec = 0;
                    t.eta_seconds = None;
                    t.message = "需要登录百度网盘以同步网页凭证，登录后自动继续".to_string();
                    t.error_detail = Some(detail);
                })?;
                return Ok(());
            }
            Err(AppError::NeedCaptcha(detail)) => {
                self.update_task(&mut task, |t| {
                    t.stage = TaskStage::NeedBaiduLogin;
                    t.speed_bytes_per_sec = 0;
                    t.eta_seconds = None;
                    t.message = "百度网盘触发安全验证，请在弹窗完成后点击继续".to_string();
                    t.error_detail = Some(format!("NEED_CAPTCHA: {detail}"));
                })?;
                return Ok(());
            }
            Err(err) => return Err(err),
        };

        let transferred_files = match transfer_outcome {
            TransferOutcome::Transferred {
                files, total_bytes, ..
            } => {
                // Re-check `statvfs` free space against actual transferred size BEFORE downloading
                if total_bytes > 0 {
                    check_disk_space_for_download(&target_dir_path, total_bytes)?;
                }
                self.update_task(&mut task, |t| {
                    t.total_bytes = total_bytes;
                    t.stage = TaskStage::FetchingLink;
                    t.progress = 10.0;
                    t.message = format!(
                        "转存成功（{} 个文件），正在获取 SVIP 高速直链...",
                        files.len()
                    );
                })?;
                files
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

        // Stage 3: Fetch official `dlink` metadata (when OAuth connected) or synthesize from
        // transferred entries (in Zero-AppKey Pure-BDUSS mode) + concurrently locate SVIP P2SP URLs
        let fsids: Vec<u64> = transferred_files.iter().map(|f| f.fs_id).collect();
        let metas = match self.inner.baidu.get_file_metas(&fsids).await {
            Ok(m) if !m.is_empty() => m,
            Ok(_) | Err(_) if self.inner.baidu.oauth().has_web_bduss() => transferred_files
                .iter()
                .map(|f| crate::baidu::oauth::BaiduFileMeta {
                    fs_id: f.fs_id,
                    filename: f.server_filename.clone(),
                    path: f.path.clone(),
                    size: f.size,
                    md5: f.md5.clone(),
                    dlink: None,
                    isdir: f.isdir,
                })
                .collect(),
            Err(err) => return Err(err),
            Ok(empty) => empty,
        };

        let cloud_prefix = format!("{}/", cloud_temp_dir.trim_end_matches('/'));
        let non_dir_metas: Vec<(usize, _)> = metas
            .into_iter()
            .filter(|m| m.isdir == 0)
            .enumerate()
            .collect();

        let baidu_for_locate = self.inner.baidu.clone();
        let mut located_specs: Vec<(usize, DownloadFileSpec)> = stream::iter(non_dir_metas)
            .map(|(idx, meta)| {
                let baidu = baidu_for_locate.clone();
                let prefix = cloud_prefix.clone();
                async move {
                    let located = baidu.locate_file_download_urls(&meta.path).await;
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
                            cloud_path: Some(meta.path),
                            dlink,
                            size: meta.size,
                            md5: meta.md5,
                            candidate_urls,
                        },
                    ))
                }
            })
            .buffer_unordered(4)
            .filter_map(|opt| async move { opt })
            .collect()
            .await;

        located_specs.sort_by_key(|(idx, _)| *idx);
        let specs: Vec<DownloadFileSpec> = located_specs.into_iter().map(|(_, s)| s).collect();

        if specs.is_empty() {
            return Err(AppError::NotFound(
                "百度云端目录中未获取到可下载的文件链接 (dlink)".to_string(),
            ));
        }

        let total_download_bytes: u64 = specs.iter().map(|s| s.size).sum();
        self.update_task(&mut task, |t| {
            t.total_bytes = total_download_bytes;
            t.stage = TaskStage::Downloading;
            t.message = format!("开始 8 线程 SVIP 极速下载 {} 个文件...", specs.len());
        })?;

        // Stage 4: 8-connection resumable download with 64 KiB streaming buffers + Pure-BDUSS
        // `cloud_path` URL refresh callback for HTTP 403/410 expired CDN links.
        let baidu_for_get = self.inner.baidu.clone();
        let baidu_for_ref = self.inner.baidu.clone();
        let baidu_for_url_refresh = self.inner.baidu.clone();
        let mgr_dl = self.clone();
        let mut dl_snap = task.clone();
        let mut last_db_persist = Instant::now();

        let dl_outcome = download_files_resumable_with_refresh(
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
            move |cloud_path| {
                let b = baidu_for_url_refresh.clone();
                async move {
                    let located = b.locate_file_download_urls(&cloud_path).await;
                    Ok(located
                        .into_iter()
                        .map(|u| DownloadCandidate {
                            url: u.url,
                            user_agent: u.user_agent,
                        })
                        .collect())
                }
            },
            move |prog| {
                let pct = if prog.total_bytes > 0 {
                    ((prog.downloaded_bytes as f64 / prog.total_bytes as f64) * 100.0)
                        .clamp(0.0, 100.0)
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
                    dl_snap.message = format!("正在 8 线程下载 {}", prog.current_file);
                }
                dl_snap.updated_at = Utc::now().timestamp();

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
            t.message = "文件完整性校验通过，排队进入解压...".to_string();
        })?;

        // Immediately delete `cloud_temp_path` right after Stage 5 Verification succeeds
        // to free Baidu cloud quota BEFORE slow local extraction begins!
        if let Some(cloud_dir) = task.cloud_temp_path.clone() {
            let trimmed_cloud = cloud_dir.trim();
            if !trimmed_cloud.is_empty() {
                let normalized_dir = self
                    .inner
                    .baidu
                    .oauth()
                    .normalize_cloud_temp_path(trimmed_cloud);
                match self
                    .inner
                    .baidu
                    .delete_cloud_paths(&[normalized_dir.clone()])
                    .await
                {
                    Ok(()) => {
                        info!(
                            "Freed Baidu cloud quota immediately after Stage 5 Verification: {}",
                            normalized_dir
                        );
                        let _ = self.update_task(&mut task, |t| {
                            t.cloud_temp_path = None;
                        });
                    }
                    Err(e) => {
                        warn!(
                            "Non-fatal failure cleaning Baidu cloud temp dir {} after Stage 5 Verification: {e}",
                            normalized_dir
                        );
                    }
                }
            }
        }

        // Release download slot BEFORE acquiring extraction slot so the next queued album
        // can download concurrently while this album extracts (max 1 DL + 1 extract)!
        drop(dl_permit);

        // Stage 6..9: Extract (under 1-slot extract_sem) -> Import -> Clean -> Completed
        let _ = self
            .run_local_extraction_stage_with_control(task_id, Some(control))
            .await?;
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

    fn emit_updated(&self, task: &DownloadTask) {
        if let Ok(guard) = self.inner.event_sink.lock() {
            let payload = PipelineUpdatedEvent {
                task: task.clone(),
                tasks: None,
            };
            emit_event(guard.as_ref(), PIPELINE_UPDATED_EVENT, &payload);
        }
    }

    fn emit_full_list_updated(&self, task: &DownloadTask) {
        if let Ok(guard) = self.inner.event_sink.lock() {
            let mut tasks = self.inner.db.list_tasks().unwrap_or_default();
            for item in &mut tasks {
                self.enrich_task_in_place(item);
            }
            let payload = PipelineUpdatedEvent {
                task: task.clone(),
                tasks: Some(tasks),
            };
            emit_event(guard.as_ref(), PIPELINE_UPDATED_EVENT, &payload);
        }
    }

    /// Resolve the exact `output_dir` string and all imported SQLite `LocalAlbum.id`s under
    /// `output_dir` (propagating top-level `cover.jpg` to child disc folders if needed).
    /// - Single album (`exact_hit` or 1 nested audio folder): returns that album's exact `folder_path`.
    /// - Multi-disc (`CD1` + `CD2`, >= 2 child albums): returns the canonical parent `output_dir`
    ///   prefix matching SQLite so `folderPath.startsWith("$outDir/")` & `delete_task_with_files`
    ///   cover every disc in the box set.
    pub fn resolve_imported_albums_for_dir(
        &self,
        output_dir: &Path,
    ) -> (Option<String>, Vec<String>) {
        let Ok(albums) = self.inner.db.list_local_albums(None, None, false) else {
            return (None, Vec::new());
        };
        if albums.is_empty() {
            return (None, Vec::new());
        }

        let out_norm_key = path_comparison_key(output_dir);
        let out_canon = fs::canonicalize(output_dir).ok();
        let out_canon_key = out_canon.as_ref().map(|p| path_comparison_key(p));
        let top_cover = find_saved_top_cover(output_dir);
        let now = Utc::now().timestamp();

        let mut exact_hit: Option<(String, String)> = None;
        let mut child_hits: Vec<(usize, String, String)> = Vec::new();

        for album in albums {
            let alb_path = Path::new(&album.folder_path);
            let alb_norm_key = path_comparison_key(alb_path);
            let alb_canon_key = fs::canonicalize(alb_path)
                .ok()
                .map(|p| path_comparison_key(&p));

            let is_exact = alb_norm_key == out_norm_key
                || (out_canon_key.is_some() && alb_canon_key == out_canon_key);

            let is_child = !is_exact
                && (is_subpath_key(&alb_norm_key, &out_norm_key)
                    || match (&alb_canon_key, &out_canon_key) {
                        (Some(ac), Some(oc)) => is_subpath_key(ac, oc),
                        _ => false,
                    });

            if is_exact || is_child {
                if album.cover_path.as_deref().map(str::trim).unwrap_or("").is_empty() {
                    if let Some(ref cover_file) = top_cover {
                        let cover_str = cover_file.to_string_lossy().into_owned();
                        let _ = self.inner.db.update_local_album_cover(
                            &album.id,
                            Some(&cover_str),
                            now,
                        );
                    }
                }
            }

            if is_exact {
                exact_hit = Some((album.id, album.folder_path));
            } else if is_child {
                let depth = alb_path.components().count();
                child_hits.push((depth, album.folder_path, album.id));
            }
        }

        child_hits.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));

        let mut imported_ids = Vec::new();
        if let Some((ref id, _)) = exact_hit {
            imported_ids.push(id.clone());
        }
        for (_, _, id) in &child_hits {
            if !imported_ids.contains(id) {
                imported_ids.push(id.clone());
            }
        }

        if let Some((_, exact_folder)) = exact_hit {
            return (Some(exact_folder), imported_ids);
        }

        if child_hits.len() == 1 {
            return (Some(child_hits.remove(0).1), imported_ids);
        }

        if child_hits.len() >= 2 {
            // Multi-disc box set (`CD1`, `CD2`, ...): align prefix with SQLite's canonicalized
            // storage root (e.g. `/sdcard` -> `/storage/emulated/0`) while keeping parent `output_dir`
            let first_child = Path::new(&child_hits[0].1);
            if let Some(ref canon_root) = out_canon {
                let canon_clean = normalize_output_dir_path(canon_root);
                if first_child.starts_with(&canon_clean) {
                    return (
                        Some(canon_clean.to_string_lossy().into_owned()),
                        imported_ids,
                    );
                }
            }
            return (
                Some(normalize_output_dir_path(output_dir).to_string_lossy().into_owned()),
                imported_ids,
            );
        }

        (None, imported_ids)
    }

    fn prune_local_albums_under(&self, deleted_dir: &Path) -> AppResult<u32> {
        let folders = self.inner.db.list_all_album_folders()?;
        let del_norm_key = path_comparison_key(deleted_dir);
        let del_canon_key = fs::canonicalize(deleted_dir)
            .ok()
            .map(|p| path_comparison_key(&p));

        let mut removed = 0u32;
        for (album_id, folder_path) in folders {
            let fp = Path::new(&folder_path);
            let fp_norm = path_comparison_key(fp);
            let fp_canon = fs::canonicalize(fp).ok().map(|p| path_comparison_key(&p));
            let matches = fp_norm == del_norm_key
                || is_subpath_key(&fp_norm, &del_norm_key)
                || match (&fp_canon, &del_canon_key) {
                    (Some(fc), Some(dc)) => fc == dc || is_subpath_key(fc, dc),
                    _ => false,
                };
            if matches && self.inner.db.delete_local_album(&album_id).is_ok() {
                removed += 1;
            }
        }
        Ok(removed)
    }
}

fn path_comparison_key(path: &Path) -> String {
    let stripped = strip_verbatim_prefix(&path.to_string_lossy());
    stripped
        .trim()
        .replace('\\', "/")
        .trim_end_matches('/')
        .to_lowercase()
}

fn is_subpath_key(candidate_child: &str, parent: &str) -> bool {
    if parent.is_empty() || candidate_child.len() <= parent.len() {
        return false;
    }
    candidate_child.starts_with(parent)
        && candidate_child.as_bytes().get(parent.len()) == Some(&b'/')
}

fn find_saved_top_cover(dir: &Path) -> Option<PathBuf> {
    const CANDIDATES: &[&str] = &[
        "cover.jpg",
        "cover.jpeg",
        "cover.png",
        "cover.webp",
        "folder.jpg",
        "front.jpg",
    ];
    for name in CANDIDATES {
        let p = dir.join(name);
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

fn is_safe_deletable_output_dir(out_path: &Path, target_root: &Path) -> bool {
    if out_path.as_os_str().is_empty() || out_path.components().count() < 3 {
        return false;
    }
    let out_key = path_comparison_key(out_path);
    let target_key = path_comparison_key(target_root);
    if out_key.is_empty() || out_key == target_key {
        return false;
    }
    const FORBIDDEN_ROOTS: &[&str] = &[
        "/",
        "/storage",
        "/sdcard",
        "/storage/emulated",
        "/storage/emulated/0",
        "/storage/emulated/0/music",
        "/storage/external_sd",
        "/mnt",
    ];
    if FORBIDDEN_ROOTS.contains(&out_key.as_str()) {
        return false;
    }
    if let (Ok(co), Ok(ct)) = (fs::canonicalize(out_path), fs::canonicalize(target_root)) {
        if path_comparison_key(&co) == path_comparison_key(&ct) {
            return false;
        }
    }
    true
}

fn prune_empty_ancestors_up_to(deleted_path: &Path, stop_at_root: &Path) {
    let stop_key = path_comparison_key(stop_at_root);
    let mut cur = deleted_path.parent();
    while let Some(dir) = cur {
        let key = path_comparison_key(dir);
        if key.is_empty() || key == stop_key || !is_subpath_key(&key, &stop_key) {
            break;
        }
        let is_empty = fs::read_dir(dir)
            .map(|mut rd| rd.next().is_none())
            .unwrap_or(false);
        if is_empty && fs::remove_dir(dir).is_ok() {
            cur = dir.parent();
        } else {
            break;
        }
    }
}

fn strip_verbatim_prefix(raw: &str) -> String {
    if let Some(rest) = raw.strip_prefix(r"\\?\") {
        if rest
            .as_bytes()
            .get(..4)
            .is_some_and(|b| b.eq_ignore_ascii_case(br"UNC\"))
        {
            return format!(r"\\{}", &rest[4..]);
        }
        return rest.to_string();
    }
    raw.to_string()
}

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

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    struct RecordingSink {
        topics: Mutex<Vec<String>>,
    }

    impl EventSink for RecordingSink {
        fn emit_json(&self, topic: &str, _payload_json: &str) {
            if let Ok(mut g) = self.topics.lock() {
                g.push(topic.to_string());
            }
        }
    }

    #[tokio::test]
    async fn direct_audio_extraction_emits_pipeline_event_and_invokes_import_hook() {
        let tmp = TempDir::new().unwrap();
        let target_root = tmp.path().join("Music");
        fs::create_dir_all(&target_root).unwrap();

        let db = Database::new_in_memory().unwrap();
        let baidu = BaiduService::new(db.clone()).unwrap();
        let sink = Arc::new(RecordingSink {
            topics: Mutex::new(Vec::new()),
        });
        let manager = PipelineManager::with_event_sink(db.clone(), baidu, sink.clone());

        let imported = Arc::new(Mutex::new(Vec::<PathBuf>::new()));
        let imported_c = Arc::clone(&imported);
        manager.set_import_hook(Arc::new(move |dir| {
            imported_c.lock().unwrap().push(dir);
            Ok(())
        }));

        let now = Utc::now().timestamp();
        let task_id = "task_android_direct_flac".to_string();
        let mut task = DownloadTask {
            id: task_id.clone(),
            album_id: "alb_1".to_string(),
            album_title: "Kind of Blue".to_string(),
            artist: "Miles Davis".to_string(),
            cover_url: String::new(),
            format_badge: "24-96 FLAC".to_string(),
            share_url: "https://pan.baidu.com/s/1MilesTest".to_string(),
            share_pwd: None,
            unzip_password: None,
            target_dir: target_root.to_string_lossy().into_owned(),
            output_dir: None,
            stage: TaskStage::Verifying,
            progress: 100.0,
            speed_bytes_per_sec: 0,
            downloaded_bytes: 64,
            total_bytes: 64,
            eta_seconds: None,
            message: String::new(),
            error_detail: None,
            cloud_temp_path: None,
            local_archive_paths: Vec::new(),
            selected_fs_ids: None,
            selected_track_names: None,
            sync_to_dap: false,
            dap_synced: false,
            imported_album_ids: Vec::new(),
            created_at: now,
            updated_at: now,
        };

        let work_dir = task_work_dir(&task);
        fs::create_dir_all(&work_dir).unwrap();
        let track = work_dir.join("01 - So What.flac");
        fs::write(&track, b"fLaC_TEST_PAYLOAD").unwrap();
        task.local_archive_paths = vec![track.to_string_lossy().into_owned()];
        db.upsert_task(&task).unwrap();

        let completed = manager.run_local_extraction_stage(&task_id).await.unwrap();
        assert_eq!(completed.stage, TaskStage::Completed);
        assert_eq!(imported.lock().unwrap().len(), 1);
        assert!(sink
            .topics
            .lock()
            .unwrap()
            .iter()
            .any(|t| t == PIPELINE_UPDATED_EVENT));
    }

    #[tokio::test]
    async fn awaited_async_cover_hook_writes_cover_before_import_hook_and_delete_task_with_files_cleans_up() {
        let tmp = TempDir::new().unwrap();
        let target_root = tmp.path().join("Music");
        fs::create_dir_all(&target_root).unwrap();

        let db = Database::new_in_memory().unwrap();
        let baidu = BaiduService::new(db.clone()).unwrap();
        let full_list_payloads = Arc::new(Mutex::new(Vec::<String>::new()));
        struct PayloadSink(Arc<Mutex<Vec<String>>>);
        impl EventSink for PayloadSink {
            fn emit_json(&self, topic: &str, payload_json: &str) {
                if topic == PIPELINE_UPDATED_EVENT && payload_json.contains("\"tasks\":") {
                    self.0.lock().unwrap().push(payload_json.to_string());
                }
            }
        }
        let sink = Arc::new(PayloadSink(Arc::clone(&full_list_payloads)));
        let manager = PipelineManager::with_event_sink(db.clone(), baidu, sink);

        // Async cover hook simulates a 50ms network fetch and writes `cover.jpg` into `output_dir`
        manager.set_async_cover_hook_fn(|_cover_url, out_dir| async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            fs::write(out_dir.join("cover.jpg"), b"\xFF\xD8\xFF\xE0FAKE_JPEG")?;
            Ok(())
        });

        let saw_cover_during_import = Arc::new(Mutex::new(false));
        let saw_cover_c = Arc::clone(&saw_cover_during_import);
        let db_for_import = db.clone();
        manager.set_import_hook(Arc::new(move |dir| {
            let cover_file = dir.join("cover.jpg");
            let exists_now = cover_file.is_file();
            *saw_cover_c.lock().unwrap() = exists_now;
            db_for_import.upsert_local_album(&crate::models::LocalAlbum {
                id: "alb_imported_1".to_string(),
                title: "独白".to_string(),
                artist: "单依纯".to_string(),
                format_badge: "FLAC".to_string(),
                sample_rate: 48_000,
                bit_depth: 24,
                cover_path: if exists_now {
                    Some(cover_file.to_string_lossy().into_owned())
                } else {
                    None
                },
                cover_updated_at: 1,
                folder_path: dir.to_string_lossy().into_owned(),
                track_count: 1,
                total_duration_secs: 210.0,
                is_favorite: false,
                added_at: 1,
            })?;
            Ok(())
        }));

        let now = Utc::now().timestamp();
        let task_id = "task_awaited_cover_test".to_string();
        let mut task = DownloadTask {
            id: task_id.clone(),
            album_id: "alb_syc".to_string(),
            album_title: "独白".to_string(),
            artist: "单依纯".to_string(),
            cover_url: "https://hr.cnhifi.net/uploads/cover_syc.jpg".to_string(),
            format_badge: "24-48 FLAC".to_string(),
            share_url: "https://pan.baidu.com/s/1SycTest".to_string(),
            share_pwd: None,
            unzip_password: None,
            target_dir: target_root.to_string_lossy().into_owned(),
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
            imported_album_ids: Vec::new(),
            created_at: now,
            updated_at: now,
        };

        let work_dir = task_work_dir(&task);
        fs::create_dir_all(&work_dir).unwrap();
        let track = work_dir.join("01 - 单依纯 - 独白.flac");
        fs::write(&track, b"fLaC_TEST").unwrap();
        task.local_archive_paths = vec![track.to_string_lossy().into_owned()];
        db.upsert_task(&task).unwrap();

        let completed = manager.run_local_extraction_stage(&task_id).await.unwrap();
        assert_eq!(completed.stage, TaskStage::Completed);
        assert!(
            *saw_cover_during_import.lock().unwrap(),
            "cover.jpg MUST be saved in output_dir BEFORE import_hook runs!"
        );

        let out_dir = PathBuf::from(completed.output_dir.as_ref().unwrap());
        assert!(out_dir.is_dir());
        assert!(db.get_local_album("alb_imported_1").unwrap().is_some());

        // Verify delete_task_with_files(..., true) deletes output_dir, leaves target_root intact,
        // prunes local_albums in SQLite, and emits full-list pipeline:updated
        manager.delete_task_with_files(&task_id, true).unwrap();
        assert!(!out_dir.exists(), "output_dir should be removed when delete_output_files=true");
        assert!(target_root.is_dir(), "target_root must NEVER be deleted");
        assert!(db.get_local_album("alb_imported_1").unwrap().is_none());
        assert!(!full_list_payloads.lock().unwrap().is_empty());

        // Verify pause_all() emits full-list pipeline:updated immediately
        full_list_payloads.lock().unwrap().clear();
        let mut queued_task = task.clone();
        queued_task.id = "task_pause_all_emit".to_string();
        queued_task.stage = TaskStage::Queued;
        db.upsert_task(&queued_task).unwrap();
        let paused_count = manager.pause_all().unwrap();
        assert_eq!(paused_count, 1);
        assert!(
            !full_list_payloads.lock().unwrap().is_empty(),
            "pause_all must emit full-list pipeline:updated"
        );
    }

    #[tokio::test]
    async fn delete_task_cancels_and_awaits_active_worker_before_removing_temp_dir() {
        let tmp = TempDir::new().unwrap();
        let target_root = tmp.path().join("Music");
        fs::create_dir_all(&target_root).unwrap();

        let db = Database::new_in_memory().unwrap();
        let baidu = BaiduService::new(db.clone()).unwrap();
        let manager = PipelineManager::new(db.clone(), baidu);

        let now = Utc::now().timestamp();
        let task_id = "task_cancel_await".to_string();
        let task = DownloadTask {
            id: task_id.clone(),
            album_id: "alb_c".to_string(),
            album_title: "CancelTest".to_string(),
            artist: "Artist".to_string(),
            cover_url: String::new(),
            format_badge: "FLAC".to_string(),
            share_url: "https://pan.baidu.com/s/1CancelTest".to_string(),
            share_pwd: None,
            unzip_password: None,
            target_dir: target_root.to_string_lossy().into_owned(),
            output_dir: None,
            stage: TaskStage::Downloading,
            progress: 10.0,
            speed_bytes_per_sec: 0,
            downloaded_bytes: 10,
            total_bytes: 100,
            eta_seconds: None,
            message: String::new(),
            error_detail: None,
            cloud_temp_path: None,
            local_archive_paths: Vec::new(),
            selected_fs_ids: None,
            selected_track_names: None,
            sync_to_dap: false,
            dap_synced: false,
            imported_album_ids: Vec::new(),
            created_at: now,
            updated_at: now,
        };
        let work_dir = task_work_dir(&task);
        fs::create_dir_all(&work_dir).unwrap();
        let part_file = work_dir.join("album.zip.part");
        fs::write(&part_file, b"partial").unwrap();
        db.upsert_task(&task).unwrap();

        let ctrl = Arc::new(TaskControl::new());
        let entry = Arc::new(ActiveTaskEntry::new(Arc::clone(&ctrl)));
        manager
            .inner
            .active_tasks
            .lock()
            .unwrap()
            .insert(task_id.clone(), Arc::clone(&entry));

        let worker_exited = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let worker_exited_c = Arc::clone(&worker_exited);
        let work_dir_c = work_dir.clone();
        let inner_c = Arc::clone(&manager.inner);
        let tid_c = task_id.clone();

        tokio::spawn(async move {
            let _guard = ActiveTaskGuard {
                inner: inner_c,
                task_id: tid_c,
                entry,
            };
            while !ctrl.is_cancelled() {
                tokio::select! {
                    _ = ctrl.notified() => {}
                    _ = tokio::time::sleep(Duration::from_millis(20)) => {}
                }
            }
            tokio::time::sleep(Duration::from_millis(40)).await;
            assert!(
                work_dir_c.exists(),
                "work_dir must NOT be deleted until active worker exits"
            );
            worker_exited_c.store(true, std::sync::atomic::Ordering::SeqCst);
        });

        manager
            .delete_task_with_files_async(&task_id, false)
            .await
            .unwrap();
        assert!(worker_exited.load(std::sync::atomic::Ordering::SeqCst));
        assert!(!work_dir.exists());
    }

    #[tokio::test]
    async fn completion_clear_completed_and_sweep_orphan_work_dirs_cleanup() {
        let tmp = TempDir::new().unwrap();
        let target_root = tmp.path().join("Music");
        fs::create_dir_all(&target_root).unwrap();

        let db = Database::new_in_memory().unwrap();
        let baidu = BaiduService::new(db.clone()).unwrap();
        let manager = PipelineManager::new(db.clone(), baidu);

        let now = Utc::now().timestamp();
        let mk_task = |id: &str, stage: TaskStage| DownloadTask {
            id: id.to_string(),
            album_id: format!("alb_{id}"),
            album_title: format!("Album {id}"),
            artist: "Artist".to_string(),
            cover_url: String::new(),
            format_badge: "FLAC".to_string(),
            share_url: format!("https://pan.baidu.com/s/1{id}"),
            share_pwd: None,
            unzip_password: None,
            target_dir: target_root.to_string_lossy().into_owned(),
            output_dir: None,
            stage,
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
            imported_album_ids: Vec::new(),
            created_at: now,
            updated_at: now,
        };

        // 1. Completion removes non-empty work_dir completely when auto_delete_archives == true.
        let t_done = mk_task("task_done_clean", TaskStage::Verifying);
        let wd_done = task_work_dir(&t_done);
        fs::create_dir_all(wd_done.join("leftover_sub")).unwrap();
        fs::write(wd_done.join("01 - Song.flac"), b"fLaC").unwrap();
        fs::write(wd_done.join("leftover_sub").join("stray.meta.json"), b"{}").unwrap();
        db.upsert_task(&t_done).unwrap();

        let completed = manager
            .run_local_extraction_stage(&t_done.id)
            .await
            .unwrap();
        assert_eq!(completed.stage, TaskStage::Completed);
        assert!(
            !wd_done.exists(),
            "work_dir must be removed completely via remove_dir_all on completion"
        );

        // 2. clear_completed() cleans leftover work_dir of completed tasks.
        let t_comp2 = mk_task("task_comp_leftover", TaskStage::Completed);
        let wd_comp2 = task_work_dir(&t_comp2);
        fs::create_dir_all(&wd_comp2).unwrap();
        fs::write(wd_comp2.join("kept.zip"), b"PK\x03\x04").unwrap();
        db.upsert_task(&t_comp2).unwrap();

        let cleared = manager.clear_completed().unwrap();
        assert!(cleared >= 2);
        assert!(
            !wd_comp2.exists(),
            "clear_completed must delete completed task work_dir"
        );

        // 3. sweep_orphan_work_dirs keeps active/paused/need_password and removes orphans/failed.
        let t_paused = mk_task("task_keep_paused", TaskStage::Paused);
        let t_pw = mk_task("task_keep_pw", TaskStage::NeedPassword);
        let t_dl = mk_task("task_keep_dl", TaskStage::Downloading);
        let t_fail = mk_task("task_drop_failed", TaskStage::Failed);
        for t in [&t_paused, &t_pw, &t_dl, &t_fail] {
            db.upsert_task(t).unwrap();
            fs::create_dir_all(task_work_dir(t)).unwrap();
        }
        let wd_orphan = target_root.join("_hiresdesk_dl_task_ghost_999");
        let normal_album = target_root.join("Artist - RealAlbum");
        fs::create_dir_all(&wd_orphan).unwrap();
        fs::create_dir_all(&normal_album).unwrap();

        let swept = manager.sweep_orphan_work_dirs(&[target_root.clone(), target_root.clone()]);
        assert_eq!(swept, 2);
        assert!(!wd_orphan.exists());
        assert!(!task_work_dir(&t_fail).exists());
        assert!(task_work_dir(&t_paused).is_dir());
        assert!(task_work_dir(&t_pw).is_dir());
        assert!(task_work_dir(&t_dl).is_dir());
        assert!(normal_album.is_dir());
    }
}
