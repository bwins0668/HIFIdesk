use std::collections::HashSet;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use regex::Regex;
use serde::{Deserialize, Serialize};
use tracing::{info, warn};

use crate::error::{AppError, AppResult};
use crate::models::{EnqueueTaskRequest, LocalAlbum};
use crate::pipeline::PipelineManager;
use crate::site::SiteService;

/// Tauri event name emitted for catalog batch-enqueue progress updates.
pub const CATALOG_BATCH_PROGRESS_EVENT: &str = "catalog:batch-progress";

/// Polite minimum interval between fresh network detail fetches to `hr.cnhifi.net`.
const POLITE_FETCH_INTERVAL: Duration = Duration::from_millis(1200);

/// Calls completing faster than this threshold came from `SiteService`'s in-memory detail cache
/// and do not require an inter-request network politeness sleep.
const FRESH_FETCH_THRESHOLD: Duration = Duration::from_millis(5);

/// Minimum score advantage required to classify an online release as a higher-spec upgrade
/// over an already-owned local edition.
const UPGRADE_SCORE_MARGIN: u32 = 40;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BatchEnqueueProgressEvent {
    pub running: bool,
    pub done: u32,
    pub total: u32,
    pub enqueued: u32,
    pub current_title: String,
    pub message: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BatchEnqueueResult {
    pub requested_count: u32,
    pub enqueued_count: u32,
    pub skipped_count: u32,
    pub failed_albums: Vec<String>,
    pub task_ids: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum LocalSpecMatchKind {
    NotOwned,
    AlreadyOwned,
    UpgradeAvailable,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalSpecMatchResult {
    pub kind: LocalSpecMatchKind,
    pub matched_album_id: Option<String>,
    pub local_spec_label: Option<String>,
    pub online_spec_score: u32,
    pub local_spec_score: u32,
}

fn re_dsd_tier() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)(?:^|[^a-z0-9])dsd\s*[-_/]?\s*(1024|512|256|128|64)(?:$|[^0-9])").ok()
    })
    .as_ref()
}

fn re_dsd_mhz() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?i)(?:^|[^0-9.])(24\.5\d*|22\.5\d*|22\.6\d*|12\.2\d*|11\.2\d*|11\.3\d*|6\.1\d*|5\.6\d*|3\.0\d*|2\.8\d*)\s*mhz(?:$|[^a-z0-9])",
        )
        .ok()
    })
    .as_ref()
}

fn re_bit_rate_pair() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?i)(?:^|[^0-9])(32|24|16)\s*(?:bit|位)?\s*[-_/]\s*(768|705\.6|384|352\.8|192|176\.4|96|88\.2|48|44\.1|44)(?:\s*k(?:hz)?)?(?:$|[^0-9.])",
        )
        .ok()
    })
    .as_ref()
}

fn re_bit_rate_space() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?i)(?:^|[^0-9])(32|24|16)\s+(768|705\.6|384|352\.8|192|176\.4|96|88\.2|48|44\.1)(?:$|[^0-9.])",
        )
        .ok()
    })
    .as_ref()
}

fn re_bits_explicit() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)(?:^|[^0-9])(32|24|16|1)\s*[-]?\s*(?:bit|位)(?:$|[^a-z0-9])").ok()
    })
    .as_ref()
}

fn re_khz_rate() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?i)(?:^|[^0-9.])(768|705\.6|384|352\.8|192|176\.4|96|88\.2|48|44\.1)\s*k(?:hz)?(?:$|[^a-z0-9])",
        )
        .ok()
    })
    .as_ref()
}

fn re_hz_rate() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?i)(?:^|[^0-9])(768000|705600|384000|352800|192000|176400|96000|88200|48000|44100)(?:\s*hz)?(?:$|[^0-9])",
        )
        .ok()
    })
    .as_ref()
}

fn re_kbps() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)(?:^|[^0-9])(?:\d{2,4}\s*kbps|(?:320|256|192|128)\s*k)(?:$|[^a-z0-9])")
            .ok()
    })
    .as_ref()
}

/// Normalize an album title for cross-catalog / local-library matching.
///
/// Lowercases text, strips bracketed edition/spec tags such as `[24-96]`, `(SACD)`,
/// `(DSD64)`, `(FLAC)`, `(Remaster)`, `(Hi-Res)`, and removes punctuation and extra whitespace.
pub fn normalize_album_match_key(title: &str) -> String {
    let stripped = strip_bracketed_edition_tags(title);
    normalize_plain_text(&stripped)
}

