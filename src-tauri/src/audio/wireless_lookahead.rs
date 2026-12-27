//! Wireless LAN Next-Track Lookahead Pre-Warm Cache (`<= 2 MiB` RAM head prefix + transparent
//! `127.0.0.1` HTTP/1.1 Range-206 splice loopback server).
//!
//! Redline #0: Pure byte-exact HTTP transport buffering — zero DSP, zero transcoding, zero
//! sample modification. Guarantees at most ONE pre-warmed wireless track in RAM (`<= 2 MiB`)
//! at any moment and cleans up immediately on eviction, stop, queue clear, or drop.

use std::net::{Ipv4Addr, SocketAddr, TcpListener as StdTcpListener};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::StreamExt;
use once_cell::sync::OnceCell;
use reqwest::header::{CONTENT_LENGTH, CONTENT_RANGE, CONTENT_TYPE, RANGE};
use reqwest::{Client, StatusCode};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::runtime::{Builder as RuntimeBuilder, Handle as RuntimeHandle, Runtime};
use tokio_util::sync::CancellationToken;
use tracing::debug;
use uuid::Uuid;

/// Trigger wireless lookahead pre-warm once remaining playback duration is `<= 15.0` seconds.
pub const LOOKAHEAD_TRIGGER_SECS: f64 = 15.0;

/// Maximum head prefix cached in RAM for the next wireless track (2 MiB).
pub const LOOKAHEAD_PREFIX_BYTES: usize = 2 * 1024 * 1024;

const MAX_HTTP_HEADER_BYTES: usize = 16 * 1024;
const LOOPBACK_WRITE_CHUNK_BYTES: usize = 64 * 1024;
const UPSTREAM_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const UPSTREAM_WARM_TIMEOUT: Duration = Duration::from_secs(12);
const UPSTREAM_STREAM_READ_TIMEOUT: Duration = Duration::from_secs(30);
const LOOPBACK_HEADER_READ_TIMEOUT: Duration = Duration::from_secs(15);

static LOOKAHEAD_RUNTIME: OnceCell<Option<Runtime>> = OnceCell::new();

fn spawn_lookahead_future<F>(fut: F)
where
    F: std::future::Future<Output = ()> + Send + 'static,
{
    if let Ok(handle) = RuntimeHandle::try_current() {
        handle.spawn(fut);
        return;
    }
    let rt_opt = LOOKAHEAD_RUNTIME.get_or_init(|| {
        RuntimeBuilder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .thread_name("hiresdesk-lookahead")
            .build()
            .ok()
    });
    if let Some(rt) = rt_opt.as_ref() {
        rt.spawn(fut);
    }
}

fn build_lookahead_client() -> Client {
    Client::builder()
        .no_proxy()
        .pool_max_idle_per_host(4)
        .pool_idle_timeout(Duration::from_secs(60))
        .connect_timeout(UPSTREAM_CONNECT_TIMEOUT)
        .tcp_keepalive(Some(Duration::from_secs(15)))
        .build()
        .unwrap_or_else(|_| Client::new())
}

fn is_remote_http_url(url: &str) -> bool {
    let trimmed = url.trim();
    trimmed.starts_with("http://") || trimmed.starts_with("https://")
}

