use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use chrono::Utc;
use reqwest::cookie::CookieStore;
use reqwest::header::{HeaderMap, HeaderValue, ACCEPT, ACCEPT_LANGUAGE, LOCATION, REFERER};
use reqwest::redirect::Policy;
use reqwest::{Client, Method, StatusCode};
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;
use url::Url;

use crate::db::Database;
use crate::error::{AppError, AppResult};
use crate::models::{AlbumDetail, CatalogPage, CatalogSection, NewReleaseNotice, SiteAuthStatus};
use crate::site::auth::{
    clear_persisted_cookies, extract_login_error, hydrate_cookies_from_db,
    open_webview_login_window, parse_login_form, parse_member_status, persist_cookies_to_db,
    SiteCookieJar,
};
use crate::site::parser::{
    build_new_release_notice, detect_auth_redirect, extract_album_id, parse_album_detail,
    parse_catalog_page,
};
use crate::site::{site_auth_failed_err, site_net_err, site_parse_err, SiteRules};

const MAX_REDIRECT_HOPS: usize = 6;
const SITE_RULES_OVERRIDE_KEY: &str = "site_rules_override_json";
const LATEST_SEEN_STATE_KEY: &str = "site_latest_seen_state";

#[derive(Debug, Clone)]
pub struct CatalogQuery {
    pub section: CatalogSection,
    pub keyword: Option<String>,
    pub param_name: Option<String>,
    pub param_value: Option<String>,
    pub label_id: Option<String>,
    pub force_refresh: bool,
}

#[derive(Debug, Clone)]
struct CacheEntry<T> {
    value: T,
    inserted_at: Instant,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct LatestSeenState {
    latest_date: String,
    seen_ids: Vec<String>,
}

struct FetchedPage {
    final_url: String,
    body: String,
}

/// Complete `hr.cnhifi.net` adapter service with DPAPI-encrypted session cookies,
/// polite >=500ms rate limiting, 5-minute TTL cache, hot-reloadable `site_rules.json`,
/// signed cursor pagination, and `/latest/` new-release polling.
pub struct SiteService {
    http: Client,
    cookie_jar: Arc<SiteCookieJar>,
    db: Database,
    rules: Arc<RwLock<SiteRules>>,
    rules_override_path: Option<PathBuf>,
    last_request_at: Arc<Mutex<Option<Instant>>>,
    catalog_cache: Arc<RwLock<HashMap<String, CacheEntry<CatalogPage>>>>,
    detail_cache: Arc<RwLock<HashMap<String, CacheEntry<AlbumDetail>>>>,
}

impl SiteService {
    pub fn new(db: Database, rules_path: Option<PathBuf>) -> AppResult<Self> {
        let mut initial_rules = SiteRules::load_or_default(rules_path.as_deref());

        // Prefer DB-persisted rules override if the user imported custom rules at runtime.
        if let Ok(Some((saved_json, _, _))) = db.get_site_cache(SITE_RULES_OVERRIDE_KEY) {
            if let Ok(parsed) = SiteRules::from_json(&saved_json) {
                initial_rules = parsed;
            }
        }

        // Auto-upgrade legacy 1.0.0 persisted overrides so p.more pagination and selecttab active pills work.
        initial_rules = upgrade_legacy_rules(initial_rules);

        let cookie_jar = Arc::new(SiteCookieJar::new());
        if let Err(err) = hydrate_cookies_from_db(&db, &cookie_jar) {
            tracing::warn!("failed to hydrate persisted site cookies: {err}");
        }

        let http = build_http_client(&initial_rules, Arc::clone(&cookie_jar))?;

        Ok(Self {
            http,
            cookie_jar,
            db,
            rules: Arc::new(RwLock::new(initial_rules)),
            rules_override_path: rules_path,
            last_request_at: Arc::new(Mutex::new(None)),
            catalog_cache: Arc::new(RwLock::new(HashMap::new())),
            detail_cache: Arc::new(RwLock::new(HashMap::new())),
        })
    }

    /// Construct a `SiteService` with explicit `SiteRules` (used by offline unit/mock-server tests).
    pub fn with_rules(
        db: Database,
        rules: SiteRules,
        rules_override_path: Option<PathBuf>,
    ) -> AppResult<Self> {
        let cookie_jar = Arc::new(SiteCookieJar::new());
        let _ = hydrate_cookies_from_db(&db, &cookie_jar);
        let http = build_http_client(&rules, Arc::clone(&cookie_jar))?;

        Ok(Self {
            http,
            cookie_jar,
            db,
            rules: Arc::new(RwLock::new(rules)),
            rules_override_path,
            last_request_at: Arc::new(Mutex::new(None)),
            catalog_cache: Arc::new(RwLock::new(HashMap::new())),
            detail_cache: Arc::new(RwLock::new(HashMap::new())),
        })
    }

