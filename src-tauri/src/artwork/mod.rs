pub mod optical_cover;
pub mod thumb_cache;
pub mod world_cover;

pub use world_cover::{
    inspect_image_dimensions, AlbumForensics, BatchCoverRematchRequest, BatchCoverRematchSummary,
    CoverRematchProgressEvent, LIBRARY_COVER_REMATCH_PROGRESS_EVENT,
};

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use chrono::Utc;
use futures_util::stream::{self, StreamExt};
use md5::{Digest, Md5};
use once_cell::sync::Lazy;
use regex::Regex;
use serde_json::Value;
use tauri::{AppHandle, Emitter};
use tracing::{debug, info, warn};

use crate::audio::scanner::find_folder_cover;
use crate::dap::tags::{extract_audio_cover, write_audio_cover};
use crate::db::Database;
use crate::error::{AppError, AppResult};
use crate::models::{
    AlbumCoverUpdateResult, AutoFetchCoversSummary, CoverAutoProgressEvent, OnlineCoverCandidate,
};
use crate::site::parser::decode_html_entities;

pub const LIBRARY_COVER_UPDATED_EVENT: &str = "library:cover-updated";
pub const LIBRARY_COVER_PROGRESS_EVENT: &str = "library:cover-progress";

const MIN_IMAGE_BYTES: usize = 1024;
const MAX_IMAGE_BYTES: usize = 15 * 1024 * 1024;
pub(crate) const MAX_ARTWORK_JSON_BYTES: usize = 2 * 1024 * 1024;
pub(crate) const ARTWORK_HTTP_CHUNK_TIMEOUT: Duration = Duration::from_secs(10);
const COVER_DOWNLOAD_CHUNK_TIMEOUT: Duration = Duration::from_secs(15);
const AUTO_FETCH_COOLDOWN_SECS: i64 = 7 * 86_400;
const AUTO_FETCH_MIN_SCORE: f32 = 0.45;
const USER_AGENT: &str = "HiResDesk/5.0 (https://github.com/bwins0668/HIFIdesk)";
const NETEASE_SEARCH_URL: &str = "https://music.163.com/api/cloudsearch/pc";
pub(crate) const NETEASE_BROWSER_UA: &str =
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/124.0.0.0 Safari/537.36";

static MB_LAST_REQ_AT: Lazy<tokio::sync::Mutex<Option<tokio::time::Instant>>> =
    Lazy::new(|| tokio::sync::Mutex::new(None));

/// Process-wide MusicBrainz WS/2 rate limiter (`>= 1050ms` gap between requests)
/// preventing HTTP 503 throttling when DiscID/TOC metadata hydration and cover search run close together.
pub(crate) async fn wait_musicbrainz_rate_slot() {
    const MIN_GAP: Duration = Duration::from_millis(1050);
    let mut guard = MB_LAST_REQ_AT.lock().await;
    if let Some(prev) = *guard {
        let elapsed = prev.elapsed();
        if elapsed < MIN_GAP {
            tokio::time::sleep(MIN_GAP - elapsed).await;
        }
    }
    *guard = Some(tokio::time::Instant::now());
}

/// Stream an HTTP response body into memory with an upfront `Content-Length` check,
/// per-chunk timeout, and strict cumulative byte cap (protecting against chunked
/// responses that omit `Content-Length`).
pub(crate) async fn read_bounded_bytes(
    mut resp: reqwest::Response,
    max_bytes: usize,
    chunk_timeout: Duration,
) -> Result<Vec<u8>, String> {
    if resp.content_length().is_some_and(|n| n > max_bytes as u64) {
        let cl = resp.content_length().unwrap_or(0);
        return Err(format!(
            "response Content-Length ({cl} bytes) exceeds limit ({max_bytes} bytes)"
        ));
    }

    let initial_cap = resp
        .content_length()
        .and_then(|len| usize::try_from(len).ok())
        .map(|len| len.min(max_bytes).min(256 * 1024))
        .unwrap_or(0);
    let mut buf = Vec::with_capacity(initial_cap);

    loop {
        let chunk_opt = tokio::time::timeout(chunk_timeout, resp.chunk())
            .await
            .map_err(|_| {
                format!(
                    "response stream chunk timed out after {}ms",
                    chunk_timeout.as_millis()
                )
            })?
            .map_err(|e| format!("response stream read error: {e}"))?;

        let Some(chunk) = chunk_opt else {
            break;
        };

        if buf
            .len()
            .checked_add(chunk.len())
            .is_none_or(|n| n > max_bytes)
        {
            return Err(format!("response body exceeded limit ({max_bytes} bytes)"));
        }
        buf.extend_from_slice(&chunk);
    }

    Ok(buf)
}

/// Stream a bounded HTTP response body and decode UTF-8 (with lossy fallback).
pub(crate) async fn read_bounded_text(
    resp: reqwest::Response,
    max_bytes: usize,
    chunk_timeout: Duration,
) -> Result<String, String> {
    let bytes = read_bounded_bytes(resp, max_bytes, chunk_timeout).await?;
    Ok(String::from_utf8(bytes)
        .unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned()))
}

/// Stream a bounded HTTP response body and deserialize JSON via `serde_json::from_slice`.
pub(crate) async fn read_bounded_json<T: serde::de::DeserializeOwned>(
    resp: reqwest::Response,
    max_bytes: usize,
    chunk_timeout: Duration,
) -> Result<T, String> {
    let bytes = read_bounded_bytes(resp, max_bytes, chunk_timeout).await?;
    serde_json::from_slice(&bytes).map_err(|e| format!("JSON decode error: {e}"))
}

pub(crate) fn regex_or_none(
    slot: &'static OnceLock<Option<Regex>>,
    pattern: &str,
) -> Option<&'static Regex> {
    slot.get_or_init(|| Regex::new(pattern).ok()).as_ref()
}

fn square_bracket_re() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    regex_or_none(&RE, r"(?i)[\[【][^\]】]*[\]】]")
}

fn paren_noise_re() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    regex_or_none(
        &RE,
        r"(?i)[\(（][^)）]*(?:flac|wav|dsd\d*|mqa|sacd|xrcd|hi-?res|hires|alac|ape|mp3|bit|khz|mhz|remaster\w*|deluxe|edition|version|limited|anniversary|mono|stereo|母带|无损|分轨|\b(?:19|20)\d{2}\b)[^)）]*[\)）]",
    )
}

fn format_tokens_re() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    regex_or_none(
        &RE,
        r"(?i)(?:^|[\s_\-/|·])(?:flac|wav|alac|ape|aiff|mqa|sacd|xrcd|hqcd|shm-?cd|k2hd|hi-?res|hires|dsd\s*(?:64|128|256|512|1024)?|(?:16|24|32)\s*bit(?:\s*[/\-_]\s*\d+(?:\.\d+)?\s*k?hz)?|\d+(?:\.\d+)?\s*(?:khz|mhz)|(?:super\s+)?deluxe\s*(?:edition|version)?|(?:special|limited|anniversary|expanded|collector'?s?)\s*(?:edition|version)|remastered|remaster|reissue)(?:$|[\s_\-/|·])",
    )
}

fn trailing_year_re() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    regex_or_none(&RE, r"(?:^|[\s\-–—/|·])(?:19|20)\d{2}(?:$|[\s\-–—/|·])")
}

fn itunes_dim_re() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    regex_or_none(&RE, r"(?i)\d+x\d+bb(?:\.[a-z0-9]+)?$")
}

struct AutoRunningGuard(Arc<AtomicBool>);

impl Drop for AutoRunningGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

/// Multi-source zero-key online album cover search, validation, folder persistence,
/// embedded cover tagging, and background auto-fetch service.
#[derive(Clone)]
pub struct ArtworkService {
    pub(crate) db: Database,
    pub(crate) client: reqwest::Client,
    pub(crate) app_handle: Arc<Mutex<Option<AppHandle>>>,
    auto_running: Arc<AtomicBool>,
    pub(crate) rematch_cancel: Arc<AtomicBool>,
    pub(crate) rematch_running: Arc<AtomicBool>,
}

impl ArtworkService {
    pub fn new(db: Database) -> AppResult<Self> {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(12))
            .connect_timeout(Duration::from_secs(6))
            .user_agent(USER_AGENT)
            .redirect(reqwest::redirect::Policy::limited(6))
            .build()
            .map_err(|e| AppError::Network(format!("初始化封面搜索 HTTP 客户端失败: {e}")))?;

