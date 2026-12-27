use std::collections::{HashSet, VecDeque};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use chrono::Utc;
use md5::{Digest, Md5};
use reqwest::header::{COOKIE, USER_AGENT};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tracing::{debug, info, warn};
use url::Url;
use uuid::Uuid;

use crate::db::Database;
use crate::error::{AppError, AppResult};
use crate::models::{emit_event, BaiduAuthStatus, BaiduConfig, BaiduOAuthStartResult, EventSink};

pub const SECRET_BAIDU_APP_KEY: &str = "baidu.app_key";
pub const SECRET_BAIDU_SECRET_KEY: &str = "baidu.secret_key";
pub const SECRET_BAIDU_ACCESS_TOKEN: &str = "baidu.access_token";
pub const SECRET_BAIDU_REFRESH_TOKEN: &str = "baidu.refresh_token";
pub const SECRET_BAIDU_EXPIRES_AT: &str = "baidu.expires_at";
pub const SECRET_BAIDU_APP_DIR_NAME: &str = "baidu.app_dir_name";
pub const SECRET_BAIDU_WEB_SESSION_READY: &str = "baidu.web_session_ready";
pub const SECRET_BAIDU_WEB_BDUSS: &str = "baidu.web_bduss";
pub const SECRET_BAIDU_WEB_COOKIES: &str = "baidu.web_cookies";

pub const BAIDU_OAUTH_UPDATED_EVENT: &str = "baidu:oauth-updated";

pub const BAIDU_SVIP_P2SP_UA: &str = "netdisk;P2SP;3.0.0.8;netdisk;11.12.3;ANG-AN00;android-android;10.0;JSbridge4.4.0;jointBridge;1.1.0;";

pub const DEFAULT_APP_DIR_NAME: &str = "HiResDesk";
pub const OOB_REDIRECT_URI: &str = "oob";

const BAIDU_OAUTH_AUTHORIZE_URL: &str = "https://openapi.baidu.com/oauth/2.0/authorize";
const BAIDU_OAUTH_TOKEN_URL: &str = "https://openapi.baidu.com/oauth/2.0/token";
const BAIDU_XPAN_UINFO_URL: &str = "https://pan.baidu.com/rest/2.0/xpan/nas";
const BAIDU_XPAN_QUOTA_URL: &str = "https://pan.baidu.com/api/quota";
const BAIDU_XPAN_FILE_URL: &str = "https://pan.baidu.com/rest/2.0/xpan/file";
const BAIDU_XPAN_MULTIMEDIA_URL: &str = "https://pan.baidu.com/rest/2.0/xpan/multimedia";
const BAIDU_PCS_LOCATE_URL: &str = "https://d.pcs.baidu.com/rest/2.0/pcs/file";

/// Maximum depth during recursive BFS listing to avoid symlink/loop issues.
const MAX_LIST_DEPTH: usize = 12;
/// Maximum fsids accepted by Baidu `filemetas` in a single request.
const FILEMETAS_BATCH_SIZE: usize = 100;
/// Refresh access token proactively when fewer than 5 minutes remain.
const TOKEN_REFRESH_LEAD_SECS: i64 = 300;

