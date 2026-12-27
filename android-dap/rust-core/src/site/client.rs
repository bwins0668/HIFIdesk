use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use chrono::Utc;
use reqwest::cookie::CookieStore;
use reqwest::header::{HeaderMap, HeaderValue, ACCEPT, ACCEPT_LANGUAGE, COOKIE, LOCATION, REFERER};
use reqwest::redirect::Policy;
use reqwest::{Client, Method, StatusCode};
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;
use url::Url;

use crate::db::Database;
use crate::error::{AppError, AppResult};
use crate::models::{AlbumDetail, CatalogPage, CatalogSection, NewReleaseNotice, SiteAuthStatus};
use crate::site::auth::{
    clear_persisted_cookies, extract_login_error, hydrate_cookies_from_db, parse_login_form,
    parse_member_status, persist_cookies_if_dirty, persist_cookies_to_db, SiteCookieJar,
};
use crate::site::parser::{
    annotate_album_detail_local_status, annotate_local_status, build_new_release_notice,
    detect_auth_redirect, extract_album_id, parse_album_detail, parse_catalog_page,
    resolve_site_stream_url,
};
use crate::site::{site_auth_failed_err, site_net_err, site_parse_err, SiteRules};

const MAX_REDIRECT_HOPS: usize = 6;
const SITE_RULES_OVERRIDE_KEY: &str = "site_rules_override_json";
const LATEST_SEEN_STATE_KEY: &str = "site_latest_seen_state";
const SITE_CACHE_LAST_PRUNED_KEY: &str = "site_cache_last_pruned_at";
pub const SITE_CACHE_MAX_AGE_SECS: i64 = 604_800; // 7 days
const CATALOG_CACHE_MAX_ENTRIES: usize = 64;
const DETAIL_CACHE_MAX_ENTRIES: usize = 128;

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

/// Complete `hr.cnhifi.net` adapter service with Android Keystore-encrypted session cookies,
/// polite >=500ms rate limiting, 5-minute TTL cache, hot-reloadable `site_rules.json` v1.1.0,
/// signed cursor pagination, local library owned/upgrade annotation, and `/latest/` polling.
pub struct SiteService {
    http: Client,
    /// Cookie-less client used for non-destructive release checks so transient errors or
    /// rogue `Set-Cookie` headers never mutate active session cookies in `cookie_jar`.
    readonly_http: Client,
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

        // Keep SQLite `site_cache` lean across months of usage (prune expired rows every 7 days).
        if let Err(err) = prune_expired_site_cache_in_db(&db, Utc::now().timestamp()) {
            tracing::warn!("failed to prune expired site_cache entries: {err}");
        }

        let cookie_jar = Arc::new(SiteCookieJar::new());
        if let Err(err) = hydrate_cookies_from_db(&db, &cookie_jar) {
            tracing::warn!("failed to hydrate persisted site cookies: {err}");
        }

        let http = build_http_client(&initial_rules, Some(Arc::clone(&cookie_jar)))?;
        let readonly_http = build_http_client(&initial_rules, None)?;