        Ok(Self {
            db,
            client,
            app_handle: Arc::new(Mutex::new(None)),
            auto_running: Arc::new(AtomicBool::new(false)),
            rematch_cancel: Arc::new(AtomicBool::new(false)),
            rematch_running: Arc::new(AtomicBool::new(false)),
        })
    }

    pub fn attach_app_handle(&self, handle: AppHandle) {
        if let Ok(mut guard) = self.app_handle.lock() {
            *guard = Some(handle);
        }
    }

    /// Validate image bytes directly via size bounds (`1024..=15 MiB`) and container magic bytes
    /// (JPEG `FF D8 FF`, PNG `89 50 4E 47`, WebP `RIFF....WEBP`).
    pub fn validate_image_bytes(bytes: &[u8]) -> AppResult<&'static str> {
        if bytes.len() < MIN_IMAGE_BYTES {
            return Err(AppError::InvalidInput(format!(
                "图片体积过小（{} 字节），疑似无效封面文件",
                bytes.len()
            )));
        }
        if bytes.len() > MAX_IMAGE_BYTES {
            return Err(AppError::InvalidInput(format!(
                "图片体积超过 15 MB 上限（{} 字节）",
                bytes.len()
            )));
        }
        if bytes.len() >= 3 && bytes[0..3] == [0xFF, 0xD8, 0xFF] {
            return Ok("jpg");
        }
        if bytes.len() >= 4 && bytes[0..4] == [0x89, 0x50, 0x4E, 0x47] {
            return Ok("png");
        }
        if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
            return Ok("webp");
        }
        Err(AppError::InvalidInput(
            "不支持的图片格式（仅支持有效的 JPG / PNG / WebP 图像）".to_string(),
        ))
    }

    /// Concurrently query 6 zero-key artwork sources (Cached Site, Multi-Store iTunes,
    /// NetEase, QQ Music, Deezer, MusicBrainz+CAA) with per-source error isolation,
    /// candidate scoring, deduplication, and descending score sort.
    pub async fn search_online_covers(
        &self,
        artist: &str,
        album: &str,
        custom_query: Option<&str>,
    ) -> AppResult<Vec<OnlineCoverCandidate>> {
        let norm_artist_in = world_cover::normalize_fullwidth_ascii(artist);
        let norm_album_in = world_cover::normalize_fullwidth_ascii(album);
        let (clean_artist, clean_album) = normalize_album_query(&norm_artist_in, &norm_album_in);
        let (primary_artist, full_clean_artist) = world_cover::split_primary_artist(&clean_artist);
        let custom_clean = custom_query
            .map(|q| world_cover::normalize_fullwidth_ascii(&decode_html_entities(q.trim())))
            .map(|q| q.split_whitespace().collect::<Vec<_>>().join(" "))
            .filter(|q| !q.is_empty());

        let effective_query = if let Some(ref q) = custom_clean {
            q.clone()
        } else {
            match (primary_artist.is_empty(), clean_album.is_empty()) {
                (false, false) => format!("{primary_artist} {clean_album}"),
                (true, false) => clean_album.clone(),
                (false, true) => primary_artist.clone(),
                (true, true) => String::new(),
            }
        };

        if effective_query.trim().is_empty() {
            return Ok(Vec::new());
        }

        let target_artist_for_score = if custom_clean.is_some() {
            ""
        } else {
            primary_artist.as_str()
        };
        let target_album_for_score = custom_clean
            .as_deref()
            .unwrap_or(clean_album.as_str());

        let (site_res, itunes_res, netease_res, qq_res, deezer_res, mb_res) = tokio::join!(
            self.search_cached_site_source(&primary_artist, &clean_album, custom_clean.as_deref()),
            self.search_itunes_source(&effective_query),
            self.search_netease_source(&effective_query, target_artist_for_score),
            self.search_qqmusic_source(&effective_query),
            self.search_deezer_source(&effective_query),
            self.search_musicbrainz_source(
                &primary_artist,
                &clean_album,
                &effective_query,
                custom_clean.is_some()
            ),
        );

        let mut raw_candidates = Vec::new();
        raw_candidates.extend(site_res);
        raw_candidates.extend(itunes_res);
        raw_candidates.extend(netease_res);
        raw_candidates.extend(qq_res);
        raw_candidates.extend(deezer_res);
        raw_candidates.extend(mb_res);

        // Score & deduplicate by normalized image_url
        let mut by_url: HashMap<String, OnlineCoverCandidate> = HashMap::new();
        for mut cand in raw_candidates {
            if cand.image_url.trim().is_empty() {
                continue;
            }
            let primary_score = score_cover_candidate(
                target_artist_for_score,
                target_album_for_score,
                &cand.artist,
                &cand.title,
                cand.width,
                &cand.source,
            );
            let full_score = if custom_clean.is_none()
                && !full_clean_artist.is_empty()
                && full_clean_artist != primary_artist
            {
                score_cover_candidate(
                    &full_clean_artist,
                    target_album_for_score,
                    &cand.artist,
                    &cand.title,
                    cand.width,
                    &cand.source,
                )
            } else {
                0.0
            };
            cand.score = primary_score.max(full_score);
            let url_key = cand.image_url.trim().to_ascii_lowercase();
            match by_url.get(&url_key) {
                Some(existing) if existing.score >= cand.score => {}
                _ => {
                    by_url.insert(url_key, cand);
                }
            }
        }

        let mut results: Vec<OnlineCoverCandidate> = by_url.into_values().collect();
        results.sort_by(|a, b| {
            b.score
                .partial_cmp(&a.score)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| b.width.cmp(&a.width))
                .then_with(|| source_rank(&a.source).cmp(&source_rank(&b.source)))
        });
        results.truncate(16);
        Ok(results)
    }

    pub(crate) async fn search_cached_site_source(
        &self,
        clean_artist: &str,
        clean_album: &str,
        custom_query: Option<&str>,
    ) -> Vec<OnlineCoverCandidate> {
        let db = self.db.clone();
        let artist_owned = clean_artist.to_string();
        let album_owned = clean_album.to_string();
        let custom_owned = custom_query.map(str::to_string);

        let rows = tokio::task::spawn_blocking(move || {
            let mut hits = db
                .search_cached_site_covers(&artist_owned, &album_owned)
                .unwrap_or_default();
            if hits.is_empty() {
                if let Some(ref cq) = custom_owned {
                    hits = db.search_cached_site_covers("", cq).unwrap_or_default();
                }
            }
            hits
        })
        .await
        .unwrap_or_default();

        rows.into_iter()
            .filter(|(_, _, url)| {
                let u = url.trim();
                u.starts_with("http://") || u.starts_with("https://")
            })
            .map(|(title, artist, cover_url)| {
                let clean_url = cover_url.trim().to_string();
                OnlineCoverCandidate {
                    id: format!("site:{}", short_md5(&clean_url)),
                    source: "site".to_string(),
                    title: decode_html_entities(title.trim()),
                    artist: decode_html_entities(artist.trim()),
                    preview_url: clean_url.clone(),
                    image_url: clean_url,
                    width: 800,
                    height: 800,
                    score: 0.0,
                }
            })
            .collect()
    }

    pub(crate) async fn search_itunes_source(&self, query: &str) -> Vec<OnlineCoverCandidate> {
        let mut batches: Vec<Vec<OnlineCoverCandidate>> = Vec::new();

        if has_hangul(query) {
            let (kr, jp, us) = tokio::join!(
                self.fetch_itunes_with_country(query, Some("kr")),
                self.fetch_itunes_with_country(query, Some("jp")),
                self.fetch_itunes_with_country(query, None),
            );
            batches.push(kr);
            batches.push(jp);
            batches.push(us);
        } else if has_kana(query) {
            let (jp, hk, tw, us) = tokio::join!(
                self.fetch_itunes_with_country(query, Some("jp")),
                self.fetch_itunes_with_country(query, Some("hk")),
                self.fetch_itunes_with_country(query, Some("tw")),
                self.fetch_itunes_with_country(query, None),
            );
            batches.push(jp);
            batches.push(hk);
            batches.push(tw);
            batches.push(us);
        } else if has_cjk_or_korean(query) {
            // Query JP, HK, TW, and US iTunes catalogs concurrently so US store generic-title
            // noise (e.g. Western "Best Collection" albums) never blocks Asian CD catalog hits.
            let (jp, hk, tw, us) = tokio::join!(
                self.fetch_itunes_with_country(query, Some("jp")),
                self.fetch_itunes_with_country(query, Some("hk")),
                self.fetch_itunes_with_country(query, Some("tw")),
                self.fetch_itunes_with_country(query, None),
            );
            batches.push(jp);
            batches.push(hk);
            batches.push(tw);
            batches.push(us);
        } else {
            // Query US + GB concurrently so European/Classical pressings (Decca/Hyperion/DG)
            // resolve reliably alongside US catalog releases.
            let (us, gb) = tokio::join!(
                self.fetch_itunes_with_country(query, None),
                self.fetch_itunes_with_country(query, Some("gb")),
            );
            if us.is_empty() && gb.is_empty() {
                let jp = self.fetch_itunes_with_country(query, Some("jp")).await;
                batches.push(jp);
            } else {
                batches.push(us);
                batches.push(gb);
            }
        }

        let mut seen_ids = HashSet::new();
        let mut merged = Vec::new();
        for batch in batches {
            for cand in batch {
                if seen_ids.insert(cand.id.clone()) {
                    merged.push(cand);
                }
            }
        }
        merged
    }

    pub(crate) async fn search_netease_source(
        &self,
        query: &str,
        target_artist: &str,
    ) -> Vec<OnlineCoverCandidate> {
        let form_body = format!(
            "s={}&type=10&offset=0&limit=8",
            urlencoding::encode(query)
        );

        let resp = match self
            .client
            .post(NETEASE_SEARCH_URL)
            .timeout(Duration::from_secs(7))
            .header(
                reqwest::header::CONTENT_TYPE,
                "application/x-www-form-urlencoded",
            )
            .header(reqwest::header::REFERER, "https://music.163.com/")
            .header(reqwest::header::USER_AGENT, NETEASE_BROWSER_UA)
            .body(form_body)
            .send()
            .await
        {
            Ok(r) if r.status().is_success() => r,
            Ok(r) => {
                debug!("NetEase album search HTTP {} for '{}'", r.status(), query);
                return Vec::new();
            }
            Err(err) => {
                debug!("NetEase album search failed for '{}': {err}", query);
                return Vec::new();
            }
        };

        let json: Value = match read_bounded_json(
            resp,
            MAX_ARTWORK_JSON_BYTES,
            ARTWORK_HTTP_CHUNK_TIMEOUT,
        )
        .await
        {
            Ok(v) => v,
            Err(err) => {
                debug!("NetEase JSON parse failed: {err}");
                return Vec::new();
            }
        };

        let Some(albums) = json
            .get("result")
            .and_then(|r| r.get("albums"))
            .and_then(Value::as_array)
        else {
            return Vec::new();
        };

        let mut out = Vec::new();
        for item in albums {
            let Some(raw_pic) = item
                .get("picUrl")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };

            let https_pic = if let Some(rest) = raw_pic.strip_prefix("http://") {
                format!("https://{rest}")
            } else {
                raw_pic.to_string()
            };
            let base_pic = https_pic
                .split('?')
                .next()
                .unwrap_or(&https_pic)
                .trim()
                .to_string();
            if base_pic.is_empty() {
                continue;
            }

            let preview_url = format!("{base_pic}?param=300y300");
            let title = item
                .get("name")
                .and_then(Value::as_str)
                .map(|s| decode_html_entities(s.trim()))
                .unwrap_or_default();

            let mut primary_artist = item
                .get("artists")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|a| a.get("name").and_then(Value::as_str))
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .collect::<Vec<_>>()
                        .join(", ")
                })
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    item.get("artist")
                        .and_then(|a| a.get("name"))
                        .and_then(Value::as_str)
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty())
                })
                .map(|s| decode_html_entities(&s))
                .unwrap_or_default();

            // If caller searched by Romanized/translated artist alias (e.g. "Momoe Yamaguchi")
            // and NetEase's `artist.alias` or `artist.trans` carries that exact alias, surface it
            // when primary CJK name doesn't directly match `target_artist`.
            if !target_artist.trim().is_empty()
                && text_similarity(target_artist, &primary_artist) < 0.40
            {
                if let Some(artist_obj) = item.get("artist") {
                    let mut aliases: Vec<&str> = Vec::new();
                    if let Some(tr) = artist_obj.get("trans").and_then(Value::as_str) {
                        if !tr.trim().is_empty() {
                            aliases.push(tr.trim());
                        }
                    }
                    if let Some(arr) = artist_obj.get("alias").and_then(Value::as_array) {
                        for al in arr {
                            if let Some(s) = al.as_str() {
                                if !s.trim().is_empty() {
                                    aliases.push(s.trim());
                                }
                            }
                        }
                    }
                    if let Some(matched_alias) = aliases
                        .into_iter()
                        .find(|al| text_similarity(target_artist, al) >= 0.75)
                    {
                        primary_artist = if primary_artist.is_empty() {
                            matched_alias.to_string()
                        } else {
                            matched_alias.to_string()
                        };
                    }
                }
            }

            let ne_id = item
                .get("id")
                .and_then(Value::as_u64)
                .map(|n| n.to_string())
                .unwrap_or_else(|| short_md5(&base_pic));

            out.push(OnlineCoverCandidate {
                id: format!("netease:{ne_id}"),
                source: "netease".to_string(),
                title,
                artist: primary_artist,
                image_url: base_pic,
                preview_url,
                width: 1000,
                height: 1000,
                score: 0.0,
            });
        }
        out
    }

    async fn fetch_itunes_with_country(
        &self,
        query: &str,
        country: Option<&str>,
    ) -> Vec<OnlineCoverCandidate> {
        let encoded = urlencoding::encode(query);
        let url = match country {
            Some(cc) => format!(
                "https://itunes.apple.com/search?term={encoded}&entity=album&limit=8&country={cc}"
            ),
            None => format!("https://itunes.apple.com/search?term={encoded}&entity=album&limit=8"),
        };

        let resp = match self
            .client
            .get(&url)
            .timeout(Duration::from_secs(8))
            .send()
            .await
        {
            Ok(r) if r.status().is_success() => r,
            Ok(r) => {
                debug!("iTunes search HTTP {} for '{}'", r.status(), query);
                return Vec::new();
            }
            Err(err) => {
                debug!("iTunes search failed for '{}': {err}", query);
                return Vec::new();
            }
        };

        let json: Value = match read_bounded_json(
            resp,
            MAX_ARTWORK_JSON_BYTES,
            ARTWORK_HTTP_CHUNK_TIMEOUT,
        )
        .await
        {
            Ok(v) => v,
            Err(err) => {
                debug!("iTunes JSON parse failed: {err}");
                return Vec::new();
            }
        };

        let Some(items) = json.get("results").and_then(Value::as_array) else {
            return Vec::new();
        };

        let mut out = Vec::new();
        for item in items {
            let Some(art100) = item
                .get("artworkUrl100")
                .or_else(|| item.get("artworkUrl60"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };

            let image_url = rewrite_itunes_artwork_url(art100, "1200x1200bb.jpg");
            let preview_url = rewrite_itunes_artwork_url(art100, "300x300bb.jpg");
            let title = item
                .get("collectionName")
                .and_then(Value::as_str)
                .map(|s| decode_html_entities(s.trim()))
                .unwrap_or_default();
            let artist = item
                .get("artistName")
                .and_then(Value::as_str)
                .map(|s| decode_html_entities(s.trim()))
                .unwrap_or_default();
            let col_id = item
                .get("collectionId")
                .and_then(Value::as_u64)
                .map(|n| n.to_string())
                .unwrap_or_else(|| short_md5(&image_url));

            out.push(OnlineCoverCandidate {
                id: format!("itunes:{col_id}"),
                source: "itunes".to_string(),
                title,
                artist,
                image_url,
                preview_url,
                width: 1200,
                height: 1200,
                score: 0.0,
            });
        }
        out
    }

    pub(crate) async fn search_deezer_source(&self, query: &str) -> Vec<OnlineCoverCandidate> {
        let url = format!(
            "https://api.deezer.com/search/album?q={}&limit=8",
            urlencoding::encode(query)
        );
        let resp = match self
            .client
            .get(&url)
            .timeout(Duration::from_secs(8))
            .send()
            .await
        {
            Ok(r) if r.status().is_success() => r,
            Ok(r) => {
                debug!("Deezer search HTTP {} for '{}'", r.status(), query);
                return Vec::new();
            }
            Err(err) => {
                debug!("Deezer search failed for '{}': {err}", query);
                return Vec::new();
            }
        };

        let json: Value = match read_bounded_json(
            resp,
            MAX_ARTWORK_JSON_BYTES,
            ARTWORK_HTTP_CHUNK_TIMEOUT,
        )
        .await
        {
            Ok(v) => v,
            Err(err) => {
                debug!("Deezer JSON parse failed: {err}");
                return Vec::new();
            }
        };

        let Some(items) = json.get("data").and_then(Value::as_array) else {
            return Vec::new();
        };

        let mut out = Vec::new();
        for item in items {
            let (image_url, dim) = if let Some(xl) = item
                .get("cover_xl")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                (xl.to_string(), 1000u32)
            } else if let Some(big) = item
                .get("cover_big")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                (big.to_string(), 500u32)
            } else if let Some(med) = item
                .get("cover_medium")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                (med.to_string(), 250u32)
            } else {
                continue;
            };

            let preview_url = item
                .get("cover_medium")
                .or_else(|| item.get("cover_big"))
                .or_else(|| item.get("cover_xl"))
                .and_then(Value::as_str)
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| image_url.clone());

            let title = item
                .get("title")
                .and_then(Value::as_str)
                .map(|s| decode_html_entities(s.trim()))
                .unwrap_or_default();
            let artist = item
                .get("artist")
                .and_then(|a| a.get("name"))
                .and_then(Value::as_str)
                .map(|s| decode_html_entities(s.trim()))
                .unwrap_or_default();
            let dz_id = item
                .get("id")
                .and_then(Value::as_u64)
                .map(|n| n.to_string())
                .unwrap_or_else(|| short_md5(&image_url));

            out.push(OnlineCoverCandidate {
                id: format!("deezer:{dz_id}"),
                source: "deezer".to_string(),
                title,
                artist,
                image_url,
                preview_url,
                width: dim,
                height: dim,
                score: 0.0,
            });
        }
        out
    }

    pub(crate) async fn search_musicbrainz_source(
        &self,
        clean_artist: &str,
        clean_album: &str,
        effective_query: &str,
        is_custom: bool,
    ) -> Vec<OnlineCoverCandidate> {
        let mb_query = if !is_custom && !clean_artist.is_empty() && !clean_album.is_empty() {
            format!(
                "releasegroup:\"{}\" AND artist:\"{}\"",
                sanitize_lucene(clean_album),
                sanitize_lucene(clean_artist)
            )
        } else {
            sanitize_lucene(effective_query)
        };
        if mb_query.trim().is_empty() {
            return Vec::new();
        }

        wait_musicbrainz_rate_slot().await;
        let url = format!(
            "https://musicbrainz.org/ws/2/release-group/?query={}&fmt=json&limit=4",
            urlencoding::encode(&mb_query)
        );
        let resp = match self
            .client
            .get(&url)
            .header(reqwest::header::ACCEPT, "application/json")
            .timeout(Duration::from_secs(7))
            .send()
            .await
        {
            Ok(r) if r.status().is_success() => r,
            Ok(r) => {
                debug!("MusicBrainz search HTTP {} for '{}'", r.status(), mb_query);
                return Vec::new();
            }
            Err(err) => {
                debug!("MusicBrainz search failed: {err}");
                return Vec::new();
            }
        };

        let json: Value = match read_bounded_json(
            resp,
            MAX_ARTWORK_JSON_BYTES,
            ARTWORK_HTTP_CHUNK_TIMEOUT,
        )
        .await
        {
            Ok(v) => v,
            Err(err) => {
                debug!("MusicBrainz JSON parse failed: {err}");
                return Vec::new();
            }
        };

        let Some(groups) = json.get("release-groups").and_then(Value::as_array) else {
            return Vec::new();
        };

        let mut pending = Vec::new();
        for rg in groups.iter().take(4) {
            let Some(mbid) = rg
                .get("id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            let title = rg
                .get("title")
                .and_then(Value::as_str)
                .map(|s| decode_html_entities(s.trim()))
                .unwrap_or_default();
            let artist = rg
                .get("artist-credit")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|ac| ac.get("name").and_then(Value::as_str))
                        .collect::<Vec<_>>()
                        .join(", ")
                })
                .map(|s| decode_html_entities(s.trim()))
                .unwrap_or_default();
            pending.push((mbid.to_string(), title, artist));
        }

        let client = self.client.clone();
        stream::iter(pending)
            .map(move |(mbid, title, artist)| {
                let c = client.clone();
                async move {
                    let image_url =
                        format!("https://coverartarchive.org/release-group/{mbid}/front-1200");
                    let preview_url =
                        format!("https://coverartarchive.org/release-group/{mbid}/front-250");
                    let exists = c
                        .head(&image_url)
                        .timeout(Duration::from_secs(4))
                        .send()
                        .await
                        .map(|r| r.status().is_success())
                        .unwrap_or(false);
                    if !exists {
                        return None;
                    }
                    Some(OnlineCoverCandidate {
                        id: format!("musicbrainz:{mbid}"),
                        source: "musicbrainz".to_string(),
                        title,
                        artist,
                        image_url,
                        preview_url,
                        width: 1200,
                        height: 1200,
                        score: 0.0,
                    })
                }
            })
            .buffer_unordered(4)
            .filter_map(|opt| async move { opt })
            .collect()
            .await
    }

    /// Download remote cover artwork bytes and verify size + magic bytes.
    pub async fn download_image_bytes(&self, image_url: &str) -> AppResult<(Vec<u8>, String)> {
        let trimmed = image_url.trim();
        if !(trimmed.starts_with("http://") || trimmed.starts_with("https://")) {
            return Err(AppError::InvalidInput(format!(
                "无效的封面图片 URL: {trimmed}"
            )));
        }

        let resp = self
            .build_cover_download_request(trimmed)
            .send()
            .await
            .map_err(|e| AppError::Network(format!("下载封面失败 ({trimmed}): {e}")))?;

        if resp.status() == reqwest::StatusCode::NOT_FOUND
            && trimmed.contains("T002R800x800M000")
        {
            let fallback_url = trimmed.replace("T002R800x800M000", "T002R500x500M000");
            debug!(
                "QQ Music 800x800 cover returned 404, retrying 500x500 fallback: {}",
                fallback_url
            );
            let fb_resp = self
                .build_cover_download_request(&fallback_url)
                .send()
                .await
                .map_err(|e| AppError::Network(format!("下载封面失败 ({fallback_url}): {e}")))?;
            return Self::read_and_validate_cover_response(fb_resp, &fallback_url).await;
        }

        Self::read_and_validate_cover_response(resp, trimmed).await
    }

    fn build_cover_download_request(&self, url: &str) -> reqwest::RequestBuilder {
        let mut req = self.client.get(url);
        let lower_url = url.to_ascii_lowercase();
        if lower_url.contains("cnhifi.net") {
            req = req.header(reqwest::header::REFERER, "https://hr.cnhifi.net/");
        } else if lower_url.contains("music.126.net") || lower_url.contains("163.com") {
            req = req
                .header(reqwest::header::REFERER, "https://music.163.com/")
                .header(reqwest::header::USER_AGENT, NETEASE_BROWSER_UA);
        } else if lower_url.contains("gtimg.cn") || lower_url.contains("qq.com") {
            req = req
                .header(reqwest::header::REFERER, "https://y.qq.com/")
                .header(reqwest::header::USER_AGENT, NETEASE_BROWSER_UA);
        }
        req
    }

    async fn read_and_validate_cover_response(
        resp: reqwest::Response,
        url: &str,
    ) -> AppResult<(Vec<u8>, String)> {
        if !resp.status().is_success() {
            return Err(AppError::Network(format!(
                "封面服务器返回 HTTP {}: {url}",
                resp.status()
            )));
        }

        if let Some(cl) = resp.content_length() {
            if cl > MAX_IMAGE_BYTES as u64 {
                return Err(AppError::InvalidInput(format!(
                    "远程封面超过 15 MB 上限（{cl} 字节）"
                )));
            }
        }

        let bytes = read_bounded_bytes(resp, MAX_IMAGE_BYTES, COVER_DOWNLOAD_CHUNK_TIMEOUT)
            .await
            .map_err(|e| AppError::Network(format!("读取封面数据失败: {e}")))?;
        let ext = Self::validate_image_bytes(&bytes)?;
        Ok((bytes, ext.to_string()))
    }

    /// Download `image_url` and atomically write `<folder_path>/cover.<ext>`, removing any
    /// conflicting old `cover.*` with a different extension.
    pub async fn save_cover_url_to_folder(
        &self,
        image_url: &str,
        folder_path: &Path,
    ) -> AppResult<PathBuf> {
        let (bytes, ext) = self.download_image_bytes(image_url).await?;
        write_cover_to_folder_atomic(&bytes, &ext, folder_path)
    }

    /// Download an online cover URL and apply it to a local library album (and optionally embed
    /// into its audio files).
    pub async fn apply_cover_url_to_local_album(
        &self,
        album_id: &str,
        image_url: &str,
        embed_to_tracks: bool,
    ) -> AppResult<AlbumCoverUpdateResult> {
        let (bytes, ext) = self.download_image_bytes(image_url).await?;
        self.apply_cover_bytes_to_local_album(album_id, &bytes, &ext, embed_to_tracks, "manual")
            .await
    }

    /// Read a user-selected local image file, validate its magic bytes, and apply it to a local
    /// album (and optionally embed into its tracks).
    pub async fn apply_cover_file_to_local_album(
        &self,
        album_id: &str,
        source_file_path: &str,
        embed_to_tracks: bool,
    ) -> AppResult<AlbumCoverUpdateResult> {
        let path = PathBuf::from(source_file_path.trim());
        if !path.is_file() {
            return Err(AppError::NotFound(format!(
                "所选封面图片文件不存在: {}",
                path.display()
            )));
        }
        let bytes = fs::read(&path)?;
        let ext = Self::validate_image_bytes(&bytes)?;
        self.apply_cover_bytes_to_local_album(album_id, &bytes, ext, embed_to_tracks, "local_file")
            .await
    }

    /// Scan tracks of `album_id`, extract the first embedded cover via `lofty`, write
    /// `<album.folder_path>/cover.<ext>`, update DB, and emit `library:cover-updated`.
    pub async fn extract_embedded_cover_for_local_album(
        &self,
        album_id: &str,
    ) -> AppResult<AlbumCoverUpdateResult> {
        let tracks = self.db.get_album_tracks(album_id)?;
        if tracks.is_empty() {
            return Err(AppError::NotFound(format!(
                "未找到专辑曲目记录: {album_id}"
            )));
        }

        let unique_paths: Vec<PathBuf> = {
            let mut seen = HashSet::new();
            let mut out = Vec::new();
            for t in &tracks {
                let key = t.file_path.to_ascii_lowercase();
                if seen.insert(key) {
                    out.push(PathBuf::from(&t.file_path));
                }
            }
            out
        };

        let extracted = tokio::task::spawn_blocking(move || -> Option<(Vec<u8>, &'static str)> {
            for p in unique_paths {
                if !p.is_file() {
                    continue;
                }
                if let Ok(Some(found)) = extract_audio_cover(&p) {
                    if found.0.len() <= MAX_IMAGE_BYTES {
                        return Some(found);
                    }
                }
            }
            None
        })
        .await
        .map_err(|e| AppError::Internal(format!("提取内嵌封面线程异常: {e}")))?;

        let Some((bytes, ext)) = extracted else {
            return Err(AppError::NotFound(
                "该专辑的音频文件中未包含内嵌封面".to_string(),
            ));
        };

        self.apply_cover_bytes_to_local_album(album_id, &bytes, ext, false, "embedded")
            .await
    }

    pub(crate) async fn apply_cover_bytes_to_local_album(
        &self,
        album_id: &str,
        bytes: &[u8],
        ext: &str,
        embed_to_tracks: bool,
        source_tag: &str,
    ) -> AppResult<AlbumCoverUpdateResult> {
        let album = self
            .db
            .get_local_album(album_id)?
            .ok_or_else(|| AppError::NotFound(format!("未找到本地专辑: {album_id}")))?;
        let norm_ext = normalize_cover_ext(ext);
        let folder = PathBuf::from(&album.folder_path);

        let (saved_path, written_to_folder) =
            match write_cover_to_folder_atomic(bytes, norm_ext, &folder) {
                Ok(p) => (p, true),
                Err(folder_err) => {
                    warn!(
                        "Could not write cover directly into {} ({folder_err}); falling back to app cover cache",
                        folder.display()
                    );
                    let cache_dir = Database::default_data_dir().join("covers");
                    fs::create_dir_all(&cache_dir)?;
                    let cache_path = cache_dir.join(format!("{album_id}.{norm_ext}"));
                    write_bytes_atomic_direct(&cache_path, bytes)?;
                    (cache_path, false)
                }
            };

        let mut embedded_tracks_updated: u32 = 0;
        if embed_to_tracks {
            let tracks = self.db.get_album_tracks(album_id)?;
            let mut seen = HashSet::new();
            let mut file_paths = Vec::new();
            for t in tracks {
                let key = t.file_path.to_ascii_lowercase();
                if seen.insert(key) {
                    file_paths.push(PathBuf::from(t.file_path));
                }
            }
            let img_bytes = bytes.to_vec();
            let mime = ext_to_mime(norm_ext);
            embedded_tracks_updated = tokio::task::spawn_blocking(move || {
                let mut count = 0u32;
                for p in file_paths {
                    if !p.is_file() {
                        continue;
                    }
                    match write_audio_cover(&p, &img_bytes, mime) {
                        Ok(true) => count = count.saturating_add(1),
                        Ok(false) => {}
                        Err(err) => {
                            warn!(
                                "Non-fatal failure embedding cover into {}: {err}",
                                p.display()
                            );
                        }
                    }
                }
                count
            })
            .await
            .unwrap_or(0);
        }

        let now = Utc::now().timestamp().max(1);
        let updated_at = if album.cover_updated_at >= now {
            album.cover_updated_at.saturating_add(1)
        } else {
            now
        };
        let cover_path_str = saved_path.to_string_lossy().into_owned();
        let cover_thumb_path =
            thumb_cache::resolve_or_generate_thumb_320_blocking(Some(&cover_path_str));
        self.db
            .update_local_album_cover(album_id, Some(&cover_path_str), updated_at)?;
        let _ = self
            .db
            .record_cover_fetch_attempt(album_id, "matched", Some(source_tag));

        let result = AlbumCoverUpdateResult {
            album_id: album_id.to_string(),
            cover_path: Some(cover_path_str),
            cover_thumb_path,
            cover_updated_at: updated_at,
            written_to_folder,
            embedded_tracks_updated,
        };
        self.emit_cover_updated(&result);
        Ok(result)
    }

    /// Background batch cover补全: scans all local albums missing cover art on disk, skips
    /// recent `not_found` attempts (7-day cooldown unless `force_retry`), tries folder/embedded
    /// extraction first and then multi-source online search (`score >= 0.45`).
    pub async fn auto_fetch_missing_covers(
        &self,
        force_retry: bool,
    ) -> AppResult<AutoFetchCoversSummary> {
        if self
            .auto_running
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return Ok(AutoFetchCoversSummary {
                checked_count: 0,
                updated_count: 0,
                skipped_count: 0,
                failed_count: 0,
            });
        }
        let _guard = AutoRunningGuard(Arc::clone(&self.auto_running));

        let all_albums = self.db.list_local_albums(None, None, false)?;
        let now = Utc::now().timestamp();

        let mut skipped_count: u32 = 0;
        let mut work_albums = Vec::new();

        for album in all_albums {
            let cover_exists = album
                .cover_path
                .as_deref()
                .map(str::trim)
                .filter(|p| !p.is_empty())
                .map(|p| Path::new(p).is_file())
                .unwrap_or(false);
            if cover_exists {
                continue;
            }

            if !force_retry {
                if let Ok(Some((last_ts, status))) = self.db.get_cover_fetch_attempt(&album.id) {
                    if status == "not_found" && now.saturating_sub(last_ts) < AUTO_FETCH_COOLDOWN_SECS
                    {
                        skipped_count = skipped_count.saturating_add(1);
                        continue;
                    }
                }
            }

            work_albums.push(album);
        }

        let total = work_albums.len() as u32;
        if total == 0 {
            self.emit_cover_progress(&CoverAutoProgressEvent {
                running: false,
                done: 0,
                total: 0,
                updated: 0,
                current_album_title: String::new(),
            });
            return Ok(AutoFetchCoversSummary {
                checked_count: 0,
                updated_count: 0,
                skipped_count,
                failed_count: 0,
            });
        }

        self.emit_cover_progress(&CoverAutoProgressEvent {
            running: true,
            done: 0,
            total,
            updated: 0,
            current_album_title: work_albums[0].title.clone(),
        });

        let done_counter = Arc::new(AtomicU32::new(0));
        let updated_counter = Arc::new(AtomicU32::new(0));
        let failed_counter = Arc::new(AtomicU32::new(0));

        let svc = self.clone();
        stream::iter(work_albums)
            .map(|album| {
                let svc = svc.clone();
                let done_c = Arc::clone(&done_counter);
                let upd_c = Arc::clone(&updated_counter);
                let fail_c = Arc::clone(&failed_counter);
                async move {
                    let mut matched = false;

                    // 1) Quick disk re-check (e.g. artwork/ subfolder cover)
                    let folder = PathBuf::from(&album.folder_path);
                    if let Some(disk_img) = find_folder_cover(&folder) {
                        let cover_str = disk_img.to_string_lossy().into_owned();
                        let updated_at = Utc::now().timestamp();
                        if svc
                            .db
                            .update_local_album_cover(&album.id, Some(&cover_str), updated_at)
                            .is_ok()
                        {
                            let _ = svc.db.record_cover_fetch_attempt(
                                &album.id,
                                "matched",
                                Some("folder"),
                            );
                            let cover_thumb_path =
                                thumb_cache::resolve_or_generate_thumb_320_blocking(Some(
                                    &cover_str,
                                ));
                            svc.emit_cover_updated(&AlbumCoverUpdateResult {
                                album_id: album.id.clone(),
                                cover_path: Some(cover_str),
                                cover_thumb_path,
                                cover_updated_at: updated_at,
                                written_to_folder: true,
                                embedded_tracks_updated: 0,
                            });
                            matched = true;
                        }
                    }

                    // 2) Fast embedded cover extraction
                    if !matched && svc.extract_embedded_cover_for_local_album(&album.id).await.is_ok() {
                        matched = true;
                    }

                    // 3) Multi-source online cover search (top 2 candidates with score >= 0.45)
                    if !matched {
                        if let Ok(candidates) = svc
                            .search_online_covers(&album.artist, &album.title, None)
                            .await
                        {
                            for cand in candidates
                                .into_iter()
                                .filter(|c| c.score >= AUTO_FETCH_MIN_SCORE)
                                .take(2)
                            {
                                match svc.download_image_bytes(&cand.image_url).await {
                                    Ok((bytes, ext)) => {
                                        if svc
                                            .apply_cover_bytes_to_local_album(
                                                &album.id,
                                                &bytes,
                                                &ext,
                                                false,
                                                &cand.source,
                                            )
                                            .await
                                            .is_ok()
                                        {
                                            info!(
                                                "Auto-fetched cover for '{}' from {} (score={:.2})",
                                                album.title, cand.source, cand.score
                                            );
                                            matched = true;
                                            break;
                                        }
                                    }
                                    Err(err) => {
                                        debug!(
                                            "Auto-fetch candidate download failed for '{}': {err}",
                                            album.title
                                        );
                                    }
                                }
                            }
                        }

                        if !matched {
                            let _ =
                                svc.db
                                    .record_cover_fetch_attempt(&album.id, "not_found", None);
                        }
                        tokio::time::sleep(Duration::from_millis(120)).await;
                    }

                    if matched {
                        upd_c.fetch_add(1, Ordering::SeqCst);
                    } else {
                        fail_c.fetch_add(1, Ordering::SeqCst);
                    }
                    let done = done_c.fetch_add(1, Ordering::SeqCst) + 1;
                    let updated = upd_c.load(Ordering::SeqCst);
                    svc.emit_cover_progress(&CoverAutoProgressEvent {
                        running: true,
                        done,
                        total,
                        updated,
                        current_album_title: album.title,
                    });
                }
            })
            .buffer_unordered(2)
            .collect::<Vec<()>>()
            .await;

        let final_updated = updated_counter.load(Ordering::SeqCst);
        let final_failed = failed_counter.load(Ordering::SeqCst);
        self.emit_cover_progress(&CoverAutoProgressEvent {
            running: false,
            done: total,
            total,
            updated: final_updated,
            current_album_title: String::new(),
        });

        Ok(AutoFetchCoversSummary {
            checked_count: total,
            updated_count: final_updated,
            skipped_count,
            failed_count: final_failed,
        })
    }

    /// Fire-and-forget background task trigger for `auto_fetch_missing_covers`.
    pub fn spawn_auto_fetch_missing_covers(&self, force_retry: bool) {
        let svc = self.clone();
        let fut = async move {
            if let Err(err) = svc.auto_fetch_missing_covers(force_retry).await {
                warn!("Background auto_fetch_missing_covers failed: {err}");
            }
        };
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(fut);
        } else {
            tauri::async_runtime::spawn(fut);
        }
    }

    fn emit_cover_updated(&self, payload: &AlbumCoverUpdateResult) {
        if let Ok(guard) = self.app_handle.lock() {
            if let Some(ref handle) = *guard {
                let _ = handle.emit(LIBRARY_COVER_UPDATED_EVENT, payload);
            }
        }
    }

    fn emit_cover_progress(&self, payload: &CoverAutoProgressEvent) {
        if let Ok(guard) = self.app_handle.lock() {
            if let Some(ref handle) = *guard {
                let _ = handle.emit(LIBRARY_COVER_PROGRESS_EVENT, payload);
            }
        }
    }
}

