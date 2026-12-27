pub mod oauth;
pub mod transfer;

use std::sync::Arc;
use std::time::Duration;

use reqwest::Client;

use crate::baidu::oauth::{
    BaiduFileEntry, BaiduFileMeta, BaiduOAuthClient, BaiduQuota, BaiduUserInfo, LocatedDownloadUrl,
};
use crate::baidu::transfer::{
    import_web_cookies, list_share_files_http, resolve_cloud_stream_url_http, resolve_svip_bduss,
    transfer_share_to_app_dir, TransferOutcome,
};

pub use crate::baidu::transfer::{
    build_baidu_share_preview, classify_share_file, natural_cmp_case_insensitive,
    parse_cookie_header,
};
use crate::db::Database;
use crate::error::{AppError, AppResult};
use crate::models::{
    BaiduAuthStatus, BaiduConfig, BaiduOAuthStartResult, BaiduSharePreview, EventSink,
};
use crate::pipeline::downloader::TaskControl;

/// High-level pure-Rust facade for official Baidu Netdisk Open Platform (`xpan`) OAuth,
/// SVIP P2SP direct link location, pure-Rust `PAN_WEB_HTTP` share preview/transfer,
/// and lossless cloud streaming (zero desktop webview dependency).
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
            .pool_max_idle_per_host(8)
            .gzip(true)
            .deflate(true)
            .build()
            .map_err(|e| AppError::Network(format!("初始化百度 API HTTP 客户端失败: {e}")))?;

        // HTTP/1.1 streaming client tuned for 4GB RAM Snapdragon 680 Android DAP
        // (capped at 6-8 concurrent Range sockets with dedicated TCP connections).
        let download_http = Client::builder()
            .http1_only()
            .no_proxy()
            .connect_timeout(Duration::from_secs(20))
            .read_timeout(Duration::from_secs(60))
            .tcp_nodelay(true)
            .tcp_keepalive(Duration::from_secs(30))
            .pool_max_idle_per_host(8)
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
        event_sink: Option<Arc<dyn EventSink>>,
    ) -> AppResult<BaiduOAuthStartResult> {
        self.oauth.start_oauth(use_oob, event_sink).await
    }

    pub async fn complete_oauth_code(
        &self,
        code: &str,
        redirect_uri: Option<&str>,
    ) -> AppResult<BaiduAuthStatus> {
        self.oauth.complete_oauth_code(code, redirect_uri).await
    }

    /// Store Baidu web cookies (`BDUSS` + session cookies) harvested from Android's
    /// ephemeral WebView login dialog into Android Keystore-encrypted SQLite secrets.
    pub async fn import_web_cookies(&self, cookie_header: &str) -> AppResult<BaiduAuthStatus> {
        import_web_cookies(&self.oauth, cookie_header).await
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

    pub async fn locate_file_download_urls(&self, cloud_path: &str) -> Vec<LocatedDownloadUrl> {
        let web_bduss = resolve_svip_bduss(self.oauth.db());
        let uid_hint = self.oauth.cached_uk();
        self.oauth
            .locate_download_urls(cloud_path, web_bduss.as_deref(), uid_hint.as_deref())
            .await
    }

    pub async fn delete_cloud_paths(&self, paths: &[String]) -> AppResult<()> {
        self.oauth.delete_cloud_paths(paths).await
    }

    /// Inspect a Baidu share link's file tree without transferring files, recursively expanding
    /// folders up to 3 levels deep (5-minute in-memory cache).
    pub async fn list_share_files(
        &self,
        share_url: &str,
        pwd: Option<&str>,
    ) -> AppResult<BaiduSharePreview> {
        list_share_files_http(self.oauth.db(), share_url, pwd).await
    }

    /// Fast-transfer a single shared audio track (`fs_id`) to a temporary cloud stream folder,
    /// resolve its final 302 edge CDN URL (`User-Agent: pan.baidu.com`), cache it for 20 minutes,
    /// and asynchronously purge stale stream folders older than 20 minutes.
    /// Returns `(final_stream_url, filename)`.
    pub async fn resolve_cloud_stream_url(
        &self,
        share_url: &str,
        pwd: Option<&str>,
        fs_id: u64,
    ) -> AppResult<(String, String)> {
        resolve_cloud_stream_url_http(
            &self.oauth,
            &self.download_http,
            share_url,
            pwd,
            fs_id,
        )
        .await
    }

    /// Alias of [`Self::resolve_cloud_stream_url`] for desktop parity.
    pub async fn prepare_cloud_stream_url(
        &self,
        share_url: &str,
        pwd: Option<&str>,
        fs_id: u64,
    ) -> AppResult<(String, String)> {
        self.resolve_cloud_stream_url(share_url, pwd, fs_id).await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn transfer_share<F>(
        &self,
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
