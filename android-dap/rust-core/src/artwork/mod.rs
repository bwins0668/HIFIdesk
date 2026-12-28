use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{Cursor, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, UNIX_EPOCH};

use chrono::Utc;
use futures_util::stream::{self, StreamExt};
use lofty::config::{ParseOptions, WriteOptions};
use lofty::file::{AudioFile, FileType, TaggedFileExt};
use lofty::picture::{MimeType, Picture, PictureType};
use lofty::probe::Probe;
use lofty::tag::{Tag, TagExt, TagType};
use md5::{Digest, Md5};
use once_cell::sync::Lazy;
use crate::SafeRegex;
use regex::Regex;
use serde_json::Value;
use tracing::{debug, info, warn};

use crate::db::Database;
use crate::error::{AppError, AppResult};
use crate::models::{
    AlbumCoverUpdateResult, AutoFetchCoversSummary, CoverAutoProgressEvent, EventSink,
    NoopEventSink, OnlineCoverCandidate,
};
use crate::site::parser::decode_html_entities;

pub const LIBRARY_COVER_UPDATED_EVENT: &str = "library:cover-updated";
pub const LIBRARY_COVER_PROGRESS_EVENT: &str = "library:cover-progress";

const MIN_IMAGE_BYTES: usize = 1024;
const MAX_IMAGE_BYTES: usize = 15 * 1024 * 1024;
pub const MAX_COVER_SEARCH_JSON_BYTES: usize = 4 * 1024 * 1024;
const AUTO_FETCH_COOLDOWN_SECS: i64 = 7 * 86_400;
const AUTO_FETCH_MIN_SCORE: f32 = 0.72;
const USER_AGENT: &str = "HiResDesk/1.0 (https://github.com/hiresdesk)";

static ARTWORK_HTTP_CLIENT: Lazy<reqwest::Client> = Lazy::new(|| {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(12))
        .connect_timeout(Duration::from_secs(6))
        .tcp_nodelay(true)
        .pool_max_idle_per_host(2)
        .user_agent(USER_AGENT)
        .redirect(reqwest::redirect::Policy::limited(6))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new())
});

const COVER_EXTENSIONS: &[&str] = &["jpg", "jpeg", "png", "webp"];
const MAX_DSF_ID3_BYTES: u64 = 32 * 1024 * 1024;

static SQUARE_BRACKET_RE: SafeRegex =
    SafeRegex::new(|| Regex::new(r"(?i)[\[【][^\]】]*[\]】]").ok());
static PAREN_NOISE_RE: SafeRegex = SafeRegex::new(|| {
    Regex::new(
        r"(?i)[\(（][^)）]*(?:flac|wav|dsd\d*|mqa|sacd|xrcd|hi-?res|hires|alac|ape|mp3|bit|khz|mhz|remaster\w*|deluxe|edition|version|limited|anniversary|mono|stereo|母带|无损|分轨|\b(?:19|20)\d{2}\b)[^)）]*[\)）]",
    )
    .ok()
});
static FORMAT_TOKENS_RE: SafeRegex = SafeRegex::new(|| {
    Regex::new(
        r"(?i)(?:^|[\s_\-/|·])(?:flac|wav|alac|ape|aiff|mqa|sacd|xrcd|hqcd|shm-?cd|k2hd|hi-?res|hires|dsd\s*(?:64|128|256|512|1024)?|(?:16|24|32)\s*bit(?:\s*[/\-_]\s*\d+(?:\.\d+)?\s*k?hz)?|\d+(?:\.\d+)?\s*(?:khz|mhz)|(?:super\s+)?deluxe\s*(?:edition|version)?|(?:special|limited|anniversary|expanded|collector'?s?)\s*(?:edition|version)|remastered|remaster|reissue)(?:$|[\s_\-/|·])",
    )
    .ok()
});
static TRAILING_YEAR_RE: SafeRegex =
    SafeRegex::new(|| Regex::new(r"(?:^|[\s\-–—/|·])(?:19|20)\d{2}(?:$|[\s\-–—/|·])").ok());
static ITUNES_DIM_RE: SafeRegex =
    SafeRegex::new(|| Regex::new(r"(?i)\d+x\d+bb(?:\.[a-z0-9]+)?$").ok());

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
    db: Database,
    client: reqwest::Client,
    event_sink: Arc<RwLock<Arc<dyn EventSink>>>,
    cover_cache_dir: Arc<RwLock<Option<PathBuf>>>,
    auto_running: Arc<AtomicBool>,
}

impl ArtworkService {
    pub fn new(db: Database) -> AppResult<Self> {
        Self::with_event_sink(db, Arc::new(NoopEventSink), None)
    }

    pub fn with_event_sink(
        db: Database,
        event_sink: Arc<dyn EventSink>,
        cover_cache_dir: Option<PathBuf>,
    ) -> AppResult<Self> {
        let client = ARTWORK_HTTP_CLIENT.clone();

        Ok(Self {
            db,
            client,
            event_sink: Arc::new(RwLock::new(event_sink)),
            cover_cache_dir: Arc::new(RwLock::new(cover_cache_dir)),
            auto_running: Arc::new(AtomicBool::new(false)),
        })
    }

    pub fn set_event_sink(&self, sink: Arc<dyn EventSink>) {
        if let Ok(mut guard) = self.event_sink.write() {
            *guard = sink;
        }
    }

    pub fn set_cover_cache_dir(&self, dir: PathBuf) {
        if let Ok(mut guard) = self.cover_cache_dir.write() {
            *guard = Some(dir);
        }
    }