/// Clean & normalize `(artist, album)` for online artwork searches:
/// decodes HTML entities, strips format/spec brackets & audio tokens (`[FLAC_96kHz_24bit]`,
/// `[WAV 24bit]`, `(24bit/96kHz)`, `Hi-Res`, `DSD64/128`, `MQA`, `SACD`, `Deluxe Edition`,
/// `Remastered`, years, etc.), removes redundant artist prefix from album title, and collapses
/// whitespace.
pub fn normalize_album_query(artist: &str, album: &str) -> (String, String) {
    let raw_artist = decode_html_entities(artist.trim());
    let raw_album = decode_html_entities(album.trim());

    let mut clean_artist = strip_audio_noise(&raw_artist);
    if clean_artist.eq_ignore_ascii_case("unknown artist") || clean_artist == "未知艺人" {
        clean_artist.clear();
    }

    let mut clean_album = strip_audio_noise(&raw_album);

    // Strip redundant leading artist prefix inside album title (e.g. "WENDY - Cerulean Verge")
    if !clean_artist.is_empty() {
        clean_album = strip_leading_artist_prefix(&clean_album, &clean_artist);
    }

    // Preserve literal album title (e.g. "1989") if aggressive noise stripping emptied it
    if clean_album.is_empty() && !raw_album.trim().is_empty() {
        clean_album = raw_album.split_whitespace().collect::<Vec<_>>().join(" ");
    }

    (clean_artist, clean_album)
}