/// Deterministically score an audio format/resolution tier for local-vs-online upgrade detection.
///
/// Tier anchors:
/// - `DSD512` = 950, `DSD256` = 900, `DSD128` = 850, `DSD64` = 800
/// - `24/384` = 760, `24/192` = 720, `24/96` = 680, `24/88.2` = 660, `24/48` = 620, `24/44.1` = 600
/// - `16/48` = 420, `16/44.1` = 400
/// - lossy (`MP3`, `AAC`, `OGG`, `OPUS`, `WMA`, etc.) = 100
pub fn score_format_spec(format_badge: &str, sample_rate: u32, bit_depth: u16) -> u32 {
    let badge = format_badge.trim();
    let lower = badge.to_lowercase();
    let tokens = ascii_word_tokens(&lower);

    // 1. Lossy codecs always score at the lossy tier regardless of container sample rate.
    if is_lossy_badge(&lower, &tokens, bit_depth) {
        return 100;
    }

    // 2. DSD tiers (from explicit badge tier, DSD MHz notation, or 1-bit / MHz sample rate).
    if let Some(dsd_score) = detect_dsd_score(&lower, &tokens, sample_rate, bit_depth) {
        return dsd_score;
    }

    // 3. PCM resolution: prefer probed numeric (sample_rate, bit_depth) when present,
    //    supplementing missing fields by parsing `format_badge`.
    let (parsed_bits, parsed_rate) = parse_pcm_spec_from_badge(&lower, &tokens);
    let effective_rate = if sample_rate > 0 {
        sample_rate
    } else {
        parsed_rate
    };
    let mut effective_bits = if bit_depth > 0 {
        bit_depth
    } else {
        parsed_bits
    };

    if effective_bits == 0 && effective_rate > 0 {
        effective_bits = if effective_rate > 48_000 { 24 } else { 16 };
    }

    if effective_bits > 0 || effective_rate > 0 {
        return score_pcm_tier(effective_bits, effective_rate);
    }

    // 4. Generic badge fallbacks when no explicit numbers are present.
    if lower.contains("hi-res")
        || lower.contains("hires")
        || lower.contains("hi res")
        || has_token(&tokens, "mqa")
        || lower.contains("母带")
        || lower.contains("母帶")
    {
        return 600;
    }

    if has_any_token(
        &tokens,
        &[
            "flac", "wav", "wave", "aiff", "aif", "alac", "ape", "wv", "wavpack", "pcm", "cd",
            "lossless",
        ],
    ) || lower.contains("无损")
        || lower.contains("無損")
    {
        return 400;
    }

    0
}

/// Compare an online catalog album's format spec against the user's local library.
///
/// Matches by normalized album title (requiring artist overlap when the normalized title is short),
/// choosing the highest-spec local match when multiple editions exist locally.
/// Returns `UpgradeAvailable` when `online_spec_score > local_spec_score + 40`,
/// `AlreadyOwned` when a local edition has equal/comparable/higher spec, else `NotOwned`.
pub fn compare_online_vs_local_spec(
    online_title: &str,
    online_artist: &str,
    online_format_badge: &str,
    local_albums: &[LocalAlbum],
) -> LocalSpecMatchResult {
    let online_spec_score = score_format_spec(online_format_badge, 0, 0);
    let online_title_key = normalize_album_match_key(online_title);

    if online_title_key.is_empty() || local_albums.is_empty() {
        return LocalSpecMatchResult {
            kind: LocalSpecMatchKind::NotOwned,
            matched_album_id: None,
            local_spec_label: None,
            online_spec_score,
            local_spec_score: 0,
        };
    }

    let online_alt_title_key = strip_leading_artist_prefix(online_title, online_artist)
        .map(|stripped| normalize_album_match_key(&stripped))
        .filter(|k| !k.is_empty() && k != &online_title_key);

    let short_primary = is_short_match_key(&online_title_key);
    let online_artist_known = is_meaningful_artist(online_artist);

    // Track best candidate as (artist_matched, exact_primary_title, local_score, &LocalAlbum).
    let mut best_match: Option<(bool, bool, u32, &LocalAlbum)> = None;

    for local in local_albums {
        let local_title_key = normalize_album_match_key(&local.title);
        if local_title_key.is_empty() {
            continue;
        }

        let artist_overlap = artists_overlap(online_artist, &local.artist);
        let local_artist_known = is_meaningful_artist(&local.artist);

        let exact_primary = local_title_key == online_title_key;
        let matched = if exact_primary {
            if short_primary && online_artist_known {
                local_artist_known && artist_overlap
            } else {
                true
            }
        } else if let Some(ref alt_key) = online_alt_title_key {
            local_title_key == *alt_key && artist_overlap
        } else {
            false
        };

        if !matched {
            continue;
        }

        let local_score =
            score_format_spec(&local.format_badge, local.sample_rate, local.bit_depth);
        let candidate = (artist_overlap, exact_primary, local_score, local);

        let replace = match best_match {
            None => true,
            Some((best_artist, best_exact, best_score, _)) => {
                (candidate.0, candidate.1, candidate.2) > (best_artist, best_exact, best_score)
            }
        };

        if replace {
            best_match = Some(candidate);
        }
    }

    match best_match {
        Some((_, _, local_spec_score, local)) => {
            let kind = if online_spec_score > local_spec_score.saturating_add(UPGRADE_SCORE_MARGIN)
            {
                LocalSpecMatchKind::UpgradeAvailable
            } else {
                LocalSpecMatchKind::AlreadyOwned
            };

            LocalSpecMatchResult {
                kind,
                matched_album_id: Some(local.id.clone()),
                local_spec_label: Some(format_local_spec_label(local)),
                online_spec_score,
                local_spec_score,
            }
        }
        None => LocalSpecMatchResult {
            kind: LocalSpecMatchKind::NotOwned,
            matched_album_id: None,
            local_spec_label: None,
            online_spec_score,
            local_spec_score: 0,
        },
    }
}

