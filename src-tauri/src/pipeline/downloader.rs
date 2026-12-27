use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::future::Future;
use std::io::{BufWriter, Read, Write};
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
use reqwest::header::{HeaderValue, CONTENT_RANGE, RANGE, USER_AGENT};
use reqwest::{Client, Response, StatusCode};
use serde::{Deserialize, Serialize};
use tokio::sync::Notify;
use tracing::{debug, info, warn};
use url::Url;

use crate::error::{AppError, AppResult};
use crate::pipeline::extractor::sanitize_windows_filename;

/// Mandatory User-Agent required by Baidu Netdisk official `dlink` downloads.
pub const BAIDU_DLINK_USER_AGENT: &str = "pan.baidu.com";

/// Required free disk space multiplier (2.2x total download size to cover archive + extracted audio).
pub const DISK_SPACE_SAFETY_MULTIPLIER_NUM: u128 = 22;
pub const DISK_SPACE_SAFETY_MULTIPLIER_DEN: u128 = 10;

/// Maximum retry attempts per file/segment on transient network/5xx errors.
const MAX_DOWNLOAD_RETRIES: u32 = 6;

/// Progress notification throttle interval (~200ms).
const PROGRESS_EMIT_INTERVAL: Duration = Duration::from_millis(200);

/// Checkpoint flush threshold (4 MiB).
const CHECKPOINT_FLUSH_BYTES: u64 = 4 * 1024 * 1024;

/// Minimum interval (ms) between global `.seg.json` checkpoint disk writes per file.
const SEG_CHECKPOINT_THROTTLE_MS: u64 = 1500;

/// Per-stream RAM write buffer (2 MiB) to minimize disk syscalls at high throughput.
const WRITE_BUFFER_CAPACITY: usize = 2 * 1024 * 1024;

/// Minimum file size (4 MiB) to activate multi-connection parallel HTTP Range segments.
pub const MIN_PARALLEL_FILE_SIZE: u64 = 4 * 1024 * 1024;

/// Total concurrent HTTP/1.1 Range connections budget (64 independent TCP sockets across edge IPs).
pub const PARALLEL_RANGE_WORKERS: usize = 64;

/// Maximum files downloaded concurrently when a task contains multiple tracks/files.
pub const MAX_CONCURRENT_FILES: usize = 3;

/// Default fine-grained segment size (4 MiB) for files 32..=256 MiB.
pub const DEFAULT_SEGMENT_SIZE: u64 = 4 * 1024 * 1024;

/// Minimum remaining bytes (2 MiB) in an active segment before an idle worker steals half of it.
pub const TAIL_STEAL_MIN_REMAINING: u64 = 2 * 1024 * 1024;

/// Straggler killer window & threshold: evict slow edge IPs under 256 KiB/s when a >1.5 MB/s IP exists.
const STRAGGLER_CHECK_INTERVAL: Duration = Duration::from_millis(2500);
const STRAGGLER_MIN_BPS: u64 = 256 * 1024;
const STRAGGLER_FAST_BASELINE_BPS: u64 = 1_500_000;
const CHUNK_READ_TIMEOUT: Duration = Duration::from_secs(12);

/// Maximum HTTP error-body bytes buffered for diagnostic snippets (`4 KiB`).
const MAX_ERROR_SNIPPET_BYTES: usize = 4096;

/// Read a bounded UTF-8 error-body snippet from an unexpected HTTP response.
/// Streams chunks with a 3s per-chunk timeout and stops immediately once `max_bytes`
/// have been accumulated so an unexpected multi-GB body can never exhaust memory.
async fn read_bounded_error_snippet(
    mut resp: Response,
    max_bytes: usize,
    max_chars: usize,
) -> String {
    if max_bytes == 0 || max_chars == 0 {
        return String::new();
    }
    let mut buf = Vec::with_capacity(max_bytes.min(4096));
    while buf.len() < max_bytes {
        let next_chunk = match tokio::time::timeout(Duration::from_secs(3), resp.chunk()).await {
            Ok(Ok(Some(chunk))) => chunk,
            _ => break,
        };
        let remaining = max_bytes - buf.len();
        let take = next_chunk.len().min(remaining);
        buf.extend_from_slice(&next_chunk[..take]);
        if buf.len() >= max_bytes {
            break;
        }
    }
    String::from_utf8_lossy(&buf)
        .chars()
        .take(max_chars)
        .collect()
}

/// 4 MiB threshold above which Baidu Netdisk sliced uploads report a
/// chunk-combined MD5 instead of whole-file MD5.
const BAIDU_SLICE_MD5_THRESHOLD: u64 = 4 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct DownloadCandidate {
    pub url: String,
    pub user_agent: String,
}

#[derive(Debug, Clone)]
pub struct DownloadFileSpec {
    pub fs_id: u64,
    pub filename: String,
    /// Relative path inside the cloud folder (e.g., `Disc1/album.part1.rar` or `album.7z`).
    pub relative_path: String,
    pub dlink: String,
    pub size: u64,
    pub md5: Option<String>,
    pub candidate_urls: Vec<DownloadCandidate>,
}