pub(crate) fn strip_audio_noise(input: &str) -> String {
    if input.trim().is_empty() {
        return String::new();
    }
    let mut s = if let Some(re) = square_bracket_re() {
        re.replace_all(input, " ").into_owned()
    } else {
        input.to_string()
    };
    if let Some(re) = paren_noise_re() {
        s = re.replace_all(&s, " ").into_owned();
    }

    // Run format token pass to fixed point so consecutive tokens sharing spaces/separators
    // (e.g. "Hi-Res DSD64 MQA SACD Deluxe Edition Remastered") are all cleanly removed.
    if let Some(re) = format_tokens_re() {
        for _ in 0..10 {
            let next = re.replace_all(&s, " ");
            if next == s {
                break;
            }
            s = next.into_owned();
        }
    }

    // Only remove standalone 4-digit years when meaningful non-year title text remains
    let without_year = if let Some(re) = trailing_year_re() {
        re.replace_all(&s, " ").into_owned()
    } else {
        s.clone()
    };
    let without_year_clean = cleanup_delimiters(&without_year);
    if !without_year_clean.is_empty() {
        s = without_year_clean;
    } else {
        s = cleanup_delimiters(&s);
    }

    s
}

fn cleanup_delimiters(input: &str) -> String {
    let replaced = input
        .replace("[]", " ")
        .replace("()", " ")
        .replace("【】", " ")
        .replace("（）", " ");
    let collapsed = replaced.split_whitespace().collect::<Vec<_>>().join(" ");
    collapsed
        .trim_matches(|c: char| matches!(c, '-' | '–' | '—' | '/' | '|' | '·' | '_' | ' '))
        .trim()
        .to_string()
}

