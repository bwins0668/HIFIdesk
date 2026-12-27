pub mod artwork;
pub mod audio;
pub mod backup;
pub mod baidu;
pub mod crypto;
pub mod dap;
pub mod db;
pub mod error;
pub mod journal_sync;
pub mod models;
pub mod optical;
pub mod pipeline;
pub mod single_instance;
pub mod site;
pub mod system_integration;
pub mod updater;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use md5::{Digest, Md5};
use tauri::{AppHandle, Emitter, Manager, State};

use crate::artwork::{ArtworkService, BatchCoverRematchRequest, BatchCoverRematchSummary};
use crate::audio::ab_compare::{AbCompareManager, AbCompareState};
use crate::audio::batch_ops::{
    BatchDeleteSummary, BatchRenamePreviewItem, BatchRenameRequest, BatchRenameResult,
    DuplicateEditionGroup,
};
use crate::audio::batch_purity::{
    BatchPurityControl, BatchPurityItem, BatchPurityReport, BATCH_PURITY_PROGRESS_EVENT,
};
use crate::audio::cue_splitter::{CueSplitControl, CueSplitPreview, CueSplitResult};
use crate::audio::full_dedup::{
    DedupCleanupRequest, DedupCleanupResult, DedupScanCancelToken, FullLibraryDedupReport,
    DEDUP_SCAN_PROGRESS_EVENT,
};
use crate::audio::media_assets::TrackMediaAssets;
use crate::audio::parallel_scan::LibraryPruneResult;
use crate::audio::playlist_ops::PlaylistBatchResult;
use crate::audio::sacd_export::{SacdExportControl, SacdExportResult};
use crate::audio::sacd_iso::SacdIsoInfo;
use crate::audio::session_store::M3uImportResult;
use crate::audio::taskbar_thumb::{TaskbarMediaAction, TaskbarThumbController};
use crate::audio::watcher::{LibraryRootHealth, WatcherPauseController};
use crate::audio::waveform::WaveformEnvelope;
use crate::audio::{AudioService, LibraryService};
use crate::backup::BackupRestoreSummary;
use crate::baidu::BaiduService;
use crate::dap::batch_ops::{
    DapBatchCancelToken, DapBatchResult, DapBatchTagRequest, DAP_BATCH_PROGRESS_EVENT,
};
use crate::dap::diff_sync::DapDiffSummary;
use crate::dap::DapService;
use crate::db::Database;
use crate::error::{AppError, AppResult};
use crate::models::{
    AlbumBookletAssets, AlbumCoverUpdateResult, AlbumDetail, AlbumDrReport, AlbumIntegrityReport,
    AppSettings, AppUpdateCheckResult, AudioDeviceInfo, AuditionTrack, AutoFetchCoversSummary,
    BaiduAuthStatus, BaiduConfig, BaiduOAuthStartResult, BaiduSharePreview, CatalogPage,
    CatalogSection, CloudStreamPlayRequest, DacCapabilities, DapCacheStats, DapDeleteRequest,
    DapDeleteResult, DapDeviceInfo, DapFolderEntry, DapImportToLocalResult, DapJunkCleanupResult,
    DapLibrarySnapshot, DapModifyResult, DapSyncRequest, DapSyncResult, DapTrack,
    DapUpdateAlbumRequest, DapUpdateTrackRequest, DownloadTask, EditionDiffReport,
    EditionDiffRequest, EnqueueTaskRequest, HandoffTrackDescriptor, JournalExportResult,
    JournalMergeSummary, JournalSyncResult, LanDiscoveredDap, LanFavoritesSyncResult,
    LanHandoffRequest, LanHandoffResult, LanNowPlayingSnapshot, LanPairRequest,
    LanTransportCommand, LibraryDeleteResult, LibraryFolderBrowseResult,
    LibraryPlayHistorySnapshot, LibraryScanSummary, LocalAlbum, LocalTrack, NewReleaseNotice,
    OnlineCoverCandidate, OpticalDiscSnapshot, OpticalRipRequest, OpticalRipResult,
    OpticalUpdateMetaRequest, PcLanServerStatus, PlaybackState, Playlist, RemoteBookletCatalog,
    RemoteLyricsResponse, RepackageExecuteRequest, RepackageExecuteResult, RepackagePreview,
    RipLogItem, SiteAuthStatus, SmartPlaylistEvaluation, SmartPlaylistRecord,
    SmartPlaylistUpsertRequest, StereoTelemetrySnapshot, TagFilenameApplyRequest,
    TagFilenameApplyResult, TagFilenamePreviewRequest, TagFilenamePreviewResult, TrackBookmark,
    TrackBookmarkUpsertRequest, UpdateLocalAlbumMetaRequest,
};
use crate::optical::OpticalService;
use crate::pipeline::batch_manage::PipelineBatchResult;
use crate::pipeline::batch_queue::{BatchEnqueueResult, CATALOG_BATCH_PROGRESS_EVENT};
use crate::pipeline::PipelineManager;
use crate::single_instance::SingleInstanceGuard;
use crate::site::{CatalogQuery, SiteService};
use crate::system_integration::{
    restore_and_focus_main_window, MediaActionDebouncer, MediaKeyAction, MediaKeyService,
    SmtcAction, SmtcController, TrayAction, TrayController,
};
use crate::updater::UpdaterService;

static EXPLICIT_QUIT: AtomicBool = AtomicBool::new(false);

#[derive(Debug, Clone)]
pub struct SavedWindowBounds {
    pub position: Option<tauri::PhysicalPosition<i32>>,
    pub size: Option<tauri::PhysicalSize<u32>>,
    pub was_maximized: bool,
}

type IpcError = AppError;

pub struct AppState {
    pub db: Database,
    pub site: Arc<SiteService>,
    pub baidu: BaiduService,
    pub pipeline: PipelineManager,
    pub library: LibraryService,
    pub audio: Arc<AudioService>,
    pub dap: DapService,
    pub pc_lan_server: Arc<crate::dap::pc_lan_server::PcLanServer>,
    pub optical: OpticalService,
    pub artwork: Arc<ArtworkService>,
    pub updater: Arc<UpdaterService>,
    pub media_keys: Arc<MediaKeyService>,
    pub smtc: Arc<SmtcController>,
    pub tray: Arc<TrayController>,
    pub ab_compare: Arc<AbCompareManager>,
    pub sacd_export_ctl: SacdExportControl,
    pub cue_split_ctl: CueSplitControl,
    pub repackage_control: crate::audio::repackager::RepackageControl,
    pub integrity_control: crate::audio::integrity_verifier::IntegrityControl,
    pub level_analyzer: Arc<crate::audio::level_meter::StereoLevelAnalyzer>,
    pub watcher_ctl: crate::audio::watcher::WatcherPauseController,
    pub batch_purity_ctl: crate::audio::batch_purity::BatchPurityControl,
    pub dap_batch_cancel: crate::dap::batch_ops::DapBatchCancelToken,
    pub dedup_scan_cancel: crate::audio::full_dedup::DedupScanCancelToken,
    pub taskbar_thumb: Arc<TaskbarThumbController>,
    pub mini_window_restore: Arc<Mutex<Option<SavedWindowBounds>>>,
    pub _single_instance: SingleInstanceGuard,
}

// ============================================================================
// Site (`hr.cnhifi.net`) Commands
// ============================================================================

#[tauri::command]
async fn site_auth_status(state: State<'_, AppState>) -> AppResult<SiteAuthStatus> {
    state.site.auth_status().await
}

#[tauri::command]
async fn site_login(
    state: State<'_, AppState>,
    phone: String,
    password: String,
    remember: bool,
) -> AppResult<SiteAuthStatus> {
    state.site.login(&phone, &password, remember).await
}

#[tauri::command]
async fn site_open_webview_login(
    app: AppHandle,
    state: State<'_, AppState>,
) -> AppResult<SiteAuthStatus> {
    state.site.open_webview_login(&app).await
}

#[tauri::command]
async fn site_logout(state: State<'_, AppState>) -> AppResult<()> {
    state.site.logout().await
}

#[tauri::command]
async fn site_fetch_catalog(
    state: State<'_, AppState>,
    section: CatalogSection,
    filter_param_name: Option<String>,
    filter_param_value: Option<String>,
    query: Option<String>,
    label_id: Option<String>,
    force_refresh: bool,
) -> AppResult<CatalogPage> {
    state
        .site
        .fetch_catalog(CatalogQuery {
            section,
            keyword: query,
            param_name: filter_param_name,
            param_value: filter_param_value,
            label_id,
            force_refresh,
        })
        .await
}

#[tauri::command]
async fn site_fetch_next_page(
    state: State<'_, AppState>,
    section: CatalogSection,
    cursor_url: String,
) -> AppResult<CatalogPage> {
    state
        .site
        .fetch_catalog_by_url(section, &cursor_url, false)
        .await
}

#[tauri::command]
async fn site_fetch_album_detail(
    state: State<'_, AppState>,
    album_id: String,
    force_refresh: bool,
) -> AppResult<AlbumDetail> {
    state
        .site
        .fetch_album_detail(&album_id, None, force_refresh)
        .await
}

#[tauri::command]
async fn site_check_new_releases(
    state: State<'_, AppState>,
) -> AppResult<Option<NewReleaseNotice>> {
    state.site.check_new_releases().await
}

#[tauri::command]
fn site_export_rules(state: State<'_, AppState>) -> AppResult<String> {
    state.site.export_rules_json()
}

#[tauri::command]
fn site_import_rules(state: State<'_, AppState>, rules_json: String) -> AppResult<()> {
    state.site.import_rules_json(&rules_json)?;
    Ok(())
}

#[tauri::command]
fn site_reset_rules(state: State<'_, AppState>) -> AppResult<String> {
    state.site.reset_rules_json()
}

// ============================================================================
// Baidu Netdisk & Pipeline Commands
// ============================================================================

#[tauri::command]
async fn baidu_get_status(state: State<'_, AppState>) -> AppResult<BaiduAuthStatus> {
    state.baidu.get_status().await
}

#[tauri::command]
fn baidu_get_config(state: State<'_, AppState>) -> AppResult<BaiduConfig> {
    state.baidu.get_config()
}

#[tauri::command]
fn baidu_save_config(
    state: State<'_, AppState>,
    app_key: String,
    secret_key: Option<String>,
    app_dir_name: String,
) -> AppResult<BaiduConfig> {
    let dir_opt = if app_dir_name.trim().is_empty() {
        None
    } else {
        Some(app_dir_name.as_str())
    };
    state
        .baidu
        .save_config(&app_key, secret_key.as_deref(), dir_opt)
}

#[tauri::command]
async fn baidu_start_oauth(
    app: AppHandle,
    state: State<'_, AppState>,
    use_oob: Option<bool>,
) -> AppResult<BaiduOAuthStartResult> {
    state
        .baidu
        .start_oauth(use_oob.unwrap_or(false), Some(app))
        .await
}

#[tauri::command]
async fn baidu_complete_oauth_code(
    state: State<'_, AppState>,
    code: String,
    redirect_uri: Option<String>,
) -> AppResult<BaiduAuthStatus> {
    state
        .baidu
        .complete_oauth_code(&code, redirect_uri.as_deref())
        .await
}

#[tauri::command]
async fn baidu_open_web_login(
    app: AppHandle,
    state: State<'_, AppState>,
) -> AppResult<BaiduAuthStatus> {
    state.baidu.open_web_login(&app).await
}

#[tauri::command]
async fn baidu_one_click_connect(
    app: AppHandle,
    state: State<'_, AppState>,
) -> AppResult<BaiduAuthStatus> {
    state.baidu.one_click_connect(&app).await
}

#[tauri::command]
fn baidu_disconnect(state: State<'_, AppState>) -> AppResult<()> {
    state.baidu.disconnect()
}

#[tauri::command]
async fn baidu_list_share_files(
    app: AppHandle,
    state: State<'_, AppState>,
    share_url: String,
    share_pwd: Option<String>,
) -> AppResult<BaiduSharePreview> {
    state
        .baidu
        .list_share_files(&app, &share_url, share_pwd.as_deref())
        .await
}

#[tauri::command]
async fn pipeline_enqueue(
    state: State<'_, AppState>,
    req: EnqueueTaskRequest,
) -> AppResult<DownloadTask> {
    state.pipeline.enqueue_album(req)
}

#[tauri::command]
fn pipeline_list_tasks(state: State<'_, AppState>) -> AppResult<Vec<DownloadTask>> {
    state.pipeline.list_tasks()
}

#[tauri::command]
async fn pipeline_pause(state: State<'_, AppState>, task_id: String) -> AppResult<()> {
    state.pipeline.pause_task(&task_id)
}

#[tauri::command]
async fn pipeline_resume(state: State<'_, AppState>, task_id: String) -> AppResult<()> {
    state.pipeline.resume_task(&task_id)
}

#[tauri::command]
async fn pipeline_retry(state: State<'_, AppState>, task_id: String) -> AppResult<()> {
    state.pipeline.retry_task(&task_id)
}

#[tauri::command]
async fn pipeline_cancel(state: State<'_, AppState>, task_id: String) -> AppResult<()> {
    state.pipeline.cancel_task(&task_id)
}

#[tauri::command]
async fn pipeline_submit_password(
    state: State<'_, AppState>,
    task_id: String,
    password: String,
) -> AppResult<()> {
    state.pipeline.submit_manual_password(&task_id, password)
}

#[tauri::command]
fn pipeline_clear_completed(state: State<'_, AppState>) -> AppResult<u32> {
    state.pipeline.clear_completed()
}

#[tauri::command]
async fn pipeline_pause_all(state: State<'_, AppState>) -> AppResult<u32> {
    state.pipeline.pause_all_tasks()
}

#[tauri::command]
async fn pipeline_resume_all(state: State<'_, AppState>) -> AppResult<u32> {
    state.pipeline.resume_all_tasks()
}

#[tauri::command]
async fn pipeline_retry_all_failed(
    state: State<'_, AppState>,
) -> AppResult<PipelineBatchResult> {
    crate::pipeline::batch_manage::retry_all_failed_tasks(&state.pipeline)
}

#[tauri::command]
async fn pipeline_batch_control(
    state: State<'_, AppState>,
    task_ids: Vec<String>,
    action: String,
) -> AppResult<PipelineBatchResult> {
    crate::pipeline::batch_manage::batch_control_tasks(&state.pipeline, &task_ids, &action)
}

#[tauri::command]
async fn pipeline_prioritize_tasks(
    state: State<'_, AppState>,
    task_ids: Vec<String>,
) -> AppResult<PipelineBatchResult> {
    crate::pipeline::batch_manage::prioritize_tasks(&state.pipeline, &task_ids)
}

#[tauri::command]
async fn pipeline_batch_set_dap_sync(
    state: State<'_, AppState>,
    task_ids: Vec<String>,
    sync_to_dap: bool,
) -> AppResult<PipelineBatchResult> {
    crate::pipeline::batch_manage::batch_set_tasks_dap_sync(
        &state.pipeline,
        &task_ids,
        sync_to_dap,
    )
}

#[tauri::command]
async fn pipeline_batch_submit_password(
    state: State<'_, AppState>,
    password: String,
    task_ids: Option<Vec<String>>,
) -> AppResult<PipelineBatchResult> {
    crate::pipeline::batch_manage::batch_submit_shared_password(
        &state.pipeline,
        &password,
        task_ids.as_deref(),
    )
}

// ============================================================================
// Local Music Library Commands
// ============================================================================

#[tauri::command]
fn library_list_albums(
    state: State<'_, AppState>,
    format_filter: Option<String>,
    query: Option<String>,
    favorites_only: Option<bool>,
) -> AppResult<Vec<LocalAlbum>> {
    state.library.list_albums_filtered(
        format_filter.as_deref(),
        query.as_deref(),
        favorites_only.unwrap_or(false),
    )
}

#[tauri::command]
fn library_get_album_tracks(
    state: State<'_, AppState>,
    album_id: String,
) -> AppResult<Vec<LocalTrack>> {
    state.library.get_album_tracks(&album_id)
}

#[tauri::command]
async fn library_scan_all(state: State<'_, AppState>) -> AppResult<LibraryScanSummary> {
    let library = state.library.clone();
    tokio::task::spawn_blocking(move || library.scan_all())
        .await
        .map_err(|e| AppError::Internal(format!("Library scan task failed: {e}")))?
}

#[tauri::command]
async fn library_add_folder(
    state: State<'_, AppState>,
    folder_path: String,
) -> AppResult<LibraryScanSummary> {
    let library = state.library.clone();
    tokio::task::spawn_blocking(move || library.add_library_folder(&folder_path))
        .await
        .map_err(|e| AppError::Internal(format!("Library folder scan failed: {e}")))?
}

#[tauri::command]
fn library_toggle_album_favorite(state: State<'_, AppState>, album_id: String) -> AppResult<bool> {
    state.library.toggle_album_favorite(&album_id)
}

#[tauri::command]
fn library_toggle_track_favorite(state: State<'_, AppState>, track_id: String) -> AppResult<bool> {
    state.library.toggle_track_favorite(&track_id)
}

#[tauri::command]
fn library_list_favorite_tracks(state: State<'_, AppState>) -> AppResult<Vec<LocalTrack>> {
    state.db.list_favorite_tracks()
}

#[tauri::command]
fn library_list_playlists(state: State<'_, AppState>) -> AppResult<Vec<Playlist>> {
    state.library.list_playlists()
}

#[tauri::command]
fn library_create_playlist(state: State<'_, AppState>, name: String) -> AppResult<Playlist> {
    state.library.create_playlist(&name)
}

#[tauri::command]
fn library_delete_playlist(state: State<'_, AppState>, playlist_id: String) -> AppResult<()> {
    state.library.delete_playlist(&playlist_id)
}

#[tauri::command]
fn library_add_to_playlist(
    state: State<'_, AppState>,
    playlist_id: String,
    track_id: String,
) -> AppResult<()> {
    state.library.add_to_playlist(&playlist_id, &track_id)
}

#[tauri::command]
fn library_remove_from_playlist(
    state: State<'_, AppState>,
    playlist_id: String,
    track_id: String,
) -> AppResult<()> {
    state.library.remove_from_playlist(&playlist_id, &track_id)
}

#[tauri::command]
fn library_get_playlist_tracks(
    state: State<'_, AppState>,
    playlist_id: String,
) -> AppResult<Vec<LocalTrack>> {
    state.library.get_playlist_tracks(&playlist_id)
}

#[tauri::command]
async fn library_delete_album(
    state: State<'_, AppState>,
    album_id: String,
    delete_files: bool,
) -> AppResult<LibraryDeleteResult> {
    let _pause = state.watcher_ctl.pause();
    let library = state.library.clone();
    let audio = Arc::clone(&state.audio);
    tokio::task::spawn_blocking(move || {
        let _pause = _pause;
        library.delete_album(&album_id, delete_files, Some(audio.as_ref()))
    })
    .await
    .map_err(|e| AppError::Internal(format!("Library delete album task failed: {e}")))?
}

#[tauri::command]
async fn library_delete_track(
    state: State<'_, AppState>,
    track_id: String,
    delete_files: bool,
) -> AppResult<LibraryDeleteResult> {
    let _pause = state.watcher_ctl.pause();
    let library = state.library.clone();
    let audio = Arc::clone(&state.audio);
    tokio::task::spawn_blocking(move || {
        let _pause = _pause;
        library.delete_track(&track_id, delete_files, Some(audio.as_ref()))
    })
    .await
    .map_err(|e| AppError::Internal(format!("Library delete track task failed: {e}")))?
}