    pub fn current_rules(&self) -> SiteRules {
        self.rules
            .read()
            .map(|r| r.clone())
            .unwrap_or_else(|_| SiteRules::default_rules())
    }

    /// Return the configured desktop browser User-Agent string for site requests and audition streams.
    pub fn user_agent(&self) -> String {
        self.current_rules().politeness.user_agent
    }

    /// Export a standard `Cookie` header value (`k1=v1; k2=v2`) matching the target URL
    /// from the persisted site cookie jar, or `None` if no valid cookies match.
    pub fn export_cookie_header_for_url(&self, url: &str) -> Option<String> {
        let trimmed = url.trim();
        if trimmed.is_empty() {
            return None;
        }
        let parsed = Url::parse(trimmed).or_else(|_| {
            let resolved = self.current_rules().absolute_url(trimmed, None);
            Url::parse(&resolved)
        }).ok()?;
        let header_val = self.cookie_jar.cookies(&parsed)?;
        let header_str = header_val.to_str().ok()?.trim();
        if header_str.is_empty() {
            None
        } else {
            Some(header_str.to_string())
        }
    }

    pub fn clear_cache(&self) {
        if let Ok(mut guard) = self.catalog_cache.write() {
            guard.clear();
        }
        if let Ok(mut guard) = self.detail_cache.write() {
            guard.clear();
        }
    }

    /// Export active `site_rules.json` as pretty-printed JSON.
    pub fn export_rules_json(&self) -> AppResult<String> {
        self.current_rules().to_pretty_json()
    }

    /// Validate, hot-reload, and persist a new `site_rules.json` at runtime.
    pub fn import_rules_json(&self, json: &str) -> AppResult<SiteRules> {
        let validated = SiteRules::from_json(json)?;
        let pretty = validated.to_pretty_json()?;

        if let Some(ref path) = self.rules_override_path {
            if let Some(parent) = path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            std::fs::write(path, &pretty)
                .map_err(|e| AppError::Io(format!("写入 site_rules.json 失败: {e}")))?;
        }
        let _ = self.db.set_site_cache(
            SITE_RULES_OVERRIDE_KEY,
            &pretty,
            Utc::now().timestamp(),
            None,
        );

        if let Ok(mut guard) = self.rules.write() {
            *guard = validated.clone();
        }
        self.clear_cache();
        Ok(validated)
    }

    /// Reset rules back to bundled defaults and clear runtime overrides & caches.
    pub fn reset_rules(&self) -> AppResult<SiteRules> {
        let defaults = SiteRules::default_rules();
        let pretty = defaults.to_pretty_json()?;

        if let Some(ref path) = self.rules_override_path {
            if let Some(parent) = path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            let _ = std::fs::write(path, &pretty);
        }
        let _ = self.db.delete_site_cache(SITE_RULES_OVERRIDE_KEY);

        if let Ok(mut guard) = self.rules.write() {
            *guard = defaults.clone();
        }
        self.clear_cache();
        Ok(defaults)
    }

    /// Reset rules back to bundled defaults and return pretty-printed JSON (for `site_reset_rules` IPC).
    pub fn reset_rules_json(&self) -> AppResult<String> {
        let rules = self.reset_rules()?;
        rules.to_pretty_json()
    }

    /// Verify live authentication status against `GET /member-status.php`.
    pub async fn auth_status(&self) -> AppResult<SiteAuthStatus> {
        let rules = self.current_rules();
        let url = rules.absolute_url(&rules.routes.member_status, None);
        let page = self
            .send_get(&url, false)
            .await?;
        parse_member_status(&page.body)
    }