fn strip_leading_artist_prefix(album: &str, artist: &str) -> String {
    let album_chars: Vec<char> = album.chars().collect();
    let artist_chars: Vec<char> = artist.chars().collect();
    if album_chars.len() <= artist_chars.len() {
        return album.to_string();
    }
    let prefix: String = album_chars[..artist_chars.len()].iter().collect();
    if !prefix.eq_ignore_ascii_case(artist) {
        return album.to_string();
    }
    let rest: String = album_chars[artist_chars.len()..].iter().collect();
    let trimmed_rest = rest.trim_start();
    for sep in ["-", "–", "—", ":", "：", "/", "|"] {
        if let Some(after_sep) = trimmed_rest.strip_prefix(sep) {
            let candidate = after_sep.trim();
            if !candidate.is_empty() {
                return candidate.to_string();
            }
        }
    }
    album.to_string()
}

/// Score an online cover candidate (`0.0..=1.0`) from normalized album/artist token similarity
/// plus resolution & cached-site bonuses.
pub fn score_cover_candidate(
    target_artist: &str,
    target_album: &str,
    cand_artist: &str,
    cand_album: &str,
    width: u32,
    source: &str,
) -> f32 {
    let (_, clean_cand_album) = normalize_album_query(cand_artist, cand_album);
    let clean_cand_artist = strip_audio_noise(cand_artist);

    let album_sim = if target_album.trim().is_empty() {
        0.0
    } else {
        let s1 = text_similarity(target_album, &clean_cand_album);
        let s2 = text_similarity(target_album, cand_album);
        s1.max(s2)
    };

    let artist_sim = if target_artist.trim().is_empty() {
        0.0
    } else {
        text_similarity(target_artist, &clean_cand_artist)
            .max(text_similarity(target_artist, cand_artist))
    };

    let derivative_noise = (is_derivative_cover_or_karaoke(cand_album)
        || is_derivative_cover_or_karaoke(cand_artist))
        && !is_derivative_cover_or_karaoke(target_album)
        && !is_derivative_cover_or_karaoke(target_artist);

    let mut base_text = match (target_artist.trim().is_empty(), target_album.trim().is_empty()) {
        (false, false) => {
            if is_various_artists_label(target_artist) {
                let effective_artist_sim = if is_various_artists_label(&clean_cand_artist)
                    || is_various_artists_label(cand_artist)
                {
                    1.0
                } else {
                    artist_sim
                };
                0.80 * album_sim + 0.20 * effective_artist_sim
            } else if artist_sim >= 0.35 {
                0.60 * album_sim + 0.40 * artist_sim
            } else {
                // Candidate artist does NOT match target artist (`artist_sim < 0.35`).
                // Only permit localized cross-script artist relaxation (e.g. "WENDY" vs "웬디")
                // when ALL of the following hold:
                // 1) Target & candidate artists use disjoint scripts (one ASCII, one CJK/Kana/Hangul),
                // 2) Target album title is distinctive (NEVER generic like "BEST COLLECTION",
                //    "Greatest Hits", "Live", "Collection", or short <= 4 chars),
                // 3) Album title matches almost verbatim (`album_sim >= 0.90`), and
                // 4) Candidate is not a karaoke / tribute / music-box cover knockoff.
                let allow_localized_script_relax =
                    is_cross_script_artist_pair(target_artist, &clean_cand_artist)
                        && !is_generic_compilation_or_short_title(target_album)
                        && album_sim >= 0.90
                        && !derivative_noise;
                if allow_localized_script_relax {
                    0.68 * album_sim
                } else {
                    // Strict cross-artist rejection: prevent unrelated artists who happen to share
                    // an album title (e.g. "The Nerves - Best Collection" for "山口百恵 - BEST COLLECTION")
                    // from ever passing auto-fetch or optical Tier-4 thresholds.
                    (0.18 * album_sim + 0.35 * artist_sim).min(0.24)
                }
            }
        }
        (true, false) => {
            let combined_cand = format!("{clean_cand_artist} {clean_cand_album}");
            album_sim.max(text_similarity(target_album, &combined_cand))
        }
        (false, true) => artist_sim,
        (true, true) => 0.0,
    };

    if derivative_noise {
        base_text *= 0.18;
    }

    if base_text <= 0.0 {
        return 0.0;
    }

    // Scale base text score into 0.0..=0.90 so resolution & site-match bonuses cleanly
    // differentiate high-res vs low-res exact matches without saturating at 1.0.
    let mut score = base_text * 0.90;

    // Resolution bonus
    let res_bonus = if width >= 1000 {
        0.08
    } else if width >= 600 {
        0.05
    } else if width >= 300 {
        0.02
    } else {
        0.0
    };
    score += res_bonus;

    // Slight priority bonus for verified cached hr.cnhifi.net site artwork when title matches
    if source == "site" && album_sim >= 0.60 {
        score += 0.06;
    }

    score.clamp(0.0, 1.0)
}