#[tauri::command]
async fn library_search_online_covers(
    state: State<'_, AppState>,
    artist: String,
    album: String,
    custom_query: Option<String>,
) -> AppResult<Vec<OnlineCoverCandidate>> {
    state
        .artwork
        .search_online_covers(&artist, &album, custom_query.as_deref())
        .await
}

#[tauri::command]
async fn library_set_album_cover_url(
    state: State<'_, AppState>,
    album_id: String,
    image_url: String,
    embed_to_tracks: bool,
) -> AppResult<AlbumCoverUpdateResult> {
    let res = state
        .artwork
        .apply_cover_url_to_local_album(&album_id, &image_url, embed_to_tracks)
        .await?;
    state
        .audio
        .update_album_cover_in_queue(&album_id, res.cover_path.clone());
    Ok(res)
}

#[tauri::command]
async fn library_set_album_cover_file(
    state: State<'_, AppState>,
    album_id: String,
    source_file_path: String,
    embed_to_tracks: bool,
) -> AppResult<AlbumCoverUpdateResult> {
    let res = state
        .artwork
        .apply_cover_file_to_local_album(&album_id, &source_file_path, embed_to_tracks)
        .await?;
    state
        .audio
        .update_album_cover_in_queue(&album_id, res.cover_path.clone());
    Ok(res)
}

#[tauri::command]
async fn library_extract_embedded_cover(
    state: State<'_, AppState>,
    album_id: String,
) -> AppResult<AlbumCoverUpdateResult> {
    let res = state
        .artwork
        .extract_embedded_cover_for_local_album(&album_id)
        .await?;
    state
        .audio
        .update_album_cover_in_queue(&album_id, res.cover_path.clone());
    Ok(res)
}

#[tauri::command]
async fn library_auto_fetch_missing_covers(
    state: State<'_, AppState>,
    force_retry: Option<bool>,
) -> AppResult<AutoFetchCoversSummary> {
    state
        .artwork
        .auto_fetch_missing_covers(force_retry.unwrap_or(false))
        .await
}

#[tauri::command]
async fn library_search_precision_covers(
    state: State<'_, AppState>,
    album_id: Option<String>,
    artist: String,
    album: String,
    custom_query: Option<String>,
) -> AppResult<Vec<OnlineCoverCandidate>> {
    state
        .artwork
        .search_precision_covers_for_album(
            album_id.as_deref(),
            &artist,
            &album,
            custom_query.as_deref(),
        )
        .await
}

#[tauri::command]
async fn library_rematch_album_cover(
    state: State<'_, AppState>,
    album_id: String,
    embed_to_tracks: bool,
) -> AppResult<AlbumCoverUpdateResult> {
    let _pause = embed_to_tracks.then(|| state.watcher_ctl.pause());
    let res = state
        .artwork
        .rematch_single_album_cover(&album_id, embed_to_tracks)
        .await?;
    state
        .audio
        .update_album_cover_in_queue(&album_id, res.cover_path.clone());
    Ok(res)
}

#[tauri::command]
async fn library_batch_rematch_covers(
    state: State<'_, AppState>,
    req: BatchCoverRematchRequest,
) -> AppResult<BatchCoverRematchSummary> {
    let _pause = req.embed_to_tracks.then(|| state.watcher_ctl.pause());
    state.artwork.batch_rematch_covers(req).await
}

#[tauri::command]
fn library_cancel_cover_rematch(state: State<'_, AppState>) -> AppResult<bool> {
    Ok(state.artwork.cancel_cover_rematch())
}

#[tauri::command]
async fn library_update_album_meta(
    state: State<'_, AppState>,
    req: UpdateLocalAlbumMetaRequest,
) -> AppResult<LocalAlbum> {
    let _pause = state.watcher_ctl.pause();
    let library = state.library.clone();
    tokio::task::spawn_blocking(move || {
        let _pause = _pause;
        library.update_album_meta(req)
    })
    .await
    .map_err(|e| AppError::Internal(format!("Update local album meta task failed: {e}")))?
}

#[tauri::command]
fn library_cancel_scan(state: State<'_, AppState>) -> AppResult<()> {
    state.library.cancel_scan();
    Ok(())
}

#[tauri::command]
async fn library_prune_missing(state: State<'_, AppState>) -> AppResult<LibraryPruneResult> {
    let library = state.library.clone();
    tokio::task::spawn_blocking(move || library.prune_missing_entries())
        .await
        .map_err(|e| AppError::Internal(format!("Library prune task failed: {e}")))?
}

#[tauri::command]
async fn library_list_all_tracks(
    state: State<'_, AppState>,
    query: Option<String>,
    limit: Option<u32>,
) -> AppResult<Vec<LocalTrack>> {
    let db = state.db.clone();
    tokio::task::spawn_blocking(move || db.list_all_local_tracks(query.as_deref(), limit))
        .await
        .map_err(|e| AppError::Internal(format!("List all local tracks task failed: {e}")))?
}

#[tauri::command]
async fn library_get_track_media_assets(
    state: State<'_, AppState>,
    file_path: Option<String>,
    track_id: Option<String>,
    album_folder_path: Option<String>,
) -> AppResult<TrackMediaAssets> {
    let db = state.db.clone();
    let audio = Arc::clone(&state.audio);
    tokio::task::spawn_blocking(move || {
        let mut resolved_track_id = track_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let mut resolved_file_path = file_path
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from);
        let mut resolved_album_folder = album_folder_path
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from);

        if resolved_file_path.is_none() {
            if let Some(ref tid) = resolved_track_id {
                if let Ok(Some(tr)) = db.get_local_track(tid) {
                    resolved_file_path = Some(PathBuf::from(&tr.file_path));
                    if resolved_album_folder.is_none() {
                        if let Ok(Some(alb)) = db.get_local_album(&tr.album_id) {
                            resolved_album_folder = Some(PathBuf::from(alb.folder_path));
                        }
                    }
                } else {
                    let playback = audio.get_state();
                    if let Some(cur) = playback.current_track {
                        if cur.id == *tid
                            && !cur.file_path.trim().is_empty()
                            && !cur.file_path.starts_with("dap-pending://")
                        {
                            resolved_file_path = Some(PathBuf::from(cur.file_path));
                        }
                    }
                }
            }
        } else if resolved_track_id.is_none() || resolved_album_folder.is_none() {
            if let Some(ref fp) = resolved_file_path {
                let playback = audio.get_state();
                if let Some(cur) = playback.current_track {
                    if cur.file_path.eq_ignore_ascii_case(&fp.to_string_lossy()) {
                        if resolved_track_id.is_none() {
                            resolved_track_id = Some(cur.id);
                        }
                        if resolved_album_folder.is_none() {
                            if let Ok(Some(alb)) = db.get_local_album(&cur.album_id) {
                                resolved_album_folder = Some(PathBuf::from(alb.folder_path));
                            }
                        }
                    }
                }
            }
        }

        let Some(track_path) = resolved_file_path else {
            return Ok(TrackMediaAssets {
                track_id: resolved_track_id.unwrap_or_default(),
                ..Default::default()
            });
        };

        let id_str =
            resolved_track_id.unwrap_or_else(|| track_path.to_string_lossy().into_owned());
        Ok(crate::audio::media_assets::load_track_media_assets_with_db(
            &db,
            &id_str,
            &track_path,
            resolved_album_folder.as_deref(),
        ))
    })
    .await
    .map_err(|e| AppError::Internal(format!("Load track media assets task failed: {e}")))?
}

fn resolve_track_paths_for_lyrics(
    db: &Database,
    audio: &AudioService,
    track_id: &str,
) -> (Option<PathBuf>, Option<PathBuf>) {
    let tid = track_id.trim();
    if tid.is_empty() {
        return (None, None);
    }

    if let Ok(Some(tr)) = db.get_local_track(tid) {
        let track_path = (!tr.file_path.trim().is_empty()
            && !tr.file_path.starts_with("dap-pending://"))
        .then(|| PathBuf::from(&tr.file_path));
        let album_folder = db
            .get_local_album(&tr.album_id)
            .ok()
            .flatten()
            .map(|a| PathBuf::from(a.folder_path))
            .or_else(|| {
                track_path
                    .as_deref()
                    .and_then(|p| p.parent())
                    .map(PathBuf::from)
            });
        return (track_path, album_folder);
    }

    let pb = audio.get_state();
    if let Some(tr) = pb
        .current_track
        .filter(|t| t.id == tid)
        .or_else(|| pb.queue.into_iter().find(|t| t.id == tid))
    {
        let track_path = (!tr.file_path.trim().is_empty()
            && !tr.file_path.starts_with("dap-pending://"))
        .then(|| PathBuf::from(&tr.file_path));
        let album_folder = db
            .get_local_album(&tr.album_id)
            .ok()
            .flatten()
            .map(|a| PathBuf::from(a.folder_path))
            .or_else(|| {
                track_path
                    .as_deref()
                    .and_then(|p| p.parent())
                    .map(PathBuf::from)
            });
        return (track_path, album_folder);
    }

    let direct = PathBuf::from(tid);
    if direct.is_file() {
        let parent = direct.parent().map(PathBuf::from);
        return (Some(direct), parent);
    }

    (None, None)
}

#[tauri::command]
async fn library_browse_folders(
    state: State<'_, AppState>,
    folder_path: Option<String>,
) -> AppResult<LibraryFolderBrowseResult> {
    let library = state.library.clone();
    tokio::task::spawn_blocking(move || library.browse_folders(folder_path.as_deref()))
        .await
        .map_err(|e| AppError::Internal(format!("Browse library folders task failed: {e}")))?
}

#[tauri::command]
async fn library_play_folder(
    state: State<'_, AppState>,
    folder_path: String,
) -> AppResult<PlaybackState> {
    let library = state.library.clone();
    let audio = Arc::clone(&state.audio);
    tokio::task::spawn_blocking(move || {
        let tracks = library.collect_folder_playable_tracks(&folder_path)?;
        if tracks.is_empty() {
            return Err(AppError::NotFound(
                "该目录下没有可播放的音频文件".to_string(),
            ));
        }
        audio.play_direct_tracks(tracks, 0)
    })
    .await
    .map_err(|e| AppError::Internal(format!("Play library folder task failed: {e}")))?
}

#[tauri::command]
fn library_get_play_history(
    state: State<'_, AppState>,
) -> AppResult<LibraryPlayHistorySnapshot> {
    state.db.get_play_history()
}

#[tauri::command]
async fn library_fetch_online_lyrics(
    state: State<'_, AppState>,
    track_id: String,
    title: String,
    artist: String,
    album: String,
    duration_secs: f64,
    force: Option<bool>,
) -> AppResult<TrackMediaAssets> {
    let (track_file_path, album_folder_path) =
        resolve_track_paths_for_lyrics(&state.db, state.audio.as_ref(), &track_id);
    crate::audio::media_assets::fetch_online_lyrics_lrclib(
        &state.db,
        &track_id,
        track_file_path.as_deref(),
        album_folder_path.as_deref(),
        &title,
        &artist,
        &album,
        duration_secs,
        force.unwrap_or(false),
    )
    .await
}

#[tauri::command]
fn library_set_lyric_offset(
    state: State<'_, AppState>,
    track_key: String,
    offset_ms: i64,
) -> AppResult<i64> {
    state.db.set_lyric_offset(&track_key, offset_ms)
}

#[tauri::command]
async fn library_import_local_lrc(
    state: State<'_, AppState>,
    track_id: String,
    lrc_path: String,
) -> AppResult<TrackMediaAssets> {
    let db = state.db.clone();
    let audio = Arc::clone(&state.audio);
    tokio::task::spawn_blocking(move || {
        let (track_file_path, album_folder_path) =
            resolve_track_paths_for_lyrics(&db, audio.as_ref(), &track_id);
        crate::audio::media_assets::import_local_lrc_for_track(
            &db,
            &track_id,
            track_file_path.as_deref(),
            album_folder_path.as_deref(),
            Path::new(lrc_path.trim()),
        )
    })
    .await
    .map_err(|e| AppError::Internal(format!("Import local LRC task failed: {e}")))?
}

#[tauri::command]
async fn library_save_cached_lrc_to_dir(
    state: State<'_, AppState>,
    track_id: String,
) -> AppResult<String> {
    let db = state.db.clone();
    let audio = Arc::clone(&state.audio);
    tokio::task::spawn_blocking(move || {
        let (track_file_path, _) = resolve_track_paths_for_lyrics(&db, audio.as_ref(), &track_id);
        let Some(audio_path) = track_file_path.filter(|p| p.is_file()) else {
            return Err(AppError::NotFound(
                "未找到对应的本地音频文件，无法写入同目录歌词".to_string(),
            ));
        };
        crate::audio::media_assets::save_cached_lrc_to_music_dir(&db, &track_id, &audio_path)
    })
    .await
    .map_err(|e| AppError::Internal(format!("Save cached LRC task failed: {e}")))?
}

#[tauri::command]
async fn library_scan_album_booklets(folder_path: String) -> AppResult<AlbumBookletAssets> {
    tokio::task::spawn_blocking(move || {
        Ok(crate::audio::media_assets::scan_album_booklets(Path::new(
            folder_path.trim(),
        )))
    })
    .await
    .map_err(|e| AppError::Internal(format!("Scan album booklets task failed: {e}")))?
}

#[tauri::command]
async fn library_read_rip_logs(target_path: String) -> AppResult<Vec<RipLogItem>> {
    tokio::task::spawn_blocking(move || crate::audio::media_assets::read_rip_logs(&target_path))
        .await
        .map_err(|e| AppError::Internal(format!("Read rip logs task failed: {e}")))?
}

