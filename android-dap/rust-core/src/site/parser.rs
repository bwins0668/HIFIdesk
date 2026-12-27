use std::collections::{HashMap, HashSet};

use chrono::Utc;
use crate::SafeRegex;
use regex::Regex;
use scraper::{CaseSensitivity, ElementRef, Html, Node, Selector};
use url::Url;

use crate::error::AppResult;
use crate::models::{
    AlbumCard, AlbumDetail, ArtistSummary, AuditionTrack, CatalogPage, CatalogSection,
    DownloadLink, FilterGroup, FilterOption, LabelCard, LatestDayGroup, LocalAlbum,
    NewReleaseNotice,
};
use crate::site::SiteRules;

pub const FALLBACK_NEXT_CURSOR_SELECTOR: &str =
    "p.more > a, div.nextbutton.more > a, div.nextbutton > a, .more > a[href*='nextid='], a[href*='nextid='][href*='sig=']";

static MATCH_SQUARE_BRACKET_RE: SafeRegex =
    SafeRegex::new(|| Regex::new(r"(?i)[\[【][^\]】]*[\]】]").ok());
static MATCH_PAREN_NOISE_RE: SafeRegex = SafeRegex::new(|| {
    Regex::new(
        r"(?i)[\(（][^)）]*(?:flac|wav|dsd\d*|dsf|dff|mqa|mqcd|sacd|iso|xrcd\d*|uhqcd|hqcd|shm-?(?:cd|sacd)|blu-?spec|bscd\d*|k2hd|hi-?res|hires|alac|ape|aiff|wv|wavpack|mp3|aac|ogg|opus|bit|khz|mhz|(?:16|24|32)\s*[/\-]\s*(?:44(?:\.1)?|48|88(?:\.2)?|96|176(?:\.4)?|192|352(?:\.8)?|384)|remaster\w*|deluxe|edition|version|limited|anniversary|mono|stereo|vinyl|5\.1\s*ch|dolby|atmos|(?:cd|disc|lp)\s*\d+|[1-9]cd|母带|无损|分轨|整轨|抓轨|自抓|原盘|镜像|头版|首版|日版|港版|台版|德版|欧版|美版|韩版|引进版|黑胶|杜比|\b(?:19|20)\d{2}\b)[^)）]*[\)）]",
    )
    .ok()
});
static MATCH_FORMAT_TOKENS_RE: SafeRegex = SafeRegex::new(|| {
    Regex::new(
        r"(?i)(?:^|[\s_\-/|·])(?:flac|wav|alac|ape|aiff|wv|wavpack|mqa|mqcd|sacd|iso|dsf|dff|xrcd\d*|uhqcd|hqcd|shm-?(?:cd|sacd)|bscd\d*|k2hd|hi-?res|hires|5\.1\s*ch|dolby\s*atmos|dsd\s*(?:64|128|256|512|1024)?|(?:16|24|32)\s*bit(?:\s*[/\-_]\s*\d+(?:\.\d+)?\s*k?hz)?|\d+(?:\.\d+)?\s*(?:khz|mhz)(?:\s*[/\-_]\s*(?:16|24|32)\s*bit)?|(?:16|24|32)\s*[/\-]\s*(?:44(?:\.1)?|48|88(?:\.2)?|96|176(?:\.4)?|192|352(?:\.8)?|384)(?:\s*k?hz)?|(?:super\s+)?deluxe\s*(?:edition|version)?|(?:special|limited|anniversary|expanded|collector'?s?)\s*(?:edition|version)|remastered|remaster|reissue)(?:$|[\s_\-/|·])",
    )
    .ok()
});
static SPEC_DSD_MULT_RE: SafeRegex =
    SafeRegex::new(|| Regex::new(r"(?i)dsd\s*(64|128|256|512|1024)").ok());
static SPEC_DSD_MHZ_RE: SafeRegex =
    SafeRegex::new(|| Regex::new(r"(?i)(\d+(?:\.\d+)?)\s*mhz").ok());
static SPEC_BIT_DEPTH_RE: SafeRegex =
    SafeRegex::new(|| Regex::new(r"(?i)(?:^|[^\d])(16|24|32)\s*bit(?:$|[^a-zA-Z])").ok());
static SPEC_KHZ_RE: SafeRegex =
    SafeRegex::new(|| Regex::new(r"(?i)(?:^|[^\d.])(\d+(?:\.\d+)?)\s*khz(?:$|[^a-zA-Z])").ok());
static SPEC_SLASH_PCM_RE: SafeRegex = SafeRegex::new(|| {
    Regex::new(
        r"(?i)(?:^|[^\d.])(16|24|32)\s*[/\-]\s*(44(?:\.1)?|48|88(?:\.2)?|96|176(?:\.4)?|192|352(?:\.8)?|384|705(?:\.6)?|768)(?:$|[^\d.])",
    )
    .ok()
});
static SPEC_REV_SLASH_PCM_RE: SafeRegex = SafeRegex::new(|| {
    Regex::new(
        r"(?i)(?:^|[^\d.])(44(?:\.1)?|48|88(?:\.2)?|96|176(?:\.4)?|192|352(?:\.8)?|384|705(?:\.6)?|768)\s*[/\-]\s*(16|24|32)(?:$|[^\d.])",
    )
    .ok()
});
static BOOK_TITLE_WITH_PREFIX_RE: SafeRegex = SafeRegex::new(|| {
    Regex::new(r"^([^《「『]{1,40}?)\s*(?:[-–—:：/|]\s*)?[《「『]([^》」』]+)[》」』]$").ok()
});
static BOOK_TITLE_INNER_RE: SafeRegex =
    SafeRegex::new(|| Regex::new(r"[《「『]([^》」』]+)[》」』]").ok());
static TRAILING_COMMA_JSON_RE: SafeRegex =
    SafeRegex::new(|| Regex::new(r",\s*([\]}])").ok());
static UNZIP_PASSWORD_ENHANCED_RE: SafeRegex = SafeRegex::new(|| {
    Regex::new(
        r"(?i)(?:解压缩?密码|解压码|压缩包?密码|archive\s*password)(?:\s*(?:为|是))?\s*[：:=】\]]*\s*([^\s<。，,；;）)】\]》]+)",
    )
    .ok()
});

/// Returns true if the final URL or HTML clearly represents a login redirect / auth gate.
pub fn detect_auth_redirect(final_url: &str, html: &str, rules: &SiteRules) -> bool {
    if rules.is_login_redirect(final_url) {
        return true;
    }

    let doc = Html::parse_document(html);
    let user_sel_str = format!("input[name='{}']", rules.auth.user_field);
    let pass_sel_str = format!("input[name='{}']", rules.auth.pass_field);
    let has_login_inputs = Selector::parse(&user_sel_str)
        .ok()
        .map(|s| doc.select(&s).next().is_some())
        .unwrap_or(false)
        && Selector::parse(&pass_sel_str)
            .ok()
            .map(|s| doc.select(&s).next().is_some())
            .unwrap_or(false);

    if !has_login_inputs {
        return false;
    }

    // Confirm there is no catalog/detail content on the page.
    let has_cards = Selector::parse(&rules.catalog.card_item_selector)
        .ok()
        .map(|s| doc.select(&s).next().is_some())
        .unwrap_or(false);
    let has_detail = Selector::parse(&rules.detail.title_selector)
        .ok()
        .map(|s| doc.select(&s).next().is_some())
        .unwrap_or(false);
    let has_latest = Selector::parse(&rules.latest.day_item_selector)
        .ok()
        .map(|s| doc.select(&s).next().is_some())
        .unwrap_or(false);
    let has_chanpai = Selector::parse(&rules.chanpai.card_selector)
        .ok()
        .map(|s| doc.select(&s).next().is_some())
        .unwrap_or(false);

    !(has_cards || has_detail || has_latest || has_chanpai)
}

/// Extract opaque album/label ID from an `href` such as `/show/?id=<OPAQUE_ID>` or `/chanpai/?id=<ID>`.
pub fn extract_album_id(href: &str, rules: &SiteRules) -> Option<String> {
    let re = Regex::new(&rules.regexes.album_id_from_href).ok()?;
    let cap = re.captures(href)?;
    let raw = cap.get(1)?.as_str().trim();
    if raw.is_empty() {
        return None;
    }
    urlencoding::decode(raw)
        .map(|cow| cow.into_owned())
        .ok()
        .or_else(|| Some(raw.to_string()))
}

/// Parse any catalog/listing route (`/`, `/hires/`, `/class/`, `/chanpai/`, `/free-audition/`, `/latest/`, `/search/`).
pub fn parse_catalog_page(
    section: CatalogSection,
    html: &str,
    page_url: &str,
    rules: &SiteRules,
    from_cache: bool,
) -> AppResult<CatalogPage> {
    let doc = Html::parse_document(html);

    let filter_groups = parse_filter_groups(&doc, page_url, rules);
    let artist_summary = if matches!(section, CatalogSection::Search) {
        parse_artist_summary(&doc, page_url, rules)
    } else {
        None
    };

    let labels = if matches!(section, CatalogSection::Chanpai) {
        parse_label_cards(&doc, page_url, rules)
    } else {
        Vec::new()
    };

    let latest_groups = if matches!(section, CatalogSection::Latest) {
        parse_latest_groups(&doc, page_url, rules)
    } else {
        Vec::new()
    };

    let items = if matches!(section, CatalogSection::Latest) {
        latest_groups
            .iter()
            .flat_map(|g| g.items.iter().cloned())
            .collect()
    } else if matches!(section, CatalogSection::FreeAudition) {
        parse_free_audition_cards(&doc, page_url, rules)
    } else {
        parse_album_cards(&doc, page_url, rules, false, None)
    };

    let next_cursor_url = parse_next_cursor_url(&doc, page_url, rules);

    Ok(CatalogPage {
        section,
        items,
        latest_groups,
        labels,
        filter_groups,
        artist_summary,
        next_cursor_url,
        fetched_at: Utc::now().timestamp(),
        from_cache,
    })
}

/// Parse server-signed next page cursor URL verbatim from `p.more > a` or `div.nextbutton.more > a`.
pub fn parse_next_cursor_url(doc: &Html, page_url: &str, rules: &SiteRules) -> Option<String> {
    let find_with = |selector_str: &str| -> Option<String> {
        let sel = Selector::parse(selector_str).ok()?;
        for anchor in doc.select(&sel) {
            let Some(href) = anchor.value().attr("href") else {
                continue;
            };
            let trimmed = href.trim();
            if trimmed.is_empty()
                || trimmed == "#"
                || trimmed.to_ascii_lowercase().starts_with("javascript:")
            {
                continue;
            }
            let resolved = rules.absolute_url(trimmed, Some(page_url));
            if !resolved.is_empty() {
                return Some(resolved);
            }
        }
        None
    };

    find_with(&rules.catalog.next_cursor_selector)
        .or_else(|| find_with(FALLBACK_NEXT_CURSOR_SELECTOR))
}

fn infer_filter_group_title(anchors: &[ElementRef<'_>], fallback_index: usize) -> String {
    let labels: Vec<String> = anchors
        .iter()
        .map(|a| normalize_whitespace(&collect_text(*a)))
        .filter(|s| !s.is_empty())
        .collect();

    if labels.iter().any(|l| {
        l.contains("古典乐")
            || l.contains("爵士乐")
            || l.contains("流行乐")
            || l.contains("其它流派")
    }) {
        return "流派".to_string();
    }
    if labels.iter().any(|l| {
        l.contains("内地")
            || l.contains("港台")
            || l.contains("欧美")
            || l.contains("日韩")
            || l.contains("其它地区")
    }) {
        return "地区".to_string();
    }
    if labels.iter().any(|l| {
        let upper = l.to_ascii_uppercase();
        upper.contains("FLAC") || upper.contains("WAV") || upper.contains("DSD")
    }) {
        return "规格".to_string();
    }

    format!("筛选 {fallback_index}")
}

/// Parse `.classnav .sxcon` filter groups while preserving exact literal query param names
/// (`keyworks` on `/hires/` and `/class/` region, literal typo `keyvorks` on `/class/` format)
/// and splitting 3-row `<dl>` layouts into `流派` / `地区` / `规格`.
pub fn parse_filter_groups(doc: &Html, page_url: &str, rules: &SiteRules) -> Vec<FilterGroup> {
    let Ok(group_sel) = Selector::parse(&rules.catalog.filter_group_selector) else {
        return Vec::new();
    };
    let title_sel = Selector::parse(&rules.catalog.filter_group_title_selector).ok();
    let option_sel = Selector::parse(&rules.catalog.filter_option_selector).ok();
    let search_by_sel = Selector::parse(".search-by").ok();
    let dl_sel = Selector::parse(".search-by > dl, dl").ok();
    let anchor_sel = Selector::parse("a").ok();

    let active_params: Vec<(String, String)> = Url::parse(page_url)
        .map(|u| {
            u.query_pairs()
                .map(|(k, v)| (k.into_owned(), v.into_owned()))
                .collect()
        })
        .unwrap_or_default();

    let mut groups = Vec::new();

    for sxcon in doc.select(&group_sel) {
        // Support: (1) one `.sxcon` per group, (2) one `.sxcon` wrapping multiple `.search-by` rows,
        // or (3) one `.search-by` wrapping multiple `<dl>` rows (live `/hires/` and `/class/`).
        let sub_blocks: Vec<ElementRef<'_>> = search_by_sel
            .as_ref()
            .map(|sb| sxcon.select(sb).collect::<Vec<_>>())
            .unwrap_or_default();

        if sub_blocks.len() > 1 {
            for (idx, block) in sub_blocks.into_iter().enumerate() {
                let anchors: Vec<ElementRef<'_>> = anchor_sel
                    .as_ref()
                    .map(|a| block.select(a).collect())
                    .unwrap_or_default();

                let raw_title = title_sel
                    .as_ref()
                    .and_then(|ts| block.select(ts).next())
                    .map(|el| clean_filter_title(&collect_text(el)))
                    .filter(|t| !t.is_empty())
                    .unwrap_or_else(|| infer_filter_group_title(&anchors, idx + 1));

                if let Some(group) =
                    build_filter_group(raw_title, &anchors, page_url, &active_params, rules)
                {
                    groups.push(group);
                }
            }
        } else {
            let dl_blocks: Vec<ElementRef<'_>> = dl_sel
                .as_ref()
                .map(|ds| sxcon.select(ds).collect::<Vec<_>>())
                .unwrap_or_default();

            if dl_blocks.len() > 1 {
                for dl in dl_blocks {
                    let anchors: Vec<ElementRef<'_>> = anchor_sel
                        .as_ref()
                        .map(|a| dl.select(a).collect())
                        .unwrap_or_default();

                    let raw_title = title_sel
                        .as_ref()
                        .and_then(|ts| dl.select(ts).next())
                        .map(|el| clean_filter_title(&collect_text(el)))
                        .filter(|t| !t.is_empty())
                        .unwrap_or_else(|| infer_filter_group_title(&anchors, groups.len() + 1));

                    if let Some(group) =
                        build_filter_group(raw_title, &anchors, page_url, &active_params, rules)
                    {
                        groups.push(group);
                    }
                }
            } else {
                let anchors: Vec<ElementRef<'_>> = option_sel
                    .as_ref()
                    .map(|os| sxcon.select(os).collect())
                    .unwrap_or_default();

                let raw_title = title_sel
                    .as_ref()
                    .and_then(|ts| sxcon.select(ts).next())
                    .map(|el| clean_filter_title(&collect_text(el)))
                    .filter(|t| !t.is_empty())
                    .unwrap_or_else(|| infer_filter_group_title(&anchors, groups.len() + 1));

                if let Some(group) =
                    build_filter_group(raw_title, &anchors, page_url, &active_params, rules)
                {
                    groups.push(group);
                }
            }
        }
    }

    groups
}

fn build_filter_group(
    title: String,
    anchors: &[ElementRef<'_>],
    page_url: &str,
    active_params: &[(String, String)],
    rules: &SiteRules,
) -> Option<FilterGroup> {
    if anchors.is_empty() {
        return None;
    }

    let mut parsed_raw = Vec::new();
    let mut inferred_param_name: Option<String> = None;

    for anchor in anchors {
        let label = normalize_whitespace(&collect_text(*anchor));
        if label.is_empty() {
            continue;
        }
        let href = anchor.value().attr("href").unwrap_or("").trim();
        let resolved = rules.absolute_url(href, Some(page_url));

        let mut param_name = String::new();
        let mut param_value = String::new();

        if let Ok(u) = Url::parse(&resolved) {
            let pairs: Vec<(String, String)> = u
                .query_pairs()
                .map(|(k, v)| (k.into_owned(), v.into_owned()))
                .collect();

            // Prefer exact `keyworks` / `keyvorks` param if present, else first non-pagination param.
            let chosen = pairs
                .iter()
                .find(|(k, _)| {
                    k == &rules.query_params.hires_filter_param
                        || k == &rules.query_params.class_format_param
                        || k == &rules.query_params.class_region_param
                })
                .or_else(|| {
                    pairs
                        .iter()
                        .find(|(k, _)| !matches!(k.as_str(), "nextid" | "turn" | "sig"))
                });

            if let Some((k, v)) = chosen {
                param_name = k.clone();
                param_value = v.clone();
                if inferred_param_name.is_none() && !param_name.is_empty() {
                    inferred_param_name = Some(param_name.clone());
                }
            }
        }

        let has_active_class = element_has_any_class(*anchor, &rules.catalog.filter_active_classes);
        parsed_raw.push((label, param_name, param_value, has_active_class));
    }

    if parsed_raw.is_empty() {
        return None;
    }

    let fallback_param =
        inferred_param_name.unwrap_or_else(|| rules.query_params.hires_filter_param.clone());

    let mut options: Vec<FilterOption> = parsed_raw
        .into_iter()
        .map(|(label, p_name, p_val, has_active_class)| {
            let final_name = if p_name.is_empty() {
                fallback_param.clone()
            } else {
                p_name
            };
            let matched_in_url = !p_val.is_empty()
                && active_params
                    .iter()
                    .any(|(k, v)| k == &final_name && v == &p_val);

            FilterOption {
                label,
                param_name: final_name,
                param_value: p_val,
                active: has_active_class || matched_in_url,
            }
        })
        .collect();

    // If URL explicitly selects an option in this group, ensure "全部" reset link isn't falsely active.
    let any_value_matched = options
        .iter()
        .any(|o| !o.param_value.is_empty() && o.active);
    if any_value_matched {
        for opt in &mut options {
            if opt.param_value.is_empty() {
                opt.active = false;
            }
        }
    }

    Some(FilterGroup { title, options })
}

fn parse_artist_summary(doc: &Html, page_url: &str, rules: &SiteRules) -> Option<ArtistSummary> {
    let container_sel = Selector::parse(&rules.catalog.artist_summary_container_selector).ok()?;
    let container = doc.select(&container_sel).next()?;

    let name_sel = Selector::parse(&rules.catalog.artist_summary_name_selector).ok();
    let avatar_sel = Selector::parse(&rules.catalog.artist_summary_avatar_selector).ok();
    let count_sel = Selector::parse(&rules.catalog.artist_summary_count_selector).ok();
    let bio_sel = Selector::parse(&rules.catalog.artist_summary_bio_selector).ok();

    let name = name_sel
        .as_ref()
        .and_then(|s| container.select(s).next())
        .map(|el| clean_artist_name(&collect_text(el)))
        .filter(|s| !s.is_empty())?;

    let avatar_url = avatar_sel
        .as_ref()
        .and_then(|s| container.select(s).next())
        .and_then(extract_img_src)
        .map(|src| rules.absolute_url(&src, Some(page_url)))
        .filter(|s| !s.is_empty());

    let album_count = count_sel
        .as_ref()
        .and_then(|s| container.select(s).next())
        .and_then(|el| parse_first_u32(&collect_text(el)));

    let bio = bio_sel
        .as_ref()
        .and_then(|s| container.select(s).next())
        .map(|el| normalize_whitespace(&collect_text(el)))
        .filter(|s| !s.is_empty());

    Some(ArtistSummary {
        name,
        avatar_url,
        album_count,
        bio,
    })
}

fn parse_label_cards(doc: &Html, page_url: &str, rules: &SiteRules) -> Vec<LabelCard> {
    let Ok(card_sel) = Selector::parse(&rules.chanpai.card_selector) else {
        return Vec::new();
    };
    let link_sel = Selector::parse(&rules.chanpai.link_selector).ok();
    let name_sel = Selector::parse(&rules.chanpai.name_selector).ok();
    let cover_sel = Selector::parse(&rules.chanpai.cover_selector).ok();
    let desc_sel = Selector::parse(&rules.chanpai.desc_selector).ok();

    let mut labels = Vec::new();
    let mut seen_ids = HashSet::new();

    for card in doc.select(&card_sel) {
        let link_el = link_sel
            .as_ref()
            .and_then(|s| card.select(s).next())
            .or_else(|| {
                Selector::parse("a[href]")
                    .ok()
                    .and_then(|s| card.select(&s).next())
            });

        let Some(anchor) = link_el else {
            continue;
        };
        let href = anchor.value().attr("href").unwrap_or("").trim();
        if href.is_empty() {
            continue;
        }
        let url = rules.absolute_url(href, Some(page_url));
        let id = extract_album_id(&url, rules)
            .or_else(|| extract_album_id(href, rules))
            .unwrap_or_else(|| url.clone());

        if !seen_ids.insert(id.clone()) {
            continue;
        }

        let img_el = cover_sel.as_ref().and_then(|s| card.select(s).next());
        let cover_url = img_el
            .and_then(extract_img_src)
            .map(|src| rules.absolute_url(&src, Some(page_url)))
            .unwrap_or_default();

        let name = name_sel
            .as_ref()
            .and_then(|s| card.select(s).next())
            .map(|el| normalize_whitespace(&collect_text(el)))
            .filter(|s| !s.is_empty())
            .or_else(|| {
                img_el
                    .and_then(|img| img.value().attr("alt"))
                    .map(normalize_whitespace)
                    .filter(|s| !s.is_empty())
            })
            .or_else(|| {
                let text = normalize_whitespace(&collect_text(anchor));
                if text.is_empty() {
                    None
                } else {
                    Some(text)
                }
            })
            .unwrap_or_else(|| format!("厂牌 #{id}"));

        let description = desc_sel
            .as_ref()
            .and_then(|s| card.select(s).next())
            .map(|el| normalize_whitespace(&collect_text(el)))
            .unwrap_or_default();

        labels.push(LabelCard {
            id,
            name,
            cover_url,
            description,
            url,
        });
    }

    labels
}

fn parse_free_audition_cards(doc: &Html, page_url: &str, rules: &SiteRules) -> Vec<AlbumCard> {
    let mut cards = Vec::new();
    let mut seen_ids = HashSet::new();

    if let (Ok(group_sel), Ok(title_sel)) = (
        Selector::parse(&rules.free_audition.group_selector),
        Selector::parse(&rules.free_audition.group_title_selector),
    ) {
        for group in doc.select(&group_sel) {
            let group_heading = group
                .select(&title_sel)
                .next()
                .map(|el| normalize_whitespace(&collect_text(el)))
                .unwrap_or_default();

            let inferred_badge = rules
                .free_audition
                .known_groups
                .iter()
                .find(|known| {
                    group_heading
                        .to_ascii_uppercase()
                        .contains(&known.to_ascii_uppercase())
                })
                .map(|known| clean_badge_text(known))
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    let cleaned = clean_badge_text(&group_heading);
                    if cleaned.is_empty() {
                        None
                    } else {
                        Some(cleaned)
                    }
                });

            let group_cards =
                parse_cards_within(group, page_url, rules, true, inferred_badge.as_deref());
            for card in group_cards {
                if seen_ids.insert(card.id.clone()) {
                    cards.push(card);
                }
            }
        }
    }

    if cards.is_empty() {
        cards = parse_album_cards(doc, page_url, rules, true, None);
    }

    cards
}