pub(crate) fn text_similarity(a: &str, b: &str) -> f32 {
    let norm_a = compact_alnum_lower(a);
    let norm_b = compact_alnum_lower(b);
    if norm_a.is_empty() || norm_b.is_empty() {
        return 0.0;
    }
    if norm_a == norm_b {
        return 1.0;
    }
    if norm_a.contains(&norm_b) || norm_b.contains(&norm_a) {
        let min_len = norm_a.chars().count().min(norm_b.chars().count()) as f32;
        let max_len = norm_a.chars().count().max(norm_b.chars().count()).max(1) as f32;
        return (0.76 + 0.22 * (min_len / max_len)).min(0.98);
    }

    let tok_a = tokenize_for_similarity(a);
    let tok_b = tokenize_for_similarity(b);
    if tok_a.is_empty() || tok_b.is_empty() {
        return 0.0;
    }
    let intersection = tok_a.intersection(&tok_b).count() as f32;
    if intersection == 0.0 {
        return 0.0;
    }
    let recall = intersection / (tok_a.len() as f32);
    let union = tok_a.union(&tok_b).count().max(1) as f32;
    let jaccard = intersection / union;
    (0.60 * recall + 0.40 * jaccard).clamp(0.0, 0.95)
}

fn fold_cjk_variant(ch: char) -> char {
    match ch {
        '恵' => '惠',
        '沢' => '泽',
        '浜' => '滨',
        '桜' => '樱',
        '島' => '岛',
        '國' => '国',
        '榮' => '荣',
        '張' => '张',
        '鄧' => '邓',
        '麗' => '丽',
        '譚' => '谭',
        '詠' => '咏',
        '陳' => '陈',
        '學' => '学',
        '劉' => '刘',
        '華' => '华',
        '傑' => '杰',
        '倫' => '伦',
        '龍' | '竜' => '龙',
        '樂' => '乐',
        '愛' => '爱',
        '戀' => '恋',
        '風' => '风',
        '雲' => '云',
        '夢' => '梦',
        '語' => '语',
        '選' => '选',
        '輯' => '辑',
        '會' => '会',
        '場' => '场',
        '實' => '实',
        '錄' => '录',
        '傳' => '传',
        '說' => '说',
        '歲' => '岁',
        '聲' => '声',
        '響' => '响',
        '時' => '时',
        '間' => '间',
        '東' => '东',
        '驛' | '駅' => '驿',
        '氣' => '气',
        '團' => '团',
        '亞' => '亚',
        '萬' => '万',
        '葉' => '叶',
        '紅' => '红',
        '藍' => '蓝',
        '綠' => '绿',
        '黃' => '黄',
        '黒' => '黑',
        '銀' => '银',
        _ => ch,
    }
}

pub(crate) fn is_various_artists_label(artist: &str) -> bool {
    let lower = artist.trim().to_lowercase();
    matches!(
        lower.as_str(),
        "various artists"
            | "various"
            | "v.a."
            | "va"
            | "ヴァリアス・アーティスト"
            | "ヴァリアス"
            | "群星"
            | "合辑"
            | "合輯"
            | "soundtrack"
            | "original soundtrack"
            | "ost"
    )
}

pub(crate) fn is_derivative_cover_or_karaoke(text: &str) -> bool {
    let lower = text.to_lowercase();
    [
        "karaoke",
        "カラオケ",
        "歌っちゃ王",
        "オルゴール",
        "orgel",
        "music box",
        "tribute",
        "トリビュート",
        "伴奏",
        "原曲歌手",
        "オリジナルアーティスト",
        "ガイドメロディ",
        "lullaby rendition",
        "8-bit",
    ]
    .iter()
    .any(|kw| lower.contains(kw))
}

pub(crate) fn is_cross_script_artist_pair(a: &str, b: &str) -> bool {
    let a_trim = a.trim();
    let b_trim = b.trim();
    if a_trim.is_empty()
        || b_trim.is_empty()
        || is_various_artists_label(a_trim)
        || is_various_artists_label(b_trim)
    {
        return false;
    }
    let a_cjk = has_cjk_or_korean(a_trim);
    let b_cjk = has_cjk_or_korean(b_trim);
    let a_latin = a_trim.chars().any(|c| c.is_ascii_alphabetic());
    let b_latin = b_trim.chars().any(|c| c.is_ascii_alphabetic());
    (a_cjk && !a_latin && b_latin && !b_cjk) || (b_cjk && !b_latin && a_latin && !a_cjk)
}

pub(crate) fn is_generic_compilation_or_short_title(album: &str) -> bool {
    let compact = compact_alnum_lower(album);
    if compact.chars().count() <= 4 {
        return true;
    }

    let mut word_tokens: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut cur_is_cjk: Option<bool> = None;
    for ch in album.chars() {
        if is_cjk_or_korean_char(ch) {
            if cur_is_cjk == Some(false) && !cur.is_empty() {
                word_tokens.push(std::mem::take(&mut cur));
            }
            cur_is_cjk = Some(true);
            cur.push(fold_cjk_variant(ch));
        } else if ch.is_alphanumeric() {
            if cur_is_cjk == Some(true) && !cur.is_empty() {
                word_tokens.push(std::mem::take(&mut cur));
            }
            cur_is_cjk = Some(false);
            for lc in ch.to_lowercase() {
                cur.push(lc);
            }
        } else if !cur.is_empty() {
            word_tokens.push(std::mem::take(&mut cur));
            cur_is_cjk = None;
        }
    }
    if !cur.is_empty() {
        word_tokens.push(cur);
    }

    if word_tokens.is_empty() {
        return true;
    }

    word_tokens.iter().all(|tok| {
        if tok.chars().all(|c| c.is_ascii_digit()) {
            return true;
        }
        matches!(
            tok.as_str(),
            "best"
                | "collection"
                | "collections"
                | "greatest"
                | "hits"
                | "hit"
                | "golden"
                | "super"
                | "complete"
                | "anthology"
                | "essential"
                | "essentials"
                | "ultimate"
                | "definitive"
                | "very"
                | "singles"
                | "single"
                | "selection"
                | "selections"
                | "selected"
                | "works"
                | "favorites"
                | "favourites"
                | "classic"
                | "classics"
                | "masterpieces"
                | "chronicles"
                | "history"
                | "live"
                | "concert"
                | "unplugged"
                | "acoustic"
                | "session"
                | "sessions"
                | "deluxe"
                | "special"
                | "limited"
                | "collector"
                | "collectors"
                | "anniversary"
                | "remastered"
                | "remaster"
                | "edition"
                | "version"
                | "vol"
                | "volume"
                | "disc"
                | "cd"
                | "part"
                | "pt"
                | "no"
                | "the"
                | "of"
                | "and"
                | "in"
                | "at"
                | "for"
                | "from"
                | "a"
                | "an"
                | "my"
                | "all"
                | "time"
                | "years"
                | "i"
                | "ii"
                | "iii"
                | "iv"
                | "v"
                | "ベスト"
                | "コレクション"
                | "ゴールデン"
                | "スーパー"
                | "コンプリート"
                | "シングル"
                | "シングルス"
                | "セレクション"
                | "ヒッツ"
                | "グレイテスト"
                | "アンソロジー"
                | "ライブ"
                | "全曲集"
                | "大全集"
                | "精选"
                | "精选集"
                | "精选辑"
                | "全集"
                | "金曲"
                | "经典"
                | "新歌"
                | "演唱会"
                | "音乐会"
        )
    })
}

fn compact_alnum_lower(input: &str) -> String {
    input
        .chars()
        .filter(|c| c.is_alphanumeric())
        .map(fold_cjk_variant)
        .flat_map(|c| c.to_lowercase())
        .collect()
}

fn tokenize_for_similarity(input: &str) -> HashSet<String> {
    let mut tokens = HashSet::new();
    let mut ascii_word = String::new();

    for ch in input.chars() {
        if is_cjk_or_korean_char(ch) {
            if !ascii_word.is_empty() {
                tokens.insert(std::mem::take(&mut ascii_word));
            }
            tokens.insert(fold_cjk_variant(ch).to_string());
        } else if ch.is_alphanumeric() {
            for lc in ch.to_lowercase() {
                ascii_word.push(lc);
            }
        } else if !ascii_word.is_empty() {
            tokens.insert(std::mem::take(&mut ascii_word));
        }
    }
    if !ascii_word.is_empty() {
        tokens.insert(ascii_word);
    }
    tokens
}

pub(crate) fn rewrite_itunes_artwork_url(raw_url: &str, target_suffix: &str) -> String {
    if let Some(re) = itunes_dim_re() {
        if re.is_match(raw_url) {
            return re.replace(raw_url, target_suffix).into_owned();
        }
    }
    raw_url.replace("100x100bb", target_suffix.trim_end_matches(".jpg"))
}