fn normalize_m3u_match_path(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let stripped = trimmed.strip_prefix(r"\\?\").unwrap_or(trimmed);
    let unified = stripped.replace('\\', "/");
    let trimmed_end = unified.trim_end_matches('/');
    if cfg!(target_os = "windows") {
        trimmed_end.to_ascii_lowercase()
    } else {
        trimmed_end.to_string()
    }
}

#[tauri::command]
async fn library_export_playlist_m3u8(
    state: State<'_, AppState>,
    playlist_id: String,
    dest_path: String,
) -> AppResult<u32> {
    let db = state.db.clone();
    tokio::task::spawn_blocking(move || {
        let playlists = db.list_playlists()?;
        let playlist = playlists
            .into_iter()
            .find(|p| p.id == playlist_id)
            .ok_or_else(|| AppError::NotFound(format!("歌单不存在: {playlist_id}")))?;
        let tracks = db.get_playlist_tracks(&playlist.id)?;
        crate::audio::session_store::export_tracks_to_m3u8(
            &playlist.name,
            &tracks,
            Path::new(dest_path.trim()),
        )
    })
    .await
    .map_err(|e| AppError::Internal(format!("Export playlist M3U8 task failed: {e}")))?
}

#[tauri::command]
async fn library_import_playlist_m3u8(
    state: State<'_, AppState>,
    src_path: String,
) -> AppResult<M3uImportResult> {
    let db = state.db.clone();
    tokio::task::spawn_blocking(move || {
        let (playlist_name, entry_paths) =
            crate::audio::session_store::parse_m3u_file(Path::new(src_path.trim()))?;
        let all_tracks = db.list_all_local_tracks(None, None)?;

        let mut by_path: HashMap<String, String> = HashMap::with_capacity(all_tracks.len());
        let mut by_filename: HashMap<String, String> = HashMap::with_capacity(all_tracks.len());
        let mut by_stem: HashMap<String, String> = HashMap::with_capacity(all_tracks.len());

        for track in &all_tracks {
            let norm = normalize_m3u_match_path(&track.file_path);
            if !norm.is_empty() {
                by_path.entry(norm).or_insert_with(|| track.id.clone());
            }
            let tp = Path::new(&track.file_path);
            if let Some(fname) = tp.file_name().and_then(|s| s.to_str()) {
                let fname_key = fname.trim().to_lowercase();
                if !fname_key.is_empty() {
                    by_filename
                        .entry(fname_key)
                        .or_insert_with(|| track.id.clone());
                }
            }
            if let Some(stem) = tp.file_stem().and_then(|s| s.to_str()) {
                let stem_key = stem.trim().to_lowercase();
                if !stem_key.is_empty() {
                    by_stem.entry(stem_key).or_insert_with(|| track.id.clone());
                }
            }
        }

        let playlist = db.create_playlist(&playlist_name)?;
        let total_entries = entry_paths.len() as u32;
        let mut matched_tracks: u32 = 0;
        let mut added_ids: HashSet<String> = HashSet::new();

        for entry in &entry_paths {
            let entry_str = entry.to_string_lossy();
            let norm = normalize_m3u_match_path(&entry_str);
            let matched_id = by_path
                .get(&norm)
                .or_else(|| {
                    entry
                        .file_name()
                        .and_then(|s| s.to_str())
                        .map(|s| s.trim().to_lowercase())
                        .and_then(|k| by_filename.get(&k))
                })
                .or_else(|| {
                    entry
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .map(|s| s.trim().to_lowercase())
                        .and_then(|k| by_stem.get(&k))
                });

            if let Some(tid) = matched_id {
                if added_ids.insert(tid.clone()) {
                    db.add_to_playlist(&playlist.id, tid)?;
                    matched_tracks = matched_tracks.saturating_add(1);
                }
            }
        }

        Ok(M3uImportResult {
            playlist_id: playlist.id,
            playlist_name: playlist.name,
            matched_tracks,
            total_entries,
        })
    })
    .await
    .map_err(|e| AppError::Internal(format!("Import playlist M3U8 task failed: {e}")))?
}

#[tauri::command]
async fn library_inspect_track_purity(
    file_path: String,
) -> AppResult<crate::audio::purity::MasterPurityReport> {
    tokio::task::spawn_blocking(move || {
        crate::audio::purity::inspect_track_purity(Path::new(file_path.trim()))
    })
    .await
    .map_err(|e| AppError::Internal(format!("Inspect track purity task failed: {e}")))?
}

#[tauri::command]
fn library_list_play_stats(
    state: State<'_, AppState>,
) -> AppResult<Vec<crate::audio::history::AlbumPlayStat>> {
    state.db.list_album_play_stats()
}

#[tauri::command]
async fn library_batch_delete_albums(
    state: State<'_, AppState>,
    album_ids: Vec<String>,
    delete_files: bool,
) -> AppResult<BatchDeleteSummary> {
    let _pause = state.watcher_ctl.pause();
    let library = state.library.clone();
    let audio = Arc::clone(&state.audio);
    tokio::task::spawn_blocking(move || {
        let _pause = _pause;
        crate::audio::batch_ops::batch_delete_albums(
            &library,
            audio.as_ref(),
            &album_ids,
            delete_files,
        )
    })
    .await
    .map_err(|e| AppError::Internal(format!("Library batch delete albums task failed: {e}")))?
}

#[tauri::command]
async fn library_batch_delete_tracks(
    state: State<'_, AppState>,
    track_ids: Vec<String>,
    delete_files: bool,
) -> AppResult<BatchDeleteSummary> {
    let _pause = state.watcher_ctl.pause();
    let library = state.library.clone();
    let audio = Arc::clone(&state.audio);
    tokio::task::spawn_blocking(move || {
        let _pause = _pause;
        crate::audio::batch_ops::batch_delete_tracks(
            &library,
            audio.as_ref(),
            &track_ids,
            delete_files,
        )
    })
    .await
    .map_err(|e| AppError::Internal(format!("Library batch delete tracks task failed: {e}")))?
}

#[tauri::command]
fn library_batch_set_albums_favorite(
    state: State<'_, AppState>,
    album_ids: Vec<String>,
    favorite: bool,
) -> AppResult<u32> {
    state.db.set_albums_favorite_batch(&album_ids, favorite)
}

#[tauri::command]
fn library_batch_set_tracks_favorite(
    state: State<'_, AppState>,
    track_ids: Vec<String>,
    favorite: bool,
) -> AppResult<u32> {
    state.db.set_tracks_favorite_batch(&track_ids, favorite)
}

#[tauri::command]
async fn library_preview_batch_rename(
    state: State<'_, AppState>,
    req: BatchRenameRequest,
) -> AppResult<Vec<BatchRenamePreviewItem>> {
    let db = state.db.clone();
    tokio::task::spawn_blocking(move || {
        crate::audio::batch_ops::preview_batch_album_rename(&db, &req)
    })
    .await
    .map_err(|e| AppError::Internal(format!("Preview batch album rename task failed: {e}")))?
}

#[tauri::command]
async fn library_execute_batch_rename(
    state: State<'_, AppState>,
    req: BatchRenameRequest,
) -> AppResult<BatchRenameResult> {
    let _pause = state.watcher_ctl.pause();
    let library = state.library.clone();
    let db = state.db.clone();
    tokio::task::spawn_blocking(move || {
        let _pause = _pause;
        crate::audio::batch_ops::execute_batch_album_rename(&library, &db, &req)
    })
    .await
    .map_err(|e| AppError::Internal(format!("Execute batch album rename task failed: {e}")))?
}

#[tauri::command]
async fn library_scan_duplicate_editions(
    state: State<'_, AppState>,
) -> AppResult<Vec<DuplicateEditionGroup>> {
    let db = state.db.clone();
    tokio::task::spawn_blocking(move || crate::audio::batch_ops::scan_duplicate_album_groups(&db))
        .await
        .map_err(|e| AppError::Internal(format!("Scan duplicate editions task failed: {e}")))?
}

#[tauri::command]
async fn library_scan_full_dedup(
    app: AppHandle,
    state: State<'_, AppState>,
    include_similar: bool,
) -> AppResult<FullLibraryDedupReport> {
    let db = state.db.clone();
    let cancel = state.dedup_scan_cancel.clone();
    cancel.reset();
    let app_emit = app.clone();
    tokio::task::spawn_blocking(move || {
        crate::audio::full_dedup::scan_full_library_dedup(
            &db,
            include_similar,
            &cancel,
            move |ev| {
                let _ = app_emit.emit(DEDUP_SCAN_PROGRESS_EVENT, &ev);
            },
        )
    })
    .await
    .map_err(|e| AppError::Internal(format!("Scan full library dedup task failed: {e}")))?
}

#[tauri::command]
fn library_cancel_dedup_scan(state: State<'_, AppState>) -> AppResult<()> {
    state.dedup_scan_cancel.cancel();
    Ok(())
}

#[tauri::command]
async fn library_execute_dedup_cleanup(
    state: State<'_, AppState>,
    req: DedupCleanupRequest,
) -> AppResult<DedupCleanupResult> {
    let _pause = state.watcher_ctl.pause();
    let library = state.library.clone();
    let db = state.db.clone();
    let audio = Arc::clone(&state.audio);
    tokio::task::spawn_blocking(move || {
        let _pause = _pause;
        crate::audio::full_dedup::execute_dedup_cleanup(&library, &db, audio.as_ref(), &req)
    })
    .await
    .map_err(|e| AppError::Internal(format!("Execute dedup cleanup task failed: {e}")))?
}

#[tauri::command]
async fn library_run_batch_purity(
    app: AppHandle,
    state: State<'_, AppState>,
    album_ids: Option<Vec<String>>,
    sample_per_album: bool,
) -> AppResult<BatchPurityReport> {
    let db = state.db.clone();
    let control = state.batch_purity_ctl.clone();
    control.reset();
    let app_emit = app.clone();
    tokio::task::spawn_blocking(move || {
        crate::audio::batch_purity::run_batch_purity_audit(
            &db,
            album_ids.as_deref(),
            sample_per_album,
            &control,
            move |ev| {
                let _ = app_emit.emit(BATCH_PURITY_PROGRESS_EVENT, &ev);
            },
        )
    })
    .await
    .map_err(|e| AppError::Internal(format!("Run batch purity audit task failed: {e}")))?
}

#[tauri::command]
fn library_cancel_batch_purity(state: State<'_, AppState>) -> AppResult<()> {
    state.batch_purity_ctl.cancel();
    Ok(())
}

#[tauri::command]
async fn library_export_batch_purity_csv(
    items: Vec<BatchPurityItem>,
    output_path: String,
) -> AppResult<String> {
    tokio::task::spawn_blocking(move || {
        crate::audio::batch_purity::export_batch_purity_csv(&items, Path::new(output_path.trim()))
    })
    .await
    .map_err(|e| AppError::Internal(format!("Export batch purity CSV task failed: {e}")))?
}

#[tauri::command]
async fn library_inspect_roots_health(
    state: State<'_, AppState>,
) -> AppResult<Vec<LibraryRootHealth>> {
    let db = state.db.clone();
    tokio::task::spawn_blocking(move || crate::audio::watcher::inspect_library_roots_health(&db))
        .await
        .map_err(|e| AppError::Internal(format!("Inspect library roots health task failed: {e}")))?
}

#[tauri::command]
fn library_batch_add_to_playlist(
    state: State<'_, AppState>,
    playlist_id: String,
    track_ids: Vec<String>,
) -> AppResult<u32> {
    crate::audio::playlist_ops::batch_add_to_playlist(&state.db, &playlist_id, &track_ids)
}

#[tauri::command]
fn library_batch_remove_from_playlist(
    state: State<'_, AppState>,
    playlist_id: String,
    track_ids: Vec<String>,
) -> AppResult<u32> {
    crate::audio::playlist_ops::batch_remove_from_playlist(&state.db, &playlist_id, &track_ids)
}

#[tauri::command]
fn library_rename_playlist(
    state: State<'_, AppState>,
    playlist_id: String,
    new_name: String,
) -> AppResult<Playlist> {
    crate::audio::playlist_ops::rename_playlist_checked(&state.db, &playlist_id, &new_name)
}

#[tauri::command]
fn library_reorder_playlist_tracks(
    state: State<'_, AppState>,
    playlist_id: String,
    ordered_track_ids: Vec<String>,
) -> AppResult<u32> {
    crate::audio::playlist_ops::reorder_playlist(&state.db, &playlist_id, &ordered_track_ids)
}

#[tauri::command]
fn library_deduplicate_playlist(
    state: State<'_, AppState>,
    playlist_id: String,
) -> AppResult<u32> {
    crate::audio::playlist_ops::deduplicate_playlist(&state.db, &playlist_id)
}

#[tauri::command]
fn library_batch_delete_playlists(
    state: State<'_, AppState>,
    playlist_ids: Vec<String>,
) -> AppResult<u32> {
    crate::audio::playlist_ops::batch_delete_playlists(&state.db, &playlist_ids)
}

#[tauri::command]
async fn library_batch_export_playlists_m3u8(
    state: State<'_, AppState>,
    playlist_ids: Vec<String>,
    dest_dir: String,
) -> AppResult<PlaylistBatchResult> {
    let db = state.db.clone();
    tokio::task::spawn_blocking(move || {
        crate::audio::playlist_ops::batch_export_playlists_m3u8(
            &db,
            &playlist_ids,
            Path::new(dest_dir.trim()),
        )
    })
    .await
    .map_err(|e| AppError::Internal(format!("Batch export playlists M3U8 task failed: {e}")))?
}

#[tauri::command]
async fn library_measure_album_dr(
    state: State<'_, AppState>,
    album_id: String,
) -> AppResult<AlbumDrReport> {
    let db = state.db.clone();
    tokio::task::spawn_blocking(move || crate::audio::purity::measure_album_dr(&db, &album_id))
        .await
        .map_err(|e| AppError::Internal(format!("Measure album DR task failed: {e}")))?
}

#[tauri::command]
async fn library_save_album_dr_report(
    state: State<'_, AppState>,
    album_id: String,
    output_path: Option<String>,
) -> AppResult<String> {
    let db = state.db.clone();
    tokio::task::spawn_blocking(move || {
        crate::audio::purity::save_album_dr_report(&db, &album_id, output_path.as_deref())
    })
    .await
    .map_err(|e| AppError::Internal(format!("Save album DR report task failed: {e}")))?
}

#[tauri::command]
async fn library_preview_repackage(
    state: State<'_, AppState>,
    album_id: String,
) -> AppResult<RepackagePreview> {
    let db = state.db.clone();
    tokio::task::spawn_blocking(move || {
        crate::audio::repackager::preview_album_repackage(&db, &album_id)
    })
    .await
    .map_err(|e| AppError::Internal(format!("Preview album repackage task failed: {e}")))?
}

#[tauri::command]
async fn library_execute_repackage(
    app: AppHandle,
    state: State<'_, AppState>,
    request: RepackageExecuteRequest,
) -> AppResult<RepackageExecuteResult> {
    let _pause = state.watcher_ctl.pause();
    let db = state.db.clone();
    let control = state.repackage_control.clone();
    control.reset();
    let app_emit = app.clone();
    let result = tokio::task::spawn_blocking(move || {
        let _pause = _pause;
        crate::audio::repackager::execute_album_repackage(&db, request, &control, |ev| {
            let _ = app_emit.emit("library:repackage-progress", &ev);
        })
    })
    .await
    .map_err(|e| AppError::Internal(format!("Execute album repackage task failed: {e}")))??;

    let _ = app.emit("library:auto-refreshed", ());
    Ok(result)
}

#[tauri::command]
fn library_cancel_repackage(state: State<'_, AppState>) -> AppResult<bool> {
    state.repackage_control.cancel();
    Ok(true)
}

#[tauri::command]
async fn library_preview_tag_filename(
    state: State<'_, AppState>,
    request: TagFilenamePreviewRequest,
) -> AppResult<TagFilenamePreviewResult> {
    let db = state.db.clone();
    tokio::task::spawn_blocking(move || {
        crate::audio::tag_normalizer::preview_tag_filename(&db, &request)
    })
    .await
    .map_err(|e| AppError::Internal(format!("Preview tag/filename task failed: {e}")))?
}

#[tauri::command]
async fn library_apply_tag_filename(
    app: AppHandle,
    state: State<'_, AppState>,
    request: TagFilenameApplyRequest,
) -> AppResult<TagFilenameApplyResult> {
    let _pause = state.watcher_ctl.pause();
    let db = state.db.clone();
    let result = tokio::task::spawn_blocking(move || {
        let _pause = _pause;
        crate::audio::tag_normalizer::apply_tag_filename(&db, &request)
    })
    .await
    .map_err(|e| AppError::Internal(format!("Apply tag/filename task failed: {e}")))??;

    let _ = app.emit("library:auto-refreshed", ());
    Ok(result)
}

#[tauri::command]
async fn library_backfill_classical_meta(
    app: AppHandle,
    state: State<'_, AppState>,
) -> AppResult<u32> {
    let db = state.db.clone();
    let updated = tokio::task::spawn_blocking(move || {
        crate::audio::scanner::backfill_classical_metadata_from_disk(&db)
    })
    .await
    .map_err(|e| AppError::Internal(format!("Backfill classical metadata task failed: {e}")))??;

    if updated > 0 {
        let _ = app.emit("library:auto-refreshed", ());
    }
    Ok(updated)
}

#[tauri::command]
async fn library_verify_album_integrity(
    app: AppHandle,
    state: State<'_, AppState>,
    album_id: String,
) -> AppResult<AlbumIntegrityReport> {
    let db = state.db.clone();
    let control = state.integrity_control.clone();
    control.reset();
    let app_emit = app.clone();
    tokio::task::spawn_blocking(move || {
        crate::audio::integrity_verifier::verify_album_integrity(
            &db,
            &album_id,
            &control,
            move |ev| {
                let _ = app_emit.emit("library:integrity-progress", &ev);
            },
        )
    })
    .await
    .map_err(|e| AppError::Internal(format!("Verify album integrity task failed: {e}")))?
}

#[tauri::command]
fn library_cancel_integrity_verify(state: State<'_, AppState>) -> AppResult<bool> {
    state.integrity_control.cancel();
    Ok(true)
}

#[tauri::command]
fn library_set_album_official_dr(
    state: State<'_, AppState>,
    album_id: String,
    official_dr: u8,
) -> AppResult<bool> {
    state.db.set_album_official_dr(&album_id, official_dr)
}

#[tauri::command]
fn smart_playlists_list(state: State<'_, AppState>) -> AppResult<Vec<SmartPlaylistRecord>> {
    state.db.list_smart_playlists()
}

#[tauri::command]
async fn smart_playlist_evaluate(
    state: State<'_, AppState>,
    smart_id: String,
) -> AppResult<SmartPlaylistEvaluation> {
    let db = state.db.clone();
    tokio::task::spawn_blocking(move || db.evaluate_smart_playlist(&smart_id))
        .await
        .map_err(|e| AppError::Internal(format!("Evaluate smart playlist task failed: {e}")))?
}

#[tauri::command]
fn smart_playlist_upsert(
    state: State<'_, AppState>,
    request: SmartPlaylistUpsertRequest,
) -> AppResult<SmartPlaylistRecord> {
    state.db.upsert_smart_playlist(&request)
}

#[tauri::command]
fn smart_playlist_delete(state: State<'_, AppState>, smart_id: String) -> AppResult<bool> {
    state.db.delete_smart_playlist(&smart_id)
}

#[tauri::command]
async fn library_compare_editions(
    state: State<'_, AppState>,
    req: EditionDiffRequest,
) -> AppResult<EditionDiffReport> {
    let db = state.db.clone();
    let ab_compare = Arc::clone(&state.ab_compare);
    tokio::task::spawn_blocking(move || {
        crate::audio::edition_diff::compare_track_editions(&db, Some(ab_compare.as_ref()), &req)
    })
    .await
    .map_err(|e| AppError::Internal(format!("Compare track editions task failed: {e}")))?
}

#[tauri::command]
fn track_bookmarks_list(
    state: State<'_, AppState>,
    track_id: String,
) -> AppResult<Vec<TrackBookmark>> {
    state.db.list_track_bookmarks(&track_id)
}

#[tauri::command]
fn track_bookmark_upsert(
    state: State<'_, AppState>,
    req: TrackBookmarkUpsertRequest,
) -> AppResult<TrackBookmark> {
    state.db.upsert_track_bookmark(&req)
}

#[tauri::command]
fn track_bookmark_delete(state: State<'_, AppState>, bookmark_id: String) -> AppResult<bool> {
    state.db.delete_track_bookmark(&bookmark_id)
}

// ============================================================================
// Audio Player (`libmpv`) Commands
// ============================================================================

#[tauri::command]
fn player_get_state(state: State<'_, AppState>) -> AppResult<PlaybackState> {
    Ok(state.audio.get_state())
}

#[tauri::command]
fn player_play_album(
    state: State<'_, AppState>,
    album_id: String,
    start_track_id: Option<String>,
) -> AppResult<PlaybackState> {
    state.audio.play_album(&album_id, start_track_id.as_deref())
}

#[tauri::command]
fn player_play_track(
    state: State<'_, AppState>,
    track_id: String,
    queue_track_ids: Option<Vec<String>>,
) -> AppResult<PlaybackState> {
    state
        .audio
        .play_track_with_queue(&track_id, queue_track_ids.as_deref())
}

#[tauri::command]
fn player_play_audition(
    state: State<'_, AppState>,
    track: AuditionTrack,
) -> AppResult<PlaybackState> {
    let url_lower = track.url.to_ascii_lowercase();
    let is_baidu_stream = track.is_cloud_stream
        || url_lower.contains("baidupcs.com")
        || url_lower.contains("pan.baidu.com")
        || url_lower.contains("bdstatic.com");

    if is_baidu_stream {
        return state
            .audio
            .play_audition_with_headers(track, Some("pan.baidu.com"), &[]);
    }

    let rules = state.site.current_rules();
    let ua = state.site.user_agent();
    let referer = format!("{}/", rules.base_url.trim_end_matches('/'));
    let mut headers = vec![("Referer".to_string(), referer)];

    let is_site_origin =
        rules.is_same_origin_url(&track.url) || url_lower.contains("cnhifi.net");
    if is_site_origin {
        if let Some(cookie_header) = state.site.export_cookie_header_for_url(&track.url) {
            headers.push(("Cookie".to_string(), cookie_header));
        }
    }

    state
        .audio
        .play_audition_with_headers(track, Some(&ua), &headers)
}

#[tauri::command]
async fn player_play_cloud_track(
    app: AppHandle,
    state: State<'_, AppState>,
    req: CloudStreamPlayRequest,
) -> AppResult<PlaybackState> {
    let (stream_url, filename) = state
        .baidu
        .prepare_cloud_stream_url(&app, &req.share_url, req.share_pwd.as_deref(), req.fs_id)
        .await?;

    let fallback_title = std::path::Path::new(&filename)
        .file_stem()
        .and_then(|s| s.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&filename)
        .to_string();

    let title = if req.title.trim().is_empty() {
        fallback_title
    } else {
        req.title.trim().to_string()
    };

    let artist = if req.artist.trim().is_empty() {
        req.album_title.trim().to_string()
    } else {
        req.artist.trim().to_string()
    };

    let track = AuditionTrack {
        title,
        artist,
        url: stream_url,
        cover_url: req.cover_url,
        share_url: Some(req.share_url),
        share_pwd: req.share_pwd,
        fs_id: Some(req.fs_id),
        is_cloud_stream: true,
    };

    state
        .audio
        .play_audition_with_headers(track, Some("pan.baidu.com"), &[])
}

#[tauri::command]
fn player_toggle_play(state: State<'_, AppState>) -> AppResult<PlaybackState> {
    state.audio.toggle_play()
}

#[tauri::command]
fn player_seek(state: State<'_, AppState>, position_secs: f64) -> AppResult<PlaybackState> {
    state.audio.seek(position_secs)
}

#[tauri::command]
fn player_next(state: State<'_, AppState>) -> AppResult<PlaybackState> {
    state.audio.next_track()
}

#[tauri::command]
fn player_prev(state: State<'_, AppState>) -> AppResult<PlaybackState> {
    state.audio.prev_track()
}

#[tauri::command]
fn player_set_volume(state: State<'_, AppState>, volume: u8) -> AppResult<PlaybackState> {
    state.audio.set_volume(volume)
}

#[tauri::command]
fn player_set_muted(state: State<'_, AppState>, muted: bool) -> AppResult<PlaybackState> {
    state.audio.set_muted(muted)
}

#[tauri::command]
fn player_set_loop_mode(state: State<'_, AppState>, mode: String) -> AppResult<PlaybackState> {
    state.audio.set_loop_mode(&mode)
}

#[tauri::command]
fn player_list_devices(state: State<'_, AppState>) -> AppResult<Vec<AudioDeviceInfo>> {
    state.audio.list_devices()
}

#[tauri::command]
fn player_set_device(state: State<'_, AppState>, device_id: String) -> AppResult<PlaybackState> {
    state.audio.set_audio_device(&device_id)
}

#[tauri::command]
fn player_set_wasapi_exclusive(
    state: State<'_, AppState>,
    exclusive: bool,
) -> AppResult<PlaybackState> {
    state.audio.set_wasapi_exclusive(exclusive)
}

#[tauri::command]
fn player_set_bit_perfect(
    state: State<'_, AppState>,
    enabled: bool,
) -> AppResult<PlaybackState> {
    state.audio.set_bit_perfect_mode(enabled)
}

#[tauri::command]
fn player_apply_audiophile_settings(
    state: State<'_, AppState>,
    auto_switch_usb_dac: bool,
    dac_lock_delay_ms: u32,
    dsd_target_sample_rate: u32,
) -> AppResult<PlaybackState> {
    state.audio.apply_audiophile_settings(
        auto_switch_usb_dac,
        dac_lock_delay_ms,
        dsd_target_sample_rate,
    )
}

#[tauri::command]
async fn player_get_waveform(
    file_path: String,
    bar_count: Option<u32>,
) -> AppResult<WaveformEnvelope> {
    let bars = bar_count.unwrap_or(64) as usize;
    tokio::task::spawn_blocking(move || {
        crate::audio::waveform::compute_waveform_envelope(Path::new(file_path.trim()), bars)
    })
    .await
    .map_err(|e| AppError::Internal(format!("Compute waveform task failed: {e}")))?
}

#[tauri::command]
fn player_set_dsd_mode(state: State<'_, AppState>, mode: String) -> AppResult<PlaybackState> {
    state.audio.set_dsd_output_mode(&mode)
}

#[tauri::command]
fn player_play_next(
    state: State<'_, AppState>,
    track_ids: Vec<String>,
    tracks: Option<Vec<LocalTrack>>,
) -> AppResult<PlaybackState> {
    state.audio.play_next(track_ids, tracks)
}

#[tauri::command]
fn player_append_queue(
    state: State<'_, AppState>,
    track_ids: Vec<String>,
    tracks: Option<Vec<LocalTrack>>,
) -> AppResult<PlaybackState> {
    state.audio.append_queue(track_ids, tracks)
}

#[tauri::command]
fn player_remove_queue_index(
    state: State<'_, AppState>,
    index: usize,
) -> AppResult<PlaybackState> {
    state.audio.remove_queue_index(index)
}

#[tauri::command]
fn player_move_queue_item(
    state: State<'_, AppState>,
    from_index: usize,
    to_index: usize,
) -> AppResult<PlaybackState> {
    state.audio.move_queue_item(from_index, to_index)
}

#[tauri::command]
fn player_clear_queue(state: State<'_, AppState>) -> AppResult<PlaybackState> {
    state.audio.clear_queue()
}

#[tauri::command]
fn player_remove_queue_indices(
    state: State<'_, AppState>,
    indices: Vec<usize>,
) -> AppResult<PlaybackState> {
    state.audio.remove_queue_indices(&indices)
}

#[tauri::command]
fn player_promote_queue_indices(
    state: State<'_, AppState>,
    indices: Vec<usize>,
) -> AppResult<PlaybackState> {
    state.audio.promote_queue_indices(&indices)
}

#[tauri::command]
fn player_deduplicate_queue(state: State<'_, AppState>) -> AppResult<PlaybackState> {
    state.audio.deduplicate_queue()
}

#[tauri::command]
fn player_clear_played_queue(state: State<'_, AppState>) -> AppResult<PlaybackState> {
    state.audio.clear_played_queue()
}

#[tauri::command]
fn player_group_queue_clock_domain(state: State<'_, AppState>) -> AppResult<PlaybackState> {
    state.audio.group_queue_by_clock_domain()
}

#[tauri::command]
fn player_set_graceful_stop(
    state: State<'_, AppState>,
    mode: String,
    wait_track_end: Option<bool>,
) -> AppResult<PlaybackState> {
    state.audio.set_graceful_stop_options(&mode, wait_track_end)
}

#[tauri::command]
fn player_set_ram_preload(
    state: State<'_, AppState>,
    max_mb: u32,
) -> AppResult<PlaybackState> {
    state.audio.set_ram_preload_max_mb(max_mb)
}

#[tauri::command]
async fn player_probe_dac_capabilities(
    state: State<'_, AppState>,
    device_id: Option<String>,
) -> AppResult<DacCapabilities> {
    let audio = Arc::clone(&state.audio);
    tokio::task::spawn_blocking(move || audio.probe_dac_capabilities(device_id.as_deref()))
        .await
        .map_err(|e| AppError::Internal(format!("Probe DAC capabilities task failed: {e}")))
}

#[tauri::command]
fn player_set_channel_guard(
    state: State<'_, AppState>,
    enabled: bool,
) -> AppResult<PlaybackState> {
    state.audio.set_channel_guard(enabled)
}

#[tauri::command]
fn player_set_release_exclusive_on_pause(
    state: State<'_, AppState>,
    enabled: bool,
) -> Result<PlaybackState, IpcError> {
    let mut settings = state.db.get_settings()?;
    settings.release_exclusive_on_pause = enabled;
    state.db.save_settings(&settings)?;
    state.audio.set_release_exclusive_on_pause(enabled)
}

#[tauri::command]
async fn audio_sample_level_phase(
    state: State<'_, AppState>,
    position_secs: Option<f64>,
) -> AppResult<StereoTelemetrySnapshot> {
    // STRICT REDLINE #0: Read-only metadata snapshot ONLY — zero libmpv engine interaction,
    // zero `af=` audio filters, zero WASAPI Exclusive / DoP stream mutation.
    let pb = state.audio.get_state();
    let Some(track) = pb.current_track else {
        return Ok(StereoTelemetrySnapshot::default());
    };
    if pb.is_audition {
        return Ok(StereoTelemetrySnapshot {
            available: false,
            track_id: track.id,
            ..Default::default()
        });
    }
    let pos = position_secs
        .filter(|p| p.is_finite() && *p >= 0.0)
        .unwrap_or_else(|| {
            if pb.position_secs.is_finite() && pb.position_secs >= 0.0 {
                pb.position_secs
            } else {
                0.0
            }
        });
    let analyzer = Arc::clone(&state.level_analyzer);
    tokio::task::spawn_blocking(move || analyzer.sample_track_window(&track, pos))
        .await
        .map_err(|e| AppError::Internal(format!("Sample stereo level/phase task failed: {e}")))
}

// ============================================================================
// Physical Optical Disc Transport & Lossless Ripper v5.0 Commands
// ============================================================================

#[tauri::command]
async fn optical_get_status(
    state: State<'_, AppState>,
    force_reprobe: Option<bool>,
) -> Result<OpticalDiscSnapshot, IpcError> {
    state
        .optical
        .get_status(force_reprobe.unwrap_or(false))
        .await
}

#[tauri::command]
async fn optical_select_drive(
    state: State<'_, AppState>,
    drive_letter: String,
) -> Result<OpticalDiscSnapshot, IpcError> {
    state.optical.select_drive(&drive_letter).await
}

#[tauri::command]
async fn optical_eject_disc(
    state: State<'_, AppState>,
    drive_letter: Option<String>,
) -> Result<OpticalDiscSnapshot, IpcError> {
    state
        .optical
        .eject_disc(drive_letter.as_deref(), Some(&state.audio))
        .await
}

#[tauri::command]
async fn optical_load_tray(
    state: State<'_, AppState>,
    drive_letter: Option<String>,
) -> Result<OpticalDiscSnapshot, IpcError> {
    state.optical.load_tray(drive_letter.as_deref()).await
}

#[tauri::command]
fn optical_get_playable_tracks(
    state: State<'_, AppState>,
    track_numbers: Option<Vec<u32>>,
) -> Result<Vec<LocalTrack>, IpcError> {
    state
        .optical
        .get_playable_tracks(track_numbers.as_deref())
}

#[tauri::command]
async fn optical_update_disc_meta(
    state: State<'_, AppState>,
    input: OpticalUpdateMetaRequest,
) -> Result<OpticalDiscSnapshot, IpcError> {
    state.optical.update_disc_meta(input).await
}

#[tauri::command]
async fn optical_refresh_online_cover(
    state: State<'_, AppState>,
    force: Option<bool>,
) -> Result<OpticalDiscSnapshot, IpcError> {
    state
        .optical
        .refresh_online_cover(force.unwrap_or(true))
        .await
}

#[tauri::command]
async fn optical_set_cover_url(
    state: State<'_, AppState>,
    disc_id: String,
    image_url: String,
) -> Result<OpticalDiscSnapshot, IpcError> {
    let snap = state.optical.set_cover_url(&disc_id, &image_url).await?;
    if snap.disc_id.as_deref() == Some(disc_id.trim()) {
        state.audio.update_album_cover_in_queue(
            &format!("optical::{}", disc_id.trim()),
            snap.cover_path.clone(),
        );
    }
    Ok(snap)
}

#[tauri::command]
async fn optical_set_cover_file(
    state: State<'_, AppState>,
    disc_id: String,
    source_file_path: String,
) -> Result<OpticalDiscSnapshot, IpcError> {
    let snap = state
        .optical
        .set_cover_file(&disc_id, &source_file_path)
        .await?;
    if snap.disc_id.as_deref() == Some(disc_id.trim()) {
        state.audio.update_album_cover_in_queue(
            &format!("optical::{}", disc_id.trim()),
            snap.cover_path.clone(),
        );
    }
    Ok(snap)
}

#[tauri::command]
async fn optical_start_rip(
    state: State<'_, AppState>,
    mut request: OpticalRipRequest,
) -> Result<OpticalRipResult, IpcError> {
    if request
        .target_root_dir
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .is_none()
    {
        if let Ok(settings) = state.db.get_settings() {
            if let Some(dir) = settings
                .optical_rip_target_dir
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                request.target_root_dir = Some(dir.to_string());
            }
        }
    }
    state.optical.start_rip(request, &state.library).await
}

