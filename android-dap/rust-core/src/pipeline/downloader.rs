use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::future::Future;
use std::io::{Read, Write};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use chrono::Utc;
use futures_util::future::join_all;
use futures_util::stream::{self, StreamExt};
use md5::{Digest, Md5};
use once_cell::sync::Lazy;
use reqwest::header::{HeaderValue, CONTENT_RANGE, ETAG, LAST_MODIFIED, RANGE, USER_AGENT};
use reqwest::{Client, Response, StatusCode};
use serde::{Deserialize, Serialize};
use tokio::io::AsyncWriteExt;
use tokio::sync::{Notify, OwnedSemaphorePermit, Semaphore};
use tracing::{debug, info, warn};
use url::Url;

use crate::error::{AppError, AppResult};
use crate::pipeline::extractor::sanitize_windows_filename;

/// Mandatory User-Agent required by Baidu Netdisk official `dlink` downloads.
/// Maximum bytes read from an unexpected HTTP error/HTML body before truncating
/// so a multi-GB `200 OK` binary stream (when `206 Partial Content` was expected)
/// can never OOM a 4GB RAM Android DAP.
pub(crate) const MAX_HTTP_ERROR_SNIPPET_BYTES: usize = 4 * 1024;
pub(crate) const MAX_BAIDU_API_TEXT_BYTES: usize = 2 * 1024 * 1024;

/// Stream an HTTP response body into UTF-8 text capped strictly at `max_bytes`.
pub(crate) async fn read_response_text_bounded(
    mut resp: reqwest::Response,
    max_bytes: usize,
) -> Result<String, reqwest::Error> {
    let mut buf = Vec::with_capacity(max_bytes.min(4096));
    while let Some(chunk) = resp.chunk().await? {
        let remaining = max_bytes.saturating_sub(buf.len());
        if remaining == 0 {
            break;
        }
        let take = chunk.len().min(remaining);
        buf.extend_from_slice(&chunk[..take]);
        if buf.len() >= max_bytes {
            break;
        }
    }
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

/// Pure byte-stream truncation helper backing unit tests for bounded HTTP text caps.
#[cfg(test)]
pub(crate) fn collect_chunks_bounded<'a, I>(chunks: I, max_bytes: usize) -> String
where
    I: IntoIterator<Item = &'a [u8]>,
{
    let mut buf = Vec::with_capacity(max_bytes.min(4096));
    for chunk in chunks {
        let remaining = max_bytes.saturating_sub(buf.len());
        if remaining == 0 {
            break;
        }
        let take = chunk.len().min(remaining);
        buf.extend_from_slice(&chunk[..take]);
        if buf.len() >= max_bytes {
            break;
        }
    }
    String::from_utf8_lossy(&buf).into_owned()
}

pub const BAIDU_DLINK_USER_AGENT: &str = "pan.baidu.com";

/// Required free disk space multiplier (2.2x total download size to cover archive + extracted audio).
pub const DISK_SPACE_SAFETY_MULTIPLIER_NUM: u128 = 22;
pub const DISK_SPACE_SAFETY_MULTIPLIER_DEN: u128 = 10;

/// Maximum retry attempts per file/segment on transient network/5xx errors.
const MAX_DOWNLOAD_RETRIES: u32 = 6;

/// Progress notification throttle interval (~250ms = 4Hz for 60 FPS Android Compose UI).
const PROGRESS_EMIT_INTERVAL: Duration = Duration::from_millis(250);

/// Checkpoint flush threshold (2 MiB).
const CHECKPOINT_FLUSH_BYTES: u64 = 2 * 1024 * 1024;

/// Minimum interval (ms) between global `.seg.json` checkpoint disk writes per file.
const SEG_CHECKPOINT_THROTTLE_MS: u64 = 1500;

/// Small 64 KiB streaming read/write sub-slice granularity (4GB RAM Snapdragon 680 budget).
pub const STREAM_BUFFER_CAPACITY: usize = 64 * 1024;

/// Coalesced 256 KiB per-segment write buffer flushed asynchronously via the dedicated
/// `spawn_blocking` writer thread (`pwrite64` / `seek_write`), keeping Tokio HTTP tasks
/// 100% non-blocking at 20+ MB/s on Android exFAT MicroSD cards.
pub const PARALLEL_WRITE_COALESCE_BYTES: usize = 256 * 1024;

/// Bounded queue depth for the dedicated blocking disk writer (`12 * 256 KiB = 3 MiB` max queued).
const PARALLEL_WRITER_QUEUE_CAP: usize = 12;

/// Minimum file size (4 MiB) to activate multi-connection parallel HTTP Range segments.
pub const MIN_PARALLEL_FILE_SIZE: u64 = 4 * 1024 * 1024;

/// Total concurrent HTTP/1.1 Range connections budget capped at 8 for 4GB RAM Android DAP.
pub const PARALLEL_RANGE_WORKERS: usize = 8;

/// Maximum files downloaded concurrently when a task contains multiple tracks/files
/// (total active sockets never exceed `PARALLEL_RANGE_WORKERS` = 8).
pub const MAX_CONCURRENT_FILES: usize = 2;

/// Default fine-grained segment size (4 MiB) for files 32..=256 MiB.
pub const DEFAULT_SEGMENT_SIZE: u64 = 4 * 1024 * 1024;

/// Minimum remaining bytes (2 MiB) in an active segment before an idle worker steals half of it.
pub const TAIL_STEAL_MIN_REMAINING: u64 = 2 * 1024 * 1024;

/// Maximum edge IPv4 endpoints cached per file (tuned for 4GB RAM).
const MAX_EDGE_ENDPOINTS: usize = 8;

/// Maximum IP-pinned reqwest clients retained globally.
const PINNED_CLIENT_CACHE_CAP: usize = 16;

/// Straggler killer window & threshold: evict slow edge IPs under 256 KiB/s when a >1.5 MB/s IP exists.
const STRAGGLER_CHECK_INTERVAL: Duration = Duration::from_millis(2500);
const STRAGGLER_MIN_BPS: u64 = 256 * 1024;
const STRAGGLER_FAST_BASELINE_BPS: u64 = 1_500_000;
const CHUNK_READ_TIMEOUT: Duration = Duration::from_secs(15);

/// 4 MiB threshold above which Baidu Netdisk sliced uploads report a
/// chunk-combined MD5 instead of whole-file MD5.
const BAIDU_SLICE_MD5_THRESHOLD: u64 = 4 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct DownloadCandidate {
    pub url: String,
    pub user_agent: String,
}

/// Schema identifier and version for crash-safe segmented download metadata.
pub const HIRES_SEG_V2_SCHEMA: &str = "HIRES_SEG_V2";
pub const HIRES_SEG_V2_VERSION: u32 = 2;

/// Minimum free space threshold (64 MiB) before starting a cloud transfer whose size is not yet known.
pub const MIN_PRE_TRANSFER_FREE_BYTES: u64 = 64 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct DownloadFileSpec {
    pub fs_id: u64,
    pub filename: String,
    /// Relative path inside the cloud folder (e.g., `Disc1/album.part1.rar` or `album.7z`).
    pub relative_path: String,
    /// Full Baidu cloud path (e.g. `/apps/HiResDesk/HiResDesk_tmp/task_xxx/album.zip`) used to
    /// re-resolve expired 403/410 CDN URLs even in Pure-BDUSS mode.
    pub cloud_path: Option<String>,
    pub dlink: String,
    pub size: u64,
    pub md5: Option<String>,
    pub candidate_urls: Vec<DownloadCandidate>,
}

/// Small bounded cache of IP-pinned HTTP/1.1 direct clients (`.resolve(host, addr)` + `.no_proxy()`)
/// so TLS SNI stays intact while fanning up to 8 workers across distinct CDN edge IPv4 addresses.
static PINNED_EDGE_CLIENTS: Lazy<RwLock<HashMap<(String, SocketAddr), Client>>> =
    Lazy::new(|| RwLock::new(HashMap::new()));

fn get_or_build_pinned_client(host: &str, addr: SocketAddr) -> Option<Client> {
    let key = (host.to_string(), addr);
    if let Ok(guard) = PINNED_EDGE_CLIENTS.read() {
        if let Some(c) = guard.get(&key) {
            return Some(c.clone());
        }
    }
    let built = Client::builder()
        .http1_only()
        .no_proxy()
        .tcp_nodelay(true)
        .tcp_keepalive(Duration::from_secs(30))
        .connect_timeout(Duration::from_secs(8))
        .read_timeout(Duration::from_secs(25))
        .pool_max_idle_per_host(8)
        .redirect(reqwest::redirect::Policy::limited(6))
        .resolve(host, addr)
        .build()
        .ok()?;
    if let Ok(mut guard) = PINNED_EDGE_CLIENTS.write() {
        if guard.len() >= PINNED_CLIENT_CACHE_CAP {
            guard.clear();
        }
        guard.insert(key, built.clone());
    }
    Some(built)
}

fn is_loopback_host(host: &str) -> bool {
    let h = host.trim().to_ascii_lowercase();
    h == "127.0.0.1" || h == "localhost" || h == "::1" || h == "[::1]"
}

struct EdgeEndpoint {
    id: usize,
    host: String,
    addr: Option<SocketAddr>,
    url: String,
    user_agent: String,
    client: Client,
    ewma_bps: AtomicU64,
    active: AtomicUsize,
    disabled: AtomicBool,
    consecutive_errors: AtomicU32,
}

impl EdgeEndpoint {
    fn record_sample_bps(&self, sample_bps: u64) {
        let sample = sample_bps.max(1);
        let prev = self.ewma_bps.load(Ordering::Relaxed);
        let next = if prev == 0 {
            sample
        } else {
            ((prev as f64) * 0.6 + (sample as f64) * 0.4).round() as u64
        };
        self.ewma_bps.store(next.max(1), Ordering::Relaxed);
        self.consecutive_errors.store(0, Ordering::Relaxed);
    }

    fn mark_disabled(&self, reason: &str) {
        let was_disabled = self.disabled.swap(true, Ordering::AcqRel);
        if !was_disabled {
            self.consecutive_errors.fetch_add(1, Ordering::Relaxed);
            debug!(
                "Disabled edge endpoint #{} ({} {:?}): {}",
                self.id, self.host, self.addr, reason
            );
        }
    }
}

struct ActiveEndpointGuard {
    endpoint: Arc<EdgeEndpoint>,
}

impl ActiveEndpointGuard {
    fn new(endpoint: Arc<EdgeEndpoint>) -> Self {
        endpoint.active.fetch_add(1, Ordering::AcqRel);
        Self { endpoint }
    }
}

impl Drop for ActiveEndpointGuard {
    fn drop(&mut self) {
        self.endpoint.active.fetch_sub(1, Ordering::AcqRel);
    }
}

struct EdgeEndpointPool {
    endpoints: RwLock<Vec<Arc<EdgeEndpoint>>>,
    generation: AtomicU64,
}

impl EdgeEndpointPool {
    fn new(endpoints: Vec<Arc<EdgeEndpoint>>) -> Self {
        Self {
            endpoints: RwLock::new(endpoints),
            generation: AtomicU64::new(1),
        }
    }

    fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    fn endpoint_count(&self) -> usize {
        self.endpoints.read().map(|g| g.len()).unwrap_or(0)
    }

    fn replace_endpoints(&self, new_eps: Vec<Arc<EdgeEndpoint>>) {
        if let Ok(mut guard) = self.endpoints.write() {
            *guard = new_eps;
        }
        self.generation.fetch_add(1, Ordering::AcqRel);
    }

    fn reenable_all(&self) {
        if let Ok(guard) = self.endpoints.read() {
            for ep in guard.iter() {
                ep.disabled.store(false, Ordering::Release);
                ep.consecutive_errors.store(0, Ordering::Release);
            }
        }
        self.generation.fetch_add(1, Ordering::AcqRel);
    }

    fn all_disabled(&self) -> bool {
        self.endpoints
            .read()
            .map(|g| g.is_empty() || g.iter().all(|e| e.disabled.load(Ordering::Acquire)))
            .unwrap_or(true)
    }

    fn best_ewma_bps(&self) -> u64 {
        self.endpoints
            .read()
            .map(|g| {
                g.iter()
                    .filter(|e| !e.disabled.load(Ordering::Acquire))
                    .map(|e| e.ewma_bps.load(Ordering::Relaxed))
                    .max()
                    .unwrap_or(0)
            })
            .unwrap_or(0)
    }

    fn has_other_enabled_faster(&self, exclude_id: usize, min_bps: u64) -> bool {
        self.endpoints
            .read()
            .map(|g| {
                g.iter().any(|e| {
                    e.id != exclude_id
                        && !e.disabled.load(Ordering::Acquire)
                        && e.ewma_bps.load(Ordering::Relaxed) > min_bps
                })
            })
            .unwrap_or(false)
    }

    fn pick_endpoint(&self) -> Option<ActiveEndpointGuard> {
        let guard = self.endpoints.read().ok()?;
        let mut best_unprobed: Option<(usize, &Arc<EdgeEndpoint>)> = None;
        for ep in guard.iter() {
            if ep.disabled.load(Ordering::Acquire) {
                continue;
            }
            let ewma = ep.ewma_bps.load(Ordering::Relaxed);
            let act = ep.active.load(Ordering::Acquire);
            if ewma == 0 && act < 2 && best_unprobed.map(|(a, _)| act < a).unwrap_or(true) {
                best_unprobed = Some((act, ep));
            }
        }
        if let Some((_, ep)) = best_unprobed {
            return Some(ActiveEndpointGuard::new(Arc::clone(ep)));
        }

        let mut best_scored: Option<(u64, usize, &Arc<EdgeEndpoint>)> = None;
        for ep in guard.iter() {
            if ep.disabled.load(Ordering::Acquire) {
                continue;
            }
            let ewma = ep.ewma_bps.load(Ordering::Relaxed);
            let act = ep.active.load(Ordering::Acquire);
            let score = ewma.max(64 * 1024) / (act as u64 + 1);
            let is_better = match best_scored {
                None => true,
                Some((best_score, best_act, _)) => {
                    score > best_score || (score == best_score && act < best_act)
                }
            };
            if is_better {
                best_scored = Some((score, act, ep));
            }
        }

        best_scored.map(|(_, _, ep)| ActiveEndpointGuard::new(Arc::clone(ep)))
    }
}

async fn build_edge_endpoints(
    candidates: &[DownloadCandidate],
    fallback_client: &Client,
) -> Vec<Arc<EdgeEndpoint>> {
    let mut seen_host_url: HashSet<(String, String)> = HashSet::new();
    let mut distinct_hosts: HashSet<String> = HashSet::new();
    let mut deduped: Vec<(String, u16, String, String)> = Vec::new();

    for cand in candidates {
        let trimmed_url = cand.url.trim();
        if trimmed_url.is_empty() {
            continue;
        }
        let Ok(parsed) = Url::parse(trimmed_url) else {
            continue;
        };
        let Some(host_raw) = parsed.host_str() else {
            continue;
        };
        let host = host_raw.to_ascii_lowercase();
        let port = parsed.port_or_known_default().unwrap_or(443);

        if !distinct_hosts.contains(&host) {
            if distinct_hosts.len() >= 4 {
                continue;
            }
            distinct_hosts.insert(host.clone());
        }
        if seen_host_url.insert((host.clone(), trimmed_url.to_string())) {
            let ua = if cand.user_agent.trim().is_empty() {
                BAIDU_DLINK_USER_AGENT.to_string()
            } else {
                cand.user_agent.clone()
            };
            deduped.push((host, port, trimmed_url.to_string(), ua));
        }
    }

    if deduped.is_empty() {
        return Vec::new();
    }

    let resolved_groups: Vec<Vec<(String, Option<SocketAddr>, String, String, Client)>> =
        join_all(deduped.into_iter().map(|(host, port, url, ua)| {
            let fallback = fallback_client.clone();
            async move {
                if is_loopback_host(&host) {
                    return vec![(host, None, url, ua, fallback)];
                }

                let mut v4_addrs: Vec<SocketAddr> = Vec::new();
                let mut seen_ips: HashSet<std::net::Ipv4Addr> = HashSet::new();
                if let Ok(Ok(addrs)) = tokio::time::timeout(
                    Duration::from_secs(3),
                    tokio::net::lookup_host((host.as_str(), port)),
                )
                .await
                {
                    for addr in addrs {
                        if let SocketAddr::V4(v4) = addr {
                            if seen_ips.insert(*v4.ip()) {
                                v4_addrs.push(SocketAddr::V4(v4));
                            }
                        }
                    }
                }

                if v4_addrs.is_empty() {
                    return vec![(host, None, url, ua, fallback)];
                }

                let mut items = Vec::with_capacity(v4_addrs.len().min(MAX_EDGE_ENDPOINTS));
                for addr in v4_addrs.into_iter().take(MAX_EDGE_ENDPOINTS) {
                    if let Some(pinned) = get_or_build_pinned_client(&host, addr) {
                        items.push((host.clone(), Some(addr), url.clone(), ua.clone(), pinned));
                    }
                }
                if items.is_empty() {
                    items.push((host, None, url, ua, fallback));
                }
                items
            }
        }))
        .await;

    let per_group_cap = if resolved_groups.len() <= 1 {
        MAX_EDGE_ENDPOINTS
    } else {
        4
    };
    let mut endpoints: Vec<Arc<EdgeEndpoint>> = Vec::new();
    for group in resolved_groups {
        for (host, addr, url, user_agent, client) in group.into_iter().take(per_group_cap) {
            if endpoints.len() >= MAX_EDGE_ENDPOINTS {
                break;
            }
            let id = endpoints.len();
            endpoints.push(Arc::new(EdgeEndpoint {
                id,
                host,
                addr,
                url,
                user_agent,
                client,
                ewma_bps: AtomicU64::new(0),
                active: AtomicUsize::new(0),
                disabled: AtomicBool::new(false),
                consecutive_errors: AtomicU32::new(0),
            }));
        }
        if endpoints.len() >= MAX_EDGE_ENDPOINTS {
            break;
        }
    }

    endpoints
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DownloadCheckpoint {
    pub fs_id: u64,
    pub filename: String,
    pub total_size: u64,
    pub downloaded_bytes: u64,
    pub expected_md5: Option<String>,
    pub etag: Option<String>,
    #[serde(default)]
    pub last_modified: Option<String>,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SegmentState {
    pub start: u64,
    /// Inclusive end byte offset.
    pub end: u64,
    /// Next byte offset to write (`start <= current <= end + 1`).
    pub current: u64,
}

impl SegmentState {
    #[inline]
    pub fn is_done(&self) -> bool {
        self.current > self.end
    }

    #[inline]
    pub fn downloaded(&self) -> u64 {
        self.current
            .saturating_sub(self.start)
            .min(self.end.saturating_sub(self.start).saturating_add(1))
    }
}

/// `HIRES_SEG_V2` `.seg.json` checkpoint schema persisted atomically BEFORE creating or writing
/// any sparse `.part` file. Any mismatch in schema/version/fs_id/url_key/etag/last_modified/
/// total_bytes causes the stale `.part` file to be discarded safely and restarted clean.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SegmentedCheckpoint {
    #[serde(default)]
    pub schema: String,
    #[serde(default)]
    pub version: u32,
    #[serde(default)]
    pub fs_id: u64,
    #[serde(default)]
    pub url_key: String,
    #[serde(default)]
    pub cloud_path: String,
    #[serde(default)]
    pub etag: Option<String>,
    #[serde(default)]
    pub last_modified: Option<String>,
    #[serde(default, alias = "totalSize")]
    pub total_bytes: u64,
    #[serde(default)]
    pub chunk_size: u64,
    #[serde(default)]
    pub segments: Vec<SegmentState>,
    #[serde(default)]
    pub updated_at: String,
}

/// Parsed and strictly validated HTTP `Content-Range` byte bounds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParsedContentRange {
    pub start: u64,
    pub end: u64,
    pub total: Option<u64>,
}

/// Strictly validate an HTTP `206 Partial Content` `Content-Range` header before writing any
/// received byte range into a `.part` file.
pub fn parse_and_validate_content_range(
    header_val: Option<&str>,
    expected_start: u64,
    expected_end: Option<u64>,
    expected_total: u64,
) -> Result<ParsedContentRange, String> {
    let raw = header_val
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "缺少 Content-Range 响应头".to_string())?;

    let rest = if raw
        .as_bytes()
        .get(..6)
        .is_some_and(|b| b.eq_ignore_ascii_case(b"bytes "))
    {
        raw[6..].trim()
    } else {
        return Err(format!("非法 Content-Range 单位: {raw}"));
    };

    let (range_part, total_part) = rest
        .split_once('/')
        .ok_or_else(|| format!("非法 Content-Range 格式: {raw}"))?;

    let (start_str, end_str) = range_part
        .trim()
        .split_once('-')
        .ok_or_else(|| format!("非法 Content-Range 区间: {raw}"))?;

    let start: u64 = start_str
        .trim()
        .parse()
        .map_err(|_| format!("非法 Content-Range 起始偏移: {raw}"))?;
    let end: u64 = end_str
        .trim()
        .parse()
        .map_err(|_| format!("非法 Content-Range 结束偏移: {raw}"))?;

    let total: Option<u64> = if total_part.trim() == "*" {
        None
    } else {
        Some(
            total_part
                .trim()
                .parse()
                .map_err(|_| format!("非法 Content-Range 总长度: {raw}"))?,
        )
    };

    if start > end {
        return Err(format!("Content-Range 起始大于结束: {raw}"));
    }
    if start != expected_start {
        return Err(format!(
            "Content-Range 起始偏移不匹配: 期望 {expected_start}, 实际 {start} ({raw})"
        ));
    }
    if let Some(exp_end) = expected_end {
        if end > exp_end {
            return Err(format!(
                "Content-Range 结束偏移越界: 期望 <= {exp_end}, 实际 {end} ({raw})"
            ));
        }
    }
    if expected_total > 0 {
        if let Some(t) = total {
            if t != expected_total {
                return Err(format!(
                    "Content-Range 文件总长度不匹配: 期望 {expected_total}, 实际 {t} ({raw})"
                ));
            }
        }
        if end >= expected_total {
            return Err(format!(
                "Content-Range 结束偏移超出文件长度: total={expected_total}, end={end} ({raw})"
            ));
        }
    }

    Ok(ParsedContentRange { start, end, total })
}