        Ok(Self {
            http,
            readonly_http,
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
        let _ = prune_expired_site_cache_in_db(&db, Utc::now().timestamp());
        let cookie_jar = Arc::new(SiteCookieJar::new());
        let _ = hydrate_cookies_from_db(&db, &cookie_jar);
        let http = build_http_client(&rules, Some(Arc::clone(&cookie_jar)))?;
        let readonly_http = build_http_client(&rules, None)?;

        Ok(Self {
            http,
            readonly_http,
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

    /// Return the configured browser User-Agent string for site requests and audition streams.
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
        let parsed = Url::parse(trimmed)
            .or_else(|_| {
                let resolved = self.current_rules().absolute_url(trimmed, None);
                Url::parse(&resolved)
            })
            .ok()?;
        let header_val = self.cookie_jar.cookies(&parsed)?;
        let header_str = header_val.to_str().ok()?.trim();
        if header_str.is_empty() {
            None
        } else {
            Some(header_str.to_string())
        }
    }

    /// Invalidate all in-memory catalog & album detail caches (e.g. after local album add/delete)
    /// so ownership and upgrade badges immediately reflect the current SQLite library.
    pub fn invalidate_caches(&self) {
        if let Ok(mut guard) = self.catalog_cache.write() {
            guard.clear();
        }
        if let Ok(mut guard) = self.detail_cache.write() {
            guard.clear();
        }
    }

    pub fn clear_cache(&self) {
        self.invalidate_caches();
        let _ = prune_expired_site_cache_in_db(&self.db, Utc::now().timestamp());
    }

    /// Prune expired in-memory catalog/detail entries and compact SQLite `site_cache`
    /// whenever more than 7 days (`604_800` secs) have elapsed since the last prune,
    /// preserving `SITE_RULES_OVERRIDE_KEY` and `LATEST_SEEN_STATE_KEY`.
    pub fn prune_expired_site_cache(&self) -> AppResult<bool> {
        let ttl = Duration::from_secs(self.current_rules().politeness.cache_ttl_secs);
        if let Ok(mut guard) = self.catalog_cache.write() {
            guard.retain(|_, entry| entry.inserted_at.elapsed() < ttl);
        }
        if let Ok(mut guard) = self.detail_cache.write() {
            guard.retain(|_, entry| entry.inserted_at.elapsed() < ttl);
        }
        prune_expired_site_cache_in_db(&self.db, Utc::now().timestamp())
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

    /// Reset rules back to bundled defaults and return pretty-printed JSON.
    pub fn reset_rules_json(&self) -> AppResult<String> {
        let rules = self.reset_rules()?;
        rules.to_pretty_json()
    }

    /// Verify live authentication status against `GET /member-status.php`.
    pub async fn auth_status(&self) -> AppResult<SiteAuthStatus> {
        let rules = self.current_rules();
        let url = rules.absolute_url(&rules.routes.member_status, None);
        let page = self.send_get_readonly(&url, false).await?;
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
                .unwrap_or_else(|| "登录失败，请检查手机号、密码或使用临时网页登录".to_string());
            return Err(site_auth_failed_err(reason));
        }

        // Step 5: Persist cookies encrypted via Android Keystore into SQLite `kv_secrets`.
        persist_cookies_to_db(&self.db, &self.cookie_jar)?;
        self.clear_cache();
        Ok(status)
    }

    /// Import cookies extracted from Android's ephemeral login WebView (`CookieManager.getCookie`),
    /// verify live session via `/member-status.php`, encrypt & persist into SQLite (`crypto_keystore`),
    /// and allow Android UI to immediately `destroy()` the WebView with zero RAM leak.
    pub async fn import_webview_cookies(&self, cookie_header: &str) -> AppResult<SiteAuthStatus> {
        let rules = self.current_rules();
        let previous_snapshot = self.cookie_jar.snapshot();
        let previous_dirty = self.cookie_jar.is_dirty();

        let count = self
            .cookie_jar
            .import_cookie_header(cookie_header, &rules.base_url)?;
        if count == 0 {
            return Err(site_parse_err("未检测到有效的 Cookie 键值对"));
        }

        let status = match self.auth_status().await {
            Ok(s) => s,
            Err(err) => {
                self.cookie_jar.replace_all(previous_snapshot);
                if !previous_dirty {
                    self.cookie_jar.mark_clean();
                }
                return Err(err);
            }
        };

        if status.logged_in {
            persist_cookies_to_db(&self.db, &self.cookie_jar)?;
            self.invalidate_caches();
            Ok(status)
        } else {
            self.cookie_jar.replace_all(previous_snapshot);
            if !previous_dirty {
                self.cookie_jar.mark_clean();
            }
            Err(site_auth_failed_err(
                "尚未检测到有效的官网登录会话，请先在网页内点击登录按钮完成后再同步",
            ))
        }
    }

    /// Alias for `import_webview_cookies` preserving desktop method naming compatibility.
    pub async fn import_cookies(&self, cookie_header: &str) -> AppResult<SiteAuthStatus> {
        self.import_webview_cookies(cookie_header).await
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

    /// Annotate a `CatalogPage` in-place with `owned_in_local`, `upgrade_available`,
    /// and `local_format_badge` using the current SQLite local library snapshot.
    pub fn annotate_catalog_page(&self, page: &mut CatalogPage) {
        if let Ok(local_albums) = self.db.list_local_albums(None, None, false) {
            annotate_local_status(page, &local_albums);
        }
    }

    /// Annotate an `AlbumDetail` in-place with `owned_in_local`, `upgrade_available`,
    /// and `local_format_badge` using the current SQLite local library snapshot.
    pub fn annotate_album_detail(&self, detail: &mut AlbumDetail) {
        if let Ok(local_albums) = self.db.list_local_albums(None, None, false) {
            annotate_album_detail_local_status(detail, &local_albums);
        }
    }

    /// Fetch a catalog section (`/`, `/hires/`, `/class/`, `/chanpai/`, `/free-audition/`, `/latest/`, `/search/`).
    pub async fn fetch_catalog(&self, query: CatalogQuery) -> AppResult<CatalogPage> {
        let url = self.build_catalog_url(&query)?;
        self.fetch_catalog_by_url(query.section, &url, query.force_refresh)
            .await
    }

    /// Fetch any catalog page or signed cursor pagination URL (`next_cursor_url`) verbatim.
    /// Never synthesizes page numbers; enforces same-origin validation, 5-minute TTL cache,
    /// >=500ms polite rate limiting, auth-redirect detection (`AppError::SiteAuthRequired`),
    /// and fresh local library owned/upgrade annotation.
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
                self.annotate_catalog_page(&mut cached);
                return Ok(cached);
            }
        }

        let page = self.send_get(&resolved_url, true).await?;
        if detect_auth_redirect(&page.final_url, &page.body, &rules) {
            return Err(AppError::SiteAuthRequired);
        }

        let mut parsed = parse_catalog_page(section, &page.body, &page.final_url, &rules, false)?;
        self.put_cached_catalog(cache_key, parsed.clone());
        self.annotate_catalog_page(&mut parsed);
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
            if let Some(mut cached) = self.get_cached_detail(&detail_url, ttl) {
                Self::ensure_detail_stream_urls_resolved(&mut cached, &rules);
                self.annotate_album_detail(&mut cached);
                return Ok(cached);
            }
        }

        let page = self.send_get(&detail_url, true).await?;
        if detect_auth_redirect(&page.final_url, &page.body, &rules) {
            return Err(AppError::SiteAuthRequired);
        }

        let mut detail = parse_album_detail(&resolved_id, &page.body, &page.final_url, &rules)?;
        Self::ensure_detail_stream_urls_resolved(&mut detail, &rules);
        self.put_cached_detail(detail_url, detail.clone());
        self.annotate_album_detail(&mut detail);
        Ok(detail)
    }