#[tauri::command]
fn optical_cancel_rip(state: State<'_, AppState>) -> Result<bool, IpcError> {
    Ok(state.optical.cancel_rip())
}

// ============================================================================
// Reference Transport v3.0 Commands (SACD ISO, CUE Split, A/B Compare, Batch, Mini Window)
// ============================================================================

#[tauri::command]
async fn sacd_inspect_iso(iso_path: String) -> AppResult<SacdIsoInfo> {
    tokio::task::spawn_blocking(move || {
        crate::audio::sacd_iso::inspect_sacd_iso(Path::new(iso_path.trim()))
    })
    .await
    .map_err(|e| AppError::Internal(format!("Inspect SACD ISO task failed: {e}")))?
}

#[tauri::command]
async fn sacd_extract_dsf(
    app: AppHandle,
    state: State<'_, AppState>,
    iso_path: String,
    output_dir: Option<String>,
    track_numbers: Option<Vec<u32>>,
) -> AppResult<SacdExportResult> {
    let _pause = state.watcher_ctl.pause();
    let control = state.sacd_export_ctl.clone();
    control.reset();
    let app_emit = app.clone();
    tokio::task::spawn_blocking(move || {
        let _pause = _pause;
        let out_path = output_dir
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from);
        crate::audio::sacd_export::extract_sacd_iso_to_dsf(
            Path::new(iso_path.trim()),
            out_path.as_deref(),
            track_numbers.as_deref(),
            &control,
            |ev| {
                let _ = app_emit.emit("sacd:export-progress", &ev);
            },
        )
    })
    .await
    .map_err(|e| AppError::Internal(format!("Extract SACD DSF task failed: {e}")))?
}

#[tauri::command]
fn sacd_cancel_extract(state: State<'_, AppState>) -> AppResult<()> {
    state.sacd_export_ctl.cancel();
    Ok(())
}

#[tauri::command]
async fn cue_preview_split(cue_path: String) -> AppResult<CueSplitPreview> {
    tokio::task::spawn_blocking(move || {
        crate::audio::cue_splitter::preview_cue_split(Path::new(cue_path.trim()))
    })
    .await
    .map_err(|e| AppError::Internal(format!("Preview CUE split task failed: {e}")))?
}

#[tauri::command]
async fn cue_execute_split(
    app: AppHandle,
    state: State<'_, AppState>,
    cue_path: String,
    output_dir: Option<String>,
    auto_import: bool,
) -> AppResult<CueSplitResult> {
    let _pause = state.watcher_ctl.pause();
    let control = state.cue_split_ctl.clone();
    control.reset();
    let library = state.library.clone();
    let app_emit = app.clone();
    tokio::task::spawn_blocking(move || {
        let _pause = _pause;
        let out_path = output_dir
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from);
        let mut result = crate::audio::cue_splitter::execute_cue_split(
            Path::new(cue_path.trim()),
            out_path.as_deref(),
            &control,
            |ev| {
                let _ = app_emit.emit("cue:split-progress", &ev);
            },
        )?;
        if auto_import && !result.cancelled && !result.output_dir.trim().is_empty() {
            match library.scan_album_folder(Path::new(result.output_dir.trim())) {
                Ok(albums) => {
                    result.imported_album_count = albums.len() as u32;
                }
                Err(err) => {
                    tracing::warn!(
                        "Auto-import after CUE split failed for '{}': {}",
                        result.output_dir,
                        err
                    );
                }
            }
        }
        Ok(result)
    })
    .await
    .map_err(|e| AppError::Internal(format!("Execute CUE split task failed: {e}")))?
}

#[tauri::command]
fn cue_cancel_split(state: State<'_, AppState>) -> AppResult<()> {
    state.cue_split_ctl.cancel();
    Ok(())
}

#[tauri::command]
fn ab_compare_get_state(state: State<'_, AppState>) -> AppResult<AbCompareState> {
    Ok(state.ab_compare.state())
}

#[tauri::command]
async fn ab_compare_set_slot(
    state: State<'_, AppState>,
    slot: String,
    track_id: String,
) -> AppResult<AbCompareState> {
    let db = state.db.clone();
    let audio = Arc::clone(&state.audio);
    let ab_compare = Arc::clone(&state.ab_compare);
    tokio::task::spawn_blocking(move || {
        let tid = track_id.trim();
        let track = db
            .get_local_track(tid)?
            .or_else(|| {
                let pb = audio.get_state();
                pb.current_track
                    .filter(|t| t.id == tid)
                    .or_else(|| pb.queue.into_iter().find(|t| t.id == tid))
            })
            .ok_or_else(|| AppError::NotFound(format!("未找到可用于 A/B 对比的音轨: {tid}")))?;
        let ram_ready = if track.cue_path.is_none() {
            audio.preload_track_into_ram(&track.file_path)
        } else {
            false
        };
        ab_compare.set_slot(&slot, track, ram_ready)
    })
    .await
    .map_err(|e| AppError::Internal(format!("Set A/B compare slot task failed: {e}")))?
}

#[tauri::command]
fn ab_compare_switch(
    state: State<'_, AppState>,
    target_slot: Option<String>,
) -> AppResult<AbCompareState> {
    let (pos, is_playing) = state.audio.current_live_position_and_playing();
    let plan = state.ab_compare.plan_switch(target_slot.as_deref(), pos)?;
    state.audio.play_track_at_position(
        plan.target_track,
        plan.seek_position_secs,
        is_playing,
    )?;
    Ok(plan.state)
}

#[tauri::command]
fn ab_compare_set_blind_mode(
    state: State<'_, AppState>,
    blind: bool,
    reveal: bool,
) -> AppResult<AbCompareState> {
    Ok(state.ab_compare.set_blind_mode(blind, reveal))
}

#[tauri::command]
fn ab_compare_clear(state: State<'_, AppState>) -> AppResult<AbCompareState> {
    Ok(state.ab_compare.clear())
}

#[tauri::command]
fn ab_compare_start_abx(
    state: State<'_, AppState>,
    target_trials: Option<u32>,
) -> AppResult<AbCompareState> {
    state.ab_compare.start_abx(target_trials)
}

#[tauri::command]
fn ab_compare_listen_abx(
    state: State<'_, AppState>,
    target: String,
) -> AppResult<AbCompareState> {
    let (pos, _) = state.audio.current_live_position_and_playing();
    let plan = state.ab_compare.plan_abx_listen(&target, pos)?;
    state
        .audio
        .play_track_at_position(plan.target_track, plan.seek_position_secs, true)?;
    Ok(plan.state)
}

#[tauri::command]
fn ab_compare_submit_abx_guess(
    state: State<'_, AppState>,
    guess: String,
) -> AppResult<AbCompareState> {
    state.ab_compare.submit_abx_guess(&guess)
}

#[tauri::command]
async fn catalog_enqueue_batch(
    app: AppHandle,
    state: State<'_, AppState>,
    album_ids: Vec<String>,
    target_dir: Option<String>,
    sync_to_dap: bool,
) -> AppResult<BatchEnqueueResult> {
    let app_emit = app.clone();
    crate::pipeline::batch_queue::enqueue_catalog_batch(
        Arc::clone(&state.site),
        state.pipeline.clone(),
        album_ids,
        target_dir,
        sync_to_dap,
        move |ev| {
            let _ = app_emit.emit(CATALOG_BATCH_PROGRESS_EVENT, &ev);
        },
    )
    .await
}

#[tauri::command]
fn window_set_mini_mode(
    app: AppHandle,
    state: State<'_, AppState>,
    mini: bool,
) -> AppResult<bool> {
    let win = app
        .get_webview_window("main")
        .ok_or_else(|| AppError::NotFound("主窗口不存在".to_string()))?;

    let map_win_err = |e: tauri::Error| AppError::Internal(format!("调整窗口模式失败: {e}"));

    if mini {
        let was_maximized = win.is_maximized().unwrap_or(false);
        {
            let mut guard = state
                .mini_window_restore
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if guard.is_none() {
                *guard = Some(SavedWindowBounds {
                    position: win.outer_position().ok(),
                    size: win.outer_size().ok(),
                    was_maximized,
                });
            }
        }
        if was_maximized {
            let _ = win.unmaximize();
        }
        win.set_decorations(false).map_err(map_win_err)?;
        win.set_always_on_top(true).map_err(map_win_err)?;
        win.set_min_size(Some(tauri::LogicalSize::new(320.0_f64, 68.0_f64)))
            .map_err(map_win_err)?;
        win.set_size(tauri::LogicalSize::new(360.0_f64, 76.0_f64))
            .map_err(map_win_err)?;
        Ok(true)
    } else {
        let saved = {
            let mut guard = state
                .mini_window_restore
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.take()
        };

        win.set_always_on_top(false).map_err(map_win_err)?;
        win.set_decorations(true).map_err(map_win_err)?;

        if let Some(bounds) = saved {
            if !bounds.was_maximized {
                if let Some(sz) = bounds.size {
                    let _ = win.set_size(sz);
                } else {
                    let _ = win.set_size(tauri::LogicalSize::new(1360.0_f64, 860.0_f64));
                }
            } else {
                let _ = win.set_size(tauri::LogicalSize::new(1360.0_f64, 860.0_f64));
            }
            let _ = win.set_min_size(Some(tauri::LogicalSize::new(1080.0_f64, 700.0_f64)));
            if !bounds.was_maximized {
                if let Some(pos) = bounds.position {
                    let _ = win.set_position(pos);
                } else {
                    let _ = win.center();
                }
            } else {
                let _ = win.center();
                let _ = win.maximize();
            }
        } else {
            let _ = win.set_size(tauri::LogicalSize::new(1360.0_f64, 860.0_f64));
            let _ = win.set_min_size(Some(tauri::LogicalSize::new(1080.0_f64, 700.0_f64)));
            let _ = win.center();
        }
        Ok(false)
    }
}