fn parse_album_cards(
    doc: &Html,
    page_url: &str,
    rules: &SiteRules,
    force_free: bool,
    fallback_format: Option<&str>,
) -> Vec<AlbumCard> {
    let mut cards = Vec::new();
    let mut seen_ids = HashSet::new();

    for container_css in &rules.catalog.card_container_selectors {
        if let Ok(container_sel) = Selector::parse(container_css) {
            for container in doc.select(&container_sel) {
                for card in
                    parse_cards_within(container, page_url, rules, force_free, fallback_format)
                {
                    if seen_ids.insert(card.id.clone()) {
                        cards.push(card);
                    }
                }
            }
        }
    }

    // Fallback: parse document-wide if cards aren't nested inside a standard wrapper div.
    if cards.is_empty() {
        if let Ok(item_sel) = Selector::parse(&rules.catalog.card_item_selector) {
            for anchor in doc.select(&item_sel) {
                if let Some(card) =
                    parse_single_album_card(anchor, page_url, rules, force_free, fallback_format)
                {
                    if seen_ids.insert(card.id.clone()) {
                        cards.push(card);
                    }
                }
            }
        }
    }

    cards
}

fn parse_cards_within(
    container: ElementRef<'_>,
    page_url: &str,
    rules: &SiteRules,
    force_free: bool,
    fallback_format: Option<&str>,
) -> Vec<AlbumCard> {
    let Ok(item_sel) = Selector::parse(&rules.catalog.card_item_selector) else {
        return Vec::new();
    };
    let mut cards = Vec::new();
    for anchor in container.select(&item_sel) {
        if let Some(card) =
            parse_single_album_card(anchor, page_url, rules, force_free, fallback_format)
        {
            cards.push(card);
        }
    }
    cards
}

fn parse_single_album_card(
    anchor: ElementRef<'_>,
    page_url: &str,
    rules: &SiteRules,
    force_free: bool,
    fallback_format: Option<&str>,
) -> Option<AlbumCard> {
    let href = anchor.value().attr("href")?.trim();
    if href.is_empty() {
        return None;
    }
    let detail_url = rules.absolute_url(href, Some(page_url));
    let id = extract_album_id(&detail_url, rules).or_else(|| extract_album_id(href, rules))?;

    let cover_sel = Selector::parse(&rules.catalog.card_cover_selector).ok();
    let title_sel = Selector::parse(&rules.catalog.card_title_selector).ok();
    let artist_sel = Selector::parse(&rules.catalog.card_artist_selector).ok();
    let format_sel = Selector::parse(&rules.catalog.card_format_selector).ok();
    let hires_sel = Selector::parse(&rules.catalog.card_hires_badge_selector).ok();

    let cover_url = cover_sel
        .as_ref()
        .and_then(|s| anchor.select(s).next())
        .and_then(extract_img_src)
        .map(|src| rules.absolute_url(&src, Some(page_url)))
        .unwrap_or_default();

    let (title, title_vip, title_free) = title_sel
        .as_ref()
        .and_then(|s| anchor.select(s).next())
        .map(|el| extract_title_and_badges(el, rules))
        .unwrap_or_else(|| (String::new(), false, false));

    let card_vip = has_vip_badge(anchor, rules);
    let card_free = has_free_badge(anchor, rules);

    let artist = artist_sel
        .as_ref()
        .and_then(|s| anchor.select(s).next())
        .map(|el| clean_artist_name(&collect_text(el)))
        .unwrap_or_default();

    let mut format_badge = format_sel
        .as_ref()
        .map(|s| join_clean_badges(anchor.select(s).map(collect_text)))
        .unwrap_or_default();

    if format_badge.is_empty() {
        if let Some(fb) = fallback_format {
            format_badge = clean_badge_text(fb);
        }
    }

    let is_hires = hires_sel
        .as_ref()
        .map(|s| anchor.select(s).next().is_some())
        .unwrap_or(false);

    Some(AlbumCard {
        id,
        title,
        artist,
        cover_url,
        format_badge,
        is_hires,
        is_vip_exclusive: title_vip || card_vip,
        is_free: force_free || title_free || card_free,
        update_date: None,
        detail_url,
        owned_in_local: false,
        upgrade_available: false,
        local_format_badge: None,
    })
}

fn parse_latest_groups(doc: &Html, page_url: &str, rules: &SiteRules) -> Vec<LatestDayGroup> {
    let Ok(day_sel) = Selector::parse(&rules.latest.day_item_selector) else {
        return Vec::new();
    };
    let header_sel = Selector::parse(&rules.latest.day_header_selector).ok();
    let date_sel = Selector::parse(&rules.latest.day_date_selector).ok();
    let update_sel = Selector::parse(&rules.latest.day_update_selector).ok();
    let row_sel = Selector::parse(&rules.latest.row_item_selector).ok();
    let img_link_sel = Selector::parse(&rules.latest.row_img_link_selector).ok();
    let img_sel = Selector::parse(&rules.latest.row_img_selector).ok();
    let title_link_sel = Selector::parse(&rules.latest.row_title_link_selector).ok();
    let desc_sel = Selector::parse(&rules.latest.row_desc_selector).ok();
    let fmt_re = Regex::new(&rules.regexes.format_badge_in_desc).ok();

    let mut groups = Vec::new();

    for day in doc.select(&day_sel) {
        let header = header_sel.as_ref().and_then(|s| day.select(s).next());
        let date = header
            .and_then(|h| date_sel.as_ref().and_then(|s| h.select(s).next()))
            .or_else(|| date_sel.as_ref().and_then(|s| day.select(s).next()))
            .map(|el| normalize_whitespace(&collect_text(el)))
            .unwrap_or_default();
        let summary = header
            .and_then(|h| update_sel.as_ref().and_then(|s| h.select(s).next()))
            .or_else(|| update_sel.as_ref().and_then(|s| day.select(s).next()))
            .map(|el| normalize_whitespace(&collect_text(el)))
            .unwrap_or_default();

        let mut items = Vec::new();
        if let Some(ref rs) = row_sel {
            for row in day.select(rs) {
                let title_anchor = title_link_sel.as_ref().and_then(|s| row.select(s).next());
                let img_anchor = img_link_sel.as_ref().and_then(|s| row.select(s).next());

                let href = title_anchor
                    .and_then(|a| a.value().attr("href"))
                    .or_else(|| img_anchor.and_then(|a| a.value().attr("href")))
                    .map(str::trim)
                    .unwrap_or("");
                if href.is_empty() {
                    continue;
                }
                let detail_url = rules.absolute_url(href, Some(page_url));
                let Some(id) = extract_album_id(&detail_url, rules)
                    .or_else(|| extract_album_id(href, rules))
                else {
                    continue;
                };

                let cover_url = img_sel
                    .as_ref()
                    .and_then(|s| row.select(s).next())
                    .and_then(extract_img_src)
                    .map(|src| rules.absolute_url(&src, Some(page_url)))
                    .unwrap_or_default();

                let (title, is_vip, is_free) = title_anchor
                    .map(|a| extract_title_and_badges(a, rules))
                    .unwrap_or_else(|| (String::new(), false, false));

                let desc_text = desc_sel
                    .as_ref()
                    .and_then(|s| row.select(s).next())
                    .map(|el| clean_artist_name(&collect_text(el)))
                    .unwrap_or_default();

                let format_badge = fmt_re
                    .as_ref()
                    .and_then(|re| re.find(&desc_text))
                    .map(|m| clean_badge_text(m.as_str()))
                    .unwrap_or_default();

                let is_hires = desc_text.to_ascii_lowercase().contains("hi-res")
                    || format_badge.to_ascii_uppercase().starts_with("DSD")
                    || format_badge.contains("24bit")
                    || Selector::parse(&rules.catalog.card_hires_badge_selector)
                        .ok()
                        .map(|s| row.select(&s).next().is_some())
                        .unwrap_or(false);

                items.push(AlbumCard {
                    id,
                    title,
                    artist: desc_text,
                    cover_url,
                    format_badge,
                    is_hires,
                    is_vip_exclusive: is_vip || has_vip_badge(row, rules),
                    is_free: is_free || has_free_badge(row, rules),
                    update_date: if date.is_empty() {
                        None
                    } else {
                        Some(date.clone())
                    },
                    detail_url,
                    owned_in_local: false,
                    upgrade_available: false,
                    local_format_badge: None,
                });
            }
        }

        if !date.is_empty() || !items.is_empty() {
            groups.push(LatestDayGroup {
                date,
                summary,
                items,
            });
        }
    }

    groups
}

/// Annotate every `AlbumCard` in `page` (`page.items` and `page.latest_groups[*].items`)
/// against the user's local library, setting `card.owned_in_local`, `card.upgrade_available`,
/// and `card.local_format_badge` when the online mastering spec exceeds the best local
/// bit depth / sample rate (e.g. local 16-bit/44.1 kHz vs online 24-bit/96 kHz or DSD).
pub fn annotate_local_status(page: &mut CatalogPage, local_albums: &[LocalAlbum]) {
    if local_albums.is_empty() {
        for card in &mut page.items {
            card.owned_in_local = false;
            card.upgrade_available = false;
            card.local_format_badge = None;
        }
        for group in &mut page.latest_groups {
            for card in &mut group.items {
                card.owned_in_local = false;
                card.upgrade_available = false;
                card.local_format_badge = None;
            }
        }
        return;
    }

    let index = LocalLibraryMatchIndex::build(local_albums);
    for card in &mut page.items {
        index.annotate_card(card);
    }
    for group in &mut page.latest_groups {
        for card in &mut group.items {
            index.annotate_card(card);
        }
    }
}

/// Annotate an `AlbumDetail` against the user's local library, setting `owned_in_local`,
/// `upgrade_available`, and `local_format_badge` for detail-sheet comparison banners.
pub fn annotate_album_detail_local_status(detail: &mut AlbumDetail, local_albums: &[LocalAlbum]) {
    if local_albums.is_empty() {
        detail.owned_in_local = false;
        detail.upgrade_available = false;
        detail.local_format_badge = None;
        return;
    }

    let index = LocalLibraryMatchIndex::build(local_albums);
    let mut spec_parts: Vec<String> = Vec::new();
    if !detail.format_spec.trim().is_empty() {
        spec_parts.push(detail.format_spec.trim().to_string());
    }
    for (k, v) in &detail.specs {
        let kl = k.trim().to_ascii_lowercase();
        if !v.trim().is_empty()
            && (kl.contains("格式")
                || kl.contains("音源")
                || kl.contains("音频")
                || kl.contains("采样")
                || kl.contains("比特")
                || kl.contains("码率")
                || kl.contains("规格")
                || kl.contains("format")
                || kl.contains("sample")
                || kl.contains("bit"))
        {
            spec_parts.push(v.trim().to_string());
        }
    }
    let combined_spec = if spec_parts.is_empty() {
        detail.title.clone()
    } else {
        format!("{} · {}", spec_parts.join(" · "), detail.title)
    };

    let online_is_hires = {
        let upper = combined_spec.to_ascii_uppercase();
        upper.contains("DSD")
            || upper.contains("DSF")
            || upper.contains("DFF")
            || upper.contains("SACD")
            || upper.contains("24BIT")
            || upper.contains("32BIT")
            || upper.contains("HI-RES")
            || upper.contains("HIRES")
            || upper.contains("88.2KHZ")
            || upper.contains("96KHZ")
            || upper.contains("176.4KHZ")
            || upper.contains("192KHZ")
            || upper.contains("352.8KHZ")
            || upper.contains("384KHZ")
            || matches!(
                parse_online_audio_tier(&combined_spec, false),
                AudioTier::Dsd { .. }
                    | AudioTier::Pcm {
                        bit_depth: 24..=64,
                        ..
                    }
                    | AudioTier::Pcm {
                        sample_rate: 48_001..=u32::MAX,
                        ..
                    }
            )
    };
    let (owned, upgrade, local_badge) = index.match_and_compare(
        &detail.artist,
        &detail.title,
        &combined_spec,
        online_is_hires,
    );
    detail.owned_in_local = owned;
    detail.upgrade_available = upgrade;
    detail.local_format_badge = local_badge;
}

/// Normalize `(artist, title)` into clean `(normalized_artist, normalized_album_title)` using the
/// unified ownership matcher pipeline (strips `[FLAC 24-48]`, `(SACD)`, `【...】`, leading `Artist - `,
/// book-title marks `《...》`, and format/edition tokens).
pub fn normalize_album_match_pair(artist: &str, title: &str) -> (String, String) {
    normalize_match_pair(artist, title)
}