    /// Authenticate with phone + password using `GET /user/?action=login` (CSRF extraction)
    /// followed by `POST /user/?action=login` and verification via `/member-status.php`.
    pub async fn login(
        &self,
        phone: &str,
        password: &str,
        remember: bool,
    ) -> AppResult<SiteAuthStatus> {
        let phone = phone.trim();
        if phone.is_empty() || password.is_empty() {
            return Err(site_auth_failed_err("请输入手机号和密码"));
        }

        let rules = self.current_rules();
        let login_url = rules.absolute_url(&rules.routes.login, None);

        // Step 1: Fetch login page and parse hidden CSRF token + hidden action field.
        let login_page = self.send_get(&login_url, false).await?;
        let form = parse_login_form(&login_page.body, &rules)?;

        // Step 2: Build form fields preserving exact contract field names.
        let mut fields: Vec<(String, String)> = Vec::new();
        fields.push(("csrf".to_string(), form.csrf));
        if let Some(action_val) = form.hidden_action {
            fields.push(("action".to_string(), action_val));
        }
        for (k, v) in form.extra_hidden_fields {
            fields.push((k, v));
        }
        fields.push((rules.auth.user_field.clone(), phone.to_string()));
        fields.push((rules.auth.pass_field.clone(), password.to_string()));
        if remember {
            fields.push((
                rules.auth.remember_field.clone(),
                rules.auth.remember_value.clone(),
            ));
        }

        // Step 3: Submit POST form and follow redirects while capturing Set-Cookie headers.
        let post_resp = self
            .send_post_form(&form.action_url, &login_url, &fields)
            .await?;

        // Step 4: Verify session via `GET /member-status.php`.
        let status = self.auth_status().await?;
        if !status.logged_in {
            let reason = extract_login_error(&post_resp.body, &rules)
                .unwrap_or_else(|| "登录失败，请检查手机号、密码或使用软件内网页登录".to_string());
            return Err(site_auth_failed_err(reason));
        }

        // Step 5: Persist cookies DPAPI-encrypted into SQLite `kv_secrets`.
        persist_cookies_to_db(&self.db, &self.cookie_jar)?;
        self.clear_cache();
        Ok(status)
    }

    /// Import a browser/WebView2 `Cookie` header, encrypt & persist it, and verify via `/member-status.php`.
    pub async fn import_cookies(&self, cookie_header: &str) -> AppResult<SiteAuthStatus> {
        let rules = self.current_rules();
        let count = self
            .cookie_jar
            .import_cookie_header(cookie_header, &rules.base_url)?;
        if count == 0 {
            return Err(site_parse_err("未检测到有效的 Cookie 键值对"));
        }

        let status = self.auth_status().await?;
        if status.logged_in {
            persist_cookies_to_db(&self.db, &self.cookie_jar)?;
            self.clear_cache();
        }
        Ok(status)
    }

    /// Open an embedded Tauri WebView2 login window (for CAPTCHA / interactive login fallback).
    pub async fn open_webview_login(
        self: &Arc<Self>,
        app_handle: &tauri::AppHandle,
    ) -> AppResult<SiteAuthStatus> {
        open_webview_login_window(app_handle, Arc::clone(self)).await
    }

    /// Clear in-memory and persisted encrypted session cookies and evict cached catalog pages.
    pub async fn logout(&self) -> AppResult<()> {
        clear_persisted_cookies(&self.db, &self.cookie_jar)?;
        self.clear_cache();
        Ok(())
    }

