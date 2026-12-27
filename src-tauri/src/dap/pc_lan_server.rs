//! Desktop Home LAN Media Sharing Server (`0.0.0.0:28930` HTTP/1.1 + `0.0.0.0:28931` UDP).
//!
//! Allows paired portable players on the same local network to discover this desktop library,
//! browse albums and tracks, fetch covers, and stream lossless audio files (including PCM WAV
//! slices of virtual `.cue` tracks) directly via HTTP 200 / HTTP 206 byte-range requests.
//!
//! Security guarantees:
//! - Default OFF; only binds network sockets when explicitly enabled.
//! - UDP discovery beacons NEVER include the 4-digit pairing PIN.
//! - Every HTTP API route verifies the 4-digit PIN (`X-HiRes-Pin` or `?pin=`) using a
//!   constant-time XOR fold with zero early-exit timing shortcuts.
//! - Media and cover lookups resolve strictly by SQLite `albumId` / `trackId` — never from
//!   client-supplied filesystem paths.
//! - Audio streaming reads asynchronously in 64 KiB chunks without loading full files into RAM.

use std::fs::File as StdFile;
use std::io::{Read, Seek, SeekFrom};
use std::net::{IpAddr, SocketAddr, UdpSocket as StdUdpSocket};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex as StdMutex, RwLock};
use std::time::Duration;

use serde::Serialize;
use tokio::fs::{self, File};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncSeekExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream, UdpSocket as TokioUdpSocket};
use tokio::sync::{Mutex as AsyncMutex, Semaphore};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};
use uuid::Uuid;

use crate::db::Database;
use crate::error::{AppError, AppResult};
use crate::models::{LocalAlbum, LocalTrack, PcLanServerStatus};

pub const PC_LAN_HTTP_PORT: u16 = 28930;
pub const PC_LAN_UDP_PORT: u16 = 28931;

const PC_LAN_DISCOVER_PROBE_MAGIC: &str = "HIRESDESK_PC_DISCOVER_V1";
const PC_LAN_DISCOVER_REPLY_MAGIC: &str = "HIRESDESK_PC_V1";
const PC_LAN_PROTOCOL_VERSION: u32 = 1;
const PC_LAN_PIN_HEADER: &str = "X-HiRes-Pin";
const PC_LAN_PIN_SECRET_KEY: &str = "pc_lan_server_pin_v1";
const PC_LAN_DEVICE_ID_SECRET_KEY: &str = "pc_lan_device_id_v1";

const STREAM_CHUNK_BYTES: usize = 64 * 1024;
const MAX_REQUEST_LINE_BYTES: usize = 16 * 1024;
const MAX_HEADER_BYTES: usize = 64 * 1024;
const MAX_CONCURRENT_HTTP_CONNECTIONS: usize = 32;
const IDLE_CONNECTION_TIMEOUT: Duration = Duration::from_secs(30);
const STOP_TASK_TIMEOUT: Duration = Duration::from_secs(2);
const WAV_HEADER_BYTES: u64 = 44;
const MAX_WAV_CHUNKS_TO_SCAN: usize = 256;

/// Standard `KSDATAFORMAT_SUBTYPE_PCM` GUID (`00000001-0000-0010-8000-00aa00389b71`).
const WAV_SUBTYPE_PCM: [u8; 16] = [
    0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x10, 0x00, 0x80, 0x00, 0x00, 0xAA, 0x00, 0x38, 0x9B, 0x71,
];

struct ServerRuntimeState {
    enabled: bool,
    running: bool,
    local_ip: Option<String>,
    http_port: u16,
    udp_port: u16,
    error: Option<String>,
    cancel: Option<CancellationToken>,
    http_task: Option<JoinHandle<()>>,
    udp_task: Option<JoinHandle<()>>,
}

#[derive(Clone)]
struct ConnectionContext {
    db: Database,
    pin: Arc<RwLock<String>>,
    device_name: String,
    device_id: String,
    http_port: u16,
}

/// Thread-safe Home LAN Media Sharing HTTP + UDP discovery server.
pub struct PcLanServer {
    db: Database,
    pin: Arc<RwLock<String>>,
    device_id: String,
    device_name: String,
    lifecycle_lock: AsyncMutex<()>,
    runtime: Arc<StdMutex<ServerRuntimeState>>,
}

impl PcLanServer {
    /// Construct a new server in the default OFF state, loading or persisting a CSPRNG 4-digit PIN
    /// and anonymous device ID in `kv_secrets`.
    pub fn new(db: Database) -> Self {
        let pin = match db.get_secret(PC_LAN_PIN_SECRET_KEY) {
            Ok(Some(saved)) if is_valid_pin_format(&saved) => saved.trim().to_string(),
            _ => {
                let fresh = generate_pin_csprng();
                if let Err(err) = db.set_secret(PC_LAN_PIN_SECRET_KEY, &fresh) {
                    warn!("Failed to persist PC LAN pairing PIN: {err}");
                }
                fresh
            }
        };

        let device_id = match db.get_secret(PC_LAN_DEVICE_ID_SECRET_KEY) {
            Ok(Some(saved)) if !saved.trim().is_empty() => saved.trim().to_string(),
            _ => {
                let fresh = Uuid::new_v4().to_string();
                if let Err(err) = db.set_secret(PC_LAN_DEVICE_ID_SECRET_KEY, &fresh) {
                    warn!("Failed to persist PC LAN device ID: {err}");
                }
                fresh
            }
        };

        let device_name = resolve_device_name();

        Self {
            db,
            pin: Arc::new(RwLock::new(pin)),
            device_id,
            device_name,
            lifecycle_lock: AsyncMutex::new(()),
            runtime: Arc::new(StdMutex::new(ServerRuntimeState {
                enabled: false,
                running: false,
                local_ip: None,
                http_port: PC_LAN_HTTP_PORT,
                udp_port: PC_LAN_UDP_PORT,
                error: None,
                cancel: None,
                http_task: None,
                udp_task: None,
            })),
        }
    }

    /// Start listening on the default LAN ports (`28930` TCP / `28931` UDP). Idempotent if running.
    pub async fn start(&self) -> AppResult<PcLanServerStatus> {
        self.start_on_ports(PC_LAN_HTTP_PORT, PC_LAN_UDP_PORT).await
    }

    /// Internal helper allowing tests to bind ephemeral `(0, 0)` ports deterministically.
    pub(crate) async fn start_on_ports(
        &self,
        http_port: u16,
        udp_port: u16,
    ) -> AppResult<PcLanServerStatus> {
        let _guard = self.lifecycle_lock.lock().await;

        let already_running = {
            let rt = lock_runtime(&self.runtime);
            rt.running
                && rt.cancel.as_ref().is_some_and(|c| !c.is_cancelled())
                && rt.http_task.as_ref().is_some_and(|h| !h.is_finished())
                && rt.udp_task.as_ref().is_some_and(|h| !h.is_finished())
        };
        if already_running {
            return Ok(self.status().await);
        }

        // Clean up any stale stopped task handles before binding fresh sockets.
        let (stale_cancel, stale_http, stale_udp) = {
            let mut rt = lock_runtime(&self.runtime);
            (
                rt.cancel.take(),
                rt.http_task.take(),
                rt.udp_task.take(),
            )
        };
        if let Some(tok) = stale_cancel {
            tok.cancel();
        }
        await_task_shutdown(stale_http).await;
        await_task_shutdown(stale_udp).await;

        let tcp_bind = format!("0.0.0.0:{http_port}");
        let tcp_listener = match TcpListener::bind(&tcp_bind).await {
            Ok(listener) => listener,
            Err(err) => {
                let msg = format!("无法监听局域网共享端口 {tcp_bind}: {err}");
                let mut rt = lock_runtime(&self.runtime);
                rt.enabled = false;
                rt.running = false;
                rt.local_ip = None;
                rt.error = Some(msg.clone());
                return Err(AppError::Network(msg));
            }
        };
        let actual_http_port = match tcp_listener.local_addr() {
            Ok(addr) => addr.port(),
            Err(err) => {
                let msg = format!("获取局域网共享 TCP 地址失败: {err}");
                let mut rt = lock_runtime(&self.runtime);
                rt.enabled = false;
                rt.running = false;
                rt.local_ip = None;
                rt.error = Some(msg.clone());
                return Err(AppError::Network(msg));
            }
        };

        let udp_bind = format!("0.0.0.0:{udp_port}");
        let udp_socket = match TokioUdpSocket::bind(&udp_bind).await {
            Ok(sock) => sock,
            Err(err) => {
                drop(tcp_listener);
                let msg = format!("无法监听局域网发现 UDP 端口 {udp_bind}: {err}");
                let mut rt = lock_runtime(&self.runtime);
                rt.enabled = false;
                rt.running = false;
                rt.local_ip = None;
                rt.error = Some(msg.clone());
                return Err(AppError::Network(msg));
            }
        };
        let actual_udp_port = match udp_socket.local_addr() {
            Ok(addr) => addr.port(),
            Err(err) => {
                drop(tcp_listener);
                drop(udp_socket);
                let msg = format!("获取局域网发现 UDP 地址失败: {err}");
                let mut rt = lock_runtime(&self.runtime);
                rt.enabled = false;
                rt.running = false;
                rt.local_ip = None;
                rt.error = Some(msg.clone());
                return Err(AppError::Network(msg));
            }
        };

        let local_ip = detect_lan_ipv4();
        let cancel = CancellationToken::new();

        let udp_cancel = cancel.child_token();
        let udp_dev_name = self.device_name.clone();
        let udp_dev_id = self.device_id.clone();
        let udp_task = tokio::spawn(async move {
            run_udp_discovery_loop(
                udp_socket,
                udp_cancel,
                udp_dev_name,
                udp_dev_id,
                actual_http_port,
                actual_udp_port,
            )
            .await;
        });

        let http_cancel = cancel.child_token();
        let ctx = ConnectionContext {
            db: self.db.clone(),
            pin: Arc::clone(&self.pin),
            device_name: self.device_name.clone(),
            device_id: self.device_id.clone(),
            http_port: actual_http_port,
        };
        let http_task = tokio::spawn(async move {
            run_http_accept_loop(tcp_listener, http_cancel, ctx).await;
        });

        {
            let mut rt = lock_runtime(&self.runtime);
            rt.enabled = true;
            rt.running = true;
            rt.local_ip = Some(local_ip);
            rt.http_port = actual_http_port;
            rt.udp_port = actual_udp_port;
            rt.error = None;
            rt.cancel = Some(cancel);
            rt.http_task = Some(http_task);
            rt.udp_task = Some(udp_task);
        }

        Ok(self.status().await)
    }

    /// Gracefully stop HTTP and UDP tasks, release sockets, and return updated status.
    pub async fn stop(&self) -> PcLanServerStatus {
        let _guard = self.lifecycle_lock.lock().await;

        let (cancel, http_task, udp_task) = {
            let mut rt = lock_runtime(&self.runtime);
            rt.enabled = false;
            rt.running = false;
            rt.local_ip = None;
            rt.error = None;
            (
                rt.cancel.take(),
                rt.http_task.take(),
                rt.udp_task.take(),
            )
        };

        if let Some(tok) = cancel {
            tok.cancel();
        }
        await_task_shutdown(http_task).await;
        await_task_shutdown(udp_task).await;

        self.status().await
    }