/// Compute a stable cache/identity key for `.seg.json` that survives expiring signed CDN query tokens.
pub fn compute_url_key(spec: &DownloadFileSpec) -> String {
    if let Some(cp) = spec.cloud_path.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        return format!("cloud:{cp}");
    }
    if let Some(cand) = spec.candidate_urls.first() {
        if let Ok(parsed) = Url::parse(cand.url.trim()) {
            let host = parsed.host_str().unwrap_or("");
            return format!("url:{}{}", host.to_ascii_lowercase(), parsed.path());
        }
    }
    if !spec.dlink.trim().is_empty() {
        if let Ok(parsed) = Url::parse(spec.dlink.trim()) {
            let host = parsed.host_str().unwrap_or("");
            return format!("dlink:{}{}", host.to_ascii_lowercase(), parsed.path());
        }
    }
    format!("fsid:{}", spec.fs_id)
}

/// Choose the canonical segment chunk size for `total_size`.
pub fn compute_chunk_size(total_size: u64) -> u64 {
    if total_size == 0 {
        return 0;
    }
    if total_size > 256 * 1024 * 1024 {
        8 * 1024 * 1024
    } else if total_size > 32 * 1024 * 1024 {
        DEFAULT_SEGMENT_SIZE
    } else {
        (total_size / 8).max(512 * 1024)
    }
}

#[derive(Debug, Clone)]
pub struct DownloadProgress {
    pub downloaded_bytes: u64,
    pub total_bytes: u64,
    pub speed_bytes_per_sec: u64,
    pub eta_seconds: Option<u64>,
    pub current_file: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DownloadOutcome {
    Completed(Vec<PathBuf>),
    Paused,
    Cancelled,
}

/// Lock-free pause / resume / cancel controller shared between `PipelineManager`
/// and active file download workers.
#[derive(Debug, Default)]
pub struct TaskControl {
    paused: AtomicBool,
    cancelled: AtomicBool,
    notify: Notify,
}

impl TaskControl {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn pause(&self) {
        self.paused.store(true, Ordering::SeqCst);
        self.notify.notify_waiters();
    }

    pub fn resume(&self) {
        self.paused.store(false, Ordering::SeqCst);
        self.notify.notify_waiters();
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
        self.notify.notify_waiters();
    }

    pub fn is_paused(&self) -> bool {
        self.paused.load(Ordering::SeqCst)
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }

    pub fn notified(&self) -> tokio::sync::futures::Notified<'_> {
        self.notify.notified()
    }
}

#[derive(Default)]
struct BatchAbort {
    aborted: AtomicBool,
    notify: Notify,
}

impl BatchAbort {
    fn trigger(&self) {
        self.aborted.store(true, Ordering::SeqCst);
        self.notify.notify_waiters();
    }

    fn is_aborted(&self) -> bool {
        self.aborted.load(Ordering::SeqCst)
    }

    fn notified(&self) -> tokio::sync::futures::Notified<'_> {
        self.notify.notified()
    }
}

/// Build the official Baidu `dlink` request URL by appending `access_token`.
pub fn build_dlink_url(dlink: &str, access_token: &str) -> String {
    let sep = if dlink.contains('?') { '&' } else { '?' };
    format!(
        "{dlink}{sep}access_token={}",
        urlencoding::encode(access_token)
    )
}

/// Positioned thread-safe write to `file` at `offset` without mutating shared cursor state.
#[cfg(windows)]
fn write_all_at(file: &File, mut buf: &[u8], mut offset: u64) -> std::io::Result<()> {
    use std::os::windows::fs::FileExt;
    while !buf.is_empty() {
        let written = file.seek_write(buf, offset)?;
        if written == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::WriteZero,
                "failed to write whole buffer at offset",
            ));
        }
        buf = &buf[written..];
        offset += written as u64;
    }
    Ok(())
}

#[cfg(unix)]
fn write_all_at(file: &File, buf: &[u8], offset: u64) -> std::io::Result<()> {
    use std::os::unix::fs::FileExt;
    file.write_all_at(buf, offset)
}

/// Query free disk space available to the current user at `target_dir` using POSIX `statvfs`
/// on Android/Unix (walks up ancestor directories until an existing mount point is found).
#[cfg(unix)]
pub fn get_available_disk_space(target_dir: &Path) -> AppResult<u64> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let mut probe = target_dir.to_path_buf();
    while !probe.exists() {
        match probe.parent() {
            Some(parent) if parent != probe => probe = parent.to_path_buf(),
            _ => break,
        }
    }
    if !probe.exists() {
        probe = PathBuf::from("/");
    }

    let c_path = CString::new(probe.as_os_str().as_bytes())
        .map_err(|e| AppError::InvalidInput(format!("路径包含非法空字节: {e}")))?;

    let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
    let rc = unsafe { libc::statvfs(c_path.as_ptr(), &mut stat) };
    if rc != 0 {
        return Err(AppError::Io(std::io::Error::last_os_error().to_string()));
    }

    let block_size = if stat.f_frsize > 0 {
        stat.f_frsize as u64
    } else {
        stat.f_bsize as u64
    };
    Ok((stat.f_bavail as u64).saturating_mul(block_size))
}

#[cfg(not(unix))]
pub fn get_available_disk_space(_target_dir: &Path) -> AppResult<u64> {
    Ok(u64::MAX)
}

/// Pre-flight disk space guard: requires at least `2.2 * total_bytes` free space
/// so both the downloaded archive(s) and extracted Hi-Res audio fit safely.
pub fn check_disk_space_for_download(target_dir: &Path, total_bytes: u64) -> AppResult<()> {
    if total_bytes == 0 {
        return Ok(());
    }
    let available = get_available_disk_space(target_dir)?;
    let required = ((total_bytes as u128) * DISK_SPACE_SAFETY_MULTIPLIER_NUM)
        .div_ceil(DISK_SPACE_SAFETY_MULTIPLIER_DEN);

    if (available as u128) < required {
        return Err(AppError::DiskSpaceInsufficient {
            required_bytes: required.min(u64::MAX as u128) as u64,
            available_bytes: available,
        });
    }
    Ok(())
}

/// Returns true iff `md5` is a standard 32-character hexadecimal MD5 digest.
pub fn is_standard_md5_hex(md5: &str) -> bool {
    md5.len() == 32 && md5.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Stream-compute the lowercase hex MD5 of a file using a 64 KiB buffer.
pub fn compute_file_md5(path: &Path) -> AppResult<String> {
    let mut file = File::open(path)?;
    let mut hasher = Md5::new();
    let mut buf = vec![0u8; STREAM_BUFFER_CAPACITY];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex::encode(hasher.finalize()))
}

/// Verify downloaded file integrity:
/// 1. Always validates exact byte size when `expected_size > 0`.
/// 2. Validates whole-file MD5 for files `<= 4 MiB` (or when `strict_md5 == true`).
pub fn verify_downloaded_file(
    path: &Path,
    expected_size: u64,
    expected_md5: Option<&str>,
    strict_md5: bool,
) -> AppResult<()> {
    let meta = fs::metadata(path)?;
    let actual_size = meta.len();

    if expected_size > 0 && actual_size != expected_size {
        return Err(AppError::Io(format!(
            "文件大小校验失败 ({}): 期望 {} 字节，实际 {} 字节",
            path.display(),
            expected_size,
            actual_size
        )));
    }

    if let Some(raw_md5) = expected_md5.map(str::trim).filter(|s| !s.is_empty()) {
        if !is_standard_md5_hex(raw_md5) {
            return Ok(());
        }

        if !strict_md5 && actual_size > BAIDU_SLICE_MD5_THRESHOLD {
            debug!(
                "Fast-verified exact size ({} bytes) for large Baidu file {}; skipping slice-MD5 mismatch",
                actual_size,
                path.display()
            );
            return Ok(());
        }

        let actual_md5 = compute_file_md5(path)?;
        if !actual_md5.eq_ignore_ascii_case(raw_md5) {
            return Err(AppError::Io(format!(
                "文件 MD5 校验失败 ({}): 期望 {}, 实际 {}",
                path.display(),
                raw_md5.to_ascii_lowercase(),
                actual_md5
            )));
        }
    }

    Ok(())
}

fn part_path_for(final_path: &Path) -> PathBuf {
    PathBuf::from(format!("{}.part", final_path.display()))
}

fn meta_path_for(final_path: &Path) -> PathBuf {
    PathBuf::from(format!("{}.meta.json", final_path.display()))
}

fn seg_path_for(final_path: &Path) -> PathBuf {
    PathBuf::from(format!("{}.seg.json", final_path.display()))
}

fn write_checkpoint(meta_path: &Path, cp: &DownloadCheckpoint) {
    if let Ok(json) = serde_json::to_vec(cp) {
        let tmp_path = PathBuf::from(format!("{}.tmp", meta_path.display()));
        if let Ok(mut f) = File::create(&tmp_path) {
            if f.write_all(&json).is_ok() && f.sync_data().is_ok() {
                drop(f);
                let _ = fs::rename(&tmp_path, meta_path);
                return;
            }
        }
        let _ = fs::remove_file(&tmp_path);
    }
}

fn load_linear_checkpoint(meta_path: &Path, fs_id: u64, total_size: u64) -> Option<DownloadCheckpoint> {
    let raw = fs::read_to_string(meta_path).ok()?;
    let parsed: DownloadCheckpoint = serde_json::from_str(&raw).ok()?;
    if parsed.fs_id != fs_id || parsed.total_size != total_size {
        return None;
    }
    Some(parsed)
}

/// Atomically persist `HIRES_SEG_V2` `.seg.json` checkpoint via `.tmp` + `sync_data` + `rename`.
fn write_seg_checkpoint_atomic(seg_path: &Path, cp: &SegmentedCheckpoint) -> std::io::Result<()> {
    if let Some(parent) = seg_path.parent() {
        fs::create_dir_all(parent)?;
    }
    let json = serde_json::to_vec(cp)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    let tmp_path = PathBuf::from(format!("{}.tmp", seg_path.display()));
    let write_res = (|| -> std::io::Result<()> {
        let mut f = File::create(&tmp_path)?;
        f.write_all(&json)?;
        f.sync_data()?;
        Ok(())
    })();
    if let Err(e) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(e);
    }
    if let Err(e) = fs::rename(&tmp_path, seg_path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(e);
    }
    Ok(())
}

fn write_seg_checkpoint(seg_path: &Path, cp: &SegmentedCheckpoint) {
    if let Err(e) = write_seg_checkpoint_atomic(seg_path, cp) {
        warn!(
            "Failed to atomically write .seg.json checkpoint {}: {e}",
            seg_path.display()
        );
    }
}

fn validate_segments_bounds(segments: &[SegmentState], total_bytes: u64) -> bool {
    if segments.is_empty() || total_bytes == 0 {
        return false;
    }
    let mut sorted: Vec<(u64, u64, u64)> = segments
        .iter()
        .map(|s| (s.start, s.end, s.current))
        .collect();
    sorted.sort_by_key(|&(start, _, _)| start);
    let mut expected_next = 0u64;
    for (start, end, current) in sorted {
        if start != expected_next || end < start || end >= total_bytes {
            return false;
        }
        if current < start || current > end.saturating_add(1) {
            return false;
        }
        expected_next = end.saturating_add(1);
    }
    expected_next == total_bytes
}

fn load_seg_checkpoint_full(
    seg_path: &Path,
    fs_id: u64,
    total_bytes: u64,
    expected_url_key: &str,
) -> Option<SegmentedCheckpoint> {
    let raw = fs::read_to_string(seg_path).ok()?;
    let parsed: SegmentedCheckpoint = serde_json::from_str(&raw).ok()?;
    if parsed.schema != HIRES_SEG_V2_SCHEMA || parsed.version != HIRES_SEG_V2_VERSION {
        warn!(
            "Discarding legacy/invalid .seg.json ({}): schema={:?}, version={}",
            seg_path.display(),
            parsed.schema,
            parsed.version
        );
        return None;
    }
    if parsed.fs_id != fs_id || parsed.total_bytes != total_bytes {
        warn!(
            "Discarding mismatched .seg.json ({}): fs_id={}/{} total_bytes={}/{}",
            seg_path.display(),
            parsed.fs_id,
            fs_id,
            parsed.total_bytes,
            total_bytes
        );
        return None;
    }
    if !expected_url_key.is_empty()
        && !parsed.url_key.is_empty()
        && parsed.url_key != expected_url_key
    {
        warn!(
            "Discarding .seg.json with mismatched url_key ({}): {:?} != {:?}",
            seg_path.display(),
            parsed.url_key,
            expected_url_key
        );
        return None;
    }
    if !validate_segments_bounds(&parsed.segments, total_bytes) {
        warn!(
            "Discarding .seg.json with invalid segment bounds ({})",
            seg_path.display()
        );
        return None;
    }
    Some(parsed)
}

fn discard_stale_partial_file(part_path: &Path, seg_path: &Path, meta_path: &Path, reason: &str) {
    if part_path.exists() || seg_path.exists() || meta_path.exists() {
        warn!(
            "Discarding stale partial download {} ({reason})",
            part_path.display()
        );
    }
    let _ = fs::remove_file(part_path);
    let _ = fs::remove_file(seg_path);
    let _ = fs::remove_file(meta_path);
}

fn validators_match(stored: Option<&str>, incoming: Option<&str>) -> bool {
    match (
        stored.map(str::trim).filter(|s| !s.is_empty()),
        incoming.map(str::trim).filter(|s| !s.is_empty()),
    ) {
        (Some(a), Some(b)) => a == b,
        _ => true,
    }
}