/// Parse an HTTP `Content-Range` response header of the form `bytes <start>-<end>/<total|*>`
/// returning `(start, end_inclusive, Option<total_len>)`.
pub(crate) fn parse_content_range(header: &str) -> Option<(u64, u64, Option<u64>)> {
    let trimmed = header.trim();
    let rest = trimmed
        .get(..6)
        .filter(|prefix| prefix.eq_ignore_ascii_case("bytes "))
        .and_then(|_| trimmed.get(6..))?
        .trim();
    let (range_part, total_part) = rest.split_once('/')?;
    let (start_s, end_s) = range_part.trim().split_once('-')?;
    let start = start_s.trim().parse::<u64>().ok()?;
    let end = end_s.trim().parse::<u64>().ok()?;
    if start > end {
        return None;
    }
    let total_str = total_part.trim();
    let total = if total_str == "*" {
        None
    } else {
        let t = total_str.parse::<u64>().ok()?;
        if end >= t {
            return None;
        }
        Some(t)
    };
    Some((start, end, total))
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ParsedHttpRange {
    None,
    Satisfiable { start: u64, end_inclusive: Option<u64> },
    Unsatisfiable,
}

fn parse_http_range_header(range_val: &str, total_len: Option<u64>) -> ParsedHttpRange {
    let trimmed = range_val.trim();
    let Some(spec) = trimmed
        .get(..6)
        .filter(|prefix| prefix.eq_ignore_ascii_case("bytes="))
        .and_then(|_| trimmed.get(6..))
        .map(str::trim)
    else {
        return ParsedHttpRange::Unsatisfiable;
    };
    // Only single byte-range requests are supported; reject multi-range or empty specs cleanly.
    if spec.is_empty() || spec.contains(',') {
        return ParsedHttpRange::Unsatisfiable;
    }
    let Some((start_s, end_s)) = spec.split_once('-') else {
        return ParsedHttpRange::Unsatisfiable;
    };
    let start_s = start_s.trim();
    let end_s = end_s.trim();

    if start_s.is_empty() {
        // Suffix range: `bytes=-N`
        let Ok(suffix) = end_s.parse::<u64>() else {
            return ParsedHttpRange::Unsatisfiable;
        };
        if suffix == 0 {
            return ParsedHttpRange::Unsatisfiable;
        }
        let Some(total) = total_len.filter(|&t| t > 0) else {
            return ParsedHttpRange::Unsatisfiable;
        };
        let start = total.saturating_sub(suffix);
        return ParsedHttpRange::Satisfiable {
            start,
            end_inclusive: Some(total - 1),
        };
    }

    let Ok(start) = start_s.parse::<u64>() else {
        return ParsedHttpRange::Unsatisfiable;
    };
    if let Some(total) = total_len {
        if total == 0 || start >= total {
            return ParsedHttpRange::Unsatisfiable;
        }
    }

    if end_s.is_empty() {
        return ParsedHttpRange::Satisfiable {
            start,
            end_inclusive: total_len.map(|t| t - 1),
        };
    }

    let Ok(raw_end) = end_s.parse::<u64>() else {
        return ParsedHttpRange::Unsatisfiable;
    };
    if raw_end < start {
        return ParsedHttpRange::Unsatisfiable;
    }
    let clamped_end = match total_len {
        Some(total) => raw_end.min(total - 1),
        None => raw_end,
    };
    ParsedHttpRange::Satisfiable {
        start,
        end_inclusive: Some(clamped_end),
    }
}

#[derive(Clone)]
struct CachedPrefixEntry {
    token: String,
    track_id: String,
    remote_url: String,
    prefix: Arc<Vec<u8>>,
    total_len: Option<u64>,
    content_type: String,
}

struct ActiveWarm {
    track_id: String,
    generation: u64,
    cancel: CancellationToken,
}

struct LoopbackServer {
    port: u16,
    cancel: CancellationToken,
}

struct LookaheadInner {
    entry: Option<CachedPrefixEntry>,
    warming: Option<ActiveWarm>,
    generation: u64,
    server: Option<LoopbackServer>,
}

struct ActiveSpliceConnGuard {
    active_conns: Arc<AtomicUsize>,
    inner: Arc<Mutex<LookaheadInner>>,
}

impl ActiveSpliceConnGuard {
    fn new(active_conns: Arc<AtomicUsize>, inner: Arc<Mutex<LookaheadInner>>) -> Self {
        active_conns.fetch_add(1, Ordering::AcqRel);
        Self {
            active_conns,
            inner,
        }
    }
}

impl Drop for ActiveSpliceConnGuard {
    fn drop(&mut self) {
        let prev = self.active_conns.fetch_sub(1, Ordering::AcqRel);
        if prev == 1 {
            if let Ok(mut guard) = self.inner.lock() {
                if guard.entry.is_none()
                    && guard.warming.is_none()
                    && self.active_conns.load(Ordering::Acquire) == 0
                {
                    if let Some(srv) = guard.server.take() {
                        srv.cancel.cancel();
                    }
                }
            }
        }
    }
}

/// Thread-safe, strictly bounded (max 1 entry, `<= 2 MiB`) wireless lookahead pre-warm cache
/// with an on-demand `127.0.0.1` HTTP/1.1 splice loopback server.
pub struct WirelessLookaheadCache {
    client: Client,
    inner: Arc<Mutex<LookaheadInner>>,
    active_conns: Arc<AtomicUsize>,
}

impl Default for WirelessLookaheadCache {
    fn default() -> Self {
        Self::new()
    }
}

impl WirelessLookaheadCache {
    pub fn new() -> Self {
        Self {
            client: build_lookahead_client(),
            inner: Arc::new(Mutex::new(LookaheadInner {
                entry: None,
                warming: None,
                generation: 0,
                server: None,
            })),
            active_conns: Arc::new(AtomicUsize::new(0)),
        }
    }

    /// Returns `true` iff playback has a valid finite duration `> 1.0s`, non-negative position,
    /// and remaining time `<= 15.0s`.
    pub fn should_trigger_lookahead(position_secs: f64, duration_secs: f64) -> bool {
        position_secs.is_finite()
            && duration_secs.is_finite()
            && duration_secs > 1.0
            && position_secs >= 0.0
            && (duration_secs - position_secs) <= LOOKAHEAD_TRIGGER_SECS
    }

    /// Pre-warm up to `2 MiB` of `remote_url` for `track_id` in the background.
    ///
    /// - No-op if `track_id` is already warming or already cached for the same URL.
    /// - Otherwise cancels any prior in-flight warm and immediately evicts any prior cached entry
    ///   (strict max-1 invariant).
    pub fn maybe_warm_next(&self, track_id: &str, remote_url: &str) {
        let tid = track_id.trim();
        let url = remote_url.trim();
        if tid.is_empty() || !is_remote_http_url(url) {
            return;
        }

        let (generation, cancel) = {
            let Ok(mut guard) = self.inner.lock() else {
                return;
            };
            if guard
                .entry
                .as_ref()
                .is_some_and(|e| e.track_id == tid && e.remote_url == url)
            {
                return;
            }
            if guard.warming.as_ref().is_some_and(|w| w.track_id == tid) {
                return;
            }

            if let Some(prev_warm) = guard.warming.take() {
                prev_warm.cancel.cancel();
            }
            // Strict max-1 eviction before starting a new track warm.
            guard.entry = None;

            guard.generation = guard.generation.wrapping_add(1);
            let gen = guard.generation;
            let cancel = CancellationToken::new();
            guard.warming = Some(ActiveWarm {
                track_id: tid.to_string(),
                generation: gen,
                cancel: cancel.clone(),
            });
            (gen, cancel)
        };

        let client = self.client.clone();
        let inner = Arc::clone(&self.inner);
        let owned_tid = tid.to_string();
        let owned_url = url.to_string();

        spawn_lookahead_future(async move {
            let fetched = tokio::select! {
                _ = cancel.cancelled() => None,
                res = fetch_head_prefix(&client, &owned_url) => res,
            };

            let Ok(mut guard) = inner.lock() else {
                return;
            };
            let still_active = !cancel.is_cancelled()
                && guard.generation == generation
                && guard
                    .warming
                    .as_ref()
                    .is_some_and(|w| w.generation == generation);
            if guard
                .warming
                .as_ref()
                .is_some_and(|w| w.generation == generation)
            {
                guard.warming = None;
            }
            if !still_active {
                return;
            }
            if let Some(data) = fetched {
                if !data.prefix.is_empty() {
                    guard.entry = Some(CachedPrefixEntry {
                        token: Uuid::new_v4().simple().to_string(),
                        track_id: owned_tid,
                        remote_url: owned_url,
                        prefix: Arc::new(data.prefix),
                        total_len: data.total_len,
                        content_type: data.content_type,
                    });
                }
            }
        });
    }

    /// Resolve the playback URL for `track_id`.
    ///
    /// If the cached RAM prefix matches `track_id`, ensures the local `127.0.0.1` splice loopback
    /// HTTP/1.1 server is running and returns `http://127.0.0.1:<port>/lookahead/<token>`.
    /// Otherwise returns `raw_url.to_string()`.
    pub fn resolve_play_url(&self, track_id: &str, raw_url: &str) -> String {
        let tid = track_id.trim();
        if tid.is_empty() {
            return raw_url.to_string();
        }

        let Ok(mut guard) = self.inner.lock() else {
            return raw_url.to_string();
        };

        let token = match guard.entry.as_ref() {
            Some(entry) if entry.track_id == tid && !entry.prefix.is_empty() => entry.token.clone(),
            _ => return raw_url.to_string(),
        };

        let port = if let Some(ref srv) = guard.server {
            srv.port
        } else {
            match start_loopback_splice_server(
                Arc::clone(&self.inner),
                self.client.clone(),
                Arc::clone(&self.active_conns),
            ) {
                Some(srv) => {
                    let p = srv.port;
                    guard.server = Some(srv);
                    p
                }
                None => return raw_url.to_string(),
            }
        };

        format!("http://127.0.0.1:{port}/lookahead/{token}")
    }

    /// Cancel any active warm task, immediately drop cached RAM bytes (`cached_bytes() == 0`),
    /// and shut down the loopback server when no splice connections are actively draining.
    pub fn clear(&self) {
        if let Ok(mut guard) = self.inner.lock() {
            if let Some(warm) = guard.warming.take() {
                warm.cancel.cancel();
            }
            guard.generation = guard.generation.wrapping_add(1);
            guard.entry = None;
            if self.active_conns.load(Ordering::Acquire) == 0 {
                if let Some(srv) = guard.server.take() {
                    srv.cancel.cancel();
                }
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn has_active_server(&self) -> bool {
        self.inner
            .lock()
            .ok()
            .is_some_and(|g| g.server.is_some())
    }

    /// Track ID currently cached in RAM, if any.
    pub fn cached_track_id(&self) -> Option<String> {
        self.inner
            .lock()
            .ok()
            .and_then(|g| g.entry.as_ref().map(|e| e.track_id.clone()))
    }

    /// Exact number of audio prefix bytes currently held in RAM (`<= 2 MiB`).
    pub fn cached_bytes(&self) -> usize {
        self.inner
            .lock()
            .ok()
            .and_then(|g| g.entry.as_ref().map(|e| e.prefix.len()))
            .unwrap_or(0)
    }
}

impl Drop for WirelessLookaheadCache {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.inner.lock() {
            if let Some(warm) = guard.warming.take() {
                warm.cancel.cancel();
            }
            guard.generation = guard.generation.wrapping_add(1);
            guard.entry = None;
            if let Some(srv) = guard.server.take() {
                srv.cancel.cancel();
            }
        }
    }
}

struct FetchedPrefix {
    prefix: Vec<u8>,
    total_len: Option<u64>,
    content_type: String,
}

async fn fetch_head_prefix(client: &Client, remote_url: &str) -> Option<FetchedPrefix> {
    let range_hdr = format!("bytes=0-{}", LOOKAHEAD_PREFIX_BYTES.saturating_sub(1));
    let resp = tokio::time::timeout(
        UPSTREAM_WARM_TIMEOUT,
        client.get(remote_url).header(RANGE, range_hdr).send(),
    )
    .await
    .ok()?
    .ok()?;

    let status = resp.status();
    let content_type = resp
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("application/octet-stream")
        .to_string();

    if status == StatusCode::PARTIAL_CONTENT {
        let cr_hdr = resp.headers().get(CONTENT_RANGE)?.to_str().ok()?;
        let (start, end, total_len) = parse_content_range(cr_hdr)?;
        if start != 0 {
            return None;
        }
        let expected_len = (end.saturating_add(1)).min(LOOKAHEAD_PREFIX_BYTES as u64) as usize;
        let mut prefix = Vec::with_capacity(expected_len.min(256 * 1024));
        let mut stream = resp.bytes_stream();
        while let Some(chunk_res) =
            tokio::time::timeout(UPSTREAM_STREAM_READ_TIMEOUT, stream.next())
                .await
                .ok()
                .flatten()
        {
            let chunk = chunk_res.ok()?;
            let remaining = LOOKAHEAD_PREFIX_BYTES.saturating_sub(prefix.len());
            if remaining == 0 {
                break;
            }
            let take = chunk.len().min(remaining);
            prefix.extend_from_slice(&chunk[..take]);
            if prefix.len() >= expected_len {
                break;
            }
        }
        if prefix.is_empty() || prefix.len() < expected_len {
            return None;
        }
        return Some(FetchedPrefix {
            prefix,
            total_len,
            content_type,
        });
    }

    if status == StatusCode::OK {
        let cl = resp
            .headers()
            .get(CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.trim().parse::<u64>().ok());

        // If upstream ignored `Range` on a file larger than 2 MiB, skip caching so playback uses
        // the direct remote URL rather than failing a downstream Range splice.
        if cl.is_some_and(|n| n > LOOKAHEAD_PREFIX_BYTES as u64) {
            return None;
        }

        let mut prefix = Vec::with_capacity(
            cl.map(|n| (n as usize).min(256 * 1024))
                .unwrap_or(64 * 1024),
        );
        let mut stream = resp.bytes_stream();
        let mut exceeded_limit = false;
        while let Some(chunk_res) =
            tokio::time::timeout(UPSTREAM_STREAM_READ_TIMEOUT, stream.next())
                .await
                .ok()
                .flatten()
        {
            let chunk = chunk_res.ok()?;
            if prefix.len().saturating_add(chunk.len()) > LOOKAHEAD_PREFIX_BYTES {
                exceeded_limit = true;
                break;
            }
            prefix.extend_from_slice(&chunk);
        }
        if exceeded_limit || prefix.is_empty() {
            return None;
        }
        if let Some(expected) = cl {
            if prefix.len() as u64 != expected {
                return None;
            }
        }
        let total = Some(prefix.len() as u64);
        return Some(FetchedPrefix {
            prefix,
            total_len: total,
            content_type,
        });
    }

    None
}

fn start_loopback_splice_server(
    inner: Arc<Mutex<LookaheadInner>>,
    client: Client,
    active_conns: Arc<AtomicUsize>,
) -> Option<LoopbackServer> {
    let std_listener = StdTcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0))).ok()?;
    let port = std_listener.local_addr().ok()?.port();
    std_listener.set_nonblocking(true).ok()?;

    let cancel = CancellationToken::new();
    let loop_cancel = cancel.clone();

    spawn_lookahead_future(async move {
        let Ok(listener) = TcpListener::from_std(std_listener) else {
            return;
        };
        loop {
            tokio::select! {
                biased;
                _ = loop_cancel.cancelled() => break,
                accepted = listener.accept() => {
                    let Ok((stream, _peer)) = accepted else {
                        continue;
                    };
                    let _ = stream.set_nodelay(true);
                    let conn_guard = ActiveSpliceConnGuard::new(
                        Arc::clone(&active_conns),
                        Arc::clone(&inner),
                    );
                    let conn_inner = Arc::clone(&inner);
                    let conn_client = client.clone();
                    let conn_cancel = loop_cancel.clone();
                    tokio::spawn(async move {
                        let _conn_guard = conn_guard;
                        let _ = handle_splice_connection(stream, conn_inner, conn_client, conn_cancel).await;
                    });
                }
            }
        }
    });

    Some(LoopbackServer { port, cancel })
}

