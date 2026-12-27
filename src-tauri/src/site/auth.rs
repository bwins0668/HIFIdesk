use std::collections::BTreeMap;
use std::sync::{Arc, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use chrono::Utc;
use reqwest::cookie::CookieStore;
use reqwest::header::HeaderValue;
use scraper::{Html, Selector};
use serde::{Deserialize, Serialize};
use url::Url;

use crate::crypto;
use crate::db::Database;
use crate::error::{AppError, AppResult};
use crate::models::SiteAuthStatus;
use crate::site::{site_parse_err, SiteRules, SiteService};

pub const SITE_COOKIES_SECRET_KEY: &str = "site_session_cookies";
pub const SITE_WEBVIEW_LOGIN_LABEL: &str = "site-login-window";

/// Parsed hidden fields and action endpoint from `GET /user/?action=login`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoginFormData {
    pub action_url: String,
    pub csrf: String,
    pub hidden_action: Option<String>,
    pub extra_hidden_fields: Vec<(String, String)>,
}

/// Serializable cookie persisted (DPAPI-encrypted) in SQLite `kv_secrets`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct StoredCookie {
    pub name: String,
    pub value: String,
    pub domain: String,
    pub path: String,
    pub secure: bool,
    pub http_only: bool,
    pub expires_epoch_secs: Option<i64>,
}

impl StoredCookie {
    fn is_expired(&self, now_secs: i64) -> bool {
        matches!(self.expires_epoch_secs, Some(exp) if exp <= now_secs)
    }

    fn matches_url(&self, url: &Url) -> bool {
        let Some(host) = url.host_str() else {
            return false;
        };
        let host_lower = host.to_ascii_lowercase();
        let domain_lower = self.domain.trim_start_matches('.').to_ascii_lowercase();

        let domain_ok = if domain_lower.is_empty() {
            true
        } else if self.domain.starts_with('.') {
            host_lower == domain_lower || host_lower.ends_with(&format!(".{domain_lower}"))
        } else {
            host_lower == domain_lower || host_lower.ends_with(&format!(".{domain_lower}"))
        };

        if !domain_ok {
            return false;
        }
        if self.secure && url.scheme() != "https" {
            return false;
        }

        let req_path = url.path();
        if self.path.is_empty() || self.path == "/" {
            return true;
        }
        req_path == self.path
            || req_path.starts_with(&format!("{}/", self.path.trim_end_matches('/')))
            || (self.path.ends_with('/') && req_path.starts_with(&self.path))
    }
}

/// Thread-safe, serializable cookie store used by `reqwest::Client` so authenticated
/// `hr.cnhifi.net` sessions can be encrypted via Windows DPAPI and persisted across restarts.
#[derive(Debug, Default)]
pub struct SiteCookieJar {
    cookies: RwLock<BTreeMap<(String, String, String), StoredCookie>>,
}

impl SiteCookieJar {
    pub fn new() -> Self {
        Self::default()
    }