fn extract_response_etag(resp: &Response) -> Option<String> {
    resp.headers()
        .get(ETAG)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn extract_response_last_modified(resp: &Response) -> Option<String> {
    resp.headers()
        .get(LAST_MODIFIED)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn subtract_live_bytes(overall_live_bytes: &AtomicU64, delta: u64) {
    if delta == 0 {
        return;
    }
    loop {
        let cur = overall_live_bytes.load(Ordering::Relaxed);
        let next = cur.saturating_sub(delta);
        if overall_live_bytes
            .compare_exchange_weak(cur, next, Ordering::Relaxed, Ordering::Relaxed)
            .is_ok()
        {
            break;
        }
    }
}

/// Partition `total_size` into balanced HTTP Range segments tuned for 6–8 Android workers.
pub fn build_segments(total_size: u64) -> Vec<SegmentState> {
    if total_size == 0 {
        return Vec::new();
    }

    let chunk_size = compute_chunk_size(total_size);

    let mut segments = Vec::new();
    let mut start = 0u64;
    while start < total_size {
        let end = (start + chunk_size - 1).min(total_size - 1);
        segments.push(SegmentState {
            start,
            end,
            current: start,
        });
        start = end + 1;
    }
    segments
}

fn build_seg_checkpoint(
    spec: &DownloadFileSpec,
    url_key: &str,
    etag: Option<String>,
    last_modified: Option<String>,
    segments: Vec<SegmentState>,
) -> SegmentedCheckpoint {
    SegmentedCheckpoint {
        schema: HIRES_SEG_V2_SCHEMA.to_string(),
        version: HIRES_SEG_V2_VERSION,
        fs_id: spec.fs_id,
        url_key: url_key.to_string(),
        cloud_path: spec.cloud_path.clone().unwrap_or_default(),
        etag,
        last_modified,
        total_bytes: spec.size,
        chunk_size: compute_chunk_size(spec.size),
        segments,
        updated_at: Utc::now().to_rfc3339(),
    }
}

fn cleanup_temp_metadata(final_path: &Path) {
    let _ = fs::remove_file(meta_path_for(final_path));
    let _ = fs::remove_file(seg_path_for(final_path));
}

fn resolve_safe_relative_path(work_dir: &Path, spec: &DownloadFileSpec) -> PathBuf {
    let rel = if spec.relative_path.trim().is_empty() {
        spec.filename.as_str()
    } else {
        spec.relative_path.as_str()
    };

    let mut out = work_dir.to_path_buf();
    for seg in rel.split(['/', '\\']) {
        let s = seg.trim();
        if s.is_empty() || s == "." || s == ".." {
            continue;
        }
        out.push(sanitize_windows_filename(s));
    }

    if out == work_dir {
        out.push(sanitize_windows_filename(&spec.filename));
    }
    out
}

/// High-speed resumable Baidu `dlink`/P2SP download engine tuned for 4GB RAM Android DAP:
/// - Pre-flight 2.2x POSIX `statvfs` disk space guard
/// - Mandatory `User-Agent: pan.baidu.com` (or SVIP P2SP UA)
/// - 6–8 concurrent HTTP/1.1 Range connections + 64 KiB streaming buffers (never buffers whole files)
/// - Dynamic tail work-stealing + straggler eviction
/// - Automatic 403/410/401 CDN link & OAuth token refresh (including Pure-BDUSS `cloud_path` refresh)
/// - Full `HIRES_SEG_V2` `.seg.json` (written BEFORE `.part`) + strict `Content-Range` validation
pub async fn download_files_resumable<GetTok, GetTokFut, RefTok, RefTokFut, ProgCb>(
    client: &Client,
    work_dir: &Path,
    files: &[DownloadFileSpec],
    control: Arc<TaskControl>,
    get_token: GetTok,
    refresh_token: RefTok,
    on_progress: ProgCb,
) -> AppResult<DownloadOutcome>
where
    GetTok: Fn() -> GetTokFut,
    GetTokFut: Future<Output = AppResult<String>>,
    RefTok: Fn() -> RefTokFut,
    RefTokFut: Future<Output = AppResult<String>>,
    ProgCb: FnMut(DownloadProgress),
{
    download_files_resumable_with_refresh(
        client,
        work_dir,
        files,
        control,
        get_token,
        refresh_token,
        |_cloud_path| async { Ok(Vec::new()) },
        on_progress,
    )
    .await
}

/// Extended variant of [`download_files_resumable`] accepting a `refresh_url(cloud_path)` callback
/// invoked on HTTP `403`/`410` (or `401` when all edges fail) to re-resolve fresh signed CDN URLs
/// even in Pure-BDUSS mode where OAuth `dlink` is empty.
#[allow(clippy::too_many_arguments)]
pub async fn download_files_resumable_with_refresh<
    GetTok,
    GetTokFut,
    RefTok,
    RefTokFut,
    RefUrl,
    RefUrlFut,
    ProgCb,
>(
    client: &Client,
    work_dir: &Path,
    files: &[DownloadFileSpec],
    control: Arc<TaskControl>,
    get_token: GetTok,
    refresh_token: RefTok,
    refresh_url: RefUrl,
    mut on_progress: ProgCb,
) -> AppResult<DownloadOutcome>
where
    GetTok: Fn() -> GetTokFut,
    GetTokFut: Future<Output = AppResult<String>>,
    RefTok: Fn() -> RefTokFut,
    RefTokFut: Future<Output = AppResult<String>>,
    RefUrl: Fn(String) -> RefUrlFut,
    RefUrlFut: Future<Output = AppResult<Vec<DownloadCandidate>>>,
    ProgCb: FnMut(DownloadProgress),
{
    let work_dir_init = work_dir.to_path_buf();
    let files_init = files.to_vec();
    let total_bytes: u64 = files.iter().map(|f| f.size).sum();

    let (existing_bytes, mut completed_slots, pending_items) =
        tokio::task::spawn_blocking(move || -> AppResult<_> {
            fs::create_dir_all(&work_dir_init)?;

            let mut existing_bytes: u64 = 0;
            let mut completed_slots: Vec<Option<PathBuf>> = vec![None; files_init.len()];
            let mut pending_items: Vec<(usize, DownloadFileSpec, PathBuf, PathBuf, PathBuf, u64)> =
                Vec::new();

            for (idx, spec) in files_init.iter().enumerate() {
                let final_path = resolve_safe_relative_path(&work_dir_init, spec);
                if let Some(parent) = final_path.parent() {
                    fs::create_dir_all(parent)?;
                }
                let part_path = part_path_for(&final_path);
                let seg_path = seg_path_for(&final_path);
                let meta_path = meta_path_for(&final_path);

                if final_path.is_file()
                    && verify_downloaded_file(&final_path, spec.size, spec.md5.as_deref(), false)
                        .is_ok()
                {
                    let fsize = fs::metadata(&final_path)
                        .map(|m| m.len())
                        .unwrap_or(spec.size);
                    existing_bytes = existing_bytes.saturating_add(fsize);
                    completed_slots[idx] = Some(final_path);
                    continue;
                }

                let url_key = compute_url_key(spec);
                let initial_part_bytes = if part_path.is_file() {
                    if spec.size >= MIN_PARALLEL_FILE_SIZE {
                        if let Some(cp) =
                            load_seg_checkpoint_full(&seg_path, spec.fs_id, spec.size, &url_key)
                        {
                            cp.segments.iter().map(SegmentState::downloaded).sum()
                        } else {
                            // NEVER append linearly to an unverified sparse `.part` file!
                            discard_stale_partial_file(
                                &part_path,
                                &seg_path,
                                &meta_path,
                                "missing or mismatched HIRES_SEG_V2 .seg.json",
                            );
                            0
                        }
                    } else if seg_path.is_file() {
                        discard_stale_partial_file(
                            &part_path,
                            &seg_path,
                            &meta_path,
                            "unexpected .seg.json on small linear file",
                        );
                        0
                    } else if load_linear_checkpoint(&meta_path, spec.fs_id, spec.size).is_some() {
                        let len = fs::metadata(&part_path).map(|m| m.len()).unwrap_or(0);
                        if spec.size > 0 && len > spec.size {
                            discard_stale_partial_file(
                                &part_path,
                                &seg_path,
                                &meta_path,
                                "linear .part exceeds expected size",
                            );
                            0
                        } else {
                            len
                        }
                    } else {
                        discard_stale_partial_file(
                            &part_path,
                            &seg_path,
                            &meta_path,
                            "missing or mismatched linear .meta.json",
                        );
                        0
                    }
                } else {
                    0
                };
                existing_bytes = existing_bytes.saturating_add(initial_part_bytes);
                pending_items.push((
                    idx,
                    spec.clone(),
                    final_path,
                    part_path,
                    seg_path,
                    initial_part_bytes,
                ));
            }

            let needed_base = total_bytes.saturating_sub(existing_bytes / 2);
            check_disk_space_for_download(&work_dir_init, needed_base)?;

            Ok((existing_bytes, completed_slots, pending_items))
        })
        .await
        .map_err(|e| AppError::Internal(format!("下载预检线程异常: {e}")))??;

    if pending_items.is_empty() {
        let completed_paths: Vec<PathBuf> = completed_slots.into_iter().flatten().collect();
        on_progress(DownloadProgress {
            downloaded_bytes: existing_bytes.max(total_bytes),
            total_bytes: total_bytes.max(existing_bytes),
            speed_bytes_per_sec: 0,
            eta_seconds: Some(0),
            current_file: String::new(),
        });
        return Ok(DownloadOutcome::Completed(completed_paths));
    }

    let initial_label = if pending_items.len() > 1 {
        format!(
            "并行下载 {} 个文件 · {}",
            pending_items.len().min(MAX_CONCURRENT_FILES),
            pending_items[0].1.filename
        )
    } else {
        pending_items[0].1.filename.clone()
    };
    on_progress(DownloadProgress {
        downloaded_bytes: existing_bytes,
        total_bytes,
        speed_bytes_per_sec: 0,
        eta_seconds: None,
        current_file: initial_label,
    });

    // Keep global concurrent sockets strictly capped at <= 8 (PARALLEL_RANGE_WORKERS)
    let file_concurrency = pending_items.len().min(MAX_CONCURRENT_FILES).max(1);
    let workers_per_file = (PARALLEL_RANGE_WORKERS / file_concurrency).clamp(4, PARALLEL_RANGE_WORKERS);

    let overall_live_bytes = Arc::new(AtomicU64::new(existing_bytes));
    let first_byte_flag = Arc::new(AtomicBool::new(false));
    let first_byte_notify = Arc::new(Notify::new());
    let active_names: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let all_done = Arc::new(AtomicBool::new(false));
    let all_done_notify = Arc::new(Notify::new());
    let batch_abort = Arc::new(BatchAbort::default());

    let get_tok_ref = &get_token;
    let ref_tok_ref = &refresh_token;
    let ref_url_ref = &refresh_url;
    let overall_bytes_for_dl = Arc::clone(&overall_live_bytes);
    let first_flag_for_dl = Arc::clone(&first_byte_flag);
    let first_not_for_dl = Arc::clone(&first_byte_notify);
    let active_names_for_dl = Arc::clone(&active_names);
    let done_flag_for_dl = Arc::clone(&all_done);
    let done_not_for_dl = Arc::clone(&all_done_notify);
    let ctrl_for_dl = Arc::clone(&control);
    let abort_for_dl = Arc::clone(&batch_abort);

    let download_fut = async move {
        let results: Vec<(usize, AppResult<SingleFileOutcome>)> = stream::iter(pending_items)
            .map(|(idx, spec, final_path, part_path, seg_path, initial_part_bytes)| {
                let ctrl = Arc::clone(&ctrl_for_dl);
                let abort = Arc::clone(&abort_for_dl);
                let live_bytes = Arc::clone(&overall_bytes_for_dl);
                let fb_flag = Arc::clone(&first_flag_for_dl);
                let fb_not = Arc::clone(&first_not_for_dl);
                let names = Arc::clone(&active_names_for_dl);

                async move {
                    if ctrl.is_cancelled() {
                        return (idx, Ok(SingleFileOutcome::Cancelled));
                    }
                    if ctrl.is_paused() {
                        return (idx, Ok(SingleFileOutcome::Paused));
                    }
                    if abort.is_aborted() {
                        return (idx, Ok(SingleFileOutcome::AbortedBySibling));
                    }

                    if let Ok(mut guard) = names.lock() {
                        guard.push(spec.filename.clone());
                    }

                    let res = download_one_file(
                        client,
                        &spec,
                        &final_path,
                        &part_path,
                        &seg_path,
                        initial_part_bytes,
                        workers_per_file,
                        ctrl,
                        Arc::clone(&abort),
                        live_bytes,
                        fb_flag,
                        fb_not,
                        get_tok_ref,
                        ref_tok_ref,
                        ref_url_ref,
                    )
                    .await;

                    if let Ok(mut guard) = names.lock() {
                        if let Some(pos) = guard.iter().position(|n| n == &spec.filename) {
                            guard.remove(pos);
                        }
                    }

                    if res.is_err() {
                        abort.trigger();
                    }

                    (idx, res)
                }
            })
            .buffer_unordered(file_concurrency)
            .collect()
            .await;

        done_flag_for_dl.store(true, Ordering::SeqCst);
        done_not_for_dl.notify_waiters();
        results
    };

    let progress_fut = async {
        let mut last_sample_time = Instant::now();
        let mut last_sample_bytes = existing_bytes;
        let mut smoothed_speed_bps = 0.0_f64;
        let mut emitted_first_byte = false;

        while !all_done.load(Ordering::SeqCst) {
            if !emitted_first_byte {
                tokio::select! {
                    _ = first_byte_notify.notified() => { emitted_first_byte = true; }
                    _ = all_done_notify.notified() => {}
                    _ = tokio::time::sleep(PROGRESS_EMIT_INTERVAL) => {}
                }
            } else {
                tokio::select! {
                    _ = all_done_notify.notified() => {}
                    _ = tokio::time::sleep(PROGRESS_EMIT_INTERVAL) => {}
                }
            }

            let overall_downloaded = overall_live_bytes.load(Ordering::Relaxed).min(total_bytes);
            let now = Instant::now();
            let dt = now.duration_since(last_sample_time).as_secs_f64();

            if dt >= 0.12 {
                let delta = overall_downloaded.saturating_sub(last_sample_bytes);
                let inst_speed = delta as f64 / dt;
                if smoothed_speed_bps <= 1.0 {
                    smoothed_speed_bps = inst_speed;
                } else {
                    smoothed_speed_bps = 0.4 * inst_speed + 0.6 * smoothed_speed_bps;
                }
                last_sample_time = now;
                last_sample_bytes = overall_downloaded;
            }

            let speed = smoothed_speed_bps.round() as u64;
            let eta_seconds = if speed > 0 && total_bytes > overall_downloaded {
                Some((total_bytes - overall_downloaded) / speed)
            } else {
                None
            };

            let current_file = active_names
                .lock()
                .ok()
                .map(|names| {
                    if names.len() > 1 {
                        format!("并行 {} 个文件 · {}", names.len(), names[0])
                    } else {
                        names.first().cloned().unwrap_or_default()
                    }
                })
                .unwrap_or_default();

            on_progress(DownloadProgress {
                downloaded_bytes: overall_downloaded,
                total_bytes,
                speed_bytes_per_sec: speed,
                eta_seconds,
                current_file,
            });
        }
    };

    let (results, ()) = tokio::join!(download_fut, progress_fut);

    let mut first_err: Option<AppError> = None;
    let mut saw_cancelled = control.is_cancelled();
    let mut saw_paused = control.is_paused();

    for (idx, res) in results {
        match res {
            Ok(SingleFileOutcome::Completed(path)) => {
                completed_slots[idx] = Some(path);
            }
            Ok(SingleFileOutcome::Cancelled) => {
                saw_cancelled = true;
            }
            Ok(SingleFileOutcome::Paused) => {
                saw_paused = true;
            }
            Ok(SingleFileOutcome::AbortedBySibling) => {}
            Err(e) => {
                if first_err.is_none() {
                    first_err = Some(e);
                }
            }
        }
    }

    if saw_cancelled {
        return Ok(DownloadOutcome::Cancelled);
    }
    if saw_paused {
        return Ok(DownloadOutcome::Paused);
    }
    if let Some(err) = first_err {
        return Err(err);
    }

    let completed_paths: Vec<PathBuf> = completed_slots.into_iter().flatten().collect();
    let final_bytes = overall_live_bytes.load(Ordering::Relaxed).max(total_bytes);
    on_progress(DownloadProgress {
        downloaded_bytes: final_bytes,
        total_bytes: total_bytes.max(final_bytes),
        speed_bytes_per_sec: 0,
        eta_seconds: Some(0),
        current_file: String::new(),
    });

    Ok(DownloadOutcome::Completed(completed_paths))
}

enum SingleFileOutcome {
    Completed(PathBuf),
    Paused,
    Cancelled,
    AbortedBySibling,
}

enum ParallelFileResult {
    Completed,
    Paused,
    Cancelled,
    AbortedBySibling,
    FallbackLinear(Response, String),
    RestartClean,
}

enum LinearFileResult {
    Completed,
    Paused,
    Cancelled,
    AbortedBySibling,
}

#[allow(clippy::too_many_arguments)]
async fn download_one_file<GetTok, GetTokFut, RefTok, RefTokFut, RefUrl, RefUrlFut>(
    client: &Client,
    spec: &DownloadFileSpec,
    final_path: &Path,
    part_path: &Path,
    seg_path: &Path,
    initial_counted_bytes: u64,
    max_workers: usize,
    control: Arc<TaskControl>,
    abort: Arc<BatchAbort>,
    overall_live_bytes: Arc<AtomicU64>,
    first_byte_flag: Arc<AtomicBool>,
    first_byte_notify: Arc<Notify>,
    get_token: &GetTok,
    refresh_token: &RefTok,
    refresh_url: &RefUrl,
) -> AppResult<SingleFileOutcome>
where
    GetTok: Fn() -> GetTokFut,
    GetTokFut: Future<Output = AppResult<String>>,
    RefTok: Fn() -> RefTokFut,
    RefTokFut: Future<Output = AppResult<String>>,
    RefUrl: Fn(String) -> RefUrlFut,
    RefUrlFut: Future<Output = AppResult<Vec<DownloadCandidate>>>,
{
    let mut counted_bytes = initial_counted_bytes;

    // For files >= MIN_PARALLEL_FILE_SIZE, ALWAYS route through the segmented engine first.
    // NEVER fall back to linear append on an existing sparse `.part` file when `.seg.json` is
    // missing or invalid — that would silently inject zero-holes into 4 GB ISOs!
    if spec.size >= MIN_PARALLEL_FILE_SIZE {
        for restart_attempt in 0..=1u32 {
            match download_single_file_parallel(
                client,
                spec,
                final_path,
                part_path,
                seg_path,
                max_workers,
                Arc::clone(&control),
                Arc::clone(&abort),
                Arc::clone(&overall_live_bytes),
                Arc::clone(&first_byte_flag),
                Arc::clone(&first_byte_notify),
                get_token,
                refresh_token,
                refresh_url,
            )
            .await?
            {
                ParallelFileResult::Completed => {
                    return Ok(SingleFileOutcome::Completed(final_path.to_path_buf()));
                }
                ParallelFileResult::Paused => return Ok(SingleFileOutcome::Paused),
                ParallelFileResult::Cancelled => return Ok(SingleFileOutcome::Cancelled),
                ParallelFileResult::AbortedBySibling => {
                    return Ok(SingleFileOutcome::AbortedBySibling);
                }
                ParallelFileResult::RestartClean if restart_attempt == 0 => {
                    warn!(
                        "Validator mismatch detected for {}; discarding stale .part and restarting clean",
                        spec.filename
                    );
                    subtract_live_bytes(&overall_live_bytes, counted_bytes);
                    counted_bytes = 0;
                    continue;
                }
                ParallelFileResult::RestartClean => {
                    return Err(AppError::Network(format!(
                        "远端文件 {} 持续变动导致校验不一致，请稍后重试",
                        spec.filename
                    )));
                }
                ParallelFileResult::FallbackLinear(initial_resp, tok) => {
                    // Server returned 200 OK instead of 206 at offset 0; `.part` and `.seg.json`
                    // have already been deleted so linear mode writes cleanly from byte 0.
                    subtract_live_bytes(&overall_live_bytes, counted_bytes);
                    match download_single_file_linear(
                        client,
                        spec,
                        final_path,
                        part_path,
                        0,
                        control,
                        abort,
                        overall_live_bytes,
                        first_byte_flag,
                        first_byte_notify,
                        get_token,
                        refresh_token,
                        refresh_url,
                        Some((initial_resp, tok)),
                    )
                    .await?
                    {
                        LinearFileResult::Completed => {
                            return Ok(SingleFileOutcome::Completed(final_path.to_path_buf()));
                        }
                        LinearFileResult::Paused => return Ok(SingleFileOutcome::Paused),
                        LinearFileResult::Cancelled => return Ok(SingleFileOutcome::Cancelled),
                        LinearFileResult::AbortedBySibling => {
                            return Ok(SingleFileOutcome::AbortedBySibling);
                        }
                    }
                }
            }
        }
    }

    match download_single_file_linear(
        client,
        spec,
        final_path,
        part_path,
        counted_bytes,
        control,
        abort,
        overall_live_bytes,
        first_byte_flag,
        first_byte_notify,
        get_token,
        refresh_token,
        refresh_url,
        None,
    )
    .await?
    {
        LinearFileResult::Completed => Ok(SingleFileOutcome::Completed(final_path.to_path_buf())),
        LinearFileResult::Paused => Ok(SingleFileOutcome::Paused),
        LinearFileResult::Cancelled => Ok(SingleFileOutcome::Cancelled),
        LinearFileResult::AbortedBySibling => Ok(SingleFileOutcome::AbortedBySibling),
    }
}

struct SegmentAtomics {
    /// Next byte offset to read from HTTP (`claim_or_steal` reads this so active buffers are never stolen).
    current: AtomicU64,
    /// Next byte offset already queued to the dedicated blocking disk writer (`.seg.json` snapshots this
    /// so unflushed in-RAM bytes are never persisted as completed before hitting the writer FIFO).
    flushed: AtomicU64,
    end: AtomicU64,
    finished: AtomicBool,
}

impl SegmentAtomics {
    fn new(current: u64, end: u64, finished: bool) -> Self {
        Self {
            current: AtomicU64::new(current),
            flushed: AtomicU64::new(current),
            end: AtomicU64::new(end),
            finished: AtomicBool::new(finished),
        }
    }
}

enum ParallelWriteCmd {
    Chunk {
        offset: u64,
        data: Vec<u8>,
    },
    Checkpoint {
        seg_path: PathBuf,
        snapshot: SegmentedCheckpoint,
    },
}

fn take_coalesce_buf(pool: &Mutex<Vec<Vec<u8>>>) -> Vec<u8> {
    if let Ok(mut guard) = pool.lock() {
        if let Some(mut buf) = guard.pop() {
            buf.clear();
            return buf;
        }
    }
    Vec::with_capacity(PARALLEL_WRITE_COALESCE_BYTES)
}

async fn flush_coalesced_segment_buf(
    write_buf: &mut Vec<u8>,
    buf_start_offset: &mut u64,
    flushed_offset: &mut u64,
    seg_atomics: &SegmentAtomics,
    write_sem: &Arc<Semaphore>,
    write_tx: &std::sync::mpsc::Sender<(ParallelWriteCmd, OwnedSemaphorePermit)>,
    buf_pool: &Mutex<Vec<Vec<u8>>>,
    writer_err: &Mutex<Option<String>>,
) -> AppResult<()> {
    if write_buf.is_empty() {
        return Ok(());
    }
    let chunk_len = write_buf.len() as u64;
    let offset = *buf_start_offset;
    let replacement = take_coalesce_buf(buf_pool);
    let data = std::mem::replace(write_buf, replacement);

    let permit = write_sem.clone().acquire_owned().await.map_err(|_| {
        let detail = writer_err
            .lock()
            .ok()
            .and_then(|g| g.clone())
            .unwrap_or_else(|| "磁盘写入队列已关闭".to_string());
        AppError::Io(detail)
    })?;

    write_tx
        .send((ParallelWriteCmd::Chunk { offset, data }, permit))
        .map_err(|_| {
            let detail = writer_err
                .lock()
                .ok()
                .and_then(|g| g.clone())
                .unwrap_or_else(|| "磁盘写入线程异常中止".to_string());
            AppError::Io(detail)
        })?;

    *buf_start_offset += chunk_len;
    *flushed_offset += chunk_len;
    seg_atomics.flushed.store(*flushed_offset, Ordering::Release);
    Ok(())
}

struct WorkQueue {
    segments: Vec<SegmentState>,
    claimed: Vec<bool>,
    atomics: Vec<Arc<SegmentAtomics>>,
    probe_idx: usize,
    probe_resp: Option<Response>,
}

impl WorkQueue {
    /// Snapshot persisted/flushed segment progress safe for `.seg.json` crash-recovery checkpoints.
    fn snapshot_segments(&self) -> Vec<SegmentState> {
        self.segments
            .iter()
            .enumerate()
            .map(|(i, s)| SegmentState {
                start: s.start,
                end: self.atomics[i].end.load(Ordering::Acquire),
                current: self.atomics[i].flushed.load(Ordering::Acquire),
            })
            .collect()
    }

    /// Claim the next unclaimed segment, or dynamically split (steal) the back half of
    /// the largest active in-flight segment with `>= TAIL_STEAL_MIN_REMAINING` left.
    fn claim_or_steal(&mut self) -> Option<(usize, SegmentState, Arc<SegmentAtomics>, Option<Response>)> {
        let next_idx = if !self.claimed[self.probe_idx] && !self.segments[self.probe_idx].is_done() {
            Some(self.probe_idx)
        } else {
            (0..self.segments.len()).find(|&i| !self.claimed[i] && !self.segments[i].is_done())
        };

        if let Some(idx) = next_idx {
            self.claimed[idx] = true;
            let pre_resp = if idx == self.probe_idx {
                self.probe_resp.take()
            } else {
                None
            };
            let atom = Arc::clone(&self.atomics[idx]);
            let seg = SegmentState {
                start: self.segments[idx].start,
                end: atom.end.load(Ordering::Acquire),
                current: atom.current.load(Ordering::Acquire),
            };
            return Some((idx, seg, atom, pre_resp));
        }

        let mut best: Option<(usize, u64, u64, u64)> = None;
        for i in 0..self.segments.len() {
            if !self.claimed[i] || self.atomics[i].finished.load(Ordering::Acquire) {
                continue;
            }
            let cur = self.atomics[i].current.load(Ordering::Acquire);
            let end = self.atomics[i].end.load(Ordering::Acquire);
            let remaining = end.saturating_add(1).saturating_sub(cur);
            if remaining >= TAIL_STEAL_MIN_REMAINING
                && best.map(|(_, r, _, _)| remaining > r).unwrap_or(true)
            {
                best = Some((i, remaining, cur, end));
            }
        }

        let (victim_idx, remaining, _cur, old_end) = best?;
        let steal_len = remaining / 2;
        let new_victim_end = old_end - steal_len;
        let stolen_start = new_victim_end + 1;

        self.atomics[victim_idx]
            .end
            .store(new_victim_end, Ordering::Release);
        self.segments[victim_idx].end = new_victim_end;

        let new_seg = SegmentState {
            start: stolen_start,
            end: old_end,
            current: stolen_start,
        };
        let new_atom = Arc::new(SegmentAtomics::new(new_seg.current, new_seg.end, false));
        let new_idx = self.segments.len();
        self.segments.push(new_seg.clone());
        self.claimed.push(true);
        self.atomics.push(Arc::clone(&new_atom));

        debug!(
            "Tail work-steal: split seg #{} at byte {} -> new seg #{} [{}-{}] ({} bytes)",
            victim_idx, new_victim_end, new_idx, stolen_start, old_end, steal_len
        );

        Some((new_idx, new_seg, new_atom, None))
    }
}

/// Helper to re-resolve a fresh signed CDN URL via `spec.dlink` on 403/401/410 expiry.
#[allow(clippy::too_many_arguments)]
async fn refresh_dlink_segment_response<GetTok, GetTokFut, RefTok, RefTokFut>(
    client: &Client,
    spec: &DownloadFileSpec,
    seg_current: u64,
    fresh_end: u64,
    force_refresh_token: bool,
    tok_w: &tokio::sync::RwLock<Option<String>>,
    ctrl_w: &TaskControl,
    batch_abort_w: &BatchAbort,
    local_abort_w: &BatchAbort,
    get_token: &GetTok,
    refresh_token: &RefTok,
) -> AppResult<Option<(Response, ParsedContentRange)>>
where
    GetTok: Fn() -> GetTokFut,
    GetTokFut: Future<Output = AppResult<String>>,
    RefTok: Fn() -> RefTokFut,
    RefTokFut: Future<Output = AppResult<String>>,
{
    if spec.dlink.is_empty() || seg_current > fresh_end {
        return Ok(None);
    }

    let mut cur_tok = if force_refresh_token {
        let new_tok = refresh_token().await?;
        *tok_w.write().await = Some(new_tok.clone());
        new_tok
    } else {
        let existing = tok_w.read().await.clone();
        match existing {
            Some(t) => t,
            None => {
                let t = get_token().await?;
                *tok_w.write().await = Some(t.clone());
                t
            }
        }
    };

    let mut retried_with_fresh_tok = force_refresh_token;

    loop {
        let fresh_dlink = build_dlink_url(&spec.dlink, &cur_tok);
        let fresh_range = format!("bytes={seg_current}-{fresh_end}");
        let re_req = client
            .get(&fresh_dlink)
            .header(USER_AGENT, HeaderValue::from_static(BAIDU_DLINK_USER_AGENT))
            .header(RANGE, fresh_range);

        let re_res = tokio::select! {
            rr = re_req.send() => rr,
            _ = ctrl_w.notified() => return Ok(None),
            _ = batch_abort_w.notified() => return Ok(None),
            _ = local_abort_w.notified() => return Ok(None),
        };

        let Ok(rr) = re_res else {
            return Ok(None);
        };

        let st = rr.status();
        if st == StatusCode::PARTIAL_CONTENT {
            let cr_hdr = rr.headers().get(CONTENT_RANGE).and_then(|v| v.to_str().ok());
            match parse_and_validate_content_range(cr_hdr, seg_current, Some(fresh_end), spec.size)
            {
                Ok(parsed) => return Ok(Some((rr, parsed))),
                Err(reason) => {
                    warn!(
                        "Refreshed dlink returned invalid 206 Content-Range for {}: {reason}",
                        spec.filename
                    );
                    return Ok(None);
                }
            }
        }

        // On 401/403 from dlink, refresh OAuth token once and retry
        if (st == StatusCode::UNAUTHORIZED || st == StatusCode::FORBIDDEN) && !retried_with_fresh_tok
        {
            drop(rr);
            info!(
                "dlink refresh hit HTTP {} for {}, refreshing OAuth access_token",
                st, spec.filename
            );
            cur_tok = refresh_token().await?;
            *tok_w.write().await = Some(cur_tok.clone());
            retried_with_fresh_tok = true;
            continue;
        }

        return Ok(None);
    }
}

/// Refresh expired `403`/`410`/`401` CDN download URLs via `cloud_path` callback FIRST (works
/// even in Pure-BDUSS mode where OAuth `dlink` is empty), then fall back to `dlink` if available.
#[allow(clippy::too_many_arguments)]
async fn refresh_segment_via_cloud_or_dlink<
    GetTok,
    GetTokFut,
    RefTok,
    RefTokFut,
    RefUrl,
    RefUrlFut,
>(
    client: &Client,
    spec: &DownloadFileSpec,
    seg_current: u64,
    fresh_end: u64,
    force_refresh_token: bool,
    tok_w: &tokio::sync::RwLock<Option<String>>,
    ctrl_w: &TaskControl,
    batch_abort_w: &BatchAbort,
    local_abort_w: &BatchAbort,
    get_token: &GetTok,
    refresh_token: &RefTok,
    refresh_url: &RefUrl,
) -> AppResult<Option<(Response, ParsedContentRange, Vec<DownloadCandidate>)>>
where
    GetTok: Fn() -> GetTokFut,
    GetTokFut: Future<Output = AppResult<String>>,
    RefTok: Fn() -> RefTokFut,
    RefTokFut: Future<Output = AppResult<String>>,
    RefUrl: Fn(String) -> RefUrlFut,
    RefUrlFut: Future<Output = AppResult<Vec<DownloadCandidate>>>,
{
    if seg_current > fresh_end {
        return Ok(None);
    }

    // Step 1: Try cloud_path refresh callback (supports Pure-BDUSS mode without OAuth dlink!)
    if let Some(cloud_path) = spec
        .cloud_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        match refresh_url(cloud_path.to_string()).await {
            Ok(fresh_candidates) if !fresh_candidates.is_empty() => {
                let range_hdr = format!("bytes={seg_current}-{fresh_end}");
                for cand in &fresh_candidates {
                    let ua = if cand.user_agent.trim().is_empty() {
                        BAIDU_DLINK_USER_AGENT
                    } else {
                        cand.user_agent.as_str()
                    };
                    let mut req = client.get(&cand.url).header(RANGE, &range_hdr);
                    if let Ok(ua_val) = HeaderValue::from_str(ua) {
                        req = req.header(USER_AGENT, ua_val);
                    }
                    let res = tokio::select! {
                        rr = req.send() => rr,
                        _ = ctrl_w.notified() => return Ok(None),
                        _ = batch_abort_w.notified() => return Ok(None),
                        _ = local_abort_w.notified() => return Ok(None),
                    };
                    let Ok(rr) = res else {
                        continue;
                    };
                    if rr.status() == StatusCode::PARTIAL_CONTENT {
                        let cr_hdr = rr.headers().get(CONTENT_RANGE).and_then(|v| v.to_str().ok());
                        match parse_and_validate_content_range(
                            cr_hdr,
                            seg_current,
                            Some(fresh_end),
                            spec.size,
                        ) {
                            Ok(parsed) => {
                                info!(
                                    "Refreshed expired URL via cloud_path for {} (Pure-BDUSS compatible)",
                                    spec.filename
                                );
                                return Ok(Some((rr, parsed, fresh_candidates)));
                            }
                            Err(reason) => {
                                warn!(
                                    "cloud_path refreshed URL returned invalid 206 Content-Range for {}: {reason}",
                                    spec.filename
                                );
                            }
                        }
                    }
                }
            }
            Ok(_) => {}
            Err(e) => {
                warn!(
                    "cloud_path URL refresh callback failed for {} ({cloud_path}): {e}",
                    spec.filename
                );
            }
        }
    }

    // Step 2: Fall back to OAuth dlink refresh when available
    if let Some((rr, parsed)) = refresh_dlink_segment_response(
        client,
        spec,
        seg_current,
        fresh_end,
        force_refresh_token,
        tok_w,
        ctrl_w,
        batch_abort_w,
        local_abort_w,
        get_token,
        refresh_token,
    )
    .await?
    {
        let cands = vec![DownloadCandidate {
            url: rr.url().to_string(),
            user_agent: BAIDU_DLINK_USER_AGENT.to_string(),
        }];
        return Ok(Some((rr, parsed, cands)));
    }

    Ok(None)
}

#[derive(Default)]
struct ResumeValidators {
    etag: Option<String>,
    last_modified: Option<String>,
}

#[allow(clippy::too_many_arguments)]
async fn download_single_file_parallel<
    GetTok,
    GetTokFut,
    RefTok,
    RefTokFut,
    RefUrl,
    RefUrlFut,
>(
    client: &Client,
    spec: &DownloadFileSpec,
    final_path: &Path,
    part_path: &Path,
    seg_path: &Path,
    max_workers: usize,
    control: Arc<TaskControl>,
    abort: Arc<BatchAbort>,
    overall_live_bytes: Arc<AtomicU64>,
    first_byte_flag: Arc<AtomicBool>,
    first_byte_notify: Arc<Notify>,
    get_token: &GetTok,
    refresh_token: &RefTok,
    refresh_url: &RefUrl,
) -> AppResult<ParallelFileResult>
where
    GetTok: Fn() -> GetTokFut,
    GetTokFut: Future<Output = AppResult<String>>,
    RefTok: Fn() -> RefTokFut,
    RefTokFut: Future<Output = AppResult<String>>,
    RefUrl: Fn(String) -> RefUrlFut,
    RefUrlFut: Future<Output = AppResult<Vec<DownloadCandidate>>>,
{
    let part_init = part_path.to_path_buf();
    let seg_init = seg_path.to_path_buf();
    let meta_init = meta_path_for(final_path);
    let final_init = final_path.to_path_buf();
    let url_key = compute_url_key(spec);
    let url_key_init = url_key.clone();
    let spec_fs_id = spec.fs_id;
    let spec_size = spec.size;
    let spec_md5 = spec.md5.clone();

    let (initial_segments, stored_etag, stored_last_mod, resumed_from_disk, already_completed) =
        tokio::task::spawn_blocking(
            move || -> AppResult<(Vec<SegmentState>, Option<String>, Option<String>, bool, bool)> {
                let mut resumed = false;
                let mut etag = None;
                let mut last_mod = None;

                let segs = if part_init.is_file() {
                    if let Some(cp) =
                        load_seg_checkpoint_full(&seg_init, spec_fs_id, spec_size, &url_key_init)
                    {
                        resumed = true;
                        etag = cp.etag;
                        last_mod = cp.last_modified;
                        cp.segments
                    } else {
                        discard_stale_partial_file(
                            &part_init,
                            &seg_init,
                            &meta_init,
                            "missing/invalid HIRES_SEG_V2 .seg.json before parallel resume",
                        );
                        build_segments(spec_size)
                    }
                } else {
                    build_segments(spec_size)
                };

                if part_init.is_file() && !segs.is_empty() && segs.iter().all(SegmentState::is_done)
                {
                    if final_init.exists() {
                        let _ = fs::remove_file(&final_init);
                    }
                    fs::rename(&part_init, &final_init)?;
                    cleanup_temp_metadata(&final_init);
                    verify_downloaded_file(&final_init, spec_size, spec_md5.as_deref(), false)?;
                    return Ok((segs, etag, last_mod, resumed, true));
                }
                Ok((segs, etag, last_mod, resumed, false))
            },
        )
        .await
        .map_err(|e| AppError::Internal(format!("读取分块断点线程异常: {e}")))??;

    if already_completed {
        return Ok(ParallelFileResult::Completed);
    }

    let first_pending_idx = initial_segments
        .iter()
        .position(|s| !s.is_done())
        .unwrap_or(0);
    let probe_seg = &initial_segments[first_pending_idx];

    let mut initial_token: Option<String> = None;
    let mut probe_response: Option<Response> = None;
    let mut init_etag = stored_etag.clone();
    let mut init_last_mod = stored_last_mod.clone();

    let initial_endpoints = if !spec.candidate_urls.is_empty() {
        build_edge_endpoints(&spec.candidate_urls, client).await
    } else {
        Vec::new()
    };

    let edge_endpoints = if !initial_endpoints.is_empty() {
        initial_endpoints
    } else {
        let mut token = get_token().await?;
        let mut refreshed_auth = false;
        let mut probe_attempt = 0u32;

        let (probed_resp, probed_range) = loop {
            if control.is_cancelled() {
                return Ok(ParallelFileResult::Cancelled);
            }
            if control.is_paused() {
                return Ok(ParallelFileResult::Paused);
            }
            if abort.is_aborted() {
                return Ok(ParallelFileResult::AbortedBySibling);
            }

            let url = build_dlink_url(&spec.dlink, &token);
            let range_hdr = format!("bytes={}-{}", probe_seg.current, probe_seg.end);
            let req = client
                .get(&url)
                .header(USER_AGENT, HeaderValue::from_static(BAIDU_DLINK_USER_AGENT))
                .header(RANGE, range_hdr);

            let res = tokio::select! {
                r = req.send() => r,
                _ = control.notified() => {
                    if control.is_cancelled() { return Ok(ParallelFileResult::Cancelled); }
                    if control.is_paused() { return Ok(ParallelFileResult::Paused); }
                    continue;
                }
                _ = abort.notified() => {
                    return Ok(ParallelFileResult::AbortedBySibling);
                }
            };

            let resp = match res {
                Ok(r) => r,
                Err(e) => {
                    probe_attempt += 1;
                    if probe_attempt > MAX_DOWNLOAD_RETRIES {
                        return Err(AppError::Network(format!(
                            "连接下载节点失败 ({}): {e}",
                            spec.filename
                        )));
                    }
                    let backoff = Duration::from_millis(400 * (1u64 << (probe_attempt - 1).min(4)));
                    tokio::time::sleep(backoff).await;
                    continue;
                }
            };

            let status = resp.status();
            if (status == StatusCode::UNAUTHORIZED
                || status == StatusCode::FORBIDDEN
                || status == StatusCode::GONE)
                && !refreshed_auth
            {
                info!(
                    "Parallel probe received HTTP {} for {}, refreshing download credentials",
                    status, spec.filename
                );
                token = refresh_token().await?;
                refreshed_auth = true;
                continue;
            }
            if status == StatusCode::UNAUTHORIZED {
                return Err(AppError::BaiduAuthRequired(
                    "百度网盘访问令牌已失效且自动刷新失败，请重新授权".to_string(),
                ));
            }
            if status == StatusCode::OK && probe_seg.current == 0 && !resumed_from_disk {
                debug!(
                    "Server returned 200 OK instead of 206 for {}, falling back to buffered stream",
                    spec.filename
                );
                let part_rm = part_path.to_path_buf();
                let seg_rm = seg_path.to_path_buf();
                let meta_rm = meta_path_for(final_path);
                let _ = tokio::task::spawn_blocking(move || {
                    discard_stale_partial_file(
                        &part_rm,
                        &seg_rm,
                        &meta_rm,
                        "server returned 200 OK instead of 206 at offset 0",
                    );
                })
                .await;
                return Ok(ParallelFileResult::FallbackLinear(resp, token));
            }
            if status == StatusCode::TOO_MANY_REQUESTS || status.is_server_error() {
                probe_attempt += 1;
                if probe_attempt > MAX_DOWNLOAD_RETRIES {
                    return Err(AppError::Network(format!(
                        "下载服务器繁忙 (HTTP {}): {}",
                        status, spec.filename
                    )));
                }
                let backoff = Duration::from_millis(500 * (1u64 << (probe_attempt - 1).min(4)));
                tokio::time::sleep(backoff).await;
                continue;
            }
            if status != StatusCode::PARTIAL_CONTENT {
                let body_snippet = read_response_text_bounded(resp, MAX_HTTP_ERROR_SNIPPET_BYTES)
                    .await
                    .unwrap_or_default();
                let snippet: String = body_snippet.chars().take(200).collect();
                return Err(AppError::Network(format!(
                    "下载 {} 响应异常 (HTTP {}): {}",
                    spec.filename, status, snippet
                )));
            }

            let cr_hdr = resp.headers().get(CONTENT_RANGE).and_then(|v| v.to_str().ok());
            let parsed_cr = parse_and_validate_content_range(
                cr_hdr,
                probe_seg.current,
                Some(probe_seg.end),
                spec.size,
            )
            .map_err(|reason| {
                AppError::Network(format!(
                    "分块探测 {} Content-Range 校验失败: {reason}",
                    spec.filename
                ))
            })?;
            break (resp, parsed_cr);
        };

        let resp_etag = extract_response_etag(&probed_resp);
        let resp_last_mod = extract_response_last_modified(&probed_resp);
        if resumed_from_disk
            && (!validators_match(stored_etag.as_deref(), resp_etag.as_deref())
                || !validators_match(stored_last_mod.as_deref(), resp_last_mod.as_deref()))
        {
            let part_rm = part_path.to_path_buf();
            let seg_rm = seg_path.to_path_buf();
            let meta_rm = meta_path_for(final_path);
            let _ = tokio::task::spawn_blocking(move || {
                discard_stale_partial_file(
                    &part_rm,
                    &seg_rm,
                    &meta_rm,
                    "etag or last-modified mismatch on parallel resume probe",
                );
            })
            .await;
            return Ok(ParallelFileResult::RestartClean);
        }
        if init_etag.is_none() {
            init_etag = resp_etag;
        }
        if init_last_mod.is_none() {
            init_last_mod = resp_last_mod;
        }
        let _ = probed_range;

        let resolved_url = probed_resp.url().to_string();
        initial_token = Some(token);
        probe_response = Some(probed_resp);

        build_edge_endpoints(
            &[DownloadCandidate {
                url: resolved_url,
                user_agent: BAIDU_DLINK_USER_AGENT.to_string(),
            }],
            client,
        )
        .await
    };

    let endpoint_pool = Arc::new(EdgeEndpointPool::new(edge_endpoints));
    let url_refresh_lock = Arc::new(tokio::sync::Mutex::new(()));
    let resume_validators = Arc::new(Mutex::new(ResumeValidators {
        etag: init_etag.clone(),
        last_modified: init_last_mod.clone(),
    }));
    let validator_restart_flag = Arc::new(AtomicBool::new(false));

    // HARD DATA-INTEGRITY INVARIANT:
    // Write `HIRES_SEG_V2` `.seg.json` atomically to disk BEFORE creating or opening the sparse
    // `.part` file! This guarantees crash/kill at any millisecond can NEVER leave an orphan
    // sparse `.part` file without its segment map.
    let seg_path_pre = seg_path.to_path_buf();
    let initial_cp = build_seg_checkpoint(
        spec,
        &url_key,
        init_etag,
        init_last_mod,
        initial_segments.clone(),
    );
    let part_path_open = part_path.to_path_buf();
    let expected_file_size = spec.size;
    let shared_file = tokio::task::spawn_blocking(move || -> AppResult<Arc<File>> {
        write_seg_checkpoint_atomic(&seg_path_pre, &initial_cp)?;
        if !seg_path_pre.is_file() {
            return Err(AppError::Io(format!(
                "写入分块元数据失败，中止创建临时文件: {}",
                seg_path_pre.display()
            )));
        }
        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .open(&part_path_open)?;
        if expected_file_size > 0 {
            if let Ok(meta) = file.metadata() {
                if meta.len() > expected_file_size {
                    file.set_len(expected_file_size)?;
                }
            }
        }
        Ok(Arc::new(file))
    })
    .await
    .map_err(|e| AppError::Internal(format!("打开临时文件线程异常: {e}")))??;

    let pending_count = initial_segments.iter().filter(|s| !s.is_done()).count();
    let max_stealable_total: u64 = initial_segments
        .iter()
        .filter(|s| !s.is_done())
        .map(|s| s.end.saturating_add(1).saturating_sub(s.current))
        .sum();
    let effective_demand = pending_count
        .max((max_stealable_total / (TAIL_STEAL_MIN_REMAINING / 2)).max(1) as usize);
    let worker_count = max_workers.min(effective_demand).clamp(1, PARALLEL_RANGE_WORKERS);

    info!(
        "Starting {}-worker HTTP/1.1 download for {} ({} bytes, {} segments, {} edge endpoints, 256KiB non-blocking coalesced writer)",
        worker_count,
        spec.filename,
        spec.size,
        initial_segments.len(),
        endpoint_pool.endpoint_count()
    );

    let claimed: Vec<bool> = initial_segments.iter().map(SegmentState::is_done).collect();
    let atomics: Vec<Arc<SegmentAtomics>> = initial_segments
        .iter()
        .map(|s| Arc::new(SegmentAtomics::new(s.current, s.end, s.is_done())))
        .collect();

    let queue = Arc::new(Mutex::new(WorkQueue {
        segments: initial_segments,
        claimed,
        atomics,
        probe_idx: first_pending_idx,
        probe_resp: probe_response,
    }));

    let token_shared = Arc::new(tokio::sync::RwLock::new(initial_token));
    let worker_err: Arc<Mutex<Option<AppError>>> = Arc::new(Mutex::new(None));
    let writer_io_err: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let local_abort = Arc::new(BatchAbort::default());
    let file_started = Instant::now();
    let last_seg_flush_ms = Arc::new(AtomicU64::new(0));

    let write_sem = Arc::new(Semaphore::new(PARALLEL_WRITER_QUEUE_CAP));
    let (write_tx, write_rx) =
        std::sync::mpsc::channel::<(ParallelWriteCmd, OwnedSemaphorePermit)>();
    let buf_pool: Arc<Mutex<Vec<Vec<u8>>>> = Arc::new(Mutex::new(Vec::with_capacity(
        PARALLEL_WRITER_QUEUE_CAP + PARALLEL_RANGE_WORKERS,
    )));

    let writer_file = Arc::clone(&shared_file);
    let writer_pool = Arc::clone(&buf_pool);
    let writer_abort = Arc::clone(&local_abort);
    let writer_sem_close = Arc::clone(&write_sem);
    let writer_err_msg_slot = Arc::clone(&writer_io_err);
    let writer_app_err_slot = Arc::clone(&worker_err);

    let writer_handle = tokio::task::spawn_blocking(move || -> AppResult<()> {
        let mut batch_chunks: Vec<(u64, Vec<u8>, OwnedSemaphorePermit)> = Vec::with_capacity(8);

        while let Ok(first_item) = write_rx.recv() {
            batch_chunks.clear();
            let mut latest_cp: Option<(PathBuf, SegmentedCheckpoint, OwnedSemaphorePermit)> = None;

            match first_item {
                (ParallelWriteCmd::Chunk { offset, data }, permit) => {
                    batch_chunks.push((offset, data, permit));
                }
                (ParallelWriteCmd::Checkpoint { seg_path, snapshot }, permit) => {
                    latest_cp = Some((seg_path, snapshot, permit));
                }
            }

            while batch_chunks.len() < 8 {
                match write_rx.try_recv() {
                    Ok((ParallelWriteCmd::Chunk { offset, data }, permit)) => {
                        batch_chunks.push((offset, data, permit));
                    }
                    Ok((ParallelWriteCmd::Checkpoint { seg_path, snapshot }, permit)) => {
                        latest_cp = Some((seg_path, snapshot, permit));
                    }
                    Err(_) => break,
                }
            }

            // Sort coalesced 256 KiB chunks by ascending file offset to keep exFAT MicroSD writes sequential
            if batch_chunks.len() > 1 {
                batch_chunks.sort_by_key(|(off, _, _)| *off);
            }

            for (offset, mut buf, permit) in batch_chunks.drain(..) {
                if let Err(io_err) = write_all_at(&writer_file, &buf, offset) {
                    let msg = io_err.to_string();
                    if let Ok(mut g) = writer_err_msg_slot.lock() {
                        if g.is_none() {
                            *g = Some(msg.clone());
                        }
                    }
                    if let Ok(mut slot) = writer_app_err_slot.lock() {
                        if slot.is_none() {
                            *slot = Some(AppError::Io(msg.clone()));
                        }
                    }
                    writer_sem_close.close();
                    writer_abort.trigger();
                    return Err(AppError::Io(msg));
                }
                drop(permit);
                buf.clear();
                if buf.capacity() >= PARALLEL_WRITE_COALESCE_BYTES {
                    if let Ok(mut pool) = writer_pool.lock() {
                        if pool.len() < PARALLEL_WRITER_QUEUE_CAP + PARALLEL_RANGE_WORKERS {
                            pool.push(buf);
                        }
                    }
                }
            }

            if let Some((cp_path, snap, permit)) = latest_cp.take() {
                write_seg_checkpoint(&cp_path, &snap);
                drop(permit);
            }
        }

        writer_file.sync_data()?;
        Ok(())
    });

    let mut worker_futs = Vec::with_capacity(worker_count);
    for _worker_id in 0..worker_count {
        let queue_w = Arc::clone(&queue);
        let tok_w = Arc::clone(&token_shared);
        let pool_w = Arc::clone(&endpoint_pool);
        let refresh_lock_w = Arc::clone(&url_refresh_lock);
        let ctrl_w = Arc::clone(&control);
        let batch_abort_w = Arc::clone(&abort);
        let local_abort_w = Arc::clone(&local_abort);
        let live_bytes_w = Arc::clone(&overall_live_bytes);
        let first_byte_flag_w = Arc::clone(&first_byte_flag);
        let first_byte_not_w = Arc::clone(&first_byte_notify);
        let err_slot = Arc::clone(&worker_err);
        let last_flush_w = Arc::clone(&last_seg_flush_ms);
        let write_sem_w = Arc::clone(&write_sem);
        let write_tx_w = write_tx.clone();
        let buf_pool_w = Arc::clone(&buf_pool);
        let writer_io_err_w = Arc::clone(&writer_io_err);
        let seg_path_w = seg_path.to_path_buf();
        let url_key_w = url_key.clone();
        let validators_w = Arc::clone(&resume_validators);
        let restart_flag_w = Arc::clone(&validator_restart_flag);
        let part_path_w = part_path.to_path_buf();
        let meta_path_w = meta_path_for(final_path);

        worker_futs.push(async move {
            // Coalesce 256 KiB per segment before flushing via dedicated blocking writer thread
            let mut write_buf: Vec<u8> = take_coalesce_buf(&buf_pool_w);

            loop {
                if ctrl_w.is_cancelled()
                    || ctrl_w.is_paused()
                    || batch_abort_w.is_aborted()
                    || local_abort_w.is_aborted()
                {
                    break;
                }

                let claimed_job = {
                    let Ok(mut q) = queue_w.lock() else { break };
                    q.claim_or_steal()
                };

                let Some((seg_idx, seg, seg_atomics, mut pre_resp)) = claimed_job else {
                    break;
                };

                let mut seg_current = seg.current;
                let mut attempt = 0u32;
                let mut node_switches = 0u32;
                let mut saw_401 = false;

                let seg_outcome: Result<(), AppError> = 'seg_retry: loop {
                    if ctrl_w.is_cancelled()
                        || ctrl_w.is_paused()
                        || batch_abort_w.is_aborted()
                        || local_abort_w.is_aborted()
                    {
                        break 'seg_retry Ok(());
                    }

                    let cur_end = seg_atomics.end.load(Ordering::Acquire);
                    if seg_current > cur_end {
                        break 'seg_retry Ok(());
                    }

                    let (mut resp, resp_max_end, active_guard): (
                        Response,
                        u64,
                        Option<ActiveEndpointGuard>,
                    ) = if let Some(r) = pre_resp.take() {
                        let cr_hdr = r.headers().get(CONTENT_RANGE).and_then(|v| v.to_str().ok());
                        let parsed_cr = match parse_and_validate_content_range(
                            cr_hdr,
                            seg_current,
                            Some(cur_end),
                            spec.size,
                        ) {
                            Ok(p) => p,
                            Err(reason) => {
                                break 'seg_retry Err(AppError::Network(format!(
                                    "分块 {} 探测响应 Content-Range 无效: {reason}",
                                    spec.filename
                                )));
                            }
                        };
                        (r, parsed_cr.end.min(cur_end), pool_w.pick_endpoint())
                    } else {
                        let gen_before = pool_w.generation();
                        if let Some(ep_guard) = pool_w.pick_endpoint() {
                            let ep = Arc::clone(&ep_guard.endpoint);
                            let range_val = format!("bytes={seg_current}-{cur_end}");
                            let mut req = ep.client.get(&ep.url).header(RANGE, &range_val);
                            if let Ok(ua_val) = HeaderValue::from_str(&ep.user_agent) {
                                req = req.header(USER_AGENT, ua_val);
                            }

                            let send_res = tokio::select! {
                                r = req.send() => r,
                                _ = ctrl_w.notified() => { break 'seg_retry Ok(()); }
                                _ = batch_abort_w.notified() => { break 'seg_retry Ok(()); }
                                _ = local_abort_w.notified() => { break 'seg_retry Ok(()); }
                            };

                            match send_res {
                                Ok(r) if r.status() == StatusCode::PARTIAL_CONTENT => {
                                    let cr_hdr =
                                        r.headers().get(CONTENT_RANGE).and_then(|v| v.to_str().ok());
                                    match parse_and_validate_content_range(
                                        cr_hdr,
                                        seg_current,
                                        Some(cur_end),
                                        spec.size,
                                    ) {
                                        Ok(parsed_cr) => {
                                            (r, parsed_cr.end.min(cur_end), Some(ep_guard))
                                        }
                                        Err(reason) => {
                                            drop(r);
                                            drop(ep_guard);
                                            ep.mark_disabled(&format!(
                                                "invalid Content-Range: {reason}"
                                            ));
                                            if !pool_w.all_disabled() && node_switches < 32 {
                                                node_switches += 1;
                                                continue 'seg_retry;
                                            }
                                            attempt += 1;
                                            if attempt > MAX_DOWNLOAD_RETRIES {
                                                break 'seg_retry Err(AppError::Network(format!(
                                                    "分块下载 {} Content-Range 校验持续失败: {reason}",
                                                    spec.filename
                                                )));
                                            }
                                            pool_w.reenable_all();
                                            continue 'seg_retry;
                                        }
                                    }
                                }
                                Ok(r) => {
                                    let status_code = r.status();
                                    drop(r);
                                    drop(ep_guard);
                                    if status_code == StatusCode::UNAUTHORIZED {
                                        saw_401 = true;
                                    }
                                    let is_url_expired = status_code == StatusCode::FORBIDDEN
                                        || status_code == StatusCode::GONE;
                                    ep.mark_disabled(&format!("HTTP {status_code}"));
                                    if !is_url_expired
                                        && !pool_w.all_disabled()
                                        && node_switches < 32
                                    {
                                        node_switches += 1;
                                        continue 'seg_retry;
                                    }

                                    // Signed CDN URL expired (HTTP 403/410) or all endpoints disabled ->
                                    // serialized refresh via `cloud_path` (Pure-BDUSS compatible!) or `dlink`
                                    let _guard = refresh_lock_w.lock().await;
                                    if pool_w.generation() != gen_before && !pool_w.all_disabled() {
                                        continue 'seg_retry;
                                    }
                                    attempt += 1;
                                    if attempt > MAX_DOWNLOAD_RETRIES {
                                        break 'seg_retry Err(AppError::Network(format!(
                                            "分块下载 {} 所有节点失败 (HTTP {})",
                                            spec.filename, status_code
                                        )));
                                    }

                                    let fresh_end = seg_atomics.end.load(Ordering::Acquire);
                                    if seg_current > fresh_end {
                                        break 'seg_retry Ok(());
                                    }
                                    let refreshed_resp = refresh_segment_via_cloud_or_dlink(
                                        client,
                                        spec,
                                        seg_current,
                                        fresh_end,
                                        saw_401,
                                        &tok_w,
                                        &ctrl_w,
                                        &batch_abort_w,
                                        &local_abort_w,
                                        get_token,
                                        refresh_token,
                                        refresh_url,
                                    )
                                    .await;
                                    saw_401 = false;

                                    match refreshed_resp {
                                        Ok(Some((rr, parsed_cr, fresh_cands))) => {
                                            let new_eps =
                                                build_edge_endpoints(&fresh_cands, client).await;
                                            pool_w.replace_endpoints(new_eps);
                                            info!(
                                                "Refreshed CDN URL for {} after HTTP {}",
                                                spec.filename, status_code
                                            );
                                            let g = pool_w.pick_endpoint();
                                            (rr, parsed_cr.end.min(fresh_end), g)
                                        }
                                        Ok(None) => {
                                            pool_w.reenable_all();
                                            let backoff = Duration::from_millis(
                                                400 * (1u64 << (attempt - 1).min(4)),
                                            );
                                            tokio::select! {
                                                _ = tokio::time::sleep(backoff) => {}
                                                _ = ctrl_w.notified() => { break 'seg_retry Ok(()); }
                                                _ = batch_abort_w.notified() => { break 'seg_retry Ok(()); }
                                                _ = local_abort_w.notified() => { break 'seg_retry Ok(()); }
                                            }
                                            continue 'seg_retry;
                                        }
                                        Err(e) => break 'seg_retry Err(e),
                                    }
                                }
                                Err(e) => {
                                    drop(ep_guard);
                                    ep.mark_disabled(&format!("connect/send error: {e}"));
                                    if !pool_w.all_disabled() && node_switches < 32 {
                                        node_switches += 1;
                                        continue 'seg_retry;
                                    }
                                    let _guard = refresh_lock_w.lock().await;
                                    if pool_w.generation() != gen_before && !pool_w.all_disabled() {
                                        continue 'seg_retry;
                                    }
                                    attempt += 1;
                                    if attempt > MAX_DOWNLOAD_RETRIES {
                                        break 'seg_retry Err(AppError::Network(format!(
                                            "分块下载 {} 网络中断: {e}",
                                            spec.filename
                                        )));
                                    }
                                    pool_w.reenable_all();
                                    let backoff = Duration::from_millis(
                                        400 * (1u64 << (attempt - 1).min(4)),
                                    );
                                    tokio::select! {
                                        _ = tokio::time::sleep(backoff) => {}
                                        _ = ctrl_w.notified() => { break 'seg_retry Ok(()); }
                                        _ = batch_abort_w.notified() => { break 'seg_retry Ok(()); }
                                        _ = local_abort_w.notified() => { break 'seg_retry Ok(()); }
                                    }
                                    continue 'seg_retry;
                                }
                            }
                        } else {
                            let _guard = refresh_lock_w.lock().await;
                            if pool_w.generation() != gen_before && !pool_w.all_disabled() {
                                continue 'seg_retry;
                            }
                            attempt += 1;
                            if attempt > MAX_DOWNLOAD_RETRIES {
                                break 'seg_retry Err(AppError::Network(format!(
                                    "分块下载 {} 无可用高速节点",
                                    spec.filename
                                )));
                            }
                            let fresh_end = seg_atomics.end.load(Ordering::Acquire);
                            if seg_current > fresh_end {
                                break 'seg_retry Ok(());
                            }
                            match refresh_segment_via_cloud_or_dlink(
                                client,
                                spec,
                                seg_current,
                                fresh_end,
                                false,
                                &tok_w,
                                &ctrl_w,
                                &batch_abort_w,
                                &local_abort_w,
                                get_token,
                                refresh_token,
                                refresh_url,
                            )
                            .await
                            {
                                Ok(Some((rr, parsed_cr, fresh_cands))) => {
                                    let new_eps = build_edge_endpoints(&fresh_cands, client).await;
                                    pool_w.replace_endpoints(new_eps);
                                    let g = pool_w.pick_endpoint();
                                    (rr, parsed_cr.end.min(fresh_end), g)
                                }
                                Ok(None) => {
                                    pool_w.reenable_all();
                                    let backoff = Duration::from_millis(
                                        400 * (1u64 << (attempt - 1).min(4)),
                                    );
                                    tokio::select! {
                                        _ = tokio::time::sleep(backoff) => {}
                                        _ = ctrl_w.notified() => { break 'seg_retry Ok(()); }
                                        _ = batch_abort_w.notified() => { break 'seg_retry Ok(()); }
                                        _ = local_abort_w.notified() => { break 'seg_retry Ok(()); }
                                    }
                                    continue 'seg_retry;
                                }
                                Err(e) => break 'seg_retry Err(e),
                            }
                        }
                    };

                    // Verify `ETag` and `Last-Modified` validators match across resumed/refreshed
                    // responses BEFORE writing a single byte of this segment!
                    let resp_etag = extract_response_etag(&resp);
                    let resp_last_mod = extract_response_last_modified(&resp);
                    let validator_mismatch = {
                        if let Ok(mut guard) = validators_w.lock() {
                            let ok_etag =
                                validators_match(guard.etag.as_deref(), resp_etag.as_deref());
                            let ok_lm = validators_match(
                                guard.last_modified.as_deref(),
                                resp_last_mod.as_deref(),
                            );
                            if ok_etag && ok_lm {
                                if guard.etag.is_none() {
                                    guard.etag = resp_etag.clone();
                                }
                                if guard.last_modified.is_none() {
                                    guard.last_modified = resp_last_mod.clone();
                                }
                                false
                            } else {
                                true
                            }
                        } else {
                            false
                        }
                    };
                    if validator_mismatch {
                        warn!(
                            "ETag/Last-Modified mismatch detected during parallel download of {}; discarding stale .part",
                            spec.filename
                        );
                        restart_flag_w.store(true, Ordering::SeqCst);
                        local_abort_w.trigger();
                        let _ = std::fs::remove_file(&part_path_w);
                        let _ = std::fs::remove_file(&seg_path_w);
                        let _ = std::fs::remove_file(&meta_path_w);
                        break 'seg_retry Ok(());
                    }

                    write_buf.clear();
                    let mut buf_start_offset = seg_current;
                    let mut flushed_offset = seg_current;
                    seg_atomics.flushed.store(flushed_offset, Ordering::Release);
                    let mut bytes_since_seg_save = 0u64;
                    let mut stream_failed: Option<String> = None;
                    let mut evicted_slow = false;
                    let mut chunk_timed_out = false;
                    let stream_started = Instant::now();
                    let mut stream_bytes = 0u64;
                    let mut window_started = Instant::now();
                    let mut window_bytes = 0u64;

                    loop {
                        if ctrl_w.is_cancelled()
                            || ctrl_w.is_paused()
                            || batch_abort_w.is_aborted()
                            || local_abort_w.is_aborted()
                        {
                            break;
                        }

                        if seg_current > seg_atomics.end.load(Ordering::Acquire).min(resp_max_end) {
                            break;
                        }

                        let chunk_res = tokio::select! {
                            res = tokio::time::timeout(CHUNK_READ_TIMEOUT, resp.chunk()) => {
                                match res {
                                    Ok(c) => c,
                                    Err(_) => {
                                        chunk_timed_out = true;
                                        stream_failed = Some("读取数据超时 (15s)".to_string());
                                        break;
                                    }
                                }
                            }
                            _ = ctrl_w.notified() => { break; }
                            _ = batch_abort_w.notified() => { break; }
                            _ = local_abort_w.notified() => { break; }
                        };

                        match chunk_res {
                            Ok(Some(chunk)) => {
                                // Process in <= 64 KiB sub-slices for strict 4GB RAM control
                                let mut offset_in_chunk = 0usize;
                                let mut hit_end = false;
                                let mut added_this_chunk = 0u64;
                                while offset_in_chunk < chunk.len() {
                                    let live_end =
                                        seg_atomics.end.load(Ordering::Acquire).min(resp_max_end);
                                    let remaining_in_seg = live_end
                                        .saturating_add(1)
                                        .saturating_sub(seg_current)
                                        as usize;
                                    if remaining_in_seg == 0 {
                                        hit_end = true;
                                        break;
                                    }
                                    let sub_len = (chunk.len() - offset_in_chunk)
                                        .min(STREAM_BUFFER_CAPACITY)
                                        .min(remaining_in_seg);
                                    let slice = &chunk[offset_in_chunk..offset_in_chunk + sub_len];
                                    offset_in_chunk += sub_len;

                                    if write_buf.len() + slice.len() > PARALLEL_WRITE_COALESCE_BYTES
                                        && !write_buf.is_empty()
                                    {
                                        if let Err(io_err) = flush_coalesced_segment_buf(
                                            &mut write_buf,
                                            &mut buf_start_offset,
                                            &mut flushed_offset,
                                            &seg_atomics,
                                            &write_sem_w,
                                            &write_tx_w,
                                            &buf_pool_w,
                                            &writer_io_err_w,
                                        )
                                        .await
                                        {
                                            seg_atomics
                                                .current
                                                .store(flushed_offset, Ordering::Release);
                                            break 'seg_retry Err(io_err);
                                        }
                                    }

                                    write_buf.extend_from_slice(slice);
                                    seg_current += sub_len as u64;
                                    seg_atomics.current.store(seg_current, Ordering::Release);
                                    bytes_since_seg_save += sub_len as u64;
                                    added_this_chunk += sub_len as u64;
                                    live_bytes_w.fetch_add(sub_len as u64, Ordering::Relaxed);

                                    if !first_byte_flag_w.swap(true, Ordering::Relaxed) {
                                        first_byte_not_w.notify_one();
                                    }

                                    if bytes_since_seg_save >= CHECKPOINT_FLUSH_BYTES {
                                        if !write_buf.is_empty() {
                                            if let Err(io_err) = flush_coalesced_segment_buf(
                                                &mut write_buf,
                                                &mut buf_start_offset,
                                                &mut flushed_offset,
                                                &seg_atomics,
                                                &write_sem_w,
                                                &write_tx_w,
                                                &buf_pool_w,
                                                &writer_io_err_w,
                                            )
                                            .await
                                            {
                                                seg_atomics
                                                    .current
                                                    .store(flushed_offset, Ordering::Release);
                                                break 'seg_retry Err(io_err);
                                            }
                                        }
                                        let now_ms = file_started.elapsed().as_millis() as u64;
                                        let prev_ms = last_flush_w.load(Ordering::Relaxed);
                                        if now_ms.saturating_sub(prev_ms)
                                            >= SEG_CHECKPOINT_THROTTLE_MS
                                            && last_flush_w
                                                .compare_exchange(
                                                    prev_ms,
                                                    now_ms,
                                                    Ordering::AcqRel,
                                                    Ordering::Relaxed,
                                                )
                                                .is_ok()
                                        {
                                            let snap_opt = queue_w.lock().ok().map(|q| {
                                                let (v_etag, v_lm) = validators_w
                                                    .lock()
                                                    .map(|g| (g.etag.clone(), g.last_modified.clone()))
                                                    .unwrap_or((None, None));
                                                build_seg_checkpoint(
                                                    spec,
                                                    &url_key_w,
                                                    v_etag,
                                                    v_lm,
                                                    q.snapshot_segments(),
                                                )
                                            });
                                            if let Some(snap) = snap_opt {
                                                if let Ok(permit) =
                                                    write_sem_w.clone().try_acquire_owned()
                                                {
                                                    let _ = write_tx_w.send((
                                                        ParallelWriteCmd::Checkpoint {
                                                            seg_path: seg_path_w.clone(),
                                                            snapshot: snap,
                                                        },
                                                        permit,
                                                    ));
                                                }
                                            }
                                        }
                                        bytes_since_seg_save = 0;
                                    }

                                    if seg_current
                                        > seg_atomics.end.load(Ordering::Acquire).min(resp_max_end)
                                    {
                                        hit_end = true;
                                        break;
                                    }
                                }

                                stream_bytes += added_this_chunk;
                                window_bytes += added_this_chunk;

                                if hit_end {
                                    break;
                                }

                                let win_elapsed = window_started.elapsed();
                                if win_elapsed >= STRAGGLER_CHECK_INTERVAL {
                                    let win_bps = ((window_bytes as f64)
                                        / win_elapsed.as_secs_f64().max(0.001))
                                    .round() as u64;
                                    if let Some(ref ag) = active_guard {
                                        let ep = &ag.endpoint;
                                        ep.record_sample_bps(win_bps);
                                        if win_bps < STRAGGLER_MIN_BPS
                                            && pool_w.best_ewma_bps() > STRAGGLER_FAST_BASELINE_BPS
                                            && pool_w.has_other_enabled_faster(
                                                ep.id,
                                                win_bps.max(STRAGGLER_MIN_BPS),
                                            )
                                        {
                                            warn!(
                                                "Straggler killer: evicting slow edge #{} ({} {:?}) at {} KB/s",
                                                ep.id,
                                                ep.host,
                                                ep.addr,
                                                win_bps / 1024,
                                            );
                                            ep.mark_disabled("straggler < 256 KB/s");
                                            evicted_slow = true;
                                            break;
                                        }
                                    }
                                    window_started = Instant::now();
                                    window_bytes = 0;
                                }
                            }
                            Ok(None) => break,
                            Err(e) => {
                                stream_failed = Some(e.to_string());
                                break;
                            }
                        }
                    }

                    drop(resp);
                    if !evicted_slow
                        && !chunk_timed_out
                        && stream_failed.is_none()
                        && stream_bytes > 0
                    {
                        if let Some(ref ag) = active_guard {
                            let elapsed_secs = stream_started.elapsed().as_secs_f64().max(0.001);
                            let seg_bps = ((stream_bytes as f64) / elapsed_secs).round() as u64;
                            ag.endpoint.record_sample_bps(seg_bps);
                        }
                    } else if chunk_timed_out || stream_failed.is_some() {
                        if let Some(ref ag) = active_guard {
                            ag.endpoint.mark_disabled(
                                stream_failed.as_deref().unwrap_or("stream error"),
                            );
                        }
                    }
                    drop(active_guard);

                    if !write_buf.is_empty() {
                        if let Err(io_err) = flush_coalesced_segment_buf(
                            &mut write_buf,
                            &mut buf_start_offset,
                            &mut flushed_offset,
                            &seg_atomics,
                            &write_sem_w,
                            &write_tx_w,
                            &buf_pool_w,
                            &writer_io_err_w,
                        )
                        .await
                        {
                            seg_current = flushed_offset;
                            seg_atomics.current.store(seg_current, Ordering::Release);
                            if let Ok(mut q) = queue_w.lock() {
                                q.segments[seg_idx].current = flushed_offset;
                            }
                            break 'seg_retry Err(io_err);
                        }
                    }

                    let final_end = seg_atomics.end.load(Ordering::Acquire);
                    if let Ok(mut q) = queue_w.lock() {
                        q.segments[seg_idx].current = flushed_offset;
                        q.segments[seg_idx].end = final_end;
                    }

                    if ctrl_w.is_cancelled()
                        || ctrl_w.is_paused()
                        || batch_abort_w.is_aborted()
                        || local_abort_w.is_aborted()
                    {
                        break 'seg_retry Ok(());
                    }

                    if seg_current > final_end {
                        seg_atomics.finished.store(true, Ordering::Release);
                        break 'seg_retry Ok(());
                    }

                    if (evicted_slow || chunk_timed_out || stream_failed.is_some())
                        && !pool_w.all_disabled()
                        && node_switches < 32
                    {
                        node_switches += 1;
                        continue 'seg_retry;
                    }

                    attempt += 1;
                    if attempt > MAX_DOWNLOAD_RETRIES {
                        break 'seg_retry Err(AppError::Network(format!(
                            "分块下载 {} 中断 ({})",
                            spec.filename,
                            stream_failed.unwrap_or_else(|| "连接提前关闭".to_string())
                        )));
                    }
                    let backoff = Duration::from_millis(400 * (1u64 << (attempt - 1).min(4)));
                    tokio::select! {
                        _ = tokio::time::sleep(backoff) => {}
                        _ = ctrl_w.notified() => { break 'seg_retry Ok(()); }
                        _ = batch_abort_w.notified() => { break 'seg_retry Ok(()); }
                        _ = local_abort_w.notified() => { break 'seg_retry Ok(()); }
                    }
                };

                if let Err(e) = seg_outcome {
                    if let Ok(mut slot) = err_slot.lock() {
                        if slot.is_none() {
                            *slot = Some(e);
                        }
                    }
                    local_abort_w.trigger();
                    break;
                }
            }
        });
    }

    drop(write_tx);
    join_all(worker_futs).await;

    let writer_result = writer_handle
        .await
        .map_err(|e| AppError::Internal(format!("磁盘写入后台线程异常退出: {e}")))?;
    drop(shared_file);

    if validator_restart_flag.load(Ordering::SeqCst) {
        let part_rm = part_path.to_path_buf();
        let seg_rm = seg_path.to_path_buf();
        let meta_rm = meta_path_for(final_path);
        let _ = tokio::task::spawn_blocking(move || {
            discard_stale_partial_file(
                &part_rm,
                &seg_rm,
                &meta_rm,
                "ETag/Last-Modified mismatch during parallel transfer",
            );
        })
        .await;
        return Ok(ParallelFileResult::RestartClean);
    }

    let snapshot_for_save = queue.lock().ok().map(|q| {
        let (v_etag, v_lm) = resume_validators
            .lock()
            .map(|g| (g.etag.clone(), g.last_modified.clone()))
            .unwrap_or((None, None));
        build_seg_checkpoint(spec, &url_key, v_etag, v_lm, q.snapshot_segments())
    });

    let persist_seg_state = |snap_opt: Option<SegmentedCheckpoint>| async move {
        if let Some(snap) = snap_opt {
            let sp = seg_path.to_path_buf();
            let _ = tokio::task::spawn_blocking(move || {
                write_seg_checkpoint(&sp, &snap);
            })
            .await;
        }
    };

    if let Err(writer_err) = writer_result {
        persist_seg_state(snapshot_for_save).await;
        return Err(writer_err);
    }
    if control.is_cancelled() {
        persist_seg_state(snapshot_for_save).await;
        return Ok(ParallelFileResult::Cancelled);
    }
    if control.is_paused() {
        persist_seg_state(snapshot_for_save).await;
        return Ok(ParallelFileResult::Paused);
    }
    if let Some(err) = worker_err.lock().ok().and_then(|mut g| g.take()) {
        persist_seg_state(snapshot_for_save).await;
        return Err(err);
    }
    if abort.is_aborted() {
        persist_seg_state(snapshot_for_save).await;
        return Ok(ParallelFileResult::AbortedBySibling);
    }

    let all_done = snapshot_for_save
        .as_ref()
        .map(|s| !s.segments.is_empty() && s.segments.iter().all(SegmentState::is_done))
        .unwrap_or(false);
    if !all_done {
        persist_seg_state(snapshot_for_save).await;
        return Err(AppError::Network(format!(
            "文件 {} 部分分块未完成，点击重试即可续传",
            spec.filename
        )));
    }

    let part_fin = part_path.to_path_buf();
    let final_fin = final_path.to_path_buf();
    let expected_sz = spec.size;
    let expected_md5 = spec.md5.clone();
    tokio::task::spawn_blocking(move || -> AppResult<()> {
        if final_fin.exists() {
            let _ = fs::remove_file(&final_fin);
        }
        fs::rename(&part_fin, &final_fin)?;
        cleanup_temp_metadata(&final_fin);
        verify_downloaded_file(&final_fin, expected_sz, expected_md5.as_deref(), false)?;
        Ok(())
    })
    .await
    .map_err(|e| AppError::Internal(format!("下载校验重命名线程异常: {e}")))??;

    Ok(ParallelFileResult::Completed)
}

