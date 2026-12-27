use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use chrono::Utc;
use md5::{Digest, Md5};
use once_cell::sync::Lazy;
use serde_json::Value;
use tracing::{debug, info, warn};
use uuid::Uuid;

use crate::artwork::{wait_musicbrainz_rate_slot, ArtworkService};
use crate::db::Database;
use crate::error::{AppError, AppResult};

const CAA_BASE_URL: &str = "https://coverartarchive.org";
const CAA_TIMEOUT_SECS: u64 = 10;
const DOWNLOAD_TIMEOUT_SECS: u64 = 12;
const CONNECT_TIMEOUT_SECS: u64 = 6;
const MAX_REDIRECT_HOPS: usize = 6;
const OPTICAL_COVER_USER_AGENT: &str = "HiResDesk/5.0 (https://github.com/bwins0668/HIFIdesk)";
const NETEASE_COVER_UA: &str =
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/124.0.0.0 Safari/537.36";
const MAX_OPTICAL_COVER_BYTES: u64 = 15 * 1024 * 1024;
const MAX_OPTICAL_COVER_DOWNLOAD_BYTES: usize = 15 * 1024 * 1024;
const TIER4_MIN_CANDIDATE_SCORE: f32 = 0.58;
const TIER4_MAX_CANDIDATES_TO_TRY: usize = 4;

static OPTICAL_HTTP_CLIENT: Lazy<Option<reqwest::Client>> =
    Lazy::new(|| build_optical_http_client().ok());

fn build_optical_http_client() -> AppResult<reqwest::Client> {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(DOWNLOAD_TIMEOUT_SECS))
        .connect_timeout(Duration::from_secs(CONNECT_TIMEOUT_SECS))
        .redirect(reqwest::redirect::Policy::limited(MAX_REDIRECT_HOPS))
        .user_agent(OPTICAL_COVER_USER_AGENT)
        .build()
        .map_err(|e| AppError::Network(format!("初始化光盘封面 HTTP 客户端失败: {e}")))
}

fn get_optical_http_client() -> AppResult<reqwest::Client> {
    if let Some(ref client) = *OPTICAL_HTTP_CLIENT {
        Ok(client.clone())
    } else {
        build_optical_http_client()
    }
}

/// Directory under `%LOCALAPPDATA%\HiResDesk\optical_covers` where validated optical disc covers
/// are persisted so WebView2 `asset://` never holds a filesystem handle on physical optical drive `G:\`.
pub fn optical_covers_dir() -> PathBuf {
    let dir = Database::default_data_dir().join("optical_covers");
    if let Err(err) = fs::create_dir_all(&dir) {
        warn!(
            "Failed to create optical_covers directory {}: {err}",
            dir.display()
        );
    }
    dir
}

/// Sanitize a MusicBrainz DiscID or Data-Disc ID into a Windows-safe filename stem.
pub fn sanitize_disc_id(disc_id: &str) -> String {
    let trimmed = disc_id.trim();
    if trimmed.is_empty() {
        return "unknown_disc".to_string();
    }

    let mut out = String::with_capacity(trimmed.len());
    for ch in trimmed.chars() {
        if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
            out.push(ch);
        } else if ch == '.' {
            // Preserve single interior dots used by MusicBrainz Base64 DiscIDs while blocking `..`
            if !out.is_empty() && !out.ends_with('.') {
                out.push('.');
            } else {
                out.push('_');
            }
        } else {
            out.push('_');
        }
    }

    let cleaned = out.trim_matches('.').to_string();
    if cleaned.is_empty() {
        return format!("disc_{}", short_md5(trimmed));
    }

    let upper = cleaned.to_ascii_uppercase();
    let base_device_stem = upper.split('.').next().unwrap_or(&upper);
    if matches!(
        base_device_stem,
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    ) {
        return format!("disc_{cleaned}");
    }

    if cleaned.len() > 96 {
        format!(
            "{}_{}",
            truncate_utf8_bytes(&cleaned, 64),
            short_md5(trimmed)
        )
    } else {
        cleaned
    }
}

/// Return the longest valid UTF-8 prefix of `input` whose byte length is `<= max_bytes`.
fn truncate_utf8_bytes(input: &str, max_bytes: usize) -> &str {
    if input.len() <= max_bytes {
        return input;
    }
    let cut = input
        .char_indices()
        .take_while(|&(idx, ch)| idx + ch.len_utf8() <= max_bytes)
        .last()
        .map(|(idx, ch)| idx + ch.len_utf8())
        .unwrap_or(0);
    &input[..cut]
}