    /// Toggle server state cleanly.
    pub async fn set_enabled(&self, enabled: bool) -> AppResult<PcLanServerStatus> {
        if enabled {
            self.start().await
        } else {
            Ok(self.stop().await)
        }
    }

    /// Return live server status with fresh album and track counts queried off the async executor.
    pub async fn status(&self) -> PcLanServerStatus {
        let (enabled, running, local_ip, http_port, udp_port, error) = {
            let rt = lock_runtime(&self.runtime);
            (
                rt.enabled,
                rt.running,
                rt.local_ip.clone(),
                rt.http_port,
                rt.udp_port,
                rt.error.clone(),
            )
        };
        let pin = read_pin(&self.pin);
        let db = self.db.clone();
        let (album_count, track_count) =
            tokio::task::spawn_blocking(move || db.count_library().unwrap_or((0, 0)))
                .await
                .unwrap_or((0, 0));

        PcLanServerStatus {
            enabled,
            running,
            local_ip,
            http_port,
            udp_port,
            pin,
            device_name: self.device_name.clone(),
            device_id: self.device_id.clone(),
            album_count,
            track_count,
            error,
        }
    }

    /// Rotate the 4-digit CSPRNG pairing PIN (guaranteed different from the previous PIN),
    /// persist to `kv_secrets`, and apply immediately to live requests.
    pub async fn regenerate_pin(&self) -> AppResult<PcLanServerStatus> {
        let prev_pin = read_pin(&self.pin);
        let mut next_pin = generate_pin_csprng();
        while next_pin == prev_pin {
            next_pin = generate_pin_csprng();
        }

        let db = self.db.clone();
        let pin_to_store = next_pin.clone();
        tokio::task::spawn_blocking(move || db.set_secret(PC_LAN_PIN_SECRET_KEY, &pin_to_store))
            .await
            .map_err(|e| AppError::Internal(format!("保存配对码任务失败: {e}")))??;

        write_pin(&self.pin, next_pin);
        Ok(self.status().await)
    }

    /// Non-async synchronous cancellation trigger for clean Tauri `RunEvent::Exit` teardown.
    pub fn shutdown_blocking(&self) {
        let mut rt = lock_runtime(&self.runtime);
        if let Some(tok) = rt.cancel.take() {
            tok.cancel();
        }
        if let Some(http_task) = rt.http_task.take() {
            http_task.abort();
        }
        if let Some(udp_task) = rt.udp_task.take() {
            udp_task.abort();
        }
        rt.running = false;
        rt.enabled = false;
        rt.local_ip = None;
    }
}

impl Drop for PcLanServer {
    fn drop(&mut self) {
        self.shutdown_blocking();
    }
}

// ============================================================================
// Internal State, Identity & Auth Helpers
// ============================================================================

fn lock_runtime(
    runtime: &StdMutex<ServerRuntimeState>,
) -> std::sync::MutexGuard<'_, ServerRuntimeState> {
    runtime.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn read_pin(lock: &RwLock<String>) -> String {
    lock.read()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()
}

fn write_pin(lock: &RwLock<String>, new_pin: String) {
    let mut guard = lock
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    *guard = new_pin;
}

async fn await_task_shutdown(handle_opt: Option<JoinHandle<()>>) {
    if let Some(mut handle) = handle_opt {
        if tokio::time::timeout(STOP_TASK_TIMEOUT, &mut handle)
            .await
            .is_err()
        {
            handle.abort();
            let _ = tokio::time::timeout(Duration::from_millis(250), handle).await;
        }
    }
}

fn is_valid_pin_format(pin: &str) -> bool {
    let t = pin.trim();
    t.len() == 4 && t.bytes().all(|b| b.is_ascii_digit())
}

fn generate_pin_csprng() -> String {
    let bytes = *Uuid::new_v4().as_bytes();
    let num = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) % 10_000;
    format!("{num:04}")
}

fn resolve_device_name() -> String {
    std::env::var("COMPUTERNAME")
        .ok()
        .or_else(|| std::env::var("HOSTNAME").ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "HiResDesk PC".to_string())
}

/// Detect active LAN IPv4 address using a non-sending UDP route probe, falling back to `127.0.0.1`.
fn detect_lan_ipv4() -> String {
    if let Ok(sock) = StdUdpSocket::bind("0.0.0.0:0") {
        if sock.connect("8.8.8.8:80").is_ok() {
            if let Ok(local_addr) = sock.local_addr() {
                if let IpAddr::V4(v4) = local_addr.ip() {
                    if !v4.is_loopback() && !v4.is_unspecified() {
                        return v4.to_string();
                    }
                }
            }
        }
    }
    "127.0.0.1".to_string()
}

/// Constant-time PIN verification (`subtle`-style XOR fold over byte slices, zero timing shortcut).
fn verify_pin_constant_time(expected: &str, candidate: &str) -> bool {
    let a = expected.trim().as_bytes();
    let b = candidate.trim().as_bytes();
    let len_diff = (a.len() ^ b.len()) as u64;
    let max_len = a.len().max(b.len());
    let mut byte_diff: u8 = 0;
    for i in 0..max_len {
        let ab = a.get(i).copied().unwrap_or(0);
        let bb = b.get(i).copied().unwrap_or(0);
        byte_diff |= ab ^ bb;
    }
    !a.is_empty() && len_diff == 0 && byte_diff == 0
}

// ============================================================================
// UDP Discovery Loop (`0.0.0.0:28931`)
// ============================================================================

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct DiscoveryBeacon<'a> {
    magic: &'static str,
    device_name: &'a str,
    device_id: &'a str,
    http_port: u16,
    protocol_version: u32,
}

fn is_valid_pc_discovery_probe(raw: &[u8]) -> bool {
    let Ok(text) = std::str::from_utf8(raw) else {
        return false;
    };
    let trimmed = text.trim_matches(|c: char| c.is_whitespace() || c == '\0');
    if trimmed == PC_LAN_DISCOVER_PROBE_MAGIC {
        return true;
    }
    if trimmed.starts_with('{') {
        if let Ok(val) = serde_json::from_str::<serde_json::Value>(trimmed) {
            return val
                .get("magic")
                .and_then(serde_json::Value::as_str)
                .is_some_and(|m| m.trim() == PC_LAN_DISCOVER_PROBE_MAGIC);
        }
    }
    false
}