#[tauri::command]
fn window_start_dragging(app: AppHandle) -> AppResult<()> {
    let win = app
        .get_webview_window("main")
        .ok_or_else(|| AppError::NotFound("主窗口不存在".to_string()))?;
    win.start_dragging()
        .map_err(|e| AppError::Internal(format!("拖动窗口失败: {e}")))
}

// ============================================================================
// Portable DAP / Player Commands
// ============================================================================

#[tauri::command]
async fn dap_list_devices(state: State<'_, AppState>) -> AppResult<Vec<DapDeviceInfo>> {
    let dap = state.dap.clone();
    tokio::task::spawn_blocking(move || dap.list_devices())
        .await
        .map_err(|e| AppError::Internal(format!("DAP list_devices task failed: {e}")))?
}

#[tauri::command]
async fn dap_get_snapshot(state: State<'_, AppState>) -> AppResult<DapLibrarySnapshot> {
    let dap = state.dap.clone();
    tokio::task::spawn_blocking(move || dap.get_snapshot())
        .await
        .map_err(|e| AppError::Internal(format!("DAP get_snapshot task failed: {e}")))?
}

#[tauri::command]
async fn dap_select_device(
    state: State<'_, AppState>,
    device_id: String,
) -> AppResult<DapLibrarySnapshot> {
    let dap = state.dap.clone();
    tokio::task::spawn_blocking(move || dap.select_device(&device_id))
        .await
        .map_err(|e| AppError::Internal(format!("DAP select_device task failed: {e}")))?
}

#[tauri::command]
async fn dap_scan_library(
    state: State<'_, AppState>,
    device_id: Option<String>,
) -> AppResult<DapLibrarySnapshot> {
    let dap = state.dap.clone();
    tokio::task::spawn_blocking(move || dap.scan_library(device_id.as_deref()))
        .await
        .map_err(|e| AppError::Internal(format!("DAP scan_library task failed: {e}")))?
}

#[tauri::command]
async fn dap_fix_usb_conflict(state: State<'_, AppState>) -> AppResult<DapLibrarySnapshot> {
    let dap = state.dap.clone();
    tokio::task::spawn_blocking(move || dap.fix_usb_conflict())
        .await
        .map_err(|e| AppError::Internal(format!("DAP fix_usb_conflict task failed: {e}")))?
}

#[tauri::command]
async fn dap_bind_custom_folder(
    state: State<'_, AppState>,
    folder_path: String,
) -> AppResult<DapLibrarySnapshot> {
    let dap = state.dap.clone();
    tokio::task::spawn_blocking(move || dap.bind_custom_folder(&folder_path))
        .await
        .map_err(|e| AppError::Internal(format!("DAP bind_custom_folder task failed: {e}")))?
}

#[tauri::command]
async fn dap_unbind_custom_folder(
    state: State<'_, AppState>,
    folder_path: String,
) -> AppResult<DapLibrarySnapshot> {
    let dap = state.dap.clone();
    tokio::task::spawn_blocking(move || dap.unbind_custom_folder(&folder_path))
        .await
        .map_err(|e| AppError::Internal(format!("DAP unbind_custom_folder task failed: {e}")))?
}

#[tauri::command]
async fn dap_browse_folder(
    state: State<'_, AppState>,
    device_id: String,
    storage_id: String,
    parent_object_id: Option<String>,
) -> AppResult<Vec<DapFolderEntry>> {
    let dap = state.dap.clone();
    tokio::task::spawn_blocking(move || {
        dap.browse_folder(&device_id, &storage_id, parent_object_id.as_deref())
    })
    .await
    .map_err(|e| AppError::Internal(format!("DAP browse_folder task failed: {e}")))?
}

#[tauri::command]
async fn dap_create_folder(
    state: State<'_, AppState>,
    device_id: String,
    storage_id: String,
    parent_object_id: Option<String>,
    folder_name: String,
) -> AppResult<DapFolderEntry> {
    let dap = state.dap.clone();
    tokio::task::spawn_blocking(move || {
        dap.create_folder(
            &device_id,
            &storage_id,
            parent_object_id.as_deref(),
            &folder_name,
        )
    })
    .await
    .map_err(|e| AppError::Internal(format!("DAP create_folder task failed: {e}")))?
}

#[tauri::command]
async fn dap_update_track(
    state: State<'_, AppState>,
    req: DapUpdateTrackRequest,
) -> AppResult<DapModifyResult> {
    let dap = state.dap.clone();
    tokio::task::spawn_blocking(move || dap.update_track(req))
        .await
        .map_err(|e| AppError::Internal(format!("DAP update_track task failed: {e}")))?
}

#[tauri::command]
async fn dap_update_album(
    state: State<'_, AppState>,
    req: DapUpdateAlbumRequest,
) -> AppResult<DapModifyResult> {
    let dap = state.dap.clone();
    tokio::task::spawn_blocking(move || dap.update_album(req))
        .await
        .map_err(|e| AppError::Internal(format!("DAP update_album task failed: {e}")))?
}

#[tauri::command]
async fn dap_delete_items(
    state: State<'_, AppState>,
    req: DapDeleteRequest,
) -> AppResult<DapDeleteResult> {
    let dap = state.dap.clone();
    tokio::task::spawn_blocking(move || dap.delete_items(req))
        .await
        .map_err(|e| AppError::Internal(format!("DAP delete_items task failed: {e}")))?
}

#[tauri::command]
async fn dap_sync_to_player(
    state: State<'_, AppState>,
    req: DapSyncRequest,
) -> AppResult<DapSyncResult> {
    let dap = state.dap.clone();
    tokio::task::spawn_blocking(move || dap.sync_to_player(req))
        .await
        .map_err(|e| AppError::Internal(format!("DAP sync_to_player task failed: {e}")))?
}

#[tauri::command]
async fn dap_play_track(
    state: State<'_, AppState>,
    device_id: String,
    track_id: String,
) -> AppResult<PlaybackState> {
    let dap = state.dap.clone();
    tokio::task::spawn_blocking(move || dap.play_track(&device_id, &track_id))
        .await
        .map_err(|e| AppError::Internal(format!("DAP play_track task failed: {e}")))?
}

#[tauri::command]
async fn dap_play_album(
    state: State<'_, AppState>,
    device_id: String,
    album_id: String,
    start_track_id: Option<String>,
) -> AppResult<PlaybackState> {
    let dap = state.dap.clone();
    tokio::task::spawn_blocking(move || {
        dap.play_album(&device_id, &album_id, start_track_id.as_deref())
    })
    .await
    .map_err(|e| AppError::Internal(format!("DAP play_album task failed: {e}")))?
}

#[tauri::command]
async fn dap_play_queue(
    state: State<'_, AppState>,
    device_id: String,
    track_ids: Vec<String>,
    start_track_id: String,
) -> AppResult<PlaybackState> {
    let dap = state.dap.clone();
    tokio::task::spawn_blocking(move || {
        dap.play_queue_tracks(&device_id, track_ids, &start_track_id)
    })
    .await
    .map_err(|e| AppError::Internal(format!("DAP play_queue task failed: {e}")))?
}

#[tauri::command]
async fn dap_set_album_cover(
    state: State<'_, AppState>,
    device_id: String,
    album_id: String,
    image_url: Option<String>,
    source_file_path: Option<String>,
    embed_to_tracks: bool,
) -> AppResult<AlbumCoverUpdateResult> {
    let (bytes, ext) = if let Some(url) = image_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        state.artwork.download_image_bytes(url).await?
    } else if let Some(path_str) = source_file_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let path = PathBuf::from(path_str);
        let data = tokio::task::spawn_blocking(move || std::fs::read(&path))
            .await
            .map_err(|e| AppError::Internal(format!("读取封面文件线程异常: {e}")))??;
        let detected_ext = ArtworkService::validate_image_bytes(&data)?;
        (data, detected_ext.to_string())
    } else {
        return Err(AppError::InvalidInput(
            "必须提供封面图片 URL 或本地文件路径".to_string(),
        ));
    };

    let dap = state.dap.clone();
    tokio::task::spawn_blocking(move || {
        dap.set_album_cover_bytes(&device_id, &album_id, &bytes, &ext, embed_to_tracks)
    })
    .await
    .map_err(|e| AppError::Internal(format!("DAP set_album_cover task failed: {e}")))?
}

#[tauri::command]
async fn dap_get_cache_stats(state: State<'_, AppState>) -> AppResult<DapCacheStats> {
    let dap = state.dap.clone();
    tokio::task::spawn_blocking(move || dap.get_cache_stats())
        .await
        .map_err(|e| AppError::Internal(format!("DAP get_cache_stats task failed: {e}")))?
}

#[tauri::command]
async fn dap_clear_cache(state: State<'_, AppState>) -> AppResult<DapCacheStats> {
    let dap = state.dap.clone();
    tokio::task::spawn_blocking(move || dap.clear_cache())
        .await
        .map_err(|e| AppError::Internal(format!("DAP clear_cache task failed: {e}")))?
}

#[tauri::command]
async fn dap_import_to_local(
    state: State<'_, AppState>,
    device_id: String,
    object_ids: Vec<String>,
) -> AppResult<DapImportToLocalResult> {
    let dap = state.dap.clone();
    tokio::task::spawn_blocking(move || dap.import_to_local(&device_id, object_ids))
        .await
        .map_err(|e| AppError::Internal(format!("DAP import_to_local task failed: {e}")))?
}

#[tauri::command]
async fn dap_clean_junk_files(
    state: State<'_, AppState>,
    device_id: String,
) -> AppResult<DapJunkCleanupResult> {
    let dap = state.dap.clone();
    tokio::task::spawn_blocking(move || dap.clean_junk_files(&device_id))
        .await
        .map_err(|e| AppError::Internal(format!("DAP clean_junk_files task failed: {e}")))?
}

#[tauri::command]
fn dap_trigger_enrich(
    state: State<'_, AppState>,
    device_id: Option<String>,
    force_online_covers: bool,
) -> AppResult<()> {
    state
        .dap
        .trigger_enrich(device_id.as_deref(), force_online_covers)
}

#[tauri::command]
fn dap_cancel_junk_cleanup(state: State<'_, AppState>) -> AppResult<()> {
    state.dap.cancel_junk_cleanup();
    Ok(())
}

#[tauri::command]
async fn dap_compute_diff(
    state: State<'_, AppState>,
    device_id: Option<String>,
    preferred_storage_id: Option<String>,
    storage_id: Option<String>,
) -> AppResult<DapDiffSummary> {
    let dap = state.dap.clone();
    let db = state.db.clone();
    let target_storage = preferred_storage_id
        .filter(|s| !s.trim().is_empty())
        .or_else(|| storage_id.filter(|s| !s.trim().is_empty()));
    let _ = device_id;
    tokio::task::spawn_blocking(move || dap.compute_diff(&db, target_storage.as_deref()))
        .await
        .map_err(|e| AppError::Internal(format!("DAP compute_diff task failed: {e}")))?
}

#[tauri::command]
async fn dap_batch_sync_albums(
    app: AppHandle,
    state: State<'_, AppState>,
    album_ids: Vec<String>,
    device_id: Option<String>,
    storage_id: Option<String>,
    target_root_dir: Option<String>,
    overwrite_existing: bool,
) -> AppResult<DapBatchResult> {
    let dap = state.dap.clone();
    let db = state.db.clone();
    let cancel = state.dap_batch_cancel.clone();
    cancel.reset();
    let app_emit = app.clone();
    tokio::task::spawn_blocking(move || {
        crate::dap::batch_ops::batch_sync_albums_to_dap(
            &dap,
            &db,
            &album_ids,
            device_id.as_deref(),
            storage_id.as_deref(),
            target_root_dir.as_deref(),
            overwrite_existing,
            &cancel,
            move |ev| {
                let _ = app_emit.emit(DAP_BATCH_PROGRESS_EVENT, &ev);
            },
        )
    })
    .await
    .map_err(|e| AppError::Internal(format!("DAP batch sync albums task failed: {e}")))?
}

#[tauri::command]
async fn dap_batch_import_items(
    app: AppHandle,
    state: State<'_, AppState>,
    device_id: String,
    object_ids: Vec<String>,
    dest_dir: String,
) -> AppResult<DapBatchResult> {
    let _pause = state.watcher_ctl.pause();
    let dap = state.dap.clone();
    let cancel = state.dap_batch_cancel.clone();
    cancel.reset();
    let app_emit = app.clone();
    tokio::task::spawn_blocking(move || {
        let _pause = _pause;
        crate::dap::batch_ops::batch_import_dap_items_to_local(
            &dap,
            &device_id,
            &object_ids,
            Path::new(dest_dir.trim()),
            &cancel,
            move |ev| {
                let _ = app_emit.emit(DAP_BATCH_PROGRESS_EVENT, &ev);
            },
        )
    })
    .await
    .map_err(|e| AppError::Internal(format!("DAP batch import items task failed: {e}")))?
}

#[tauri::command]
async fn dap_batch_update_albums_artist(
    app: AppHandle,
    state: State<'_, AppState>,
    req: DapBatchTagRequest,
) -> AppResult<DapBatchResult> {
    let dap = state.dap.clone();
    let cancel = state.dap_batch_cancel.clone();
    cancel.reset();
    let app_emit = app.clone();
    tokio::task::spawn_blocking(move || {
        crate::dap::batch_ops::batch_update_dap_albums_artist(&dap, &req, &cancel, move |ev| {
            let _ = app_emit.emit(DAP_BATCH_PROGRESS_EVENT, &ev);
        })
    })
    .await
    .map_err(|e| AppError::Internal(format!("DAP batch update albums artist task failed: {e}")))?
}

#[tauri::command]
fn dap_cancel_batch(state: State<'_, AppState>) -> AppResult<()> {
    state.dap_batch_cancel.cancel();
    Ok(())
}

#[tauri::command]
async fn dap_scan_full_dedup(
    state: State<'_, AppState>,
    device_id: Option<String>,
    include_similar: Option<bool>,
) -> Result<crate::dap::dedup_cover::DapFullDedupReport, IpcError> {
    let dap = state.dap.clone();
    let include_sim = include_similar.unwrap_or(true);
    tokio::task::spawn_blocking(move || {
        dap.scan_dap_full_dedup(device_id.as_deref(), include_sim)
    })
    .await
    .map_err(|e| AppError::Internal(format!("DAP scan_full_dedup task failed: {e}")))?
}

#[tauri::command]
async fn dap_execute_dedup_cleanup(
    state: State<'_, AppState>,
    request: crate::dap::dedup_cover::DapDedupCleanupRequest,
) -> Result<crate::dap::dedup_cover::DapDedupCleanupResult, IpcError> {
    let dap = state.dap.clone();
    tokio::task::spawn_blocking(move || dap.execute_dap_dedup_cleanup(request))
        .await
        .map_err(|e| AppError::Internal(format!("DAP execute_dedup_cleanup task failed: {e}")))?
}

#[tauri::command]
async fn dap_search_precision_covers(
    state: State<'_, AppState>,
    device_id: String,
    album_id: Option<String>,
    artist: String,
    album: String,
    custom_query: Option<String>,
) -> Result<Vec<OnlineCoverCandidate>, IpcError> {
    state
        .dap
        .search_dap_precision_covers(
            &device_id,
            album_id.as_deref(),
            &artist,
            &album,
            custom_query.as_deref(),
        )
        .await
}

#[tauri::command]
async fn dap_rematch_album_cover(
    state: State<'_, AppState>,
    device_id: String,
    album_id: String,
    write_to_device_folder: Option<bool>,
    embed_to_tracks: Option<bool>,
) -> Result<AlbumCoverUpdateResult, IpcError> {
    state
        .dap
        .rematch_dap_album_cover(
            &device_id,
            &album_id,
            write_to_device_folder.unwrap_or(true),
            embed_to_tracks.unwrap_or(false),
        )
        .await
}

#[tauri::command]
async fn dap_batch_rematch_covers(
    state: State<'_, AppState>,
    request: crate::dap::dedup_cover::DapBatchCoverRematchRequest,
) -> Result<crate::artwork::world_cover::BatchCoverRematchSummary, IpcError> {
    state.dap.batch_rematch_dap_covers(request).await
}

#[tauri::command]
fn dap_cancel_cover_rematch(state: State<'_, AppState>) -> Result<bool, IpcError> {
    Ok(state.dap.cancel_dap_cover_rematch())
}

#[tauri::command]
async fn dap_discover_lan_devices(
    state: State<'_, AppState>,
) -> AppResult<Vec<LanDiscoveredDap>> {
    let dap = state.dap.clone();
    tokio::task::spawn_blocking(move || dap.discover_lan_devices())
        .await
        .map_err(|e| AppError::Internal(format!("DAP discover_lan_devices task failed: {e}")))?
}

#[tauri::command]
async fn dap_pair_lan_device(
    state: State<'_, AppState>,
    req: LanPairRequest,
) -> AppResult<DapLibrarySnapshot> {
    let dap = state.dap.clone();
    tokio::task::spawn_blocking(move || dap.pair_lan_device(req))
        .await
        .map_err(|e| AppError::Internal(format!("DAP pair_lan_device task failed: {e}")))?
}

#[tauri::command]
async fn dap_disconnect_lan_device(
    state: State<'_, AppState>,
    device_id: String,
) -> AppResult<DapLibrarySnapshot> {
    let dap = state.dap.clone();
    tokio::task::spawn_blocking(move || dap.disconnect_lan_device(&device_id))
        .await
        .map_err(|e| AppError::Internal(format!("DAP disconnect_lan_device task failed: {e}")))?
}

#[tauri::command]
async fn dap_sync_playlist_to_player(
    state: State<'_, AppState>,
    playlist_id: String,
    device_id: Option<String>,
) -> AppResult<DapSyncResult> {
    let dap = state.dap.clone();
    tokio::task::spawn_blocking(move || {
        dap.sync_playlist_to_player(&playlist_id, device_id.as_deref())
    })
    .await
    .map_err(|e| AppError::Internal(format!("DAP sync_playlist_to_player task failed: {e}")))?
}

#[tauri::command]
async fn dap_load_lan_album_tracks(
    state: State<'_, AppState>,
    device_id: String,
    album_id: String,
) -> AppResult<Vec<DapTrack>> {
    let dap = state.dap.clone();
    tokio::task::spawn_blocking(move || dap.load_lan_album_tracks(&device_id, &album_id))
        .await
        .map_err(|e| AppError::Internal(format!("DAP load_lan_album_tracks task failed: {e}")))?
}

#[tauri::command]
async fn dap_sync_favorites_with_player(
    state: State<'_, AppState>,
    device_id: Option<String>,
) -> AppResult<LanFavoritesSyncResult> {
    let dap = state.dap.clone();
    tokio::task::spawn_blocking(move || dap.sync_favorites_with_player(device_id.as_deref()))
        .await
        .map_err(|e| {
            AppError::Internal(format!("DAP sync_favorites_with_player task failed: {e}"))
        })?
}

