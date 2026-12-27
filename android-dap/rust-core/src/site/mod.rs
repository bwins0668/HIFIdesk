pub mod auth;
pub mod client;
pub mod parser;

use std::path::Path;

use regex::Regex;
use scraper::Selector;
use serde::{Deserialize, Serialize};
use url::Url;

use crate::error::{AppError, AppResult};

pub use auth::{
    clear_persisted_cookies, extract_login_error, hydrate_cookies_from_db, mask_phone,
    parse_login_form, parse_member_status, persist_cookies_to_db, LoginFormData, SiteCookieJar,
    StoredCookie, SITE_COOKIES_SECRET_KEY,
};
pub use client::{upgrade_legacy_rules, CatalogQuery, SiteService};
pub use parser::{
    annotate_album_detail_local_status, annotate_local_status, build_new_release_notice,
    compare_album_upgrade, decode_html_entities, detect_auth_redirect, extract_album_id,
    extract_tracklist_from_description, parse_album_detail, parse_audition_tracks,
    parse_catalog_page, parse_filter_groups, parse_next_cursor_url,
};

/// Default embedded site rules loaded from `resources/site_rules.json` (v1.1.0).
pub const DEFAULT_SITE_RULES_JSON: &str = include_str!("../../resources/site_rules.json");

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SiteRules {
    pub version: String,
    pub base_url: String,
    pub routes: SiteRoutes,
    pub query_params: SiteQueryParams,
    pub auth: AuthRules,
    pub catalog: CatalogRules,
    pub chanpai: ChanpaiRules,
    pub free_audition: FreeAuditionRules,
    pub latest: LatestRules,
    pub detail: DetailRules,
    pub regexes: RegexRules,
    pub politeness: PolitenessRules,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SiteRoutes {
    pub home: String,
    pub hires: String,
    pub class: String,
    pub chanpai: String,
    pub free_audition: String,
    pub latest: String,
    pub search: String,
    pub detail: String,
    pub login: String,
    pub member_status: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SiteQueryParams {
    pub search_key: String,
    pub hires_filter_param: String,
    pub class_region_param: String,
    pub class_format_param: String,
    pub label_id_param: String,
    pub album_id_param: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuthRules {
    pub login_redirect_markers: Vec<String>,
    pub login_form_selector: String,
    pub csrf_input_selector: String,
    pub action_input_selector: String,
    pub user_field: String,
    pub pass_field: String,
    pub remember_field: String,
    pub remember_value: String,
    pub login_error_selectors: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogRules {
    pub card_container_selectors: Vec<String>,
    pub card_item_selector: String,
    pub card_cover_selector: String,
    pub card_title_selector: String,
    pub card_vip_badge_selector: String,
    pub card_vip_keywords: Vec<String>,
    pub card_free_badge_selectors: Vec<String>,
    pub card_free_keywords: Vec<String>,
    pub card_artist_selector: String,
    pub card_format_selector: String,
    pub card_hires_badge_selector: String,
    pub next_cursor_selector: String,
    pub filter_group_selector: String,
    pub filter_group_title_selector: String,
    pub filter_option_selector: String,
    pub filter_active_classes: Vec<String>,
    pub artist_summary_container_selector: String,
    pub artist_summary_name_selector: String,
    pub artist_summary_avatar_selector: String,
    pub artist_summary_count_selector: String,
    pub artist_summary_bio_selector: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChanpaiRules {
    pub card_selector: String,
    pub link_selector: String,
    pub name_selector: String,
    pub cover_selector: String,
    pub desc_selector: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FreeAuditionRules {
    pub group_selector: String,
    pub group_title_selector: String,
    pub known_groups: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LatestRules {
    pub day_item_selector: String,
    pub day_header_selector: String,
    pub day_date_selector: String,
    pub day_update_selector: String,
    pub row_item_selector: String,
    pub row_img_link_selector: String,
    pub row_img_selector: String,
    pub row_title_link_selector: String,
    pub row_desc_selector: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DetailRules {
    pub cover_selector: String,
    pub title_selector: String,
    pub artist_selector: String,
    pub format_spec_selector: String,
    pub price_selector: String,
    pub spec_item_selector: String,
    pub spec_label_selector: String,
    pub spec_value_selector: String,
    pub audition_script_selector: String,
    pub description_cells_selector: String,
    pub description_container_selector: String,
    pub primary_download_links_selector: String,
    pub fallback_download_links_selector: String,
    pub unzip_password_input_selector: String,
    pub download_title_selector: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RegexRules {
    pub album_id_from_href: String,
    pub baidu_share_id: String,
    pub baidu_pwd_param: String,
    pub baidu_pwd_text: String,
    pub unzip_password_fallback: String,
    pub format_badge_in_desc: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PolitenessRules {
    pub min_request_interval_ms: u64,
    pub cache_ttl_secs: u64,
    pub request_timeout_secs: u64,
    pub user_agent: String,
}

impl Default for SiteRules {
    fn default() -> Self {
        Self::default_rules()
    }
}

impl SiteRules {
    pub fn default_json() -> &'static str {
        DEFAULT_SITE_RULES_JSON
    }

    pub fn default_rules() -> Self {
        serde_json::from_str(DEFAULT_SITE_RULES_JSON).unwrap_or_else(|_| Self {
            version: "fallback".to_string(),
            base_url: String::new(),
            routes: SiteRoutes::default(),
            query_params: SiteQueryParams::default(),
            auth: AuthRules::default(),
            catalog: CatalogRules::default(),
            chanpai: ChanpaiRules::default(),
            free_audition: FreeAuditionRules::default(),
            latest: LatestRules::default(),
            detail: DetailRules::default(),
            regexes: RegexRules::default(),
            politeness: PolitenessRules::default(),
        })
    }

    pub fn load_or_default(path: Option<&Path>) -> Self {
        if let Some(p) = path {
            if let Ok(content) = std::fs::read_to_string(p) {
                if let Ok(rules) = Self::from_json(&content) {
                    return rules;
                }
            }
        }
        Self::default_rules()
    }

    pub fn from_json(json: &str) -> AppResult<Self> {
        let rules: SiteRules = serde_json::from_str(json)
            .map_err(|e| site_parse_err(format!("site_rules.json 格式错误: {e}")))?;
        rules.validate()?;
        Ok(rules)
    }

    pub fn to_pretty_json(&self) -> AppResult<String> {
        serde_json::to_string_pretty(self)
            .map_err(|e| site_parse_err(format!("序列化 site_rules.json 失败: {e}")))
    }

    pub fn validate(&self) -> AppResult<()> {
        let base = Url::parse(&self.base_url)
            .map_err(|e| site_parse_err(format!("baseUrl 无效 ({}): {e}", self.base_url)))?;
        if base.scheme() != "https" && base.scheme() != "http" {
            return Err(site_parse_err(format!(
                "baseUrl 协议不受支持: {}",
                base.scheme()
            )));
        }

        // Validate key CSS selectors so hot-reloaded rules fail fast instead of silently breaking.
        let selectors: &[(&str, &str)] = &[
            ("auth.loginFormSelector", &self.auth.login_form_selector),
            ("auth.csrfInputSelector", &self.auth.csrf_input_selector),
            ("auth.actionInputSelector", &self.auth.action_input_selector),
            ("catalog.cardItemSelector", &self.catalog.card_item_selector),
            (
                "catalog.cardCoverSelector",
                &self.catalog.card_cover_selector,
            ),
            (
                "catalog.cardTitleSelector",
                &self.catalog.card_title_selector,
            ),
            (
                "catalog.cardVipBadgeSelector",
                &self.catalog.card_vip_badge_selector,
            ),
            (
                "catalog.cardArtistSelector",
                &self.catalog.card_artist_selector,
            ),
            (
                "catalog.cardFormatSelector",
                &self.catalog.card_format_selector,
            ),
            (
                "catalog.cardHiresBadgeSelector",
                &self.catalog.card_hires_badge_selector,
            ),
            (
                "catalog.nextCursorSelector",
                &self.catalog.next_cursor_selector,
            ),
            (
                "catalog.filterGroupSelector",
                &self.catalog.filter_group_selector,
            ),
            (
                "catalog.filterOptionSelector",
                &self.catalog.filter_option_selector,
            ),
            ("chanpai.cardSelector", &self.chanpai.card_selector),
            ("chanpai.linkSelector", &self.chanpai.link_selector),
            ("latest.dayItemSelector", &self.latest.day_item_selector),
            ("latest.dayHeaderSelector", &self.latest.day_header_selector),
            ("latest.dayDateSelector", &self.latest.day_date_selector),
            ("latest.dayUpdateSelector", &self.latest.day_update_selector),
            ("latest.rowItemSelector", &self.latest.row_item_selector),
            (
                "latest.rowTitleLinkSelector",
                &self.latest.row_title_link_selector,
            ),
            ("detail.coverSelector", &self.detail.cover_selector),
            ("detail.titleSelector", &self.detail.title_selector),
            ("detail.artistSelector", &self.detail.artist_selector),
            (
                "detail.formatSpecSelector",
                &self.detail.format_spec_selector,
            ),
            ("detail.priceSelector", &self.detail.price_selector),
            ("detail.specItemSelector", &self.detail.spec_item_selector),
            ("detail.specLabelSelector", &self.detail.spec_label_selector),
            ("detail.specValueSelector", &self.detail.spec_value_selector),
            (
                "detail.auditionScriptSelector",
                &self.detail.audition_script_selector,
            ),
            (
                "detail.descriptionCellsSelector",
                &self.detail.description_cells_selector,
            ),
            (
                "detail.primaryDownloadLinksSelector",
                &self.detail.primary_download_links_selector,
            ),
            (
                "detail.fallbackDownloadLinksSelector",
                &self.detail.fallback_download_links_selector,
            ),
            (
                "detail.unzipPasswordInputSelector",
                &self.detail.unzip_password_input_selector,
            ),
            (
                "detail.downloadTitleSelector",
                &self.detail.download_title_selector,
            ),
        ];

        for (name, css) in selectors {
            Selector::parse(css)
                .map_err(|e| site_parse_err(format!("CSS 选择器 {name} 无效 (`{css}`): {e:?}")))?;
        }

        for css in &self.catalog.card_container_selectors {
            Selector::parse(css)
                .map_err(|e| site_parse_err(format!("卡片容器选择器无效 (`{css}`): {e:?}")))?;
        }
        for css in &self.catalog.card_free_badge_selectors {
            Selector::parse(css)
                .map_err(|e| site_parse_err(format!("免费角标选择器无效 (`{css}`): {e:?}")))?;
        }
        for css in &self.auth.login_error_selectors {
            Selector::parse(css)
                .map_err(|e| site_parse_err(format!("登录错误提示选择器无效 (`{css}`): {e:?}")))?;
        }

        // Validate regex rules.
        let regexes: &[(&str, &str)] = &[
            ("regexes.albumIdFromHref", &self.regexes.album_id_from_href),
            ("regexes.baiduShareId", &self.regexes.baidu_share_id),
            ("regexes.baiduPwdParam", &self.regexes.baidu_pwd_param),
            ("regexes.baiduPwdText", &self.regexes.baidu_pwd_text),
            (
                "regexes.unzipPasswordFallback",
                &self.regexes.unzip_password_fallback,
            ),
            (
                "regexes.formatBadgeInDesc",
                &self.regexes.format_badge_in_desc,
            ),
        ];
        for (name, pattern) in regexes {
            Regex::new(pattern)
                .map_err(|e| site_parse_err(format!("正则规则 {name} 无效 (`{pattern}`): {e}")))?;
        }

        Ok(())
    }

    pub fn base_url_parsed(&self) -> AppResult<Url> {
        Url::parse(&self.base_url)
            .map_err(|e| site_parse_err(format!("解析 baseUrl 失败: {e}")))
    }

    /// Normalize a relative or protocol-relative URL against `base_override` (or `self.base_url`),
    /// preserving any signed query parameters verbatim.
    pub fn absolute_url(&self, raw: &str, base_override: Option<&str>) -> String {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return String::new();
        }
        if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
            return trimmed.to_string();
        }
        let base_str = base_override.unwrap_or(&self.base_url);
        if let Ok(base) = Url::parse(base_str) {
            if let Ok(joined) = base.join(trimmed) {
                return joined.to_string();
            }
        }
        if let Ok(base) = Url::parse(&self.base_url) {
            if let Ok(joined) = base.join(trimmed) {
                return joined.to_string();
            }
        }
        trimmed.to_string()
    }

    pub fn is_same_origin_url(&self, candidate: &str) -> bool {
        let Ok(base) = Url::parse(&self.base_url) else {
            return false;
        };
        let Ok(target) = Url::parse(candidate).or_else(|_| base.join(candidate)) else {
            return false;
        };
        base.scheme() == target.scheme()
            && base.host_str() == target.host_str()
            && base.port_or_known_default() == target.port_or_known_default()
    }

    pub fn is_login_redirect(&self, url: &str) -> bool {
        let lower = url.to_ascii_lowercase();
        self.auth
            .login_redirect_markers
            .iter()
            .any(|marker| lower.contains(&marker.to_ascii_lowercase()))
    }
}

pub(crate) fn site_net_err(msg: impl Into<String>) -> AppError {
    AppError::Network(msg.into())
}

pub(crate) fn site_parse_err(msg: impl Into<String>) -> AppError {
    AppError::Parse(msg.into())
}

pub(crate) fn site_auth_failed_err(msg: impl Into<String>) -> AppError {
    AppError::InvalidInput(msg.into())
}
