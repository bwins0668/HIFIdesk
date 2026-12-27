pub mod oauth;
pub mod transfer;

use std::sync::Arc;
use std::time::Duration;

use reqwest::Client;
use tauri::AppHandle;

use crate::baidu::oauth::{
    BaiduFileEntry, BaiduFileMeta, BaiduOAuthClient, BaiduQuota, BaiduUserInfo, LocatedDownloadUrl,
};
use crate::baidu::transfer::{
    list_share_files_http, open_baidu_login_window_and_wait, open_baidu_one_click_connect,
    prepare_cloud_stream_url_http, prewarm_baidu_transfer_window, resolve_svip_bduss,
    transfer_share_to_app_dir, TransferOutcome,
};
use crate::db::Database;
use crate::error::{AppError, AppResult};
use crate::models::{BaiduAuthStatus, BaiduConfig, BaiduOAuthStartResult, BaiduSharePreview};
use crate::pipeline::downloader::TaskControl;

/// High-level facade for official Baidu Netdisk Open Platform (`xpan`) OAuth,
/// cloud file APIs, pure-Rust HTTP fast share transfer/preview, and WebView2 fallback bridge.
#[derive(Clone)]
pub struct BaiduService {
    oauth: BaiduOAuthClient,
    download_http: Client,
}

impl BaiduService {
    pub fn new(db: Database) -> AppResult<Self> {
        let api_http = Client::builder()
            .connect_timeout(Duration::from_secs(15))
            .timeout(Duration::from_secs(45))
            .tcp_nodelay(true)
            .pool_max_idle_per_host(12)
            .gzip(true)
            .deflate(true)
            .build()
            .map_err(|e| AppError::Network(format!("初始化百度 API HTTP 客户端失败: {e}")))?;

        // High-throughput HTTP/1.1 streaming client tuned for 64-worker SVIP multi-edge-IP downloads:
        // forcing `.http1_only()` + `.no_proxy()` guarantees each concurrent Range worker owns a
        // dedicated direct TCP socket without proxy bottleneck or HTTP/2 flow-control contention.
        let download_http = Client::builder()
            .http1_only()
            .no_proxy()
            .connect_timeout(Duration::from_secs(20))
            .read_timeout(Duration::from_secs(60))
            .tcp_nodelay(true)
            .tcp_keepalive(Duration::from_secs(30))
            .pool_max_idle_per_host(64)
            .redirect(reqwest::redirect::Policy::limited(10))
            .build()
            .map_err(|e| AppError::Network(format!("初始化下载 HTTP 客户端失败: {e}")))?;

        Ok(Self {
            oauth: BaiduOAuthClient::new(db, api_http),
            download_http,
        })
    }

    pub fn oauth(&self) -> &BaiduOAuthClient {
        &self.oauth
    }

    pub fn download_client(&self) -> &Client {
        &self.download_http
    }

    pub fn get_config(&self) -> AppResult<BaiduConfig> {
        self.oauth.get_config()
    }

    pub fn save_config(
        &self,
        app_key: &str,
        secret_key: Option<&str>,
        app_dir_name: Option<&str>,
    ) -> AppResult<BaiduConfig> {
        self.oauth.save_config(app_key, secret_key, app_dir_name)
    }

    pub async fn get_status(&self) -> AppResult<BaiduAuthStatus> {
        self.oauth.get_auth_status().await
    }

    pub async fn start_oauth(
        &self,
        use_oob: bool,
        app_handle: Option<AppHandle>,
    ) -> AppResult<BaiduOAuthStartResult> {
        self.oauth.start_oauth(use_oob, app_handle).await
    }

    pub async fn complete_oauth_code(
        &self,
        code: &str,
        redirect_uri: Option<&str>,
    ) -> AppResult<BaiduAuthStatus> {
        self.oauth.complete_oauth_code(code, redirect_uri).await
    }

    pub async fn open_web_login(&self, app_handle: &AppHandle) -> AppResult<BaiduAuthStatus> {
        open_baidu_login_window_and_wait(app_handle, &self.oauth).await
    }