#[tauri::command]
async fn dap_remote_send_transport(
    state: State<'_, AppState>,
    command: LanTransportCommand,
    device_id: Option<String>,
) -> AppResult<LanNowPlayingSnapshot> {
    let dap = state.dap.clone();
    tokio::task::spawn_blocking(move || {
        dap.send_remote_transport(device_id.as_deref(), &command)
    })
    .await
    .map_err(|e| AppError::Internal(format!("DAP remote transport task failed: {e}")))?
}

#[tauri::command]
async fn dap_sync_journal_with_player(
    app: AppHandle,
    state: State<'_, AppState>,
    device_id: Option<String>,
) -> AppResult<JournalSyncResult> {
    let dap = state.dap.clone();
    let res = tokio::task::spawn_blocking(move || {
        dap.sync_journal_with_player(device_id.as_deref())
    })
    .await
    .map_err(|e| AppError::Internal(format!("DAP sync_journal_with_player task failed: {e}")))??;

    let _ = app.emit("library:auto-refreshed", ());
    Ok(res)
}

#[tauri::command]
async fn dap_remote_get_lyrics(
    state: State<'_, AppState>,
    track_id: String,
    device_id: Option<String>,
) -> AppResult<RemoteLyricsResponse> {
    let dap = state.dap.clone();
    tokio::task::spawn_blocking(move || dap.get_remote_lyrics(device_id.as_deref(), &track_id))
        .await
        .map_err(|e| AppError::Internal(format!("DAP remote get_lyrics task failed: {e}")))?
}

#[tauri::command]
async fn dap_remote_get_booklet(
    state: State<'_, AppState>,
    album_id: String,
    device_id: Option<String>,
) -> AppResult<RemoteBookletCatalog> {
    let dap = state.dap.clone();
    tokio::task::spawn_blocking(move || dap.get_remote_booklet(device_id.as_deref(), &album_id))
        .await
        .map_err(|e| AppError::Internal(format!("DAP remote get_booklet task failed: {e}")))?
}

// ============================================================================
// PC LAN Media Server Commands
// ============================================================================

#[tauri::command]
async fn pc_lan_get_status(state: State<'_, AppState>) -> AppResult<PcLanServerStatus> {
    Ok(state.pc_lan_server.status().await)
}

#[tauri::command]
async fn pc_lan_set_enabled(
    state: State<'_, AppState>,
    enabled: bool,
) -> AppResult<PcLanServerStatus> {
    let mut settings = state.db.get_settings()?;
    settings.pc_lan_share_enabled = enabled;
    state.db.save_settings(&settings)?;
    match state.pc_lan_server.set_enabled(enabled).await {
        Ok(status) => Ok(status),
        Err(err) => {
            if enabled {
                let mut rollback = state.db.get_settings().unwrap_or(settings);
                rollback.pc_lan_share_enabled = false;
                let _ = state.db.save_settings(&rollback);
            }
            Err(err)
        }
    }
}

#[tauri::command]
async fn pc_lan_regenerate_pin(state: State<'_, AppState>) -> AppResult<PcLanServerStatus> {
    state.pc_lan_server.regenerate_pin().await
}

// ============================================================================
// Seamless LAN Playback Handoff Bridge & Commands
// ============================================================================

fn local_track_to_handoff_descriptor(db: &Database, track: &LocalTrack) -> HandoffTrackDescriptor {
    let album_opt = db.get_local_album(&track.album_id).ok().flatten();
    let album_title = album_opt
        .as_ref()
        .map(|a| a.title.clone())
        .unwrap_or_default();

    let is_remote_http = track.file_path.starts_with("http://")
        || track.file_path.starts_with("https://");

    let relative_path = if is_remote_http {
        String::new()
    } else {
        let file_path = Path::new(&track.file_path);
        let folder_name = album_opt
            .as_ref()
            .and_then(|a| Path::new(&a.folder_path).file_name())
            .and_then(|n| n.to_str())
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                file_path
                    .parent()
                    .and_then(|p| p.file_name())
                    .and_then(|n| n.to_str())
                    .filter(|s| !s.trim().is_empty())
            });
        let file_name = if let Some(ref cp) = track.cue_path {
            if crate::audio::sacd_iso::parse_sacd_track_uri(Some(cp)).is_some() {
                format!("{:02} - {}.dsf", track.track_no, track.title.trim())
            } else {
                format!("{:02} - {}.wav", track.track_no, track.title.trim())
            }
        } else {
            file_path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("")
                .to_string()
        };
        match (folder_name, file_name.is_empty()) {
            (Some(dir), false) => format!("{dir}/{file_name}"),
            (None, false) => file_name,
            _ => String::new(),
        }
    };

    let is_local_sqlite_track = !is_remote_http
        && !track.id.trim().is_empty()
        && !track.id.starts_with("dap::")
        && !track.id.starts_with("optical::")
        && !track.id.starts_with("ext::");

    let stream_url = if is_remote_http {
        track.file_path.clone()
    } else if is_local_sqlite_track {
        format!("/api/stream?trackId={}", urlencoding::encode(&track.id))
    } else {
        String::new()
    };

    HandoffTrackDescriptor {
        id: track.id.clone(),
        title: track.title.clone(),
        artist: track.artist.clone(),
        album: album_title,
        track_no: track.track_no,
        disc_no: track.disc_no.max(1),
        relative_path,
        format: track.format.clone(),
        sample_rate: track.sample_rate,
        bit_depth: track.bit_depth,
        channels: track.channels.max(1),
        bitrate_kbps: track.bitrate_kbps,
        duration_secs: track.duration_secs,
        stream_url,
    }
}

fn apply_handoff_to_desktop(
    db: &Database,
    audio: &AudioService,
    app_handle: &AppHandle,
    req: LanHandoffRequest,
    fallback_peer_ip: Option<&str>,
    direction: &str,
) -> AppResult<LanHandoffResult> {
    let target_pos = if req.position_secs.is_finite() && req.position_secs > 0.0 {
        req.position_secs
    } else {
        0.0
    };
    let auto_play = req.auto_play;
    let requested_loop = req.loop_mode.trim().to_ascii_lowercase();
    let device_name = req
        .source_device_name
        .clone()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "便携播放器".to_string());

    let (resolved_tracks, start_index, matched_local) =
        crate::dap::resolve_handoff_queue_tracks(db, &req, fallback_peer_ip)?;
    let queue_count = resolved_tracks.len();
    let track_title = resolved_tracks
        .get(start_index)
        .map(|t| t.title.clone())
        .unwrap_or_default();

    if matches!(requested_loop.as_str(), "list" | "one" | "shuffle") {
        let _ = audio.set_loop_mode(&requested_loop);
    }

    audio.play_direct_tracks(resolved_tracks, start_index)?;
    if target_pos > 0.0 {
        let _ = audio.seek(target_pos);
    }
    if !auto_play {
        let _ = audio.pause_if_playing();
    }

    let final_state = audio.get_state();
    let _ = app_handle.emit("player:state", &final_state);

    Ok(LanHandoffResult {
        ok: true,
        direction: direction.to_string(),
        track_title,
        position_secs: target_pos,
        matched_local,
        queue_count,
        device_name,
    })
}

struct DesktopPcLanBridge {
    db: Database,
    library: LibraryService,
    audio: Arc<AudioService>,
    app_handle: AppHandle,
    device_name: String,
}

impl crate::dap::pc_lan_server::PcLanBridge for DesktopPcLanBridge {
    fn now_playing_snapshot(&self) -> LanNowPlayingSnapshot {
        let pb = self.audio.get_state();
        let (live_pos, live_playing) = self.audio.current_live_position_and_playing();
        let current_track = pb
            .current_track
            .as_ref()
            .map(|t| local_track_to_handoff_descriptor(&self.db, t));
        let queue = pb
            .queue
            .iter()
            .map(|t| local_track_to_handoff_descriptor(&self.db, t))
            .collect();
        let duration_secs = if pb.duration_secs.is_finite() && pb.duration_secs > 0.0 {
            pb.duration_secs
        } else {
            pb.current_track
                .as_ref()
                .map(|t| t.duration_secs)
                .filter(|d| d.is_finite() && *d > 0.0)
                .unwrap_or(0.0)
        };
        let output_device = if !pb.active_device_name.trim().is_empty() {
            pb.active_device_name.clone()
        } else {
            pb.signal_path.output_device_name.clone()
        };
        let sig_label = pb.signal_path.summary_label.trim();
        let codec_badge = pb.codec_info.trim();
        let signal_summary = match (sig_label.is_empty(), codec_badge.is_empty()) {
            (false, false) => format!("{sig_label} · {codec_badge}"),
            (false, true) => sig_label.to_string(),
            (true, false) => codec_badge.to_string(),
            (true, true) => String::new(),
        };
        let cover_url = pb.current_track.as_ref().and_then(|t| {
            let is_local_album = !t.album_id.trim().is_empty()
                && !t.album_id.starts_with("dap::")
                && !t.album_id.starts_with("optical::")
                && !t.album_id.starts_with("ext::");
            if is_local_album {
                Some(format!(
                    "/api/cover?albumId={}",
                    urlencoding::encode(&t.album_id)
                ))
            } else {
                t.cover_path
                    .as_deref()
                    .map(str::trim)
                    .filter(|u| u.starts_with("http://") || u.starts_with("https://"))
                    .map(ToString::to_string)
            }
        });
        let volume_locked_bit_perfect = pb.wasapi_exclusive || pb.bit_perfect_mode;
        let volume_scalar = Some(if pb.bit_perfect_mode {
            1.0
        } else {
            f64::from(pb.volume.min(100)) / 100.0
        });

        LanNowPlayingSnapshot {
            ok: true,
            is_playing: live_playing,
            position_secs: live_pos,
            loop_mode: pb.loop_mode,
            device_name: self.device_name.clone(),
            current_track,
            queue,
            queue_index: pb.queue_index,
            duration_secs,
            output_device,
            bit_perfect: pb.signal_path.bit_perfect_active,
            signal_summary,
            cover_url,
            volume_scalar,
            volume_locked_bit_perfect,
        }
    }

    fn apply_incoming_handoff(
        &self,
        req: LanHandoffRequest,
        peer_ip: &str,
    ) -> AppResult<LanHandoffResult> {
        apply_handoff_to_desktop(
            &self.db,
            self.audio.as_ref(),
            &self.app_handle,
            req,
            Some(peer_ip),
            "receiveFromPlayer",
        )
    }

    fn pause_playback(&self) -> AppResult<()> {
        let state = self.audio.pause_if_playing()?;
        let _ = self.app_handle.emit("player:state", &state);
        Ok(())
    }

    fn execute_transport(&self, cmd: LanTransportCommand) -> AppResult<LanNowPlayingSnapshot> {
        let action = cmd.action.trim();
        match action {
            "play" => {
                let _ = self.audio.resume_if_paused()?;
            }
            "pause" => {
                let _ = self.audio.pause_if_playing()?;
            }
            "toggle" => {
                let _ = self.audio.toggle_play()?;
            }
            "prev" => {
                let _ = self.audio.prev_track()?;
            }
            "next" => {
                let _ = self.audio.next_track()?;
            }
            "seek" => {
                let pos = cmd.position_secs.ok_or_else(|| {
                    AppError::InvalidInput("seek 指令缺少 positionSecs 参数".to_string())
                })?;
                let _ = self.audio.seek(pos)?;
            }
            "playQueueIndex" | "play_queue_index" => {
                let idx = cmd.index.ok_or_else(|| {
                    AppError::InvalidInput("playQueueIndex 指令缺少 index 参数".to_string())
                })?;
                let _ = self.audio.play_queue_index(idx)?;
            }
            "setLoopMode" | "set_loop_mode" => {
                let raw = cmd
                    .loop_mode
                    .as_deref()
                    .unwrap_or("list")
                    .trim()
                    .to_ascii_lowercase();
                let mapped = match raw.as_str() {
                    "one" | "track" | "single" => "one",
                    "shuffle" => "shuffle",
                    "list" | "all" | "off" | "none" | "" => "list",
                    other => other,
                };
                let _ = self.audio.set_loop_mode(mapped)?;
            }
            "playAlbum" | "play_album" => {
                let album_id = cmd
                    .album_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        AppError::InvalidInput("playAlbum 指令缺少 albumId 参数".to_string())
                    })?;
                let tracks = self.db.get_album_tracks(album_id)?;
                if tracks.is_empty() {
                    return Err(AppError::NotFound(format!(
                        "未找到本地专辑曲目: {album_id}"
                    )));
                }
                let start_idx = cmd
                    .start_index
                    .unwrap_or(0)
                    .min(tracks.len().saturating_sub(1));
                let _ = self.audio.play_direct_tracks(tracks, start_idx)?;
            }
            other => {
                return Err(AppError::InvalidInput(format!(
                    "不支持的无线遥控指令: {other}"
                )));
            }
        }
        let pb = self.audio.get_state();
        let _ = self.app_handle.emit("player:state", &pb);
        Ok(self.now_playing_snapshot())
    }

    fn notify_library_changed(&self) {
        let _ = self.app_handle.emit("library:auto-refreshed", ());
    }

    fn scan_imported_album_dir(&self, album_dir: &Path) -> AppResult<()> {
        let _ = self.library.scan_album_folder(album_dir)?;
        self.notify_library_changed();
        Ok(())
    }
}

#[tauri::command]
async fn handoff_get_player_now_playing(
    state: State<'_, AppState>,
    device_id: Option<String>,
) -> AppResult<LanNowPlayingSnapshot> {
    let dap = state.dap.clone();
    tokio::task::spawn_blocking(move || dap.get_player_now_playing(device_id.as_deref()))
        .await
        .map_err(|e| AppError::Internal(format!("Get player now playing task failed: {e}")))?
}

#[tauri::command]
async fn handoff_push_to_player(
    app: AppHandle,
    state: State<'_, AppState>,
    device_id: Option<String>,
) -> AppResult<LanHandoffResult> {
    let pb = state.audio.get_state();
    let (live_pos, _) = state.audio.current_live_position_and_playing();
    let current_track = pb.current_track.clone().ok_or_else(|| {
        AppError::InvalidInput("当前桌面端没有正在播放的曲目，无法推送至播放器".to_string())
    })?;

    let has_local_tracks = (!current_track.file_path.starts_with("http://")
        && !current_track.file_path.starts_with("https://"))
        || pb.queue.iter().any(|t| {
            !t.file_path.starts_with("http://") && !t.file_path.starts_with("https://")
        });

    let mut lan_status = state.pc_lan_server.status().await;
    if has_local_tracks && !lan_status.running {
        if let Ok(started) = state.pc_lan_server.start().await {
            lan_status = started;
        }
    }

    let (source_base_url, source_pin) = if lan_status.running {
        let base = lan_status
            .local_ip
            .as_deref()
            .map(str::trim)
            .filter(|ip| !ip.is_empty())
            .map(|ip| format!("http://{ip}:{}", lan_status.http_port));
        (base, Some(lan_status.pin.clone()))
    } else {
        (None, None)
    };

    let current_desc = local_track_to_handoff_descriptor(&state.db, &current_track);
    let queue_descs: Vec<HandoffTrackDescriptor> = if pb.queue.is_empty() {
        vec![current_desc.clone()]
    } else {
        pb.queue
            .iter()
            .map(|t| local_track_to_handoff_descriptor(&state.db, t))
            .collect()
    };
    let queue_count = queue_descs.len();

    let req = LanHandoffRequest {
        position_secs: live_pos,
        auto_play: true,
        loop_mode: pb.loop_mode.clone(),
        source_base_url,
        source_pin,
        source_device_name: Some(lan_status.device_name.clone()),
        current_track: Some(current_desc),
        queue: queue_descs,
    };

    let dap = state.dap.clone();
    let device_name = tokio::task::spawn_blocking(move || {
        dap.push_handoff_to_player(device_id.as_deref(), &req)
    })
    .await
    .map_err(|e| AppError::Internal(format!("Push handoff to player task failed: {e}")))??;

    // Automatically pause Desktop playback so speakers and headphones never overlap.
    let paused_state = state
        .audio
        .pause_if_playing()
        .unwrap_or_else(|_| state.audio.get_state());
    let _ = app.emit("player:state", &paused_state);

    Ok(LanHandoffResult {
        ok: true,
        direction: "pushToPlayer".to_string(),
        track_title: current_track.title,
        position_secs: live_pos,
        matched_local: false,
        queue_count,
        device_name,
    })
}

#[tauri::command]
async fn handoff_pull_from_player(
    app: AppHandle,
    state: State<'_, AppState>,
    device_id: Option<String>,
) -> AppResult<LanHandoffResult> {
    let dap = state.dap.clone();
    let db = state.db.clone();
    let audio = Arc::clone(&state.audio);
    let app_emit = app.clone();

    tokio::task::spawn_blocking(move || {
        let (ip, port, pin, device_name) =
            dap.active_lan_connection_info(device_id.as_deref())?;
        let snapshot = dap.get_player_now_playing(device_id.as_deref())?;
        if snapshot.current_track.is_none() && snapshot.queue.is_empty() {
            return Err(AppError::InvalidInput(
                "播放器当前没有正在播放的曲目".to_string(),
            ));
        }

        let effective_device_name = if !snapshot.device_name.trim().is_empty() {
            snapshot.device_name.clone()
        } else {
            device_name
        };

        let req = LanHandoffRequest {
            position_secs: snapshot.position_secs,
            auto_play: true,
            loop_mode: snapshot.loop_mode,
            source_base_url: Some(format!("http://{ip}:{port}")),
            source_pin: Some(pin),
            source_device_name: Some(effective_device_name),
            current_track: snapshot.current_track,
            queue: snapshot.queue,
        };

        let result = apply_handoff_to_desktop(
            &db,
            audio.as_ref(),
            &app_emit,
            req,
            Some(&ip),
            "pullFromPlayer",
        )?;

        dap.pause_lan_player_best_effort(device_id.as_deref());
        Ok(result)
    })
    .await
    .map_err(|e| AppError::Internal(format!("Pull handoff from player task failed: {e}")))?
}

// ============================================================================
// Settings, Backup & System Commands
// ============================================================================

#[tauri::command]
fn settings_get(state: State<'_, AppState>) -> AppResult<AppSettings> {
    state.db.get_settings()
}

#[tauri::command]
fn settings_save(state: State<'_, AppState>, mut settings: AppSettings) -> AppResult<AppSettings> {
    settings.ram_preload_max_mb =
        crate::audio::ram_buffer::normalize_ram_preload_max_mb(settings.ram_preload_max_mb);
    state.db.save_settings(&settings)?;
    state
        .pipeline
        .set_max_concurrency(settings.max_concurrent_downloads);
    state.media_keys.set_enabled(settings.media_keys_enabled);
    let _ = state.audio.apply_audio_settings(&settings);
    Ok(settings)
}

#[tauri::command]
async fn backup_export_bundle(state: State<'_, AppState>, dest_path: String) -> AppResult<u64> {
    let db = state.db.clone();
    let site_rules_json = state.site.export_rules_json().ok();
    tokio::task::spawn_blocking(move || {
        crate::backup::export_backup_to_path(&db, site_rules_json, Path::new(dest_path.trim()))
    })
    .await
    .map_err(|e| AppError::Internal(format!("Backup export task failed: {e}")))?
}