    fn now_epoch_secs() -> i64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0)
    }

    pub fn upsert(&self, cookie: StoredCookie) {
        let now = Self::now_epoch_secs();
        let key = (
            cookie.domain.trim_start_matches('.').to_ascii_lowercase(),
            cookie.path.clone(),
            cookie.name.clone(),
        );
        if let Ok(mut guard) = self.cookies.write() {
            if cookie.is_expired(now) || cookie.value.is_empty() {
                guard.remove(&key);
            } else {
                guard.insert(key, cookie);
            }
        }
    }

    pub fn clear(&self) {
        if let Ok(mut guard) = self.cookies.write() {
            guard.clear();
        }
    }

    pub fn is_empty(&self) -> bool {
        let now = Self::now_epoch_secs();
        self.cookies
            .read()
            .map(|g| g.values().all(|c| c.is_expired(now)))
            .unwrap_or(true)
    }

    pub fn snapshot(&self) -> Vec<StoredCookie> {
        let now = Self::now_epoch_secs();
        self.cookies
            .read()
            .map(|g| {
                g.values()
                    .filter(|c| !c.is_expired(now) && !c.value.is_empty())
                    .cloned()
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn replace_all(&self, items: Vec<StoredCookie>) {
        let now = Self::now_epoch_secs();
        if let Ok(mut guard) = self.cookies.write() {
            guard.clear();
            for cookie in items {
                if !cookie.is_expired(now) && !cookie.value.is_empty() {
                    let key = (
                        cookie.domain.trim_start_matches('.').to_ascii_lowercase(),
                        cookie.path.clone(),
                        cookie.name.clone(),
                    );
                    guard.insert(key, cookie);
                }
            }
        }
    }

    /// Parse a browser `Cookie` header (`name1=val1; name2=val2`) and store cookies for `base_url`.
    pub fn import_cookie_header(&self, cookie_header: &str, base_url: &str) -> AppResult<usize> {
        let parsed_url = Url::parse(base_url)
            .map_err(|e| site_parse_err(format!("解析站点 URL 失败: {e}")))?;
        let domain = parsed_url
            .host_str()
            .ok_or_else(|| site_parse_err("站点 URL 缺少主机名"))?
            .to_ascii_lowercase();
        let secure = parsed_url.scheme() == "https";

        let cleaned = cookie_header
            .trim()
            .strip_prefix("Cookie:")
            .or_else(|| cookie_header.trim().strip_prefix("cookie:"))
            .unwrap_or(cookie_header)
            .trim();

        let mut imported = 0usize;
        for part in cleaned.split(';') {
            let trimmed = part.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Some((name, value)) = trimmed.split_once('=') {
                let name = name.trim();
                let value = value.trim();
                if name.is_empty() || value.is_empty() {
                    continue;
                }
                self.upsert(StoredCookie {
                    name: name.to_string(),
                    value: value.to_string(),
                    domain: domain.clone(),
                    path: "/".to_string(),
                    secure,
                    http_only: false,
                    expires_epoch_secs: None,
                });
                imported += 1;
            }
        }
        Ok(imported)
    }

    pub fn parse_set_cookie(&self, raw_header: &str, url: &Url) {
        let mut parts = raw_header.split(';');
        let Some(first) = parts.next() else {
            return;
        };
        let Some((name_raw, value_raw)) = first.split_once('=') else {
            return;
        };
        let name = name_raw.trim().to_string();
        let value = value_raw.trim().to_string();
        if name.is_empty() {
            return;
        }

        let default_domain = url.host_str().unwrap_or_default().to_ascii_lowercase();
        let mut domain = default_domain;
        let mut path = "/".to_string();
        let mut secure = false;
        let mut http_only = false;
        let mut expires_epoch_secs: Option<i64> = None;
        let mut max_age_seen = false;

        for attr in parts {
            let attr = attr.trim();
            if attr.is_empty() {
                continue;
            }
            if let Some((k, v)) = attr.split_once('=') {
                let k_lower = k.trim().to_ascii_lowercase();
                let v = v.trim();
                match k_lower.as_str() {
                    "domain" if !v.is_empty() => {
                        domain = v.to_ascii_lowercase();
                    }
                    "path" if !v.is_empty() => {
                        path = v.to_string();
                    }
                    "max-age" => {
                        if let Ok(secs) = v.parse::<i64>() {
                            max_age_seen = true;
                            if secs <= 0 {
                                expires_epoch_secs = Some(0);
                            } else {
                                expires_epoch_secs = Some(Self::now_epoch_secs() + secs);
                            }
                        }
                    }
                    "expires" if !max_age_seen => {
                        if let Ok(dt) = chrono::DateTime::parse_from_rfc2822(v) {
                            expires_epoch_secs = Some(dt.timestamp());
                        } else if let Ok(naive) =
                            chrono::NaiveDateTime::parse_from_str(v, "%a, %d-%b-%Y %H:%M:%S GMT")
                        {
                            expires_epoch_secs = Some(naive.and_utc().timestamp());
                        } else if let Ok(naive) =
                            chrono::NaiveDateTime::parse_from_str(v, "%a, %d %b %Y %H:%M:%S GMT")
                        {
                            expires_epoch_secs = Some(naive.and_utc().timestamp());
                        }
                    }
                    _ => {}
                }
            } else {
                match attr.to_ascii_lowercase().as_str() {
                    "secure" => secure = true,
                    "httponly" => http_only = true,
                    _ => {}
                }
            }
        }

        let is_deleted = value.eq_ignore_ascii_case("deleted") || value.is_empty();
        self.upsert(StoredCookie {
            name,
            value: if is_deleted { String::new() } else { value },
            domain,
            path,
            secure,
            http_only,
            expires_epoch_secs: if is_deleted {
                Some(0)
            } else {
                expires_epoch_secs
            },
        });
    }

    pub fn serialize_encrypted(&self) -> AppResult<String> {
        let json = serde_json::to_string(&self.snapshot())
            .map_err(|e| site_parse_err(format!("序列化会话 Cookie 失败: {e}")))?;
        crypto::encrypt_string(&json)
    }

    pub fn load_encrypted(&self, encrypted: &str) -> AppResult<usize> {
        let plain = crypto::decrypt_string(encrypted)?;
        let items: Vec<StoredCookie> = serde_json::from_str(&plain)
            .map_err(|e| site_parse_err(format!("反序列化会话 Cookie 失败: {e}")))?;
        let count = items.len();
        self.replace_all(items);
        Ok(count)
    }
}

impl CookieStore for SiteCookieJar {
    fn set_cookies(&self, cookie_headers: &mut dyn Iterator<Item = &HeaderValue>, url: &Url) {
        for header in cookie_headers {
            if let Ok(raw) = header.to_str() {
                self.parse_set_cookie(raw, url);
            }
        }
    }

    fn cookies(&self, url: &Url) -> Option<HeaderValue> {
        let now = Self::now_epoch_secs();
        let guard = self.cookies.read().ok()?;
        let mut pairs = Vec::new();
        for cookie in guard.values() {
            if !cookie.is_expired(now) && !cookie.value.is_empty() && cookie.matches_url(url) {
                pairs.push(format!("{}={}", cookie.name, cookie.value));
            }
        }
        if pairs.is_empty() {
            None
        } else {
            HeaderValue::from_str(&pairs.join("; ")).ok()
        }
    }
}

pub fn persist_cookies_to_db(db: &Database, jar: &SiteCookieJar) -> AppResult<()> {
    if jar.is_empty() {
        db.delete_secret(SITE_COOKIES_SECRET_KEY)?;
        return Ok(());
    }
    let json = serde_json::to_string(&jar.snapshot())
        .map_err(|e| site_parse_err(format!("序列化会话 Cookie 失败: {e}")))?;
    // `Database::set_secret` encrypts `json` with Windows DPAPI (`crate::crypto::encrypt_string`)
    // before storing it in `kv_secrets.value_enc`.
    db.set_secret(SITE_COOKIES_SECRET_KEY, &json)
}

pub fn hydrate_cookies_from_db(db: &Database, jar: &SiteCookieJar) -> AppResult<usize> {
    match db.get_secret(SITE_COOKIES_SECRET_KEY)? {
        Some(json) if !json.trim().is_empty() => {
            let items: Vec<StoredCookie> = serde_json::from_str(&json)
                .map_err(|e| site_parse_err(format!("反序列化会话 Cookie 失败: {e}")))?;
            let count = items.len();
            jar.replace_all(items);
            Ok(count)
        }
        _ => Ok(0),
    }
}

pub fn clear_persisted_cookies(db: &Database, jar: &SiteCookieJar) -> AppResult<()> {
    jar.clear();
    db.delete_secret(SITE_COOKIES_SECRET_KEY)
}

/// Mask a phone number for UI display (`13812345678` -> `138****5678`).
pub fn mask_phone(phone: &str) -> String {
    let trimmed = phone.trim();
    let chars: Vec<char> = trimmed.chars().collect();
    if chars.len() >= 7 {
        let head: String = chars[..3].iter().collect();
        let tail: String = chars[chars.len() - 4..].iter().collect();
        format!("{head}****{tail}")
    } else if chars.len() >= 3 {
        let head: String = chars[..1].iter().collect();
        let tail: String = chars[chars.len() - 1..].iter().collect();
        format!("{head}***{tail}")
    } else if !trimmed.is_empty() {
        "***".to_string()
    } else {
        String::new()
    }
}

/// Extract hidden `csrf` (required), hidden `action` (optional), and POST endpoint from `/user/?action=login`.
pub fn parse_login_form(html: &str, rules: &SiteRules) -> AppResult<LoginFormData> {
    let doc = Html::parse_document(html);
    let form_sel = Selector::parse(&rules.auth.login_form_selector)
        .map_err(|e| site_parse_err(format!("登录表单选择器无效: {e:?}")))?;
    let csrf_sel = Selector::parse(&rules.auth.csrf_input_selector)
        .map_err(|e| site_parse_err(format!("CSRF 选择器无效: {e:?}")))?;
    let action_sel = Selector::parse(&rules.auth.action_input_selector)
        .map_err(|e| site_parse_err(format!("action 选择器无效: {e:?}")))?;
    let hidden_sel = Selector::parse("input[type='hidden']")
        .map_err(|e| site_parse_err(format!("hidden 选择器无效: {e:?}")))?;

    let form_el = doc.select(&form_sel).find(|form| {
        form.select(&csrf_sel).next().is_some()
            || form
                .value()
                .attr("action")
                .map(|a| a.contains("login"))
                .unwrap_or(false)
    });

    let action_attr = form_el
        .and_then(|f| f.value().attr("action"))
        .filter(|a| !a.trim().is_empty())
        .unwrap_or(&rules.routes.login);
    let action_url = rules.absolute_url(action_attr, None);

    let csrf = form_el
        .and_then(|f| f.select(&csrf_sel).next())
        .or_else(|| doc.select(&csrf_sel).next())
        .and_then(|el| el.value().attr("value"))
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| site_parse_err("登录页面缺少隐藏字段 input[name='csrf']"))?;

    let hidden_action = form_el
        .and_then(|f| f.select(&action_sel).next())
        .or_else(|| doc.select(&action_sel).next())
        .and_then(|el| el.value().attr("value"))
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let mut extra_hidden_fields = Vec::new();
    if let Some(form) = form_el {
        for input in form.select(&hidden_sel) {
            let name = input.value().attr("name").unwrap_or("").trim();
            if name.is_empty()
                || name == "csrf"
                || name == "action"
                || name == rules.auth.user_field
                || name == rules.auth.pass_field
                || name == rules.auth.remember_field
            {
                continue;
            }
            let value = input.value().attr("value").unwrap_or("").trim();
            extra_hidden_fields.push((name.to_string(), value.to_string()));
        }
    }

    Ok(LoginFormData {
        action_url,
        csrf,
        hidden_action,
        extra_hidden_fields,
    })
}

/// Extract user-facing login failure message from returned HTML if present.
pub fn extract_login_error(html: &str, rules: &SiteRules) -> Option<String> {
    let doc = Html::parse_document(html);
    for sel_str in &rules.auth.login_error_selectors {
        if let Ok(sel) = Selector::parse(sel_str) {
            for el in doc.select(&sel) {
                let text = normalize_whitespace(&el.text().collect::<Vec<_>>().join(" "));
                if !text.is_empty() && text.chars().count() <= 160 {
                    return Some(text);
                }
            }
        }
    }
    None
}

#[derive(Debug, Deserialize)]
struct MemberStatusRaw {
    phone: Option<serde_json::Value>,
}

/// Parse `GET /member-status.php` JSON `{"phone": "<phone_or_null>"}` into `SiteAuthStatus`.
pub fn parse_member_status(body: &str) -> AppResult<SiteAuthStatus> {
    let trimmed = body.trim();
    let parsed: MemberStatusRaw = serde_json::from_str(trimmed)
        .map_err(|e| site_parse_err(format!("解析 /member-status.php 响应失败: {e}")))?;

    let raw_phone = match parsed.phone {
        Some(serde_json::Value::String(s)) => {
            let s = s.trim().to_string();
            if s.is_empty() || s.eq_ignore_ascii_case("null") {
                None
            } else {
                Some(s)
            }
        }
        Some(serde_json::Value::Number(n)) => Some(n.to_string()),
        _ => None,
    };

    let logged_in = raw_phone.is_some();
    let phone_masked = raw_phone.as_deref().map(mask_phone);

    Ok(SiteAuthStatus {
        logged_in,
        phone_masked,
        checked_at: Utc::now().timestamp(),
    })
}

/// Open an embedded Tauri WebView2 window pointed at `https://hr.cnhifi.net/user/?action=login`
/// so users can authenticate interactively (including if the site adds CAPTCHA/SMS verification),
/// then capture cookies directly from WebView2 and persist them DPAPI-encrypted into SQLite.
pub async fn open_webview_login_window(
    app_handle: &tauri::AppHandle,
    site_service: Arc<SiteService>,
) -> AppResult<SiteAuthStatus> {
    use tauri::{Manager, WebviewUrl, WebviewWindowBuilder};

    let rules = site_service.current_rules();
    let login_url_str = rules.absolute_url(&rules.routes.login, None);
    let login_url = Url::parse(&login_url_str)
        .map_err(|e| site_parse_err(format!("登录 URL 无效: {e}")))?;
    let base_url = rules.base_url_parsed()?;

    let window = if let Some(existing) = app_handle.get_webview_window(SITE_WEBVIEW_LOGIN_LABEL) {
        let _ = existing.set_focus();
        existing
    } else {
        WebviewWindowBuilder::new(
            app_handle,
            SITE_WEBVIEW_LOGIN_LABEL,
            WebviewUrl::External(login_url),
        )
        .title("登录 Hi-Res 音乐官网 (hr.cnhifi.net)")
        .inner_size(520.0, 680.0)
        .center()
        .resizable(true)
        .build()
        .map_err(|e| AppError::Internal(format!("无法打开内置登录窗口: {e}")))?
    };

    let mut last_cookie_fingerprint = String::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(300);

    loop {
        tokio::time::sleep(Duration::from_millis(900)).await;

        let Some(win) = app_handle.get_webview_window(SITE_WEBVIEW_LOGIN_LABEL) else {
            // Window closed by user — check once whether session is already authenticated.
            let status = site_service.auth_status().await.unwrap_or(SiteAuthStatus {
                logged_in: false,
                phone_masked: None,
                checked_at: Utc::now().timestamp(),
            });
            return Ok(status);
        };

        if let Ok(cookies) = win.cookies_for_url(base_url.clone()) {
            let pairs: Vec<String> = cookies
                .iter()
                .filter(|c| !c.name().is_empty() && !c.value().is_empty())
                .map(|c| format!("{}={}", c.name(), c.value()))
                .collect();

            if !pairs.is_empty() {
                let header = pairs.join("; ");
                let current_url_str = win
                    .url()
                    .map(|u| u.to_string())
                    .unwrap_or_default();
                let navigated_off_login =
                    !current_url_str.is_empty() && !rules.is_login_redirect(&current_url_str);

                if header != last_cookie_fingerprint || navigated_off_login {
                    last_cookie_fingerprint = header.clone();
                    if let Ok(status) = site_service.import_cookies(&header).await {
                        if status.logged_in {
                            let _ = win.close();
                            return Ok(status);
                        }
                    }
                }
            }
        }

        if tokio::time::Instant::now() >= deadline {
            let _ = window.close();
            return Ok(SiteAuthStatus {
                logged_in: false,
                phone_masked: None,
                checked_at: Utc::now().timestamp(),
            });
        }
    }
}

fn normalize_whitespace(input: &str) -> String {
    input.split_whitespace().collect::<Vec<_>>().join(" ")
}