    fn ensure_detail_stream_urls_resolved(detail: &mut AlbumDetail, rules: &SiteRules) {
        let base_hint = if detail.detail_url.trim().is_empty() {
            None
        } else {
            Some(detail.detail_url.as_str())
        };
        if !detail.cover_url.trim().is_empty() {
            if let Some(resolved_cover) =
                resolve_site_stream_url(&detail.cover_url, base_hint, rules)
            {
                detail.cover_url = resolved_cover;
            }
        }
        for track in &mut detail.audition_tracks {
            if let Some(resolved_url) = resolve_site_stream_url(&track.url, base_hint, rules) {
                track.url = resolved_url;
            }
            if let Some(ref c) = track.cover_url.clone() {
                track.cover_url = resolve_site_stream_url(c, base_hint, rules);
            } else if !detail.cover_url.is_empty() {
                track.cover_url = Some(detail.cover_url.clone());
            }
        }
    }

    /// Lightweight non-destructive `/latest/` poller comparing newest album IDs & date against
    /// persisted state to detect and return `NewReleaseNotice`.
    /// Uses `readonly_http` so transient errors or server `Set-Cookie` headers never mutate active
    /// session cookies or corrupt `LATEST_SEEN_STATE_KEY`.
    pub async fn check_new_releases(&self) -> AppResult<Option<NewReleaseNotice>> {
        let rules = self.current_rules();
        let url = self.build_catalog_url(&CatalogQuery {
            section: CatalogSection::Latest,
            keyword: None,
            param_name: None,
            param_value: None,
            label_id: None,
            force_refresh: true,
        })?;

        let raw_page = self.send_get_readonly(&url, true).await?;
        if detect_auth_redirect(&raw_page.final_url, &raw_page.body, &rules) {
            return Err(AppError::SiteAuthRequired);
        }

        let mut page = parse_catalog_page(
            CatalogSection::Latest,
            &raw_page.body,
            &raw_page.final_url,
            &rules,
            false,
        )?;
        self.annotate_catalog_page(&mut page);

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

        let _ = self.prune_expired_site_cache();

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
        self.send_following_redirects(Method::GET, url, None, None, fail_on_login_redirect, false)
            .await
    }