/// 4-tier `1200x1200` large cover resolver & local cache persistence engine for physical optical discs:
/// - **Tier 1**: Cached cover in `optical_disc_cache` (when `!force_refresh` and file exists on disk).
/// - **Tier 2**: Disc data-session / folder high-res cover copied into `optical_covers_dir()`.
/// - **Tier 3**: Direct Cover Art Archive `1200px` lookup by MusicBrainz `release_mbid`, `release_group_mbid`,
///   and sibling releases within the same `release-group` that explicitly report `cover-art-archive.front == true`.
/// - **Tier 4**: 5-source concurrent `ArtworkService::search_online_covers` fallback (`score >= 0.58`),
///   with optional MusicBrainz Romanized/sort-name artist aliases.
pub async fn resolve_optical_disc_cover(
    artwork: &ArtworkService,
    db: &Database,
    disc_id: &str,
    artist: &str,
    album_title: &str,
    release_mbid: Option<&str>,
    release_group_mbid: Option<&str>,
    disc_session_cover: Option<&Path>,
    force_refresh: bool,
) -> AppResult<Option<(String, i64)>> {
    resolve_optical_disc_cover_with_aliases(
        artwork,
        db,
        disc_id,
        artist,
        &[],
        album_title,
        release_mbid,
        release_group_mbid,
        disc_session_cover,
        force_refresh,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub async fn resolve_optical_disc_cover_with_aliases(
    artwork: &ArtworkService,
    db: &Database,
    disc_id: &str,
    artist: &str,
    artist_aliases: &[String],
    album_title: &str,
    release_mbid: Option<&str>,
    release_group_mbid: Option<&str>,
    disc_session_cover: Option<&Path>,
    force_refresh: bool,
) -> AppResult<Option<(String, i64)>> {
    let clean_disc_id = disc_id.trim();
    if clean_disc_id.is_empty() {
        return Ok(None);
    }

    // Tier 1: Cached cover on disk
    if !force_refresh {
        if let Some(cached) = db.get_optical_disc_cache(clean_disc_id)? {
            if let Some(existing_path) = cached
                .cover_path
                .map(|p| p.trim().to_string())
                .filter(|p| !p.is_empty())
            {
                if Path::new(&existing_path).is_file() {
                    return Ok(Some((existing_path, cached.cover_updated_at.max(1))));
                }
            }
        }
    }

    // Tier 2: Disc Data-Session / Folder High-Res Cover (copied off optical media into optical_covers_dir)
    if let Some(src) = disc_session_cover {
        if src.is_file() {
            let src_owned = src.to_path_buf();
            let db_clone = db.clone();
            let disc_id_owned = clean_disc_id.to_string();

            let tier2_res = tokio::task::spawn_blocking(move || -> AppResult<(String, i64)> {
                let meta = fs::metadata(&src_owned)?;
                if meta.len() > MAX_OPTICAL_COVER_BYTES {
                    return Err(AppError::InvalidInput(format!(
                        "光盘内封面体积超过 15 MB 上限（{} 字节）",
                        meta.len()
                    )));
                }
                let bytes = fs::read(&src_owned)?;
                persist_optical_cover_bytes(&db_clone, &disc_id_owned, &bytes)
            })
            .await
            .map_err(|e| AppError::Internal(format!("读取光盘会话封面线程异常: {e}")))?;

            match tier2_res {
                Ok((dest_str, now_ts)) => {
                    info!(
                        "Resolved optical cover for '{}' via Tier 2 disc session artwork",
                        clean_disc_id
                    );
                    return Ok(Some((dest_str, now_ts)));
                }
                Err(err) => {
                    warn!(
                        "Tier 2 disc session cover invalid for '{}' ({}): {err}",
                        clean_disc_id,
                        src.display()
                    );
                }
            }
        }
    }

    // Tier 3: Direct Cover Art Archive 1200px by MusicBrainz release_mbid / release_group_mbid
    if let Some(bytes) =
        fetch_caa_cover_with_base(CAA_BASE_URL, release_mbid, release_group_mbid).await
    {
        let (dest_str, now_ts) = persist_optical_cover_bytes(db, clean_disc_id, &bytes)?;
        info!(
            "Resolved optical cover for '{}' via Tier 3 Cover Art Archive (1200px)",
            clean_disc_id
        );
        return Ok(Some((dest_str, now_ts)));
    }

    // Tier 4: 5-Source Concurrent ArtworkService::search_online_covers (strict `score >= 0.58`)
    if !is_generic_optical_album_title(album_title) {
        let effective_artist = normalize_optical_artist(artist);
        let mut artist_queries: Vec<String> = vec![effective_artist.to_string()];
        for alias in artist_aliases {
            let clean_alias = normalize_optical_artist(alias);
            if !clean_alias.is_empty()
                && !artist_queries
                    .iter()
                    .any(|existing| existing.eq_ignore_ascii_case(clean_alias))
            {
                artist_queries.push(clean_alias.to_string());
            }
        }

        for query_artist in artist_queries {
            match artwork
                .search_online_covers(&query_artist, album_title.trim(), None)
                .await
            {
                Ok(candidates) => {
                    for cand in candidates
                        .into_iter()
                        .filter(|cand| cand.score >= TIER4_MIN_CANDIDATE_SCORE)
                        .take(TIER4_MAX_CANDIDATES_TO_TRY)
                    {
                        match download_validated_cover_url(
                            &cand.image_url,
                            Duration::from_secs(DOWNLOAD_TIMEOUT_SECS),
                        )
                        .await
                        {
                            Ok(bytes) => {
                                let (dest_str, now_ts) =
                                    persist_optical_cover_bytes(db, clean_disc_id, &bytes)?;
                                info!(
                                    "Resolved optical cover for '{}' via Tier 4 {} (artist='{}', cand='{} - {}', score={:.2})",
                                    clean_disc_id,
                                    cand.source,
                                    query_artist,
                                    cand.artist,
                                    cand.title,
                                    cand.score
                                );
                                return Ok(Some((dest_str, now_ts)));
                            }
                            Err(err) => {
                                debug!(
                                    "Tier 4 optical cover candidate download skipped ({}, url={}): {err}",
                                    cand.source, cand.image_url
                                );
                            }
                        }
                    }
                }
                Err(err) => {
                    debug!(
                        "Tier 4 search_online_covers failed for '{}' - '{}': {err}",
                        query_artist, album_title
                    );
                }
            }
        }
    }

    Ok(None)
}

/// Download a user-selected remote cover URL (`timeout 12s`), validate image magic bytes,
/// write into `optical_covers_dir()`, and update `optical_disc_cache`.
pub async fn set_optical_disc_cover_from_url(
    artwork: &ArtworkService,
    db: &Database,
    disc_id: &str,
    image_url: &str,
) -> AppResult<(String, i64)> {
    let _ = artwork;
    let clean_disc_id = require_non_empty_disc_id(disc_id)?;
    let bytes =
        download_validated_cover_url(image_url, Duration::from_secs(DOWNLOAD_TIMEOUT_SECS)).await?;
    persist_optical_cover_bytes(db, clean_disc_id, &bytes)
}

/// Read a user-selected local image file, validate image magic bytes (`1 KiB ..= 15 MiB`),
/// copy into `optical_covers_dir()`, and update `optical_disc_cache`.
pub fn set_optical_disc_cover_from_file(
    db: &Database,
    disc_id: &str,
    source_file_path: &Path,
) -> AppResult<(String, i64)> {
    let clean_disc_id = require_non_empty_disc_id(disc_id)?;
    if !source_file_path.is_file() {
        return Err(AppError::NotFound(format!(
            "所选封面图片文件不存在: {}",
            source_file_path.display()
        )));
    }
    let meta = fs::metadata(source_file_path)?;
    if meta.len() > MAX_OPTICAL_COVER_BYTES {
        return Err(AppError::InvalidInput(format!(
            "图片体积超过 15 MB 上限（{} 字节）",
            meta.len()
        )));
    }
    let bytes = fs::read(source_file_path)?;
    persist_optical_cover_bytes(db, clean_disc_id, &bytes)
}

fn require_non_empty_disc_id(disc_id: &str) -> AppResult<&str> {
    let clean = disc_id.trim();
    if clean.is_empty() {
        return Err(AppError::InvalidInput("光盘 DiscID 不能为空".to_string()));
    }
    Ok(clean)
}

fn build_caa_candidate_urls_with_base(
    base_url: &str,
    release_mbid: Option<&str>,
    release_group_mbid: Option<&str>,
) -> Vec<String> {
    let base = base_url.trim_end_matches('/');
    let mut urls = Vec::with_capacity(3);

    if let Some(mbid) = release_mbid.map(str::trim).filter(|s| !s.is_empty()) {
        let encoded = urlencoding::encode(mbid);
        urls.push(format!("{base}/release/{encoded}/front-1200"));
        urls.push(format!("{base}/release/{encoded}/front"));
    }

    if let Some(rg_mbid) = release_group_mbid.map(str::trim).filter(|s| !s.is_empty()) {
        let encoded = urlencoding::encode(rg_mbid);
        urls.push(format!("{base}/release-group/{encoded}/front-1200"));
        urls.push(format!("{base}/release-group/{encoded}/front"));
    }

    urls
}

/// Stream an HTTP response body up to `max_bytes` with a 12-second per-chunk timeout.
/// Immediately rejects oversized `Content-Length` headers and aborts chunked streams the
/// instant accumulated bytes would exceed `max_bytes`.
async fn read_bounded_response_bytes(
    mut resp: reqwest::Response,
    max_bytes: usize,
) -> Option<Vec<u8>> {
    if resp.content_length().is_some_and(|len| len > max_bytes as u64) {
        return None;
    }

    let initial_cap = resp
        .content_length()
        .and_then(|len| usize::try_from(len).ok())
        .map(|len| len.min(max_bytes).min(256 * 1024))
        .unwrap_or(0);
    let mut buf = Vec::with_capacity(initial_cap);

    loop {
        let chunk_opt = match tokio::time::timeout(
            Duration::from_secs(DOWNLOAD_TIMEOUT_SECS),
            resp.chunk(),
        )
        .await
        {
            Ok(Ok(c)) => c,
            Ok(Err(err)) => {
                debug!("Optical cover stream read error: {err}");
                return None;
            }
            Err(_) => {
                debug!("Optical cover stream chunk timed out after {DOWNLOAD_TIMEOUT_SECS}s");
                return None;
            }
        };

        let Some(chunk) = chunk_opt else {
            break;
        };

        if buf.len().saturating_add(chunk.len()) > max_bytes {
            debug!("Optical cover stream exceeded {max_bytes} byte limit; aborting download");
            return None;
        }
        buf.extend_from_slice(&chunk);
    }

    Some(buf)
}

async fn fetch_caa_cover_with_base(
    base_url: &str,
    release_mbid: Option<&str>,
    release_group_mbid: Option<&str>,
) -> Option<Vec<u8>> {
    let urls = build_caa_candidate_urls_with_base(base_url, release_mbid, release_group_mbid);
    if urls.is_empty() {
        return None;
    }

    let client = match get_optical_http_client() {
        Ok(c) => c,
        Err(err) => {
            warn!("Cover Art Archive HTTP client unavailable: {err}");
            return None;
        }
    };

    for url in urls {
        let resp = match client
            .get(&url)
            .timeout(Duration::from_secs(CAA_TIMEOUT_SECS))
            .send()
            .await
        {
            Ok(r) => r,
            Err(err) => {
                debug!("CAA cover fetch failed ({url}): {err}");
                continue;
            }
        };

        if resp.status() != reqwest::StatusCode::OK {
            debug!("CAA cover HTTP {} for {url}", resp.status());
            continue;
        }

        let Some(bytes) =
            read_bounded_response_bytes(resp, MAX_OPTICAL_COVER_DOWNLOAD_BYTES).await
        else {
            debug!("CAA cover body read failed or exceeded 15 MiB for {url}");
            continue;
        };

        if ArtworkService::validate_image_bytes(&bytes).is_ok() {
            return Some(bytes);
        } else {
            debug!("CAA response failed magic-byte image validation for {url}");
        }
    }

    // Sibling-release CAA fallback: when a specific CD pressing (`release_mbid`) has no CAA front cover
    // and the `release-group` default cover endpoint 404s, inspect sibling releases in the exact same
    // MusicBrainz `release-group` that explicitly advertise `cover-art-archive.front == true`.
    if base_url.trim_end_matches('/') == CAA_BASE_URL {
        if let Some(rg_id) = release_group_mbid.map(str::trim).filter(|s| !s.is_empty()) {
            let skip_mbid = release_mbid.map(str::trim).unwrap_or("");
            for sib_mbid in fetch_sibling_caa_release_mbids(&client, rg_id, skip_mbid).await {
                let encoded = urlencoding::encode(&sib_mbid);
                for suffix in ["front-1200", "front"] {
                    let sib_url = format!("{CAA_BASE_URL}/release/{encoded}/{suffix}");
                    if let Ok(resp) = client
                        .get(&sib_url)
                        .timeout(Duration::from_secs(CAA_TIMEOUT_SECS))
                        .send()
                        .await
                    {
                        if resp.status() == reqwest::StatusCode::OK {
                            if let Some(vec_bytes) = read_bounded_response_bytes(
                                resp,
                                MAX_OPTICAL_COVER_DOWNLOAD_BYTES,
                            )
                            .await
                            {
                                if ArtworkService::validate_image_bytes(&vec_bytes).is_ok() {
                                    return Some(vec_bytes);
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    None
}

async fn fetch_sibling_caa_release_mbids(
    client: &reqwest::Client,
    release_group_mbid: &str,
    skip_release_mbid: &str,
) -> Vec<String> {
    wait_musicbrainz_rate_slot().await;
    let url = format!(
        "https://musicbrainz.org/ws/2/release?release-group={}&fmt=json&limit=15",
        urlencoding::encode(release_group_mbid)
    );
    let resp = match client
        .get(&url)
        .timeout(Duration::from_secs(7))
        .header(reqwest::header::ACCEPT, "application/json")
        .send()
        .await
    {
        Ok(r) if r.status().is_success() => r,
        _ => return Vec::new(),
    };
    let Ok(json) = resp.json::<Value>().await else {
        return Vec::new();
    };
    let Some(releases) = json.get("releases").and_then(Value::as_array) else {
        return Vec::new();
    };

    let mut out = Vec::new();
    for rel in releases {
        let Some(id) = rel
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case(skip_release_mbid))
        else {
            continue;
        };
        let has_front = rel
            .get("cover-art-archive")
            .and_then(|caa| caa.get("front"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if has_front {
            out.push(id.to_string());
            if out.len() >= 2 {
                break;
            }
        }
    }
    out
}

async fn download_validated_cover_url(image_url: &str, timeout: Duration) -> AppResult<Vec<u8>> {
    let trimmed = image_url.trim();
    if !(trimmed.starts_with("http://") || trimmed.starts_with("https://")) {
        return Err(AppError::InvalidInput(format!(
            "无效的封面图片 URL: {trimmed}"
        )));
    }

    let client = get_optical_http_client()?;
    let mut req = client.get(trimmed).timeout(timeout);
    let lower_url = trimmed.to_ascii_lowercase();
    if lower_url.contains("cnhifi.net") {
        req = req.header(reqwest::header::REFERER, "https://hr.cnhifi.net/");
    } else if lower_url.contains("music.126.net") || lower_url.contains("163.com") {
        req = req
            .header(reqwest::header::REFERER, "https://music.163.com/")
            .header(reqwest::header::USER_AGENT, NETEASE_COVER_UA);
    }

    let resp = req
        .send()
        .await
        .map_err(|e| AppError::Network(format!("下载光盘封面失败 ({trimmed}): {e}")))?;

    if !resp.status().is_success() {
        return Err(AppError::Network(format!(
            "封面服务器返回 HTTP {}: {trimmed}",
            resp.status()
        )));
    }

    if let Some(cl) = resp.content_length() {
        if cl > MAX_OPTICAL_COVER_BYTES {
            return Err(AppError::InvalidInput(format!(
                "远程封面超过 15 MB 上限（{cl} 字节）"
            )));
        }
    }

    let bytes = read_bounded_response_bytes(resp, MAX_OPTICAL_COVER_DOWNLOAD_BYTES)
        .await
        .ok_or_else(|| {
            AppError::Network("读取光盘封面图像数据失败或超过 15 MB 上限".to_string())
        })?;

    let _ = ArtworkService::validate_image_bytes(&bytes)?;
    Ok(bytes)
}

fn persist_optical_cover_bytes(
    db: &Database,
    disc_id: &str,
    bytes: &[u8],
) -> AppResult<(String, i64)> {
    let clean_disc_id = require_non_empty_disc_id(disc_id)?;
    let ext = ArtworkService::validate_image_bytes(bytes)?;
    let now_ts = next_cover_timestamp(db, clean_disc_id);

    let covers_dir = optical_covers_dir();
    fs::create_dir_all(&covers_dir)?;

    let safe_stem = sanitize_disc_id(clean_disc_id);
    let dest_path = covers_dir.join(format!("{safe_stem}.{ext}"));
    write_optical_cover_atomic(&dest_path, bytes)?;
    cleanup_stale_optical_cover_variants(&covers_dir, &safe_stem, &dest_path);

    let dest_str = dest_path.to_string_lossy().into_owned();
    db.update_optical_disc_cover(clean_disc_id, Some(&dest_str), now_ts)?;

    Ok((dest_str, now_ts))
}

fn next_cover_timestamp(db: &Database, disc_id: &str) -> i64 {
    let now = Utc::now().timestamp().max(1);
    if let Ok(Some(existing)) = db.get_optical_disc_cache(disc_id) {
        if existing.cover_updated_at >= now {
            return existing.cover_updated_at.saturating_add(1);
        }
    }
    now
}

fn write_optical_cover_atomic(dest: &Path, bytes: &[u8]) -> AppResult<()> {
    let Some(parent) = dest.parent() else {
        fs::write(dest, bytes)?;
        return Ok(());
    };

    let tmp_path = parent.join(format!(".opt_cover_tmp_{}", Uuid::new_v4().simple()));
    if let Err(err) = fs::write(&tmp_path, bytes) {
        let _ = fs::remove_file(&tmp_path);
        return Err(err.into());
    }

    if dest.exists() {
        let _ = fs::remove_file(dest);
    }

    if fs::rename(&tmp_path, dest).is_err() {
        let direct_res = fs::write(dest, bytes);
        let _ = fs::remove_file(&tmp_path);
        direct_res?;
    }

    Ok(())
}

fn cleanup_stale_optical_cover_variants(covers_dir: &Path, safe_stem: &str, keep_path: &Path) {
    for candidate_ext in ["jpg", "jpeg", "png", "webp"] {
        let candidate = covers_dir.join(format!("{safe_stem}.{candidate_ext}"));
        if candidate != keep_path && candidate.is_file() {
            let _ = fs::remove_file(&candidate);
        }
    }
}

fn is_generic_optical_album_title(album_title: &str) -> bool {
    let trimmed = album_title.trim();
    if trimmed.is_empty() {
        return true;
    }

    let collapsed = trimmed.split_whitespace().collect::<Vec<_>>().join(" ");
    let lower = collapsed.to_lowercase();

    if matches!(
        lower.as_str(),
        "audio cd"
            | "audiocd"
            | "unknown album"
            | "unknown"
            | "untitled"
            | "untitled album"
            | "no title"
            | "cd-da"
            | "cdda"
            | "cd audio"
            | "compact disc"
            | "data disc"
            | "data cd"
            | "optical disc"
            | "hi-res 数据光盘"
            | "数据光盘"
            | "音频 cd"
            | "音频cd"
            | "音乐 cd"
            | "音乐cd"
            | "未知专辑"
            | "未命名专辑"
            | "光盘"
    ) {
        return true;
    }

    if let Some(rest) = lower.strip_prefix("track") {
        let num = rest.trim();
        if !num.is_empty() && num.chars().all(|c| c.is_ascii_digit()) {
            return true;
        }
    }

    false
}

fn normalize_optical_artist(artist: &str) -> &str {
    let trimmed = artist.trim();
    if trimmed.is_empty() {
        return "";
    }
    let lower = trimmed.to_lowercase();
    if matches!(
        lower.as_str(),
        "unknown artist"
            | "unknown"
            | "audio cd"
            | "cd-da"
            | "data disc"
            | "未知艺人"
            | "未知艺术家"
            | "未知歌手"
    ) {
        ""
    } else {
        trimmed
    }
}

fn short_md5(input: &str) -> String {
    let mut hasher = Md5::new();
    hasher.update(input.as_bytes());
    let full = hex::encode(hasher.finalize());
    full[..12].to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use tempfile::TempDir;

    fn make_valid_jpg(len: usize) -> Vec<u8> {
        let mut buf = vec![0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10, b'J', b'F', b'I', b'F'];
        buf.resize(len.max(1024), 0x3A);
        buf
    }

    fn make_valid_png(len: usize) -> Vec<u8> {
        let mut buf = vec![0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A];
        buf.resize(len.max(1024), 0x4B);
        buf
    }

    fn cleanup_test_cover_files(disc_id: &str) {
        let dir = optical_covers_dir();
        let stem = sanitize_disc_id(disc_id);
        for ext in ["jpg", "jpeg", "png", "webp"] {
            let p = dir.join(format!("{stem}.{ext}"));
            let _ = fs::remove_file(p);
        }
    }

    struct MockHttpServerGuard {
        stop: Arc<AtomicBool>,
        port: u16,
        handle: Option<std::thread::JoinHandle<()>>,
    }

    impl Drop for MockHttpServerGuard {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::SeqCst);
            let _ = TcpStream::connect(("127.0.0.1", self.port));
            if let Some(h) = self.handle.take() {
                let _ = h.join();
            }
        }
    }

    #[test]
    fn sanitize_disc_id_preserves_mb_discid_and_blocks_traversal_and_devices() {
        assert_eq!(
            sanitize_disc_id("IeldkVfIh1wep_M8CMuDvA0nQ7Q-"),
            "IeldkVfIh1wep_M8CMuDvA0nQ7Q-"
        );
        assert_eq!(
            sanitize_disc_id("XzPS7vW.HPHsYem70H83dcb_02M-"),
            "XzPS7vW.HPHsYem70H83dcb_02M-"
        );
        assert_eq!(
            sanitize_disc_id("datadisc-0123456789abcdef"),
            "datadisc-0123456789abcdef"
        );
        assert_eq!(sanitize_disc_id("  "), "unknown_disc");
        let sanitized_traversal = sanitize_disc_id("..\\../G:\\evil:id");
        assert!(!sanitized_traversal.contains('/'));
        assert!(!sanitized_traversal.contains('\\'));
        assert!(!sanitized_traversal.contains(':'));
        assert!(!sanitized_traversal.contains(".."));
        assert!(!sanitized_traversal.starts_with('.'));
        assert!(!sanitized_traversal.ends_with('.'));
        assert_eq!(sanitize_disc_id("CON"), "disc_CON");
        assert_eq!(sanitize_disc_id("nul.txt"), "disc_nul.txt");
    }

    #[test]
    fn sanitize_disc_cache_stem_handles_long_cjk_titles_without_utf8_panic() {
        let cjk_mid_codepoint_cases = [
            // 34 pure 3-byte Japanese City Pop chars (102 UTF-8 bytes; byte 64 lands at +1 inside 'ク')
            "山下達郎真夜中のドア竹内まりやプラスティックラブ杏里タイムリー初回盤",
            // 2 ASCII + 34 3-byte Chinese classical chars (104 UTF-8 bytes; byte 64 lands at +2 inside '埋')
            "CD中央民族乐团春江花月夜高山流水广陵散十面埋伏渔舟唱晚梅花三弄古琴名曲",
            // Mixed ASCII + Japanese City Pop (>96 chars & >200 bytes; byte 64 lands at +2 inside '竹')
            "CityPop_山下達郎_ビッグウェイブ_真夜中のドア_竹内まりや_プラスティックラブ_大貫妙子_サンシャワー_杏里_タイムリー_角松敏生_1984_SACD_Edition_Remastered_Bonus_Disc",
        ];

        for title in cjk_mid_codepoint_cases {
            assert!(
                title.len() > 96,
                "test fixture must exceed 96 UTF-8 bytes: {title}"
            );
            assert!(
                !title.is_char_boundary(64),
                "byte index 64 must fall strictly inside a multi-byte UTF-8 char for: {title}"
            );

            let prefix = truncate_utf8_bytes(title, 64);
            assert!(prefix.len() <= 64);
            assert!(prefix.len() >= 61);
            assert!(title.is_char_boundary(prefix.len()));
            assert!(title.starts_with(prefix));

            let next_ch = title[prefix.len()..].chars().next().unwrap();
            assert!(prefix.len() + next_ch.len_utf8() > 64);

            let stem = sanitize_disc_id(title);
            assert!(!stem.is_empty());
            assert!(stem.len() <= 96);
            assert!(!stem.contains(".."));
            assert!(!stem.starts_with('.'));
            assert!(!stem.ends_with('.'));
        }

        // Exact 64-byte char boundary (1 ASCII + 33 3-byte CJK chars = 100 bytes; 1 + 21*3 == 64)
        let exact_boundary = "A春江花月夜高山流水广陵散十面埋伏渔舟唱晚梅花三弄古琴名曲平沙落雁阳";
        assert!(exact_boundary.len() > 96);
        assert!(exact_boundary.is_char_boundary(64));
        assert_eq!(truncate_utf8_bytes(exact_boundary, 64).len(), 64);

        // Distinct >96-char CJK titles get distinct MD5-suffixed stems without panicking.
        let long_a = format!("{}甲", "高山流水春江花月夜".repeat(12));
        let long_b = format!("{}乙", "高山流水春江花月夜".repeat(12));
        let stem_a = sanitize_disc_id(&long_a);
        let stem_b = sanitize_disc_id(&long_b);
        assert_eq!(stem_a.len(), 64 + 1 + 12);
        assert_ne!(stem_a, stem_b);
    }

    #[test]
    fn generic_optical_album_title_filter_is_accurate() {
        assert!(is_generic_optical_album_title(""));
        assert!(is_generic_optical_album_title("   "));
        assert!(is_generic_optical_album_title("Audio CD"));
        assert!(is_generic_optical_album_title("audio   cd"));
        assert!(is_generic_optical_album_title("Unknown Album"));
        assert!(is_generic_optical_album_title("未知专辑"));
        assert!(is_generic_optical_album_title("Hi-Res 数据光盘"));
        assert!(is_generic_optical_album_title("Track 01"));

        assert!(!is_generic_optical_album_title("1989"));
        assert!(!is_generic_optical_album_title("IV"));
        assert!(!is_generic_optical_album_title("Cerulean Verge"));
        assert!(!is_generic_optical_album_title("范特西"));
    }

    #[tokio::test]
    async fn tier1_cache_tier2_session_and_local_file_replacement_work() {
        let tmp = TempDir::new().unwrap();
        let db = Database::new_in_memory().unwrap();
        let artwork = ArtworkService::new(db.clone()).unwrap();
        let disc_id = format!("__test_opt_{}", Uuid::new_v4().simple());

        let session_png_path = tmp.path().join("G_drive_front.png");
        fs::write(&session_png_path, make_valid_png(2048)).unwrap();

        // Tier 2 resolves from disc_session_cover and copies into optical_covers_dir()
        let resolved = resolve_optical_disc_cover(
            &artwork,
            &db,
            &disc_id,
            "Unknown Artist",
            "Audio CD",
            None,
            None,
            Some(&session_png_path),
            false,
        )
        .await
        .unwrap()
        .expect("Tier 2 should resolve cover");

        assert!(resolved.0.ends_with(".png"));
        assert!(Path::new(&resolved.0).is_file());
        assert_ne!(Path::new(&resolved.0), session_png_path.as_path());

        // Tier 1 returns cached cover even if original disc_session_cover on G:\ is removed
        fs::remove_file(&session_png_path).unwrap();
        let cached_hit = resolve_optical_disc_cover(
            &artwork,
            &db,
            &disc_id,
            "Unknown Artist",
            "Audio CD",
            None,
            None,
            None,
            false,
        )
        .await
        .unwrap()
        .expect("Tier 1 should hit DB cache");
        assert_eq!(cached_hit.0, resolved.0);

        // Replacing with a JPG via set_optical_disc_cover_from_file cleans up old .png and bumps timestamp
        let manual_jpg_path = tmp.path().join("manual.jpg");
        fs::write(&manual_jpg_path, make_valid_jpg(3072)).unwrap();
        let (jpg_dest, jpg_ts) =
            set_optical_disc_cover_from_file(&db, &disc_id, &manual_jpg_path).unwrap();
        assert!(jpg_dest.ends_with(".jpg"));
        assert!(Path::new(&jpg_dest).is_file());
        assert!(!Path::new(&resolved.0).exists());
        assert!(jpg_ts > resolved.1);

        cleanup_test_cover_files(&disc_id);
    }

    #[tokio::test]
    async fn tier3_caa_fallback_and_set_cover_from_url_validate_magic_bytes() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let valid_jpg = make_valid_jpg(2048);
        let valid_jpg_for_srv = valid_jpg.clone();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_for_srv = Arc::clone(&stop);

        let server_handle = std::thread::spawn(move || {
            while !stop_for_srv.load(Ordering::SeqCst) {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                if stop_for_srv.load(Ordering::SeqCst) {
                    break;
                }
                let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                let mut req_buf = [0u8; 2048];
                let n = stream.read(&mut req_buf).unwrap_or(0);
                if n == 0 {
                    continue;
                }
                let req_line = String::from_utf8_lossy(&req_buf[..n]);
                let first_line = req_line.lines().next().unwrap_or("");

                if first_line.contains("/release/rel-1/front-1200") {
                    let resp = b"HTTP/1.1 404 Not Found\r\nContent-Length: 9\r\nConnection: close\r\n\r\nNot Found";
                    let _ = stream.write_all(resp);
                } else if first_line.contains("/release/rel-1/front")
                    || first_line.contains("/custom-cover.jpg")
                {
                    let header = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: image/jpeg\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        valid_jpg_for_srv.len()
                    );
                    let _ = stream.write_all(header.as_bytes());
                    let _ = stream.write_all(&valid_jpg_for_srv);
                } else {
                    let html = vec![b'<'; 2048];
                    let header = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        html.len()
                    );
                    let _ = stream.write_all(header.as_bytes());
                    let _ = stream.write_all(&html);
                }
                let _ = stream.flush();
            }
        });

        let _srv_guard = MockHttpServerGuard {
            stop,
            port,
            handle: Some(server_handle),
        };

        let base = format!("http://127.0.0.1:{port}");
        let caa_bytes = fetch_caa_cover_with_base(&base, Some("rel-1"), Some("rg-1"))
            .await
            .expect("Should fall back from /front-1200 (404) to /front (200)");
        assert_eq!(caa_bytes, valid_jpg);

        let db = Database::new_in_memory().unwrap();
        let artwork = ArtworkService::new(db.clone()).unwrap();
        let disc_id = format!("__test_opt_url_{}", Uuid::new_v4().simple());

        // HTML error body masquerading as 200 OK must fail magic byte validation
        let bad_res =
            set_optical_disc_cover_from_url(&artwork, &db, &disc_id, &format!("{base}/bad.html"))
                .await;
        assert!(bad_res.is_err());

        // Valid 1200px JPEG succeeds and persists
        let (saved_path, saved_ts) = set_optical_disc_cover_from_url(
            &artwork,
            &db,
            &disc_id,
            &format!("{base}/custom-cover.jpg"),
        )
        .await
        .unwrap();
        assert!(Path::new(&saved_path).is_file());
        assert!(saved_ts >= 1);

        cleanup_test_cover_files(&disc_id);
    }

    #[tokio::test]
    async fn read_bounded_response_bytes_rejects_oversized_chunked_stream() {
        const CAP_BYTES: usize = 4096;
        let valid_payload = make_valid_jpg(CAP_BYTES);
        let valid_payload_srv = valid_payload.clone();

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_srv = Arc::clone(&stop);

        let server_handle = std::thread::spawn(move || {
            while !stop_srv.load(Ordering::SeqCst) {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                if stop_srv.load(Ordering::SeqCst) {
                    break;
                }
                let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                let mut req_buf = [0u8; 2048];
                let n = stream.read(&mut req_buf).unwrap_or(0);
                if n == 0 {
                    continue;
                }
                let req_text = String::from_utf8_lossy(&req_buf[..n]);
                let first_line = req_text.lines().next().unwrap_or("");

                if first_line.contains("/chunked-ok") {
                    let hdr = "HTTP/1.1 200 OK\r\nContent-Type: image/jpeg\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n";
                    if stream.write_all(hdr.as_bytes()).is_ok() {
                        for chunk in valid_payload_srv.chunks(1024) {
                            let len_line = format!("{:x}\r\n", chunk.len());
                            if stream.write_all(len_line.as_bytes()).is_err()
                                || stream.write_all(chunk).is_err()
                                || stream.write_all(b"\r\n").is_err()
                            {
                                break;
                            }
                        }
                        let _ = stream.write_all(b"0\r\n\r\n");
                    }
                } else if first_line.contains("/chunked-oversized") {
                    let hdr = "HTTP/1.1 200 OK\r\nContent-Type: image/jpeg\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n";
                    if stream.write_all(hdr.as_bytes()).is_ok() {
                        let chunk = vec![0xABu8; 1024];
                        let len_line = format!("{:x}\r\n", chunk.len());
                        for _ in 0..64 {
                            if stream.write_all(len_line.as_bytes()).is_err()
                                || stream.write_all(&chunk).is_err()
                                || stream.write_all(b"\r\n").is_err()
                            {
                                break;
                            }
                        }
                        let _ = stream.write_all(b"0\r\n\r\n");
                    }
                } else {
                    let hdr = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: image/jpeg\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        CAP_BYTES * 10
                    );
                    let _ = stream.write_all(hdr.as_bytes());
                }
                let _ = stream.flush();
            }
        });

        let _srv_guard = MockHttpServerGuard {
            stop,
            port,
            handle: Some(server_handle),
        };

        let client = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(5))
            .build()
            .unwrap();
        let base = format!("http://127.0.0.1:{port}");

        let ok_resp = client.get(format!("{base}/chunked-ok")).send().await.unwrap();
        let ok_bytes = read_bounded_response_bytes(ok_resp, CAP_BYTES)
            .await
            .expect("valid chunked stream within cap must succeed");
        assert_eq!(ok_bytes, valid_payload);

        let over_resp = client
            .get(format!("{base}/chunked-oversized"))
            .send()
            .await
            .unwrap();
        assert!(
            read_bounded_response_bytes(over_resp, CAP_BYTES)
                .await
                .is_none(),
            "oversized chunked stream must be rejected"
        );

        let cl_resp = client
            .get(format!("{base}/oversized-cl"))
            .send()
            .await
            .unwrap();
        assert!(
            read_bounded_response_bytes(cl_resp, CAP_BYTES)
                .await
                .is_none(),
            "oversized Content-Length response must be rejected"
        );
    }
}