/// Compare an online album's `format_badge` + `is_hires` flag against a single `LocalAlbum`
/// and return `true` when the online release strictly exceeds the local audio specification.
pub fn compare_album_upgrade(
    online_badge: &str,
    online_is_hires: bool,
    local: &LocalAlbum,
) -> bool {
    let online = parse_online_audio_tier(online_badge, online_is_hires);
    let local_tier = parse_local_audio_tier(local);
    online_tier_exceeds_local(online, online_is_hires, local_tier)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AudioTier {
    Unknown,
    Lossy,
    Pcm { bit_depth: u16, sample_rate: u32 },
    Dsd { multiplier: u32 },
}

struct IndexedLocalAlbum {
    title_key: String,
    artist_key: String,
    artist_tokens: HashSet<String>,
    artist_has_cjk: bool,
    tier: AudioTier,
    display_badge: String,
}

struct LocalLibraryMatchIndex {
    entries: Vec<IndexedLocalAlbum>,
    by_exact_title: HashMap<String, Vec<usize>>,
}

impl LocalLibraryMatchIndex {
    fn build(local_albums: &[LocalAlbum]) -> Self {
        let mut entries = Vec::with_capacity(local_albums.len());
        let mut by_exact_title: HashMap<String, Vec<usize>> = HashMap::new();

        let push_indexed = |entries: &mut Vec<IndexedLocalAlbum>,
                            by_exact_title: &mut HashMap<String, Vec<usize>>,
                            clean_artist: &str,
                            clean_title: &str,
                            tier: AudioTier,
                            display_badge: &str| {
            let title_key = compact_alnum_lower(clean_title);
            if title_key.is_empty() {
                return;
            }
            let artist_key = compact_alnum_lower(clean_artist);
            let artist_tokens = tokenize_match_words(clean_artist);
            let artist_has_cjk = has_cjk_or_kana_or_hangul(clean_artist);

            let idx = entries.len();
            by_exact_title
                .entry(title_key.clone())
                .or_default()
                .push(idx);
            entries.push(IndexedLocalAlbum {
                title_key,
                artist_key,
                artist_tokens,
                artist_has_cjk,
                tier,
                display_badge: display_badge.to_string(),
            });
        };

        for album in local_albums {
            let (clean_artist, clean_title) = normalize_match_pair(&album.artist, &album.title);
            let tier = parse_local_audio_tier(album);
            let display_badge = format_local_display_badge(album, tier);

            push_indexed(
                &mut entries,
                &mut by_exact_title,
                &clean_artist,
                &clean_title,
                tier,
                &display_badge,
            );

            // When a local folder was indexed with empty/generic artist (`Unknown Artist`) and
            // embedded `"Artist - Album"` or `"Artist《Album》"` in its title, index that split too.
            if clean_artist.is_empty() {
                if let Some((emb_artist, emb_title)) =
                    extract_embedded_artist_and_title(&clean_title)
                {
                    if !is_generic_artist(&emb_artist) {
                        push_indexed(
                            &mut entries,
                            &mut by_exact_title,
                            &emb_artist,
                            &emb_title,
                            tier,
                            &display_badge,
                        );
                    }
                }
            }
        }

        Self {
            entries,
            by_exact_title,
        }
    }

    fn annotate_card(&self, card: &mut AlbumCard) {
        let (owned, upgrade, local_badge) = self.match_and_compare(
            &card.artist,
            &card.title,
            &card.format_badge,
            card.is_hires,
        );
        card.owned_in_local = owned;
        card.upgrade_available = upgrade;
        card.local_format_badge = local_badge;
    }

    fn match_and_compare(
        &self,
        online_artist: &str,
        online_title: &str,
        online_format_badge: &str,
        online_is_hires: bool,
    ) -> (bool, bool, Option<String>) {
        let (clean_artist, clean_title) = normalize_match_pair(online_artist, online_title);
        let card_title_key = compact_alnum_lower(&clean_title);
        if card_title_key.is_empty() {
            return (false, false, None);
        }
        let card_artist_key = compact_alnum_lower(&clean_artist);
        let card_artist_tokens = tokenize_match_words(&clean_artist);
        let card_artist_has_cjk = has_cjk_or_kana_or_hangul(&clean_artist);

        let mut candidate_queries: Vec<(String, HashSet<String>, bool, String)> = Vec::new();
        candidate_queries.push((
            card_artist_key.clone(),
            card_artist_tokens.clone(),
            card_artist_has_cjk,
            card_title_key.clone(),
        ));

        // Check trailing segment when online title embeds "Artist - Alias - Album".
        if let Some(tail_key) = extract_trailing_title_segment(&clean_title)
            .map(|s| compact_alnum_lower(&s))
            .filter(|k| !k.is_empty() && *k != card_title_key)
        {
            if !card_artist_key.is_empty() || tail_key.chars().count() >= 3 {
                candidate_queries.push((
                    card_artist_key.clone(),
                    card_artist_tokens.clone(),
                    card_artist_has_cjk,
                    tail_key,
                ));
            }
        }

        // Check inner `《Album》` book-title segment when present (e.g. "1993《吻别》").
        if !card_artist_key.is_empty() {
            if let Some(inner_key) = BOOK_TITLE_INNER_RE
                .captures(&clean_title)
                .and_then(|c| c.get(1))
                .map(|m| compact_alnum_lower(&strip_match_noise(m.as_str())))
                .filter(|k| !k.is_empty() && *k != card_title_key)
            {
                candidate_queries.push((
                    card_artist_key.clone(),
                    card_artist_tokens.clone(),
                    card_artist_has_cjk,
                    inner_key,
                ));
            }
        }

        // Handle `/latest/` or unlinked detail titles formatted as `"Artist - Album"` or `"Artist《Album》"`
        // where `online_artist` is empty or carries genre/format summary text instead of artist name.
        if let Some((emb_artist, emb_title)) = extract_embedded_artist_and_title(&clean_title) {
            let emb_artist_clean = strip_match_noise(&emb_artist);
            let emb_title_clean = strip_match_noise(&emb_title);
            let emb_a_key = compact_alnum_lower(&emb_artist_clean);
            let emb_t_key = compact_alnum_lower(&emb_title_clean);
            if !emb_a_key.is_empty() && !emb_t_key.is_empty() {
                let emb_a_tokens = tokenize_match_words(&emb_artist_clean);
                let allow_embedded = card_artist_key.is_empty()
                    || artists_strictly_compatible(
                        &card_artist_key,
                        &card_artist_tokens,
                        &emb_a_key,
                        &emb_a_tokens,
                    )
                    || looks_like_catalog_desc_summary(online_artist);
                if allow_embedded {
                    let emb_has_cjk = has_cjk_or_kana_or_hangul(&emb_artist_clean);
                    candidate_queries.push((emb_a_key, emb_a_tokens, emb_has_cjk, emb_t_key));
                }
            }
        }

        let mut matched_indices: Vec<usize> = Vec::new();

        // 1) Fast exact normalized title lookup across all candidate (artist, title) queries
        for (q_a_key, q_a_tokens, q_a_cjk, q_t_key) in &candidate_queries {
            if let Some(bucket) = self.by_exact_title.get(q_t_key) {
                let t_len = q_t_key.chars().count();
                for &idx in bucket {
                    let entry = &self.entries[idx];
                    if artists_compatible_for_exact_title(
                        q_a_key,
                        q_a_tokens,
                        *q_a_cjk,
                        &entry.artist_key,
                        &entry.artist_tokens,
                        entry.artist_has_cjk,
                        t_len,
                    ) && !matched_indices.contains(&idx)
                    {
                        matched_indices.push(idx);
                    }
                }
            }
        }

        // 2) Soft containment fallback (e.g. online title carries extra edition note) when artists match
        if matched_indices.is_empty() && !card_artist_key.is_empty() {
            let card_title_len = card_title_key.chars().count();
            let card_title_cjk = has_cjk_or_kana_or_hangul(&clean_title);
            for (idx, entry) in self.entries.iter().enumerate() {
                if entry.artist_key.is_empty() {
                    continue;
                }
                if !artists_strictly_compatible(
                    &card_artist_key,
                    &card_artist_tokens,
                    &entry.artist_key,
                    &entry.artist_tokens,
                ) {
                    continue;
                }
                let local_len = entry.title_key.chars().count();
                let min_len = card_title_len.min(local_len);
                let max_len = card_title_len.max(local_len);
                let len_ok = (min_len >= 4 && min_len * 10 >= max_len * 6)
                    || (card_title_cjk && min_len >= 2 && min_len * 10 >= max_len * 5);
                if len_ok
                    && (card_title_key.contains(&entry.title_key)
                        || entry.title_key.contains(&card_title_key))
                {
                    matched_indices.push(idx);
                }
            }
        }

        if matched_indices.is_empty() {
            return (false, false, None);
        }

        let online_tier = parse_online_audio_tier(online_format_badge, online_is_hires);
        let online_spec_from_title = if matches!(online_tier, AudioTier::Unknown) {
            parse_online_audio_tier(online_title, online_is_hires)
        } else {
            online_tier
        };

        // Pick the highest quality local copy if the user owns multiple editions of the same album.
        let best_entry = matched_indices
            .into_iter()
            .map(|idx| &self.entries[idx])
            .max_by_key(|e| audio_tier_rank(&e.tier));

        let (best_local_tier, best_badge) = match best_entry {
            Some(entry) => (
                entry.tier,
                if entry.display_badge.is_empty() {
                    None
                } else {
                    Some(entry.display_badge.clone())
                },
            ),
            None => (AudioTier::Unknown, None),
        };

        let upgrade =
            online_tier_exceeds_local(online_spec_from_title, online_is_hires, best_local_tier);
        (true, upgrade, best_badge)
    }
}

fn format_local_display_badge(album: &LocalAlbum, tier: AudioTier) -> String {
    let cleaned = clean_badge_text(&album.format_badge);
    if !cleaned.is_empty() {
        return cleaned;
    }
    match tier {
        AudioTier::Dsd { multiplier } => format!("DSD{multiplier}"),
        AudioTier::Pcm {
            bit_depth,
            sample_rate,
        } => {
            if sample_rate % 1000 == 0 {
                format!("{bit_depth}bit/{}kHz", sample_rate / 1000)
            } else {
                format!("{bit_depth}bit/{:.1}kHz", (sample_rate as f64) / 1000.0)
            }
        }
        AudioTier::Lossy => "MP3".to_string(),
        AudioTier::Unknown => String::new(),
    }
}

fn audio_tier_rank(tier: &AudioTier) -> (u8, u32, u32) {
    match *tier {
        AudioTier::Unknown => (0, 0, 0),
        AudioTier::Lossy => (1, 0, 0),
        AudioTier::Pcm {
            bit_depth,
            sample_rate,
        } => (2, bit_depth as u32, sample_rate),
        AudioTier::Dsd { multiplier } => (3, multiplier, 0),
    }
}

fn online_tier_exceeds_local(
    online: AudioTier,
    online_is_hires: bool,
    local: AudioTier,
) -> bool {
    match local {
        AudioTier::Unknown => false,
        AudioTier::Lossy => matches!(
            online,
            AudioTier::Pcm { .. } | AudioTier::Dsd { .. }
        ) || online_is_hires,
        AudioTier::Pcm {
            bit_depth: l_bit,
            sample_rate: l_sr,
        } => match online {
            AudioTier::Dsd { .. } => true,
            AudioTier::Pcm {
                bit_depth: o_bit,
                sample_rate: o_sr,
            } => {
                (o_bit > l_bit && o_sr >= l_sr)
                    || (o_sr > l_sr && o_bit >= l_bit)
                    || (l_bit <= 16 && o_bit >= 24 && o_sr >= 44_100)
            }
            AudioTier::Unknown => online_is_hires && l_bit <= 16 && l_sr <= 48_000,
            AudioTier::Lossy => false,
        },
        AudioTier::Dsd { multiplier: l_mult } => match online {
            AudioTier::Dsd { multiplier: o_mult } => o_mult > l_mult,
            _ => false,
        },
    }
}

fn parse_local_audio_tier(local: &LocalAlbum) -> AudioTier {
    let badge_upper = local.format_badge.to_ascii_uppercase();

    // Check DSD first (1-bit or >= 2.8 MHz or DSD badge)
    if local.bit_depth == 1
        || local.sample_rate >= 2_000_000
        || badge_upper.contains("DSD")
        || badge_upper.contains("DSF")
        || badge_upper.contains("DFF")
        || badge_upper.contains("SACD")
    {
        let mult = infer_dsd_multiplier(local.sample_rate, &local.format_badge);
        return AudioTier::Dsd { multiplier: mult };
    }

    if is_lossy_badge(&badge_upper) {
        return AudioTier::Lossy;
    }

    if local.sample_rate > 0 || local.bit_depth > 0 {
        return AudioTier::Pcm {
            bit_depth: if local.bit_depth > 0 {
                local.bit_depth
            } else {
                16
            },
            sample_rate: if local.sample_rate > 0 {
                local.sample_rate
            } else {
                44_100
            },
        };
    }

    parse_online_audio_tier(&local.format_badge, false)
}

fn parse_online_audio_tier(badge: &str, is_hires: bool) -> AudioTier {
    let trimmed = badge.trim();
    if trimmed.is_empty() {
        return AudioTier::Unknown;
    }
    let upper = trimmed.to_ascii_uppercase();

    // 1) Explicit DSD multiplier (pick highest if multiple like "DSD512|DSD1024")
    let mut best_dsd: Option<u32> = None;
    for cap in SPEC_DSD_MULT_RE.captures_iter(trimmed) {
        if let Some(mult) = cap.get(1).and_then(|m| m.as_str().parse::<u32>().ok()) {
            best_dsd = Some(best_dsd.map_or(mult, |prev| prev.max(mult)));
        }
    }
    if let Some(mult) = best_dsd {
        return AudioTier::Dsd { multiplier: mult };
    }

    // 2) MHz DSD rate (2.8MHz -> DSD64, 5.6MHz -> DSD128, 11.2MHz -> DSD256, 22.5MHz -> DSD512)
    if let Some(cap) = SPEC_DSD_MHZ_RE.captures(trimmed) {
        if let Some(mhz) = cap.get(1).and_then(|m| m.as_str().parse::<f64>().ok()) {
            let mult = if mhz >= 40.0 {
                1024
            } else if mhz >= 20.0 {
                512
            } else if mhz >= 10.0 {
                256
            } else if mhz >= 5.0 {
                128
            } else {
                64
            };
            return AudioTier::Dsd { multiplier: mult };
        }
    }

    if upper.contains("DSD") || upper.contains("SACD") || upper.contains("DSF") || upper.contains("DFF") {
        return AudioTier::Dsd { multiplier: 64 };
    }

    // 3) Explicit PCM bit depth and/or kHz sample rate
    let mut bit_depth = SPEC_BIT_DEPTH_RE
        .captures(trimmed)
        .and_then(|c| c.get(1))
        .and_then(|m| m.as_str().parse::<u16>().ok());

    let mut sample_rate = SPEC_KHZ_RE
        .captures(trimmed)
        .and_then(|c| c.get(1))
        .and_then(|m| m.as_str().parse::<f64>().ok())
        .map(|khz| (khz * 1000.0).round() as u32);

    if bit_depth.is_none() || sample_rate.is_none() {
        if let Some(cap) = SPEC_SLASH_PCM_RE.captures(trimmed) {
            if bit_depth.is_none() {
                bit_depth = cap.get(1).and_then(|m| m.as_str().parse::<u16>().ok());
            }
            if sample_rate.is_none() {
                sample_rate = cap
                    .get(2)
                    .and_then(|m| m.as_str().parse::<f64>().ok())
                    .map(|khz| (khz * 1000.0).round() as u32);
            }
        } else if let Some(cap) = SPEC_REV_SLASH_PCM_RE.captures(trimmed) {
            if sample_rate.is_none() {
                sample_rate = cap
                    .get(1)
                    .and_then(|m| m.as_str().parse::<f64>().ok())
                    .map(|khz| (khz * 1000.0).round() as u32);
            }
            if bit_depth.is_none() {
                bit_depth = cap.get(2).and_then(|m| m.as_str().parse::<u16>().ok());
            }
        }
    }

    if bit_depth.is_some() || sample_rate.is_some() {
        return AudioTier::Pcm {
            bit_depth: bit_depth.unwrap_or(if is_hires { 24 } else { 16 }),
            sample_rate: sample_rate.unwrap_or(if is_hires { 96_000 } else { 44_100 }),
        };
    }

    if is_lossy_badge(&upper) {
        return AudioTier::Lossy;
    }

    if upper.contains("FLAC")
        || upper.contains("WAV")
        || upper.contains("AIFF")
        || upper.contains("ALAC")
        || upper.contains("APE")
        || upper.contains("MQA")
    {
        if is_hires {
            return AudioTier::Unknown;
        }
        return AudioTier::Pcm {
            bit_depth: 16,
            sample_rate: 44_100,
        };
    }

    AudioTier::Unknown
}

fn infer_dsd_multiplier(sample_rate: u32, badge: &str) -> u32 {
    if let Some(cap) = SPEC_DSD_MULT_RE.captures(badge) {
        if let Some(m) = cap.get(1).and_then(|g| g.as_str().parse::<u32>().ok()) {
            return m;
        }
    }
    if sample_rate >= 40_000_000 {
        1024
    } else if sample_rate >= 20_000_000 {
        512
    } else if sample_rate >= 10_000_000 {
        256
    } else if sample_rate >= 5_000_000 {
        128
    } else {
        64
    }
}

fn is_lossy_badge(upper: &str) -> bool {
    upper.contains("MP3")
        || upper.contains("AAC")
        || upper.contains("OGG")
        || upper.contains("OPUS")
        || upper.contains("WMA")
}

fn normalize_match_pair(artist: &str, title: &str) -> (String, String) {
    let raw_artist = decode_html_entities(artist.trim());
    let raw_title = decode_html_entities(title.trim());

    let mut clean_artist = strip_match_noise(&raw_artist);
    if is_generic_artist(&clean_artist) {
        clean_artist.clear();
    }

    let mut clean_title = strip_match_noise(&raw_title);
    if !clean_artist.is_empty() {
        for _ in 0..2 {
            let next = strip_leading_artist_prefix_match(&clean_title, &clean_artist);
            if next == clean_title {
                break;
            }
            clean_title = strip_book_title_wrappers(&next);
        }
    }
    clean_title = strip_book_title_wrappers(&clean_title);

    if clean_title.is_empty() && !raw_title.trim().is_empty() {
        clean_title = strip_book_title_wrappers(
            &raw_title.split_whitespace().collect::<Vec<_>>().join(" "),
        );
    }

    (clean_artist, clean_title)
}

fn strip_book_title_wrappers(s: &str) -> String {
    let trimmed = s.trim();
    for (open, close) in [('《', '》'), ('「', '」'), ('『', '』')] {
        if let Some(inner) = trimmed
            .strip_prefix(open)
            .and_then(|r| r.strip_suffix(close))
        {
            let clean = inner.trim();
            if !clean.is_empty() && !clean.contains(open) && !clean.contains(close) {
                return clean.to_string();
            }
        }
    }
    trimmed.to_string()
}

fn looks_like_catalog_desc_summary(raw_artist: &str) -> bool {
    let lower = raw_artist.trim().to_ascii_lowercase();
    lower.contains("flac")
        || lower.contains("dsd")
        || lower.contains("wav")
        || lower.contains("sacd")
        || lower.contains("khz")
        || lower.contains("24bit")
        || lower.contains("16bit")
        || lower.contains("古典乐")
        || lower.contains("爵士乐")
        || lower.contains("流行")
}

fn extract_embedded_artist_and_title(clean_title: &str) -> Option<(String, String)> {
    let trimmed = clean_title.trim();
    if trimmed.is_empty() {
        return None;
    }

    if let Some(caps) = BOOK_TITLE_WITH_PREFIX_RE.captures(trimmed) {
        let head = caps.get(1).map(|m| m.as_str().trim()).unwrap_or("");
        let tail = caps.get(2).map(|m| m.as_str().trim()).unwrap_or("");
        if !head.is_empty() && !tail.is_empty() {
            return Some((head.to_string(), tail.to_string()));
        }
    }

    for sep in [" - ", " – ", " — ", ": ", "："] {
        if let Some((head, tail)) = trimmed.split_once(sep) {
            let h = head.trim();
            let t = strip_book_title_wrappers(tail.trim());
            if !h.is_empty() && !t.is_empty() && h.chars().count() <= 48 {
                return Some((h.to_string(), t));
            }
        }
    }

    for sep in ['-', '–', '—'] {
        if let Some((head, tail)) = trimmed.split_once(sep) {
            let h = head.trim();
            let t = strip_book_title_wrappers(tail.trim());
            if !h.is_empty()
                && !t.is_empty()
                && h.chars().count() <= 16
                && (has_cjk_or_kana_or_hangul(h) || has_cjk_or_kana_or_hangul(&t))
            {
                return Some((h.to_string(), t));
            }
        }
    }

    None
}

fn is_generic_artist(artist: &str) -> bool {
    let trimmed = artist.trim();
    trimmed.is_empty()
        || trimmed.eq_ignore_ascii_case("unknown artist")
        || trimmed.eq_ignore_ascii_case("various artists")
        || trimmed.eq_ignore_ascii_case("va")
        || trimmed == "未知艺人"
        || trimmed == "群星"
}

fn strip_match_noise(input: &str) -> String {
    if input.trim().is_empty() {
        return String::new();
    }
    let mut s = MATCH_SQUARE_BRACKET_RE.replace_all(input, " ").into_owned();
    s = MATCH_PAREN_NOISE_RE.replace_all(&s, " ").into_owned();
    for _ in 0..8 {
        let next = MATCH_FORMAT_TOKENS_RE.replace_all(&s, " ");
        if next == s {
            break;
        }
        s = next.into_owned();
    }
    s.replace("[]", " ")
        .replace("()", " ")
        .replace("【】", " ")
        .replace("（）", " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .trim_matches(|c: char| matches!(c, '-' | '–' | '—' | '/' | '|' | '·' | '_' | ' '))
        .trim()
        .to_string()
}

fn strip_leading_artist_prefix_match(title: &str, artist: &str) -> String {
    let title_chars: Vec<char> = title.chars().collect();
    let artist_chars: Vec<char> = artist.chars().collect();
    if title_chars.len() > artist_chars.len() && !artist_chars.is_empty() {
        let prefix: String = title_chars[..artist_chars.len()].iter().collect();
        if prefix.eq_ignore_ascii_case(artist) {
            let rest: String = title_chars[artist_chars.len()..].iter().collect();
            let trimmed_rest = rest.trim_start();
            for sep in ["-", "–", "—", ":", "：", "/", "|"] {
                if let Some(after_sep) = trimmed_rest.strip_prefix(sep) {
                    let candidate = strip_book_title_wrappers(after_sep.trim());
                    if !candidate.is_empty() {
                        return candidate;
                    }
                }
            }
            if trimmed_rest.starts_with('《')
                || trimmed_rest.starts_with('「')
                || trimmed_rest.starts_with('『')
            {
                let candidate = strip_book_title_wrappers(trimmed_rest);
                if !candidate.is_empty() {
                    return candidate;
                }
            }
        }
    }

    // Normalized/alias prefix check (e.g. `title = "周杰伦 - 范特西"` vs `artist = "周杰伦 (Jay Chou)"`)
    if let Some((head, tail)) = extract_embedded_artist_and_title(title) {
        let head_key = compact_alnum_lower(&head);
        let artist_key = compact_alnum_lower(artist);
        if !head_key.is_empty() && !artist_key.is_empty() {
            let head_tokens = tokenize_match_words(&head);
            let artist_tokens = tokenize_match_words(artist);
            if artists_strictly_compatible(&head_key, &head_tokens, &artist_key, &artist_tokens) {
                let candidate = strip_book_title_wrappers(tail.trim());
                if !candidate.is_empty() {
                    return candidate;
                }
            }
        }
    }

    title.to_string()
}

fn extract_trailing_title_segment(title: &str) -> Option<String> {
    let (_, tail) = title.rsplit_once(" - ")?;
    let trimmed = tail.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn compact_alnum_lower(input: &str) -> String {
    input
        .chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(|c| c.to_lowercase())
        .collect()
}

fn tokenize_match_words(input: &str) -> HashSet<String> {
    let mut tokens = HashSet::new();
    let mut cur = String::new();
    for ch in input.chars() {
        if is_cjk_or_kana_or_hangul_char(ch) {
            if cur.chars().count() >= 2 {
                tokens.insert(std::mem::take(&mut cur));
            } else {
                cur.clear();
            }
            tokens.insert(ch.to_string());
        } else if ch.is_alphanumeric() {
            for lc in ch.to_lowercase() {
                cur.push(lc);
            }
        } else if !cur.is_empty() {
            if cur.chars().count() >= 2 {
                tokens.insert(std::mem::take(&mut cur));
            } else {
                cur.clear();
            }
        }
    }
    if cur.chars().count() >= 2 {
        tokens.insert(cur);
    }
    tokens
}

fn is_cjk_or_kana_or_hangul_char(ch: char) -> bool {
    ('\u{4E00}'..='\u{9FFF}').contains(&ch)
        || ('\u{3400}'..='\u{4DBF}').contains(&ch)
        || ('\u{AC00}'..='\u{D7AF}').contains(&ch)
        || ('\u{3040}'..='\u{30FF}').contains(&ch)
}

fn has_cjk_or_kana_or_hangul(s: &str) -> bool {
    s.chars().any(is_cjk_or_kana_or_hangul_char)
}

fn artists_strictly_compatible(
    a_key: &str,
    a_tokens: &HashSet<String>,
    b_key: &str,
    b_tokens: &HashSet<String>,
) -> bool {
    if a_key.is_empty() || b_key.is_empty() {
        return false;
    }
    if a_key == b_key {
        return true;
    }
    if a_key.chars().count() >= 2 && b_key.contains(a_key) {
        return true;
    }
    if b_key.chars().count() >= 2 && a_key.contains(b_key) {
        return true;
    }
    a_tokens
        .intersection(b_tokens)
        .any(|tok| tok.chars().count() >= 2 || tok.chars().any(is_cjk_or_kana_or_hangul_char))
}

fn artists_compatible_for_exact_title(
    a_key: &str,
    a_tokens: &HashSet<String>,
    a_has_cjk: bool,
    b_key: &str,
    b_tokens: &HashSet<String>,
    b_has_cjk: bool,
    title_char_len: usize,
) -> bool {
    if a_key.is_empty() || b_key.is_empty() {
        return title_char_len >= 3;
    }
    if artists_strictly_compatible(a_key, a_tokens, b_key, b_tokens) {
        return true;
    }
    // Allow cross-script localized artist names (e.g. "WENDY" vs "웬디") when exact title is specific
    if title_char_len >= 6 && (a_has_cjk != b_has_cjk) {
        return true;
    }
    false
}

/// Resolve a raw relative (`/audition/01.mp3`, `//hr.cnhifi.net/...`, `uploads/...`) or absolute
/// URL from a detail page against `rules.base_url`, unescaping JS/HTML escapes and promoting
/// same-host `http://` links to `https://` when `rules.base_url` is HTTPS.
pub fn resolve_site_stream_url(
    raw: &str,
    detail_url: Option<&str>,
    rules: &SiteRules,
) -> Option<String> {
    let decoded = decode_html_entities(&unescape_js_str(raw));
    let mut cleaned = decoded
        .trim()
        .trim_matches(|c| c == '"' || c == '\'')
        .trim()
        .to_string();
    if cleaned.is_empty() || cleaned == "#" {
        return None;
    }
    let lower = cleaned.to_ascii_lowercase();
    if lower.starts_with("javascript:")
        || lower.starts_with("data:")
        || lower.starts_with("mailto:")
        || lower.starts_with("about:")
    {
        return None;
    }
    if cleaned.contains('\\') && !cleaned.contains("://") {
        cleaned = cleaned.replace('\\', "/");
    }

    let site_base = Url::parse(&rules.base_url).ok();
    let page_base = detail_url
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|d| {
            Url::parse(d)
                .ok()
                .or_else(|| site_base.as_ref().and_then(|b| b.join(d).ok()))
        });

    let try_join = |base: &Url, target: &str| -> Option<Url> {
        base.join(target)
            .ok()
            .or_else(|| base.join(&target.replace(' ', "%20")).ok())
    };

    let mut resolved: Url = if lower.starts_with("http://") || lower.starts_with("https://") {
        Url::parse(&cleaned)
            .ok()
            .or_else(|| Url::parse(&cleaned.replace(' ', "%20")).ok())?
    } else if cleaned.starts_with('/') {
        // Root-relative (`/...`) and protocol-relative (`//...`) resolve directly against site_base
        if let Some(ref sb) = site_base {
            try_join(sb, &cleaned)?
        } else if let Some(ref pb) = page_base {
            try_join(pb, &cleaned)?
        } else {
            return None;
        }
    } else if lower.starts_with("uploads/")
        || lower.starts_with("static/")
        || lower.starts_with("data/")
        || lower.starts_with("audition/")
        || lower.starts_with("music/")
        || lower.starts_with("media/")
    {
        let rooted = format!("/{cleaned}");
        if let Some(ref sb) = site_base {
            try_join(sb, &rooted)?
        } else if let Some(ref pb) = page_base {
            try_join(pb, &rooted)?
        } else {
            return None;
        }
    } else if let Some(ref pb) = page_base {
        try_join(pb, &cleaned)?
    } else if let Some(ref sb) = site_base {
        try_join(sb, &cleaned)?
    } else {
        return None;
    };

    // Upgrade mixed-content `http://<site_host>/...` to `https://<site_host>/...` when base_url is HTTPS
    if let Some(ref sb) = site_base {
        if sb.scheme() == "https"
            && resolved.scheme() == "http"
            && resolved.host_str() == sb.host_str()
            && resolved.port().is_none()
        {
            let _ = resolved.set_scheme("https");
        }
    }

    if matches!(resolved.scheme(), "https" | "http") {
        Some(resolved.to_string())
    } else {
        None
    }
}

/// Parse `/show/?id=<OPAQUE_ID>` album detail HTML into `AlbumDetail`.
pub fn parse_album_detail(
    album_id: &str,
    html: &str,
    detail_url: &str,
    rules: &SiteRules,
) -> AppResult<AlbumDetail> {
    let doc = Html::parse_document(html);
    let canonical_detail_url = resolve_site_stream_url(detail_url, None, rules)
        .unwrap_or_else(|| rules.absolute_url(detail_url, None));

    let cover_url = Selector::parse(&rules.detail.cover_selector)
        .ok()
        .and_then(|s| doc.select(&s).next())
        .and_then(extract_img_src)
        .and_then(|src| resolve_site_stream_url(&src, Some(&canonical_detail_url), rules))
        .unwrap_or_default();

    let title = Selector::parse(&rules.detail.title_selector)
        .ok()
        .and_then(|s| doc.select(&s).next())
        .map(|el| extract_title_and_badges(el, rules).0)
        .unwrap_or_default();

    let mut artist = Selector::parse(&rules.detail.artist_selector)
        .ok()
        .and_then(|s| doc.select(&s).next())
        .map(|el| clean_artist_name(&collect_text(el)))
        .unwrap_or_default();

    let mut format_spec = Selector::parse(&rules.detail.format_spec_selector)
        .ok()
        .map(|s| join_clean_badges(doc.select(&s).map(collect_text)))
        .unwrap_or_default();

    let price_text = Selector::parse(&rules.detail.price_selector)
        .ok()
        .and_then(|s| doc.select(&s).next())
        .map(|el| normalize_whitespace(&collect_text(el)))
        .filter(|s| !s.is_empty());

    let specs = parse_detail_specs(&doc, rules);

    if artist.is_empty() {
        if let Some(cleaned) = specs.iter().find_map(|(k, v)| {
            if matches!(
                k.trim(),
                "艺人" | "歌手" | "艺术家" | "演唱" | "演奏" | "Artist" | "artist"
            ) {
                let candidate = clean_artist_name(v);
                if !candidate.is_empty() {
                    return Some(candidate);
                }
            }
            None
        }) {
            artist = cleaned;
        }
    }

    if format_spec.is_empty() {
        if let Some(cleaned) = specs.iter().find_map(|(k, v)| {
            if matches!(
                k.trim(),
                "音源格式" | "音频格式" | "格式" | "规格" | "采样率" | "Format" | "format"
            ) {
                let candidate = clean_badge_text(v);
                if !candidate.is_empty() {
                    return Some(candidate);
                }
            }
            None
        }) {
            format_spec = cleaned;
        }
    }

    let audition_tracks = extract_page_audition_tracks(
        &doc,
        html,
        &canonical_detail_url,
        &artist,
        &cover_url,
        rules,
    );

    let (description_html, description_text) = parse_detail_description(&doc, rules);
    let tracklist = extract_tracklist_from_description(&description_text);
    let download_links = parse_download_links(&doc, &canonical_detail_url, rules);
    let unzip_password = parse_unzip_password(&doc, rules);

    Ok(AlbumDetail {
        id: album_id.to_string(),
        title,
        artist,
        cover_url,
        format_spec,
        price_text,
        specs,
        description_html,
        description_text,
        audition_tracks,
        download_links,
        unzip_password,
        detail_url: if canonical_detail_url.is_empty() {
            detail_url.to_string()
        } else {
            canonical_detail_url
        },
        tracklist,
        owned_in_local: false,
        upgrade_available: false,
        local_format_badge: None,
    })
}

fn parse_detail_specs(doc: &Html, rules: &SiteRules) -> Vec<(String, String)> {
    let Ok(item_sel) = Selector::parse(&rules.detail.spec_item_selector) else {
        return Vec::new();
    };
    let label_sel = Selector::parse(&rules.detail.spec_label_selector).ok();
    let value_sel = Selector::parse(&rules.detail.spec_value_selector).ok();

    let mut specs = Vec::new();

    for item in doc.select(&item_sel) {
        let label_el = label_sel.as_ref().and_then(|s| item.select(s).next());
        let raw_label = label_el
            .map(|el| normalize_whitespace(&collect_text(el)))
            .unwrap_or_default();
        let label = raw_label
            .trim_end_matches(|c| c == ':' || c == '：' || c == ' ')
            .to_string();

        // `span.fb.color666` also matches `span.color666`, so exclude spans carrying class `fb`.
        let mut value = value_sel
            .as_ref()
            .map(|s| {
                item.select(s)
                    .filter(|el| !el.value().has_class("fb", CaseSensitivity::AsciiCaseInsensitive))
                    .map(|el| normalize_whitespace(&collect_text(el)))
                    .filter(|t| !t.is_empty())
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .unwrap_or_default();

        if value.is_empty() && !raw_label.is_empty() {
            let full = normalize_whitespace(&collect_text(item));
            if let Some(rest) = full.strip_prefix(&raw_label) {
                value = rest.trim().to_string();
            }
        }

        if !label.is_empty() || !value.is_empty() {
            specs.push((label, value));
        }
    }

    specs
}

/// Extract all audition audio sources from an album detail page:
/// 1. Structured `script#album-audio` JSON / APlayer payload
/// 2. `<audio>` and `<source>` elements
/// 3. DOM data attributes (`data-audio`, `data-mp3`, `data-music`, `.aplayer[data-url]`, etc.)
/// 4. Inline `<script>` APlayer configs and direct audio URLs (`.mp3`/`.m4a`/`.wav`/`.flac`/`.ogg`/`.aac`)
fn extract_page_audition_tracks(
    doc: &Html,
    html: &str,
    detail_url: &str,
    default_artist: &str,
    default_cover: &str,
    rules: &SiteRules,
) -> Vec<AuditionTrack> {
    let mut tracks = Vec::new();
    let mut seen_urls: HashSet<String> = HashSet::new();

    let default_cover_opt = if default_cover.trim().is_empty() {
        None
    } else {
        resolve_site_stream_url(default_cover, Some(detail_url), rules)
            .or_else(|| Some(default_cover.trim().to_string()))
    };

    let push_track = |tracks: &mut Vec<AuditionTrack>,
                      seen_urls: &mut HashSet<String>,
                      raw_url: &str,
                      raw_title: Option<String>,
                      raw_artist: Option<String>,
                      raw_cover: Option<String>| {
        let Some(abs_url) = resolve_site_stream_url(raw_url, Some(detail_url), rules) else {
            return;
        };
        if abs_url.is_empty() || !seen_urls.insert(abs_url.clone()) {
            return;
        }
        let idx = tracks.len() + 1;
        let title = raw_title
            .map(|s| normalize_whitespace(&s))
            .filter(|s| !s.is_empty())
            .or_else(|| infer_title_from_audio_url(&abs_url))
            .unwrap_or_else(|| format!("试听曲目 {idx}"));
        let artist = raw_artist
            .map(|s| clean_artist_name(&s))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| clean_artist_name(default_artist));
        let cover_url = raw_cover
            .and_then(|c| resolve_site_stream_url(&c, Some(detail_url), rules))
            .filter(|s| !s.is_empty())
            .or_else(|| default_cover_opt.clone());

        tracks.push(AuditionTrack {
            title,
            artist,
            url: abs_url,
            cover_url,
            share_url: None,
            share_pwd: None,
            fs_id: None,
            is_cloud_stream: false,
        });
    };

    // 1. Primary structured `script#album-audio` payload
    if let Ok(sel) = Selector::parse(&rules.detail.audition_script_selector) {
        for script in doc.select(&sel) {
            let raw = script.text().collect::<String>();
            for t in parse_audition_tracks_with_base(
                &raw,
                detail_url,
                default_artist,
                default_cover,
                rules,
            ) {
                if seen_urls.insert(t.url.clone()) {
                    tracks.push(t);
                }
            }
        }
    }

    // 2. `<audio>` and `<audio> <source>` elements
    if let Ok(audio_sel) = Selector::parse("audio") {
        let source_sel = Selector::parse("source").ok();
        for audio in doc.select(&audio_sel) {
            let audio_title = audio
                .value()
                .attr("title")
                .or_else(|| audio.value().attr("data-title"))
                .or_else(|| audio.value().attr("data-name"))
                .map(|s| s.to_string());
            let audio_artist = audio
                .value()
                .attr("data-artist")
                .or_else(|| audio.value().attr("data-author"))
                .map(|s| s.to_string());
            let audio_cover = audio
                .value()
                .attr("poster")
                .or_else(|| audio.value().attr("data-cover"))
                .map(|s| s.to_string());

            for attr in ["src", "data-src", "data-url", "data-audio", "data-mp3"] {
                if let Some(val) = audio.value().attr(attr) {
                    push_track(
                        &mut tracks,
                        &mut seen_urls,
                        val,
                        audio_title.clone(),
                        audio_artist.clone(),
                        audio_cover.clone(),
                    );
                }
            }

            if let Some(ref s_sel) = source_sel {
                for src_el in audio.select(s_sel) {
                    let src_title = src_el
                        .value()
                        .attr("title")
                        .or_else(|| src_el.value().attr("data-title"))
                        .map(|s| s.to_string())
                        .or_else(|| audio_title.clone());
                    for attr in ["src", "data-src", "data-url"] {
                        if let Some(val) = src_el.value().attr(attr) {
                            push_track(
                                &mut tracks,
                                &mut seen_urls,
                                val,
                                src_title.clone(),
                                audio_artist.clone(),
                                audio_cover.clone(),
                            );
                        }
                    }
                }
            }
        }
    }

    // 3. Elements carrying explicit audio data attributes (APlayer / custom players)
    if let Ok(data_sel) = Selector::parse(
        "[data-audio], [data-mp3], [data-music], [data-song-url], [data-audition-url], .aplayer[data-url], .aplayer[data-src]",
    ) {
        for el in doc.select(&data_sel) {
            let title = el
                .value()
                .attr("data-title")
                .or_else(|| el.value().attr("data-name"))
                .or_else(|| el.value().attr("title"))
                .map(|s| s.to_string());
            let artist = el
                .value()
                .attr("data-artist")
                .or_else(|| el.value().attr("data-author"))
                .map(|s| s.to_string());
            let cover = el
                .value()
                .attr("data-cover")
                .or_else(|| el.value().attr("data-pic"))
                .map(|s| s.to_string());

            for attr in [
                "data-audio",
                "data-mp3",
                "data-music",
                "data-song-url",
                "data-audition-url",
                "data-url",
                "data-src",
            ] {
                if let Some(val) = el.value().attr(attr) {
                    let trimmed = val.trim();
                    if trimmed.starts_with('[') || trimmed.starts_with('{') {
                        for t in parse_audition_tracks_with_base(
                            trimmed,
                            detail_url,
                            default_artist,
                            default_cover,
                            rules,
                        ) {
                            if seen_urls.insert(t.url.clone()) {
                                tracks.push(t);
                            }
                        }
                    } else if looks_like_audio_url(trimmed) || attr != "data-url" {
                        push_track(
                            &mut tracks,
                            &mut seen_urls,
                            trimmed,
                            title.clone(),
                            artist.clone(),
                            cover.clone(),
                        );
                    }
                }
            }
        }
    }

    // 4. Scan inline `<script>` tags for APlayer configs or embedded audio object literals / direct links
    if let Ok(script_sel) = Selector::parse("script") {
        let aplayer_audio_re =
            Regex::new(r#"(?is)\baudio\s*:\s*(\[[\s\S]*?\]|\{[\s\S]*?\})"#).ok();
        let js_obj_audio_re = Regex::new(
            r#"(?is)\{[^{}]{0,600}?(?:['"]?(?:url|src|mp3|audio|file)['"]?\s*:\s*['"]([^'"]+\.(?:mp3|m4a|wav|flac|ogg|aac)(?:\?[^'"]*)?)['"])[^{}]{0,600}?\}"#,
        )
        .ok();
        let js_title_re =
            Regex::new(r#"(?is)['"]?(?:title|name|song)['"]?\s*:\s*['"]([^'"]+)['"]"#).ok();
        let js_artist_re =
            Regex::new(r#"(?is)['"]?(?:artist|author|singer)['"]?\s*:\s*['"]([^'"]+)['"]"#).ok();
        let js_cover_re =
            Regex::new(r#"(?is)['"]?(?:cover|pic|poster)['"]?\s*:\s*['"]([^'"]+)['"]"#).ok();
        let direct_url_re = Regex::new(
            r#"(?i)['"]((?:https?:)?//[^'"<>]+?\.(?:mp3|m4a|wav|flac|ogg|aac)(?:\?[^'"<>]*)?|/[^'"<>]+?\.(?:mp3|m4a|wav|flac|ogg|aac)(?:\?[^'"<>]*)?)['"]"#,
        )
        .ok();

        for script in doc.select(&script_sel) {
            let raw = script.text().collect::<String>();
            if raw.trim().is_empty() {
                continue;
            }

            if let Some(ref re) = aplayer_audio_re {
                for cap in re.captures_iter(&raw) {
                    if let Some(m) = cap.get(1) {
                        for t in parse_audition_tracks_with_base(
                            m.as_str(),
                            detail_url,
                            default_artist,
                            default_cover,
                            rules,
                        ) {
                            if seen_urls.insert(t.url.clone()) {
                                tracks.push(t);
                            }
                        }
                    }
                }
            }

            if let Some(ref obj_re) = js_obj_audio_re {
                for cap in obj_re.captures_iter(&raw) {
                    let block = cap.get(0).map(|m| m.as_str()).unwrap_or("");
                    if let Some(url_m) = cap.get(1) {
                        let title = js_title_re
                            .as_ref()
                            .and_then(|r| r.captures(block))
                            .and_then(|c| c.get(1))
                            .map(|m| unescape_js_str(m.as_str()));
                        let artist = js_artist_re
                            .as_ref()
                            .and_then(|r| r.captures(block))
                            .and_then(|c| c.get(1))
                            .map(|m| unescape_js_str(m.as_str()));
                        let cover = js_cover_re
                            .as_ref()
                            .and_then(|r| r.captures(block))
                            .and_then(|c| c.get(1))
                            .map(|m| unescape_js_str(m.as_str()));
                        let raw_u = unescape_js_str(url_m.as_str());
                        push_track(&mut tracks, &mut seen_urls, &raw_u, title, artist, cover);
                    }
                }
            }

            if let Some(ref url_re) = direct_url_re {
                for cap in url_re.captures_iter(&raw) {
                    if let Some(m) = cap.get(1) {
                        let raw_u = unescape_js_str(m.as_str());
                        push_track(&mut tracks, &mut seen_urls, &raw_u, None, None, None);
                    }
                }
            }
        }
    }

    // 5. Fallback: scan raw HTML for direct audio file links in href/src attributes
    if tracks.is_empty() {
        if let Ok(url_re) = Regex::new(
            r#"(?i)(?:src|href|data-src|data-url)\s*=\s*['"]((?:https?:)?//[^'"<>]+?\.(?:mp3|m4a|wav|flac|ogg|aac)(?:\?[^'"<>]*)?|/[^'"<>]+?\.(?:mp3|m4a|wav|flac|ogg|aac)(?:\?[^'"<>]*)?)['"]"#,
        ) {
            for cap in url_re.captures_iter(html) {
                if let Some(m) = cap.get(1) {
                    push_track(&mut tracks, &mut seen_urls, m.as_str(), None, None, None);
                }
            }
        }
    }

    tracks
}

fn looks_like_audio_url(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    let path_part = lower.split('?').next().unwrap_or(&lower);
    [".mp3", ".m4a", ".wav", ".flac", ".ogg", ".aac", ".opus"]
        .iter()
        .any(|ext| path_part.ends_with(ext))
        || lower.contains("music.163.com/song/media")
        || lower.contains("/audition/")
}

fn infer_title_from_audio_url(url: &str) -> Option<String> {
    let parsed = Url::parse(url).ok()?;
    let last_seg = parsed.path_segments()?.rfind(|s| !s.is_empty())?;
    let decoded = urlencoding::decode(last_seg)
        .map(|cow| cow.into_owned())
        .unwrap_or_else(|_| last_seg.to_string());
    let stem = decoded
        .rsplit_once('.')
        .map(|(s, _)| s)
        .unwrap_or(&decoded)
        .trim();
    if stem.is_empty()
        || stem
            .chars()
            .all(|c| c.is_ascii_hexdigit() || c == '_' || c == '-')
    {
        return None;
    }
    Some(stem.to_string())
}

fn parse_hex_u16(bytes: &[u8]) -> Option<u16> {
    if bytes.len() != 4 {
        return None;
    }
    let mut val = 0u16;
    for &b in bytes {
        let digit = match b {
            b'0'..=b'9' => (b - b'0') as u16,
            b'a'..=b'f' => (b - b'a' + 10) as u16,
            b'A'..=b'F' => (b - b'A' + 10) as u16,
            _ => return None,
        };
        val = (val << 4) | digit;
    }
    Some(val)
}

fn parse_hex_u8(bytes: &[u8]) -> Option<u8> {
    if bytes.len() != 2 {
        return None;
    }
    let mut val = 0u8;
    for &b in bytes {
        let digit = match b {
            b'0'..=b'9' => b - b'0',
            b'a'..=b'f' => b - b'a' + 10,
            b'A'..=b'F' => b - b'A' + 10,
            _ => return None,
        };
        val = (val << 4) | digit;
    }
    Some(val)
}

/// Spec-compliant single-pass JS string unescaper supporting general `\uXXXX` (including CJK,
/// signed URL punctuation `\u003f`/`\u003d`, and UTF-16 high+low surrogate pairs), `\xHH`,
/// and standard escapes (`\/`, `\"`, `\'`, `\\`, `\n`, `\r`, `\t`).
pub(crate) fn unescape_js_str(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = String::with_capacity(raw.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            match bytes[i + 1] {
                b'/' => {
                    out.push('/');
                    i += 2;
                    continue;
                }
                b'"' => {
                    out.push('"');
                    i += 2;
                    continue;
                }
                b'\'' => {
                    out.push('\'');
                    i += 2;
                    continue;
                }
                b'\\' => {
                    out.push('\\');
                    i += 2;
                    continue;
                }
                b'n' => {
                    out.push('\n');
                    i += 2;
                    continue;
                }
                b'r' => {
                    out.push('\r');
                    i += 2;
                    continue;
                }
                b't' => {
                    out.push('\t');
                    i += 2;
                    continue;
                }
                b'x' if i + 4 <= bytes.len() => {
                    if let Some(code) = parse_hex_u8(&bytes[i + 2..i + 4]) {
                        out.push(code as char);
                        i += 4;
                        continue;
                    }
                }
                b'u' if i + 6 <= bytes.len() => {
                    if let Some(u1) = parse_hex_u16(&bytes[i + 2..i + 6]) {
                        // Combine UTF-16 high + low surrogate pair (`\uD800..\uDBFF` + `\uDC00..\uDFFF`)
                        if (0xD800..=0xDBFF).contains(&u1)
                            && i + 12 <= bytes.len()
                            && bytes[i + 6] == b'\\'
                            && bytes[i + 7] == b'u'
                        {
                            if let Some(u2) = parse_hex_u16(&bytes[i + 8..i + 12]) {
                                if (0xDC00..=0xDFFF).contains(&u2) {
                                    let cp = 0x10000u32
                                        + (((u1 as u32 - 0xD800) << 10) | (u2 as u32 - 0xDC00));
                                    if let Some(ch) = char::from_u32(cp) {
                                        out.push(ch);
                                        i += 12;
                                        continue;
                                    }
                                }
                            }
                        }
                        if let Some(ch) = char::from_u32(u1 as u32) {
                            out.push(ch);
                            i += 6;
                            continue;
                        }
                    }
                }
                _ => {}
            }
        }
        // Advance cleanly by one UTF-8 scalar value from `raw[i..]`
        if let Some(ch) = raw[i..].chars().next() {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    out.trim().to_string()
}

/// Resilient parser for `script#album-audio` supporting APlayer JSON arrays, single objects,
/// wrapped objects (`{"audio": [...]}`, `{"tracks": [...]}`, `{"list": [...]}`), trailing commas,
/// and lenient JS object literals (`[{ name: '...', url: '/...' }]`).
pub fn parse_audition_tracks(
    raw_script: &str,
    default_artist: &str,
    default_cover: &str,
    rules: &SiteRules,
) -> Vec<AuditionTrack> {
    parse_audition_tracks_with_base(
        raw_script,
        &rules.base_url,
        default_artist,
        default_cover,
        rules,
    )
}

fn parse_lenient_js_audition_objects(
    raw: &str,
    base_url: &str,
    default_artist: &str,
    resolved_default_cover: Option<&str>,
    rules: &SiteRules,
) -> Vec<AuditionTrack> {
    static OBJ_BLOCK_RE: SafeRegex =
        SafeRegex::new(|| Regex::new(r"(?is)\{[^{}]{1,1200}\}").ok());
    static FIELD_URL_RE: SafeRegex = SafeRegex::new(|| {
        Regex::new(r#"(?is)(?:^|[,{\s])['"]?(?:url|src|audio|mp3|file)['"]?\s*:\s*(?:"([^"]+)"|'([^']+)')"#)
            .ok()
    });
    static FIELD_TITLE_RE: SafeRegex = SafeRegex::new(|| {
        Regex::new(r#"(?is)(?:^|[,{\s])['"]?(?:title|name|song)['"]?\s*:\s*(?:"([^"]+)"|'([^']+)')"#)
            .ok()
    });
    static FIELD_ARTIST_RE: SafeRegex = SafeRegex::new(|| {
        Regex::new(r#"(?is)(?:^|[,{\s])['"]?(?:artist|author|singer)['"]?\s*:\s*(?:"([^"]+)"|'([^']+)')"#)
            .ok()
    });
    static FIELD_COVER_RE: SafeRegex = SafeRegex::new(|| {
        Regex::new(
            r#"(?is)(?:^|[,{\s])['"]?(?:cover|pic|coverUrl|cover_url|poster)['"]?\s*:\s*(?:"([^"]+)"|'([^']+)')"#,
        )
        .ok()
    });

    let pick_cap = |re: &SafeRegex, block: &str| -> Option<String> {
        let caps = re.captures(block)?;
        caps.get(1)
            .or_else(|| caps.get(2))
            .map(|m| unescape_js_str(m.as_str()))
            .filter(|s| !s.is_empty())
    };

    let mut tracks = Vec::new();
    for m in OBJ_BLOCK_RE.find_iter(raw) {
        let block = m.as_str();
        let Some(raw_url) = pick_cap(&FIELD_URL_RE, block) else {
            continue;
        };
        let Some(url) = resolve_site_stream_url(&raw_url, Some(base_url), rules) else {
            continue;
        };
        let idx = tracks.len() + 1;
        let title = pick_cap(&FIELD_TITLE_RE, block)
            .map(|s| normalize_whitespace(&s))
            .filter(|s| !s.is_empty())
            .or_else(|| infer_title_from_audio_url(&url))
            .unwrap_or_else(|| format!("试听曲目 {idx}"));
        let artist = pick_cap(&FIELD_ARTIST_RE, block)
            .map(|s| clean_artist_name(&s))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| clean_artist_name(default_artist));
        let cover_url = pick_cap(&FIELD_COVER_RE, block)
            .and_then(|c| resolve_site_stream_url(&c, Some(base_url), rules))
            .filter(|s| !s.is_empty())
            .or_else(|| resolved_default_cover.map(str::to_string));

        tracks.push(AuditionTrack {
            title,
            artist,
            url,
            cover_url,
            share_url: None,
            share_pwd: None,
            fs_id: None,
            is_cloud_stream: false,
        });
    }
    tracks
}

fn parse_audition_tracks_with_base(
    raw_script: &str,
    base_url: &str,
    default_artist: &str,
    default_cover: &str,
    rules: &SiteRules,
) -> Vec<AuditionTrack> {
    let trimmed = raw_script.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }

    let resolved_default_cover = if default_cover.trim().is_empty() {
        None
    } else {
        resolve_site_stream_url(default_cover, Some(base_url), rules)
            .or_else(|| Some(default_cover.trim().to_string()))
    };

    let json_slice = extract_json_payload(trimmed);
    let parsed_json = serde_json::from_str::<serde_json::Value>(json_slice).or_else(|_| {
        let repaired = TRAILING_COMMA_JSON_RE.replace_all(json_slice, "$1");
        serde_json::from_str::<serde_json::Value>(&repaired)
    });
    let Ok(val) = parsed_json else {
        return parse_lenient_js_audition_objects(
            json_slice,
            base_url,
            default_artist,
            resolved_default_cover.as_deref(),
            rules,
        );
    };

    let items: Vec<&serde_json::Value> = match &val {
        serde_json::Value::Array(arr) => arr.iter().collect(),
        serde_json::Value::Object(map) => {
            if let Some(arr) = map
                .get("audio")
                .or_else(|| map.get("tracks"))
                .or_else(|| map.get("list"))
                .or_else(|| map.get("data"))
                .and_then(|v| v.as_array())
            {
                arr.iter().collect()
            } else {
                vec![&val]
            }
        }
        _ => Vec::new(),
    };

    let mut tracks = Vec::new();
    for (idx, item) in items.into_iter().enumerate() {
        let Some(obj) = item.as_object() else {
            continue;
        };
        let raw_url =
            first_json_str(obj, &["url", "src", "audio", "mp3", "file"]).unwrap_or_default();
        let Some(url) = resolve_site_stream_url(&raw_url, Some(base_url), rules) else {
            continue;
        };

        let title = first_json_str(obj, &["title", "name", "song"])
            .map(|s| normalize_whitespace(&s))
            .filter(|s| !s.is_empty())
            .or_else(|| infer_title_from_audio_url(&url))
            .unwrap_or_else(|| format!("试听曲目 {}", idx + 1));

        let artist = first_json_str(obj, &["artist", "author", "singer"])
            .map(|s| clean_artist_name(&s))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| clean_artist_name(default_artist));

        let cover_url = first_json_str(obj, &["cover", "pic", "coverUrl", "cover_url", "poster"])
            .and_then(|c| resolve_site_stream_url(&c, Some(base_url), rules))
            .filter(|s| !s.is_empty())
            .or_else(|| resolved_default_cover.clone());

        tracks.push(AuditionTrack {
            title,
            artist,
            url,
            cover_url,
            share_url: None,
            share_pwd: None,
            fs_id: None,
            is_cloud_stream: false,
        });
    }

    tracks
}

/// Extract clean track titles from an album description text block.
pub fn extract_tracklist_from_description(description_text: &str) -> Vec<String> {
    if description_text.trim().is_empty() {
        return Vec::new();
    }

    let disc_header_re = Regex::new(
        r"(?i)^(?:[\[【\(（]?\s*(?:CD|Disc|Disk|Side)\s*[A-Z0-9]+(?:\s*[-–—:：].*)?\s*[\]】\)）]?|第\s*[0-9一二三四五六七八九十]+\s*[张張碟盘])$",
    )
    .ok();
    let tracklist_heading_re = Regex::new(
        r"(?i)^(?:[\[【\(（]?\s*(?:专辑曲目|曲目列表|曲目单|曲目清单|曲目目录|曲目|收录曲目|Tracklist|Track\s*List|Tracks)\s*[\]】\)）]?[:：]?)$",
    )
    .ok();
    let multi_disc_re = Regex::new(
        r"(?i)^(?:(?:CD|Disc|Disk)\s*\d+\s*[-–—:\.\s]\s*)?\d{1,2}\s*[-–—]\s*0*(\d{1,3})(?:[\.．、\)）:：]\s*|\s+)(.+)$",
    )
    .ok();
    let numbered_delim_re = Regex::new(
        r"(?i)^(?:(?:CD|Disc|Disk)\s*\d+\s*[-–—:\.\s]\s*)?(?:Track\s*0*(\d{1,3})\s*[:：\.\-–—、\s]\s*|[\[【\(（]\s*0*(\d{1,3})\s*[\]】\)）]\s*[\.\-–—、:：\s]*|0*(\d{1,3})\s*(?:[\.．、\)）:：]\s*|\s*[-–—]\s*))(.+)$",
    )
    .ok();
    let numbered_space_re = Regex::new(r"^0*(\d{1,2})\s+(.+)$").ok();
    let trailing_duration_re = Regex::new(
        r"(?:\s*[-–—/|·]?\s*[\[\(（]?\s*\b\d{1,2}[:：]\d{2}(?:[:：]\d{2})?\s*[\]\)）]?)+$",
    )
    .ok();
    let trailing_ext_re =
        Regex::new(r"(?i)\.(?:flac|wav|dsf|dff|mp3|m4a|ape|wv|aiff|alac|ogg|aac)$").ok();

    let mut numbered_tracks: Vec<String> = Vec::new();
    let mut numbered_seen: HashSet<String> = HashSet::new();

    let mut in_tracklist_section = false;
    let mut fallback_tracks: Vec<String> = Vec::new();
    let mut fallback_seen: HashSet<String> = HashSet::new();

    for raw_line in description_text.lines() {
        let line = normalize_whitespace(raw_line);
        if line.is_empty() || is_divider_line(&line) {
            continue;
        }

        if let Some(ref re) = tracklist_heading_re {
            if re.is_match(&line) {
                in_tracklist_section = true;
                continue;
            }
        }

        if let Some(ref re) = disc_header_re {
            if re.is_match(&line) {
                continue;
            }
        }

        if is_non_track_metadata_line(&line) {
            if in_tracklist_section && !fallback_tracks.is_empty() {
                in_tracklist_section = false;
            }
            continue;
        }

        let mut matched_title: Option<String> = None;

        if let Some(ref re) = multi_disc_re {
            if let Some(caps) = re.captures(&line) {
                let num = caps
                    .get(1)
                    .and_then(|m| m.as_str().parse::<u32>().ok())
                    .unwrap_or(0);
                let body = caps.get(2).map(|m| m.as_str()).unwrap_or("");
                if (1..=250).contains(&num) && !looks_like_audio_unit_prefix(body) {
                    matched_title = Some(body.to_string());
                }
            }
        }

        if matched_title.is_none() {
            if let Some(ref re) = numbered_delim_re {
                if let Some(caps) = re.captures(&line) {
                    let num_opt = caps
                        .get(1)
                        .or_else(|| caps.get(2))
                        .or_else(|| caps.get(3))
                        .and_then(|m| m.as_str().parse::<u32>().ok());
                    let body = caps.get(4).map(|m| m.as_str()).unwrap_or("");
                    if matches!(num_opt, Some(n) if (1..=250).contains(&n))
                        && !looks_like_audio_unit_prefix(body)
                    {
                        matched_title = Some(body.to_string());
                    }
                }
            }
        }

        if matched_title.is_none() {
            if let Some(ref re) = numbered_space_re {
                if let Some(caps) = re.captures(&line) {
                    let num = caps
                        .get(1)
                        .and_then(|m| m.as_str().parse::<u32>().ok())
                        .unwrap_or(0);
                    let body = caps.get(2).map(|m| m.as_str()).unwrap_or("");
                    if (1..=99).contains(&num) && !looks_like_audio_unit_prefix(body) {
                        matched_title = Some(body.to_string());
                    }
                }
            }
        }

        if let Some(raw_title) = matched_title {
            if let Some(clean) = clean_track_title(
                &raw_title,
                trailing_duration_re.as_ref(),
                trailing_ext_re.as_ref(),
            ) {
                let key = clean.to_ascii_lowercase();
                if numbered_seen.insert(key) {
                    numbered_tracks.push(clean);
                }
            }
        } else if in_tracklist_section {
            if let Some(clean) = clean_track_title(
                &line,
                trailing_duration_re.as_ref(),
                trailing_ext_re.as_ref(),
            ) {
                if clean.chars().count() <= 80 && !clean.contains('。') {
                    let key = clean.to_ascii_lowercase();
                    if fallback_seen.insert(key) {
                        fallback_tracks.push(clean);
                    }
                }
            }
        }
    }

    if !numbered_tracks.is_empty() {
        numbered_tracks
    } else if fallback_tracks.len() >= 2 {
        fallback_tracks
    } else {
        Vec::new()
    }
}

fn is_divider_line(line: &str) -> bool {
    line.chars().all(|c| {
        matches!(
            c,
            '-' | '=' | '_' | '*' | '~' | '–' | '—' | '─' | '·' | '•' | '・' | '…' | '.' | ' '
        )
    })
}

fn looks_like_audio_unit_prefix(body: &str) -> bool {
    let trimmed = body.trim();
    if trimmed.is_empty() {
        return true;
    }
    let lower = trimmed.to_ascii_lowercase();
    let unit_tokens = ["bit", "khz", "hz", "mhz", "kbps", "gb", "mb", "kb", "tb", "ch"];
    for unit in unit_tokens {
        if let Some(rest) = lower.strip_prefix(unit) {
            if rest.is_empty()
                || !rest
                    .chars()
                    .next()
                    .map(|c| c.is_ascii_alphabetic())
                    .unwrap_or(false)
            {
                return true;
            }
        }
    }
    false
}

fn is_non_track_metadata_line(line: &str) -> bool {
    let lower = line.to_ascii_lowercase();

    let boilerplate_keywords = [
        "http://",
        "https://",
        "pan.baidu.com",
        "www.",
        "解压密码",
        "提取码",
        "百度网盘",
        "版权声明",
        "版权归",
        "免责声明",
        "仅供试听",
        "请支持正版",
        "24小时内删除",
        "公众号",
        "微信号",
        "qq群",
        "客服",
        "vip免费",
    ];
    if boilerplate_keywords.iter().any(|kw| lower.contains(kw)) {
        return true;
    }

    let metadata_prefixes = [
        "专辑名称",
        "专辑名",
        "唱片名称",
        "艺人",
        "歌手",
        "演唱",
        "演奏",
        "指挥",
        "乐团",
        "发行时间",
        "发行日期",
        "发行年份",
        "出版时间",
        "发行公司",
        "唱片公司",
        "出版公司",
        "出品公司",
        "发行厂牌",
        "厂牌",
        "唱片编号",
        "编号",
        "音源格式",
        "音频格式",
        "格式",
        "采样率",
        "比特率",
        "码率",
        "声道",
        "文件大小",
        "文件体积",
        "资源大小",
        "资源体积",
        "专辑流派",
        "流派",
        "风格",
        "语种",
        "语言",
        "地区",
        "产地",
        "来源",
        "资源来源",
        "抓取",
        "整理",
        "制作",
        "备注",
        "说明",
        "简介",
        "专辑简介",
        "专辑介绍",
        "唱片简介",
        "介绍",
        "链接",
        "下载地址",
        "下载链接",
        "label",
        "catalog",
        "format",
        "sample rate",
        "bitrate",
        "released",
        "release date",
        "genre",
        "size",
        "source",
        "password",
        "copyright",
    ];

    if let Some((prefix, _)) = line.split_once('：').or_else(|| line.split_once(':')) {
        let p_clean = prefix.trim().to_ascii_lowercase();
        if metadata_prefixes
            .iter()
            .any(|mp| p_clean == *mp || p_clean.starts_with(mp))
        {
            return true;
        }
    }

    let has_spec_unit = lower.contains("khz")
        || lower.contains("24bit")
        || lower.contains("16bit")
        || lower.contains("dsd64")
        || lower.contains("dsd128")
        || lower.contains("dsd256")
        || lower.contains("kbps");
    if has_spec_unit && line.chars().count() <= 45 {
        let has_track_num = line
            .chars()
            .next()
            .map(|c| c.is_ascii_digit())
            .unwrap_or(false)
            && (line.contains('.') || line.contains('、') || line.contains(" - "));
        if !has_track_num {
            return true;
        }
    }

    false
}

fn clean_track_title(
    raw: &str,
    trailing_duration_re: Option<&Regex>,
    trailing_ext_re: Option<&Regex>,
) -> Option<String> {
    let mut s = normalize_whitespace(raw);
    if let Some(re) = trailing_duration_re {
        s = re.replace(&s, "").trim().to_string();
    }
    if let Some(re) = trailing_ext_re {
        s = re.replace(&s, "").trim().to_string();
    }
    s = s
        .trim_matches(|c: char| {
            c.is_whitespace() || matches!(c, '-' | '–' | '—' | '|' | '/' | '·' | '•' | '・')
        })
        .trim()
        .to_string();

    let char_count = s.chars().count();
    if char_count == 0 || char_count > 160 {
        return None;
    }
    if !s.chars().any(|c| c.is_alphanumeric())
        || s.chars()
            .all(|c| c.is_ascii_digit() || c.is_ascii_punctuation() || c.is_whitespace())
    {
        return None;
    }
    Some(s)
}

fn extract_json_payload(raw: &str) -> &str {
    let trimmed = raw.trim().trim_end_matches(';').trim();
    if trimmed.starts_with('[') || trimmed.starts_with('{') {
        return trimmed;
    }
    if let Some(eq_idx) = trimmed.find('=') {
        let rhs = trimmed[eq_idx + 1..].trim().trim_end_matches(';').trim();
        if rhs.starts_with('[') || rhs.starts_with('{') {
            return rhs;
        }
    }
    trimmed
}

fn first_json_str(
    obj: &serde_json::Map<String, serde_json::Value>,
    keys: &[&str],
) -> Option<String> {
    for key in keys {
        if let Some(v) = obj.get(*key) {
            if let Some(s) = v.as_str() {
                let s = s.trim();
                if !s.is_empty() {
                    return Some(s.to_string());
                }
            }
        }
    }
    None
}

fn parse_detail_description(doc: &Html, rules: &SiteRules) -> (String, String) {
    let container_el = Selector::parse(&rules.detail.description_container_selector)
        .ok()
        .and_then(|s| doc.select(&s).next());

    let description_html = container_el
        .map(|el| el.inner_html().trim().to_string())
        .unwrap_or_default();

    let mut lines = Vec::new();
    if let Some(container) = container_el {
        if let (Ok(tr_sel), Ok(td_sel)) = (Selector::parse("table tr"), Selector::parse("td, th")) {
            for tr in container.select(&tr_sel) {
                let cells: Vec<String> = tr
                    .select(&td_sel)
                    .map(|td| extract_multiline_text(td))
                    .filter(|s| !s.is_empty())
                    .collect();
                if !cells.is_empty() {
                    lines.push(cells.join("  "));
                }
            }
        }
    }

    if lines.is_empty() {
        if let Ok(cells_sel) = Selector::parse(&rules.detail.description_cells_selector) {
            for cell in doc.select(&cells_sel) {
                let text = extract_multiline_text(cell);
                if !text.is_empty() {
                    lines.push(text);
                }
            }
        }
    }

    if lines.is_empty() {
        if let Some(container) = container_el {
            let fallback = extract_multiline_text(container);
            if !fallback.is_empty() {
                lines.push(fallback);
            }
        }
    }

    (description_html, lines.join("\n"))
}

fn parse_download_links(doc: &Html, detail_url: &str, rules: &SiteRules) -> Vec<DownloadLink> {
    let share_re = Regex::new(&rules.regexes.baidu_share_id).ok();
    let pwd_param_re = Regex::new(&rules.regexes.baidu_pwd_param).ok();
    let pwd_text_re = Regex::new(&rules.regexes.baidu_pwd_text).ok();

    let mut links = collect_links_for_selector(
        doc,
        &rules.detail.primary_download_links_selector,
        detail_url,
        rules,
        share_re.as_ref(),
        pwd_param_re.as_ref(),
        pwd_text_re.as_ref(),
    );

    if links.is_empty() {
        links = collect_links_for_selector(
            doc,
            &rules.detail.fallback_download_links_selector,
            detail_url,
            rules,
            share_re.as_ref(),
            pwd_param_re.as_ref(),
            pwd_text_re.as_ref(),
        );
    }

    links
}

fn collect_links_for_selector(
    doc: &Html,
    selector_str: &str,
    detail_url: &str,
    rules: &SiteRules,
    share_re: Option<&Regex>,
    pwd_param_re: Option<&Regex>,
    pwd_text_re: Option<&Regex>,
) -> Vec<DownloadLink> {
    let Ok(sel) = Selector::parse(selector_str) else {
        return Vec::new();
    };

    let mut links = Vec::new();
    let mut seen_urls = HashSet::new();

    for anchor in doc.select(&sel) {
        let raw_href = anchor
            .value()
            .attr("href")
            .map(str::trim)
            .filter(|h| {
                !h.is_empty() && *h != "#" && !h.to_ascii_lowercase().starts_with("javascript:")
            })
            .or_else(|| anchor.value().attr("data-url").map(str::trim))
            .or_else(|| anchor.value().attr("data-href").map(str::trim))
            .unwrap_or("");

        if raw_href.is_empty() {
            continue;
        }

        let url = rules.absolute_url(raw_href, Some(detail_url));
        if !seen_urls.insert(url.clone()) {
            continue;
        }

        let label = {
            let text = normalize_whitespace(&collect_text(anchor));
            if text.is_empty() {
                format!("百度网盘下载 #{}", links.len() + 1)
            } else {
                text
            }
        };

        let share_id = share_re
            .and_then(|re| re.captures(&url))
            .and_then(|c| c.get(1))
            .map(|m| m.as_str().to_string());

        let pwd = pwd_param_re
            .and_then(|re| re.captures(&url))
            .and_then(|c| c.get(1))
            .map(|m| m.as_str().to_string())
            .or_else(|| {
                anchor
                    .value()
                    .attr("data-pwd")
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
            })
            .or_else(|| {
                pwd_text_re
                    .and_then(|re| re.captures(&label))
                    .and_then(|c| c.get(1))
                    .map(|m| m.as_str().to_string())
            })
            .or_else(|| {
                anchor
                    .parent()
                    .and_then(ElementRef::wrap)
                    .and_then(|parent| {
                        let parent_text = normalize_whitespace(&collect_text(parent));
                        pwd_text_re
                            .and_then(|re| re.captures(&parent_text))
                            .and_then(|c| c.get(1))
                            .map(|m| m.as_str().to_string())
                    })
            });

        links.push(DownloadLink {
            label,
            url,
            share_id,
            pwd,
        });
    }

    links
}

fn clean_extracted_unzip_password(raw: &str) -> Option<String> {
    let decoded = decode_html_entities(raw);
    let mut pwd = decoded.trim();
    // Strip wrapping ASCII/CJK quotes around password token
    for (open, close) in [('"', '"'), ('\'', '\''), ('“', '”'), ('‘', '’')] {
        if let Some(inner) = pwd.strip_prefix(open).and_then(|s| s.strip_suffix(close)) {
            pwd = inner.trim();
        }
    }
    pwd = pwd.trim_end_matches(|c| {
        matches!(
            c,
            '。' | ',' | '，' | ';' | '；' | '）' | '】' | '》' | '"' | '\'' | '”' | '’' | '、'
        )
    });
    if !pwd.contains('(') {
        pwd = pwd.trim_end_matches(')');
    }
    if !pwd.contains('[') {
        pwd = pwd.trim_end_matches(']');
    }
    let trimmed = pwd.trim();
    if trimmed.is_empty()
        || matches!(trimmed, "无" | "暂无" | "无密码" | "不需要" | "空" | "none" | "None")
    {
        return None;
    }
    Some(trimmed.to_string())
}

/// Extract an archive unzip password from plain or entity-encoded text using configured rules
/// followed by enhanced Chinese/English archive password patterns.
pub fn extract_unzip_password_from_text(text: &str, rules: &SiteRules) -> Option<String> {
    let decoded = decode_html_entities(text);
    for line in decoded.lines() {
        let norm = normalize_whitespace(line);
        if norm.is_empty() {
            continue;
        }
        if let Ok(re) = Regex::new(&rules.regexes.unzip_password_fallback) {
            if let Some(m) = re.captures(&norm).and_then(|c| c.get(1)) {
                if let Some(pwd) = clean_extracted_unzip_password(m.as_str()) {
                    return Some(pwd);
                }
            }
        }
        if let Some(m) = UNZIP_PASSWORD_ENHANCED_RE
            .captures(&norm)
            .and_then(|c| c.get(1))
        {
            if let Some(pwd) = clean_extracted_unzip_password(m.as_str()) {
                return Some(pwd);
            }
        }
    }
    None
}

fn parse_unzip_password(doc: &Html, rules: &SiteRules) -> Option<String> {
    // 1. Primary dedicated input element (`input#unzip-password`)
    if let Ok(input_sel) = Selector::parse(&rules.detail.unzip_password_input_selector) {
        if let Some(input) = doc.select(&input_sel).next() {
            if let Some(val) = input.value().attr("value") {
                if let Some(pwd) = clean_extracted_unzip_password(val) {
                    return Some(pwd);
                }
            }
        }
    }

    // 2. Download title container (`div.download_title`)
    if let Ok(title_sel) = Selector::parse(&rules.detail.download_title_selector) {
        for el in doc.select(&title_sel) {
            let text = extract_multiline_text(el);
            if let Some(pwd) = extract_unzip_password_from_text(&text, rules) {
                return Some(pwd);
            }
        }
    }

    // 3. `#neirong` description container: inspect table rows with cell spacing first
    //    (so `<td>解压密码</td><td><code>abc</code></td>` never fuses), then multiline text.
    if let Ok(container_sel) = Selector::parse(&rules.detail.description_container_selector) {
        for container in doc.select(&container_sel) {
            if let (Ok(tr_sel), Ok(td_sel)) =
                (Selector::parse("table tr"), Selector::parse("td, th"))
            {
                for tr in container.select(&tr_sel) {
                    let row_text = tr
                        .select(&td_sel)
                        .map(extract_multiline_text)
                        .filter(|s| !s.is_empty())
                        .collect::<Vec<_>>()
                        .join(" ");
                    if !row_text.is_empty() {
                        if let Some(pwd) = extract_unzip_password_from_text(&row_text, rules) {
                            return Some(pwd);
                        }
                    }
                }
            }

            let multiline = extract_multiline_text(container);
            if let Some(pwd) = extract_unzip_password_from_text(&multiline, rules) {
                return Some(pwd);
            }
        }
    }

    None
}

/// Compare fresh `/latest/` groups against previously seen album IDs
/// to compute a `NewReleaseNotice` when new releases appear.
pub fn build_new_release_notice(
    latest_groups: &[LatestDayGroup],
    previous_seen_ids: &HashSet<String>,
) -> Option<NewReleaseNotice> {
    let newest_group = latest_groups.first()?;
    let latest_date = newest_group.date.clone();

    let mut new_titles = Vec::new();
    let mut seen_new_ids = HashSet::new();
    for group in latest_groups {
        for item in &group.items {
            if !previous_seen_ids.contains(&item.id) && seen_new_ids.insert(item.id.clone()) {
                if !item.title.is_empty() {
                    new_titles.push(item.title.clone());
                }
            }
        }
    }

    if new_titles.is_empty() {
        return None;
    }

    let new_count = new_titles.len() as u32;
    new_titles.truncate(5);

    Some(NewReleaseNotice {
        latest_date,
        new_count,
        latest_titles: new_titles,
    })
}

fn extract_title_and_badges(title_el: ElementRef<'_>, rules: &SiteRules) -> (String, bool, bool) {
    let vip_sel = Selector::parse(&rules.catalog.card_vip_badge_selector).ok();
    let free_sels: Vec<Selector> = rules
        .catalog
        .card_free_badge_selectors
        .iter()
        .filter_map(|s| Selector::parse(s).ok())
        .collect();

    let mut is_vip = false;
    let mut is_free = false;
    let mut parts = Vec::new();

    collect_clean_title_parts(
        title_el,
        vip_sel.as_ref(),
        &free_sels,
        &rules.catalog.card_vip_keywords,
        &rules.catalog.card_free_keywords,
        &mut is_vip,
        &mut is_free,
        &mut parts,
    );

    let title = normalize_whitespace(&parts.join(" "));
    (title, is_vip, is_free)
}

#[allow(clippy::too_many_arguments)]
fn collect_clean_title_parts(
    el: ElementRef<'_>,
    vip_sel: Option<&Selector>,
    free_sels: &[Selector],
    vip_keywords: &[String],
    free_keywords: &[String],
    is_vip: &mut bool,
    is_free: &mut bool,
    out: &mut Vec<String>,
) {
    for child in el.children() {
        match child.value() {
            Node::Text(t) => {
                let s = t.text.trim();
                if !s.is_empty() {
                    out.push(s.to_string());
                }
            }
            Node::Element(_) => {
                if let Some(child_el) = ElementRef::wrap(child) {
                    let child_text = normalize_whitespace(&collect_text(child_el));
                    let matches_vip_sel = vip_sel.map(|s| s.matches(&child_el)).unwrap_or(false);
                    let matches_free_sel = free_sels.iter().any(|s| s.matches(&child_el));

                    let is_span = child_el.value().name().eq_ignore_ascii_case("span")
                        || child_el.value().name().eq_ignore_ascii_case("em")
                        || child_el.value().name().eq_ignore_ascii_case("i");

                    let text_is_vip =
                        is_span && vip_keywords.iter().any(|k| child_text.contains(k));
                    let text_is_free =
                        is_span && free_keywords.iter().any(|k| child_text.contains(k));

                    if matches_vip_sel || text_is_vip {
                        *is_vip = true;
                        if text_is_free || matches_free_sel {
                            *is_free = true;
                        }
                        continue;
                    }
                    if matches_free_sel || text_is_free {
                        *is_free = true;
                        continue;
                    }

                    collect_clean_title_parts(
                        child_el,
                        vip_sel,
                        free_sels,
                        vip_keywords,
                        free_keywords,
                        is_vip,
                        is_free,
                        out,
                    );
                }
            }
            _ => {}
        }
    }
}

fn has_vip_badge(el: ElementRef<'_>, rules: &SiteRules) -> bool {
    if let Ok(sel) = Selector::parse(&rules.catalog.card_vip_badge_selector) {
        if el.select(&sel).next().is_some() {
            return true;
        }
    }
    false
}

fn has_free_badge(el: ElementRef<'_>, rules: &SiteRules) -> bool {
    for css in &rules.catalog.card_free_badge_selectors {
        if let Ok(sel) = Selector::parse(css) {
            if el.select(&sel).next().is_some() {
                return true;
            }
        }
    }
    if let Ok(span_sel) = Selector::parse("span") {
        for span in el.select(&span_sel) {
            let text = normalize_whitespace(&collect_text(span));
            if rules
                .catalog
                .card_free_keywords
                .iter()
                .any(|kw| text == *kw)
            {
                return true;
            }
        }
    }
    false
}

fn extract_img_src(img: ElementRef<'_>) -> Option<String> {
    for attr in ["src", "data-src", "data-original", "data-lazy-src"] {
        if let Some(val) = img.value().attr(attr) {
            let trimmed = val.trim();
            if !trimmed.is_empty() && !trimmed.starts_with("data:image/gif") {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

fn element_has_any_class(el: ElementRef<'_>, classes: &[String]) -> bool {
    let check = |target: ElementRef<'_>| {
        classes.iter().any(|cls| {
            target
                .value()
                .has_class(cls, CaseSensitivity::AsciiCaseInsensitive)
        })
    };
    if check(el) {
        return true;
    }
    if let Some(parent) = el.parent().and_then(ElementRef::wrap) {
        if parent.value().name().eq_ignore_ascii_case("li") && check(parent) {
            return true;
        }
    }
    false
}

fn collect_text(el: ElementRef<'_>) -> String {
    el.text().collect::<Vec<_>>().join(" ")
}

fn extract_multiline_text(el: ElementRef<'_>) -> String {
    let mut out = String::new();
    append_multiline_nodes(el, &mut out);
    out.lines()
        .map(normalize_whitespace)
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

fn append_multiline_nodes(el: ElementRef<'_>, out: &mut String) {
    for child in el.children() {
        match child.value() {
            Node::Text(t) => {
                out.push_str(&t.text);
            }
            Node::Element(elem) => {
                let tag = elem.name().to_ascii_lowercase();
                if tag == "br" {
                    out.push('\n');
                } else if let Some(child_el) = ElementRef::wrap(child) {
                    let is_block = matches!(
                        tag.as_str(),
                        "p" | "div" | "li" | "tr" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6"
                    );
                    if is_block && !out.ends_with('\n') && !out.is_empty() {
                        out.push('\n');
                    }
                    append_multiline_nodes(child_el, out);
                    if is_block && !out.ends_with('\n') {
                        out.push('\n');
                    }
                }
            }
            _ => {}
        }
    }
}

/// Decode HTML named entities (`&amp;`, `&lt;`, `&gt;`, `&quot;`, `&#39;`, `&apos;`, `&nbsp;`, ...)
/// as well as decimal (`&#50924;`), hexadecimal (`&#xC6EC;`), and stray unterminated `&nbsp` tokens.
/// Runs up to 3 passes (stopping early at fixed point) so double/triple-encoded entities like
/// `&amp;#50924;&amp;#46356;` or `&amp;amp;nbsp;` decode cleanly.
pub fn decode_html_entities(input: &str) -> String {
    if !input.contains('&') {
        return input.to_string();
    }
    let mut current = input.to_string();
    for _ in 0..3 {
        if !current.contains('&') {
            break;
        }
        let next = decode_html_entities_once(&current);
        if next == current {
            break;
        }
        current = next;
    }
    current
}

fn decode_html_entities_once(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut pos = 0usize;

    while let Some(rel_amp) = input[pos..].find('&') {
        let amp = pos + rel_amp;
        out.push_str(&input[pos..amp]);

        let mut decoded: Option<char> = None;
        let mut next_pos = amp + 1;
        let limit = (amp + 20).min(bytes.len());

        for j in (amp + 1)..limit {
            let b = bytes[j];
            if b == b';' {
                let token = &input[amp + 1..j];
                if let Some(ch) = decode_entity_token(token) {
                    decoded = Some(ch);
                    next_pos = j + 1;
                }
                break;
            }
            if !(b.is_ascii_alphanumeric() || (b == b'#' && j == amp + 1)) {
                break;
            }
        }

        // Guard against stray unterminated `&nbsp` (missing semicolon) while leaving query params like `&nbsp=1` untouched.
        if decoded.is_none()
            && bytes
                .get(amp + 1..amp + 5)
                .map(|slice| slice.eq_ignore_ascii_case(b"nbsp"))
                .unwrap_or(false)
            && bytes.get(amp + 5) != Some(&b'=')
        {
            decoded = Some(' ');
            next_pos = amp + 5;
        }

        if let Some(ch) = decoded {
            out.push(ch);
            pos = next_pos;
        } else {
            out.push('&');
            pos = amp + 1;
        }
    }

    out.push_str(&input[pos..]);
    out
}

fn decode_entity_token(token: &str) -> Option<char> {
    if token.is_empty() {
        return None;
    }
    if let Some(rest) = token.strip_prefix('#') {
        if rest.is_empty() {
            return None;
        }
        let code = if let Some(hex) = rest.strip_prefix('x').or_else(|| rest.strip_prefix('X')) {
            if hex.is_empty() || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
                return None;
            }
            u32::from_str_radix(hex, 16).ok()?
        } else {
            if !rest.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            rest.parse::<u32>().ok()?
        };
        if code == 0 {
            return None;
        }
        if matches!(
            code,
            0x00A0 | 0x2002..=0x200A | 0x202F | 0x205F | 0x3000
        ) {
            return Some(' ');
        }
        return char::from_u32(code);
    }

    match token {
        "amp" | "AMP" => Some('&'),
        "lt" | "LT" => Some('<'),
        "gt" | "GT" => Some('>'),
        "quot" | "QUOT" => Some('"'),
        "apos" | "APOS" => Some('\''),
        "nbsp" | "NBSP" | "Nbsp" | "ensp" | "emsp" | "thinsp" | "hairsp" | "numsp" => Some(' '),
        "shy" => Some('\u{00AD}'),
        "zwnj" => Some('\u{200C}'),
        "zwj" => Some('\u{200D}'),
        "ZeroWidthSpace" | "zerowidthspace" => Some('\u{200B}'),
        "ndash" => Some('–'),
        "mdash" => Some('—'),
        "hellip" => Some('…'),
        "middot" => Some('·'),
        "bull" => Some('•'),
        "lsquo" => Some('‘'),
        "rsquo" => Some('’'),
        "ldquo" => Some('“'),
        "rdquo" => Some('”'),
        "laquo" => Some('«'),
        "raquo" => Some('»'),
        "times" => Some('×'),
        "deg" => Some('°'),
        "plusmn" => Some('±'),
        "copy" | "COPY" => Some('©'),
        "reg" | "REG" => Some('®'),
        "trade" | "TRADE" => Some('™'),
        "eacute" => Some('é'),
        "Eacute" => Some('É'),
        "egrave" => Some('è'),
        "Egrave" => Some('È'),
        "aacute" => Some('á'),
        "Aacute" => Some('Á'),
        "oacute" => Some('ó'),
        "Oacute" => Some('Ó'),
        "uacute" => Some('ú'),
        "Uacute" => Some('Ú'),
        "uuml" => Some('ü'),
        "Uuml" => Some('Ü'),
        "ouml" => Some('ö'),
        "Ouml" => Some('Ö'),
        "auml" => Some('ä'),
        "Auml" => Some('Ä'),
        "ntilde" => Some('ñ'),
        "Ntilde" => Some('Ñ'),
        "ccedil" => Some('ç'),
        "Ccedil" => Some('Ç'),
        "szlig" => Some('ß'),
        "oslash" => Some('ø'),
        "Oslash" => Some('Ø'),
        "aring" => Some('å'),
        "Aring" => Some('Å'),
        "aelig" => Some('æ'),
        "AElig" => Some('Æ'),
        _ => None,
    }
}

fn is_invisible_format_char(c: char) -> bool {
    matches!(
        c,
        '\u{00AD}'
            | '\u{200B}'
            | '\u{200C}'
            | '\u{200D}'
            | '\u{200E}'
            | '\u{200F}'
            | '\u{2060}'
            | '\u{FEFF}'
    ) || (c.is_control() && !c.is_whitespace())
}

fn normalize_whitespace(input: &str) -> String {
    let decoded = decode_html_entities(input);
    let cleaned: String = decoded
        .chars()
        .filter(|&c| !is_invisible_format_char(c))
        .collect();
    cleaned.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn is_badge_separator(c: char) -> bool {
    matches!(
        c,
        '|' | '·' | '•' | '・' | '/' | '\\' | '-' | '–' | '—' | ':' | '：' | ',' | '，' | ';' | '；'
    )
}

fn clean_badge_segment(seg: &str) -> String {
    let trimmed = seg
        .trim()
        .trim_matches(|c: char| c.is_whitespace() || is_badge_separator(c))
        .trim();
    if trimmed.is_empty() || !trimmed.chars().any(|c| c.is_alphanumeric()) {
        String::new()
    } else {
        trimmed.to_string()
    }
}

fn clean_pipe_badge_part(raw: &str) -> String {
    if raw.contains('|') {
        let mut parts: Vec<String> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        for seg in raw.split('|') {
            let cleaned = clean_badge_segment(seg);
            if !cleaned.is_empty() && seen.insert(cleaned.to_ascii_lowercase()) {
                parts.push(cleaned);
            }
        }
        return parts.join("|");
    }
    clean_badge_segment(raw)
}

fn clean_badge_text(raw: &str) -> String {
    let normalized = normalize_whitespace(raw);
    if normalized.is_empty() {
        return String::new();
    }

    if normalized.contains('·') || normalized.contains('•') || normalized.contains('・') {
        let mut dot_parts: Vec<String> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        for part in normalized.split(|c| matches!(c, '·' | '•' | '・')) {
            let cleaned = clean_pipe_badge_part(part);
            if !cleaned.is_empty() && seen.insert(cleaned.to_ascii_lowercase()) {
                dot_parts.push(cleaned);
            }
        }
        return dot_parts.join(" · ");
    }

    clean_pipe_badge_part(&normalized)
}

fn join_clean_badges<I>(parts: I) -> String
where
    I: IntoIterator<Item = String>,
{
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for raw in parts {
        let cleaned = clean_badge_text(&raw);
        if !cleaned.is_empty() && seen.insert(cleaned.to_ascii_lowercase()) {
            out.push(cleaned);
        }
    }
    out.join(" · ")
}

fn clean_artist_name(raw: &str) -> String {
    let mut s = normalize_whitespace(raw);
    if s.is_empty() {
        return String::new();
    }

    for prefix in [
        "歌手：", "歌手:", "艺人：", "艺人:", "艺术家：", "艺术家:", "演唱：", "演唱:",
        "演奏：", "演奏:", "作曲：", "作曲:",
    ] {
        if let Some(rest) = s.strip_prefix(prefix) {
            s = rest.trim().to_string();
            break;
        }
    }
    if s.len() >= 7 && s.is_char_boundary(6) && s[..6].eq_ignore_ascii_case("artist") {
        let after = &s[6..];
        if let Some(rest) = after.strip_prefix(':').or_else(|| after.strip_prefix('：')) {
            s = rest.trim().to_string();
        }
    }

    let trimmed = s
        .trim_matches(|c: char| c.is_whitespace() || is_badge_separator(c))
        .trim();
    if trimmed.is_empty() || !trimmed.chars().any(|c| c.is_alphanumeric()) {
        String::new()
    } else {
        trimmed.to_string()
    }
}

fn clean_filter_title(input: &str) -> String {
    normalize_whitespace(input)
        .trim_end_matches(|c| c == ':' || c == '：')
        .trim()
        .to_string()
}

fn parse_first_u32(input: &str) -> Option<u32> {
    let digits: String = input
        .chars()
        .skip_while(|c| !c.is_ascii_digit())
        .take_while(|c| c.is_ascii_digit())
        .collect();
    if digits.is_empty() {
        None
    } else {
        digits.parse().ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_local_album(
        id: &str,
        title: &str,
        artist: &str,
        format_badge: &str,
        sample_rate: u32,
        bit_depth: u16,
    ) -> LocalAlbum {
        LocalAlbum {
            id: id.to_string(),
            title: title.to_string(),
            artist: artist.to_string(),
            format_badge: format_badge.to_string(),
            sample_rate,
            bit_depth,
            cover_path: None,
            cover_updated_at: 0,
            folder_path: format!("/storage/emulated/0/Music/{id}"),
            track_count: 10,
            total_duration_secs: 2400.0,
            is_favorite: false,
            added_at: 0,
        }
    }

    #[test]
    fn decode_html_entities_handles_double_encoded_korean_and_named() {
        assert_eq!(decode_html_entities("&amp;#50924;&amp;#46356;"), "웬디");
        assert_eq!(
            decode_html_entities("WENDY - &#50924;&#46356; - Cerulean Verge"),
            "WENDY - 웬디 - Cerulean Verge"
        );
        assert_eq!(decode_html_entities("&amp;#xC6EC;&amp;#xB514;"), "웬디");
        assert_eq!(
            decode_html_entities("R&amp;B &lt;Live&gt; &quot;Night&#39;s&quot;&nbsp;2025"),
            "R&B <Live> \"Night's\" 2025"
        );
    }

    #[test]
    fn parse_live_hires_p_more_selecttab_and_three_row_dl_filters() {
        let rules = SiteRules::default_rules();
        let html = r#"<!doctype html>
        <html><body>
          <div class="classnav"><div class="sxcon"><div class="search-by">
            <dl><dd>
              <a href="/hires/?keyworks=%E5%8F%A4%E5%85%B8%E4%B9%90">古典乐 (49682)</a>
              <a href="/hires/?keyworks=%E7%88%B5%E5%A3%AB%E4%B9%90" class="selecttab">爵士乐 (10776)</a>
            </dd></dl>
            <dl><dd>
              <a href="/hires/?keyworks=%E5%86%85%E5%9C%B0">内地 (24555)</a>
              <a href="/hires/?keyworks=%E6%AC%A7%E7%BE%8E">欧美 (29397)</a>
            </dd></dl>
            <dl><dd>
              <a href="/hires/?keyworks=FLAC">FLAC (62242)</a>
              <a href="/hires/?keyworks=DSD64">DSD64 (21682)</a>
            </dd></dl>
          </div></div></div>
          <div class="tuijian_row">
            <a class="tuijian_item img-badge-box" href="/show/?id=114212">
              <img class="imgin" src="/uploads/jazz.jpg" />
              <div class="zhuanji_title">More Than You Know</div>
              <div class="zhuanji_zz">Alice Carreri</div>
              <div class="felx_b"><div class="buhuanhang"><span class="bm">FLAC|44.1kHz/24bit</span></div></div>
            </a>
          </div>
          <p class="more">
            <a href="/hires/?keyworks=%E7%88%B5%E5%A3%AB%E4%B9%90&amp;nextid=114212&amp;turn=1&amp;sig=abc123">加载下一页</a>
          </p>
        </body></html>"#;

        let page = parse_catalog_page(
            CatalogSection::Hires,
            html,
            "https://hr.cnhifi.net/hires/",
            &rules,
            false,
        )
        .unwrap();
        assert_eq!(page.filter_groups.len(), 3);
        assert_eq!(page.filter_groups[0].title, "流派");
        assert_eq!(page.filter_groups[1].title, "地区");
        assert_eq!(page.filter_groups[2].title, "规格");
        assert!(page.filter_groups[0].options[1].active);
        assert_eq!(
            page.next_cursor_url.as_deref(),
            Some("https://hr.cnhifi.net/hires/?keyworks=%E7%88%B5%E5%A3%AB%E4%B9%90&nextid=114212&turn=1&sig=abc123")
        );
    }

    #[test]
    fn annotate_local_status_marks_owned_and_master_upgrades_accurately() {
        let local_albums = vec![
            make_local_album(
                "l1",
                "Kind of Blue",
                "Miles Davis",
                "FLAC 16bit/44.1kHz",
                44_100,
                16,
            ),
            make_local_album(
                "l2",
                "Cerulean Verge",
                "WENDY",
                "FLAC 24bit/96kHz",
                96_000,
                24,
            ),
            make_local_album(
                "l3",
                "Greatest Hits",
                "Queen",
                "FLAC 16bit/44.1kHz",
                44_100,
                16,
            ),
            make_local_album(
                "l4",
                "Night Train",
                "Oscar Peterson Trio",
                "DSD64",
                2_822_400,
                1,
            ),
        ];

        let mut page = CatalogPage {
            section: CatalogSection::Hires,
            items: vec![
                // Local 16/44.1 vs Online DSD64 -> owned + upgrade
                AlbumCard {
                    id: "c1".to_string(),
                    title: "Kind of Blue (SACD ISO)".to_string(),
                    artist: "Miles Davis".to_string(),
                    cover_url: String::new(),
                    format_badge: "DSD64".to_string(),
                    is_hires: true,
                    is_vip_exclusive: false,
                    is_free: false,
                    update_date: None,
                    detail_url: String::new(),
                    owned_in_local: false,
                    upgrade_available: false,
                    local_format_badge: None,
                },
                // Local 24/96 vs Online 24/96 -> owned, NOT upgrade
                AlbumCard {
                    id: "c2".to_string(),
                    title: "WENDY - 웬디 - Cerulean Verge".to_string(),
                    artist: "웬디 (WENDY)".to_string(),
                    cover_url: String::new(),
                    format_badge: "FLAC 24bit/96kHz".to_string(),
                    is_hires: true,
                    is_vip_exclusive: false,
                    is_free: false,
                    update_date: None,
                    detail_url: String::new(),
                    owned_in_local: false,
                    upgrade_available: false,
                    local_format_badge: None,
                },
                // Different artist with same generic title -> NOT owned
                AlbumCard {
                    id: "c3".to_string(),
                    title: "Greatest Hits".to_string(),
                    artist: "Eagles".to_string(),
                    cover_url: String::new(),
                    format_badge: "FLAC 24bit/192kHz".to_string(),
                    is_hires: true,
                    is_vip_exclusive: false,
                    is_free: false,
                    update_date: None,
                    detail_url: String::new(),
                    owned_in_local: false,
                    upgrade_available: false,
                    local_format_badge: None,
                },
                // Local DSD64 vs Online DSD128 -> owned + upgrade
                AlbumCard {
                    id: "c4".to_string(),
                    title: "Night Train".to_string(),
                    artist: "Oscar Peterson Trio".to_string(),
                    cover_url: String::new(),
                    format_badge: "DSD128".to_string(),
                    is_hires: true,
                    is_vip_exclusive: false,
                    is_free: false,
                    update_date: None,
                    detail_url: String::new(),
                    owned_in_local: false,
                    upgrade_available: false,
                    local_format_badge: None,
                },
                // Local 16/44.1 vs Online 24/96 -> owned + upgrade
                AlbumCard {
                    id: "c5".to_string(),
                    title: "Kind of Blue".to_string(),
                    artist: "Miles Davis".to_string(),
                    cover_url: String::new(),
                    format_badge: "FLAC 24bit/96kHz".to_string(),
                    is_hires: true,
                    is_vip_exclusive: false,
                    is_free: false,
                    update_date: None,
                    detail_url: String::new(),
                    owned_in_local: false,
                    upgrade_available: false,
                    local_format_badge: None,
                },
            ],
            latest_groups: Vec::new(),
            labels: Vec::new(),
            filter_groups: Vec::new(),
            artist_summary: None,
            next_cursor_url: None,
            fetched_at: 0,
            from_cache: false,
        };

        annotate_local_status(&mut page, &local_albums);

        assert!(page.items[0].owned_in_local);
        assert!(page.items[0].upgrade_available);
        assert_eq!(
            page.items[0].local_format_badge.as_deref(),
            Some("FLAC 16bit/44.1kHz")
        );

        assert!(page.items[1].owned_in_local);
        assert!(!page.items[1].upgrade_available);
        assert_eq!(
            page.items[1].local_format_badge.as_deref(),
            Some("FLAC 24bit/96kHz")
        );

        assert!(!page.items[2].owned_in_local);
        assert!(!page.items[2].upgrade_available);
        assert_eq!(page.items[2].local_format_badge, None);

        assert!(page.items[3].owned_in_local);
        assert!(page.items[3].upgrade_available);
        assert_eq!(page.items[3].local_format_badge.as_deref(), Some("DSD64"));

        assert!(page.items[4].owned_in_local);
        assert!(page.items[4].upgrade_available);

        let mut detail = AlbumDetail {
            id: "d1".to_string(),
            title: "Kind of Blue".to_string(),
            artist: "Miles Davis".to_string(),
            format_spec: "DSD128 · 1bit/5.6MHz".to_string(),
            ..Default::default()
        };
        annotate_album_detail_local_status(&mut detail, &local_albums);
        assert!(detail.owned_in_local);
        assert!(detail.upgrade_available);
        assert_eq!(
            detail.local_format_badge.as_deref(),
            Some("FLAC 16bit/44.1kHz")
        );
    }

    #[test]
    fn unified_ownership_matcher_strips_brackets_sacd_artist_prefix_and_matches_catalog_and_detail() {
        let local_albums = vec![
            make_local_album(
                "loc_jay",
                "范特西 [FLAC 16-44.1]",
                "周杰伦",
                "FLAC 16bit/44.1kHz",
                44_100,
                16,
            ),
            make_local_album(
                "loc_jacky",
                "吻别",
                "张学友",
                "FLAC 24bit/96kHz",
                96_000,
                24,
            ),
        ];

        assert_eq!(
            normalize_album_match_pair("周杰伦 (Jay Chou)", "【Hi-Res】周杰伦 - 范特西 [FLAC 24-48] (SACD)").1,
            "范特西"
        );
        assert_eq!(
            normalize_album_match_pair("张学友", "【头版日压】张学友《吻别》(UHQCD)").1,
            "吻别"
        );

        let mut page = CatalogPage {
            section: CatalogSection::Hires,
            items: vec![
                AlbumCard {
                    id: "jay_card".to_string(),
                    title: "【Hi-Res】周杰伦 - 范特西 [FLAC 24-48] (头版)".to_string(),
                    artist: "周杰伦 (Jay Chou)".to_string(),
                    format_badge: "FLAC 24-48".to_string(),
                    is_hires: true,
                    ..Default::default()
                },
                AlbumCard {
                    id: "jacky_card".to_string(),
                    title: "【首版】张学友《吻别》(SACD)".to_string(),
                    artist: "张学友".to_string(),
                    format_badge: "DSD64".to_string(),
                    is_hires: true,
                    ..Default::default()
                },
            ],
            latest_groups: vec![LatestDayGroup {
                date: "2026-12-26".to_string(),
                summary: "今日更新".to_string(),
                items: vec![AlbumCard {
                    id: "jay_latest".to_string(),
                    title: "周杰伦 - 范特西 [FLAC 24-48]".to_string(),
                    artist: "华语流行 / FLAC 24bit/48kHz".to_string(),
                    format_badge: "FLAC".to_string(),
                    is_hires: true,
                    ..Default::default()
                }],
            }],
            labels: Vec::new(),
            filter_groups: Vec::new(),
            artist_summary: None,
            next_cursor_url: None,
            fetched_at: 0,
            from_cache: false,
        };
        annotate_local_status(&mut page, &local_albums);

        assert!(page.items[0].owned_in_local);
        assert!(page.items[0].upgrade_available);
        assert_eq!(
            page.items[0].local_format_badge.as_deref(),
            Some("FLAC 16bit/44.1kHz")
        );

        assert!(page.items[1].owned_in_local);
        assert!(page.items[1].upgrade_available);
        assert_eq!(
            page.items[1].local_format_badge.as_deref(),
            Some("FLAC 24bit/96kHz")
        );

        assert!(page.latest_groups[0].items[0].owned_in_local);
        assert!(page.latest_groups[0].items[0].upgrade_available);

        // Verify AlbumDetail receives identical ownership & upgrade flags even when format_spec is just "FLAC"
        let mut detail_jay = AlbumDetail {
            id: "jay_card".to_string(),
            title: "【Hi-Res】周杰伦 - 范特西 [FLAC 24-48] (头版)".to_string(),
            artist: "周杰伦".to_string(),
            format_spec: "FLAC".to_string(),
            specs: vec![("采样率".to_string(), "24bit / 48kHz".to_string())],
            ..Default::default()
        };
        annotate_album_detail_local_status(&mut detail_jay, &local_albums);
        assert_eq!(detail_jay.owned_in_local, page.items[0].owned_in_local);
        assert_eq!(detail_jay.upgrade_available, page.items[0].upgrade_available);
        assert_eq!(detail_jay.local_format_badge, page.items[0].local_format_badge);
    }

    #[test]
    fn detail_audition_tracks_resolve_relative_urls_to_streamable_https() {
        let rules = SiteRules::default_rules();
        let html = r#"<!doctype html>
        <html><body>
          <img class="detailsimg" src="/uploads/covers/fantasy.jpg" />
          <div class="details_xx1">
            <div class="details_name">【Hi-Res】周杰伦 - 范特西 [FLAC 24-48]</div>
            <div class="from"><a href="/search/?key=jay"><span class="lanse">周杰伦</span></a></div>
            <div class="biaoshi"><span class="lanse">FLAC 24bit/48kHz</span></div>
          </div>
          <script id="album-audio">
            [
              {"title": "01. 爱在西元前", "url": "/uploads/audition/01 爱在西元前.flac", "cover": "/uploads/covers/t1.jpg"},
              {"name": "02. 爸我回来了", "src": "\/audition.php?id=114212&amp;track=2",},
            ]
          </script>
          <audio src="//hr.cnhifi.net/uploads/audition/03_simple_love.mp3" data-title="03. 简单爱"></audio>
          <div data-audio="http://hr.cnhifi.net/uploads/audition/04_ninja.mp3" data-title="04. 忍者"></div>
        </body></html>"#;

        // Even if detail_url is passed as a relative path `/show/?id=114212`, all audition URLs must be full HTTPS
        let detail = parse_album_detail("114212", html, "/show/?id=114212", &rules).unwrap();
        assert_eq!(
            detail.cover_url,
            "https://hr.cnhifi.net/uploads/covers/fantasy.jpg"
        );
        assert_eq!(detail.audition_tracks.len(), 4);
        assert_eq!(
            detail.audition_tracks[0].url,
            "https://hr.cnhifi.net/uploads/audition/01%20%E7%88%B1%E5%9C%A8%E8%A5%BF%E5%85%83%E5%89%8D.flac"
        );
        assert_eq!(
            detail.audition_tracks[0].cover_url.as_deref(),
            Some("https://hr.cnhifi.net/uploads/covers/t1.jpg")
        );
        assert_eq!(
            detail.audition_tracks[1].url,
            "https://hr.cnhifi.net/audition.php?id=114212&track=2"
        );
        assert_eq!(
            detail.audition_tracks[1].cover_url.as_deref(),
            Some("https://hr.cnhifi.net/uploads/covers/fantasy.jpg")
        );
        assert_eq!(
            detail.audition_tracks[2].url,
            "https://hr.cnhifi.net/uploads/audition/03_simple_love.mp3"
        );
        assert_eq!(
            detail.audition_tracks[3].url,
            "https://hr.cnhifi.net/uploads/audition/04_ninja.mp3"
        );
        assert!(detail
            .audition_tracks
            .iter()
            .all(|t| t.url.starts_with("https://hr.cnhifi.net/")));
    }

    #[test]
    fn parse_unzip_password_extracts_from_neirong_html_tags_entities_and_tables() {
        let rules = SiteRules::default_rules();

        let html_inline = r#"<!doctype html><html><body>
          <div id="neirong">
            <p>专辑简介：母带级无损</p>
            <div>解压密码&nbsp;：&nbsp;<b><span style="color:#d00">&quot;hr.cnhifi.net&quot;</span></b><br/>温馨提示：请使用 7-Zip</div>
          </div>
        </body></html>"#;
        let doc1 = Html::parse_document(html_inline);
        assert_eq!(
            parse_unzip_password(&doc1, &rules).as_deref(),
            Some("hr.cnhifi.net")
        );

        let html_table = r#"<!doctype html><html><body>
          <div id="neirong">
            <table>
              <tr><td>解压密码</td><td><code>Pass@2026&#33;</code></td></tr>
            </table>
          </div>
        </body></html>"#;
        let doc2 = Html::parse_document(html_table);
        assert_eq!(
            parse_unzip_password(&doc2, &rules).as_deref(),
            Some("Pass@2026!")
        );

        let html_none_placeholder = r#"<!doctype html><html><body>
          <div id="neirong"><p>解压密码：无</p></div>
        </body></html>"#;
        let doc3 = Html::parse_document(html_none_placeholder);
        assert_eq!(parse_unzip_password(&doc3, &rules), None);
    }

    #[test]
    fn hardened_cleanup_handles_nbsp_double_entities_empty_badges_artists_and_tracklists() {
        let rules = SiteRules::default_rules();

        // Double/triple-encoded entities, numeric NBSP, zero-width chars, and unterminated &nbsp
        assert_eq!(
            normalize_whitespace("&amp;amp;nbsp;Miles&nbspDavis&#160;\u{200B}&amp;nbsp;"),
            "Miles Davis"
        );
        assert_eq!(
            clean_badge_text("  &nbsp; · &amp;nbsp; | - \u{200B} "),
            ""
        );
        assert_eq!(
            clean_badge_text(" | &nbsp; FLAC | &amp;nbsp; | 24bit/96kHz | FLAC "),
            "FLAC|24bit/96kHz"
        );
        assert_eq!(
            clean_artist_name("歌手：&nbsp;R&amp;amp;B&amp;nbsp;Ren&eacute;e &nbsp; - "),
            "R&B Renée"
        );

        let catalog_html = r#"<!doctype html><html><body>
          <div class="tuijian_row">
            <a class="tuijian_item img-badge-box" href="/show/?id=5001">
              <img class="imgin" src="/uploads/c1.jpg" />
              <div class="zhuanji_title">Kind&amp;nbsp;of&nbsp;Blue</div>
              <div class="zhuanji_zz">&nbsp; - &amp;nbsp;Miles&amp;nbsp;Davis &nbsp;</div>
              <div class="felx_b"><div class="buhuanhang">
                <span class="bm">&nbsp;</span>
                <span class="bm">FLAC | &amp;nbsp; | 96kHz/24bit</span>
                <span class="bm"> · </span>
              </div></div>
            </a>
            <a class="tuijian_item img-badge-box" href="/show/?id=5002">
              <img class="imgin" src="/uploads/c2.jpg" />
              <div class="zhuanji_title">Empty Badge Album</div>
              <div class="zhuanji_zz">&amp;nbsp;&#160;</div>
              <div class="felx_b"><div class="buhuanhang">
                <span class="bm">&nbsp;&amp;nbsp; - · |</span>
              </div></div>
            </a>
          </div>
        </body></html>"#;

        let page = parse_catalog_page(
            CatalogSection::Hires,
            catalog_html,
            "https://hr.cnhifi.net/hires/",
            &rules,
            false,
        )
        .unwrap();
        assert_eq!(page.items.len(), 2);
        assert_eq!(page.items[0].title, "Kind of Blue");
        assert_eq!(page.items[0].artist, "Miles Davis");
        assert_eq!(page.items[0].format_badge, "FLAC|96kHz/24bit");
        assert_eq!(page.items[1].artist, "");
        assert_eq!(page.items[1].format_badge, "");

        let tracklist_text = "\
            曲目列表：\n\
            01.&nbsp;So&amp;nbsp;What&nbsp;( 09:22 )\n\
            02.&amp;nbsp;R&amp;amp;B&amp;#160;Night - 04：15\n\
            03. &amp;#50924;&amp;#46356; - Like Water\u{200B}\n\
            04. &nbsp; &amp;nbsp;\n\
            05. &nbsp; —— \n\
            ······\n\
        ";
        let tracks = extract_tracklist_from_description(tracklist_text);
        assert_eq!(
            tracks,
            vec![
                "So What".to_string(),
                "R&B Night".to_string(),
                "웬디 - Like Water".to_string(),
            ]
        );
    }
}