fn sanitize_lucene(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        if matches!(
            ch,
            '"' | '\\' | '+' | '-' | '!' | '(' | ')' | '{' | '}' | '[' | ']' | '^' | '~' | '*' | '?' | ':' | '/'
        ) {
            out.push(' ');
        } else {
            out.push(ch);
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn is_cjk_or_korean_char(ch: char) -> bool {
    ('\u{4E00}'..='\u{9FFF}').contains(&ch)
        || ('\u{3400}'..='\u{4DBF}').contains(&ch)
        || ('\u{AC00}'..='\u{D7AF}').contains(&ch)
        || ('\u{3040}'..='\u{30FF}').contains(&ch)
}

pub(crate) fn has_cjk_or_korean(s: &str) -> bool {
    s.chars().any(is_cjk_or_korean_char)
}

pub(crate) fn has_hangul(s: &str) -> bool {
    s.chars()
        .any(|c| ('\u{AC00}'..='\u{D7AF}').contains(&c) || ('\u{3130}'..='\u{318F}').contains(&c))
}

pub(crate) fn has_kana(s: &str) -> bool {
    s.chars().any(|c| ('\u{3040}'..='\u{30FF}').contains(&c))
}

pub(crate) fn source_rank(source: &str) -> u8 {
    match source {
        "site" => 0,
        "itunes" => 1,
        "musicbrainz" => 2,
        "netease" => 3,
        "qqmusic" => 4,
        "deezer" => 5,
        _ => 6,
    }
}

fn normalize_cover_ext(ext: &str) -> &'static str {
    match ext.trim().to_ascii_lowercase().as_str() {
        "png" => "png",
        "webp" => "webp",
        _ => "jpg",
    }
}

fn ext_to_mime(ext: &str) -> &'static str {
    match ext {
        "png" => "image/png",
        "webp" => "image/webp",
        _ => "image/jpeg",
    }
}

pub(crate) fn short_md5(input: &str) -> String {
    let mut hasher = Md5::new();
    hasher.update(input.as_bytes());
    let full = hex::encode(hasher.finalize());
    full[..12].to_string()
}

fn write_bytes_atomic_direct(dest: &Path, bytes: &[u8]) -> AppResult<()> {
    let Some(parent) = dest.parent() else {
        fs::write(dest, bytes)?;
        return Ok(());
    };
    let tmp_path = parent.join(format!(".cover_tmp_{}", uuid::Uuid::new_v4().simple()));
    if let Err(err) = fs::write(&tmp_path, bytes) {
        let _ = fs::remove_file(&tmp_path);
        return Err(err.into());
    }
    if dest.exists() {
        let _ = fs::remove_file(dest);
    }
    if let Err(err) = fs::rename(&tmp_path, dest) {
        let _ = fs::remove_file(&tmp_path);
        return Err(err.into());
    }
    Ok(())
}