    fn fallback_cover_cache_dir(&self) -> PathBuf {
        if let Ok(guard) = self.cover_cache_dir.read() {
            if let Some(ref dir) = *guard {
                return dir.clone();
            }
        }
        Database::default_data_dir().join("covers")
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

    /// Concurrently query 4 zero-key artwork sources (Cached Site, iTunes 1200x1200,
    /// Deezer 1000x1000, MusicBrainz+CAA) with per-source error isolation, candidate scoring,
    /// deduplication, and descending score sort.
    pub async fn search_online_covers(
        &self,
        artist: &str,
        album: &str,
        custom_query: Option<&str>,
    ) -> AppResult<Vec<OnlineCoverCandidate>> {
        let (clean_artist, clean_album) = normalize_album_query(artist, album);
        let custom_clean = custom_query
            .map(|q| decode_html_entities(q.trim()))
            .map(|q| q.split_whitespace().collect::<Vec<_>>().join(" "))
            .filter(|q| !q.is_empty());

        let effective_query = if let Some(ref q) = custom_clean {
            q.clone()
        } else {
            match (clean_artist.is_empty(), clean_album.is_empty()) {
                (false, false) => format!("{clean_artist} {clean_album}"),
                (true, false) => clean_album.clone(),
                (false, true) => clean_artist.clone(),
                (true, true) => String::new(),
            }
        };

        if effective_query.trim().is_empty() {
            return Ok(Vec::new());
        }

        let target_artist_for_score = if custom_clean.is_some() {
            ""
        } else {
            clean_artist.as_str()
        };
        let target_album_for_score = custom_clean.as_deref().unwrap_or(clean_album.as_str());

        let (site_res, itunes_res, deezer_res, mb_res) = tokio::join!(
            self.search_cached_site_source(&clean_artist, &clean_album, custom_clean.as_deref()),
            self.search_itunes_source(&effective_query),
            self.search_deezer_source(&effective_query),
            self.search_musicbrainz_source(
                &clean_artist,
                &clean_album,
                &effective_query,
                custom_clean.is_some()
            ),
        );

        let mut raw_candidates = Vec::new();
        raw_candidates.extend(site_res);
        raw_candidates.extend(itunes_res);
        raw_candidates.extend(deezer_res);
        raw_candidates.extend(mb_res);

        // Score & deduplicate by normalized image_url
        let mut by_url: HashMap<String, OnlineCoverCandidate> = HashMap::new();
        for mut cand in raw_candidates {
            if cand.image_url.trim().is_empty() {
                continue;
            }
            cand.score = score_cover_candidate(
                target_artist_for_score,
                target_album_for_score,
                &cand.artist,
                &cand.title,
                cand.width,
                &cand.source,
            );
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

    async fn search_cached_site_source(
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

    async fn search_itunes_source(&self, query: &str) -> Vec<OnlineCoverCandidate> {
        let mut results = self.fetch_itunes_with_country(query, None).await;
        if results.is_empty() && has_cjk_or_korean(query) {
            let fallback_countries: &[&str] = if has_hangul(query) {
                &["kr", "jp", "cn"]
            } else if has_kana(query) {
                &["jp", "cn"]
            } else {
                &["cn", "jp"]
            };
            for country in fallback_countries {
                results = self.fetch_itunes_with_country(query, Some(country)).await;
                if !results.is_empty() {
                    break;
                }
            }
        }
        results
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

        let raw = match crate::read_http_bytes_bounded(
            resp,
            MAX_COVER_SEARCH_JSON_BYTES,
            "iTunes 封面检索 JSON",
        )
        .await
        {
            Ok(b) => b,
            Err(err) => {
                debug!("iTunes body read rejected: {err}");
                return Vec::new();
            }
        };
        let json: Value = match serde_json::from_slice(&raw) {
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

    async fn search_deezer_source(&self, query: &str) -> Vec<OnlineCoverCandidate> {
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

        let raw = match crate::read_http_bytes_bounded(
            resp,
            MAX_COVER_SEARCH_JSON_BYTES,
            "Deezer 封面检索 JSON",
        )
        .await
        {
            Ok(b) => b,
            Err(err) => {
                debug!("Deezer body read rejected: {err}");
                return Vec::new();
            }
        };
        let json: Value = match serde_json::from_slice(&raw) {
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

    async fn search_musicbrainz_source(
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

        let raw = match crate::read_http_bytes_bounded(
            resp,
            MAX_COVER_SEARCH_JSON_BYTES,
            "MusicBrainz 封面检索 JSON",
        )
        .await
        {
            Ok(b) => b,
            Err(err) => {
                debug!("MusicBrainz body read rejected: {err}");
                return Vec::new();
            }
        };
        let json: Value = match serde_json::from_slice(&raw) {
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

        let mut req = self.client.get(trimmed);
        if trimmed.to_ascii_lowercase().contains("cnhifi.net") {
            req = req.header(reqwest::header::REFERER, "https://hr.cnhifi.net/");
        }

        let resp = req
            .send()
            .await
            .map_err(|e| AppError::Network(format!("下载封面失败 ({trimmed}): {e}")))?;
        if !resp.status().is_success() {
            return Err(AppError::Network(format!(
                "封面服务器返回 HTTP {}: {trimmed}",
                resp.status()
            )));
        }

        let bytes =
            crate::read_http_bytes_bounded(resp, MAX_IMAGE_BYTES, "在线封面图片").await?;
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
    /// Download an online cover URL and apply it to a local library album (and optionally embed
    /// into its audio files), writing `cover.<ext>` to the album folder by default.
    pub async fn apply_cover_url_to_local_album(
        &self,
        album_id: &str,
        image_url: &str,
        embed_to_tracks: bool,
    ) -> AppResult<AlbumCoverUpdateResult> {
        self.apply_cover_url_to_local_album_with_opts(
            album_id,
            image_url,
            true,
            embed_to_tracks,
        )
        .await
    }

    /// Download an online cover URL and apply it to a local library album, strictly honoring
    /// `write_to_folder` (`false` saves strictly to `covers_dir` without mutating the user's
    /// album folder) and `embed_to_tracks`.
    pub async fn apply_cover_url_to_local_album_with_opts(
        &self,
        album_id: &str,
        image_url: &str,
        write_to_folder: bool,
        embed_to_tracks: bool,
    ) -> AppResult<AlbumCoverUpdateResult> {
        let (bytes, ext) = self.download_image_bytes(image_url).await?;
        self.apply_cover_bytes_to_local_album(
            album_id,
            &bytes,
            &ext,
            write_to_folder,
            embed_to_tracks,
            "manual",
        )
        .await
    }

    /// Read a user-selected local image file, validate its magic bytes, and apply it to a local
    /// album (and optionally embed into its tracks), writing `cover.<ext>` to the album folder
    /// by default.
    pub async fn apply_cover_file_to_local_album(
        &self,
        album_id: &str,
        source_file_path: &str,
        embed_to_tracks: bool,
    ) -> AppResult<AlbumCoverUpdateResult> {
        self.apply_cover_file_to_local_album_with_opts(
            album_id,
            source_file_path,
            true,
            embed_to_tracks,
        )
        .await
    }

    /// Read a user-selected local image file, validate its magic bytes, and apply it to a local
    /// album while strictly honoring `write_to_folder` and `embed_to_tracks`.
    pub async fn apply_cover_file_to_local_album_with_opts(
        &self,
        album_id: &str,
        source_file_path: &str,
        write_to_folder: bool,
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
        self.apply_cover_bytes_to_local_album(
            album_id,
            &bytes,
            ext,
            write_to_folder,
            embed_to_tracks,
            "local_file",
        )
        .await
    }

    /// Scan tracks of `album_id`, extract the first embedded cover via `lofty`, write
    /// `<album.folder_path>/cover.<ext>`, update DB, and emit `library:cover-updated`.
    pub async fn extract_embedded_cover_for_local_album(
        &self,
        album_id: &str,
    ) -> AppResult<AlbumCoverUpdateResult> {
        self.extract_embedded_cover_for_local_album_with_opts(album_id, true)
            .await
    }

    /// Scan tracks of `album_id`, extract the first embedded cover via `lofty` / DSF ID3v2,
    /// persist to the album folder (when `write_to_folder == true`) or `covers_dir` (when `false`),
    /// update DB, and emit `library:cover-updated`.
    pub async fn extract_embedded_cover_for_local_album_with_opts(
        &self,
        album_id: &str,
        write_to_folder: bool,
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
                if t.file_path.starts_with("sacd-iso://")
                    || t.cue_path
                        .as_deref()
                        .is_some_and(|cp| cp.starts_with("sacd-iso://"))
                {
                    continue;
                }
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

        self.apply_cover_bytes_to_local_album(
            album_id,
            &bytes,
            ext,
            write_to_folder,
            false,
            "embedded",
        )
        .await
    }

    /// Extract embedded cover art from a single audio file (`.dsf`/`.dff`/`.wav`/`.aiff`/`.flac`/etc.)
    /// into a deterministic `covers_dir/emb_<md5>.<ext>` cache file keyed by `(path, mtime, size)`.
    /// Normalizes `audio-cover://`, `sacd-iso://`, and `embedded-cue://` URIs when needed.
    pub fn extract_single_file_embedded_cover_cached(
        &self,
        audio_path: &Path,
    ) -> AppResult<Option<PathBuf>> {
        let resolved = normalize_embedded_cover_source_path(audio_path);
        if resolved.as_os_str().is_empty() {
            return Ok(None);
        }

        let meta = match fs::metadata(&resolved) {
            Ok(m) if m.is_file() => m,
            _ => return Ok(None),
        };
        let file_size = meta.len();
        let (mtime_secs, mtime_nanos) = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| (d.as_secs(), d.subsec_nanos()))
            .unwrap_or((0, 0));

        let key_path = resolved.to_string_lossy().replace('\\', "/");
        let cache_key_input = format!("{key_path}|{mtime_secs}.{mtime_nanos}|{file_size}");
        let mut hasher = Md5::new();
        hasher.update(cache_key_input.as_bytes());
        let hash_hex = hex::encode(hasher.finalize());

        let covers_dir = self.fallback_cover_cache_dir();
        for ext in ["jpg", "png", "webp", "bmp"] {
            let cached = covers_dir.join(format!("emb_{hash_hex}.{ext}"));
            if fs::metadata(&cached)
                .map(|m| m.is_file() && m.len() >= 16)
                .unwrap_or(false)
            {
                return Ok(Some(cached));
            }
        }

        let extracted = match crate::audio::scanner::extract_audio_cover(&resolved)? {
            Some(found) => Some(found),
            None if resolved
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("dff")) =>
            {
                extract_dff_id3_cover(&resolved)
            }
            None => None,
        };

        let Some((bytes, _hint_ext)) = extracted else {
            return Ok(None);
        };
        let Some(valid_ext) = detect_valid_embedded_cover_magic(&bytes) else {
            return Ok(None);
        };

        fs::create_dir_all(&covers_dir)?;
        let dest = covers_dir.join(format!("emb_{hash_hex}.{valid_ext}"));
        if !fs::metadata(&dest)
            .map(|m| m.is_file() && m.len() == bytes.len() as u64)
            .unwrap_or(false)
        {
            if let Err(err) = write_bytes_atomic_direct(&dest, &bytes) {
                if !fs::metadata(&dest)
                    .map(|m| m.is_file() && m.len() == bytes.len() as u64)
                    .unwrap_or(false)
                {
                    return Err(err);
                }
            }
        }

        Ok(Some(dest))
    }

    async fn apply_cover_bytes_to_local_album(
        &self,
        album_id: &str,
        bytes: &[u8],
        ext: &str,
        write_to_folder: bool,
        embed_to_tracks: bool,
        source_tag: &str,
    ) -> AppResult<AlbumCoverUpdateResult> {
        let album = self
            .db
            .get_local_album(album_id)?
            .ok_or_else(|| AppError::NotFound(format!("未找到本地专辑: {album_id}")))?;
        let norm_ext = normalize_cover_ext(ext);
        let folder = PathBuf::from(&album.folder_path);
        let folder_is_shared = crate::audio::scanner::is_shared_or_singles_dir(&folder)
            || self
                .db
                .list_local_albums_by_folder(&album.folder_path)
                .map(|v| v.len() > 1)
                .unwrap_or(false);

        let (saved_path, written_to_folder) = if write_to_folder && !folder_is_shared {
            match write_cover_to_folder_atomic(bytes, norm_ext, &folder) {
                Ok(p) => (p, true),
                Err(folder_err) => {
                    warn!(
                        "Could not write cover directly into {} ({folder_err}); falling back to app cover cache",
                        folder.display()
                    );
                    let cache_dir = self.fallback_cover_cache_dir();
                    let cache_path =
                        write_cover_to_cache_atomic(bytes, norm_ext, album_id, &cache_dir)?;
                    (cache_path, false)
                }
            }
        } else {
            let cache_dir = self.fallback_cover_cache_dir();
            let cache_path = write_cover_to_cache_atomic(bytes, norm_ext, album_id, &cache_dir)?;
            (cache_path, false)
        };

        let mut embedded_tracks_updated: u32 = 0;
        if embed_to_tracks {
            let tracks = self.db.get_album_tracks(album_id)?;
            let mut seen = HashSet::new();
            let mut file_paths = Vec::new();
            for t in tracks {
                if t.file_path.starts_with("sacd-iso://")
                    || t.cue_path
                        .as_deref()
                        .is_some_and(|cp| cp.starts_with("sacd-iso://"))
                {
                    continue;
                }
                let p = PathBuf::from(&t.file_path);
                if p.extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| e.eq_ignore_ascii_case("iso"))
                {
                    continue;
                }
                let key = t.file_path.to_ascii_lowercase();
                if seen.insert(key) {
                    file_paths.push(p);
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

        let updated_at = Utc::now().timestamp();
        let cover_path_str = saved_path.to_string_lossy().into_owned();
        self.db
            .update_local_album_cover(album_id, Some(&cover_path_str), updated_at)?;
        let _ = self
            .db
            .record_cover_fetch_attempt(album_id, "matched", Some(source_tag));

        let result = AlbumCoverUpdateResult {
            album_id: album_id.to_string(),
            cover_path: Some(cover_path_str),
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
                .map(|p| {
                    if crate::audio::scanner::is_audio_cover_uri(p) {
                        crate::audio::scanner::decode_audio_cover_uri(p)
                            .is_some_and(|decoded| Path::new(&decoded).is_file())
                    } else {
                        Path::new(p).is_file()
                    }
                })
                .unwrap_or(false);
            if cover_exists {
                continue;
            }

            if !force_retry {
                if let Ok(Some((last_ts, status))) = self.db.get_cover_fetch_attempt(&album.id) {
                    if status == "not_found"
                        && now.saturating_sub(last_ts) < AUTO_FETCH_COOLDOWN_SECS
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

                    // 1) Quick disk re-check (ONLY on dedicated single-album folders, never shared/singles dirs)
                    let folder = PathBuf::from(&album.folder_path);
                    let folder_is_shared = crate::audio::scanner::is_shared_or_singles_dir(&folder)
                        || svc
                            .db
                            .list_local_albums_by_folder(&album.folder_path)
                            .map(|v| v.len() > 1)
                            .unwrap_or(false);
                    if !folder_is_shared {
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
                                svc.emit_cover_updated(&AlbumCoverUpdateResult {
                                    album_id: album.id.clone(),
                                    cover_path: Some(cover_str),
                                    cover_updated_at: updated_at,
                                    written_to_folder: true,
                                    embedded_tracks_updated: 0,
                                });
                                matched = true;
                            }
                        }
                    }

                    // 2) Fast embedded cover extraction (cached to covers_dir without mutating rip folder)
                    if !matched
                        && svc
                            .extract_embedded_cover_for_local_album_with_opts(&album.id, false)
                            .await
                            .is_ok()
                    {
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
                            let _ = svc.db.record_cover_fetch_attempt(
                                &album.id,
                                "not_found",
                                None,
                            );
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
            std::thread::spawn(move || {
                if let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    rt.block_on(fut);
                }
            });
        }
    }

    fn emit_cover_updated(&self, payload: &AlbumCoverUpdateResult) {
        if let Ok(json) = serde_json::to_string(payload) {
            if let Ok(guard) = self.event_sink.read() {
                guard.emit_json(LIBRARY_COVER_UPDATED_EVENT, &json);
            }
        }
    }

    fn emit_cover_progress(&self, payload: &CoverAutoProgressEvent) {
        if let Ok(json) = serde_json::to_string(payload) {
            if let Ok(guard) = self.event_sink.read() {
                guard.emit_json(LIBRARY_COVER_PROGRESS_EVENT, &json);
            }
        }
    }
}

/// Clean & normalize `(artist, album)` for online artwork searches.
pub fn normalize_album_query(artist: &str, album: &str) -> (String, String) {
    let raw_artist = decode_html_entities(artist.trim());
    let raw_album = decode_html_entities(album.trim());

    let mut clean_artist = strip_audio_noise(&raw_artist);
    if clean_artist.eq_ignore_ascii_case("unknown artist") || clean_artist == "未知艺人" {
        clean_artist.clear();
    }

    let mut clean_album = strip_audio_noise(&raw_album);

    if !clean_artist.is_empty() {
        clean_album = strip_leading_artist_prefix(&clean_album, &clean_artist);
    }

    if clean_album.is_empty() && !raw_album.trim().is_empty() {
        clean_album = raw_album.split_whitespace().collect::<Vec<_>>().join(" ");
    }

    (clean_artist, clean_album)
}

fn strip_audio_noise(input: &str) -> String {
    if input.trim().is_empty() {
        return String::new();
    }
    let mut s = SQUARE_BRACKET_RE.replace_all(input, " ").into_owned();
    s = PAREN_NOISE_RE.replace_all(&s, " ").into_owned();

    for _ in 0..10 {
        let next = FORMAT_TOKENS_RE.replace_all(&s, " ");
        if next == s {
            break;
        }
        s = next.into_owned();
    }

    let without_year = TRAILING_YEAR_RE.replace_all(&s, " ").into_owned();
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

    let target_artist_is_specific = !target_artist.trim().is_empty()
        && !target_artist.trim().eq_ignore_ascii_case("various artists")
        && !target_artist.trim().eq_ignore_ascii_case("unknown artist")
        && target_artist.trim() != "群星"
        && target_artist.trim() != "未知艺人";

    let base_text = match (
        target_artist.trim().is_empty(),
        target_album.trim().is_empty(),
    ) {
        (false, false) => {
            if album_sim <= 0.0 {
                return 0.0;
            }
            // Reject cross-artist collisions (e.g. Artist A's song getting Artist B's identically named cover).
            if target_artist_is_specific && !clean_cand_artist.is_empty() && artist_sim < 0.25 {
                return (0.36 * album_sim).min(0.38);
            }
            0.62 * album_sim + 0.38 * artist_sim
        }
        (true, false) => {
            let combined_cand = format!("{clean_cand_artist} {clean_cand_album}");
            album_sim.max(text_similarity(target_album, &combined_cand))
        }
        (false, true) => artist_sim,
        (true, true) => 0.0,
    };

    if base_text <= 0.0 {
        return 0.0;
    }

    let mut score = base_text * 0.90;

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

    if source == "site" && album_sim >= 0.70 {
        score += 0.06;
    }

    if !target_album.trim().is_empty() && album_sim < 0.40 {
        score = score.min(0.45);
    }

    score.clamp(0.0, 1.0)
}

fn text_similarity(a: &str, b: &str) -> f32 {
    let norm_a = compact_alnum_lower(a);
    let norm_b = compact_alnum_lower(b);
    if norm_a.is_empty() || norm_b.is_empty() {
        return 0.0;
    }
    if norm_a == norm_b {
        return 1.0;
    }
    let len_a = norm_a.chars().count();
    let len_b = norm_b.chars().count();
    let min_len = len_a.min(len_b);
    let max_len = len_a.max(len_b).max(1);
    let min_required = if has_cjk_or_korean(&norm_a) && has_cjk_or_korean(&norm_b) {
        2
    } else {
        3
    };
    if min_len >= min_required
        && min_len * 2 >= max_len
        && (norm_a.contains(&norm_b) || norm_b.contains(&norm_a))
    {
        return (0.76 + 0.22 * (min_len as f32 / max_len as f32)).min(0.98);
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

fn compact_alnum_lower(input: &str) -> String {
    input
        .chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(|c| c.to_lowercase())
        .collect()
}

fn flush_cjk_run_tokens(cjk_run: &mut Vec<char>, tokens: &mut HashSet<String>) {
    if cjk_run.is_empty() {
        return;
    }
    if cjk_run.len() == 1 {
        tokens.insert(cjk_run[0].to_string());
    } else {
        for pair in cjk_run.windows(2) {
            let mut bigram = String::with_capacity(8);
            bigram.push(pair[0]);
            bigram.push(pair[1]);
            tokens.insert(bigram);
        }
        let full: String = cjk_run.iter().collect();
        tokens.insert(full);
    }
    cjk_run.clear();
}

fn tokenize_for_similarity(input: &str) -> HashSet<String> {
    let mut tokens = HashSet::new();
    let mut ascii_word = String::new();
    let mut cjk_run: Vec<char> = Vec::new();

    for ch in input.chars() {
        if is_cjk_or_korean_char(ch) {
            if !ascii_word.is_empty() {
                tokens.insert(std::mem::take(&mut ascii_word));
            }
            cjk_run.push(ch);
        } else if ch.is_alphanumeric() {
            flush_cjk_run_tokens(&mut cjk_run, &mut tokens);
            for lc in ch.to_lowercase() {
                ascii_word.push(lc);
            }
        } else {
            flush_cjk_run_tokens(&mut cjk_run, &mut tokens);
            if !ascii_word.is_empty() {
                tokens.insert(std::mem::take(&mut ascii_word));
            }
        }
    }
    flush_cjk_run_tokens(&mut cjk_run, &mut tokens);
    if !ascii_word.is_empty() {
        tokens.insert(ascii_word);
    }
    tokens
}

fn rewrite_itunes_artwork_url(raw_url: &str, target_suffix: &str) -> String {
    if ITUNES_DIM_RE.is_match(raw_url) {
        ITUNES_DIM_RE.replace(raw_url, target_suffix).into_owned()
    } else {
        raw_url.replace("100x100bb", target_suffix.trim_end_matches(".jpg"))
    }
}

fn sanitize_lucene(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        if matches!(
            ch,
            '"' | '\\'
                | '+'
                | '-'
                | '!'
                | '('
                | ')'
                | '{'
                | '}'
                | '['
                | ']'
                | '^'
                | '~'
                | '*'
                | '?'
                | ':'
                | '/'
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

fn has_cjk_or_korean(s: &str) -> bool {
    s.chars().any(is_cjk_or_korean_char)
}

fn has_hangul(s: &str) -> bool {
    s.chars()
        .any(|c| ('\u{AC00}'..='\u{D7AF}').contains(&c) || ('\u{3130}'..='\u{318F}').contains(&c))
}

fn has_kana(s: &str) -> bool {
    s.chars().any(|c| ('\u{3040}'..='\u{30FF}').contains(&c))
}

fn source_rank(source: &str) -> u8 {
    match source {
        "site" => 0,
        "itunes" => 1,
        "deezer" => 2,
        "musicbrainz" => 3,
        _ => 4,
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

fn short_md5(input: &str) -> String {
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

fn write_cover_to_cache_atomic(
    bytes: &[u8],
    ext: &str,
    album_id: &str,
    cache_dir: &Path,
) -> AppResult<PathBuf> {
    fs::create_dir_all(cache_dir)?;
    let norm_ext = normalize_cover_ext(ext);
    let target = cache_dir.join(format!("{album_id}.{norm_ext}"));
    write_bytes_atomic_direct(&target, bytes)?;

    if let Ok(entries) = fs::read_dir(cache_dir) {
        for entry in entries.flatten() {
            let p = entry.path();
            if !p.is_file() || p == target {
                continue;
            }
            let same_stem = p
                .file_stem()
                .and_then(|s| s.to_str())
                .is_some_and(|s| s == album_id);
            if same_stem && is_cover_image_ext(&p) {
                let _ = fs::remove_file(&p);
            }
        }
    }

    Ok(target)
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
                .map(|e| {
                    matches!(
                        e.to_ascii_lowercase().as_str(),
                        "jpg" | "jpeg" | "png" | "webp"
                    )
                })
                .unwrap_or(false);
            if stem_is_cover && ext_is_img {
                let _ = fs::remove_file(&p);
            }
        }
    }

    Ok(target)
}

// ============================================================================
// Self-contained Folder Cover Discovery & Audio Embedded Artwork Helpers
// ============================================================================

fn is_cover_image_ext(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| {
            let lower = e.to_ascii_lowercase();
            COVER_EXTENSIONS.contains(&lower.as_str())
        })
        .unwrap_or(false)
}

/// Deep album folder cover discovery delegating to `scanner::find_folder_cover`
/// (which validates image headers and excludes per-track `<track_stem>.jpg` sidecars in multi-track folders).
pub fn find_folder_cover(dir: &Path) -> Option<PathBuf> {
    crate::audio::scanner::find_folder_cover(dir)
}

fn detect_embedded_image_ext(bytes: &[u8], mime: Option<&MimeType>) -> &'static str {
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return "webp";
    }
    if bytes.len() >= 4 && bytes[0..4] == [0x89, 0x50, 0x4E, 0x47] {
        return "png";
    }
    if bytes.len() >= 3 && bytes[0..3] == [0xFF, 0xD8, 0xFF] {
        return "jpg";
    }
    match mime {
        Some(MimeType::Png) => "png",
        Some(MimeType::Unknown(s)) if s.to_ascii_lowercase().contains("webp") => "webp",
        _ => "jpg",
    }
}

fn parse_id3v2_tag_from_slice(id3_bytes: &[u8]) -> Option<Tag> {
    let chunk_size = u32::try_from(id3_bytes.len()).ok()?;
    let padded_chunk = chunk_size.saturating_add(chunk_size & 1);
    let riff_size = 12u32.checked_add(padded_chunk)?;
    let mut wav_buf = Vec::with_capacity(20 + padded_chunk as usize);
    wav_buf.extend_from_slice(b"RIFF");
    wav_buf.extend_from_slice(&riff_size.to_le_bytes());
    wav_buf.extend_from_slice(b"WAVE");
    wav_buf.extend_from_slice(b"ID3 ");
    wav_buf.extend_from_slice(&chunk_size.to_le_bytes());
    wav_buf.extend_from_slice(id3_bytes);
    if (chunk_size & 1) != 0 {
        wav_buf.push(0);
    }

    let tagged = Probe::with_file_type(Cursor::new(&wav_buf), FileType::Wav)
        .options(ParseOptions::new().read_properties(false))
        .read()
        .ok()?;

    tagged
        .tag(TagType::Id3v2)
        .cloned()
        .or_else(|| tagged.primary_tag().cloned())
        .or_else(|| tagged.first_tag().cloned())
}

fn extract_dsf_embedded_cover(path: &Path) -> Option<(Vec<u8>, &'static str)> {
    let mut f = File::open(path).ok()?;
    let file_len = f.metadata().ok()?.len();
    if file_len < 28 {
        return None;
    }

    let mut header = [0u8; 28];
    f.read_exact(&mut header).ok()?;
    if &header[0..4] != b"DSD " {
        return None;
    }

    let metadata_pointer = u64::from_le_bytes(header[20..28].try_into().ok()?);
    if metadata_pointer < 28 || metadata_pointer >= file_len {
        return None;
    }

    let trailer_len = file_len - metadata_pointer;
    if trailer_len < 10 || trailer_len > MAX_DSF_ID3_BYTES {
        return None;
    }

    f.seek(SeekFrom::Start(metadata_pointer)).ok()?;
    let mut buf = vec![0u8; trailer_len as usize];
    f.read_exact(&mut buf).ok()?;
    if !buf.starts_with(b"ID3") {
        return None;
    }

    let tag = parse_id3v2_tag_from_slice(&buf)?;
    let pic = tag
        .get_picture_type(PictureType::CoverFront)
        .or_else(|| tag.pictures().first())?;
    if pic.data().is_empty() {
        return None;
    }
    let data = pic.data().to_vec();
    let img_ext = detect_embedded_image_ext(&data, pic.mime_type());
    Some((data, img_ext))
}

fn detect_valid_embedded_cover_magic(bytes: &[u8]) -> Option<&'static str> {
    if bytes.len() < 16 || bytes.len() > MAX_IMAGE_BYTES {
        return None;
    }
    if bytes.len() >= 3 && bytes[0..3] == [0xFF, 0xD8, 0xFF] {
        return Some("jpg");
    }
    if bytes.len() >= 8 && bytes[0..8] == [0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A] {
        return Some("png");
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Some("webp");
    }
    if bytes.len() >= 2 && bytes[0..2] == [0x42, 0x4D] {
        return Some("bmp");
    }
    None
}

fn strip_windows_leading_uri_slash(path_str: &str) -> &str {
    let b = path_str.as_bytes();
    if b.len() >= 3 && b[0] == b'/' && b[1].is_ascii_alphabetic() && b[2] == b':' {
        &path_str[1..]
    } else {
        path_str
    }
}

fn normalize_embedded_cover_source_path(audio_path: &Path) -> PathBuf {
    if audio_path.is_file() {
        return audio_path.to_path_buf();
    }
    let raw = audio_path.to_string_lossy();
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return PathBuf::new();
    }

    // 1. `audio-cover://<encoded_path>` (including `path=` / `?path=` query forms)
    if trimmed
        .get(..14)
        .is_some_and(|p| p.eq_ignore_ascii_case("audio-cover://"))
    {
        let decoded_str = if let Some(decoded) =
            crate::audio::scanner::decode_audio_cover_uri(trimmed)
        {
            decoded
        } else {
            let rest = &trimmed[14..];
            urlencoding::decode(rest)
                .map(|c| c.into_owned())
                .unwrap_or_else(|_| rest.to_string())
        };
        let candidate = decoded_str.trim();
        let stripped_param = candidate
            .strip_prefix("path=")
            .or_else(|| candidate.strip_prefix("?path="))
            .unwrap_or(candidate)
            .trim();
        let direct = PathBuf::from(stripped_param);
        if direct.is_file() {
            return direct;
        }
        let win_trimmed = strip_windows_leading_uri_slash(stripped_param);
        if win_trimmed != stripped_param {
            let win_p = PathBuf::from(win_trimmed);
            if win_p.is_file() {
                return win_p;
            }
        }
        return direct;
    }

    // 2. `embedded-cue://<path>`
    if trimmed
        .get(..15)
        .is_some_and(|p| p.eq_ignore_ascii_case("embedded-cue://"))
    {
        let rest = &trimmed[15..];
        let direct = crate::audio::scanner::extract_physical_path_from_uri_or_path(rest);
        if direct.is_file() {
            return direct;
        }
        let win_trimmed = strip_windows_leading_uri_slash(rest);
        if win_trimmed != rest {
            let win_p = crate::audio::scanner::extract_physical_path_from_uri_or_path(win_trimmed);
            if win_p.is_file() {
                return win_p;
            }
        }
        if let Ok(dec) = urlencoding::decode(rest) {
            let dec_str = strip_windows_leading_uri_slash(dec.as_ref());
            let dec_p = crate::audio::scanner::extract_physical_path_from_uri_or_path(dec_str);
            if dec_p.is_file() {
                return dec_p;
            }
        }
        return direct;
    }

    // 3. `file://<path>`
    if trimmed
        .get(..7)
        .is_some_and(|p| p.eq_ignore_ascii_case("file://"))
    {
        let rest = &trimmed[7..];
        let direct_str = strip_windows_leading_uri_slash(rest);
        let direct = PathBuf::from(direct_str);
        if direct.is_file() {
            return direct;
        }
        if let Ok(dec) = urlencoding::decode(rest) {
            let dec_p = PathBuf::from(strip_windows_leading_uri_slash(dec.as_ref()));
            if dec_p.is_file() {
                return dec_p;
            }
        }
        return direct;
    }

    // 4. `sacd-iso://...` or plain path with optional `#track=...` / `?track=...`
    let physical = crate::audio::scanner::extract_physical_path_from_uri_or_path(trimmed);
    if physical.is_file() {
        return physical;
    }
    if trimmed
        .get(..11)
        .is_some_and(|p| p.eq_ignore_ascii_case("sacd-iso://"))
    {
        let rest = &trimmed[11..];
        let win_trimmed = strip_windows_leading_uri_slash(rest);
        if win_trimmed != rest {
            let win_p = crate::audio::scanner::extract_physical_path_from_uri_or_path(win_trimmed);
            if win_p.is_file() {
                return win_p;
            }
        }
        if let Ok(dec) = urlencoding::decode(rest) {
            let dec_str = strip_windows_leading_uri_slash(dec.as_ref());
            let dec_p = crate::audio::scanner::extract_physical_path_from_uri_or_path(dec_str);
            if dec_p.is_file() {
                return dec_p;
            }
        }
    }
    physical
}

fn extract_dff_id3_cover(path: &Path) -> Option<(Vec<u8>, &'static str)> {
    let mut f = File::open(path).ok()?;
    let file_len = f.metadata().ok()?.len();
    if file_len < 28 {
        return None;
    }
    let mut top = [0u8; 16];
    f.read_exact(&mut top).ok()?;
    if &top[0..4] != b"FRM8" || &top[12..16] != b"DSD " {
        return None;
    }

    let mut pos = 16u64;
    for _ in 0..64 {
        if pos.saturating_add(12) > file_len {
            break;
        }
        f.seek(SeekFrom::Start(pos)).ok()?;
        let mut ch = [0u8; 12];
        if f.read_exact(&mut ch).is_err() {
            break;
        }
        let chunk_id = &ch[0..4];
        let chunk_size = u64::from_be_bytes(ch[4..12].try_into().ok()?);
        let data_start = pos.saturating_add(12);
        let Some(data_end) = data_start.checked_add(chunk_size) else {
            break;
        };
        if data_end > file_len {
            break;
        }
        if chunk_id == b"ID3 " && (10..=MAX_DSF_ID3_BYTES).contains(&chunk_size) {
            let mut id3_buf = vec![0u8; chunk_size as usize];
            f.read_exact(&mut id3_buf).ok()?;
            if id3_buf.starts_with(b"ID3") {
                if let Some(tag) = parse_id3v2_tag_from_slice(&id3_buf) {
                    if let Some(pic) = tag
                        .get_picture_type(PictureType::CoverFront)
                        .or_else(|| tag.pictures().first())
                    {
                        if !pic.data().is_empty() {
                            let data = pic.data().to_vec();
                            let img_ext = detect_embedded_image_ext(&data, pic.mime_type());
                            return Some((data, img_ext));
                        }
                    }
                }
            }
        }
        let padded_end = data_end.saturating_add(chunk_size & 1);
        if padded_end <= pos {
            break;
        }
        pos = padded_end;
    }
    None
}

struct TempFileCleanup(Option<PathBuf>);

impl Drop for TempFileCleanup {
    fn drop(&mut self) {
        if let Some(path) = self.0.take() {
            let _ = fs::remove_file(path);
        }
    }
}

/// Work around a `lofty 0.22` edge case where a bare FLAC file whose STREAMINFO block
/// has `last-metadata-block` (`0x80`) set fails when inserting metadata blocks.
///
/// Streams via a constant `64 KiB` buffer into an atomic sibling `.hiresart_tmp` file
/// followed by `flush` + `fs::rename` so large 24/192 `.flac` masters never cause OOM
/// or in-place corruption on interruption.
fn ensure_flac_has_trailing_padding(path: &Path) -> AppResult<()> {
    const FLAC_STREAM_COPY_BUF_BYTES: usize = 64 * 1024;

    let mut src = File::open(path)?;
    let file_len = src.metadata()?.len();
    let mut hdr = [0u8; 8];
    if src.read_exact(&mut hdr).is_err() {
        return Ok(());
    }
    if &hdr[0..4] != b"fLaC" {
        return Ok(());
    }
    let is_last = (hdr[4] & 0x80) != 0;
    let block_type = hdr[4] & 0x7F;
    if !is_last || block_type != 0 {
        return Ok(());
    }

    let streaminfo_len = ((hdr[5] as usize) << 16) | ((hdr[6] as usize) << 8) | (hdr[7] as usize);
    let insert_pos = 8u64 + (streaminfo_len as u64);
    if file_len < insert_pos {
        return Ok(());
    }

    let tmp_name = format!(
        ".hiresart_{}.hiresart_tmp",
        &uuid::Uuid::new_v4().simple().to_string()[..12]
    );
    let tmp_path = match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.join(tmp_name),
        _ => PathBuf::from(tmp_name),
    };
    let mut cleanup = TempFileCleanup(Some(tmp_path.clone()));

    let mut tmp_file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp_path)?;

    let mut patched_hdr = hdr;
    patched_hdr[4] &= 0x7F;
    tmp_file.write_all(&patched_hdr)?;

    let mut buf = vec![0u8; FLAC_STREAM_COPY_BUF_BYTES];
    let mut remaining_streaminfo = streaminfo_len;
    while remaining_streaminfo > 0 {
        let chunk = remaining_streaminfo.min(buf.len());
        src.read_exact(&mut buf[..chunk])?;
        tmp_file.write_all(&buf[..chunk])?;
        remaining_streaminfo -= chunk;
    }

    let padding_block: [u8; 8] = [0x81, 0x00, 0x00, 0x04, 0x00, 0x00, 0x00, 0x00];
    tmp_file.write_all(&padding_block)?;

    loop {
        let n = src.read(&mut buf)?;
        if n == 0 {
            break;
        }
        tmp_file.write_all(&buf[..n])?;
    }
    tmp_file.flush()?;
    let _ = tmp_file.sync_all();

    // Release both handles before atomic rename (required on Windows NTFS).
    drop(tmp_file);
    drop(src);

    fs::rename(&tmp_path, path)?;
    cleanup.0 = None;
    Ok(())
}

/// Append or update an ID3v2.3 `APIC` (`CoverFront`) frame inside a Sony `.dsf` file's
/// trailing metadata pointer chunk without touching DSD audio sample blocks.
fn write_dsf_cover(path: &Path, image_bytes: &[u8], mime: &str) -> AppResult<bool> {
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .map_err(|e| AppError::Io(format!("无法打开 DSF 文件 {}: {e}", path.display())))?;
    let file_len = file.metadata()?.len();
    if file_len < 92 {
        return Err(AppError::Parse(format!(
            "无效的 DSF 文件头 {}: 文件长度不足",
            path.display()
        )));
    }

    let mut header = [0u8; 28];
    file.read_exact(&mut header)?;
    if &header[0..4] != b"DSD " {
        return Err(AppError::Parse(format!(
            "文件不是 Sony DSF 格式: {}",
            path.display()
        )));
    }
    let dsd_chunk_size = crate::read_u64_le(&header, 4)
        .ok_or_else(|| AppError::Parse(format!("无效的 DSF 文件头: {}", path.display())))?;
    let metadata_pointer = crate::read_u64_le(&header, 20)
        .ok_or_else(|| AppError::Parse(format!("无效的 DSF 文件头: {}", path.display())))?;
    if dsd_chunk_size < 28 || dsd_chunk_size >= file_len {
        return Err(AppError::Parse(format!(
            "无效的 DSF 头块长度: {}",
            path.display()
        )));
    }

    // Compute the minimum end offset of `"fmt "` + `"data"` audio blocks so `audio_end`
    // can never truncate DSD audio payload bytes even if `metadata_pointer` is malformed.
    let mut min_audio_end = dsd_chunk_size;
    if dsd_chunk_size.saturating_add(12) <= file_len {
        file.seek(SeekFrom::Start(dsd_chunk_size))?;
        let mut fmt_hdr = [0u8; 12];
        if file.read_exact(&mut fmt_hdr).is_ok() && &fmt_hdr[0..4] == b"fmt " {
            let fmt_size = crate::read_u64_le(&fmt_hdr, 4).unwrap_or(0);
            let data_offset = dsd_chunk_size.saturating_add(fmt_size);
            min_audio_end = data_offset.min(file_len);
            if data_offset.saturating_add(12) <= file_len {
                file.seek(SeekFrom::Start(data_offset))?;
                let mut data_hdr = [0u8; 12];
                if file.read_exact(&mut data_hdr).is_ok() && &data_hdr[0..4] == b"data" {
                    let data_size = crate::read_u64_le(&data_hdr, 4).unwrap_or(0);
                    let computed_end = data_offset.saturating_add(data_size);
                    if computed_end <= file_len {
                        min_audio_end = computed_end;
                    }
                }
            }
        }
    }

    let (audio_end, existing_tag) =
        if metadata_pointer >= min_audio_end && metadata_pointer < file_len {
            let trailer_len = file_len - metadata_pointer;
            if trailer_len <= MAX_DSF_ID3_BYTES {
                file.seek(SeekFrom::Start(metadata_pointer))?;
                let mut existing_buf = vec![0u8; trailer_len as usize];
                file.read_exact(&mut existing_buf)?;
                let parsed = if existing_buf.starts_with(b"ID3") {
                    parse_id3v2_tag_from_slice(&existing_buf)
                } else {
                    None
                };
                (metadata_pointer, parsed)
            } else {
                (file_len, None)
            }
        } else {
            (file_len, None)
        };

    let mut id3_tag = existing_tag
        .map(lofty::id3::v2::Id3v2Tag::from)
        .unwrap_or_default();
    id3_tag.remove_picture_type(PictureType::CoverFront);
    let picture = Picture::new_unchecked(
        PictureType::CoverFront,
        Some(MimeType::from_str(mime)),
        None,
        image_bytes.to_vec(),
    );
    id3_tag.insert(lofty::id3::v2::Frame::Picture(
        lofty::id3::v2::AttachedPictureFrame::new(lofty::TextEncoding::Latin1, picture),
    ));

    let mut write_opts = WriteOptions::new();
    write_opts.use_id3v23(true);
    let mut id3_bytes = Vec::new();
    id3_tag
        .dump_to(&mut id3_bytes, write_opts)
        .map_err(|e| AppError::Parse(format!("序列化 DSF ID3v2.3 APIC 标签失败: {e}")))?;

    let new_total_size = audio_end
        .checked_add(id3_bytes.len() as u64)
        .ok_or_else(|| AppError::Parse("DSF 文件总大小溢出".to_string()))?;

    file.seek(SeekFrom::Start(audio_end))?;
    file.write_all(&id3_bytes)?;
    file.set_len(new_total_size)?;
    file.seek(SeekFrom::Start(12))?;
    file.write_all(&new_total_size.to_le_bytes())?;
    file.write_all(&audio_end.to_le_bytes())?;
    file.flush()?;
    Ok(true)
}

/// Write an embedded `CoverFront` picture into an audio file on disk using `lofty`
/// (including `.wav` RIFF ID3v2 chunks and Sony `.dsf` ID3v2.3 `APIC` metadata trailers).
pub fn write_audio_cover(path: &Path, image_bytes: &[u8], mime: &str) -> AppResult<bool> {
    if image_bytes.is_empty() {
        return Ok(false);
    }

    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();

    if ext == "dsf" {
        return write_dsf_cover(path, image_bytes, mime);
    }

    let supported = matches!(
        ext.as_str(),
        "flac"
            | "wav"
            | "mp3"
            | "m4a"
            | "alac"
            | "ogg"
            | "opus"
            | "wv"
            | "ape"
            | "aiff"
            | "aif"
    );
    if !supported {
        return Ok(false);
    }

    if ext == "flac" {
        ensure_flac_has_trailing_padding(path)?;
    }

    let probe = Probe::open(path)
        .map_err(|e| AppError::Io(format!("无法打开音频文件 {}: {e}", path.display())))?
        .guess_file_type()
        .map_err(|e| AppError::Parse(format!("无法识别音频文件格式 {}: {e}", path.display())))?;

    let mut tagged = probe
        .read()
        .map_err(|e| AppError::Parse(format!("无法读取音频标签 {}: {e}", path.display())))?;

    let target_tag_type = if matches!(ext.as_str(), "wav" | "aiff" | "aif") {
        TagType::Id3v2
    } else {
        tagged.primary_tag_type()
    };

    if tagged.tag(target_tag_type).is_none() {
        tagged.insert_tag(Tag::new(target_tag_type));
    }

    let Some(tag) = tagged.tag_mut(target_tag_type) else {
        return Ok(false);
    };

    tag.remove_picture_type(PictureType::CoverFront);
    let picture = Picture::new_unchecked(
        PictureType::CoverFront,
        Some(MimeType::from_str(mime)),
        Some(String::new()),
        image_bytes.to_vec(),
    );
    tag.push_picture(picture);

    let mut write_opts = WriteOptions::new();
    if matches!(ext.as_str(), "wav" | "aiff" | "aif") {
        write_opts.use_id3v23(true);
    }

    tagged
        .save_to_path(path, write_opts)
        .map_err(|e| AppError::Io(format!("写入音频内嵌封面失败 {}: {e}", path.display())))?;

    Ok(true)
}

/// Extract embedded `CoverFront` (or first available picture) from an audio file via `lofty`
/// (with `.dsf` ID3v2 trailer support).
pub fn extract_audio_cover(path: &Path) -> AppResult<Option<(Vec<u8>, &'static str)>> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();

    if ext == "dsf" {
        return Ok(extract_dsf_embedded_cover(path));
    }

    let Ok(probe) = Probe::open(path) else {
        return Ok(None);
    };
    let Ok(probe) = probe.guess_file_type() else {
        return Ok(None);
    };
    let Ok(tagged) = probe.read() else {
        return Ok(None);
    };

    let primary_or_first = tagged.primary_tag().or_else(|| tagged.first_tag());
    let chosen = primary_or_first
        .and_then(|tag| tag.get_picture_type(PictureType::CoverFront))
        .or_else(|| {
            tagged
                .tags()
                .iter()
                .find_map(|tag| tag.get_picture_type(PictureType::CoverFront))
        })
        .or_else(|| primary_or_first.and_then(|tag| tag.pictures().first()))
        .or_else(|| tagged.tags().iter().find_map(|tag| tag.pictures().first()));

    if let Some(pic) = chosen {
        if !pic.data().is_empty() {
            let data = pic.data().to_vec();
            let img_ext = detect_embedded_image_ext(&data, pic.mime_type());
            return Ok(Some((data, img_ext)));
        }
    }

    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{LocalAlbum, LocalTrack};
    use std::sync::Mutex;
    use tempfile::TempDir;

    struct RecordingSink {
        events: Mutex<Vec<(String, String)>>,
    }

    impl RecordingSink {
        fn new() -> Self {
            Self {
                events: Mutex::new(Vec::new()),
            }
        }
    }

    impl EventSink for RecordingSink {
        fn emit_json(&self, topic: &str, payload_json: &str) {
            if let Ok(mut guard) = self.events.lock() {
                guard.push((topic.to_string(), payload_json.to_string()));
            }
        }
    }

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
    fn normalize_and_validate_image_bytes_and_score() {
        let (a1, t1) = normalize_album_query(
            "&amp;#50924;&amp;#46356;",
            "Cerulean Verge [FLAC_96kHz_24bit] Remastered 2025",
        );
        assert_eq!(a1, "웬디");
        assert_eq!(t1, "Cerulean Verge");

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
        assert!(ArtworkService::validate_image_bytes(&[0xFF, 0xD8, 0xFF]).is_err());
        assert!(ArtworkService::validate_image_bytes(&vec![b'<'; 2048]).is_err());

        let exact_hi = score_cover_candidate(
            "WENDY",
            "Cerulean Verge",
            "WENDY",
            "Cerulean Verge",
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
        assert!(unrelated < AUTO_FETCH_MIN_SCORE);
    }

    #[tokio::test]
    async fn apply_cover_emits_event_sink_and_embeds_flac() {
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
        };
        db.replace_album_tracks("alb_wendy", &[track]).unwrap();

        let sink = Arc::new(RecordingSink::new());
        let svc = ArtworkService::with_event_sink(
            db.clone(),
            sink.clone(),
            Some(tmp.path().join("cover_cache")),
        )
        .unwrap();

        let src_png = tmp.path().join("picked.png");
        let png_bytes = make_valid_png(4096);
        fs::write(&src_png, &png_bytes).unwrap();

        let res = svc
            .apply_cover_file_to_local_album("alb_wendy", src_png.to_str().unwrap(), true)
            .await
            .unwrap();
        assert!(res.written_to_folder);
        assert_eq!(res.embedded_tracks_updated, 1);

        let (embedded_bytes, embedded_ext) = extract_audio_cover(&flac_path).unwrap().unwrap();
        assert_eq!(embedded_ext, "png");
        assert_eq!(embedded_bytes, png_bytes);

        let events = sink.events.lock().unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].0, LIBRARY_COVER_UPDATED_EVENT);
        assert!(events[0].1.contains("alb_wendy"));
    }

    fn make_minimal_wav(path: &Path) {
        let channels: u16 = 2;
        let sample_rate: u32 = 44_100;
        let bits_per_sample: u16 = 16;
        let block_align = channels * (bits_per_sample / 8);
        let byte_rate = sample_rate * (block_align as u32);
        let data_bytes: u32 = 64;
        let riff_size: u32 = 36 + data_bytes;

        let mut out = Vec::with_capacity((44 + data_bytes) as usize);
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&riff_size.to_le_bytes());
        out.extend_from_slice(b"WAVE");
        out.extend_from_slice(b"fmt ");
        out.extend_from_slice(&16u32.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&channels.to_le_bytes());
        out.extend_from_slice(&sample_rate.to_le_bytes());
        out.extend_from_slice(&byte_rate.to_le_bytes());
        out.extend_from_slice(&block_align.to_le_bytes());
        out.extend_from_slice(&bits_per_sample.to_le_bytes());
        out.extend_from_slice(b"data");
        out.extend_from_slice(&data_bytes.to_le_bytes());
        out.resize(44 + data_bytes as usize, 0);
        fs::write(path, out).unwrap();
    }

    fn make_minimal_dsf(path: &Path) {
        let block_size = 4096u32;
        let data_payload_size = (block_size as u64) * 2;
        let data_chunk_size = 12u64 + data_payload_size;
        let total_file_size = 28u64 + 52u64 + data_chunk_size;

        let mut buf = Vec::with_capacity(total_file_size as usize);
        buf.extend_from_slice(b"DSD ");
        buf.extend_from_slice(&28u64.to_le_bytes());
        buf.extend_from_slice(&total_file_size.to_le_bytes());
        buf.extend_from_slice(&0u64.to_le_bytes());
        buf.extend_from_slice(b"fmt ");
        buf.extend_from_slice(&52u64.to_le_bytes());
        buf.extend_from_slice(&1u32.to_le_bytes());
        buf.extend_from_slice(&0u32.to_le_bytes());
        buf.extend_from_slice(&2u32.to_le_bytes());
        buf.extend_from_slice(&2u32.to_le_bytes());
        buf.extend_from_slice(&2_822_400u32.to_le_bytes());
        buf.extend_from_slice(&1u32.to_le_bytes());
        buf.extend_from_slice(&32_768u64.to_le_bytes());
        buf.extend_from_slice(&block_size.to_le_bytes());
        buf.extend_from_slice(&0u32.to_le_bytes());
        buf.extend_from_slice(b"data");
        buf.extend_from_slice(&data_chunk_size.to_le_bytes());
        buf.resize(total_file_size as usize, 0x96);
        fs::write(path, buf).unwrap();
    }

    #[tokio::test]
    async fn apply_cover_with_opts_honors_write_to_folder_false_and_embeds_wav_and_dsf() {
        let tmp = TempDir::new().unwrap();
        let album_dir = tmp.path().join("Archival Rip Folder");
        let cache_dir = tmp.path().join("cover_cache");
        fs::create_dir_all(&album_dir).unwrap();

        let wav_path = album_dir.join("01 - Track1.wav");
        let dsf_path = album_dir.join("02 - Track2.dsf");
        make_minimal_wav(&wav_path);
        make_minimal_dsf(&dsf_path);
        let original_dsf_len = fs::metadata(&dsf_path).unwrap().len();

        let db = Database::new_in_memory().unwrap();
        let now = Utc::now().timestamp();
        let album = LocalAlbum {
            id: "alb_archival".to_string(),
            title: "Archival Master".to_string(),
            artist: "Test Artist".to_string(),
            format_badge: "DSD64".to_string(),
            sample_rate: 2_822_400,
            bit_depth: 1,
            cover_path: None,
            cover_updated_at: 0,
            folder_path: album_dir.to_string_lossy().into_owned(),
            track_count: 2,
            total_duration_secs: 120.0,
            is_favorite: false,
            added_at: now,
        };
        db.upsert_local_album(&album).unwrap();

        let tracks = vec![
            LocalTrack {
                id: "tr_wav".to_string(),
                album_id: "alb_archival".to_string(),
                disc_no: 1,
                track_no: 1,
                title: "Track 1".to_string(),
                artist: "Test Artist".to_string(),
                file_path: wav_path.to_string_lossy().into_owned(),
                format: "WAV".to_string(),
                sample_rate: 44_100,
                bit_depth: 16,
                channels: 2,
                ..Default::default()
            },
            LocalTrack {
                id: "tr_dsf".to_string(),
                album_id: "alb_archival".to_string(),
                disc_no: 1,
                track_no: 2,
                title: "Track 2".to_string(),
                artist: "Test Artist".to_string(),
                file_path: dsf_path.to_string_lossy().into_owned(),
                format: "DSD64".to_string(),
                sample_rate: 2_822_400,
                bit_depth: 1,
                channels: 2,
                ..Default::default()
            },
        ];
        db.replace_album_tracks("alb_archival", &tracks).unwrap();

        let sink = Arc::new(RecordingSink::new());
        let svc = ArtworkService::with_event_sink(db.clone(), sink, Some(cache_dir.clone()))
            .unwrap();

        let src_jpg = tmp.path().join("picked.jpg");
        let jpg_bytes = make_valid_jpg(3072);
        fs::write(&src_jpg, &jpg_bytes).unwrap();

        let res = svc
            .apply_cover_file_to_local_album_with_opts(
                "alb_archival",
                src_jpg.to_str().unwrap(),
                false,
                true,
            )
            .await
            .unwrap();

        assert!(
            !res.written_to_folder,
            "write_to_folder=false must NEVER write cover.jpg into user's album folder"
        );
        assert!(!album_dir.join("cover.jpg").exists());
        assert!(cache_dir.join("alb_archival.jpg").is_file());
        assert_eq!(res.embedded_tracks_updated, 2);

        let (wav_cov, wav_ext) = extract_audio_cover(&wav_path).unwrap().unwrap();
        assert_eq!(wav_ext, "jpg");
        assert_eq!(wav_cov, jpg_bytes);

        let (dsf_cov, dsf_ext) = extract_audio_cover(&dsf_path).unwrap().unwrap();
        assert_eq!(dsf_ext, "jpg");
        assert_eq!(dsf_cov, jpg_bytes);

        // Verify Sony DSF metadata_pointer points strictly to ID3v2.3 (`ID3\x03\x00`) at original audio_end
        let raw_dsf = fs::read(&dsf_path).unwrap();
        let meta_ptr = u64::from_le_bytes(raw_dsf[20..28].try_into().unwrap());
        assert_eq!(meta_ptr, original_dsf_len);
        assert_eq!(&raw_dsf[meta_ptr as usize..meta_ptr as usize + 4], b"ID3\x03");
    }

    #[test]
    fn ensure_flac_has_trailing_padding_streams_atomically() {
        let tmp = TempDir::new().unwrap();
        let flac_path = tmp.path().join("big_bare.flac");
        make_minimal_flac(&flac_path);

        // Append 150 KiB of synthetic audio frames (> 64 KiB stream buffer)
        let mut orig = fs::read(&flac_path).unwrap();
        let header_and_streaminfo_len = orig.len();
        assert_eq!(header_and_streaminfo_len, 42);
        let payload: Vec<u8> = (0..(150 * 1024)).map(|i| (i % 251) as u8).collect();
        orig.extend_from_slice(&payload);
        fs::write(&flac_path, &orig).unwrap();

        ensure_flac_has_trailing_padding(&flac_path).unwrap();

        let patched = fs::read(&flac_path).unwrap();
        assert_eq!(patched.len(), orig.len() + 8);
        assert_eq!(&patched[0..4], b"fLaC");
        assert_eq!(patched[4] & 0x80, 0);
        assert_eq!(&patched[42..50], &[0x81, 0x00, 0x00, 0x04, 0x00, 0x00, 0x00, 0x00]);
        assert_eq!(&patched[50..], payload.as_slice());

        // Ensure zero `.hiresart_tmp` leftover files remain
        let leftover_tmps: Vec<_> = fs::read_dir(tmp.path())
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().contains(".hiresart_tmp"))
            .collect();
        assert!(leftover_tmps.is_empty());

        // Calling a second time is an idempotent no-op
        ensure_flac_has_trailing_padding(&flac_path).unwrap();
        assert_eq!(fs::metadata(&flac_path).unwrap().len(), patched.len() as u64);
    }

    #[test]
    fn extract_single_file_embedded_cover_cached_supports_dsf_wav_and_uris() {
        let tmp = TempDir::new().unwrap();
        let cache_dir = tmp.path().join("covers");
        let db = Database::new_in_memory().unwrap();
        let svc = ArtworkService::with_event_sink(
            db,
            Arc::new(NoopEventSink),
            Some(cache_dir.clone()),
        )
        .unwrap();

        // 1. DSF with embedded JPG
        let dsf_path = tmp.path().join("01 Master.dsf");
        make_minimal_dsf(&dsf_path);
        let jpg_bytes = make_valid_jpg(2048);
        write_audio_cover(&dsf_path, &jpg_bytes, "image/jpeg").unwrap();

        let cached_dsf = svc
            .extract_single_file_embedded_cover_cached(&dsf_path)
            .unwrap()
            .expect("DSF embedded cover should be extracted");
        let fname = cached_dsf.file_name().unwrap().to_str().unwrap();
        assert!(fname.starts_with("emb_") && fname.ends_with(".jpg"));
        assert_eq!(fs::read(&cached_dsf).unwrap(), jpg_bytes);

        // Cache hit returns identical deterministic path
        let cached_dsf_2 = svc
            .extract_single_file_embedded_cover_cached(&dsf_path)
            .unwrap()
            .unwrap();
        assert_eq!(cached_dsf, cached_dsf_2);

        // 2. WAV via `audio-cover://` URI with embedded PNG
        let wav_path = tmp.path().join("02 Track.wav");
        make_minimal_wav(&wav_path);
        let png_bytes = make_valid_png(2048);
        write_audio_cover(&wav_path, &png_bytes, "image/png").unwrap();

        let audio_cover_uri = crate::audio::scanner::format_audio_cover_uri(&wav_path);
        let cached_wav = svc
            .extract_single_file_embedded_cover_cached(Path::new(&audio_cover_uri))
            .unwrap()
            .expect("WAV audio-cover:// embedded cover should be extracted");
        let wav_fname = cached_wav.file_name().unwrap().to_str().unwrap();
        assert!(wav_fname.starts_with("emb_") && wav_fname.ends_with(".png"));
        assert_eq!(fs::read(&cached_wav).unwrap(), png_bytes);

        // 3. FLAC via `embedded-cue://` URI
        let flac_path = tmp.path().join("03 Album.flac");
        make_minimal_flac(&flac_path);
        write_audio_cover(&flac_path, &png_bytes, "image/png").unwrap();
        let embedded_cue_uri = format!("embedded-cue://{}", flac_path.to_string_lossy());
        let cached_flac = svc
            .extract_single_file_embedded_cover_cached(Path::new(&embedded_cue_uri))
            .unwrap()
            .expect("embedded-cue:// FLAC embedded cover should be extracted");
        assert_eq!(fs::read(&cached_flac).unwrap(), png_bytes);

        // 4. Bare WAV without embedded picture & virtual non-file URI return Ok(None)
        let bare_wav = tmp.path().join("04 Bare.wav");
        make_minimal_wav(&bare_wav);
        assert!(svc
            .extract_single_file_embedded_cover_cached(&bare_wav)
            .unwrap()
            .is_none());
        assert!(svc
            .extract_single_file_embedded_cover_cached(Path::new("sacd-iso://track/1"))
            .unwrap()
            .is_none());
    }
}