async fn run_udp_discovery_loop(
    udp_socket: TokioUdpSocket,
    cancel: CancellationToken,
    device_name: String,
    device_id: String,
    http_port: u16,
    udp_port: u16,
) {
    info!("PC LAN UDP discovery responder listening on 0.0.0.0:{udp_port} (httpPort={http_port})");
    let beacon = DiscoveryBeacon {
        magic: PC_LAN_DISCOVER_REPLY_MAGIC,
        device_name: &device_name,
        device_id: &device_id,
        http_port,
        protocol_version: PC_LAN_PROTOCOL_VERSION,
    };
    let reply_bytes = match serde_json::to_vec(&beacon) {
        Ok(bytes) => bytes,
        Err(err) => {
            warn!("Failed to serialize PC LAN discovery beacon: {err}");
            return;
        }
    };

    let mut buf = [0u8; 512];
    loop {
        tokio::select! {
            _ = cancel.cancelled() => {
                break;
            }
            recv_res = udp_socket.recv_from(&mut buf) => {
                match recv_res {
                    Ok((n, peer_addr)) => {
                        if n > 0 && is_valid_pc_discovery_probe(&buf[..n]) {
                            let _ = udp_socket.send_to(&reply_bytes, peer_addr).await;
                        }
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::ConnectionReset => {
                        // Windows WSAECONNRESET from prior ICMP port-unreachable; non-fatal.
                        continue;
                    }
                    Err(err) => {
                        warn!("PC LAN UDP discovery recv_from error: {err}");
                        tokio::select! {
                            _ = cancel.cancelled() => break,
                            _ = tokio::time::sleep(Duration::from_millis(25)) => {}
                        }
                    }
                }
            }
        }
    }
    info!("PC LAN UDP discovery responder stopped on port {udp_port}");
}

// ============================================================================
// HTTP/1.1 Server Accept Loop & Connection Handler (`0.0.0.0:28930`)
// ============================================================================

async fn run_http_accept_loop(
    listener: TcpListener,
    cancel: CancellationToken,
    ctx: ConnectionContext,
) {
    let http_port = ctx.http_port;
    info!("PC LAN HTTP server listening on 0.0.0.0:{http_port}");
    let conn_sem = Arc::new(Semaphore::new(MAX_CONCURRENT_HTTP_CONNECTIONS));

    loop {
        tokio::select! {
            _ = cancel.cancelled() => {
                break;
            }
            accepted = listener.accept() => {
                match accepted {
                    Ok((stream, peer_addr)) => {
                        let sem = Arc::clone(&conn_sem);
                        let conn_ctx = ctx.clone();
                        let conn_cancel = cancel.child_token();
                        tokio::spawn(async move {
                            let Ok(_permit) = sem.acquire_owned().await else {
                                return;
                            };
                            let res = tokio::select! {
                                _ = conn_cancel.cancelled() => Ok(()),
                                r = handle_http_connection(stream, peer_addr, conn_ctx) => r,
                            };
                            if let Err(err) = res {
                                warn!("PC LAN HTTP connection ({peer_addr}) error: {err}");
                            }
                        });
                    }
                    Err(err) => {
                        warn!("PC LAN HTTP accept error: {err}");
                        tokio::select! {
                            _ = cancel.cancelled() => break,
                            _ = tokio::time::sleep(Duration::from_millis(25)) => {}
                        }
                    }
                }
            }
        }
    }
    info!("PC LAN HTTP server stopped on port {http_port}");
}

struct ParsedRequestHead {
    method: String,
    path: String,
    query: String,
    pin_header: Option<String>,
    range_header: Option<String>,
}

async fn read_line_with_timeout(
    reader: &mut BufReader<TcpStream>,
    buf: &mut String,
) -> AppResult<usize> {
    tokio::time::timeout(IDLE_CONNECTION_TIMEOUT, reader.read_line(buf))
        .await
        .map_err(|_| AppError::Network("局域网 HTTP 连接读取超时".to_string()))?
        .map_err(AppError::from)
}

async fn write_all_with_timeout(stream: &mut TcpStream, data: &[u8]) -> AppResult<()> {
    tokio::time::timeout(IDLE_CONNECTION_TIMEOUT, stream.write_all(data))
        .await
        .map_err(|_| AppError::Network("局域网 HTTP 连接写入超时".to_string()))?
        .map_err(AppError::from)?;
    Ok(())
}

async fn finish_response(stream: &mut TcpStream) -> AppResult<()> {
    tokio::time::timeout(IDLE_CONNECTION_TIMEOUT, stream.flush())
        .await
        .map_err(|_| AppError::Network("局域网 HTTP 刷新超时".to_string()))?
        .map_err(AppError::from)?;
    let _ = stream.shutdown().await;
    Ok(())
}

async fn read_request_head(
    reader: &mut BufReader<TcpStream>,
) -> AppResult<Option<ParsedRequestHead>> {
    let mut request_line = String::with_capacity(256);
    let n = read_line_with_timeout(reader, &mut request_line).await?;
    if n == 0 {
        return Ok(None);
    }
    if request_line.len() > MAX_REQUEST_LINE_BYTES {
        return Err(AppError::InvalidInput("HTTP 请求行过长".to_string()));
    }

    let mut parts = request_line.trim().split_whitespace();
    let method = parts
        .next()
        .ok_or_else(|| AppError::Parse("缺少 HTTP Method".to_string()))?
        .to_ascii_uppercase();
    let raw_target = parts
        .next()
        .ok_or_else(|| AppError::Parse("缺少 HTTP 请求路径".to_string()))?;

    let (path, query) = match raw_target.split_once('?') {
        Some((p, q)) => (p.to_string(), q.to_string()),
        None => (raw_target.to_string(), String::new()),
    };

    let mut total_hdr_bytes = n;
    let mut pin_header = None;
    let mut range_header = None;

    loop {
        let mut line = String::new();
        let got = read_line_with_timeout(reader, &mut line).await?;
        if got == 0 {
            break;
        }
        total_hdr_bytes += got;
        if total_hdr_bytes > MAX_HEADER_BYTES {
            return Err(AppError::SecurityViolation("HTTP 请求头过大".to_string()));
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            break;
        }
        if let Some((k, v)) = trimmed.split_once(':') {
            let key = k.trim();
            let val = v.trim();
            if key.eq_ignore_ascii_case(PC_LAN_PIN_HEADER) && !val.is_empty() {
                pin_header = Some(val.to_string());
            } else if key.eq_ignore_ascii_case("range") && !val.is_empty() {
                range_header = Some(val.to_string());
            }
        }
    }

    Ok(Some(ParsedRequestHead {
        method,
        path,
        query,
        pin_header,
        range_header,
    }))
}

fn extract_query_param(query: &str, key: &str) -> Option<String> {
    for pair in query.split('&') {
        if pair.is_empty() {
            continue;
        }
        if let Some((k, v)) = pair.split_once('=') {
            if k == key {
                return urlencoding::decode(v).ok().map(|c| c.into_owned());
            }
        }
    }
    None
}

async fn write_cors_preflight(stream: &mut TcpStream) -> AppResult<()> {
    let resp = "HTTP/1.1 204 No Content\r\n\
         Access-Control-Allow-Origin: *\r\n\
         Access-Control-Allow-Methods: GET, HEAD, OPTIONS\r\n\
         Access-Control-Allow-Headers: Content-Type, Range, X-HiRes-Pin\r\n\
         Access-Control-Expose-Headers: Accept-Ranges, Content-Range, Content-Length, X-HiRes-Cue-Start, X-HiRes-Cue-End\r\n\
         Access-Control-Max-Age: 600\r\n\
         Connection: close\r\n\r\n";
    write_all_with_timeout(stream, resp.as_bytes()).await?;
    finish_response(stream).await
}

async fn write_json_response<T: Serialize>(
    stream: &mut TcpStream,
    status_line: &str,
    body: &T,
    head_only: bool,
) -> AppResult<()> {
    let payload = serde_json::to_vec(body)?;
    let header = format!(
        "HTTP/1.1 {status_line}\r\n\
         Content-Type: application/json; charset=utf-8\r\n\
         Content-Length: {}\r\n\
         Cache-Control: no-store\r\n\
         Access-Control-Allow-Origin: *\r\n\
         Access-Control-Allow-Headers: Content-Type, Range, X-HiRes-Pin\r\n\
         Connection: close\r\n\r\n",
        payload.len()
    );
    write_all_with_timeout(stream, header.as_bytes()).await?;
    if !head_only {
        write_all_with_timeout(stream, &payload).await?;
    }
    finish_response(stream).await
}

async fn write_error_json(
    stream: &mut TcpStream,
    status_line: &str,
    error_code: &str,
    head_only: bool,
) -> AppResult<()> {
    write_json_response(
        stream,
        status_line,
        &serde_json::json!({ "error": error_code }),
        head_only,
    )
    .await
}

async fn handle_http_connection(
    stream: TcpStream,
    _peer_addr: SocketAddr,
    ctx: ConnectionContext,
) -> AppResult<()> {
    let mut reader = BufReader::with_capacity(8 * 1024, stream);
    let Some(head) = read_request_head(&mut reader).await? else {
        return Ok(());
    };

    if head.method == "OPTIONS" {
        return write_cors_preflight(reader.get_mut()).await;
    }

    let head_only = head.method == "HEAD";
    if head.method != "GET" && !head_only {
        return write_error_json(
            reader.get_mut(),
            "405 Method Not Allowed",
            "method_not_allowed",
            false,
        )
        .await;
    }

    // Constant-time PIN authentication on all endpoints (`X-HiRes-Pin` header or `?pin=` query).
    let expected_pin = read_pin(&ctx.pin);
    let provided_pin = head
        .pin_header
        .clone()
        .or_else(|| extract_query_param(&head.query, "pin"));
    let authorized = provided_pin
        .as_deref()
        .is_some_and(|candidate| verify_pin_constant_time(&expected_pin, candidate));
    if !authorized {
        return write_error_json(
            reader.get_mut(),
            "401 Unauthorized",
            "invalid_pin",
            head_only,
        )
        .await;
    }

    match head.path.as_str() {
        "/api/status" => handle_api_status(reader.get_mut(), &ctx, head_only).await,
        "/api/library" => handle_api_library(reader.get_mut(), &ctx, head_only).await,
        "/api/album" => handle_api_album(reader.get_mut(), &ctx, &head.query, head_only).await,
        "/api/cover" => handle_api_cover(reader.get_mut(), &ctx, &head.query, head_only).await,
        "/api/stream" => {
            handle_api_stream(
                reader.get_mut(),
                &ctx,
                &head.query,
                head.range_header.as_deref(),
                head_only,
            )
            .await
        }
        _ => write_error_json(reader.get_mut(), "404 Not Found", "not_found", head_only).await,
    }
}

// ============================================================================
// Wire Response Schemas & API Handlers
// ============================================================================

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ApiStatusPayload<'a> {
    device_name: &'a str,
    device_id: &'a str,
    album_count: u32,
    track_count: u32,
    http_port: u16,
    protocol_version: u32,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ApiAlbumSummary {
    id: String,
    title: String,
    artist: String,
    format_badge: String,
    sample_rate: u32,
    bit_depth: u16,
    track_count: u32,
    total_duration_secs: f64,
    has_cover: bool,
    folder_path: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ApiLibraryPayload {
    albums: Vec<ApiAlbumSummary>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ApiTrackSummary {
    id: String,
    album_id: String,
    disc_no: u32,
    track_no: u32,
    title: String,
    artist: String,
    duration_secs: f64,
    format: String,
    sample_rate: u32,
    bit_depth: u16,
    channels: u16,
    bitrate_kbps: u32,
    is_favorite: bool,
    size_bytes: u64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ApiAlbumDetailPayload {
    album: ApiAlbumSummary,
    tracks: Vec<ApiTrackSummary>,
}

fn album_has_existing_cover(album: &LocalAlbum) -> bool {
    album
        .cover_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .is_some_and(|p| Path::new(p).is_file())
}

fn to_api_album_summary(album: LocalAlbum) -> ApiAlbumSummary {
    let has_cover = album_has_existing_cover(&album);
    ApiAlbumSummary {
        id: album.id,
        title: album.title,
        artist: album.artist,
        format_badge: album.format_badge,
        sample_rate: album.sample_rate,
        bit_depth: album.bit_depth,
        track_count: album.track_count,
        total_duration_secs: album.total_duration_secs,
        has_cover,
        folder_path: album.folder_path,
    }
}

fn is_virtual_cue_track(track: &LocalTrack) -> bool {
    track.cue_path.is_some() && (track.start_secs > 0.0 || track.end_secs.is_some())
}

fn compute_track_stream_size_bytes(track: &LocalTrack) -> u64 {
    let path = Path::new(&track.file_path);
    if is_virtual_cue_track(track) {
        if let Some(slice) = inspect_pcm_wav_cue_slice(path, track.start_secs, track.end_secs) {
            return WAV_HEADER_BYTES.saturating_add(slice.slice_len);
        }
    }
    std::fs::metadata(path).ok().map(|m| m.len()).unwrap_or(0)
}

async fn handle_api_status(
    stream: &mut TcpStream,
    ctx: &ConnectionContext,
    head_only: bool,
) -> AppResult<()> {
    let db = ctx.db.clone();
    let (album_count, track_count) =
        tokio::task::spawn_blocking(move || db.count_library().unwrap_or((0, 0)))
            .await
            .unwrap_or((0, 0));

    let payload = ApiStatusPayload {
        device_name: &ctx.device_name,
        device_id: &ctx.device_id,
        album_count,
        track_count,
        http_port: ctx.http_port,
        protocol_version: PC_LAN_PROTOCOL_VERSION,
    };
    write_json_response(stream, "200 OK", &payload, head_only).await
}

async fn handle_api_library(
    stream: &mut TcpStream,
    ctx: &ConnectionContext,
    head_only: bool,
) -> AppResult<()> {
    let db = ctx.db.clone();
    let albums = tokio::task::spawn_blocking(move || -> AppResult<Vec<ApiAlbumSummary>> {
        let raw_albums = db.list_local_albums(None, None, false)?;
        Ok(raw_albums.into_iter().map(to_api_album_summary).collect())
    })
    .await
    .map_err(|e| AppError::Internal(format!("读取曲库列表失败: {e}")))??;

    write_json_response(stream, "200 OK", &ApiLibraryPayload { albums }, head_only).await
}

async fn handle_api_album(
    stream: &mut TcpStream,
    ctx: &ConnectionContext,
    query: &str,
    head_only: bool,
) -> AppResult<()> {
    let album_id = extract_query_param(query, "id")
        .or_else(|| extract_query_param(query, "albumId"))
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let Some(album_id) = album_id else {
        return write_error_json(stream, "400 Bad Request", "missing_album_id", head_only).await;
    };

    let db = ctx.db.clone();
    let detail_opt = tokio::task::spawn_blocking(move || -> AppResult<Option<ApiAlbumDetailPayload>> {
        let Some(album) = db.get_local_album(&album_id)? else {
            return Ok(None);
        };
        let tracks = db.get_album_tracks(&album.id)?;
        let api_tracks = tracks
            .into_iter()
            .map(|tr| {
                let size_bytes = compute_track_stream_size_bytes(&tr);
                ApiTrackSummary {
                    id: tr.id,
                    album_id: tr.album_id,
                    disc_no: tr.disc_no.max(1),
                    track_no: tr.track_no,
                    title: tr.title,
                    artist: tr.artist,
                    duration_secs: tr.duration_secs,
                    format: tr.format,
                    sample_rate: tr.sample_rate,
                    bit_depth: tr.bit_depth,
                    channels: tr.channels,
                    bitrate_kbps: tr.bitrate_kbps,
                    is_favorite: tr.is_favorite,
                    size_bytes,
                }
            })
            .collect();

        Ok(Some(ApiAlbumDetailPayload {
            album: to_api_album_summary(album),
            tracks: api_tracks,
        }))
    })
    .await
    .map_err(|e| AppError::Internal(format!("读取专辑详情失败: {e}")))??;

    match detail_opt {
        Some(payload) => write_json_response(stream, "200 OK", &payload, head_only).await,
        None => write_error_json(stream, "404 Not Found", "album_not_found", head_only).await,
    }
}

fn detect_image_mime(path: &Path, magic_prefix: &[u8]) -> Option<&'static str> {
    if magic_prefix.len() >= 3
        && magic_prefix[0] == 0xFF
        && magic_prefix[1] == 0xD8
        && magic_prefix[2] == 0xFF
    {
        return Some("image/jpeg");
    }
    if magic_prefix.len() >= 8 && &magic_prefix[0..8] == b"\x89PNG\r\n\x1a\n" {
        return Some("image/png");
    }
    if magic_prefix.len() >= 12
        && &magic_prefix[0..4] == b"RIFF"
        && &magic_prefix[8..12] == b"WEBP"
    {
        return Some("image/webp");
    }
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .as_deref()
    {
        Some("jpg") | Some("jpeg") => Some("image/jpeg"),
        Some("png") => Some("image/png"),
        Some("webp") => Some("image/webp"),
        _ => None,
    }
}

async fn handle_api_cover(
    stream: &mut TcpStream,
    ctx: &ConnectionContext,
    query: &str,
    head_only: bool,
) -> AppResult<()> {
    let album_id = extract_query_param(query, "albumId")
        .or_else(|| extract_query_param(query, "id"))
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let Some(album_id) = album_id else {
        return write_error_json(stream, "400 Bad Request", "missing_album_id", head_only).await;
    };

    // Resolve cover path strictly from the database album record (never from client path input).
    let db = ctx.db.clone();
    let cover_path_opt = tokio::task::spawn_blocking(move || -> AppResult<Option<PathBuf>> {
        let Some(album) = db.get_local_album(&album_id)? else {
            return Ok(None);
        };
        let Some(raw_cover) = album
            .cover_path
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            return Ok(None);
        };
        Ok(Some(PathBuf::from(raw_cover)))
    })
    .await
    .map_err(|e| AppError::Internal(format!("查询专辑封面失败: {e}")))??;

    let Some(cover_path) = cover_path_opt else {
        return write_error_json(stream, "404 Not Found", "cover_not_found", head_only).await;
    };

    let Ok(meta) = fs::metadata(&cover_path).await else {
        return write_error_json(stream, "404 Not Found", "cover_not_found", head_only).await;
    };
    if !meta.is_file() {
        return write_error_json(stream, "404 Not Found", "cover_not_found", head_only).await;
    }
    let total_len = meta.len();

    let Ok(mut file) = File::open(&cover_path).await else {
        return write_error_json(stream, "404 Not Found", "cover_not_found", head_only).await;
    };

    let mut magic_buf = [0u8; 12];
    let mut magic_len = 0usize;
    while magic_len < magic_buf.len() {
        let n = file.read(&mut magic_buf[magic_len..]).await?;
        if n == 0 {
            break;
        }
        magic_len += n;
    }

    let Some(mime) = detect_image_mime(&cover_path, &magic_buf[..magic_len]) else {
        return write_error_json(stream, "404 Not Found", "cover_not_found", head_only).await;
    };

    let header = format!(
        "HTTP/1.1 200 OK\r\n\
         Content-Type: {mime}\r\n\
         Content-Length: {total_len}\r\n\
         Cache-Control: private, max-age=3600\r\n\
         Access-Control-Allow-Origin: *\r\n\
         Connection: close\r\n\r\n"
    );
    write_all_with_timeout(stream, header.as_bytes()).await?;

    if !head_only {
        if magic_len > 0 {
            write_all_with_timeout(stream, &magic_buf[..magic_len]).await?;
        }
        let mut buf = vec![0u8; STREAM_CHUNK_BYTES];
        loop {
            let n = file.read(&mut buf).await?;
            if n == 0 {
                break;
            }
            write_all_with_timeout(stream, &buf[..n]).await?;
        }
    }

    finish_response(stream).await
}

// ============================================================================
// Audio Streaming (`GET` / `HEAD` `/api/stream?trackId=...`)
// ============================================================================

fn audio_mime_from_path(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .as_deref()
    {
        Some("flac") => "audio/flac",
        Some("wav") | Some("wave") => "audio/wav",
        Some("dsf") => "audio/x-dsf",
        Some("dff") => "audio/x-dff",
        Some("aif") | Some("aiff") => "audio/aiff",
        Some("mp3") => "audio/mpeg",
        Some("m4a") | Some("alac") | Some("aac") | Some("mp4") => "audio/mp4",
        Some("ogg") | Some("opus") => "audio/ogg",
        _ => "application/octet-stream",
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ByteRangeOutcome {
    Full,
    Partial { start: u64, end: u64 },
    Unsatisfiable,
}

fn parse_http_byte_range(range_hdr: Option<&str>, total_len: u64) -> ByteRangeOutcome {
    let Some(raw) = range_hdr.map(str::trim).filter(|s| !s.is_empty()) else {
        return ByteRangeOutcome::Full;
    };
    let Some(prefix) = raw.get(..6) else {
        return ByteRangeOutcome::Full;
    };
    if !prefix.eq_ignore_ascii_case("bytes=") {
        return ByteRangeOutcome::Full;
    }
    if total_len == 0 {
        return ByteRangeOutcome::Unsatisfiable;
    }

    let spec_all = &raw[6..];
    let first_range = spec_all.split(',').next().unwrap_or("").trim();
    let Some((start_str, end_str)) = first_range.split_once('-') else {
        return ByteRangeOutcome::Unsatisfiable;
    };
    let start_str = start_str.trim();
    let end_str = end_str.trim();

    if start_str.is_empty() {
        let Ok(suffix) = end_str.parse::<u64>() else {
            return ByteRangeOutcome::Unsatisfiable;
        };
        if suffix == 0 {
            return ByteRangeOutcome::Unsatisfiable;
        }
        let start = total_len.saturating_sub(suffix);
        return ByteRangeOutcome::Partial {
            start,
            end: total_len - 1,
        };
    }

    let Ok(start) = start_str.parse::<u64>() else {
        return ByteRangeOutcome::Unsatisfiable;
    };
    if start >= total_len {
        return ByteRangeOutcome::Unsatisfiable;
    }

    let end = if end_str.is_empty() {
        total_len - 1
    } else {
        let Ok(parsed_end) = end_str.parse::<u64>() else {
            return ByteRangeOutcome::Unsatisfiable;
        };
        if parsed_end < start {
            return ByteRangeOutcome::Unsatisfiable;
        }
        parsed_end.min(total_len - 1)
    };

    ByteRangeOutcome::Partial { start, end }
}

async fn write_416_range_not_satisfiable(stream: &mut TcpStream, total_len: u64) -> AppResult<()> {
    let header = format!(
        "HTTP/1.1 416 Range Not Satisfiable\r\n\
         Content-Range: bytes */{total_len}\r\n\
         Content-Length: 0\r\n\
         Accept-Ranges: bytes\r\n\
         Access-Control-Allow-Origin: *\r\n\
         Connection: close\r\n\r\n"
    );
    write_all_with_timeout(stream, header.as_bytes()).await?;
    finish_response(stream).await
}

async fn handle_api_stream(
    stream: &mut TcpStream,
    ctx: &ConnectionContext,
    query: &str,
    range_hdr: Option<&str>,
    head_only: bool,
) -> AppResult<()> {
    let track_id = extract_query_param(query, "trackId")
        .or_else(|| extract_query_param(query, "id"))
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let Some(track_id) = track_id else {
        return write_error_json(stream, "400 Bad Request", "missing_track_id", head_only).await;
    };

    // Resolve track strictly by trackId in SQLite (zero arbitrary path traversal).
    let db = ctx.db.clone();
    let track_opt = tokio::task::spawn_blocking(move || db.get_local_track(&track_id))
        .await
        .map_err(|e| AppError::Internal(format!("查询曲目失败: {e}")))??;

    let Some(track) = track_opt else {
        return write_error_json(stream, "404 Not Found", "track_not_found", head_only).await;
    };

    let file_path = PathBuf::from(&track.file_path);
    let Ok(meta) = fs::metadata(&file_path).await else {
        return write_error_json(stream, "404 Not Found", "file_not_found", head_only).await;
    };
    if !meta.is_file() {
        return write_error_json(stream, "404 Not Found", "file_not_found", head_only).await;
    }

    if is_virtual_cue_track(&track) {
        let probe_path = file_path.clone();
        let start_secs = track.start_secs;
        let end_secs = track.end_secs;
        let wav_slice_opt = tokio::task::spawn_blocking(move || {
            inspect_pcm_wav_cue_slice(&probe_path, start_secs, end_secs)
        })
        .await
        .ok()
        .flatten();

        if let Some(slice) = wav_slice_opt {
            return stream_pcm_wav_cue_slice(stream, &file_path, slice, range_hdr, head_only).await;
        }

        // Non-WAV CUE backing image (e.g. FLAC/APE): stream backing file with CUE boundary headers.
        let mut extra_headers = format!("X-HiRes-Cue-Start: {:.6}\r\n", track.start_secs.max(0.0));
        if let Some(end_s) = track
            .end_secs
            .filter(|e| e.is_finite() && *e > track.start_secs)
        {
            extra_headers.push_str(&format!("X-HiRes-Cue-End: {end_s:.6}\r\n"));
        }
        return stream_physical_file(
            stream,
            &file_path,
            meta.len(),
            range_hdr,
            head_only,
            &extra_headers,
        )
        .await;
    }

    stream_physical_file(stream, &file_path, meta.len(), range_hdr, head_only, "").await
}

async fn stream_physical_file(
    stream: &mut TcpStream,
    file_path: &Path,
    total_len: u64,
    range_hdr: Option<&str>,
    head_only: bool,
    extra_headers: &str,
) -> AppResult<()> {
    let mime = audio_mime_from_path(file_path);
    let (status_line, start, send_len, content_range_hdr) =
        match parse_http_byte_range(range_hdr, total_len) {
            ByteRangeOutcome::Unsatisfiable => {
                return write_416_range_not_satisfiable(stream, total_len).await;
            }
            ByteRangeOutcome::Full => ("200 OK", 0u64, total_len, String::new()),
            ByteRangeOutcome::Partial { start, end } => (
                "206 Partial Content",
                start,
                end.saturating_sub(start).saturating_add(1),
                format!("Content-Range: bytes {start}-{end}/{total_len}\r\n"),
            ),
        };

    let header = format!(
        "HTTP/1.1 {status_line}\r\n\
         Content-Type: {mime}\r\n\
         Content-Length: {send_len}\r\n\
         Accept-Ranges: bytes\r\n\
         {content_range_hdr}\
         {extra_headers}\
         Access-Control-Allow-Origin: *\r\n\
         Access-Control-Expose-Headers: Accept-Ranges, Content-Range, Content-Length, X-HiRes-Cue-Start, X-HiRes-Cue-End\r\n\
         Connection: close\r\n\r\n"
    );
    write_all_with_timeout(stream, header.as_bytes()).await?;

    if !head_only && send_len > 0 {
        let mut file = File::open(file_path).await?;
        if start > 0 {
            file.seek(SeekFrom::Start(start)).await?;
        }
        let mut remaining = send_len;
        let mut buf = vec![0u8; STREAM_CHUNK_BYTES];
        while remaining > 0 {
            let want = (remaining as usize).min(buf.len());
            let n = file.read(&mut buf[..want]).await?;
            if n == 0 {
                break;
            }
            write_all_with_timeout(stream, &buf[..n]).await?;
            remaining = remaining.saturating_sub(n as u64);
        }
    }

    finish_response(stream).await
}

// ============================================================================
// Virtual `.cue` PCM WAV Header Parser & Zero-Copy Streaming Slice
// ============================================================================

#[derive(Debug, Clone, Copy)]
struct PcmWavCueSlice {
    sample_rate: u32,
    channels: u16,
    bits_per_sample: u16,
    block_align: u16,
    backing_offset: u64,
    slice_len: u64,
}

fn read_at_exact_or_eof(file: &mut StdFile, offset: u64, buf: &mut [u8]) -> Option<usize> {
    if buf.is_empty() {
        return Some(0);
    }
    file.seek(SeekFrom::Start(offset)).ok()?;
    let mut read_total = 0usize;
    while read_total < buf.len() {
        match file.read(&mut buf[read_total..]) {
            Ok(0) => break,
            Ok(n) => read_total += n,
            Err(ref e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return None,
        }
    }
    Some(read_total)
}

/// Inspect a backing uncompressed PCM WAV / RF64 file header (reading only chunk headers, never
/// the PCM payload) and compute the sample-aligned byte window `[backing_offset, backing_offset + slice_len)`.
fn inspect_pcm_wav_cue_slice(
    path: &Path,
    start_secs: f64,
    end_secs: Option<f64>,
) -> Option<PcmWavCueSlice> {
    let mut file = StdFile::open(path).ok()?;
    let file_size = file.metadata().ok()?.len();
    if file_size < 44 {
        return None;
    }

    let mut riff_hdr = [0u8; 12];
    if read_at_exact_or_eof(&mut file, 0, &mut riff_hdr)? < 12 {
        return None;
    }
    let is_rf64 = &riff_hdr[0..4] == b"RF64";
    if (!is_rf64 && &riff_hdr[0..4] != b"RIFF") || &riff_hdr[8..12] != b"WAVE" {
        return None;
    }

    let mut offset: u64 = 12;
    let mut rf64_data_size: Option<u64> = None;
    let mut fmt_info: Option<(u32, u16, u16, u16)> = None;
    let mut data_chunk: Option<(u64, u64)> = None;

    for _ in 0..MAX_WAV_CHUNKS_TO_SCAN {
        if offset.saturating_add(8) > file_size {
            break;
        }
        let mut ck = [0u8; 8];
        if read_at_exact_or_eof(&mut file, offset, &mut ck)? < 8 {
            break;
        }
        let chunk_id = &ck[0..4];
        let raw_size = u32::from_le_bytes([ck[4], ck[5], ck[6], ck[7]]);
        let payload_offset = offset.saturating_add(8);

        if is_rf64 && chunk_id == b"ds64" && raw_size >= 24 {
            let mut ds64 = [0u8; 24];
            if read_at_exact_or_eof(&mut file, payload_offset, &mut ds64)? == 24 {
                rf64_data_size = Some(u64::from_le_bytes([
                    ds64[8], ds64[9], ds64[10], ds64[11], ds64[12], ds64[13], ds64[14], ds64[15],
                ]));
            }
        } else if chunk_id == b"fmt " && raw_size >= 16 {
            let read_len = (raw_size as usize).min(40);
            let mut fmt_buf = [0u8; 40];
            let got = read_at_exact_or_eof(&mut file, payload_offset, &mut fmt_buf[..read_len])?;
            if got >= 16 {
                let format_tag = u16::from_le_bytes([fmt_buf[0], fmt_buf[1]]);
                let channels = u16::from_le_bytes([fmt_buf[2], fmt_buf[3]]);
                let sample_rate =
                    u32::from_le_bytes([fmt_buf[4], fmt_buf[5], fmt_buf[6], fmt_buf[7]]);
                let block_align = u16::from_le_bytes([fmt_buf[12], fmt_buf[13]]);
                let bits_per_sample = u16::from_le_bytes([fmt_buf[14], fmt_buf[15]]);

                let is_uncompressed_pcm = match format_tag {
                    1 => true,
                    0xFFFE if got >= 40 => fmt_buf[24..40] == WAV_SUBTYPE_PCM,
                    _ => false,
                };

                if is_uncompressed_pcm
                    && channels > 0
                    && sample_rate > 0
                    && matches!(bits_per_sample, 8 | 16 | 24 | 32)
                {
                    let effective_block_align = if block_align > 0 {
                        block_align
                    } else {
                        channels.saturating_mul(bits_per_sample / 8)
                    };
                    if effective_block_align > 0 {
                        fmt_info = Some((
                            sample_rate,
                            channels,
                            bits_per_sample,
                            effective_block_align,
                        ));
                    }
                }
            }
        } else if chunk_id == b"data" {
            let declared = if is_rf64 && raw_size == u32::MAX {
                rf64_data_size.unwrap_or_else(|| file_size.saturating_sub(payload_offset))
            } else {
                raw_size as u64
            };
            let clamped = declared.min(file_size.saturating_sub(payload_offset));
            data_chunk = Some((payload_offset, clamped));
        }

        if fmt_info.is_some() && data_chunk.is_some() {
            break;
        }

        let body_size = if is_rf64 && chunk_id == b"data" && raw_size == u32::MAX {
            rf64_data_size.unwrap_or_else(|| file_size.saturating_sub(payload_offset))
        } else {
            raw_size as u64
        };
        let padded = body_size.saturating_add(body_size & 1);
        let next_offset = payload_offset.saturating_add(padded);
        if next_offset <= offset || next_offset >= file_size {
            break;
        }
        offset = next_offset;
    }

    let (sample_rate, channels, bits_per_sample, block_align) = fmt_info?;
    let (data_offset, data_size) = data_chunk?;
    let frame_bytes = block_align as u64;
    let total_frames = data_size / frame_bytes;

    let clean_start = if start_secs.is_finite() && start_secs > 0.0 {
        start_secs
    } else {
        0.0
    };
    let start_frame = ((clean_start * (sample_rate as f64)).round() as u64).min(total_frames);
    let end_frame = match end_secs {
        Some(end_s) if end_s.is_finite() && end_s > clean_start => {
            ((end_s * (sample_rate as f64)).round() as u64)
                .max(start_frame)
                .min(total_frames)
        }
        _ => total_frames,
    };

    let slice_start_byte = start_frame.saturating_mul(frame_bytes);
    let slice_end_byte = end_frame.saturating_mul(frame_bytes);
    let slice_len = slice_end_byte.saturating_sub(slice_start_byte);

    // Ensure the synthesized 44-byte RIFF header length field fits inside u32.
    if slice_len > (u32::MAX - 36) as u64 {
        return None;
    }

    Some(PcmWavCueSlice {
        sample_rate,
        channels,
        bits_per_sample,
        block_align,
        backing_offset: data_offset.saturating_add(slice_start_byte),
        slice_len,
    })
}

fn build_pcm_wav_header_44(slice: PcmWavCueSlice) -> [u8; 44] {
    let data_bytes = slice.slice_len as u32;
    let riff_size = 36u32.saturating_add(data_bytes);
    let byte_rate = slice.sample_rate.saturating_mul(slice.block_align as u32);

    let mut hdr = [0u8; 44];
    hdr[0..4].copy_from_slice(b"RIFF");
    hdr[4..8].copy_from_slice(&riff_size.to_le_bytes());
    hdr[8..12].copy_from_slice(b"WAVE");
    hdr[12..16].copy_from_slice(b"fmt ");
    hdr[16..20].copy_from_slice(&16u32.to_le_bytes());
    hdr[20..22].copy_from_slice(&1u16.to_le_bytes()); // WAVE_FORMAT_PCM
    hdr[22..24].copy_from_slice(&slice.channels.to_le_bytes());
    hdr[24..28].copy_from_slice(&slice.sample_rate.to_le_bytes());
    hdr[28..32].copy_from_slice(&byte_rate.to_le_bytes());
    hdr[32..34].copy_from_slice(&slice.block_align.to_le_bytes());
    hdr[34..36].copy_from_slice(&slice.bits_per_sample.to_le_bytes());
    hdr[36..40].copy_from_slice(b"data");
    hdr[40..44].copy_from_slice(&data_bytes.to_le_bytes());
    hdr
}

async fn stream_pcm_wav_cue_slice(
    stream: &mut TcpStream,
    file_path: &Path,
    slice: PcmWavCueSlice,
    range_hdr: Option<&str>,
    head_only: bool,
) -> AppResult<()> {
    let virtual_total_len = WAV_HEADER_BYTES.saturating_add(slice.slice_len);
    let (status_line, start, send_len, content_range_hdr) =
        match parse_http_byte_range(range_hdr, virtual_total_len) {
            ByteRangeOutcome::Unsatisfiable => {
                return write_416_range_not_satisfiable(stream, virtual_total_len).await;
            }
            ByteRangeOutcome::Full => ("200 OK", 0u64, virtual_total_len, String::new()),
            ByteRangeOutcome::Partial { start, end } => (
                "206 Partial Content",
                start,
                end.saturating_sub(start).saturating_add(1),
                format!("Content-Range: bytes {start}-{end}/{virtual_total_len}\r\n"),
            ),
        };

    let header = format!(
        "HTTP/1.1 {status_line}\r\n\
         Content-Type: audio/wav\r\n\
         Content-Length: {send_len}\r\n\
         Accept-Ranges: bytes\r\n\
         {content_range_hdr}\
         Access-Control-Allow-Origin: *\r\n\
         Access-Control-Expose-Headers: Accept-Ranges, Content-Range, Content-Length\r\n\
         Connection: close\r\n\r\n"
    );
    write_all_with_timeout(stream, header.as_bytes()).await?;

    if !head_only && send_len > 0 {
        let wav_hdr = build_pcm_wav_header_44(slice);
        let mut cursor = start;
        let mut remaining = send_len;

        if cursor < WAV_HEADER_BYTES && remaining > 0 {
            let hdr_start = cursor as usize;
            let hdr_take = ((WAV_HEADER_BYTES as usize) - hdr_start).min(remaining as usize);
            write_all_with_timeout(stream, &wav_hdr[hdr_start..hdr_start + hdr_take]).await?;
            cursor = cursor.saturating_add(hdr_take as u64);
            remaining = remaining.saturating_sub(hdr_take as u64);
        }

        if remaining > 0 {
            let data_rel_offset = cursor.saturating_sub(WAV_HEADER_BYTES);
            let seek_pos = slice.backing_offset.saturating_add(data_rel_offset);
            let mut file = File::open(file_path).await?;
            file.seek(SeekFrom::Start(seek_pos)).await?;

            let mut buf = vec![0u8; STREAM_CHUNK_BYTES];
            while remaining > 0 {
                let want = (remaining as usize).min(buf.len());
                let n = file.read(&mut buf[..want]).await?;
                if n == 0 {
                    break;
                }
                write_all_with_timeout(stream, &buf[..n]).await?;
                remaining = remaining.saturating_sub(n as u64);
            }
        }
    }

    finish_response(stream).await
}

// ============================================================================
// Comprehensive Unit & Integration Tests
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use reqwest::Client;
    use serde_json::Value;

    fn test_http_client() -> Client {
        Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(5))
            .build()
            .expect("build test reqwest client")
    }

    fn build_synthetic_wav_with_junk_chunk(
        sample_rate: u32,
        channels: u16,
        bits_per_sample: u16,
        pcm_payload: &[u8],
    ) -> Vec<u8> {
        let block_align = channels * (bits_per_sample / 8);
        let byte_rate = sample_rate * (block_align as u32);
        // Include an odd-sized 5-byte JUNK chunk (+ 1-byte RIFF padding = 14 bytes total)
        // before `data` to verify RIFF chunk traversal and word alignment.
        let junk_payload = b"JUNK!";
        let junk_chunk_total = 8 + junk_payload.len() + (junk_payload.len() & 1);
        let riff_size = (4 + 24 + junk_chunk_total + 8 + pcm_payload.len()) as u32;

        let mut out = Vec::with_capacity(8 + riff_size as usize);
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

        out.extend_from_slice(b"JUNK");
        out.extend_from_slice(&(junk_payload.len() as u32).to_le_bytes());
        out.extend_from_slice(junk_payload);
        out.push(0u8); // word-alignment pad byte

        out.extend_from_slice(b"data");
        out.extend_from_slice(&(pcm_payload.len() as u32).to_le_bytes());
        out.extend_from_slice(pcm_payload);
        out
    }

    fn seed_test_library(
        db: &Database,
        tmp_dir: &Path,
    ) -> (PathBuf, Vec<u8>, PathBuf, Vec<u8>, PathBuf, Vec<u8>, PathBuf) {
        let now = Utc::now().timestamp();
        let album1_dir = tmp_dir.join("Album_One");
        let album2_dir = tmp_dir.join("Album_Two");
        std::fs::create_dir_all(&album1_dir).expect("create album1_dir");
        std::fs::create_dir_all(&album2_dir).expect("create album2_dir");

        // Cover image (valid JPEG magic header + deterministic payload)
        let cover_path = album1_dir.join("cover.jpg");
        let mut cover_bytes = vec![0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10, b'J', b'F', b'I', b'F'];
        for i in 0..2048usize {
            cover_bytes.push((i % 251) as u8);
        }
        std::fs::write(&cover_path, &cover_bytes).expect("write cover");

        // Normal physical audio file (> 128 KiB to exercise multi-chunk 64 KiB streaming)
        let flac_path = album1_dir.join("01_track.flac");
        let mut flac_bytes = Vec::with_capacity(140_000);
        flac_bytes.extend_from_slice(b"fLaC");
        for i in 4..140_000usize {
            flac_bytes.push(((i * 31 + 17) % 256) as u8);
        }
        std::fs::write(&flac_path, &flac_bytes).expect("write flac");

        // Virtual `.cue` PCM WAV image: 2.0 seconds @ 1000 Hz stereo 16-bit (4 bytes/frame = 8000 PCM bytes)
        let wav_path = album2_dir.join("disc_image.wav");
        let cue_wav_path = album2_dir.join("disc_image.cue");
        std::fs::write(&cue_wav_path, "FILE \"disc_image.wav\" WAVE\n").expect("write cue");
        let sample_rate = 1000u32;
        let channels = 2u16;
        let bits_per_sample = 16u16;
        let total_frames = 2000usize;
        let mut raw_pcm = Vec::with_capacity(total_frames * 4);
        for frame in 0..total_frames {
            let l = (frame as u16).wrapping_mul(3);
            let r = (frame as u16).wrapping_mul(7).wrapping_add(1);
            raw_pcm.extend_from_slice(&l.to_le_bytes());
            raw_pcm.extend_from_slice(&r.to_le_bytes());
        }
        let wav_file_bytes =
            build_synthetic_wav_with_junk_chunk(sample_rate, channels, bits_per_sample, &raw_pcm);
        std::fs::write(&wav_path, &wav_file_bytes).expect("write wav image");

        // Virtual `.cue` non-WAV image (FLAC backing file)
        let cue_flac_path = album2_dir.join("nonwav_image.cue");
        std::fs::write(&cue_flac_path, "FILE \"01_track.flac\" WAVE\n").expect("write cue2");

        let album1 = LocalAlbum {
            id: "alb-1".to_string(),
            title: "Midnight Session".to_string(),
            artist: "Quartet North".to_string(),
            format_badge: "FLAC 24bit/96kHz".to_string(),
            sample_rate: 96_000,
            bit_depth: 24,
            cover_path: Some(cover_path.to_string_lossy().into_owned()),
            cover_updated_at: now,
            folder_path: album1_dir.to_string_lossy().into_owned(),
            track_count: 1,
            total_duration_secs: 245.5,
            is_favorite: true,
            added_at: now,
        };
        let album2 = LocalAlbum {
            id: "alb-2".to_string(),
            title: "Cue Disc Master".to_string(),
            artist: "Studio Ensemble".to_string(),
            format_badge: "WAV 16bit/44.1kHz".to_string(),
            sample_rate,
            bit_depth: bits_per_sample,
            cover_path: None,
            cover_updated_at: 0,
            folder_path: album2_dir.to_string_lossy().into_owned(),
            track_count: 2,
            total_duration_secs: 2.0,
            is_favorite: false,
            added_at: now - 10,
        };
        db.upsert_local_album(&album1).expect("upsert album1");
        db.upsert_local_album(&album2).expect("upsert album2");

        db.replace_album_tracks(
            "alb-1",
            &[LocalTrack {
                id: "trk-phys".to_string(),
                album_id: "alb-1".to_string(),
                disc_no: 1,
                track_no: 1,
                title: "Opening Movement".to_string(),
                artist: "Quartet North".to_string(),
                file_path: flac_path.to_string_lossy().into_owned(),
                cue_path: None,
                start_secs: 0.0,
                end_secs: None,
                duration_secs: 245.5,
                format: "FLAC".to_string(),
                sample_rate: 96_000,
                bit_depth: 24,
                channels: 2,
                bitrate_kbps: 3150,
                is_favorite: true,
                cover_path: None,
            }],
        )
        .expect("insert album1 tracks");

        db.replace_album_tracks(
            "alb-2",
            &[
                LocalTrack {
                    id: "trk-cue-wav".to_string(),
                    album_id: "alb-2".to_string(),
                    disc_no: 1,
                    track_no: 2,
                    title: "Second Slice".to_string(),
                    artist: "Studio Ensemble".to_string(),
                    file_path: wav_path.to_string_lossy().into_owned(),
                    cue_path: Some(cue_wav_path.to_string_lossy().into_owned()),
                    start_secs: 0.5,
                    end_secs: Some(1.25),
                    duration_secs: 0.75,
                    format: "WAV".to_string(),
                    sample_rate,
                    bit_depth: bits_per_sample,
                    channels,
                    bitrate_kbps: 32,
                    is_favorite: false,
                    cover_path: None,
                },
                LocalTrack {
                    id: "trk-cue-flac".to_string(),
                    album_id: "alb-2".to_string(),
                    disc_no: 1,
                    track_no: 3,
                    title: "Non-WAV Cue Track".to_string(),
                    artist: "Studio Ensemble".to_string(),
                    file_path: flac_path.to_string_lossy().into_owned(),
                    cue_path: Some(cue_flac_path.to_string_lossy().into_owned()),
                    start_secs: 12.5,
                    end_secs: Some(42.0),
                    duration_secs: 29.5,
                    format: "FLAC".to_string(),
                    sample_rate: 96_000,
                    bit_depth: 24,
                    channels: 2,
                    bitrate_kbps: 3150,
                    is_favorite: false,
                    cover_path: None,
                },
            ],
        )
        .expect("insert album2 tracks");

        (
            cover_path,
            cover_bytes,
            flac_path,
            flac_bytes,
            wav_path,
            raw_pcm,
            cue_wav_path,
        )
    }

    #[test]
    fn server_type_is_send_sync_and_constant_time_pin_works() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<PcLanServer>();

        assert!(verify_pin_constant_time("0429", "0429"));
        assert!(verify_pin_constant_time("0429", " 0429 "));
        assert!(!verify_pin_constant_time("0429", "0428"));
        assert!(!verify_pin_constant_time("0429", "042"));
        assert!(!verify_pin_constant_time("0429", "04290"));
        assert!(!verify_pin_constant_time("0429", ""));
        assert!(!verify_pin_constant_time("", ""));
    }

    #[tokio::test]
    async fn lifecycle_ephemeral_ports_idempotency_persistence_and_clean_release() {
        let db = Database::new_in_memory().expect("in-memory db");
        let server = PcLanServer::new(db.clone());

        let init_status = server.status().await;
        assert!(!init_status.enabled);
        assert!(!init_status.running);
        assert!(init_status.local_ip.is_none());
        assert_eq!(init_status.http_port, PC_LAN_HTTP_PORT);
        assert_eq!(init_status.udp_port, PC_LAN_UDP_PORT);
        assert!(is_valid_pin_format(&init_status.pin));
        assert!(!init_status.device_id.is_empty());
        assert!(!init_status.device_name.is_empty());

        // Second instance against same DB reloads identical persisted PIN & device_id
        let server2 = PcLanServer::new(db.clone());
        let st2 = server2.status().await;
        assert_eq!(st2.pin, init_status.pin);
        assert_eq!(st2.device_id, init_status.device_id);

        // Ephemeral start
        let started = server.start_on_ports(0, 0).await.expect("start ephemeral");
        assert!(started.enabled);
        assert!(started.running);
        assert!(started.local_ip.is_some());
        assert_ne!(started.http_port, 0);
        assert_ne!(started.udp_port, 0);
        assert!(started.error.is_none());

        // Idempotent start while already running returns same ports without error
        let started_again = server.start_on_ports(0, 0).await.expect("idempotent start");
        assert_eq!(started_again.http_port, started.http_port);
        assert_eq!(started_again.udp_port, started.udp_port);

        let bound_http = started.http_port;
        let bound_udp = started.udp_port;

        // Clean stop releases both TCP and UDP sockets deterministically
        let stopped = server.stop().await;
        assert!(!stopped.enabled);
        assert!(!stopped.running);
        assert!(stopped.local_ip.is_none());

        let rebind_tcp = TcpListener::bind(("0.0.0.0", bound_http)).await;
        assert!(
            rebind_tcp.is_ok(),
            "TCP port {bound_http} should be released after stop()"
        );
        drop(rebind_tcp);

        let rebind_udp = TokioUdpSocket::bind(("0.0.0.0", bound_udp)).await;
        assert!(
            rebind_udp.is_ok(),
            "UDP port {bound_udp} should be released after stop()"
        );
        drop(rebind_udp);

        // Verify set_enabled(false) cleanly stops a running server without touching fixed ports
        let restarted = server.start_on_ports(0, 0).await.expect("restart");
        assert!(restarted.running);
        let disabled = server.set_enabled(false).await.expect("set_enabled false");
        assert!(!disabled.enabled);
        assert!(!disabled.running);
        assert!(disabled.local_ip.is_none());

        // Verify synchronous shutdown_blocking() cleans up without panic
        let restarted2 = server.start_on_ports(0, 0).await.expect("restart2");
        assert!(restarted2.running);
        server.shutdown_blocking();
        let after_shutdown = server.status().await;
        assert!(!after_shutdown.running);
        assert!(!after_shutdown.enabled);
    }

    #[tokio::test]
    async fn udp_discovery_replies_with_beacon_and_never_exposes_pin() {
        let db = Database::new_in_memory().expect("in-memory db");
        // Use a deterministic non-numeric device_id so substring PIN assertions cannot flake
        db.set_secret(PC_LAN_DEVICE_ID_SECRET_KEY, "pc-lan-test-device-uuid")
            .expect("seed device id");
        let server = PcLanServer::new(db);
        let mut status = server.start_on_ports(0, 0).await.expect("start server");
        let port_str = status.http_port.to_string();
        while status.device_name.contains(&status.pin) || port_str.contains(&status.pin) {
            status = server.regenerate_pin().await.expect("roll non-colliding pin");
        }

        let client_udp = TokioUdpSocket::bind("127.0.0.1:0")
            .await
            .expect("bind client udp");
        let target = SocketAddr::from(([127, 0, 0, 1], status.udp_port));

        // Send probe with surrounding whitespace
        client_udp
            .send_to(b"  HIRESDESK_PC_DISCOVER_V1 \r\n", target)
            .await
            .expect("send discovery probe");

        let mut buf = [0u8; 1024];
        let (n, _from) = tokio::time::timeout(Duration::from_secs(2), client_udp.recv_from(&mut buf))
            .await
            .expect("discovery reply timeout")
            .expect("discovery recv_from");

        let reply_text = std::str::from_utf8(&buf[..n]).expect("valid utf8 beacon");
        let json: Value = serde_json::from_str(reply_text).expect("valid json beacon");
        let obj = json.as_object().expect("beacon json object");
        assert_eq!(obj.len(), 5, "discovery beacon must contain strictly 5 fields");

        assert_eq!(json["magic"], "HIRESDESK_PC_V1");
        assert_eq!(json["deviceName"], status.device_name);
        assert_eq!(json["deviceId"], status.device_id);
        assert_eq!(json["httpPort"], status.http_port);
        assert_eq!(json["protocolVersion"], 1);

        // Security iron rule: UDP discovery beacon MUST NEVER contain the PIN
        assert!(json.get("pin").is_none());
        assert!(json.get("pairingPin").is_none());
        assert!(
            !reply_text.contains(&status.pin),
            "UDP discovery reply must never contain PIN '{}' (got: {})",
            status.pin,
            reply_text
        );

        server.stop().await;
    }

    #[tokio::test]
    async fn auth_security_and_live_pin_regeneration() {
        let db = Database::new_in_memory().expect("in-memory db");
        let server = PcLanServer::new(db.clone());
        let status = server.start_on_ports(0, 0).await.expect("start server");
        let base = format!("http://127.0.0.1:{}", status.http_port);
        let client = test_http_client();

        // 1. Missing PIN -> 401 {"error":"invalid_pin"}
        let r_missing = client
            .get(format!("{base}/api/status"))
            .send()
            .await
            .expect("missing pin req");
        assert_eq!(r_missing.status().as_u16(), 401);
        let err_body: Value = r_missing.json().await.expect("401 json");
        assert_eq!(err_body["error"], "invalid_pin");

        // 2. Wrong PIN -> 401
        let wrong_pin = if status.pin == "0000" { "9999" } else { "0000" };
        let r_wrong = client
            .get(format!("{base}/api/status"))
            .header(PC_LAN_PIN_HEADER, wrong_pin)
            .send()
            .await
            .expect("wrong pin req");
        assert_eq!(r_wrong.status().as_u16(), 401);

        // 3. Valid X-HiRes-Pin header -> 200
        let r_hdr = client
            .get(format!("{base}/api/status"))
            .header(PC_LAN_PIN_HEADER, &status.pin)
            .send()
            .await
            .expect("header pin req");
        assert_eq!(r_hdr.status().as_u16(), 200);
        let st_json: Value = r_hdr.json().await.expect("status json");
        assert!(st_json.get("pin").is_none());

        // 4. Valid ?pin= query parameter -> 200
        let r_query = client
            .get(format!("{base}/api/status?pin={}", status.pin))
            .send()
            .await
            .expect("query pin req");
        assert_eq!(r_query.status().as_u16(), 200);

        // 5. Regenerate PIN live -> guaranteed different, old PIN rejected (401), new PIN accepted (200)
        let old_pin = status.pin.clone();
        let updated = server.regenerate_pin().await.expect("regenerate pin");
        assert_ne!(updated.pin, old_pin);
        assert!(is_valid_pin_format(&updated.pin));
        assert_eq!(
            db.get_secret(PC_LAN_PIN_SECRET_KEY)
                .expect("read secret")
                .as_deref(),
            Some(updated.pin.as_str())
        );

        let r_old = client
            .get(format!("{base}/api/status"))
            .header(PC_LAN_PIN_HEADER, &old_pin)
            .send()
            .await
            .expect("old pin req");
        assert_eq!(r_old.status().as_u16(), 401);

        let r_new = client
            .get(format!("{base}/api/status"))
            .header(PC_LAN_PIN_HEADER, &updated.pin)
            .send()
            .await
            .expect("new pin req");
        assert_eq!(r_new.status().as_u16(), 200);

        server.stop().await;
    }

    #[tokio::test]
    async fn api_status_library_album_and_cover_endpoints() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let db = Database::new_in_memory().expect("in-memory db");
        let (_cover_path, cover_bytes, _flac_path, flac_bytes, _wav_path, _raw_pcm, _cue_path) =
            seed_test_library(&db, tmp.path());

        let server = PcLanServer::new(db);
        let status = server.start_on_ports(0, 0).await.expect("start server");
        assert_eq!(status.album_count, 2);
        assert_eq!(status.track_count, 3);

        let base = format!("http://127.0.0.1:{}", status.http_port);
        let client = test_http_client();

        // /api/status
        let st_resp = client
            .get(format!("{base}/api/status"))
            .header(PC_LAN_PIN_HEADER, &status.pin)
            .send()
            .await
            .expect("get status");
        assert_eq!(st_resp.status().as_u16(), 200);
        let st_json: Value = st_resp.json().await.expect("status json");
        assert_eq!(st_json["deviceName"], status.device_name);
        assert_eq!(st_json["deviceId"], status.device_id);
        assert_eq!(st_json["albumCount"], 2);
        assert_eq!(st_json["trackCount"], 3);
        assert_eq!(st_json["httpPort"], status.http_port);
        assert_eq!(st_json["protocolVersion"], 1);

        // /api/library
        let lib_resp = client
            .get(format!("{base}/api/library"))
            .header(PC_LAN_PIN_HEADER, &status.pin)
            .send()
            .await
            .expect("get library");
        assert_eq!(lib_resp.status().as_u16(), 200);
        let lib_json: Value = lib_resp.json().await.expect("library json");
        let albums = lib_json["albums"].as_array().expect("albums array");
        assert_eq!(albums.len(), 2);
        assert_eq!(albums[0]["id"], "alb-1");
        assert_eq!(albums[0]["title"], "Midnight Session");
        assert_eq!(albums[0]["artist"], "Quartet North");
        assert_eq!(albums[0]["formatBadge"], "FLAC 24bit/96kHz");
        assert_eq!(albums[0]["sampleRate"], 96_000);
        assert_eq!(albums[0]["bitDepth"], 24);
        assert_eq!(albums[0]["trackCount"], 1);
        assert_eq!(albums[0]["hasCover"], true);
        assert_eq!(albums[1]["id"], "alb-2");
        assert_eq!(albums[1]["hasCover"], false);

        // /api/album?id=alb-1
        let alb_resp = client
            .get(format!("{base}/api/album?id=alb-1"))
            .header(PC_LAN_PIN_HEADER, &status.pin)
            .send()
            .await
            .expect("get album");
        assert_eq!(alb_resp.status().as_u16(), 200);
        let alb_json: Value = alb_resp.json().await.expect("album json");
        assert_eq!(alb_json["album"]["id"], "alb-1");
        let tracks = alb_json["tracks"].as_array().expect("tracks array");
        assert_eq!(tracks.len(), 1);
        assert_eq!(tracks[0]["id"], "trk-phys");
        assert_eq!(tracks[0]["albumId"], "alb-1");
        assert_eq!(tracks[0]["discNo"], 1);
        assert_eq!(tracks[0]["trackNo"], 1);
        assert_eq!(tracks[0]["title"], "Opening Movement");
        assert_eq!(tracks[0]["format"], "FLAC");
        assert_eq!(tracks[0]["sampleRate"], 96_000);
        assert_eq!(tracks[0]["bitDepth"], 24);
        assert_eq!(tracks[0]["channels"], 2);
        assert_eq!(tracks[0]["bitrateKbps"], 3150);
        assert_eq!(tracks[0]["isFavorite"], true);
        assert_eq!(tracks[0]["sizeBytes"], flac_bytes.len() as u64);

        // /api/album?id=nonexistent -> 404
        let alb_404 = client
            .get(format!("{base}/api/album?id=missing-album"))
            .header(PC_LAN_PIN_HEADER, &status.pin)
            .send()
            .await
            .expect("get missing album");
        assert_eq!(alb_404.status().as_u16(), 404);

        // /api/cover?albumId=alb-1 -> 200 image/jpeg + exact bytes
        let cov_resp = client
            .get(format!("{base}/api/cover?albumId=alb-1"))
            .header(PC_LAN_PIN_HEADER, &status.pin)
            .send()
            .await
            .expect("get cover");
        assert_eq!(cov_resp.status().as_u16(), 200);
        assert_eq!(
            cov_resp
                .headers()
                .get("content-type")
                .and_then(|v| v.to_str().ok()),
            Some("image/jpeg")
        );
        assert_eq!(
            cov_resp
                .headers()
                .get("content-length")
                .and_then(|v| v.to_str().ok()),
            Some(cover_bytes.len().to_string().as_str())
        );
        let got_cover = cov_resp.bytes().await.expect("cover bytes");
        assert_eq!(got_cover.as_ref(), cover_bytes.as_slice());

        // /api/cover?albumId=alb-2 (no cover) -> 404
        let cov_404 = client
            .get(format!("{base}/api/cover?albumId=alb-2"))
            .header(PC_LAN_PIN_HEADER, &status.pin)
            .send()
            .await
            .expect("get missing cover");
        assert_eq!(cov_404.status().as_u16(), 404);

        server.stop().await;
    }

    #[tokio::test]
    async fn api_stream_physical_file_200_206_suffix_416_and_head() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let db = Database::new_in_memory().expect("in-memory db");
        let (_cover_path, _cover_bytes, _flac_path, flac_bytes, _wav_path, _raw_pcm, _cue_path) =
            seed_test_library(&db, tmp.path());

        let server = PcLanServer::new(db);
        let status = server.start_on_ports(0, 0).await.expect("start server");
        let base = format!("http://127.0.0.1:{}", status.http_port);
        let client = test_http_client();
        let total_len = flac_bytes.len();

        // 1. Full 200 OK byte-exact match across multiple 64 KiB chunks
        let full_resp = client
            .get(format!("{base}/api/stream?trackId=trk-phys&pin={}", status.pin))
            .send()
            .await
            .expect("full stream");
        assert_eq!(full_resp.status().as_u16(), 200);
        assert_eq!(
            full_resp
                .headers()
                .get("content-type")
                .and_then(|v| v.to_str().ok()),
            Some("audio/flac")
        );
        assert_eq!(
            full_resp
                .headers()
                .get("accept-ranges")
                .and_then(|v| v.to_str().ok()),
            Some("bytes")
        );
        assert_eq!(
            full_resp
                .headers()
                .get("content-length")
                .and_then(|v| v.to_str().ok()),
            Some(total_len.to_string().as_str())
        );
        let full_body = full_resp.bytes().await.expect("full bytes");
        assert_eq!(full_body.as_ref(), flac_bytes.as_slice());

        // 2. Single Range: bytes=100-199 -> 206 exact slice & Content-Range
        let range_resp = client
            .get(format!("{base}/api/stream?trackId=trk-phys"))
            .header(PC_LAN_PIN_HEADER, &status.pin)
            .header("Range", "bytes=100-199")
            .send()
            .await
            .expect("range 100-199");
        assert_eq!(range_resp.status().as_u16(), 206);
        assert_eq!(
            range_resp
                .headers()
                .get("content-range")
                .and_then(|v| v.to_str().ok()),
            Some(format!("bytes 100-199/{total_len}").as_str())
        );
        assert_eq!(
            range_resp
                .headers()
                .get("content-length")
                .and_then(|v| v.to_str().ok()),
            Some("100")
        );
        let range_body = range_resp.bytes().await.expect("range bytes");
        assert_eq!(range_body.as_ref(), &flac_bytes[100..=199]);

        // 3. Suffix Range: bytes=-16 -> 206 last 16 bytes
        let suffix_resp = client
            .get(format!("{base}/api/stream?trackId=trk-phys"))
            .header(PC_LAN_PIN_HEADER, &status.pin)
            .header("Range", "bytes=-16")
            .send()
            .await
            .expect("suffix range");
        assert_eq!(suffix_resp.status().as_u16(), 206);
        assert_eq!(
            suffix_resp
                .headers()
                .get("content-range")
                .and_then(|v| v.to_str().ok()),
            Some(format!("bytes {}-{}/{total_len}", total_len - 16, total_len - 1).as_str())
        );
        let suffix_body = suffix_resp.bytes().await.expect("suffix bytes");
        assert_eq!(suffix_body.as_ref(), &flac_bytes[total_len - 16..]);

        // 4. Out-of-bounds Range -> 416 with Content-Range: bytes */total
        let oob_resp = client
            .get(format!("{base}/api/stream?trackId=trk-phys"))
            .header(PC_LAN_PIN_HEADER, &status.pin)
            .header("Range", format!("bytes={total_len}-"))
            .send()
            .await
            .expect("oob range");
        assert_eq!(oob_resp.status().as_u16(), 416);
        assert_eq!(
            oob_resp
                .headers()
                .get("content-range")
                .and_then(|v| v.to_str().ok()),
            Some(format!("bytes */{total_len}").as_str())
        );

        // 5. HEAD request returns accurate headers without body
        let head_resp = client
            .head(format!("{base}/api/stream?trackId=trk-phys"))
            .header(PC_LAN_PIN_HEADER, &status.pin)
            .send()
            .await
            .expect("head stream");
        assert_eq!(head_resp.status().as_u16(), 200);
        assert_eq!(
            head_resp
                .headers()
                .get("content-type")
                .and_then(|v| v.to_str().ok()),
            Some("audio/flac")
        );
        assert_eq!(
            head_resp
                .headers()
                .get("content-length")
                .and_then(|v| v.to_str().ok()),
            Some(total_len.to_string().as_str())
        );
        assert_eq!(
            head_resp
                .headers()
                .get("accept-ranges")
                .and_then(|v| v.to_str().ok()),
            Some("bytes")
        );
        let head_body = head_resp.bytes().await.expect("head body");
        assert!(head_body.is_empty());

        // 6. Unknown trackId -> 404 (no path traversal)
        let missing_resp = client
            .get(format!("{base}/api/stream?trackId=../../etc/passwd"))
            .header(PC_LAN_PIN_HEADER, &status.pin)
            .send()
            .await
            .expect("missing track");
        assert_eq!(missing_resp.status().as_u16(), 404);

        server.stop().await;
    }

    #[tokio::test]
    async fn api_stream_virtual_cue_wav_slice_200_206_and_non_wav_fallback() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let db = Database::new_in_memory().expect("in-memory db");
        let (_cover_path, _cover_bytes, _flac_path, flac_bytes, _wav_path, raw_pcm, _cue_path) =
            seed_test_library(&db, tmp.path());

        let server = PcLanServer::new(db);
        let status = server.start_on_ports(0, 0).await.expect("start server");
        let base = format!("http://127.0.0.1:{}", status.http_port);
        let client = test_http_client();

        // Expected slice for start_secs = 0.5, end_secs = 1.25 at 1000 Hz stereo 16-bit (4 bytes/frame):
        // frames 500..1250 -> 750 frames -> 3000 PCM bytes + 44-byte RIFF/WAVE header = 3044 bytes
        let expected_pcm = &raw_pcm[(500 * 4)..(1250 * 4)];
        assert_eq!(expected_pcm.len(), 3000);
        let expected_total = 44 + expected_pcm.len();

        // 1. Full 200 OK virtual WAV slice
        let wav_resp = client
            .get(format!("{base}/api/stream?trackId=trk-cue-wav"))
            .header(PC_LAN_PIN_HEADER, &status.pin)
            .send()
            .await
            .expect("cue wav 200");
        assert_eq!(wav_resp.status().as_u16(), 200);
        assert_eq!(
            wav_resp
                .headers()
                .get("content-type")
                .and_then(|v| v.to_str().ok()),
            Some("audio/wav")
        );
        assert_eq!(
            wav_resp
                .headers()
                .get("content-length")
                .and_then(|v| v.to_str().ok()),
            Some(expected_total.to_string().as_str())
        );

        let full_wav = wav_resp.bytes().await.expect("wav slice bytes");
        assert_eq!(full_wav.len(), expected_total);

        // Verify synthesized 44-byte RIFF/WAVE PCM header
        assert_eq!(&full_wav[0..4], b"RIFF");
        assert_eq!(
            u32::from_le_bytes(full_wav[4..8].try_into().expect("riff size")),
            (36 + expected_pcm.len()) as u32
        );
        assert_eq!(&full_wav[8..12], b"WAVE");
        assert_eq!(&full_wav[12..16], b"fmt ");
        assert_eq!(
            u32::from_le_bytes(full_wav[16..20].try_into().expect("fmt size")),
            16
        );
        assert_eq!(
            u16::from_le_bytes(full_wav[20..22].try_into().expect("pcm tag")),
            1
        );
        assert_eq!(
            u16::from_le_bytes(full_wav[22..24].try_into().expect("channels")),
            2
        );
        assert_eq!(
            u32::from_le_bytes(full_wav[24..28].try_into().expect("sample rate")),
            1000
        );
        assert_eq!(
            u32::from_le_bytes(full_wav[28..32].try_into().expect("byte rate")),
            4000
        );
        assert_eq!(
            u16::from_le_bytes(full_wav[32..34].try_into().expect("block align")),
            4
        );
        assert_eq!(
            u16::from_le_bytes(full_wav[34..36].try_into().expect("bits per sample")),
            16
        );
        assert_eq!(&full_wav[36..40], b"data");
        assert_eq!(
            u32::from_le_bytes(full_wav[40..44].try_into().expect("data size")),
            expected_pcm.len() as u32
        );
        // Verify exact PCM bytes match backing slice
        assert_eq!(&full_wav[44..], expected_pcm);

        // 2. 206 Partial Content straddling the 44-byte WAV header + PCM boundary (bytes 20..=79)
        let straddle_resp = client
            .get(format!("{base}/api/stream?trackId=trk-cue-wav"))
            .header(PC_LAN_PIN_HEADER, &status.pin)
            .header("Range", "bytes=20-79")
            .send()
            .await
            .expect("cue wav straddle 206");
        assert_eq!(straddle_resp.status().as_u16(), 206);
        assert_eq!(
            straddle_resp
                .headers()
                .get("content-range")
                .and_then(|v| v.to_str().ok()),
            Some(format!("bytes 20-79/{expected_total}").as_str())
        );
        let straddle_body = straddle_resp.bytes().await.expect("straddle bytes");
        assert_eq!(straddle_body.as_ref(), &full_wav[20..=79]);

        // 3. 206 Partial Content strictly inside PCM data (bytes 100..=199)
        let pcm_range_resp = client
            .get(format!("{base}/api/stream?trackId=trk-cue-wav"))
            .header(PC_LAN_PIN_HEADER, &status.pin)
            .header("Range", "bytes=100-199")
            .send()
            .await
            .expect("cue wav pcm 206");
        assert_eq!(pcm_range_resp.status().as_u16(), 206);
        let pcm_range_body = pcm_range_resp.bytes().await.expect("pcm range bytes");
        assert_eq!(pcm_range_body.as_ref(), &full_wav[100..=199]);

        // 3b. HEAD on virtual WAV slice returns exact virtual total Content-Length with empty body
        let cue_head = client
            .head(format!("{base}/api/stream?trackId=trk-cue-wav"))
            .header(PC_LAN_PIN_HEADER, &status.pin)
            .send()
            .await
            .expect("cue wav head");
        assert_eq!(cue_head.status().as_u16(), 200);
        assert_eq!(
            cue_head
                .headers()
                .get("content-length")
                .and_then(|v| v.to_str().ok()),
            Some(expected_total.to_string().as_str())
        );
        assert!(cue_head.bytes().await.expect("cue head body").is_empty());

        // 3c. /api/album?id=alb-2 reports exact virtual WAV slice sizeBytes for trk-cue-wav
        let alb2_json: Value = client
            .get(format!("{base}/api/album?id=alb-2"))
            .header(PC_LAN_PIN_HEADER, &status.pin)
            .send()
            .await
            .expect("get alb-2")
            .json()
            .await
            .expect("alb-2 json");
        let alb2_tracks = alb2_json["tracks"].as_array().expect("alb2 tracks");
        assert_eq!(alb2_tracks[0]["id"], "trk-cue-wav");
        assert_eq!(alb2_tracks[0]["sizeBytes"], expected_total as u64);

        // 4. Non-WAV CUE track (FLAC backing file): streams backing file with X-HiRes-Cue-* headers
        let nonwav_resp = client
            .get(format!("{base}/api/stream?trackId=trk-cue-flac"))
            .header(PC_LAN_PIN_HEADER, &status.pin)
            .header("Range", "bytes=0-31")
            .send()
            .await
            .expect("non-wav cue 206");
        assert_eq!(nonwav_resp.status().as_u16(), 206);
        assert_eq!(
            nonwav_resp
                .headers()
                .get("x-hires-cue-start")
                .and_then(|v| v.to_str().ok()),
            Some("12.500000")
        );
        assert_eq!(
            nonwav_resp
                .headers()
                .get("x-hires-cue-end")
                .and_then(|v| v.to_str().ok()),
            Some("42.000000")
        );
        let nonwav_body = nonwav_resp.bytes().await.expect("nonwav bytes");
        assert_eq!(nonwav_body.as_ref(), &flac_bytes[0..=31]);

        server.stop().await;
    }
}