    /// Build the exact route + query string URL for a `CatalogQuery` preserving literal
    /// `keyworks` (on `/hires/` & `/class/` region) and literal typo `keyvorks` (on `/class/` format).
    pub fn build_catalog_url(&self, query: &CatalogQuery) -> AppResult<String> {
        let rules = self.current_rules();
        let base = rules.base_url.trim_end_matches('/');

        let url = match query.section {
            CatalogSection::Home => format!("{base}{}", rules.routes.home),
            CatalogSection::Hires => {
                if let Some(val) = query
                    .param_value
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    let param = query
                        .param_name
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .unwrap_or(&rules.query_params.hires_filter_param);
                    format!(
                        "{base}{}?{}={}",
                        rules.routes.hires,
                        param,
                        urlencoding::encode(val)
                    )
                } else {
                    format!("{base}{}", rules.routes.hires)
                }
            }
            CatalogSection::Class => {
                if let Some(val) = query
                    .param_value
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    let param = match query
                        .param_name
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        Some(explicit) => explicit,
                        None => {
                            let upper = val.to_ascii_uppercase();
                            if upper == "WAV" || upper.starts_with("DSD") || upper == "FLAC" {
                                &rules.query_params.class_format_param
                            } else {
                                &rules.query_params.class_region_param
                            }
                        }
                    };
                    format!(
                        "{base}{}?{}={}",
                        rules.routes.class,
                        param,
                        urlencoding::encode(val)
                    )
                } else {
                    format!("{base}{}", rules.routes.class)
                }
            }
            CatalogSection::Chanpai => {
                if let Some(label_id) = query
                    .label_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    format!(
                        "{base}{}?{}={}",
                        rules.routes.chanpai,
                        rules.query_params.label_id_param,
                        urlencoding::encode(label_id)
                    )
                } else {
                    format!("{base}{}", rules.routes.chanpai)
                }
            }
            CatalogSection::FreeAudition => format!("{base}{}", rules.routes.free_audition),
            CatalogSection::Latest => format!("{base}{}", rules.routes.latest),
            CatalogSection::Search => {
                let kw = query.keyword.as_deref().map(str::trim).unwrap_or("");
                format!(
                    "{base}{}?{}={}",
                    rules.routes.search,
                    rules.query_params.search_key,
                    urlencoding::encode(kw)
                )
            }
        };

        Ok(url)
    }

    /// Fetch a catalog section (`/`, `/hires/`, `/class/`, `/chanpai/`, `/free-audition/`, `/latest/`, `/search/`).
    pub async fn fetch_catalog(&self, query: CatalogQuery) -> AppResult<CatalogPage> {
        let url = self.build_catalog_url(&query)?;
        self.fetch_catalog_by_url(query.section, &url, query.force_refresh)
            .await
    }

    /// Fetch any catalog page or signed cursor pagination URL (`next_cursor_url`) verbatim.
    /// Never synthesizes page numbers; enforces same-origin validation, 5-minute TTL cache,
    /// >=500ms polite rate limiting, and auth-redirect detection (`AppError::SiteAuthRequired`).
    pub async fn fetch_catalog_by_url(
        &self,
        section: CatalogSection,
        cursor_url: &str,
        force_refresh: bool,
    ) -> AppResult<CatalogPage> {
        let rules = self.current_rules();
        let resolved_url = rules.absolute_url(cursor_url, None);
        if !rules.is_same_origin_url(&resolved_url) {
            return Err(site_parse_err(format!(
                "拒绝访问非目标站点的分页地址: {resolved_url}"
            )));
        }

        let cache_key = format!("{section:?}::{resolved_url}");
        let ttl = Duration::from_secs(rules.politeness.cache_ttl_secs);

        if !force_refresh {
            if let Some(mut cached) = self.get_cached_catalog(&cache_key, ttl) {
                cached.from_cache = true;
                return Ok(cached);
            }
        }

        let page = self.send_get(&resolved_url, true).await?;
        if detect_auth_redirect(&page.final_url, &page.body, &rules) {
            return Err(AppError::SiteAuthRequired);
        }

        let parsed = parse_catalog_page(section, &page.body, &page.final_url, &rules, false)?;
        self.put_cached_catalog(cache_key, parsed.clone());
        Ok(parsed)
    }

    /// Fetch an album detail page (`/show/?id=<OPAQUE_ID>`), including audition tracks,
    /// multi-link Baidu resources (`share_id` + `pwd`), and `#unzip-password`.
    pub async fn fetch_album_detail(
        &self,
        album_id: &str,
        detail_url_override: Option<&str>,
        force_refresh: bool,
    ) -> AppResult<AlbumDetail> {
        let rules = self.current_rules();
        let raw_target = detail_url_override
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| album_id.trim());
        if raw_target.is_empty() {
            return Err(site_parse_err("专辑 ID 不能为空"));
        }

        let (resolved_id, detail_url) = if raw_target.starts_with("http://")
            || raw_target.starts_with("https://")
            || raw_target.starts_with('/')
        {
            let full = rules.absolute_url(raw_target, None);
            if !rules.is_same_origin_url(&full) {
                return Err(site_parse_err(format!(
                    "拒绝访问非目标站点的详情页地址: {full}"
                )));
            }
            let id = if !album_id.trim().is_empty()
                && !album_id.contains("://")
                && !album_id.starts_with('/')
            {
                album_id.trim().to_string()
            } else {
                extract_album_id(&full, &rules).unwrap_or_else(|| raw_target.to_string())
            };
            (id, full)
        } else {
            let base = rules.base_url.trim_end_matches('/');
            let full = format!(
                "{base}{}?{}={}",
                rules.routes.detail,
                rules.query_params.album_id_param,
                urlencoding::encode(raw_target)
            );
            (raw_target.to_string(), full)
        };

        let ttl = Duration::from_secs(rules.politeness.cache_ttl_secs);
        if !force_refresh {
            if let Some(cached) = self.get_cached_detail(&detail_url, ttl) {
                return Ok(cached);
            }
        }

        let page = self.send_get(&detail_url, true).await?;
        if detect_auth_redirect(&page.final_url, &page.body, &rules) {
            return Err(AppError::SiteAuthRequired);
        }

        let detail = parse_album_detail(&resolved_id, &page.body, &page.final_url, &rules)?;
        self.put_cached_detail(detail_url, detail.clone());
        Ok(detail)
    }

    /// Lightweight `/latest/` poller comparing newest album IDs & date against persisted state
    /// to detect and emit `NewReleaseNotice`.
    pub async fn check_new_releases(&self) -> AppResult<Option<NewReleaseNotice>> {
        let page = self
            .fetch_catalog(CatalogQuery {
                section: CatalogSection::Latest,
                keyword: None,
                param_name: None,
                param_value: None,
                label_id: None,
                force_refresh: true,
            })
            .await?;

        if page.latest_groups.is_empty() {
            return Ok(None);
        }

        let newest_date = page.latest_groups[0].date.clone();
        let current_ids: Vec<String> = page
            .latest_groups
            .iter()
            .flat_map(|g| g.items.iter().map(|i| i.id.clone()))
            .take(120)
            .collect();

        let prev_state: Option<LatestSeenState> = self
            .db
            .get_site_cache(LATEST_SEEN_STATE_KEY)
            .ok()
            .flatten()
            .and_then(|(json, _, _)| serde_json::from_str(&json).ok());

        let notice = match prev_state {
            None => None,
            Some(prev) => {
                let prev_set: HashSet<String> = prev.seen_ids.into_iter().collect();
                build_new_release_notice(&page.latest_groups, &prev_set)
            }
        };

        let next_state = LatestSeenState {
            latest_date: newest_date,
            seen_ids: current_ids,
        };
        if let Ok(serialized) = serde_json::to_string(&next_state) {
            let _ = self.db.set_site_cache(
                LATEST_SEEN_STATE_KEY,
                &serialized,
                Utc::now().timestamp(),
                None,
            );
        }

        Ok(notice)
    }

    async fn wait_rate_limit(&self) {
        let min_interval = Duration::from_millis(
            self.current_rules().politeness.min_request_interval_ms,
        );
        if min_interval.is_zero() {
            return;
        }
        let mut guard = self.last_request_at.lock().await;
        if let Some(last) = *guard {
            let elapsed = last.elapsed();
            if elapsed < min_interval {
                tokio::time::sleep(min_interval - elapsed).await;
            }
        }
        *guard = Some(Instant::now());
    }

    async fn send_get(&self, url: &str, fail_on_login_redirect: bool) -> AppResult<FetchedPage> {
        self.send_following_redirects(Method::GET, url, None, None, fail_on_login_redirect)
            .await
    }

    async fn send_post_form(
        &self,
        url: &str,
        referer: &str,
        fields: &[(String, String)],
    ) -> AppResult<FetchedPage> {
        self.send_following_redirects(Method::POST, url, Some(referer), Some(fields), false)
            .await
    }

    async fn send_following_redirects(
        &self,
        initial_method: Method,
        initial_url: &str,
        referer: Option<&str>,
        form_fields: Option<&[(String, String)]>,
        fail_on_login_redirect: bool,
    ) -> AppResult<FetchedPage> {
        let rules = self.current_rules();
        let mut method = initial_method;
        let mut current_url = Url::parse(initial_url)
            .map_err(|e| site_parse_err(format!("请求 URL 无效 ({initial_url}): {e}")))?;
        let mut pending_form = form_fields;
        let mut current_referer = referer.map(|s| s.to_string());

        for _hop in 0..=MAX_REDIRECT_HOPS {
            self.wait_rate_limit().await;

            let mut req = self.http.request(method.clone(), current_url.clone());
            if let Some(ref ref_url) = current_referer {
                if let Ok(val) = HeaderValue::from_str(ref_url) {
                    req = req.header(REFERER, val);
                }
            }
            if let Some(fields) = pending_form {
                req = req.form(fields);
            }

            let resp = req
                .send()
                .await
                .map_err(|e| site_net_err(format!("请求 {} 失败: {e}", current_url)))?;

            let status = resp.status();

            if status.is_redirection() {
                if let Some(loc_header) = resp.headers().get(LOCATION) {
                    if let Ok(loc_str) = loc_header.to_str() {
                        let next_url = current_url.join(loc_str).map_err(|e| {
                            site_net_err(format!("重定向地址无效 ({loc_str}): {e}"))
                        })?;

                        if fail_on_login_redirect && rules.is_login_redirect(next_url.as_str()) {
                            return Err(AppError::SiteAuthRequired);
                        }

                        if !rules.is_same_origin_url(next_url.as_str()) {
                            return Err(site_net_err(format!(
                                "拦截跨站重定向: {}",
                                next_url
                            )));
                        }

                        // RFC 7231: 301/302/303 after POST converts to GET without body.
                        if matches!(
                            status,
                            StatusCode::MOVED_PERMANENTLY
                                | StatusCode::FOUND
                                | StatusCode::SEE_OTHER
                        ) {
                            method = Method::GET;
                            pending_form = None;
                        }
                        current_referer = Some(current_url.to_string());
                        current_url = next_url;
                        continue;
                    }
                }
            }

            let final_url = resp.url().to_string();
            let body = resp
                .text()
                .await
                .map_err(|e| site_net_err(format!("读取响应正文失败 ({final_url}): {e}")))?;

            if status.is_server_error() {
                return Err(site_net_err(format!(
                    "站点服务暂时异常 (HTTP {}): {final_url}",
                    status.as_u16()
                )));
            }
            if fail_on_login_redirect && status == StatusCode::UNAUTHORIZED {
                return Err(AppError::SiteAuthRequired);
            }

            return Ok(FetchedPage {
                final_url,
                body,
            });
        }

        Err(site_net_err(format!(
            "请求 {} 重定向次数过多",
            initial_url
        )))
    }

    fn get_cached_catalog(&self, key: &str, ttl: Duration) -> Option<CatalogPage> {
        let guard = self.catalog_cache.read().ok()?;
        let entry = guard.get(key)?;
        if entry.inserted_at.elapsed() < ttl {
            Some(entry.value.clone())
        } else {
            None
        }
    }

    fn put_cached_catalog(&self, key: String, page: CatalogPage) {
        if let Ok(mut guard) = self.catalog_cache.write() {
            if guard.len() > 128 {
                guard.clear();
            }
            guard.insert(
                key,
                CacheEntry {
                    value: page,
                    inserted_at: Instant::now(),
                },
            );
        }
    }

    fn get_cached_detail(&self, key: &str, ttl: Duration) -> Option<AlbumDetail> {
        let guard = self.detail_cache.read().ok()?;
        let entry = guard.get(key)?;
        if entry.inserted_at.elapsed() < ttl {
            Some(entry.value.clone())
        } else {
            None
        }
    }

    fn put_cached_detail(&self, key: String, detail: AlbumDetail) {
        if let Ok(mut guard) = self.detail_cache.write() {
            if guard.len() > 256 {
                guard.clear();
            }
            guard.insert(
                key,
                CacheEntry {
                    value: detail,
                    inserted_at: Instant::now(),
                },
            );
        }
    }
}