fn write_cover_to_folder_atomic(
    bytes: &[u8],
    ext: &str,
    folder_path: &Path,
) -> AppResult<PathBuf> {
    if !folder_path.is_dir() {
        return Err(AppError::NotFound(format!(
            "专辑目录不存在: {}",
            folder_path.display()
        )));
    }
    let norm_ext = normalize_cover_ext(ext);
    let target = folder_path.join(format!("cover.{norm_ext}"));
    write_bytes_atomic_direct(&target, bytes)?;

    // Clean up any stale `cover.*` with a different image extension
    if let Ok(entries) = fs::read_dir(folder_path) {
        for entry in entries.flatten() {
            let p = entry.path();
            if !p.is_file() || p == target {
                continue;
            }
            let stem_is_cover = p
                .file_stem()
                .and_then(|s| s.to_str())
                .map(|s| s.eq_ignore_ascii_case("cover"))
                .unwrap_or(false);
            let ext_is_img = p
                .extension()
                .and_then(|e| e.to_str())
                .map(|e| matches!(e.to_ascii_lowercase().as_str(), "jpg" | "jpeg" | "png" | "webp"))
                .unwrap_or(false);
            if stem_is_cover && ext_is_img {
                let _ = fs::remove_file(&p);
            }
        }
    }

    Ok(target)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{LocalAlbum, LocalTrack};
    use tempfile::TempDir;

    fn make_valid_png(len: usize) -> Vec<u8> {
        let mut buf = vec![0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A];
        buf.resize(len.max(1024), 0x42);
        buf
    }

    fn make_valid_jpg(len: usize) -> Vec<u8> {
        let mut buf = vec![0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10, b'J', b'F', b'I', b'F'];
        buf.resize(len.max(1024), 0x33);
        buf
    }

    fn make_valid_webp(len: usize) -> Vec<u8> {
        let mut buf = Vec::with_capacity(len.max(1024));
        buf.extend_from_slice(b"RIFF");
        buf.extend_from_slice(&2048u32.to_le_bytes());
        buf.extend_from_slice(b"WEBP");
        buf.resize(len.max(1024), 0x55);
        buf
    }

    fn make_minimal_flac(path: &Path) {
        let mut buf = Vec::with_capacity(64);
        buf.extend_from_slice(b"fLaC");
        buf.push(0x80);
        buf.extend_from_slice(&[0x00, 0x00, 34]);
        buf.extend_from_slice(&4096u16.to_be_bytes());
        buf.extend_from_slice(&4096u16.to_be_bytes());
        buf.extend_from_slice(&[0u8; 6]);
        let packed: u64 =
            ((96_000u64 & 0xF_FFFF) << 44) | (1u64 << 41) | ((23u64 & 0x1F) << 36) | 96_000;
        buf.extend_from_slice(&packed.to_be_bytes());
        buf.extend_from_slice(&[0u8; 16]);
        fs::write(path, &buf).unwrap();
    }

    #[test]
    fn normalize_album_query_strips_formats_entities_and_artist_prefix() {
        let (a1, t1) = normalize_album_query(
            "WENDY",
            "WENDY - Cerulean Verge [FLAC_96kHz_24bit]",
        );
        assert_eq!(a1, "WENDY");
        assert_eq!(t1, "Cerulean Verge");

        let (a2, t2) = normalize_album_query(
            "&amp;#50924;&amp;#46356;",
            "Cerulean Verge (24bit/96kHz) Hi-Res DSD64 MQA SACD Deluxe Edition Remastered 2025",
        );
        assert_eq!(a2, "웬디");
        assert_eq!(t2, "Cerulean Verge");

        // Numeric album title like "1989" must not be stripped to empty
        let (a3, t3) = normalize_album_query("Taylor Swift", "1989 (Deluxe Edition) [WAV 24bit]");
        assert_eq!(a3, "Taylor Swift");
        assert_eq!(t3, "1989");

        // Unknown Artist collapses to empty artist
        let (a4, t4) = normalize_album_query("Unknown Artist", "Kind of Blue [DSD128]");
        assert_eq!(a4, "");
        assert_eq!(t4, "Kind of Blue");

        // iTunes artwork URL rewrite must never produce `.jpg.jpg`
        assert_eq!(
            rewrite_itunes_artwork_url(
                "https://is1-ssl.mzstatic.com/image/thumb/Music/v4/aa/100x100bb.jpg",
                "1200x1200bb.jpg"
            ),
            "https://is1-ssl.mzstatic.com/image/thumb/Music/v4/aa/1200x1200bb.jpg"
        );
        assert_eq!(
            rewrite_itunes_artwork_url(
                "https://is1-ssl.mzstatic.com/image/thumb/Music/v4/aa/100x100bb.png",
                "300x300bb.jpg"
            ),
            "https://is1-ssl.mzstatic.com/image/thumb/Music/v4/aa/300x300bb.jpg"
        );
    }

    #[test]
    fn validate_image_bytes_checks_magic_and_size_bounds() {
        assert_eq!(
            ArtworkService::validate_image_bytes(&make_valid_jpg(2048)).unwrap(),
            "jpg"
        );
        assert_eq!(
            ArtworkService::validate_image_bytes(&make_valid_png(2048)).unwrap(),
            "png"
        );
        assert_eq!(
            ArtworkService::validate_image_bytes(&make_valid_webp(2048)).unwrap(),
            "webp"
        );

        // Too small (< 1024 bytes)
        assert!(ArtworkService::validate_image_bytes(&[0xFF, 0xD8, 0xFF, 0xE0]).is_err());

        // Invalid magic bytes (e.g., HTML error page)
        let html_bytes = vec![b'<'; 2048];
        assert!(ArtworkService::validate_image_bytes(&html_bytes).is_err());

        // Too large (> 15 MiB)
        let mut huge = vec![0xFF, 0xD8, 0xFF, 0xE0];
        huge.resize(MAX_IMAGE_BYTES + 1, 0x00);
        assert!(ArtworkService::validate_image_bytes(&huge).is_err());
    }

    #[test]
    fn score_cover_candidate_ranks_exact_high_res_highest() {
        let exact_hi = score_cover_candidate(
            "WENDY",
            "Cerulean Verge",
            "WENDY",
            "Cerulean Verge",
            1200,
            "itunes",
        );
        let exact_low = score_cover_candidate(
            "WENDY",
            "Cerulean Verge",
            "WENDY",
            "Cerulean Verge",
            250,
            "deezer",
        );
        let partial = score_cover_candidate(
            "WENDY",
            "Cerulean Verge",
            "WENDY",
            "Cerulean",
            1200,
            "itunes",
        );
        let unrelated = score_cover_candidate(
            "WENDY",
            "Cerulean Verge",
            "Miles Davis",
            "Kind of Blue",
            1200,
            "itunes",
        );

        assert!(exact_hi > 0.95);
        assert!(exact_hi > exact_low);
        assert!(exact_hi > partial);
        assert!(partial > unrelated);
        assert!(unrelated < AUTO_FETCH_MIN_SCORE);

        // Korean localized artist still passes auto-fetch threshold when distinctive album matches
        let korean_artist = score_cover_candidate(
            "WENDY",
            "Cerulean Verge",
            "웬디",
            "Cerulean Verge",
            1200,
            "itunes",
        );
        assert!(korean_artist >= AUTO_FETCH_MIN_SCORE);

        // Regression test: generic compilation titles like "BEST COLLECTION" or "Greatest Hits"
        // MUST NEVER match an unrelated artist ("The Nerves", "氣志團", "My Little Lover"),
        // while genuine same-artist hits ("山口百恵" / "山口百惠" - "Momoe Yamaguchi Best Collection")
        // score > 0.85!
        let wrong_western_punk = score_cover_candidate(
            "山口百恵",
            "BEST COLLECTION",
            "The Nerves",
            "Best Collection",
            1200,
            "itunes",
        );
        let wrong_jp_band = score_cover_candidate(
            "山口百恵",
            "BEST COLLECTION",
            "氣志團",
            "Best Collection",
            1200,
            "itunes",
        );
        let karaoke_knockoff = score_cover_candidate(
            "山口百恵",
            "BEST COLLECTION",
            "歌っちゃ王",
            "秋桜(カラオケ)[原曲歌手:山口百恵] - Single",
            1200,
            "itunes",
        );
        let genuine_momoe = score_cover_candidate(
            "山口百恵",
            "BEST COLLECTION",
            "山口百惠",
            "Momoe Yamaguchi Best Collection",
            1000,
            "netease",
        );
        assert!(
            wrong_western_punk < 0.30,
            "Cross-artist 'The Nerves' must be strictly rejected, got {wrong_western_punk}"
        );
        assert!(
            wrong_jp_band < 0.30,
            "Cross-artist '氣志團' must be strictly rejected, got {wrong_jp_band}"
        );
        assert!(
            karaoke_knockoff < 0.20,
            "Karaoke knockoff must be strictly rejected, got {karaoke_knockoff}"
        );
        assert!(
            genuine_momoe > 0.85,
            "Authentic Momoe Yamaguchi Best Collection (with Shinjitai/Traditional CJK fold) must score > 0.85, got {genuine_momoe}"
        );
    }

    #[tokio::test]
    async fn apply_cover_file_to_local_album_writes_folder_embeds_flac_and_replaces_ext() {
        let tmp = TempDir::new().unwrap();
        let album_dir = tmp.path().join("WENDY - Cerulean Verge");
        fs::create_dir_all(&album_dir).unwrap();

        let flac_path = album_dir.join("01 - Fireproof.flac");
        make_minimal_flac(&flac_path);

        let db = Database::new_in_memory().unwrap();
        let now = Utc::now().timestamp();
        let album = LocalAlbum {
            id: "alb_wendy".to_string(),
            title: "Cerulean Verge".to_string(),
            artist: "WENDY".to_string(),
            format_badge: "FLAC 24bit/96kHz".to_string(),
            sample_rate: 96_000,
            bit_depth: 24,
            cover_path: None,
            cover_updated_at: 0,
            folder_path: album_dir.to_string_lossy().into_owned(),
            track_count: 1,
            total_duration_secs: 200.0,
            is_favorite: false,
            added_at: now,
            ..Default::default()
        };
        db.upsert_local_album(&album).unwrap();

        let track = LocalTrack {
            id: "tr_wendy_1".to_string(),
            album_id: "alb_wendy".to_string(),
            disc_no: 1,
            track_no: 1,
            title: "Fireproof".to_string(),
            artist: "WENDY".to_string(),
            file_path: flac_path.to_string_lossy().into_owned(),
            cue_path: None,
            cover_path: None,
            start_secs: 0.0,
            end_secs: None,
            duration_secs: 200.0,
            format: "FLAC".to_string(),
            sample_rate: 96_000,
            bit_depth: 24,
            channels: 2,
            bitrate_kbps: 3000,
            is_favorite: false,
            ..Default::default()
        };
        db.replace_album_tracks("alb_wendy", &[track]).unwrap();

        let svc = ArtworkService::new(db.clone()).unwrap();

        // 1) Apply PNG cover with embed_to_tracks = true
        let src_png = tmp.path().join("picked_cover.png");
        let png_bytes = make_valid_png(4096);
        fs::write(&src_png, &png_bytes).unwrap();

        let res1 = svc
            .apply_cover_file_to_local_album("alb_wendy", src_png.to_str().unwrap(), true)
            .await
            .unwrap();
        assert!(res1.written_to_folder);
        assert_eq!(res1.embedded_tracks_updated, 1);
        assert!(res1.cover_updated_at > 0);

        let expected_png = album_dir.join("cover.png");
        assert!(expected_png.is_file());
        assert_eq!(fs::read(&expected_png).unwrap(), png_bytes);
        assert_eq!(
            res1.cover_path.as_deref(),
            Some(expected_png.to_string_lossy().as_ref())
        );

        let reloaded = db.get_local_album("alb_wendy").unwrap().unwrap();
        assert_eq!(
            reloaded.cover_path.as_deref(),
            Some(expected_png.to_string_lossy().as_ref())
        );
        assert!(reloaded.cover_updated_at > 0);

        let (embedded_bytes, embedded_ext) = extract_audio_cover(&flac_path).unwrap().unwrap();
        assert_eq!(embedded_ext, "png");
        assert_eq!(embedded_bytes, png_bytes);

        // 2) Replace with JPEG cover -> old `cover.png` must be removed cleanly
        let src_jpg = tmp.path().join("picked_cover.jpg");
        let jpg_bytes = make_valid_jpg(3072);
        fs::write(&src_jpg, &jpg_bytes).unwrap();

        let res2 = svc
            .apply_cover_file_to_local_album("alb_wendy", src_jpg.to_str().unwrap(), false)
            .await
            .unwrap();
        let expected_jpg = album_dir.join("cover.jpg");
        assert!(expected_jpg.is_file());
        assert!(!expected_png.exists(), "Old cover.png must be removed when replaced by cover.jpg");
        assert_eq!(
            res2.cover_path.as_deref(),
            Some(expected_jpg.to_string_lossy().as_ref())
        );
        assert_eq!(res2.embedded_tracks_updated, 0);
    }

    #[tokio::test]
    async fn read_bounded_bytes_and_json_enforce_chunked_and_content_length_caps() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        const TEST_CAP: usize = 4096;
        let ok_bytes_payload = vec![0x5Au8; 2048];
        let ok_bytes_srv = ok_bytes_payload.clone();

        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind loopback");
        let addr = listener.local_addr().expect("local addr");

        let server = tokio::spawn(async move {
            for _ in 0..5 {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let mut req_buf = [0u8; 2048];
                let n = sock.read(&mut req_buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&req_buf[..n]);
                let first_line = req.lines().next().unwrap_or("");

                if first_line.contains("/chunked-bytes-ok") {
                    let hdr = "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n";
                    if sock.write_all(hdr.as_bytes()).await.is_ok() {
                        for chunk in ok_bytes_srv.chunks(1024) {
                            let len_line = format!("{:x}\r\n", chunk.len());
                            if sock.write_all(len_line.as_bytes()).await.is_err()
                                || sock.write_all(chunk).await.is_err()
                                || sock.write_all(b"\r\n").await.is_err()
                            {
                                break;
                            }
                        }
                        let _ = sock.write_all(b"0\r\n\r\n").await;
                    }
                } else if first_line.contains("/chunked-bytes-over") {
                    let hdr = "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n";
                    if sock.write_all(hdr.as_bytes()).await.is_ok() {
                        let chunk = vec![0xCDu8; 1024];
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
                } else if first_line.contains("/cl-over") {
                    let hdr = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        TEST_CAP * 4
                    );
                    let _ = sock.write_all(hdr.as_bytes()).await;
                } else if first_line.contains("/chunked-json-ok") {
                    let hdr = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n";
                    let p1 = b"{\"ok\":true,";
                    let p2 = b"\"title\":\"Kind of Blue\"}";
                    if sock.write_all(hdr.as_bytes()).await.is_ok() {
                        for chunk in [p1.as_slice(), p2.as_slice()] {
                            let len_line = format!("{:x}\r\n", chunk.len());
                            if sock.write_all(len_line.as_bytes()).await.is_err()
                                || sock.write_all(chunk).await.is_err()
                                || sock.write_all(b"\r\n").await.is_err()
                            {
                                break;
                            }
                        }
                        let _ = sock.write_all(b"0\r\n\r\n").await;
                    }
                } else if first_line.contains("/chunked-json-over") {
                    let hdr = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n";
                    if sock.write_all(hdr.as_bytes()).await.is_ok() {
                        let prefix = b"{\"blob\":\"";
                        let _ = sock
                            .write_all(format!("{:x}\r\n", prefix.len()).as_bytes())
                            .await;
                        let _ = sock.write_all(prefix).await;
                        let _ = sock.write_all(b"\r\n").await;
                        let chunk = vec![b'a'; 1024];
                        let len_line = format!("{:x}\r\n", chunk.len());
                        for _ in 0..16 {
                            if sock.write_all(len_line.as_bytes()).await.is_err()
                                || sock.write_all(&chunk).await.is_err()
                                || sock.write_all(b"\r\n").await.is_err()
                            {
                                break;
                            }
                        }
                        let suffix = b"\"}";
                        let _ = sock
                            .write_all(format!("{:x}\r\n", suffix.len()).as_bytes())
                            .await;
                        let _ = sock.write_all(suffix).await;
                        let _ = sock.write_all(b"\r\n0\r\n\r\n").await;
                    }
                }
                let _ = sock.shutdown().await;
            }
        });

        let client = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(5))
            .build()
            .unwrap();
        let base = format!("http://{addr}");

        let resp_ok = client
            .get(format!("{base}/chunked-bytes-ok"))
            .send()
            .await
            .unwrap();
        let got_bytes = read_bounded_bytes(resp_ok, TEST_CAP, Duration::from_secs(5))
            .await
            .expect("chunked bytes within cap must succeed");
        assert_eq!(got_bytes, ok_bytes_payload);

        let resp_over = client
            .get(format!("{base}/chunked-bytes-over"))
            .send()
            .await
            .unwrap();
        let err_over = read_bounded_bytes(resp_over, TEST_CAP, Duration::from_secs(5))
            .await
            .expect_err("oversized chunked bytes must fail");
        assert!(err_over.contains("exceeded limit"), "unexpected err: {err_over}");

        let resp_cl = client.get(format!("{base}/cl-over")).send().await.unwrap();
        let err_cl = read_bounded_bytes(resp_cl, TEST_CAP, Duration::from_secs(5))
            .await
            .expect_err("oversized Content-Length must fail upfront");
        assert!(err_cl.contains("Content-Length"), "unexpected err: {err_cl}");

        let resp_json_ok = client
            .get(format!("{base}/chunked-json-ok"))
            .send()
            .await
            .unwrap();
        let got_json: Value =
            read_bounded_json(resp_json_ok, TEST_CAP, Duration::from_secs(5))
                .await
                .expect("valid chunked json within cap must parse");
        assert_eq!(got_json.get("ok").and_then(Value::as_bool), Some(true));
        assert_eq!(
            got_json.get("title").and_then(Value::as_str),
            Some("Kind of Blue")
        );

        let resp_json_over = client
            .get(format!("{base}/chunked-json-over"))
            .send()
            .await
            .unwrap();
        let err_json_over =
            read_bounded_json::<Value>(resp_json_over, TEST_CAP, Duration::from_secs(5))
                .await
                .expect_err("oversized chunked json must be rejected");
        assert!(
            err_json_over.contains("exceeded limit"),
            "unexpected err: {err_json_over}"
        );

        let _ = server.await;
    }
}