async fn write_simple_http_error(
    stream: &mut TcpStream,
    status_line: &str,
    extra_headers: &str,
) -> std::io::Result<()> {
    let resp = format!(
        "HTTP/1.1 {status_line}\r\n{extra_headers}Content-Length: 0\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(resp.as_bytes()).await?;
    stream.flush().await
}

async fn write_ram_slice(stream: &mut TcpStream, data: &[u8]) -> std::io::Result<()> {
    let mut offset = 0usize;
    while offset < data.len() {
        let end = (offset + LOOPBACK_WRITE_CHUNK_BYTES).min(data.len());
        stream.write_all(&data[offset..end]).await?;
        offset = end;
    }
    Ok(())
}

async fn splice_upstream_tail(
    stream: &mut TcpStream,
    client: &Client,
    remote_url: &str,
    start: u64,
    end_inclusive: Option<u64>,
    cancel: &CancellationToken,
) -> std::io::Result<()> {
    let range_hdr = match end_inclusive {
        Some(end) => format!("bytes={start}-{end}"),
        None => format!("bytes={start}-"),
    };
    let resp = match tokio::select! {
        _ = cancel.cancelled() => return Ok(()),
        r = tokio::time::timeout(UPSTREAM_CONNECT_TIMEOUT, client.get(remote_url).header(RANGE, range_hdr).send()) => r,
    } {
        Ok(Ok(r)) => r,
        _ => {
            return Err(std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                "upstream splice request failed",
            ));
        }
    };

    let status = resp.status();
    if status != StatusCode::PARTIAL_CONTENT && !(start == 0 && status == StatusCode::OK) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::BrokenPipe,
            format!("unexpected upstream status {status}"),
        ));
    }

    let mut remaining = end_inclusive.map(|end| end.saturating_sub(start).saturating_add(1));
    let mut body = resp.bytes_stream();

    while let Some(chunk_res) = tokio::select! {
        _ = cancel.cancelled() => None,
        next_item = tokio::time::timeout(UPSTREAM_STREAM_READ_TIMEOUT, body.next()) => {
            match next_item {
                Ok(item) => item,
                Err(_) => return Err(std::io::Error::new(std::io::ErrorKind::TimedOut, "upstream read timeout")),
            }
        }
    } {
        let chunk = chunk_res.map_err(|e| {
            std::io::Error::new(std::io::ErrorKind::BrokenPipe, format!("upstream read error: {e}"))
        })?;
        if chunk.is_empty() {
            continue;
        }
        if let Some(ref mut rem) = remaining {
            if *rem == 0 {
                break;
            }
            let take = (chunk.len() as u64).min(*rem) as usize;
            stream.write_all(&chunk[..take]).await?;
            *rem -= take as u64;
            if *rem == 0 {
                break;
            }
        } else {
            stream.write_all(&chunk).await?;
        }
    }

    Ok(())
}