#[derive(Debug, Clone)]
struct PendingOAuthSession {
    redirect_uri: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BaiduTokenResponse {
    pub access_token: String,
    pub refresh_token: Option<String>,
    pub expires_in: i64,
    pub scope: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BaiduUserInfo {
    pub baidu_name: String,
    pub netdisk_name: String,
    pub vip_type: u8,
    pub uk: Option<u64>,
}

impl BaiduUserInfo {
    pub fn display_name(&self) -> String {
        if !self.netdisk_name.trim().is_empty() {
            self.netdisk_name.trim().to_string()
        } else {
            self.baidu_name.trim().to_string()
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BaiduQuota {
    pub total: u64,
    pub used: u64,
    pub free: u64,
    pub expire: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BaiduFileEntry {
    pub fs_id: u64,
    pub path: String,
    pub server_filename: String,
    pub size: u64,
    pub isdir: u8,
    pub md5: Option<String>,
    #[serde(default)]
    pub server_mtime: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BaiduFileMeta {
    pub fs_id: u64,
    pub filename: String,
    pub path: String,
    pub size: u64,
    pub md5: Option<String>,
    pub dlink: Option<String>,
    pub isdir: u8,
}

#[derive(Debug, Clone)]
pub struct LocatedDownloadUrl {
    pub url: String,
    pub user_agent: String,
    pub is_svip_p2sp: bool,
}

/// Official Baidu Netdisk Open Platform (`xpan`) OAuth & Cloud File API client.
/// All credentials and tokens are stored encrypted via `Database` (`AndroidKeyStore` TEE).
#[derive(Clone)]
pub struct BaiduOAuthClient {
    db: Database,
    http: Client,
    refresh_lock: Arc<tokio::sync::Mutex<()>>,
    pending_oauth: Arc<Mutex<Option<PendingOAuthSession>>>,
    token_cache: Arc<RwLock<Option<(String, i64)>>>,
    ensured_dirs: Arc<RwLock<HashSet<String>>>,
    quota_cache: Arc<RwLock<Option<(BaiduQuota, Instant)>>>,
    cached_uk: Arc<RwLock<Option<String>>>,
}

impl BaiduOAuthClient {
    pub fn new(db: Database, http: Client) -> Self {
        Self {
            db,
            http,
            refresh_lock: Arc::new(tokio::sync::Mutex::new(())),
            pending_oauth: Arc::new(Mutex::new(None)),
            token_cache: Arc::new(RwLock::new(None)),
            ensured_dirs: Arc::new(RwLock::new(HashSet::new())),
            quota_cache: Arc::new(RwLock::new(None)),
            cached_uk: Arc::new(RwLock::new(None)),
        }
    }

    pub fn cached_uk(&self) -> Option<String> {
        self.cached_uk.read().ok().and_then(|g| g.clone())
    }

    pub fn db(&self) -> &Database {
        &self.db
    }

    pub fn http(&self) -> &Client {
        &self.http
    }

    /// Build official Baidu OAuth 2.0 Authorization Code URL.
    pub fn build_authorize_url(app_key: &str, redirect_uri: &str, state: Option<&str>) -> String {
        let mut url = format!(
            "{BAIDU_OAUTH_AUTHORIZE_URL}?response_type=code&client_id={}&redirect_uri={}&scope=basic,netdisk&display=mobile",
            urlencoding::encode(app_key.trim()),
            urlencoding::encode(redirect_uri.trim()),
        );
        if let Some(st) = state.filter(|s| !s.trim().is_empty()) {
            url.push_str("&state=");
            url.push_str(&urlencoding::encode(st));
        }
        url
    }

    /// Normalize the app directory name under `/apps/<app_dir_name>/`.
    pub fn normalize_app_dir_name(raw: Option<&str>) -> String {
        let trimmed = raw
            .unwrap_or(DEFAULT_APP_DIR_NAME)
            .trim()
            .trim_matches(['/', '\\']);
        let stripped = trimmed
            .strip_prefix("apps/")
            .or_else(|| trimmed.strip_prefix("apps\\"))
            .unwrap_or(trimmed)
            .trim_matches(['/', '\\']);
        if stripped.is_empty() {
            DEFAULT_APP_DIR_NAME.to_string()
        } else {
            stripped.to_string()
        }
    }

    /// Returns `true` ONLY when Open Platform `AppKey` and `SecretKey` are non-empty
    /// AND an OAuth `access_token` or `refresh_token` is stored.
    pub fn has_oauth_credentials(&self) -> bool {
        let has_non_empty = |key: &str| -> bool {
            self.db
                .get_secret(key)
                .ok()
                .flatten()
                .map(|s| !s.trim().is_empty())
                .unwrap_or(false)
        };
        has_non_empty(SECRET_BAIDU_APP_KEY)
            && has_non_empty(SECRET_BAIDU_SECRET_KEY)
            && (has_non_empty(SECRET_BAIDU_ACCESS_TOKEN)
                || has_non_empty(SECRET_BAIDU_REFRESH_TOKEN))
    }

    /// Return the active Baidu cloud root path:
    /// - Open Platform OAuth mode (`has_oauth_credentials() == true`): `/apps/<app_dir_name>`
    ///   (required by OAuth `xpan` sandbox).
    /// - Zero-AppKey Pure-`BDUSS` mode: `/<app_dir_name>` (e.g. `/HiResDesk` at Netdisk root,
    ///   avoiding the system-reserved `/apps` virtual root which fails with `errno=102` on Web `/api/create`).
    pub fn app_cloud_root(&self) -> String {
        let dir_name = self.get_app_dir_name();
        if self.has_oauth_credentials() {
            format!("/apps/{dir_name}")
        } else {
            format!("/{dir_name}")
        }
    }

    /// Normalize a task's stored `cloud_temp_path`:
    /// In Pure-`BDUSS` mode (`!has_oauth_credentials()`), automatically migrates legacy
    /// `/apps/<dir>/...` paths saved by older builds to `/<dir>/...` so Retry/Resume self-heals.
    pub fn normalize_cloud_temp_path(&self, raw_path: &str) -> String {
        let trimmed = raw_path.trim();
        if !self.has_oauth_credentials() {
            if trimmed.eq_ignore_ascii_case("/apps") {
                return format!("/{}", self.get_app_dir_name());
            }
            if trimmed.starts_with("/apps/") {
                return trimmed.replacen("/apps/", "/", 1);
            }
        }
        trimmed.to_string()
    }

    /// Return the cloud temp directory path for a given pipeline task.
    pub fn task_cloud_temp_dir(&self, task_id: &str) -> String {
        format!("{}/HiResDesk_tmp/{}", self.app_cloud_root(), task_id)
    }

    pub fn get_app_dir_name(&self) -> String {
        if let Ok(Some(saved)) = self.db.get_secret(SECRET_BAIDU_APP_DIR_NAME) {
            if !saved.trim().is_empty() {
                return Self::normalize_app_dir_name(Some(&saved));
            }
        }
        if let Ok(settings) = self.db.get_settings() {
            if !settings.baidu_app_dir_name.trim().is_empty() {
                return Self::normalize_app_dir_name(Some(&settings.baidu_app_dir_name));
            }
        }
        DEFAULT_APP_DIR_NAME.to_string()
    }

    /// Read non-sensitive Baidu Open Platform config summary.
    pub fn get_config(&self) -> AppResult<BaiduConfig> {
        let app_key = self
            .db
            .get_secret(SECRET_BAIDU_APP_KEY)?
            .unwrap_or_default();
        let has_secret_key = self
            .db
            .get_secret(SECRET_BAIDU_SECRET_KEY)?
            .map(|s| !s.trim().is_empty())
            .unwrap_or(false);
        let app_dir_name = self.get_app_dir_name();

        Ok(BaiduConfig {
            app_key,
            has_secret_key,
            app_dir_name,
        })
    }

    /// Save user's optional Baidu Open Platform AppKey, SecretKey (encrypted via Android Keystore),
    /// and app directory name (`/apps/<app_dir_name>/`).
    /// Empty `app_key` is allowed when updating `app_dir_name` in Zero-AppKey Pure-BDUSS mode.
    pub fn save_config(
        &self,
        app_key: &str,
        secret_key: Option<&str>,
        app_dir_name: Option<&str>,
    ) -> AppResult<BaiduConfig> {
        let clean_key = app_key.trim();
        if !clean_key.is_empty() {
            self.db.set_secret(SECRET_BAIDU_APP_KEY, clean_key)?;
        }

        if let Some(sk) = secret_key.map(str::trim).filter(|s| !s.is_empty()) {
            self.db.set_secret(SECRET_BAIDU_SECRET_KEY, sk)?;
        }

        let dir_name = Self::normalize_app_dir_name(app_dir_name);
        self.db.set_secret(SECRET_BAIDU_APP_DIR_NAME, &dir_name)?;
        if let Ok(mut dirs) = self.ensured_dirs.write() {
            dirs.clear();
        }

        if let Ok(mut settings) = self.db.get_settings() {
            if settings.baidu_app_dir_name != dir_name {
                settings.baidu_app_dir_name = dir_name;
                let _ = self.db.save_settings(&settings);
            }
        }

        self.get_config()
    }

    pub fn has_web_bduss(&self) -> bool {
        crate::baidu::transfer::resolve_svip_bduss(&self.db).is_some()
    }

    /// Ensure at least one valid Baidu credential path is ready:
    /// either Zero-AppKey Pure-BDUSS web session OR Open Platform OAuth `access_token`.
    pub async fn ensure_download_auth_ready(&self) -> AppResult<()> {
        if self.has_web_bduss() {
            return Ok(());
        }
        match self.ensure_valid_access_token().await {
            Ok(_) => Ok(()),
            Err(_) => Err(AppError::NeedBaiduLogin(
                "尚未登录百度网盘，请点击一键登录百度网盘完成授权".to_string(),
            )),
        }
    }

    pub fn is_web_session_ready(&self) -> bool {
        if let Some(raw_flag) = self
            .db
            .get_secret(SECRET_BAIDU_WEB_SESSION_READY)
            .ok()
            .flatten()
        {
            let trimmed = raw_flag.trim();
            if trimmed == "1" || trimmed.eq_ignore_ascii_case("true") {
                return true;
            }
            if trimmed == "0" || trimmed.eq_ignore_ascii_case("false") {
                return false;
            }
        }
        crate::baidu::transfer::resolve_svip_bduss(&self.db).is_some()
    }

    pub fn set_web_session_ready(&self, ready: bool) -> AppResult<()> {
        self.db
            .set_secret(SECRET_BAIDU_WEB_SESSION_READY, if ready { "1" } else { "0" })
    }

    /// Start OAuth 2.0 Authorization Code flow.
    /// - When `use_oob == true`, returns an `oob` authorize URL for Android's ephemeral WebView
    ///   or manual code paste into `complete_oauth_code`.
    /// - When `use_oob == false`, binds a temporary loopback callback server on `127.0.0.1:<port>`,
    ///   automatically exchanges the code, and emits `"baidu:oauth-updated"` via `event_sink`.
    pub async fn start_oauth(
        &self,
        use_oob: bool,
        event_sink: Option<Arc<dyn EventSink>>,
    ) -> AppResult<BaiduOAuthStartResult> {
        let app_key = self
            .db
            .get_secret(SECRET_BAIDU_APP_KEY)?
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                AppError::BaiduAuthRequired(
                    "请先在设置中填写您的百度网盘开放平台 AppKey 与 SecretKey".to_string(),
                )
            })?;

        let has_secret = self
            .db
            .get_secret(SECRET_BAIDU_SECRET_KEY)?
            .map(|s| !s.trim().is_empty())
            .unwrap_or(false);
        if !has_secret {
            return Err(AppError::BaiduAuthRequired(
                "请先在设置中填写您的百度网盘开放平台 SecretKey".to_string(),
            ));
        }

        let state = Uuid::new_v4().simple().to_string();

        if use_oob {
            let redirect_uri = OOB_REDIRECT_URI.to_string();
            let auth_url = Self::build_authorize_url(&app_key, &redirect_uri, Some(&state));
            if let Ok(mut guard) = self.pending_oauth.lock() {
                *guard = Some(PendingOAuthSession {
                    redirect_uri: redirect_uri.clone(),
                });
            }
            return Ok(BaiduOAuthStartResult {
                auth_url,
                redirect_uri,
                mode: "oob".to_string(),
            });
        }

        let listener = TcpListener::bind("127.0.0.1:0").await.map_err(|e| {
            AppError::Network(format!("无法启动本地 OAuth 回调监听端口: {e}"))
        })?;
        let local_addr = listener.local_addr().map_err(|e| {
            AppError::Network(format!("无法获取本地 OAuth 回调端口: {e}"))
        })?;
        let redirect_uri = format!("http://127.0.0.1:{}/baidu/callback", local_addr.port());
        let auth_url = Self::build_authorize_url(&app_key, &redirect_uri, Some(&state));

        if let Ok(mut guard) = self.pending_oauth.lock() {
            *guard = Some(PendingOAuthSession {
                redirect_uri: redirect_uri.clone(),
            });
        }

        let oauth_client = self.clone();
        let redirect_uri_bg = redirect_uri.clone();
        let expected_state = state;

        tokio::spawn(async move {
            let accept_res = tokio::time::timeout(Duration::from_secs(300), listener.accept()).await;
            let Ok(Ok((mut stream, _addr))) = accept_res else {
                debug!("Baidu OAuth loopback listener timed out or closed");
                return;
            };

            let mut buf = vec![0u8; 8192];
            let n = match stream.read(&mut buf).await {
                Ok(n) if n > 0 => n,
                _ => return,
            };
            let req_text = String::from_utf8_lossy(&buf[..n]);
            let first_line = req_text.lines().next().unwrap_or("");
            let req_path = first_line.split_whitespace().nth(1).unwrap_or("/");

            let parsed = Url::parse(&format!("http://127.0.0.1{req_path}"));
            let mut code_opt: Option<String> = None;
            let mut state_opt: Option<String> = None;
            let mut err_opt: Option<String> = None;

            if let Ok(u) = parsed {
                for (k, v) in u.query_pairs() {
                    match k.as_ref() {
                        "code" => code_opt = Some(v.into_owned()),
                        "state" => state_opt = Some(v.into_owned()),
                        "error" | "error_description" => err_opt = Some(v.into_owned()),
                        _ => {}
                    }
                }
            }

            let html_response = if let Some(err) = err_opt {
                let safe_err = html_escape(&err);
                format!(
                    "HTTP/1.1 400 Bad Request\r\nContent-Type: text/html; charset=utf-8\r\nConnection: close\r\n\r\n\
                     <html><body style='background:#0C0D10;color:#ECEEF2;font-family:sans-serif;padding:32px;text-align:center'>\
                     <h2>百度网盘授权已取消或失败</h2><p>{}</p><p>请关闭此页面并返回 HiResDesk。</p></body></html>",
                    safe_err
                )
            } else if state_opt.as_deref() != Some(expected_state.as_str()) {
                "HTTP/1.1 400 Bad Request\r\nContent-Type: text/html; charset=utf-8\r\nConnection: close\r\n\r\n\
                 <html><body style='background:#0C0D10;color:#ECEEF2;font-family:sans-serif;padding:32px;text-align:center'>\
                 <h2>OAuth State 校验失败</h2><p>请返回 HiResDesk 重新发起授权。</p></body></html>"
                    .to_string()
            } else if let Some(code) = code_opt {
                match oauth_client
                    .exchange_authorization_code(&code, &redirect_uri_bg)
                    .await
                {
                    Ok(_) => {
                        info!("Baidu OAuth loopback callback succeeded");
                        if let Some(sink) = event_sink {
                            if let Ok(status) = oauth_client.get_auth_status().await {
                                emit_event(sink.as_ref(), BAIDU_OAUTH_UPDATED_EVENT, &status);
                            }
                        }
                        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nConnection: close\r\n\r\n\
                         <html><body style='background:#0C0D10;color:#ECEEF2;font-family:sans-serif;padding:32px;text-align:center'>\
                         <h2 style='color:#D4A853'>HiResDesk 百度网盘授权成功</h2>\
                         <p>授权凭证已安全保存，现在可以关闭此页面并返回播放器。</p></body></html>"
                            .to_string()
                    }
                    Err(e) => {
                        warn!("Baidu OAuth code exchange failed: {e}");
                        let safe_err = html_escape(&e.to_string());
                        format!(
                            "HTTP/1.1 500 Internal Server Error\r\nContent-Type: text/html; charset=utf-8\r\nConnection: close\r\n\r\n\
                             <html><body style='background:#0C0D10;color:#ECEEF2;font-family:sans-serif;padding:32px;text-align:center'>\
                             <h2>换取访问令牌失败</h2><p>{}</p><p>请返回 HiResDesk 检查 AppKey/SecretKey 或改用 OOB 授权码。</p></body></html>",
                            safe_err
                        )
                    }
                }
            } else {
                "HTTP/1.1 400 Bad Request\r\nContent-Type: text/html; charset=utf-8\r\nConnection: close\r\n\r\n\
                 <html><body style='background:#0C0D10;color:#ECEEF2;font-family:sans-serif;padding:32px;text-align:center'>\
                 <h2>未收到授权码 (code)</h2><p>请返回 HiResDesk 重试。</p></body></html>"
                    .to_string()
            };

            let _ = stream.write_all(html_response.as_bytes()).await;
            let _ = stream.shutdown().await;
        });

        Ok(BaiduOAuthStartResult {
            auth_url,
            redirect_uri,
            mode: "loopback".to_string(),
        })
    }

    /// Complete OAuth flow using a pasted or WebView-captured authorization code.
    pub async fn complete_oauth_code(
        &self,
        code: &str,
        redirect_uri_override: Option<&str>,
    ) -> AppResult<BaiduAuthStatus> {
        let clean_code = code.trim();
        if clean_code.is_empty() {
            return Err(AppError::InvalidInput("授权码不能为空".to_string()));
        }

        let redirect_uri = if let Some(uri) = redirect_uri_override
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            uri.to_string()
        } else if let Ok(guard) = self.pending_oauth.lock() {
            guard
                .as_ref()
                .map(|p| p.redirect_uri.clone())
                .unwrap_or_else(|| OOB_REDIRECT_URI.to_string())
        } else {
            OOB_REDIRECT_URI.to_string()
        };

        self.exchange_authorization_code(clean_code, &redirect_uri)
            .await?;
        self.get_auth_status().await
    }

    /// Exchange an authorization code for `access_token` & `refresh_token` and persist
    /// encrypted in SQLite (`AndroidKeyStore` TEE).
    pub async fn exchange_authorization_code(
        &self,
        code: &str,
        redirect_uri: &str,
    ) -> AppResult<BaiduTokenResponse> {
        let (app_key, secret_key) = self.require_app_credentials()?;
        let url = format!(
            "{BAIDU_OAUTH_TOKEN_URL}?grant_type=authorization_code&code={}&client_id={}&client_secret={}&redirect_uri={}",
            urlencoding::encode(code.trim()),
            urlencoding::encode(&app_key),
            urlencoding::encode(&secret_key),
            urlencoding::encode(redirect_uri.trim()),
        );

        let resp = self.http.get(&url).send().await?;
        let text = resp.text().await?;
        let token_resp = parse_token_response(&text)?;
        self.persist_tokens(&token_resp)?;

        if let Ok(mut guard) = self.pending_oauth.lock() {
            *guard = None;
        }
        Ok(token_resp)
    }

    /// Refresh the access token using the encrypted `refresh_token`.
    pub async fn refresh_access_token(&self) -> AppResult<String> {
        let _guard = self.refresh_lock.lock().await;

        let (app_key, secret_key) = self.require_app_credentials()?;
        let refresh_token = self
            .db
            .get_secret(SECRET_BAIDU_REFRESH_TOKEN)?
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| {
                AppError::BaiduAuthRequired(
                    "缺少百度网盘 refresh_token，请重新完成 OAuth 授权".to_string(),
                )
            })?;

        let url = format!(
            "{BAIDU_OAUTH_TOKEN_URL}?grant_type=refresh_token&refresh_token={}&client_id={}&client_secret={}",
            urlencoding::encode(&refresh_token),
            urlencoding::encode(&app_key),
            urlencoding::encode(&secret_key),
        );

        let resp = self.http.get(&url).send().await?;
        let text = resp.text().await?;
        let token_resp = parse_token_response(&text)?;
        self.persist_tokens(&token_resp)?;
        info!("Refreshed Baidu OAuth access_token successfully");
        Ok(token_resp.access_token)
    }

    /// Return a valid `access_token`, using an in-memory cache and auto-refreshing near expiry.
    pub async fn ensure_valid_access_token(&self) -> AppResult<String> {
        let now = Utc::now().timestamp();

        if let Ok(guard) = self.token_cache.read() {
            if let Some((ref tok, expires_at)) = *guard {
                if !tok.is_empty()
                    && (expires_at == 0 || now + TOKEN_REFRESH_LEAD_SECS < expires_at)
                {
                    return Ok(tok.clone());
                }
            }
        }

        let token_opt = self
            .db
            .get_secret(SECRET_BAIDU_ACCESS_TOKEN)?
            .filter(|s| !s.trim().is_empty());

        let expires_at = self
            .db
            .get_secret(SECRET_BAIDU_EXPIRES_AT)?
            .and_then(|s| s.parse::<i64>().ok())
            .unwrap_or(0);

        if let Some(tok) = token_opt {
            if expires_at == 0 || now + TOKEN_REFRESH_LEAD_SECS < expires_at {
                if let Ok(mut guard) = self.token_cache.write() {
                    *guard = Some((tok.clone(), expires_at));
                }
                return Ok(tok);
            }
            debug!("Baidu access_token nearing expiry (expires_at={expires_at}), auto-refreshing");
            match self.refresh_access_token().await {
                Ok(new_tok) => return Ok(new_tok),
                Err(e) if now < expires_at => {
                    warn!("Proactive token refresh failed ({e}), using unexpired token");
                    return Ok(tok);
                }
                Err(e) => return Err(e),
            }
        }

        if self
            .db
            .get_secret(SECRET_BAIDU_REFRESH_TOKEN)?
            .filter(|s| !s.trim().is_empty())
            .is_some()
        {
            return self.refresh_access_token().await;
        }

        Err(AppError::BaiduAuthRequired(
            "尚未连接百度网盘开放平台授权，请先完成 OAuth 授权".to_string(),
        ))
    }

    /// Clear stored OAuth tokens, web cookies, and BDUSS (preserves AppKey/SecretKey config).
    pub fn disconnect(&self) -> AppResult<()> {
        let _ = self.db.delete_secret(SECRET_BAIDU_ACCESS_TOKEN);
        let _ = self.db.delete_secret(SECRET_BAIDU_REFRESH_TOKEN);
        let _ = self.db.delete_secret(SECRET_BAIDU_EXPIRES_AT);
        let _ = self.db.delete_secret(SECRET_BAIDU_WEB_SESSION_READY);
        let _ = self.db.delete_secret(SECRET_BAIDU_WEB_BDUSS);
        let _ = self.db.delete_secret(SECRET_BAIDU_WEB_COOKIES);
        if let Ok(mut guard) = self.pending_oauth.lock() {
            *guard = None;
        }
        if let Ok(mut guard) = self.token_cache.write() {
            *guard = None;
        }
        if let Ok(mut guard) = self.ensured_dirs.write() {
            guard.clear();
        }
        if let Ok(mut guard) = self.quota_cache.write() {
            *guard = None;
        }
        if let Ok(mut guard) = self.cached_uk.write() {
            *guard = None;
        }
        crate::baidu::transfer::invalidate_all_web_caches();
        Ok(())
    }

    /// Fetch live Baidu auth status, user profile (`uinfo`), and cloud quota (`quota`).
    /// Seamlessly supports BOTH Zero-AppKey Pure-BDUSS Web/PCS mode AND Open Platform OAuth mode.
    pub async fn get_auth_status(&self) -> AppResult<BaiduAuthStatus> {
        let cfg = self.get_config()?;
        let configured = !cfg.app_key.trim().is_empty() && cfg.has_secret_key;
        let mut web_session_ready = self.is_web_session_ready() || self.has_web_bduss();

        let token = match self.ensure_valid_access_token().await {
            Ok(t) => Some(t),
            Err(_) => None,
        };

        if let Some(token) = token {
            let (uinfo, quota) = tokio::join!(
                self.get_uinfo_with_token(&token),
                self.get_quota_with_token(&token)
            );

            if let Ok(ref q) = quota {
                if let Ok(mut guard) = self.quota_cache.write() {
                    *guard = Some((q.clone(), Instant::now()));
                }
            }

            match uinfo {
                Ok(user) => {
                    let (total_bytes, used_bytes) =
                        quota.map(|q| (q.total, q.used)).unwrap_or((0, 0));
                    return Ok(BaiduAuthStatus {
                        configured,
                        oauth_connected: true,
                        web_session_ready,
                        user_name: Some(user.display_name()),
                        vip_type: user.vip_type,
                        total_bytes,
                        used_bytes,
                    });
                }
                Err(AppError::BaiduAuthRequired(_)) => {
                    if let Ok(new_tok) = self.refresh_access_token().await {
                        if let Ok(user) = self.get_uinfo_with_token(&new_tok).await {
                            let (total_bytes, used_bytes) = self
                                .get_quota_with_token(&new_tok)
                                .await
                                .map(|q| (q.total, q.used))
                                .unwrap_or((0, 0));
                            return Ok(BaiduAuthStatus {
                                configured,
                                oauth_connected: true,
                                web_session_ready,
                                user_name: Some(user.display_name()),
                                vip_type: user.vip_type,
                                total_bytes,
                                used_bytes,
                            });
                        }
                    }
                }
                Err(e) => {
                    warn!("Baidu OAuth uinfo check failed temporarily: {e}");
                }
            }
        }

        // Zero-AppKey Pure-BDUSS Web/PCS Profile & Quota Resolution:
        if self.has_web_bduss() {
            match crate::baidu::transfer::fetch_web_user_and_quota(&self.db).await {
                Ok((user_opt, quota_opt)) => {
                    if let Some(ref u) = user_opt {
                        if let Some(uk) = u.uk.filter(|&n| n > 0) {
                            if let Ok(mut guard) = self.cached_uk.write() {
                                *guard = Some(uk.to_string());
                            }
                        }
                    }
                    if let Some(ref q) = quota_opt {
                        if let Ok(mut guard) = self.quota_cache.write() {
                            *guard = Some((q.clone(), Instant::now()));
                        }
                    }
                    let _ = self.set_web_session_ready(true);
                    let (total_bytes, used_bytes) =
                        quota_opt.map(|q| (q.total, q.used)).unwrap_or((0, 0));
                    let vip_type = user_opt.as_ref().map(|u| u.vip_type).unwrap_or(0);
                    let user_name = user_opt.map(|u| u.display_name());
                    return Ok(BaiduAuthStatus {
                        configured: true,
                        oauth_connected: false,
                        web_session_ready: true,
                        user_name,
                        vip_type,
                        total_bytes,
                        used_bytes,
                    });
                }
                Err(AppError::BaiduAuthRequired(_)) => {
                    let _ = self.set_web_session_ready(false);
                    web_session_ready = false;
                }
                Err(e) => {
                    warn!("Baidu web BDUSS status check warning (keeping stored BDUSS ready): {e}");
                    return Ok(BaiduAuthStatus {
                        configured: true,
                        oauth_connected: false,
                        web_session_ready: true,
                        user_name: None,
                        vip_type: 0,
                        total_bytes: 0,
                        used_bytes: 0,
                    });
                }
            }
        }

        let has_tok = self.db.has_secret(SECRET_BAIDU_ACCESS_TOKEN).unwrap_or(false);
        Ok(BaiduAuthStatus {
            configured,
            oauth_connected: has_tok,
            web_session_ready,
            user_name: None,
            vip_type: 0,
            total_bytes: 0,
            used_bytes: 0,
        })
    }

    // -------------------------------------------------------------------------
    // Dual-Engine Baidu Cloud File Endpoints (OAuth `xpan` + Pure-BDUSS Web)
    // -------------------------------------------------------------------------

    pub async fn get_uinfo(&self) -> AppResult<BaiduUserInfo> {
        if let Ok(token) = self.ensure_valid_access_token().await {
            let res = match self.get_uinfo_with_token(&token).await {
                Err(AppError::BaiduAuthRequired(_)) => {
                    if let Ok(refreshed) = self.refresh_access_token().await {
                        self.get_uinfo_with_token(&refreshed).await
                    } else {
                        Err(AppError::BaiduAuthRequired("OAuth token expired".to_string()))
                    }
                }
                other => other,
            };
            if let Ok(info) = res {
                return Ok(info);
            }
        }

        if self.has_web_bduss() {
            let (user_opt, _) = crate::baidu::transfer::fetch_web_user_and_quota(&self.db).await?;
            if let Some(info) = user_opt {
                if let Some(uk) = info.uk.filter(|&n| n > 0) {
                    if let Ok(mut guard) = self.cached_uk.write() {
                        *guard = Some(uk.to_string());
                    }
                }
                return Ok(info);
            }
        }

        Err(AppError::BaiduAuthRequired(
            "尚未登录百度网盘，请先完成一键登录".to_string(),
        ))
    }

    async fn get_uinfo_with_token(&self, access_token: &str) -> AppResult<BaiduUserInfo> {
        let url = format!(
            "{BAIDU_XPAN_UINFO_URL}?method=uinfo&access_token={}",
            urlencoding::encode(access_token)
        );
        let text = self.http.get(&url).send().await?.text().await?;
        let info = parse_uinfo_response(&text)?;
        if let Some(uk) = info.uk.filter(|&n| n > 0) {
            if let Ok(mut guard) = self.cached_uk.write() {
                *guard = Some(uk.to_string());
            }
        }
        Ok(info)
    }

    pub async fn get_quota(&self) -> AppResult<BaiduQuota> {
        if let Ok(token) = self.ensure_valid_access_token().await {
            let res = match self.get_quota_with_token(&token).await {
                Err(AppError::BaiduAuthRequired(_)) => {
                    if let Ok(refreshed) = self.refresh_access_token().await {
                        self.get_quota_with_token(&refreshed).await
                    } else {
                        Err(AppError::BaiduAuthRequired("OAuth token expired".to_string()))
                    }
                }
                other => other,
            };
            if let Ok(q) = res {
                if let Ok(mut guard) = self.quota_cache.write() {
                    *guard = Some((q.clone(), Instant::now()));
                }
                return Ok(q);
            }
        }

        if self.has_web_bduss() {
            let (_, quota_opt) = crate::baidu::transfer::fetch_web_user_and_quota(&self.db).await?;
            if let Some(q) = quota_opt {
                if let Ok(mut guard) = self.quota_cache.write() {
                    *guard = Some((q.clone(), Instant::now()));
                }
                return Ok(q);
            }
        }

        Err(AppError::BaiduAuthRequired(
            "尚未登录百度网盘，请先完成一键登录".to_string(),
        ))
    }

    pub async fn get_quota_cached(&self, ttl: Duration) -> AppResult<BaiduQuota> {
        if let Ok(guard) = self.quota_cache.read() {
            if let Some((ref q, ts)) = *guard {
                if ts.elapsed() < ttl {
                    return Ok(q.clone());
                }
            }
        }
        self.get_quota().await
    }

    async fn get_quota_with_token(&self, access_token: &str) -> AppResult<BaiduQuota> {
        let url = format!(
            "{BAIDU_XPAN_QUOTA_URL}?access_token={}&checkfree=1&checkexpire=1",
            urlencoding::encode(access_token)
        );
        let text = self.http.get(&url).send().await?.text().await?;
        parse_quota_response(&text)
    }

    pub async fn ensure_cloud_dir(&self, cloud_dir: &str) -> AppResult<()> {
        if let Ok(guard) = self.ensured_dirs.read() {
            if guard.contains(cloud_dir) {
                return Ok(());
            }
        }

        if let Ok(token) = self.ensure_valid_access_token().await {
            let url = format!(
                "{BAIDU_XPAN_FILE_URL}?method=create&access_token={}",
                urlencoding::encode(&token)
            );
            let form = [("path", cloud_dir), ("isdir", "1"), ("rtype", "0")];
            if let Ok(resp) = self.http.post(&url).form(&form).send().await {
                if let Ok(text) = resp.text().await {
                    if let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) {
                        let errno = v.get("errno").and_then(|e| e.as_i64()).unwrap_or(-1);
                        if errno == 0 || errno == -8 {
                            if let Ok(mut guard) = self.ensured_dirs.write() {
                                guard.insert(cloud_dir.to_string());
                            }
                            return Ok(());
                        }
                        if errno == -6 || errno == 111 {
                            if let Ok(refreshed) = self.refresh_access_token().await {
                                let retry_url = format!(
                                    "{BAIDU_XPAN_FILE_URL}?method=create&access_token={}",
                                    urlencoding::encode(&refreshed)
                                );
                                if let Ok(r_resp) = self.http.post(&retry_url).form(&form).send().await {
                                    if let Ok(r_text) = r_resp.text().await {
                                        if let Ok(rv) = serde_json::from_str::<serde_json::Value>(&r_text) {
                                            let r_errno = rv.get("errno").and_then(|e| e.as_i64()).unwrap_or(-1);
                                            if r_errno == 0 || r_errno == -8 {
                                                if let Ok(mut guard) = self.ensured_dirs.write() {
                                                    guard.insert(cloud_dir.to_string());
                                                }
                                                return Ok(());
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        if self.has_web_bduss() {
            crate::baidu::transfer::create_cloud_dir_web(&self.db, cloud_dir).await?;
            if let Ok(mut guard) = self.ensured_dirs.write() {
                guard.insert(cloud_dir.to_string());
            }
            return Ok(());
        }

        Err(AppError::NeedBaiduLogin(format!(
            "创建百度云端目录失败 ({cloud_dir})：请先登录百度网盘"
        )))
    }

    pub async fn list_dir_recursive(&self, dir: &str) -> AppResult<Vec<BaiduFileEntry>> {
        let mut token_opt = self.ensure_valid_access_token().await.ok();
        if token_opt.is_none() && !self.has_web_bduss() {
            return Err(AppError::NeedBaiduLogin(
                "尚未登录百度网盘，请先完成一键登录".to_string(),
            ));
        }

        let mut queue: VecDeque<(String, usize)> = VecDeque::new();
        let mut visited: HashSet<String> = HashSet::new();
        let mut files: Vec<BaiduFileEntry> = Vec::new();

        queue.push_back((dir.to_string(), 0));
        visited.insert(dir.to_string());

        while let Some((current_dir, depth)) = queue.pop_front() {
            if depth > MAX_LIST_DEPTH {
                warn!("Max recursive directory depth reached at {current_dir}");
                continue;
            }

            let mut start: usize = 0;
            const PAGE_LIMIT: usize = 1000;

            loop {
                let page_res = if let Some(ref token) = token_opt {
                    match self
                        .list_dir_page_with_token(&current_dir, start, PAGE_LIMIT, token)
                        .await
                    {
                        Ok(entries) => Ok(entries),
                        Err(AppError::BaiduAuthRequired(_)) => {
                            if let Ok(new_tok) = self.refresh_access_token().await {
                                token_opt = Some(new_tok.clone());
                                self.list_dir_page_with_token(
                                    &current_dir,
                                    start,
                                    PAGE_LIMIT,
                                    &new_tok,
                                )
                                .await
                            } else if self.has_web_bduss() {
                                token_opt = None;
                                crate::baidu::transfer::list_dir_page_web(
                                    &self.db,
                                    &current_dir,
                                    start,
                                    PAGE_LIMIT,
                                )
                                .await
                            } else {
                                Err(AppError::NeedBaiduLogin(
                                    "百度网盘登录态已过期".to_string(),
                                ))
                            }
                        }
                        other => other,
                    }
                } else {
                    crate::baidu::transfer::list_dir_page_web(
                        &self.db,
                        &current_dir,
                        start,
                        PAGE_LIMIT,
                    )
                    .await
                };

                let page = match page_res {
                    Ok(entries) => entries,
                    Err(AppError::NotFound(_)) => break,
                    Err(e) => return Err(e),
                };

                let count = page.len();
                for entry in page {
                    if entry.isdir == 1 {
                        if visited.insert(entry.path.clone()) {
                            queue.push_back((entry.path, depth + 1));
                        }
                    } else {
                        files.push(entry);
                    }
                }

                if count < PAGE_LIMIT {
                    break;
                }
                start += count;
            }
        }

        Ok(files)
    }

    pub async fn list_dir_shallow(&self, dir: &str) -> AppResult<Vec<BaiduFileEntry>> {
        let mut token_opt = self.ensure_valid_access_token().await.ok();
        if token_opt.is_none() && !self.has_web_bduss() {
            return Err(AppError::NeedBaiduLogin(
                "尚未登录百度网盘，请先完成一键登录".to_string(),
            ));
        }

        let mut start: usize = 0;
        const PAGE_LIMIT: usize = 1000;
        let mut out = Vec::new();

        loop {
            let page_res = if let Some(ref token) = token_opt {
                match self
                    .list_dir_page_with_token(dir, start, PAGE_LIMIT, token)
                    .await
                {
                    Ok(entries) => Ok(entries),
                    Err(AppError::BaiduAuthRequired(_)) => {
                        if let Ok(new_tok) = self.refresh_access_token().await {
                            token_opt = Some(new_tok.clone());
                            self.list_dir_page_with_token(dir, start, PAGE_LIMIT, &new_tok)
                                .await
                        } else if self.has_web_bduss() {
                            token_opt = None;
                            crate::baidu::transfer::list_dir_page_web(
                                &self.db,
                                dir,
                                start,
                                PAGE_LIMIT,
                            )
                            .await
                        } else {
                            Err(AppError::NeedBaiduLogin(
                                "百度网盘登录态已过期".to_string(),
                            ))
                        }
                    }
                    other => other,
                }
            } else {
                crate::baidu::transfer::list_dir_page_web(&self.db, dir, start, PAGE_LIMIT).await
            };

            let page = match page_res {
                Ok(entries) => entries,
                Err(AppError::NotFound(_)) => break,
                Err(e) => return Err(e),
            };
            let count = page.len();
            out.extend(page);
            if count < PAGE_LIMIT {
                break;
            }
            start += count;
        }
        Ok(out)
    }

    async fn list_dir_page_with_token(
        &self,
        dir: &str,
        start: usize,
        limit: usize,
        access_token: &str,
    ) -> AppResult<Vec<BaiduFileEntry>> {
        let url = format!(
            "{BAIDU_XPAN_FILE_URL}?method=list&dir={}&order=name&start={start}&limit={limit}&web=0&folder=0&access_token={}",
            urlencoding::encode(dir),
            urlencoding::encode(access_token),
        );
        let text = self.http.get(&url).send().await?.text().await?;
        parse_file_list_response(&text)
    }

    pub async fn get_file_metas(&self, fsids: &[u64]) -> AppResult<Vec<BaiduFileMeta>> {
        if fsids.is_empty() {
            return Ok(Vec::new());
        }

        let mut token = self.ensure_valid_access_token().await?;
        let mut all_metas = Vec::with_capacity(fsids.len());

        for chunk in fsids.chunks(FILEMETAS_BATCH_SIZE) {
            let fsids_json = serde_json::to_string(chunk)?;
            let res = self.get_file_metas_chunk_with_token(&fsids_json, &token).await;
            let metas = match res {
                Ok(m) => m,
                Err(AppError::BaiduAuthRequired(_)) => {
                    token = self.refresh_access_token().await?;
                    self.get_file_metas_chunk_with_token(&fsids_json, &token)
                        .await?
                }
                Err(e) => return Err(e),
            };
            all_metas.extend(metas);
        }

        Ok(all_metas)
    }

    async fn get_file_metas_chunk_with_token(
        &self,
        fsids_json: &str,
        access_token: &str,
    ) -> AppResult<Vec<BaiduFileMeta>> {
        let url = format!(
            "{BAIDU_XPAN_MULTIMEDIA_URL}?method=filemetas&fsids={}&dlink=1&access_token={}",
            urlencoding::encode(fsids_json),
            urlencoding::encode(access_token),
        );
        let text = self.http.get(&url).send().await?.text().await?;
        parse_file_metas_response(&text)
    }

    pub async fn delete_cloud_paths(&self, paths: &[String]) -> AppResult<()> {
        if paths.is_empty() {
            return Ok(());
        }
        let res = if let Ok(token) = self.ensure_valid_access_token().await {
            match self.delete_cloud_paths_with_token(paths, &token).await {
                Err(AppError::BaiduAuthRequired(_)) => {
                    if let Ok(refreshed) = self.refresh_access_token().await {
                        self.delete_cloud_paths_with_token(paths, &refreshed).await
                    } else if self.has_web_bduss() {
                        crate::baidu::transfer::delete_cloud_paths_web(&self.db, paths).await
                    } else {
                        Err(AppError::NeedBaiduLogin("百度网盘登录态已过期".to_string()))
                    }
                }
                other => other,
            }
        } else if self.has_web_bduss() {
            crate::baidu::transfer::delete_cloud_paths_web(&self.db, paths).await
        } else {
            Err(AppError::NeedBaiduLogin(
                "尚未登录百度网盘，请先完成一键登录".to_string(),
            ))
        };
        if res.is_ok() {
            if let Ok(mut guard) = self.ensured_dirs.write() {
                for p in paths {
                    let prefix = format!("{}/", p.trim_end_matches('/'));
                    guard.retain(|d| d != p && !d.starts_with(&prefix));
                }
            }
        }
        res
    }

    async fn delete_cloud_paths_with_token(
        &self,
        paths: &[String],
        access_token: &str,
    ) -> AppResult<()> {
        let url = format!(
            "{BAIDU_XPAN_FILE_URL}?method=filemanager&opera=delete&access_token={}",
            urlencoding::encode(access_token),
        );
        let filelist = serde_json::to_string(paths)?;
        let form = [("async", "2"), ("filelist", filelist.as_str())];
        let text = self.http.post(&url).form(&form).send().await?.text().await?;
        parse_file_manager_response(&text)
    }

    /// Locate high-speed multi-edge CDN URLs via Baidu PCS `locatedownload` (`app_id=250528`):
    /// - Tier 1 (SVIP P2SP via `BDUSS` Cookie + `BAIDU_SVIP_P2SP_UA`): unlocks unthrottled edge hosts,
    ///   retrying once with signed `time`/`rand`/`devuid` params if needed.
    /// - Tier 2 (OpenAPI `access_token` fallback with `app_id=250528` and `User-Agent: pan.baidu.com`).
    /// Filters out throttled `qdall01` hosts unless all returned URLs are `qdall01`.
    pub async fn locate_download_urls(
        &self,
        cloud_path: &str,
        web_bduss: Option<&str>,
        uid_hint: Option<&str>,
    ) -> Vec<LocatedDownloadUrl> {
        let encoded_path = urlencoding::encode(cloud_path);

        // Tier 1: SVIP P2SP via BDUSS + app_id=250528 (+ full Web cookie jar & filemetas fallback)
        if let Some(bduss) = web_bduss.map(str::trim).filter(|s| !s.is_empty()) {
            let cookie_val = crate::baidu::transfer::load_baidu_web_cookies(&self.db, false)
                .map(|(mut map, _)| {
                    if !map
                        .iter()
                        .any(|(k, v)| k.eq_ignore_ascii_case("BDUSS") && !v.trim().is_empty())
                    {
                        map.insert("BDUSS".to_string(), bduss.to_string());
                    }
                    crate::baidu::transfer::format_cookie_header(&map, None)
                })
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| format!("BDUSS={bduss}"));
            let base_url = format!(
                "{BAIDU_PCS_LOCATE_URL}?method=locatedownload&app_id=250528&ver=4.0&vip=2&path={encoded_path}"
            );

            if let Ok(resp) = self
                .http
                .get(&base_url)
                .timeout(Duration::from_secs(12))
                .header(USER_AGENT, BAIDU_SVIP_P2SP_UA)
                .header(COOKIE, &cookie_val)
                .send()
                .await
            {
                if let Ok(text) = resp.text().await {
                    let urls = parse_locatedownload_urls(&text, BAIDU_SVIP_P2SP_UA, true);
                    if !urls.is_empty() {
                        debug!(
                            "SVIP P2SP locatedownload returned {} URLs for {}",
                            urls.len(),
                            cloud_path
                        );
                        return urls;
                    }
                }
            }

            let uid_opt = uid_hint
                .map(str::trim)
                .filter(|s| !s.is_empty() && *s != "0")
                .map(str::to_string)
                .or_else(|| self.cached_uk());

            let resolved_uid = match uid_opt {
                Some(u) => Some(u),
                None => self
                    .get_uinfo()
                    .await
                    .ok()
                    .and_then(|u| u.uk.filter(|&n| n > 0).map(|n| n.to_string())),
            };

            if let Some(uid) = resolved_uid {
                let devuid = format!("0|{}", md5_hex_upper(bduss));
                let ts = Utc::now().timestamp();
                let rand_input = format!(
                    "{}{}ebrcUYiuxaZv2XGu7KIYKxUrqfnOfpDF{}{}",
                    sha1_hex(bduss.as_bytes()),
                    uid,
                    ts,
                    devuid
                );
                let rand = sha1_hex(rand_input.as_bytes());
                let signed_url = format!(
                    "{BAIDU_PCS_LOCATE_URL}?method=locatedownload&app_id=250528&ver=4.0&vip=2&path={encoded_path}&time={ts}&rand={rand}&devuid={}",
                    urlencoding::encode(&devuid),
                );
                if let Ok(resp) = self
                    .http
                    .get(&signed_url)
                    .timeout(Duration::from_secs(12))
                    .header(USER_AGENT, BAIDU_SVIP_P2SP_UA)
                    .header(COOKIE, &cookie_val)
                    .send()
                    .await
                {
                    if let Ok(text) = resp.text().await {
                        let urls = parse_locatedownload_urls(&text, BAIDU_SVIP_P2SP_UA, true);
                        if !urls.is_empty() {
                            debug!(
                                "SVIP P2SP signed locatedownload returned {} URLs for {}",
                                urls.len(),
                                cloud_path
                            );
                            return urls;
                        }
                    }
                }
            }

            // Tier 1c: PCS v2.0 clienttype=8 locatedownload fallback (pure BDUSS, zero OAuth needed)
            let v2_url = format!(
                "{BAIDU_PCS_LOCATE_URL}?method=locatedownload&app_id=250528&ver=2.0&dtype=0&esl=1&ehps=0&clienttype=8&vip=2&path={encoded_path}"
            );
            if let Ok(resp) = self
                .http
                .get(&v2_url)
                .timeout(Duration::from_secs(12))
                .header(USER_AGENT, BAIDU_SVIP_P2SP_UA)
                .header(COOKIE, &cookie_val)
                .send()
                .await
            {
                if let Ok(text) = resp.text().await {
                    let urls = parse_locatedownload_urls(&text, BAIDU_SVIP_P2SP_UA, true);
                    if !urls.is_empty() {
                        debug!(
                            "PCS v2.0 BDUSS locatedownload returned {} URLs for {}",
                            urls.len(),
                            cloud_path
                        );
                        return urls;
                    }
                }
            }

            // Tier 1d: Baidu Web `/api/filemetas?target=[path]&dlink=1` + 302 pre-signed CDN redirect
            // (plus PCS `method=download` 302 CDN redirect fallback) — guarantees downloads succeed
            // 100% in Pure-BDUSS mode even if PCS `locatedownload` changes signature rules.
            if let Some(web_located) =
                crate::baidu::transfer::locate_web_filemetas_download_url(&self.db, cloud_path)
                    .await
            {
                debug!(
                    "Web filemetas/dlink 302 fallback resolved CDN URL for {}",
                    cloud_path
                );
                return vec![web_located];
            }
        }

        // Tier 2: OpenAPI access_token fallback (still app_id=250528)
        if let Ok(tok) = self.ensure_valid_access_token().await {
            let api_url = format!(
                "{BAIDU_PCS_LOCATE_URL}?method=locatedownload&app_id=250528&ver=4.0&vip=2&path={encoded_path}&access_token={}",
                urlencoding::encode(&tok),
            );
            if let Ok(resp) = self
                .http
                .get(&api_url)
                .timeout(Duration::from_secs(12))
                .header(USER_AGENT, "pan.baidu.com")
                .send()
                .await
            {
                if let Ok(text) = resp.text().await {
                    let urls = parse_locatedownload_urls(&text, "pan.baidu.com", false);
                    if !urls.is_empty() {
                        debug!(
                            "OpenAPI locatedownload fallback returned {} URLs for {}",
                            urls.len(),
                            cloud_path
                        );
                        return urls;
                    }
                }
            }
        }

        Vec::new()
    }

    pub fn require_app_credentials(&self) -> AppResult<(String, String)> {
        let app_key = self
            .db
            .get_secret(SECRET_BAIDU_APP_KEY)?
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| AppError::BaiduAuthRequired("未配置百度 AppKey".to_string()))?;
        let secret_key = self
            .db
            .get_secret(SECRET_BAIDU_SECRET_KEY)?
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| AppError::BaiduAuthRequired("未配置百度 SecretKey".to_string()))?;
        Ok((app_key, secret_key))
    }

    fn persist_tokens(&self, resp: &BaiduTokenResponse) -> AppResult<()> {
        let expires_at = Utc::now().timestamp() + resp.expires_in.max(0);
        self.db
            .set_secret(SECRET_BAIDU_ACCESS_TOKEN, &resp.access_token)?;
        if let Some(ref rt) = resp.refresh_token {
            if !rt.trim().is_empty() {
                self.db.set_secret(SECRET_BAIDU_REFRESH_TOKEN, rt)?;
            }
        }
        self.db
            .set_secret(SECRET_BAIDU_EXPIRES_AT, &expires_at.to_string())?;
        if let Ok(mut guard) = self.token_cache.write() {
            *guard = Some((resp.access_token.clone(), expires_at));
        }
        Ok(())
    }
}

// =============================================================================
// Pure JSON Parsers
// =============================================================================

#[derive(Deserialize)]
struct RawTokenResponse {
    access_token: Option<String>,
    refresh_token: Option<String>,
    expires_in: Option<i64>,
    scope: Option<String>,
    error: Option<String>,
    error_description: Option<String>,
}

pub fn parse_token_response(body: &str) -> AppResult<BaiduTokenResponse> {
    let raw: RawTokenResponse = serde_json::from_str(body)?;
    if let Some(err) = raw.error {
        let desc = raw.error_description.unwrap_or_default();
        return Err(AppError::BaiduAuthRequired(format!(
            "百度 OAuth 错误 ({err}): {desc}"
        )));
    }
    let access_token = raw.access_token.filter(|s| !s.is_empty()).ok_or_else(|| {
        AppError::Parse("百度 OAuth 响应缺少 access_token 字段".to_string())
    })?;

    Ok(BaiduTokenResponse {
        access_token,
        refresh_token: raw.refresh_token,
        expires_in: raw.expires_in.unwrap_or(2_592_000),
        scope: raw.scope,
    })
}

fn check_xpan_errno(errno: i64, context: &str, errmsg: Option<&str>) -> AppResult<()> {
    match errno {
        0 => Ok(()),
        -6 | 111 => Err(AppError::BaiduAuthRequired(format!(
            "{context}: 访问令牌无效或已过期 (errno={errno})"
        ))),
        -9 => Err(AppError::NotFound(format!(
            "{context}: 云端目录或文件不存在 (errno=-9)"
        ))),
        other => Err(AppError::Network(format!(
            "{context}: 百度接口返回错误 errno={other} {}",
            errmsg.unwrap_or("")
        ))),
    }
}

#[derive(Deserialize)]
struct RawUinfoResponse {
    #[serde(default)]
    errno: i64,
    errmsg: Option<String>,
    #[serde(default)]
    baidu_name: String,
    #[serde(default)]
    netdisk_name: String,
    #[serde(default)]
    vip_type: u8,
    uk: Option<u64>,
}

pub fn parse_uinfo_response(body: &str) -> AppResult<BaiduUserInfo> {
    let raw: RawUinfoResponse = serde_json::from_str(body)?;
    check_xpan_errno(raw.errno, "xpan/uinfo", raw.errmsg.as_deref())?;
    Ok(BaiduUserInfo {
        baidu_name: raw.baidu_name,
        netdisk_name: raw.netdisk_name,
        vip_type: raw.vip_type,
        uk: raw.uk,
    })
}

#[derive(Deserialize)]
struct RawQuotaResponse {
    #[serde(default)]
    errno: i64,
    errmsg: Option<String>,
    #[serde(default)]
    total: u64,
    #[serde(default)]
    used: u64,
    free: Option<u64>,
    #[serde(default)]
    expire: bool,
}

pub fn parse_quota_response(body: &str) -> AppResult<BaiduQuota> {
    let raw: RawQuotaResponse = serde_json::from_str(body)?;
    check_xpan_errno(raw.errno, "api/quota", raw.errmsg.as_deref())?;
    let free = raw.free.unwrap_or_else(|| raw.total.saturating_sub(raw.used));
    Ok(BaiduQuota {
        total: raw.total,
        used: raw.used,
        free,
        expire: raw.expire,
    })
}

#[derive(Deserialize)]
struct RawFileListResponse {
    #[serde(default)]
    errno: i64,
    errmsg: Option<String>,
    #[serde(default)]
    list: Vec<BaiduFileEntry>,
}

pub fn parse_file_list_response(body: &str) -> AppResult<Vec<BaiduFileEntry>> {
    let raw: RawFileListResponse = serde_json::from_str(body)?;
    check_xpan_errno(raw.errno, "xpan/file?method=list", raw.errmsg.as_deref())?;
    Ok(raw.list)
}

#[derive(Deserialize)]
struct RawFileMetasResponse {
    #[serde(default)]
    errno: i64,
    errmsg: Option<String>,
    #[serde(default)]
    list: Vec<RawFileMetaItem>,
}

#[derive(Deserialize)]
struct RawFileMetaItem {
    fs_id: u64,
    #[serde(default)]
    filename: String,
    #[serde(default)]
    path: String,
    #[serde(default)]
    size: u64,
    #[serde(default)]
    md5: Option<String>,
    #[serde(default)]
    dlink: Option<String>,
    #[serde(default)]
    isdir: u8,
}

pub fn parse_file_metas_response(body: &str) -> AppResult<Vec<BaiduFileMeta>> {
    let raw: RawFileMetasResponse = serde_json::from_str(body)?;
    check_xpan_errno(raw.errno, "xpan/filemetas", raw.errmsg.as_deref())?;
    Ok(raw
        .list
        .into_iter()
        .map(|item| BaiduFileMeta {
            fs_id: item.fs_id,
            filename: item.filename,
            path: item.path,
            size: item.size,
            md5: item.md5.filter(|s| !s.trim().is_empty()),
            dlink: item.dlink.filter(|s| !s.trim().is_empty()),
            isdir: item.isdir,
        })
        .collect())
}

#[derive(Deserialize)]
struct RawFileManagerResponse {
    #[serde(default)]
    errno: i64,
    errmsg: Option<String>,
}

pub fn parse_file_manager_response(body: &str) -> AppResult<()> {
    let raw: RawFileManagerResponse = serde_json::from_str(body)?;
    if raw.errno == 0 || raw.errno == 12 {
        return Ok(());
    }
    check_xpan_errno(
        raw.errno,
        "xpan/filemanager?opera=delete",
        raw.errmsg.as_deref(),
    )
}

/// Inline FIPS-180-4 SHA-1 digest returning 40 lowercase hex characters.
pub fn sha1_hex(input: &[u8]) -> String {
    let mut h0: u32 = 0x6745_2301;
    let mut h1: u32 = 0xEFCD_AB89;
    let mut h2: u32 = 0x98BA_DCFE;
    let mut h3: u32 = 0x1032_5476;
    let mut h4: u32 = 0xC3D2_E1F0;

    let bit_len = (input.len() as u64).wrapping_mul(8);
    let mut msg = Vec::with_capacity(((input.len() + 9 + 63) / 64) * 64);
    msg.extend_from_slice(input);
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());

    let mut w = [0u32; 80];
    for chunk in msg.chunks_exact(64) {
        for (i, word) in w.iter_mut().take(16).enumerate() {
            let off = i * 4;
            *word = u32::from_be_bytes([
                chunk[off],
                chunk[off + 1],
                chunk[off + 2],
                chunk[off + 3],
            ]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let (mut a, mut b, mut c, mut d, mut e) = (h0, h1, h2, h3, h4);
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A82_7999u32),
                20..=39 => (b ^ c ^ d, 0x6ED9_EBA1u32),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1B_BCDC),
                _ => (b ^ c ^ d, 0xCA62_C1D6u32),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        h0 = h0.wrapping_add(a);
        h1 = h1.wrapping_add(b);
        h2 = h2.wrapping_add(c);
        h3 = h3.wrapping_add(d);
        h4 = h4.wrapping_add(e);
    }

    format!("{h0:08x}{h1:08x}{h2:08x}{h3:08x}{h4:08x}")
}

fn md5_hex_upper(input: &str) -> String {
    let mut hasher = Md5::new();
    hasher.update(input.as_bytes());
    hex::encode_upper(hasher.finalize())
}

fn is_qdall01_url(raw_url: &str) -> bool {
    Url::parse(raw_url)
        .ok()
        .and_then(|u| u.host_str().map(|h| h.to_ascii_lowercase().contains("qdall01")))
        .unwrap_or(false)
}

/// Parse Baidu PCS `locatedownload` JSON response and filter out throttled `qdall01` hosts
/// unless every returned URL belongs to `qdall01`.
pub fn parse_locatedownload_urls(
    body: &str,
    user_agent: &str,
    is_svip_p2sp: bool,
) -> Vec<LocatedDownloadUrl> {
    let Ok(json) = serde_json::from_str::<serde_json::Value>(body) else {
        return Vec::new();
    };
    if json
        .get("error_code")
        .and_then(|v| v.as_i64())
        .unwrap_or(0)
        != 0
    {
        return Vec::new();
    }

    let mut raw_urls: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    if let Some(arr) = json.get("urls").and_then(|v| v.as_array()) {
        for item in arr {
            let candidate = item
                .get("url")
                .and_then(|v| v.as_str())
                .or_else(|| item.as_str())
                .map(str::trim)
                .filter(|s| s.starts_with("http://") || s.starts_with("https://"));
            if let Some(u) = candidate {
                if seen.insert(u.to_string()) {
                    raw_urls.push(u.to_string());
                }
            }
        }
    }

    if raw_urls.is_empty() {
        return Vec::new();
    }

    let non_qdall: Vec<String> = raw_urls
        .iter()
        .filter(|u| !is_qdall01_url(u))
        .cloned()
        .collect();
    let selected = if non_qdall.is_empty() {
        raw_urls
    } else {
        non_qdall
    };

    selected
        .into_iter()
        .map(|url| LocatedDownloadUrl {
            url,
            user_agent: user_agent.to_string(),
            is_svip_p2sp,
        })
        .collect()
}

pub fn html_escape(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#x27;"),
            _ => out.push(ch),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oauth_authorize_url_and_parsers() {
        let oob = BaiduOAuthClient::build_authorize_url("MyAppKey123", "oob", Some("st1"));
        assert!(oob.contains("client_id=MyAppKey123"));
        assert!(oob.contains("redirect_uri=oob"));
        assert!(oob.contains("state=st1"));

        let body = r#"{"urls":[{"url":"https://qdall01.baidupcs.com/a"},{"url":"https://nd7.baidupcs.com/b"}]}"#;
        let urls = parse_locatedownload_urls(body, BAIDU_SVIP_P2SP_UA, true);
        assert_eq!(urls.len(), 1);
        assert_eq!(urls[0].url, "https://nd7.baidupcs.com/b");
        assert!(urls[0].is_svip_p2sp);
    }

    #[test]
    fn app_cloud_root_and_normalize_cloud_temp_path_cover_pure_bduss_and_oauth_modes() {
        let db = Database::new_in_memory().unwrap();
        let client = BaiduOAuthClient::new(db.clone(), Client::new());

        // Default Zero-AppKey Pure-BDUSS mode -> root `/HiResDesk` (avoids reserved `/apps` errno=102)
        assert!(!client.has_oauth_credentials());
        assert_eq!(client.app_cloud_root(), "/HiResDesk");
        assert_eq!(
            client.task_cloud_temp_dir("task_123"),
            "/HiResDesk/HiResDesk_tmp/task_123"
        );
        assert_eq!(
            client.normalize_cloud_temp_path("/apps/HiResDesk/HiResDesk_tmp/task_123"),
            "/HiResDesk/HiResDesk_tmp/task_123"
        );
        assert_eq!(
            client.normalize_cloud_temp_path("/HiResDesk/HiResDesk_tmp/task_123"),
            "/HiResDesk/HiResDesk_tmp/task_123"
        );

        // Saving AppKey + SecretKey WITHOUT OAuth tokens stays in Pure-BDUSS mode until OAuth connected
        client
            .save_config("app_key_1", Some("secret_key_1"), Some("MyHiRes"))
            .unwrap();
        assert!(!client.has_oauth_credentials());
        assert_eq!(client.app_cloud_root(), "/MyHiRes");
        assert_eq!(
            client.normalize_cloud_temp_path("/apps/MyHiRes/HiResDesk_tmp/task_999"),
            "/MyHiRes/HiResDesk_tmp/task_999"
        );

        // Once OAuth access_token (or refresh_token) is present, switches to `/apps/MyHiRes` sandbox
        db.set_secret(SECRET_BAIDU_ACCESS_TOKEN, "oauth_tok_abc")
            .unwrap();
        assert!(client.has_oauth_credentials());
        assert_eq!(client.app_cloud_root(), "/apps/MyHiRes");
        assert_eq!(
            client.normalize_cloud_temp_path("/apps/MyHiRes/HiResDesk_tmp/task_999"),
            "/apps/MyHiRes/HiResDesk_tmp/task_999"
        );

        // Refresh-token-only state also counts as OAuth-configured
        db.delete_secret(SECRET_BAIDU_ACCESS_TOKEN).unwrap();
        db.set_secret(SECRET_BAIDU_REFRESH_TOKEN, "refresh_tok_xyz")
            .unwrap();
        assert!(client.has_oauth_credentials());
        assert_eq!(client.app_cloud_root(), "/apps/MyHiRes");
    }
}