#[allow(clippy::too_many_arguments)]
async fn download_single_file_linear<
    GetTok,
    GetTokFut,
    RefTok,
    RefTokFut,
    RefUrl,
    RefUrlFut,
>(
    client: &Client,
    spec: &DownloadFileSpec,
    final_path: &Path,
    part_path: &Path,
    initial_counted_bytes: u64,
    control: Arc<TaskControl>,
    abort: Arc<BatchAbort>,
    overall_live_bytes: Arc<AtomicU64>,
    first_byte_flag: Arc<AtomicBool>,
    first_byte_notify: Arc<Notify>,
    get_token: &GetTok,
    refresh_token: &RefTok,
    refresh_url: &RefUrl,
    mut pre_opened: Option<(Response, String)>,
) -> AppResult<LinearFileResult>
where
    GetTok: Fn() -> GetTokFut,
    GetTokFut: Future<Output = AppResult<String>>,
    RefTok: Fn() -> RefTokFut,
    RefTokFut: Future<Output = AppResult<String>>,
    RefUrl: Fn(String) -> RefUrlFut,
    RefUrlFut: Future<Output = AppResult<Vec<DownloadCandidate>>>,
{
    let meta_path = meta_path_for(final_path);
    let seg_path = seg_path_for(final_path);
    let mut token: Option<String> = pre_opened.as_ref().map(|(_, t)| t.clone());
    let mut refreshed_on_auth = false;
    let mut refreshed_url_once = false;
    let mut dynamic_candidates: Vec<DownloadCandidate> = spec.candidate_urls.clone();
    let mut candidate_idx: usize = 0;
    let mut attempt: u32 = 0;
    let mut counted_for_file = initial_counted_bytes;

    let adjust_live_bytes = |counted: &mut u64, new_offset: u64| {
        if new_offset > *counted {
            let delta = new_offset - *counted;
            overall_live_bytes.fetch_add(delta, Ordering::Relaxed);
            *counted = new_offset;
        } else if new_offset < *counted {
            let delta = *counted - new_offset;
            loop {
                let cur = overall_live_bytes.load(Ordering::Relaxed);
                let next = cur.saturating_sub(delta);
                if overall_live_bytes
                    .compare_exchange_weak(cur, next, Ordering::Relaxed, Ordering::Relaxed)
                    .is_ok()
                {
                    break;
                }
            }
            *counted = new_offset;
        }
    };

    loop {
        if control.is_cancelled() {
            return Ok(LinearFileResult::Cancelled);
        }
        if control.is_paused() {
            return Ok(LinearFileResult::Paused);
        }
        if abort.is_aborted() {
            return Ok(LinearFileResult::AbortedBySibling);
        }

        let pre_is_some = pre_opened.is_some();
        let part_probe = part_path.to_path_buf();
        let meta_probe = meta_path.clone();
        let seg_probe = seg_path.clone();
        let final_probe = final_path.to_path_buf();
        let spec_fs_id = spec.fs_id;
        let spec_sz = spec.size;
        let spec_md5 = spec.md5.clone();
        let (mut current_offset, stored_cp, linear_already_done) =
            tokio::task::spawn_blocking(
                move || -> AppResult<(u64, Option<DownloadCheckpoint>, bool)> {
                    if pre_is_some {
                        // Linear fallback after 200 OK must NEVER append onto an existing sparse `.part`
                        if part_probe.exists() || seg_probe.exists() {
                            discard_stale_partial_file(
                                &part_probe,
                                &seg_probe,
                                &meta_probe,
                                "clean start for 200 OK linear fallback",
                            );
                        }
                        return Ok((0, None, false));
                    }

                    // NEVER append linearly onto a sparse `.part` created by segmented mode
                    if seg_probe.is_file() {
                        discard_stale_partial_file(
                            &part_probe,
                            &seg_probe,
                            &meta_probe,
                            "refusing linear append onto sparse segmented .part",
                        );
                        return Ok((0, None, false));
                    }

                    let loaded_cp = load_linear_checkpoint(&meta_probe, spec_fs_id, spec_sz);
                    let mut cur = if part_probe.is_file() {
                        if loaded_cp.is_some() {
                            fs::metadata(&part_probe).map(|m| m.len()).unwrap_or(0)
                        } else {
                            discard_stale_partial_file(
                                &part_probe,
                                &seg_probe,
                                &meta_probe,
                                "missing or mismatched linear .meta.json",
                            );
                            0
                        }
                    } else {
                        0
                    };

                    if spec_sz > 0 && cur > spec_sz {
                        discard_stale_partial_file(
                            &part_probe,
                            &seg_probe,
                            &meta_probe,
                            "linear .part larger than expected file size",
                        );
                        cur = 0;
                    }

                    if spec_sz > 0 && cur == spec_sz && loaded_cp.is_some() {
                        if final_probe.exists() {
                            let _ = fs::remove_file(&final_probe);
                        }
                        fs::rename(&part_probe, &final_probe)?;
                        cleanup_temp_metadata(&final_probe);
                        verify_downloaded_file(&final_probe, spec_sz, spec_md5.as_deref(), false)?;
                        return Ok((cur, loaded_cp, true));
                    }
                    Ok((cur, loaded_cp, false))
                },
            )
            .await
            .map_err(|e| AppError::Internal(format!("读取断点状态线程异常: {e}")))??;

        adjust_live_bytes(&mut counted_for_file, current_offset);
        if linear_already_done {
            return Ok(LinearFileResult::Completed);
        }

        let mut using_candidate = false;
        let mut response = if let Some((resp, _)) = pre_opened.take() {
            resp
        } else {
            let (url, ua) = if let Some(cand) = dynamic_candidates.get(candidate_idx) {
                using_candidate = true;
                (
                    cand.url.clone(),
                    if cand.user_agent.trim().is_empty() {
                        BAIDU_DLINK_USER_AGENT.to_string()
                    } else {
                        cand.user_agent.clone()
                    },
                )
            } else {
                if spec.dlink.trim().is_empty() {
                    return Err(AppError::Network(format!(
                        "高速节点连接中断且无备用 dlink ({})，请检查网络或重新登录百度网盘",
                        spec.filename
                    )));
                }
                let tok_str = match token.as_ref() {
                    Some(t) => t.clone(),
                    None => {
                        let t = get_token().await?;
                        token = Some(t.clone());
                        t
                    }
                };
                (
                    build_dlink_url(&spec.dlink, &tok_str),
                    BAIDU_DLINK_USER_AGENT.to_string(),
                )
            };

            let mut req = client.get(&url);
            if let Ok(ua_hv) = HeaderValue::from_str(&ua) {
                req = req.header(USER_AGENT, ua_hv);
            }

            if current_offset > 0 {
                let range_val = format!("bytes={current_offset}-");
                if let Ok(hv) = HeaderValue::from_str(&range_val) {
                    req = req.header(RANGE, hv);
                }
            }

            let response_res = tokio::select! {
                res = req.send() => res,
                _ = control.notified() => {
                    if control.is_cancelled() { return Ok(LinearFileResult::Cancelled); }
                    if control.is_paused() { return Ok(LinearFileResult::Paused); }
                    continue;
                }
                _ = abort.notified() => {
                    return Ok(LinearFileResult::AbortedBySibling);
                }
            };

            match response_res {
                Ok(r) => r,
                Err(err) => {
                    if using_candidate {
                        candidate_idx += 1;
                        continue;
                    }
                    attempt += 1;
                    if attempt > MAX_DOWNLOAD_RETRIES {
                        return Err(AppError::Network(format!(
                            "下载 {} 失败（重试 {} 次后仍网络异常）: {err}",
                            spec.filename, MAX_DOWNLOAD_RETRIES
                        )));
                    }
                    let backoff = Duration::from_secs(
                        1u64.checked_shl((attempt - 1).min(4)).unwrap_or(16).min(30),
                    );
                    tokio::select! {
                        _ = tokio::time::sleep(backoff) => {}
                        _ = control.notified() => {
                            if control.is_cancelled() { return Ok(LinearFileResult::Cancelled); }
                            if control.is_paused() { return Ok(LinearFileResult::Paused); }
                        }
                        _ = abort.notified() => {
                            return Ok(LinearFileResult::AbortedBySibling);
                        }
                    }
                    continue;
                }
            }
        };

        let status = response.status();

        if using_candidate && !status.is_success() {
            if (status == StatusCode::FORBIDDEN || status == StatusCode::GONE)
                && !refreshed_url_once
                && spec
                    .cloud_path
                    .as_deref()
                    .map(str::trim)
                    .is_some_and(|s| !s.is_empty())
            {
                let cp = spec.cloud_path.clone().unwrap_or_default();
                refreshed_url_once = true;
                if let Ok(fresh) = refresh_url(cp).await {
                    if !fresh.is_empty() {
                        info!(
                            "Refreshed expired linear candidate URL via cloud_path for {} after HTTP {}",
                            spec.filename, status
                        );
                        dynamic_candidates = fresh;
                        candidate_idx = 0;
                        continue;
                    }
                }
            }
            debug!(
                "Linear SVIP candidate #{} returned HTTP {} for {}, trying next candidate/dlink",
                candidate_idx, status, spec.filename
            );
            candidate_idx += 1;
            continue;
        }

        if status == StatusCode::UNAUTHORIZED
            || status == StatusCode::FORBIDDEN
            || status == StatusCode::GONE
        {
            if (status == StatusCode::FORBIDDEN || status == StatusCode::GONE)
                && !refreshed_url_once
                && spec
                    .cloud_path
                    .as_deref()
                    .map(str::trim)
                    .is_some_and(|s| !s.is_empty())
            {
                let cp = spec.cloud_path.clone().unwrap_or_default();
                refreshed_url_once = true;
                if let Ok(fresh) = refresh_url(cp).await {
                    if !fresh.is_empty() {
                        info!(
                            "Refreshed expired linear URL via cloud_path for {} after HTTP {}",
                            spec.filename, status
                        );
                        dynamic_candidates = fresh;
                        candidate_idx = 0;
                        continue;
                    }
                }
            }
            if !refreshed_on_auth && !spec.dlink.trim().is_empty() {
                info!(
                    "Received HTTP {} for {}, auto-refreshing Baidu access_token",
                    status, spec.filename
                );
                token = Some(refresh_token().await?);
                refreshed_on_auth = true;
                continue;
            }
            if status == StatusCode::UNAUTHORIZED {
                return Err(AppError::BaiduAuthRequired(
                    "百度网盘访问令牌已失效且刷新失败，请重新授权".to_string(),
                ));
            }
        }

        if status == StatusCode::RANGE_NOT_SATISFIABLE {
            let _ = fs::remove_file(part_path);
            attempt += 1;
            if attempt > MAX_DOWNLOAD_RETRIES {
                return Err(AppError::Network(format!(
                    "服务器返回 416 Range Not Satisfiable: {}",
                    spec.filename
                )));
            }
            continue;
        }

        if status == StatusCode::TOO_MANY_REQUESTS || status.is_server_error() {
            attempt += 1;
            if attempt > MAX_DOWNLOAD_RETRIES {
                return Err(AppError::Network(format!(
                    "下载 {} 失败，服务器返回 HTTP {}",
                    spec.filename, status
                )));
            }
            let backoff = Duration::from_secs(
                1u64.checked_shl((attempt - 1).min(4)).unwrap_or(16).min(30),
            );
            tokio::select! {
                _ = tokio::time::sleep(backoff) => {}
                _ = control.notified() => {
                    if control.is_cancelled() { return Ok(LinearFileResult::Cancelled); }
                    if control.is_paused() { return Ok(LinearFileResult::Paused); }
                }
                _ = abort.notified() => {
                    return Ok(LinearFileResult::AbortedBySibling);
                }
            }
            continue;
        }

        if !status.is_success() {
            let body_snippet = read_response_text_bounded(response, MAX_HTTP_ERROR_SNIPPET_BYTES)
                .await
                .unwrap_or_default();
            let snippet: String = body_snippet.chars().take(240).collect();
            return Err(AppError::Network(format!(
                "下载 {} 失败 (HTTP {}): {}",
                spec.filename, status, snippet
            )));
        }

        let etag = extract_response_etag(&response);
        let last_modified = extract_response_last_modified(&response);

        let mut can_append_resume = false;
        if status == StatusCode::PARTIAL_CONTENT && current_offset > 0 {
            let cr_hdr = response
                .headers()
                .get(CONTENT_RANGE)
                .and_then(|v| v.to_str().ok());
            let cr_ok = parse_and_validate_content_range(cr_hdr, current_offset, None, spec.size)
                .is_ok();
            let validators_ok = match stored_cp.as_ref() {
                Some(cp) => {
                    validators_match(cp.etag.as_deref(), etag.as_deref())
                        && validators_match(cp.last_modified.as_deref(), last_modified.as_deref())
                }
                None => false,
            };
            if cr_ok && validators_ok {
                can_append_resume = true;
            } else {
                warn!(
                    "Linear resume validation failed for {} (cr_ok={cr_ok}, validators_ok={validators_ok}); restarting from byte 0",
                    spec.filename
                );
                let _ = fs::remove_file(part_path);
                let _ = fs::remove_file(&meta_path);
                adjust_live_bytes(&mut counted_for_file, 0);
                attempt += 1;
                if attempt > MAX_DOWNLOAD_RETRIES {
                    return Err(AppError::Network(format!(
                        "线性续传校验失败 ({})，请重试",
                        spec.filename
                    )));
                }
                continue;
            }
        }

        let raw_file = if can_append_resume {
            tokio::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(part_path)
                .await?
        } else {
            current_offset = 0;
            adjust_live_bytes(&mut counted_for_file, 0);
            tokio::fs::OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .open(part_path)
                .await?
        };
        let mut file = tokio::io::BufWriter::with_capacity(PARALLEL_WRITE_COALESCE_BYTES, raw_file);

        let mut bytes_since_checkpoint: u64 = 0;
        let mut stream_err: Option<reqwest::Error> = None;

        let save_linear_cp_async =
            |offset_val: u64, etag_val: Option<String>, last_mod_val: Option<String>| {
                let mp = meta_path.clone();
                let cp = DownloadCheckpoint {
                    fs_id: spec.fs_id,
                    filename: spec.filename.clone(),
                    total_size: spec.size,
                    downloaded_bytes: offset_val,
                    expected_md5: spec.md5.clone(),
                    etag: etag_val,
                    last_modified: last_mod_val,
                    updated_at: Utc::now().to_rfc3339(),
                };
                tokio::task::spawn_blocking(move || write_checkpoint(&mp, &cp))
            };

        loop {
            if control.is_cancelled() {
                let _ = file.flush().await;
                let _ = save_linear_cp_async(current_offset, etag.clone(), last_modified.clone()).await;
                return Ok(LinearFileResult::Cancelled);
            }
            if control.is_paused() {
                let _ = file.flush().await;
                let _ = save_linear_cp_async(current_offset, etag.clone(), last_modified.clone()).await;
                return Ok(LinearFileResult::Paused);
            }
            if abort.is_aborted() {
                let _ = file.flush().await;
                let _ = save_linear_cp_async(current_offset, etag.clone(), last_modified.clone()).await;
                return Ok(LinearFileResult::AbortedBySibling);
            }

            let next_chunk = tokio::select! {
                c = response.chunk() => c,
                _ = control.notified() => {
                    let _ = file.flush().await;
                    let _ = save_linear_cp_async(current_offset, etag.clone(), last_modified.clone()).await;
                    if control.is_cancelled() { return Ok(LinearFileResult::Cancelled); }
                    if control.is_paused() { return Ok(LinearFileResult::Paused); }
                    continue;
                }
                _ = abort.notified() => {
                    let _ = file.flush().await;
                    let _ = save_linear_cp_async(current_offset, etag.clone(), last_modified.clone()).await;
                    return Ok(LinearFileResult::AbortedBySibling);
                }
            };

            match next_chunk {
                Ok(Some(chunk)) => {
                    file.write_all(&chunk).await?;
                    let len = chunk.len() as u64;
                    current_offset = current_offset.saturating_add(len);
                    adjust_live_bytes(&mut counted_for_file, current_offset);
                    bytes_since_checkpoint = bytes_since_checkpoint.saturating_add(len);

                    if !first_byte_flag.swap(true, Ordering::Relaxed) {
                        first_byte_notify.notify_one();
                    }

                    if bytes_since_checkpoint >= CHECKPOINT_FLUSH_BYTES {
                        let _ = file.flush().await;
                        let _ = save_linear_cp_async(
                            current_offset,
                            etag.clone(),
                            last_modified.clone(),
                        )
                        .await;
                        bytes_since_checkpoint = 0;
                    }
                }
                Ok(None) => break,
                Err(err) => {
                    stream_err = Some(err);
                    break;
                }
            }
        }

        let _ = file.flush().await;
        drop(file);

        let _ = save_linear_cp_async(current_offset, etag.clone(), last_modified.clone()).await;

        if let Some(err) = stream_err {
            attempt += 1;
            if attempt > MAX_DOWNLOAD_RETRIES {
                return Err(AppError::Network(format!(
                    "下载 {} 流中断（已断点保存至 {} 字节）: {err}",
                    spec.filename, current_offset
                )));
            }
            let backoff = Duration::from_secs(
                1u64.checked_shl((attempt - 1).min(4)).unwrap_or(16).min(30),
            );
            tokio::select! {
                _ = tokio::time::sleep(backoff) => {}
                _ = control.notified() => {
                    if control.is_cancelled() { return Ok(LinearFileResult::Cancelled); }
                    if control.is_paused() { return Ok(LinearFileResult::Paused); }
                }
                _ = abort.notified() => {
                    return Ok(LinearFileResult::AbortedBySibling);
                }
            }
            continue;
        }

        let part_fin = part_path.to_path_buf();
        let final_fin = final_path.to_path_buf();
        let expected_sz = spec.size;
        let expected_md5 = spec.md5.clone();
        let verify_res = tokio::task::spawn_blocking(move || -> AppResult<u64> {
            if final_fin.exists() {
                let _ = fs::remove_file(&final_fin);
            }
            fs::rename(&part_fin, &final_fin)?;
            cleanup_temp_metadata(&final_fin);
            verify_downloaded_file(&final_fin, expected_sz, expected_md5.as_deref(), false)?;
            let final_size = fs::metadata(&final_fin)
                .map(|m| m.len())
                .unwrap_or(expected_sz);
            Ok(final_size)
        })
        .await
        .map_err(|e| AppError::Internal(format!("下载校验线程异常: {e}")))?;

        match verify_res {
            Ok(final_size) => {
                adjust_live_bytes(&mut counted_for_file, final_size);
                return Ok(LinearFileResult::Completed);
            }
            Err(verify_err) => {
                attempt += 1;
                let rm_path = final_path.to_path_buf();
                let _ = tokio::task::spawn_blocking(move || {
                    let _ = fs::remove_file(rm_path);
                })
                .await;
                adjust_live_bytes(&mut counted_for_file, 0);
                if attempt > 2 {
                    return Err(verify_err);
                }
                warn!(
                    "Verification failed for {} (attempt {}): {verify_err}; re-downloading",
                    spec.filename, attempt
                );
                continue;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncReadExt;
    use tokio::net::TcpListener;

    #[tokio::test]
    async fn parallel_range_downloader_writes_non_blocking_without_upfront_zero_fill() {
        let tmp = tempfile::TempDir::new().unwrap();
        let total_size = 5 * 1024 * 1024 + 137; // > MIN_PARALLEL_FILE_SIZE (4 MiB)
        let payload: Arc<Vec<u8>> =
            Arc::new((0..total_size).map(|i| ((i * 31 + 17) & 0xFF) as u8).collect());

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server_payload = Arc::clone(&payload);

        let server_task = tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let data = Arc::clone(&server_payload);
                tokio::spawn(async move {
                    let mut req_buf = vec![0u8; 4096];
                    loop {
                        let Ok(n) = stream.read(&mut req_buf).await else {
                            break;
                        };
                        if n == 0 {
                            break;
                        }
                        let req_text = String::from_utf8_lossy(&req_buf[..n]);
                        let mut start = 0usize;
                        let mut end = data.len() - 1;
                        for line in req_text.lines() {
                            if let Some(rest) = line
                                .strip_prefix("Range: bytes=")
                                .or_else(|| line.strip_prefix("range: bytes="))
                            {
                                if let Some((s, e)) = rest.trim().split_once('-') {
                                    start = s.parse().unwrap_or(0);
                                    if !e.is_empty() {
                                        end = e.parse().unwrap_or(data.len() - 1).min(data.len() - 1);
                                    }
                                }
                            }
                        }
                        let slice = &data[start..=end];
                        let header = format!(
                            "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {}-{}/{}\r\nAccept-Ranges: bytes\r\nConnection: keep-alive\r\n\r\n",
                            slice.len(),
                            start,
                            end,
                            data.len()
                        );
                        if stream.write_all(header.as_bytes()).await.is_err() {
                            break;
                        }
                        if stream.write_all(slice).await.is_err() {
                            break;
                        }
                    }
                });
            }
        });

        let url = format!("http://{addr}/album.zip");
        let spec = DownloadFileSpec {
            fs_id: 9001,
            filename: "album.zip".to_string(),
            relative_path: "album.zip".to_string(),
            cloud_path: None,
            dlink: url.clone(),
            size: total_size as u64,
            md5: None,
            candidate_urls: vec![DownloadCandidate {
                url,
                user_agent: BAIDU_DLINK_USER_AGENT.to_string(),
            }],
        };

        let client = Client::builder().no_proxy().build().unwrap();
        let ctrl = Arc::new(TaskControl::new());
        let outcome = download_files_resumable(
            &client,
            tmp.path(),
            &[spec],
            ctrl,
            || async { Ok("tok".to_string()) },
            || async { Ok("tok2".to_string()) },
            |_prog| {},
        )
        .await
        .unwrap();

        server_task.abort();

        let DownloadOutcome::Completed(paths) = outcome else {
            panic!("expected DownloadOutcome::Completed");
        };
        assert_eq!(paths.len(), 1);
        let written = fs::read(&paths[0]).unwrap();
        assert_eq!(written.len(), payload.len());
        assert_eq!(written, *payload);
    }

    #[test]
    fn content_range_validation_rejects_bad_bounds() {
        let ok = parse_and_validate_content_range(Some("bytes 100-199/1000"), 100, Some(199), 1000)
            .unwrap();
        assert_eq!(ok.start, 100);
        assert_eq!(ok.end, 199);
        assert_eq!(ok.total, Some(1000));

        assert!(parse_and_validate_content_range(None, 0, Some(99), 1000).is_err());
        assert!(parse_and_validate_content_range(Some("items 0-99/1000"), 0, Some(99), 1000).is_err());
        assert!(parse_and_validate_content_range(Some("bytes 0-99/1000"), 10, Some(99), 1000).is_err());
        assert!(parse_and_validate_content_range(Some("bytes 0-150/1000"), 0, Some(99), 1000).is_err());
        assert!(parse_and_validate_content_range(Some("bytes 0-99/999"), 0, Some(99), 1000).is_err());
        assert!(parse_and_validate_content_range(Some("bytes 50-40/1000"), 50, Some(99), 1000).is_err());
    }

    #[test]
    fn seg_v2_schema_rejects_legacy_v1_and_validates_bounds() {
        let tmp = tempfile::TempDir::new().unwrap();
        let seg_path = tmp.path().join("iso.seg.json");
        let spec = DownloadFileSpec {
            fs_id: 42,
            filename: "sacd.iso".to_string(),
            relative_path: "sacd.iso".to_string(),
            cloud_path: Some("/apps/HiResDesk/HiResDesk_tmp/t1/sacd.iso".to_string()),
            dlink: String::new(),
            size: 1024,
            md5: None,
            candidate_urls: Vec::new(),
        };
        let url_key = compute_url_key(&spec);
        let segs = build_segments(spec.size);
        let cp = build_seg_checkpoint(
            &spec,
            &url_key,
            Some("\"abc\"".to_string()),
            Some("Wed, 21 Oct 2015 07:28:00 GMT".to_string()),
            segs,
        );
        write_seg_checkpoint_atomic(&seg_path, &cp).unwrap();

        let loaded = load_seg_checkpoint_full(&seg_path, 42, 1024, &url_key).unwrap();
        assert_eq!(loaded.schema, HIRES_SEG_V2_SCHEMA);
        assert_eq!(loaded.version, HIRES_SEG_V2_VERSION);
        assert_eq!(loaded.cloud_path, "/apps/HiResDesk/HiResDesk_tmp/t1/sacd.iso");
        assert!(load_seg_checkpoint_full(&seg_path, 42, 2048, &url_key).is_none());
        assert!(load_seg_checkpoint_full(&seg_path, 42, 1024, "cloud:/other").is_none());

        // Legacy v1 JSON without schema/version must be discarded cleanly
        fs::write(
            &seg_path,
            r#"{"fsId":42,"totalSize":1024,"segments":[{"start":0,"end":1023,"current":512}],"updatedAt":""}"#,
        )
        .unwrap();
        assert!(load_seg_checkpoint_full(&seg_path, 42, 1024, &url_key).is_none());
    }

    #[tokio::test]
    async fn parallel_downloader_refreshes_expired_403_410_urls_in_pure_bduss_mode() {
        let tmp = tempfile::TempDir::new().unwrap();
        let total_size = 5 * 1024 * 1024 + 19;
        let payload: Arc<Vec<u8>> =
            Arc::new((0..total_size).map(|i| ((i * 13 + 7) & 0xFF) as u8).collect());

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server_payload = Arc::clone(&payload);

        let server_task = tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let data = Arc::clone(&server_payload);
                tokio::spawn(async move {
                    let mut req_buf = vec![0u8; 4096];
                    loop {
                        let Ok(n) = stream.read(&mut req_buf).await else {
                            break;
                        };
                        if n == 0 {
                            break;
                        }
                        let req_text = String::from_utf8_lossy(&req_buf[..n]);
                        let first_line = req_text.lines().next().unwrap_or("");
                        if first_line.contains("/expired") {
                            let resp = "HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                            let _ = stream.write_all(resp.as_bytes()).await;
                            break;
                        }
                        let mut start = 0usize;
                        let mut end = data.len() - 1;
                        for line in req_text.lines() {
                            if let Some(rest) = line
                                .strip_prefix("Range: bytes=")
                                .or_else(|| line.strip_prefix("range: bytes="))
                            {
                                if let Some((s, e)) = rest.trim().split_once('-') {
                                    start = s.parse().unwrap_or(0);
                                    if !e.is_empty() {
                                        end = e.parse().unwrap_or(data.len() - 1).min(data.len() - 1);
                                    }
                                }
                            }
                        }
                        let slice = &data[start..=end];
                        let header = format!(
                            "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {}-{}/{}\r\nETag: \"v1\"\r\nConnection: keep-alive\r\n\r\n",
                            slice.len(),
                            start,
                            end,
                            data.len()
                        );
                        if stream.write_all(header.as_bytes()).await.is_err()
                            || stream.write_all(slice).await.is_err()
                        {
                            break;
                        }
                    }
                });
            }
        });

        let expired_url = format!("http://{addr}/expired/album.iso");
        let fresh_url = format!("http://{addr}/fresh/album.iso");
        let refreshed_calls = Arc::new(AtomicU32::new(0));
        let refreshed_calls_cb = Arc::clone(&refreshed_calls);

        let spec = DownloadFileSpec {
            fs_id: 9002,
            filename: "album.iso".to_string(),
            relative_path: "album.iso".to_string(),
            cloud_path: Some("/apps/HiResDesk/HiResDesk_tmp/t9/album.iso".to_string()),
            dlink: String::new(), // Pure-BDUSS mode: NO OAuth dlink!
            size: total_size as u64,
            md5: None,
            candidate_urls: vec![DownloadCandidate {
                url: expired_url,
                user_agent: BAIDU_DLINK_USER_AGENT.to_string(),
            }],
        };

        let client = Client::builder().no_proxy().build().unwrap();
        let ctrl = Arc::new(TaskControl::new());
        let outcome = download_files_resumable_with_refresh(
            &client,
            tmp.path(),
            &[spec],
            ctrl,
            || async { Err(AppError::BaiduAuthRequired("no oauth".to_string())) },
            || async { Err(AppError::BaiduAuthRequired("no oauth".to_string())) },
            move |_cloud_path| {
                refreshed_calls_cb.fetch_add(1, Ordering::SeqCst);
                let url = fresh_url.clone();
                async move {
                    Ok(vec![DownloadCandidate {
                        url,
                        user_agent: BAIDU_DLINK_USER_AGENT.to_string(),
                    }])
                }
            },
            |_prog| {},
        )
        .await
        .unwrap();

        server_task.abort();

        let DownloadOutcome::Completed(paths) = outcome else {
            panic!("expected DownloadOutcome::Completed");
        };
        assert!(refreshed_calls.load(Ordering::SeqCst) >= 1);
        assert_eq!(fs::read(&paths[0]).unwrap(), *payload);
    }
}