    async fn send_get_readonly(
        &self,
        url: &str,
        fail_on_login_redirect: bool,
    ) -> AppResult<FetchedPage> {
        self.send_following_redirects(Method::GET, url, None, None, fail_on_login_redirect, true)
            .await
    }

    async fn send_post_form(
        &self,
        url: &str,
        referer: &str,
        fields: &[(String, String)],
    ) -> AppResult<FetchedPage> {
        self.send_following_redirects(
            Method::POST,
            url,
            Some(referer),
            Some(fields),
            false,
            false,
        )
        .await
    }

    async fn send_following_redirects(
        &self,
        initial_method: Method,
        initial_url: &str,
        referer: Option<&str>,
        form_fields: Option<&[(String, String)]>,
        fail_on_login_redirect: bool,
        readonly: bool,
    ) -> AppResult<FetchedPage> {
        let rules = self.current_rules();
        let client = if readonly {
            &self.readonly_http
        } else {
            &self.http
        };
        let mut method = initial_method;
        let mut current_url = Url::parse(initial_url)
            .map_err(|e| site_parse_err(format!("请求 URL 无效 ({initial_url}): {e}")))?;
        let mut pending_form = form_fields;
        let mut current_referer = referer.map(|s| s.to_string());

        for _hop in 0..=MAX_REDIRECT_HOPS {
            self.wait_rate_limit().await;

            let mut req = client.request(method.clone(), current_url.clone());
            if readonly {
                if let Some(cookie_hdr) = self.export_cookie_header_for_url(current_url.as_str()) {
                    if let Ok(val) = HeaderValue::from_str(&cookie_hdr) {
                        req = req.header(COOKIE, val);
                    }
                }
            }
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
                            return Err(site_net_err(format!("拦截跨站重定向: {next_url}")));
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

            // Persist any rotated session cookies reliably after non-readonly successful responses.
            if !readonly && status.is_success() {
                let _ = persist_cookies_if_dirty(&self.db, &self.cookie_jar);
            }

            return Ok(FetchedPage { final_url, body });
        }

        Err(site_net_err(format!("请求 {initial_url} 重定向次数过多")))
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
        let ttl = Duration::from_secs(self.current_rules().politeness.cache_ttl_secs);
        if let Ok(mut guard) = self.catalog_cache.write() {
            guard.retain(|_, entry| entry.inserted_at.elapsed() < ttl);
            if guard.len() >= CATALOG_CACHE_MAX_ENTRIES && !guard.contains_key(&key) {
                if let Some(oldest_key) = guard
                    .iter()
                    .min_by_key(|(_, entry)| entry.inserted_at)
                    .map(|(k, _)| k.clone())
                {
                    guard.remove(&oldest_key);
                }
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
        let ttl = Duration::from_secs(self.current_rules().politeness.cache_ttl_secs);
        if let Ok(mut guard) = self.detail_cache.write() {
            guard.retain(|_, entry| entry.inserted_at.elapsed() < ttl);
            if guard.len() >= DETAIL_CACHE_MAX_ENTRIES && !guard.contains_key(&key) {
                if let Some(oldest_key) = guard
                    .iter()
                    .min_by_key(|(_, entry)| entry.inserted_at)
                    .map(|(k, _)| k.clone())
                {
                    guard.remove(&oldest_key);
                }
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

/// Prune expired rows from SQLite `site_cache` once every 7 days (`SITE_CACHE_MAX_AGE_SECS = 604_800`)
/// using only existing `Database` public `site_cache` methods (`get_site_cache`, `set_site_cache`,
/// `clear_site_cache`). Preserves durable singleton keys (`SITE_RULES_OVERRIDE_KEY` and bounded
/// `LATEST_SEEN_STATE_KEY`) while sweeping any accumulated legacy or expired cache entries.
fn prune_expired_site_cache_in_db(db: &Database, now_ts: i64) -> AppResult<bool> {
    if let Some((_, last_pruned_at, _)) = db.get_site_cache(SITE_CACHE_LAST_PRUNED_KEY)? {
        let age_secs = now_ts.saturating_sub(last_pruned_at);
        if age_secs < SITE_CACHE_MAX_AGE_SECS && last_pruned_at <= now_ts.saturating_add(86_400) {
            return Ok(false);
        }
    }

    let rules_override = db.get_site_cache(SITE_RULES_OVERRIDE_KEY)?;
    let latest_seen = db.get_site_cache(LATEST_SEEN_STATE_KEY)?;

    db.clear_site_cache()?;

    if let Some((json, ts, etag)) = rules_override {
        db.set_site_cache(SITE_RULES_OVERRIDE_KEY, &json, ts, etag.as_deref())?;
    }
    if let Some((json, ts, etag)) = latest_seen {
        if let Ok(mut state) = serde_json::from_str::<LatestSeenState>(&json) {
            if state.seen_ids.len() > 120 {
                state.seen_ids.truncate(120);
            }
            if let Ok(compact_json) = serde_json::to_string(&state) {
                db.set_site_cache(LATEST_SEEN_STATE_KEY, &compact_json, ts, etag.as_deref())?;
            }
        }
    }

    let marker_payload = format!(r#"{{"prunedAt":{now_ts}}}"#);
    db.set_site_cache(SITE_CACHE_LAST_PRUNED_KEY, &marker_payload, now_ts, None)?;
    Ok(true)
}

/// Auto-upgrade legacy 1.0.0 rules so `p.more > a` pagination and `selecttab` active filters work.
pub fn upgrade_legacy_rules(mut rules: SiteRules) -> SiteRules {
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

fn build_http_client(
    rules: &SiteRules,
    cookie_jar: Option<Arc<SiteCookieJar>>,
) -> AppResult<Client> {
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

    let mut builder = Client::builder()
        .user_agent(&rules.politeness.user_agent)
        .default_headers(headers)
        .redirect(Policy::none())
        .timeout(Duration::from_secs(rules.politeness.request_timeout_secs));
    if let Some(jar) = cookie_jar {
        builder = builder.cookie_provider(jar);
    }
    builder
        .build()
        .map_err(|e| site_net_err(format!("初始化 HTTP 客户端失败: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[test]
    fn upgrade_legacy_rules_patches_v1_0_0_selectors() {
        let mut legacy = SiteRules::default_rules();
        legacy.version = "1.0.0".to_string();
        legacy.catalog.next_cursor_selector = "div.nextbutton.more > a".to_string();
        legacy
            .catalog
            .filter_active_classes
            .retain(|c| !c.eq_ignore_ascii_case("selecttab"));

        let upgraded = upgrade_legacy_rules(legacy);
        assert_eq!(upgraded.version, "1.1.0");
        assert!(upgraded.catalog.next_cursor_selector.contains("p.more"));
        assert!(upgraded
            .catalog
            .filter_active_classes
            .iter()
            .any(|c| c == "selecttab"));
    }

    #[tokio::test]
    async fn import_webview_cookies_verifies_persists_and_rolls_back_on_invalid() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base_url = format!("http://{addr}");

        tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 4096];
                    let n = socket.read(&mut buf).await.unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let body = if req.contains("PHPSESSID=good_webview_session") {
                        r#"{"phone":"13800138000"}"#
                    } else {
                        r#"{"phone":null}"#
                    };
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = socket.write_all(resp.as_bytes()).await;
                });
            }
        });

        let db = Database::new_in_memory().unwrap();
        let mut rules = SiteRules::default_rules();
        rules.base_url = base_url;
        rules.politeness.min_request_interval_ms = 0;

        let service = SiteService::with_rules(db.clone(), rules, None).unwrap();

        let bad = service
            .import_webview_cookies("PHPSESSID=expired_cookie")
            .await
            .expect_err("unauthenticated cookie import must reject and roll back");
        assert!(bad.to_string().contains("尚未检测到有效的官网登录会话"));
        assert!(!db.has_secret("site_session_cookies").unwrap());

        let good = service
            .import_webview_cookies("PHPSESSID=good_webview_session; uid=7")
            .await
            .unwrap();
        assert!(good.logged_in);
        assert_eq!(good.phone_masked.as_deref(), Some("138****8000"));
        assert!(db.has_secret("site_session_cookies").unwrap());
    }

    #[tokio::test]
    async fn fetch_catalog_and_album_detail_unify_local_ownership_and_resolve_audition_urls() {
        use crate::models::LocalAlbum;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base_url = format!("http://{addr}");

        tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 4096];
                    let n = socket.read(&mut buf).await.unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let first_line = req.lines().next().unwrap_or("");
                    let body = if first_line.contains("/show/") {
                        r#"<!doctype html><html><body>
                          <img class="detailsimg" src="/uploads/cover_kob.jpg" />
                          <div class="details_xx1">
                            <div class="details_name">【母带】Miles Davis - Kind of Blue [FLAC 24-96] (SACD)</div>
                            <div class="from"><a href="/search/?key=miles"><span class="lanse">Miles Davis</span></a></div>
                            <div class="biaoshi"><span class="lanse">FLAC</span></div>
                          </div>
                          <div class="details_xx2">
                            <div class="xx2_item"><span class="fb color666">采样率：</span><span class="color666">24bit/96kHz</span></div>
                          </div>
                          <script id="album-audio">[{"title":"01 So What","url":"/audition/so_what.flac"}]</script>
                        </body></html>"#
                    } else {
                        r#"<!doctype html><html><body>
                          <div class="tuijian_row">
                            <a class="tuijian_item img-badge-box" href="/show/?id=kob96">
                              <img class="imgin" src="/uploads/cover_kob.jpg" />
                              <div class="zhuanji_title">【母带】Miles Davis - Kind of Blue [FLAC 24-96] (SACD)</div>
                              <div class="zhuanji_zz">Miles Davis</div>
                              <div class="felx_b"><div class="buhuanhang"><span class="bm">FLAC|96kHz/24bit</span></div></div>
                            </a>
                          </div>
                        </body></html>"#
                    };
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = socket.write_all(resp.as_bytes()).await;
                });
            }
        });

        let db = Database::new_in_memory().unwrap();
        db.upsert_local_album(&LocalAlbum {
            id: "loc_kob".to_string(),
            title: "Kind of Blue [FLAC 16-44.1]".to_string(),
            artist: "Miles Davis".to_string(),
            format_badge: "FLAC 16bit/44.1kHz".to_string(),
            sample_rate: 44_100,
            bit_depth: 16,
            folder_path: "/storage/external_sd/Music/Miles Davis - Kind of Blue".to_string(),
            track_count: 5,
            total_duration_secs: 2700.0,
            ..Default::default()
        })
        .unwrap();

        let mut rules = SiteRules::default_rules();
        rules.base_url = base_url.clone();
        rules.politeness.min_request_interval_ms = 0;

        let service = SiteService::with_rules(db, rules, None).unwrap();

        let catalog = service
            .fetch_catalog(CatalogQuery {
                section: CatalogSection::Hires,
                keyword: None,
                param_name: None,
                param_value: None,
                label_id: None,
                force_refresh: true,
            })
            .await
            .unwrap();
        assert_eq!(catalog.items.len(), 1);
        assert!(catalog.items[0].owned_in_local);
        assert!(catalog.items[0].upgrade_available);
        assert_eq!(
            catalog.items[0].local_format_badge.as_deref(),
            Some("FLAC 16bit/44.1kHz")
        );

        let detail = service
            .fetch_album_detail("kob96", Some("/show/?id=kob96"), false)
            .await
            .unwrap();
        assert!(detail.owned_in_local);
        assert!(detail.upgrade_available);
        assert_eq!(
            detail.local_format_badge.as_deref(),
            Some("FLAC 16bit/44.1kHz")
        );
        assert_eq!(detail.audition_tracks.len(), 1);
        assert_eq!(
            detail.audition_tracks[0].url,
            format!("{base_url}/audition/so_what.flac")
        );

        service.invalidate_caches();
        assert!(service.catalog_cache.read().unwrap().is_empty());
        assert!(service.detail_cache.read().unwrap().is_empty());
    }

    #[tokio::test]
    async fn check_new_releases_is_non_destructive_and_preserves_session_cookies() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base_url = format!("http://{addr}");

        tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 4096];
                    let _ = socket.read(&mut buf).await.unwrap_or(0);
                    let body = "<html><body>temporary error</body></html>";
                    let resp = format!(
                        "HTTP/1.1 502 Bad Gateway\r\nSet-Cookie: PHPSESSID=deleted; Path=/; Max-Age=0\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = socket.write_all(resp.as_bytes()).await;
                });
            }
        });

        let db = Database::new_in_memory().unwrap();
        let mut rules = SiteRules::default_rules();
        rules.base_url = base_url.clone();
        rules.politeness.min_request_interval_ms = 0;

        let service = SiteService::with_rules(db.clone(), rules, None).unwrap();
        service
            .cookie_jar
            .import_cookie_header("PHPSESSID=active_session_keep", &base_url)
            .unwrap();
        persist_cookies_to_db(&db, &service.cookie_jar).unwrap();

        let err = service.check_new_releases().await;
        assert!(err.is_err());

        let kept = service
            .export_cookie_header_for_url(&base_url)
            .expect("session cookies must survive transient release check failure");
        assert!(kept.contains("PHPSESSID=active_session_keep"));
        assert!(!service.cookie_jar.is_dirty());
    }

    #[test]
    fn prune_expired_site_cache_clears_stale_rows_after_seven_days_and_preserves_durable_state() {
        let db = Database::new_in_memory().unwrap();
        let t0: i64 = 1_700_000_000;
        let rules_json = SiteRules::default_rules().to_pretty_json().unwrap();
        let latest_json = serde_json::to_string(&LatestSeenState {
            latest_date: "2026-12-26".to_string(),
            seen_ids: vec!["101".to_string(), "102".to_string()],
        })
        .unwrap();

        db.set_site_cache(SITE_CACHE_LAST_PRUNED_KEY, r#"{"prunedAt":1700000000}"#, t0, None)
            .unwrap();
        db.set_site_cache(SITE_RULES_OVERRIDE_KEY, &rules_json, t0 - 10_000, None)
            .unwrap();
        db.set_site_cache(LATEST_SEEN_STATE_KEY, &latest_json, t0 - 5_000, None)
            .unwrap();
        db.set_site_cache("catalog:stale_entry", r#"{"items":[]}"#, t0 - 1_000, None)
            .unwrap();

        // Within 7-day window -> no-op.
        assert!(!prune_expired_site_cache_in_db(&db, t0 + SITE_CACHE_MAX_AGE_SECS - 1).unwrap());
        assert!(db.get_site_cache("catalog:stale_entry").unwrap().is_some());

        // At/past 7 days (`604_800` secs) -> sweeps stale entries while keeping durable keys.
        let t_prune = t0 + SITE_CACHE_MAX_AGE_SECS;
        assert!(prune_expired_site_cache_in_db(&db, t_prune).unwrap());
        assert!(db.get_site_cache("catalog:stale_entry").unwrap().is_none());
        assert_eq!(
            db.get_site_cache(SITE_RULES_OVERRIDE_KEY).unwrap().map(|(j, _, _)| j),
            Some(rules_json)
        );
        assert!(db.get_site_cache(LATEST_SEEN_STATE_KEY).unwrap().is_some());
        assert_eq!(
            db.get_site_cache(SITE_CACHE_LAST_PRUNED_KEY).unwrap().map(|(_, ts, _)| ts),
            Some(t_prune)
        );

        // Immediately afterwards -> skipped until another 7 days elapse.
        assert!(!prune_expired_site_cache_in_db(&db, t_prune + 60).unwrap());
    }
}