/// Fetch details for a batch of online catalog `album_ids` with polite rate limiting
/// (`1200ms` between fresh network fetches) and enqueue each album's primary download link
/// into `PipelineManager`.
pub async fn enqueue_catalog_batch<F>(
    site: Arc<SiteService>,
    pipeline: PipelineManager,
    album_ids: Vec<String>,
    target_dir: Option<String>,
    sync_to_dap: bool,
    on_progress: F,
) -> AppResult<BatchEnqueueResult>
where
    F: Fn(BatchEnqueueProgressEvent) + Send + Sync,
{
    // Deduplicate non-empty album IDs while preserving caller selection order.
    let mut seen = HashSet::with_capacity(album_ids.len());
    let unique_ids: Vec<String> = album_ids
        .into_iter()
        .map(|id| id.trim().to_string())
        .filter(|id| !id.is_empty() && seen.insert(id.clone()))
        .collect();

    let total = unique_ids.len() as u32;
    if total == 0 {
        on_progress(BatchEnqueueProgressEvent {
            running: false,
            done: 0,
            total: 0,
            enqueued: 0,
            current_title: String::new(),
            message: "没有可批量入队的专辑".to_string(),
        });
        return Ok(BatchEnqueueResult::default());
    }

    let normalized_target_dir = target_dir
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    let mut enqueued_count: u32 = 0;
    let mut skipped_count: u32 = 0;
    let mut failed_albums: Vec<String> = Vec::new();
    let mut task_ids: Vec<String> = Vec::new();
    let mut last_fresh_fetch_at: Option<Instant> = None;

    on_progress(BatchEnqueueProgressEvent {
        running: true,
        done: 0,
        total,
        enqueued: 0,
        current_title: String::new(),
        message: format!("准备批量解析并入队 {total} 张专辑..."),
    });

    for (idx, album_id) in unique_ids.into_iter().enumerate() {
        let step_num = (idx + 1) as u32;

        // Maintain polite 1200ms spacing between fresh network fetches to the catalog site.
        if let Some(prev_at) = last_fresh_fetch_at {
            let elapsed = prev_at.elapsed();
            if elapsed < POLITE_FETCH_INTERVAL {
                tokio::time::sleep(POLITE_FETCH_INTERVAL - elapsed).await;
            }
        }

        on_progress(BatchEnqueueProgressEvent {
            running: true,
            done: idx as u32,
            total,
            enqueued: enqueued_count,
            current_title: album_id.clone(),
            message: format!("正在获取第 {step_num}/{total} 张专辑详情..."),
        });

        let fetch_started = Instant::now();
        let detail_res = site.fetch_album_detail(&album_id, None, false).await;
        if fetch_started.elapsed() >= FRESH_FETCH_THRESHOLD {
            last_fresh_fetch_at = Some(Instant::now());
        }

        let detail = match detail_res {
            Ok(detail) => detail,
            Err(AppError::SiteAuthRequired) => {
                on_progress(BatchEnqueueProgressEvent {
                    running: false,
                    done: idx as u32,
                    total,
                    enqueued: enqueued_count,
                    current_title: album_id,
                    message: "站点登录状态已失效，请重新登录后再继续批量下载".to_string(),
                });
                return Err(AppError::SiteAuthRequired);
            }
            Err(err) => {
                warn!("Batch enqueue failed fetching album detail for {album_id}: {err}");
                failed_albums.push(format!("{album_id}: {err}"));
                on_progress(BatchEnqueueProgressEvent {
                    running: true,
                    done: step_num,
                    total,
                    enqueued: enqueued_count,
                    current_title: album_id,
                    message: format!("获取专辑详情失败 ({step_num}/{total})：{err}"),
                });
                continue;
            }
        };

        let display_title = if detail.title.trim().is_empty() {
            album_id.clone()
        } else {
            detail.title.trim().to_string()
        };

        let primary_link = detail
            .download_links
            .iter()
            .find(|link| !link.url.trim().is_empty());

        let Some(link) = primary_link else {
            info!("Batch enqueue skipping album {album_id} ({display_title}): no download links");
            skipped_count += 1;
            on_progress(BatchEnqueueProgressEvent {
                running: true,
                done: step_num,
                total,
                enqueued: enqueued_count,
                current_title: display_title.clone(),
                message: format!("已跳过（无可用网盘链接）：{display_title}"),
            });
            continue;
        };

        let req = EnqueueTaskRequest {
            album_id: if detail.id.trim().is_empty() {
                album_id.clone()
            } else {
                detail.id.clone()
            },
            album_title: display_title.clone(),
            artist: detail.artist.clone(),
            cover_url: detail.cover_url.clone(),
            format_badge: detail.format_spec.clone(),
            share_url: link.url.trim().to_string(),
            share_pwd: link
                .pwd
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string),
            unzip_password: detail
                .unzip_password
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string),
            target_dir: normalized_target_dir.clone(),
            selected_fs_ids: None,
            selected_track_names: None,
            sync_to_dap,
        };

        match pipeline.enqueue_album(req) {
            Ok(task) => {
                enqueued_count += 1;
                task_ids.push(task.id);
                on_progress(BatchEnqueueProgressEvent {
                    running: true,
                    done: step_num,
                    total,
                    enqueued: enqueued_count,
                    current_title: display_title.clone(),
                    message: format!("已加入下载队列：{display_title}"),
                });
            }
            Err(err) => {
                warn!("Batch enqueue failed enqueuing album {album_id} ({display_title}): {err}");
                failed_albums.push(format!("{display_title}: {err}"));
                on_progress(BatchEnqueueProgressEvent {
                    running: true,
                    done: step_num,
                    total,
                    enqueued: enqueued_count,
                    current_title: display_title,
                    message: format!("加入队列失败 ({step_num}/{total})：{err}"),
                });
            }
        }
    }

    on_progress(BatchEnqueueProgressEvent {
        running: false,
        done: total,
        total,
        enqueued: enqueued_count,
        current_title: String::new(),
        message: format!(
            "批量入队完成：成功 {enqueued_count} 张，跳过 {skipped_count} 张，失败 {} 张",
            failed_albums.len()
        ),
    });

    Ok(BatchEnqueueResult {
        requested_count: total,
        enqueued_count,
        skipped_count,
        failed_albums,
        task_ids,
    })
}

