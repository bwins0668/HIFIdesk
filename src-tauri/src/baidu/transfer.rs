use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use chrono::Utc;
use md5::{Digest, Md5};
use once_cell::sync::Lazy;
use regex::Regex;
use reqwest::header::{
    HeaderMap, HeaderValue, ACCEPT, CONTENT_TYPE, COOKIE, RANGE, REFERER, SET_COOKIE, USER_AGENT,
};
use reqwest::{Client, StatusCode};
use serde_json::Value;
use tauri::webview::PageLoadEvent;
use tauri::{AppHandle, Emitter, Manager, WebviewUrl, WebviewWindow, WebviewWindowBuilder};
use tokio::sync::mpsc;
use tracing::{debug, info, warn};
use url::Url;
use uuid::Uuid;

use crate::baidu::oauth::{
    BaiduFileEntry, BaiduOAuthClient, OOB_REDIRECT_URI, SECRET_BAIDU_WEB_BDUSS,
};
use crate::db::Database;
use crate::error::{AppError, AppResult};
use crate::models::{BaiduAuthStatus, BaiduShareFileEntry, BaiduSharePreview};
use crate::pipeline::downloader::{build_dlink_url, TaskControl, BAIDU_DLINK_USER_AGENT};

pub const BAIDU_LOGIN_WINDOW_LABEL: &str = "baidu-web-login";
pub const BAIDU_ONE_CLICK_WINDOW_LABEL: &str = "baidu-one-click-auth";
pub const BAIDU_TRANSFER_WINDOW_LABEL: &str = "baidu-share-transfer";
const BRIDGE_SENTINEL_HOST: &str = "hiresdesk.internal";
const WARM_ORIGIN_URL: &str = "https://pan.baidu.com/robots.txt";

const DESKTOP_CHROME_UA: &str =
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

const AUTO_TRANSFER_TIMEOUT: Duration = Duration::from_secs(75);
const INTERACTIVE_CAPTCHA_TIMEOUT: Duration = Duration::from_secs(300);

const COOKIE_CACHE_TTL: Duration = Duration::from_secs(5 * 60);
const BDSTOKEN_CACHE_TTL: Duration = Duration::from_secs(10 * 60);
const SHARE_PREVIEW_CACHE_TTL: Duration = Duration::from_secs(5 * 60);
const CLOUD_STREAM_CACHE_TTL: Duration = Duration::from_secs(20 * 60);
const STREAM_CLEANUP_INTERVAL: Duration = Duration::from_secs(5 * 60);
const MAX_SHARE_LIST_DEPTH: usize = 3;
const MAX_SHARE_PREVIEW_FILES: usize = 1000;
const MAX_SHARE_META_CACHE_ENTRIES: usize = 128;
const MAX_PAN_API_TEXT_BYTES: usize = 8 * 1024 * 1024;

