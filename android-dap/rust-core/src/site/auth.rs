use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::RwLock;
use std::time::{SystemTime, UNIX_EPOCH};

use chrono::Utc;
use reqwest::cookie::CookieStore;
use reqwest::header::HeaderValue;
use scraper::{Html, Selector};
use serde::{Deserialize, Serialize};
use url::Url;

use crate::crypto_keystore;
use crate::db::Database;
use crate::error::AppResult;
use crate::models::SiteAuthStatus;
use crate::site::{site_parse_err, SiteRules};

pub const SITE_COOKIES_SECRET_KEY: &str = "site_session_cookies";

/// Parsed hidden fields and action endpoint from `GET /user/?action=login`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoginFormData {
    pub action_url: String,
    pub csrf: String,
    pub hidden_action: Option<String>,
    pub extra_hidden_fields: Vec<(String, String)>,
}

/// Serializable cookie persisted (encrypted via Android Keystore) in SQLite `kv_secrets`.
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
/// `hr.cnhifi.net` sessions can be encrypted via Android Keystore TEE (`crypto_keystore`)
/// and persisted in SQLite `kv_secrets` across restarts.
#[derive(Debug, Default)]
pub struct SiteCookieJar {
    cookies: RwLock<BTreeMap<(String, String, String), StoredCookie>>,
    dirty: AtomicBool,
}

impl SiteCookieJar {
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns `true` if in-memory cookies have changed since the last DB hydrate/persist.
    pub fn is_dirty(&self) -> bool {
        self.dirty.load(Ordering::Acquire)
    }

    /// Mark the cookie jar as dirty so the next [`persist_cookies_if_dirty`] writes it to SQLite.
    pub fn mark_dirty(&self) {
        self.dirty.store(true, Ordering::Release);
    }

    /// Mark the cookie jar clean after successful persistence or hydration.
    pub fn mark_clean(&self) {
        self.dirty.store(false, Ordering::Release);
    }

    /// Atomically read and clear the dirty flag.
    pub fn take_dirty(&self) -> bool {
        self.dirty.swap(false, Ordering::AcqRel)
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
                if guard.remove(&key).is_some() {
                    self.dirty.store(true, Ordering::Release);
                }
            } else {
                let changed = guard.get(&key).map(|prev| prev != &cookie).unwrap_or(true);
                guard.insert(key, cookie);
                if changed {
                    self.dirty.store(true, Ordering::Release);
                }
            }
        }
    }

    pub fn clear(&self) {
        if let Ok(mut guard) = self.cookies.write() {
            if !guard.is_empty() {
                guard.clear();
                self.dirty.store(true, Ordering::Release);
            }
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
            let mut next = BTreeMap::new();
            for cookie in items {
                if !cookie.is_expired(now) && !cookie.value.is_empty() {
                    let key = (
                        cookie.domain.trim_start_matches('.').to_ascii_lowercase(),
                        cookie.path.clone(),
                        cookie.name.clone(),
                    );
                    next.insert(key, cookie);
                }
            }
            if *guard != next {
                *guard = next;
                self.dirty.store(true, Ordering::Release);
            }
        }
    }

    /// Parse a browser / Android `CookieManager` `Cookie` header (`name1=val1; name2=val2`)
    /// and store cookies for `base_url`.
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
        crypto_keystore::encrypt_secret(&json)
    }

    pub fn load_encrypted(&self, encrypted: &str) -> AppResult<usize> {
        let plain = crypto_keystore::decrypt_secret(encrypted)?;
        let items: Vec<StoredCookie> = serde_json::from_str(&plain)
            .map_err(|e| site_parse_err(format!("反序列化会话 Cookie 失败: {e}")))?;
        let count = items.len();
        self.replace_all(items);
        self.mark_clean();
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
        jar.mark_clean();
        return Ok(());
    }
    let json = serde_json::to_string(&jar.snapshot())
        .map_err(|e| site_parse_err(format!("序列化会话 Cookie 失败: {e}")))?;
    // `Database::set_secret` encrypts `json` via `crate::crypto_keystore::encrypt_secret`
    // (Android Keystore TEE AES-256-GCM) before storing it in `kv_secrets.value_enc`.
    db.set_secret(SITE_COOKIES_SECRET_KEY, &json)?;
    jar.mark_clean();
    Ok(())
}