// ============================================================================
// Pure Internal Helpers
// ============================================================================

fn matching_close_bracket(ch: char) -> Option<char> {
    match ch {
        '[' => Some(']'),
        '(' => Some(')'),
        '【' => Some('】'),
        '（' => Some('）'),
        _ => None,
    }
}

fn is_any_bracket(ch: char) -> bool {
    matches!(ch, '[' | ']' | '(' | ')' | '【' | '】' | '（' | '）')
}

/// Iteratively strip innermost bracketed edition/spec tags (supporting nested tags such as
/// `[SACD (DSD64)]`) while preserving meaningful parenthetical title parts.
fn strip_bracketed_edition_tags(raw: &str) -> String {
    let mut current = raw.to_string();

    for _pass in 0..8 {
        let chars: Vec<char> = current.chars().collect();
        let mut out = String::with_capacity(current.len());
        let mut i = 0;
        let mut removed_any = false;

        while i < chars.len() {
            if let Some(expected_close) = matching_close_bracket(chars[i]) {
                // Locate an innermost matching closing bracket (no nested brackets inside).
                let mut j = i + 1;
                let mut found_innermost_end = None;
                while j < chars.len() {
                    if chars[j] == expected_close {
                        found_innermost_end = Some(j);
                        break;
                    }
                    if is_any_bracket(chars[j]) {
                        break;
                    }
                    j += 1;
                }

                if let Some(end_idx) = found_innermost_end {
                    let inner: String = chars[i + 1..end_idx].iter().collect();
                    if is_edition_or_spec_tag(&inner) {
                        out.push(' ');
                        i = end_idx + 1;
                        removed_any = true;
                        continue;
                    }
                }
            }

            out.push(chars[i]);
            i += 1;
        }

        current = out;
        if !removed_any {
            break;
        }
    }

    current
}