/// Global cache of IP-pinned HTTP/1.1 direct clients (`.resolve(host, addr)` + `.no_proxy()`)
/// so TLS SNI stays intact while fanning 64 workers across distinct CDN edge IPv4 addresses.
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
        .connect_timeout(Duration::from_secs(6))
        .read_timeout(Duration::from_secs(20))
        .pool_max_idle_per_host(16)
        .redirect(reqwest::redirect::Policy::limited(6))
        .resolve(host, addr)
        .build()
        .ok()?;
    if let Ok(mut guard) = PINNED_EDGE_CLIENTS.write() {
        if guard.len() > 256 {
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

    /// Pick the best enabled edge endpoint with an RAII active-count guard:
    /// 1. Prefer enabled unprobed endpoints (`ewma_bps == 0 && active < 2`), lowest `active` first.
    /// 2. Else pick enabled endpoint maximizing `ewma_bps.max(64 * 1024) / (active as u64 + 1)`.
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

                let mut items = Vec::with_capacity(v4_addrs.len());
                for addr in v4_addrs {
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

    let per_group_cap = if resolved_groups.len() <= 1 { 20 } else { 14 };
    let mut endpoints: Vec<Arc<EdgeEndpoint>> = Vec::new();
    for group in resolved_groups {
        for (host, addr, url, user_agent, client) in group.into_iter().take(per_group_cap) {
            if endpoints.len() >= 20 {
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
        if endpoints.len() >= 20 {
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
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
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

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SegmentedCheckpoint {
    pub fs_id: u64,
    pub total_size: u64,
    pub segments: Vec<SegmentState>,
    pub updated_at: String,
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

    pub fn cancelled_flag(&self) -> &AtomicBool {
        &self.cancelled
    }

    pub fn notified(&self) -> tokio::sync::futures::Notified<'_> {
        self.notify.notified()
    }
}

/// Internal per-batch abort flag used to stop sibling concurrent file downloads immediately
/// if one file fails fatally.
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

/// Query free disk space available to the current user at `target_dir` using
/// Windows `GetDiskFreeSpaceExW`. Walks up ancestor directories until an
/// existing path is found.
#[cfg(windows)]
pub fn get_available_disk_space(target_dir: &Path) -> AppResult<u64> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;

    let mut probe = target_dir.to_path_buf();
    while !probe.exists() {
        match probe.parent() {
            Some(parent) if parent != probe => probe = parent.to_path_buf(),
            _ => break,
        }
    }

    if !probe.exists() {
        probe = std::env::current_dir().unwrap_or_else(|_| PathBuf::from(r"C:\"));
    }

    let wide: Vec<u16> = OsStr::new(probe.as_os_str())
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();

    let mut free_bytes_available: u64 = 0;
    let mut total_bytes: u64 = 0;
    let mut total_free_bytes: u64 = 0;

    let ok = unsafe {
        GetDiskFreeSpaceExW(
            wide.as_ptr(),
            &mut free_bytes_available,
            &mut total_bytes,
            &mut total_free_bytes,
        )
    };

    if ok == 0 {
        return Err(AppError::Io(std::io::Error::last_os_error().to_string()));
    }

    Ok(free_bytes_available)
}

#[cfg(not(windows))]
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

/// Stream-compute the lowercase hex MD5 of a file using a 512 KiB buffer.
pub fn compute_file_md5(path: &Path) -> AppResult<String> {
    let mut file = File::open(path)?;
    let mut hasher = Md5::new();
    let mut buf = vec![0u8; 512 * 1024];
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
    if let Ok(json) = serde_json::to_string(cp) {
        let _ = fs::write(meta_path, json);
    }
}

fn write_seg_checkpoint(seg_path: &Path, cp: &SegmentedCheckpoint) {
    if let Ok(json) = serde_json::to_string(cp) {
        let _ = fs::write(seg_path, json);
    }
}

fn load_seg_checkpoint(seg_path: &Path, fs_id: u64, total_size: u64) -> Option<Vec<SegmentState>> {
    let raw = fs::read_to_string(seg_path).ok()?;
    let parsed: SegmentedCheckpoint = serde_json::from_str(&raw).ok()?;
    if parsed.fs_id != fs_id || parsed.total_size != total_size || parsed.segments.is_empty() {
        return None;
    }
    Some(parsed.segments)
}

/// Partition `total_size` into fine-grained HTTP Range segments:
/// - `> 256 MiB`: 8 MiB segments (saturate 64 gigabit edge workers with low overhead)
/// - `32..=256 MiB`: 4 MiB segments (high parallelism + fast tail work-stealing)
/// - `<= 32 MiB`: `(total_size / 16).max(512 KiB)` balanced segments
pub fn build_segments(total_size: u64) -> Vec<SegmentState> {
    if total_size == 0 {
        return Vec::new();
    }

    let chunk_size: u64 = if total_size > 256 * 1024 * 1024 {
        8 * 1024 * 1024
    } else if total_size > 32 * 1024 * 1024 {
        DEFAULT_SEGMENT_SIZE
    } else {
        (total_size / 16).max(512 * 1024)
    };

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

fn is_ignored_temp_file_cleanup(final_path: &Path) {
    let _ = fs::remove_file(meta_path_for(final_path));
    let _ = fs::remove_file(seg_path_for(final_path));
}

fn cleanup_cancelled_partial_files(
    part_path: &Path,
    seg_path: Option<&Path>,
    meta_path: Option<&Path>,
) {
    let _ = fs::remove_file(part_path);
    if let Some(p) = seg_path {
        let _ = fs::remove_file(p);
    }
    if let Some(p) = meta_path {
        let _ = fs::remove_file(p);
    }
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

/// High-speed resumable Baidu `dlink` download engine:
/// - Pre-flight 2.2x Windows disk space check
/// - Mandatory `User-Agent: pan.baidu.com`
/// - Edge CDN URL caching & Keep-Alive reuse (resolves 302 once per file, auto-refreshes on 401/403/410)
/// - Up to 12 independent HTTP/1.1 Range connections + 1 MiB positioned write buffers + dynamic tail work-stealing
/// - Multi-file parallel downloading (up to 3 files concurrently when `files.len() > 1`, total budget <= 12 sockets)
/// - Full `.part` + `.seg.json` / `.meta.json` checkpoint resume across Pause / App Restart
pub async fn download_files_resumable<GetTok, GetTokFut, RefTok, RefTokFut, ProgCb>(
    client: &Client,
    work_dir: &Path,
    files: &[DownloadFileSpec],
    control: Arc<TaskControl>,
    get_token: GetTok,
    refresh_token: RefTok,
    mut on_progress: ProgCb,
) -> AppResult<DownloadOutcome>
where
    GetTok: Fn() -> GetTokFut,
    GetTokFut: Future<Output = AppResult<String>>,
    RefTok: Fn() -> RefTokFut,
    RefTokFut: Future<Output = AppResult<String>>,
    ProgCb: FnMut(DownloadProgress),
{
    fs::create_dir_all(work_dir)?;

    let total_bytes: u64 = files.iter().map(|f| f.size).sum();

    let mut existing_bytes: u64 = 0;
    let mut completed_slots: Vec<Option<PathBuf>> = vec![None; files.len()];
    let mut pending_items: Vec<(usize, DownloadFileSpec, PathBuf, PathBuf, PathBuf, u64)> =
        Vec::new();

    for (idx, spec) in files.iter().enumerate() {
        let final_path = resolve_safe_relative_path(work_dir, spec);
        if let Some(parent) = final_path.parent() {
            fs::create_dir_all(parent)?;
        }
        let part_path = part_path_for(&final_path);
        let seg_path = seg_path_for(&final_path);

        if final_path.is_file()
            && verify_downloaded_file(&final_path, spec.size, spec.md5.as_deref(), false).is_ok()
        {
            let fsize = fs::metadata(&final_path)
                .map(|m| m.len())
                .unwrap_or(spec.size);
            existing_bytes = existing_bytes.saturating_add(fsize);
            completed_slots[idx] = Some(final_path);
            continue;
        }

        let initial_part_bytes = if part_path.is_file() {
            if let Some(segs) = load_seg_checkpoint(&seg_path, spec.fs_id, spec.size) {
                segs.iter().map(SegmentState::downloaded).sum()
            } else {
                fs::metadata(&part_path).map(|m| m.len()).unwrap_or(0)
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
    check_disk_space_for_download(work_dir, needed_base)?;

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

    // Immediate 0ms initial progress notification before TLS handshakes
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

    // Allocate per-file Range workers within the 64-socket global budget
    let file_concurrency = pending_items.len().min(MAX_CONCURRENT_FILES).max(1);
    let workers_per_file = if file_concurrency == 1 {
        PARALLEL_RANGE_WORKERS
    } else {
        (PARALLEL_RANGE_WORKERS / file_concurrency).max(8)
    };

    let overall_live_bytes = Arc::new(AtomicU64::new(existing_bytes));
    let first_byte_flag = Arc::new(AtomicBool::new(false));
    let first_byte_notify = Arc::new(Notify::new());
    let active_names: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let all_done = Arc::new(AtomicBool::new(false));
    let all_done_notify = Arc::new(Notify::new());
    let batch_abort = Arc::new(BatchAbort::default());

    let get_tok_ref = &get_token;
    let ref_tok_ref = &refresh_token;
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
                        cleanup_cancelled_partial_files(
                            &part_path,
                            Some(&seg_path),
                            Some(&meta_path_for(&final_path)),
                        );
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
}

enum LinearFileResult {
    Completed,
    Paused,
    Cancelled,
    AbortedBySibling,
}

#[allow(clippy::too_many_arguments)]
async fn download_one_file<GetTok, GetTokFut, RefTok, RefTokFut>(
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
) -> AppResult<SingleFileOutcome>
where
    GetTok: Fn() -> GetTokFut,
    GetTokFut: Future<Output = AppResult<String>>,
    RefTok: Fn() -> RefTokFut,
    RefTokFut: Future<Output = AppResult<String>>,
{
    let has_legacy_linear_part = part_path.is_file() && !seg_path.is_file();
    let can_try_parallel = spec.size >= MIN_PARALLEL_FILE_SIZE && !has_legacy_linear_part;

    if can_try_parallel {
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
            ParallelFileResult::FallbackLinear(initial_resp, tok) => {
                match download_single_file_linear(
                    client,
                    spec,
                    final_path,
                    part_path,
                    initial_counted_bytes,
                    control,
                    abort,
                    overall_live_bytes,
                    first_byte_flag,
                    first_byte_notify,
                    get_token,
                    refresh_token,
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

    match download_single_file_linear(
        client,
        spec,
        final_path,
        part_path,
        initial_counted_bytes,
        control,
        abort,
        overall_live_bytes,
        first_byte_flag,
        first_byte_notify,
        get_token,
        refresh_token,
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
    current: AtomicU64,
    end: AtomicU64,
    finished: AtomicBool,
}

impl SegmentAtomics {
    fn new(current: u64, end: u64, finished: bool) -> Self {
        Self {
            current: AtomicU64::new(current),
            end: AtomicU64::new(end),
            finished: AtomicBool::new(finished),
        }
    }
}

struct WorkQueue {
    segments: Vec<SegmentState>,
    claimed: Vec<bool>,
    atomics: Vec<Arc<SegmentAtomics>>,
    probe_idx: usize,
    probe_resp: Option<Response>,
}

impl WorkQueue {
    fn snapshot_segments(&self) -> Vec<SegmentState> {
        self.segments
            .iter()
            .enumerate()
            .map(|(i, s)| SegmentState {
                start: s.start,
                end: self.atomics[i].end.load(Ordering::Acquire),
                current: self.atomics[i].current.load(Ordering::Acquire),
            })
            .collect()
    }

    /// Claim the next unclaimed segment, or dynamically split (steal) the back half of
    /// the largest active in-flight segment with `>= TAIL_STEAL_MIN_REMAINING` (4 MiB) left.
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

        // Dynamic tail work-stealing: find the active segment with the most remaining bytes >= 4 MiB
        let mut best: Option<(usize, u64, u64, u64)> = None;
        for i in 0..self.segments.len() {
            if !self.claimed[i] || self.atomics[i].finished.load(Ordering::Acquire) {
                continue;
            }
            let cur = self.atomics[i].current.load(Ordering::Acquire);
            let end = self.atomics[i].end.load(Ordering::Acquire);
            let remaining = end.saturating_add(1).saturating_sub(cur);
            if remaining >= TAIL_STEAL_MIN_REMAINING {
                if best.map(|(_, r, _, _)| remaining > r).unwrap_or(true) {
                    best = Some((i, remaining, cur, end));
                }
            }
        }

        let (victim_idx, remaining, _cur, old_end) = best?;
        let steal_len = remaining / 2;
        let new_victim_end = old_end - steal_len;
        let stolen_start = new_victim_end + 1;

        // Shrink victim's end atomically BEFORE spawning the stolen tail segment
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
            victim_idx,
            new_victim_end,
            new_idx,
            stolen_start,
            old_end,
            steal_len
        );

        Some((new_idx, new_seg, new_atom, None))
    }
}

#[allow(clippy::too_many_arguments)]
async fn download_single_file_parallel<GetTok, GetTokFut, RefTok, RefTokFut>(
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
) -> AppResult<ParallelFileResult>
where
    GetTok: Fn() -> GetTokFut,
    GetTokFut: Future<Output = AppResult<String>>,
    RefTok: Fn() -> RefTokFut,
    RefTokFut: Future<Output = AppResult<String>>,
{
    let meta_path = meta_path_for(final_path);
    if control.is_cancelled() {
        cleanup_cancelled_partial_files(part_path, Some(seg_path), Some(&meta_path));
        return Ok(ParallelFileResult::Cancelled);
    }

    let initial_segments = if part_path.is_file() {
        load_seg_checkpoint(seg_path, spec.fs_id, spec.size)
            .unwrap_or_else(|| build_segments(spec.size))
    } else {
        build_segments(spec.size)
    };

    if part_path.is_file() && initial_segments.iter().all(SegmentState::is_done) {
        if final_path.exists() {
            let _ = fs::remove_file(final_path);
        }
        fs::rename(part_path, final_path)?;
        is_ignored_temp_file_cleanup(final_path);
        verify_downloaded_file(final_path, spec.size, spec.md5.as_deref(), false)?;
        return Ok(ParallelFileResult::Completed);
    }

    let first_pending_idx = initial_segments
        .iter()
        .position(|s| !s.is_done())
        .unwrap_or(0);
    let probe_seg = &initial_segments[first_pending_idx];

    // Step 1: Build the multi-edge-IP endpoint pool.
    // - If `spec.candidate_urls` is populated (SVIP multi-host P2SP or multi-CDN test), expand IPv4
    //   edge IPs immediately with zero blocking dlink probe!
    // - Otherwise (legacy dlink-only path), probe `spec.dlink` once to verify 206 Range support
    //   (preserving 200 OK linear fallback & 401 refresh) and wrap the resolved CDN URL in the pool.
    let mut initial_token: Option<String> = None;
    let mut probe_response: Option<Response> = None;

    let initial_endpoints = if !spec.candidate_urls.is_empty() {
        build_edge_endpoints(&spec.candidate_urls, client).await
    } else {
        Vec::new()
    };

    let edge_endpoints = if !initial_endpoints.is_empty() {
        initial_endpoints
    } else {
        let mut token = get_token().await?;
        let mut refreshed_401 = false;
        let mut probe_attempt = 0u32;

        let probed_resp = loop {
            if control.is_cancelled() {
                cleanup_cancelled_partial_files(part_path, Some(seg_path), Some(&meta_path));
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
                    if control.is_cancelled() {
                        cleanup_cancelled_partial_files(part_path, Some(seg_path), Some(&meta_path));
                        return Ok(ParallelFileResult::Cancelled);
                    }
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
            if status == StatusCode::UNAUTHORIZED && !refreshed_401 {
                info!(
                    "Parallel probe received 401 for {}, refreshing Baidu access_token",
                    spec.filename
                );
                token = refresh_token().await?;
                refreshed_401 = true;
                continue;
            }
            if status == StatusCode::UNAUTHORIZED {
                return Err(AppError::BaiduAuthRequired(
                    "百度网盘授权已过期，请重新授权".to_string(),
                ));
            }
            if status == StatusCode::OK && probe_seg.current == 0 {
                debug!(
                    "Server returned 200 OK instead of 206 for {}, falling back to buffered stream",
                    spec.filename
                );
                let _ = fs::remove_file(seg_path);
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
                let snippet =
                    read_bounded_error_snippet(resp, MAX_ERROR_SNIPPET_BYTES, 200).await;
                return Err(AppError::Network(format!(
                    "下载 {} 响应异常 (HTTP {}): {}",
                    spec.filename, status, snippet
                )));
            }

            let _ = resp.headers().get(CONTENT_RANGE);
            break resp;
        };

        let resolved_url = probed_resp.url().to_string();
        debug!(
            "Cached resolved CDN URL for {} ({})",
            spec.filename,
            resolved_url.split('?').next().unwrap_or(&resolved_url)
        );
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

    // Step 2: Open / pre-allocate `.part` file for lock-free positioned concurrent writes
    let file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .open(part_path)?;
    if file.metadata().map(|m| m.len()).unwrap_or(0) != spec.size {
        file.set_len(spec.size)?;
    }
    let shared_file = Arc::new(file);

    let pending_count = initial_segments.iter().filter(|s| !s.is_done()).count();
    let max_stealable_total: u64 = initial_segments
        .iter()
        .filter(|s| !s.is_done())
        .map(|s| s.end.saturating_add(1).saturating_sub(s.current))
        .sum();
    // Spawn enough workers to saturate pending segments AND perform dynamic tail work-stealing
    let effective_demand = pending_count
        .max((max_stealable_total / (TAIL_STEAL_MIN_REMAINING / 2)).max(1) as usize);
    let worker_count = max_workers.min(effective_demand).max(1);

    info!(
        "Starting {}-worker HTTP/1.1 multi-edge-IP download for {} ({} bytes, {} segments, {} edge endpoints)",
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
    let local_abort = Arc::new(BatchAbort::default());
    let file_started = Instant::now();
    let last_seg_flush_ms = Arc::new(AtomicU64::new(0));

    let mut worker_futs = Vec::with_capacity(worker_count);
    for _worker_id in 0..worker_count {
        let file_w = Arc::clone(&shared_file);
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

        worker_futs.push(async move {
            let mut write_buf: Vec<u8> = Vec::with_capacity(WRITE_BUFFER_CAPACITY);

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

                    let (mut resp, active_guard): (Response, Option<ActiveEndpointGuard>) =
                        if let Some(r) = pre_resp.take() {
                            (r, pool_w.pick_endpoint())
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
                                        (r, Some(ep_guard))
                                    }
                                    Ok(r) => {
                                        let status_code = r.status();
                                        drop(r);
                                        drop(ep_guard);
                                        if status_code == StatusCode::UNAUTHORIZED {
                                            saw_401 = true;
                                        }
                                        ep.mark_disabled(&format!("HTTP {status_code}"));
                                        if !pool_w.all_disabled() && node_switches < 64 {
                                            node_switches += 1;
                                            continue 'seg_retry;
                                        }
                                        // All endpoints disabled -> fall through to serialized recovery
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
                                        if !spec.dlink.is_empty() {
                                            let cur_tok = if saw_401 {
                                                match refresh_token().await {
                                                    Ok(new_tok) => {
                                                        *tok_w.write().await = Some(new_tok.clone());
                                                        saw_401 = false;
                                                        Some(new_tok)
                                                    }
                                                    Err(e) => break 'seg_retry Err(e),
                                                }
                                            } else {
                                                let existing = tok_w.read().await.clone();
                                                match existing {
                                                    Some(t) => Some(t),
                                                    None => match get_token().await {
                                                        Ok(t) => {
                                                            *tok_w.write().await = Some(t.clone());
                                                            Some(t)
                                                        }
                                                        Err(e) => {
                                                            warn!("Fallback get_token failed: {e}");
                                                            None
                                                        }
                                                    },
                                                }
                                            };
                                            if let Some(tok_str) = cur_tok {
                                                let fresh_end = seg_atomics.end.load(Ordering::Acquire);
                                                if seg_current > fresh_end {
                                                    break 'seg_retry Ok(());
                                                }
                                                let fresh_dlink = build_dlink_url(&spec.dlink, &tok_str);
                                                let fresh_range = format!("bytes={seg_current}-{fresh_end}");
                                                let re_req = client
                                                    .get(&fresh_dlink)
                                                    .header(
                                                        USER_AGENT,
                                                        HeaderValue::from_static(BAIDU_DLINK_USER_AGENT),
                                                    )
                                                    .header(RANGE, fresh_range);
                                                let re_res = tokio::select! {
                                                    rr = re_req.send() => rr,
                                                    _ = ctrl_w.notified() => { break 'seg_retry Ok(()); }
                                                    _ = batch_abort_w.notified() => { break 'seg_retry Ok(()); }
                                                    _ = local_abort_w.notified() => { break 'seg_retry Ok(()); }
                                                };
                                                if let Ok(rr) = re_res {
                                                    if rr.status() == StatusCode::PARTIAL_CONTENT {
                                                        let new_cdn_url = rr.url().to_string();
                                                        let new_eps = build_edge_endpoints(
                                                            &[DownloadCandidate {
                                                                url: new_cdn_url,
                                                                user_agent: BAIDU_DLINK_USER_AGENT.to_string(),
                                                            }],
                                                            client,
                                                        )
                                                        .await;
                                                        pool_w.replace_endpoints(new_eps);
                                                        info!(
                                                            "Refreshed fallback CDN URL for {} after all edge nodes disabled (HTTP {})",
                                                            spec.filename, status_code
                                                        );
                                                        let g = pool_w.pick_endpoint();
                                                        (rr, g)
                                                    } else {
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
                                                } else {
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
                                            } else {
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
                                        } else {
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
                                    Err(e) => {
                                        drop(ep_guard);
                                        ep.mark_disabled(&format!("connect/send error: {e}"));
                                        if !pool_w.all_disabled() && node_switches < 64 {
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
                                // All endpoints were already disabled when picking -> serialize recovery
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
                                if !spec.dlink.is_empty() {
                                    let cur_tok = {
                                        let existing = tok_w.read().await.clone();
                                        match existing {
                                            Some(t) => Some(t),
                                            None => get_token().await.ok().inspect(|t| {
                                                if let Ok(mut w) = tok_w.try_write() {
                                                    *w = Some(t.clone());
                                                }
                                            }),
                                        }
                                    };
                                    if let Some(tok_str) = cur_tok {
                                        let fresh_end = seg_atomics.end.load(Ordering::Acquire);
                                        if seg_current > fresh_end {
                                            break 'seg_retry Ok(());
                                        }
                                        let fresh_dlink = build_dlink_url(&spec.dlink, &tok_str);
                                        let fresh_range = format!("bytes={seg_current}-{fresh_end}");
                                        let re_req = client
                                            .get(&fresh_dlink)
                                            .header(
                                                USER_AGENT,
                                                HeaderValue::from_static(BAIDU_DLINK_USER_AGENT),
                                            )
                                            .header(RANGE, fresh_range);
                                        let re_res = tokio::select! {
                                            rr = re_req.send() => rr,
                                            _ = ctrl_w.notified() => { break 'seg_retry Ok(()); }
                                            _ = batch_abort_w.notified() => { break 'seg_retry Ok(()); }
                                            _ = local_abort_w.notified() => { break 'seg_retry Ok(()); }
                                        };
                                        if let Ok(rr) = re_res {
                                            if rr.status() == StatusCode::PARTIAL_CONTENT {
                                                let new_cdn_url = rr.url().to_string();
                                                let new_eps = build_edge_endpoints(
                                                    &[DownloadCandidate {
                                                        url: new_cdn_url,
                                                        user_agent: BAIDU_DLINK_USER_AGENT.to_string(),
                                                    }],
                                                    client,
                                                )
                                                .await;
                                                pool_w.replace_endpoints(new_eps);
                                                let g = pool_w.pick_endpoint();
                                                (rr, g)
                                            } else {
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
                                        } else {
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
                                    } else {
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
                                } else {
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
                        };

                    write_buf.clear();
                    let mut buf_start_offset = seg_current;
                    let mut bytes_since_seg_save = 0u64;
                    let mut stream_failed: Option<String> = None;
                    let mut evicted_slow = false;
                    let mut chunk_timed_out = false;
                    let stream_started = Instant::now();
                    let mut stream_bytes = 0u64;
                    let mut window_started = Instant::now();
                    let mut window_bytes = 0u64;

                    loop {
                        let ctrl_notified = ctrl_w.notified();
                        tokio::pin!(ctrl_notified);
                        let _ = ctrl_notified.as_mut().enable();

                        if ctrl_w.is_cancelled()
                            || ctrl_w.is_paused()
                            || batch_abort_w.is_aborted()
                            || local_abort_w.is_aborted()
                        {
                            break;
                        }

                        if seg_current > seg_atomics.end.load(Ordering::Acquire) {
                            break;
                        }

                        let chunk_res = tokio::select! {
                            res = tokio::time::timeout(CHUNK_READ_TIMEOUT, resp.chunk()) => {
                                match res {
                                    Ok(c) => c,
                                    Err(_) => {
                                        chunk_timed_out = true;
                                        stream_failed = Some("读取数据超时 (12s)".to_string());
                                        break;
                                    }
                                }
                            }
                            _ = &mut ctrl_notified => { break; }
                            _ = batch_abort_w.notified() => { break; }
                            _ = local_abort_w.notified() => { break; }
                        };

                        match chunk_res {
                            Ok(Some(chunk)) => {
                                // Process in <= 256 KiB sub-slices checking atomic `end` so a tail steal
                                // shrinking `end` can never collide with an oversized chunk.
                                let mut offset_in_chunk = 0usize;
                                let mut hit_end = false;
                                let mut added_this_chunk = 0u64;
                                while offset_in_chunk < chunk.len() {
                                    let live_end = seg_atomics.end.load(Ordering::Acquire);
                                    let remaining_in_seg = live_end
                                        .saturating_add(1)
                                        .saturating_sub(seg_current)
                                        as usize;
                                    if remaining_in_seg == 0 {
                                        hit_end = true;
                                        break;
                                    }
                                    let sub_len = (chunk.len() - offset_in_chunk)
                                        .min(256 * 1024)
                                        .min(remaining_in_seg);
                                    let slice = &chunk[offset_in_chunk..offset_in_chunk + sub_len];
                                    offset_in_chunk += sub_len;

                                    if write_buf.len() + slice.len() > WRITE_BUFFER_CAPACITY
                                        && !write_buf.is_empty()
                                    {
                                        if let Err(io_err) =
                                            write_all_at(&file_w, &write_buf, buf_start_offset)
                                        {
                                            break 'seg_retry Err(AppError::Io(io_err.to_string()));
                                        }
                                        buf_start_offset += write_buf.len() as u64;
                                        write_buf.clear();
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
                                            if let Err(io_err) =
                                                write_all_at(&file_w, &write_buf, buf_start_offset)
                                            {
                                                break 'seg_retry Err(AppError::Io(
                                                    io_err.to_string(),
                                                ));
                                            }
                                            buf_start_offset += write_buf.len() as u64;
                                            write_buf.clear();
                                        }
                                        let now_ms = file_started.elapsed().as_millis() as u64;
                                        let prev_ms = last_flush_w.load(Ordering::Relaxed);
                                        if !ctrl_w.is_cancelled()
                                            && now_ms.saturating_sub(prev_ms)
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
                                            if let Ok(q) = queue_w.lock() {
                                                let snap = SegmentedCheckpoint {
                                                    fs_id: spec.fs_id,
                                                    total_size: spec.size,
                                                    segments: q.snapshot_segments(),
                                                    updated_at: Utc::now().to_rfc3339(),
                                                };
                                                drop(q);
                                                if !ctrl_w.is_cancelled() {
                                                    write_seg_checkpoint(seg_path, &snap);
                                                }
                                            }
                                        }
                                        bytes_since_seg_save = 0;
                                    }

                                    if seg_current > seg_atomics.end.load(Ordering::Acquire) {
                                        hit_end = true;
                                        break;
                                    }
                                }

                                stream_bytes += added_this_chunk;
                                window_bytes += added_this_chunk;

                                if hit_end {
                                    break;
                                }

                                // Straggler killer: check window throughput every 2.5s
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
                                                "Straggler killer: evicting slow edge #{} ({} {:?}) at {} KB/s (best={} KB/s)",
                                                ep.id,
                                                ep.host,
                                                ep.addr,
                                                win_bps / 1024,
                                                pool_w.best_ewma_bps() / 1024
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
                            Ok(None) => {
                                break;
                            }
                            Err(e) => {
                                stream_failed = Some(e.to_string());
                                break;
                            }
                        }
                    }

                    // Drop stream & record final segment EWMA before releasing endpoint slot
                    drop(resp);
                    if !evicted_slow && !chunk_timed_out && stream_failed.is_none() && stream_bytes > 0 {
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

                    // Flush remaining buffered bytes for this segment
                    if !write_buf.is_empty() {
                        if let Err(io_err) = write_all_at(&file_w, &write_buf, buf_start_offset) {
                            break 'seg_retry Err(AppError::Io(io_err.to_string()));
                        }
                        write_buf.clear();
                    }

                    let final_end = seg_atomics.end.load(Ordering::Acquire);
                    if let Ok(mut q) = queue_w.lock() {
                        q.segments[seg_idx].current = seg_current;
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

                    // Evicted slow IP or single-node timeout/error while healthy endpoints remain ->
                    // retry immediately from `seg_current` on a fast edge IP!
                    if (evicted_slow || chunk_timed_out || stream_failed.is_some())
                        && !pool_w.all_disabled()
                        && node_switches < 64
                    {
                        node_switches += 1;
                        continue 'seg_retry;
                    }

                    // Premature EOF or all-node stream error -> retry from updated `seg_current`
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

    join_all(worker_futs).await;

    if !control.is_cancelled() {
        let _ = shared_file.sync_data();
    }
    drop(shared_file);

    if control.is_cancelled() {
        cleanup_cancelled_partial_files(part_path, Some(seg_path), Some(&meta_path));
        return Ok(ParallelFileResult::Cancelled);
    }

    let save_current_seg_state = || {
        if let Ok(q) = queue.lock() {
            let snap = SegmentedCheckpoint {
                fs_id: spec.fs_id,
                total_size: spec.size,
                segments: q.snapshot_segments(),
                updated_at: Utc::now().to_rfc3339(),
            };
            write_seg_checkpoint(seg_path, &snap);
        }
    };

    if control.is_paused() {
        save_current_seg_state();
        return Ok(ParallelFileResult::Paused);
    }
    if let Some(err) = worker_err.lock().ok().and_then(|mut g| g.take()) {
        save_current_seg_state();
        return Err(err);
    }
    if abort.is_aborted() {
        save_current_seg_state();
        return Ok(ParallelFileResult::AbortedBySibling);
    }

    let all_done = queue
        .lock()
        .map(|q| q.snapshot_segments().iter().all(SegmentState::is_done))
        .unwrap_or(false);
    if !all_done {
        save_current_seg_state();
        return Err(AppError::Network(format!(
            "文件 {} 部分分块未完成，点击重试即可续传",
            spec.filename
        )));
    }

    if final_path.exists() {
        let _ = fs::remove_file(final_path);
    }
    fs::rename(part_path, final_path)?;
    is_ignored_temp_file_cleanup(final_path);
    verify_downloaded_file(final_path, spec.size, spec.md5.as_deref(), false)?;

    Ok(ParallelFileResult::Completed)
}

#[allow(clippy::too_many_arguments)]
async fn download_single_file_linear<GetTok, GetTokFut, RefTok, RefTokFut>(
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
    mut pre_opened: Option<(Response, String)>,
) -> AppResult<LinearFileResult>
where
    GetTok: Fn() -> GetTokFut,
    GetTokFut: Future<Output = AppResult<String>>,
    RefTok: Fn() -> RefTokFut,
    RefTokFut: Future<Output = AppResult<String>>,
{
    let meta_path = meta_path_for(final_path);
    let seg_path = seg_path_for(final_path);
    let mut token: Option<String> = pre_opened.as_ref().map(|(_, t)| t.clone());
    let mut refreshed_on_401 = false;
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
            cleanup_cancelled_partial_files(part_path, Some(&seg_path), Some(&meta_path));
            return Ok(LinearFileResult::Cancelled);
        }
        if control.is_paused() {
            return Ok(LinearFileResult::Paused);
        }
        if abort.is_aborted() {
            return Ok(LinearFileResult::AbortedBySibling);
        }

        let mut current_offset = if pre_opened.is_some() {
            0
        } else if part_path.is_file() {
            fs::metadata(part_path).map(|m| m.len()).unwrap_or(0)
        } else {
            0
        };

        if spec.size > 0 && current_offset > spec.size {
            let _ = fs::remove_file(part_path);
            current_offset = 0;
        }
        adjust_live_bytes(&mut counted_for_file, current_offset);

        if spec.size > 0 && current_offset == spec.size && pre_opened.is_none() {
            if final_path.exists() {
                let _ = fs::remove_file(final_path);
            }
            fs::rename(part_path, final_path)?;
            is_ignored_temp_file_cleanup(final_path);
            verify_downloaded_file(final_path, spec.size, spec.md5.as_deref(), false)?;
            return Ok(LinearFileResult::Completed);
        }

        let mut using_candidate = false;
        let mut response = if let Some((resp, _)) = pre_opened.take() {
            resp
        } else {
            let (url, ua) = if let Some(cand) = spec.candidate_urls.get(candidate_idx) {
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
                    if control.is_cancelled() {
                        cleanup_cancelled_partial_files(part_path, Some(&seg_path), Some(&meta_path));
                        return Ok(LinearFileResult::Cancelled);
                    }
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
                            if control.is_cancelled() {
                                cleanup_cancelled_partial_files(part_path, Some(&seg_path), Some(&meta_path));
                                return Ok(LinearFileResult::Cancelled);
                            }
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
            debug!(
                "Linear SVIP candidate #{} returned HTTP {} for {}, trying next candidate/dlink",
                candidate_idx, status, spec.filename
            );
            candidate_idx += 1;
            continue;
        }

        if status == StatusCode::UNAUTHORIZED {
            if !refreshed_on_401 {
                info!(
                    "Received HTTP 401 for {}, auto-refreshing Baidu access_token",
                    spec.filename
                );
                token = Some(refresh_token().await?);
                refreshed_on_401 = true;
                continue;
            }
            return Err(AppError::BaiduAuthRequired(
                "百度网盘授权已过期，请重新授权".to_string(),
            ));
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
                    if control.is_cancelled() {
                        cleanup_cancelled_partial_files(part_path, Some(&seg_path), Some(&meta_path));
                        return Ok(LinearFileResult::Cancelled);
                    }
                    if control.is_paused() { return Ok(LinearFileResult::Paused); }
                }
                _ = abort.notified() => {
                    return Ok(LinearFileResult::AbortedBySibling);
                }
            }
            continue;
        }

        if !status.is_success() {
            let snippet =
                read_bounded_error_snippet(response, MAX_ERROR_SNIPPET_BYTES, 240).await;
            return Err(AppError::Network(format!(
                "下载 {} 失败 (HTTP {}): {}",
                spec.filename, status, snippet
            )));
        }

        let etag = response
            .headers()
            .get(reqwest::header::ETAG)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);

        let raw_file = if status == StatusCode::PARTIAL_CONTENT && current_offset > 0 {
            OpenOptions::new()
                .create(true)
                .append(true)
                .open(part_path)?
        } else {
            current_offset = 0;
            adjust_live_bytes(&mut counted_for_file, 0);
            OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .open(part_path)?
        };
        let mut file = BufWriter::with_capacity(WRITE_BUFFER_CAPACITY, raw_file);

        let mut bytes_since_checkpoint: u64 = 0;
        let mut stream_err: Option<reqwest::Error> = None;

        loop {
            let ctrl_notified = control.notified();
            tokio::pin!(ctrl_notified);
            let _ = ctrl_notified.as_mut().enable();

            if control.is_cancelled() {
                drop(file);
                cleanup_cancelled_partial_files(part_path, Some(&seg_path), Some(&meta_path));
                return Ok(LinearFileResult::Cancelled);
            }
            if control.is_paused() {
                let _ = file.flush();
                write_checkpoint(
                    &meta_path,
                    &DownloadCheckpoint {
                        fs_id: spec.fs_id,
                        filename: spec.filename.clone(),
                        total_size: spec.size,
                        downloaded_bytes: current_offset,
                        expected_md5: spec.md5.clone(),
                        etag: etag.clone(),
                        updated_at: Utc::now().to_rfc3339(),
                    },
                );
                return Ok(LinearFileResult::Paused);
            }
            if abort.is_aborted() {
                let _ = file.flush();
                write_checkpoint(
                    &meta_path,
                    &DownloadCheckpoint {
                        fs_id: spec.fs_id,
                        filename: spec.filename.clone(),
                        total_size: spec.size,
                        downloaded_bytes: current_offset,
                        expected_md5: spec.md5.clone(),
                        etag: etag.clone(),
                        updated_at: Utc::now().to_rfc3339(),
                    },
                );
                return Ok(LinearFileResult::AbortedBySibling);
            }

            let next_chunk = tokio::select! {
                c = response.chunk() => c,
                _ = &mut ctrl_notified => {
                    if control.is_cancelled() {
                        drop(file);
                        cleanup_cancelled_partial_files(part_path, Some(&seg_path), Some(&meta_path));
                        return Ok(LinearFileResult::Cancelled);
                    }
                    let _ = file.flush();
                    write_checkpoint(
                        &meta_path,
                        &DownloadCheckpoint {
                            fs_id: spec.fs_id,
                            filename: spec.filename.clone(),
                            total_size: spec.size,
                            downloaded_bytes: current_offset,
                            expected_md5: spec.md5.clone(),
                            etag: etag.clone(),
                            updated_at: Utc::now().to_rfc3339(),
                        },
                    );
                    if control.is_paused() { return Ok(LinearFileResult::Paused); }
                    continue;
                }
                _ = abort.notified() => {
                    let _ = file.flush();
                    write_checkpoint(
                        &meta_path,
                        &DownloadCheckpoint {
                            fs_id: spec.fs_id,
                            filename: spec.filename.clone(),
                            total_size: spec.size,
                            downloaded_bytes: current_offset,
                            expected_md5: spec.md5.clone(),
                            etag: etag.clone(),
                            updated_at: Utc::now().to_rfc3339(),
                        },
                    );
                    return Ok(LinearFileResult::AbortedBySibling);
                }
            };

            match next_chunk {
                Ok(Some(chunk)) => {
                    file.write_all(&chunk)?;
                    let len = chunk.len() as u64;
                    current_offset = current_offset.saturating_add(len);
                    adjust_live_bytes(&mut counted_for_file, current_offset);
                    bytes_since_checkpoint = bytes_since_checkpoint.saturating_add(len);

                    if !first_byte_flag.swap(true, Ordering::Relaxed) {
                        first_byte_notify.notify_one();
                    }

                    if bytes_since_checkpoint >= CHECKPOINT_FLUSH_BYTES && !control.is_cancelled() {
                        let _ = file.flush();
                        write_checkpoint(
                            &meta_path,
                            &DownloadCheckpoint {
                                fs_id: spec.fs_id,
                                filename: spec.filename.clone(),
                                total_size: spec.size,
                                downloaded_bytes: current_offset,
                                expected_md5: spec.md5.clone(),
                                etag: etag.clone(),
                                updated_at: Utc::now().to_rfc3339(),
                            },
                        );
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

        if control.is_cancelled() {
            drop(file);
            cleanup_cancelled_partial_files(part_path, Some(&seg_path), Some(&meta_path));
            return Ok(LinearFileResult::Cancelled);
        }

        let _ = file.flush();
        drop(file);

        write_checkpoint(
            &meta_path,
            &DownloadCheckpoint {
                fs_id: spec.fs_id,
                filename: spec.filename.clone(),
                total_size: spec.size,
                downloaded_bytes: current_offset,
                expected_md5: spec.md5.clone(),
                etag: etag.clone(),
                updated_at: Utc::now().to_rfc3339(),
            },
        );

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
                    if control.is_cancelled() {
                        cleanup_cancelled_partial_files(part_path, Some(&seg_path), Some(&meta_path));
                        return Ok(LinearFileResult::Cancelled);
                    }
                    if control.is_paused() { return Ok(LinearFileResult::Paused); }
                }
                _ = abort.notified() => {
                    return Ok(LinearFileResult::AbortedBySibling);
                }
            }
            continue;
        }

        if final_path.exists() {
            let _ = fs::remove_file(final_path);
        }
        fs::rename(part_path, final_path)?;
        is_ignored_temp_file_cleanup(final_path);

        match verify_downloaded_file(final_path, spec.size, spec.md5.as_deref(), false) {
            Ok(()) => {
                let final_size = fs::metadata(final_path)
                    .map(|m| m.len())
                    .unwrap_or(spec.size);
                adjust_live_bytes(&mut counted_for_file, final_size);
                return Ok(LinearFileResult::Completed);
            }
            Err(verify_err) => {
                attempt += 1;
                let _ = fs::remove_file(final_path);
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
    use tempfile::TempDir;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    async fn spawn_stalled_chunk_server(
        total_len: usize,
        initial_chunk_len: usize,
        support_range: bool,
    ) -> (SocketAddr, Arc<Notify>, tokio::task::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let shutdown = Arc::new(Notify::new());
        let shutdown_srv = Arc::clone(&shutdown);

        let handle = tokio::spawn(async move {
            loop {
                let accepted = tokio::select! {
                    res = listener.accept() => res,
                    _ = shutdown_srv.notified() => break,
                };
                let Ok((mut sock, _)) = accepted else {
                    break;
                };
                let shutdown_conn = Arc::clone(&shutdown_srv);
                tokio::spawn(async move {
                    let mut req_buf = vec![0u8; 4096];
                    let n = sock.read(&mut req_buf).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    let req_str = String::from_utf8_lossy(&req_buf[..n]);
                    let mut start: usize = 0;
                    let mut end: usize = total_len.saturating_sub(1);
                    let mut has_range = false;

                    if support_range {
                        for line in req_str.lines() {
                            if let Some(rest) = line
                                .strip_prefix("Range: bytes=")
                                .or_else(|| line.strip_prefix("range: bytes="))
                            {
                                let parts: Vec<&str> = rest.trim().split('-').collect();
                                if let Some(s_ok) =
                                    parts.first().and_then(|s| s.parse::<usize>().ok())
                                {
                                    start = s_ok.min(total_len.saturating_sub(1));
                                    has_range = true;
                                }
                                if let Some(e_ok) = parts
                                    .get(1)
                                    .filter(|e| !e.is_empty())
                                    .and_then(|e| e.parse::<usize>().ok())
                                {
                                    end = e_ok.min(total_len.saturating_sub(1));
                                }
                            }
                        }
                    }

                    let advertised_len = if has_range {
                        end.saturating_sub(start).saturating_add(1)
                    } else {
                        total_len
                    };
                    let hdr = if has_range {
                        format!(
                            "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {}-{}/{}\r\nConnection: close\r\n\r\n",
                            advertised_len, start, end, total_len
                        )
                    } else {
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            total_len
                        )
                    };
                    let send_len = initial_chunk_len.min(advertised_len.saturating_sub(1)).max(1);
                    let chunk = vec![0x5Au8; send_len];
                    if sock.write_all(hdr.as_bytes()).await.is_err() {
                        return;
                    }
                    if sock.write_all(&chunk).await.is_err() {
                        return;
                    }
                    let _ = sock.flush().await;

                    tokio::select! {
                        _ = shutdown_conn.notified() => {}
                        _ = tokio::time::sleep(Duration::from_secs(10)) => {}
                    }
                });
            }
        });

        (addr, shutdown, handle)
    }

    #[tokio::test]
    async fn cancelled_download_deletes_part_and_checkpoint_files() {
        let tmp = TempDir::new().unwrap();

        // 1. Direct helper verification across `.part`, `.part.seg.json`, and `.part.json`.
        let helper_part = tmp.path().join("direct.flac.part");
        let helper_seg = tmp.path().join("direct.flac.part.seg.json");
        let helper_meta = tmp.path().join("direct.flac.part.json");
        fs::write(&helper_part, b"partial-data").unwrap();
        fs::write(&helper_seg, b"{}").unwrap();
        fs::write(&helper_meta, b"{}").unwrap();
        cleanup_cancelled_partial_files(&helper_part, Some(&helper_seg), Some(&helper_meta));
        assert!(!helper_part.exists());
        assert!(!helper_seg.exists());
        assert!(!helper_meta.exists());

        let client = Client::builder().no_proxy().build().unwrap();

        // 2. Parallel download (>= 4 MiB): Cancel removes `.part` + `.seg.json` + `.meta.json`,
        //    while Pause preserves `.part` + `.seg.json` for resume.
        let parallel_size: usize = 5 * 1024 * 1024;
        let (p_addr, p_shutdown, p_srv) =
            spawn_stalled_chunk_server(parallel_size, 32 * 1024, true).await;

        let p_cancel_dir = tmp.path().join("parallel_cancel");
        fs::create_dir_all(&p_cancel_dir).unwrap();
        let p_cancel_final = p_cancel_dir.join("album_parallel.7z");
        let p_cancel_part = part_path_for(&p_cancel_final);
        let p_cancel_seg = seg_path_for(&p_cancel_final);
        let p_cancel_meta = meta_path_for(&p_cancel_final);
        // Pre-seed stale checkpoint files to verify cancellation purges them without resurrection.
        fs::write(&p_cancel_seg, b"{}").unwrap();
        fs::write(&p_cancel_meta, b"{}").unwrap();

        let p_cancel_spec = DownloadFileSpec {
            fs_id: 1001,
            filename: "album_parallel.7z".to_string(),
            relative_path: "album_parallel.7z".to_string(),
            dlink: format!("http://{p_addr}/parallel"),
            size: parallel_size as u64,
            md5: None,
            candidate_urls: Vec::new(),
        };
        let p_cancel_ctrl = Arc::new(TaskControl::new());
        let p_cancel_ctrl_cb = Arc::clone(&p_cancel_ctrl);
        let mut p_cancel_triggered = false;

        let p_cancel_outcome = download_files_resumable(
            &client,
            &p_cancel_dir,
            &[p_cancel_spec],
            p_cancel_ctrl,
            || async { Ok("tok".to_string()) },
            || async { Ok("tok".to_string()) },
            |prog| {
                if prog.downloaded_bytes > 0 && !p_cancel_triggered {
                    p_cancel_triggered = true;
                    p_cancel_ctrl_cb.cancel();
                }
            },
        )
        .await
        .expect("cancelled parallel download must return Ok(Cancelled)");

        assert_eq!(p_cancel_outcome, DownloadOutcome::Cancelled);
        assert!(p_cancel_triggered, "must cancel after receiving live bytes");
        assert!(
            !p_cancel_part.exists(),
            "parallel cancel must delete .part file"
        );
        assert!(
            !p_cancel_seg.exists(),
            "parallel cancel must not resurrect or retain .seg.json checkpoint"
        );
        assert!(
            !p_cancel_meta.exists(),
            "parallel cancel must delete .meta.json checkpoint"
        );

        let p_pause_dir = tmp.path().join("parallel_pause");
        fs::create_dir_all(&p_pause_dir).unwrap();
        let p_pause_final = p_pause_dir.join("album_parallel_pause.7z");
        let p_pause_part = part_path_for(&p_pause_final);
        let p_pause_seg = seg_path_for(&p_pause_final);

        let p_pause_spec = DownloadFileSpec {
            fs_id: 1002,
            filename: "album_parallel_pause.7z".to_string(),
            relative_path: "album_parallel_pause.7z".to_string(),
            dlink: format!("http://{p_addr}/parallel_pause"),
            size: parallel_size as u64,
            md5: None,
            candidate_urls: Vec::new(),
        };
        let p_pause_ctrl = Arc::new(TaskControl::new());
        let p_pause_ctrl_cb = Arc::clone(&p_pause_ctrl);
        let mut p_pause_triggered = false;

        let p_pause_outcome = download_files_resumable(
            &client,
            &p_pause_dir,
            &[p_pause_spec],
            p_pause_ctrl,
            || async { Ok("tok".to_string()) },
            || async { Ok("tok".to_string()) },
            |prog| {
                if prog.downloaded_bytes > 0 && !p_pause_triggered {
                    p_pause_triggered = true;
                    p_pause_ctrl_cb.pause();
                }
            },
        )
        .await
        .expect("paused parallel download must return Ok(Paused)");

        assert_eq!(p_pause_outcome, DownloadOutcome::Paused);
        assert!(p_pause_triggered, "must pause after receiving live bytes");
        assert!(
            p_pause_part.is_file(),
            "parallel pause must preserve .part file for resume"
        );
        assert!(
            p_pause_seg.is_file(),
            "parallel pause must persist .seg.json checkpoint for resume"
        );

        p_shutdown.notify_waiters();
        p_srv.abort();

        // 3. Linear download (< 4 MiB): Cancel removes `.part` + `.seg.json` + `.meta.json`,
        //    while Pause preserves `.part` + `.meta.json` for resume.
        let linear_size: usize = 256 * 1024;
        let (l_addr, l_shutdown, l_srv) =
            spawn_stalled_chunk_server(linear_size, 32 * 1024, false).await;

        let l_cancel_dir = tmp.path().join("linear_cancel");
        fs::create_dir_all(&l_cancel_dir).unwrap();
        let l_cancel_final = l_cancel_dir.join("track_linear.flac");
        let l_cancel_part = part_path_for(&l_cancel_final);
        let l_cancel_seg = seg_path_for(&l_cancel_final);
        let l_cancel_meta = meta_path_for(&l_cancel_final);
        fs::write(&l_cancel_seg, b"{}").unwrap();
        fs::write(&l_cancel_meta, b"{}").unwrap();

        let l_cancel_spec = DownloadFileSpec {
            fs_id: 2001,
            filename: "track_linear.flac".to_string(),
            relative_path: "track_linear.flac".to_string(),
            dlink: format!("http://{l_addr}/linear"),
            size: linear_size as u64,
            md5: None,
            candidate_urls: Vec::new(),
        };
        let l_cancel_ctrl = Arc::new(TaskControl::new());
        let l_cancel_ctrl_cb = Arc::clone(&l_cancel_ctrl);
        let mut l_cancel_triggered = false;

        let l_cancel_outcome = download_files_resumable(
            &client,
            &l_cancel_dir,
            &[l_cancel_spec],
            l_cancel_ctrl,
            || async { Ok("tok".to_string()) },
            || async { Ok("tok".to_string()) },
            |prog| {
                if prog.downloaded_bytes > 0 && !l_cancel_triggered {
                    l_cancel_triggered = true;
                    l_cancel_ctrl_cb.cancel();
                }
            },
        )
        .await
        .expect("cancelled linear download must return Ok(Cancelled)");

        assert_eq!(l_cancel_outcome, DownloadOutcome::Cancelled);
        assert!(l_cancel_triggered, "must cancel after receiving live bytes");
        assert!(
            !l_cancel_part.exists(),
            "linear cancel must delete .part file"
        );
        assert!(
            !l_cancel_seg.exists(),
            "linear cancel must delete .seg.json file"
        );
        assert!(
            !l_cancel_meta.exists(),
            "linear cancel must not write or retain .meta.json checkpoint"
        );

        let l_pause_dir = tmp.path().join("linear_pause");
        fs::create_dir_all(&l_pause_dir).unwrap();
        let l_pause_final = l_pause_dir.join("track_linear_pause.flac");
        let l_pause_part = part_path_for(&l_pause_final);
        let l_pause_meta = meta_path_for(&l_pause_final);

        let l_pause_spec = DownloadFileSpec {
            fs_id: 2002,
            filename: "track_linear_pause.flac".to_string(),
            relative_path: "track_linear_pause.flac".to_string(),
            dlink: format!("http://{l_addr}/linear_pause"),
            size: linear_size as u64,
            md5: None,
            candidate_urls: Vec::new(),
        };
        let l_pause_ctrl = Arc::new(TaskControl::new());
        let l_pause_ctrl_cb = Arc::clone(&l_pause_ctrl);
        let mut l_pause_triggered = false;

        let l_pause_outcome = download_files_resumable(
            &client,
            &l_pause_dir,
            &[l_pause_spec],
            l_pause_ctrl,
            || async { Ok("tok".to_string()) },
            || async { Ok("tok".to_string()) },
            |prog| {
                if prog.downloaded_bytes > 0 && !l_pause_triggered {
                    l_pause_triggered = true;
                    l_pause_ctrl_cb.pause();
                }
            },
        )
        .await
        .expect("paused linear download must return Ok(Paused)");

        assert_eq!(l_pause_outcome, DownloadOutcome::Paused);
        assert!(l_pause_triggered, "must pause after receiving live bytes");
        assert!(
            l_pause_part.is_file(),
            "linear pause must preserve .part file for resume"
        );
        assert!(
            l_pause_meta.is_file(),
            "linear pause must persist .meta.json checkpoint for resume"
        );

        l_shutdown.notify_waiters();
        l_srv.abort();
    }

    #[tokio::test]
    async fn read_bounded_error_snippet_caps_oversized_response_at_4kib() {
        const TOTAL_BODY_BYTES: usize = 256 * 1024;
        const CHUNK_SIZE: usize = 4096;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let shutdown = Arc::new(Notify::new());
        let shutdown_srv = Arc::clone(&shutdown);

        let server = tokio::spawn(async move {
            loop {
                let accepted = tokio::select! {
                    res = listener.accept() => res,
                    _ = shutdown_srv.notified() => break,
                };
                let Ok((mut sock, _)) = accepted else {
                    break;
                };
                let shutdown_conn = Arc::clone(&shutdown_srv);
                tokio::spawn(async move {
                    let mut req_buf = [0u8; 1024];
                    let n = sock.read(&mut req_buf).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    let hdr = format!(
                        "HTTP/1.1 502 Bad Gateway\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {TOTAL_BODY_BYTES}\r\nConnection: close\r\n\r\n"
                    );
                    if sock.write_all(hdr.as_bytes()).await.is_err() {
                        return;
                    }

                    let mut first_chunk = Vec::with_capacity(CHUNK_SIZE);
                    first_chunk.extend_from_slice(b"ERR_PREFIX:");
                    first_chunk.resize(CHUNK_SIZE, b'A');
                    if sock.write_all(&first_chunk).await.is_err() {
                        return;
                    }
                    let _ = sock.flush().await;

                    let rest_chunk = vec![b'B'; CHUNK_SIZE];
                    let remaining_chunks = (TOTAL_BODY_BYTES / CHUNK_SIZE).saturating_sub(1);
                    for _ in 0..remaining_chunks {
                        tokio::select! {
                            _ = shutdown_conn.notified() => return,
                            _ = tokio::time::sleep(Duration::from_millis(40)) => {}
                        }
                        if sock.write_all(&rest_chunk).await.is_err() {
                            return;
                        }
                    }
                });
            }
        });

        let client = Client::builder().no_proxy().build().unwrap();
        let url = format!("http://{addr}/oversized-error");

        let started = Instant::now();
        let resp = client.get(&url).send().await.unwrap();
        assert_eq!(resp.status(), StatusCode::BAD_GATEWAY);
        let snippet = read_bounded_error_snippet(resp, MAX_ERROR_SNIPPET_BYTES, 200).await;
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "bounded error snippet reader stalled instead of stopping at 4 KiB"
        );
        assert!(snippet.starts_with("ERR_PREFIX:"));
        assert!(snippet.len() <= MAX_ERROR_SNIPPET_BYTES);
        assert_eq!(snippet.chars().count(), 200);
        assert!(!snippet.contains('B'));

        let started_full = Instant::now();
        let resp_full = client.get(&url).send().await.unwrap();
        let snippet_full =
            read_bounded_error_snippet(resp_full, MAX_ERROR_SNIPPET_BYTES, 10_000).await;
        assert!(started_full.elapsed() < Duration::from_secs(2));
        assert!(snippet_full.starts_with("ERR_PREFIX:"));
        assert_eq!(snippet_full.len(), MAX_ERROR_SNIPPET_BYTES);
        assert!(!snippet_full.contains('B'));

        shutdown.notify_waiters();
        server.abort();
    }
}