    pub async fn one_click_connect(&self, app_handle: &AppHandle) -> AppResult<BaiduAuthStatus> {
        open_baidu_one_click_connect(app_handle, &self.oauth).await
    }

    pub fn prewarm_transfer_bridge(&self, app_handle: &AppHandle) {
        if self.oauth.is_web_session_ready() {
            let _ = prewarm_baidu_transfer_window(app_handle);
        }
    }

    pub fn disconnect(&self) -> AppResult<()> {
        self.oauth.disconnect()
    }

    pub fn get_app_dir_name(&self) -> String {
        self.oauth.get_app_dir_name()
    }

    pub fn task_cloud_temp_dir(&self, task_id: &str) -> String {
        self.oauth.task_cloud_temp_dir(task_id)
    }

    pub async fn ensure_valid_access_token(&self) -> AppResult<String> {
        self.oauth.ensure_valid_access_token().await
    }

    pub async fn refresh_access_token(&self) -> AppResult<String> {
        self.oauth.refresh_access_token().await
    }

    pub async fn get_uinfo(&self) -> AppResult<BaiduUserInfo> {
        self.oauth.get_uinfo().await
    }

    pub async fn get_quota(&self) -> AppResult<BaiduQuota> {
        self.oauth.get_quota().await
    }

    pub async fn list_dir_recursive(&self, dir: &str) -> AppResult<Vec<BaiduFileEntry>> {
        self.oauth.list_dir_recursive(dir).await
    }

    pub async fn get_file_metas(&self, fsids: &[u64]) -> AppResult<Vec<BaiduFileMeta>> {
        self.oauth.get_file_metas(fsids).await
    }

    pub async fn locate_file_download_urls(
        &self,
        app_handle: Option<&AppHandle>,
        cloud_path: &str,
    ) -> Vec<LocatedDownloadUrl> {
        let web_bduss = resolve_svip_bduss(app_handle, self.oauth.db()).await;
        let uid_hint = self.oauth.cached_uk();
        self.oauth
            .locate_download_urls(cloud_path, web_bduss.as_deref(), uid_hint.as_deref())
            .await
    }

    pub async fn delete_cloud_paths(&self, paths: &[String]) -> AppResult<()> {
        self.oauth.delete_cloud_paths(paths).await
    }

    /// Inspect a Baidu share link's file tree without transferring files, recursively expanding
    /// folders up to 3 levels deep (with a 5-minute in-memory cache).
    pub async fn list_share_files(
        &self,
        app_handle: &AppHandle,
        share_url: &str,
        pwd: Option<&str>,
    ) -> AppResult<BaiduSharePreview> {
        list_share_files_http(app_handle, share_url, pwd).await
    }

    /// Fast-transfer a single shared audio track (`fs_id`) to a temporary cloud stream folder,
    /// resolve its final 302 edge CDN URL (`User-Agent: pan.baidu.com`), cache it for 20 minutes,
    /// and asynchronously purge stale stream folders older than 20 minutes.
    /// Returns `(final_stream_url, filename)`.
    pub async fn prepare_cloud_stream_url(
        &self,
        app_handle: &AppHandle,
        share_url: &str,
        pwd: Option<&str>,
        fs_id: u64,
    ) -> AppResult<(String, String)> {
        prepare_cloud_stream_url_http(
            app_handle,
            &self.oauth,
            &self.download_http,
            share_url,
            pwd,
            fs_id,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn transfer_share<F>(
        &self,
        app_handle: &AppHandle,
        share_url: &str,
        pwd: Option<&str>,
        dest_cloud_dir: &str,
        selected_fs_ids: Option<&[u64]>,
        is_resume_attempt: bool,
        control: Arc<TaskControl>,
        on_status: F,
    ) -> AppResult<TransferOutcome>
    where
        F: FnMut(String),
    {
        transfer_share_to_app_dir(
            app_handle,
            &self.oauth,
            share_url,
            pwd,
            dest_cloud_dir,
            selected_fs_ids,
            is_resume_attempt,
            control,
            on_status,
        )
        .await
    }
}