fn is_edition_or_spec_tag(inner: &str) -> bool {
    let trimmed = inner.trim();
    if trimmed.is_empty() {
        return true;
    }

    let lower = trimmed.to_lowercase();

    // Pure 4-digit release year tag such as `(2019)` or `[1959]`.
    if trimmed.len() == 4 && trimmed.chars().all(|c| c.is_ascii_digit()) {
        if let Ok(year) = trimmed.parse::<u32>() {
            if (1900..=2099).contains(&year) {
                return true;
            }
        }
    }

    // Audio resolution / rate / DSD patterns.
    if re_dsd_tier().is_some_and(|re| re.is_match(&lower))
        || re_dsd_mhz().is_some_and(|re| re.is_match(&lower))
        || re_bit_rate_pair().is_some_and(|re| re.is_match(&lower))
        || re_bit_rate_space().is_some_and(|re| re.is_match(&lower))
        || re_bits_explicit().is_some_and(|re| re.is_match(&lower))
        || re_khz_rate().is_some_and(|re| re.is_match(&lower))
        || re_hz_rate().is_some_and(|re| re.is_match(&lower))
        || re_kbps().is_some_and(|re| re.is_match(&lower))
    {
        return true;
    }

    // Multi-word or distinctive substring edition/spec markers.
    const SUBSTRING_MARKERS: &[&str] = &[
        "hi-res",
        "hires",
        "hi res",
        "lossless",
        "sacd",
        "dsd",
        "flac",
        "alac",
        "remaster",
        "reissue",
        "deluxe",
        "anniversary",
        "edition",
        "audiophile",
        "collector",
        "expanded",
        "half-speed",
        "half speed",
        "direct-to-disc",
        "direct to disc",
        "hdtracks",
        "qobuz",
        "tidal",
        "mora",
        "ototoy",
        "mfsl",
        "mofi",
        "mobile fidelity",
        "analogue productions",
        "xrcd",
        "k2hd",
        "hqcd",
        "uhqcd",
        "bluspec",
        "blu-spec",
        "shm-cd",
        "shm-sacd",
        "multichannel",
        "multi-channel",
        "surround",
        "dolby",
        "atmos",
        "vinyl",
        "bonus track",
        "bonus disc",
        "japanese",
        "无损",
        "無損",
        "高解析",
        "母带",
        "母帶",
        "重制",
        "重製",
        "典藏",
        "珍藏",
        "限量",
        "限定",
        "豪华",
        "豪華",
        "纪念",
        "紀念",
        "周年",
        "週年",
        "特别版",
        "特別版",
        "头版",
        "頭版",
        "首版",
        "复刻",
        "復刻",
        "黑胶",
        "黑膠",
        "日版",
        "港版",
        "台版",
        "美版",
        "欧版",
        "歐版",
        "原抓",
        "分轨",
        "分軌",
        "发烧",
        "發燒",
    ];
    if SUBSTRING_MARKERS.iter().any(|kw| lower.contains(kw)) {
        return true;
    }

    // Short ASCII codec / edition tokens checked on word boundaries to avoid false positives
    // inside ordinary words (e.g. "bit" in "little bit", "lp" in "help", "iso" in "prison").
    let tokens = ascii_word_tokens(&lower);
    const EXACT_TOKENS: &[&str] = &[
        "dsf", "dff", "wav", "wave", "aiff", "aif", "ape", "wv", "wavpack", "pcm", "mqa", "dxd",
        "mp3", "aac", "m4a", "ogg", "opus", "wma", "iso", "cue", "cd", "lp", "shm", "rip", "web",
        "stereo", "mono", "master", "mastered", "masters", "mastering", "special", "limited",
        "version", "ver", "bonus", "japan", "import", "complete",
    ];
    if has_any_token(&tokens, EXACT_TOKENS) {
        return true;
    }

    // Channel layouts like `(5.1)` or `[2.0]`.
    if matches!(lower.as_str(), "5.1" | "2.0" | "7.1" | "4.0") {
        return true;
    }

    // Disc indicators like `[CD1]`, `(Disc 2)`.
    let compact: String = lower
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '.' && *c != '_' && *c != '-')
        .collect();
    for prefix in ["disc", "disk", "cd"] {
        if let Some(rest) = compact.strip_prefix(prefix) {
            if !rest.is_empty() && rest.len() <= 3 && rest.chars().all(|c| c.is_ascii_digit()) {
                return true;
            }
        }
    }

    false
}

fn normalize_plain_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut prev_space = true;

    for ch in text.chars() {
        if ch.is_alphanumeric() {
            for lc in ch.to_lowercase() {
                out.push(lc);
            }
            prev_space = false;
        } else if !prev_space {
            out.push(' ');
            prev_space = true;
        }
    }

    if out.ends_with(' ') {
        out.pop();
    }
    out
}

fn ascii_word_tokens(lower: &str) -> Vec<&str> {
    lower
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|tok| !tok.is_empty())
        .collect()
}

fn has_token(tokens: &[&str], target: &str) -> bool {
    tokens.contains(&target)
}

fn has_any_token(tokens: &[&str], targets: &[&str]) -> bool {
    targets.iter().any(|t| tokens.contains(t))
}

fn is_lossy_badge(lower: &str, tokens: &[&str], bit_depth: u16) -> bool {
    if has_any_token(
        tokens,
        &["mp3", "aac", "ogg", "opus", "wma", "lossy", "vorbis", "mpc", "amr"],
    ) || lower.contains("mp3")
        || lower.contains("lossy")
        || lower.contains("有损")
        || lower.contains("有損")
    {
        return true;
    }

    // Treat `.m4a` as lossy only when not explicitly ALAC and without lossless bit depth.
    if has_token(tokens, "m4a") && !has_token(tokens, "alac") && bit_depth == 0 {
        return true;
    }

    false
}