#[tauri::command]
async fn backup_import_bundle(
    state: State<'_, AppState>,
    src_path: String,
) -> AppResult<BackupRestoreSummary> {
    let db = state.db.clone();
    let (summary, site_rules_json) = tokio::task::spawn_blocking(move || {
        crate::backup::import_backup_from_path(&db, Path::new(src_path.trim()))
    })
    .await
    .map_err(|e| AppError::Internal(format!("Backup import task failed: {e}")))??;

    if let Some(rules_json) = site_rules_json {
        if let Err(err) = state.site.import_rules_json(&rules_json) {
            tracing::warn!("Failed applying site_rules.json from backup bundle: {err}");
        }
    }

    if let Ok(restored) = state.db.get_settings() {
        state
            .pipeline
            .set_max_concurrency(restored.max_concurrent_downloads);
        state.media_keys.set_enabled(restored.media_keys_enabled);
        let _ = state.audio.set_dsd_output_mode(&restored.dsd_output_mode);
        let _ = state.audio.apply_audio_settings(&restored);
    }

    Ok(summary)
}

#[tauri::command]
async fn journal_export_snapshot(
    state: State<'_, AppState>,
    dest_path: String,
) -> AppResult<JournalExportResult> {
    let db = state.db.clone();
    tokio::task::spawn_blocking(move || {
        crate::journal_sync::export_journal_snapshot_to_path(&db, Path::new(dest_path.trim()))
    })
    .await
    .map_err(|e| AppError::Internal(format!("Journal snapshot export task failed: {e}")))?
}

#[tauri::command]
async fn journal_import_snapshot(
    app: AppHandle,
    state: State<'_, AppState>,
    src_path: String,
) -> AppResult<JournalMergeSummary> {
    let db = state.db.clone();
    let summary = tokio::task::spawn_blocking(move || {
        crate::journal_sync::import_journal_snapshot_from_path(&db, Path::new(src_path.trim()))
    })
    .await
    .map_err(|e| AppError::Internal(format!("Journal snapshot import task failed: {e}")))??;

    let _ = app.emit("library:auto-refreshed", ());
    Ok(summary)
}

#[tauri::command]
fn system_set_media_keys(state: State<'_, AppState>, enabled: bool) -> AppResult<bool> {
    let mut settings = state.db.get_settings()?;
    settings.media_keys_enabled = enabled;
    state.db.save_settings(&settings)?;
    state.media_keys.set_enabled(enabled);
    Ok(enabled)
}

#[tauri::command]
fn system_open_folder(state: State<'_, AppState>, path: String) -> AppResult<()> {
    let default_dir = state
        .db
        .get_settings()
        .map(|s| PathBuf::from(s.default_download_dir))
        .unwrap_or_else(|_| PathBuf::from(crate::models::AppSettings::default().default_download_dir));

    let trimmed = path.trim();
    let initial = if trimmed.is_empty() {
        default_dir.clone()
    } else {
        PathBuf::from(trimmed)
    };

    // If a file path was passed, open its parent folder.
    let candidate = if initial.is_file() {
        initial
            .parent()
            .map(PathBuf::from)
            .unwrap_or_else(|| default_dir.clone())
    } else {
        initial
    };

    let target = if candidate.is_dir() {
        candidate
    } else {
        // Walk upwards to find the nearest existing ancestor directory so queued/in-progress tasks
        // whose album subfolder hasn't been created yet always open cleanly in Explorer.
        let mut found: Option<PathBuf> = None;
        let mut cursor = candidate.parent();
        while let Some(dir) = cursor {
            if dir.as_os_str().is_empty() {
                break;
            }
            if dir.is_dir() {
                found = Some(dir.to_path_buf());
                break;
            }
            cursor = dir.parent();
        }

        // If the requested path sits under the default download dir (which might not exist yet)
        // or no existing ancestor was found, ensure the default download directory exists and open it.
        if let Some(existing) = found {
            if !default_dir.exists() && candidate.starts_with(&default_dir) {
                let _ = std::fs::create_dir_all(&default_dir);
                if default_dir.is_dir() {
                    default_dir
                } else {
                    existing
                }
            } else {
                existing
            }
        } else {
            std::fs::create_dir_all(&default_dir).map_err(|e| {
                AppError::Io(format!(
                    "无法创建默认下载目录 {}: {e}",
                    default_dir.display()
                ))
            })?;
            default_dir
        }
    };

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        std::process::Command::new("explorer.exe")
            .arg(&target)
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()?;
    }
    #[cfg(not(windows))]
    {
        let _ = target;
    }
    Ok(())
}

#[tauri::command]
fn system_open_file(path: String) -> AppResult<()> {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return Err(AppError::InvalidInput("文件路径不能为空".to_string()));
    }
    let target = PathBuf::from(trimmed);
    if !target.exists() {
        return Err(AppError::NotFound(format!(
            "文件不存在: {}",
            target.display()
        )));
    }
    if !target.is_file() {
        return Err(AppError::InvalidInput(format!(
            "目标路径不是文件: {}",
            target.display()
        )));
    }
    tauri_plugin_opener::open_path(&target, None::<&str>)
        .map_err(|e| AppError::Io(format!("无法使用系统默认程序打开文件: {e}")))
}

#[tauri::command]
async fn updater_check(state: State<'_, AppState>) -> AppResult<AppUpdateCheckResult> {
    state.updater.check_update().await
}

#[tauri::command]
async fn updater_check_and_install(
    app: AppHandle,
    state: State<'_, AppState>,
) -> AppResult<AppUpdateCheckResult> {
    state.updater.check_and_install_update(&app).await
}

// ============================================================================
// Resource Resolution & App Bootstrap
// ============================================================================

fn resolve_resource_dir(app: &tauri::App) -> PathBuf {
    let mut candidates: Vec<PathBuf> = Vec::new();

    if let Ok(res_dir) = app.path().resource_dir() {
        candidates.push(res_dir.join("resources"));
        candidates.push(res_dir);
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(exe_dir) = exe.parent() {
            candidates.push(exe_dir.join("resources"));
            candidates.push(exe_dir.to_path_buf());
        }
    }
    if let Ok(rt_dir) = std::env::var("HIRESDESK_RUNTIME_DIR") {
        let rt = PathBuf::from(rt_dir);
        candidates.push(rt.join("resources"));
        candidates.push(rt);
    }
    candidates.push(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("resources"));

    for dir in &candidates {
        if dir.join("7z.exe").is_file() || dir.join("site_rules.json").is_file() {
            return dir.clone();
        }
    }

    candidates
        .into_iter()
        .next()
        .unwrap_or_else(|| PathBuf::from("resources"))
}

fn spawn_new_release_poller(app_handle: AppHandle, db: Database, site: Arc<SiteService>) {
    tauri::async_runtime::spawn(async move {
        // Initial delay so startup stays snappy
        tokio::time::sleep(Duration::from_secs(25)).await;
        loop {
            let interval_mins = db
                .get_settings()
                .map(|s| s.sync_interval_minutes)
                .unwrap_or(30);

            if interval_mins > 0 {
                match site.check_new_releases().await {
                    Ok(Some(notice)) => {
                        let _ = app_handle.emit("site:new-releases", &notice);
                    }
                    Ok(None) => {}
                    Err(AppError::SiteAuthRequired) => {
                        // Silently skip polling until user signs in
                    }
                    Err(err) => {
                        tracing::debug!("background /latest/ poll skipped: {err}");
                    }
                }
                let sleep_mins = interval_mins.max(5) as u64;
                tokio::time::sleep(Duration::from_secs(sleep_mins * 60)).await;
            } else {
                tokio::time::sleep(Duration::from_secs(300)).await;
            }
        }
    });
}

fn hash_external_key(raw: &str) -> String {
    let mut hasher = Md5::new();
    hasher.update(raw.as_bytes());
    hex::encode(hasher.finalize())
}

fn play_external_paths(db: &Database, audio: &AudioService, paths: &[PathBuf]) -> AppResult<usize> {
    if paths.is_empty() {
        return Ok(0);
    }

    let indexed_tracks = db.list_all_local_tracks(None, None).unwrap_or_default();
    let mut by_file_path: HashMap<String, LocalTrack> = HashMap::new();
    let mut by_cue_path: HashMap<String, Vec<LocalTrack>> = HashMap::new();
    let mut by_iso_path: HashMap<String, Vec<LocalTrack>> = HashMap::new();

    for track in indexed_tracks {
        if let Some(ref cp) = track.cue_path {
            if crate::audio::sacd_iso::parse_sacd_track_uri(Some(cp)).is_some() {
                let iso_key = normalize_m3u_match_path(&track.file_path);
                if !iso_key.is_empty() {
                    by_iso_path.entry(iso_key).or_default().push(track);
                }
            } else {
                let cue_key = normalize_m3u_match_path(cp);
                if !cue_key.is_empty() {
                    by_cue_path.entry(cue_key).or_default().push(track);
                }
            }
        } else {
            let file_key = normalize_m3u_match_path(&track.file_path);
            if !file_key.is_empty() {
                by_file_path.entry(file_key).or_insert(track);
            }
        }
    }

    let mut queue: Vec<LocalTrack> = Vec::new();
    let mut seen_ids: HashSet<String> = HashSet::new();

    for path in paths {
        if !path.is_file() {
            continue;
        }
        let path_str = path.to_string_lossy().into_owned();
        let norm_key = normalize_m3u_match_path(&path_str);
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase())
            .unwrap_or_default();

        if ext == "cue" {
            if let Some(mut matched) = by_cue_path.get(&norm_key).cloned() {
                matched.sort_by_key(|t| (t.disc_no, t.track_no));
                for tr in matched {
                    if seen_ids.insert(tr.id.clone()) {
                        queue.push(tr);
                    }
                }
                continue;
            }
            if let Ok(sheet) =
                crate::audio::cue::parse_cue_file_with_duration_resolver(path, |audio_file| {
                    let meta = crate::audio::scanner::probe_audio_file(audio_file, false);
                    (meta.duration_secs > 0.0).then_some(meta.duration_secs)
                })
            {
                let mut probe_cache: HashMap<PathBuf, crate::audio::AudioFileMeta> = HashMap::new();
                let cue_hash = hash_external_key(&norm_key);
                let album_id = format!("ext::cue::{cue_hash}");
                for ct in sheet.tracks {
                    if !ct.audio_file.is_file() {
                        continue;
                    }
                    let meta = probe_cache
                        .entry(ct.audio_file.clone())
                        .or_insert_with(|| {
                            crate::audio::scanner::probe_audio_file(&ct.audio_file, false)
                        });
                    let track_id = format!("ext::cue::{cue_hash}::{}", ct.track_no);
                    if !seen_ids.insert(track_id.clone()) {
                        continue;
                    }
                    let artist = ct
                        .performer
                        .or_else(|| sheet.album_performer.clone())
                        .unwrap_or_default();
                    queue.push(LocalTrack {
                        id: track_id,
                        album_id: album_id.clone(),
                        disc_no: ct.disc_no.max(1),
                        track_no: ct.track_no,
                        title: ct.title,
                        artist,
                        file_path: ct.audio_file.to_string_lossy().into_owned(),
                        cue_path: Some(path_str.clone()),
                        start_secs: ct.start_secs,
                        end_secs: ct.end_secs,
                        duration_secs: ct.duration_secs,
                        format: meta.format.clone(),
                        sample_rate: meta.sample_rate,
                        bit_depth: meta.bit_depth,
                        channels: meta.channels,
                        bitrate_kbps: meta.bitrate_kbps,
                        is_favorite: false,
                        cover_path: None,
                        ..Default::default()
                    });
                }
            }
        } else if ext == "iso" {
            if let Some(mut matched) = by_iso_path.get(&norm_key).cloned() {
                matched.sort_by_key(|t| (t.disc_no, t.track_no));
                for tr in matched {
                    if seen_ids.insert(tr.id.clone()) {
                        queue.push(tr);
                    }
                }
                continue;
            }
            if let Ok(info) = crate::audio::sacd_iso::inspect_sacd_iso(path) {
                let iso_hash = hash_external_key(&norm_key);
                let album_id = format!("ext::sacd::{iso_hash}");
                for st in info.tracks {
                    let track_id = format!("ext::sacd::{iso_hash}::{}", st.track_no);
                    if !seen_ids.insert(track_id.clone()) {
                        continue;
                    }
                    let title = if st.title.trim().is_empty() {
                        format!("Track {:02}", st.track_no)
                    } else {
                        st.title
                    };
                    let artist = if st.artist.trim().is_empty() {
                        info.artist.clone()
                    } else {
                        st.artist
                    };
                    queue.push(LocalTrack {
                        id: track_id,
                        album_id: album_id.clone(),
                        disc_no: 1,
                        track_no: st.track_no,
                        title,
                        artist,
                        file_path: path_str.clone(),
                        cue_path: Some(crate::audio::sacd_iso::format_sacd_track_uri(st.track_no)),
                        start_secs: 0.0,
                        end_secs: None,
                        duration_secs: st.duration_secs,
                        format: "SACD DSD64".to_string(),
                        sample_rate: info.sample_rate,
                        bit_depth: 1,
                        channels: 2,
                        bitrate_kbps: 5_645,
                        is_favorite: false,
                        cover_path: None,
                        ..Default::default()
                    });
                }
            }
        } else if let Some(existing) = by_file_path.get(&norm_key).cloned() {
            if seen_ids.insert(existing.id.clone()) {
                queue.push(existing);
            }
        } else {
            let meta = crate::audio::scanner::probe_audio_file(path, false);
            let file_hash = hash_external_key(&norm_key);
            let track_id = format!("ext::file::{file_hash}");
            if !seen_ids.insert(track_id.clone()) {
                continue;
            }
            let parent_key = path
                .parent()
                .map(|p| normalize_m3u_match_path(&p.to_string_lossy()))
                .unwrap_or_default();
            let album_id = format!("ext::dir::{}", hash_external_key(&parent_key));
            let fallback_title = path
                .file_stem()
                .and_then(|s| s.to_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("Unknown Track")
                .to_string();
            let title = meta
                .title
                .filter(|s| !s.trim().is_empty())
                .unwrap_or(fallback_title);
            queue.push(LocalTrack {
                id: track_id,
                album_id,
                disc_no: meta.disc_no.unwrap_or(1),
                track_no: meta.track_no.unwrap_or(1),
                title,
                artist: meta.artist.unwrap_or_default(),
                file_path: path_str,
                cue_path: None,
                start_secs: 0.0,
                end_secs: None,
                duration_secs: meta.duration_secs,
                format: meta.format,
                sample_rate: meta.sample_rate,
                bit_depth: meta.bit_depth,
                channels: meta.channels,
                bitrate_kbps: meta.bitrate_kbps,
                is_favorite: false,
                cover_path: None,
                ..Default::default()
            });
        }
    }

    if queue.is_empty() {
        return Ok(0);
    }
    let count = queue.len();
    audio.play_direct_tracks(queue, 0)?;
    Ok(count)
}

