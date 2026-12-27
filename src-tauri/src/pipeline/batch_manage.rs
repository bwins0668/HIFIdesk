use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};

use crate::error::{AppError, AppResult};
use crate::models::{DownloadTask, TaskStage};
use crate::pipeline::extractor::is_wrong_password_output;
use crate::pipeline::PipelineManager;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PipelineBatchResult {
    pub affected_count: u32,
    pub failed_count: u32,
    pub message: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BatchControlAction {
    Pause,
    Resume,
    Retry,
    Cancel,
}

impl BatchControlAction {
    fn parse(raw: &str) -> AppResult<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "pause" => Ok(Self::Pause),
            "resume" => Ok(Self::Resume),
            "retry" => Ok(Self::Retry),
            "cancel" => Ok(Self::Cancel),
            other => Err(AppError::InvalidInput(format!(
                "不支持的批量任务控制操作: {other}"
            ))),
        }
    }
}

fn dedup_non_empty_ids(task_ids: &[String]) -> Vec<String> {
    let mut seen = HashSet::with_capacity(task_ids.len());
    let mut out = Vec::with_capacity(task_ids.len());
    for raw in task_ids {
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

fn is_pausable_stage(stage: TaskStage) -> bool {
    matches!(
        stage,
        TaskStage::Queued
            | TaskStage::Parsing
            | TaskStage::Transferring
            | TaskStage::FetchingLink
            | TaskStage::Downloading
    )
}

fn is_resumable_stage(stage: TaskStage) -> bool {
    matches!(stage, TaskStage::Paused | TaskStage::Failed)
}

fn is_failed_with_password_error(task: &DownloadTask) -> bool {
    if task.stage != TaskStage::Failed {
        return false;
    }
    let msg = task.message.as_str();
    let detail = task.error_detail.as_deref().unwrap_or("");
    if is_wrong_password_output(msg, detail) {
        return true;
    }
    let combined = format!("{msg}\n{detail}").to_lowercase();
    combined.contains("解压密码")
        || combined.contains("密码错误")
        || combined.contains("需要密码")
        || combined.contains("已加密")
        || combined.contains("password")
        || combined.contains("encrypted")
}

/// Retry all download tasks currently in `TaskStage::Failed` in one batch,
/// emitting a consolidated tasks snapshot afterwards.
pub fn retry_all_failed_tasks(pipeline: &PipelineManager) -> AppResult<PipelineBatchResult> {
    let tasks = pipeline.list_tasks()?;
    let mut affected_count = 0u32;
    let mut failed_count = 0u32;

    for task in tasks {
        if task.stage == TaskStage::Failed {
            match pipeline.retry_task(&task.id) {
                Ok(()) => affected_count += 1,
                Err(_) => failed_count += 1,
            }
        }
    }

    pipeline.emit_all_tasks_snapshot();

    let message = match (affected_count, failed_count) {
        (0, 0) => "当前没有需要重试的失败任务".to_string(),
        (ok, 0) => format!("已重新排队重试 {ok} 个失败任务"),
        (0, err) => format!("重试失败任务未成功（{err} 个任务操作失败）"),
        (ok, err) => format!("已重试 {ok} 个失败任务，{err} 个操作失败"),
    };

    Ok(PipelineBatchResult {
        affected_count,
        failed_count,
        message,
    })
}

/// Apply a batch control operation (`pause` | `resume` | `retry` | `cancel`, case-insensitive)
/// across deduplicated `task_ids` and emit a consolidated tasks snapshot at the end.
pub fn batch_control_tasks(
    pipeline: &PipelineManager,
    task_ids: &[String],
    action: &str,
) -> AppResult<PipelineBatchResult> {
    let parsed_action = BatchControlAction::parse(action)?;
    let unique_ids = dedup_non_empty_ids(task_ids);

    if unique_ids.is_empty() {
        pipeline.emit_all_tasks_snapshot();
        return Ok(PipelineBatchResult {
            affected_count: 0,
            failed_count: 0,
            message: "未选择任何下载任务".to_string(),
        });
    }

    let task_map: HashMap<String, DownloadTask> = pipeline
        .list_tasks()?
        .into_iter()
        .map(|t| (t.id.clone(), t))
        .collect();

    let mut affected_count = 0u32;
    let mut failed_count = 0u32;

    for id in &unique_ids {
        let Some(task) = task_map.get(id) else {
            failed_count += 1;
            continue;
        };

        match parsed_action {
            BatchControlAction::Pause => {
                if is_pausable_stage(task.stage) {
                    match pipeline.pause_task(id) {
                        Ok(()) => affected_count += 1,
                        Err(_) => failed_count += 1,
                    }
                }
            }
            BatchControlAction::Resume => {
                if is_resumable_stage(task.stage) {
                    match pipeline.resume_task(id) {
                        Ok(()) => affected_count += 1,
                        Err(_) => failed_count += 1,
                    }
                }
            }
            BatchControlAction::Retry => {
                if task.stage != TaskStage::Completed {
                    match pipeline.retry_task(id) {
                        Ok(()) => affected_count += 1,
                        Err(_) => failed_count += 1,
                    }
                }
            }
            BatchControlAction::Cancel => match pipeline.cancel_task(id) {
                Ok(()) => affected_count += 1,
                Err(_) => failed_count += 1,
            },
        }
    }

    pipeline.emit_all_tasks_snapshot();

    let message = match parsed_action {
        BatchControlAction::Pause => match (affected_count, failed_count) {
            (0, 0) => "所选任务当前无需暂停".to_string(),
            (ok, 0) => format!("已批量暂停 {ok} 个任务"),
            (0, err) => format!("批量暂停失败（{err} 个任务未找到或无法暂停）"),
            (ok, err) => format!("已暂停 {ok} 个任务，{err} 个操作失败"),
        },
        BatchControlAction::Resume => match (affected_count, failed_count) {
            (0, 0) => "所选任务中没有可恢复的已暂停或失败任务".to_string(),
            (ok, 0) => format!("已批量恢复 {ok} 个任务"),
            (0, err) => format!("批量恢复失败（{err} 个任务未找到或无法恢复）"),
            (ok, err) => format!("已恢复 {ok} 个任务，{err} 个操作失败"),
        },
        BatchControlAction::Retry => match (affected_count, failed_count) {
            (0, 0) => "所选任务当前无需重试".to_string(),
            (ok, 0) => format!("已批量重试 {ok} 个任务"),
            (0, err) => format!("批量重试失败（{err} 个任务未找到或无法重试）"),
            (ok, err) => format!("已重试 {ok} 个任务，{err} 个操作失败"),
        },
        BatchControlAction::Cancel => match (affected_count, failed_count) {
            (0, 0) => "未取消任何任务".to_string(),
            (ok, 0) => format!("已取消并清理 {ok} 个任务"),
            (0, err) => format!("批量取消失败（{err} 个任务未找到或清理失败）"),
            (ok, err) => format!("已取消 {ok} 个任务，{err} 个清理失败"),
        },
    };

    Ok(PipelineBatchResult {
        affected_count,
        failed_count,
        message,
    })
}

/// Bump the queue priority of `task_ids` so they acquire the next download slot first.
pub fn prioritize_tasks(
    pipeline: &PipelineManager,
    task_ids: &[String],
) -> AppResult<PipelineBatchResult> {
    let unique_ids = dedup_non_empty_ids(task_ids);
    let affected_count = pipeline.bump_task_priority(&unique_ids)?;
    pipeline.emit_all_tasks_snapshot();

    let message = if affected_count > 0 {
        format!("已将 {affected_count} 个任务插队置顶优先下载")
    } else {
        "所选任务已完成或无需插队".to_string()
    };

    Ok(PipelineBatchResult {
        affected_count,
        failed_count: 0,
        message,
    })
}

/// Batch-toggle the `sync_to_dap` post-download flag on `task_ids` in a single SQLite transaction.
pub fn batch_set_tasks_dap_sync(
    pipeline: &PipelineManager,
    task_ids: &[String],
    sync_to_dap: bool,
) -> AppResult<PipelineBatchResult> {
    let unique_ids = dedup_non_empty_ids(task_ids);
    let affected_count = pipeline
        .db_ref()
        .set_tasks_dap_sync_batch(&unique_ids, sync_to_dap)?;
    pipeline.emit_all_tasks_snapshot();

    let message = if affected_count == 0 {
        "未更新任何任务的播放器同步设置".to_string()
    } else if sync_to_dap {
        format!("已为 {affected_count} 个任务开启完成后同步至播放器")
    } else {
        format!("已为 {affected_count} 个任务关闭完成后同步至播放器")
    };

    Ok(PipelineBatchResult {
        affected_count,
        failed_count: 0,
        message,
    })
}

/// Submit a shared archive extraction password across either a specified subset of tasks
/// (`NeedPassword` or `Failed` due to password error) or all tasks currently in `NeedPassword`.
pub fn batch_submit_shared_password(
    pipeline: &PipelineManager,
    password: &str,
    task_ids: Option<&[String]>,
) -> AppResult<PipelineBatchResult> {
    let trimmed = password.trim();
    if trimmed.is_empty() {
        return Err(AppError::InvalidInput("解压密码不能为空".into()));
    }

    let explicit_ids = task_ids.map(dedup_non_empty_ids).unwrap_or_default();
    let tasks = pipeline.list_tasks()?;

    let targets: Vec<DownloadTask> = if !explicit_ids.is_empty() {
        let id_set: HashSet<&str> = explicit_ids.iter().map(String::as_str).collect();
        tasks
            .into_iter()
            .filter(|t| {
                id_set.contains(t.id.as_str())
                    && (t.stage == TaskStage::NeedPassword || is_failed_with_password_error(t))
            })
            .collect()
    } else {
        tasks
            .into_iter()
            .filter(|t| t.stage == TaskStage::NeedPassword)
            .collect()
    };

    let mut affected_count = 0u32;
    let mut failed_count = 0u32;

    for task in &targets {
        match pipeline.submit_manual_password(&task.id, trimmed.to_string()) {
            Ok(()) => affected_count += 1,
            Err(_) => failed_count += 1,
        }
    }

    pipeline.emit_all_tasks_snapshot();

    let message = match (affected_count, failed_count) {
        (0, 0) => "当前没有等待输入解压密码的任务".to_string(),
        (ok, 0) => format!("已批量应用密码并继续解压 {ok} 个任务"),
        (0, err) => format!("批量提交解压密码失败（{err} 个任务操作失败）"),
        (ok, err) => format!("已应用密码解锁 {ok} 个任务，{err} 个操作失败"),
    };

    Ok(PipelineBatchResult {
        affected_count,
        failed_count,
        message,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::Path;

    use tempfile::TempDir;

    use crate::baidu::BaiduService;
    use crate::db::Database;
    use crate::pipeline::task_work_dir;

    fn build_test_task(id: &str, target_dir: &Path, stage: TaskStage) -> DownloadTask {
        DownloadTask {
            id: id.to_string(),
            album_id: format!("alb_{id}"),
            album_title: format!("Album {id}"),
            artist: "Test Artist".to_string(),
            cover_url: String::new(),
            format_badge: "FLAC".to_string(),
            share_url: "https://pan.baidu.com/s/1BatchTest".to_string(),
            share_pwd: Some("1234".to_string()),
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
            error_detail: None,
            cloud_temp_path: None,
            local_archive_paths: Vec::new(),
            selected_fs_ids: None,
            selected_track_names: None,
            sync_to_dap: false,
            dap_synced: false,
            created_at: 1_700_000_000,
            updated_at: 1_700_000_000,
        }
    }

    #[tokio::test]
    async fn rejects_empty_password_and_unknown_batch_action() {
        let db = Database::new_in_memory().unwrap();
        let baidu = BaiduService::new(db.clone()).unwrap();
        let mgr = PipelineManager::new(db, baidu);

        let pwd_err = batch_submit_shared_password(&mgr, "   ", None).unwrap_err();
        assert!(matches!(pwd_err, AppError::InvalidInput(ref msg) if msg == "解压密码不能为空"));

        let act_err = batch_control_tasks(&mgr, &[], "explode").unwrap_err();
        assert!(matches!(act_err, AppError::InvalidInput(_)));
    }

    #[tokio::test]
    async fn retry_all_failed_tasks_requeues_only_failed_tasks() {
        let tmp = TempDir::new().unwrap();
        let db = Database::new_in_memory().unwrap();
        let baidu = BaiduService::new(db.clone()).unwrap();
        let mgr = PipelineManager::new(db.clone(), baidu);

        db.upsert_task(&build_test_task("f1", tmp.path(), TaskStage::Failed))
            .unwrap();
        db.upsert_task(&build_test_task("f2", tmp.path(), TaskStage::Failed))
            .unwrap();
        db.upsert_task(&build_test_task("p1", tmp.path(), TaskStage::Paused))
            .unwrap();
        db.upsert_task(&build_test_task("c1", tmp.path(), TaskStage::Completed))
            .unwrap();

        let res = retry_all_failed_tasks(&mgr).unwrap();
        assert_eq!(res.affected_count, 2);
        assert_eq!(res.failed_count, 0);

        assert_eq!(db.get_task("f1").unwrap().unwrap().stage, TaskStage::Queued);
        assert_eq!(db.get_task("f2").unwrap().unwrap().stage, TaskStage::Queued);
        assert_eq!(db.get_task("p1").unwrap().unwrap().stage, TaskStage::Paused);
        assert_eq!(
            db.get_task("c1").unwrap().unwrap().stage,
            TaskStage::Completed
        );
    }

    #[tokio::test]
    async fn batch_control_deduplicates_and_executes_pause_resume_cancel() {
        let tmp = TempDir::new().unwrap();
        let db = Database::new_in_memory().unwrap();
        let baidu = BaiduService::new(db.clone()).unwrap();
        let mgr = PipelineManager::new(db.clone(), baidu);

        let t_dl = build_test_task("t_dl", tmp.path(), TaskStage::Downloading);
        let t_q = build_test_task("t_q", tmp.path(), TaskStage::Queued);
        let t_done = build_test_task("t_done", tmp.path(), TaskStage::Completed);
        let work_dl = task_work_dir(&t_dl);
        fs::create_dir_all(&work_dl).unwrap();
        fs::write(work_dl.join("chunk.part"), b"partial").unwrap();

        db.upsert_task(&t_dl).unwrap();
        db.upsert_task(&t_q).unwrap();
        db.upsert_task(&t_done).unwrap();

        let ids_with_dups = vec![
            "t_dl".to_string(),
            "t_dl".to_string(),
            "t_q".to_string(),
            "t_done".to_string(),
        ];

        let pause_res = batch_control_tasks(&mgr, &ids_with_dups, "PAUSE").unwrap();
        assert_eq!(pause_res.affected_count, 2);
        assert_eq!(pause_res.failed_count, 0);
        assert_eq!(
            db.get_task("t_dl").unwrap().unwrap().stage,
            TaskStage::Paused
        );
        assert_eq!(
            db.get_task("t_q").unwrap().unwrap().stage,
            TaskStage::Paused
        );
        assert_eq!(
            db.get_task("t_done").unwrap().unwrap().stage,
            TaskStage::Completed
        );

        let resume_res = batch_control_tasks(&mgr, &ids_with_dups, "Resume").unwrap();
        assert_eq!(resume_res.affected_count, 2);
        assert_eq!(resume_res.failed_count, 0);
        assert_eq!(
            db.get_task("t_dl").unwrap().unwrap().stage,
            TaskStage::Queued
        );

        let cancel_res = batch_control_tasks(&mgr, &["t_dl".to_string()], "cancel").unwrap();
        assert_eq!(cancel_res.affected_count, 1);
        assert!(db.get_task("t_dl").unwrap().is_none());
        assert!(!work_dl.exists());
    }

    #[tokio::test]
    async fn batch_submit_shared_password_handles_global_and_filtered_targets() {
        let tmp = TempDir::new().unwrap();
        let db = Database::new_in_memory().unwrap();
        let baidu = BaiduService::new(db.clone()).unwrap();
        let mgr = PipelineManager::new(db.clone(), baidu);

        db.upsert_task(&build_test_task("np1", tmp.path(), TaskStage::NeedPassword))
            .unwrap();
        db.upsert_task(&build_test_task("np2", tmp.path(), TaskStage::NeedPassword))
            .unwrap();

        let mut fail_pwd = build_test_task("fp1", tmp.path(), TaskStage::Failed);
        fail_pwd.error_detail = Some("Wrong password for encrypted archive".to_string());
        db.upsert_task(&fail_pwd).unwrap();

        let mut fail_net = build_test_task("fn1", tmp.path(), TaskStage::Failed);
        fail_net.error_detail = Some("connection reset by peer".to_string());
        db.upsert_task(&fail_net).unwrap();

        // 1) Explicit subset: unlocks matching NeedPassword + password-error Failed only
        let subset = vec![
            "np1".to_string(),
            "fp1".to_string(),
            "fn1".to_string(),
        ];
        let sub_res = batch_submit_shared_password(&mgr, "  hr.cnhifi.net  ", Some(&subset)).unwrap();
        assert_eq!(sub_res.affected_count, 2);
        assert_eq!(sub_res.failed_count, 0);
        assert_eq!(
            db.get_task("np1").unwrap().unwrap().unzip_password.as_deref(),
            Some("hr.cnhifi.net")
        );
        assert_eq!(
            db.get_task("fp1").unwrap().unwrap().unzip_password.as_deref(),
            Some("hr.cnhifi.net")
        );
        assert_eq!(
            db.get_task("np2").unwrap().unwrap().stage,
            TaskStage::NeedPassword
        );
        assert_eq!(
            db.get_task("fn1").unwrap().unwrap().stage,
            TaskStage::Failed
        );

        // 2) None -> unlocks all remaining NeedPassword tasks
        let all_res = batch_submit_shared_password(&mgr, "cndsd", None).unwrap();
        assert_eq!(all_res.affected_count, 1);
        assert_eq!(
            db.get_task("np2").unwrap().unwrap().unzip_password.as_deref(),
            Some("cndsd")
        );
    }

    #[tokio::test]
    async fn batch_dap_sync_and_prioritize_tasks_work() {
        let tmp = TempDir::new().unwrap();
        let db = Database::new_in_memory().unwrap();
        let baidu = BaiduService::new(db.clone()).unwrap();
        let mgr = PipelineManager::new(db.clone(), baidu);

        db.upsert_task(&build_test_task("p_a", tmp.path(), TaskStage::Queued))
            .unwrap();
        db.upsert_task(&build_test_task("p_b", tmp.path(), TaskStage::Paused))
            .unwrap();

        let ids = vec!["p_a".to_string(), "p_b".to_string()];
        let sync_res = batch_set_tasks_dap_sync(&mgr, &ids, true).unwrap();
        assert_eq!(sync_res.affected_count, 2);
        assert!(db.get_task("p_a").unwrap().unwrap().sync_to_dap);
        assert!(db.get_task("p_b").unwrap().unwrap().sync_to_dap);

        let prio_res = prioritize_tasks(&mgr, &ids).unwrap();
        assert_eq!(prio_res.affected_count, 2);
        assert_eq!(
            db.get_task("p_b").unwrap().unwrap().stage,
            TaskStage::Queued
        );
    }
}