async fn handle_splice_connection(
    stream: TcpStream,
    inner: Arc<Mutex<LookaheadInner>>,
    client: Client,
    cancel: CancellationToken,
) -> std::io::Result<()> {
    let mut reader = BufReader::new(stream);
    let mut req_line = String::new();
    let n = tokio::time::timeout(LOOPBACK_HEADER_READ_TIMEOUT, reader.read_line(&mut req_line))
        .await
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::TimedOut, "header timeout"))??;
    if n == 0 || req_line.len() > MAX_HTTP_HEADER_BYTES {
        return Ok(());
    }

    let mut parts = req_line.trim().split_whitespace();
    let method = parts.next().unwrap_or("").to_ascii_uppercase();
    let raw_target = parts.next().unwrap_or("");

    let mut range_header: Option<String> = None;
    let mut header_bytes = req_line.len();
    loop {
        let mut line = String::new();
        let read_n = tokio::time::timeout(LOOPBACK_HEADER_READ_TIMEOUT, reader.read_line(&mut line))
            .await
            .map_err(|_| std::io::Error::new(std::io::ErrorKind::TimedOut, "header timeout"))??;
        if read_n == 0 || line == "\r\n" || line == "\n" {
            break;
        }
        header_bytes = header_bytes.saturating_add(read_n);
        if header_bytes > MAX_HTTP_HEADER_BYTES {
            let mut s = reader.into_inner();
            let _ = write_simple_http_error(&mut s, "431 Request Header Fields Too Large", "").await;
            return Ok(());
        }
        if let Some((k, v)) = line.split_once(':') {
            if k.trim().eq_ignore_ascii_case("range") {
                range_header = Some(v.trim().to_string());
            }
        }
    }

    let mut stream = reader.into_inner();

    if method != "GET" && method != "HEAD" {
        return write_simple_http_error(&mut stream, "405 Method Not Allowed", "Allow: GET, HEAD\r\n").await;
    }

    let path_only = raw_target.split('?').next().unwrap_or("");
    let Some(token) = path_only.strip_prefix("/lookahead/") else {
        return write_simple_http_error(&mut stream, "404 Not Found", "").await;
    };
    if token.is_empty() {
        return write_simple_http_error(&mut stream, "404 Not Found", "").await;
    }

    let entry_opt = inner
        .lock()
        .ok()
        .and_then(|g| g.entry.as_ref().filter(|e| e.token == token).cloned());
    let Some(entry) = entry_opt else {
        return write_simple_http_error(&mut stream, "404 Not Found", "").await;
    };

    let prefix_len = entry.prefix.len() as u64;
    let total_len = entry.total_len;
    let is_head = method == "HEAD";

    let parsed_range = match range_header.as_deref() {
        Some(hdr) => parse_http_range_header(hdr, total_len),
        None => ParsedHttpRange::None,
    };

    match parsed_range {
        ParsedHttpRange::Unsatisfiable => {
            let extra = match total_len {
                Some(total) => format!("Content-Range: bytes */{total}\r\n"),
                None => "Content-Range: bytes */*\r\n".to_string(),
            };
            write_simple_http_error(&mut stream, "416 Range Not Satisfiable", &extra).await
        }
        ParsedHttpRange::None => {
            let mut headers = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: {}\r\nAccept-Ranges: bytes\r\nCache-Control: no-store\r\nConnection: close\r\n",
                entry.content_type
            );
            if let Some(total) = total_len {
                headers.push_str(&format!("Content-Length: {total}\r\n"));
            }
            headers.push_str("\r\n");
            stream.write_all(headers.as_bytes()).await?;
            if is_head {
                return stream.flush().await;
            }

            let ram_bytes = match total_len {
                Some(total) => (total.min(prefix_len)) as usize,
                None => entry.prefix.len(),
            };
            if ram_bytes > 0 {
                write_ram_slice(&mut stream, &entry.prefix[..ram_bytes]).await?;
            }

            let needs_tail = match total_len {
                Some(total) => (ram_bytes as u64) < total,
                None => true,
            };
            if needs_tail {
                let tail_start = ram_bytes as u64;
                let tail_end = total_len.map(|t| t.saturating_sub(1));
                if let Err(err) = splice_upstream_tail(
                    &mut stream,
                    &client,
                    &entry.remote_url,
                    tail_start,
                    tail_end,
                    &cancel,
                )
                .await
                {
                    debug!("lookahead full-200 tail splice ended: {err}");
                }
            }
            let _ = stream.flush().await;
            Ok(())
        }
        ParsedHttpRange::Satisfiable {
            start,
            end_inclusive,
        } => {
            // Case 1: Fully served inside RAM prefix — zero upstream HTTP round-trip!
            if let Some(end) = end_inclusive {
                if start < prefix_len && end < prefix_len {
                    let content_len = end - start + 1;
                    let total_disp = total_len
                        .map(|t| t.to_string())
                        .unwrap_or_else(|| "*".to_string());
                    let headers = format!(
                        "HTTP/1.1 206 Partial Content\r\nContent-Type: {}\r\nAccept-Ranges: bytes\r\nContent-Range: bytes {start}-{end}/{total_disp}\r\nContent-Length: {content_len}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
                        entry.content_type
                    );
                    stream.write_all(headers.as_bytes()).await?;
                    if !is_head {
                        write_ram_slice(
                            &mut stream,
                            &entry.prefix[start as usize..=(end as usize)],
                        )
                        .await?;
                    }
                    return stream.flush().await;
                }
            }

            // Case 2: Starts inside RAM prefix and spans beyond `prefix_len`.
            if start < prefix_len {
                let total_disp = total_len
                    .map(|t| t.to_string())
                    .unwrap_or_else(|| "*".to_string());
                let mut headers = format!(
                    "HTTP/1.1 206 Partial Content\r\nContent-Type: {}\r\nAccept-Ranges: bytes\r\nCache-Control: no-store\r\nConnection: close\r\n",
                    entry.content_type
                );
                if let Some(end) = end_inclusive {
                    let content_len = end - start + 1;
                    headers.push_str(&format!(
                        "Content-Range: bytes {start}-{end}/{total_disp}\r\nContent-Length: {content_len}\r\n"
                    ));
                }
                headers.push_str("\r\n");
                stream.write_all(headers.as_bytes()).await?;
                if is_head {
                    return stream.flush().await;
                }

                write_ram_slice(&mut stream, &entry.prefix[start as usize..]).await?;
                if let Err(err) = splice_upstream_tail(
                    &mut stream,
                    &client,
                    &entry.remote_url,
                    prefix_len,
                    end_inclusive,
                    &cancel,
                )
                .await
                {
                    debug!("lookahead cross-boundary range splice ended: {err}");
                }
                let _ = stream.flush().await;
                return Ok(());
            }

            // Case 3: Pure upstream Range seek (`start >= prefix_len`).
            if is_head {
                if let Some(end) = end_inclusive {
                    let content_len = end - start + 1;
                    let total_disp = total_len
                        .map(|t| t.to_string())
                        .unwrap_or_else(|| "*".to_string());
                    let headers = format!(
                        "HTTP/1.1 206 Partial Content\r\nContent-Type: {}\r\nAccept-Ranges: bytes\r\nContent-Range: bytes {start}-{end}/{total_disp}\r\nContent-Length: {content_len}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
                        entry.content_type
                    );
                    stream.write_all(headers.as_bytes()).await?;
                    return stream.flush().await;
                }
            }

            let range_hdr = match end_inclusive {
                Some(end) => format!("bytes={start}-{end}"),
                None => format!("bytes={start}-"),
            };
            let upstream = match tokio::select! {
                _ = cancel.cancelled() => return Ok(()),
                r = tokio::time::timeout(UPSTREAM_CONNECT_TIMEOUT, client.get(&entry.remote_url).header(RANGE, range_hdr).send()) => r,
            } {
                Ok(Ok(r)) => r,
                _ => {
                    return write_simple_http_error(&mut stream, "502 Bad Gateway", "").await;
                }
            };

            if upstream.status() == StatusCode::RANGE_NOT_SATISFIABLE {
                let extra = match total_len {
                    Some(total) => format!("Content-Range: bytes */{total}\r\n"),
                    None => "Content-Range: bytes */*\r\n".to_string(),
                };
                return write_simple_http_error(&mut stream, "416 Range Not Satisfiable", &extra)
                    .await;
            }
            if upstream.status() != StatusCode::PARTIAL_CONTENT {
                return write_simple_http_error(&mut stream, "502 Bad Gateway", "").await;
            }

            let cr_header = upstream
                .headers()
                .get(CONTENT_RANGE)
                .and_then(|v| v.to_str().ok())
                .map(|s| s.to_string())
                .or_else(|| {
                    end_inclusive.map(|end| {
                        let total_disp = total_len
                            .map(|t| t.to_string())
                            .unwrap_or_else(|| "*".to_string());
                        format!("bytes {start}-{end}/{total_disp}")
                    })
                });
            let resolved_len = end_inclusive
                .map(|end| end - start + 1)
                .or_else(|| {
                    upstream
                        .headers()
                        .get(CONTENT_LENGTH)
                        .and_then(|v| v.to_str().ok())
                        .and_then(|s| s.trim().parse::<u64>().ok())
                });

            let mut headers = format!(
                "HTTP/1.1 206 Partial Content\r\nContent-Type: {}\r\nAccept-Ranges: bytes\r\nCache-Control: no-store\r\nConnection: close\r\n",
                entry.content_type
            );
            if let Some(cr) = cr_header {
                headers.push_str(&format!("Content-Range: {cr}\r\n"));
            }
            if let Some(cl) = resolved_len {
                headers.push_str(&format!("Content-Length: {cl}\r\n"));
            }
            headers.push_str("\r\n");
            stream.write_all(headers.as_bytes()).await?;
            if is_head {
                return stream.flush().await;
            }

            let mut remaining = resolved_len;
            let mut body = upstream.bytes_stream();
            while let Some(chunk_res) = tokio::select! {
                _ = cancel.cancelled() => None,
                next_item = tokio::time::timeout(UPSTREAM_STREAM_READ_TIMEOUT, body.next()) => {
                    match next_item {
                        Ok(item) => item,
                        Err(_) => None,
                    }
                }
            } {
                let Ok(chunk) = chunk_res else {
                    break;
                };
                if chunk.is_empty() {
                    continue;
                }
                if let Some(ref mut rem) = remaining {
                    if *rem == 0 {
                        break;
                    }
                    let take = (chunk.len() as u64).min(*rem) as usize;
                    stream.write_all(&chunk[..take]).await?;
                    *rem -= take as u64;
                    if *rem == 0 {
                        break;
                    }
                } else {
                    stream.write_all(&chunk).await?;
                }
            }
            let _ = stream.flush().await;
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    async fn spawn_mock_range_server(
        tracks: HashMap<String, Vec<u8>>,
    ) -> (
        u16,
        Arc<Mutex<Vec<(String, Option<String>)>>>,
        CancellationToken,
    ) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let recorded = Arc::new(Mutex::new(Vec::<(String, Option<String>)>::new()));
        let tracks = Arc::new(tracks);
        let cancel = CancellationToken::new();

        let rec_clone = Arc::clone(&recorded);
        let cancel_clone = cancel.clone();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = cancel_clone.cancelled() => break,
                    accepted = listener.accept() => {
                        let Ok((stream, _)) = accepted else { break };
                        let tracks_c = Arc::clone(&tracks);
                        let rec_c = Arc::clone(&rec_clone);
                        tokio::spawn(async move {
                            let mut reader = BufReader::new(stream);
                            let mut req_line = String::new();
                            if reader.read_line(&mut req_line).await.unwrap_or(0) == 0 {
                                return;
                            }
                            let path = req_line.split_whitespace().nth(1).unwrap_or("").to_string();
                            let mut range_hdr: Option<String> = None;
                            loop {
                                let mut line = String::new();
                                if reader.read_line(&mut line).await.unwrap_or(0) == 0
                                    || line == "\r\n"
                                    || line == "\n"
                                {
                                    break;
                                }
                                if let Some((k, v)) = line.split_once(':') {
                                    if k.trim().eq_ignore_ascii_case("range") {
                                        range_hdr = Some(v.trim().to_string());
                                    }
                                }
                            }
                            rec_c.lock().unwrap().push((path.clone(), range_hdr.clone()));
                            let mut stream = reader.into_inner();
                            let Some(data) = tracks_c.get(&path) else {
                                let _ = stream
                                    .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                                    .await;
                                return;
                            };
                            let total = data.len() as u64;
                            if let Some(rh) = range_hdr {
                                match parse_http_range_header(&rh, Some(total)) {
                                    ParsedHttpRange::Satisfiable { start, end_inclusive } => {
                                        let end = end_inclusive.unwrap_or(total - 1).min(total - 1);
                                        let slice = &data[start as usize..=(end as usize)];
                                        let hdr = format!(
                                            "HTTP/1.1 206 Partial Content\r\nContent-Type: audio/flac\r\nAccept-Ranges: bytes\r\nContent-Range: bytes {start}-{end}/{total}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                                            slice.len()
                                        );
                                        let _ = stream.write_all(hdr.as_bytes()).await;
                                        let _ = stream.write_all(slice).await;
                                    }
                                    _ => {
                                        let hdr = format!(
                                            "HTTP/1.1 416 Range Not Satisfiable\r\nContent-Range: bytes */{total}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                                        );
                                        let _ = stream.write_all(hdr.as_bytes()).await;
                                    }
                                }
                            } else {
                                let hdr = format!(
                                    "HTTP/1.1 200 OK\r\nContent-Type: audio/flac\r\nAccept-Ranges: bytes\r\nContent-Length: {total}\r\nConnection: close\r\n\r\n"
                                );
                                let _ = stream.write_all(hdr.as_bytes()).await;
                                let _ = stream.write_all(data).await;
                            }
                            let _ = stream.flush().await;
                        });
                    }
                }
            }
        });

        (port, recorded, cancel)
    }

    async fn wait_for_cached_track(cache: &WirelessLookaheadCache, expected_id: &str) {
        for _ in 0..100 {
            if cache.cached_track_id().as_deref() == Some(expected_id) && cache.cached_bytes() > 0 {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!(
            "timed out waiting for track '{}' to warm (current={:?}, bytes={})",
            expected_id,
            cache.cached_track_id(),
            cache.cached_bytes()
        );
    }

    #[tokio::test]
    async fn lookahead_trigger_threshold_15s_and_max_one_eviction_and_clear() {
        // 1. Trigger threshold boundary checks (`<= 15.0s` remaining, `duration > 1.0s`, `pos >= 0.0`)
        assert!(!WirelessLookaheadCache::should_trigger_lookahead(0.0, 0.5));
        assert!(!WirelessLookaheadCache::should_trigger_lookahead(0.0, 1.0));
        assert!(!WirelessLookaheadCache::should_trigger_lookahead(-0.1, 60.0));
        assert!(!WirelessLookaheadCache::should_trigger_lookahead(f64::NAN, 60.0));
        assert!(!WirelessLookaheadCache::should_trigger_lookahead(10.0, f64::INFINITY));
        assert!(!WirelessLookaheadCache::should_trigger_lookahead(44.9, 60.0));
        assert!(WirelessLookaheadCache::should_trigger_lookahead(45.0, 60.0));
        assert!(WirelessLookaheadCache::should_trigger_lookahead(55.5, 60.0));
        assert!(WirelessLookaheadCache::should_trigger_lookahead(1.1, 2.0));

        // 2. Max-1 eviction and clear semantics against real mock server
        let mut tracks = HashMap::new();
        tracks.insert("/a.flac".to_string(), vec![0x11u8; 64 * 1024]);
        tracks.insert("/b.flac".to_string(), vec![0x22u8; 96 * 1024]);
        let (port, _rec, cancel) = spawn_mock_range_server(tracks).await;

        let url_a = format!("http://127.0.0.1:{port}/a.flac");
        let url_b = format!("http://127.0.0.1:{port}/b.flac");

        let cache = WirelessLookaheadCache::new();
        assert_eq!(cache.cached_track_id(), None);
        assert_eq!(cache.cached_bytes(), 0);

        cache.maybe_warm_next("trk-a", &url_a);
        wait_for_cached_track(&cache, "trk-a").await;
        assert_eq!(cache.cached_bytes(), 64 * 1024);

        // Warming a second track MUST strictly evict track A (max 1 entry in RAM).
        cache.maybe_warm_next("trk-b", &url_b);
        wait_for_cached_track(&cache, "trk-b").await;
        assert_eq!(cache.cached_track_id().as_deref(), Some("trk-b"));
        assert_eq!(cache.cached_bytes(), 96 * 1024);
        assert_eq!(cache.resolve_play_url("trk-a", &url_a), url_a);
        assert!(cache
            .resolve_play_url("trk-b", &url_b)
            .starts_with("http://127.0.0.1:"));

        // Calling clear() drops RAM bytes immediately to 0.
        cache.clear();
        assert_eq!(cache.cached_track_id(), None);
        assert_eq!(cache.cached_bytes(), 0);
        assert_eq!(cache.resolve_play_url("trk-b", &url_b), url_b);

        cancel.cancel();
    }

    #[tokio::test]
    async fn lookahead_splice_loopback_serves_prefix_from_ram_and_continues_upstream_range_206() {
        // 2.5 MiB deterministic non-repeating audio payload (> 2 MiB lookahead prefix cap)
        let total_size = LOOKAHEAD_PREFIX_BYTES + 512 * 1024;
        let payload: Vec<u8> = (0..total_size)
            .map(|i| (((i.wrapping_mul(31)) ^ (i >> 8).wrapping_mul(17)) & 0xFF) as u8)
            .collect();

        let mut tracks = HashMap::new();
        tracks.insert("/master.flac".to_string(), payload.clone());
        let (port, recorded, cancel) = spawn_mock_range_server(tracks).await;
        let remote_url = format!("http://127.0.0.1:{port}/master.flac");

        let cache = WirelessLookaheadCache::new();
        cache.maybe_warm_next("trk-master", &remote_url);
        wait_for_cached_track(&cache, "trk-master").await;
        assert_eq!(cache.cached_bytes(), LOOKAHEAD_PREFIX_BYTES);

        let play_url = cache.resolve_play_url("trk-master", &remote_url);
        assert!(play_url.starts_with("http://127.0.0.1:"));
        assert!(play_url.contains("/lookahead/"));

        let http = Client::builder().no_proxy().build().unwrap();

        // Clear recorded requests after pre-warm so we verify exact upstream splice calls.
        recorded.lock().unwrap().clear();

        // 1. RAM-only Range seek within `[0..4095]` MUST hit 0 upstream requests.
        let r_ram = http
            .get(&play_url)
            .header(RANGE, "bytes=0-4095")
            .send()
            .await
            .unwrap();
        assert_eq!(r_ram.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(
            r_ram
                .headers()
                .get(CONTENT_RANGE)
                .and_then(|v| v.to_str().ok()),
            Some(format!("bytes 0-4095/{total_size}").as_str())
        );
        let ram_bytes = r_ram.bytes().await.unwrap();
        assert_eq!(ram_bytes.as_ref(), &payload[0..4096]);
        assert!(
            recorded.lock().unwrap().is_empty(),
            "in-prefix Range seek must be served purely from RAM with 0 upstream calls"
        );

        // 2. Full `200 OK` download MUST be 100% byte-exact AND fetch ONLY `[2MiB..end]` upstream.
        let r_full = http.get(&play_url).send().await.unwrap();
        assert_eq!(r_full.status(), StatusCode::OK);
        assert_eq!(
            r_full
                .headers()
                .get(CONTENT_LENGTH)
                .and_then(|v| v.to_str().ok()),
            Some(total_size.to_string().as_str())
        );
        let full_bytes = r_full.bytes().await.unwrap();
        assert_eq!(full_bytes.len(), payload.len());
        assert_eq!(full_bytes.as_ref(), payload.as_slice());
        {
            let calls = recorded.lock().unwrap();
            assert_eq!(calls.len(), 1);
            assert_eq!(
                calls[0].1.as_deref(),
                Some(format!("bytes={LOOKAHEAD_PREFIX_BYTES}-{}", total_size - 1).as_str())
            );
        }

        // 3. Cross-boundary Range seek (`[2MiB - 1024 .. 2MiB + 4095]`) splices RAM + upstream 206.
        let cross_start = LOOKAHEAD_PREFIX_BYTES - 1024;
        let cross_end = LOOKAHEAD_PREFIX_BYTES + 4095;
        let r_cross = http
            .get(&play_url)
            .header(RANGE, format!("bytes={cross_start}-{cross_end}"))
            .send()
            .await
            .unwrap();
        assert_eq!(r_cross.status(), StatusCode::PARTIAL_CONTENT);
        let cross_bytes = r_cross.bytes().await.unwrap();
        assert_eq!(cross_bytes.as_ref(), &payload[cross_start..=cross_end]);

        // 4. Past-prefix arbitrary Range seek (`[2MiB + 200_000 .. 2MiB + 210_000]`).
        let far_start = LOOKAHEAD_PREFIX_BYTES + 200_000;
        let far_end = LOOKAHEAD_PREFIX_BYTES + 210_000;
        let r_far = http
            .get(&play_url)
            .header(RANGE, format!("bytes={far_start}-{far_end}"))
            .send()
            .await
            .unwrap();
        assert_eq!(r_far.status(), StatusCode::PARTIAL_CONTENT);
        let far_bytes = r_far.bytes().await.unwrap();
        assert_eq!(far_bytes.as_ref(), &payload[far_start..=far_end]);

        cache.clear();
        assert_eq!(cache.cached_bytes(), 0);
        cancel.cancel();
    }

    #[test]
    fn parse_http_range_header_handles_multibyte_utf8_without_panic() {
        // Multi-byte UTF-8 headers whose byte index 6 falls strictly inside a multi-byte codepoint.
        let mid_codepoint_cases = [
            "bytesÿ=0-10",    // 'ÿ' spans bytes 5..7
            "a字节范围=0-10", // '节' spans bytes 4..7
            "a🎵🎵=0-5",      // second '🎵' spans bytes 5..9
        ];
        for hdr in mid_codepoint_cases {
            assert!(
                !hdr.is_char_boundary(6),
                "test fixture must cross byte index 6 mid-codepoint: {hdr}"
            );
            assert_eq!(
                parse_http_range_header(hdr, Some(1000)),
                ParsedHttpRange::Unsatisfiable
            );
        }

        for hdr in ["字节=0-10", "bÿtes=0-10", "🎵=0-5", "字节范围=0-10", "ÿ", ""] {
            assert_eq!(
                parse_http_range_header(hdr, Some(1000)),
                ParsedHttpRange::Unsatisfiable
            );
        }

        // Valid ASCII Range headers (mixed case, bounded, open-ended, suffix, clamped, invalid).
        assert_eq!(
            parse_http_range_header("bytes=0-10", Some(1000)),
            ParsedHttpRange::Satisfiable {
                start: 0,
                end_inclusive: Some(10),
            }
        );
        assert_eq!(
            parse_http_range_header("  BYTES=100-  ", Some(1000)),
            ParsedHttpRange::Satisfiable {
                start: 100,
                end_inclusive: Some(999),
            }
        );
        assert_eq!(
            parse_http_range_header("Bytes=-50", Some(1000)),
            ParsedHttpRange::Satisfiable {
                start: 950,
                end_inclusive: Some(999),
            }
        );
        assert_eq!(
            parse_http_range_header("bytes=500-9999", Some(1000)),
            ParsedHttpRange::Satisfiable {
                start: 500,
                end_inclusive: Some(999),
            }
        );
        assert_eq!(
            parse_http_range_header("bytes=0-10", None),
            ParsedHttpRange::Satisfiable {
                start: 0,
                end_inclusive: Some(10),
            }
        );
        assert_eq!(
            parse_http_range_header("bytes=1000-1005", Some(1000)),
            ParsedHttpRange::Unsatisfiable
        );
        assert_eq!(
            parse_http_range_header("bytes=0-1, 2-3", Some(1000)),
            ParsedHttpRange::Unsatisfiable
        );
    }

    fn parse_loopback_port(url: &str) -> u16 {
        url.strip_prefix("http://127.0.0.1:")
            .and_then(|rest| rest.split('/').next())
            .and_then(|port_s| port_s.parse::<u16>().ok())
            .expect("expected loopback URL with port")
    }

    #[tokio::test]
    async fn clear_shuts_down_idle_loopback_server_immediately() {
        let payload_a: Vec<u8> = (0..(64 * 1024)).map(|i| (i & 0xFF) as u8).collect();
        let payload_b: Vec<u8> = (0usize..(96 * 1024))
            .map(|i| ((i.wrapping_mul(7) ^ 0x5A) & 0xFF) as u8)
            .collect();

        let mut tracks = HashMap::new();
        tracks.insert("/idle_a.flac".to_string(), payload_a.clone());
        tracks.insert("/idle_b.flac".to_string(), payload_b.clone());
        let (upstream_port, _rec, upstream_cancel) = spawn_mock_range_server(tracks).await;

        let remote_a = format!("http://127.0.0.1:{upstream_port}/idle_a.flac");
        let remote_b = format!("http://127.0.0.1:{upstream_port}/idle_b.flac");

        let cache = WirelessLookaheadCache::new();
        assert!(!cache.has_active_server());

        // 1. Warm and resolve track A -> starts loopback server on `port_a`.
        cache.maybe_warm_next("trk-idle-a", &remote_a);
        wait_for_cached_track(&cache, "trk-idle-a").await;
        let play_url_a = cache.resolve_play_url("trk-idle-a", &remote_a);
        assert!(play_url_a.starts_with("http://127.0.0.1:"));
        assert!(cache.has_active_server());
        let port_a = parse_loopback_port(&play_url_a);

        // 2. Calling clear() while idle shuts down `guard.server` immediately and exits the accept task.
        cache.clear();
        assert!(
            !cache.has_active_server(),
            "clear() must shut down idle loopback server immediately"
        );
        assert_eq!(cache.cached_bytes(), 0);

        let mut listener_released = false;
        for _ in 0..50 {
            if StdTcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, port_a))).is_ok() {
                listener_released = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(
            listener_released,
            "loopback accept task must terminate and release 127.0.0.1:{port_a}"
        );

        // 3. Subsequent warm + resolve cleanly restarts a fresh loopback server and serves bytes.
        cache.maybe_warm_next("trk-idle-b", &remote_b);
        wait_for_cached_track(&cache, "trk-idle-b").await;
        let play_url_b = cache.resolve_play_url("trk-idle-b", &remote_b);
        assert!(play_url_b.starts_with("http://127.0.0.1:"));
        assert!(cache.has_active_server());

        let http = Client::builder().no_proxy().build().unwrap();
        let resp = http.get(&play_url_b).send().await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = resp.bytes().await.unwrap();
        assert_eq!(body.as_ref(), payload_b.as_slice());

        for _ in 0..50 {
            if cache.active_conns.load(Ordering::Acquire) == 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(cache.active_conns.load(Ordering::Acquire), 0);

        // 4. clear() defers shutdown while a splice connection is actively draining and shuts down
        //    automatically once that last active connection drops.
        let port_b = parse_loopback_port(&play_url_b);
        let active_conn = TcpStream::connect(SocketAddr::from((Ipv4Addr::LOCALHOST, port_b)))
            .await
            .unwrap();
        for _ in 0..50 {
            if cache.active_conns.load(Ordering::Acquire) >= 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(cache.active_conns.load(Ordering::Acquire), 1);

        cache.clear();
        assert_eq!(cache.cached_bytes(), 0);
        assert!(
            cache.has_active_server(),
            "clear() must defer loopback shutdown while an active splice connection is draining"
        );

        drop(active_conn);
        for _ in 0..50 {
            if !cache.has_active_server() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(
            !cache.has_active_server(),
            "loopback server must shut down automatically once the last active connection drops"
        );

        upstream_cancel.cancel();
    }
}