fn detect_dsd_score(
    lower: &str,
    tokens: &[&str],
    sample_rate: u32,
    bit_depth: u16,
) -> Option<u32> {
    if let Some(cap) = re_dsd_tier().and_then(|re| re.captures(lower)) {
        if let Some(tier) = cap.get(1).map(|m| m.as_str()) {
            return Some(match tier {
                "1024" => 980,
                "512" => 950,
                "256" => 900,
                "128" => 850,
                _ => 800,
            });
        }
    }

    let badge_mentions_dsd = lower.contains("dsd")
        || lower.contains("sacd")
        || lower.contains("1-bit")
        || lower.contains("1bit")
        || lower.contains("1 bit")
        || has_any_token(tokens, &["dsf", "dff"]);

    if sample_rate >= 2_000_000 || (bit_depth == 1 && sample_rate > 0) {
        return Some(score_dsd_sample_rate(sample_rate));
    }

    if badge_mentions_dsd {
        if let Some(cap) = re_dsd_mhz().and_then(|re| re.captures(lower)) {
            if let Some(mhz_str) = cap.get(1).map(|m| m.as_str()) {
                if let Ok(mhz) = mhz_str.parse::<f64>() {
                    return Some(if mhz >= 20.0 {
                        950
                    } else if mhz >= 10.0 {
                        900
                    } else if mhz >= 5.0 {
                        850
                    } else {
                        800
                    });
                }
            }
        }
        return Some(800);
    }

    None
}

fn score_dsd_sample_rate(sample_rate: u32) -> u32 {
    if sample_rate >= 40_000_000 {
        980
    } else if sample_rate >= 20_000_000 {
        950
    } else if sample_rate >= 10_000_000 {
        900
    } else if sample_rate >= 5_000_000 {
        850
    } else {
        800
    }
}

fn parse_khz_token_to_hz(token: &str) -> u32 {
    match token {
        "768" => 768_000,
        "705.6" => 705_600,
        "384" => 384_000,
        "352.8" => 352_800,
        "192" => 192_000,
        "176.4" => 176_400,
        "96" => 96_000,
        "88.2" => 88_200,
        "48" => 48_000,
        "44.1" | "44" => 44_100,
        _ => 0,
    }
}

fn parse_pcm_spec_from_badge(lower: &str, tokens: &[&str]) -> (u16, u32) {
    if let Some(cap) = re_bit_rate_pair()
        .and_then(|re| re.captures(lower))
        .or_else(|| re_bit_rate_space().and_then(|re| re.captures(lower)))
    {
        let bits = cap
            .get(1)
            .and_then(|m| m.as_str().parse::<u16>().ok())
            .unwrap_or(0);
        let rate = cap
            .get(2)
            .map(|m| parse_khz_token_to_hz(m.as_str()))
            .unwrap_or(0);
        if bits > 0 && rate > 0 {
            return (bits, rate);
        }
    }

    let mut bits = re_bits_explicit()
        .and_then(|re| re.captures(lower))
        .and_then(|cap| cap.get(1))
        .and_then(|m| m.as_str().parse::<u16>().ok())
        .unwrap_or(0);

    let mut rate = re_khz_rate()
        .and_then(|re| re.captures(lower))
        .and_then(|cap| cap.get(1))
        .map(|m| parse_khz_token_to_hz(m.as_str()))
        .unwrap_or(0);

    if rate == 0 {
        rate = re_hz_rate()
            .and_then(|re| re.captures(lower))
            .and_then(|cap| cap.get(1))
            .and_then(|m| m.as_str().parse::<u32>().ok())
            .unwrap_or(0);
    }

    if has_token(tokens, "dxd") {
        if bits == 0 {
            bits = 24;
        }
        if rate == 0 {
            rate = 352_800;
        }
    }

    (bits, rate)
}

fn score_pcm_tier(bit_depth: u16, sample_rate: u32) -> u32 {
    if bit_depth >= 24 {
        if sample_rate >= 705_600 {
            780
        } else if sample_rate >= 384_000 {
            760
        } else if sample_rate >= 352_800 {
            750
        } else if sample_rate >= 192_000 {
            720
        } else if sample_rate >= 176_400 {
            700
        } else if sample_rate >= 96_000 {
            680
        } else if sample_rate >= 88_200 {
            660
        } else if sample_rate >= 48_000 {
            620
        } else if sample_rate >= 44_100 || sample_rate == 0 {
            600
        } else {
            550
        }
    } else if sample_rate >= 192_000 {
        520
    } else if sample_rate >= 96_000 {
        480
    } else if sample_rate >= 88_200 {
        460
    } else if sample_rate >= 48_000 {
        420
    } else if sample_rate >= 44_100 || sample_rate == 0 {
        400
    } else {
        350
    }
}

fn is_short_match_key(key: &str) -> bool {
    let mut non_space_chars = 0usize;
    let mut has_cjk = false;

    for ch in key.chars() {
        if !ch.is_whitespace() {
            non_space_chars += 1;
            if is_cjk_char(ch) {
                has_cjk = true;
            }
        }
    }

    if has_cjk {
        non_space_chars <= 2
    } else {
        non_space_chars <= 5
    }
}

fn is_cjk_char(ch: char) -> bool {
    matches!(
        ch as u32,
        0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xF900..=0xFAFF
            | 0x3040..=0x30FF
            | 0xAC00..=0xD7AF
    )
}

fn is_meaningful_artist(artist: &str) -> bool {
    let norm = normalize_plain_text(artist);
    !matches!(
        norm.as_str(),
        "" | "unknown"
            | "unknown artist"
            | "various"
            | "various artists"
            | "va"
            | "群星"
            | "未知艺术家"
            | "未知歌手"
            | "未知艺人"
    )
}

