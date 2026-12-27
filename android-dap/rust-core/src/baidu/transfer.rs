use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use chrono::Utc;
use md5::{Digest, Md5};
use crate::SafeRegex;
use once_cell::sync::Lazy;
use regex::Regex;
use reqwest::header::{
    HeaderMap, HeaderValue, ACCEPT, CONTENT_TYPE, COOKIE, LOCATION, RANGE, REFERER, SET_COOKIE,
    USER_AGENT,
};
use reqwest::{Client, StatusCode};
use serde_json::Value;
use tracing::{debug, info, warn};
use url::Url;

use crate::baidu::oauth::{
    parse_file_list_response, parse_file_manager_response, parse_quota_response, BaiduFileEntry,
    BaiduOAuthClient, BaiduQuota, BaiduUserInfo, LocatedDownloadUrl, BAIDU_SVIP_P2SP_UA,
    SECRET_BAIDU_ACCESS_TOKEN, SECRET_BAIDU_WEB_BDUSS, SECRET_BAIDU_WEB_COOKIES,
    SECRET_BAIDU_WEB_SESSION_READY,
};
use crate::db::Database;
use crate::error::{AppError, AppResult};
use crate::models::{BaiduAuthStatus, BaiduShareFileEntry, BaiduSharePreview};
use crate::pipeline::downloader::{
    build_dlink_url, read_response_text_bounded, TaskControl, BAIDU_DLINK_USER_AGENT,
    MAX_BAIDU_API_TEXT_BYTES,
};

const DESKTOP_CHROME_UA: &str =
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

const COOKIE_CACHE_TTL: Duration = Duration::from_secs(5 * 60);
const BDSTOKEN_CACHE_TTL: Duration = Duration::from_secs(10 * 60);
const SHARE_PREVIEW_CACHE_TTL: Duration = Duration::from_secs(5 * 60);
const CLOUD_STREAM_CACHE_TTL: Duration = Duration::from_secs(20 * 60);
const STREAM_CLEANUP_INTERVAL: Duration = Duration::from_secs(5 * 60);
const MAX_SHARE_LIST_DEPTH: usize = 3;
const MAX_SHARE_PREVIEW_FILES: usize = 1000;