fn upgrade_legacy_rules(mut rules: SiteRules) -> SiteRules {
    let defaults = SiteRules::default_rules();
    let mut upgraded = false;

    if !rules.catalog.next_cursor_selector.contains("p.more") {
        rules.catalog.next_cursor_selector = defaults.catalog.next_cursor_selector.clone();
        upgraded = true;
    }

    if !rules
        .catalog
        .filter_active_classes
        .iter()
        .any(|c| c.eq_ignore_ascii_case("selecttab"))
    {
        rules
            .catalog
            .filter_active_classes
            .push("selecttab".to_string());
        upgraded = true;
    }

    if upgraded && rules.version == "1.0.0" {
        rules.version = defaults.version;
    }

    rules
}

fn build_http_client(rules: &SiteRules, cookie_jar: Arc<SiteCookieJar>) -> AppResult<Client> {
    let mut headers = HeaderMap::new();
    headers.insert(
        ACCEPT,
        HeaderValue::from_static(
            "text/html,application/xhtml+xml,application/xml;q=0.9,application/json;q=0.8,*/*;q=0.7",
        ),
    );
    headers.insert(
        ACCEPT_LANGUAGE,
        HeaderValue::from_static("zh-CN,zh;q=0.9,en;q=0.8"),
    );

    Client::builder()
        .user_agent(&rules.politeness.user_agent)
        .default_headers(headers)
        .cookie_provider(cookie_jar)
        .redirect(Policy::none())
        .timeout(Duration::from_secs(rules.politeness.request_timeout_secs))
        .build()
        .map_err(|e| site_net_err(format!("初始化 HTTP 客户端失败: {e}")))
}