fn artists_overlap(artist_a: &str, artist_b: &str) -> bool {
    if !is_meaningful_artist(artist_a) || !is_meaningful_artist(artist_b) {
        return false;
    }

    let a = normalize_plain_text(artist_a);
    let b = normalize_plain_text(artist_b);

    if a == b {
        return true;
    }

    if a.chars().count() >= 2 && b.contains(&a) {
        return true;
    }
    if b.chars().count() >= 2 && a.contains(&b) {
        return true;
    }

    const STOP_TOKENS: &[&str] = &[
        "the",
        "and",
        "feat",
        "ft",
        "featuring",
        "with",
        "vs",
        "orchestra",
        "philharmonic",
        "symphony",
        "quartet",
        "quintet",
        "trio",
        "band",
        "ensemble",
    ];

    let tokens_a: HashSet<&str> = a
        .split_whitespace()
        .filter(|tok| {
            !STOP_TOKENS.contains(tok)
                && (tok.chars().count() >= 2 || tok.chars().any(is_cjk_char))
        })
        .collect();

    if tokens_a.is_empty() {
        return false;
    }

    b.split_whitespace().any(|tok| tokens_a.contains(tok))
}

fn strip_leading_artist_prefix(title: &str, artist: &str) -> Option<String> {
    if !is_meaningful_artist(artist) {
        return None;
    }
    let (left, right) = title.split_once(" - ")?;
    if artists_overlap(left, artist) && !right.trim().is_empty() {
        Some(right.trim().to_string())
    } else {
        None
    }
}

fn format_local_spec_label(album: &LocalAlbum) -> String {
    let badge = album.format_badge.trim();
    let lower = badge.to_lowercase();
    let tokens = ascii_word_tokens(&lower);

    if let Some(dsd_score) = detect_dsd_score(&lower, &tokens, album.sample_rate, album.bit_depth) {
        let (tier, mhz) = match dsd_score {
            980 => ("DSD1024", "45.2MHz"),
            950 => ("DSD512", "22.6MHz"),
            900 => ("DSD256", "11.3MHz"),
            850 => ("DSD128", "5.6MHz"),
            _ => ("DSD64", "2.8MHz"),
        };
        return if album.sample_rate >= 2_000_000 || album.bit_depth == 1 {
            format!("{tier} {mhz}")
        } else {
            tier.to_string()
        };
    }

    if album.sample_rate > 0 && album.bit_depth > 0 {
        let rate_str = format_sample_rate_khz(album.sample_rate);
        let codec = extract_primary_codec_label(badge);
        return if let Some(c) = codec {
            format!("{c} {}bit/{rate_str}", album.bit_depth)
        } else {
            format!("{}bit/{rate_str}", album.bit_depth)
        };
    }

    if !badge.is_empty() {
        badge.to_string()
    } else if album.sample_rate > 0 {
        format_sample_rate_khz(album.sample_rate)
    } else {
        "Unknown".to_string()
    }
}

fn extract_primary_codec_label(badge: &str) -> Option<&'static str> {
    let lower = badge.to_lowercase();
    let tokens = ascii_word_tokens(&lower);
    if has_token(&tokens, "flac") {
        Some("FLAC")
    } else if has_token(&tokens, "wav") || has_token(&tokens, "wave") {
        Some("WAV")
    } else if has_token(&tokens, "aiff") || has_token(&tokens, "aif") {
        Some("AIFF")
    } else if has_token(&tokens, "alac") {
        Some("ALAC")
    } else if has_token(&tokens, "ape") {
        Some("APE")
    } else if has_token(&tokens, "wv") || has_token(&tokens, "wavpack") {
        Some("WV")
    } else if has_token(&tokens, "mp3") {
        Some("MP3")
    } else if has_token(&tokens, "aac") {
        Some("AAC")
    } else if has_token(&tokens, "opus") {
        Some("OPUS")
    } else if has_token(&tokens, "ogg") {
        Some("OGG")
    } else {
        None
    }
}