static SHAREID_RE: SafeRegex =
    SafeRegex::new(|| Regex::new(r#""shareid"\s*:\s*"?(\d+)"?"#).ok());
static SHARE_UK_ONLY_RE: SafeRegex =
    SafeRegex::new(|| Regex::new(r#""(?:share_uk|SHARE_UK)"\s*:\s*"?([1-9]\d*)"?"#).ok());
static LEGACY_UK_RE: SafeRegex =
    SafeRegex::new(|| Regex::new(r#""uk"\s*:\s*"?([1-9]\d*)"?"#).ok());
static BDSTOKEN_RE: SafeRegex =
    SafeRegex::new(|| Regex::new(r#""bdstoken"\s*:\s*"([a-fA-F0-9]{16,64})""#).ok());
static LOCALS_DATA_SCRIPT_OPEN_RE: SafeRegex = SafeRegex::new(|| {
    Regex::new(r#"(?is)<script\b[^>]*\sid\s*=\s*(?:"locals-data"|'locals-data')[^>]*>"#).ok()
});
static SCRIPT_CLOSE_RE: SafeRegex = SafeRegex::new(|| Regex::new(r"(?i)</script\s*>").ok());
static SPLIT_ARCHIVE_RE: SafeRegex = SafeRegex::new(|| {
    Regex::new(
        r"(?i)(?:\.part\d+\.(?:rar|7z|zip)|\.(?:7z|zip|rar)\.\d{3}|\.z\d{2,3}|\.r\d{2,3})$",
    )
    .ok()
});
static MULTIVOL_PART_ARCH_RE: SafeRegex = SafeRegex::new(|| {
    Regex::new(r"(?i)^(?P<stem>.+)\.part(?P<num>\d+)\.(?P<arch>rar|7z|zip)$").ok()
});
static MULTIVOL_EXT_NUM_RE: SafeRegex = SafeRegex::new(|| {
    Regex::new(r"(?i)^(?P<stem>.+)\.(?P<arch>7z|zip|rar)\.(?P<num>\d{3})$").ok()
});
static MULTIVOL_Z_SPLIT_RE: SafeRegex =
    SafeRegex::new(|| Regex::new(r"(?i)^(?P<stem>.+)\.z(?P<num>\d{2,3})$").ok());
static MULTIVOL_R_SPLIT_RE: SafeRegex =
    SafeRegex::new(|| Regex::new(r"(?i)^(?P<stem>.+)\.r(?P<num>\d{2,3})$").ok());
static MULTIVOL_GENERIC_NUM_RE: SafeRegex =
    SafeRegex::new(|| Regex::new(r"(?i)^(?P<stem>.+)\.(?P<num>\d{3})$").ok());

/// Dedicated pure-Rust HTTP client for `pan.baidu.com` web share APIs.
/// Does NOT attach a global cookie jar so concurrent share previews/transfers never
/// cross-contaminate per-share `BDCLND` cookies.
static PAN_WEB_HTTP: Lazy<Client> = Lazy::new(|| {
    Client::builder()
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(30))
        .tcp_nodelay(true)
        .tcp_keepalive(Duration::from_secs(30))
        .pool_max_idle_per_host(8)
        .gzip(true)
        .deflate(true)
        .redirect(reqwest::redirect::Policy::limited(6))
        .build()
        .unwrap_or_else(|_| Client::new())
});

/// Non-redirecting HTTP client for resolving `dlink` / PCS 302 redirects step-by-step,
/// sending Baidu web cookies ONLY to `*.baidu.com` API hosts and verifying `206 Partial Content`
/// on the final pre-signed CDN host without cookies.
static PAN_NO_REDIRECT_HTTP: Lazy<Client> = Lazy::new(|| {
    Client::builder()
        .connect_timeout(Duration::from_secs(12))
        .timeout(Duration::from_secs(20))
        .tcp_nodelay(true)
        .tcp_keepalive(Duration::from_secs(30))
        .pool_max_idle_per_host(4)
        .redirect(reqwest::redirect::Policy::none())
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

/// Callback invoked whenever `pan.baidu.com` rotates persistent session cookies via `Set-Cookie`.
pub type RotatedCookieCallback = Arc<dyn Fn(&HashMap<String, String>) + Send + Sync>;

#[derive(Debug, Default)]
struct RotatedCookieState {
    dirty: bool,
    cookies: HashMap<String, String>,
    bduss_key: String,
}

static WEB_COOKIE_CACHE: Lazy<RwLock<Option<CachedWebCookies>>> = Lazy::new(|| RwLock::new(None));
static BDSTOKEN_CACHE: Lazy<RwLock<Option<CachedBdstoken>>> = Lazy::new(|| RwLock::new(None));
static ROTATED_COOKIES: Lazy<Mutex<RotatedCookieState>> =
    Lazy::new(|| Mutex::new(RotatedCookieState::default()));
static ROTATED_COOKIE_CB: Lazy<RwLock<Option<RotatedCookieCallback>>> =
    Lazy::new(|| RwLock::new(None));
static SHARE_META_CACHE: Lazy<RwLock<HashMap<(String, String), CachedShareMeta>>> =
    Lazy::new(|| RwLock::new(HashMap::new()));
static SHARE_PREVIEW_CACHE: Lazy<RwLock<HashMap<(String, String), CachedSharePreview>>> =
    Lazy::new(|| RwLock::new(HashMap::new()));
static CLOUD_STREAM_CACHE: Lazy<RwLock<HashMap<(String, u64), CachedCloudStream>>> =
    Lazy::new(|| RwLock::new(HashMap::new()));
static LAST_STREAM_CLEANUP: Lazy<Mutex<Option<Instant>>> = Lazy::new(|| Mutex::new(None));

/// Register (or clear) an optional callback fired whenever `pan.baidu.com` rotates cookies.
pub fn set_rotated_cookie_callback(cb: Option<RotatedCookieCallback>) {
    if let Ok(mut g) = ROTATED_COOKIE_CB.write() {
        *g = cb;
    }
}

/// Returns `true` when `pan.baidu.com` returned rotated `Set-Cookie` headers that have not yet
/// been drained/persisted by the caller.
pub fn has_rotated_cookies() -> bool {
    ROTATED_COOKIES
        .lock()
        .map(|g| g.dirty)
        .unwrap_or(false)
}

/// Drain the latest merged Baidu cookie jar if `Set-Cookie` rotation occurred since the last
/// drain/persist, clearing the dirty flag. Returns `None` when clean.
pub fn drain_rotated_cookies() -> Option<HashMap<String, String>> {
    let mut g = ROTATED_COOKIES.lock().ok()?;
    if !g.dirty || g.cookies.is_empty() {
        return None;
    }
    g.dirty = false;
    Some(g.cookies.clone())
}

/// Persist any rotated `pan.baidu.com` `Set-Cookie` headers directly to Keystore-backed SQLite.
/// Returns `Ok(true)` if new rotated cookies were written, `Ok(false)` if clean.
pub fn persist_rotated_cookies_to_db(db: &Database) -> AppResult<bool> {
    let Some(cookies) = drain_rotated_cookies() else {
        return Ok(false);
    };
    let serialized = serde_json::to_string(&cookies)?;
    db.set_secret(SECRET_BAIDU_WEB_COOKIES, &serialized)?;
    if let Some(bduss) = raw_bduss_from_map(&cookies) {
        db.set_secret(SECRET_BAIDU_WEB_BDUSS, &bduss)?;
    }
    debug!(
        "Persisted {} rotated pan.baidu.com cookies to Keystore-backed SQLite",
        cookies.len()
    );
    Ok(true)
}

fn clear_rotated_cookies() {
    if let Ok(mut g) = ROTATED_COOKIES.lock() {
        g.dirty = false;
        g.cookies.clear();
        g.bduss_key.clear();
    }
}

/// Parse non-empty, non-deleted, Baidu-domain `Set-Cookie` headers (excluding per-share `BDCLND`).
fn extract_rotated_baidu_cookies(headers: &HeaderMap) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for raw in headers.get_all(SET_COOKIE) {
        let Ok(s) = raw.to_str() else {
            continue;
        };
        let mut parts = s.split(';');
        let Some(first) = parts.next() else {
            continue;
        };
        let Some((k, v)) = first.split_once('=') else {
            continue;
        };
        let name = k.trim();
        let val = v.trim().trim_matches(|c| c == '"' || c == '\'');
        if name.is_empty()
            || val.is_empty()
            || is_ignored_cookie_attr_name(name)
            || name.eq_ignore_ascii_case("BDCLND")
            || val.eq_ignore_ascii_case("deleted")
        {
            continue;
        }

        let mut skip = false;
        for attr in parts {
            let trimmed = attr.trim();
            if let Some((ak, av)) = trimmed.split_once('=') {
                let ak_l = ak.trim().to_ascii_lowercase();
                let av_clean = av.trim();
                if ak_l == "max-age" {
                    if let Ok(secs) = av_clean.parse::<i64>() {
                        if secs <= 0 {
                            skip = true;
                            break;
                        }
                    }
                } else if ak_l == "domain" {
                    let dl = av_clean.trim_start_matches('.').to_ascii_lowercase();
                    if !dl.is_empty() && dl != "baidu.com" && !dl.ends_with(".baidu.com") {
                        skip = true;
                        break;
                    }
                }
            }
        }
        if skip {
            continue;
        }
        out.push((name.to_string(), val.to_string()));
    }
    out
}

/// Merge rotated `pan.baidu.com` `Set-Cookie` headers into the active authenticated cookie cache,
/// set the dirty flag, and notify any registered callback outside locks.
fn record_rotated_set_cookies(headers: &HeaderMap, bduss_key_hint: Option<&str>) {
    let updates = extract_rotated_baidu_cookies(headers);
    if updates.is_empty() {
        return;
    }

    let snapshot_opt: Option<(HashMap<String, String>, String)> = {
        let Ok(mut cache_guard) = WEB_COOKIE_CACHE.write() else {
            return;
        };
        let Some(ref mut cached) = *cache_guard else {
            return;
        };
        if cached.bduss_key.is_empty() {
            return;
        }
        if let Some(hint) = bduss_key_hint {
            if !hint.is_empty() && cached.bduss_key != hint {
                return;
            }
        }

        let mut changed = false;
        for (name, val) in updates {
            let existing_key = cached
                .cookies
                .keys()
                .find(|k| k.eq_ignore_ascii_case(&name))
                .cloned();
            match existing_key {
                Some(k) => {
                    if cached.cookies.get(&k).map(String::as_str) != Some(val.as_str()) {
                        cached.cookies.insert(k, val);
                        changed = true;
                    }
                }
                None => {
                    cached.cookies.insert(name, val);
                    changed = true;
                }
            }
        }

        if !changed {
            return;
        }
        if let Some(new_key) = bduss_key_from_map(&cached.cookies) {
            cached.bduss_key = new_key;
        }
        cached.fetched_at = Instant::now();
        Some((cached.cookies.clone(), cached.bduss_key.clone()))
    };

    if let Some((merged, new_bduss_key)) = snapshot_opt {
        if let Ok(mut rot) = ROTATED_COOKIES.lock() {
            rot.dirty = true;
            rot.cookies = merged.clone();
            rot.bduss_key = new_bduss_key;
        }
        let cb_opt = ROTATED_COOKIE_CB.read().ok().and_then(|g| g.clone());
        if let Some(cb) = cb_opt {
            cb(&merged);
        }
    }
}

#[derive(Debug, Clone)]
pub enum TransferOutcome {
    Transferred {
        cloud_dir: String,
        files: Vec<BaiduFileEntry>,
        total_bytes: u64,
    },
    Paused,
    Cancelled,
}

#[derive(Debug)]
enum FastHttpError {
    NeedLogin(String),
    NeedCaptcha(String),
    Fallback(String),
    Fatal(AppError),
}

/// Invalidate cached official Baidu web cookies and `bdstoken`.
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
    clear_rotated_cookies();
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

fn strip_ascii_prefix_nocase<'a>(s: &'a str, prefix_lower: &str) -> Option<&'a str> {
    if s.len() >= prefix_lower.len() && s.is_char_boundary(prefix_lower.len()) {
        if s[..prefix_lower.len()].eq_ignore_ascii_case(prefix_lower) {
            return Some(&s[prefix_lower.len()..]);
        }
    }
    None
}

fn is_bduss_token_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '+' | '/' | '|' | '~' | '.' | '%')
}

fn is_ignored_cookie_attr_name(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "path"
            | "domain"
            | "max-age"
            | "expires"
            | "samesite"
            | "priority"
            | "version"
            | "comment"
    )
}

/// Recognize a bare Baidu `BDUSS` token (without `BDUSS=` prefix), including real 192-char
/// Base64 tokens ending in `=`, `==`, or `===` padding (as well as accidental soft line-wraps).
fn extract_bare_bduss_token(candidate: &str) -> Option<String> {
    let trimmed = candidate
        .trim()
        .trim_matches(|c| c == '"' || c == '\'')
        .trim();
    if trimmed.is_empty()
        || trimmed.contains(';')
        || trimmed.contains('\t')
        || trimmed.contains(' ')
        || trimmed.starts_with('{')
        || trimmed.starts_with('[')
    {
        return None;
    }

    // Allow soft `\r`/`\n` line wraps inside a single bare Base64 token, while never collapsing
    // multi-line `KEY=VALUE` pairs (any internal `=` in `body` immediately disqualifies it).
    let collapsed: String = trimmed
        .chars()
        .filter(|&c| c != '\r' && c != '\n')
        .collect();
    if collapsed.is_empty() {
        return None;
    }

    let body = collapsed.trim_end_matches('=');
    let eq_count = collapsed.len() - body.len();
    if eq_count > 3 || body.is_empty() || body.contains('=') {
        return None;
    }

    let min_body_len = if eq_count == 0 { 16 } else { 40 };
    if body.len() < min_body_len || !body.chars().all(is_bduss_token_char) {
        return None;
    }

    Some(collapsed)
}

fn extract_cookies_from_json_value(val: &Value, out: &mut HashMap<String, String>) {
    match val {
        Value::Array(arr) => {
            for item in arr {
                let Some(obj) = item.as_object() else {
                    continue;
                };
                if let Some(domain) = obj.get("domain").and_then(Value::as_str) {
                    let d = domain.trim().to_ascii_lowercase();
                    if !d.is_empty() && !d.contains("baidu") {
                        continue;
                    }
                }
                let name_opt = obj
                    .get("name")
                    .or_else(|| obj.get("key"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                let val_opt = obj
                    .get("value")
                    .and_then(Value::as_str)
                    .map(|s| s.trim().trim_matches(|c| c == '"' || c == '\''))
                    .filter(|s| !s.is_empty());
                if let (Some(name), Some(v)) = (name_opt, val_opt) {
                    out.insert(name.to_string(), v.to_string());
                }
            }
        }
        Value::Object(obj) => {
            if let Some(nested) = obj.get("cookies") {
                extract_cookies_from_json_value(nested, out);
            }
            // Single Cookie-Editor object `{"name":"BDUSS","value":"...==","domain":".baidu.com"}`
            if let (Some(name), Some(v)) = (
                obj.get("name").and_then(Value::as_str).map(str::trim),
                obj.get("value").and_then(Value::as_str).map(str::trim),
            ) {
                let domain_ok = obj
                    .get("domain")
                    .and_then(Value::as_str)
                    .map(|d| {
                        let dl = d.trim().to_ascii_lowercase();
                        dl.is_empty() || dl.contains("baidu")
                    })
                    .unwrap_or(true);
                if domain_ok && !name.is_empty() && !v.is_empty() {
                    out.insert(name.to_string(), v.to_string());
                    return;
                }
            }
            for (k, v) in obj {
                let name = k.trim();
                if name.is_empty()
                    || is_ignored_cookie_attr_name(name)
                    || matches!(name, "cookies" | "storeId" | "expirationDate")
                {
                    continue;
                }
                if let Some(s) = v.as_str() {
                    let clean_v = s.trim().trim_matches(|c| c == '"' || c == '\'');
                    if !clean_v.is_empty() {
                        out.insert(name.to_string(), clean_v.to_string());
                    }
                }
            }
        }
        _ => {}
    }
}

fn try_parse_netscape_cookie_line(raw_line: &str) -> Option<Option<(String, String)>> {
    let mut line = raw_line.trim();
    if line.is_empty() {
        return None;
    }
    if let Some(rest) = strip_ascii_prefix_nocase(line, "#httponly_") {
        line = rest.trim();
    } else if line.starts_with('#') {
        // Explicit Netscape comment line
        return Some(None);
    }

    let tab_cols: Vec<&str> = line.split('\t').collect();
    let cols: Vec<&str> = if tab_cols.len() >= 7 {
        tab_cols
    } else {
        let ws_cols: Vec<&str> = line.split_whitespace().collect();
        if ws_cols.len() >= 7 {
            ws_cols
        } else {
            return None;
        }
    };

    let flag_ok = matches!(
        cols[1].trim().to_ascii_uppercase().as_str(),
        "TRUE" | "FALSE"
    );
    let secure_ok = matches!(
        cols[3].trim().to_ascii_uppercase().as_str(),
        "TRUE" | "FALSE"
    );
    let exp_ok = {
        let exp = cols[4].trim().trim_start_matches('-');
        !exp.is_empty() && exp.chars().all(|c| c.is_ascii_digit())
    };
    if !(flag_ok && secure_ok && exp_ok) {
        return None;
    }

    let domain = cols[0].trim().to_ascii_lowercase();
    if !domain.is_empty() && !domain.contains("baidu") {
        return Some(None);
    }

    let name = cols[5].trim();
    let val = cols[6]
        .trim()
        .trim_matches(|c| c == '"' || c == '\'')
        .trim();
    if name.is_empty() || val.is_empty() {
        return Some(None);
    }
    Some(Some((name.to_string(), val.to_string())))
}

/// Parse a `Cookie` header string captured from Android's ephemeral `CookieManager`,
/// a raw pasted Base64 `BDUSS` token (including trailing `=` / `==` / `===` padding),
/// JSON cookie exports (`{"BDUSS":"..."}` or Cookie-Editor JSON arrays), Netscape `cookies.txt`,
/// `Cookie:` / `Set-Cookie:` headers, or multi-line `BDUSS=...` strings into a normalized map.
pub fn parse_cookie_header(cookie_header: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    let raw_trimmed = cookie_header.trim();
    if raw_trimmed.is_empty() {
        return map;
    }

    // 1. JSON object (`{"BDUSS":"...","STOKEN":"..."}`) or Cookie-Editor JSON array (`[{...}]`)
    if raw_trimmed.starts_with('{') || raw_trimmed.starts_with('[') {
        if let Ok(json_val) = serde_json::from_str::<Value>(raw_trimmed) {
            extract_cookies_from_json_value(&json_val, &mut map);
            if !map.is_empty() {
                return map;
            }
        }
    }

    let trimmed = raw_trimmed
        .trim_matches(|c| c == '"' || c == '\'' || c == '\r' || c == '\n')
        .trim();
    if (trimmed.starts_with('{') || trimmed.starts_with('[')) && trimmed != raw_trimmed {
        if let Ok(json_val) = serde_json::from_str::<Value>(trimmed) {
            extract_cookies_from_json_value(&json_val, &mut map);
            if !map.is_empty() {
                return map;
            }
        }
    }

    let stripped = strip_ascii_prefix_nocase(trimmed, "cookie:")
        .or_else(|| strip_ascii_prefix_nocase(trimmed, "set-cookie:"))
        .unwrap_or(trimmed)
        .trim()
        .trim_matches(|c| c == '"' || c == '\'')
        .trim();

    if stripped.is_empty() {
        return map;
    }

    // 2. Support `BDUSS: <token==>` / `BDUSS_BFESS: <token==>` colon-separated single-token pastes.
    if !stripped.contains(';') && !stripped.contains('\n') {
        if let Some(rest) = strip_ascii_prefix_nocase(stripped, "bduss:") {
            if let Some(tok) = extract_bare_bduss_token(rest) {
                map.insert("BDUSS".to_string(), tok);
                return map;
            }
        }
        if let Some(rest) = strip_ascii_prefix_nocase(stripped, "bduss_bfess:") {
            if let Some(tok) = extract_bare_bduss_token(rest) {
                map.insert("BDUSS_BFESS".to_string(), tok);
                return map;
            }
        }
    }

    // 3. Support pasting a bare Base64 BDUSS value directly WITH or WITHOUT trailing `=`/`==`/`===` padding.
    if let Some(bare_bduss) = extract_bare_bduss_token(stripped) {
        map.insert("BDUSS".to_string(), bare_bduss);
        return map;
    }

    // 4. Line-by-line Netscape `cookies.txt`, `Cookie:` / `Set-Cookie:`, and `;`-delimited `k=v` pairs.
    for raw_line in stripped.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(netscape_entry) = try_parse_netscape_cookie_line(line) {
            if let Some((name, val)) = netscape_entry {
                map.insert(name, val);
            }
            continue;
        }

        let line_clean = strip_ascii_prefix_nocase(line, "cookie:")
            .or_else(|| strip_ascii_prefix_nocase(line, "set-cookie:"))
            .unwrap_or(line)
            .trim();

        for pair in line_clean.split(';') {
            let part = pair.trim();
            if part.is_empty() {
                continue;
            }
            if !map.contains_key("BDUSS") && part.len() >= 40 {
                if let Some(bare_bduss) = extract_bare_bduss_token(part) {
                    map.insert("BDUSS".to_string(), bare_bduss);
                    continue;
                }
            }
            if let Some((k, v)) = part.split_once('=') {
                let name = k.trim().trim_matches(|c| c == '"' || c == '\'');
                if name.is_empty() || is_ignored_cookie_attr_name(name) {
                    continue;
                }
                let val = v.trim().trim_matches(|c| c == '"' || c == '\'');
                if !val.is_empty() {
                    map.insert(name.to_string(), val.to_string());
                }
            }
        }
    }

    map
}

fn raw_bduss_from_map(cookies: &HashMap<String, String>) -> Option<String> {
    cookies
        .get("BDUSS")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .or_else(|| {
            cookies
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("BDUSS"))
                .map(|(_, v)| v.trim())
                .filter(|s| !s.is_empty())
        })
        .or_else(|| {
            cookies
                .get("BDUSS_BFESS")
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
        })
        .or_else(|| {
            cookies
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("BDUSS_BFESS"))
                .map(|(_, v)| v.trim())
                .filter(|s| !s.is_empty())
        })
        .map(str::to_string)
}

fn bduss_key_from_map(cookies: &HashMap<String, String>) -> Option<String> {
    raw_bduss_from_map(cookies).map(|v| {
        let mut hasher = Md5::new();
        hasher.update(v.as_bytes());
        hex::encode(hasher.finalize())
    })
}

/// Snapshot of previously persisted Baidu web session secrets for transactional rollback.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WebCookiesSnapshot {
    pub prev_cookies: Option<String>,
    pub prev_bduss: Option<String>,
    pub prev_ready: Option<String>,
}

pub fn capture_web_cookies_snapshot(db: &Database) -> WebCookiesSnapshot {
    WebCookiesSnapshot {
        prev_cookies: db.get_secret(SECRET_BAIDU_WEB_COOKIES).ok().flatten(),
        prev_bduss: db.get_secret(SECRET_BAIDU_WEB_BDUSS).ok().flatten(),
        prev_ready: db.get_secret(SECRET_BAIDU_WEB_SESSION_READY).ok().flatten(),
    }
}

pub fn rollback_web_cookies_snapshot(db: &Database, snapshot: &WebCookiesSnapshot) {
    match snapshot.prev_cookies.as_deref() {
        Some(val) => {
            let _ = db.set_secret(SECRET_BAIDU_WEB_COOKIES, val);
        }
        None => {
            let _ = db.delete_secret(SECRET_BAIDU_WEB_COOKIES);
        }
    }
    match snapshot.prev_bduss.as_deref() {
        Some(val) => {
            let _ = db.set_secret(SECRET_BAIDU_WEB_BDUSS, val);
        }
        None => {
            let _ = db.delete_secret(SECRET_BAIDU_WEB_BDUSS);
        }
    }
    match snapshot.prev_ready.as_deref() {
        Some(val) => {
            let _ = db.set_secret(SECRET_BAIDU_WEB_SESSION_READY, val);
        }
        None => {
            let _ = db.delete_secret(SECRET_BAIDU_WEB_SESSION_READY);
        }
    }
    invalidate_web_cookie_cache();
}

/// Transactional Baidu web cookie importer with an injectable async verification step.
/// Rolls back `SECRET_BAIDU_WEB_COOKIES`, `SECRET_BAIDU_WEB_BDUSS`, and
/// `SECRET_BAIDU_WEB_SESSION_READY` (and flushes `WEB_COOKIE_CACHE`) whenever verification
/// rejects the candidate session with `AppError::BaiduAuthRequired` or returns an
/// unauthenticated `BaiduAuthStatus`.
pub async fn import_web_cookies_with_verifier<F, Fut>(
    oauth: &BaiduOAuthClient,
    cookie_header: &str,
    verifier: F,
) -> AppResult<BaiduAuthStatus>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = AppResult<BaiduAuthStatus>>,
{
    let cookies = parse_cookie_header(cookie_header);
    let bduss = raw_bduss_from_map(&cookies).ok_or_else(|| {
        AppError::InvalidInput(
            "未检测到有效的百度网盘 BDUSS 登录凭证，请在弹窗完成登录后点击同步".to_string(),
        )
    })?;
    let bduss_key = bduss_key_from_map(&cookies).unwrap_or_default();
    let serialized = serde_json::to_string(&cookies)?;

    let snapshot = capture_web_cookies_snapshot(oauth.db());

    oauth
        .db()
        .set_secret(SECRET_BAIDU_WEB_COOKIES, &serialized)?;
    oauth.db().set_secret(SECRET_BAIDU_WEB_BDUSS, &bduss)?;
    oauth.set_web_session_ready(true)?;

    if let Ok(mut g) = BDSTOKEN_CACHE.write() {
        *g = None;
    }
    if let Ok(mut g) = WEB_COOKIE_CACHE.write() {
        *g = Some(CachedWebCookies {
            cookies,
            bduss_key,
            fetched_at: Instant::now(),
        });
    }

    match verifier().await {
        Ok(status) => {
            if !status.web_session_ready && !status.oauth_connected {
                warn!("Baidu cookie import verification returned unauthenticated status; rolling back Keystore BDUSS");
                rollback_web_cookies_snapshot(oauth.db(), &snapshot);
                return Err(AppError::BaiduAuthRequired(
                    "百度网盘网页登录态 (BDUSS) 未生效或已失效，已保留原凭证，请完成登录后重试"
                        .to_string(),
                ));
            }
            info!("Imported Baidu web cookies & BDUSS into Android Keystore-backed SQLite");
            Ok(status)
        }
        Err(AppError::BaiduAuthRequired(msg)) => {
            warn!("Baidu rejected imported web cookie ({msg}); rolling back Keystore BDUSS");
            rollback_web_cookies_snapshot(oauth.db(), &snapshot);
            Err(AppError::BaiduAuthRequired(msg))
        }
        Err(other) => {
            rollback_web_cookies_snapshot(oauth.db(), &snapshot);
            Err(other)
        }
    }
}

/// Import Baidu web cookies with configurable live `pan.baidu.com` verification policy.
/// - When `verify_live == true` (production Android builds), verifies the candidate `BDUSS`
///   via `fetch_web_user_and_quota`: ONLY an explicit `Err(AppError::BaiduAuthRequired(_))`
///   (live Baidu `errno = -6` or `110`) or unauthenticated `get_auth_status()` triggers rollback,
///   whereas offline/transient network errors keep the stored `BDUSS` ready.
/// - When `verify_live == false` (offline/deterministic unit tests), skips live `pan.baidu.com`
///   HTTP probing so synthetic test tokens succeed offline and online alike.
pub async fn import_web_cookies_with_policy(
    oauth: &BaiduOAuthClient,
    cookie_header: &str,
    verify_live: bool,
) -> AppResult<BaiduAuthStatus> {
    import_web_cookies_with_verifier(oauth, cookie_header, || async move {
        if !verify_live {
            let has_oauth_tok = oauth
                .db()
                .has_secret(SECRET_BAIDU_ACCESS_TOKEN)
                .unwrap_or(false);
            return Ok(BaiduAuthStatus {
                configured: true,
                oauth_connected: has_oauth_tok,
                web_session_ready: true,
                user_name: None,
                vip_type: 0,
                total_bytes: 0,
                used_bytes: 0,
            });
        }

        match fetch_web_user_and_quota(oauth.db()).await {
            Ok(_) => {}
            Err(AppError::BaiduAuthRequired(msg)) => {
                return Err(AppError::BaiduAuthRequired(msg));
            }
            Err(net_err) => {
                warn!("Transient network error verifying imported Baidu BDUSS (proceeding): {net_err}");
            }
        }

        oauth.get_auth_status().await
    })
    .await
}

/// Import Baidu web cookies harvested from Android's ephemeral single-use WebView dialog
/// (`CookieManager.getInstance().getCookie("https://pan.baidu.com")`), store `BDUSS` and
/// the full cookie jar encrypted via `db.set_secret` (Android Keystore TEE), warm the
/// in-memory cookie cache, and return updated `BaiduAuthStatus`.
pub async fn import_web_cookies(
    oauth: &BaiduOAuthClient,
    cookie_header: &str,
) -> AppResult<BaiduAuthStatus> {
    import_web_cookies_with_policy(oauth, cookie_header, !cfg!(test)).await
}

/// Load Baidu web cookies from in-memory cache or encrypted Android Keystore SQLite secrets.
pub fn load_baidu_web_cookies(
    db: &Database,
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

    let mut map: HashMap<String, String> = db
        .get_secret(SECRET_BAIDU_WEB_COOKIES)
        .ok()
        .flatten()
        .and_then(|raw| {
            serde_json::from_str::<HashMap<String, String>>(&raw)
                .ok()
                .or_else(|| {
                    let parsed = parse_cookie_header(&raw);
                    if parsed.is_empty() {
                        None
                    } else {
                        Some(parsed)
                    }
                })
        })
        .unwrap_or_default();

    if raw_bduss_from_map(&map).is_none() {
        if let Ok(Some(bduss)) = db.get_secret(SECRET_BAIDU_WEB_BDUSS) {
            let clean = bduss.trim();
            if !clean.is_empty() {
                map.insert("BDUSS".to_string(), clean.to_string());
            }
        }
    }

    let key = bduss_key_from_map(&map)?;
    if let Ok(mut guard) = WEB_COOKIE_CACHE.write() {
        *guard = Some(CachedWebCookies {
            cookies: map.clone(),
            bduss_key: key.clone(),
            fetched_at: Instant::now(),
        });
    }

    Some((map, key))
}

/// Resolve the user's SVIP `BDUSS` cookie with 0ms in-memory cache lookup, falling back to
/// Android Keystore-encrypted SQLite secrets.
pub fn resolve_svip_bduss(db: &Database) -> Option<String> {
    if let Ok(guard) = WEB_COOKIE_CACHE.read() {
        if let Some(ref cached) = *guard {
            if cached.fetched_at.elapsed() < COOKIE_CACHE_TTL && !cached.bduss_key.is_empty() {
                if let Some(bduss) = raw_bduss_from_map(&cached.cookies) {
                    return Some(bduss);
                }
            }
        }
    }

    if let Some((map, _)) = load_baidu_web_cookies(db, false) {
        if let Some(bduss) = raw_bduss_from_map(&map) {
            return Some(bduss);
        }
    }

    db.get_secret(SECRET_BAIDU_WEB_BDUSS)
        .ok()
        .flatten()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// Normalize a Baidu share URL, canonicalize `yun.baidu.com` -> `pan.baidu.com`,
/// enforce official Baidu domain allowlist, and attach `?pwd=XXXX` when provided and absent.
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

pub(crate) fn format_cookie_header(
    cookies: &HashMap<String, String>,
    randsk: Option<&str>,
) -> String {
    let mut parts: Vec<String> = Vec::with_capacity(cookies.len() + 2);
    let has_explicit_bduss = cookies
        .iter()
        .any(|(k, v)| k.eq_ignore_ascii_case("BDUSS") && !v.trim().is_empty());
    if !has_explicit_bduss {
        if let Some(fallback_bduss) = raw_bduss_from_map(cookies) {
            parts.push(format!("BDUSS={fallback_bduss}"));
        }
    }
    for (k, v) in cookies {
        if k.eq_ignore_ascii_case("BDCLND") && randsk.is_some() {
            continue;
        }
        let clean_v = v.trim();
        if clean_v.is_empty() {
            continue;
        }
        parts.push(format!("{k}={clean_v}"));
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
    headers.insert(
        ACCEPT,
        HeaderValue::from_static("application/json, text/plain, */*"),
    );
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

// =============================================================================
// Zero-AppKey Pure-BDUSS Web API Operations (User Info, Quota, Dir CRUD)
// =============================================================================

fn parse_login_status_json(text: &str) -> (Option<u64>, Option<String>, Option<String>, bool) {
    let Ok(v) = serde_json::from_str::<Value>(text) else {
        return (None, None, None, false);
    };
    let errno = v.get("errno").and_then(Value::as_i64).unwrap_or(0);
    if errno == -6 || errno == 110 {
        return (None, None, None, true);
    }
    if errno != 0 {
        return (None, None, None, false);
    }
    let login_obj = v.get("login_info").unwrap_or(&v);
    let uk_opt = login_obj
        .get("uk")
        .or_else(|| v.get("uk"))
        .and_then(value_as_u64)
        .filter(|&n| n > 0);
    let username_opt = login_obj
        .get("username")
        .or_else(|| v.get("username"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let bdstoken_opt = login_obj
        .get("bdstoken")
        .or_else(|| v.get("bdstoken"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != "null")
        .map(str::to_string);
    (uk_opt, username_opt, bdstoken_opt, false)
}

/// Query Baidu Netdisk user profile (`username`, `uk`, `vip_type` SVIP/VIP) and cloud quota
/// directly using the stored `BDUSS` web session — zero Open Platform `AppKey`/`SecretKey` needed.
pub async fn fetch_web_user_and_quota(
    db: &Database,
) -> AppResult<(Option<BaiduUserInfo>, Option<BaiduQuota>)> {
    let Some((cookies, bduss_key)) = load_baidu_web_cookies(db, false) else {
        return Err(AppError::BaiduAuthRequired(
            "尚未登录百度网盘网页凭证 (BDUSS)".to_string(),
        ));
    };

    let tpl_url = "https://pan.baidu.com/api/gettemplatevariable?fields=%5B%22bdstoken%22%2C%22username%22%2C%22uk%22%5D&channel=chunlei&web=1&app_id=250528&clienttype=0";
    let login_status_url = "https://pan.baidu.com/api/loginStatus?clienttype=0&app_id=250528&web=1&channel=chunlei";
    let vip_url = "https://pan.baidu.com/rest/2.0/membership/user?channel=chunlei&web=1&app_id=250528&clienttype=0&method=query";
    let quota_url = "https://pan.baidu.com/api/quota?checkexpire=1&checkfree=1&channel=chunlei&web=1&app_id=250528&clienttype=0";

    let headers_tpl = build_pan_headers(&cookies, None, "https://pan.baidu.com/disk/main");
    let headers_login = build_pan_headers(&cookies, None, "https://pan.baidu.com/disk/main");
    let headers_vip = build_pan_headers(&cookies, None, "https://pan.baidu.com/disk/main");
    let headers_quota = build_pan_headers(&cookies, None, "https://pan.baidu.com/disk/main");

    let tpl_fut = async {
        let resp = PAN_WEB_HTTP.get(tpl_url).headers(headers_tpl).send().await?;
        record_rotated_set_cookies(resp.headers(), Some(&bduss_key));
        read_response_text_bounded(resp, MAX_BAIDU_API_TEXT_BYTES).await
    };
    let login_fut = async {
        let resp = PAN_WEB_HTTP
            .get(login_status_url)
            .headers(headers_login)
            .send()
            .await?;
        record_rotated_set_cookies(resp.headers(), Some(&bduss_key));
        read_response_text_bounded(resp, MAX_BAIDU_API_TEXT_BYTES).await
    };
    let vip_fut = async {
        let resp = PAN_WEB_HTTP.get(vip_url).headers(headers_vip).send().await?;
        record_rotated_set_cookies(resp.headers(), Some(&bduss_key));
        read_response_text_bounded(resp, MAX_BAIDU_API_TEXT_BYTES).await
    };
    let quota_fut = async {
        let resp = PAN_WEB_HTTP
            .get(quota_url)
            .headers(headers_quota)
            .send()
            .await?;
        record_rotated_set_cookies(resp.headers(), Some(&bduss_key));
        read_response_text_bounded(resp, MAX_BAIDU_API_TEXT_BYTES).await
    };

    let (tpl_res, login_res, vip_res, quota_res) =
        tokio::join!(tpl_fut, login_fut, vip_fut, quota_fut);
    let _ = persist_rotated_cookies_to_db(db);

    let mut username = String::new();
    let mut uk_opt: Option<u64> = None;
    let mut auth_expired = false;
    let mut cached_bdstoken = false;

    if let Ok(ref tpl_text) = tpl_res {
        if let Ok(v) = serde_json::from_str::<Value>(tpl_text) {
            let errno = v.get("errno").and_then(Value::as_i64).unwrap_or(-1);
            if errno == -6 || errno == 110 {
                auth_expired = true;
            } else if errno == 0 {
                if let Some(res_obj) = v.get("result") {
                    if let Some(tok) = res_obj
                        .get("bdstoken")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty() && *s != "null")
                    {
                        if let Ok(mut guard) = BDSTOKEN_CACHE.write() {
                            *guard = Some(CachedBdstoken {
                                token: tok.to_string(),
                                bduss_key: bduss_key.clone(),
                                fetched_at: Instant::now(),
                            });
                            cached_bdstoken = true;
                        }
                    }
                    if let Some(uname) = res_obj
                        .get("username")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        username = uname.to_string();
                    }
                    uk_opt = res_obj
                        .get("uk")
                        .and_then(value_as_u64)
                        .filter(|&n| n > 0);
                }
            }
        }
    }

    if let Ok(ref login_text) = login_res {
        let (ls_uk, ls_user, ls_bdstoken, ls_expired) = parse_login_status_json(login_text);
        if ls_expired {
            auth_expired = true;
        }
        if uk_opt.is_none() {
            uk_opt = ls_uk;
        }
        if username.is_empty() {
            if let Some(uname) = ls_user {
                username = uname;
            }
        }
        if !cached_bdstoken {
            if let Some(tok) = ls_bdstoken {
                if let Ok(mut guard) = BDSTOKEN_CACHE.write() {
                    *guard = Some(CachedBdstoken {
                        token: tok,
                        bduss_key: bduss_key.clone(),
                        fetched_at: Instant::now(),
                    });
                }
            }
        }
    }

    let mut vip_type: u8 = 0;
    if let Ok(ref vip_text) = vip_res {
        if let Ok(v) = serde_json::from_str::<Value>(vip_text) {
            let err_code = v
                .get("error_code")
                .or_else(|| v.get("errno"))
                .and_then(Value::as_i64)
                .unwrap_or(0);
            if err_code == 0 {
                // Baidu membership/user returns `user_info: { is_svip: 1, is_vip: 1, login_state: 1, username: ... }`
                // or `current_product_v2: { detail_cluster: "svip" }` / `level_info`
                let uobj = v.get("user_info").unwrap_or(&v);
                let is_svip = uobj
                    .get("is_svip")
                    .and_then(Value::as_i64)
                    .unwrap_or(0)
                    > 0
                    || v.get("current_product_v2")
                        .and_then(|p| p.get("detail_cluster"))
                        .and_then(Value::as_str)
                        .map(|s| s.eq_ignore_ascii_case("svip"))
                        .unwrap_or(false)
                    || v.get("current_product")
                        .and_then(|p| p.get("cluster"))
                        .and_then(Value::as_str)
                        .map(|s| s.eq_ignore_ascii_case("svip"))
                        .unwrap_or(false);
                let is_vip = uobj
                    .get("is_vip")
                    .and_then(Value::as_i64)
                    .unwrap_or(0)
                    > 0
                    || uobj
                        .get("is_evip")
                        .and_then(Value::as_i64)
                        .unwrap_or(0)
                        > 0;
                if is_svip {
                    vip_type = 2;
                } else if is_vip {
                    vip_type = 1;
                }
                if username.is_empty() {
                    if let Some(uname) = uobj
                        .get("username")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        username = uname.to_string();
                    }
                }
            }
        }
    }

    let quota_opt = match quota_res {
        Ok(ref q_text) => match parse_quota_response(q_text) {
            Ok(q) => Some(q),
            Err(AppError::BaiduAuthRequired(_)) => {
                auth_expired = true;
                None
            }
            Err(_) => None,
        },
        Err(_) => None,
    };

    if auth_expired && username.is_empty() && quota_opt.is_none() {
        return Err(AppError::BaiduAuthRequired(
            "百度网盘网页登录态 (BDUSS) 已失效，请重新登录".to_string(),
        ));
    }

    // If membership API didn't report SVIP explicitly, infer SVIP when total quota >= 5 TiB
    if vip_type == 0 {
        if let Some(ref q) = quota_opt {
            if q.total >= 4_500_000_000_000 {
                vip_type = 2;
            }
        }
    }

    let user_opt = if !username.is_empty() || uk_opt.is_some() || vip_type > 0 {
        let display = if username.is_empty() {
            "百度网盘用户".to_string()
        } else {
            username.clone()
        };
        Some(BaiduUserInfo {
            baidu_name: display.clone(),
            netdisk_name: display,
            vip_type,
            uk: uk_opt,
        })
    } else {
        None
    };

    Ok((user_opt, quota_opt))
}

/// Build ancestor directory prefixes to ensure via Web `/api/create`, NEVER including the
/// system-reserved Baidu Open Platform virtual root `"/apps"` (which fails with `errno=102`).
pub(crate) fn build_cloud_dir_create_prefixes(cloud_dir: &str) -> Vec<String> {
    let mut prefixes: Vec<String> = Vec::new();
    let mut cur = String::new();
    for seg in cloud_dir.trim().split('/').filter(|s| !s.is_empty()) {
        cur.push('/');
        cur.push_str(seg);
        if cur.eq_ignore_ascii_case("/apps") {
            continue;
        }
        prefixes.push(cur.clone());
    }
    prefixes
}

/// Create a cloud directory (including missing parent prefixes such as `/HiResDesk` -> `/HiResDesk/HiResDesk_tmp`)
/// via pure-Rust Baidu Web `/api/create` using `BDUSS` + `bdstoken` and `rtype=0` (idempotent `errno=-8`).
pub async fn create_cloud_dir_web(db: &Database, cloud_dir: &str) -> AppResult<()> {
    let prefixes = build_cloud_dir_create_prefixes(cloud_dir);
    if prefixes.is_empty() {
        return Ok(());
    }

    let Some((cookies, bduss_key)) = load_baidu_web_cookies(db, false) else {
        return Err(AppError::NeedBaiduLogin(
            "尚未登录百度网盘网页凭证 (BDUSS)".to_string(),
        ));
    };
    let bdstoken = fetch_bdstoken_cached(&cookies, &bduss_key)
        .await
        .map_err(fast_err_to_app_error)?;

    let create_url = format!(
        "https://pan.baidu.com/api/create?a=commit&channel=chunlei&web=1&app_id=250528&bdstoken={}&clienttype=0",
        urlencoding::encode(&bdstoken),
    );

    for dir_prefix in prefixes {
        let mut headers = build_pan_headers(&cookies, None, "https://pan.baidu.com/disk/main");
        headers.insert(
            CONTENT_TYPE,
            HeaderValue::from_static("application/x-www-form-urlencoded; charset=UTF-8"),
        );
        let body = format!(
            "path={}&isdir=1&rtype=0&block_list=%5B%5D",
            urlencoding::encode(&dir_prefix),
        );
        let resp = PAN_WEB_HTTP
            .post(&create_url)
            .headers(headers)
            .body(body)
            .send()
            .await?;
        record_rotated_set_cookies(resp.headers(), Some(&bduss_key));
        let text = read_response_text_bounded(resp, MAX_BAIDU_API_TEXT_BYTES).await?;
        let _ = persist_rotated_cookies_to_db(db);
        let v: Value = serde_json::from_str(&text)?;
        let errno = v.get("errno").and_then(Value::as_i64).unwrap_or(-1);
        if errno == 0 || errno == -8 {
            continue;
        }
        if errno == -6 || errno == 110 {
            invalidate_web_cookie_cache();
            return Err(AppError::NeedBaiduLogin(
                "百度网盘 BDUSS 登录态已过期，请重新登录".to_string(),
            ));
        }
        if (errno == 102 || errno == 2)
            && dir_prefix
                .as_bytes()
                .get(..6)
                .is_some_and(|b| b.eq_ignore_ascii_case(b"/apps/"))
        {
            return Err(AppError::Network(format!(
                "百度网盘网页接口不支持直接写入系统保留目录 {dir_prefix} (errno={errno})，请重试以自动切换至根目录"
            )));
        }
        return Err(AppError::Network(format!(
            "创建百度网盘目录失败 ({dir_prefix}, errno={errno})"
        )));
    }
    Ok(())
}

fn extract_dlink_from_web_filemetas_json(text: &str) -> Option<String> {
    let v: Value = serde_json::from_str(text).ok()?;
    if v.get("errno").and_then(Value::as_i64).unwrap_or(-1) != 0 {
        return None;
    }
    let arr = v
        .get("info")
        .and_then(Value::as_array)
        .or_else(|| v.get("list").and_then(Value::as_array))?;
    for item in arr {
        if let Some(dlink) = item
            .get("dlink")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| s.starts_with("http://") || s.starts_with("https://"))
        {
            return Some(dlink.to_string());
        }
    }
    None
}

fn is_baidu_api_cookie_host(host: &str) -> bool {
    let h = host.trim().to_ascii_lowercase();
    matches!(
        h.as_str(),
        "pan.baidu.com"
            | "yun.baidu.com"
            | "pcs.baidu.com"
            | "d.pcs.baidu.com"
            | "c.pcs.baidu.com"
            | "pcsdata.baidu.com"
    )
}

fn is_passport_login_host(host: &str) -> bool {
    let h = host.trim().to_ascii_lowercase();
    h == "passport.baidu.com" || h == "wappass.baidu.com"
}

fn is_qdall01_host(url: &Url) -> bool {
    url.host_str()
        .map(|h| h.to_ascii_lowercase().contains("qdall01"))
        .unwrap_or(false)
}

/// Resolve a Baidu Web `dlink` (or PCS `method=download` URL) across 302 redirects to obtain a
/// self-contained pre-signed CDN URL (`*.baidupcs.com`) verified with `Range: bytes=0-0`.
async fn resolve_web_dlink_302_cdn_url(
    initial_dlink: &str,
    cookies: &HashMap<String, String>,
) -> Option<LocatedDownloadUrl> {
    let cookie_str = format_cookie_header(cookies, None);
    let mut qdall_fallback: Option<LocatedDownloadUrl> = None;

    for &(ua, is_svip_p2sp) in &[
        (BAIDU_SVIP_P2SP_UA, true),
        (DESKTOP_CHROME_UA, false),
        (BAIDU_DLINK_USER_AGENT, false),
    ] {
        let Ok(mut cur_url) = Url::parse(initial_dlink.trim()) else {
            return None;
        };

        for hop in 0..6usize {
            let host = cur_url.host_str().unwrap_or_default().to_string();
            if is_passport_login_host(&host) {
                break;
            }

            let send_baidu_cookie = hop == 0 || is_baidu_api_cookie_host(&host);
            let mut req = PAN_NO_REDIRECT_HTTP
                .get(cur_url.clone())
                .header(USER_AGENT, ua)
                .header(RANGE, "bytes=0-0");

            if send_baidu_cookie {
                req = req.header(REFERER, "https://pan.baidu.com/disk/main");
                if !cookie_str.is_empty() {
                    req = req.header(COOKIE, &cookie_str);
                }
            }

            let Ok(resp) = req.send().await else {
                break;
            };
            if send_baidu_cookie {
                record_rotated_set_cookies(resp.headers(), None);
            }
            let status = resp.status();

            if status.is_redirection() {
                let Some(loc_raw) = resp
                    .headers()
                    .get(LOCATION)
                    .and_then(|v| v.to_str().ok())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                else {
                    break;
                };
                let Ok(next_url) = cur_url.join(loc_raw) else {
                    break;
                };
                cur_url = next_url;
                continue;
            }

            let is_html = resp
                .headers()
                .get(CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .map(|ct| ct.to_ascii_lowercase().contains("text/html"))
                .unwrap_or(false);
            drop(resp);

            if (status == StatusCode::PARTIAL_CONTENT || (status.is_success() && !is_html))
                && !send_baidu_cookie
            {
                let located = LocatedDownloadUrl {
                    url: cur_url.to_string(),
                    user_agent: ua.to_string(),
                    is_svip_p2sp,
                };
                if is_qdall01_host(&cur_url) {
                    if qdall_fallback.is_none() {
                        qdall_fallback = Some(located);
                    }
                } else {
                    return Some(located);
                }
            }
            break;
        }
    }

    qdall_fallback
}

/// Tier 1d Pure-`BDUSS` download link resolver:
/// 1. Queries Baidu Web `GET /api/filemetas?target=["<cloud_path>"]&dlink=1` and resolves the
///    returned `dlink` 302 redirect to a direct pre-signed `baidupcs.com` CDN URL.
/// 2. Falls back to `d.pcs.baidu.com/rest/2.0/pcs/file?method=download&app_id=250528` 302 redirect.
pub(crate) async fn locate_web_filemetas_download_url(
    db: &Database,
    cloud_path: &str,
) -> Option<LocatedDownloadUrl> {
    let (cookies, bduss_key) = load_baidu_web_cookies(db, false)?;
    let bdstoken_opt = fetch_bdstoken_cached(&cookies, &bduss_key).await.ok();

    if let Ok(target_json) = serde_json::to_string(&[cloud_path]) {
        let mut url = format!(
            "https://pan.baidu.com/api/filemetas?target={}&dlink=1&channel=chunlei&web=1&app_id=250528&clienttype=0",
            urlencoding::encode(&target_json),
        );
        if let Some(ref tok) = bdstoken_opt {
            url.push_str("&bdstoken=");
            url.push_str(&urlencoding::encode(tok));
        }
        let headers = build_pan_headers(&cookies, None, "https://pan.baidu.com/disk/main");
        if let Ok(resp) = PAN_WEB_HTTP.get(&url).headers(headers).send().await {
            record_rotated_set_cookies(resp.headers(), Some(&bduss_key));
            let _ = persist_rotated_cookies_to_db(db);
            if let Ok(text) = read_response_text_bounded(resp, MAX_BAIDU_API_TEXT_BYTES).await {
                if let Some(dlink) = extract_dlink_from_web_filemetas_json(&text) {
                    if let Some(located) = resolve_web_dlink_302_cdn_url(&dlink, &cookies).await {
                        let _ = persist_rotated_cookies_to_db(db);
                        return Some(located);
                    }
                }
            }
        }
    }

    let pcs_dl = format!(
        "https://d.pcs.baidu.com/rest/2.0/pcs/file?method=download&app_id=250528&path={}",
        urlencoding::encode(cloud_path),
    );
    let located = resolve_web_dlink_302_cdn_url(&pcs_dl, &cookies).await;
    let _ = persist_rotated_cookies_to_db(db);
    located
}

/// List a single directory page via Baidu Web `/api/list` using `BDUSS` (zero OAuth token needed).
pub async fn list_dir_page_web(
    db: &Database,
    dir: &str,
    start: usize,
    limit: usize,
) -> AppResult<Vec<BaiduFileEntry>> {
    let Some((cookies, bduss_key)) = load_baidu_web_cookies(db, false) else {
        return Err(AppError::NeedBaiduLogin(
            "尚未登录百度网盘网页凭证 (BDUSS)".to_string(),
        ));
    };
    let safe_limit = limit.max(1);
    let page = (start / safe_limit) + 1;
    let url = format!(
        "https://pan.baidu.com/api/list?order=name&desc=0&showempty=0&web=1&page={page}&num={safe_limit}&dir={}&channel=chunlei&app_id=250528&clienttype=0",
        urlencoding::encode(dir),
    );
    let headers = build_pan_headers(&cookies, None, "https://pan.baidu.com/disk/main");
    let resp = PAN_WEB_HTTP.get(&url).headers(headers).send().await?;
    record_rotated_set_cookies(resp.headers(), Some(&bduss_key));
    let _ = persist_rotated_cookies_to_db(db);
    let text = read_response_text_bounded(resp, MAX_BAIDU_API_TEXT_BYTES).await?;
    match parse_file_list_response(&text) {
        Err(AppError::BaiduAuthRequired(m)) => {
            invalidate_web_cookie_cache();
            Err(AppError::NeedBaiduLogin(m))
        }
        other => other,
    }
}

fn canonicalize_safe_cloud_path(raw_path: &str) -> Option<String> {
    let trimmed = raw_path.trim();
    if trimmed.is_empty()
        || !trimmed.starts_with('/')
        || trimmed.contains('\\')
        || trimmed.contains('\0')
    {
        return None;
    }
    let mut segs: Vec<&str> = Vec::new();
    for seg in trimmed.split('/') {
        if seg.is_empty() {
            continue;
        }
        if seg == "." || seg == ".." {
            return None;
        }
        segs.push(seg);
    }
    if segs.is_empty() {
        return None;
    }
    Some(format!("/{}", segs.join("/")))
}

fn is_valid_task_dir_segment(seg: &str) -> bool {
    seg.starts_with("task_") && seg.len() > "task_".len()
}

/// Returns `true` strictly for child `task_*` paths inside `HiResDesk_tmp/`
/// (`/apps/<app_dir>/HiResDesk_tmp/task_*[/...]` or `/<app_dir>/HiResDesk_tmp/task_*[/...]`).
/// Never matches `/`, `/apps`, `/apps/<app_dir>`, `/<app_dir>`, or `.../HiResDesk_tmp` itself.
fn is_safe_cloud_temp_task_path(canonical: &str) -> bool {
    let segs: Vec<&str> = canonical.split('/').filter(|s| !s.is_empty()).collect();
    if segs
        .first()
        .map(|s| s.eq_ignore_ascii_case("apps"))
        .unwrap_or(false)
    {
        segs.len() >= 4
            && !segs[1].eq_ignore_ascii_case("HiResDesk_tmp")
            && !segs[1].eq_ignore_ascii_case("HiResDesk_stream")
            && segs[2].eq_ignore_ascii_case("HiResDesk_tmp")
            && is_valid_task_dir_segment(segs[3])
    } else {
        segs.len() >= 3
            && !segs[0].eq_ignore_ascii_case("HiResDesk_tmp")
            && !segs[0].eq_ignore_ascii_case("HiResDesk_stream")
            && segs[1].eq_ignore_ascii_case("HiResDesk_tmp")
            && is_valid_task_dir_segment(segs[2])
    }
}

/// Returns `true` strictly for child paths inside `HiResDesk_tmp/` or `HiResDesk_stream/`.
/// Never matches `/`, `/apps`, `/apps/<app_dir>`, `/<app_dir>`, `.../HiResDesk_tmp`, or `.../HiResDesk_stream`.
fn is_safe_deletable_cloud_child_path(canonical: &str) -> bool {
    let segs: Vec<&str> = canonical.split('/').filter(|s| !s.is_empty()).collect();
    if segs
        .first()
        .map(|s| s.eq_ignore_ascii_case("apps"))
        .unwrap_or(false)
    {
        segs.len() >= 4
            && !segs[1].eq_ignore_ascii_case("HiResDesk_tmp")
            && !segs[1].eq_ignore_ascii_case("HiResDesk_stream")
            && (segs[2].eq_ignore_ascii_case("HiResDesk_tmp")
                || segs[2].eq_ignore_ascii_case("HiResDesk_stream"))
    } else {
        segs.len() >= 3
            && !segs[0].eq_ignore_ascii_case("HiResDesk_tmp")
            && !segs[0].eq_ignore_ascii_case("HiResDesk_stream")
            && (segs[1].eq_ignore_ascii_case("HiResDesk_tmp")
                || segs[1].eq_ignore_ascii_case("HiResDesk_stream"))
    }
}

/// Returns `true` only for a dedicated temp root (`.../HiResDesk_tmp` or `.../HiResDesk_stream`).
fn is_safe_cloud_temp_root(canonical: &str) -> bool {
    let segs: Vec<&str> = canonical.split('/').filter(|s| !s.is_empty()).collect();
    if segs
        .first()
        .map(|s| s.eq_ignore_ascii_case("apps"))
        .unwrap_or(false)
    {
        segs.len() == 3
            && !segs[1].eq_ignore_ascii_case("HiResDesk_tmp")
            && !segs[1].eq_ignore_ascii_case("HiResDesk_stream")
            && (segs[2].eq_ignore_ascii_case("HiResDesk_tmp")
                || segs[2].eq_ignore_ascii_case("HiResDesk_stream"))
    } else {
        segs.len() == 2
            && !segs[0].eq_ignore_ascii_case("HiResDesk_tmp")
            && !segs[0].eq_ignore_ascii_case("HiResDesk_stream")
            && (segs[1].eq_ignore_ascii_case("HiResDesk_tmp")
                || segs[1].eq_ignore_ascii_case("HiResDesk_stream"))
    }
}

fn ensure_safe_deletable_cloud_path(raw_path: &str) -> AppResult<String> {
    let canonical = canonicalize_safe_cloud_path(raw_path).ok_or_else(|| {
        AppError::SecurityViolation(format!(
            "拒绝删除非法云端路径: {}",
            raw_path.trim()
        ))
    })?;
    if !is_safe_deletable_cloud_child_path(&canonical) {
        return Err(AppError::SecurityViolation(format!(
            "拒绝删除受保护的云端父目录或非临时路径: {canonical}"
        )));
    }
    Ok(canonical)
}

/// Validate that `raw_path` points strictly to a child `task_*` path inside `HiResDesk_tmp/`
/// (`/apps/<app_dir>/HiResDesk_tmp/task_<id>` or `/<app_dir>/HiResDesk_tmp/task_<id>`),
/// never deleting `/`, `/apps`, `/apps/<app_dir>`, `/<app_dir>`, or `.../HiResDesk_tmp` itself.
pub fn validate_cleanup_cloud_temp_path(raw_path: &str) -> AppResult<String> {
    let canonical = canonicalize_safe_cloud_path(raw_path).ok_or_else(|| {
        AppError::SecurityViolation(format!(
            "拒绝清理非法云端临时路径: {}",
            raw_path.trim()
        ))
    })?;
    if !is_safe_cloud_temp_task_path(&canonical) {
        return Err(AppError::SecurityViolation(format!(
            "拒绝清理受保护的云端目录或非任务临时路径 (仅允许 HiResDesk_tmp/task_* 子路径): {canonical}"
        )));
    }
    Ok(canonical)
}

fn is_not_found_message(msg: &str) -> bool {
    let lower = msg.to_ascii_lowercase();
    lower.contains("errno=-9")
        || lower.contains("errno = -9")
        || lower.contains("errno=404")
        || lower.contains("errno=31066")
        || lower.contains("404 not found")
        || lower.contains("http 404")
        || lower.contains("status 404")
        || lower.contains("file does not exist")
        || lower.contains("file not exist")
        || lower.contains("not exist")
        || lower.contains("no such file")
        || msg.contains("不存在")
        || msg.contains("已删除")
}

pub(crate) fn is_cloud_path_not_found_error(err: &AppError) -> bool {
    match err {
        AppError::NotFound(_) => true,
        AppError::Network(msg) => is_not_found_message(msg),
        _ => false,
    }
}

fn parse_web_delete_response(status: StatusCode, body: &str) -> AppResult<()> {
    if status == StatusCode::NOT_FOUND {
        return Ok(());
    }
    if let Ok(v) = serde_json::from_str::<Value>(body) {
        let errno = v.get("errno").and_then(Value::as_i64);
        let errmsg = v
            .get("errmsg")
            .or_else(|| v.get("error_msg"))
            .and_then(Value::as_str);

        if matches!(errno, Some(0 | 12 | -9 | 404 | 31066)) {
            return Ok(());
        }
        if matches!(errno, Some(-6 | 110 | 111)) {
            return Err(AppError::BaiduAuthRequired(format!(
                "pan/filemanager?opera=delete: 登录态已失效 (errno={})",
                errno.unwrap_or(-6)
            )));
        }
        if let Some(msg) = errmsg {
            if is_not_found_message(msg) {
                return Ok(());
            }
        }
    } else if is_not_found_message(body) {
        return Ok(());
    }

    match parse_file_manager_response(body) {
        Ok(()) => Ok(()),
        Err(err) if is_cloud_path_not_found_error(&err) => Ok(()),
        Err(err) => Err(err),
    }
}

/// Delete cloud paths via Baidu Web `/api/filemanager?opera=delete` using `BDUSS` + `bdstoken`.
/// Refuses to delete protected parent directories and treats already-deleted remote paths
/// (`errno == -9`, HTTP `404`, `31066`, or file-not-exist responses) as `Ok(())`.
pub async fn delete_cloud_paths_web(db: &Database, paths: &[String]) -> AppResult<()> {
    if paths.is_empty() {
        return Ok(());
    }
    let mut safe_paths = Vec::with_capacity(paths.len());
    for p in paths {
        safe_paths.push(ensure_safe_deletable_cloud_path(p)?);
    }

    let Some((cookies, bduss_key)) = load_baidu_web_cookies(db, false) else {
        return Err(AppError::NeedBaiduLogin(
            "尚未登录百度网盘网页凭证 (BDUSS)".to_string(),
        ));
    };
    let bdstoken = fetch_bdstoken_cached(&cookies, &bduss_key)
        .await
        .map_err(fast_err_to_app_error)?;
    let url = format!(
        "https://pan.baidu.com/api/filemanager?opera=delete&async=2&onnest=fail&channel=chunlei&web=1&app_id=250528&bdstoken={}&clienttype=0",
        urlencoding::encode(&bdstoken),
    );
    let mut headers = build_pan_headers(&cookies, None, "https://pan.baidu.com/disk/main");
    headers.insert(
        CONTENT_TYPE,
        HeaderValue::from_static("application/x-www-form-urlencoded; charset=UTF-8"),
    );
    let filelist = serde_json::to_string(&safe_paths)?;
    let body = format!("filelist={}", urlencoding::encode(&filelist));
    let resp = PAN_WEB_HTTP
        .post(&url)
        .headers(headers)
        .body(body)
        .send()
        .await?;
    record_rotated_set_cookies(resp.headers(), Some(&bduss_key));
    let _ = persist_rotated_cookies_to_db(db);
    let status = resp.status();
    let text = read_response_text_bounded(resp, MAX_BAIDU_API_TEXT_BYTES).await?;
    match parse_web_delete_response(status, &text) {
        Err(AppError::BaiduAuthRequired(m)) => {
            invalidate_web_cookie_cache();
            Err(AppError::BaiduAuthRequired(m))
        }
        other => other,
    }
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
        .map_err(|e| FastHttpError::Fallback(format!("gettemplatevariable failed: {e}")))?;
    record_rotated_set_cookies(resp.headers(), Some(bduss_key));

    let text = resp
        .text()
        .await
        .map_err(|e| FastHttpError::Fallback(format!("gettemplatevariable read failed: {e}")))?;
    let json: Value = serde_json::from_str(&text)
        .map_err(|e| FastHttpError::Fallback(format!("gettemplatevariable json failed: {e}")))?;

    let errno = json.get("errno").and_then(Value::as_i64).unwrap_or(-1);
    if errno == -6 || errno == 110 {
        return Err(FastHttpError::NeedLogin(format!(
            "gettemplatevariable errno={errno}"
        )));
    }
    if errno != 0 {
        return Err(FastHttpError::Fallback(format!(
            "gettemplatevariable errno={errno}"
        )));
    }

    let token = json
        .get("result")
        .and_then(|r| r.get("bdstoken"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != "null")
        .ok_or_else(|| {
            FastHttpError::NeedLogin("missing bdstoken in template variable".to_string())
        })?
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
            .map_err(|e| FastHttpError::Fallback(format!("share/verify network: {e}")))?;

        let resp_headers = resp.headers().clone();
        record_rotated_set_cookies(&resp_headers, None);
        let text = resp
            .text()
            .await
            .map_err(|e| FastHttpError::Fallback(format!("share/verify read: {e}")))?;
        let json: Value = serde_json::from_str(&text)
            .map_err(|e| FastHttpError::Fallback(format!("share/verify json: {e}")))?;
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
            Err(FastHttpError::Fallback(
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
                Err(FastHttpError::Fallback(format!(
                    "share/verify errno={other}"
                )))
            }
        }
    }
}

/// Extract SSR share metadata JSON from Baidu share HTML.
pub fn extract_share_ssr_json(html: &str) -> Option<Value> {
    for open_match in LOCALS_DATA_SCRIPT_OPEN_RE.find_iter(html) {
        let rest = &html[open_match.end()..];
        if let Some(close_match) = SCRIPT_CLOSE_RE.find(rest) {
            let payload = rest[..close_match.start()].trim();
            if !payload.is_empty() {
                if let Ok(val) = serde_json::from_str::<Value>(payload) {
                    return Some(val);
                }
            }
        }
    }

    extract_embedded_json_object(html, "locals.mset(")
        .or_else(|| extract_embedded_json_object(html, "yunData.setData("))
}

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
            .unwrap_or_else(|| path.rsplit('/').next().unwrap_or("unknown").to_string());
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
        .map_err(|e| FastHttpError::Fallback(format!("share/list network: {e}")))?;
    record_rotated_set_cookies(resp.headers(), None);

    let text = resp
        .text()
        .await
        .map_err(|e| FastHttpError::Fallback(format!("share/list read: {e}")))?;
    let json: Value = serde_json::from_str(&text)
        .map_err(|e| FastHttpError::Fallback(format!("share/list json: {e}")))?;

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
        -62 | 120 => Err(FastHttpError::NeedCaptcha(format!(
            "share/list errno={errno}"
        ))),
        -9 | 105 | 115 => Err(FastHttpError::Fatal(AppError::NotFound(
            "该百度网盘分享链接已失效或不存在".to_string(),
        ))),
        other => Err(FastHttpError::Fallback(format!("share/list errno={other}"))),
    }
}

fn parse_share_wxlist_json(
    text: &str,
) -> Result<(String, String, Vec<RawShareEntry>), FastHttpError> {
    let json: Value = serde_json::from_str(text)
        .map_err(|e| FastHttpError::Fallback(format!("share/wxlist json: {e}")))?;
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
        other => Err(FastHttpError::Fallback(format!(
            "share/wxlist errno={other}"
        ))),
    }
}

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
        .map_err(|e| FastHttpError::Fallback(format!("share/wxlist network: {e}")))?;
    record_rotated_set_cookies(resp.headers(), None);

    let text = resp
        .text()
        .await
        .map_err(|e| FastHttpError::Fallback(format!("share/wxlist read: {e}")))?;
    parse_share_wxlist_json(&text)
}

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
        return Err(FastHttpError::Fallback(
            "unsupported share URL format".to_string(),
        ));
    };

    let mut randsk: Option<String> = None;
    let mut verify_fallback = false;
    if !pwd_clean.is_empty() {
        match verify_share_pwd_http(&surl, pwd_clean, cookies).await {
            Ok(verified) => randsk = Some(verified),
            Err(FastHttpError::Fallback(reason)) => {
                debug!("share/verify returned Fallback ({reason}), will try share/wxlist");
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
            if let Ok(mut guard) = SHARE_META_CACHE.write() {
                guard.insert(cache_key, meta.clone());
            }
            return Ok(meta);
        }
        return Err(FastHttpError::Fallback(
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
        .map_err(|e| FastHttpError::Fallback(format!("GET {share_path} network: {e}")))?;
    record_rotated_set_cookies(resp.headers(), bduss_key);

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
                if let Ok(mut guard) = SHARE_META_CACHE.write() {
                    guard.insert(cache_key, meta.clone());
                }
                return Ok(meta);
            }
        }
        return Err(FastHttpError::Fallback(
            "still redirected to /share/init after verify".to_string(),
        ));
    }

    if randsk.is_none() {
        randsk = extract_bdclnd_from_headers(resp.headers());
    }

    let html = resp
        .text()
        .await
        .map_err(|e| FastHttpError::Fallback(format!("read share html: {e}")))?;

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

    if share_id.is_empty() {
        if let Some(caps) = SHAREID_RE.captures(&html) {
            share_id = caps[1].to_string();
        }
    }
    if uk.is_empty() {
        if let Some(caps) = SHARE_UK_ONLY_RE.captures(&html) {
            uk = caps[1].to_string();
        } else if let Some(caps) = LEGACY_UK_RE.captures(&html) {
            uk = caps[1].to_string();
        }
    }
    if page_bdstoken.is_none() {
        if let Some(caps) = BDSTOKEN_RE.captures(&html) {
            page_bdstoken = Some(caps[1].to_string());
        }
    }

    if let (Some(tok), Some(key)) = (page_bdstoken, bduss_key) {
        if let Ok(mut guard) = BDSTOKEN_CACHE.write() {
            *guard = Some(CachedBdstoken {
                token: tok,
                bduss_key: key.to_string(),
                fetched_at: Instant::now(),
            });
        }
    }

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
        return Err(FastHttpError::Fallback(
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
            Err(FastHttpError::Fallback(reason)) => {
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
        return Err(FastHttpError::Fallback(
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

    if let Ok(mut guard) = SHARE_META_CACHE.write() {
        guard.insert(cache_key, meta.clone());
    }

    Ok(meta)
}

/// Parse multi-volume archive filename patterns (`Album.part01.rar`, `Album.7z.001`,
/// `Album.zip.002`, `Album.z01`, `Album.r00`, `Album.001`), returning `(kind_label, lower_stem, volume_sort_key)`.
fn parse_multivolume_archive_token(filename: &str) -> Option<(&'static str, String, u32)> {
    let clean = filename.trim();
    if let Some(caps) = MULTIVOL_PART_ARCH_RE.captures(clean) {
        let stem = caps.name("stem")?.as_str().to_ascii_lowercase();
        let num = caps.name("num")?.as_str().parse::<u32>().unwrap_or(1);
        let kind = match caps.name("arch")?.as_str().to_ascii_lowercase().as_str() {
            "7z" => "7Z",
            "zip" => "ZIP",
            _ => "RAR",
        };
        return Some((kind, stem, num));
    }
    if let Some(caps) = MULTIVOL_EXT_NUM_RE.captures(clean) {
        let stem = caps.name("stem")?.as_str().to_ascii_lowercase();
        let num = caps.name("num")?.as_str().parse::<u32>().unwrap_or(1);
        let kind = match caps.name("arch")?.as_str().to_ascii_lowercase().as_str() {
            "7z" => "7Z",
            "zip" => "ZIP",
            _ => "RAR",
        };
        return Some((kind, stem, num));
    }
    if let Some(caps) = MULTIVOL_Z_SPLIT_RE.captures(clean) {
        let stem = caps.name("stem")?.as_str().to_ascii_lowercase();
        let num = caps.name("num")?.as_str().parse::<u32>().unwrap_or(1);
        return Some(("ZIP", stem, num));
    }
    if let Some(caps) = MULTIVOL_R_SPLIT_RE.captures(clean) {
        let stem = caps.name("stem")?.as_str().to_ascii_lowercase();
        let num = caps.name("num")?.as_str().parse::<u32>().unwrap_or(0);
        return Some(("RAR", stem, num.saturating_add(2)));
    }
    if let Some(caps) = MULTIVOL_GENERIC_NUM_RE.captures(clean) {
        let num = caps.name("num")?.as_str().parse::<u32>().unwrap_or(0);
        if (1..=999).contains(&num) {
            let stem = caps.name("stem")?.as_str().to_ascii_lowercase();
            return Some(("SPLIT", stem, num));
        }
    }
    None
}

/// Transitive case-insensitive natural comparator (`"01"` < `"02"` < `"10"`, `"CD1"` < `"CD2"` < `"CD10"`).
pub fn natural_cmp_case_insensitive(a: &str, b: &str) -> std::cmp::Ordering {
    use std::cmp::Ordering;

    let mut ia = a.chars().peekable();
    let mut ib = b.chars().peekable();
    let mut first_pad_tiebreak = Ordering::Equal;

    loop {
        match (ia.peek().copied(), ib.peek().copied()) {
            (None, None) => return first_pad_tiebreak,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(ca), Some(cb)) if ca.is_ascii_digit() && cb.is_ascii_digit() => {
                let mut da = String::new();
                while let Some(&c) = ia.peek() {
                    if c.is_ascii_digit() {
                        da.push(c);
                        ia.next();
                    } else {
                        break;
                    }
                }
                let mut db = String::new();
                while let Some(&c) = ib.peek() {
                    if c.is_ascii_digit() {
                        db.push(c);
                        ib.next();
                    } else {
                        break;
                    }
                }
                let sa = da.trim_start_matches('0');
                let sb = db.trim_start_matches('0');
                match sa.len().cmp(&sb.len()) {
                    Ordering::Equal => {}
                    non_eq => return non_eq,
                }
                match sa.cmp(sb) {
                    Ordering::Equal => {}
                    non_eq => return non_eq,
                }
                if first_pad_tiebreak == Ordering::Equal {
                    first_pad_tiebreak = da.len().cmp(&db.len());
                }
            }
            (Some(_), Some(_)) => {
                let (Some(ca), Some(cb)) = (ia.next(), ib.next()) else {
                    break first_pad_tiebreak;
                };
                let mut la = ca.to_lowercase();
                let mut lb = cb.to_lowercase();
                loop {
                    match (la.next(), lb.next()) {
                        (None, None) => break,
                        (None, Some(_)) => return Ordering::Less,
                        (Some(_), None) => return Ordering::Greater,
                        (Some(x), Some(y)) => match x.cmp(&y) {
                            Ordering::Equal => continue,
                            non_eq => return non_eq,
                        },
                    }
                }
            }
        }
    }
}

pub fn classify_share_file(filename: &str, is_dir: bool) -> (bool, bool, String) {
    if is_dir {
        return (false, false, "DIR".to_string());
    }

    let lower = filename.trim().to_ascii_lowercase();
    let ext = lower.rsplit_once('.').map(|(_, e)| e).unwrap_or("");

    let is_audio = matches!(
        ext,
        "flac"
            | "wav"
            | "dsf"
            | "dff"
            | "iso"
            | "cue"
            | "ape"
            | "alac"
            | "m4a"
            | "mp3"
            | "wv"
            | "ogg"
            | "opus"
            | "aiff"
            | "aif"
            | "aac"
    );

    if !is_audio {
        if let Some((kind, _, _)) = parse_multivolume_archive_token(filename) {
            let label = if kind == "SPLIT" {
                "分卷包".to_string()
            } else {
                format!("{kind} 分卷")
            };
            return (false, true, label);
        }
        if lower.ends_with(".tar.gz") || lower.ends_with(".tgz") {
            return (false, true, "TAR.GZ".to_string());
        }
        if lower.ends_with(".tar.xz") || lower.ends_with(".txz") {
            return (false, true, "TAR.XZ".to_string());
        }
        if lower.ends_with(".tar.bz2") || lower.ends_with(".tbz2") {
            return (false, true, "TAR.BZ2".to_string());
        }
    }

    let is_archive = matches!(ext, "7z" | "zip" | "rar" | "tar" | "gz" | "bz2" | "xz")
        || SPLIT_ARCHIVE_RE.is_match(&lower);

    let format_label = if ext == "iso" {
        "SACD ISO".to_string()
    } else if !ext.is_empty() && ext.len() <= 8 {
        ext.to_ascii_uppercase()
    } else {
        "FILE".to_string()
    };

    (is_audio, is_archive, format_label)
}

fn share_entry_parent_dir(path: &str) -> &str {
    path.trim_end_matches('/')
        .rsplit_once('/')
        .map(|(p, _)| p)
        .unwrap_or("")
}

fn share_entry_category_rank(entry: &BaiduShareFileEntry) -> u8 {
    if entry.is_dir {
        3
    } else if entry.is_audio {
        0
    } else if entry.is_archive {
        1
    } else {
        2
    }
}

/// Sort share preview entries in natural disc/track/volume order, annotate multi-volume archive
/// groups (`"RAR · 分卷 1/3"`, `"7Z · 分卷 1/2"`), and compute accurate `has_direct_audio`.
pub fn build_baidu_share_preview(
    share_url: String,
    share_id: String,
    uk: String,
    mut files: Vec<BaiduShareFileEntry>,
) -> BaiduSharePreview {
    // Discover multi-volume `(parent_dir_lower, kind, stem_lower)` archive groups first so legacy
    // `.rar` + `.r00`/`.r01` and `.z01`/`.z02` + `.zip` companions sort and group together cleanly.
    let mut split_stems: HashSet<(String, &'static str, String)> = HashSet::new();
    for f in &files {
        if !f.is_dir && f.is_archive {
            if let Some((kind, stem, _)) = parse_multivolume_archive_token(&f.filename) {
                let parent = share_entry_parent_dir(&f.path).to_ascii_lowercase();
                split_stems.insert((parent, kind, stem));
            }
        }
    }

    let archive_sort_token = |entry: &BaiduShareFileEntry| -> Option<(&'static str, String, u32)> {
        if entry.is_dir || !entry.is_archive {
            return None;
        }
        if let Some(tok) = parse_multivolume_archive_token(&entry.filename) {
            return Some(tok);
        }
        let parent = share_entry_parent_dir(&entry.path).to_ascii_lowercase();
        let lower_name = entry.filename.trim().to_ascii_lowercase();
        if let Some(stem) = lower_name.strip_suffix(".rar") {
            if split_stems.contains(&(parent, "RAR", stem.to_string())) {
                return Some(("RAR", stem.to_string(), 1));
            }
        } else if let Some(stem) = lower_name.strip_suffix(".zip") {
            if split_stems.contains(&(parent, "ZIP", stem.to_string())) {
                return Some(("ZIP", stem.to_string(), u32::MAX - 1));
            }
        }
        None
    };

    let vol_tokens: HashMap<u64, (&'static str, String, u32)> = files
        .iter()
        .filter_map(|f| archive_sort_token(f).map(|tok| (f.fs_id, tok)))
        .collect();

    files.sort_by(|a, b| {
        let pa = share_entry_parent_dir(&a.path);
        let pb = share_entry_parent_dir(&b.path);
        natural_cmp_case_insensitive(pa, pb)
            .then_with(|| share_entry_category_rank(a).cmp(&share_entry_category_rank(b)))
            .then_with(|| match (vol_tokens.get(&a.fs_id), vol_tokens.get(&b.fs_id)) {
                (Some((ka, sa, na)), Some((kb, sb, nb))) => natural_cmp_case_insensitive(sa, sb)
                    .then_with(|| ka.cmp(kb))
                    .then_with(|| na.cmp(nb))
                    .then_with(|| natural_cmp_case_insensitive(&a.filename, &b.filename)),
                _ => natural_cmp_case_insensitive(&a.filename, &b.filename),
            })
            .then_with(|| a.fs_id.cmp(&b.fs_id))
    });

    // Group multi-volume archives in sorted order and stamp `"{KIND} · 分卷 {idx}/{total}"`.
    let mut group_indices: HashMap<(String, &'static str, String), Vec<usize>> = HashMap::new();
    for (idx, f) in files.iter().enumerate() {
        if let Some(&(kind, ref stem, _)) = vol_tokens.get(&f.fs_id) {
            let parent = share_entry_parent_dir(&f.path).to_ascii_lowercase();
            group_indices
                .entry((parent, kind, stem.clone()))
                .or_default()
                .push(idx);
        }
    }
    for ((_, kind, _), indices) in group_indices {
        let total = indices.len();
        let display_kind = if kind == "SPLIT" { "分卷包" } else { kind };
        if total >= 2 {
            for (pos, file_idx) in indices.into_iter().enumerate() {
                files[file_idx].format_label =
                    format!("{display_kind} · 分卷 {}/{total}", pos + 1);
            }
        }
    }

    let mut audio_count = 0u32;
    let mut archive_count = 0u32;
    let mut total_bytes = 0u64;
    for f in &files {
        if !f.is_dir {
            if f.is_audio {
                audio_count += 1;
            }
            if f.is_archive {
                archive_count += 1;
            }
            total_bytes = total_bytes.saturating_add(f.size);
        }
    }

    BaiduSharePreview {
        share_url,
        share_id,
        uk,
        files,
        audio_count,
        archive_count,
        total_bytes,
        has_direct_audio: audio_count > 0,
    }
}

fn fast_err_to_app_error(err: FastHttpError) -> AppError {
    match err {
        FastHttpError::NeedLogin(m) => {
            AppError::NeedBaiduLogin(format!("百度网盘网页会话未登录或已过期 ({m})"))
        }
        FastHttpError::NeedCaptcha(m) => {
            AppError::NeedCaptcha(format!("百度网盘触发安全验证码 ({m})，请完成验证后重试"))
        }
        FastHttpError::Fallback(m) => {
            AppError::Network(format!("解析或操作百度分享链接失败: {m}"))
        }
        FastHttpError::Fatal(e) => e,
    }
}

/// Pure-Rust HTTP share file tree preview (zero transfer required):
/// Resolves `shareid`/`uk` + root listing, recursively expands subdirectories up to 3 levels via
/// `GET /share/list` (with `/share/wxlist` dual-engine fallback), and caches results for 5 minutes.
pub async fn list_share_files_http(
    db: &Database,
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

    let (mut active_cookies, bduss_key_opt) = match load_baidu_web_cookies(db, false) {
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
        Err(first_err @ (FastHttpError::NeedLogin(_) | FastHttpError::Fallback(_))) => {
            invalidate_web_cookie_cache();
            let second_res = if let Some((fresh_cookies, fresh_key)) =
                load_baidu_web_cookies(db, true)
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
                Err(second_err @ (FastHttpError::NeedLogin(_) | FastHttpError::Fallback(_))) => {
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
            let (is_audio, is_archive, format_label) = classify_share_file(&entry.filename, false);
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

    let preview = build_baidu_share_preview(
        target_url.to_string(),
        meta.share_id,
        meta.uk,
        files,
    );

    if let Ok(mut guard) = SHARE_PREVIEW_CACHE.write() {
        guard.insert(
            cache_key,
            CachedSharePreview {
                preview: preview.clone(),
                cached_at: Instant::now(),
            },
        );
    }

    let _ = persist_rotated_cookies_to_db(db);
    Ok(preview)
}

/// Execute pure-Rust HTTP `POST /share/transfer` directly.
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
        .map_err(|e| FastHttpError::Fallback(format!("share/transfer network: {e}")))?;
    record_rotated_set_cookies(resp.headers(), None);

    let text = resp
        .text()
        .await
        .map_err(|e| FastHttpError::Fallback(format!("share/transfer read: {e}")))?;
    let json: Value = serde_json::from_str(&text)
        .map_err(|e| FastHttpError::Fallback(format!("share/transfer json: {e}")))?;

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
                Err(FastHttpError::Fallback(format!(
                    "share/transfer errno={other}"
                )))
            }
        }
    }
}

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

async fn try_fast_http_transfer(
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
            let Some((cookies, bduss_key)) = load_baidu_web_cookies(oauth.db(), attempt_reload)
            else {
                return Err(FastHttpError::NeedLogin(
                    "未同步百度网盘网页登录态 (BDUSS)".to_string(),
                ));
            };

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
            return Err(FastHttpError::Fallback(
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
                return Err(FastHttpError::Fallback(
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

/// Resolve a Baidu `dlink` 302 redirect once to obtain the final edge CDN URL for streaming.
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
            let paths: Vec<String> = to_delete
                .into_iter()
                .filter_map(|p| ensure_safe_deletable_cloud_path(&p).ok())
                .collect();
            if !paths.is_empty() {
                debug!("Cleaning {} stale Baidu stream temp dirs", paths.len());
                let _ = oauth.delete_cloud_paths(&paths).await;
            }
        }
    };

    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        handle.spawn(fut);
    }
}

/// Prepare a direct edge CDN streaming URL for a single lossless audio track (`fs_id`)
/// inside a Baidu share:
/// 1. Returns immediately in 0ms if `(share_url, fs_id)` is cached within the last 20 minutes.
/// 2. Otherwise fast-transfers ONLY `[fs_id]` via pure-Rust HTTP to `/apps/<AppDir>/HiResDesk_stream/<hash>/`.
/// 3. Fetches `filemetas(dlink=1)` and resolves the 302 redirect to the final edge CDN URL.
/// 4. Returns `AppError::NeedBaiduLogin` / `AppError::NeedCaptcha` when Kotlin must open the
///    ephemeral single-use WebView dialog to sync cookies.
pub async fn resolve_cloud_stream_url_http(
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

    oauth.ensure_download_auth_ready().await?;

    let mut hasher = Md5::new();
    hasher.update(format!("{norm_share}:{fs_id}").as_bytes());
    let hash_hex = hex::encode(hasher.finalize());
    let short_hash = &hash_hex[..16];

    let stream_parent = format!("{}/HiResDesk_stream", oauth.app_cloud_root());
    let stream_dir = format!("{stream_parent}/{short_hash}");

    let mut cloud_files = oauth.list_dir_recursive(&stream_dir).await.unwrap_or_default();
    if cloud_files.is_empty() {
        let started = Instant::now();
        cloud_files = try_fast_http_transfer(
            oauth,
            &target_url,
            &pwd_clean,
            &stream_dir,
            Some(&[fs_id]),
            &stream_parent,
        )
        .await
        .map_err(|e| {
            if matches!(e, FastHttpError::NeedLogin(_)) {
                let _ = oauth.set_web_session_ready(false);
                invalidate_web_cookie_cache();
            }
            fast_err_to_app_error(e)
        })?;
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

    let mut resolved_url: Option<String> = None;
    let mut filename = target_entry.server_filename.clone();

    // Primary path (works in Zero-AppKey Pure-BDUSS mode AND SVIP unthrottled mode):
    let web_bduss = resolve_svip_bduss(oauth.db());
    let uid_hint = oauth.cached_uk();
    let located = oauth
        .locate_download_urls(
            &target_entry.path,
            web_bduss.as_deref(),
            uid_hint.as_deref(),
        )
        .await;
    if let Some(first_located) = located.into_iter().next() {
        resolved_url = Some(first_located.url);
    }

    // Fallback path via OAuth `xpan/multimedia?method=filemetas` `dlink` when available:
    if resolved_url.is_none() {
        let metas = oauth.get_file_metas(&[target_entry.fs_id]).await?;
        let (meta_filename, dlink) = metas
            .into_iter()
            .find_map(|m| m.dlink.map(|dl| (m.filename, dl)))
            .ok_or_else(|| {
                AppError::NotFound("百度接口未返回该音频文件的播放直链 (dlink)".to_string())
            })?;
        if !meta_filename.is_empty() {
            filename = meta_filename;
        }
        resolved_url = Some(resolve_dlink_final_cdn_url(download_http, oauth, &dlink).await?);
    }

    let final_stream_url = resolved_url.ok_or_else(|| {
        AppError::NotFound("未能解析百度网盘云端无损播放直链，请检查网盘登录态".to_string())
    })?;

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

    let _ = persist_rotated_cookies_to_db(oauth.db());
    spawn_stale_stream_cleanup(oauth.clone());
    Ok((final_stream_url, filename))
}

/// Safely clean a single task's cloud temp directory strictly inside `HiResDesk_tmp/task_*`.
///
/// - Never deletes parent `/apps/<app_dir>`, `/<app_dir>`, or `.../HiResDesk_tmp` itself.
/// - Gracefully treats already-deleted remote paths (`errno == -9`, HTTP `404`, `31066`,
///   or file-not-exist responses) as `Ok(())` without failing or polluting warning logs.
pub async fn cleanup_cloud_temp_path(oauth: &BaiduOAuthClient, raw_path: &str) -> AppResult<()> {
    let trimmed = raw_path.trim();
    if trimmed.is_empty() {
        return Ok(());
    }
    let _ = validate_cleanup_cloud_temp_path(trimmed)?;
    let normalized = oauth.normalize_cloud_temp_path(trimmed);
    let canonical = validate_cleanup_cloud_temp_path(&normalized)?;

    match oauth.delete_cloud_paths(&[canonical.clone()]).await {
        Ok(()) => {
            let _ = persist_rotated_cookies_to_db(oauth.db());
            Ok(())
        }
        Err(err) if is_cloud_path_not_found_error(&err) => {
            debug!(
                "Cloud temp path already deleted on Baidu Netdisk (treated as Ok): {}",
                canonical
            );
            let _ = persist_rotated_cookies_to_db(oauth.db());
            Ok(())
        }
        Err(err) => Err(err),
    }
}

/// Select orphaned cloud temp paths strictly inside a temp root directory whose `server_mtime`
/// is older than `max_age_secs` relative to `now_ts`.
pub(crate) fn select_orphan_cloud_temp_paths(
    entries: &[BaiduFileEntry],
    now_ts: i64,
    max_age_secs: i64,
) -> Vec<String> {
    let clamped_age = max_age_secs.max(0);
    let cutoff = now_ts.saturating_sub(clamped_age).max(0) as u64;
    let mut out = Vec::new();
    for entry in entries {
        let Ok(canonical) = ensure_safe_deletable_cloud_path(&entry.path) else {
            continue;
        };
        let is_old = if clamped_age == 0 {
            entry.server_mtime == 0 || entry.server_mtime <= cutoff
        } else {
            entry.server_mtime > 0 && entry.server_mtime < cutoff
        };
        if is_old {
            out.push(canonical);
        }
    }
    out
}

/// Clean orphaned `/HiResDesk/HiResDesk_tmp/<id>` subdirectories (and stale temp files) older
/// than `max_age_secs` after failed/abandoned transfers.
pub async fn sweep_orphan_cloud_temp_dirs_http(
    oauth: &BaiduOAuthClient,
    temp_root: &str,
    max_age_secs: i64,
) -> Result<usize, String> {
    let normalized = oauth.normalize_cloud_temp_path(temp_root);
    let Some(canonical_root) = canonicalize_safe_cloud_path(&normalized) else {
        return Err(format!("拒绝清理不安全的云端根目录: {}", normalized.trim()));
    };
    if !is_safe_cloud_temp_root(&canonical_root) {
        return Err(format!("拒绝清理受保护的云端目录: {canonical_root}"));
    }

    let entries = match oauth.list_dir_shallow(&canonical_root).await {
        Ok(entries) => entries,
        Err(err) if is_cloud_path_not_found_error(&err) => {
            debug!("Cloud temp root does not exist yet ({canonical_root}), nothing to sweep");
            let _ = persist_rotated_cookies_to_db(oauth.db());
            return Ok(0);
        }
        Err(err) => return Err(format!("枚举云端临时目录失败 ({canonical_root}): {err}")),
    };
    let required_prefix = format!("{canonical_root}/");
    let to_delete: Vec<String> =
        select_orphan_cloud_temp_paths(&entries, Utc::now().timestamp(), max_age_secs)
            .into_iter()
            .filter(|p| p.starts_with(&required_prefix))
            .collect();
    if to_delete.is_empty() {
        let _ = persist_rotated_cookies_to_db(oauth.db());
        return Ok(0);
    }

    let mut deleted = 0usize;
    for chunk in to_delete.chunks(100) {
        match oauth.delete_cloud_paths(chunk).await {
            Ok(()) => {
                deleted = deleted.saturating_add(chunk.len());
            }
            Err(err) if is_cloud_path_not_found_error(&err) => {
                debug!(
                    "Cloud temp entries already deleted under {canonical_root} (treated as Ok)"
                );
            }
            Err(err) => {
                return Err(format!(
                    "清理云端过期临时目录失败 ({canonical_root}): {err}"
                ));
            }
        }
    }
    let _ = persist_rotated_cookies_to_db(oauth.db());
    if deleted > 0 {
        info!("Swept {deleted} orphan cloud temp entries under {canonical_root}");
    }
    Ok(deleted)
}

/// Resolve a fresh direct CDN download URL for an existing cloud file path (including
/// Pure-BDUSS expired link refresh in `downloader.rs`).
pub async fn resolve_cloud_file_download_url_http(
    oauth: &BaiduOAuthClient,
    cloud_path: &str,
) -> AppResult<LocatedDownloadUrl> {
    let normalized = oauth.normalize_cloud_temp_path(cloud_path);
    let web_bduss = resolve_svip_bduss(oauth.db());
    let has_oauth = oauth.has_oauth_credentials();
    if web_bduss.is_none() && !has_oauth {
        return Err(AppError::NeedBaiduLogin(
            "尚未登录百度网盘，无法刷新云端文件下载直链".to_string(),
        ));
    }

    let uid_hint = oauth.cached_uk();
    let located = oauth
        .locate_download_urls(&normalized, web_bduss.as_deref(), uid_hint.as_deref())
        .await;
    let _ = persist_rotated_cookies_to_db(oauth.db());

    located.into_iter().next().ok_or_else(|| {
        AppError::NotFound(format!(
            "未能刷新百度云端文件直链 ({normalized})，请检查文件是否存在或重新登录"
        ))
    })
}

impl BaiduOAuthClient {
    /// Safely clean a single child `task_*` path inside `HiResDesk_tmp/`, treating
    /// already-deleted remote paths (`errno == -9` / `404` / file-not-exist) as `Ok(())`.
    pub async fn cleanup_cloud_temp_path(&self, raw_path: &str) -> AppResult<()> {
        cleanup_cloud_temp_path(self, raw_path).await
    }

    /// Clean orphaned `/HiResDesk/HiResDesk_tmp/<id>` directories older than `max_age_secs`.
    pub async fn sweep_orphan_cloud_temp_dirs(
        &self,
        temp_root: &str,
        max_age_secs: i64,
    ) -> Result<usize, String> {
        sweep_orphan_cloud_temp_dirs_http(self, temp_root, max_age_secs).await
    }

    /// Resolve a fresh direct download URL for `cloud_path` (Pure-BDUSS + OAuth compatible).
    pub async fn resolve_cloud_file_download_url(
        &self,
        cloud_path: &str,
    ) -> AppResult<LocatedDownloadUrl> {
        resolve_cloud_file_download_url_http(self, cloud_path).await
    }
}

impl crate::baidu::BaiduService {
    /// Safely clean a single child `task_*` path inside `HiResDesk_tmp/`, treating
    /// already-deleted remote paths (`errno == -9` / `404` / file-not-exist) as `Ok(())`.
    pub async fn cleanup_cloud_temp_path(&self, raw_path: &str) -> AppResult<()> {
        self.oauth().cleanup_cloud_temp_path(raw_path).await
    }

    /// Clean orphaned `/HiResDesk/HiResDesk_tmp/<id>` directories older than `max_age_secs`.
    pub async fn sweep_orphan_cloud_temp_dirs(
        &self,
        temp_root: &str,
        max_age_secs: i64,
    ) -> Result<usize, String> {
        self.oauth()
            .sweep_orphan_cloud_temp_dirs(temp_root, max_age_secs)
            .await
    }

    /// Resolve a fresh direct download URL for `cloud_path` (Pure-BDUSS + OAuth compatible).
    pub async fn resolve_cloud_file_download_url(
        &self,
        cloud_path: &str,
    ) -> AppResult<LocatedDownloadUrl> {
        self.oauth()
            .resolve_cloud_file_download_url(cloud_path)
            .await
    }
}

/// Pure-Rust HTTP Baidu share transfer into `dest_cloud_dir`
/// (`/apps/<app_dir_name>/HiResDesk_tmp/<task_id>`).
///
/// Returns `Err(AppError::NeedBaiduLogin)` or `Err(AppError::NeedCaptcha)` when Baidu
/// requires interactive login or verification so Android Kotlin can open the ephemeral
/// single-use WebView dialog, sync cookies via `import_web_cookies`, destroy the WebView
/// immediately, and retry pure-Rust transfer.
#[allow(clippy::too_many_arguments)]
pub async fn transfer_share_to_app_dir<F>(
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

    let normalized_dest = oauth.normalize_cloud_temp_path(dest_cloud_dir);
    let dest_cloud_dir = normalized_dest.as_str();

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
        Some(ids) if !ids.is_empty() => format!("（精准分曲 {} 项）", ids.len()),
        _ => String::new(),
    };
    on_status(format!("正在转存至网盘目录{track_hint}..."));

    let tmp_parent = dest_cloud_dir
        .trim_end_matches('/')
        .rsplit_once('/')
        .map(|(parent, _)| parent.trim())
        .filter(|p| !p.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("{}/HiResDesk_tmp", oauth.app_cloud_root()));

    let (quota_res, fast_res) = tokio::join!(
        oauth.get_quota_cached(Duration::from_secs(300)),
        try_fast_http_transfer(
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

    match fast_res {
        Ok(files) => {
            let _ = persist_rotated_cookies_to_db(oauth.db());
            let total_bytes: u64 = files.iter().map(|f| f.size).sum();
            info!(
                "Pure-Rust HTTP transfer succeeded in {:?} at {}: {} files ({} bytes)",
                started.elapsed(),
                dest_cloud_dir,
                files.len(),
                total_bytes
            );
            Ok(TransferOutcome::Transferred {
                cloud_dir: dest_cloud_dir.to_string(),
                files,
                total_bytes,
            })
        }
        Err(FastHttpError::Fatal(err)) => Err(err),
        Err(FastHttpError::NeedLogin(reason)) => {
            warn!("Pure-Rust HTTP transfer needs Baidu web login: {reason}");
            let _ = oauth.set_web_session_ready(false);
            invalidate_web_cookie_cache();
            Err(AppError::NeedBaiduLogin(format!(
                "百度网盘网页登录态已过期或未同步 ({reason})"
            )))
        }
        Err(FastHttpError::NeedCaptcha(reason)) => {
            warn!("Pure-Rust HTTP transfer hit CAPTCHA: {reason}");
            Err(AppError::NeedCaptcha(format!(
                "百度网盘触发安全验证码 ({reason})"
            )))
        }
        Err(FastHttpError::Fallback(reason)) => Err(AppError::Network(format!(
            "百度网盘转存失败: {reason}"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_cookie_header_and_normalize_url() {
        let map = parse_cookie_header("Cookie: BAIDUID=abc123; BDUSS=my_secret_bduss; STOKEN=tok1");
        assert_eq!(map.get("BDUSS").map(String::as_str), Some("my_secret_bduss"));
        assert_eq!(map.get("STOKEN").map(String::as_str), Some("tok1"));

        let bare = parse_cookie_header("  raw_pasted_bduss_token_value_1234567890  ");
        assert_eq!(
            bare.get("BDUSS").map(String::as_str),
            Some("raw_pasted_bduss_token_value_1234567890")
        );

        let u = normalize_share_url("https://yun.baidu.com/s/1AbCdEf", Some("hifi")).unwrap();
        assert_eq!(u.as_str(), "https://pan.baidu.com/s/1AbCdEf?pwd=hifi");

        let bad = normalize_share_url("https://evil.example/s/123", None);
        assert!(matches!(bad, Err(AppError::SecurityViolation(_))));
    }

    #[test]
    fn ssr_json_and_wxlist_parsing() {
        let html = r#"<script id="locals-data" type="application/json">{"uk":0,"share_uk":"1103733552460","shareid":21378692022,"file_list":[{"fs_id":778899,"server_filename":"01.flac","path":"/01.flac","size":1024,"isdir":0}]}</script>"#;
        let json = extract_share_ssr_json(html).unwrap();
        assert_eq!(
            extract_sharer_uk_from_ssr_json(&json).as_deref(),
            Some("1103733552460")
        );
        let wx = r#"{"errno":0,"data":{"shareid":21378692022,"uk":"1103733552460","list":[{"fs_id":1234,"server_filename":"Album.7z","path":"/Album.7z","size":1048576,"isdir":0}]}}"#;
        let (sid, uk, list) = parse_share_wxlist_json(wx).unwrap();
        assert_eq!(sid, "21378692022");
        assert_eq!(uk, "1103733552460");
        assert_eq!(list.len(), 1);
    }

    #[test]
    fn bduss_strictly_preferred_over_bduss_bfess_and_snapshot_rollback() {
        let both = parse_cookie_header(
            "BAIDUID=123; BDUSS_BFESS=stale_bfess_token_0000000000; BDUSS=fresh_primary_bduss_1111111111",
        );
        assert_eq!(
            raw_bduss_from_map(&both).as_deref(),
            Some("fresh_primary_bduss_1111111111")
        );

        let mut blank_primary = HashMap::new();
        blank_primary.insert("BDUSS".to_string(), "   ".to_string());
        blank_primary.insert(
            "BDUSS_BFESS".to_string(),
            "fallback_bfess_2222222222".to_string(),
        );
        assert_eq!(
            raw_bduss_from_map(&blank_primary).as_deref(),
            Some("fallback_bfess_2222222222")
        );

        let db = Database::new_in_memory().unwrap();
        db.set_secret(
            SECRET_BAIDU_WEB_COOKIES,
            r#"{"BDUSS":"saved_valid_bduss_9999"}"#,
        )
        .unwrap();
        db.set_secret(SECRET_BAIDU_WEB_BDUSS, "saved_valid_bduss_9999")
            .unwrap();
        db.set_secret(SECRET_BAIDU_WEB_SESSION_READY, "1").unwrap();

        let snap = capture_web_cookies_snapshot(&db);
        db.set_secret(SECRET_BAIDU_WEB_BDUSS, "overwritten_stale_bfess")
            .unwrap();
        db.set_secret(SECRET_BAIDU_WEB_SESSION_READY, "0").unwrap();

        rollback_web_cookies_snapshot(&db, &snap);
        assert_eq!(
            db.get_secret(SECRET_BAIDU_WEB_BDUSS).unwrap().as_deref(),
            Some("saved_valid_bduss_9999")
        );
        assert_eq!(
            db.get_secret(SECRET_BAIDU_WEB_SESSION_READY)
                .unwrap()
                .as_deref(),
            Some("1")
        );
    }

    #[tokio::test]
    async fn web_dir_prefixes_login_status_uk_and_filemetas_dlink_302_fallback() {
        // 1. `/apps` virtual root is strictly skipped in build_cloud_dir_create_prefixes
        assert!(build_cloud_dir_create_prefixes("/apps").is_empty());
        assert_eq!(
            build_cloud_dir_create_prefixes("/apps/HiResDesk/HiResDesk_tmp/task_1"),
            vec![
                "/apps/HiResDesk".to_string(),
                "/apps/HiResDesk/HiResDesk_tmp".to_string(),
                "/apps/HiResDesk/HiResDesk_tmp/task_1".to_string(),
            ]
        );
        assert_eq!(
            build_cloud_dir_create_prefixes("/HiResDesk/HiResDesk_tmp/task_1"),
            vec![
                "/HiResDesk".to_string(),
                "/HiResDesk/HiResDesk_tmp".to_string(),
                "/HiResDesk/HiResDesk_tmp/task_1".to_string(),
            ]
        );

        // 2. `/api/loginStatus` extracts `uk`, `username`, and `bdstoken`
        let ls_json = r#"{"errno":0,"login_info":{"username":"HiFiMaster","uk":"1103733552460","bdstoken":"abcdef0123456789abcdef"}}"#;
        let (uk, uname, bdstok, expired) = parse_login_status_json(ls_json);
        assert!(!expired);
        assert_eq!(uk, Some(1103733552460));
        assert_eq!(uname.as_deref(), Some("HiFiMaster"));
        assert_eq!(bdstok.as_deref(), Some("abcdef0123456789abcdef"));

        // 3. `/api/filemetas` extracts `info[0].dlink`
        let fm_json = r#"{"errno":0,"info":[{"fs_id":9988,"dlink":"https://d.pcs.baidu.com/file/test?sign=123"}]}"#;
        assert_eq!(
            extract_dlink_from_web_filemetas_json(fm_json).as_deref(),
            Some("https://d.pcs.baidu.com/file/test?sign=123")
        );

        // 4. Loopback 302 redirect test: hop 0 receives Cookie & returns 302 -> hop 1 (no Cookie) returns 206
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let cdn_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let cdn_port = cdn_listener.local_addr().unwrap().port();
        let cdn_task = tokio::spawn(async move {
            let (mut sock, _) = cdn_listener.accept().await.unwrap();
            let mut buf = vec![0u8; 4096];
            let n = sock.read(&mut buf).await.unwrap();
            let req = String::from_utf8_lossy(&buf[..n]).to_string();
            assert!(
                !req.to_ascii_lowercase().contains("\ncookie:"),
                "CDN hop must not require Cookie header: {req}"
            );
            assert!(req.to_ascii_lowercase().contains("range: bytes=0-0"));
            let resp = "HTTP/1.1 206 Partial Content\r\nContent-Type: application/octet-stream\r\nContent-Range: bytes 0-0/1024\r\nContent-Length: 1\r\nConnection: close\r\n\r\nX";
            sock.write_all(resp.as_bytes()).await.unwrap();
        });

        let pcs_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let pcs_port = pcs_listener.local_addr().unwrap().port();
        let pcs_task = tokio::spawn(async move {
            let (mut sock, _) = pcs_listener.accept().await.unwrap();
            let mut buf = vec![0u8; 4096];
            let n = sock.read(&mut buf).await.unwrap();
            let req = String::from_utf8_lossy(&buf[..n]).to_string();
            assert!(
                req.contains("BDUSS=test_bduss_123") && req.contains("STOKEN=test_stoken_456"),
                "Initial dlink hop must send full web cookies: {req}"
            );
            let resp = format!(
                "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:{cdn_port}/file/presigned.flac?sign=ok\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            );
            sock.write_all(resp.as_bytes()).await.unwrap();
        });

        let mut cookies = HashMap::new();
        cookies.insert("BDUSS".to_string(), "test_bduss_123".to_string());
        cookies.insert("STOKEN".to_string(), "test_stoken_456".to_string());
        let dlink = format!("http://127.0.0.1:{pcs_port}/file/raw_dlink");
        let located = resolve_web_dlink_302_cdn_url(&dlink, &cookies)
            .await
            .expect("must resolve 302 redirect to CDN URL");
        assert_eq!(
            located.url,
            format!("http://127.0.0.1:{cdn_port}/file/presigned.flac?sign=ok")
        );
        assert_eq!(located.user_agent, BAIDU_SVIP_P2SP_UA);
        let _ = tokio::join!(pcs_task, cdn_task);
    }

    #[test]
    fn parse_cookie_header_handles_bare_base64_bduss_padding_json_netscape_and_multiline() {
        // 1. Real 192-char Base64 Baidu BDUSS ending in single `=` padding
        let bare_1eq = format!("{}=", &"UlBfm5xYz0987654321_-+/|AbCdEfGh".repeat(6)[..191]);
        assert_eq!(bare_1eq.len(), 192);
        assert!(bare_1eq.ends_with('=') && !bare_1eq.ends_with("=="));
        let map_1eq = parse_cookie_header(&format!("  {bare_1eq} \r\n"));
        assert_eq!(map_1eq.get("BDUSS").map(String::as_str), Some(bare_1eq.as_str()));

        // 2. Real 192-char Base64 Baidu BDUSS ending in double `==` padding
        let bare_2eq = format!("{}==", &"UlBfm5xYz0987654321_-+/|AbCdEfGh".repeat(6)[..190]);
        assert_eq!(bare_2eq.len(), 192);
        assert!(bare_2eq.ends_with("=="));
        let map_2eq = parse_cookie_header(&bare_2eq);
        assert_eq!(map_2eq.get("BDUSS").map(String::as_str), Some(bare_2eq.as_str()));

        // 3. Bare Base64 BDUSS ending in `===` or prefixed with `Cookie:` / soft-wrapped lines
        let bare_3eq = format!("{}===", "A1b2C3d4E5f6G7h8I9j0".repeat(3));
        assert_eq!(
            parse_cookie_header(&format!("Cookie: {bare_3eq}"))
                .get("BDUSS")
                .map(String::as_str),
            Some(bare_3eq.as_str())
        );
        let wrapped_2eq = format!("{}\r\n{}", &bare_2eq[..96], &bare_2eq[96..]);
        assert_eq!(
            parse_cookie_header(&wrapped_2eq)
                .get("BDUSS")
                .map(String::as_str),
            Some(bare_2eq.as_str())
        );

        // 4. Empty `BDUSS=` must NOT be accepted
        assert!(parse_cookie_header("BDUSS=").is_empty());

        // 5. JSON object & Cookie-Editor JSON array formats (preserving trailing `==`)
        let json_obj = format!(
            r#"{{"BDUSS": "{bare_2eq}", "STOKEN": "stoken_val_88="}}"#
        );
        let map_json = parse_cookie_header(&json_obj);
        assert_eq!(map_json.get("BDUSS").map(String::as_str), Some(bare_2eq.as_str()));
        assert_eq!(map_json.get("STOKEN").map(String::as_str), Some("stoken_val_88="));

        let json_arr = format!(
            r#"[
                {{"domain":".example.com","name":"BDUSS","value":"wrong_site_cookie"}},
                {{"domain":".baidu.com","name":"BDUSS","value":"{bare_1eq}"}},
                {{"domain":".pan.baidu.com","name":"STOKEN","value":"st_cookie_editor=="}}
            ]"#
        );
        let map_arr = parse_cookie_header(&json_arr);
        assert_eq!(map_arr.get("BDUSS").map(String::as_str), Some(bare_1eq.as_str()));
        assert_eq!(
            map_arr.get("STOKEN").map(String::as_str),
            Some("st_cookie_editor==")
        );

        // 6. Netscape `cookies.txt` lines (including `#HttpOnly_.baidu.com` & non-baidu domain skip)
        let netscape = format!(
            "# Netscape HTTP Cookie File\n\
             .other.org\tTRUE\t/\tFALSE\t1893456000\tBDUSS\twrong_domain_val\n\
             #HttpOnly_.baidu.com\tTRUE\t/\tTRUE\t1893456000\tBDUSS\t{bare_2eq}\n\
             .pan.baidu.com\tTRUE\t/\tTRUE\t1893456000\tSTOKEN\tst_netscape_123=\n"
        );
        let map_ns = parse_cookie_header(&netscape);
        assert_eq!(map_ns.get("BDUSS").map(String::as_str), Some(bare_2eq.as_str()));
        assert_eq!(
            map_ns.get("STOKEN").map(String::as_str),
            Some("st_netscape_123=")
        );

        // 7. Multi-line `BDUSS=...` & `Set-Cookie:` lines ignoring Path/Domain/Max-Age attributes
        let multiline = format!(
            "Set-Cookie: BDUSS={bare_1eq}; Path=/; Domain=.baidu.com; Max-Age=31536000; HttpOnly\n\
             STOKEN=multi_stoken_99=="
        );
        let map_ml = parse_cookie_header(&multiline);
        assert_eq!(map_ml.get("BDUSS").map(String::as_str), Some(bare_1eq.as_str()));
        assert_eq!(
            map_ml.get("STOKEN").map(String::as_str),
            Some("multi_stoken_99==")
        );
        assert!(!map_ml.contains_key("Path"));
        assert!(!map_ml.contains_key("Domain"));
    }

    #[test]
    fn share_preview_multivolume_archives_natural_track_order_and_has_direct_audio() {
        let make_entry = |fs_id: u64, path: &str, size: u64| -> BaiduShareFileEntry {
            let filename = path.rsplit('/').next().unwrap_or(path).to_string();
            let (is_audio, is_archive, format_label) = classify_share_file(&filename, false);
            BaiduShareFileEntry {
                fs_id,
                filename,
                path: path.to_string(),
                size,
                is_dir: false,
                is_audio,
                is_archive,
                format_label,
            }
        };

        // 1. Archive-only share (multi-volume .partN.rar + .7z.NNN) -> has_direct_audio MUST be false
        let archive_preview = build_baidu_share_preview(
            "https://pan.baidu.com/s/1ArchiveOnly".to_string(),
            "1001".to_string(),
            "2002".to_string(),
            vec![
                make_entry(3, "/Master.part10.rar", 500),
                make_entry(1, "/Master.part1.rar", 1000),
                make_entry(2, "/Master.part2.rar", 1000),
                make_entry(5, "/Bonus.7z.002", 400),
                make_entry(4, "/Bonus.7z.001", 800),
            ],
        );
        assert!(!archive_preview.has_direct_audio);
        assert_eq!(archive_preview.audio_count, 0);
        assert_eq!(archive_preview.archive_count, 5);
        assert_eq!(archive_preview.total_bytes, 3700);
        let arch_names: Vec<&str> = archive_preview
            .files
            .iter()
            .map(|f| f.filename.as_str())
            .collect();
        assert_eq!(
            arch_names,
            vec![
                "Bonus.7z.001",
                "Bonus.7z.002",
                "Master.part1.rar",
                "Master.part2.rar",
                "Master.part10.rar",
            ]
        );
        assert_eq!(archive_preview.files[0].format_label, "7Z · 分卷 1/2");
        assert_eq!(archive_preview.files[1].format_label, "7Z · 分卷 2/2");
        assert_eq!(archive_preview.files[2].format_label, "RAR · 分卷 1/3");
        assert_eq!(archive_preview.files[3].format_label, "RAR · 分卷 2/3");
        assert_eq!(archive_preview.files[4].format_label, "RAR · 分卷 3/3");

        // 2. Direct audio share -> has_direct_audio == true & natural disc/track sorting (`1`, `02`, `10`)
        let audio_preview = build_baidu_share_preview(
            "https://pan.baidu.com/s/1AudioTracks".to_string(),
            "1002".to_string(),
            "2002".to_string(),
            vec![
                make_entry(14, "/CD10/01. Encore.flac", 40_000_000),
                make_entry(12, "/CD1/10. Finale.flac", 55_000_000),
                make_entry(15, "/CD1/cover.jpg", 800_000),
                make_entry(11, "/CD1/02. Adagio.flac", 42_000_000),
                make_entry(10, "/CD1/1. Overture.flac", 38_000_000),
                make_entry(13, "/CD2/01. Scherzo.dsf", 120_000_000),
            ],
        );
        assert!(audio_preview.has_direct_audio);
        assert_eq!(audio_preview.audio_count, 5);
        assert_eq!(audio_preview.archive_count, 0);
        let ordered_paths: Vec<&str> = audio_preview
            .files
            .iter()
            .map(|f| f.path.as_str())
            .collect();
        assert_eq!(
            ordered_paths,
            vec![
                "/CD1/1. Overture.flac",
                "/CD1/02. Adagio.flac",
                "/CD1/10. Finale.flac",
                "/CD1/cover.jpg",
                "/CD2/01. Scherzo.dsf",
                "/CD10/01. Encore.flac",
            ]
        );
    }

    #[test]
    fn classify_share_file_includes_sacd_iso_and_cue_in_audio_only() {
        let (iso_audio, iso_arch, iso_label) = classify_share_file("Kind_of_Blue_SACD.iso", false);
        assert!(iso_audio, ".iso (SACD ISO) must be classified as audio");
        assert!(!iso_arch, ".iso must not be treated as a zip/rar archive");
        assert_eq!(iso_label, "SACD ISO");

        let (cue_audio, cue_arch, cue_label) = classify_share_file("Album.CD1.CUE", false);
        assert!(cue_audio, ".cue sidecar must be classified as audio");
        assert!(!cue_arch, ".cue must not be treated as an archive");
        assert_eq!(cue_label, "CUE");

        let (rar_audio, rar_arch, _) = classify_share_file("Album.rar", false);
        assert!(!rar_audio);
        assert!(rar_arch);
    }

    #[test]
    fn rotated_set_cookies_persist_and_skip_bdclnd_and_deletions() {
        invalidate_all_web_caches();
        let db = Database::new_in_memory().unwrap();

        let mut initial = HashMap::new();
        initial.insert("BDUSS".to_string(), "initial_bduss_1234567890".to_string());
        initial.insert("STOKEN".to_string(), "old_stoken_111".to_string());
        if let Ok(mut g) = WEB_COOKIE_CACHE.write() {
            *g = Some(CachedWebCookies {
                cookies: initial.clone(),
                bduss_key: bduss_key_from_map(&initial).unwrap(),
                fetched_at: Instant::now(),
            });
        }

        let seen_cb = Arc::new(Mutex::new(Vec::<String>::new()));
        let seen_cb_clone = Arc::clone(&seen_cb);
        set_rotated_cookie_callback(Some(Arc::new(move |map| {
            if let Some(st) = map.get("STOKEN") {
                seen_cb_clone.lock().unwrap().push(st.clone());
            }
        })));

        let mut headers = HeaderMap::new();
        headers.append(
            SET_COOKIE,
            HeaderValue::from_static("STOKEN=rotated_stoken_222; Path=/; Domain=.pan.baidu.com; HttpOnly"),
        );
        headers.append(
            SET_COOKIE,
            HeaderValue::from_static("BDCLND=per_share_secret; Path=/; Domain=.pan.baidu.com"),
        );
        headers.append(
            SET_COOKIE,
            HeaderValue::from_static("BDUSS=deleted; Max-Age=0; Domain=.baidu.com"),
        );
        headers.append(
            SET_COOKIE,
            HeaderValue::from_static("TRACK=evil; Domain=.example.com"),
        );

        record_rotated_set_cookies(&headers, None);
        assert!(has_rotated_cookies());
        assert_eq!(*seen_cb.lock().unwrap(), vec!["rotated_stoken_222".to_string()]);

        assert!(persist_rotated_cookies_to_db(&db).unwrap());
        assert!(!has_rotated_cookies());
        assert!(drain_rotated_cookies().is_none());

        let saved_json = db.get_secret(SECRET_BAIDU_WEB_COOKIES).unwrap().unwrap();
        let saved: HashMap<String, String> = serde_json::from_str(&saved_json).unwrap();
        assert_eq!(saved.get("STOKEN").map(String::as_str), Some("rotated_stoken_222"));
        assert_eq!(saved.get("BDUSS").map(String::as_str), Some("initial_bduss_1234567890"));
        assert!(!saved.contains_key("BDCLND"));
        assert!(!saved.contains_key("TRACK"));

        set_rotated_cookie_callback(None);
        invalidate_all_web_caches();
    }

    #[test]
    fn select_orphan_cloud_temp_paths_filters_by_age_and_guards_root() {
        let now = 1_700_000_000i64;
        let entries = vec![
            BaiduFileEntry {
                fs_id: 1,
                path: "/HiResDesk/HiResDesk_tmp/old_task".to_string(),
                server_filename: "old_task".to_string(),
                size: 0,
                isdir: 1,
                md5: None,
                server_mtime: (now - 7200) as u64,
            },
            BaiduFileEntry {
                fs_id: 2,
                path: "/HiResDesk/HiResDesk_tmp/fresh_task".to_string(),
                server_filename: "fresh_task".to_string(),
                size: 0,
                isdir: 1,
                md5: None,
                server_mtime: (now - 60) as u64,
            },
            BaiduFileEntry {
                fs_id: 3,
                path: "/HiResDesk/HiResDesk_tmp/unknown_mtime".to_string(),
                server_filename: "unknown_mtime".to_string(),
                size: 0,
                isdir: 1,
                md5: None,
                server_mtime: 0,
            },
            BaiduFileEntry {
                fs_id: 4,
                path: "/apps".to_string(),
                server_filename: "apps".to_string(),
                size: 0,
                isdir: 1,
                md5: None,
                server_mtime: (now - 86400) as u64,
            },
            BaiduFileEntry {
                fs_id: 5,
                path: "/apps/HiResDesk".to_string(),
                server_filename: "HiResDesk".to_string(),
                size: 0,
                isdir: 1,
                md5: None,
                server_mtime: (now - 86400) as u64,
            },
            BaiduFileEntry {
                fs_id: 6,
                path: "/apps/HiResDesk/HiResDesk_tmp".to_string(),
                server_filename: "HiResDesk_tmp".to_string(),
                size: 0,
                isdir: 1,
                md5: None,
                server_mtime: (now - 86400) as u64,
            },
        ];

        assert_eq!(
            select_orphan_cloud_temp_paths(&entries, now, 3600),
            vec!["/HiResDesk/HiResDesk_tmp/old_task".to_string()]
        );
        assert_eq!(
            select_orphan_cloud_temp_paths(&entries, now, 0),
            vec![
                "/HiResDesk/HiResDesk_tmp/old_task".to_string(),
                "/HiResDesk/HiResDesk_tmp/fresh_task".to_string(),
                "/HiResDesk/HiResDesk_tmp/unknown_mtime".to_string(),
            ]
        );
    }

    #[test]
    fn cleanup_cloud_temp_path_guards_parents_and_handles_missing_remote_responses() {
        // Strictly allow child `task_*` paths inside `HiResDesk_tmp/`.
        assert_eq!(
            validate_cleanup_cloud_temp_path("/apps/HiResDesk/HiResDesk_tmp/task_abc123/").unwrap(),
            "/apps/HiResDesk/HiResDesk_tmp/task_abc123"
        );
        assert_eq!(
            validate_cleanup_cloud_temp_path("/HiResDesk/HiResDesk_tmp/task_xyz").unwrap(),
            "/HiResDesk/HiResDesk_tmp/task_xyz"
        );
        assert_eq!(
            validate_cleanup_cloud_temp_path("/apps/MyApp/HiResDesk_tmp/task_42/disc.zip").unwrap(),
            "/apps/MyApp/HiResDesk_tmp/task_42/disc.zip"
        );

        // Strictly reject parents, roots, traversal, and non-`task_*` targets.
        for forbidden in [
            "",
            "/",
            "/apps",
            "/apps/HiResDesk",
            "/apps/HiResDesk/",
            "/apps/HiResDesk/HiResDesk_tmp",
            "/apps/HiResDesk/HiResDesk_tmp/",
            "/HiResDesk",
            "/HiResDesk/HiResDesk_tmp",
            "/apps/HiResDesk/HiResDesk_tmp/not_a_task",
            "/apps/HiResDesk/HiResDesk_tmp/task_",
            "/apps/HiResDesk/HiResDesk_tmp/task_123/..",
            "/apps/HiResDesk/HiResDesk_stream/abcdef0123456789",
            "apps/HiResDesk/HiResDesk_tmp/task_123",
        ] {
            assert!(
                validate_cleanup_cloud_temp_path(forbidden).is_err(),
                "expected validate_cleanup_cloud_temp_path to reject: {forbidden}"
            );
        }

        // Already-deleted remote responses (`errno == -9`, HTTP `404`, `31066`, file-not-exist) -> Ok(()).
        assert!(parse_web_delete_response(StatusCode::NOT_FOUND, "404 Not Found").is_ok());
        assert!(parse_web_delete_response(StatusCode::OK, r#"{"errno":-9}"#).is_ok());
        assert!(parse_web_delete_response(StatusCode::OK, r#"{"errno":404}"#).is_ok());
        assert!(parse_web_delete_response(
            StatusCode::OK,
            r#"{"errno":31066,"errmsg":"file does not exist"}"#
        )
        .is_ok());
        assert!(parse_web_delete_response(
            StatusCode::OK,
            r#"{"errno":12,"info":[{"errno":-9,"path":"/HiResDesk/HiResDesk_tmp/task_1"}]}"#
        )
        .is_ok());
        assert!(parse_web_delete_response(StatusCode::OK, r#"{"errno":0}"#).is_ok());

        // Real auth and API errors still surface cleanly.
        assert!(matches!(
            parse_web_delete_response(StatusCode::OK, r#"{"errno":-6}"#),
            Err(AppError::BaiduAuthRequired(_))
        ));
        assert!(matches!(
            parse_web_delete_response(StatusCode::OK, r#"{"errno":102,"errmsg":"forbidden"}"#),
            Err(AppError::Network(_))
        ));

        assert!(is_cloud_path_not_found_error(&AppError::NotFound(
            "xpan/filemanager?opera=delete: 云端目录或文件不存在 (errno=-9)".to_string()
        )));
        assert!(is_cloud_path_not_found_error(&AppError::Network(
            "HTTP 404 Not Found".to_string()
        )));
        assert!(!is_cloud_path_not_found_error(&AppError::BaiduAuthRequired(
            "expired".to_string()
        )));
    }

    #[tokio::test]
    async fn cleanup_cloud_temp_path_rejects_parent_directories_before_network() {
        let db = Database::new_in_memory().unwrap();
        let oauth = BaiduOAuthClient::new(db, Client::new());

        assert!(matches!(
            cleanup_cloud_temp_path(&oauth, "/apps/HiResDesk").await,
            Err(AppError::SecurityViolation(_))
        ));
        assert!(matches!(
            cleanup_cloud_temp_path(&oauth, "/apps/HiResDesk/HiResDesk_tmp").await,
            Err(AppError::SecurityViolation(_))
        ));
        assert!(matches!(
            cleanup_cloud_temp_path(&oauth, "/HiResDesk/HiResDesk_tmp").await,
            Err(AppError::SecurityViolation(_))
        ));
        assert!(cleanup_cloud_temp_path(&oauth, "   ").await.is_ok());
    }
}