fn quit_application_cleanly(app: &AppHandle) {
    EXPLICIT_QUIT.store(true, Ordering::Release);
    if let Some(st) = app.try_state::<AppState>() {
        st.pc_lan_server.shutdown_blocking();
        st.audio.save_current_session();
        st.db.checkpoint_wal();
    }
    for (label, other) in app.webview_windows() {
        if label != "main" {
            let _ = other.destroy();
        }
    }
    app.exit(0);
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "hires_desk=info".into()),
        )
        .try_init();

    // Acquire Win32 single-instance mutex BEFORE opening SQLite or libmpv.
    let startup_cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let startup_audio_paths =
        single_instance::parse_cli_audio_args(std::env::args_os().skip(1), &startup_cwd);
    let mut single_instance_guard = match single_instance::acquire_or_forward(&startup_audio_paths)
    {
        single_instance::SingleInstanceOutcome::Primary(guard) => guard,
        single_instance::SingleInstanceOutcome::ForwardedToExisting => {
            tracing::info!("Forwarded CLI activation to existing HiResDesk instance; exiting.");
            return;
        }
    };

    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_shell::init())
        .on_window_event(|window, event| {
            if window.label() == "main" {
                match event {
                    tauri::WindowEvent::CloseRequested { api, .. } => {
                        let app = window.app_handle().clone();
                        let explicit_quit = EXPLICIT_QUIT.load(Ordering::Acquire);
                        let close_to_bg = app
                            .try_state::<AppState>()
                            .and_then(|st| st.db.get_settings().ok())
                            .map(|s| s.close_to_background)
                            .unwrap_or(false);

                        if !explicit_quit && close_to_bg {
                            if let Some(st) = app.try_state::<AppState>() {
                                st.audio.save_current_session();
                            }
                            let _ = window.hide();
                            api.prevent_close();
                            return;
                        }

                        if let Some(st) = app.try_state::<AppState>() {
                            st.audio.save_current_session();
                            st.db.checkpoint_wal();
                        }

                        // Destroy hidden/auxiliary WebView2 windows (e.g. `baidu-share-transfer`)
                        // so closing the main window never leaves a headless zombie process.
                        for (label, other) in app.webview_windows() {
                            if label != "main" {
                                let _ = other.destroy();
                            }
                        }
                    }
                    tauri::WindowEvent::Destroyed => {
                        if let Some(st) = window.app_handle().try_state::<AppState>() {
                            st.pc_lan_server.shutdown_blocking();
                            st.audio.save_current_session();
                            st.db.checkpoint_wal();
                        }
                        window.app_handle().exit(0);
                    }
                    _ => {}
                }
            }
        })
        .setup(move |app| {
            let db = Database::open_default()
                .map_err(|e| Box::new(std::io::Error::other(e.to_string())))?;
            let startup_settings = db.get_settings().unwrap_or_default();
            let resource_dir = resolve_resource_dir(app);
            let rules_path = resource_dir.join("site_rules.json");

            let site = Arc::new(
                SiteService::new(db.clone(), Some(rules_path))
                    .map_err(|e| Box::new(std::io::Error::other(e.to_string())))?,
            );
            let baidu = BaiduService::new(db.clone())
                .map_err(|e| Box::new(std::io::Error::other(e.to_string())))?;
            let library = LibraryService::new(db.clone());
            let audio = Arc::new(AudioService::new(db.clone()));
            let pipeline = PipelineManager::new(db.clone(), baidu.clone());
            let dap = DapService::new(db.clone(), library.clone(), Arc::clone(&audio));
            let pc_lan_server =
                Arc::new(crate::dap::pc_lan_server::PcLanServer::new(db.clone()));
            let artwork_svc = ArtworkService::new(db.clone())
                .map_err(|e| Box::new(std::io::Error::other(e.to_string())))?;
            let artwork = Arc::new(artwork_svc.clone());
            let optical = OpticalService::new(db.clone(), artwork_svc)
                .map_err(|e| Box::new(std::io::Error::other(e.to_string())))?;
            let updater = Arc::new(
                UpdaterService::new(db.clone())
                    .map_err(|e| Box::new(std::io::Error::other(e.to_string())))?,
            );
            let ab_compare = Arc::new(AbCompareManager::new());
            let sacd_export_ctl = SacdExportControl::new();
            let cue_split_ctl = CueSplitControl::new();
            let repackage_control = crate::audio::repackager::RepackageControl::new();
            let integrity_control = crate::audio::integrity_verifier::IntegrityControl::new();
            let level_analyzer = Arc::new(crate::audio::level_meter::StereoLevelAnalyzer::new());
            let watcher_ctl = WatcherPauseController::new();
            let batch_purity_ctl = BatchPurityControl::new();
            let dap_batch_cancel = DapBatchCancelToken::new();
            let dedup_scan_cancel = DedupScanCancelToken::new();
            let taskbar_thumb = Arc::new(TaskbarThumbController::new());
            let mini_window_restore = Arc::new(Mutex::new(None));

            let handle = app.handle().clone();
            let desktop_device_name = std::env::var("COMPUTERNAME")
                .ok()
                .or_else(|| std::env::var("HOSTNAME").ok())
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "HiResDesk PC".to_string());
            pc_lan_server.set_bridge(Arc::new(DesktopPcLanBridge {
                db: db.clone(),
                library: library.clone(),
                audio: Arc::clone(&audio),
                app_handle: handle.clone(),
                device_name: desktop_device_name,
            }));
            if startup_settings.pc_lan_share_enabled {
                let srv_for_startup = Arc::clone(&pc_lan_server);
                tauri::async_runtime::spawn(async move {
                    if let Err(err) = srv_for_startup.start().await {
                        tracing::warn!("PC LAN media server auto-start skipped: {err}");
                    }
                });
            }
            audio.attach_app_handle(handle.clone());
            library.attach_app_handle(handle.clone());
            pipeline.set_app_handle(handle.clone());
            pipeline.set_resource_dir(resource_dir);
            pipeline.set_artwork_service(Arc::clone(&artwork));
            dap.attach_app_handle(handle.clone());
            dap.set_artwork_service(Arc::clone(&artwork));
            artwork.attach_app_handle(handle.clone());
            optical.attach_app_handle(handle.clone());
            optical.attach_watcher_controller(watcher_ctl.clone());
            optical.start_background_watcher();

            if let Err(err) = audio.restore_saved_session() {
                tracing::warn!("Failed to restore saved playback session: {err}");
            }

            let audio_for_taskbar = Arc::clone(&audio);
            taskbar_thumb.attach(&handle, move |act| {
                let res = match act {
                    TaskbarMediaAction::Prev => audio_for_taskbar.prev_track().map(|_| ()),
                    TaskbarMediaAction::PlayPause => audio_for_taskbar.toggle_play().map(|_| ()),
                    TaskbarMediaAction::Next => audio_for_taskbar.next_track().map(|_| ()),
                };
                if let Err(err) = res {
                    tracing::debug!("Taskbar thumbnail action {:?} skipped: {err}", act);
                }
            });
            audio.attach_taskbar_thumb(Arc::clone(&taskbar_thumb));

            let media_debouncer = Arc::new(MediaActionDebouncer::new());

            let audio_for_media_keys = Arc::clone(&audio);
            let media_keys = MediaKeyService::start_with_debouncer(
                startup_settings.media_keys_enabled,
                Arc::clone(&media_debouncer),
                move |action| {
                    let res = match action {
                        MediaKeyAction::PlayPause => audio_for_media_keys.toggle_play().map(|_| ()),
                        MediaKeyAction::Next => audio_for_media_keys.next_track().map(|_| ()),
                        MediaKeyAction::Prev => audio_for_media_keys.prev_track().map(|_| ()),
                        MediaKeyAction::Stop => audio_for_media_keys.stop().map(|_| ()),
                    };
                    if let Err(err) = res {
                        tracing::debug!("Media key {:?} action skipped: {err}", action);
                    }
                },
            );

            let audio_for_smtc = Arc::clone(&audio);
            let smtc = SmtcController::start(Arc::clone(&media_debouncer), move |action| {
                let res = match action {
                    SmtcAction::Play => audio_for_smtc.resume_if_paused().map(|_| ()),
                    SmtcAction::Pause => audio_for_smtc.pause_if_playing().map(|_| ()),
                    SmtcAction::Next => audio_for_smtc.next_track().map(|_| ()),
                    SmtcAction::Prev => audio_for_smtc.prev_track().map(|_| ()),
                    SmtcAction::Stop => audio_for_smtc.stop().map(|_| ()),
                };
                if let Err(err) = res {
                    tracing::debug!("SMTC {:?} action skipped: {err}", action);
                }
            });
            audio.attach_smtc(Arc::clone(&smtc));

            let audio_for_tray = Arc::clone(&audio);
            let handle_for_tray = handle.clone();
            let tray = TrayController::attach(&handle, move |action| match action {
                TrayAction::TogglePlay => {
                    if let Err(err) = audio_for_tray.toggle_play() {
                        tracing::debug!("Tray toggle_play skipped: {err}");
                    }
                }
                TrayAction::Prev => {
                    if let Err(err) = audio_for_tray.prev_track() {
                        tracing::debug!("Tray prev_track skipped: {err}");
                    }
                }
                TrayAction::Next => {
                    if let Err(err) = audio_for_tray.next_track() {
                        tracing::debug!("Tray next_track skipped: {err}");
                    }
                }
                TrayAction::ShowWindow => restore_and_focus_main_window(&handle_for_tray),
                TrayAction::Quit => quit_application_cleanly(&handle_for_tray),
            });
            audio.attach_tray(Arc::clone(&tray));

            // Start primary single-instance IPC listener for secondary launch / OS file opens
            let handle_for_ipc = handle.clone();
            let db_for_ipc = db.clone();
            let audio_for_ipc = Arc::clone(&audio);
            if let Err(err) = single_instance_guard.start_ipc_listener(move |paths| {
                restore_and_focus_main_window(&handle_for_ipc);
                if !paths.is_empty() {
                    if let Err(play_err) =
                        play_external_paths(&db_for_ipc, audio_for_ipc.as_ref(), &paths)
                    {
                        tracing::warn!("Failed playing IPC-forwarded audio files: {play_err}");
                    }
                }
            }) {
                tracing::warn!("Single-instance IPC listener unavailable: {err}");
            }

            // Cold-start CLI audio playback (e.g. double-clicking a .flac / .cue / .iso in Explorer)
            if !startup_audio_paths.is_empty() {
                let db_for_cli = db.clone();
                let audio_for_cli = Arc::clone(&audio);
                let handle_for_cli = handle.clone();
                tauri::async_runtime::spawn(async move {
                    tokio::time::sleep(Duration::from_millis(200)).await;
                    let res = tokio::task::spawn_blocking(move || {
                        play_external_paths(&db_for_cli, audio_for_cli.as_ref(), &startup_audio_paths)
                    })
                    .await;
                    match res {
                        Ok(Ok(count)) if count > 0 => {
                            restore_and_focus_main_window(&handle_for_cli);
                        }
                        Ok(Err(err)) => {
                            tracing::warn!("Cold-start CLI audio playback failed: {err}");
                        }
                        _ => {}
                    }
                });
            }

            // Wire post-extraction auto-import into the local Hi-Res music library
            let lib_for_hook = library.clone();
            pipeline.set_import_hook(Arc::new(move |output_dir: PathBuf| {
                let _ = lib_for_hook.scan_album_folder(&output_dir)?;
                Ok(())
            }));

            // Wire post-import auto-sync to connected FiiO M21 / DAP device
            let dap_for_hook = dap.clone();
            pipeline.set_dap_sync_hook(Arc::new(move |task: DownloadTask, output_dir: PathBuf| {
                dap_for_hook.auto_sync_completed_download(&task, &output_dir)
            }));

            dap.spawn_hotplug_watcher();
            crate::audio::watcher::spawn_library_watcher_with_controller(
                library.clone(),
                db.clone(),
                handle.clone(),
                watcher_ctl.clone(),
            );
            spawn_new_release_poller(handle.clone(), db.clone(), Arc::clone(&site));

            // Pre-warm the hidden Baidu transfer WebView2 bridge 1.5s after startup
            // so the very first one-click download has 0ms WebView2 boot latency!
            let baidu_for_warm = baidu.clone();
            let handle_for_warm = handle.clone();
            tauri::async_runtime::spawn(async move {
                tokio::time::sleep(Duration::from_millis(1500)).await;
                baidu_for_warm.prewarm_transfer_bridge(&handle_for_warm);
            });

            // Auto-fetch missing local album covers 4s after startup when enabled in settings
            let db_for_covers = db.clone();
            let artwork_for_startup = Arc::clone(&artwork);
            tauri::async_runtime::spawn(async move {
                tokio::time::sleep(Duration::from_secs(4)).await;
                let enabled = db_for_covers
                    .get_settings()
                    .map(|s| s.auto_fetch_online_covers)
                    .unwrap_or(true);
                if enabled {
                    if let Err(err) = artwork_for_startup.auto_fetch_missing_covers(false).await {
                        tracing::debug!("startup auto_fetch_missing_covers skipped: {err}");
                    }
                }
            });

            // Non-blocking background classical/label/catalog/year metadata backfill for existing albums
            let db_for_classical = db.clone();
            let handle_for_classical = handle.clone();
            tauri::async_runtime::spawn(async move {
                tokio::time::sleep(Duration::from_secs(6)).await;
                match tokio::task::spawn_blocking(move || {
                    crate::audio::scanner::backfill_classical_metadata_from_disk(&db_for_classical)
                })
                .await
                {
                    Ok(Ok(updated)) if updated > 0 => {
                        tracing::info!(
                            "Backfilled classical/label metadata for {updated} albums on startup"
                        );
                        let _ = handle_for_classical.emit("library:auto-refreshed", ());
                    }
                    Ok(Err(err)) => {
                        tracing::debug!("startup classical metadata backfill skipped: {err}");
                    }
                    _ => {}
                }
            });

            // Background cached-cover hygiene (>1h old orphans inside HiResDesk's own AppData cache dirs only)
            let db_for_prune = db.clone();
            tauri::async_runtime::spawn(async move {
                tokio::time::sleep(Duration::from_secs(20)).await;
                let _ = tokio::task::spawn_blocking(move || {
                    let data_dir = Database::default_data_dir();
                    let covers_dir = data_dir.join("covers");
                    let dap_covers_dir = data_dir.join("dap_covers");
                    let optical_covers_dir = data_dir.join("optical_covers");
                    if let Err(err) = db_for_prune.prune_orphan_cached_covers(
                        &covers_dir,
                        &dap_covers_dir,
                        Some(&optical_covers_dir),
                        3_600,
                    ) {
                        tracing::debug!("background orphan cached-cover cleanup skipped: {err}");
                    }
                })
                .await;
            });

            app.manage(AppState {
                db,
                site,
                baidu,
                pipeline,
                library,
                audio,
                dap,
                pc_lan_server,
                optical,
                artwork,
                updater,
                media_keys,
                smtc,
                tray,
                ab_compare,
                sacd_export_ctl,
                cue_split_ctl,
                repackage_control,
                integrity_control,
                level_analyzer,
                watcher_ctl,
                batch_purity_ctl,
                dap_batch_cancel,
                dedup_scan_cancel,
                taskbar_thumb,
                mini_window_restore,
                _single_instance: single_instance_guard,
            });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            // Site (`hr.cnhifi.net`)
            site_auth_status,
            site_login,
            site_open_webview_login,
            site_logout,
            site_fetch_catalog,
            site_fetch_next_page,
            site_fetch_album_detail,
            site_check_new_releases,
            site_export_rules,
            site_import_rules,
            site_reset_rules,
            // Baidu Netdisk & Pipeline
            baidu_get_status,
            baidu_get_config,
            baidu_save_config,
            baidu_start_oauth,
            baidu_complete_oauth_code,
            baidu_open_web_login,
            baidu_one_click_connect,
            baidu_disconnect,
            baidu_list_share_files,
            pipeline_enqueue,
            pipeline_list_tasks,
            pipeline_pause,
            pipeline_resume,
            pipeline_retry,
            pipeline_cancel,
            pipeline_submit_password,
            pipeline_clear_completed,
            pipeline_pause_all,
            pipeline_resume_all,
            pipeline_retry_all_failed,
            pipeline_batch_control,
            pipeline_prioritize_tasks,
            pipeline_batch_set_dap_sync,
            pipeline_batch_submit_password,
            // Local Library
            library_list_albums,
            library_get_album_tracks,
            library_scan_all,
            library_add_folder,
            library_toggle_album_favorite,
            library_toggle_track_favorite,
            library_list_favorite_tracks,
            library_list_playlists,
            library_create_playlist,
            library_delete_playlist,
            library_add_to_playlist,
            library_remove_from_playlist,
            library_get_playlist_tracks,
            library_delete_album,
            library_delete_track,
            library_search_online_covers,
            library_set_album_cover_url,
            library_set_album_cover_file,
            library_extract_embedded_cover,
            library_auto_fetch_missing_covers,
            library_search_precision_covers,
            library_rematch_album_cover,
            library_batch_rematch_covers,
            library_cancel_cover_rematch,
            library_update_album_meta,
            library_cancel_scan,
            library_prune_missing,
            library_list_all_tracks,
            library_get_track_media_assets,
            library_browse_folders,
            library_play_folder,
            library_get_play_history,
            library_fetch_online_lyrics,
            library_set_lyric_offset,
            library_import_local_lrc,
            library_save_cached_lrc_to_dir,
            library_scan_album_booklets,
            library_read_rip_logs,
            library_export_playlist_m3u8,
            library_import_playlist_m3u8,
            library_inspect_track_purity,
            library_list_play_stats,
            library_batch_delete_albums,
            library_batch_delete_tracks,
            library_batch_set_albums_favorite,
            library_batch_set_tracks_favorite,
            library_preview_batch_rename,
            library_execute_batch_rename,
            library_scan_duplicate_editions,
            library_scan_full_dedup,
            library_cancel_dedup_scan,
            library_execute_dedup_cleanup,
            library_run_batch_purity,
            library_cancel_batch_purity,
            library_export_batch_purity_csv,
            library_inspect_roots_health,
            library_batch_add_to_playlist,
            library_batch_remove_from_playlist,
            library_rename_playlist,
            library_reorder_playlist_tracks,
            library_deduplicate_playlist,
            library_batch_delete_playlists,
            library_batch_export_playlists_m3u8,
            library_measure_album_dr,
            library_save_album_dr_report,
            library_preview_repackage,
            library_execute_repackage,
            library_cancel_repackage,
            library_preview_tag_filename,
            library_apply_tag_filename,
            library_backfill_classical_meta,
            library_verify_album_integrity,
            library_cancel_integrity_verify,
            library_set_album_official_dr,
            smart_playlists_list,
            smart_playlist_evaluate,
            smart_playlist_upsert,
            smart_playlist_delete,
            library_compare_editions,
            track_bookmarks_list,
            track_bookmark_upsert,
            track_bookmark_delete,
            // Audio Player (`libmpv`)
            player_get_state,
            player_play_album,
            player_play_track,
            player_play_audition,
            player_play_cloud_track,
            player_toggle_play,
            player_seek,
            player_next,
            player_prev,
            player_set_volume,
            player_set_muted,
            player_set_loop_mode,
            player_list_devices,
            player_set_device,
            player_set_wasapi_exclusive,
            player_set_bit_perfect,
            player_apply_audiophile_settings,
            player_get_waveform,
            player_set_dsd_mode,
            player_play_next,
            player_append_queue,
            player_remove_queue_index,
            player_move_queue_item,
            player_clear_queue,
            player_remove_queue_indices,
            player_promote_queue_indices,
            player_deduplicate_queue,
            player_clear_played_queue,
            player_group_queue_clock_domain,
            player_set_graceful_stop,
            player_set_ram_preload,
            player_probe_dac_capabilities,
            player_set_channel_guard,
            player_set_release_exclusive_on_pause,
            audio_sample_level_phase,
            // Physical Optical Disc Transport & Lossless Ripper v5.0
            optical_get_status,
            optical_select_drive,
            optical_eject_disc,
            optical_load_tray,
            optical_get_playable_tracks,
            optical_update_disc_meta,
            optical_refresh_online_cover,
            optical_set_cover_url,
            optical_set_cover_file,
            optical_start_rip,
            optical_cancel_rip,
            // Reference Transport v3.0
            sacd_inspect_iso,
            sacd_extract_dsf,
            sacd_cancel_extract,
            cue_preview_split,
            cue_execute_split,
            cue_cancel_split,
            ab_compare_get_state,
            ab_compare_set_slot,
            ab_compare_switch,
            ab_compare_set_blind_mode,
            ab_compare_clear,
            ab_compare_start_abx,
            ab_compare_listen_abx,
            ab_compare_submit_abx_guess,
            catalog_enqueue_batch,
            window_set_mini_mode,
            window_start_dragging,
            // Settings, Backup & System
            settings_get,
            settings_save,
            backup_export_bundle,
            backup_import_bundle,
            journal_export_snapshot,
            journal_import_snapshot,
            system_open_folder,
            system_open_file,
            system_set_media_keys,
            updater_check,
            updater_check_and_install,
            // Portable DAP / Player
            dap_list_devices,
            dap_get_snapshot,
            dap_select_device,
            dap_scan_library,
            dap_fix_usb_conflict,
            dap_bind_custom_folder,
            dap_unbind_custom_folder,
            dap_browse_folder,
            dap_create_folder,
            dap_update_track,
            dap_update_album,
            dap_delete_items,
            dap_sync_to_player,
            dap_play_track,
            dap_play_album,
            dap_play_queue,
            dap_set_album_cover,
            dap_get_cache_stats,
            dap_clear_cache,
            dap_import_to_local,
            dap_clean_junk_files,
            dap_trigger_enrich,
            dap_cancel_junk_cleanup,
            dap_compute_diff,
            dap_batch_sync_albums,
            dap_batch_import_items,
            dap_batch_update_albums_artist,
            dap_cancel_batch,
            dap_scan_full_dedup,
            dap_execute_dedup_cleanup,
            dap_search_precision_covers,
            dap_rematch_album_cover,
            dap_batch_rematch_covers,
            dap_cancel_cover_rematch,
            dap_discover_lan_devices,
            dap_pair_lan_device,
            dap_disconnect_lan_device,
            dap_sync_playlist_to_player,
            dap_load_lan_album_tracks,
            dap_sync_favorites_with_player,
            dap_remote_send_transport,
            dap_sync_journal_with_player,
            dap_remote_get_lyrics,
            dap_remote_get_booklet,
            // PC LAN Media Server
            pc_lan_get_status,
            pc_lan_set_enabled,
            pc_lan_regenerate_pin,
            // Seamless LAN Playback Handoff
            handoff_get_player_now_playing,
            handoff_push_to_player,
            handoff_pull_from_player,
        ])
        .build(tauri::generate_context!())
        .map(|app| {
            app.run(|app_handle, event| {
                if let tauri::RunEvent::Exit = event {
                    if let Some(st) = app_handle.try_state::<AppState>() {
                        st.pc_lan_server.shutdown_blocking();
                        st.audio.save_current_session();
                        st.db.checkpoint_wal();
                    }
                }
            });
        })
        .unwrap_or_else(|err| {
            tracing::error!("error while running HiResDesk: {err}");
        });
}

#[cfg(test)]
mod swarm_v2_tests;

#[cfg(test)]
mod swarm_v3_tests;
#[cfg(test)] mod tests_v5;