/// Persist session cookies to SQLite only when rotated/modified in memory.
/// Returns `Ok(true)` if a DB write occurred, `Ok(false)` if already clean.
pub fn persist_cookies_if_dirty(db: &Database, jar: &SiteCookieJar) -> AppResult<bool> {
    if !jar.is_dirty() {
        return Ok(false);
    }
    persist_cookies_to_db(db, jar)?;
    Ok(true)
}

pub fn hydrate_cookies_from_db(db: &Database, jar: &SiteCookieJar) -> AppResult<usize> {
    match db.get_secret(SITE_COOKIES_SECRET_KEY)? {
        Some(json) if !json.trim().is_empty() => {
            let items: Vec<StoredCookie> = serde_json::from_str(&json)
                .map_err(|e| site_parse_err(format!("反序列化会话 Cookie 失败: {e}")))?;
            let count = items.len();
            jar.replace_all(items);
            jar.mark_clean();
            Ok(count)
        }
        _ => {
            jar.mark_clean();
            Ok(0)
        }
    }
}

pub fn clear_persisted_cookies(db: &Database, jar: &SiteCookieJar) -> AppResult<()> {
    jar.clear();
    db.delete_secret(SITE_COOKIES_SECRET_KEY)?;
    jar.mark_clean();
    Ok(())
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

fn normalize_whitespace(input: &str) -> String {
    input.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOGIN_HTML: &str = r#"<!doctype html>
    <html><body>
      <form method="post" action="/user/?action=login">
        <input type="hidden" name="csrf" value="tok_abc123xyz" />
        <input type="hidden" name="action" value="login" />
        <input type="text" name="user_login" />
        <input type="password" name="user_pass" />
        <input type="checkbox" name="remember" value="1" />
      </form>
    </body></html>"#;

    #[test]
    fn login_form_and_member_status_parse_correctly() {
        let rules = SiteRules::default_rules();
        let form = parse_login_form(LOGIN_HTML, &rules).expect("login form must parse");
        assert_eq!(form.action_url, "https://hr.cnhifi.net/user/?action=login");
        assert_eq!(form.csrf, "tok_abc123xyz");
        assert_eq!(form.hidden_action.as_deref(), Some("login"));

        let logged_in = parse_member_status(r#"{"phone":"13812345678"}"#).unwrap();
        assert!(logged_in.logged_in);
        assert_eq!(logged_in.phone_masked.as_deref(), Some("138****5678"));

        let logged_out = parse_member_status(r#"{"phone":null}"#).unwrap();
        assert!(!logged_out.logged_in);
        assert_eq!(logged_out.phone_masked, None);
        assert_eq!(mask_phone("13900009999"), "139****9999");
    }

    #[test]
    fn cookie_jar_imports_header_and_persists_in_db() {
        let jar = SiteCookieJar::new();
        let count = jar
            .import_cookie_header("Cookie: PHPSESSID=sess123; uid=42", "https://hr.cnhifi.net")
            .unwrap();
        assert_eq!(count, 2);
        assert_eq!(jar.snapshot().len(), 2);

        let url = Url::parse("https://hr.cnhifi.net/hires/").unwrap();
        let hdr = jar.cookies(&url).unwrap();
        let hdr_str = hdr.to_str().unwrap();
        assert!(hdr_str.contains("PHPSESSID=sess123"));
        assert!(hdr_str.contains("uid=42"));

        let db = Database::new_in_memory().unwrap();
        assert!(jar.is_dirty());
        assert!(persist_cookies_if_dirty(&db, &jar).unwrap());
        assert!(!jar.is_dirty());
        assert!(!persist_cookies_if_dirty(&db, &jar).unwrap());

        // Simulating server Set-Cookie rotation flips dirty flag and persists cleanly
        jar.parse_set_cookie("PHPSESSID=rotated456; Path=/", &url);
        assert!(jar.is_dirty());
        assert!(persist_cookies_if_dirty(&db, &jar).unwrap());
        assert!(!jar.is_dirty());

        let jar2 = SiteCookieJar::new();
        let hydrated = hydrate_cookies_from_db(&db, &jar2).unwrap();
        assert_eq!(hydrated, 2);
        assert!(!jar2.is_dirty());
        assert!(jar2
            .cookies(&url)
            .unwrap()
            .to_str()
            .unwrap()
            .contains("PHPSESSID=rotated456"));

        clear_persisted_cookies(&db, &jar2).unwrap();
        assert!(jar2.is_empty());
        assert!(!jar2.is_dirty());
    }
}
