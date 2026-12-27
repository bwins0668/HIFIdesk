use std::collections::HashSet;

use chrono::Utc;
use regex::Regex;
use scraper::{CaseSensitivity, ElementRef, Html, Node, Selector};
use url::Url;

use crate::error::AppResult;
use crate::models::{
    AlbumCard, AlbumDetail, ArtistSummary, AuditionTrack, CatalogPage, CatalogSection,
    DownloadLink, FilterGroup, FilterOption, LabelCard, LatestDayGroup, NewReleaseNotice,
};
use crate::site::SiteRules;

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

const FALLBACK_NEXT_CURSOR_SELECTOR: &str =
    "p.more > a, div.nextbutton.more > a, div.nextbutton > a, .more > a[href*='nextid='], a[href*='nextid='][href*='sig=']";

/// Parse server-signed next page cursor URL verbatim from `p.more > a` or `div.nextbutton.more > a`.
fn parse_next_cursor_url(doc: &Html, page_url: &str, rules: &SiteRules) -> Option<String> {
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
/// (`keyworks` on `/hires/` and `/class/` region, literal typo `keyvorks` on `/class/` format).
fn parse_filter_groups(doc: &Html, page_url: &str, rules: &SiteRules) -> Vec<FilterGroup> {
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

    let fallback_param = inferred_param_name
        .unwrap_or_else(|| rules.query_params.hires_filter_param.clone());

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
        .map(|el| normalize_whitespace(&collect_text(el)))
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
                if text.is_empty() { None } else { Some(text) }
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
                .cloned()
                .or_else(|| {
                    if group_heading.is_empty() {
                        None
                    } else {
                        Some(group_heading)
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
    let id = extract_album_id(&detail_url, rules)
        .or_else(|| extract_album_id(href, rules))?;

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
        .map(|el| normalize_whitespace(&collect_text(el)))
        .unwrap_or_default();

    let mut format_badge = format_sel
        .as_ref()
        .map(|s| {
            anchor
                .select(s)
                .map(|el| normalize_whitespace(&collect_text(el)))
                .filter(|t| !t.is_empty())
                .collect::<Vec<_>>()
                .join(" · ")
        })
        .unwrap_or_default();

    if format_badge.is_empty() {
        if let Some(fb) = fallback_format {
            format_badge = fb.to_string();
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
                    .map(|el| normalize_whitespace(&collect_text(el)))
                    .unwrap_or_default();

                let format_badge = fmt_re
                    .as_ref()
                    .and_then(|re| re.find(&desc_text))
                    .map(|m| m.as_str().to_string())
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

/// Parse `/show/?id=<OPAQUE_ID>` album detail HTML into `AlbumDetail`.
pub fn parse_album_detail(
    album_id: &str,
    html: &str,
    detail_url: &str,
    rules: &SiteRules,
) -> AppResult<AlbumDetail> {
    let doc = Html::parse_document(html);

    let cover_url = Selector::parse(&rules.detail.cover_selector)
        .ok()
        .and_then(|s| doc.select(&s).next())
        .and_then(extract_img_src)
        .map(|src| rules.absolute_url(&src, Some(detail_url)))
        .unwrap_or_default();

    let title = Selector::parse(&rules.detail.title_selector)
        .ok()
        .and_then(|s| doc.select(&s).next())
        .map(|el| extract_title_and_badges(el, rules).0)
        .unwrap_or_default();

    let artist = Selector::parse(&rules.detail.artist_selector)
        .ok()
        .and_then(|s| doc.select(&s).next())
        .map(|el| normalize_whitespace(&collect_text(el)))
        .unwrap_or_default();

    let format_spec = Selector::parse(&rules.detail.format_spec_selector)
        .ok()
        .map(|s| {
            doc.select(&s)
                .map(|el| normalize_whitespace(&collect_text(el)))
                .filter(|t| !t.is_empty())
                .collect::<Vec<_>>()
                .join(" · ")
        })
        .unwrap_or_default();

    let price_text = Selector::parse(&rules.detail.price_selector)
        .ok()
        .and_then(|s| doc.select(&s).next())
        .map(|el| normalize_whitespace(&collect_text(el)))
        .filter(|s| !s.is_empty());

    let specs = parse_detail_specs(&doc, rules);

    let audition_tracks =
        extract_page_audition_tracks(&doc, html, detail_url, &artist, &cover_url, rules);

    let (description_html, description_text) = parse_detail_description(&doc, rules);
    let tracklist = extract_tracklist_from_description(&description_text);
    let download_links = parse_download_links(&doc, detail_url, rules);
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
        detail_url: detail_url.to_string(),
        tracklist,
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
        Some(default_cover.to_string())
    };

    let push_track = |tracks: &mut Vec<AuditionTrack>,
                      seen_urls: &mut HashSet<String>,
                      raw_url: &str,
                      raw_title: Option<String>,
                      raw_artist: Option<String>,
                      raw_cover: Option<String>| {
        let trimmed = raw_url.trim();
        if trimmed.is_empty()
            || trimmed == "#"
            || trimmed.starts_with("javascript:")
            || trimmed.starts_with("data:")
        {
            return;
        }
        let abs_url = rules.absolute_url(trimmed, Some(detail_url));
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
            .map(|s| normalize_whitespace(&s))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| default_artist.to_string());
        let cover_url = raw_cover
            .map(|c| rules.absolute_url(&c, Some(detail_url)))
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
            for t in parse_audition_tracks_with_base(&raw, detail_url, default_artist, default_cover, rules) {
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
            r#"(?i)['"]((?:https?:)?//[^'"\s<>]+?\.(?:mp3|m4a|wav|flac|ogg|aac)(?:\?[^'"\s<>]*)?|/[^'"\s<>]+?\.(?:mp3|m4a|wav|flac|ogg|aac)(?:\?[^'"\s<>]*)?)['"]"#,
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

    // 5. Fallback: scan raw HTML for direct audio file links in href/src attributes (e.g. NetEase / CDN mp3)
    if tracks.is_empty() {
        if let Ok(url_re) = Regex::new(
            r#"(?i)(?:src|href|data-src|data-url)\s*=\s*['"]((?:https?:)?//[^'"\s<>]+?\.(?:mp3|m4a|wav|flac|ogg|aac)(?:\?[^'"\s<>]*)?|/[^'"\s<>]+?\.(?:mp3|m4a|wav|flac|ogg|aac)(?:\?[^'"\s<>]*)?)['"]"#,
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
    if stem.is_empty() || stem.chars().all(|c| c.is_ascii_hexdigit() || c == '_' || c == '-') {
        return None;
    }
    Some(stem.to_string())
}

fn unescape_js_str(raw: &str) -> String {
    raw.replace(r"\/", "/")
        .replace(r#"\""#, "\"")
        .replace(r"\'", "'")
        .trim()
        .to_string()
}

/// Resilient parser for `script#album-audio` supporting APlayer JSON arrays, single objects,
/// or wrapped objects (`{"audio": [...]}`, `{"tracks": [...]}`, `{"list": [...]}`).
pub fn parse_audition_tracks(
    raw_script: &str,
    default_artist: &str,
    default_cover: &str,
    rules: &SiteRules,
) -> Vec<AuditionTrack> {
    parse_audition_tracks_with_base(raw_script, &rules.base_url, default_artist, default_cover, rules)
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

    let json_slice = extract_json_payload(trimmed);
    let Ok(val) = serde_json::from_str::<serde_json::Value>(json_slice) else {
        return Vec::new();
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
        let raw_url = first_json_str(obj, &["url", "src", "audio", "mp3", "file"])
            .unwrap_or_default();
        if raw_url.is_empty() {
            continue;
        }
        let url = rules.absolute_url(&raw_url, Some(base_url));

        let title = first_json_str(obj, &["title", "name", "song"])
            .map(|s| normalize_whitespace(&s))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| format!("试听曲目 {}", idx + 1));

        let artist = first_json_str(obj, &["artist", "author", "singer"])
            .map(|s| normalize_whitespace(&s))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| normalize_whitespace(default_artist));

        let cover_url = first_json_str(obj, &["cover", "pic", "coverUrl", "cover_url", "poster"])
            .map(|c| rules.absolute_url(&c, Some(base_url)))
            .filter(|s| !s.is_empty())
            .or_else(|| {
                if default_cover.trim().is_empty() {
                    None
                } else {
                    Some(default_cover.to_string())
                }
            });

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
/// Recognizes numbered tracklist patterns (`01. Title`, `1、Title`, `01 - Title`, `Track 01`,
/// `1-01 Title`, `[01] Title`, multi-disc `CD1`/`Disc 1` headers) and filters out metadata,
/// copyright notices, audio spec lines, and download instructions.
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
    let trailing_duration_re =
        Regex::new(r"(?:\s*[-–—/|·]?\s*[\[\(（]?\b\d{1,2}:\d{2}(?::\d{2})?[\]\)）]?)+$").ok();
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
    line.chars()
        .all(|c| matches!(c, '-' | '=' | '_' | '*' | '~' | '—' | '─' | '·' | ' '))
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

    // URLs, pan links, legal/copyright/VIP boilerplate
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

    // Label: Value metadata prefixes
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

    // Pure technical spec lines without track titles (e.g. "FLAC 24bit/96kHz 1.85GB")
    let has_spec_unit = lower.contains("khz")
        || lower.contains("24bit")
        || lower.contains("16bit")
        || lower.contains("dsd64")
        || lower.contains("dsd128")
        || lower.contains("dsd256")
        || lower.contains("kbps");
    if has_spec_unit && line.chars().count() <= 45 {
        let has_track_num = line.chars().next().map(|c| c.is_ascii_digit()).unwrap_or(false)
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
        .trim_matches(|c| matches!(c, '-' | '–' | '—' | '|' | '/' | '·' | ' '))
        .trim()
        .to_string();

    let char_count = s.chars().count();
    if char_count == 0 || char_count > 160 {
        return None;
    }
    // Reject pure numbers/punctuation
    if s.chars().all(|c| c.is_ascii_digit() || c.is_ascii_punctuation() || c.is_whitespace()) {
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

    // Preserve structured table rows cleanly if `#neirong` contains a tracklist table.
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
                anchor.parent().and_then(ElementRef::wrap).and_then(|parent| {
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

fn parse_unzip_password(doc: &Html, rules: &SiteRules) -> Option<String> {
    if let Ok(input_sel) = Selector::parse(&rules.detail.unzip_password_input_selector) {
        if let Some(input) = doc.select(&input_sel).next() {
            if let Some(val) = input.value().attr("value") {
                let trimmed = val.trim();
                if !trimmed.is_empty() {
                    return Some(trimmed.to_string());
                }
            }
        }
    }

    let re = Regex::new(&rules.regexes.unzip_password_fallback).ok()?;
    if let Ok(title_sel) = Selector::parse(&rules.detail.download_title_selector) {
        for el in doc.select(&title_sel) {
            let text = normalize_whitespace(&collect_text(el));
            if let Some(cap) = re.captures(&text) {
                if let Some(m) = cap.get(1) {
                    let mut pwd = m
                        .as_str()
                        .trim()
                        .trim_end_matches(|c| {
                            matches!(c, '。' | ',' | '，' | ';' | '；' | '）' | '】' | '》' | '"')
                        });
                    if !pwd.contains('(') {
                        pwd = pwd.trim_end_matches(')');
                    }
                    if !pwd.contains('[') {
                        pwd = pwd.trim_end_matches(']');
                    }
                    if !pwd.is_empty() {
                        return Some(pwd.to_string());
                    }
                }
            }
        }
    }

    None
}

/// Compare fresh `/latest/` groups against previously seen album IDs and last-seen date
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
/// as well as decimal (`&#50924;`) and hexadecimal (`&#xC6EC;`) numeric character references.
/// Runs up to 2 passes so double-encoded entities like `&amp;#50924;&amp;#46356;` cleanly decode
/// to `웬디`.
pub fn decode_html_entities(input: &str) -> String {
    if !input.contains('&') {
        return input.to_string();
    }
    let first = decode_html_entities_once(input);
    if first.contains('&') {
        let second = decode_html_entities_once(&first);
        if second != first {
            return second;
        }
    }
    first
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
        let limit = (amp + 16).min(bytes.len());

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
        return char::from_u32(code);
    }

    match token {
        "amp" | "AMP" => Some('&'),
        "lt" | "LT" => Some('<'),
        "gt" | "GT" => Some('>'),
        "quot" | "QUOT" => Some('"'),
        "apos" | "APOS" => Some('\''),
        "nbsp" | "NBSP" => Some(' '),
        "ndash" => Some('–'),
        "mdash" => Some('—'),
        "hellip" => Some('…'),
        "middot" => Some('·'),
        "lsquo" => Some('‘'),
        "rsquo" => Some('’'),
        "ldquo" => Some('“'),
        "rdquo" => Some('”'),
        "copy" | "COPY" => Some('©'),
        _ => None,
    }
}

fn normalize_whitespace(input: &str) -> String {
    let decoded = decode_html_entities(input);
    decoded.split_whitespace().collect::<Vec<_>>().join(" ")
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
mod parser_extra_tests {
    use super::*;

    #[test]
    fn test_extract_tracklist_from_description_formats_and_filtering() {
        let desc = r#"
专辑名称：夜曲精选
发行公司：Deutsche Grammophon
发行时间：2023-05-12
音源格式：FLAC 24bit/96kHz
文件大小：1.85 GB
百度网盘：https://pan.baidu.com/s/1abc 提取码：8888
免责声明：版权归原唱片公司所有，仅供试听，24小时内删除。

CD1
01. Nocturne in B-flat minor, Op. 9 No. 1  05:32
02、夜曲 Op. 9 No. 2 (04:28)
03 - 渡口 [04:05]
Track 04: Hotel California - 06:30
1-05 月亮代表我的心.flac

Disc 2
[06] 莫扎特安魂曲
07) Canon in D 05:12
"#;
        let tracks = extract_tracklist_from_description(desc);
        assert_eq!(
            tracks,
            vec![
                "Nocturne in B-flat minor, Op. 9 No. 1",
                "夜曲 Op. 9 No. 2",
                "渡口",
                "Hotel California",
                "月亮代表我的心",
                "莫扎特安魂曲",
                "Canon in D",
            ]
        );
    }

    #[test]
    fn test_extract_page_audition_tracks_audio_tag_and_inline_js() {
        let rules = SiteRules::default_rules();
        let html = r#"<!doctype html>
        <html><body>
          <audio title="HTML5 试听"><source src="/media/sample_01.mp3" type="audio/mpeg" /></audio>
          <div class="aplayer" data-title="属性试听" data-mp3="/media/sample_02.m4a"></div>
          <script>
            const ap = new APlayer({
              audio: [
                { name: 'JS 内联试听', artist: 'Test Artist', url: '/media/sample_03.flac' }
              ]
            });
          </script>
        </body></html>"#;
        let doc = Html::parse_document(html);
        let tracks = extract_page_audition_tracks(
            &doc,
            html,
            "https://hr.cnhifi.net/show/?id=test1",
            "Default Artist",
            "https://hr.cnhifi.net/cover.jpg",
            &rules,
        );
        assert_eq!(tracks.len(), 3);
        assert_eq!(tracks[0].url, "https://hr.cnhifi.net/media/sample_01.mp3");
        assert_eq!(tracks[0].title, "HTML5 试听");
        assert_eq!(tracks[1].url, "https://hr.cnhifi.net/media/sample_02.m4a");
        assert_eq!(tracks[1].title, "属性试听");
        assert_eq!(tracks[2].url, "https://hr.cnhifi.net/media/sample_03.flac");
        assert_eq!(tracks[2].title, "JS 内联试听");
        assert_eq!(tracks[2].artist, "Test Artist");
    }
}