static SHAREID_RE: Lazy<Option<Regex>> =
    Lazy::new(|| Regex::new(r#""shareid"\s*:\s*"?(\d+)"?"#).ok());
static SHARE_UK_ONLY_RE: Lazy<Option<Regex>> =
    Lazy::new(|| Regex::new(r#""(?:share_uk|SHARE_UK)"\s*:\s*"?([1-9]\d*)"?"#).ok());
static LEGACY_UK_RE: Lazy<Option<Regex>> =
    Lazy::new(|| Regex::new(r#""uk"\s*:\s*"?([1-9]\d*)"?"#).ok());
static BDSTOKEN_RE: Lazy<Option<Regex>> =
    Lazy::new(|| Regex::new(r#""bdstoken"\s*:\s*"([a-fA-F0-9]{16,64})""#).ok());
static LOCALS_DATA_SCRIPT_OPEN_RE: Lazy<Option<Regex>> = Lazy::new(|| {
    Regex::new(r#"(?is)<script\b[^>]*\sid\s*=\s*(?:"locals-data"|'locals-data')[^>]*>"#).ok()
});
static SCRIPT_CLOSE_RE: Lazy<Option<Regex>> =
    Lazy::new(|| Regex::new(r"(?i)</script\s*>").ok());
static SPLIT_ARCHIVE_RE: Lazy<Option<Regex>> = Lazy::new(|| {
    Regex::new(r"(?i)(?:\.part\d+\.rar|\.(?:7z|zip|rar)\.\d{3}|\.z\d{2,3}|\.r\d{2,3})$").ok()
});

/// Dedicated pure-Rust HTTP client for `pan.baidu.com` web share APIs.
/// Does NOT attach a global cookie jar so concurrent share previews/transfers never cross-contaminate
/// per-share `BDCLND` cookies.
static PAN_WEB_HTTP: Lazy<Client> = Lazy::new(|| {
    Client::builder()
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(30))
        .tcp_nodelay(true)
        .tcp_keepalive(Duration::from_secs(30))
        .pool_max_idle_per_host(16)
        .gzip(true)
        .deflate(true)
        .redirect(reqwest::redirect::Policy::limited(6))
        .build()
        .unwrap_or_else(|_| Client::new())
});

#[derive(Debug, Clone)]
struct CachedWebCookies {
    cookies: HashMap<String, String>,
    bduss_key: String,
    fetched_at: Instant,
}

#[derive(Debug, Clone)]
struct CachedBdstoken {
    token: String,
    bduss_key: String,
    fetched_at: Instant,
}

#[derive(Debug, Clone)]
struct RawShareEntry {
    fs_id: u64,
    filename: String,
    path: String,
    size: u64,
    is_dir: bool,
}

#[derive(Debug, Clone)]
struct CachedShareMeta {
    share_id: String,
    uk: String,
    surl: String,
    share_path: String,
    randsk: Option<String>,
    root_entries: Vec<RawShareEntry>,
    cached_at: Instant,
}

#[derive(Debug, Clone)]
struct CachedSharePreview {
    preview: BaiduSharePreview,
    cached_at: Instant,
}

#[derive(Debug, Clone)]
struct CachedCloudStream {
    final_url: String,
    filename: String,
    cloud_dir: String,
    cached_at: Instant,
}

static WEB_COOKIE_CACHE: Lazy<RwLock<Option<CachedWebCookies>>> = Lazy::new(|| RwLock::new(None));
static PERSISTED_BDUSS_KEY: Lazy<RwLock<Option<String>>> = Lazy::new(|| RwLock::new(None));
static BDSTOKEN_CACHE: Lazy<RwLock<Option<CachedBdstoken>>> = Lazy::new(|| RwLock::new(None));
static SHARE_META_CACHE: Lazy<RwLock<HashMap<(String, String), CachedShareMeta>>> =
    Lazy::new(|| RwLock::new(HashMap::new()));
static SHARE_PREVIEW_CACHE: Lazy<RwLock<HashMap<(String, String), CachedSharePreview>>> =
    Lazy::new(|| RwLock::new(HashMap::new()));
static CLOUD_STREAM_CACHE: Lazy<RwLock<HashMap<(String, u64), CachedCloudStream>>> =
    Lazy::new(|| RwLock::new(HashMap::new()));
static LAST_STREAM_CLEANUP: Lazy<Mutex<Option<Instant>>> = Lazy::new(|| Mutex::new(None));

#[derive(Debug, Clone)]
pub enum TransferOutcome {
    Transferred {
        cloud_dir: String,
        files: Vec<BaiduFileEntry>,
        total_bytes: u64,
    },
    NeedBaiduLogin,
    Paused,
    Cancelled,
}

#[derive(Debug)]
enum FastHttpError {
    NeedLogin(String),
    NeedCaptcha(String),
    FallbackDom(String),
    Fatal(AppError),
}

#[derive(Debug, Clone)]
enum BridgeEvent {
    OriginReady,
    NeedLogin,
    NeedCaptcha(String),
    FallbackDom(String),
    Transferred,
    FatalError(String),
    TransferError(String),
    PwdSubmitted,
}

/// Global sink routing sentinel navigations from the persistent pre-warmed
/// `baidu-share-transfer` WebView2 window to whichever transfer task is currently active.
static ACTIVE_BRIDGE_SINK: Lazy<Mutex<Option<(String, mpsc::UnboundedSender<BridgeEvent>)>>> =
    Lazy::new(|| Mutex::new(None));

/// Optional DOM fallback script evaluated on `PageLoadEvent::Finished` only when the
/// pure-Rust fast-path explicitly falls back to interactive DOM verification.
static ACTIVE_DOM_FALLBACK_SCRIPT: Lazy<Mutex<Option<String>>> = Lazy::new(|| Mutex::new(None));

/// Serialize concurrent WebView2 DOM fallback usage so two simultaneous tasks don't fight
/// over the same hidden WebView2 window.
static TRANSFER_BRIDGE_LOCK: Lazy<tokio::sync::Mutex<()>> =
    Lazy::new(|| tokio::sync::Mutex::new(()));

struct BridgeGuard;

impl Drop for BridgeGuard {
    fn drop(&mut self) {
        if let Ok(mut sink) = ACTIVE_BRIDGE_SINK.lock() {
            *sink = None;
        }
        if let Ok(mut dom) = ACTIVE_DOM_FALLBACK_SCRIPT.lock() {
            *dom = None;
        }
    }
}

/// Invalidate cached official Baidu web cookies and `bdstoken` (called on re-login or expiry).
pub fn invalidate_web_cookie_cache() {
    if let Ok(mut g) = WEB_COOKIE_CACHE.write() {
        *g = None;
    }
    if let Ok(mut g) = BDSTOKEN_CACHE.write() {
        *g = None;
    }
}

/// Clear all in-memory Baidu web caches (called on `disconnect()`).
pub fn invalidate_all_web_caches() {
    invalidate_web_cookie_cache();
    if let Ok(mut g) = PERSISTED_BDUSS_KEY.write() {
        *g = None;
    }
    if let Ok(mut g) = SHARE_META_CACHE.write() {
        g.clear();
    }
    if let Ok(mut g) = SHARE_PREVIEW_CACHE.write() {
        g.clear();
    }
    if let Ok(mut g) = CLOUD_STREAM_CACHE.write() {
        g.clear();
    }
}

/// Persistent WebView2 profile directory under `%LOCALAPPDATA%\HiResDesk\webview_baidu`
/// so the user's official Baidu web session persists across app restarts.
pub fn baidu_webview_profile_dir() -> PathBuf {
    let dir = Database::default_data_dir().join("webview_baidu");
    let _ = std::fs::create_dir_all(&dir);
    dir
}

/// Normalize a Baidu share URL, canonicalize `yun.baidu.com` -> `pan.baidu.com` for same-origin
/// cookie compatibility, and attach `?pwd=XXXX` when provided and absent.
pub fn normalize_share_url(share_url: &str, pwd: Option<&str>) -> AppResult<Url> {
    let trimmed = share_url.trim();
    if trimmed.is_empty() {
        return Err(AppError::InvalidInput("百度网盘分享链接不能为空".to_string()));
    }
    let mut url = Url::parse(trimmed).map_err(|e| {
        AppError::InvalidInput(format!("无效的百度网盘分享链接 ({trimmed}): {e}"))
    })?;

    let host = url.host_str().unwrap_or_default().to_ascii_lowercase();
    if !(host == "baidu.com" || host.ends_with(".baidu.com")) {
        return Err(AppError::SecurityViolation(format!(
            "仅允许访问官方百度网盘域名 (pan.baidu.com / yun.baidu.com)，拒绝: {host}"
        )));
    }

    if host == "yun.baidu.com" {
        let _ = url.set_host(Some("pan.baidu.com"));
    }

    if let Some(code) = pwd.map(str::trim).filter(|s| !s.is_empty()) {
        let has_pwd = url.query_pairs().any(|(k, _)| k.eq_ignore_ascii_case("pwd"));
        if !has_pwd {
            url.query_pairs_mut().append_pair("pwd", code);
        }
    }

    Ok(url)
}

/// Extract `(surl_for_verify, share_page_path)` from a normalized Baidu share URL.
/// - `https://pan.baidu.com/s/1AbCdEf?pwd=hifi` -> `("AbCdEf", "/s/1AbCdEf")`
/// - `https://pan.baidu.com/share/init?surl=AbCdEf&pwd=hifi` -> `("AbCdEf", "/s/1AbCdEf")`
pub fn extract_share_tokens(url: &Url) -> Option<(String, String)> {
    let path = url.path();
    if let Some(rest) = path.strip_prefix("/s/") {
        let seg = rest.split('/').next().unwrap_or("").trim();
        if !seg.is_empty() {
            let surl = seg
                .strip_prefix('1')
                .filter(|s| !s.is_empty())
                .unwrap_or(seg)
                .to_string();
            return Some((surl, format!("/s/{seg}")));
        }
    }

    for (k, v) in url.query_pairs() {
        if k.eq_ignore_ascii_case("surl") {
            let clean = v.trim();
            if !clean.is_empty() {
                let short_seg = if clean.starts_with('1') && clean.len() > 20 {
                    clean.to_string()
                } else {
                    format!("1{clean}")
                };
                return Some((clean.to_string(), format!("/s/{short_seg}")));
            }
        }
    }

    None
}

fn extract_clean_pwd(target_url: &Url, pwd: Option<&str>) -> String {
    pwd.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| {
            target_url
                .query_pairs()
                .find(|(k, _)| k.eq_ignore_ascii_case("pwd"))
                .map(|(_, v)| v.trim().to_string())
                .filter(|s| !s.is_empty())
        })
        .unwrap_or_default()
}

fn canonical_share_cache_key(target_url: &Url, pwd_clean: &str) -> (String, String) {
    let base = if let Some((_, share_path)) = extract_share_tokens(target_url) {
        format!("https://pan.baidu.com{share_path}")
    } else {
        let mut stripped = target_url.clone();
        stripped.set_fragment(None);
        stripped.to_string()
    };
    (base, pwd_clean.to_string())
}

fn is_authenticated_baidu_disk_url(url: &Url) -> bool {
    let host = url.host_str().unwrap_or_default().to_ascii_lowercase();
    let path = url.path();
    (host == "pan.baidu.com" || host == "yun.baidu.com")
        && (path.starts_with("/disk/") || path.starts_with("/disk/main") || path.starts_with("/disk/home"))
}

fn has_baidu_bduss_cookie(win: &WebviewWindow) -> bool {
    let Ok(pan_url) = Url::parse("https://pan.baidu.com/") else {
        return false;
    };
    if let Ok(cookies) = win.cookies_for_url(pan_url) {
        return cookies
            .iter()
            .any(|c| (c.name() == "BDUSS" || c.name() == "BDUSS_BFESS") && !c.value().is_empty());
    }
    false
}

fn raw_bduss_from_map(cookies: &HashMap<String, String>) -> Option<String> {
    cookies
        .get("BDUSS")
        .or_else(|| cookies.get("BDUSS_BFESS"))
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn bduss_key_from_map(cookies: &HashMap<String, String>) -> Option<String> {
    raw_bduss_from_map(cookies).map(|v| {
        let mut hasher = Md5::new();
        hasher.update(v.as_bytes());
        hex::encode(hasher.finalize())
    })
}

fn persist_bduss_to_db_if_changed(db: &Database, cookies: &HashMap<String, String>, bduss_key: &str) {
    let Some(bduss) = raw_bduss_from_map(cookies) else {
        return;
    };
    if let Ok(guard) = PERSISTED_BDUSS_KEY.read() {
        if guard.as_deref() == Some(bduss_key) {
            return;
        }
    }
    if db.set_secret(SECRET_BAIDU_WEB_BDUSS, &bduss).is_ok() {
        if let Ok(mut guard) = PERSISTED_BDUSS_KEY.write() {
            *guard = Some(bduss_key.to_string());
        }
    }
}

/// Resolve the user's SVIP `BDUSS` cookie with 0ms in-memory cache lookup:
/// 1. Check `WEB_COOKIE_CACHE` first;
/// 2. Else if `app_handle` is `Some`, call `load_baidu_web_cookies(app_handle, false)` and persist
///    `BDUSS`/`BDUSS_BFESS` to `db.set_secret(SECRET_BAIDU_WEB_BDUSS, ...)`;
/// 3. Else fall back to `db.get_secret(SECRET_BAIDU_WEB_BDUSS)`.
pub async fn resolve_svip_bduss(app_handle: Option<&AppHandle>, db: &Database) -> Option<String> {
    if let Ok(guard) = WEB_COOKIE_CACHE.read() {
        if let Some(ref cached) = *guard {
            if cached.fetched_at.elapsed() < COOKIE_CACHE_TTL && !cached.bduss_key.is_empty() {
                if let Some(bduss) = raw_bduss_from_map(&cached.cookies) {
                    let cookies_clone = cached.cookies.clone();
                    let key_clone = cached.bduss_key.clone();
                    drop(guard);
                    persist_bduss_to_db_if_changed(db, &cookies_clone, &key_clone);
                    return Some(bduss);
                }
            }
        }
    }

    if let Some(handle) = app_handle {
        if let Some((map, key)) = load_baidu_web_cookies(handle, false).await {
            if let Some(bduss) = raw_bduss_from_map(&map) {
                persist_bduss_to_db_if_changed(db, &map, &key);
                return Some(bduss);
            }
        }
    }

    db.get_secret(SECRET_BAIDU_WEB_BDUSS)
        .ok()
        .flatten()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn read_cookies_from_window(win: &WebviewWindow) -> HashMap<String, String> {
    let mut map = HashMap::new();
    if let Ok(pan_url) = Url::parse("https://pan.baidu.com/") {
        if let Ok(list) = win.cookies_for_url(pan_url) {
            for c in list {
                let name = c.name().trim();
                let val = c.value().trim();
                if !name.is_empty() && !val.is_empty() {
                    map.insert(name.to_string(), val.to_string());
                }
            }
        }
    }
    map
}

/// Read the user's official `https://pan.baidu.com/` cookies from the persistent `webview_baidu`
/// WebView2 profile and cache them in memory (5-minute TTL).
async fn load_baidu_web_cookies(
    app_handle: &AppHandle,
    force_reload: bool,
) -> Option<(HashMap<String, String>, String)> {
    if !force_reload {
        if let Ok(guard) = WEB_COOKIE_CACHE.read() {
            if let Some(ref cached) = *guard {
                if cached.fetched_at.elapsed() < COOKIE_CACHE_TTL && !cached.bduss_key.is_empty() {
                    return Some((cached.cookies.clone(), cached.bduss_key.clone()));
                }
            }
        }
    }

    let try_existing = || -> Option<HashMap<String, String>> {
        for label in [
            BAIDU_TRANSFER_WINDOW_LABEL,
            BAIDU_LOGIN_WINDOW_LABEL,
            BAIDU_ONE_CLICK_WINDOW_LABEL,
        ] {
            if let Some(win) = app_handle.get_webview_window(label) {
                let map = read_cookies_from_window(&win);
                if bduss_key_from_map(&map).is_some() {
                    return Some(map);
                }
            }
        }
        None
    };

    if let Some(map) = try_existing() {
        if let Some(key) = bduss_key_from_map(&map) {
            if let Ok(mut guard) = WEB_COOKIE_CACHE.write() {
                *guard = Some(CachedWebCookies {
                    cookies: map.clone(),
                    bduss_key: key.clone(),
                    fetched_at: Instant::now(),
                });
            }
            return Some((map, key));
        }
    }

    // Ensure the hidden pre-warmed window exists so WebView2 exposes the persisted `webview_baidu` jar
    if let Ok(win) = prewarm_baidu_transfer_window(app_handle) {
        for attempt in 0..8 {
            let map = read_cookies_from_window(&win);
            if let Some(key) = bduss_key_from_map(&map) {
                if let Ok(mut guard) = WEB_COOKIE_CACHE.write() {
                    *guard = Some(CachedWebCookies {
                        cookies: map.clone(),
                        bduss_key: key.clone(),
                        fetched_at: Instant::now(),
                    });
                }
                return Some((map, key));
            }
            if attempt < 7 {
                tokio::time::sleep(Duration::from_millis(120)).await;
            }
        }
    }

    None
}

fn format_cookie_header(cookies: &HashMap<String, String>, randsk: Option<&str>) -> String {
    let mut parts: Vec<String> = Vec::with_capacity(cookies.len() + 1);
    for (k, v) in cookies {
        if k.eq_ignore_ascii_case("BDCLND") && randsk.is_some() {
            continue;
        }
        parts.push(format!("{k}={v}"));
    }
    if let Some(r) = randsk.filter(|s| !s.is_empty()) {
        parts.push(format!("BDCLND={r}"));
    }
    parts.join("; ")
}

fn build_pan_headers(
    cookies: &HashMap<String, String>,
    randsk: Option<&str>,
    referer: &str,
) -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(USER_AGENT, HeaderValue::from_static(DESKTOP_CHROME_UA));
    headers.insert(ACCEPT, HeaderValue::from_static("application/json, text/plain, */*"));
    if let Ok(r) = HeaderValue::from_str(referer) {
        headers.insert(REFERER, r);
    }
    let cookie_str = format_cookie_header(cookies, randsk);
    if !cookie_str.is_empty() {
        if let Ok(cv) = HeaderValue::from_str(&cookie_str) {
            headers.insert(COOKIE, cv);
        }
    }
    headers
}

fn extract_bdclnd_from_headers(headers: &HeaderMap) -> Option<String> {
    for val in headers.get_all(SET_COOKIE) {
        if let Ok(s) = val.to_str() {
            if let Some(first) = s.split(';').next() {
                if let Some((k, v)) = first.split_once('=') {
                    if k.trim().eq_ignore_ascii_case("BDCLND") && !v.trim().is_empty() {
                        return Some(v.trim().to_string());
                    }
                }
            }
        }
    }
    None
}

fn normalize_randsk_cookie_value(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.contains('%') {
        trimmed.to_string()
    } else {
        urlencoding::encode(trimmed).into_owned()
    }
}

fn insert_share_meta_into_map(
    map: &mut HashMap<(String, String), CachedShareMeta>,
    cache_key: (String, String),
    meta: CachedShareMeta,
    now: Instant,
    ttl: Duration,
    max_entries: usize,
) {
    map.retain(|_, v| now.saturating_duration_since(v.cached_at) < ttl);
    map.remove(&cache_key);
    while map.len() >= max_entries {
        let Some(oldest_key) = map
            .iter()
            .min_by_key(|(_, v)| v.cached_at)
            .map(|(k, _)| k.clone())
        else {
            break;
        };
        map.remove(&oldest_key);
    }
    map.insert(cache_key, meta);
}

fn cache_share_meta(cache_key: (String, String), meta: CachedShareMeta) {
    if let Ok(mut guard) = SHARE_META_CACHE.write() {
        insert_share_meta_into_map(
            &mut guard,
            cache_key,
            meta,
            Instant::now(),
            SHARE_PREVIEW_CACHE_TTL,
            MAX_SHARE_META_CACHE_ENTRIES,
        );
    }
}

async fn read_bounded_http_text(
    mut resp: reqwest::Response,
    max_bytes: usize,
) -> Result<String, String> {
    if let Some(len) = resp.content_length() {
        if len > max_bytes as u64 {
            return Err(format!(
                "response Content-Length ({len} bytes) exceeds limit ({max_bytes} bytes)"
            ));
        }
    }

    let initial_cap = resp
        .content_length()
        .and_then(|len| usize::try_from(len).ok())
        .map(|len| len.min(max_bytes).min(256 * 1024))
        .unwrap_or(0);
    let mut buf = Vec::with_capacity(initial_cap);

    loop {
        let chunk_opt = tokio::time::timeout(Duration::from_secs(30), resp.chunk())
            .await
            .map_err(|_| "response stream chunk timed out".to_string())?
            .map_err(|e| format!("response stream read error: {e}"))?;
        let Some(chunk) = chunk_opt else {
            break;
        };
        if buf.len().saturating_add(chunk.len()) > max_bytes {
            return Err(format!("response body exceeded limit ({max_bytes} bytes)"));
        }
        buf.extend_from_slice(&chunk);
    }

    Ok(String::from_utf8(buf)
        .unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned()))
}

/// Fetch & cache `bdstoken` for 10 minutes via official `/api/gettemplatevariable`.
async fn fetch_bdstoken_cached(
    cookies: &HashMap<String, String>,
    bduss_key: &str,
) -> Result<String, FastHttpError> {
    if let Ok(guard) = BDSTOKEN_CACHE.read() {
        if let Some(ref cached) = *guard {
            if cached.bduss_key == bduss_key && cached.fetched_at.elapsed() < BDSTOKEN_CACHE_TTL {
                return Ok(cached.token.clone());
            }
        }
    }

    let url = "https://pan.baidu.com/api/gettemplatevariable?fields=%5B%22bdstoken%22%2C%22username%22%5D&channel=chunlei&web=1&app_id=250528&clienttype=0";
    let headers = build_pan_headers(cookies, None, "https://pan.baidu.com/disk/main");

    let resp = PAN_WEB_HTTP
        .get(url)
        .headers(headers)
        .send()
        .await
        .map_err(|e| FastHttpError::FallbackDom(format!("gettemplatevariable failed: {e}")))?;

    let text = read_bounded_http_text(resp, MAX_PAN_API_TEXT_BYTES)
        .await
        .map_err(|e| FastHttpError::FallbackDom(format!("gettemplatevariable read failed: {e}")))?;
    let json: Value = serde_json::from_str(&text)
        .map_err(|e| FastHttpError::FallbackDom(format!("gettemplatevariable json failed: {e}")))?;

    let errno = json.get("errno").and_then(Value::as_i64).unwrap_or(-1);
    if errno == -6 || errno == 110 {
        return Err(FastHttpError::NeedLogin(format!(
            "gettemplatevariable errno={errno}"
        )));
    }
    if errno != 0 {
        return Err(FastHttpError::FallbackDom(format!(
            "gettemplatevariable errno={errno}"
        )));
    }

    let token = json
        .get("result")
        .and_then(|r| r.get("bdstoken"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != "null")
        .ok_or_else(|| FastHttpError::NeedLogin("missing bdstoken in template variable".to_string()))?
        .to_string();

    if let Ok(mut guard) = BDSTOKEN_CACHE.write() {
        *guard = Some(CachedBdstoken {
            token: token.clone(),
            bduss_key: bduss_key.to_string(),
            fetched_at: Instant::now(),
        });
    }

    Ok(token)
}

/// Verify extraction code via pure-Rust HTTP `POST /share/verify` with authentic `Referer` & UA.
/// Returns the `BDCLND` (`randsk`) cookie value.
async fn verify_share_pwd_http(
    surl: &str,
    pwd: &str,
    cookies: &HashMap<String, String>,
) -> Result<String, FastHttpError> {
    async fn post_once(
        candidate_surl: &str,
        pwd: &str,
        cookies: &HashMap<String, String>,
    ) -> Result<(Value, HeaderMap), FastHttpError> {
        let ts_ms = Utc::now().timestamp_millis();
        let url = format!(
            "https://pan.baidu.com/share/verify?surl={}&t={ts_ms}&channel=chunlei&web=1&app_id=250528&clienttype=0",
            urlencoding::encode(candidate_surl)
        );
        let referer = format!(
            "https://pan.baidu.com/share/init?surl={}",
            urlencoding::encode(candidate_surl)
        );
        let mut headers = build_pan_headers(cookies, None, &referer);
        headers.insert(
            CONTENT_TYPE,
            HeaderValue::from_static("application/x-www-form-urlencoded; charset=UTF-8"),
        );
        headers.insert(
            "X-Requested-With",
            HeaderValue::from_static("XMLHttpRequest"),
        );

        let body = format!("pwd={}&vcode=&vcode_str=", urlencoding::encode(pwd));
        let resp = PAN_WEB_HTTP
            .post(&url)
            .headers(headers)
            .body(body)
            .send()
            .await
            .map_err(|e| FastHttpError::FallbackDom(format!("share/verify network: {e}")))?;

        let resp_headers = resp.headers().clone();
        let text = read_bounded_http_text(resp, MAX_PAN_API_TEXT_BYTES)
            .await
            .map_err(|e| FastHttpError::FallbackDom(format!("share/verify read: {e}")))?;
        let json: Value = serde_json::from_str(&text)
            .map_err(|e| FastHttpError::FallbackDom(format!("share/verify json: {e}")))?;
        Ok((json, resp_headers))
    }

    let (mut json, mut resp_headers) = post_once(surl, pwd, cookies).await?;
    let mut errno = json.get("errno").and_then(Value::as_i64).unwrap_or(-1);
    if errno == -9 && !surl.starts_with('1') {
        let alt = format!("1{surl}");
        let (j2, h2) = post_once(&alt, pwd, cookies).await?;
        json = j2;
        resp_headers = h2;
        errno = json.get("errno").and_then(Value::as_i64).unwrap_or(-1);
    }

    match errno {
        0 => {
            if let Some(cookie_val) = extract_bdclnd_from_headers(&resp_headers) {
                return Ok(cookie_val);
            }
            if let Some(randsk) = json
                .get("randsk")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
            {
                return Ok(normalize_randsk_cookie_value(randsk));
            }
            Err(FastHttpError::FallbackDom(
                "share/verify succeeded but no randsk/BDCLND returned".to_string(),
            ))
        }
        -12 => Err(FastHttpError::Fatal(AppError::InvalidInput(
            "百度网盘分享提取码不正确 (errno=-12)".to_string(),
        ))),
        -62 | 120 | -19 => Err(FastHttpError::NeedCaptcha(format!(
            "share/verify captcha errno={errno}"
        ))),
        -9 | 105 | 115 => Err(FastHttpError::Fatal(AppError::NotFound(
            "该百度网盘分享链接无效、已过期或已被取消".to_string(),
        ))),
        other => {
            if json.get("vcode").is_some() {
                Err(FastHttpError::NeedCaptcha(format!(
                    "share/verify vcode errno={other}"
                )))
            } else {
                Err(FastHttpError::FallbackDom(format!(
                    "share/verify errno={other}"
                )))
            }
        }
    }
}

/// Extract SSR share metadata JSON from Baidu share HTML, trying in order:
/// 1. `<script id="locals-data" type="application/json">...</script>` (Baidu v2 `disk-share-v2`)
/// 2. `locals.mset({...})`
/// 3. `yunData.setData({...})`
pub fn extract_share_ssr_json(html: &str) -> Option<Value> {
    if let (Some(open_re), Some(close_re)) = (
        LOCALS_DATA_SCRIPT_OPEN_RE.as_ref(),
        SCRIPT_CLOSE_RE.as_ref(),
    ) {
        for open_match in open_re.find_iter(html) {
            let rest = &html[open_match.end()..];
            if let Some(close_match) = close_re.find(rest) {
                let payload = rest[..close_match.start()].trim();
                if !payload.is_empty() {
                    if let Ok(val) = serde_json::from_str::<Value>(payload) {
                        return Some(val);
                    }
                }
            }
        }
    }

    extract_embedded_json_object(html, "locals.mset(")
        .or_else(|| extract_embedded_json_object(html, "yunData.setData("))
}

/// Extract the sharer's `uk` strictly preferring `share_uk` / `SHARE_UK`.
/// Falls back to `uk` ONLY when both `share_uk` and `SHARE_UK` keys are completely absent
/// AND `uk` is a non-zero positive integer.
fn extract_sharer_uk_from_ssr_json(mset: &Value) -> Option<String> {
    let has_share_uk_key = mset.get("share_uk").is_some() || mset.get("SHARE_UK").is_some();
    if let Some(uk) = mset
        .get("share_uk")
        .and_then(value_as_string_id)
        .or_else(|| mset.get("SHARE_UK").and_then(value_as_string_id))
    {
        return Some(uk);
    }
    if !has_share_uk_key {
        if let Some(uk_val) = mset.get("uk") {
            let parsed = uk_val
                .as_u64()
                .filter(|&n| n > 0)
                .or_else(|| {
                    uk_val
                        .as_i64()
                        .and_then(|n| u64::try_from(n).ok())
                        .filter(|&n| n > 0)
                })
                .or_else(|| {
                    uk_val
                        .as_str()
                        .and_then(|s| s.trim().parse::<u64>().ok())
                        .filter(|&n| n > 0)
                });
            if let Some(n) = parsed {
                return Some(n.to_string());
            }
        }
    }
    None
}

fn shorturl_with_leading_one(surl: &str) -> String {
    let trimmed = surl.trim();
    let without_1 = trimmed
        .strip_prefix('1')
        .filter(|s| !s.is_empty())
        .unwrap_or(trimmed);
    format!("1{without_1}")
}

/// Extract balanced JSON object passed to `locals.mset({...})` or `yunData.setData({...})`.
pub fn extract_embedded_json_object(html: &str, marker: &str) -> Option<Value> {
    let idx = html.find(marker)?;
    let rest = &html[idx + marker.len()..];
    let brace_rel = rest.find('{')?;
    let bytes = rest.as_bytes();
    let mut depth: i32 = 0;
    let mut in_str = false;
    let mut escaped = false;
    let mut end_rel: Option<usize> = None;

    for (i, &b) in bytes.iter().enumerate().skip(brace_rel) {
        if in_str {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_str = false;
            }
        } else {
            match b {
                b'"' => in_str = true,
                b'{' => depth += 1,
                b'}' => {
                    depth -= 1;
                    if depth == 0 {
                        end_rel = Some(i);
                        break;
                    }
                }
                _ => {}
            }
        }
    }

    let end = end_rel?;
    let slice = &rest[brace_rel..=end];
    serde_json::from_str::<Value>(slice).ok()
}

fn value_as_string_id(v: &Value) -> Option<String> {
    if let Some(s) = v.as_str() {
        let t = s.trim();
        if !t.is_empty() && t != "0" && t != "null" {
            return Some(t.to_string());
        }
    } else if let Some(n) = v.as_u64() {
        if n > 0 {
            return Some(n.to_string());
        }
    } else if let Some(n) = v.as_i64() {
        if n > 0 {
            return Some(n.to_string());
        }
    }
    None
}

fn value_as_u64(v: &Value) -> Option<u64> {
    v.as_u64()
        .or_else(|| v.as_i64().and_then(|n| u64::try_from(n).ok()))
        .or_else(|| v.as_str().and_then(|s| s.trim().parse::<u64>().ok()))
}

fn parse_raw_share_entries(arr: &[Value]) -> Vec<RawShareEntry> {
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let Some(fs_id) = item.get("fs_id").and_then(value_as_u64) else {
            continue;
        };
        let path = item
            .get("path")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let filename = item
            .get("server_filename")
            .or_else(|| item.get("filename"))
            .and_then(Value::as_str)
            .map(str::to_string)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| {
                path.rsplit('/')
                    .next()
                    .unwrap_or("unknown")
                    .to_string()
            });
        let size = item.get("size").and_then(value_as_u64).unwrap_or(0);
        let is_dir = item.get("isdir").and_then(value_as_u64).unwrap_or(0) != 0;
        out.push(RawShareEntry {
            fs_id,
            filename,
            path,
            size,
            is_dir,
        });
    }
    out
}

/// Fetch one page of a Baidu share folder via `GET /share/list`.
#[allow(clippy::too_many_arguments)]
async fn fetch_share_list_page_http(
    share_id: &str,
    uk: &str,
    surl: &str,
    share_path: &str,
    dir: Option<&str>,
    page: usize,
    cookies: &HashMap<String, String>,
    randsk: Option<&str>,
) -> Result<Vec<RawShareEntry>, FastHttpError> {
    let ts_ms = Utc::now().timestamp_millis();
    let shorturl = shorturl_with_leading_one(surl);
    let mut url = format!(
        "https://pan.baidu.com/share/list?uk={}&shareid={}&shorturl={}&order=name&desc=0&showempty=0&web=1&page={page}&num=200&t={ts_ms}&channel=chunlei&app_id=250528&clienttype=0",
        urlencoding::encode(uk),
        urlencoding::encode(share_id),
        urlencoding::encode(&shorturl),
    );
    if let Some(r) = randsk.map(str::trim).filter(|s| !s.is_empty()) {
        let decoded = urlencoding::decode(r).unwrap_or(std::borrow::Cow::Borrowed(r));
        url.push_str("&sekey=");
        url.push_str(&urlencoding::encode(decoded.as_ref()));
    }
    if let Some(d) = dir.filter(|s| !s.is_empty()) {
        url.push_str("&dir=");
        url.push_str(&urlencoding::encode(d));
    } else {
        url.push_str("&root=1");
    }

    let referer = format!("https://pan.baidu.com{share_path}");
    let headers = build_pan_headers(cookies, randsk, &referer);
    let resp = PAN_WEB_HTTP
        .get(&url)
        .headers(headers)
        .send()
        .await
        .map_err(|e| FastHttpError::FallbackDom(format!("share/list network: {e}")))?;

    let text = read_bounded_http_text(resp, MAX_PAN_API_TEXT_BYTES)
        .await
        .map_err(|e| FastHttpError::FallbackDom(format!("share/list read: {e}")))?;
    let json: Value = serde_json::from_str(&text)
        .map_err(|e| FastHttpError::FallbackDom(format!("share/list json: {e}")))?;

    let errno = json.get("errno").and_then(Value::as_i64).unwrap_or(-1);
    match errno {
        0 => {
            let list = json
                .get("list")
                .and_then(Value::as_array)
                .map(|a| parse_raw_share_entries(a))
                .unwrap_or_default();
            Ok(list)
        }
        -6 | 110 => Err(FastHttpError::NeedLogin(format!("share/list errno={errno}"))),
        -62 | 120 => Err(FastHttpError::NeedCaptcha(format!("share/list errno={errno}"))),
        -9 | 105 | 115 => Err(FastHttpError::Fatal(AppError::NotFound(
            "该百度网盘分享链接已失效或不存在".to_string(),
        ))),
        other => Err(FastHttpError::FallbackDom(format!("share/list errno={other}"))),
    }
}

fn parse_share_wxlist_json(text: &str) -> Result<(String, String, Vec<RawShareEntry>), FastHttpError> {
    let json: Value = serde_json::from_str(text)
        .map_err(|e| FastHttpError::FallbackDom(format!("share/wxlist json: {e}")))?;
    let errno = json.get("errno").and_then(Value::as_i64).unwrap_or(-1);
    match errno {
        0 => {
            let data = json.get("data").unwrap_or(&json);
            let share_id = data
                .get("shareid")
                .or_else(|| json.get("shareid"))
                .and_then(value_as_string_id)
                .unwrap_or_default();
            let uk = data
                .get("uk")
                .or_else(|| data.get("share_uk"))
                .or_else(|| json.get("uk"))
                .and_then(value_as_string_id)
                .unwrap_or_default();
            let list = data
                .get("list")
                .or_else(|| json.get("list"))
                .and_then(Value::as_array)
                .map(|a| parse_raw_share_entries(a))
                .unwrap_or_default();
            Ok((share_id, uk, list))
        }
        -12 => Err(FastHttpError::Fatal(AppError::InvalidInput(
            "百度网盘分享提取码不正确 (errno=-12)".to_string(),
        ))),
        -6 | 110 => Err(FastHttpError::NeedLogin(format!(
            "share/wxlist errno={errno}"
        ))),
        -62 | 120 => Err(FastHttpError::NeedCaptcha(format!(
            "share/wxlist errno={errno}"
        ))),
        -9 | 105 | 115 => Err(FastHttpError::Fatal(AppError::NotFound(
            "该百度网盘分享链接已失效或不存在".to_string(),
        ))),
        other => Err(FastHttpError::FallbackDom(format!(
            "share/wxlist errno={other}"
        ))),
    }
}

/// Dual-engine fallback share folder listing via `POST /share/wxlist`.
async fn fetch_share_wxlist_http(
    surl: &str,
    dir: Option<&str>,
    pwd_clean: &str,
    page: usize,
    cookies: &HashMap<String, String>,
    randsk: Option<&str>,
) -> Result<(String, String, Vec<RawShareEntry>), FastHttpError> {
    let url = "https://pan.baidu.com/share/wxlist?channel=weixin&version=2.2.2&clienttype=25&web=1";
    let mut headers = build_pan_headers(cookies, randsk, "https://pan.baidu.com/disk/home");
    headers.insert(
        CONTENT_TYPE,
        HeaderValue::from_static("application/x-www-form-urlencoded; charset=UTF-8"),
    );

    let shorturl = shorturl_with_leading_one(surl);
    let clean_dir = dir.map(str::trim).filter(|s| !s.is_empty() && *s != "/");
    let (dir_param, root_flag) = match clean_dir {
        Some(d) => (d, "0"),
        None => ("/", "1"),
    };

    let body = format!(
        "shorturl={}&dir={}&root={root_flag}&pwd={}&page={page}&num=1000&order=name",
        urlencoding::encode(&shorturl),
        urlencoding::encode(dir_param),
        urlencoding::encode(pwd_clean),
    );

    let resp = PAN_WEB_HTTP
        .post(url)
        .headers(headers)
        .body(body)
        .send()
        .await
        .map_err(|e| FastHttpError::FallbackDom(format!("share/wxlist network: {e}")))?;

    let text = read_bounded_http_text(resp, MAX_PAN_API_TEXT_BYTES)
        .await
        .map_err(|e| FastHttpError::FallbackDom(format!("share/wxlist read: {e}")))?;
    parse_share_wxlist_json(&text)
}

/// Resolve a Baidu share link's `(share_id, uk, randsk, root_entries)` via pure-Rust HTTP
/// with a 5-minute in-memory cache so Preview -> Transfer / Stream hits 0ms metadata lookup!
async fn resolve_share_meta_http(
    target_url: &Url,
    pwd_clean: &str,
    cookies: &HashMap<String, String>,
    bduss_key: Option<&str>,
) -> Result<CachedShareMeta, FastHttpError> {
    let cache_key = canonical_share_cache_key(target_url, pwd_clean);
    if let Ok(guard) = SHARE_META_CACHE.read() {
        if let Some(meta) = guard.get(&cache_key) {
            if meta.cached_at.elapsed() < SHARE_PREVIEW_CACHE_TTL {
                return Ok(meta.clone());
            }
        }
    }

    let Some((surl, share_path)) = extract_share_tokens(target_url) else {
        return Err(FastHttpError::FallbackDom(
            "unsupported share URL format".to_string(),
        ));
    };

    let mut randsk: Option<String> = None;
    let mut verify_fallback = false;
    if !pwd_clean.is_empty() {
        match verify_share_pwd_http(&surl, pwd_clean, cookies).await {
            Ok(verified) => randsk = Some(verified),
            Err(FastHttpError::FallbackDom(reason)) => {
                debug!("share/verify returned FallbackDom ({reason}), will try share/wxlist");
                verify_fallback = true;
            }
            Err(e) => return Err(e),
        }
    }

    if verify_fallback {
        let (wx_sid, wx_uk, wx_entries) =
            fetch_share_wxlist_http(&surl, None, pwd_clean, 1, cookies, randsk.as_deref()).await?;
        if !wx_sid.is_empty() && !wx_uk.is_empty() && !wx_entries.is_empty() {
            let meta = CachedShareMeta {
                share_id: wx_sid,
                uk: wx_uk,
                surl,
                share_path,
                randsk,
                root_entries: wx_entries,
                cached_at: Instant::now(),
            };
            cache_share_meta(cache_key, meta.clone());
            return Ok(meta);
        }
        return Err(FastHttpError::FallbackDom(
            "share/verify and share/wxlist both failed".to_string(),
        ));
    }

    let page_url = format!("https://pan.baidu.com{share_path}");
    let referer = format!(
        "https://pan.baidu.com/share/init?surl={}",
        urlencoding::encode(&surl)
    );
    let headers = build_pan_headers(cookies, randsk.as_deref(), &referer);
    let resp = PAN_WEB_HTTP
        .get(&page_url)
        .headers(headers)
        .send()
        .await
        .map_err(|e| FastHttpError::FallbackDom(format!("GET {share_path} network: {e}")))?;

    let final_url = resp.url().clone();
    if let Some(host) = final_url.host_str() {
        if host.eq_ignore_ascii_case("passport.baidu.com")
            || host.eq_ignore_ascii_case("wappass.baidu.com")
        {
            return Err(FastHttpError::NeedLogin(
                "share page redirected to passport".to_string(),
            ));
        }
    }
    if final_url.path().contains("/share/init") {
        if pwd_clean.is_empty() {
            return Err(FastHttpError::Fatal(AppError::InvalidInput(
                "该百度网盘分享需要提取码，请在专辑详情中补充提取码后重试".to_string(),
            )));
        }
        if let Ok((wx_sid, wx_uk, wx_entries)) =
            fetch_share_wxlist_http(&surl, None, pwd_clean, 1, cookies, randsk.as_deref()).await
        {
            if !wx_sid.is_empty() && !wx_uk.is_empty() && !wx_entries.is_empty() {
                let meta = CachedShareMeta {
                    share_id: wx_sid,
                    uk: wx_uk,
                    surl,
                    share_path,
                    randsk,
                    root_entries: wx_entries,
                    cached_at: Instant::now(),
                };
                cache_share_meta(cache_key, meta.clone());
                return Ok(meta);
            }
        }
        return Err(FastHttpError::FallbackDom(
            "still redirected to /share/init after verify".to_string(),
        ));
    }

    if randsk.is_none() {
        randsk = extract_bdclnd_from_headers(resp.headers());
    }

    let html = read_bounded_http_text(resp, MAX_PAN_API_TEXT_BYTES)
        .await
        .map_err(|e| FastHttpError::FallbackDom(format!("read share html: {e}")))?;

    if html.contains("啊哦，你来晚了")
        || html.contains("分享的文件已经被取消")
        || html.contains("分享的文件已经被删除")
        || html.contains("此链接分享内容可能因为涉及侵权")
    {
        return Err(FastHttpError::Fatal(AppError::NotFound(
            "该百度网盘分享链接已失效或已被取消".to_string(),
        )));
    }

    let mut share_id = String::new();
    let mut uk = String::new();
    let mut root_entries: Vec<RawShareEntry> = Vec::new();
    let mut page_bdstoken: Option<String> = None;

    if let Some(mset) = extract_share_ssr_json(&html) {
        if let Some(sid) = mset
            .get("shareid")
            .or_else(|| mset.get("SHARE_ID"))
            .and_then(value_as_string_id)
        {
            share_id = sid;
        }
        if let Some(u) = extract_sharer_uk_from_ssr_json(&mset) {
            uk = u;
        }
        if let Some(tok) = mset
            .get("bdstoken")
            .or_else(|| mset.get("MYBDSTOKEN"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty() && *s != "null")
        {
            page_bdstoken = Some(tok.to_string());
        }
        if let Some(arr) = mset.get("file_list").and_then(Value::as_array) {
            root_entries = parse_raw_share_entries(arr);
        } else if let Some(arr) = mset
            .get("file_list")
            .and_then(|fl| fl.get("list"))
            .and_then(Value::as_array)
        {
            root_entries = parse_raw_share_entries(arr);
        } else if let Some(arr) = mset.get("FILEINFO").and_then(Value::as_array) {
            root_entries = parse_raw_share_entries(arr);
        }
    }

    // Regex fallbacks if SSR HTML structure changed slightly
    if share_id.is_empty() {
        if let Some(m) = SHAREID_RE
            .as_ref()
            .and_then(|re| re.captures(&html))
            .and_then(|caps| caps.get(1))
        {
            share_id = m.as_str().to_string();
        }
    }
    if uk.is_empty() {
        if let Some(m) = SHARE_UK_ONLY_RE
            .as_ref()
            .and_then(|re| re.captures(&html))
            .and_then(|caps| caps.get(1))
        {
            uk = m.as_str().to_string();
        } else if let Some(m) = LEGACY_UK_RE
            .as_ref()
            .and_then(|re| re.captures(&html))
            .and_then(|caps| caps.get(1))
        {
            uk = m.as_str().to_string();
        }
    }
    if page_bdstoken.is_none() {
        if let Some(m) = BDSTOKEN_RE
            .as_ref()
            .and_then(|re| re.captures(&html))
            .and_then(|caps| caps.get(1))
        {
            page_bdstoken = Some(m.as_str().to_string());
        }
    }

    // Populate bdstoken cache opportunistically when SSR HTML included it
    if let (Some(tok), Some(key)) = (page_bdstoken, bduss_key) {
        if let Ok(mut guard) = BDSTOKEN_CACHE.write() {
            *guard = Some(CachedBdstoken {
                token: tok,
                bduss_key: key.to_string(),
                fetched_at: Instant::now(),
            });
        }
    }

    // Dual-engine fallback: if SSR HTML extraction missed shareid/uk, try `share/wxlist`
    if share_id.is_empty() || uk.is_empty() {
        debug!("SSR HTML missing shareid/uk for {share_path}, falling back to share/wxlist");
        match fetch_share_wxlist_http(&surl, None, pwd_clean, 1, cookies, randsk.as_deref()).await {
            Ok((wx_sid, wx_uk, wx_entries)) => {
                if !wx_sid.is_empty() {
                    share_id = wx_sid;
                }
                if !wx_uk.is_empty() {
                    uk = wx_uk;
                }
                if root_entries.is_empty() {
                    root_entries = wx_entries;
                }
            }
            Err(FastHttpError::Fatal(e)) => return Err(FastHttpError::Fatal(e)),
            Err(FastHttpError::NeedCaptcha(m)) => return Err(FastHttpError::NeedCaptcha(m)),
            Err(e) => {
                debug!("share/wxlist fallback after missing SSR shareid/uk failed: {e:?}");
            }
        }
    }

    if share_id.is_empty() || uk.is_empty() {
        return Err(FastHttpError::FallbackDom(
            "failed to extract shareid/uk from share HTML".to_string(),
        ));
    }

    if root_entries.is_empty() {
        match fetch_share_list_page_http(
            &share_id,
            &uk,
            &surl,
            &share_path,
            None,
            1,
            cookies,
            randsk.as_deref(),
        )
        .await
        {
            Ok(entries) if !entries.is_empty() => {
                root_entries = entries;
            }
            Ok(_) => {
                if let Ok((wx_sid, wx_uk, wx_entries)) =
                    fetch_share_wxlist_http(&surl, None, pwd_clean, 1, cookies, randsk.as_deref())
                        .await
                {
                    if !wx_sid.is_empty() {
                        share_id = wx_sid;
                    }
                    if !wx_uk.is_empty() {
                        uk = wx_uk;
                    }
                    root_entries = wx_entries;
                }
            }
            Err(FastHttpError::FallbackDom(reason)) => {
                warn!("share/list failed ({reason}), falling back to share/wxlist");
                let (wx_sid, wx_uk, wx_entries) =
                    fetch_share_wxlist_http(&surl, None, pwd_clean, 1, cookies, randsk.as_deref())
                        .await?;
                if !wx_sid.is_empty() {
                    share_id = wx_sid;
                }
                if !wx_uk.is_empty() {
                    uk = wx_uk;
                }
                root_entries = wx_entries;
            }
            Err(other) => return Err(other),
        }
    }

    if root_entries.is_empty() {
        return Err(FastHttpError::FallbackDom(
            "share root file_list is empty".to_string(),
        ));
    }

    let meta = CachedShareMeta {
        share_id,
        uk,
        surl,
        share_path,
        randsk,
        root_entries,
        cached_at: Instant::now(),
    };

    cache_share_meta(cache_key, meta.clone());

    Ok(meta)
}

pub fn classify_share_file(filename: &str, is_dir: bool) -> (bool, bool, String) {
    if is_dir {
        return (false, false, "DIR".to_string());
    }

    let lower = filename.to_ascii_lowercase();
    let ext = lower
        .rsplit_once('.')
        .map(|(_, e)| e)
        .unwrap_or("");

    let is_audio = matches!(
        ext,
        "flac" | "wav" | "dsf" | "dff" | "ape" | "alac" | "m4a" | "mp3" | "wv" | "ogg" | "opus"
            | "aiff" | "aif" | "aac"
    );

    let is_archive = matches!(ext, "7z" | "zip" | "rar" | "tar" | "gz" | "bz2" | "xz")
        || SPLIT_ARCHIVE_RE
            .as_ref()
            .is_some_and(|re| re.is_match(&lower));

    let format_label = if lower.contains(".part") && lower.ends_with(".rar") {
        "RAR".to_string()
    } else if ext == "iso" {
        "SACD ISO".to_string()
    } else if !ext.is_empty() && ext.len() <= 8 {
        ext.to_ascii_uppercase()
    } else {
        "FILE".to_string()
    };

    (is_audio, is_archive, format_label)
}

/// Pure-Rust HTTP share file tree preview (zero transfer required):
/// Resolves `shareid`/`uk` + root listing, recursively expands subdirectories up to 3 levels via
/// `GET /share/list`, classifies every file (`is_audio`, `is_archive`, `format_label`), and caches
/// the result for 5 minutes.
pub async fn list_share_files_http(
    app_handle: &AppHandle,
    share_url: &str,
    pwd: Option<&str>,
) -> AppResult<BaiduSharePreview> {
    let target_url = normalize_share_url(share_url, pwd)?;
    let pwd_clean = extract_clean_pwd(&target_url, pwd);
    let cache_key = canonical_share_cache_key(&target_url, &pwd_clean);

    if let Ok(guard) = SHARE_PREVIEW_CACHE.read() {
        if let Some(cached) = guard.get(&cache_key) {
            if cached.cached_at.elapsed() < SHARE_PREVIEW_CACHE_TTL {
                return Ok(cached.preview.clone());
            }
        }
    }

    let (mut active_cookies, bduss_key_opt) = match load_baidu_web_cookies(app_handle, false).await {
        Some((map, key)) => (map, Some(key)),
        None => (HashMap::new(), None),
    };

    let meta = match resolve_share_meta_http(
        &target_url,
        &pwd_clean,
        &active_cookies,
        bduss_key_opt.as_deref(),
    )
    .await
    {
        Ok(m) => m,
        Err(first_err @ (FastHttpError::NeedLogin(_) | FastHttpError::FallbackDom(_))) => {
            // Retry with refreshed WebView2 cookies first
            invalidate_web_cookie_cache();
            let second_res = if let Some((fresh_cookies, fresh_key)) =
                load_baidu_web_cookies(app_handle, true).await
            {
                active_cookies = fresh_cookies;
                resolve_share_meta_http(
                    &target_url,
                    &pwd_clean,
                    &active_cookies,
                    Some(&fresh_key),
                )
                .await
            } else {
                Err(first_err)
            };

            match second_res {
                Ok(m) => m,
                Err(second_err @ (FastHttpError::NeedLogin(_) | FastHttpError::FallbackDom(_))) => {
                    // For preview-only listing, try once with empty login cookies
                    // (relying solely on verify_share_pwd_http -> BDCLND=randsk + wxlist)
                    if !active_cookies.is_empty() {
                        active_cookies = HashMap::new();
                        resolve_share_meta_http(&target_url, &pwd_clean, &active_cookies, None)
                            .await
                            .map_err(fast_err_to_app_error)?
                    } else {
                        return Err(fast_err_to_app_error(second_err));
                    }
                }
                Err(e) => return Err(fast_err_to_app_error(e)),
            }
        }
        Err(e) => return Err(fast_err_to_app_error(e)),
    };

    let mut files: Vec<BaiduShareFileEntry> = Vec::new();
    let mut dir_queue: VecDeque<(String, usize)> = VecDeque::new();
    let mut visited_dirs: HashSet<String> = HashSet::new();

    for entry in &meta.root_entries {
        if entry.is_dir {
            if visited_dirs.insert(entry.path.clone()) {
                dir_queue.push_back((entry.path.clone(), 1));
            }
        } else {
            let (is_audio, is_archive, format_label) =
                classify_share_file(&entry.filename, false);
            files.push(BaiduShareFileEntry {
                fs_id: entry.fs_id,
                filename: entry.filename.clone(),
                path: entry.path.clone(),
                size: entry.size,
                is_dir: false,
                is_audio,
                is_archive,
                format_label,
            });
        }
    }

    while let Some((dir_path, depth)) = dir_queue.pop_front() {
        if files.len() >= MAX_SHARE_PREVIEW_FILES {
            break;
        }
        let mut page = 1usize;
        loop {
            let (page_entries, page_limit) = match fetch_share_list_page_http(
                &meta.share_id,
                &meta.uk,
                &meta.surl,
                &meta.share_path,
                Some(&dir_path),
                page,
                &active_cookies,
                meta.randsk.as_deref(),
            )
            .await
            {
                Ok(list) => (list, 200usize),
                Err(e) => {
                    warn!(
                        "Expanding share dir {dir_path} via share/list (depth={depth}) failed: {e:?}; falling back to share/wxlist"
                    );
                    match fetch_share_wxlist_http(
                        &meta.surl,
                        Some(&dir_path),
                        &pwd_clean,
                        page,
                        &active_cookies,
                        meta.randsk.as_deref(),
                    )
                    .await
                    {
                        Ok((_, _, wx_list)) => (wx_list, 1000usize),
                        Err(wx_err) => {
                            warn!(
                                "Expanding share dir {dir_path} via share/wxlist (depth={depth}) failed: {wx_err:?}"
                            );
                            break;
                        }
                    }
                }
            };

            let count = page_entries.len();
            for entry in page_entries {
                if files.len() >= MAX_SHARE_PREVIEW_FILES {
                    break;
                }
                if entry.is_dir {
                    if depth < MAX_SHARE_LIST_DEPTH {
                        if visited_dirs.insert(entry.path.clone()) {
                            dir_queue.push_back((entry.path, depth + 1));
                        }
                    } else {
                        files.push(BaiduShareFileEntry {
                            fs_id: entry.fs_id,
                            filename: entry.filename,
                            path: entry.path,
                            size: 0,
                            is_dir: true,
                            is_audio: false,
                            is_archive: false,
                            format_label: "DIR".to_string(),
                        });
                    }
                } else {
                    let (is_audio, is_archive, format_label) =
                        classify_share_file(&entry.filename, false);
                    files.push(BaiduShareFileEntry {
                        fs_id: entry.fs_id,
                        filename: entry.filename,
                        path: entry.path,
                        size: entry.size,
                        is_dir: false,
                        is_audio,
                        is_archive,
                        format_label,
                    });
                }
            }

            if count < page_limit || files.len() >= MAX_SHARE_PREVIEW_FILES {
                break;
            }
            page += 1;
        }
    }

    files.sort_by(|a, b| {
        a.path
            .to_ascii_lowercase()
            .cmp(&b.path.to_ascii_lowercase())
    });

    let mut audio_count = 0u32;
    let mut archive_count = 0u32;
    let mut total_bytes = 0u64;
    for f in &files {
        if f.is_audio {
            audio_count += 1;
        }
        if f.is_archive {
            archive_count += 1;
        }
        if !f.is_dir {
            total_bytes = total_bytes.saturating_add(f.size);
        }
    }

    let preview = BaiduSharePreview {
        share_url: target_url.to_string(),
        share_id: meta.share_id,
        uk: meta.uk,
        files,
        audio_count,
        archive_count,
        total_bytes,
        has_direct_audio: audio_count > 0,
    };

    if let Ok(mut guard) = SHARE_PREVIEW_CACHE.write() {
        let now = Instant::now();
        guard.retain(|_, v| now.saturating_duration_since(v.cached_at) < SHARE_PREVIEW_CACHE_TTL);
        guard.remove(&cache_key);
        while guard.len() >= MAX_SHARE_META_CACHE_ENTRIES {
            let Some(oldest_key) = guard
                .iter()
                .min_by_key(|(_, v)| v.cached_at)
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            guard.remove(&oldest_key);
        }
        guard.insert(
            cache_key,
            CachedSharePreview {
                preview: preview.clone(),
                cached_at: now,
            },
        );
    }

    Ok(preview)
}

fn fast_err_to_app_error(err: FastHttpError) -> AppError {
    match err {
        FastHttpError::NeedLogin(m) => {
            AppError::BaiduAuthRequired(format!("百度网盘网页会话未登录或已过期 ({m})"))
        }
        FastHttpError::NeedCaptcha(m) => {
            AppError::Network(format!("百度网盘触发安全验证码 ({m})，请稍后重试或通过下载完成验证"))
        }
        FastHttpError::FallbackDom(m) => {
            AppError::Network(format!("解析百度分享文件列表失败: {m}"))
        }
        FastHttpError::Fatal(e) => e,
    }
}

/// Execute the pure-Rust HTTP `POST /share/transfer` call directly.
async fn execute_http_share_transfer(
    share_id: &str,
    uk: &str,
    share_path: &str,
    bdstoken: &str,
    fs_ids: &[u64],
    dest_cloud_dir: &str,
    cookies: &HashMap<String, String>,
    randsk: Option<&str>,
) -> Result<(), FastHttpError> {
    let url = format!(
        "https://pan.baidu.com/share/transfer?shareid={}&from={}&bdstoken={}&channel=chunlei&web=1&app_id=250528&clienttype=0",
        urlencoding::encode(share_id),
        urlencoding::encode(uk),
        urlencoding::encode(bdstoken),
    );
    let referer = format!("https://pan.baidu.com{share_path}");
    let mut headers = build_pan_headers(cookies, randsk, &referer);
    headers.insert(
        CONTENT_TYPE,
        HeaderValue::from_static("application/x-www-form-urlencoded; charset=UTF-8"),
    );
    headers.insert(
        "X-Requested-With",
        HeaderValue::from_static("XMLHttpRequest"),
    );

    let fsidlist_json = serde_json::to_string(fs_ids)
        .map_err(|e| FastHttpError::Fatal(AppError::Parse(e.to_string())))?;
    let body = format!(
        "fsidlist={}&path={}&ondup=newcopy",
        urlencoding::encode(&fsidlist_json),
        urlencoding::encode(dest_cloud_dir),
    );

    let resp = PAN_WEB_HTTP
        .post(&url)
        .headers(headers)
        .body(body)
        .send()
        .await
        .map_err(|e| FastHttpError::FallbackDom(format!("share/transfer network: {e}")))?;

    let text = read_bounded_http_text(resp, MAX_PAN_API_TEXT_BYTES)
        .await
        .map_err(|e| FastHttpError::FallbackDom(format!("share/transfer read: {e}")))?;
    let json: Value = serde_json::from_str(&text)
        .map_err(|e| FastHttpError::FallbackDom(format!("share/transfer json: {e}")))?;

    let errno = json.get("errno").and_then(Value::as_i64).unwrap_or(-1);
    match errno {
        0 | 12 => Ok(()),
        -6 | 110 => Err(FastHttpError::NeedLogin(format!(
            "share/transfer errno={errno}"
        ))),
        -62 | 120 => Err(FastHttpError::NeedCaptcha(format!(
            "share/transfer captcha errno={errno}"
        ))),
        -32 => Err(FastHttpError::Fatal(AppError::DiskSpaceInsufficient {
            required_bytes: 0,
            available_bytes: 0,
        })),
        -9 | 105 | 115 => Err(FastHttpError::Fatal(AppError::NotFound(
            "该百度网盘分享链接已失效或已被取消".to_string(),
        ))),
        other => {
            if json
                .get("show_vcode")
                .and_then(Value::as_i64)
                .unwrap_or(0)
                != 0
            {
                Err(FastHttpError::NeedCaptcha(format!(
                    "share/transfer vcode errno={other}"
                )))
            } else {
                Err(FastHttpError::FallbackDom(format!(
                    "share/transfer errno={other}"
                )))
            }
        }
    }
}

/// Immediately confirm transferred files in `dest_cloud_dir` via `xpan/file?method=list`
/// (0ms initial check with short backoff for eventual consistency).
async fn confirm_transferred_files(
    oauth: &BaiduOAuthClient,
    dest_cloud_dir: &str,
) -> AppResult<Vec<BaiduFileEntry>> {
    let delays_ms = [0u64, 150, 300, 500, 800];
    for &delay in &delays_ms {
        if delay > 0 {
            tokio::time::sleep(Duration::from_millis(delay)).await;
        }
        match oauth.list_dir_recursive(dest_cloud_dir).await {
            Ok(files) if !files.is_empty() => return Ok(files),
            Ok(_) | Err(AppError::NotFound(_)) => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(Vec::new())
}

/// Try the pure-Rust HTTP fast transfer pipeline (overlapping `ensure_cloud_dir` with cookie/token/share resolution).
async fn try_fast_http_transfer(
    app_handle: &AppHandle,
    oauth: &BaiduOAuthClient,
    target_url: &Url,
    pwd_clean: &str,
    dest_cloud_dir: &str,
    selected_fs_ids: Option<&[u64]>,
    dir_parent: &str,
) -> Result<Vec<BaiduFileEntry>, FastHttpError> {
    let mut attempt_reload = false;

    loop {
        let dir_fut = async {
            oauth.ensure_cloud_dir(dir_parent).await?;
            oauth.ensure_cloud_dir(dest_cloud_dir).await
        };

        let prep_fut = async {
            let Some((cookies, bduss_key)) = load_baidu_web_cookies(app_handle, attempt_reload).await
            else {
                return Err(FastHttpError::NeedLogin(
                    "no BDUSS cookie in webview_baidu".to_string(),
                ));
            };
            persist_bduss_to_db_if_changed(oauth.db(), &cookies, &bduss_key);

            let (tok_res, meta_res) = tokio::join!(
                fetch_bdstoken_cached(&cookies, &bduss_key),
                resolve_share_meta_http(target_url, pwd_clean, &cookies, Some(&bduss_key))
            );
            let bdstoken = tok_res?;
            let meta = meta_res?;
            Ok((cookies, bdstoken, meta))
        };

        let (dir_res, prep_res) = tokio::join!(dir_fut, prep_fut);
        dir_res.map_err(FastHttpError::Fatal)?;

        let (cookies, bdstoken, meta) = match prep_res {
            Ok(v) => v,
            Err(FastHttpError::NeedLogin(_)) if !attempt_reload => {
                invalidate_web_cookie_cache();
                attempt_reload = true;
                continue;
            }
            Err(e) => return Err(e),
        };

        let fs_ids: Vec<u64> = match selected_fs_ids {
            Some(ids) if !ids.is_empty() => ids.to_vec(),
            _ => meta.root_entries.iter().map(|e| e.fs_id).collect(),
        };
        if fs_ids.is_empty() {
            return Err(FastHttpError::FallbackDom(
                "no fs_ids available to transfer".to_string(),
            ));
        }

        match execute_http_share_transfer(
            &meta.share_id,
            &meta.uk,
            &meta.share_path,
            &bdstoken,
            &fs_ids,
            dest_cloud_dir,
            &cookies,
            meta.randsk.as_deref(),
        )
        .await
        {
            Ok(()) => {
                let _ = oauth.set_web_session_ready(true);
                let files = confirm_transferred_files(oauth, dest_cloud_dir)
                    .await
                    .map_err(FastHttpError::Fatal)?;
                if !files.is_empty() {
                    return Ok(files);
                }
                return Err(FastHttpError::FallbackDom(
                    "transfer returned 0 but xpan list empty".to_string(),
                ));
            }
            Err(FastHttpError::NeedLogin(_)) if !attempt_reload => {
                invalidate_web_cookie_cache();
                attempt_reload = true;
                continue;
            }
            Err(e) => return Err(e),
        }
    }
}

/// Resolve a Baidu `dlink` 302 redirect once to obtain the real edge CDN URL for streaming.
async fn resolve_dlink_final_cdn_url(
    download_http: &Client,
    oauth: &BaiduOAuthClient,
    dlink: &str,
) -> AppResult<String> {
    let mut token = oauth.ensure_valid_access_token().await?;
    let mut refreshed = false;

    loop {
        let req_url = build_dlink_url(dlink, &token);
        let resp = download_http
            .get(&req_url)
            .header(USER_AGENT, HeaderValue::from_static(BAIDU_DLINK_USER_AGENT))
            .header(RANGE, HeaderValue::from_static("bytes=0-0"))
            .send()
            .await
            .map_err(|e| AppError::Network(format!("解析百度云端音频直链失败: {e}")))?;

        let status = resp.status();
        if status == StatusCode::UNAUTHORIZED && !refreshed {
            token = oauth.refresh_access_token().await?;
            refreshed = true;
            continue;
        }
        if status == StatusCode::PARTIAL_CONTENT || status.is_success() {
            let final_url = resp.url().to_string();
            drop(resp);
            return Ok(final_url);
        }
        return Err(AppError::Network(format!(
            "获取百度云端音频播放直链失败 (HTTP {status})"
        )));
    }
}

/// Asynchronously purge cloud stream temp directories older than 20 minutes without blocking playback.
fn spawn_stale_stream_cleanup(oauth: BaiduOAuthClient) {
    let now = Instant::now();
    let mut should_scan_cloud = false;
    if let Ok(mut guard) = LAST_STREAM_CLEANUP.lock() {
        if guard
            .map(|t| now.duration_since(t) >= STREAM_CLEANUP_INTERVAL)
            .unwrap_or(true)
        {
            *guard = Some(now);
            should_scan_cloud = true;
        }
    }

    let mut expired_dirs: Vec<String> = Vec::new();
    if let Ok(mut cache) = CLOUD_STREAM_CACHE.write() {
        cache.retain(|_, v| {
            if v.cached_at.elapsed() >= CLOUD_STREAM_CACHE_TTL {
                expired_dirs.push(v.cloud_dir.clone());
                false
            } else {
                true
            }
        });
    }

    if expired_dirs.is_empty() && !should_scan_cloud {
        return;
    }

    let fut = async move {
        let mut to_delete: HashSet<String> = expired_dirs.into_iter().collect();

        if should_scan_cloud {
            let stream_parent = format!("{}/HiResDesk_stream", oauth.app_cloud_root());
            if let Ok(entries) = oauth.list_dir_shallow(&stream_parent).await {
                let cutoff = Utc::now()
                    .timestamp()
                    .saturating_sub(CLOUD_STREAM_CACHE_TTL.as_secs() as i64)
                    .max(0) as u64;
                for entry in entries {
                    if entry.server_mtime > 0 && entry.server_mtime < cutoff {
                        to_delete.insert(entry.path);
                    }
                }
            }
        }

        if !to_delete.is_empty() {
            let paths: Vec<String> = to_delete.into_iter().collect();
            debug!("Cleaning {} stale Baidu stream temp dirs", paths.len());
            let _ = oauth.delete_cloud_paths(&paths).await;
        }
    };

    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        handle.spawn(fut);
    } else {
        tauri::async_runtime::spawn(fut);
    }
}

/// Prepare a direct edge CDN streaming URL for a single audio track (`fs_id`) inside a Baidu share:
/// 1. Returns immediately in 0ms if `(share_url, fs_id)` is cached within the last 20 minutes.
/// 2. Otherwise fast-transfers ONLY `[fs_id]` via pure-Rust HTTP to `/apps/<AppDir>/HiResDesk_stream/<hash>/`.
/// 3. Fetches `filemetas(dlink=1)` and pre-resolves the 302 redirect to the final edge CDN URL.
/// 4. Asynchronously cleans up stale stream directories older than 20 minutes.
pub async fn prepare_cloud_stream_url_http(
    app_handle: &AppHandle,
    oauth: &BaiduOAuthClient,
    download_http: &Client,
    share_url: &str,
    pwd: Option<&str>,
    fs_id: u64,
) -> AppResult<(String, String)> {
    let target_url = normalize_share_url(share_url, pwd)?;
    let pwd_clean = extract_clean_pwd(&target_url, pwd);
    let (norm_share, _) = canonical_share_cache_key(&target_url, &pwd_clean);
    let stream_key = (norm_share.clone(), fs_id);

    if let Ok(guard) = CLOUD_STREAM_CACHE.read() {
        if let Some(cached) = guard.get(&stream_key) {
            if cached.cached_at.elapsed() < CLOUD_STREAM_CACHE_TTL {
                spawn_stale_stream_cleanup(oauth.clone());
                return Ok((cached.final_url.clone(), cached.filename.clone()));
            }
        }
    }

    // Ensure OAuth access_token is ready before transferring
    oauth.ensure_valid_access_token().await?;

    let mut hasher = Md5::new();
    hasher.update(format!("{norm_share}:{fs_id}").as_bytes());
    let hash_hex = hex::encode(hasher.finalize());
    let short_hash = &hash_hex[..16];

    let stream_parent = format!("{}/HiResDesk_stream", oauth.app_cloud_root());
    let stream_dir = format!("{stream_parent}/{short_hash}");

    // Fast path: reuse existing cloud file in `stream_dir` if already present from a recent session
    let mut cloud_files = oauth.list_dir_recursive(&stream_dir).await.unwrap_or_default();
    if cloud_files.is_empty() {
        let started = Instant::now();
        cloud_files = try_fast_http_transfer(
            app_handle,
            oauth,
            &target_url,
            &pwd_clean,
            &stream_dir,
            Some(&[fs_id]),
            &stream_parent,
        )
        .await
        .map_err(fast_err_to_app_error)?;
        info!(
            "Cloud stream single-track fast transfer completed in {:?} for fs_id={}",
            started.elapsed(),
            fs_id
        );
    }

    let target_entry = cloud_files
        .into_iter()
        .find(|f| f.isdir == 0)
        .ok_or_else(|| AppError::NotFound("云端转存后未找到可在线播放的音频文件".to_string()))?;

    let metas = oauth.get_file_metas(&[target_entry.fs_id]).await?;
    let (meta, dlink) = metas
        .into_iter()
        .find_map(|mut m| {
            let d = m.dlink.take()?;
            Some((m, d))
        })
        .ok_or_else(|| AppError::NotFound("未获取到该音频文件的播放地址".to_string()))?;

    let filename = if !meta.filename.is_empty() {
        meta.filename
    } else {
        target_entry.server_filename
    };

    let final_stream_url = resolve_dlink_final_cdn_url(download_http, oauth, &dlink).await?;

    if let Ok(mut guard) = CLOUD_STREAM_CACHE.write() {
        guard.insert(
            stream_key,
            CachedCloudStream {
                final_url: final_stream_url.clone(),
                filename: filename.clone(),
                cloud_dir: stream_dir,
                cached_at: Instant::now(),
            },
        );
    }

    spawn_stale_stream_cleanup(oauth.clone());
    Ok((final_stream_url, filename))
}

/// Pre-warm (or retrieve) the persistent hidden WebView2 transfer window parked on
/// `https://pan.baidu.com/robots.txt` (~50 bytes, zero heavy SPA overhead).
pub fn prewarm_baidu_transfer_window(app_handle: &AppHandle) -> AppResult<WebviewWindow> {
    if let Some(existing) = app_handle.get_webview_window(BAIDU_TRANSFER_WINDOW_LABEL) {
        return Ok(existing);
    }

    let profile_dir = baidu_webview_profile_dir();
    let warm_url = Url::parse(WARM_ORIGIN_URL)?;

    let window = WebviewWindowBuilder::new(
        app_handle,
        BAIDU_TRANSFER_WINDOW_LABEL,
        WebviewUrl::External(warm_url),
    )
    .title("百度网盘转存 - HiResDesk")
    .inner_size(1060.0, 740.0)
    .center()
    .data_directory(profile_dir)
    .visible(false)
    .on_navigation(move |nav_url| {
        if nav_url.host_str() == Some(BRIDGE_SENTINEL_HOST) {
            let mut nonce = String::new();
            let mut evt = String::new();
            let mut detail = String::new();
            for (k, v) in nav_url.query_pairs() {
                match k.as_ref() {
                    "nonce" => nonce = v.into_owned(),
                    "event" => evt = v.into_owned(),
                    "detail" => detail = v.into_owned(),
                    _ => {}
                }
            }
            if let Ok(guard) = ACTIVE_BRIDGE_SINK.lock() {
                if let Some((ref expected_nonce, ref tx)) = *guard {
                    if nonce.is_empty() || &nonce == expected_nonce {
                        let mapped = match evt.as_str() {
                            "need_login" => Some(BridgeEvent::NeedLogin),
                            "need_captcha" => Some(BridgeEvent::NeedCaptcha(detail)),
                            "fallback_dom" => Some(BridgeEvent::FallbackDom(detail)),
                            "transferred" => Some(BridgeEvent::Transferred),
                            "fatal_error" => Some(BridgeEvent::FatalError(detail)),
                            "pwd_submitted" => Some(BridgeEvent::PwdSubmitted),
                            "error" => Some(BridgeEvent::TransferError(detail)),
                            _ => None,
                        };
                        if let Some(e) = mapped {
                            let _ = tx.send(e);
                        }
                    }
                }
            }
            return false;
        }

        if let Some(host) = nav_url.host_str() {
            if host.eq_ignore_ascii_case("passport.baidu.com")
                || host.eq_ignore_ascii_case("wappass.baidu.com")
            {
                if let Ok(guard) = ACTIVE_BRIDGE_SINK.lock() {
                    if let Some((_, ref tx)) = *guard {
                        let _ = tx.send(BridgeEvent::NeedLogin);
                    }
                }
            }
        }
        true
    })
    .on_page_load(move |win, payload| {
        if payload.event() != PageLoadEvent::Finished {
            return;
        }
        let loaded_url = payload.url();
        debug!("Baidu transfer WebView2 page loaded: {}", loaded_url.as_str());

        if loaded_url.host_str() == Some("pan.baidu.com") && loaded_url.path() == "/robots.txt" {
            if let Ok(guard) = ACTIVE_BRIDGE_SINK.lock() {
                if let Some((_, ref tx)) = *guard {
                    let _ = tx.send(BridgeEvent::OriginReady);
                }
            }
            return;
        }

        let dom_script = ACTIVE_DOM_FALLBACK_SCRIPT.lock().ok().and_then(|g| g.clone());
        if let Some(script) = dom_script {
            if let Err(e) = win.eval(&script) {
                warn!("Failed to evaluate DOM fallback transfer script: {e}");
            }
        }
    })
    .build()
    .map_err(|e| AppError::Internal(format!("无法打开百度网盘转存窗口: {e}")))?;

    Ok(window)
}

/// Open an embedded Baidu Netdisk login window AND wait until the user finishes signing in
/// (or closes the window), automatically syncing status, refreshing cached web cookies,
/// emitting `"baidu:oauth-updated"`, closing the window upon login, and pre-warming the bridge.
pub async fn open_baidu_login_window_and_wait(
    app_handle: &AppHandle,
    oauth: &BaiduOAuthClient,
) -> AppResult<BaiduAuthStatus> {
    let window = if let Some(existing) = app_handle.get_webview_window(BAIDU_LOGIN_WINDOW_LABEL) {
        let _ = existing.show();
        let _ = existing.unminimize();
        let _ = existing.set_focus();
        existing
    } else {
        let profile_dir = baidu_webview_profile_dir();
        let start_url = Url::parse("https://pan.baidu.com/")?;
        let oauth_nav = oauth.clone();

        let win = WebviewWindowBuilder::new(
            app_handle,
            BAIDU_LOGIN_WINDOW_LABEL,
            WebviewUrl::External(start_url),
        )
        .title("登录百度网盘（登录成功后将自动返回）- HiResDesk")
        .inner_size(1040.0, 740.0)
        .center()
        .data_directory(profile_dir)
        .visible(true)
        .on_navigation(move |url| {
            if is_authenticated_baidu_disk_url(url) {
                let _ = oauth_nav.set_web_session_ready(true);
            }
            true
        })
        .build()
        .map_err(|e| AppError::Internal(format!("无法创建内置百度登录窗口: {e}")))?;

        let _ = win.set_focus();
        win
    };

    let deadline = tokio::time::Instant::now() + Duration::from_secs(300);

    loop {
        tokio::time::sleep(Duration::from_millis(600)).await;

        let Some(win) = app_handle.get_webview_window(BAIDU_LOGIN_WINDOW_LABEL) else {
            break;
        };

        let on_disk = win
            .url()
            .map(|u| is_authenticated_baidu_disk_url(&u))
            .unwrap_or(false);

        if on_disk && has_baidu_bduss_cookie(&win) {
            info!("Baidu WebView2 login verified with active BDUSS session");
            let _ = oauth.set_web_session_ready(true);
            invalidate_web_cookie_cache();
            // Capture fresh cookies immediately before closing the login window
            let map = read_cookies_from_window(&win);
            if let Some(key) = bduss_key_from_map(&map) {
                persist_bduss_to_db_if_changed(oauth.db(), &map, &key);
                if let Ok(mut guard) = WEB_COOKIE_CACHE.write() {
                    *guard = Some(CachedWebCookies {
                        cookies: map,
                        bduss_key: key,
                        fetched_at: Instant::now(),
                    });
                }
            }
            let _ = win.close();
            let _ = prewarm_baidu_transfer_window(app_handle);
            break;
        }

        if tokio::time::Instant::now() >= deadline {
            let _ = window.close();
            break;
        }
    }

    let status = oauth.get_auth_status().await?;
    let _ = app_handle.emit("baidu:oauth-updated", &status);
    Ok(status)
}

/// Unified 1-Click Baidu Connection:
/// Opens Baidu OAuth (`redirect_uri=oob`) inside the persistent `webview_baidu` WebView2 profile!
pub async fn open_baidu_one_click_connect(
    app_handle: &AppHandle,
    oauth: &BaiduOAuthClient,
) -> AppResult<BaiduAuthStatus> {
    let (app_key, _secret_key) = oauth.require_app_credentials()?;
    let auth_url_str = BaiduOAuthClient::build_authorize_url(&app_key, OOB_REDIRECT_URI, None);
    let auth_url = Url::parse(&auth_url_str)?;

    if let Some(old) = app_handle.get_webview_window(BAIDU_ONE_CLICK_WINDOW_LABEL) {
        let _ = old.close();
        tokio::time::sleep(Duration::from_millis(120)).await;
    }

    let (code_tx, mut code_rx) = mpsc::unbounded_channel::<String>();
    let tx_nav = code_tx.clone();
    let profile_dir = baidu_webview_profile_dir();

    let capture_script = format!(
        r#"(function() {{
  try {{
    if (!document.getElementById('hiresdesk-oauth-tip')) {{
      const bar = document.createElement('div');
      bar.id = 'hiresdesk-oauth-tip';
      bar.style.cssText = 'position:fixed;top:0;left:0;right:0;z-index:2147483647;background:#121620;color:#FACC15;border-bottom:1px solid rgba(234,179,8,0.45);padding:8px 14px;font:13px/1.4 sans-serif;text-align:center;';
      bar.textContent = '登录百度账号并完成授权';
      if (document.body) document.body.prepend(bar);
    }}
    function tryGrabCode() {{
      const params = new URLSearchParams(location.search);
      let c = params.get('code') || '';
      if (!c && location.hash) {{
        const hp = new URLSearchParams(location.hash.replace(/^#/, ''));
        c = hp.get('code') || '';
      }}
      if (!c) {{
        const el = document.querySelector('#Verifier, input#Verifier, input[name="Verifier"], .verifier-code, #authorization_code');
        if (el) c = (el.value || el.textContent || '').trim();
      }}
      if (!c && location.pathname.includes('login_success')) {{
        const inputs = document.querySelectorAll('input[type="text"], textarea, pre, code, b');
        for (const node of inputs) {{
          const v = (node.value || node.textContent || '').trim();
          if (/^[A-Za-z0-9._-]{{16,128}}$/.test(v)) {{ c = v; break; }}
        }}
      }}
      if (c && c.length >= 8 && !window.__hiresDeskCodeSent) {{
        window.__hiresDeskCodeSent = true;
        location.href = 'https://{BRIDGE_SENTINEL_HOST}/oauth?code=' + encodeURIComponent(c);
      }}
    }}
    tryGrabCode();
    setInterval(tryGrabCode, 350);
  }} catch (e) {{}}
}})();"#,
        BRIDGE_SENTINEL_HOST = BRIDGE_SENTINEL_HOST
    );

    let window = WebviewWindowBuilder::new(
        app_handle,
        BAIDU_ONE_CLICK_WINDOW_LABEL,
        WebviewUrl::External(auth_url),
    )
    .title("连接百度网盘 - HiResDesk")
    .inner_size(760.0, 680.0)
    .center()
    .data_directory(profile_dir)
    .visible(true)
    .on_navigation(move |nav_url| {
        if nav_url.host_str() == Some(BRIDGE_SENTINEL_HOST) {
            for (k, v) in nav_url.query_pairs() {
                if k == "code" && !v.trim().is_empty() {
                    let _ = tx_nav.send(v.trim().to_string());
                }
            }
            return false;
        }
        if nav_url.path().contains("login_success") {
            for (k, v) in nav_url.query_pairs() {
                if k == "code" && !v.trim().is_empty() {
                    let _ = tx_nav.send(v.trim().to_string());
                }
            }
        }
        true
    })
    .on_page_load(move |win, payload| {
        if payload.event() == PageLoadEvent::Finished {
            let _ = win.eval(&capture_script);
        }
    })
    .build()
    .map_err(|e| AppError::Internal(format!("无法打开百度网盘授权窗口: {e}")))?;

    let _ = window.set_focus();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(300);

    loop {
        tokio::select! {
            Some(code) = code_rx.recv() => {
                info!("Captured Baidu OOB authorization code automatically inside WebView2");
                oauth.exchange_authorization_code(&code, OOB_REDIRECT_URI).await?;
                invalidate_web_cookie_cache();

                if let Some(win) = app_handle.get_webview_window(BAIDU_ONE_CLICK_WINDOW_LABEL) {
                    if !has_baidu_bduss_cookie(&win) {
                        let _ = win.hide();
                        if let Ok(u) = Url::parse(WARM_ORIGIN_URL) {
                            let _ = win.navigate(u);
                            tokio::time::sleep(Duration::from_millis(450)).await;
                        }
                    }
                    let map = read_cookies_from_window(&win);
                    if let Some(key) = bduss_key_from_map(&map) {
                        let _ = oauth.set_web_session_ready(true);
                        persist_bduss_to_db_if_changed(oauth.db(), &map, &key);
                        if let Ok(mut guard) = WEB_COOKIE_CACHE.write() {
                            *guard = Some(CachedWebCookies {
                                cookies: map,
                                bduss_key: key,
                                fetched_at: Instant::now(),
                            });
                        }
                    }
                    let _ = win.close();
                }

                let _ = prewarm_baidu_transfer_window(app_handle);
                break;
            }
            _ = tokio::time::sleep(Duration::from_millis(500)) => {
                if app_handle.get_webview_window(BAIDU_ONE_CLICK_WINDOW_LABEL).is_none() {
                    break;
                }
                if tokio::time::Instant::now() >= deadline {
                    if let Some(win) = app_handle.get_webview_window(BAIDU_ONE_CLICK_WINDOW_LABEL) {
                        let _ = win.close();
                    }
                    break;
                }
            }
        }
    }

    let status = oauth.get_auth_status().await?;
    let _ = app_handle.emit("baidu:oauth-updated", &status);
    Ok(status)
}

/// High-speed Baidu share transfer into `dest_cloud_dir` (`/apps/<app_dir_name>/HiResDesk_tmp/<task_id>`):
/// 1. Priority fast path: Pure-Rust HTTP direct transfer using the user's official `webview_baidu`
///    cookies + cached `bdstoken` + authentic `Referer` & UA, overlapped in parallel with cached
///    quota check & `ensure_cloud_dir` (typically < 400ms, supports `selected_fs_ids` single-track transfer!).
/// 2. Falls back to the embedded WebView2 DOM interactive window ONLY when cookies are missing/expired
///    (`-6`/`110`) or Baidu triggers a CAPTCHA challenge (`-62`/`120`).
#[allow(clippy::too_many_arguments)]
pub async fn transfer_share_to_app_dir<F>(
    app_handle: &AppHandle,
    oauth: &BaiduOAuthClient,
    share_url: &str,
    pwd: Option<&str>,
    dest_cloud_dir: &str,
    selected_fs_ids: Option<&[u64]>,
    is_resume_attempt: bool,
    control: Arc<TaskControl>,
    mut on_status: F,
) -> AppResult<TransferOutcome>
where
    F: FnMut(String),
{
    if control.is_cancelled() {
        return Ok(TransferOutcome::Cancelled);
    }
    if control.is_paused() {
        return Ok(TransferOutcome::Paused);
    }

    let target_url = normalize_share_url(share_url, pwd)?;
    let pwd_clean = extract_clean_pwd(&target_url, pwd);

    if is_resume_attempt {
        if let Ok(existing_files) = oauth.list_dir_recursive(dest_cloud_dir).await {
            if !existing_files.is_empty() {
                let total_bytes: u64 = existing_files.iter().map(|f| f.size).sum();
                info!(
                    "Resumed task reusing {} existing cloud files in {} ({} bytes)",
                    existing_files.len(),
                    dest_cloud_dir,
                    total_bytes
                );
                return Ok(TransferOutcome::Transferred {
                    cloud_dir: dest_cloud_dir.to_string(),
                    files: existing_files,
                    total_bytes,
                });
            }
        }
    }

    let started = Instant::now();
    let track_hint = match selected_fs_ids {
        Some(ids) if !ids.is_empty() => format!("（已选 {} 项）", ids.len()),
        _ => String::new(),
    };
    on_status(format!("正在转存{track_hint}..."));

    let tmp_parent = format!("{}/HiResDesk_tmp", oauth.app_cloud_root());

    // Run cached quota check concurrently with pure-Rust HTTP fast transfer + cloud dir creation
    let (quota_res, fast_res) = tokio::join!(
        oauth.get_quota_cached(Duration::from_secs(300)),
        try_fast_http_transfer(
            app_handle,
            oauth,
            &target_url,
            &pwd_clean,
            dest_cloud_dir,
            selected_fs_ids,
            &tmp_parent,
        )
    );

    match quota_res {
        Ok(quota) => {
            if quota.total > 0 && quota.free < 10 * 1024 * 1024 {
                return Err(AppError::DiskSpaceInsufficient {
                    required_bytes: 10 * 1024 * 1024,
                    available_bytes: quota.free,
                });
            }
        }
        Err(AppError::BaiduAuthRequired(msg)) => {
            return Err(AppError::BaiduAuthRequired(msg));
        }
        Err(e) => {
            debug!("Non-fatal quota check warning: {e}");
        }
    }

    if control.is_cancelled() {
        return Ok(TransferOutcome::Cancelled);
    }
    if control.is_paused() {
        return Ok(TransferOutcome::Paused);
    }

    let fallback_reason = match fast_res {
        Ok(files) => {
            let total_bytes: u64 = files.iter().map(|f| f.size).sum();
            info!(
                "Pure-Rust HTTP transfer succeeded in {:?} at {}: {} files ({} bytes)",
                started.elapsed(),
                dest_cloud_dir,
                files.len(),
                total_bytes
            );
            return Ok(TransferOutcome::Transferred {
                cloud_dir: dest_cloud_dir.to_string(),
                files,
                total_bytes,
            });
        }
        Err(FastHttpError::Fatal(err)) => return Err(err),
        Err(FastHttpError::NeedLogin(reason)) => {
            warn!("Pure-Rust HTTP transfer needs Baidu web login: {reason}");
            let _ = oauth.set_web_session_ready(false);
            on_status("百度网盘内置会话未登录或已过期，请在弹出的窗口登录完成后自动继续".to_string());
            let app_clone = app_handle.clone();
            let oauth_clone = oauth.clone();
            tauri::async_runtime::spawn(async move {
                let _ = open_baidu_login_window_and_wait(&app_clone, &oauth_clone).await;
            });
            return Ok(TransferOutcome::NeedBaiduLogin);
        }
        Err(FastHttpError::NeedCaptcha(reason)) => {
            warn!("Pure-Rust HTTP transfer hit CAPTCHA ({reason}); opening interactive WebView2 fallback");
            (true, reason)
        }
        Err(FastHttpError::FallbackDom(reason)) => {
            warn!("Pure-Rust HTTP transfer requested WebView2 DOM fallback: {reason}");
            (false, reason)
        }
    };

    // Ensure target cloud directory exists before interactive WebView2 DOM fallback
    oauth.ensure_cloud_dir(&tmp_parent).await?;
    oauth.ensure_cloud_dir(dest_cloud_dir).await?;

    let _bridge_lock = TRANSFER_BRIDGE_LOCK.lock().await;

    let (tx, mut rx) = mpsc::unbounded_channel::<BridgeEvent>();
    let nonce = Uuid::new_v4().simple().to_string();
    {
        let mut sink = ACTIVE_BRIDGE_SINK
            .lock()
            .map_err(|_| AppError::Internal("Transfer bridge sink poisoned".to_string()))?;
        *sink = Some((nonce.clone(), tx));
    }
    if let Ok(mut dom) = ACTIVE_DOM_FALLBACK_SCRIPT.lock() {
        *dom = None;
    }
    let _cleanup_guard = BridgeGuard;

    let window = prewarm_baidu_transfer_window(app_handle)?;
    let dom_fallback_script =
        build_dom_fallback_script(&nonce, &pwd_clean, dest_cloud_dir, selected_fs_ids);
    let mut dom_fallback_engaged = false;

    on_status("正在通过内置百度页面完成安全验证与转存...".to_string());
    engage_dom_fallback(
        &window,
        &target_url,
        &dom_fallback_script,
        &mut dom_fallback_engaged,
    );

    let mut interactive_mode = false;
    let mut deadline = Instant::now() + AUTO_TRANSFER_TIMEOUT;
    if fallback_reason.0 {
        interactive_mode = true;
        deadline = Instant::now() + INTERACTIVE_CAPTCHA_TIMEOUT;
        let _ = window.set_title(&format!(
            "请完成安全验证并保存到 {} - HiResDesk",
            dest_cloud_dir
        ));
        let _ = window.show();
        let _ = window.unminimize();
        let _ = window.set_focus();
        on_status(format!(
            "百度网盘触发安全验证（{}），请在弹出的内置窗口完成验证后自动继续",
            fallback_reason.1
        ));
    }

    let mut transfer_signaled = false;
    let mut verify_attempts: u32 = 0;
    let mut next_poll_at = Instant::now() + Duration::from_secs(4);

    let result: AppResult<TransferOutcome> = loop {
        if control.is_cancelled() {
            break Ok(TransferOutcome::Cancelled);
        }
        if control.is_paused() {
            break Ok(TransferOutcome::Paused);
        }

        if (transfer_signaled || interactive_mode || Instant::now() >= next_poll_at)
            && Instant::now() >= next_poll_at
        {
            match oauth.list_dir_recursive(dest_cloud_dir).await {
                Ok(files) if !files.is_empty() => {
                    let total_bytes: u64 = files.iter().map(|f| f.size).sum();
                    let _ = oauth.set_web_session_ready(true);
                    info!(
                        "Verified WebView2 fallback Baidu transfer in {:?} at {}: {} files ({} bytes)",
                        started.elapsed(),
                        dest_cloud_dir,
                        files.len(),
                        total_bytes
                    );
                    break Ok(TransferOutcome::Transferred {
                        cloud_dir: dest_cloud_dir.to_string(),
                        files,
                        total_bytes,
                    });
                }
                Ok(_) | Err(AppError::NotFound(_)) => {
                    verify_attempts += 1;
                    let delay_ms = if transfer_signaled {
                        match verify_attempts {
                            1 => 150,
                            2 => 300,
                            3 => 500,
                            _ => 900,
                        }
                    } else {
                        1500
                    };
                    next_poll_at = Instant::now() + Duration::from_millis(delay_ms);
                }
                Err(AppError::BaiduAuthRequired(m)) => {
                    break Err(AppError::BaiduAuthRequired(m));
                }
                Err(e) => {
                    debug!("Polling xpan list returned transient error: {e}");
                    next_poll_at = Instant::now() + Duration::from_millis(800);
                }
            }
        }

        if Instant::now() >= deadline {
            break Err(AppError::Network(
                "百度网盘自动转存超时：请确认分享链接有效、网盘空间充足，并已在软件内登录百度账号"
                    .to_string(),
            ));
        }

        let until_poll = next_poll_at.saturating_duration_since(Instant::now());
        let until_deadline = deadline.saturating_duration_since(Instant::now());
        let wait_step = until_poll.min(until_deadline).min(Duration::from_millis(400));

        tokio::select! {
            _ = control.notified() => {
                if control.is_cancelled() {
                    break Ok(TransferOutcome::Cancelled);
                }
                if control.is_paused() {
                    break Ok(TransferOutcome::Paused);
                }
            }
            maybe_evt = rx.recv() => {
                match maybe_evt {
                    Some(BridgeEvent::OriginReady) => {}
                    Some(BridgeEvent::FallbackDom(reason)) => {
                        debug!("WebView2 bridge reported DOM fallback: {reason}");
                    }
                    Some(BridgeEvent::NeedLogin) => {
                        let _ = oauth.set_web_session_ready(false);
                        invalidate_web_cookie_cache();
                        let _ = window.hide();
                        on_status("百度网盘内置会话未登录，请在弹出的窗口登录完成后自动继续".to_string());
                        let app_clone = app_handle.clone();
                        let oauth_clone = oauth.clone();
                        tauri::async_runtime::spawn(async move {
                            let _ = open_baidu_login_window_and_wait(&app_clone, &oauth_clone).await;
                        });
                        break Ok(TransferOutcome::NeedBaiduLogin);
                    }
                    Some(BridgeEvent::PwdSubmitted) => {
                        on_status("已自动验证提取码，正在转存专辑文件...".to_string());
                    }
                    Some(BridgeEvent::NeedCaptcha(reason)) => {
                        if !interactive_mode {
                            interactive_mode = true;
                            deadline = Instant::now() + INTERACTIVE_CAPTCHA_TIMEOUT;
                            let _ = window.set_title(&format!(
                                "请完成验证或点击“保存到网盘”至 {} - HiResDesk",
                                dest_cloud_dir
                            ));
                            let _ = window.show();
                            let _ = window.unminimize();
                            let _ = window.set_focus();
                        }
                        let msg = if reason.is_empty() {
                            "百度网盘要求安全验证，请在弹出的内置窗口完成后自动继续".to_string()
                        } else {
                            format!("需要人工确认（{reason}），请在弹出的内置窗口完成操作")
                        };
                        on_status(msg);
                    }
                    Some(BridgeEvent::Transferred) => {
                        transfer_signaled = true;
                        verify_attempts = 0;
                        let _ = oauth.set_web_session_ready(true);
                        on_status("转存已提交，正在获取高速下载直链...".to_string());
                        next_poll_at = Instant::now();
                    }
                    Some(BridgeEvent::FatalError(detail)) => {
                        break Err(AppError::NotFound(format!("百度网盘分享无法转存: {detail}")));
                    }
                    Some(BridgeEvent::TransferError(detail)) => {
                        if detail.contains("失效") || detail.contains("不存在") || detail.contains("expired") || detail.contains("取消") {
                            break Err(AppError::NotFound(format!("百度网盘分享链接无效或已过期: {detail}")));
                        }
                        if !interactive_mode {
                            interactive_mode = true;
                            deadline = Instant::now() + INTERACTIVE_CAPTCHA_TIMEOUT;
                            let _ = window.set_title(&format!(
                                "请在内置窗口将文件保存到 {} - HiResDesk",
                                dest_cloud_dir
                            ));
                            let _ = window.show();
                            let _ = window.set_focus();
                            on_status(format!("自动转存遇到提示（{detail}），请在内置窗口手动确认"));
                        }
                    }
                    None => {}
                }
            }
            _ = tokio::time::sleep(wait_step) => {}
        }
    };

    let _ = window.hide();
    if dom_fallback_engaged {
        if let Ok(warm_url) = Url::parse(WARM_ORIGIN_URL) {
            let _ = window.navigate(warm_url);
        }
    }

    result
}

fn engage_dom_fallback(
    window: &WebviewWindow,
    target_url: &Url,
    dom_script: &str,
    engaged: &mut bool,
) {
    *engaged = true;
    if let Ok(mut guard) = ACTIVE_DOM_FALLBACK_SCRIPT.lock() {
        *guard = Some(dom_script.to_string());
    }
    let _ = window.navigate(target_url.clone());
}

/// Interactive DOM fallback script used only when Baidu requires a CAPTCHA or non-standard flow.
fn build_dom_fallback_script(
    nonce: &str,
    pwd: &str,
    dest_cloud_dir: &str,
    selected_fs_ids: Option<&[u64]>,
) -> String {
    let nonce_json = serde_json::to_string(nonce).unwrap_or_else(|_| "\"\"".to_string());
    let pwd_json = serde_json::to_string(pwd).unwrap_or_else(|_| "\"\"".to_string());
    let dest_json =
        serde_json::to_string(dest_cloud_dir).unwrap_or_else(|_| "\"/apps/HiResDesk\"".to_string());
    let selected_json = match selected_fs_ids {
        Some(ids) if !ids.is_empty() => serde_json::to_string(ids).unwrap_or_else(|_| "[]".to_string()),
        _ => "[]".to_string(),
    };

    format!(
        r#"(function() {{
  if (window.__hiresDeskDomNonce === {nonce_json}) return;
  window.__hiresDeskDomNonce = {nonce_json};

  const NONCE = {nonce_json};
  const PWD = {pwd_json};
  const DEST_DIR = {dest_json};
  const SELECTED_FS_IDS = {selected_json};

  function notifyHost(event, detail) {{
    try {{
      const q = 'nonce=' + encodeURIComponent(NONCE)
        + '&event=' + encodeURIComponent(event)
        + (detail ? '&detail=' + encodeURIComponent(detail) : '');
      window.location.href = 'https://{BRIDGE_SENTINEL_HOST}/bridge?' + q;
    }} catch (e) {{}}
  }}

  function injectBanner(text) {{
    let bar = document.getElementById('hiresdesk-banner');
    if (!bar) {{
      bar = document.createElement('div');
      bar.id = 'hiresdesk-banner';
      bar.style.cssText = 'position:fixed;top:0;left:0;right:0;z-index:2147483647;background:#121620;color:#FACC15;border-bottom:1px solid rgba(234,179,8,0.4);padding:10px 16px;font:14px/1.4 sans-serif;text-align:center;';
      if (document.body) document.body.prepend(bar);
    }}
    bar.textContent = text;
  }}

  function detectExpiredShare() {{
    const txt = (document.body && document.body.innerText) || '';
    if (txt.includes('啊哦，你来晚了') || txt.includes('分享的文件已经被取消') || txt.includes('此链接分享内容可能因为涉及侵权')) {{
      notifyHost('error', '分享链接已失效或被取消');
      return true;
    }}
    return false;
  }}

  function detectCaptchaVisible() {{
    const selectors = ['.vcode-dialog', '#vcode', '.pass-vcode', 'img[src*="genimage"]', '.verify-input'];
    for (const sel of selectors) {{
      const el = document.querySelector(sel);
      if (el && el.offsetParent !== null) return true;
    }}
    return false;
  }}

  async function tryRun() {{
    if (location.hostname.includes('passport.baidu.com') || location.hostname.includes('wappass.baidu.com')) {{
      notifyHost('need_login', 'redirected_to_passport');
      return;
    }}
    if (detectExpiredShare()) return;

    const codeInput = document.querySelector('#accessCode, input[placeholder*="提取码"], input.QKKaIE');
    if (codeInput) {{
      if (PWD) {{
        codeInput.value = PWD;
        codeInput.dispatchEvent(new Event('input', {{ bubbles: true }}));
        codeInput.dispatchEvent(new Event('change', {{ bubbles: true }}));
        const submitBtn = document.querySelector('#submitBtn, a.g-button[title*="提取"], button[type="submit"]');
        if (submitBtn) {{
          notifyHost('pwd_submitted', '');
          setTimeout(() => submitBtn.click(), 60);
          return;
        }}
      }} else {{
        injectBanner('HiResDesk：请在下方输入分享提取码，程序将自动继续转存。');
        notifyHost('need_captcha', '需要输入分享提取码');
        return;
      }}
    }}

    if (detectCaptchaVisible()) {{
      injectBanner('HiResDesk：请完成百度网盘安全验证，完成后将自动继续。');
      notifyHost('need_captcha', '安全验证码');
      return;
    }}

    let bdstoken = '';
    let shareid = '';
    let uk = '';
    let fsids = [];
    let loggedIn = false;

    try {{
      const localsEl = document.getElementById('locals-data');
      if (localsEl && localsEl.textContent) {{
        const ld = JSON.parse(localsEl.textContent);
        if (ld && typeof ld === 'object') {{
          bdstoken = bdstoken || ld.bdstoken || ld.MYBDSTOKEN || '';
          shareid = shareid || String(ld.shareid || ld.SHARE_ID || '');
          const sUk = ld.share_uk || ld.SHARE_UK;
          if (sUk && String(sUk) !== '0') {{
            uk = String(sUk);
          }} else if (!('share_uk' in ld) && !('SHARE_UK' in ld) && ld.uk && String(ld.uk) !== '0') {{
            uk = String(ld.uk);
          }}
          const fl = Array.isArray(ld.file_list)
            ? ld.file_list
            : (ld.file_list && Array.isArray(ld.file_list.list) ? ld.file_list.list : []);
          if (fl.length > 0) {{
            fsids = fl.map(f => f.fs_id).filter(Boolean);
          }}
          if (bdstoken || ld.username || ld.loginstate || (ld.uk && String(ld.uk) !== '0')) {{
            loggedIn = true;
          }}
        }}
      }}
      if (window.locals && typeof window.locals.get === 'function') {{
        bdstoken = bdstoken || window.locals.get('bdstoken') || '';
        shareid = shareid || String(window.locals.get('shareid') || '');
        if (!uk) {{
          const sUk = window.locals.get('share_uk') || window.locals.get('SHARE_UK');
          const legUk = window.locals.get('uk');
          if (sUk && String(sUk) !== '0') {{
            uk = String(sUk);
          }} else if (!sUk && legUk && String(legUk) !== '0') {{
            uk = String(legUk);
          }}
        }}
        if (fsids.length === 0) {{
          const list = window.locals.get('file_list') || [];
          if (Array.isArray(list)) {{
            fsids = list.map(f => f.fs_id).filter(Boolean);
          }}
        }}
        loggedIn = loggedIn || !!bdstoken || !!window.locals.get('username') || !!window.locals.get('loginstate');
      }}
      if ((!shareid || !uk || fsids.length === 0) && window.yunData) {{
        bdstoken = bdstoken || window.yunData.MYBDSTOKEN || window.yunData.BDSTOKEN || '';
        shareid = shareid || String(window.yunData.SHARE_ID || '');
        uk = uk || String(window.yunData.SHARE_UK || '');
        const fl = (window.yunData.FILEINFO && Array.isArray(window.yunData.FILEINFO)) ? window.yunData.FILEINFO : [];
        if (fsids.length === 0 && fl.length > 0) fsids = fl.map(f => f.fs_id).filter(Boolean);
        if (window.yunData.MYUK || bdstoken) loggedIn = true;
      }}
    }} catch (e) {{}}

    if (Array.isArray(SELECTED_FS_IDS) && SELECTED_FS_IDS.length > 0) {{
      fsids = SELECTED_FS_IDS;
    }}

    const loginModal = document.querySelector('#passport-login-pop, .login-main, a.login-btn');
    if (!loggedIn && (loginModal || !bdstoken)) {{
      notifyHost('need_login', 'no_active_session');
      return;
    }}

    if (!bdstoken || !shareid || !uk || fsids.length === 0) {{
      if ((window.__hiresDeskRetry || 0) < 10) {{
        window.__hiresDeskRetry = (window.__hiresDeskRetry || 0) + 1;
        setTimeout(tryRun, 200);
        return;
      }}
      injectBanner('HiResDesk：请在此窗口中点击「保存到网盘」，并选择目录：' + DEST_DIR);
      notifyHost('need_captcha', '请手动点击保存到应用目录');
      return;
    }}

    try {{
      const transferUrl = '/share/transfer?shareid=' + encodeURIComponent(shareid)
        + '&from=' + encodeURIComponent(uk)
        + '&bdstoken=' + encodeURIComponent(bdstoken)
        + '&channel=chunlei&web=1&app_id=250528&clienttype=0';

      const body = 'fsidlist=' + encodeURIComponent(JSON.stringify(fsids))
        + '&path=' + encodeURIComponent(DEST_DIR)
        + '&ondup=newcopy';

      const resp = await fetch(transferUrl, {{
        method: 'POST',
        credentials: 'include',
        headers: {{ 'Content-Type': 'application/x-www-form-urlencoded; charset=UTF-8' }},
        body
      }});
      const data = await resp.json();

      if (data && (data.errno === 0 || data.errno === 12)) {{
        notifyHost('transferred', '');
      }} else if (data && (data.errno === -6 || data.errno === 110)) {{
        notifyHost('need_login', 'session_expired');
      }} else if (data && (data.errno === -62 || data.errno === 120 || data.show_vcode)) {{
        injectBanner('HiResDesk：百度网盘要求安全验证，请在此窗口完成验证并保存到 ' + DEST_DIR);
        notifyHost('need_captcha', '验证码校验 (errno=' + data.errno + ')');
      }} else {{
        injectBanner('HiResDesk：请在此窗口点击「保存到网盘」至目录 ' + DEST_DIR);
        notifyHost('error', 'errno=' + (data ? data.errno : 'unknown'));
      }}
    }} catch (err) {{
      injectBanner('HiResDesk：请在此窗口点击「保存到网盘」至目录 ' + DEST_DIR);
      notifyHost('error', String(err));
    }}
  }}

  setTimeout(tryRun, 80);
}})();"#,
        nonce_json = nonce_json,
        pwd_json = pwd_json,
        dest_json = dest_json,
        selected_json = selected_json,
        BRIDGE_SENTINEL_HOST = BRIDGE_SENTINEL_HOST
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_share_url_accepts_official_baidu_and_appends_pwd() {
        let u = normalize_share_url("https://pan.baidu.com/s/1AbCdEfG", Some("hifi")).unwrap();
        assert_eq!(u.as_str(), "https://pan.baidu.com/s/1AbCdEfG?pwd=hifi");

        let yun = normalize_share_url("https://yun.baidu.com/s/1XyZ999", Some("1234")).unwrap();
        assert_eq!(yun.as_str(), "https://pan.baidu.com/s/1XyZ999?pwd=1234");

        let u2 = normalize_share_url("https://pan.baidu.com/s/1AbCdEfG?pwd=9999", Some("hifi")).unwrap();
        assert_eq!(u2.as_str(), "https://pan.baidu.com/s/1AbCdEfG?pwd=9999");

        let bad = normalize_share_url("https://fake-parser-site.example/s/123", Some("abcd"));
        assert!(matches!(bad, Err(AppError::SecurityViolation(_))));
        let spoofed = normalize_share_url("https://evilbaidu.com/s/123", Some("abcd"));
        assert!(matches!(spoofed, Err(AppError::SecurityViolation(_))));
    }

    #[test]
    fn extract_share_tokens_handles_shortlinks_and_init_urls() {
        let u1 = Url::parse("https://pan.baidu.com/s/1AbCdEfGhIjK?pwd=hifi").unwrap();
        assert_eq!(
            extract_share_tokens(&u1),
            Some(("AbCdEfGhIjK".to_string(), "/s/1AbCdEfGhIjK".to_string()))
        );

        let u2 = Url::parse("https://pan.baidu.com/share/init?surl=AbCdEfGhIjK&pwd=hifi").unwrap();
        assert_eq!(
            extract_share_tokens(&u2),
            Some(("AbCdEfGhIjK".to_string(), "/s/1AbCdEfGhIjK".to_string()))
        );
    }

    #[test]
    fn authenticated_disk_url_detection() {
        assert!(is_authenticated_baidu_disk_url(
            &Url::parse("https://pan.baidu.com/disk/main#/index").unwrap()
        ));
        assert!(is_authenticated_baidu_disk_url(
            &Url::parse("https://pan.baidu.com/disk/home").unwrap()
        ));
        assert!(!is_authenticated_baidu_disk_url(
            &Url::parse("https://passport.baidu.com/v2/?login").unwrap()
        ));
        assert!(!is_authenticated_baidu_disk_url(
            &Url::parse("https://pan.baidu.com/s/1AbCdEf").unwrap()
        ));
    }

    #[test]
    fn embedded_mset_json_and_file_classification() {
        let html = r#"<script>locals.mset({"shareid":123456,"uk":998877,"bdstoken":"abcdef0123456789abcdef0123456789","file_list":[{"fs_id":11,"server_filename":"01 - Track {Live}.flac","path":"/01 - Track {Live}.flac","size":52428800,"isdir":0}]});</script>"#;
        let parsed = extract_embedded_json_object(html, "locals.mset(").unwrap();
        assert_eq!(parsed["shareid"], 123456);
        assert_eq!(parsed["uk"], 998877);
        let entries = parse_raw_share_entries(parsed["file_list"].as_array().unwrap());
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].fs_id, 11);

        assert_eq!(
            classify_share_file("01. 蓝雨.flac", false),
            (true, false, "FLAC".to_string())
        );
        assert_eq!(
            classify_share_file("Album.part1.rar", false),
            (false, true, "RAR".to_string())
        );
        assert_eq!(
            classify_share_file("Disc1.7z", false),
            (false, true, "7Z".to_string())
        );
        assert_eq!(
            classify_share_file("cover.jpg", false),
            (false, false, "JPG".to_string())
        );
    }

    #[test]
    fn locals_data_v2_ssr_prefers_share_uk_over_visitor_uk_and_parses_file_list() {
        let html = r#"<!doctype html><html><head></head><body>
            <script id="locals-data" type="application/json">{"uk":0,"username":"","share_uk":"1103733552460","shareid":21378692022,"bdstoken":"0123456789abcdef0123456789abcdef","file_list":[{"fs_id":778899,"server_filename":"01 - Kind of Blue.flac","path":"/01 - Kind of Blue.flac","size":98765432,"isdir":0}]}</script>
        </body></html>"#;

        let json = extract_share_ssr_json(html).expect("must parse <script id=\"locals-data\">");
        assert_eq!(
            extract_sharer_uk_from_ssr_json(&json).as_deref(),
            Some("1103733552460")
        );
        assert_eq!(
            json.get("shareid").and_then(value_as_string_id).as_deref(),
            Some("21378692022")
        );
        let entries = parse_raw_share_entries(json["file_list"].as_array().unwrap());
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].fs_id, 778899);
        assert_eq!(entries[0].filename, "01 - Kind of Blue.flac");
        assert_eq!(entries[0].size, 98_765_432);

        // Single quotes, reversed attribute ordering, AND non-zero logged-in visitor uk must NEVER override share_uk
        let html_logged_in = r#"<script type='application/json' id='locals-data'>{"uk":9999999,"share_uk":"1103733552460","shareid":21378692022,"file_list":[]}</script>"#;
        let json2 = extract_share_ssr_json(html_logged_in).unwrap();
        assert_eq!(
            extract_sharer_uk_from_ssr_json(&json2).as_deref(),
            Some("1103733552460")
        );

        // When share_uk key is absent and uk is non-zero positive integer, fallback works; uk:0 is rejected
        let legacy_ok: Value = serde_json::from_str(r#"{"uk":998877}"#).unwrap();
        assert_eq!(
            extract_sharer_uk_from_ssr_json(&legacy_ok).as_deref(),
            Some("998877")
        );
        let visitor_zero: Value = serde_json::from_str(r#"{"uk":0}"#).unwrap();
        assert_eq!(extract_sharer_uk_from_ssr_json(&visitor_zero), None);

        // Regex split: SHARE_UK_ONLY_RE beats leading "uk":0 / "uk":555, and LEGACY_UK_RE never matches 0
        let raw_snippet = r#"{"uk":0,"other":1,"share_uk":"1103733552460"}"#;
        let share_uk_re = SHARE_UK_ONLY_RE.as_ref().expect("SHARE_UK_ONLY_RE must compile");
        let legacy_uk_re = LEGACY_UK_RE.as_ref().expect("LEGACY_UK_RE must compile");
        assert_eq!(
            share_uk_re.captures(raw_snippet).map(|c| c[1].to_string()),
            Some("1103733552460".to_string())
        );
        assert!(legacy_uk_re.captures(r#"{"uk":0}"#).is_none());
        assert_eq!(
            legacy_uk_re.captures(r#"{"uk":998877}"#).map(|c| c[1].to_string()),
            Some("998877".to_string())
        );

        // Verify wxlist JSON parser
        let wx_json = r#"{"errno":0,"data":{"shareid":21378692022,"uk":"1103733552460","list":[{"fs_id":1234,"server_filename":"Album.7z","path":"/Album.7z","size":1048576,"isdir":0}]}}"#;
        let (sid, uk, list) = parse_share_wxlist_json(wx_json).unwrap();
        assert_eq!(sid, "21378692022");
        assert_eq!(uk, "1103733552460");
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].fs_id, 1234);
    }

    fn make_test_share_meta(idx: usize, cached_at: Instant) -> CachedShareMeta {
        CachedShareMeta {
            share_id: format!("sid_{idx}"),
            uk: format!("uk_{idx}"),
            surl: format!("surl_{idx}"),
            share_path: format!("/s/1surl_{idx}"),
            randsk: None,
            root_entries: Vec::new(),
            cached_at,
        }
    }

    #[test]
    fn share_meta_cache_evicts_expired_and_enforces_max_entries() {
        // 1. Deterministic TTL pruning & oldest-entry eviction using synthetic timestamps.
        let mut map: HashMap<(String, String), CachedShareMeta> = HashMap::new();
        let base = Instant::now();
        let expired_key = (
            "https://pan.baidu.com/s/1expired".to_string(),
            "0000".to_string(),
        );
        map.insert(expired_key.clone(), make_test_share_meta(9999, base));

        let now = base + SHARE_PREVIEW_CACHE_TTL + Duration::from_secs(5);
        for i in 0..140usize {
            let key = (format!("https://pan.baidu.com/s/1k{i}"), String::new());
            let ts = now + Duration::from_millis(i as u64);
            insert_share_meta_into_map(
                &mut map,
                key,
                make_test_share_meta(i, ts),
                ts,
                SHARE_PREVIEW_CACHE_TTL,
                MAX_SHARE_META_CACHE_ENTRIES,
            );
        }

        assert!(
            !map.contains_key(&expired_key),
            "expired TTL entry must be pruned on insert"
        );
        assert_eq!(map.len(), MAX_SHARE_META_CACHE_ENTRIES);
        for evicted in 0..12usize {
            let k = (format!("https://pan.baidu.com/s/1k{evicted}"), String::new());
            assert!(
                !map.contains_key(&k),
                "oldest entry #{evicted} must be evicted"
            );
        }
        for retained in 12..140usize {
            let k = (format!("https://pan.baidu.com/s/1k{retained}"), String::new());
            assert!(
                map.contains_key(&k),
                "newest entry #{retained} must be retained"
            );
        }

        // 2. Live global `SHARE_META_CACHE` via `cache_share_meta`.
        if let Ok(mut guard) = SHARE_META_CACHE.write() {
            guard.clear();
            if let Some(expired_ts) =
                Instant::now().checked_sub(SHARE_PREVIEW_CACHE_TTL + Duration::from_secs(10))
            {
                guard.insert(expired_key.clone(), make_test_share_meta(8888, expired_ts));
            }
        }

        let start_ts = Instant::now()
            .checked_sub(Duration::from_millis(200))
            .unwrap_or_else(Instant::now);
        for i in 0..140usize {
            let key = (format!("https://pan.baidu.com/s/1live{i}"), String::new());
            let ts = start_ts + Duration::from_millis(i as u64);
            cache_share_meta(key, make_test_share_meta(i, ts));
        }

        let guard = SHARE_META_CACHE.read().unwrap();
        assert!(!guard.contains_key(&expired_key));
        assert!(guard.len() <= MAX_SHARE_META_CACHE_ENTRIES);
        assert_eq!(guard.len(), MAX_SHARE_META_CACHE_ENTRIES);
        assert!(
            !guard.contains_key(&("https://pan.baidu.com/s/1live0".to_string(), String::new())),
            "oldest live cache entry must be evicted"
        );
        assert!(
            guard.contains_key(&("https://pan.baidu.com/s/1live139".to_string(), String::new())),
            "newest live cache entry must remain cached"
        );
        drop(guard);

        if let Ok(mut guard) = SHARE_META_CACHE.write() {
            guard.clear();
        }
    }

    #[tokio::test]
    async fn read_bounded_http_text_rejects_oversized_response() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server = tokio::spawn(async move {
            for _ in 0..2 {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let mut req_buf = [0u8; 1024];
                let n = sock.read(&mut req_buf).await.unwrap_or(0);
                if n == 0 {
                    continue;
                }
                let req = String::from_utf8_lossy(&req_buf[..n]);
                let first = req.lines().next().unwrap_or("");
                if first.contains("/ok") {
                    let body = r#"{"errno":0}"#;
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                } else {
                    let hdr = "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n";
                    if sock.write_all(hdr.as_bytes()).await.is_ok() {
                        let chunk = vec![b'x'; 512];
                        let len_line = format!("{:x}\r\n", chunk.len());
                        for _ in 0..16 {
                            if sock.write_all(len_line.as_bytes()).await.is_err()
                                || sock.write_all(&chunk).await.is_err()
                                || sock.write_all(b"\r\n").await.is_err()
                            {
                                break;
                            }
                        }
                        let _ = sock.write_all(b"0\r\n\r\n").await;
                    }
                }
                let _ = sock.flush().await;
            }
        });

        let client = Client::builder().no_proxy().build().unwrap();
        let ok_resp = client.get(format!("http://{addr}/ok")).send().await.unwrap();
        let ok_text = read_bounded_http_text(ok_resp, 1024).await.unwrap();
        assert_eq!(ok_text, r#"{"errno":0}"#);

        let big_resp = client
            .get(format!("http://{addr}/oversized"))
            .send()
            .await
            .unwrap();
        assert!(read_bounded_http_text(big_resp, 1024).await.is_err());

        let _ = server.await;
    }
}