fn format_sample_rate_khz(sample_rate: u32) -> String {
    match sample_rate {
        44_100 => "44.1kHz".to_string(),
        48_000 => "48kHz".to_string(),
        88_200 => "88.2kHz".to_string(),
        96_000 => "96kHz".to_string(),
        176_400 => "176.4kHz".to_string(),
        192_000 => "192kHz".to_string(),
        352_800 => "352.8kHz".to_string(),
        384_000 => "384kHz".to_string(),
        705_600 => "705.6kHz".to_string(),
        768_000 => "768kHz".to_string(),
        other if other % 1000 == 0 => format!("{}kHz", other / 1000),
        other => format!("{:.1}kHz", other as f64 / 1000.0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_local_album(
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
            folder_path: format!(r"E:\Music\{artist} - {title}"),
            track_count: 10,
            total_duration_secs: 2400.0,
            is_favorite: false,
            added_at: 0,
            ..Default::default()
        }
    }

    #[test]
    fn normalize_album_match_key_strips_specs_editions_and_punctuation() {
        assert_eq!(
            normalize_album_match_key("Kind of Blue [24-96]"),
            "kind of blue"
        );
        assert_eq!(
            normalize_album_match_key("Kind of Blue (SACD)"),
            "kind of blue"
        );
        assert_eq!(
            normalize_album_match_key("Kind of Blue (DSD64)"),
            "kind of blue"
        );
        assert_eq!(
            normalize_album_match_key("Kind of Blue (FLAC)"),
            "kind of blue"
        );
        assert_eq!(
            normalize_album_match_key("Kind of Blue (Remaster)"),
            "kind of blue"
        );
        assert_eq!(
            normalize_album_match_key("Kind of Blue (Hi-Res)"),
            "kind of blue"
        );
        assert_eq!(
            normalize_album_match_key("  Hotel California: (2013 Remaster) [SACD (DSD64)]!! "),
            "hotel california"
        );
        assert_eq!(
            normalize_album_match_key("《范特西》【24-96 无损】"),
            "范特西"
        );
        assert_eq!(
            normalize_album_match_key("A Little Bit of Soul (Live)"),
            "a little bit of soul live"
        );
    }

    #[test]
    fn score_format_spec_matches_all_canonical_tiers() {
        assert_eq!(score_format_spec("DSD512", 0, 0), 950);
        assert_eq!(score_format_spec("DSD256", 0, 0), 900);
        assert_eq!(score_format_spec("DSD128", 0, 0), 850);
        assert_eq!(score_format_spec("DSD64", 0, 0), 800);
        assert_eq!(score_format_spec("DSF", 2_822_400, 1), 800);
        assert_eq!(score_format_spec("DFF", 22_579_200, 1), 950);

        assert_eq!(score_format_spec("FLAC 24/384", 0, 0), 760);
        assert_eq!(score_format_spec("FLAC 24/192", 0, 0), 720);
        assert_eq!(score_format_spec("FLAC 24/96", 0, 0), 680);
        assert_eq!(score_format_spec("FLAC 24/88.2", 0, 0), 660);
        assert_eq!(score_format_spec("FLAC 24/48", 0, 0), 620);
        assert_eq!(score_format_spec("FLAC 24/44.1", 0, 0), 600);
        assert_eq!(score_format_spec("FLAC 16/48", 0, 0), 420);
        assert_eq!(score_format_spec("FLAC 16/44.1", 0, 0), 400);

        assert_eq!(score_format_spec("FLAC", 96_000, 24), 680);
        assert_eq!(score_format_spec("WAV", 44_100, 16), 400);
        assert_eq!(score_format_spec("MP3 320k", 44_100, 16), 100);
        assert_eq!(score_format_spec("AAC", 48_000, 0), 100);
    }

    #[test]
    fn compare_online_vs_local_spec_handles_upgrade_owned_and_short_titles() {
        let local_albums = vec![
            sample_local_album("loc_cd", "Kind of Blue [16-44.1]", "Miles Davis", "FLAC", 44_100, 16),
            sample_local_album("loc_red_kc", "Red", "King Crimson", "FLAC", 44_100, 16),
            sample_local_album("loc_dsd", "Thriller (DSD64)", "Michael Jackson", "DSD64", 2_822_400, 1),
        ];

        let upgrade = compare_online_vs_local_spec(
            "Kind of Blue (SACD)",
            "Miles Davis",
            "DSD64",
            &local_albums,
        );
        assert_eq!(upgrade.kind, LocalSpecMatchKind::UpgradeAvailable);
        assert_eq!(upgrade.matched_album_id.as_deref(), Some("loc_cd"));
        assert_eq!(upgrade.online_spec_score, 800);
        assert_eq!(upgrade.local_spec_score, 400);
        assert_eq!(upgrade.local_spec_label.as_deref(), Some("FLAC 16bit/44.1kHz"));

        let owned = compare_online_vs_local_spec(
            "Thriller [24-96]",
            "Michael Jackson",
            "FLAC 24/96",
            &local_albums,
        );
        assert_eq!(owned.kind, LocalSpecMatchKind::AlreadyOwned);
        assert_eq!(owned.matched_album_id.as_deref(), Some("loc_dsd"));

        // Short title with non-overlapping artist must not falsely match.
        let not_owned = compare_online_vs_local_spec(
            "Red",
            "Taylor Swift",
            "FLAC 24/96",
            &local_albums,
        );
        assert_eq!(not_owned.kind, LocalSpecMatchKind::NotOwned);
        assert!(not_owned.matched_album_id.is_none());

        // Short title with matching artist matches cleanly.
        let red_upgrade = compare_online_vs_local_spec(
            "Red (2020 Remaster)",
            "King Crimson",
            "FLAC 24/96",
            &local_albums,
        );
        assert_eq!(red_upgrade.kind, LocalSpecMatchKind::UpgradeAvailable);
        assert_eq!(red_upgrade.matched_album_id.as_deref(), Some("loc_red_kc"));
    }
}
