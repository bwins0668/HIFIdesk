//! Desktop Home LAN Media Sharing Server (`0.0.0.0:28930` HTTP/1.1 + `0.0.0.0:28931` UDP).
//!
//! Allows paired portable players on the same local network to discover this desktop library,
//! browse albums/tracks/playlists, fetch covers, synchronize favorites and playlists, perform
//! cross-device playback handoff, and stream lossless audio files (including on-the-fly virtual
//! `.dsf` streams from uncompressed SACD `.iso` images and lossless PCM WAV slices from `.cue`
//! sheets backed by WAV / RF64 / AIFF / AIFC / FLAC) via HTTP 200 / HTTP 206 byte-range requests.
//!
//! Security guarantees:
//! - Default OFF; only binds network sockets when explicitly enabled.
//! - UDP discovery beacons NEVER include the 4-digit pairing PIN.
//! - Every HTTP API route verifies the 4-digit PIN (`X-HiRes-Pin` or `?pin=`) using a
//!   constant-time XOR fold with zero early-exit timing shortcuts.
//! - Media and cover lookups resolve strictly by SQLite `albumId` / `trackId` — never from
//!   client-supplied filesystem paths.
//! - Audio streaming runs in bounded 64 KiB chunks (`<= 256 KiB` in-flight) with zero temp files.

use std::collections::{HashMap, HashSet};
use std::io::{Read, Seek, SeekFrom};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket as StdUdpSocket};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex, RwLock};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::fs::{self, File};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncSeekExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream, UdpSocket as TokioUdpSocket};
use tokio::sync::{mpsc, Mutex as AsyncMutex, Semaphore};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};
use uuid::Uuid;

use crate::audio::cue_splitter::{
    align_cue_frame_index, probe_lossless_pcm_spec, stream_lossless_pcm_le_range, LosslessPcmSpec,
};
use crate::audio::sacd_iso::{parse_sacd_track_uri, SacdVirtualDsfReader};
use crate::dap::tags::{detect_valid_image_magic, extract_audio_cover};
use crate::db::Database;
use crate::error::{AppError, AppResult};
use crate::models::{
    CollectionJournalBundle, JournalMergeSummary, LanHandoffRequest, LanHandoffResult,
    LanNowPlayingSnapshot, LanTransportCommand, LocalAlbum, LocalTrack, PcLanServerStatus,
    RemoteBookletCatalog, RemoteBookletFileItem, RemoteLyricsResponse,
};

pub const PC_LAN_HTTP_PORT: u16 = 28930;
pub const PC_LAN_UDP_PORT: u16 = 28931;

const PC_LAN_DISCOVER_PROBE_MAGIC: &str = "HIRESDESK_PC_DISCOVER_V1";
const PC_LAN_DISCOVER_REPLY_MAGIC: &str = "HIRESDESK_PC_V1";
const PC_LAN_PROTOCOL_VERSION: u32 = 3;
const PC_LAN_PIN_HEADER: &str = "X-HiRes-Pin";
const PC_LAN_REL_HEADER: &str = "X-HiRes-Rel";
const PC_LAN_PIN_SECRET_KEY: &str = "pc_lan_server_pin_v1";
const PC_LAN_DEVICE_ID_SECRET_KEY: &str = "pc_lan_device_id_v1";

const STREAM_CHUNK_BYTES: usize = 64 * 1024;
const STREAM_CHANNEL_CAPACITY: usize = 4;
const MAX_REQUEST_LINE_BYTES: usize = 16 * 1024;
const MAX_HEADER_BYTES: usize = 64 * 1024;
const MAX_CHUNK_LINE_BYTES: usize = 1024;
const MAX_FAVORITES_BODY_BYTES: usize = 2 * 1024 * 1024;
const MAX_PLAYLISTS_BODY_BYTES: usize = 4 * 1024 * 1024;
const MAX_HANDOFF_BODY_BYTES: usize = 4 * 1024 * 1024;
const MAX_TRANSPORT_BODY_BYTES: usize = 64 * 1024;
const MAX_JOURNAL_BODY_BYTES: usize = 16 * 1024 * 1024;
const MAX_DIFF_BODY_BYTES: usize = 4 * 1024 * 1024;
const MAX_EARLY_ERROR_DRAIN_BYTES: usize = 256 * 1024;
const MAX_CONCURRENT_REVERSE_UPLOADS: usize = 2;
const MAX_REVERSE_UPLOAD_FILE_BYTES: u64 = 8 * 1024 * 1024 * 1024;
const DEFAULT_REVERSE_SCAN_DEBOUNCE_MS: u64 = 1200;
const MIN_REVERSE_UPLOAD_FREE_RESERVE_BYTES: u64 = 64 * 1024 * 1024;
const REVERSE_UPLOAD_SPACE_RECHECK_INTERVAL_BYTES: u64 = 4 * 1024 * 1024;
const MAX_REVERSE_REL_DEPTH: usize = 8;
const MAX_REVERSE_REL_CHARS: usize = 400;
const MAX_CONCURRENT_HTTP_CONNECTIONS: usize = 32;
const IDLE_CONNECTION_TIMEOUT: Duration = Duration::from_secs(30);
const STOP_TASK_TIMEOUT: Duration = Duration::from_secs(2);
const WAV_HEADER_44_BYTES: u64 = 44;
const RF64_HEADER_80_BYTES: u64 = 80;
const MAX_RIFF_WAV_DATA_BYTES: u64 = (u32::MAX - 36) as u64;
const MAX_VIRTUAL_FILENAME_CHARS: usize = 120;
const MIN_FALLBACK_COVER_IMAGE_BYTES: u64 = 5 * 1024;
const MAX_COVER_FILE_BYTES: u64 = 15 * 1024 * 1024;
const MAX_TIER3_TRACK_PROBES: usize = 3;
const MAX_COVER_CACHE_ENTRIES: usize = 20_000;
const STANDARD_COVER_FILENAMES: &[&str] = &[
    "cover.jpg",
    "folder.jpg",
    "front.jpg",
    "album.jpg",
    "cover.jpeg",
    "folder.jpeg",
    "cover.png",
    "folder.png",
    "cover.webp",
    "folder.webp",
];
const COVER_SUBDIR_NAMES: &[&str] = &["artwork", "covers", "cover", "scans", "booklet"];

/// Host bridge connecting the LAN HTTP server to desktop playback state, incoming handoff
/// execution, remote transport control, and frontend library refresh notifications.
pub trait PcLanBridge: Send + Sync + 'static {
    fn now_playing_snapshot(&self) -> LanNowPlayingSnapshot;
    fn apply_incoming_handoff(
        &self,
        req: LanHandoffRequest,
        peer_ip: &str,
    ) -> AppResult<LanHandoffResult>;
    fn pause_playback(&self) -> AppResult<()>;
    fn execute_transport(
        &self,
        cmd: LanTransportCommand,
    ) -> AppResult<LanNowPlayingSnapshot>;
    fn notify_library_changed(&self);
    fn scan_imported_album_dir(&self, _album_dir: &Path) -> AppResult<()> {
        self.notify_library_changed();
        Ok(())
    }
}

type CoverExistenceCache = Arc<RwLock<HashMap<String, (i64, u32, bool)>>>;

struct CachedLibraryResponse {
    db_gen: u64,
    server_gen: u64,
    json_bytes: Arc<Vec<u8>>,
}

type LibrarySnapshotCache = Arc<RwLock<Option<CachedLibraryResponse>>>;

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
    bridge: Arc<RwLock<Option<Arc<dyn PcLanBridge>>>>,
    cover_exists_cache: CoverExistenceCache,
    server_library_gen: Arc<AtomicU64>,
    library_snapshot_cache: LibrarySnapshotCache,
    playlists_snapshot_cache: LibrarySnapshotCache,
    upload_sem: Arc<Semaphore>,
    scan_debounce: Arc<AsyncMutex<HashMap<PathBuf, u64>>>,
    scan_debounce_ms: Arc<AtomicU64>,
    test_free_space_override: Arc<StdMutex<Option<u64>>>,
    cancel: CancellationToken,
    device_name: String,
    device_id: String,
    http_port: u16,
}

/// Thread-safe Home LAN Media Sharing HTTP + UDP discovery server.
pub struct PcLanServer {
    db: Database,
    pin: Arc<RwLock<String>>,
    bridge: Arc<RwLock<Option<Arc<dyn PcLanBridge>>>>,
    server_library_gen: Arc<AtomicU64>,
    library_snapshot_cache: LibrarySnapshotCache,
    playlists_snapshot_cache: LibrarySnapshotCache,
    upload_sem: Arc<Semaphore>,
    scan_debounce: Arc<AsyncMutex<HashMap<PathBuf, u64>>>,
    scan_debounce_ms: Arc<AtomicU64>,
    test_free_space_override: Arc<StdMutex<Option<u64>>>,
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
            bridge: Arc::new(RwLock::new(None)),
            server_library_gen: Arc::new(AtomicU64::new(1)),
            library_snapshot_cache: Arc::new(RwLock::new(None)),
            playlists_snapshot_cache: Arc::new(RwLock::new(None)),
            upload_sem: Arc::new(Semaphore::new(MAX_CONCURRENT_REVERSE_UPLOADS)),
            scan_debounce: Arc::new(AsyncMutex::new(HashMap::new())),
            scan_debounce_ms: Arc::new(AtomicU64::new(DEFAULT_REVERSE_SCAN_DEBOUNCE_MS)),
            test_free_space_override: Arc::new(StdMutex::new(None)),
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

    /// Invalidate the pre-serialized `/api/library` and `/api/playlists` snapshot caches so the
    /// next request rebuilds fresh JSON from SQLite and cover caches.
    pub fn invalidate_library_cache(&self) {
        invalidate_library_cache_parts(
            &self.server_library_gen,
            &self.library_snapshot_cache,
            &self.playlists_snapshot_cache,
        );
    }

    #[cfg(test)]
    pub(crate) fn set_test_free_space_override(&self, bytes: Option<u64>) {
        let mut guard = self
            .test_free_space_override
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *guard = bytes;
    }

    #[cfg(test)]
    pub(crate) fn set_test_scan_debounce_ms(&self, ms: u64) {
        self.scan_debounce_ms.store(ms, Ordering::SeqCst);
    }

    /// Attach or replace the desktop playback/handoff bridge (takes effect immediately even when
    /// the server is already running).
    pub fn set_bridge(&self, bridge: Arc<dyn PcLanBridge>) {
        let mut guard = self
            .bridge
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *guard = Some(bridge);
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

        // Ensure a fresh server start never serves a stale pre-serialized library snapshot.
        self.invalidate_library_cache();

        let http_cancel = cancel.child_token();
        let ctx = ConnectionContext {
            db: self.db.clone(),
            pin: Arc::clone(&self.pin),
            bridge: Arc::clone(&self.bridge),
            cover_exists_cache: Arc::new(RwLock::new(HashMap::new())),
            server_library_gen: Arc::clone(&self.server_library_gen),
            library_snapshot_cache: Arc::clone(&self.library_snapshot_cache),
            playlists_snapshot_cache: Arc::clone(&self.playlists_snapshot_cache),
            upload_sem: Arc::clone(&self.upload_sem),
            scan_debounce: Arc::clone(&self.scan_debounce),
            scan_debounce_ms: Arc::clone(&self.scan_debounce_ms),
            test_free_space_override: Arc::clone(&self.test_free_space_override),
            cancel: http_cancel.clone(),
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

fn read_bridge(lock: &RwLock<Option<Arc<dyn PcLanBridge>>>) -> Option<Arc<dyn PcLanBridge>> {
    lock.read()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()
}

fn invalidate_library_cache_parts(
    server_library_gen: &AtomicU64,
    library_snapshot_cache: &LibrarySnapshotCache,
    playlists_snapshot_cache: &LibrarySnapshotCache,
) {
    server_library_gen.fetch_add(1, Ordering::AcqRel);
    {
        let mut guard = library_snapshot_cache
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *guard = None;
    }
    {
        let mut guard = playlists_snapshot_cache
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *guard = None;
    }
}

fn invalidate_ctx_library_cache(ctx: &ConnectionContext) {
    invalidate_library_cache_parts(
        &ctx.server_library_gen,
        &ctx.library_snapshot_cache,
        &ctx.playlists_snapshot_cache,
    );
}

fn lookup_cached_library_snapshot(
    library_snapshot_cache: &LibrarySnapshotCache,
    db_gen: u64,
    server_gen: u64,
) -> Option<Arc<Vec<u8>>> {
    let guard = library_snapshot_cache
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    guard.as_ref().and_then(|entry| {
        if entry.db_gen == db_gen && entry.server_gen == server_gen {
            Some(Arc::clone(&entry.json_bytes))
        } else {
            None
        }
    })
}

fn normalize_peer_ip(peer: SocketAddr) -> String {
    match peer.ip() {
        IpAddr::V4(v4) => v4.to_string(),
        IpAddr::V6(v6) => {
            let segs = v6.segments();
            if segs[0..5] == [0, 0, 0, 0, 0] && segs[5] == 0xFFFF {
                Ipv4Addr::new(
                    (segs[6] >> 8) as u8,
                    (segs[6] & 0xFF) as u8,
                    (segs[7] >> 8) as u8,
                    (segs[7] & 0xFF) as u8,
                )
                .to_string()
            } else {
                v6.to_string()
            }
        }
    }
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
    x_hires_rel: Option<String>,
    range_header: Option<String>,
    content_length: Option<u64>,
    is_chunked: bool,
    expect_continue: bool,
}

async fn read_bounded_line_with_timeout(
    reader: &mut BufReader<TcpStream>,
    buf: &mut String,
    timeout_dur: Duration,
    max_bytes: usize,
) -> AppResult<usize> {
    let raw = tokio::time::timeout(timeout_dur, async {
        let mut acc: Vec<u8> = Vec::with_capacity(max_bytes.min(256));
        loop {
            let (take, found_newline) = {
                let available = reader.fill_buf().await.map_err(AppError::from)?;
                if available.is_empty() {
                    break;
                }
                if let Some(nl_pos) = available.iter().position(|&b| b == b'\n') {
                    let take = nl_pos + 1;
                    if acc.len().saturating_add(take) > max_bytes {
                        return Err(AppError::SecurityViolation(
                            "HTTP 单行超过安全上限".to_string(),
                        ));
                    }
                    acc.extend_from_slice(&available[..take]);
                    (take, true)
                } else {
                    let avail_len = available.len();
                    if acc.len().saturating_add(avail_len) > max_bytes {
                        return Err(AppError::SecurityViolation(
                            "HTTP 单行超过安全上限".to_string(),
                        ));
                    }
                    acc.extend_from_slice(available);
                    (avail_len, false)
                }
            };
            reader.consume(take);
            if found_newline {
                break;
            }
        }
        Ok::<Vec<u8>, AppError>(acc)
    })
    .await
    .map_err(|_| AppError::Network("局域网 HTTP 连接读取超时".to_string()))??;

    let bytes_read = raw.len();
    if bytes_read > 0 {
        match String::from_utf8(raw) {
            Ok(s) => buf.push_str(&s),
            Err(err) => {
                let lossy = String::from_utf8_lossy(err.as_bytes());
                buf.push_str(&lossy);
            }
        }
    }
    Ok(bytes_read)
}

async fn read_exact_with_timeout(
    reader: &mut BufReader<TcpStream>,
    buf: &mut [u8],
) -> AppResult<()> {
    tokio::time::timeout(IDLE_CONNECTION_TIMEOUT, reader.read_exact(buf))
        .await
        .map_err(|_| AppError::Network("局域网 HTTP 请求体读取超时".to_string()))?
        .map_err(AppError::from)?;
    Ok(())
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
    let n = read_bounded_line_with_timeout(
        reader,
        &mut request_line,
        IDLE_CONNECTION_TIMEOUT,
        MAX_REQUEST_LINE_BYTES,
    )
    .await?;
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
    let mut x_hires_rel = None;
    let mut range_header = None;
    let mut content_length = None;
    let mut is_chunked = false;
    let mut expect_continue = false;

    loop {
        let remaining_hdr_bytes = MAX_HEADER_BYTES.saturating_sub(total_hdr_bytes);
        let mut line = String::new();
        let got = read_bounded_line_with_timeout(
            reader,
            &mut line,
            IDLE_CONNECTION_TIMEOUT,
            remaining_hdr_bytes,
        )
        .await?;
        if got == 0 {
            break;
        }
        total_hdr_bytes = total_hdr_bytes.saturating_add(got);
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
            } else if key.eq_ignore_ascii_case(PC_LAN_REL_HEADER) && !val.is_empty() {
                x_hires_rel = Some(val.to_string());
            } else if key.eq_ignore_ascii_case("range") && !val.is_empty() {
                range_header = Some(val.to_string());
            } else if key.eq_ignore_ascii_case("content-length") && !val.is_empty() {
                let parsed = val
                    .parse::<u64>()
                    .map_err(|_| AppError::Parse("无效的 Content-Length 请求头".to_string()))?;
                content_length = Some(parsed);
            } else if key.eq_ignore_ascii_case("transfer-encoding")
                && val.to_ascii_lowercase().contains("chunked")
            {
                is_chunked = true;
            } else if key.eq_ignore_ascii_case("expect")
                && val.eq_ignore_ascii_case("100-continue")
            {
                expect_continue = true;
            }
        }
    }

    Ok(Some(ParsedRequestHead {
        method,
        path,
        query,
        pin_header,
        x_hires_rel,
        range_header,
        content_length,
        is_chunked,
        expect_continue,
    }))
}

async fn read_bounded_body(
    reader: &mut BufReader<TcpStream>,
    head: &ParsedRequestHead,
    max_bytes: usize,
) -> AppResult<Vec<u8>> {
    if !head.is_chunked {
        let len_u64 = head.content_length.unwrap_or(0);
        if len_u64 > max_bytes as u64 {
            return Err(AppError::SecurityViolation(
                "请求体超过允许大小上限".to_string(),
            ));
        }
    }

    if head.expect_continue {
        write_all_with_timeout(reader.get_mut(), b"HTTP/1.1 100 Continue\r\n\r\n").await?;
        tokio::time::timeout(IDLE_CONNECTION_TIMEOUT, reader.get_mut().flush())
            .await
            .map_err(|_| AppError::Network("局域网 HTTP 刷新超时".to_string()))?
            .map_err(AppError::from)?;
    }

    if head.is_chunked {
        let mut out = Vec::new();
        loop {
            let mut size_line = String::new();
            let got = read_bounded_line_with_timeout(
                reader,
                &mut size_line,
                IDLE_CONNECTION_TIMEOUT,
                MAX_CHUNK_LINE_BYTES,
            )
            .await?;
            if got == 0 {
                break;
            }
            let hex_part = size_line.trim().split(';').next().unwrap_or("").trim();
            let chunk_len = usize::from_str_radix(hex_part, 16)
                .map_err(|_| AppError::Parse("无效的 chunked 长度".to_string()))?;
            if chunk_len == 0 {
                let mut trailer_bytes: usize = 0;
                loop {
                    let mut trailer = String::new();
                    let n = read_bounded_line_with_timeout(
                        reader,
                        &mut trailer,
                        IDLE_CONNECTION_TIMEOUT,
                        MAX_CHUNK_LINE_BYTES,
                    )
                    .await?;
                    if n == 0 || trailer.trim().is_empty() {
                        break;
                    }
                    trailer_bytes = trailer_bytes.saturating_add(n);
                    if trailer_bytes > MAX_HEADER_BYTES {
                        return Err(AppError::SecurityViolation(
                            "HTTP chunked trailer 超过安全上限".to_string(),
                        ));
                    }
                }
                break;
            }
            if out.len().saturating_add(chunk_len) > max_bytes {
                return Err(AppError::SecurityViolation(
                    "请求体超过允许大小上限".to_string(),
                ));
            }
            let prev_len = out.len();
            out.resize(prev_len + chunk_len, 0);
            read_exact_with_timeout(reader, &mut out[prev_len..]).await?;
            let mut crlf = [0u8; 2];
            read_exact_with_timeout(reader, &mut crlf).await?;
        }
        return Ok(out);
    }

    let len = head.content_length.unwrap_or(0) as usize;
    let mut buf = vec![0u8; len];
    if len > 0 {
        read_exact_with_timeout(reader, &mut buf).await?;
    }
    Ok(buf)
}

fn extract_raw_query_param<'a>(query: &'a str, key: &str) -> Option<&'a str> {
    for pair in query.split('&') {
        if pair.is_empty() {
            continue;
        }
        if let Some((k, v)) = pair.split_once('=') {
            if k == key {
                return Some(v);
            }
        }
    }
    None
}

fn extract_query_param(query: &str, key: &str) -> Option<String> {
    extract_raw_query_param(query, key).and_then(|v| urlencoding::decode(v).ok().map(|c| c.into_owned()))
}

async fn write_cors_preflight(stream: &mut TcpStream) -> AppResult<()> {
    let resp = "HTTP/1.1 204 No Content\r\n\
         Access-Control-Allow-Origin: *\r\n\
         Access-Control-Allow-Methods: GET, POST, PUT, HEAD, OPTIONS\r\n\
         Access-Control-Allow-Headers: Content-Type, Range, X-HiRes-Pin, X-HiRes-Rel\r\n\
         Access-Control-Expose-Headers: Accept-Ranges, Content-Range, Content-Length, X-HiRes-Cue-Start, X-HiRes-Cue-End\r\n\
         Access-Control-Max-Age: 600\r\n\
         Connection: close\r\n\r\n";
    write_all_with_timeout(stream, resp.as_bytes()).await?;
    finish_response(stream).await
}

async fn write_raw_json_bytes_response(
    stream: &mut TcpStream,
    status_line: &str,
    payload: &[u8],
    head_only: bool,
) -> AppResult<()> {
    let header = format!(
        "HTTP/1.1 {status_line}\r\n\
         Content-Type: application/json; charset=utf-8\r\n\
         Content-Length: {}\r\n\
         Cache-Control: no-store\r\n\
         Access-Control-Allow-Origin: *\r\n\
         Access-Control-Allow-Headers: Content-Type, Range, X-HiRes-Pin, X-HiRes-Rel\r\n\
         Connection: close\r\n\r\n",
        payload.len()
    );
    write_all_with_timeout(stream, header.as_bytes()).await?;
    if !head_only {
        write_all_with_timeout(stream, payload).await?;
    }
    finish_response(stream).await
}

async fn write_json_response<T: Serialize>(
    stream: &mut TcpStream,
    status_line: &str,
    body: &T,
    head_only: bool,
) -> AppResult<()> {
    let payload = serde_json::to_vec(body)?;
    write_raw_json_bytes_response(stream, status_line, &payload, head_only).await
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
    peer_addr: SocketAddr,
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
    if !matches!(head.method.as_str(), "GET" | "HEAD" | "POST" | "PUT") {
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
        if head.method == "PUT" {
            drain_unread_body_bounded(&mut reader, &head, MAX_EARLY_ERROR_DRAIN_BYTES).await;
        }
        return write_error_json(
            reader.get_mut(),
            "401 Unauthorized",
            "invalid_pin",
            head_only,
        )
        .await;
    }

    let peer_ip = normalize_peer_ip(peer_addr);

    match (head.method.as_str(), head.path.as_str()) {
        ("GET" | "HEAD", "/api/status") => handle_api_status(reader.get_mut(), &ctx, head_only).await,
        ("GET" | "HEAD", "/api/library") => handle_api_library(reader.get_mut(), &ctx, head_only).await,
        ("GET" | "HEAD", "/api/album") => {
            handle_api_album(reader.get_mut(), &ctx, &head.query, head_only).await
        }
        ("GET" | "HEAD", "/api/cover") => {
            handle_api_cover(reader.get_mut(), &ctx, &head.query, head_only).await
        }
        ("GET" | "HEAD", "/api/stream") => {
            handle_api_stream(
                reader.get_mut(),
                &ctx,
                &head.query,
                head.range_header.as_deref(),
                head_only,
            )
            .await
        }
        ("GET" | "HEAD", "/api/lyrics") => {
            handle_api_lyrics(reader.get_mut(), &ctx, &head.query, head_only).await
        }
        ("GET" | "HEAD", "/api/booklet") => {
            handle_api_booklet(reader.get_mut(), &ctx, &head.query, head_only).await
        }
        ("GET" | "HEAD", "/api/booklet/file") => {
            handle_api_booklet_file(
                reader.get_mut(),
                &ctx,
                &head.query,
                head.range_header.as_deref(),
                head_only,
            )
            .await
        }
        ("GET" | "HEAD", "/api/playlists") => {
            handle_api_playlists(reader.get_mut(), &ctx, head_only).await
        }
        ("GET" | "HEAD", "/api/now-playing") => {
            handle_api_now_playing(reader.get_mut(), &ctx, head_only).await
        }
        ("POST", "/api/pause") | ("POST", "/api/playback/pause") => {
            handle_api_pause(&mut reader, &head, &ctx).await
        }
        ("POST", "/api/transport") => {
            handle_api_transport(&mut reader, &head, &ctx).await
        }
        ("POST", "/api/favorites/sync") => {
            handle_api_favorites_sync(&mut reader, &head, &ctx).await
        }
        ("POST", "/api/playlists/sync") => {
            handle_api_playlists_sync(&mut reader, &head, &ctx).await
        }
        ("POST", "/api/journal/sync") => {
            handle_api_journal_sync(&mut reader, &head, &ctx).await
        }
        ("POST", "/api/handoff") => {
            handle_api_handoff(&mut reader, &head, &ctx, &peer_ip).await
        }
        ("POST", "/api/diff") => {
            handle_api_diff(&mut reader, &head, &ctx).await
        }
        ("PUT", "/api/upload") => {
            handle_api_upload(&mut reader, &head, &ctx).await
        }
        (
            _,
            "/api/status"
            | "/api/library"
            | "/api/album"
            | "/api/cover"
            | "/api/stream"
            | "/api/lyrics"
            | "/api/booklet"
            | "/api/booklet/file"
            | "/api/playlists"
            | "/api/now-playing"
            | "/api/pause"
            | "/api/playback/pause"
            | "/api/transport"
            | "/api/favorites/sync"
            | "/api/playlists/sync"
            | "/api/journal/sync"
            | "/api/handoff"
            | "/api/diff"
            | "/api/upload",
        ) => {
            if head.method == "PUT" {
                drain_unread_body_bounded(&mut reader, &head, MAX_EARLY_ERROR_DRAIN_BYTES).await;
            }
            write_error_json(
                reader.get_mut(),
                "405 Method Not Allowed",
                "method_not_allowed",
                head_only,
            )
            .await
        }
        _ => {
            if head.method == "PUT" {
                drain_unread_body_bounded(&mut reader, &head, MAX_EARLY_ERROR_DRAIN_BYTES).await;
            }
            write_error_json(reader.get_mut(), "404 Not Found", "not_found", head_only).await
        }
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
    free_bytes: u64,
    total_bytes: u64,
    target_dir: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ApiAlbumSummary {
    id: String,
    title: String,
    artist: String,
    format_spec: String,
    format_badge: String,
    sample_rate: u32,
    bit_depth: u16,
    track_count: u32,
    total_duration_secs: f64,
    relative_path: String,
    folder_name: String,
    folder_path: String,
    has_cover: bool,
    is_favorite: bool,
    total_bytes: u64,
    composer: String,
    label: String,
    catalog_no: String,
    release_year: u32,
    official_dr: Option<u8>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ApiLibraryPayload<'a> {
    device_name: &'a str,
    device_id: &'a str,
    track_count: u32,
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
    album: String,
    file_name: String,
    relative_path: String,
    duration_secs: f64,
    format: String,
    sample_rate: u32,
    bit_depth: u16,
    channels: u16,
    bitrate_kbps: u32,
    is_favorite: bool,
    size_bytes: u64,
    composer: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ApiAlbumDetailPayload {
    album: ApiAlbumSummary,
    tracks: Vec<ApiTrackSummary>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ApiPlaylistEntry {
    id: String,
    name: String,
    track_count: u32,
    m3u8: String,
    tracks: Vec<ApiTrackSummary>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ApiPlaylistsResponse {
    ok: bool,
    playlists: Vec<ApiPlaylistEntry>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ApiFavoriteTrackRef {
    #[serde(default, alias = "path", alias = "filePath", alias = "rel")]
    relative_path: Option<String>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    artist: Option<String>,
    #[serde(default)]
    album: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ApiFavoriteAlbumRef {
    #[serde(default, alias = "relativeDir", alias = "path", alias = "folderPath")]
    relative_path: Option<String>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    artist: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ApiFavoritesSyncRequest {
    #[serde(default)]
    tracks: Vec<ApiFavoriteTrackRef>,
    #[serde(default)]
    albums: Vec<ApiFavoriteAlbumRef>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
enum ApiPlaylistTrackRef {
    PathOnly(String),
    Structured {
        #[serde(default)]
        id: Option<String>,
        #[serde(default, alias = "path", alias = "relativePath", alias = "filePath")]
        rel: Option<String>,
        #[serde(default)]
        title: Option<String>,
        #[serde(default)]
        artist: Option<String>,
        #[serde(default)]
        album: Option<String>,
        #[serde(default, alias = "track_no")]
        track_no: Option<u32>,
    },
}

const fn default_playlist_replace() -> bool {
    true
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ApiPlaylistItemPayload {
    #[serde(default)]
    name: String,
    #[serde(default)]
    m3u8: Option<String>,
    #[serde(default)]
    tracks: Vec<ApiPlaylistTrackRef>,
    #[serde(default = "default_playlist_replace")]
    replace: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
enum ApiPlaylistSyncPayload {
    Batch {
        playlists: Vec<ApiPlaylistItemPayload>,
    },
    Single(ApiPlaylistItemPayload),
}

enum ResolvedAlbumCover {
    File { path: PathBuf, mime: &'static str },
    Embedded { bytes: Vec<u8>, mime: &'static str },
}

fn mime_from_image_ext(ext: &str) -> &'static str {
    match ext.to_ascii_lowercase().as_str() {
        "png" => "image/png",
        "webp" => "image/webp",
        _ => "image/jpeg",
    }
}

fn is_supported_image_extension(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .is_some_and(|ext| matches!(ext.as_str(), "jpg" | "jpeg" | "png" | "webp"))
}

fn read_file_magic_prefix(path: &Path, buf: &mut [u8; 16]) -> Option<usize> {
    let mut file = std::fs::File::open(path).ok()?;
    let mut total = 0usize;
    while total < buf.len() {
        match file.read(&mut buf[total..]) {
            Ok(0) => break,
            Ok(n) => total += n,
            Err(ref e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return None,
        }
    }
    Some(total)
}

/// Tier 1: Validate an explicit `album.cover_path` file (existing, non-empty, valid JPEG/PNG/WebP
/// by magic bytes or extension).
fn validate_tier1_cover_file(path: &Path) -> Option<&'static str> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() == 0 {
        return None;
    }
    let mut prefix = [0u8; 16];
    let n = read_file_magic_prefix(path, &mut prefix)?;
    detect_image_mime(path, &prefix[..n])
}

/// Validate a candidate cover file via strict magic bytes (`detect_valid_image_magic`),
/// requiring `min_bytes <= file_len <= MAX_COVER_FILE_BYTES`.
fn validate_magic_image_file(path: &Path, min_bytes: u64) -> Option<&'static str> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() {
        return None;
    }
    let len = meta.len();
    if len < min_bytes.max(16) || len > MAX_COVER_FILE_BYTES {
        return None;
    }
    let mut prefix = [0u8; 16];
    let n = read_file_magic_prefix(path, &mut prefix)?;
    let ext = detect_valid_image_magic(&prefix[..n])?;
    Some(mime_from_image_ext(ext))
}

struct ScannedCoverDir {
    files: Vec<(String, PathBuf)>,
}

fn scan_cover_dir_files(dir: &Path) -> ScannedCoverDir {
    let mut files = Vec::new();
    let Ok(rd) = std::fs::read_dir(dir) else {
        return ScannedCoverDir { files };
    };
    for entry in rd.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if !ft.is_file() {
            continue;
        }
        let name_os = entry.file_name();
        let Some(name_str) = name_os.to_str() else {
            continue;
        };
        if name_str.starts_with('.') {
            continue;
        }
        files.push((name_str.to_ascii_lowercase(), entry.path()));
    }
    files.sort_by(|a, b| a.0.cmp(&b.0));
    ScannedCoverDir { files }
}

fn find_standard_cover_in_scanned(dir: &ScannedCoverDir) -> Option<(PathBuf, &'static str)> {
    for &std_name in STANDARD_COVER_FILENAMES {
        if let Some((_, path)) = dir.files.iter().find(|(lower, _)| lower == std_name) {
            if let Some(mime) = validate_magic_image_file(path, 16) {
                return Some((path.clone(), mime));
            }
        }
    }
    None
}

fn find_fallback_image_in_scanned(dir: &ScannedCoverDir) -> Option<(PathBuf, &'static str)> {
    for (_, path) in &dir.files {
        if !is_supported_image_extension(path) {
            continue;
        }
        if let Some(mime) = validate_magic_image_file(path, MIN_FALLBACK_COVER_IMAGE_BYTES) {
            return Some((path.clone(), mime));
        }
    }
    None
}

/// Tier 2: Inspect `album.folder_path` (and direct `artwork`/`covers`/`cover`/`scans`/`booklet`
/// subdirectories) for standard cover files or the first valid image file `>= 5 KiB`.
fn resolve_tier2_folder_cover(folder_path: &Path) -> Option<(PathBuf, &'static str)> {
    if folder_path.as_os_str().is_empty() || !folder_path.is_dir() {
        return None;
    }

    let mut root_files: Vec<(String, PathBuf)> = Vec::new();
    let mut matched_subdirs: Vec<(usize, PathBuf)> = Vec::new();

    if let Ok(rd) = std::fs::read_dir(folder_path) {
        for entry in rd.flatten() {
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            let name_os = entry.file_name();
            let Some(name_str) = name_os.to_str() else {
                continue;
            };
            if name_str.starts_with('.') {
                continue;
            }
            let lower = name_str.to_ascii_lowercase();
            if ft.is_file() {
                root_files.push((lower, entry.path()));
            } else if ft.is_dir() {
                if let Some(prio) = COVER_SUBDIR_NAMES.iter().position(|&d| d == lower) {
                    matched_subdirs.push((prio, entry.path()));
                }
            }
        }
    }

    root_files.sort_by(|a, b| a.0.cmp(&b.0));
    let root_scanned = ScannedCoverDir { files: root_files };

    if let Some(found) = find_standard_cover_in_scanned(&root_scanned) {
        return Some(found);
    }

    matched_subdirs.sort_by_key(|(prio, _)| *prio);
    let mut scanned_subdirs: Vec<ScannedCoverDir> = Vec::with_capacity(matched_subdirs.len());
    for (_, subdir_path) in matched_subdirs {
        let scanned = scan_cover_dir_files(&subdir_path);
        if let Some(found) = find_standard_cover_in_scanned(&scanned) {
            return Some(found);
        }
        scanned_subdirs.push(scanned);
    }

    if let Some(found) = find_fallback_image_in_scanned(&root_scanned) {
        return Some(found);
    }

    for scanned in &scanned_subdirs {
        if let Some(found) = find_fallback_image_in_scanned(scanned) {
            return Some(found);
        }
    }

    None
}

fn is_tier3_cover_probeable_track(track: &LocalTrack) -> bool {
    if parse_sacd_track_uri(track.cue_path.as_deref()).is_some() {
        return false;
    }
    let trimmed = track.file_path.trim();
    if trimmed.is_empty() {
        return false;
    }
    let path = Path::new(trimmed);
    if path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("iso"))
    {
        return false;
    }
    path.is_file()
}

/// Tier 3: Probe the first physical audio track(s) of `album.id` for embedded cover art
/// (FLAC PICTURE, ID3v2 APIC, MP4 covr, Sony DSF trailing ID3v2 APIC).
fn resolve_tier3_embedded_cover(
    db: &Database,
    album: &LocalAlbum,
    preloaded_tracks: Option<&[LocalTrack]>,
) -> Option<(Vec<u8>, &'static str)> {
    let owned_tracks: Vec<LocalTrack>;
    let tracks: &[LocalTrack] = match preloaded_tracks {
        Some(slice) => slice,
        None => {
            owned_tracks = db.get_album_tracks(&album.id).ok()?;
            &owned_tracks
        }
    };

    let mut probed_paths: HashSet<String> = HashSet::new();
    let mut probed_count = 0usize;

    for track in tracks {
        if probed_count >= MAX_TIER3_TRACK_PROBES {
            break;
        }
        if !is_tier3_cover_probeable_track(track) {
            continue;
        }
        let norm_key = normalize_rel_lookup_key(&track.file_path);
        if !probed_paths.insert(norm_key) {
            continue;
        }
        probed_count += 1;

        if let Ok(Some((bytes, _))) = extract_audio_cover(Path::new(&track.file_path)) {
            if let Some(valid_ext) = detect_valid_image_magic(&bytes) {
                return Some((bytes, mime_from_image_ext(valid_ext)));
            }
        }
    }

    None
}

fn resolve_album_cover_three_tier(
    db: &Database,
    album: &LocalAlbum,
    preloaded_tracks: Option<&[LocalTrack]>,
) -> Option<ResolvedAlbumCover> {
    if let Some(raw_cover) = album
        .cover_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let cover_path = PathBuf::from(raw_cover);
        if let Some(mime) = validate_tier1_cover_file(&cover_path) {
            return Some(ResolvedAlbumCover::File {
                path: cover_path,
                mime,
            });
        }
    }

    if let Some((path, mime)) = resolve_tier2_folder_cover(Path::new(&album.folder_path)) {
        return Some(ResolvedAlbumCover::File { path, mime });
    }

    if let Some((bytes, mime)) = resolve_tier3_embedded_cover(db, album, preloaded_tracks) {
        return Some(ResolvedAlbumCover::Embedded { bytes, mime });
    }

    None
}

fn update_cover_existence_cache(
    cache: &CoverExistenceCache,
    album: &LocalAlbum,
    has_cover: bool,
) {
    let mut guard = cache
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if guard.len() >= MAX_COVER_CACHE_ENTRIES && !guard.contains_key(&album.id) {
        guard.clear();
    }
    guard.insert(
        album.id.clone(),
        (album.cover_updated_at, album.track_count, has_cover),
    );
}

fn album_has_cover_cached(
    db: &Database,
    album: &LocalAlbum,
    preloaded_tracks: Option<&[LocalTrack]>,
    cache: &CoverExistenceCache,
) -> bool {
    {
        let guard = cache
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(&(cached_updated_at, cached_track_count, has_cover)) = guard.get(&album.id) {
            if cached_updated_at == album.cover_updated_at
                && cached_track_count == album.track_count
            {
                return has_cover;
            }
        }
    }

    let has_cover = resolve_album_cover_three_tier(db, album, preloaded_tracks).is_some();
    update_cover_existence_cache(cache, album, has_cover);
    has_cover
}

fn normalize_slashes(raw: &str) -> String {
    let trimmed = raw.trim();
    let stripped = trimmed
        .strip_prefix(r"\\?\UNC\")
        .map(|rest| format!("//{rest}"))
        .unwrap_or_else(|| trimmed.strip_prefix(r"\\?\").unwrap_or(trimmed).to_string());
    stripped.replace('\\', "/")
}

fn normalize_rel_lookup_key(raw: &str) -> String {
    normalize_slashes(raw)
        .trim_matches('/')
        .to_ascii_lowercase()
}

fn normalize_meta_match_token(raw: &str) -> String {
    raw.trim()
        .chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

fn strip_root_prefix_case_insensitive(path_norm: &str, root_norm: &str) -> Option<String> {
    let clean_root = root_norm.trim_end_matches('/');
    if clean_root.is_empty() {
        return None;
    }
    let path_segs: Vec<&str> = path_norm.split('/').filter(|s| !s.is_empty()).collect();
    let root_segs: Vec<&str> = clean_root.split('/').filter(|s| !s.is_empty()).collect();
    if root_segs.is_empty() || path_segs.len() <= root_segs.len() {
        return None;
    }
    let matched = root_segs
        .iter()
        .zip(path_segs.iter())
        .all(|(r, p)| r.eq_ignore_ascii_case(p));
    if matched {
        Some(path_segs[root_segs.len()..].join("/"))
    } else {
        None
    }
}

fn collect_library_roots(db: &Database) -> Vec<String> {
    let mut roots = Vec::new();
    if let Ok(settings) = db.get_settings() {
        if !settings.default_download_dir.trim().is_empty() {
            roots.push(normalize_slashes(&settings.default_download_dir));
        }
        for dir in settings.extra_library_dirs {
            if !dir.trim().is_empty() {
                roots.push(normalize_slashes(&dir));
            }
        }
    }
    roots
}

fn extract_folder_leaf_name(folder_path: &str, fallback_title: &str) -> String {
    let norm = normalize_slashes(folder_path);
    norm.trim_end_matches('/')
        .rsplit('/')
        .next()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| fallback_title.trim())
        .to_string()
}

fn compute_album_relative_path(album: &LocalAlbum, library_roots: &[String]) -> String {
    let folder_norm = normalize_slashes(&album.folder_path);
    for root in library_roots {
        if let Some(rel) = strip_root_prefix_case_insensitive(&folder_norm, root) {
            if !rel.is_empty() {
                return rel;
            }
        }
    }
    let segs: Vec<&str> = folder_norm
        .split('/')
        .filter(|s| !s.is_empty() && !s.ends_with(':'))
        .collect();
    if segs.len() >= 2 {
        format!("{}/{}", segs[segs.len() - 2], segs[segs.len() - 1])
    } else if let Some(last) = segs.last() {
        (*last).to_string()
    } else {
        album.title.clone()
    }
}

fn build_album_format_spec(album: &LocalAlbum) -> String {
    let badge = album.format_badge.trim();
    if !badge.is_empty() {
        return badge.to_string();
    }
    if album.sample_rate > 0 && album.bit_depth > 0 {
        if album.bit_depth == 1 && album.sample_rate >= 2_822_400 {
            let mult = (album.sample_rate as f64 / 44_100.0).round() as u32;
            return format!(
                "DSD{mult} · 1-bit / {:.4} MHz",
                album.sample_rate as f64 / 1_000_000.0
            );
        }
        let rate = if album.sample_rate % 1000 == 0 {
            format!("{} kHz", album.sample_rate / 1000)
        } else {
            format!("{:.1} kHz", album.sample_rate as f64 / 1000.0)
        };
        format!("{}-bit / {rate}", album.bit_depth)
    } else {
        String::new()
    }
}

fn sanitize_virtual_filename_title(raw: &str, track_no: u32) -> String {
    let mut cleaned = String::with_capacity(raw.len().min(MAX_VIRTUAL_FILENAME_CHARS));
    for ch in raw.chars() {
        if ch == '\0' || ch.is_control() {
            continue;
        }
        let mapped = match ch {
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' => '_',
            other => other,
        };
        cleaned.push(mapped);
    }
    let collapsed = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    let trimmed = collapsed.trim().trim_end_matches(['.', ' ']);
    let mut truncated = String::new();
    for ch in trimmed.chars().take(MAX_VIRTUAL_FILENAME_CHARS) {
        truncated.push(ch);
    }
    let final_str = truncated.trim().trim_end_matches(['.', ' ']);
    if final_str.is_empty() {
        format!("Track {:02}", track_no.max(1))
    } else {
        final_str.to_string()
    }
}

fn to_api_album_summary(
    album: LocalAlbum,
    library_roots: &[String],
    total_bytes: u64,
    has_cover: bool,
) -> ApiAlbumSummary {
    let format_spec = build_album_format_spec(&album);
    let relative_path = compute_album_relative_path(&album, library_roots);
    let folder_name = extract_folder_leaf_name(&album.folder_path, &album.title);
    ApiAlbumSummary {
        id: album.id,
        title: album.title,
        artist: album.artist,
        format_spec,
        format_badge: album.format_badge,
        sample_rate: album.sample_rate,
        bit_depth: album.bit_depth,
        track_count: album.track_count,
        total_duration_secs: album.total_duration_secs,
        relative_path,
        folder_name,
        folder_path: album.folder_path,
        has_cover,
        is_favorite: album.is_favorite,
        total_bytes,
        composer: album.composer,
        label: album.label,
        catalog_no: album.catalog_no,
        release_year: album.release_year,
        official_dr: (album.official_dr > 0).then_some(album.official_dr),
    }
}

fn is_virtual_cue_track(track: &LocalTrack) -> bool {
    track
        .cue_path
        .as_deref()
        .map(str::trim)
        .is_some_and(|s| !s.is_empty())
        && parse_sacd_track_uri(track.cue_path.as_deref()).is_none()
}

fn physical_file_size(
    file_path: &str,
    probe_sizes: Option<&HashMap<String, u64>>,
) -> u64 {
    if let Some(map) = probe_sizes {
        if let Some(&sz) = map.get(file_path) {
            if sz > 0 {
                return sz;
            }
        }
        let norm = normalize_slashes(file_path);
        let trimmed = if norm.len() > 3 {
            norm.trim_end_matches('/')
        } else {
            norm.as_str()
        };
        if trimmed != file_path {
            if let Some(&sz) = map.get(trimmed) {
                if sz > 0 {
                    return sz;
                }
            }
        }
        let lower = trimmed.to_lowercase();
        if lower != file_path && lower != trimmed {
            if let Some(&sz) = map.get(&lower) {
                if sz > 0 {
                    return sz;
                }
            }
        }
    }
    std::fs::metadata(Path::new(file_path))
        .ok()
        .map(|m| m.len())
        .unwrap_or(0)
}

fn resolve_track_wire_fields(
    tr: &LocalTrack,
    album_folder_path: &str,
    album_rel_path: &str,
    probe_sizes: Option<&HashMap<String, u64>>,
    spec_cache: &mut HashMap<String, Option<LosslessPcmSpec>>,
) -> (String, String, String, u64) {
    // 1. Virtual SACD ISO track (`sacd-iso://track/<N>`)
    if let Some(track_no) = parse_sacd_track_uri(tr.cue_path.as_deref()) {
        let safe_title = sanitize_virtual_filename_title(&tr.title, tr.track_no);
        let file_name = format!("{:02} {safe_title}.dsf", tr.track_no);
        let relative_path = if album_rel_path.is_empty() {
            file_name.clone()
        } else {
            format!("{album_rel_path}/{file_name}")
        };
        let size_bytes = SacdVirtualDsfReader::open(Path::new(&tr.file_path), track_no)
            .ok()
            .map(|r| r.total_len())
            .unwrap_or(0);
        return ("DSF".to_string(), file_name, relative_path, size_bytes);
    }

    // 2. Virtual `.cue` track backed by lossless PCM / FLAC container
    if is_virtual_cue_track(tr) {
        let spec_opt = if let Some(cached) = spec_cache.get(&tr.file_path) {
            *cached
        } else {
            let probed = probe_lossless_pcm_spec(Path::new(&tr.file_path)).ok();
            spec_cache.insert(tr.file_path.clone(), probed);
            probed
        };
        if let Some(slice) =
            spec_opt.and_then(|s| lossless_cue_slice_from_spec(s, tr.start_secs, tr.end_secs))
        {
            let safe_title = sanitize_virtual_filename_title(&tr.title, tr.track_no);
            let file_name = format!("{:02} {safe_title}.wav", tr.track_no);
            let relative_path = if album_rel_path.is_empty() {
                file_name.clone()
            } else {
                format!("{album_rel_path}/{file_name}")
            };
            return (
                "WAV".to_string(),
                file_name,
                relative_path,
                slice.total_len(),
            );
        }
    }

    // 3. Regular physical file (or exotic CUE container fallback)
    let file_name = Path::new(&tr.file_path)
        .file_name()
        .and_then(|n| n.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&tr.title)
        .to_string();
    let file_norm = normalize_slashes(&tr.file_path);
    let album_folder_norm = normalize_slashes(album_folder_path);
    let relative_path = if let Some(sub_rel) =
        strip_root_prefix_case_insensitive(&file_norm, &album_folder_norm)
    {
        if album_rel_path.is_empty() {
            sub_rel
        } else {
            format!("{album_rel_path}/{sub_rel}")
        }
    } else if album_rel_path.is_empty() {
        file_name.clone()
    } else {
        format!("{album_rel_path}/{file_name}")
    };
    let size_bytes = physical_file_size(&tr.file_path, probe_sizes);
    (tr.format.clone(), file_name, relative_path, size_bytes)
}

fn to_api_track_summary(
    tr: LocalTrack,
    album_title: &str,
    album_folder_path: &str,
    album_rel_path: &str,
    probe_sizes: Option<&HashMap<String, u64>>,
    spec_cache: &mut HashMap<String, Option<LosslessPcmSpec>>,
) -> ApiTrackSummary {
    let (format, file_name, relative_path, size_bytes) = resolve_track_wire_fields(
        &tr,
        album_folder_path,
        album_rel_path,
        probe_sizes,
        spec_cache,
    );
    ApiTrackSummary {
        id: tr.id,
        album_id: tr.album_id,
        disc_no: tr.disc_no.max(1),
        track_no: tr.track_no,
        title: tr.title,
        artist: tr.artist,
        album: album_title.to_string(),
        file_name,
        relative_path,
        duration_secs: tr.duration_secs,
        format,
        sample_rate: tr.sample_rate,
        bit_depth: tr.bit_depth,
        channels: tr.channels,
        bitrate_kbps: tr.bitrate_kbps,
        is_favorite: tr.is_favorite,
        size_bytes,
        composer: tr.composer,
    }
}

async fn handle_api_status(
    stream: &mut TcpStream,
    ctx: &ConnectionContext,
    head_only: bool,
) -> AppResult<()> {
    let db = ctx.db.clone();
    let test_free_override = Arc::clone(&ctx.test_free_space_override);
    let (album_count, track_count, free_bytes, total_bytes, target_dir) =
        tokio::task::spawn_blocking(move || {
            let (albums, tracks) = db.count_library().unwrap_or((0, 0));
            let target_root = resolve_reverse_upload_target_root(&db);
            let (free, total) = query_free_and_total_bytes(&target_root, &test_free_override);
            (
                albums,
                tracks,
                free,
                total,
                target_root.to_string_lossy().into_owned(),
            )
        })
        .await
        .unwrap_or_else(|_| (0, 0, 0, 0, String::new()));

    let payload = ApiStatusPayload {
        device_name: &ctx.device_name,
        device_id: &ctx.device_id,
        album_count,
        track_count,
        http_port: ctx.http_port,
        protocol_version: PC_LAN_PROTOCOL_VERSION,
        free_bytes,
        total_bytes,
        target_dir,
    };
    write_json_response(stream, "200 OK", &payload, head_only).await
}

async fn handle_api_library(
    stream: &mut TcpStream,
    ctx: &ConnectionContext,
    head_only: bool,
) -> AppResult<()> {
    let db_gen = ctx.db.library_generation();
    let server_gen = ctx.server_library_gen.load(Ordering::Acquire);

    if let Some(json_bytes) =
        lookup_cached_library_snapshot(&ctx.library_snapshot_cache, db_gen, server_gen)
    {
        return write_raw_json_bytes_response(stream, "200 OK", &json_bytes, head_only).await;
    }

    let db = ctx.db.clone();
    let cover_cache = Arc::clone(&ctx.cover_exists_cache);
    let (albums, total_tracks) =
        tokio::task::spawn_blocking(move || -> AppResult<(Vec<ApiAlbumSummary>, u32)> {
            let raw_albums = db.list_local_albums(None, None, false)?;
            let all_tracks = db.list_all_local_tracks(None, None).unwrap_or_default();
            let probe_sizes = db.load_probe_file_sizes_map().unwrap_or_default();
            let library_roots = collect_library_roots(&db);

            let mut tracks_by_album: HashMap<String, Vec<LocalTrack>> = HashMap::new();
            for tr in all_tracks {
                tracks_by_album
                    .entry(tr.album_id.clone())
                    .or_default()
                    .push(tr);
            }

            let mut spec_cache: HashMap<String, Option<LosslessPcmSpec>> = HashMap::new();
            let mut api_albums = Vec::with_capacity(raw_albums.len());
            for alb in raw_albums {
                let alb_rel = compute_album_relative_path(&alb, &library_roots);
                let alb_tracks = tracks_by_album.get(&alb.id).map(Vec::as_slice);
                let total_bytes: u64 = alb_tracks
                    .map(|list| {
                        list.iter()
                            .map(|tr| {
                                let (_, _, _, sz) = resolve_track_wire_fields(
                                    tr,
                                    &alb.folder_path,
                                    &alb_rel,
                                    Some(&probe_sizes),
                                    &mut spec_cache,
                                );
                                sz
                            })
                            .fold(0u64, u64::saturating_add)
                    })
                    .unwrap_or(0);
                let has_cover = album_has_cover_cached(&db, &alb, alb_tracks, &cover_cache);
                api_albums.push(to_api_album_summary(
                    alb,
                    &library_roots,
                    total_bytes,
                    has_cover,
                ));
            }

            let track_count = db
                .count_library()
                .map(|(_, t)| t)
                .unwrap_or_else(|_| api_albums.iter().map(|a| a.track_count).sum());
            Ok((api_albums, track_count))
        })
        .await
        .map_err(|e| AppError::Internal(format!("读取曲库列表失败: {e}")))??;

    let payload = ApiLibraryPayload {
        device_name: &ctx.device_name,
        device_id: &ctx.device_id,
        track_count: total_tracks,
        albums,
    };
    let bytes = Arc::new(serde_json::to_vec(&payload)?);

    if ctx.db.library_generation() == db_gen
        && ctx.server_library_gen.load(Ordering::Acquire) == server_gen
    {
        let mut guard = ctx
            .library_snapshot_cache
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if ctx.db.library_generation() == db_gen
            && ctx.server_library_gen.load(Ordering::Acquire) == server_gen
        {
            *guard = Some(CachedLibraryResponse {
                db_gen,
                server_gen,
                json_bytes: Arc::clone(&bytes),
            });
        }
    }

    write_raw_json_bytes_response(stream, "200 OK", &bytes, head_only).await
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
    let cover_cache = Arc::clone(&ctx.cover_exists_cache);
    let detail_opt = tokio::task::spawn_blocking(move || -> AppResult<Option<ApiAlbumDetailPayload>> {
        let Some(album) = db.get_local_album(&album_id)? else {
            return Ok(None);
        };
        let tracks = db.get_album_tracks(&album.id)?;
        let has_cover = album_has_cover_cached(&db, &album, Some(&tracks), &cover_cache);
        let track_paths: Vec<String> = tracks.iter().map(|t| t.file_path.clone()).collect();
        let probe_sizes = db
            .load_probe_file_sizes_for_paths(&track_paths)
            .unwrap_or_default();
        let library_roots = collect_library_roots(&db);
        let album_rel = compute_album_relative_path(&album, &library_roots);
        let mut spec_cache: HashMap<String, Option<LosslessPcmSpec>> = HashMap::new();

        let api_tracks: Vec<ApiTrackSummary> = tracks
            .into_iter()
            .map(|tr| {
                to_api_track_summary(
                    tr,
                    &album.title,
                    &album.folder_path,
                    &album_rel,
                    Some(&probe_sizes),
                    &mut spec_cache,
                )
            })
            .collect();
        let total_bytes: u64 = api_tracks
            .iter()
            .map(|t| t.size_bytes)
            .fold(0u64, u64::saturating_add);

        Ok(Some(ApiAlbumDetailPayload {
            album: to_api_album_summary(album, &library_roots, total_bytes, has_cover),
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

// ============================================================================
// Bidirectional Favorites Sync (`POST /api/favorites/sync`)
// ============================================================================

fn sync_favorites_into_desktop_db(
    db: &Database,
    payload: ApiFavoritesSyncRequest,
) -> AppResult<(u32, u32, serde_json::Value)> {
    let all_albums = db.list_local_albums(None, None, false)?;
    let all_tracks = db.list_all_local_tracks(None, None)?;
    let probe_sizes = db.load_probe_file_sizes_map().unwrap_or_default();
    let library_roots = collect_library_roots(db);
    let mut spec_cache: HashMap<String, Option<LosslessPcmSpec>> = HashMap::new();

    let mut album_by_id: HashMap<String, (String, String, String)> =
        HashMap::with_capacity(all_albums.len());
    let mut already_fav_albums: HashSet<String> = HashSet::new();
    let mut album_rel_index: HashMap<String, String> = HashMap::with_capacity(all_albums.len() * 2);
    let mut album_meta_index: HashMap<(String, String), String> = HashMap::new();

    for alb in &all_albums {
        if alb.is_favorite {
            already_fav_albums.insert(alb.id.clone());
        }
        let rel = compute_album_relative_path(alb, &library_roots);
        let leaf = extract_folder_leaf_name(&alb.folder_path, &alb.title);
        album_by_id.insert(
            alb.id.clone(),
            (alb.title.clone(), alb.folder_path.clone(), rel.clone()),
        );

        let rel_key = normalize_rel_lookup_key(&rel);
        if !rel_key.is_empty() {
            album_rel_index
                .entry(rel_key)
                .or_insert_with(|| alb.id.clone());
        }
        let leaf_key = normalize_rel_lookup_key(&leaf);
        if !leaf_key.is_empty() {
            album_rel_index
                .entry(leaf_key)
                .or_insert_with(|| alb.id.clone());
        }
        let tn = normalize_meta_match_token(&alb.title);
        let an = normalize_meta_match_token(&alb.artist);
        if !tn.is_empty() {
            album_meta_index
                .entry((tn, an))
                .or_insert_with(|| alb.id.clone());
        }
    }

    let mut already_fav_tracks: HashSet<String> = HashSet::new();
    let mut track_rel_index: HashMap<String, String> = HashMap::with_capacity(all_tracks.len() * 2);
    let mut track_suffix2_index: HashMap<String, String> = HashMap::new();
    let mut track_filename_index: HashMap<String, Vec<String>> = HashMap::new();
    let mut track_full_meta_index: HashMap<(String, String, String), String> = HashMap::new();
    let mut track_ta_index: HashMap<(String, String), String> = HashMap::new();

    for tr in &all_tracks {
        if tr.is_favorite {
            already_fav_tracks.insert(tr.id.clone());
        }
        let (alb_title, alb_folder, alb_rel) = album_by_id
            .get(&tr.album_id)
            .cloned()
            .unwrap_or_default();
        let (_, wire_fname, wire_rel, _) = resolve_track_wire_fields(
            tr,
            &alb_folder,
            &alb_rel,
            Some(&probe_sizes),
            &mut spec_cache,
        );

        for candidate_path in [wire_rel.as_str(), tr.file_path.as_str()] {
            let key = normalize_rel_lookup_key(candidate_path);
            if key.is_empty() {
                continue;
            }
            track_rel_index
                .entry(key.clone())
                .or_insert_with(|| tr.id.clone());
            let segs: Vec<&str> = key.split('/').filter(|s| !s.is_empty()).collect();
            if segs.len() >= 2 {
                let s2 = format!("{}/{}", segs[segs.len() - 2], segs[segs.len() - 1]);
                track_suffix2_index
                    .entry(s2)
                    .or_insert_with(|| tr.id.clone());
            }
            if let Some(last) = segs.last() {
                let entry = track_filename_index.entry((*last).to_string()).or_default();
                if !entry.contains(&tr.id) {
                    entry.push(tr.id.clone());
                }
            }
        }
        let wf_key = normalize_rel_lookup_key(&wire_fname);
        if !wf_key.is_empty() {
            let entry = track_filename_index.entry(wf_key).or_default();
            if !entry.contains(&tr.id) {
                entry.push(tr.id.clone());
            }
        }

        let tn = normalize_meta_match_token(&tr.title);
        let an = normalize_meta_match_token(&tr.artist);
        let aln = normalize_meta_match_token(&alb_title);
        if !tn.is_empty() {
            track_full_meta_index
                .entry((tn.clone(), an.clone(), aln))
                .or_insert_with(|| tr.id.clone());
            track_ta_index
                .entry((tn, an))
                .or_insert_with(|| tr.id.clone());
        }
    }

    let mut new_fav_track_ids: Vec<String> = Vec::new();
    let mut seen_tids: HashSet<String> = HashSet::new();
    for item in &payload.tracks {
        let mut resolved: Option<String> = None;
        if let Some(ref raw_rel) = item.relative_path {
            let key = normalize_rel_lookup_key(raw_rel);
            if !key.is_empty() {
                resolved = track_rel_index.get(&key).cloned().or_else(|| {
                    let segs: Vec<&str> = key.split('/').filter(|s| !s.is_empty()).collect();
                    if segs.len() >= 2 {
                        let s2 = format!("{}/{}", segs[segs.len() - 2], segs[segs.len() - 1]);
                        if let Some(id) = track_suffix2_index.get(&s2) {
                            return Some(id.clone());
                        }
                    }
                    segs.last().and_then(|fname| {
                        track_filename_index.get(*fname).and_then(|ids| {
                            if ids.len() == 1 {
                                ids.first().cloned()
                            } else {
                                None
                            }
                        })
                    })
                });
            }
        }
        if resolved.is_none() {
            if let Some(tn) = item.title.as_deref().map(normalize_meta_match_token) {
                if !tn.is_empty() {
                    let an = item
                        .artist
                        .as_deref()
                        .map(normalize_meta_match_token)
                        .unwrap_or_default();
                    let aln = item
                        .album
                        .as_deref()
                        .map(normalize_meta_match_token)
                        .unwrap_or_default();
                    resolved = track_full_meta_index
                        .get(&(tn.clone(), an.clone(), aln))
                        .cloned()
                        .or_else(|| track_ta_index.get(&(tn, an)).cloned());
                }
            }
        }
        if resolved.is_none() {
            if let Some(ref raw_rel) = item.relative_path {
                let key = normalize_rel_lookup_key(raw_rel);
                if let Some(fname) = key.rsplit('/').next().filter(|s| !s.is_empty()) {
                    resolved = track_filename_index
                        .get(fname)
                        .and_then(|ids| ids.first().cloned());
                }
            }
        }
        if let Some(tid) = resolved {
            if !already_fav_tracks.contains(&tid) && seen_tids.insert(tid.clone()) {
                new_fav_track_ids.push(tid);
            }
        }
    }

    let mut new_fav_album_ids: Vec<String> = Vec::new();
    let mut seen_aids: HashSet<String> = HashSet::new();
    for item in &payload.albums {
        let mut resolved: Option<String> = None;
        if let Some(ref raw_rel) = item.relative_path {
            let key = normalize_rel_lookup_key(raw_rel);
            if !key.is_empty() {
                resolved = album_rel_index.get(&key).cloned().or_else(|| {
                    key.rsplit('/')
                        .next()
                        .and_then(|leaf| album_rel_index.get(leaf).cloned())
                });
            }
        }
        if resolved.is_none() {
            if let Some(tn) = item.title.as_deref().map(normalize_meta_match_token) {
                if !tn.is_empty() {
                    let an = item
                        .artist
                        .as_deref()
                        .map(normalize_meta_match_token)
                        .unwrap_or_default();
                    resolved = album_meta_index.get(&(tn, an)).cloned();
                }
            }
        }
        if let Some(aid) = resolved {
            if !already_fav_albums.contains(&aid) && seen_aids.insert(aid.clone()) {
                new_fav_album_ids.push(aid);
            }
        }
    }

    let added_tracks = if new_fav_track_ids.is_empty() {
        0
    } else {
        db.set_tracks_favorite_batch(&new_fav_track_ids, true)?
    };
    let added_albums = if new_fav_album_ids.is_empty() {
        0
    } else {
        db.set_albums_favorite_batch(&new_fav_album_ids, true)?
    };

    let merged_tracks = db.list_favorite_tracks().unwrap_or_default();
    let merged_albums = db.list_local_albums(None, None, true).unwrap_or_default();

    let merged_tracks_json: Vec<serde_json::Value> = merged_tracks
        .iter()
        .map(|tr| {
            let (alb_title, alb_folder, alb_rel) = album_by_id
                .get(&tr.album_id)
                .cloned()
                .unwrap_or_default();
            let (_, _, wire_rel, _) = resolve_track_wire_fields(
                tr,
                &alb_folder,
                &alb_rel,
                Some(&probe_sizes),
                &mut spec_cache,
            );
            serde_json::json!({
                "id": tr.id,
                "albumId": tr.album_id,
                "relativePath": wire_rel,
                "title": tr.title,
                "artist": tr.artist,
                "album": alb_title,
            })
        })
        .collect();

    let merged_albums_json: Vec<serde_json::Value> = merged_albums
        .iter()
        .map(|alb| {
            let rel = compute_album_relative_path(alb, &library_roots);
            let leaf = extract_folder_leaf_name(&alb.folder_path, &alb.title);
            serde_json::json!({
                "id": alb.id,
                "relativePath": rel,
                "folderName": leaf,
                "title": alb.title,
                "artist": alb.artist,
            })
        })
        .collect();

    let body = serde_json::json!({
        "ok": true,
        "addedTracks": added_tracks,
        "addedAlbums": added_albums,
        "tracks": merged_tracks_json,
        "albums": merged_albums_json,
    });
    Ok((added_tracks, added_albums, body))
}

async fn handle_api_favorites_sync(
    reader: &mut BufReader<TcpStream>,
    head: &ParsedRequestHead,
    ctx: &ConnectionContext,
) -> AppResult<()> {
    let body_bytes = match read_bounded_body(reader, head, MAX_FAVORITES_BODY_BYTES).await {
        Ok(bytes) => bytes,
        Err(AppError::SecurityViolation(_)) => {
            return write_error_json(
                reader.get_mut(),
                "413 Payload Too Large",
                "payload_too_large",
                false,
            )
            .await;
        }
        Err(err) => return Err(err),
    };

    let payload: ApiFavoritesSyncRequest = if body_bytes.is_empty() {
        ApiFavoritesSyncRequest::default()
    } else {
        match serde_json::from_slice(&body_bytes) {
            Ok(p) => p,
            Err(_) => {
                return write_error_json(
                    reader.get_mut(),
                    "400 Bad Request",
                    "invalid_json",
                    false,
                )
                .await;
            }
        }
    };

    let db = ctx.db.clone();
    let (added_tracks, added_albums, response_body) =
        tokio::task::spawn_blocking(move || sync_favorites_into_desktop_db(&db, payload))
            .await
            .map_err(|e| AppError::Internal(format!("同步桌面收藏失败: {e}")))??;

    if added_tracks > 0 || added_albums > 0 {
        invalidate_ctx_library_cache(ctx);
        if let Some(bridge) = read_bridge(&ctx.bridge) {
            bridge.notify_library_changed();
        }
    }

    write_json_response(reader.get_mut(), "200 OK", &response_body, false).await
}

// ============================================================================
// Playlists Catalog & Sync (`GET /api/playlists`, `POST /api/playlists/sync`)
// ============================================================================

fn build_desktop_playlists_catalog(db: &Database) -> AppResult<Vec<ApiPlaylistEntry>> {
    let playlists = db.list_playlists()?;
    let albums = db.list_local_albums(None, None, false).unwrap_or_default();
    let probe_sizes = db.load_probe_file_sizes_map().unwrap_or_default();
    let library_roots = collect_library_roots(db);

    let mut album_meta: HashMap<String, (String, String, String)> =
        HashMap::with_capacity(albums.len());
    for alb in albums {
        let rel = compute_album_relative_path(&alb, &library_roots);
        album_meta.insert(alb.id, (alb.title, alb.folder_path, rel));
    }

    let mut spec_cache: HashMap<String, Option<LosslessPcmSpec>> = HashMap::new();
    let mut out = Vec::with_capacity(playlists.len());

    for pl in playlists {
        let tracks = db.get_playlist_tracks(&pl.id).unwrap_or_default();
        let mut m3u8_lines = Vec::with_capacity(tracks.len() + 1);
        m3u8_lines.push("#EXTM3U".to_string());
        let mut api_tracks = Vec::with_capacity(tracks.len());

        for tr in tracks {
            let (alb_title, alb_folder, alb_rel) = album_meta
                .get(&tr.album_id)
                .cloned()
                .unwrap_or_default();
            let summary = to_api_track_summary(
                tr,
                &alb_title,
                &alb_folder,
                &alb_rel,
                Some(&probe_sizes),
                &mut spec_cache,
            );
            if !summary.relative_path.is_empty() {
                m3u8_lines.push(summary.relative_path.clone());
            } else if !summary.file_name.is_empty() {
                m3u8_lines.push(summary.file_name.clone());
            }
            api_tracks.push(summary);
        }

        out.push(ApiPlaylistEntry {
            id: pl.id,
            name: pl.name,
            track_count: api_tracks.len() as u32,
            m3u8: m3u8_lines.join("\n"),
            tracks: api_tracks,
        });
    }

    Ok(out)
}

fn parse_m3u8_track_lines(m3u8: &str) -> Vec<String> {
    let mut out = Vec::new();
    for raw_line in m3u8.trim_start_matches('\u{FEFF}').lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let lower = trimmed.to_ascii_lowercase();
        if lower.starts_with("http://") || lower.starts_with("https://") {
            continue;
        }
        let cleaned = trimmed
            .strip_prefix("file:///")
            .or_else(|| trimmed.strip_prefix("file://"))
            .unwrap_or(trimmed);
        let decoded = urlencoding::decode(cleaned)
            .map(|c| c.into_owned())
            .unwrap_or_else(|_| cleaned.to_string());
        if !decoded.trim().is_empty() {
            out.push(decoded);
        }
    }
    out
}

fn replace_playlist_tracks_in_db(
    db: &Database,
    playlist_id: &str,
    track_ids: &[String],
) -> AppResult<u32> {
    let mut ordered_unique: Vec<String> = Vec::with_capacity(track_ids.len());
    let mut desired_set: HashSet<String> = HashSet::with_capacity(track_ids.len());
    for tid in track_ids {
        if desired_set.insert(tid.clone()) {
            ordered_unique.push(tid.clone());
        }
    }

    let existing = db.get_playlist_tracks(playlist_id)?;
    let to_remove: Vec<String> = existing
        .into_iter()
        .map(|t| t.id)
        .filter(|id| !desired_set.contains(id))
        .collect();
    if !to_remove.is_empty() {
        let _ = db.remove_tracks_from_playlist_batch(playlist_id, &to_remove)?;
    }
    if !ordered_unique.is_empty() {
        let _ = db.add_tracks_to_playlist_batch(playlist_id, &ordered_unique)?;
        let _ = db.replace_playlist_track_order(playlist_id, &ordered_unique)?;
    }
    Ok(db
        .get_playlist_tracks(playlist_id)
        .map(|v| v.len() as u32)
        .unwrap_or(0))
}

fn sync_playlists_into_desktop_db(
    db: &Database,
    items: Vec<ApiPlaylistItemPayload>,
) -> AppResult<Vec<serde_json::Value>> {
    let all_albums = db.list_local_albums(None, None, false)?;
    let all_tracks = db.list_all_local_tracks(None, None)?;
    let probe_sizes = db.load_probe_file_sizes_map().unwrap_or_default();
    let library_roots = collect_library_roots(db);
    let mut spec_cache: HashMap<String, Option<LosslessPcmSpec>> = HashMap::new();

    let mut album_meta: HashMap<String, (String, String, String)> =
        HashMap::with_capacity(all_albums.len());
    for alb in all_albums {
        let rel = compute_album_relative_path(&alb, &library_roots);
        album_meta.insert(alb.id, (alb.title, alb.folder_path, rel));
    }

    let mut track_id_set: HashSet<String> = HashSet::with_capacity(all_tracks.len());
    let mut exact_rel_index: HashMap<String, String> = HashMap::with_capacity(all_tracks.len() * 2);
    let mut suffix3_index: HashMap<String, String> = HashMap::new();
    let mut suffix2_index: HashMap<String, String> = HashMap::new();
    let mut filename_index: HashMap<String, Vec<String>> = HashMap::new();
    let mut full_meta_index: HashMap<(String, String, String), String> = HashMap::new();
    let mut title_artist_index: HashMap<(String, String), String> = HashMap::new();
    let mut album_trackno_index: HashMap<(String, u32), String> = HashMap::new();

    for tr in &all_tracks {
        track_id_set.insert(tr.id.clone());
        let (alb_title, alb_folder, alb_rel) = album_meta
            .get(&tr.album_id)
            .cloned()
            .unwrap_or_default();
        let (_, wire_fname, wire_rel, _) = resolve_track_wire_fields(
            tr,
            &alb_folder,
            &alb_rel,
            Some(&probe_sizes),
            &mut spec_cache,
        );

        for candidate in [wire_rel.as_str(), tr.file_path.as_str()] {
            let norm = normalize_rel_lookup_key(candidate);
            if norm.is_empty() {
                continue;
            }
            exact_rel_index
                .entry(norm.clone())
                .or_insert_with(|| tr.id.clone());
            let segs: Vec<&str> = norm.split('/').filter(|s| !s.is_empty()).collect();
            if segs.len() >= 3 {
                let s3 = format!(
                    "{}/{}/{}",
                    segs[segs.len() - 3],
                    segs[segs.len() - 2],
                    segs[segs.len() - 1]
                );
                suffix3_index.entry(s3).or_insert_with(|| tr.id.clone());
            }
            if segs.len() >= 2 {
                let s2 = format!("{}/{}", segs[segs.len() - 2], segs[segs.len() - 1]);
                suffix2_index.entry(s2).or_insert_with(|| tr.id.clone());
            }
            if let Some(last) = segs.last() {
                let entry = filename_index.entry((*last).to_string()).or_default();
                if !entry.contains(&tr.id) {
                    entry.push(tr.id.clone());
                }
            }
        }
        let wf_key = normalize_rel_lookup_key(&wire_fname);
        if !wf_key.is_empty() {
            let entry = filename_index.entry(wf_key).or_default();
            if !entry.contains(&tr.id) {
                entry.push(tr.id.clone());
            }
        }

        let tn = normalize_meta_match_token(&tr.title);
        let an = normalize_meta_match_token(&tr.artist);
        let aln = normalize_meta_match_token(&alb_title);
        if !tn.is_empty() {
            full_meta_index
                .entry((tn.clone(), an.clone(), aln.clone()))
                .or_insert_with(|| tr.id.clone());
            title_artist_index
                .entry((tn, an))
                .or_insert_with(|| tr.id.clone());
        }
        if !aln.is_empty() && tr.track_no > 0 {
            album_trackno_index
                .entry((aln, tr.track_no))
                .or_insert_with(|| tr.id.clone());
        }
    }

    let resolve_rel_path = |raw_rel: &str, allow_ambiguous_fname: bool| -> Option<String> {
        let stripped = raw_rel.trim().trim_start_matches("./").trim_start_matches(".\\");
        let norm_key = normalize_rel_lookup_key(stripped);
        if norm_key.is_empty() {
            return None;
        }
        if let Some(tid) = exact_rel_index.get(&norm_key) {
            return Some(tid.clone());
        }
        let segs: Vec<&str> = norm_key.split('/').filter(|s| !s.is_empty()).collect();
        if segs.len() >= 3 {
            let s3 = format!(
                "{}/{}/{}",
                segs[segs.len() - 3],
                segs[segs.len() - 2],
                segs[segs.len() - 1]
            );
            if let Some(tid) = suffix3_index.get(&s3) {
                return Some(tid.clone());
            }
        }
        if segs.len() >= 2 {
            let s2 = format!("{}/{}", segs[segs.len() - 2], segs[segs.len() - 1]);
            if let Some(tid) = suffix2_index.get(&s2) {
                return Some(tid.clone());
            }
        }
        if let Some(last) = segs.last() {
            if let Some(ids) = filename_index.get(*last) {
                if ids.len() == 1 || allow_ambiguous_fname {
                    return ids.first().cloned();
                }
            }
        }
        None
    };

    let mut existing_playlists = db.list_playlists().unwrap_or_default();
    let mut results = Vec::new();

    for item in items {
        let name = item.name.trim();
        if name.is_empty() {
            continue;
        }
        let mut matched_ids: Vec<String> = Vec::new();
        let mut seen_ids: HashSet<String> = HashSet::new();
        let mut unmatched: Vec<String> = Vec::new();

        // Match structured tracks first (carries richer metadata + relativePath).
        for entry in &item.tracks {
            match entry {
                ApiPlaylistTrackRef::PathOnly(rel) => {
                    if let Some(tid) = resolve_rel_path(rel, true) {
                        if seen_ids.insert(tid.clone()) {
                            matched_ids.push(tid);
                        }
                    } else {
                        unmatched.push(rel.clone());
                    }
                }
                ApiPlaylistTrackRef::Structured {
                    id,
                    rel,
                    title,
                    artist,
                    album,
                    track_no,
                } => {
                    let resolved = id
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| track_id_set.contains(*s))
                        .map(str::to_string)
                        .or_else(|| rel.as_deref().and_then(|r| resolve_rel_path(r, false)))
                        .or_else(|| {
                            let tn = title.as_deref().map(normalize_meta_match_token)?;
                            if tn.is_empty() {
                                return None;
                            }
                            let an = artist
                                .as_deref()
                                .map(normalize_meta_match_token)
                                .unwrap_or_default();
                            let aln = album
                                .as_deref()
                                .map(normalize_meta_match_token)
                                .unwrap_or_default();
                            full_meta_index
                                .get(&(tn.clone(), an.clone(), aln))
                                .cloned()
                                .or_else(|| title_artist_index.get(&(tn, an)).cloned())
                        })
                        .or_else(|| {
                            let aln = album.as_deref().map(normalize_meta_match_token)?;
                            let tno = (*track_no)?;
                            album_trackno_index.get(&(aln, tno)).cloned()
                        })
                        .or_else(|| rel.as_deref().and_then(|r| resolve_rel_path(r, true)));

                    if let Some(tid) = resolved {
                        if seen_ids.insert(tid.clone()) {
                            matched_ids.push(tid);
                        }
                    } else {
                        let label = rel
                            .clone()
                            .or_else(|| title.clone())
                            .unwrap_or_else(|| "<unknown>".to_string());
                        unmatched.push(label);
                    }
                }
            }
        }

        // Also parse M3U8 lines (deduplicating against already matched IDs).
        if let Some(ref m3u8_text) = item.m3u8 {
            for line in parse_m3u8_track_lines(m3u8_text) {
                if let Some(tid) = resolve_rel_path(&line, true) {
                    if seen_ids.insert(tid.clone()) {
                        matched_ids.push(tid);
                    }
                } else if item.tracks.is_empty() {
                    unmatched.push(line);
                }
            }
        }

        let target_pl = if let Some(existing) = existing_playlists
            .iter()
            .find(|p| p.name.trim().eq_ignore_ascii_case(name))
        {
            existing.clone()
        } else {
            let created = db.create_playlist(name)?;
            existing_playlists.push(created.clone());
            created
        };

        let track_count = if item.replace {
            replace_playlist_tracks_in_db(db, &target_pl.id, &matched_ids)?
        } else {
            let _ = db.add_tracks_to_playlist_batch(&target_pl.id, &matched_ids)?;
            db.get_playlist_tracks(&target_pl.id)
                .map(|v| v.len() as u32)
                .unwrap_or(0)
        };

        results.push(serde_json::json!({
            "id": target_pl.id,
            "name": target_pl.name,
            "trackCount": track_count,
            "matchedTracks": matched_ids.len(),
            "unmatchedTracks": unmatched.len(),
            "unmatched": unmatched,
        }));
    }

    Ok(results)
}

async fn handle_api_playlists(
    stream: &mut TcpStream,
    ctx: &ConnectionContext,
    head_only: bool,
) -> AppResult<()> {
    let db_gen = ctx.db.library_generation();
    let server_gen = ctx.server_library_gen.load(Ordering::Acquire);

    if let Some(json_bytes) =
        lookup_cached_library_snapshot(&ctx.playlists_snapshot_cache, db_gen, server_gen)
    {
        return write_raw_json_bytes_response(stream, "200 OK", &json_bytes, head_only).await;
    }

    let db = ctx.db.clone();
    let playlists = tokio::task::spawn_blocking(move || build_desktop_playlists_catalog(&db))
        .await
        .map_err(|e| AppError::Internal(format!("读取桌面歌单列表失败: {e}")))??;

    let payload = ApiPlaylistsResponse {
        ok: true,
        playlists,
    };
    let bytes = Arc::new(serde_json::to_vec(&payload)?);

    if ctx.db.library_generation() == db_gen
        && ctx.server_library_gen.load(Ordering::Acquire) == server_gen
    {
        let mut guard = ctx
            .playlists_snapshot_cache
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if ctx.db.library_generation() == db_gen
            && ctx.server_library_gen.load(Ordering::Acquire) == server_gen
        {
            *guard = Some(CachedLibraryResponse {
                db_gen,
                server_gen,
                json_bytes: Arc::clone(&bytes),
            });
        }
    }

    write_raw_json_bytes_response(stream, "200 OK", &bytes, head_only).await
}

async fn handle_api_playlists_sync(
    reader: &mut BufReader<TcpStream>,
    head: &ParsedRequestHead,
    ctx: &ConnectionContext,
) -> AppResult<()> {
    let body_bytes = match read_bounded_body(reader, head, MAX_PLAYLISTS_BODY_BYTES).await {
        Ok(bytes) => bytes,
        Err(AppError::SecurityViolation(_)) => {
            return write_error_json(
                reader.get_mut(),
                "413 Payload Too Large",
                "payload_too_large",
                false,
            )
            .await;
        }
        Err(err) => return Err(err),
    };

    let query_name = extract_query_param(&head.query, "name")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let items: Vec<ApiPlaylistItemPayload> =
        if let Ok(parsed) = serde_json::from_slice::<ApiPlaylistSyncPayload>(&body_bytes) {
            match parsed {
                ApiPlaylistSyncPayload::Batch { playlists } => playlists,
                ApiPlaylistSyncPayload::Single(mut one) => {
                    if one.name.trim().is_empty() {
                        if let Some(qname) = query_name {
                            one.name = qname;
                        } else {
                            return write_error_json(
                                reader.get_mut(),
                                "400 Bad Request",
                                "missing_playlist_name",
                                false,
                            )
                            .await;
                        }
                    }
                    vec![one]
                }
            }
        } else if let Some(name) = query_name {
            let raw_text = String::from_utf8_lossy(&body_bytes).into_owned();
            vec![ApiPlaylistItemPayload {
                name,
                m3u8: Some(raw_text),
                tracks: Vec::new(),
                replace: true,
            }]
        } else {
            return write_error_json(
                reader.get_mut(),
                "400 Bad Request",
                "invalid_playlists_payload",
                false,
            )
            .await;
        };

    let db = ctx.db.clone();
    let db_after = ctx.db.clone();
    let (synced, all_playlists) = tokio::task::spawn_blocking(move || {
        let synced = sync_playlists_into_desktop_db(&db, items)?;
        let all = build_desktop_playlists_catalog(&db_after).unwrap_or_default();
        Ok::<_, AppError>((synced, all))
    })
    .await
    .map_err(|e| AppError::Internal(format!("同步桌面歌单失败: {e}")))??;

    if !synced.is_empty() {
        invalidate_ctx_library_cache(ctx);
        if let Some(bridge) = read_bridge(&ctx.bridge) {
            bridge.notify_library_changed();
        }
    }

    write_json_response(
        reader.get_mut(),
        "200 OK",
        &serde_json::json!({
            "ok": true,
            "syncedPlaylists": synced,
            "playlists": all_playlists,
        }),
        false,
    )
    .await
}

// ============================================================================
// Bidirectional Collection Journal Sync (`POST /api/journal/sync`)
// ============================================================================

fn journal_summary_has_changes(summary: &JournalMergeSummary) -> bool {
    summary.added_favorite_albums > 0
        || summary.added_favorite_tracks > 0
        || summary.merged_playlists > 0
        || summary.merged_playlist_tracks > 0
        || summary.updated_album_play_stats > 0
        || summary.updated_track_play_stats > 0
        || summary.updated_lyric_offsets > 0
        || summary.updated_album_dr_scores > 0
        || summary.merged_track_bookmarks > 0
}

async fn handle_api_journal_sync(
    reader: &mut BufReader<TcpStream>,
    head: &ParsedRequestHead,
    ctx: &ConnectionContext,
) -> AppResult<()> {
    let body_bytes = match read_bounded_body(reader, head, MAX_JOURNAL_BODY_BYTES).await {
        Ok(bytes) => bytes,
        Err(AppError::SecurityViolation(_)) => {
            return write_error_json(
                reader.get_mut(),
                "413 Payload Too Large",
                "payload_too_large",
                false,
            )
            .await;
        }
        Err(err) => return Err(err),
    };

    let incoming: CollectionJournalBundle =
        match crate::journal_sync::parse_incoming_journal_bundle(&body_bytes) {
            Ok(bundle) => bundle,
            Err(_) => {
                return write_error_json(
                    reader.get_mut(),
                    "400 Bad Request",
                    "invalid_journal_payload",
                    false,
                )
                .await;
            }
        };

    let db = ctx.db.clone();
    let device_name = ctx.device_name.clone();
    let device_id = ctx.device_id.clone();
    let sync_res = tokio::task::spawn_blocking(
        move || -> AppResult<(JournalMergeSummary, CollectionJournalBundle)> {
            let summary = crate::journal_sync::merge_journal_bundle(&db, &incoming)?;
            let merged_bundle =
                crate::journal_sync::export_journal_bundle(&db, &device_name, &device_id)?;
            Ok((summary, merged_bundle))
        },
    )
    .await
    .map_err(|e| AppError::Internal(format!("执行典藏日志同步任务失败: {e}")))?;

    let (summary, merged_bundle) = match sync_res {
        Ok(pair) => pair,
        Err(err) => {
            let status_line = match err {
                AppError::InvalidInput(_) | AppError::Parse(_) => "400 Bad Request",
                _ => "500 Internal Server Error",
            };
            return write_json_response(
                reader.get_mut(),
                status_line,
                &serde_json::json!({
                    "ok": false,
                    "error": err.code(),
                    "message": err.to_string(),
                }),
                false,
            )
            .await;
        }
    };

    if journal_summary_has_changes(&summary) {
        invalidate_ctx_library_cache(ctx);
        if let Some(bridge) = read_bridge(&ctx.bridge) {
            bridge.notify_library_changed();
        }
    }

    write_json_response(
        reader.get_mut(),
        "200 OK",
        &serde_json::json!({
            "ok": true,
            "summary": summary,
            "journal": &merged_bundle,
            "bundle": &merged_bundle,
        }),
        false,
    )
    .await
}

// ============================================================================
// Now Playing, Remote Pause, Remote Transport & Playback Handoff
// (`GET /api/now-playing`, `POST /api/pause`, `POST /api/playback/pause`,
//  `POST /api/transport`, `POST /api/handoff`)
// ============================================================================

fn is_supported_transport_action(action: &str) -> bool {
    matches!(
        action,
        "play"
            | "pause"
            | "toggle"
            | "prev"
            | "next"
            | "seek"
            | "playQueueIndex"
            | "setLoopMode"
            | "playAlbum"
    )
}

async fn handle_api_pause(
    reader: &mut BufReader<TcpStream>,
    head: &ParsedRequestHead,
    ctx: &ConnectionContext,
) -> AppResult<()> {
    let Some(bridge) = read_bridge(&ctx.bridge) else {
        return write_error_json(
            reader.get_mut(),
            "503 Service Unavailable",
            "bridge_unavailable",
            false,
        )
        .await;
    };

    if let Err(err) = read_bounded_body(reader, head, MAX_TRANSPORT_BODY_BYTES).await {
        if matches!(err, AppError::SecurityViolation(_)) {
            return write_error_json(
                reader.get_mut(),
                "413 Payload Too Large",
                "payload_too_large",
                false,
            )
            .await;
        }
        return Err(err);
    }

    let pause_res = tokio::task::spawn_blocking(move || bridge.pause_playback())
        .await
        .map_err(|e| AppError::Internal(format!("执行远程暂停任务失败: {e}")))?;

    match pause_res {
        Ok(()) => {
            write_json_response(
                reader.get_mut(),
                "200 OK",
                &serde_json::json!({
                    "ok": true,
                    "isPlaying": false,
                }),
                false,
            )
            .await
        }
        Err(err) => {
            let status_line = match err {
                AppError::AudioEngineUnavailable(_) => "503 Service Unavailable",
                _ => "500 Internal Server Error",
            };
            write_json_response(
                reader.get_mut(),
                status_line,
                &serde_json::json!({
                    "ok": false,
                    "error": err.code(),
                    "message": err.to_string(),
                }),
                false,
            )
            .await
        }
    }
}

async fn handle_api_transport(
    reader: &mut BufReader<TcpStream>,
    head: &ParsedRequestHead,
    ctx: &ConnectionContext,
) -> AppResult<()> {
    let Some(bridge) = read_bridge(&ctx.bridge) else {
        return write_error_json(
            reader.get_mut(),
            "503 Service Unavailable",
            "bridge_unavailable",
            false,
        )
        .await;
    };

    let body_bytes = match read_bounded_body(reader, head, MAX_TRANSPORT_BODY_BYTES).await {
        Ok(bytes) => bytes,
        Err(AppError::SecurityViolation(_)) => {
            return write_error_json(
                reader.get_mut(),
                "413 Payload Too Large",
                "payload_too_large",
                false,
            )
            .await;
        }
        Err(err) => return Err(err),
    };

    let mut cmd: LanTransportCommand = match serde_json::from_slice(&body_bytes) {
        Ok(parsed) => parsed,
        Err(_) => {
            return write_error_json(
                reader.get_mut(),
                "400 Bad Request",
                "invalid_transport_payload",
                false,
            )
            .await;
        }
    };

    cmd.action = cmd.action.trim().to_string();
    if cmd.action.is_empty() || !is_supported_transport_action(&cmd.action) {
        return write_error_json(
            reader.get_mut(),
            "400 Bad Request",
            "invalid_transport_action",
            false,
        )
        .await;
    }

    match cmd.action.as_str() {
        "seek" => {
            let Some(pos) = cmd.position_secs.filter(|p| p.is_finite()) else {
                return write_error_json(
                    reader.get_mut(),
                    "400 Bad Request",
                    "missing_position_secs",
                    false,
                )
                .await;
            };
            cmd.position_secs = Some(pos.max(0.0));
        }
        "playQueueIndex" => {
            if cmd.index.is_none() {
                return write_error_json(
                    reader.get_mut(),
                    "400 Bad Request",
                    "missing_queue_index",
                    false,
                )
                .await;
            }
        }
        "setLoopMode" => {
            let cleaned = cmd
                .loop_mode
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let Some(mode) = cleaned else {
                return write_error_json(
                    reader.get_mut(),
                    "400 Bad Request",
                    "missing_loop_mode",
                    false,
                )
                .await;
            };
            cmd.loop_mode = Some(mode);
        }
        "playAlbum" => {
            let cleaned = cmd
                .album_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let Some(album_id) = cleaned else {
                return write_error_json(
                    reader.get_mut(),
                    "400 Bad Request",
                    "missing_album_id",
                    false,
                )
                .await;
            };
            cmd.album_id = Some(album_id);
        }
        _ => {}
    }

    let fallback_device_name = ctx.device_name.clone();
    let exec_res = tokio::task::spawn_blocking(move || bridge.execute_transport(cmd))
        .await
        .map_err(|e| AppError::Internal(format!("执行远程播放控制任务失败: {e}")))?;

    match exec_res {
        Ok(mut snapshot) => {
            if snapshot.device_name.trim().is_empty() {
                snapshot.device_name = fallback_device_name;
            }
            write_json_response(reader.get_mut(), "200 OK", &snapshot, false).await
        }
        Err(err) => {
            let status_line = match err {
                AppError::AudioEngineUnavailable(_) => "503 Service Unavailable",
                AppError::NotFound(_) => "404 Not Found",
                _ => "400 Bad Request",
            };
            write_json_response(
                reader.get_mut(),
                status_line,
                &serde_json::json!({
                    "ok": false,
                    "error": err.code(),
                    "message": err.to_string(),
                }),
                false,
            )
            .await
        }
    }
}

async fn handle_api_now_playing(
    stream: &mut TcpStream,
    ctx: &ConnectionContext,
    head_only: bool,
) -> AppResult<()> {
    let Some(bridge) = read_bridge(&ctx.bridge) else {
        return write_error_json(
            stream,
            "503 Service Unavailable",
            "bridge_unavailable",
            head_only,
        )
        .await;
    };

    let fallback_device_name = ctx.device_name.clone();
    let mut snapshot = tokio::task::spawn_blocking(move || bridge.now_playing_snapshot())
        .await
        .map_err(|e| AppError::Internal(format!("读取当前播放快照失败: {e}")))?;

    if snapshot.device_name.trim().is_empty() {
        snapshot.device_name = fallback_device_name;
    }

    write_json_response(stream, "200 OK", &snapshot, head_only).await
}

async fn handle_api_handoff(
    reader: &mut BufReader<TcpStream>,
    head: &ParsedRequestHead,
    ctx: &ConnectionContext,
    peer_ip: &str,
) -> AppResult<()> {
    let Some(bridge) = read_bridge(&ctx.bridge) else {
        return write_error_json(
            reader.get_mut(),
            "503 Service Unavailable",
            "bridge_unavailable",
            false,
        )
        .await;
    };

    let body_bytes = match read_bounded_body(reader, head, MAX_HANDOFF_BODY_BYTES).await {
        Ok(bytes) => bytes,
        Err(AppError::SecurityViolation(_)) => {
            return write_error_json(
                reader.get_mut(),
                "413 Payload Too Large",
                "payload_too_large",
                false,
            )
            .await;
        }
        Err(err) => return Err(err),
    };

    let req: LanHandoffRequest = match serde_json::from_slice(&body_bytes) {
        Ok(parsed) => parsed,
        Err(_) => {
            return write_error_json(
                reader.get_mut(),
                "400 Bad Request",
                "invalid_handoff_payload",
                false,
            )
            .await;
        }
    };

    let peer_ip_owned = peer_ip.to_string();
    let handoff_res =
        tokio::task::spawn_blocking(move || bridge.apply_incoming_handoff(req, &peer_ip_owned))
            .await
            .map_err(|e| AppError::Internal(format!("执行跨端听歌接力任务失败: {e}")))?;

    match handoff_res {
        Ok(result) => write_json_response(reader.get_mut(), "200 OK", &result, false).await,
        Err(err) => {
            let status_line = match err {
                AppError::AudioEngineUnavailable(_) => "503 Service Unavailable",
                _ => "400 Bad Request",
            };
            write_json_response(
                reader.get_mut(),
                status_line,
                &serde_json::json!({
                    "ok": false,
                    "error": err.code(),
                    "message": err.to_string(),
                }),
                false,
            )
            .await
        }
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

    // Resolve album artwork strictly from the database album record via 3-tier fallback
    // (never from client path input).
    let db = ctx.db.clone();
    let cover_cache = Arc::clone(&ctx.cover_exists_cache);
    let resolved_opt = tokio::task::spawn_blocking(move || -> AppResult<Option<ResolvedAlbumCover>> {
        let Some(album) = db.get_local_album(&album_id)? else {
            return Ok(None);
        };
        let resolved = resolve_album_cover_three_tier(&db, &album, None);
        update_cover_existence_cache(&cover_cache, &album, resolved.is_some());
        Ok(resolved)
    })
    .await
    .map_err(|e| AppError::Internal(format!("查询专辑封面失败: {e}")))??;

    let Some(resolved) = resolved_opt else {
        return write_error_json(stream, "404 Not Found", "cover_not_found", head_only).await;
    };

    match resolved {
        ResolvedAlbumCover::File { path, mime } => {
            let Ok(meta) = fs::metadata(&path).await else {
                return write_error_json(stream, "404 Not Found", "cover_not_found", head_only)
                    .await;
            };
            if !meta.is_file() || meta.len() == 0 {
                return write_error_json(stream, "404 Not Found", "cover_not_found", head_only)
                    .await;
            }
            let total_len = meta.len();

            let Ok(mut file) = File::open(&path).await else {
                return write_error_json(stream, "404 Not Found", "cover_not_found", head_only)
                    .await;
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
        ResolvedAlbumCover::Embedded { bytes, mime } => {
            let header = format!(
                "HTTP/1.1 200 OK\r\n\
                 Content-Type: {mime}\r\n\
                 Content-Length: {}\r\n\
                 Cache-Control: private, max-age=3600\r\n\
                 Access-Control-Allow-Origin: *\r\n\
                 Connection: close\r\n\r\n",
                bytes.len()
            );
            write_all_with_timeout(stream, header.as_bytes()).await?;

            if !head_only {
                for chunk in bytes.chunks(STREAM_CHUNK_BYTES) {
                    write_all_with_timeout(stream, chunk).await?;
                }
            }

            finish_response(stream).await
        }
    }
}

// ============================================================================
// HiRes Remote v2 Couch Reading Routes
// (`GET` / `HEAD` `/api/lyrics`, `/api/booklet`, `/api/booklet/file`)
// ============================================================================

async fn handle_api_lyrics(
    stream: &mut TcpStream,
    ctx: &ConnectionContext,
    query: &str,
    head_only: bool,
) -> AppResult<()> {
    let track_id = extract_query_param(query, "trackId")
        .or_else(|| extract_query_param(query, "id"))
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let Some(track_id) = track_id else {
        return write_error_json(stream, "400 Bad Request", "missing_track_id", head_only).await;
    };

    let db = ctx.db.clone();
    let payload_opt = tokio::task::spawn_blocking(move || -> AppResult<Option<RemoteLyricsResponse>> {
        let Some(track) = db.get_local_track(&track_id)? else {
            return Ok(None);
        };
        let assets = crate::audio::media_assets::load_track_media_assets_with_db(
            &db,
            &track.id,
            Path::new(&track.file_path),
            None,
        );
        let has_lyrics = !assets.synced_lyrics.is_empty() || assets.plain_lyrics.is_some();
        Ok(Some(RemoteLyricsResponse {
            ok: true,
            track_id: track.id,
            has_lyrics,
            lyric_source: assets.lyric_source,
            lyric_offset_ms: assets.lyric_offset_ms,
            synced_lyrics: assets.synced_lyrics,
            plain_lyrics: assets.plain_lyrics,
        }))
    })
    .await
    .map_err(|e| AppError::Internal(format!("查询曲目歌词失败: {e}")))??;

    match payload_opt {
        Some(payload) => write_json_response(stream, "200 OK", &payload, head_only).await,
        None => write_error_json(stream, "404 Not Found", "track_not_found", head_only).await,
    }
}

struct EnumeratedBookletEntry {
    kind: &'static str,
    path: PathBuf,
    file_name: String,
    size_bytes: u64,
    mime_type: &'static str,
}

fn booklet_image_mime_from_path(path: &Path) -> &'static str {
    let mut prefix = [0u8; 16];
    if let Some(n) = read_file_magic_prefix(path, &mut prefix) {
        if let Some(mime) = detect_image_mime(path, &prefix[..n]) {
            return mime;
        }
    }
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .as_deref()
    {
        Some("png") => "image/png",
        Some("webp") => "image/webp",
        _ => "image/jpeg",
    }
}

/// Deterministic booklet file enumeration shared identically by `/api/booklet` and
/// `/api/booklet/file`: `booklet_pdfs` sorted by path first, then `booklet_images` sorted by path.
fn enumerate_album_booklet_entries(album_folder: &Path) -> Vec<EnumeratedBookletEntry> {
    let mut assets = crate::audio::media_assets::scan_album_booklets(album_folder);
    assets.booklet_pdfs.sort_by(|a, b| a.path.cmp(&b.path));
    assets.booklet_images.sort_by(|a, b| a.path.cmp(&b.path));

    let mut entries =
        Vec::with_capacity(assets.booklet_pdfs.len() + assets.booklet_images.len());
    for pdf in assets.booklet_pdfs {
        entries.push(EnumeratedBookletEntry {
            kind: "pdf",
            path: PathBuf::from(&pdf.path),
            file_name: pdf.file_name,
            size_bytes: pdf.size_bytes,
            mime_type: "application/pdf",
        });
    }
    for img in assets.booklet_images {
        let img_path = PathBuf::from(&img.path);
        let mime_type = booklet_image_mime_from_path(&img_path);
        entries.push(EnumeratedBookletEntry {
            kind: "image",
            path: img_path,
            file_name: img.file_name,
            size_bytes: img.size_bytes,
            mime_type,
        });
    }
    entries
}

async fn handle_api_booklet(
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

    let db = ctx.db.clone();
    let catalog_opt = tokio::task::spawn_blocking(move || -> AppResult<Option<RemoteBookletCatalog>> {
        let Some(album) = db.get_local_album(&album_id)? else {
            return Ok(None);
        };

        let encoded_album_id = urlencoding::encode(&album.id);
        let entries = enumerate_album_booklet_entries(Path::new(&album.folder_path));
        let files: Vec<RemoteBookletFileItem> = entries
            .into_iter()
            .enumerate()
            .map(|(idx, item)| RemoteBookletFileItem {
                index: idx,
                kind: item.kind.to_string(),
                file_name: item.file_name,
                size_bytes: item.size_bytes,
                mime_type: item.mime_type.to_string(),
                url: format!("/api/booklet/file?albumId={encoded_album_id}&index={idx}"),
            })
            .collect();

        let mut rip_logs =
            crate::audio::media_assets::read_rip_logs(&album.folder_path).unwrap_or_default();
        for log in &mut rip_logs {
            log.sync_tool_fields();
            log.path = log.file_name.clone();
        }

        Ok(Some(RemoteBookletCatalog {
            ok: true,
            album_id: album.id,
            album_title: album.title,
            files: files.clone(),
            booklets: files,
            rip_logs,
        }))
    })
    .await
    .map_err(|e| AppError::Internal(format!("查询专辑画册与日志失败: {e}")))??;

    match catalog_opt {
        Some(catalog) => write_json_response(stream, "200 OK", &catalog, head_only).await,
        None => write_error_json(stream, "404 Not Found", "album_not_found", head_only).await,
    }
}

enum BookletFileLookup {
    AlbumNotFound,
    IndexOutOfBounds,
    Found {
        album_folder: PathBuf,
        target_path: PathBuf,
        mime_type: &'static str,
    },
}

async fn handle_api_booklet_file(
    stream: &mut TcpStream,
    ctx: &ConnectionContext,
    query: &str,
    range_hdr: Option<&str>,
    head_only: bool,
) -> AppResult<()> {
    let album_id = extract_query_param(query, "albumId")
        .or_else(|| extract_query_param(query, "id"))
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let Some(album_id) = album_id else {
        return write_error_json(stream, "400 Bad Request", "missing_album_id", head_only).await;
    };

    let Some(index) = extract_query_param(query, "index")
        .and_then(|raw| raw.trim().parse::<usize>().ok())
    else {
        return write_error_json(stream, "400 Bad Request", "invalid_booklet_index", head_only)
            .await;
    };

    let db = ctx.db.clone();
    let lookup = tokio::task::spawn_blocking(move || -> AppResult<BookletFileLookup> {
        let Some(album) = db.get_local_album(&album_id)? else {
            return Ok(BookletFileLookup::AlbumNotFound);
        };
        let album_folder = PathBuf::from(&album.folder_path);
        let mut entries = enumerate_album_booklet_entries(&album_folder);
        if index >= entries.len() {
            return Ok(BookletFileLookup::IndexOutOfBounds);
        }
        let chosen = entries.swap_remove(index);
        Ok(BookletFileLookup::Found {
            album_folder,
            target_path: chosen.path,
            mime_type: chosen.mime_type,
        })
    })
    .await
    .map_err(|e| AppError::Internal(format!("查询专辑画册文件失败: {e}")))??;

    let (album_folder, target_path, mime_type) = match lookup {
        BookletFileLookup::AlbumNotFound => {
            return write_error_json(stream, "404 Not Found", "album_not_found", head_only).await;
        }
        BookletFileLookup::IndexOutOfBounds => {
            return write_error_json(
                stream,
                "404 Not Found",
                "booklet_file_not_found",
                head_only,
            )
            .await;
        }
        BookletFileLookup::Found {
            album_folder,
            target_path,
            mime_type,
        } => (album_folder, target_path, mime_type),
    };

    // SECURITY CHECK: prevent symlink escapes outside the album directory.
    let Ok(canon_folder) = fs::canonicalize(&album_folder).await else {
        return write_error_json(stream, "404 Not Found", "album_not_found", head_only).await;
    };
    let Ok(canon_target) = fs::canonicalize(&target_path).await else {
        return write_error_json(
            stream,
            "404 Not Found",
            "booklet_file_not_found",
            head_only,
        )
        .await;
    };
    if !canon_target.starts_with(&canon_folder) {
        return write_error_json(
            stream,
            "403 Forbidden",
            "booklet_path_forbidden",
            head_only,
        )
        .await;
    }

    let Ok(meta) = fs::metadata(&canon_target).await else {
        return write_error_json(
            stream,
            "404 Not Found",
            "booklet_file_not_found",
            head_only,
        )
        .await;
    };
    if !meta.is_file() {
        return write_error_json(
            stream,
            "404 Not Found",
            "booklet_file_not_found",
            head_only,
        )
        .await;
    }

    let total_len = meta.len();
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

    let mut file_opt = if !head_only && send_len > 0 {
        let Ok(mut file) = File::open(&canon_target).await else {
            return write_error_json(
                stream,
                "404 Not Found",
                "booklet_file_not_found",
                head_only,
            )
            .await;
        };
        if start > 0 {
            file.seek(SeekFrom::Start(start)).await?;
        }
        Some(file)
    } else {
        None
    };

    let header = format!(
        "HTTP/1.1 {status_line}\r\n\
         Content-Type: {mime_type}\r\n\
         Content-Length: {send_len}\r\n\
         Accept-Ranges: bytes\r\n\
         {content_range_hdr}\
         Cache-Control: private, max-age=3600\r\n\
         Access-Control-Allow-Origin: *\r\n\
         Access-Control-Expose-Headers: Accept-Ranges, Content-Range, Content-Length\r\n\
         Connection: close\r\n\r\n"
    );
    write_all_with_timeout(stream, header.as_bytes()).await?;

    if let Some(ref mut file) = file_opt {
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

    // Case A — Virtual SACD ISO track (`sacd-iso://track/<N>`) streamed as bit-exact `.dsf`
    if let Some(track_no) = parse_sacd_track_uri(track.cue_path.as_deref()) {
        return stream_sacd_iso_virtual_dsf(stream, &file_path, track_no, range_hdr, head_only)
            .await;
    }

    // Case B — Virtual `.cue` track backed by WAV / RF64 / AIFF / AIFC / FLAC
    if is_virtual_cue_track(&track) {
        let probe_path = file_path.clone();
        let start_secs = track.start_secs;
        let end_secs = track.end_secs;
        let slice_opt = tokio::task::spawn_blocking(move || {
            probe_lossless_pcm_spec(&probe_path)
                .ok()
                .and_then(|spec| lossless_cue_slice_from_spec(spec, start_secs, end_secs))
        })
        .await
        .ok()
        .flatten();

        if let Some(slice) = slice_opt {
            return stream_lossless_cue_slice(stream, &file_path, slice, range_hdr, head_only)
                .await;
        }

        // Unsupported exotic CUE backing image (e.g. APE/WV): fall back to backing file with CUE boundary headers.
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

    // Case C — Regular physical audio file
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
// Virtual SACD ISO -> DSF Streaming (`sacd-iso://track/<N>`)
// ============================================================================

async fn stream_sacd_iso_virtual_dsf(
    stream: &mut TcpStream,
    iso_path: &Path,
    track_no: u32,
    range_hdr: Option<&str>,
    head_only: bool,
) -> AppResult<()> {
    let open_path = iso_path.to_path_buf();
    let reader_res =
        tokio::task::spawn_blocking(move || SacdVirtualDsfReader::open(&open_path, track_no))
            .await
            .map_err(|e| AppError::Internal(format!("打开 SACD 虚拟流失败: {e}")))?;

    let mut reader = match reader_res {
        Ok(r) => r,
        Err(AppError::NotFound(_)) => {
            return write_error_json(stream, "404 Not Found", "sacd_track_not_found", head_only)
                .await;
        }
        Err(err) => {
            return write_json_response(
                stream,
                "400 Bad Request",
                &serde_json::json!({
                    "error": err.code(),
                    "message": err.to_string(),
                }),
                head_only,
            )
            .await;
        }
    };

    let total_len = reader.total_len();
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
         Content-Type: audio/x-dsf\r\n\
         Content-Length: {send_len}\r\n\
         Accept-Ranges: bytes\r\n\
         {content_range_hdr}\
         Access-Control-Allow-Origin: *\r\n\
         Access-Control-Expose-Headers: Accept-Ranges, Content-Range, Content-Length\r\n\
         Connection: close\r\n\r\n"
    );
    write_all_with_timeout(stream, header.as_bytes()).await?;

    if !head_only && send_len > 0 {
        let (tx, mut rx) = mpsc::channel::<AppResult<Vec<u8>>>(STREAM_CHANNEL_CAPACITY);
        let producer = tokio::task::spawn_blocking(move || {
            if start > 0 {
                if let Err(err) = reader.seek(SeekFrom::Start(start)) {
                    let _ = tx.blocking_send(Err(AppError::from(err)));
                    return;
                }
            }
            let mut remaining = send_len;
            let mut buf = vec![0u8; STREAM_CHUNK_BYTES];
            while remaining > 0 {
                let want = (remaining as usize).min(buf.len());
                match reader.read(&mut buf[..want]) {
                    Ok(0) => break,
                    Ok(n) => {
                        remaining = remaining.saturating_sub(n as u64);
                        if tx.blocking_send(Ok(buf[..n].to_vec())).is_err() {
                            break;
                        }
                    }
                    Err(ref e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(err) => {
                        let _ = tx.blocking_send(Err(AppError::from(err)));
                        break;
                    }
                }
            }
        });

        let mut stream_err: Option<AppError> = None;
        while let Some(chunk_res) = rx.recv().await {
            match chunk_res {
                Ok(chunk) => {
                    if let Err(err) = write_all_with_timeout(stream, &chunk).await {
                        stream_err = Some(err);
                        break;
                    }
                }
                Err(err) => {
                    stream_err = Some(err);
                    break;
                }
            }
        }
        drop(rx);
        let _ = producer.await;
        if let Some(err) = stream_err {
            return Err(err);
        }
    }

    finish_response(stream).await
}

// ============================================================================
// Virtual `.cue` Lossless Slice Streaming (WAV / RF64 / AIFF / AIFC / FLAC)
// ============================================================================

#[derive(Debug, Clone, Copy)]
struct LosslessCueSlice {
    sample_rate: u32,
    channels: u16,
    container_bits_per_sample: u16,
    is_float: bool,
    block_align: u16,
    start_frame: u64,
    end_frame: u64,
    slice_frames: u64,
    pcm_bytes: u64,
}

impl LosslessCueSlice {
    fn use_rf64(&self) -> bool {
        self.pcm_bytes > MAX_RIFF_WAV_DATA_BYTES
    }

    fn header_len(&self) -> u64 {
        if self.use_rf64() {
            RF64_HEADER_80_BYTES
        } else {
            WAV_HEADER_44_BYTES
        }
    }

    fn total_len(&self) -> u64 {
        self.header_len().saturating_add(self.pcm_bytes)
    }
}

fn lossless_cue_slice_from_spec(
    spec: LosslessPcmSpec,
    start_secs: f64,
    end_secs: Option<f64>,
) -> Option<LosslessCueSlice> {
    if spec.sample_rate == 0 || spec.channels == 0 || spec.bits_per_sample == 0 {
        return None;
    }
    let bytes_per_sample = ((spec.bits_per_sample as u64).saturating_add(7) / 8).clamp(1, 8);
    let container_bits_per_sample = u16::try_from(bytes_per_sample.saturating_mul(8)).ok()?;
    let block_align = spec.channels.checked_mul(bytes_per_sample as u16)?;
    if block_align == 0 {
        return None;
    }
    let frame_bytes = block_align as u64;

    let clean_start = if start_secs.is_finite() && start_secs > 0.0 {
        start_secs
    } else {
        0.0
    };
    let (raw_start, _) = align_cue_frame_index(clean_start, spec.sample_rate);
    let start_frame = if spec.total_frames > 0 {
        raw_start.min(spec.total_frames)
    } else {
        raw_start
    };

    let end_frame = match end_secs {
        Some(end_s) if end_s.is_finite() && end_s > clean_start => {
            let (raw_end, _) = align_cue_frame_index(end_s, spec.sample_rate);
            let clamped = if spec.total_frames > 0 {
                raw_end.min(spec.total_frames)
            } else {
                raw_end
            };
            clamped.max(start_frame)
        }
        _ => {
            if spec.total_frames == 0 {
                return None;
            }
            spec.total_frames.max(start_frame)
        }
    };

    let slice_frames = end_frame.saturating_sub(start_frame);
    let pcm_bytes = slice_frames.checked_mul(frame_bytes)?;

    Some(LosslessCueSlice {
        sample_rate: spec.sample_rate,
        channels: spec.channels,
        container_bits_per_sample,
        is_float: spec.is_float,
        block_align,
        start_frame,
        end_frame,
        slice_frames,
        pcm_bytes,
    })
}

fn build_virtual_wav_header(slice: &LosslessCueSlice) -> Vec<u8> {
    let audio_format: u16 = if slice.is_float { 3 } else { 1 };
    let byte_rate = slice.sample_rate.saturating_mul(slice.block_align as u32);

    if slice.use_rf64() {
        let riff_size_64 = (RF64_HEADER_80_BYTES - 8).saturating_add(slice.pcm_bytes);
        let mut hdr = Vec::with_capacity(RF64_HEADER_80_BYTES as usize);
        hdr.extend_from_slice(b"RF64");
        hdr.extend_from_slice(&u32::MAX.to_le_bytes());
        hdr.extend_from_slice(b"WAVE");
        hdr.extend_from_slice(b"ds64");
        hdr.extend_from_slice(&28u32.to_le_bytes());
        hdr.extend_from_slice(&riff_size_64.to_le_bytes());
        hdr.extend_from_slice(&slice.pcm_bytes.to_le_bytes());
        hdr.extend_from_slice(&slice.slice_frames.to_le_bytes());
        hdr.extend_from_slice(&0u32.to_le_bytes());
        hdr.extend_from_slice(b"fmt ");
        hdr.extend_from_slice(&16u32.to_le_bytes());
        hdr.extend_from_slice(&audio_format.to_le_bytes());
        hdr.extend_from_slice(&slice.channels.to_le_bytes());
        hdr.extend_from_slice(&slice.sample_rate.to_le_bytes());
        hdr.extend_from_slice(&byte_rate.to_le_bytes());
        hdr.extend_from_slice(&slice.block_align.to_le_bytes());
        hdr.extend_from_slice(&slice.container_bits_per_sample.to_le_bytes());
        hdr.extend_from_slice(b"data");
        hdr.extend_from_slice(&u32::MAX.to_le_bytes());
        hdr
    } else {
        let data_bytes = slice.pcm_bytes as u32;
        let riff_size = 36u32.saturating_add(data_bytes);
        let mut hdr = Vec::with_capacity(WAV_HEADER_44_BYTES as usize);
        hdr.extend_from_slice(b"RIFF");
        hdr.extend_from_slice(&riff_size.to_le_bytes());
        hdr.extend_from_slice(b"WAVE");
        hdr.extend_from_slice(b"fmt ");
        hdr.extend_from_slice(&16u32.to_le_bytes());
        hdr.extend_from_slice(&audio_format.to_le_bytes());
        hdr.extend_from_slice(&slice.channels.to_le_bytes());
        hdr.extend_from_slice(&slice.sample_rate.to_le_bytes());
        hdr.extend_from_slice(&byte_rate.to_le_bytes());
        hdr.extend_from_slice(&slice.block_align.to_le_bytes());
        hdr.extend_from_slice(&slice.container_bits_per_sample.to_le_bytes());
        hdr.extend_from_slice(b"data");
        hdr.extend_from_slice(&data_bytes.to_le_bytes());
        hdr
    }
}

async fn stream_lossless_cue_slice(
    stream: &mut TcpStream,
    file_path: &Path,
    slice: LosslessCueSlice,
    range_hdr: Option<&str>,
    head_only: bool,
) -> AppResult<()> {
    let virtual_total_len = slice.total_len();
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
        let wav_hdr = build_virtual_wav_header(&slice);
        let hdr_len = wav_hdr.len() as u64;
        let mut cursor = start;
        let mut remaining = send_len;

        if cursor < hdr_len && remaining > 0 {
            let hdr_start = cursor as usize;
            let hdr_take = ((hdr_len as usize) - hdr_start).min(remaining as usize);
            write_all_with_timeout(stream, &wav_hdr[hdr_start..hdr_start + hdr_take]).await?;
            cursor = cursor.saturating_add(hdr_take as u64);
            remaining = remaining.saturating_sub(hdr_take as u64);
        }

        if remaining > 0 {
            let pcm_range_start = cursor.saturating_sub(hdr_len);
            let frame_bytes = slice.block_align as u64;
            let skip_frames = pcm_range_start / frame_bytes;
            let mut lead_skip = (pcm_range_start % frame_bytes) as usize;
            let decode_start = slice
                .start_frame
                .saturating_add(skip_frames)
                .min(slice.end_frame);
            let end_offset_bytes = pcm_range_start.saturating_add(remaining);
            let end_rel_frames = end_offset_bytes.div_ceil(frame_bytes);
            let decode_end = slice
                .start_frame
                .saturating_add(end_rel_frames)
                .min(slice.end_frame);

            let (tx, mut rx) = mpsc::channel::<AppResult<Vec<u8>>>(STREAM_CHANNEL_CAPACITY);
            let src_path = file_path.to_path_buf();
            let mut bytes_left = remaining;

            let producer = tokio::task::spawn_blocking(move || {
                let res = stream_lossless_pcm_le_range(
                    &src_path,
                    decode_start,
                    Some(decode_end),
                    |chunk| {
                        if bytes_left == 0 {
                            return Ok(false);
                        }
                        let available = if lead_skip > 0 {
                            if lead_skip >= chunk.len() {
                                lead_skip -= chunk.len();
                                return Ok(true);
                            }
                            let rest = &chunk[lead_skip..];
                            lead_skip = 0;
                            rest
                        } else {
                            chunk
                        };
                        let take = (bytes_left as usize).min(available.len());
                        if take == 0 {
                            return Ok(false);
                        }
                        for piece in available[..take].chunks(STREAM_CHUNK_BYTES) {
                            if tx.blocking_send(Ok(piece.to_vec())).is_err() {
                                return Ok(false);
                            }
                        }
                        bytes_left = bytes_left.saturating_sub(take as u64);
                        Ok(bytes_left > 0)
                    },
                );
                if let Err(err) = res {
                    let _ = tx.blocking_send(Err(err));
                }
            });

            let mut stream_err: Option<AppError> = None;
            while let Some(chunk_res) = rx.recv().await {
                match chunk_res {
                    Ok(chunk) => {
                        if let Err(err) = write_all_with_timeout(stream, &chunk).await {
                            stream_err = Some(err);
                            break;
                        }
                    }
                    Err(err) => {
                        stream_err = Some(err);
                        break;
                    }
                }
            }
            drop(rx);
            let _ = producer.await;
            if let Some(err) = stream_err {
                return Err(err);
            }
        }
    }

    finish_response(stream).await
}

// ============================================================================
// Reverse Wireless Archive Upload (`POST /api/diff` & `PUT /api/upload`)
// ============================================================================

fn resolve_reverse_upload_target_root(db: &Database) -> PathBuf {
    db.get_settings()
        .ok()
        .map(|s| s.default_download_dir.trim().to_string())
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(crate::models::AppSettings::default().default_download_dir)
        })
}

#[cfg(windows)]
fn query_os_free_and_total_bytes(target_dir: &Path) -> Option<(u64, u64)> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;

    let mut probe = if target_dir.is_relative() {
        std::env::current_dir()
            .map(|cwd| cwd.join(target_dir))
            .unwrap_or_else(|_| target_dir.to_path_buf())
    } else {
        target_dir.to_path_buf()
    };

    while !probe.exists() {
        match probe.parent() {
            Some(parent) if parent != probe => probe = parent.to_path_buf(),
            _ => break,
        }
    }
    if !probe.exists() {
        return None;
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
        None
    } else {
        Some((free_bytes_available, total_bytes))
    }
}

#[cfg(not(windows))]
fn query_os_free_and_total_bytes(_target_dir: &Path) -> Option<(u64, u64)> {
    None
}

fn query_free_and_total_bytes(
    target_dir: &Path,
    test_override: &Arc<StdMutex<Option<u64>>>,
) -> (u64, u64) {
    let os_pair = query_os_free_and_total_bytes(target_dir);
    let forced = *test_override
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    match (forced, os_pair) {
        (Some(free), Some((_, total))) => (free, total.max(free)),
        (Some(free), None) => (free, free),
        (None, Some((free, total))) => (free, total),
        (None, None) => (0, 0),
    }
}

fn query_known_free_bytes(
    target_dir: &Path,
    test_override: &Arc<StdMutex<Option<u64>>>,
) -> Option<u64> {
    let forced = *test_override
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(free) = forced {
        return Some(free);
    }
    query_os_free_and_total_bytes(target_dir).map(|(free, _)| free)
}

fn rel_path_to_forward_string(rel_path: &Path) -> String {
    rel_path
        .components()
        .filter_map(|c| match c {
            Component::Normal(part) => Some(part.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/")
}

fn is_windows_reserved_device_stem(stem_lower: &str) -> bool {
    matches!(
        stem_lower,
        "con"
            | "prn"
            | "aux"
            | "nul"
            | "com1"
            | "com2"
            | "com3"
            | "com4"
            | "com5"
            | "com6"
            | "com7"
            | "com8"
            | "com9"
            | "lpt1"
            | "lpt2"
            | "lpt3"
            | "lpt4"
            | "lpt5"
            | "lpt6"
            | "lpt7"
            | "lpt8"
            | "lpt9"
    )
}

fn sanitize_reverse_upload_rel_path(raw: &str) -> AppResult<PathBuf> {
    if raw.is_empty() {
        return Err(AppError::InvalidInput("invalid_rel_path".to_string()));
    }

    let decoded = urlencoding::decode(raw)
        .map_err(|_| AppError::InvalidInput("invalid_rel_path".to_string()))?;
    if decoded.is_empty() || decoded.chars().count() > MAX_REVERSE_REL_CHARS {
        return Err(AppError::InvalidInput("invalid_rel_path".to_string()));
    }
    if decoded.chars().any(|c| c == '\0' || c.is_control()) {
        return Err(AppError::InvalidInput("invalid_rel_path".to_string()));
    }
    if decoded.starts_with('/') || decoded.starts_with('\\') {
        return Err(AppError::InvalidInput("invalid_rel_path".to_string()));
    }

    let normalized = decoded.replace('\\', "/");
    if normalized.starts_with('/') || normalized.ends_with('/') {
        return Err(AppError::InvalidInput("invalid_rel_path".to_string()));
    }

    let segments: Vec<&str> = normalized.split('/').collect();
    if segments.is_empty() || segments.len() > MAX_REVERSE_REL_DEPTH {
        return Err(AppError::InvalidInput("invalid_rel_path".to_string()));
    }

    let mut rel_buf = PathBuf::new();
    for seg in &segments {
        if seg.is_empty() || *seg == "." || *seg == ".." {
            return Err(AppError::InvalidInput("invalid_rel_path".to_string()));
        }
        if seg.ends_with('.') || seg.ends_with(' ') {
            return Err(AppError::InvalidInput("invalid_rel_path".to_string()));
        }
        if seg
            .chars()
            .any(|c| matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*'))
        {
            return Err(AppError::InvalidInput("invalid_rel_path".to_string()));
        }

        let lower = seg.to_ascii_lowercase();
        let stem = lower.split('.').next().unwrap_or("");
        if is_windows_reserved_device_stem(stem) {
            return Err(AppError::InvalidInput("invalid_rel_path".to_string()));
        }
        if lower.starts_with("._")
            || matches!(lower.as_str(), ".ds_store" | "thumbs.db" | "desktop.ini")
            || lower.ends_with(".url")
            || lower.ends_with(".lnk")
            || lower.ends_with(".syncpart")
            || lower.ends_with(".part")
            || lower.ends_with(".tmp")
        {
            return Err(AppError::InvalidInput("invalid_rel_path".to_string()));
        }

        rel_buf.push(seg);
    }

    if rel_buf.components().count() != segments.len()
        || !rel_buf
            .components()
            .all(|c| matches!(c, Component::Normal(_)))
    {
        return Err(AppError::InvalidInput("invalid_rel_path".to_string()));
    }

    Ok(rel_buf)
}

fn is_allowed_reverse_upload_ext(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .is_some_and(|ext| {
            matches!(
                ext.as_str(),
                "flac"
                    | "wav"
                    | "wave"
                    | "rf64"
                    | "aif"
                    | "aiff"
                    | "aifc"
                    | "dsf"
                    | "dff"
                    | "iso"
                    | "m4a"
                    | "alac"
                    | "ape"
                    | "wv"
                    | "tak"
                    | "tta"
                    | "mp3"
                    | "ogg"
                    | "opus"
                    | "aac"
                    | "cue"
                    | "lrc"
                    | "log"
                    | "txt"
                    | "md5"
                    | "ffp"
                    | "accurip"
                    | "m3u"
                    | "m3u8"
                    | "pdf"
                    | "jpg"
                    | "jpeg"
                    | "png"
                    | "webp"
            )
        })
}

fn is_symlink_or_reparse_point(meta: &std::fs::Metadata) -> bool {
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        if (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
            return true;
        }
    }
    false
}

fn verify_no_symlink_escape(target_root: &Path, rel_path: &Path) -> AppResult<()> {
    if rel_path.as_os_str().is_empty()
        || !rel_path
            .components()
            .all(|c| matches!(c, Component::Normal(_)))
    {
        return Err(AppError::SecurityViolation("invalid_rel_path".to_string()));
    }
    if !target_root.exists() {
        return Ok(());
    }

    let canon_root = std::fs::canonicalize(target_root)
        .map_err(|e| AppError::Io(format!("规范化上传根目录失败: {e}")))?;

    let mut cursor = target_root.to_path_buf();
    let mut deepest_existing = target_root.to_path_buf();

    for comp in rel_path.components() {
        let Component::Normal(part) = comp else {
            return Err(AppError::SecurityViolation("invalid_rel_path".to_string()));
        };
        cursor.push(part);
        match std::fs::symlink_metadata(&cursor) {
            Ok(meta) => {
                if is_symlink_or_reparse_point(&meta) {
                    return Err(AppError::SecurityViolation(
                        "symlink_escape_blocked".to_string(),
                    ));
                }
                deepest_existing = cursor.clone();
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                break;
            }
            Err(err) => {
                return Err(AppError::Io(format!("检查上传目标路径失败: {err}")));
            }
        }
    }

    let canon_existing = std::fs::canonicalize(&deepest_existing)
        .map_err(|e| AppError::Io(format!("规范化上传祖先目录失败: {e}")))?;
    if !canon_existing.starts_with(&canon_root) {
        return Err(AppError::SecurityViolation(
            "symlink_escape_blocked".to_string(),
        ));
    }

    Ok(())
}

fn resolve_reverse_album_scan_dir(target_root: &Path, rel_path: &Path) -> PathBuf {
    let mut comps = rel_path.components();
    let first = comps.next();
    let second = comps.next();
    match (first, second) {
        (Some(Component::Normal(top_dir)), Some(_)) => target_root.join(top_dir),
        _ => target_root.to_path_buf(),
    }
}

async fn drain_raw_bytes_bounded(reader: &mut BufReader<TcpStream>, max_bytes: u64) {
    if max_bytes == 0 {
        return;
    }
    let drain_timeout = Duration::from_millis(500);
    let mut scratch = [0u8; 16 * 1024];
    let mut remaining = max_bytes;
    while remaining > 0 {
        let want = (remaining as usize).min(scratch.len());
        match tokio::time::timeout(drain_timeout, reader.read(&mut scratch[..want])).await {
            Ok(Ok(0)) | Err(_) | Ok(Err(_)) => break,
            Ok(Ok(n)) => {
                remaining = remaining.saturating_sub(n as u64);
            }
        }
    }
}

/// Drain up to `max_bytes` of unread request payload before writing an early `400`/`401`/`507`
/// error response so Windows Winsock closes cleanly without sending TCP RST to the client.
async fn drain_unread_body_bounded(
    reader: &mut BufReader<TcpStream>,
    head: &ParsedRequestHead,
    max_bytes: usize,
) {
    if max_bytes == 0 || head.expect_continue {
        return;
    }
    let drain_timeout = Duration::from_millis(500);
    let mut scratch = [0u8; 16 * 1024];

    if head.is_chunked {
        let mut drained: usize = 0;
        loop {
            if drained >= max_bytes {
                break;
            }
            let mut size_line = String::new();
            let Ok(got) = read_bounded_line_with_timeout(
                reader,
                &mut size_line,
                drain_timeout,
                MAX_CHUNK_LINE_BYTES,
            )
            .await
            else {
                break;
            };
            if got == 0 {
                break;
            }
            drained = drained.saturating_add(got);
            let hex_part = size_line.trim().split(';').next().unwrap_or("").trim();
            let Ok(chunk_len) = usize::from_str_radix(hex_part, 16) else {
                break;
            };
            if chunk_len == 0 {
                let mut trailer_drained: usize = 0;
                loop {
                    if trailer_drained >= MAX_HEADER_BYTES {
                        break;
                    }
                    let mut trailer = String::new();
                    match read_bounded_line_with_timeout(
                        reader,
                        &mut trailer,
                        drain_timeout,
                        MAX_CHUNK_LINE_BYTES,
                    )
                    .await
                    {
                        Ok(n) if n > 0 && !trailer.trim().is_empty() => {
                            trailer_drained = trailer_drained.saturating_add(n);
                            continue;
                        }
                        _ => break,
                    }
                }
                break;
            }
            let mut chunk_rem = chunk_len;
            while chunk_rem > 0 && drained < max_bytes {
                let want = chunk_rem
                    .min(scratch.len())
                    .min(max_bytes.saturating_sub(drained));
                match tokio::time::timeout(drain_timeout, reader.read(&mut scratch[..want])).await {
                    Ok(Ok(0)) | Err(_) | Ok(Err(_)) => return,
                    Ok(Ok(n)) => {
                        chunk_rem = chunk_rem.saturating_sub(n);
                        drained = drained.saturating_add(n);
                    }
                }
            }
            if chunk_rem > 0 {
                break;
            }
            let mut crlf = [0u8; 2];
            if !matches!(
                tokio::time::timeout(drain_timeout, reader.read_exact(&mut crlf)).await,
                Ok(Ok(_))
            ) {
                break;
            }
        }
        return;
    }

    let to_drain = head.content_length.unwrap_or(0).min(max_bytes as u64);
    drain_raw_bytes_bounded(reader, to_drain).await;
}

#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
enum ReverseDiffFileEntry {
    PathOnly(String),
    Detailed {
        #[serde(
            default,
            alias = "path",
            alias = "relativePath",
            alias = "relative_path"
        )]
        rel: String,
        #[serde(default, alias = "sizeBytes", alias = "size_bytes")]
        size: Option<u64>,
    },
}

impl ReverseDiffFileEntry {
    fn into_rel_and_size(self) -> (String, Option<u64>) {
        match self {
            Self::PathOnly(rel) => (rel, None),
            Self::Detailed { rel, size } => (rel, size),
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReverseDiffRequestObj {
    #[serde(default)]
    albums: Vec<String>,
    #[serde(default)]
    files: Vec<ReverseDiffFileEntry>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
enum ReverseDiffRequest {
    BarePaths(Vec<String>),
    Structured(ReverseDiffRequestObj),
}

struct ReverseDiffComputation {
    missing_albums: Vec<String>,
    missing_files: Vec<String>,
    invalid_files: Vec<String>,
    existing_count: u32,
    target_dir: String,
}

fn compute_reverse_diff(
    target_root: &Path,
    albums: Vec<String>,
    files: Vec<ReverseDiffFileEntry>,
) -> ReverseDiffComputation {
    let mut missing_albums = Vec::new();
    let mut missing_files = Vec::new();
    let mut invalid_files = Vec::new();
    let mut existing_count: u32 = 0;

    for raw_album in albums {
        let trimmed = raw_album.trim_end_matches(['/', '\\']);
        let Ok(rel_alb) = sanitize_reverse_upload_rel_path(trimmed) else {
            invalid_files.push(raw_album);
            continue;
        };
        if verify_no_symlink_escape(target_root, &rel_alb).is_err() {
            invalid_files.push(raw_album);
            continue;
        }
        let alb_dir = target_root.join(&rel_alb);
        let exists_dir = std::fs::symlink_metadata(&alb_dir)
            .ok()
            .is_some_and(|meta| meta.is_dir() && !is_symlink_or_reparse_point(&meta));
        if !exists_dir {
            missing_albums.push(rel_path_to_forward_string(&rel_alb));
        }
    }

    for entry in files {
        let (raw_rel, expected_size) = entry.into_rel_and_size();
        let Ok(rel_path) = sanitize_reverse_upload_rel_path(&raw_rel) else {
            invalid_files.push(raw_rel);
            continue;
        };
        if !is_allowed_reverse_upload_ext(&rel_path) {
            invalid_files.push(raw_rel);
            continue;
        }
        if verify_no_symlink_escape(target_root, &rel_path).is_err() {
            invalid_files.push(raw_rel);
            continue;
        }
        let dest = target_root.join(&rel_path);
        let exists_matching = match std::fs::symlink_metadata(&dest) {
            Ok(meta) if meta.is_file() && !is_symlink_or_reparse_point(&meta) => {
                match expected_size {
                    Some(sz) if sz > 0 => meta.len() == sz,
                    _ => true,
                }
            }
            _ => false,
        };
        if exists_matching {
            existing_count = existing_count.saturating_add(1);
        } else {
            missing_files.push(rel_path_to_forward_string(&rel_path));
        }
    }

    ReverseDiffComputation {
        missing_albums,
        missing_files,
        invalid_files,
        existing_count,
        target_dir: target_root.to_string_lossy().into_owned(),
    }
}

async fn handle_api_diff(
    reader: &mut BufReader<TcpStream>,
    head: &ParsedRequestHead,
    ctx: &ConnectionContext,
) -> AppResult<()> {
    let body_bytes = match read_bounded_body(reader, head, MAX_DIFF_BODY_BYTES).await {
        Ok(bytes) => bytes,
        Err(AppError::SecurityViolation(_)) => {
            return write_error_json(
                reader.get_mut(),
                "413 Payload Too Large",
                "payload_too_large",
                false,
            )
            .await;
        }
        Err(err) => return Err(err),
    };

    let (albums, files) = if body_bytes.is_empty() {
        (Vec::new(), Vec::new())
    } else {
        match serde_json::from_slice::<ReverseDiffRequest>(&body_bytes) {
            Ok(ReverseDiffRequest::BarePaths(paths)) => (
                Vec::new(),
                paths
                    .into_iter()
                    .map(ReverseDiffFileEntry::PathOnly)
                    .collect(),
            ),
            Ok(ReverseDiffRequest::Structured(obj)) => (obj.albums, obj.files),
            Err(_) => {
                return write_error_json(
                    reader.get_mut(),
                    "400 Bad Request",
                    "invalid_diff_payload",
                    false,
                )
                .await;
            }
        }
    };

    let db = ctx.db.clone();
    let diff = tokio::task::spawn_blocking(move || {
        let target_root = resolve_reverse_upload_target_root(&db);
        compute_reverse_diff(&target_root, albums, files)
    })
    .await
    .map_err(|e| AppError::Internal(format!("执行反向上传差异计算失败: {e}")))?;

    write_json_response(
        reader.get_mut(),
        "200 OK",
        &serde_json::json!({
            "ok": true,
            "missingAlbums": diff.missing_albums,
            "missingFiles": &diff.missing_files,
            "needUpload": &diff.missing_files,
            "invalidFiles": diff.invalid_files,
            "existingCount": diff.existing_count,
            "targetDir": diff.target_dir,
        }),
        false,
    )
    .await
}

struct SyncPartCleanupGuard {
    path: Option<PathBuf>,
}

impl SyncPartCleanupGuard {
    fn new(path: PathBuf) -> Self {
        Self { path: Some(path) }
    }

    fn disarm(&mut self) {
        self.path = None;
    }
}

impl Drop for SyncPartCleanupGuard {
    fn drop(&mut self) {
        if let Some(ref p) = self.path {
            let _ = std::fs::remove_file(p);
        }
    }
}

enum StreamUploadOutcome {
    Completed(u64),
    InsufficientStorage { unread_hint: u64 },
    PayloadTooLarge { unread_hint: u64 },
    BadRequest(&'static str),
}

async fn stream_upload_body_to_file(
    reader: &mut BufReader<TcpStream>,
    head: &ParsedRequestHead,
    tmp_file: &mut File,
    target_root: &Path,
    test_free_space_override: &Arc<StdMutex<Option<u64>>>,
) -> AppResult<StreamUploadOutcome> {
    let mut written: u64 = 0;
    let mut bytes_since_space_check: u64 = 0;
    let mut buf = vec![0u8; STREAM_CHUNK_BYTES];

    if head.is_chunked {
        loop {
            let mut size_line = String::new();
            let got = read_bounded_line_with_timeout(
                reader,
                &mut size_line,
                IDLE_CONNECTION_TIMEOUT,
                MAX_CHUNK_LINE_BYTES,
            )
            .await?;
            if got == 0 {
                return Err(AppError::Network("局域网上传 chunked 流意外中断".to_string()));
            }
            let hex_part = size_line.trim().split(';').next().unwrap_or("").trim();
            let Ok(chunk_len) = usize::from_str_radix(hex_part, 16) else {
                return Ok(StreamUploadOutcome::BadRequest("invalid_chunked_encoding"));
            };
            if chunk_len == 0 {
                let mut trailer_bytes: usize = 0;
                loop {
                    let mut trailer = String::new();
                    let n = read_bounded_line_with_timeout(
                        reader,
                        &mut trailer,
                        IDLE_CONNECTION_TIMEOUT,
                        MAX_CHUNK_LINE_BYTES,
                    )
                    .await?;
                    if n == 0 || trailer.trim().is_empty() {
                        break;
                    }
                    trailer_bytes = trailer_bytes.saturating_add(n);
                    if trailer_bytes > MAX_HEADER_BYTES {
                        return Err(AppError::SecurityViolation(
                            "HTTP chunked trailer 超过安全上限".to_string(),
                        ));
                    }
                }
                break;
            }
            if written.saturating_add(chunk_len as u64) > MAX_REVERSE_UPLOAD_FILE_BYTES {
                return Ok(StreamUploadOutcome::PayloadTooLarge {
                    unread_hint: MAX_EARLY_ERROR_DRAIN_BYTES as u64,
                });
            }
            let mut chunk_rem = chunk_len;
            while chunk_rem > 0 {
                let want = chunk_rem.min(buf.len());
                let n = tokio::time::timeout(IDLE_CONNECTION_TIMEOUT, reader.read(&mut buf[..want]))
                    .await
                    .map_err(|_| AppError::Network("局域网上传读取超时".to_string()))?
                    .map_err(AppError::from)?;
                if n == 0 {
                    return Err(AppError::Network("局域网上传连接意外中断".to_string()));
                }
                tmp_file.write_all(&buf[..n]).await?;
                written = written.saturating_add(n as u64);
                bytes_since_space_check = bytes_since_space_check.saturating_add(n as u64);
                chunk_rem = chunk_rem.saturating_sub(n);

                if bytes_since_space_check >= REVERSE_UPLOAD_SPACE_RECHECK_INTERVAL_BYTES {
                    bytes_since_space_check = 0;
                    let tr_chk = target_root.to_path_buf();
                    let ov_chk = Arc::clone(test_free_space_override);
                    let free_opt = tokio::task::spawn_blocking(move || {
                        query_known_free_bytes(&tr_chk, &ov_chk)
                    })
                    .await
                    .unwrap_or(None);
                    if let Some(free_bytes) = free_opt {
                        if free_bytes < MIN_REVERSE_UPLOAD_FREE_RESERVE_BYTES {
                            return Ok(StreamUploadOutcome::InsufficientStorage {
                                unread_hint: MAX_EARLY_ERROR_DRAIN_BYTES as u64,
                            });
                        }
                    }
                }
            }
            let mut crlf = [0u8; 2];
            read_exact_with_timeout(reader, &mut crlf).await?;
            if crlf != *b"\r\n" {
                return Ok(StreamUploadOutcome::BadRequest("invalid_chunked_encoding"));
            }
        }
        return Ok(StreamUploadOutcome::Completed(written));
    }

    let mut remaining = head.content_length.unwrap_or(0);
    if remaining > MAX_REVERSE_UPLOAD_FILE_BYTES {
        return Ok(StreamUploadOutcome::PayloadTooLarge {
            unread_hint: remaining.min(MAX_EARLY_ERROR_DRAIN_BYTES as u64),
        });
    }
    while remaining > 0 {
        let want = (remaining as usize).min(buf.len());
        let n = tokio::time::timeout(IDLE_CONNECTION_TIMEOUT, reader.read(&mut buf[..want]))
            .await
            .map_err(|_| AppError::Network("局域网上传读取超时".to_string()))?
            .map_err(AppError::from)?;
        if n == 0 {
            return Err(AppError::Network("局域网上传连接意外中断".to_string()));
        }
        if written.saturating_add(n as u64) > MAX_REVERSE_UPLOAD_FILE_BYTES {
            return Ok(StreamUploadOutcome::PayloadTooLarge {
                unread_hint: remaining.min(MAX_EARLY_ERROR_DRAIN_BYTES as u64),
            });
        }
        tmp_file.write_all(&buf[..n]).await?;
        written = written.saturating_add(n as u64);
        remaining = remaining.saturating_sub(n as u64);
        bytes_since_space_check = bytes_since_space_check.saturating_add(n as u64);

        if bytes_since_space_check >= REVERSE_UPLOAD_SPACE_RECHECK_INTERVAL_BYTES {
            bytes_since_space_check = 0;
            let tr_chk = target_root.to_path_buf();
            let ov_chk = Arc::clone(test_free_space_override);
            let free_opt =
                tokio::task::spawn_blocking(move || query_known_free_bytes(&tr_chk, &ov_chk))
                    .await
                    .unwrap_or(None);
            if let Some(free_bytes) = free_opt {
                if free_bytes < remaining.saturating_add(MIN_REVERSE_UPLOAD_FREE_RESERVE_BYTES) {
                    return Ok(StreamUploadOutcome::InsufficientStorage {
                        unread_hint: remaining.min(MAX_EARLY_ERROR_DRAIN_BYTES as u64),
                    });
                }
            }
        }
    }

    Ok(StreamUploadOutcome::Completed(written))
}

async fn schedule_debounced_album_scan(ctx: &ConnectionContext, scan_dir: PathBuf) {
    let delay_ms = ctx.scan_debounce_ms.load(Ordering::SeqCst);
    let generation = {
        let mut map = ctx.scan_debounce.lock().await;
        let entry = map.entry(scan_dir.clone()).or_insert(0);
        *entry = entry.wrapping_add(1);
        *entry
    };

    let debounce_map = Arc::clone(&ctx.scan_debounce);
    let bridge_lock = Arc::clone(&ctx.bridge);
    let server_library_gen = Arc::clone(&ctx.server_library_gen);
    let library_snapshot_cache = Arc::clone(&ctx.library_snapshot_cache);
    let playlists_snapshot_cache = Arc::clone(&ctx.playlists_snapshot_cache);
    let cancel = ctx.cancel.clone();

    tokio::spawn(async move {
        tokio::select! {
            _ = cancel.cancelled() => {
                let mut map = debounce_map.lock().await;
                if map.get(&scan_dir).copied() == Some(generation) {
                    map.remove(&scan_dir);
                }
                return;
            }
            _ = tokio::time::sleep(Duration::from_millis(delay_ms)) => {}
        }

        let is_latest = {
            let mut map = debounce_map.lock().await;
            if map.get(&scan_dir).copied() == Some(generation) {
                map.remove(&scan_dir);
                true
            } else {
                false
            }
        };

        if !is_latest {
            return;
        }

        if let Some(bridge) = read_bridge(&bridge_lock) {
            let dir_for_scan = scan_dir.clone();
            let res = tokio::task::spawn_blocking(move || {
                bridge.scan_imported_album_dir(&dir_for_scan)
            })
            .await;
            match res {
                Ok(Ok(())) => {
                    info!(
                        "PC LAN reverse upload auto-scanned album directory: {}",
                        scan_dir.display()
                    );
                }
                Ok(Err(err)) => {
                    warn!(
                        "PC LAN reverse upload auto-scan failed for {}: {err}",
                        scan_dir.display()
                    );
                }
                Err(err) => {
                    warn!(
                        "PC LAN reverse upload auto-scan task join error for {}: {err}",
                        scan_dir.display()
                    );
                }
            }
        }
        invalidate_library_cache_parts(
            &server_library_gen,
            &library_snapshot_cache,
            &playlists_snapshot_cache,
        );
    });
}

async fn handle_api_upload(
    reader: &mut BufReader<TcpStream>,
    head: &ParsedRequestHead,
    ctx: &ConnectionContext,
) -> AppResult<()> {
    let raw_rel_opt = head
        .x_hires_rel
        .as_deref()
        .map(str::to_string)
        .or_else(|| extract_raw_query_param(&head.query, "rel").map(str::to_string))
        .filter(|s| !s.is_empty());

    let Some(raw_rel) = raw_rel_opt else {
        drain_unread_body_bounded(reader, head, MAX_EARLY_ERROR_DRAIN_BYTES).await;
        return write_error_json(
            reader.get_mut(),
            "400 Bad Request",
            "missing_rel_path",
            false,
        )
        .await;
    };

    let rel_path = match sanitize_reverse_upload_rel_path(&raw_rel) {
        Ok(path) => path,
        Err(_) => {
            drain_unread_body_bounded(reader, head, MAX_EARLY_ERROR_DRAIN_BYTES).await;
            return write_error_json(
                reader.get_mut(),
                "400 Bad Request",
                "invalid_rel_path",
                false,
            )
            .await;
        }
    };

    if !is_allowed_reverse_upload_ext(&rel_path) {
        drain_unread_body_bounded(reader, head, MAX_EARLY_ERROR_DRAIN_BYTES).await;
        return write_error_json(
            reader.get_mut(),
            "400 Bad Request",
            "unsupported_file_type",
            false,
        )
        .await;
    }

    let db = ctx.db.clone();
    let target_root = tokio::task::spawn_blocking(move || resolve_reverse_upload_target_root(&db))
        .await
        .map_err(|e| AppError::Internal(format!("读取桌面曲库根目录失败: {e}")))?;

    if let Err(err) = fs::create_dir_all(&target_root).await {
        drain_unread_body_bounded(reader, head, MAX_EARLY_ERROR_DRAIN_BYTES).await;
        return write_json_response(
            reader.get_mut(),
            "500 Internal Server Error",
            &serde_json::json!({
                "ok": false,
                "error": "target_dir_unavailable",
                "message": err.to_string(),
            }),
            false,
        )
        .await;
    }

    let tr_pre = target_root.clone();
    let rp_pre = rel_path.clone();
    let pre_check = tokio::task::spawn_blocking(move || verify_no_symlink_escape(&tr_pre, &rp_pre))
        .await
        .map_err(|e| AppError::Internal(format!("校验上传路径安全失败: {e}")))?;
    if pre_check.is_err() {
        drain_unread_body_bounded(reader, head, MAX_EARLY_ERROR_DRAIN_BYTES).await;
        return write_error_json(
            reader.get_mut(),
            "400 Bad Request",
            "symlink_escape_blocked",
            false,
        )
        .await;
    }

    let dest_path = target_root.join(&rel_path);
    if let Ok(existing_meta) = fs::symlink_metadata(&dest_path).await {
        if existing_meta.is_dir() || is_symlink_or_reparse_point(&existing_meta) {
            drain_unread_body_bounded(reader, head, MAX_EARLY_ERROR_DRAIN_BYTES).await;
            return write_error_json(
                reader.get_mut(),
                "400 Bad Request",
                "invalid_rel_path",
                false,
            )
            .await;
        }
    }

    let Some(parent_dir) = dest_path.parent().map(Path::to_path_buf) else {
        drain_unread_body_bounded(reader, head, MAX_EARLY_ERROR_DRAIN_BYTES).await;
        return write_error_json(
            reader.get_mut(),
            "400 Bad Request",
            "invalid_rel_path",
            false,
        )
        .await;
    };
    let Some(file_name) = dest_path
        .file_name()
        .and_then(|n| n.to_str())
        .map(str::to_string)
    else {
        drain_unread_body_bounded(reader, head, MAX_EARLY_ERROR_DRAIN_BYTES).await;
        return write_error_json(
            reader.get_mut(),
            "400 Bad Request",
            "invalid_rel_path",
            false,
        )
        .await;
    };

    if !head.is_chunked && head.content_length.unwrap_or(0) > MAX_REVERSE_UPLOAD_FILE_BYTES {
        drain_unread_body_bounded(reader, head, MAX_EARLY_ERROR_DRAIN_BYTES).await;
        return write_error_json(
            reader.get_mut(),
            "413 Payload Too Large",
            "payload_too_large",
            false,
        )
        .await;
    }

    let Ok(_upload_permit) = ctx.upload_sem.acquire().await else {
        drain_unread_body_bounded(reader, head, MAX_EARLY_ERROR_DRAIN_BYTES).await;
        return write_error_json(
            reader.get_mut(),
            "503 Service Unavailable",
            "upload_unavailable",
            false,
        )
        .await;
    };

    // Pre-flight disk free space check before creating parent subdirectories or `.syncpart`.
    let required_bytes = head
        .content_length
        .unwrap_or(0)
        .saturating_add(MIN_REVERSE_UPLOAD_FREE_RESERVE_BYTES);
    let tr_space = target_root.clone();
    let ov_space = Arc::clone(&ctx.test_free_space_override);
    let free_opt =
        tokio::task::spawn_blocking(move || query_known_free_bytes(&tr_space, &ov_space))
            .await
            .unwrap_or(None);
    if let Some(free_bytes) = free_opt {
        if free_bytes < required_bytes {
            drain_unread_body_bounded(reader, head, MAX_EARLY_ERROR_DRAIN_BYTES).await;
            return write_error_json(
                reader.get_mut(),
                "507 Insufficient Storage",
                "insufficient_storage",
                false,
            )
            .await;
        }
    }

    if let Err(err) = fs::create_dir_all(&parent_dir).await {
        drain_unread_body_bounded(reader, head, MAX_EARLY_ERROR_DRAIN_BYTES).await;
        return write_json_response(
            reader.get_mut(),
            "500 Internal Server Error",
            &serde_json::json!({
                "ok": false,
                "error": "create_dir_failed",
                "message": err.to_string(),
            }),
            false,
        )
        .await;
    }

    // Re-verify canonical containment AFTER `create_dir_all(parent)` to prevent TOCTOU symlink escape.
    let tr_post = target_root.clone();
    let rp_post = rel_path.clone();
    let post_check =
        tokio::task::spawn_blocking(move || verify_no_symlink_escape(&tr_post, &rp_post))
            .await
            .map_err(|e| AppError::Internal(format!("二次校验上传路径安全失败: {e}")))?;
    if post_check.is_err() {
        drain_unread_body_bounded(reader, head, MAX_EARLY_ERROR_DRAIN_BYTES).await;
        return write_error_json(
            reader.get_mut(),
            "400 Bad Request",
            "symlink_escape_blocked",
            false,
        )
        .await;
    }

    if head.expect_continue {
        write_all_with_timeout(reader.get_mut(), b"HTTP/1.1 100 Continue\r\n\r\n").await?;
        tokio::time::timeout(IDLE_CONNECTION_TIMEOUT, reader.get_mut().flush())
            .await
            .map_err(|_| AppError::Network("局域网 HTTP 刷新超时".to_string()))?
            .map_err(AppError::from)?;
    }

    let tmp_path = parent_dir.join(format!(
        ".{file_name}.{}.syncpart",
        Uuid::new_v4().simple()
    ));
    // Declare guard BEFORE `tmp_file` so `tmp_file` always drops (closes handle) before cleanup.
    let mut tmp_guard = SyncPartCleanupGuard::new(tmp_path.clone());
    let mut tmp_file = File::create(&tmp_path).await?;

    let stream_res = stream_upload_body_to_file(
        reader,
        head,
        &mut tmp_file,
        &target_root,
        &ctx.test_free_space_override,
    )
    .await;

    let written = match stream_res {
        Ok(StreamUploadOutcome::Completed(bytes_written)) => bytes_written,
        Ok(StreamUploadOutcome::InsufficientStorage { unread_hint }) => {
            drop(tmp_file);
            let _ = fs::remove_file(&tmp_path).await;
            tmp_guard.disarm();
            drain_raw_bytes_bounded(reader, unread_hint).await;
            return write_error_json(
                reader.get_mut(),
                "507 Insufficient Storage",
                "insufficient_storage",
                false,
            )
            .await;
        }
        Ok(StreamUploadOutcome::PayloadTooLarge { unread_hint }) => {
            drop(tmp_file);
            let _ = fs::remove_file(&tmp_path).await;
            tmp_guard.disarm();
            drain_raw_bytes_bounded(reader, unread_hint).await;
            return write_error_json(
                reader.get_mut(),
                "413 Payload Too Large",
                "payload_too_large",
                false,
            )
            .await;
        }
        Ok(StreamUploadOutcome::BadRequest(code)) => {
            drop(tmp_file);
            let _ = fs::remove_file(&tmp_path).await;
            tmp_guard.disarm();
            return write_error_json(reader.get_mut(), "400 Bad Request", code, false).await;
        }
        Err(err) => {
            drop(tmp_file);
            let _ = fs::remove_file(&tmp_path).await;
            tmp_guard.disarm();
            return Err(err);
        }
    };

    tmp_file.flush().await?;
    drop(tmp_file);

    if let Ok(existing_meta) = fs::symlink_metadata(&dest_path).await {
        if is_symlink_or_reparse_point(&existing_meta) || existing_meta.is_dir() {
            let _ = fs::remove_file(&tmp_path).await;
            tmp_guard.disarm();
            return write_error_json(
                reader.get_mut(),
                "400 Bad Request",
                "symlink_escape_blocked",
                false,
            )
            .await;
        }
        let _ = fs::remove_file(&dest_path).await;
    }

    fs::rename(&tmp_path, &dest_path).await?;
    tmp_guard.disarm();

    let scan_dir = resolve_reverse_album_scan_dir(&target_root, &rel_path);
    schedule_debounced_album_scan(ctx, scan_dir).await;

    let rel_display = rel_path_to_forward_string(&rel_path);
    write_json_response(
        reader.get_mut(),
        "200 OK",
        &serde_json::json!({
            "ok": true,
            "rel": rel_display,
            "bytesWritten": written,
        }),
        false,
    )
    .await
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
            ..Default::default()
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
            ..Default::default()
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
                ..Default::default()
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
                    ..Default::default()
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
                    ..Default::default()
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
        assert_eq!(json["protocolVersion"], 3);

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
        assert_eq!(st_json["protocolVersion"], 3);
        assert!(st_json.get("freeBytes").is_some());
        assert!(st_json.get("totalBytes").is_some());
        assert!(st_json["targetDir"].is_string());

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

    struct MockPcLanBridge {
        snapshot: StdMutex<LanNowPlayingSnapshot>,
        handoff_result: StdMutex<Option<AppResult<LanHandoffResult>>>,
        received_handoffs: StdMutex<Vec<(LanHandoffRequest, String)>>,
        received_transports: StdMutex<Vec<LanTransportCommand>>,
        scanned_album_dirs: StdMutex<Vec<PathBuf>>,
        pause_calls: std::sync::atomic::AtomicUsize,
        library_changed_calls: std::sync::atomic::AtomicUsize,
    }

    impl MockPcLanBridge {
        fn new(snapshot: LanNowPlayingSnapshot) -> Self {
            Self {
                snapshot: StdMutex::new(snapshot),
                handoff_result: StdMutex::new(None),
                received_handoffs: StdMutex::new(Vec::new()),
                received_transports: StdMutex::new(Vec::new()),
                scanned_album_dirs: StdMutex::new(Vec::new()),
                pause_calls: std::sync::atomic::AtomicUsize::new(0),
                library_changed_calls: std::sync::atomic::AtomicUsize::new(0),
            }
        }

        fn set_handoff_response(&self, res: AppResult<LanHandoffResult>) {
            *self
                .handoff_result
                .lock()
                .unwrap_or_else(|p| p.into_inner()) = Some(res);
        }

        fn pause_call_count(&self) -> usize {
            self.pause_calls.load(std::sync::atomic::Ordering::SeqCst)
        }

        fn library_changed_count(&self) -> usize {
            self.library_changed_calls
                .load(std::sync::atomic::Ordering::SeqCst)
        }

        fn scanned_album_dirs(&self) -> Vec<PathBuf> {
            self.scanned_album_dirs
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .clone()
        }
    }

    impl PcLanBridge for MockPcLanBridge {
        fn now_playing_snapshot(&self) -> LanNowPlayingSnapshot {
            self.snapshot
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .clone()
        }

        fn apply_incoming_handoff(
            &self,
            req: LanHandoffRequest,
            peer_ip: &str,
        ) -> AppResult<LanHandoffResult> {
            self.received_handoffs
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .push((req.clone(), peer_ip.to_string()));
            if let Some(override_res) = self
                .handoff_result
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .take()
            {
                return override_res;
            }
            let title = req
                .current_track
                .as_ref()
                .map(|t| t.title.clone())
                .unwrap_or_default();
            let queue_count = if req.queue.is_empty() && req.current_track.is_some() {
                1
            } else {
                req.queue.len()
            };
            Ok(LanHandoffResult {
                ok: true,
                direction: "incoming".to_string(),
                track_title: title,
                position_secs: req.position_secs,
                matched_local: true,
                queue_count,
                device_name: "MockDesktop".to_string(),
            })
        }

        fn pause_playback(&self) -> AppResult<()> {
            self.pause_calls
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let mut snap = self.snapshot.lock().unwrap_or_else(|p| p.into_inner());
            snap.is_playing = false;
            Ok(())
        }

        fn execute_transport(
            &self,
            cmd: LanTransportCommand,
        ) -> AppResult<LanNowPlayingSnapshot> {
            self.received_transports
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .push(cmd.clone());
            let mut snap = self.snapshot.lock().unwrap_or_else(|p| p.into_inner());
            match cmd.action.as_str() {
                "play" => {
                    snap.is_playing = true;
                }
                "pause" => {
                    snap.is_playing = false;
                }
                "toggle" => {
                    snap.is_playing = !snap.is_playing;
                }
                "prev" => {
                    if snap.queue_index > 0 {
                        snap.queue_index -= 1;
                    }
                    if let Some(tr) = snap.queue.get(snap.queue_index).cloned() {
                        snap.current_track = Some(tr);
                    }
                }
                "next" => {
                    if snap.queue_index + 1 < snap.queue.len() {
                        snap.queue_index += 1;
                    }
                    if let Some(tr) = snap.queue.get(snap.queue_index).cloned() {
                        snap.current_track = Some(tr);
                    }
                }
                "seek" => {
                    if let Some(pos) = cmd.position_secs {
                        snap.position_secs = pos;
                    }
                }
                "playQueueIndex" => {
                    let idx = cmd
                        .index
                        .ok_or_else(|| AppError::InvalidInput("缺少队列索引".to_string()))?;
                    if idx >= snap.queue.len() {
                        return Err(AppError::InvalidInput("队列索引越界".to_string()));
                    }
                    snap.queue_index = idx;
                    snap.current_track = snap.queue.get(idx).cloned();
                    snap.is_playing = true;
                }
                "setLoopMode" => {
                    if let Some(mode) = cmd.loop_mode {
                        snap.loop_mode = mode;
                    }
                }
                "playAlbum" => {
                    let album_id = cmd
                        .album_id
                        .ok_or_else(|| AppError::InvalidInput("缺少专辑 ID".to_string()))?;
                    let start_idx = cmd.start_index.unwrap_or(0);
                    snap.queue_index = start_idx;
                    if let Some(tr) = snap.queue.get(start_idx).cloned() {
                        snap.current_track = Some(tr);
                    }
                    snap.is_playing = true;
                    snap.signal_summary = format!("Album:{album_id}");
                }
                other => {
                    return Err(AppError::InvalidInput(format!("不支持的控制指令: {other}")));
                }
            }
            Ok(snap.clone())
        }

        fn notify_library_changed(&self) {
            self.library_changed_calls
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }

        fn scan_imported_album_dir(&self, album_dir: &Path) -> AppResult<()> {
            self.scanned_album_dirs
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .push(album_dir.to_path_buf());
            self.notify_library_changed();
            Ok(())
        }
    }

    fn build_synthetic_sacd_iso_for_lan_test(path: &Path, num_sectors: u32) {
        const SECTOR: usize = 2048;
        let start_lsn: u32 = 600;
        let area1_lsn: u32 = 544;
        let total_sectors = (start_lsn + num_sectors) as usize;
        let mut image = vec![0u8; total_sectors * SECTOR];

        let write_sec = |img: &mut [u8], lsn: u32, data: &[u8; SECTOR]| {
            let off = (lsn as usize) * SECTOR;
            img[off..off + SECTOR].copy_from_slice(data);
        };

        let mut mtoc = [0u8; SECTOR];
        mtoc[0..8].copy_from_slice(b"SACDMTOC");
        mtoc[8] = 1;
        mtoc[9] = 20;
        mtoc[64..68].copy_from_slice(&area1_lsn.to_be_bytes());
        mtoc[82..84].copy_from_slice(&8u16.to_be_bytes());
        mtoc[118..120].copy_from_slice(&2024u16.to_be_bytes());
        mtoc[126] = 1;
        write_sec(&mut image, 510, &mtoc);

        let mut mtext = [0u8; SECTOR];
        mtext[0..8].copy_from_slice(b"SACDText");
        mtext[16..18].copy_from_slice(&48u16.to_be_bytes());
        mtext[48..60].copy_from_slice(b"Kind of Blue");
        mtext[18..20].copy_from_slice(&64u16.to_be_bytes());
        mtext[64..75].copy_from_slice(b"Miles Davis");
        write_sec(&mut image, 511, &mtext);

        let mut twoch = [0u8; SECTOR];
        twoch[0..8].copy_from_slice(b"TWOCHTOC");
        twoch[10..12].copy_from_slice(&6u16.to_be_bytes());
        twoch[16..20].copy_from_slice(&2_822_400u32.to_be_bytes());
        twoch[20] = 3; // Uncompressed DSD 3-in-16
        twoch[21] = 0;
        twoch[32] = 2;
        twoch[69] = 1;
        twoch[128..130].copy_from_slice(&3u16.to_be_bytes());
        write_sec(&mut image, area1_lsn, &twoch);

        let mut trl1 = [0u8; SECTOR];
        trl1[0..8].copy_from_slice(b"SACDTRL1");
        trl1[8..12].copy_from_slice(&start_lsn.to_be_bytes());
        let len_off = 8 + 255 * 4;
        trl1[len_off..len_off + 4].copy_from_slice(&num_sectors.to_be_bytes());
        write_sec(&mut image, area1_lsn + 1, &trl1);

        let mut trl2 = [0u8; SECTOR];
        trl2[0..8].copy_from_slice(b"SACDTRL2");
        trl2[len_off] = 0;
        trl2[len_off + 1] = 3;
        trl2[len_off + 2] = 0;
        write_sec(&mut image, area1_lsn + 2, &trl2);

        let mut ttxt = [0u8; SECTOR];
        ttxt[0..8].copy_from_slice(b"SACDTTxt");
        ttxt[8..10].copy_from_slice(&12u16.to_be_bytes());
        ttxt[12..16].copy_from_slice(&[0x00, 0x00, 0x00, 0x01]);
        ttxt[16..18].copy_from_slice(&[0x01, 0x00]);
        ttxt[18..25].copy_from_slice(b"So What");
        write_sec(&mut image, area1_lsn + 3, &ttxt);

        for s in 0..num_sectors {
            let mut sec = [0u8; SECTOR];
            for i in 0..(SECTOR / 2) {
                sec[i * 2] = (((s as usize) * 37 + i) & 0xFF) as u8;
                sec[i * 2 + 1] = (((s as usize) * 73 + i + 0x80) & 0xFF) as u8;
            }
            write_sec(&mut image, start_lsn + s, &sec);
        }

        std::fs::write(path, &image).expect("write synthetic SACD ISO");
    }

    fn test_flac_crc8(data: &[u8]) -> u8 {
        let mut crc = 0u8;
        for &b in data {
            crc ^= b;
            for _ in 0..8 {
                if (crc & 0x80) != 0 {
                    crc = (crc << 1) ^ 0x07;
                } else {
                    crc <<= 1;
                }
            }
        }
        crc
    }

    fn test_flac_crc16(data: &[u8]) -> u16 {
        let mut crc = 0u16;
        for &b in data {
            crc ^= (b as u16) << 8;
            for _ in 0..8 {
                if (crc & 0x8000) != 0 {
                    crc = (crc << 1) ^ 0x8005;
                } else {
                    crc <<= 1;
                }
            }
        }
        crc
    }

    fn build_synthetic_44100_stereo_16bit_flac(frames_of_512: u8) -> (Vec<u8>, Vec<u8>) {
        let block_size = 512usize;
        let total_samples = (frames_of_512 as u64) * (block_size as u64);

        let mut flac = Vec::new();
        flac.extend_from_slice(b"fLaC");
        flac.push(0x80); // last metadata block + type 0 (STREAMINFO)
        flac.extend_from_slice(&[0x00, 0x00, 34]);
        flac.extend_from_slice(&(block_size as u16).to_be_bytes());
        flac.extend_from_slice(&(block_size as u16).to_be_bytes());
        flac.extend_from_slice(&[0u8; 6]);
        let packed: u64 = ((44_100u64 & 0xF_FFFF) << 44)
            | ((1u64 & 0x7) << 41) // 2 channels -> channels - 1 = 1
            | ((15u64 & 0x1F) << 36) // 16-bit -> bps - 1 = 15
            | (total_samples & 0xF_FFFF_FFFF);
        flac.extend_from_slice(&packed.to_be_bytes());
        flac.extend_from_slice(&[0u8; 16]); // MD5

        let mut expected_pcm = Vec::with_capacity((total_samples as usize) * 4);

        for frame_no in 0..frames_of_512 {
            let mut frame = Vec::with_capacity(2060);
            frame.extend_from_slice(&[0xFF, 0xF8]); // sync + fixed blocksize
            frame.push((9 << 4) | 9); // bs_code=9 (512), sr_code=9 (44100 Hz)
            frame.push((1 << 4) | (4 << 1)); // ch_assign=1 (2ch indep), ss_code=4 (16-bit)
            frame.push(frame_no); // UTF-8 coded frame number (< 128)
            let crc8 = test_flac_crc8(&frame);
            frame.push(crc8);

            let mut left_samples = Vec::with_capacity(block_size);
            let mut right_samples = Vec::with_capacity(block_size);
            for i in 0..block_size {
                let g = (frame_no as usize) * block_size + i;
                let l: i16 = if frame_no == 0 {
                    1234
                } else {
                    (((g as i32) * 19) % 24_000 - 12_000) as i16
                };
                let r: i16 = if frame_no + 1 == frames_of_512 {
                    -4321
                } else {
                    (((g as i32) * 31) % 24_000 - 12_000) as i16
                };
                left_samples.push(l);
                right_samples.push(r);
                expected_pcm.extend_from_slice(&l.to_le_bytes());
                expected_pcm.extend_from_slice(&r.to_le_bytes());
            }

            // Subframe 0 (Left): Constant on frame 0, Verbatim otherwise
            if frame_no == 0 {
                frame.push(0x00); // pad=0, type=0 (CONSTANT), wasted=0
                frame.extend_from_slice(&left_samples[0].to_be_bytes());
            } else {
                frame.push(0x02); // pad=0, type=1 (VERBATIM), wasted=0
                for &s in &left_samples {
                    frame.extend_from_slice(&s.to_be_bytes());
                }
            }

            // Subframe 1 (Right): Constant on last frame, Verbatim otherwise
            if frame_no + 1 == frames_of_512 {
                frame.push(0x00);
                frame.extend_from_slice(&right_samples[0].to_be_bytes());
            } else {
                frame.push(0x02);
                for &s in &right_samples {
                    frame.extend_from_slice(&s.to_be_bytes());
                }
            }

            let crc16 = test_flac_crc16(&frame);
            frame.extend_from_slice(&crc16.to_be_bytes());
            flac.extend_from_slice(&frame);
        }

        (flac, expected_pcm)
    }

    #[tokio::test]
    async fn api_favorites_sync_merges_bidirectionally_and_notifies_bridge() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let db = Database::new_in_memory().expect("in-memory db");
        let _seeded = seed_test_library(&db, tmp.path());

        let bridge = Arc::new(MockPcLanBridge::new(LanNowPlayingSnapshot::default()));
        let server = PcLanServer::new(db.clone());
        server.set_bridge(Arc::clone(&bridge) as Arc<dyn PcLanBridge>);
        let status = server.start_on_ports(0, 0).await.expect("start server");
        let base = format!("http://127.0.0.1:{}", status.http_port);
        let client = test_http_client();

        // Missing PIN -> 401
        let unauth = client
            .post(format!("{base}/api/favorites/sync"))
            .json(&serde_json::json!({ "tracks": [], "albums": [] }))
            .send()
            .await
            .expect("unauth fav sync");
        assert_eq!(unauth.status().as_u16(), 401);

        // Merge: `01_track.flac` (already fav on desktop) + `Second Slice` (newly fav by meta) + `Cue Disc Master` (newly fav album)
        let payload = serde_json::json!({
            "tracks": [
                {
                    "relativePath": "01_track.flac",
                    "title": "Opening Movement",
                    "artist": "Quartet North",
                    "album": "Midnight Session"
                },
                {
                    "relativePath": "unknown_remote_name.wav",
                    "title": "Second Slice",
                    "artist": "Studio Ensemble",
                    "album": "Cue Disc Master"
                }
            ],
            "albums": [
                {
                    "relativePath": "Album_Two",
                    "title": "Cue Disc Master",
                    "artist": "Studio Ensemble"
                }
            ]
        });

        let resp = client
            .post(format!("{base}/api/favorites/sync"))
            .header(PC_LAN_PIN_HEADER, &status.pin)
            .json(&payload)
            .send()
            .await
            .expect("favorites sync req");
        assert_eq!(resp.status().as_u16(), 200);
        let body: Value = resp.json().await.expect("favorites sync json");
        assert_eq!(body["ok"], true);
        assert_eq!(body["addedTracks"], 1);
        assert_eq!(body["addedAlbums"], 1);
        assert_eq!(bridge.library_changed_count(), 1);

        let merged_tracks = body["tracks"].as_array().expect("merged tracks array");
        assert_eq!(merged_tracks.len(), 2);
        assert!(merged_tracks
            .iter()
            .any(|t| t["title"] == "Opening Movement" && t["album"] == "Midnight Session"));
        assert!(merged_tracks
            .iter()
            .any(|t| t["title"] == "Second Slice" && t["album"] == "Cue Disc Master"));

        let merged_albums = body["albums"].as_array().expect("merged albums array");
        assert_eq!(merged_albums.len(), 2);
        assert!(merged_albums.iter().any(|a| a["title"] == "Midnight Session"));
        assert!(merged_albums.iter().any(|a| a["title"] == "Cue Disc Master"));

        // Verify persisted in Desktop SQLite
        assert!(db
            .get_local_track("trk-cue-wav")
            .expect("read trk-cue-wav")
            .expect("trk-cue-wav exists")
            .is_favorite);
        assert!(db
            .get_local_album("alb-2")
            .expect("read alb-2")
            .expect("alb-2 exists")
            .is_favorite);

        // Idempotent second sync adds 0 new favorites and does not re-notify bridge
        let resp2 = client
            .post(format!("{base}/api/favorites/sync"))
            .header(PC_LAN_PIN_HEADER, &status.pin)
            .json(&payload)
            .send()
            .await
            .expect("second favorites sync");
        assert_eq!(resp2.status().as_u16(), 200);
        let body2: Value = resp2.json().await.expect("second sync json");
        assert_eq!(body2["addedTracks"], 0);
        assert_eq!(body2["addedAlbums"], 0);
        assert_eq!(bridge.library_changed_count(), 1);

        // Verify `/api/library` exposes full Android-compatible album metadata
        let lib_json: Value = client
            .get(format!("{base}/api/library"))
            .header(PC_LAN_PIN_HEADER, &status.pin)
            .send()
            .await
            .expect("get library")
            .json()
            .await
            .expect("library json");
        assert_eq!(lib_json["deviceName"], status.device_name);
        assert_eq!(lib_json["deviceId"], status.device_id);
        assert_eq!(lib_json["trackCount"], 3);
        let lib_albums = lib_json["albums"].as_array().expect("lib albums");
        assert_eq!(lib_albums[0]["formatSpec"], "FLAC 24bit/96kHz");
        assert_eq!(lib_albums[0]["folderName"], "Album_One");
        assert_eq!(lib_albums[0]["isFavorite"], true);
        assert!(lib_albums[0]["totalBytes"].as_u64().unwrap_or(0) > 0);
        assert!(!lib_albums[0]["relativePath"].as_str().unwrap_or("").is_empty());

        server.stop().await;
    }

    #[tokio::test]
    async fn api_playlists_list_and_sync_json_and_m3u8() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let db = Database::new_in_memory().expect("in-memory db");
        let _seeded = seed_test_library(&db, tmp.path());

        let existing_pl = db.create_playlist("Desktop Picks").expect("create playlist");
        db.add_to_playlist(&existing_pl.id, "trk-phys")
            .expect("add track to playlist");

        let bridge = Arc::new(MockPcLanBridge::new(LanNowPlayingSnapshot::default()));
        let server = PcLanServer::new(db.clone());
        server.set_bridge(Arc::clone(&bridge) as Arc<dyn PcLanBridge>);
        let status = server.start_on_ports(0, 0).await.expect("start server");
        let base = format!("http://127.0.0.1:{}", status.http_port);
        let client = test_http_client();

        // 1. GET /api/playlists returns existing SQLite playlist + M3U8 + track details
        let list_resp = client
            .get(format!("{base}/api/playlists"))
            .header(PC_LAN_PIN_HEADER, &status.pin)
            .send()
            .await
            .expect("get playlists");
        assert_eq!(list_resp.status().as_u16(), 200);
        let list_json: Value = list_resp.json().await.expect("playlists json");
        assert_eq!(list_json["ok"], true);
        let playlists = list_json["playlists"].as_array().expect("playlists array");
        assert_eq!(playlists.len(), 1);
        assert_eq!(playlists[0]["name"], "Desktop Picks");
        assert_eq!(playlists[0]["trackCount"], 1);
        assert!(playlists[0]["m3u8"]
            .as_str()
            .unwrap_or("")
            .starts_with("#EXTM3U"));
        let pl_tracks = playlists[0]["tracks"].as_array().expect("pl tracks");
        assert_eq!(pl_tracks[0]["id"], "trk-phys");
        assert_eq!(pl_tracks[0]["album"], "Midnight Session");
        assert_eq!(pl_tracks[0]["trackNo"], 1);
        assert_eq!(pl_tracks[0]["discNo"], 1);

        // 2. POST /api/playlists/sync with single JSON object
        let single_resp = client
            .post(format!("{base}/api/playlists/sync"))
            .header(PC_LAN_PIN_HEADER, &status.pin)
            .json(&serde_json::json!({
                "name": "Night Jazz",
                "replace": true,
                "tracks": [
                    { "relativePath": "Album_One/01_track.flac", "title": "Opening Movement", "artist": "Quartet North" },
                    { "title": "Second Slice", "artist": "Studio Ensemble", "album": "Cue Disc Master" }
                ]
            }))
            .send()
            .await
            .expect("sync single playlist");
        assert_eq!(single_resp.status().as_u16(), 200);
        let single_json: Value = single_resp.json().await.expect("single sync json");
        assert_eq!(single_json["ok"], true);
        let synced = single_json["syncedPlaylists"]
            .as_array()
            .expect("syncedPlaylists");
        assert_eq!(synced.len(), 1);
        assert_eq!(synced[0]["name"], "Night Jazz");
        assert_eq!(synced[0]["trackCount"], 2);
        assert_eq!(synced[0]["matchedTracks"], 2);
        assert_eq!(bridge.library_changed_count(), 1);

        // 3. POST /api/playlists/sync with batch JSON replacing `Night Jazz` with 1 track
        let batch_resp = client
            .post(format!("{base}/api/playlists/sync"))
            .header(PC_LAN_PIN_HEADER, &status.pin)
            .json(&serde_json::json!({
                "playlists": [
                    {
                        "name": "Night Jazz",
                        "replace": true,
                        "tracks": [
                            { "title": "Second Slice", "artist": "Studio Ensemble" }
                        ]
                    },
                    {
                        "name": "Batch Added",
                        "replace": false,
                        "tracks": ["01_track.flac"]
                    }
                ]
            }))
            .send()
            .await
            .expect("sync batch playlists");
        assert_eq!(batch_resp.status().as_u16(), 200);
        let batch_json: Value = batch_resp.json().await.expect("batch sync json");
        let batch_synced = batch_json["syncedPlaylists"]
            .as_array()
            .expect("batch syncedPlaylists");
        assert_eq!(batch_synced.len(), 2);
        assert_eq!(batch_synced[0]["name"], "Night Jazz");
        assert_eq!(batch_synced[0]["trackCount"], 1);
        assert_eq!(batch_synced[1]["name"], "Batch Added");
        assert_eq!(batch_synced[1]["trackCount"], 1);
        assert_eq!(bridge.library_changed_count(), 2);

        // 4. POST /api/playlists/sync with raw M3U8 text body and `?name=...`
        let raw_m3u8 = "#EXTM3U\n#EXTINF:245,Quartet North - Opening Movement\nAlbum_One/01_track.flac\n";
        let m3u_resp = client
            .post(format!("{base}/api/playlists/sync?name=Raw%20M3U8%20List"))
            .header(PC_LAN_PIN_HEADER, &status.pin)
            .header("Content-Type", "audio/x-mpegurl")
            .body(raw_m3u8)
            .send()
            .await
            .expect("sync raw m3u8");
        assert_eq!(m3u_resp.status().as_u16(), 200);
        let m3u_json: Value = m3u_resp.json().await.expect("m3u8 sync json");
        assert_eq!(m3u_json["ok"], true);
        let m3u_synced = m3u_json["syncedPlaylists"]
            .as_array()
            .expect("m3u8 syncedPlaylists");
        assert_eq!(m3u_synced.len(), 1);
        assert_eq!(m3u_synced[0]["name"], "Raw M3U8 List");
        assert_eq!(m3u_synced[0]["trackCount"], 1);
        assert_eq!(bridge.library_changed_count(), 3);

        // Verify all 4 playlists are now persisted in Desktop SQLite
        let final_playlists = db.list_playlists().expect("list final playlists");
        assert_eq!(final_playlists.len(), 4);

        server.stop().await;
    }

    #[tokio::test]
    async fn api_stream_sacd_iso_virtual_dsf_200_206_and_head() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let db = Database::new_in_memory().expect("in-memory db");
        let now = Utc::now().timestamp();

        let sacd_dir = tmp.path().join("Kind_Of_Blue_SACD");
        std::fs::create_dir_all(&sacd_dir).expect("create sacd dir");
        let iso_path = sacd_dir.join("kind_of_blue.iso");
        build_synthetic_sacd_iso_for_lan_test(&iso_path, 5);

        let mut reader = SacdVirtualDsfReader::open(&iso_path, 1).expect("open reference DSF");
        let mut expected_dsf = Vec::new();
        reader
            .read_to_end(&mut expected_dsf)
            .expect("read reference DSF bytes");
        assert_eq!(&expected_dsf[0..4], b"DSD ");
        assert_eq!(expected_dsf.len(), 92 + 16_384);

        db.upsert_local_album(&LocalAlbum {
            id: "alb-sacd".to_string(),
            title: "Kind of Blue".to_string(),
            artist: "Miles Davis".to_string(),
            format_badge: "SACD ISO DSD64".to_string(),
            sample_rate: 2_822_400,
            bit_depth: 1,
            cover_path: None,
            cover_updated_at: 0,
            folder_path: sacd_dir.to_string_lossy().into_owned(),
            track_count: 1,
            total_duration_secs: 3.0,
            is_favorite: false,
            added_at: now,
            ..Default::default()
        })
        .expect("upsert sacd album");

        db.replace_album_tracks(
            "alb-sacd",
            &[LocalTrack {
                id: "trk-sacd-1".to_string(),
                album_id: "alb-sacd".to_string(),
                disc_no: 1,
                track_no: 1,
                title: "So What / Live".to_string(),
                artist: "Miles Davis".to_string(),
                file_path: iso_path.to_string_lossy().into_owned(),
                cue_path: Some("sacd-iso://track/1".to_string()),
                start_secs: 0.0,
                end_secs: None,
                duration_secs: 3.0,
                format: "DSD64".to_string(),
                sample_rate: 2_822_400,
                bit_depth: 1,
                channels: 2,
                bitrate_kbps: 5644,
                is_favorite: false,
                cover_path: None,
                ..Default::default()
            }],
        )
        .expect("insert sacd track");

        let server = PcLanServer::new(db);
        let status = server.start_on_ports(0, 0).await.expect("start server");
        let base = format!("http://127.0.0.1:{}", status.http_port);
        let client = test_http_client();
        let total_len = expected_dsf.len();

        // 1. `/api/album` reports format="DSF", sanitized `.dsf` fileName, and exact virtual DSF sizeBytes
        let alb_json: Value = client
            .get(format!("{base}/api/album?id=alb-sacd"))
            .header(PC_LAN_PIN_HEADER, &status.pin)
            .send()
            .await
            .expect("get sacd album")
            .json()
            .await
            .expect("sacd album json");
        assert_eq!(alb_json["album"]["totalBytes"], total_len as u64);
        let tr0 = &alb_json["tracks"][0];
        assert_eq!(tr0["format"], "DSF");
        assert_eq!(tr0["fileName"], "01 So What _ Live.dsf");
        assert_eq!(tr0["sizeBytes"], total_len as u64);

        // 2. HEAD /api/stream
        let head_resp = client
            .head(format!("{base}/api/stream?trackId=trk-sacd-1"))
            .header(PC_LAN_PIN_HEADER, &status.pin)
            .send()
            .await
            .expect("sacd head");
        assert_eq!(head_resp.status().as_u16(), 200);
        assert_eq!(
            head_resp
                .headers()
                .get("content-type")
                .and_then(|v| v.to_str().ok()),
            Some("audio/x-dsf")
        );
        assert_eq!(
            head_resp
                .headers()
                .get("accept-ranges")
                .and_then(|v| v.to_str().ok()),
            Some("bytes")
        );
        assert_eq!(
            head_resp
                .headers()
                .get("content-length")
                .and_then(|v| v.to_str().ok()),
            Some(total_len.to_string().as_str())
        );
        assert!(head_resp.bytes().await.expect("head body").is_empty());

        // 3. Full 200 OK stream matches virtual DSF byte-for-byte
        let full_resp = client
            .get(format!("{base}/api/stream?trackId=trk-sacd-1"))
            .header(PC_LAN_PIN_HEADER, &status.pin)
            .send()
            .await
            .expect("sacd 200");
        assert_eq!(full_resp.status().as_u16(), 200);
        assert_eq!(
            full_resp
                .headers()
                .get("content-type")
                .and_then(|v| v.to_str().ok()),
            Some("audio/x-dsf")
        );
        let full_body = full_resp.bytes().await.expect("sacd full body");
        assert_eq!(&full_body[0..4], b"DSD ");
        assert_eq!(full_body.as_ref(), expected_dsf.as_slice());

        // 4. 206 Partial Content straddling 92-byte DSF header + superblock boundary
        let range_resp = client
            .get(format!("{base}/api/stream?trackId=trk-sacd-1"))
            .header(PC_LAN_PIN_HEADER, &status.pin)
            .header("Range", "bytes=60-200")
            .send()
            .await
            .expect("sacd 206");
        assert_eq!(range_resp.status().as_u16(), 206);
        assert_eq!(
            range_resp
                .headers()
                .get("content-range")
                .and_then(|v| v.to_str().ok()),
            Some(format!("bytes 60-200/{total_len}").as_str())
        );
        assert_eq!(
            range_resp
                .headers()
                .get("content-length")
                .and_then(|v| v.to_str().ok()),
            Some("141")
        );
        let range_body = range_resp.bytes().await.expect("sacd 206 body");
        assert_eq!(range_body.as_ref(), &expected_dsf[60..=200]);

        // 5. Out-of-bounds range -> 416
        let oob_resp = client
            .get(format!("{base}/api/stream?trackId=trk-sacd-1"))
            .header(PC_LAN_PIN_HEADER, &status.pin)
            .header("Range", format!("bytes={total_len}-"))
            .send()
            .await
            .expect("sacd 416");
        assert_eq!(oob_resp.status().as_u16(), 416);

        server.stop().await;
    }

    #[tokio::test]
    async fn api_stream_flac_cue_virtual_wav_200_206_and_album_size() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let db = Database::new_in_memory().expect("in-memory db");
        let now = Utc::now().timestamp();

        let flac_dir = tmp.path().join("Flac_Cue_Master");
        std::fs::create_dir_all(&flac_dir).expect("create flac dir");
        let flac_path = flac_dir.join("master.flac");
        let cue_path = flac_dir.join("master.cue");

        // 3 frames x 512 samples = 1536 frames @ 44.1 kHz stereo 16-bit
        let (flac_bytes, all_pcm_le) = build_synthetic_44100_stereo_16bit_flac(3);
        std::fs::write(&flac_path, &flac_bytes).expect("write synthetic flac");
        std::fs::write(&cue_path, "FILE \"master.flac\" WAVE\n").expect("write cue");

        // Slice [00:00:01, 00:00:02) -> sector-aligned frames [588, 1176) = 588 frames = 2352 PCM bytes
        let expected_slice_pcm = &all_pcm_le[(588 * 4)..(1176 * 4)];
        assert_eq!(expected_slice_pcm.len(), 2352);
        let expected_total = 44 + expected_slice_pcm.len();

        db.upsert_local_album(&LocalAlbum {
            id: "alb-flac-cue".to_string(),
            title: "FLAC Cue Reference".to_string(),
            artist: "Test Trio".to_string(),
            format_badge: "FLAC 16bit/44.1kHz".to_string(),
            sample_rate: 44_100,
            bit_depth: 16,
            cover_path: None,
            cover_updated_at: 0,
            folder_path: flac_dir.to_string_lossy().into_owned(),
            track_count: 1,
            total_duration_secs: 1.0 / 75.0,
            is_favorite: false,
            added_at: now,
            ..Default::default()
        })
        .expect("upsert flac cue album");

        db.replace_album_tracks(
            "alb-flac-cue",
            &[LocalTrack {
                id: "trk-flac-slice".to_string(),
                album_id: "alb-flac-cue".to_string(),
                disc_no: 1,
                track_no: 2,
                title: "Mid Frame Slice".to_string(),
                artist: "Test Trio".to_string(),
                file_path: flac_path.to_string_lossy().into_owned(),
                cue_path: Some(cue_path.to_string_lossy().into_owned()),
                start_secs: 1.0 / 75.0,
                end_secs: Some(2.0 / 75.0),
                duration_secs: 1.0 / 75.0,
                format: "FLAC".to_string(),
                sample_rate: 44_100,
                bit_depth: 16,
                channels: 2,
                bitrate_kbps: 900,
                is_favorite: false,
                cover_path: None,
                ..Default::default()
            }],
        )
        .expect("insert flac cue track");

        let server = PcLanServer::new(db);
        let status = server.start_on_ports(0, 0).await.expect("start server");
        let base = format!("http://127.0.0.1:{}", status.http_port);
        let client = test_http_client();

        // 1. `/api/album` reports format="WAV", `.wav` fileName, and exact 44 + PCM sizeBytes
        let alb_json: Value = client
            .get(format!("{base}/api/album?id=alb-flac-cue"))
            .header(PC_LAN_PIN_HEADER, &status.pin)
            .send()
            .await
            .expect("get flac cue album")
            .json()
            .await
            .expect("flac cue album json");
        assert_eq!(alb_json["album"]["totalBytes"], expected_total as u64);
        let tr0 = &alb_json["tracks"][0];
        assert_eq!(tr0["format"], "WAV");
        assert_eq!(tr0["fileName"], "02 Mid Frame Slice.wav");
        assert_eq!(tr0["sizeBytes"], expected_total as u64);

        // 2. Full 200 OK returns valid 44-byte RIFF/WAVE header + bit-exact decoded FLAC PCM slice
        let full_resp = client
            .get(format!("{base}/api/stream?trackId=trk-flac-slice"))
            .header(PC_LAN_PIN_HEADER, &status.pin)
            .send()
            .await
            .expect("flac cue 200");
        assert_eq!(full_resp.status().as_u16(), 200);
        assert_eq!(
            full_resp
                .headers()
                .get("content-type")
                .and_then(|v| v.to_str().ok()),
            Some("audio/wav")
        );
        assert_eq!(
            full_resp
                .headers()
                .get("content-length")
                .and_then(|v| v.to_str().ok()),
            Some(expected_total.to_string().as_str())
        );
        let full_wav = full_resp.bytes().await.expect("flac cue wav bytes");
        assert_eq!(full_wav.len(), expected_total);
        assert_eq!(&full_wav[0..4], b"RIFF");
        assert_eq!(&full_wav[8..12], b"WAVE");
        assert_eq!(
            u16::from_le_bytes(full_wav[20..22].try_into().expect("audio format")),
            1
        );
        assert_eq!(
            u16::from_le_bytes(full_wav[22..24].try_into().expect("channels")),
            2
        );
        assert_eq!(
            u32::from_le_bytes(full_wav[24..28].try_into().expect("sample rate")),
            44_100
        );
        assert_eq!(
            u16::from_le_bytes(full_wav[34..36].try_into().expect("bits per sample")),
            16
        );
        assert_eq!(
            u32::from_le_bytes(full_wav[40..44].try_into().expect("data size")),
            expected_slice_pcm.len() as u32
        );
        assert_eq!(&full_wav[44..], expected_slice_pcm);

        // 3. 206 Partial Content straddling WAV header + PCM boundary
        let straddle_resp = client
            .get(format!("{base}/api/stream?trackId=trk-flac-slice"))
            .header(PC_LAN_PIN_HEADER, &status.pin)
            .header("Range", "bytes=24-123")
            .send()
            .await
            .expect("flac cue straddle 206");
        assert_eq!(straddle_resp.status().as_u16(), 206);
        assert_eq!(
            straddle_resp
                .headers()
                .get("content-range")
                .and_then(|v| v.to_str().ok()),
            Some(format!("bytes 24-123/{expected_total}").as_str())
        );
        assert_eq!(
            straddle_resp.bytes().await.expect("straddle body").as_ref(),
            &full_wav[24..=123]
        );

        // 4. 206 Partial Content at unaligned sub-frame PCM offset (`bytes=45-100`)
        let unaligned_resp = client
            .get(format!("{base}/api/stream?trackId=trk-flac-slice"))
            .header(PC_LAN_PIN_HEADER, &status.pin)
            .header("Range", "bytes=45-100")
            .send()
            .await
            .expect("flac cue unaligned 206");
        assert_eq!(unaligned_resp.status().as_u16(), 206);
        assert_eq!(
            unaligned_resp
                .bytes()
                .await
                .expect("unaligned body")
                .as_ref(),
            &full_wav[45..=100]
        );

        // 5. HEAD returns exact virtual WAV Content-Length with empty body
        let head_resp = client
            .head(format!("{base}/api/stream?trackId=trk-flac-slice"))
            .header(PC_LAN_PIN_HEADER, &status.pin)
            .send()
            .await
            .expect("flac cue head");
        assert_eq!(head_resp.status().as_u16(), 200);
        assert_eq!(
            head_resp
                .headers()
                .get("content-length")
                .and_then(|v| v.to_str().ok()),
            Some(expected_total.to_string().as_str())
        );
        assert!(head_resp.bytes().await.expect("head body").is_empty());

        server.stop().await;
    }

    #[tokio::test]
    async fn api_now_playing_and_handoff_roundtrip_via_bridge() {
        let db = Database::new_in_memory().expect("in-memory db");
        let server = PcLanServer::new(db);
        let status = server.start_on_ports(0, 0).await.expect("start server");
        let base = format!("http://127.0.0.1:{}", status.http_port);
        let client = test_http_client();

        // 1. Without a bridge attached -> 503 Service Unavailable
        let np_503 = client
            .get(format!("{base}/api/now-playing"))
            .header(PC_LAN_PIN_HEADER, &status.pin)
            .send()
            .await
            .expect("now-playing 503");
        assert_eq!(np_503.status().as_u16(), 503);

        let ho_503 = client
            .post(format!("{base}/api/handoff"))
            .header(PC_LAN_PIN_HEADER, &status.pin)
            .json(&LanHandoffRequest::default())
            .send()
            .await
            .expect("handoff 503");
        assert_eq!(ho_503.status().as_u16(), 503);

        // 2. Attach bridge live while server is already running
        let current_desc = crate::models::HandoffTrackDescriptor {
            id: "trk-1".to_string(),
            title: "So What".to_string(),
            artist: "Miles Davis".to_string(),
            album: "Kind of Blue".to_string(),
            track_no: 1,
            disc_no: 1,
            relative_path: "Miles Davis/Kind of Blue/01 So What.flac".to_string(),
            format: "FLAC".to_string(),
            sample_rate: 192_000,
            bit_depth: 24,
            channels: 2,
            bitrate_kbps: 4800,
            duration_secs: 562.0,
            stream_url: "/api/stream?trackId=trk-1".to_string(),
        };
        let initial_snap = LanNowPlayingSnapshot {
            ok: true,
            is_playing: true,
            position_secs: 42.5,
            loop_mode: "list".to_string(),
            device_name: "Studio PC".to_string(),
            current_track: Some(current_desc.clone()),
            queue: vec![current_desc.clone()],
            ..Default::default()
        };
        let bridge = Arc::new(MockPcLanBridge::new(initial_snap));
        server.set_bridge(Arc::clone(&bridge) as Arc<dyn PcLanBridge>);

        // 3. GET /api/now-playing returns live snapshot from bridge
        let np_resp = client
            .get(format!("{base}/api/now-playing"))
            .header(PC_LAN_PIN_HEADER, &status.pin)
            .send()
            .await
            .expect("get now-playing");
        assert_eq!(np_resp.status().as_u16(), 200);
        let np_snap: LanNowPlayingSnapshot = np_resp.json().await.expect("parse now-playing");
        assert!(np_snap.ok);
        assert!(np_snap.is_playing);
        assert!((np_snap.position_secs - 42.5).abs() < 1e-6);
        assert_eq!(np_snap.loop_mode, "list");
        assert_eq!(np_snap.device_name, "Studio PC");
        assert_eq!(
            np_snap.current_track.as_ref().map(|t| t.title.as_str()),
            Some("So What")
        );
        assert_eq!(np_snap.queue.len(), 1);

        // 4. POST /api/handoff invokes bridge with request + peer_ip and returns LanHandoffResult
        let handoff_track = crate::models::HandoffTrackDescriptor {
            id: "dap-trk-9".to_string(),
            title: "Blue in Green".to_string(),
            artist: "Miles Davis".to_string(),
            album: "Kind of Blue".to_string(),
            track_no: 3,
            disc_no: 1,
            relative_path: "Kind of Blue/03 Blue in Green.flac".to_string(),
            format: "FLAC".to_string(),
            sample_rate: 96_000,
            bit_depth: 24,
            channels: 2,
            bitrate_kbps: 3100,
            duration_secs: 337.0,
            stream_url: "/api/stream?trackId=dap-trk-9".to_string(),
        };
        let handoff_req = LanHandoffRequest {
            position_secs: 88.25,
            auto_play: true,
            loop_mode: "one".to_string(),
            source_base_url: Some("http://192.168.1.50:28920".to_string()),
            source_pin: Some("1234".to_string()),
            source_device_name: Some("Portable DAP".to_string()),
            current_track: Some(handoff_track.clone()),
            queue: vec![handoff_track],
        };
        let ho_resp = client
            .post(format!("{base}/api/handoff"))
            .header(PC_LAN_PIN_HEADER, &status.pin)
            .json(&handoff_req)
            .send()
            .await
            .expect("post handoff");
        assert_eq!(ho_resp.status().as_u16(), 200);
        let ho_result: LanHandoffResult = ho_resp.json().await.expect("parse handoff result");
        assert!(ho_result.ok);
        assert_eq!(ho_result.direction, "incoming");
        assert_eq!(ho_result.track_title, "Blue in Green");
        assert!((ho_result.position_secs - 88.25).abs() < 1e-6);
        assert!(ho_result.matched_local);
        assert_eq!(ho_result.queue_count, 1);

        {
            let recorded = bridge
                .received_handoffs
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            assert_eq!(recorded.len(), 1);
            assert_eq!(recorded[0].1, "127.0.0.1");
            assert_eq!(recorded[0].0.loop_mode, "one");
        }

        // 5. Invalid JSON -> 400; bridge InvalidInput -> 400; AudioEngineUnavailable -> 503
        let bad_json = client
            .post(format!("{base}/api/handoff"))
            .header(PC_LAN_PIN_HEADER, &status.pin)
            .body("{not valid json")
            .send()
            .await
            .expect("bad json handoff");
        assert_eq!(bad_json.status().as_u16(), 400);

        bridge.set_handoff_response(Err(AppError::InvalidInput("缺少可播放曲目".to_string())));
        let err_400 = client
            .post(format!("{base}/api/handoff"))
            .header(PC_LAN_PIN_HEADER, &status.pin)
            .json(&LanHandoffRequest::default())
            .send()
            .await
            .expect("handoff 400");
        assert_eq!(err_400.status().as_u16(), 400);

        bridge.set_handoff_response(Err(AppError::AudioEngineUnavailable(
            "mpv 引擎未就绪".to_string(),
        )));
        let err_503 = client
            .post(format!("{base}/api/handoff"))
            .header(PC_LAN_PIN_HEADER, &status.pin)
            .json(&LanHandoffRequest::default())
            .send()
            .await
            .expect("handoff 503 engine");
        assert_eq!(err_503.status().as_u16(), 503);

        server.stop().await;
    }

    #[tokio::test]
    async fn api_pause_and_playback_pause_routes_return_200_idempotently() {
        let db = Database::new_in_memory().expect("in-memory db");
        let server = PcLanServer::new(db);
        let status = server.start_on_ports(0, 0).await.expect("start server");
        let base = format!("http://127.0.0.1:{}", status.http_port);
        let client = test_http_client();

        // 1. Both routes reject missing PIN with 401
        let unauth1 = client
            .post(format!("{base}/api/pause"))
            .send()
            .await
            .expect("unauth /api/pause");
        assert_eq!(unauth1.status().as_u16(), 401);
        let unauth2 = client
            .post(format!("{base}/api/playback/pause"))
            .send()
            .await
            .expect("unauth /api/playback/pause");
        assert_eq!(unauth2.status().as_u16(), 401);

        // 2. Without bridge attached -> 503 Service Unavailable
        let no_bridge1 = client
            .post(format!("{base}/api/pause"))
            .header(PC_LAN_PIN_HEADER, &status.pin)
            .send()
            .await
            .expect("503 /api/pause");
        assert_eq!(no_bridge1.status().as_u16(), 503);

        let no_bridge2 = client
            .post(format!("{base}/api/playback/pause"))
            .header(PC_LAN_PIN_HEADER, &status.pin)
            .send()
            .await
            .expect("503 /api/playback/pause");
        assert_eq!(no_bridge2.status().as_u16(), 503);

        // 3. Attach playing bridge -> POST /api/pause transitions to paused
        let initial_snap = LanNowPlayingSnapshot {
            ok: true,
            is_playing: true,
            position_secs: 30.0,
            loop_mode: "list".to_string(),
            device_name: "Studio PC".to_string(),
            ..Default::default()
        };
        let bridge = Arc::new(MockPcLanBridge::new(initial_snap));
        server.set_bridge(Arc::clone(&bridge) as Arc<dyn PcLanBridge>);

        let p1 = client
            .post(format!("{base}/api/pause"))
            .header(PC_LAN_PIN_HEADER, &status.pin)
            .send()
            .await
            .expect("post /api/pause");
        assert_eq!(p1.status().as_u16(), 200);
        let j1: Value = p1.json().await.expect("pause json 1");
        assert_eq!(j1["ok"], true);
        assert_eq!(j1["isPlaying"], false);
        assert_eq!(bridge.pause_call_count(), 1);
        assert!(!bridge.now_playing_snapshot().is_playing);

        // 4. POST /api/playback/pause while already paused remains idempotent 200 OK
        let p2 = client
            .post(format!("{base}/api/playback/pause?pin={}", status.pin))
            .send()
            .await
            .expect("post /api/playback/pause");
        assert_eq!(p2.status().as_u16(), 200);
        let j2: Value = p2.json().await.expect("pause json 2");
        assert_eq!(j2["ok"], true);
        assert_eq!(j2["isPlaying"], false);
        assert_eq!(bridge.pause_call_count(), 2);

        // 5. Unsupported HTTP method returns 405
        let wrong_method = client
            .get(format!("{base}/api/pause"))
            .header(PC_LAN_PIN_HEADER, &status.pin)
            .send()
            .await
            .expect("get /api/pause");
        assert_eq!(wrong_method.status().as_u16(), 405);

        server.stop().await;
    }

    #[tokio::test]
    async fn api_cover_and_has_cover_support_three_tier_fallback_including_embedded_flac_picture() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let db = Database::new_in_memory().expect("in-memory db");
        let now = Utc::now().timestamp();

        // Tier 1 album: explicit cover_path pointing to valid JPEG
        let tier1_dir = tmp.path().join("Tier1_Explicit");
        std::fs::create_dir_all(&tier1_dir).expect("create tier1_dir");
        let tier1_cover = tier1_dir.join("explicit_cover.jpg");
        let mut tier1_jpg = vec![0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10, b'J', b'F', b'I', b'F'];
        tier1_jpg.resize(512, 0x33);
        std::fs::write(&tier1_cover, &tier1_jpg).expect("write tier1 cover");
        let tier1_track = tier1_dir.join("01_mahler.flac");
        let (bare_flac, _) = build_synthetic_44100_stereo_16bit_flac(1);
        std::fs::write(&tier1_track, &bare_flac).expect("write tier1 track");

        // Tier 2 album: cover_path == None, folder contains `folder.jpg`
        let tier2_dir = tmp.path().join("Tier2_Folder");
        std::fs::create_dir_all(&tier2_dir).expect("create tier2_dir");
        let tier2_cover = tier2_dir.join("folder.jpg");
        let mut tier2_jpg = vec![0xFF, 0xD8, 0xFF, 0xE1, 0x00, 0x10, b'E', b'x', b'i', b'f'];
        tier2_jpg.resize(640, 0x55);
        std::fs::write(&tier2_cover, &tier2_jpg).expect("write tier2 folder.jpg");
        let tier2_track = tier2_dir.join("01_folder.flac");
        std::fs::write(&tier2_track, &bare_flac).expect("write tier2 track");

        // Tier 2b album: cover_path == None, tiny <5 KiB root image ignored, >=5 KiB WebP in `artwork/`
        let tier2b_dir = tmp.path().join("Tier2b_SubdirWebp");
        let tier2b_art_dir = tier2b_dir.join("artwork");
        std::fs::create_dir_all(&tier2b_art_dir).expect("create tier2b artwork dir");
        let mut tiny_png = vec![0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A];
        tiny_png.resize(256, 0x11);
        std::fs::write(tier2b_dir.join("tiny_thumb.png"), &tiny_png).expect("write tiny png");
        let mut tier2b_webp = Vec::with_capacity(6144);
        tier2b_webp.extend_from_slice(b"RIFF");
        tier2b_webp.extend_from_slice(&(6136u32).to_le_bytes());
        tier2b_webp.extend_from_slice(b"WEBP");
        tier2b_webp.resize(6144, 0x42);
        std::fs::write(tier2b_art_dir.join("front_scan.webp"), &tier2b_webp)
            .expect("write tier2b webp");
        let tier2b_track = tier2b_dir.join("01_scan.flac");
        std::fs::write(&tier2b_track, &bare_flac).expect("write tier2b track");

        // Tier 3 album: cover_path == None, ZERO images in folder, real embedded PNG in FLAC PICTURE
        let tier3_dir = tmp.path().join("Tier3_EmbeddedFlac");
        std::fs::create_dir_all(&tier3_dir).expect("create tier3_dir");
        let tier3_track = tier3_dir.join("01_embedded_art.flac");
        std::fs::write(&tier3_track, &bare_flac).expect("write tier3 base flac");
        let mut tier3_png = vec![0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A];
        tier3_png.resize(1536, 0x7A);
        assert!(
            crate::dap::tags::write_audio_cover(&tier3_track, &tier3_png, "image/png")
                .expect("embed png in flac"),
            "write_audio_cover must embed PNG into synthetic FLAC"
        );

        // No-cover album: cover_path == None, no images, no embedded picture
        let none_dir = tmp.path().join("Tier0_NoCover");
        std::fs::create_dir_all(&none_dir).expect("create none_dir");
        let none_track = none_dir.join("01_bare.flac");
        std::fs::write(&none_track, &bare_flac).expect("write bare flac");

        db.upsert_local_album(&LocalAlbum {
            id: "alb-t1".to_string(),
            title: "Symphony No. 5".to_string(),
            artist: "Vienna Philharmonic".to_string(),
            format_badge: "FLAC 24bit/96kHz".to_string(),
            sample_rate: 96_000,
            bit_depth: 24,
            cover_path: Some(tier1_cover.to_string_lossy().into_owned()),
            cover_updated_at: now,
            folder_path: tier1_dir.to_string_lossy().into_owned(),
            track_count: 1,
            total_duration_secs: 600.0,
            is_favorite: false,
            added_at: now,
            composer: "Gustav Mahler".to_string(),
            label: "Deutsche Grammophon".to_string(),
            catalog_no: "479 1234".to_string(),
            release_year: 1995,
            ..Default::default()
        })
        .expect("upsert tier1 album");
        db.replace_album_tracks(
            "alb-t1",
            &[LocalTrack {
                id: "trk-t1".to_string(),
                album_id: "alb-t1".to_string(),
                disc_no: 1,
                track_no: 1,
                title: "Trauermarsch".to_string(),
                artist: "Vienna Philharmonic".to_string(),
                file_path: tier1_track.to_string_lossy().into_owned(),
                format: "FLAC".to_string(),
                sample_rate: 44_100,
                bit_depth: 16,
                channels: 2,
                composer: "Gustav Mahler".to_string(),
                ..Default::default()
            }],
        )
        .expect("insert tier1 track");

        db.upsert_local_album(&LocalAlbum {
            id: "alb-t2".to_string(),
            title: "Folder Art Album".to_string(),
            artist: "Chamber Players".to_string(),
            format_badge: "FLAC 16bit/44.1kHz".to_string(),
            sample_rate: 44_100,
            bit_depth: 16,
            cover_path: None,
            cover_updated_at: 0,
            folder_path: tier2_dir.to_string_lossy().into_owned(),
            track_count: 1,
            total_duration_secs: 180.0,
            is_favorite: false,
            added_at: now - 1,
            ..Default::default()
        })
        .expect("upsert tier2 album");
        db.replace_album_tracks(
            "alb-t2",
            &[LocalTrack {
                id: "trk-t2".to_string(),
                album_id: "alb-t2".to_string(),
                disc_no: 1,
                track_no: 1,
                title: "Folder Piece".to_string(),
                artist: "Chamber Players".to_string(),
                file_path: tier2_track.to_string_lossy().into_owned(),
                format: "FLAC".to_string(),
                sample_rate: 44_100,
                bit_depth: 16,
                channels: 2,
                ..Default::default()
            }],
        )
        .expect("insert tier2 track");

        db.upsert_local_album(&LocalAlbum {
            id: "alb-t2b".to_string(),
            title: "Artwork Subdir Album".to_string(),
            artist: "Archival Quartet".to_string(),
            format_badge: "FLAC 16bit/44.1kHz".to_string(),
            sample_rate: 44_100,
            bit_depth: 16,
            cover_path: None,
            cover_updated_at: 0,
            folder_path: tier2b_dir.to_string_lossy().into_owned(),
            track_count: 1,
            total_duration_secs: 200.0,
            is_favorite: false,
            added_at: now - 1,
            ..Default::default()
        })
        .expect("upsert tier2b album");
        db.replace_album_tracks(
            "alb-t2b",
            &[LocalTrack {
                id: "trk-t2b".to_string(),
                album_id: "alb-t2b".to_string(),
                disc_no: 1,
                track_no: 1,
                title: "Subdir Scan Track".to_string(),
                artist: "Archival Quartet".to_string(),
                file_path: tier2b_track.to_string_lossy().into_owned(),
                format: "FLAC".to_string(),
                sample_rate: 44_100,
                bit_depth: 16,
                channels: 2,
                ..Default::default()
            }],
        )
        .expect("insert tier2b track");

        db.upsert_local_album(&LocalAlbum {
            id: "alb-t3".to_string(),
            title: "Embedded Picture Album".to_string(),
            artist: "Solo Pianist".to_string(),
            format_badge: "FLAC 16bit/44.1kHz".to_string(),
            sample_rate: 44_100,
            bit_depth: 16,
            cover_path: None,
            cover_updated_at: 0,
            folder_path: tier3_dir.to_string_lossy().into_owned(),
            track_count: 1,
            total_duration_secs: 240.0,
            is_favorite: false,
            added_at: now - 2,
            ..Default::default()
        })
        .expect("upsert tier3 album");
        db.replace_album_tracks(
            "alb-t3",
            &[LocalTrack {
                id: "trk-t3".to_string(),
                album_id: "alb-t3".to_string(),
                disc_no: 1,
                track_no: 1,
                title: "Embedded Prelude".to_string(),
                artist: "Solo Pianist".to_string(),
                file_path: tier3_track.to_string_lossy().into_owned(),
                format: "FLAC".to_string(),
                sample_rate: 44_100,
                bit_depth: 16,
                channels: 2,
                ..Default::default()
            }],
        )
        .expect("insert tier3 track");

        db.upsert_local_album(&LocalAlbum {
            id: "alb-none".to_string(),
            title: "No Art Album".to_string(),
            artist: "Plain Quartet".to_string(),
            format_badge: "FLAC 16bit/44.1kHz".to_string(),
            sample_rate: 44_100,
            bit_depth: 16,
            cover_path: None,
            cover_updated_at: 0,
            folder_path: none_dir.to_string_lossy().into_owned(),
            track_count: 1,
            total_duration_secs: 120.0,
            is_favorite: false,
            added_at: now - 3,
            ..Default::default()
        })
        .expect("upsert none album");
        db.replace_album_tracks(
            "alb-none",
            &[LocalTrack {
                id: "trk-none".to_string(),
                album_id: "alb-none".to_string(),
                disc_no: 1,
                track_no: 1,
                title: "Bare Track".to_string(),
                artist: "Plain Quartet".to_string(),
                file_path: none_track.to_string_lossy().into_owned(),
                format: "FLAC".to_string(),
                sample_rate: 44_100,
                bit_depth: 16,
                channels: 2,
                ..Default::default()
            }],
        )
        .expect("insert none track");

        let server = PcLanServer::new(db);
        let status = server.start_on_ports(0, 0).await.expect("start server");
        let base = format!("http://127.0.0.1:{}", status.http_port);
        let client = test_http_client();

        // 1. `/api/library` computes accurate 3-tier hasCover (and classical metadata)
        let lib_json: Value = client
            .get(format!("{base}/api/library"))
            .header(PC_LAN_PIN_HEADER, &status.pin)
            .send()
            .await
            .expect("get library")
            .json()
            .await
            .expect("library json");
        let albums = lib_json["albums"].as_array().expect("albums array");
        let find_alb = |id: &str| -> &Value {
            albums
                .iter()
                .find(|a| a["id"] == id)
                .expect("album present in library")
        };

        let a1 = find_alb("alb-t1");
        assert_eq!(a1["hasCover"], true);
        assert_eq!(a1["composer"], "Gustav Mahler");
        assert_eq!(a1["label"], "Deutsche Grammophon");
        assert_eq!(a1["catalogNo"], "479 1234");
        assert_eq!(a1["releaseYear"], 1995);

        assert_eq!(find_alb("alb-t2")["hasCover"], true);
        assert_eq!(find_alb("alb-t2b")["hasCover"], true);
        assert_eq!(find_alb("alb-t3")["hasCover"], true);
        assert_eq!(find_alb("alb-none")["hasCover"], false);

        // 2. `/api/album` reports 3-tier hasCover + track composer
        let t1_detail: Value = client
            .get(format!("{base}/api/album?id=alb-t1"))
            .header(PC_LAN_PIN_HEADER, &status.pin)
            .send()
            .await
            .expect("get alb-t1")
            .json()
            .await
            .expect("alb-t1 json");
        assert_eq!(t1_detail["album"]["hasCover"], true);
        assert_eq!(t1_detail["tracks"][0]["composer"], "Gustav Mahler");

        let t3_detail: Value = client
            .get(format!("{base}/api/album?id=alb-t3"))
            .header(PC_LAN_PIN_HEADER, &status.pin)
            .send()
            .await
            .expect("get alb-t3")
            .json()
            .await
            .expect("alb-t3 json");
        assert_eq!(t3_detail["album"]["hasCover"], true);

        // 3. GET /api/cover Tier 1 (explicit cover_path)
        let r1 = client
            .get(format!("{base}/api/cover?albumId=alb-t1"))
            .header(PC_LAN_PIN_HEADER, &status.pin)
            .send()
            .await
            .expect("get tier1 cover");
        assert_eq!(r1.status().as_u16(), 200);
        assert_eq!(
            r1.headers()
                .get("content-type")
                .and_then(|v| v.to_str().ok()),
            Some("image/jpeg")
        );
        assert_eq!(r1.bytes().await.expect("tier1 bytes").as_ref(), tier1_jpg.as_slice());

        // 4. GET /api/cover Tier 2 (folder.jpg) & Tier 2b (`artwork/front_scan.webp` >= 5 KiB)
        let r2 = client
            .get(format!("{base}/api/cover?albumId=alb-t2"))
            .header(PC_LAN_PIN_HEADER, &status.pin)
            .send()
            .await
            .expect("get tier2 cover");
        assert_eq!(r2.status().as_u16(), 200);
        assert_eq!(
            r2.headers()
                .get("content-type")
                .and_then(|v| v.to_str().ok()),
            Some("image/jpeg")
        );
        assert_eq!(r2.bytes().await.expect("tier2 bytes").as_ref(), tier2_jpg.as_slice());

        let r2b = client
            .get(format!("{base}/api/cover?albumId=alb-t2b"))
            .header(PC_LAN_PIN_HEADER, &status.pin)
            .send()
            .await
            .expect("get tier2b cover");
        assert_eq!(r2b.status().as_u16(), 200);
        assert_eq!(
            r2b.headers()
                .get("content-type")
                .and_then(|v| v.to_str().ok()),
            Some("image/webp")
        );
        assert_eq!(
            r2b.bytes().await.expect("tier2b bytes").as_ref(),
            tier2b_webp.as_slice()
        );

        // 5. GET /api/cover Tier 3 (embedded FLAC PICTURE -> exact PNG bytes + image/png)
        let r3 = client
            .get(format!("{base}/api/cover?albumId=alb-t3"))
            .header(PC_LAN_PIN_HEADER, &status.pin)
            .send()
            .await
            .expect("get tier3 cover");
        assert_eq!(r3.status().as_u16(), 200);
        assert_eq!(
            r3.headers()
                .get("content-type")
                .and_then(|v| v.to_str().ok()),
            Some("image/png")
        );
        assert_eq!(
            r3.headers()
                .get("content-length")
                .and_then(|v| v.to_str().ok()),
            Some(tier3_png.len().to_string().as_str())
        );
        assert_eq!(r3.bytes().await.expect("tier3 bytes").as_ref(), tier3_png.as_slice());

        // 6. HEAD /api/cover Tier 3 returns accurate Content-Type & Content-Length with empty body
        let r3_head = client
            .head(format!("{base}/api/cover?albumId=alb-t3"))
            .header(PC_LAN_PIN_HEADER, &status.pin)
            .send()
            .await
            .expect("head tier3 cover");
        assert_eq!(r3_head.status().as_u16(), 200);
        assert_eq!(
            r3_head
                .headers()
                .get("content-type")
                .and_then(|v| v.to_str().ok()),
            Some("image/png")
        );
        assert_eq!(
            r3_head
                .headers()
                .get("content-length")
                .and_then(|v| v.to_str().ok()),
            Some(tier3_png.len().to_string().as_str())
        );
        assert!(r3_head.bytes().await.expect("head body").is_empty());

        // 7. GET /api/cover when all 3 tiers miss -> 404
        let r_none = client
            .get(format!("{base}/api/cover?albumId=alb-none"))
            .header(PC_LAN_PIN_HEADER, &status.pin)
            .send()
            .await
            .expect("get missing cover");
        assert_eq!(r_none.status().as_u16(), 404);

        server.stop().await;
    }

    #[tokio::test]
    async fn api_transport_executes_all_remote_actions_and_reports_bit_perfect_lock() {
        let db = Database::new_in_memory().expect("in-memory db");
        let server = PcLanServer::new(db);
        let status = server.start_on_ports(0, 0).await.expect("start server");
        let base = format!("http://127.0.0.1:{}", status.http_port);
        let client = test_http_client();

        // 1. Missing PIN -> 401; missing bridge -> 503
        let r_unauth = client
            .post(format!("{base}/api/transport"))
            .json(&LanTransportCommand {
                action: "play".to_string(),
                ..Default::default()
            })
            .send()
            .await
            .expect("unauth transport");
        assert_eq!(r_unauth.status().as_u16(), 401);

        let r_503 = client
            .post(format!("{base}/api/transport"))
            .header(PC_LAN_PIN_HEADER, &status.pin)
            .json(&LanTransportCommand {
                action: "play".to_string(),
                ..Default::default()
            })
            .send()
            .await
            .expect("503 transport");
        assert_eq!(r_503.status().as_u16(), 503);

        // 2. Attach bit-perfect locked desktop bridge
        let trk1 = crate::models::HandoffTrackDescriptor {
            id: "trk-1".to_string(),
            title: "So What".to_string(),
            artist: "Miles Davis".to_string(),
            album: "Kind of Blue".to_string(),
            track_no: 1,
            disc_no: 1,
            format: "FLAC".to_string(),
            sample_rate: 192_000,
            bit_depth: 24,
            channels: 2,
            duration_secs: 562.0,
            ..Default::default()
        };
        let trk2 = crate::models::HandoffTrackDescriptor {
            id: "trk-2".to_string(),
            title: "Freddie Freeloader".to_string(),
            artist: "Miles Davis".to_string(),
            album: "Kind of Blue".to_string(),
            track_no: 2,
            disc_no: 1,
            format: "FLAC".to_string(),
            sample_rate: 192_000,
            bit_depth: 24,
            channels: 2,
            duration_secs: 586.0,
            ..Default::default()
        };
        let bridge = Arc::new(MockPcLanBridge::new(LanNowPlayingSnapshot {
            ok: true,
            is_playing: true,
            position_secs: 10.0,
            loop_mode: "list".to_string(),
            device_name: "Studio WASAPI PC".to_string(),
            current_track: Some(trk1.clone()),
            queue: vec![trk1, trk2],
            queue_index: 0,
            duration_secs: 562.0,
            output_device: "USB DAC (WASAPI Exclusive)".to_string(),
            bit_perfect: true,
            signal_summary: "WASAPI 独占 · 24-bit/192 kHz".to_string(),
            cover_url: Some("/api/cover?albumId=alb-kob".to_string()),
            volume_scalar: Some(1.0),
            volume_locked_bit_perfect: true,
        }));
        server.set_bridge(Arc::clone(&bridge) as Arc<dyn PcLanBridge>);

        // 3. Invalid JSON and unknown action -> 400 Bad Request
        let bad_json = client
            .post(format!("{base}/api/transport"))
            .header(PC_LAN_PIN_HEADER, &status.pin)
            .body("{broken")
            .send()
            .await
            .expect("bad json transport");
        assert_eq!(bad_json.status().as_u16(), 400);

        let unknown_action = client
            .post(format!("{base}/api/transport"))
            .header(PC_LAN_PIN_HEADER, &status.pin)
            .json(&LanTransportCommand {
                action: "fastForward".to_string(),
                ..Default::default()
            })
            .send()
            .await
            .expect("unknown action transport");
        assert_eq!(unknown_action.status().as_u16(), 400);

        // 4. Execute pause, play, seek, playQueueIndex, setLoopMode, playAlbum (+ toggle/next/prev)
        let pause_snap: LanNowPlayingSnapshot = client
            .post(format!("{base}/api/transport"))
            .header(PC_LAN_PIN_HEADER, &status.pin)
            .json(&LanTransportCommand {
                action: "pause".to_string(),
                ..Default::default()
            })
            .send()
            .await
            .expect("transport pause")
            .json()
            .await
            .expect("parse pause snap");
        assert!(!pause_snap.is_playing);
        assert!(pause_snap.volume_locked_bit_perfect);
        assert!(pause_snap.bit_perfect);

        let play_snap: LanNowPlayingSnapshot = client
            .post(format!("{base}/api/transport"))
            .header(PC_LAN_PIN_HEADER, &status.pin)
            .json(&LanTransportCommand {
                action: "play".to_string(),
                ..Default::default()
            })
            .send()
            .await
            .expect("transport play")
            .json()
            .await
            .expect("parse play snap");
        assert!(play_snap.is_playing);
        assert!(play_snap.volume_locked_bit_perfect);

        let seek_snap: LanNowPlayingSnapshot = client
            .post(format!("{base}/api/transport"))
            .header(PC_LAN_PIN_HEADER, &status.pin)
            .json(&LanTransportCommand {
                action: "seek".to_string(),
                position_secs: Some(128.75),
                ..Default::default()
            })
            .send()
            .await
            .expect("transport seek")
            .json()
            .await
            .expect("parse seek snap");
        assert!((seek_snap.position_secs - 128.75).abs() < 1e-6);
        assert!(seek_snap.volume_locked_bit_perfect);

        let idx_snap: LanNowPlayingSnapshot = client
            .post(format!("{base}/api/transport"))
            .header(PC_LAN_PIN_HEADER, &status.pin)
            .json(&LanTransportCommand {
                action: "playQueueIndex".to_string(),
                index: Some(1),
                ..Default::default()
            })
            .send()
            .await
            .expect("transport playQueueIndex")
            .json()
            .await
            .expect("parse idx snap");
        assert_eq!(idx_snap.queue_index, 1);
        assert_eq!(
            idx_snap.current_track.as_ref().map(|t| t.id.as_str()),
            Some("trk-2")
        );
        assert!(idx_snap.volume_locked_bit_perfect);

        let loop_snap: LanNowPlayingSnapshot = client
            .post(format!("{base}/api/transport"))
            .header(PC_LAN_PIN_HEADER, &status.pin)
            .json(&LanTransportCommand {
                action: "setLoopMode".to_string(),
                loop_mode: Some("shuffle".to_string()),
                ..Default::default()
            })
            .send()
            .await
            .expect("transport setLoopMode")
            .json()
            .await
            .expect("parse loop snap");
        assert_eq!(loop_snap.loop_mode, "shuffle");
        assert!(loop_snap.volume_locked_bit_perfect);

        let alb_snap: LanNowPlayingSnapshot = client
            .post(format!("{base}/api/transport"))
            .header(PC_LAN_PIN_HEADER, &status.pin)
            .json(&LanTransportCommand {
                action: "playAlbum".to_string(),
                album_id: Some("alb-kob".to_string()),
                start_index: Some(0),
                ..Default::default()
            })
            .send()
            .await
            .expect("transport playAlbum")
            .json()
            .await
            .expect("parse album snap");
        assert!(alb_snap.is_playing);
        assert_eq!(alb_snap.queue_index, 0);
        assert_eq!(alb_snap.signal_summary, "Album:alb-kob");
        assert!(alb_snap.volume_locked_bit_perfect);

        {
            let actions: Vec<String> = bridge
                .received_transports
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .iter()
                .map(|c| c.action.clone())
                .collect();
            assert_eq!(
                actions,
                vec![
                    "pause",
                    "play",
                    "seek",
                    "playQueueIndex",
                    "setLoopMode",
                    "playAlbum"
                ]
            );
        }

        server.stop().await;
    }

    #[tokio::test]
    async fn api_journal_sync_merges_and_returns_bidirectional_bundle() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let db = Database::new_in_memory().expect("in-memory db");
        let now = Utc::now().timestamp();

        let alb1_dir = tmp.path().join("Kind_Of_Blue");
        let alb2_dir = tmp.path().join("Time_Out");
        std::fs::create_dir_all(&alb1_dir).expect("create alb1_dir");
        std::fs::create_dir_all(&alb2_dir).expect("create alb2_dir");

        let trk1_path = alb1_dir.join("01_so_what.flac");
        let trk2_path = alb2_dir.join("02_take_five.flac");
        std::fs::write(&trk1_path, b"fLaC0001").expect("write trk1");
        std::fs::write(&trk2_path, b"fLaC0002").expect("write trk2");

        db.upsert_local_album(&LocalAlbum {
            id: "alb-j1".to_string(),
            title: "Kind of Blue".to_string(),
            artist: "Miles Davis".to_string(),
            format_badge: "FLAC 24bit/192kHz".to_string(),
            sample_rate: 192_000,
            bit_depth: 24,
            folder_path: alb1_dir.to_string_lossy().into_owned(),
            track_count: 1,
            total_duration_secs: 562.0,
            is_favorite: true,
            added_at: now,
            ..Default::default()
        })
        .expect("upsert alb-j1");
        db.upsert_local_album(&LocalAlbum {
            id: "alb-j2".to_string(),
            title: "Time Out".to_string(),
            artist: "Dave Brubeck Quartet".to_string(),
            format_badge: "FLAC 24bit/96kHz".to_string(),
            sample_rate: 96_000,
            bit_depth: 24,
            folder_path: alb2_dir.to_string_lossy().into_owned(),
            track_count: 1,
            total_duration_secs: 324.0,
            is_favorite: false,
            added_at: now - 5,
            ..Default::default()
        })
        .expect("upsert alb-j2");

        db.replace_album_tracks(
            "alb-j1",
            &[LocalTrack {
                id: "trk-j1".to_string(),
                album_id: "alb-j1".to_string(),
                disc_no: 1,
                track_no: 1,
                title: "So What".to_string(),
                artist: "Miles Davis".to_string(),
                file_path: trk1_path.to_string_lossy().into_owned(),
                duration_secs: 562.0,
                format: "FLAC".to_string(),
                sample_rate: 192_000,
                bit_depth: 24,
                channels: 2,
                is_favorite: true,
                ..Default::default()
            }],
        )
        .expect("insert trk-j1");
        db.replace_album_tracks(
            "alb-j2",
            &[LocalTrack {
                id: "trk-j2".to_string(),
                album_id: "alb-j2".to_string(),
                disc_no: 1,
                track_no: 2,
                title: "Take Five".to_string(),
                artist: "Dave Brubeck Quartet".to_string(),
                file_path: trk2_path.to_string_lossy().into_owned(),
                duration_secs: 324.0,
                format: "FLAC".to_string(),
                sample_rate: 96_000,
                bit_depth: 24,
                channels: 2,
                is_favorite: false,
                ..Default::default()
            }],
        )
        .expect("insert trk-j2");

        // Seed desktop-side play history, playlist, lyric offset, and an unrelated secret
        db.record_album_play("alb-j1").expect("play alb-j1 #1");
        db.record_album_play("alb-j1").expect("play alb-j1 #2");
        db.record_track_play("trk-j1", "alb-j1")
            .expect("play trk-j1 #1");
        db.record_album_play("alb-j2").expect("play alb-j2 #1");
        db.record_track_play("trk-j2", "alb-j2")
            .expect("play trk-j2 #1");
        db.set_lyric_offset("trk-j1", 250)
            .expect("set desktop lyric offset");
        let desktop_pl = db
            .create_playlist("Desktop Jazz")
            .expect("create desktop playlist");
        db.add_to_playlist(&desktop_pl.id, "trk-j1")
            .expect("add trk-j1 to desktop playlist");
        db.set_secret("baidu_test_cookie", "SECRET_BDUSS_NEVER_EXPORT")
            .expect("seed secret");

        let bridge = Arc::new(MockPcLanBridge::new(LanNowPlayingSnapshot::default()));
        let server = PcLanServer::new(db.clone());
        server.set_bridge(Arc::clone(&bridge) as Arc<dyn PcLanBridge>);
        let status = server.start_on_ports(0, 0).await.expect("start server");
        let base = format!("http://127.0.0.1:{}", status.http_port);
        let client = test_http_client();

        // 1. Missing PIN -> 401; invalid JSON -> 400
        let unauth = client
            .post(format!("{base}/api/journal/sync"))
            .json(&CollectionJournalBundle {
                format_version: 1,
                exported_at: now,
                ..Default::default()
            })
            .send()
            .await
            .expect("unauth journal sync");
        assert_eq!(unauth.status().as_u16(), 401);

        let bad_json = client
            .post(format!("{base}/api/journal/sync"))
            .header(PC_LAN_PIN_HEADER, &status.pin)
            .body("{invalid")
            .send()
            .await
            .expect("invalid json journal sync");
        assert_eq!(bad_json.status().as_u16(), 400);

        // 2. Send incoming portable DAP journal bundle over HTTP
        let j_alb1 = crate::models::JournalAlbumEntry {
            album_leaf: "Kind_Of_Blue".to_string(),
            relative_hint: "Kind_Of_Blue".to_string(),
            title: "Kind of Blue".to_string(),
            artist: "Miles Davis".to_string(),
            ..Default::default()
        };
        let j_alb2 = crate::models::JournalAlbumEntry {
            album_leaf: "Time_Out".to_string(),
            relative_hint: "Time_Out".to_string(),
            title: "Time Out".to_string(),
            artist: "Dave Brubeck Quartet".to_string(),
            ..Default::default()
        };
        let j_trk1 = crate::models::JournalTrackEntry {
            album_leaf: "Kind_Of_Blue".to_string(),
            file_name: "01_so_what.flac".to_string(),
            relative_hint: "Kind_Of_Blue/01_so_what.flac".to_string(),
            title: "So What".to_string(),
            artist: "Miles Davis".to_string(),
            album: "Kind of Blue".to_string(),
            disc_no: 1,
            track_no: 1,
        };
        let j_trk2 = crate::models::JournalTrackEntry {
            album_leaf: "Time_Out".to_string(),
            file_name: "02_take_five.flac".to_string(),
            relative_hint: "Time_Out/02_take_five.flac".to_string(),
            title: "Take Five".to_string(),
            artist: "Dave Brubeck Quartet".to_string(),
            album: "Time Out".to_string(),
            disc_no: 1,
            track_no: 2,
        };

        let incoming = CollectionJournalBundle {
            format_version: 1,
            exported_at: now + 10,
            device_name: "FiiO M23".to_string(),
            device_id: "android-dap-01".to_string(),
            favorite_albums: vec![j_alb2.clone()],
            favorite_tracks: vec![j_trk2.clone()],
            playlists: vec![crate::models::JournalPlaylistEntry {
                name: "Portable Late Night".to_string(),
                created_at: now,
                tracks: vec![j_trk1.clone(), j_trk2.clone()],
            }],
            album_play_stats: vec![
                crate::models::JournalAlbumPlayStat {
                    album: j_alb1,
                    play_count: 1, // lower than desktop's 2 -> MAX must stay 2
                    last_played_at: now - 10,
                },
                crate::models::JournalAlbumPlayStat {
                    album: j_alb2,
                    play_count: 7, // higher than desktop's 1 -> MAX becomes 7
                    last_played_at: now + 5,
                },
            ],
            track_play_stats: vec![
                crate::models::JournalTrackPlayStat {
                    track: j_trk1,
                    play_count: 5, // higher than desktop's 1 -> MAX becomes 5
                    last_played_at: now + 5,
                },
                crate::models::JournalTrackPlayStat {
                    track: j_trk2.clone(),
                    play_count: 9, // higher than desktop's 1 -> MAX becomes 9
                    last_played_at: now + 5,
                },
            ],
            lyric_offsets: vec![crate::models::JournalLyricOffsetEntry {
                track: j_trk2,
                offset_ms: -450,
                updated_at: now + 20,
            }],
            ..Default::default()
        };

        let resp = client
            .post(format!("{base}/api/journal/sync"))
            .header(PC_LAN_PIN_HEADER, &status.pin)
            .json(&incoming)
            .send()
            .await
            .expect("post /api/journal/sync");
        assert_eq!(resp.status().as_u16(), 200);

        let body_text = resp.text().await.expect("journal response text");
        assert!(
            !body_text.contains("SECRET_BDUSS_NEVER_EXPORT"),
            "journal response must never expose kv_secrets"
        );
        let body: Value = serde_json::from_str(&body_text).expect("parse journal response json");
        assert_eq!(body["ok"], true);

        let summary: JournalMergeSummary =
            serde_json::from_value(body["summary"].clone()).expect("parse summary");
        assert_eq!(summary.added_favorite_albums, 1);
        assert_eq!(summary.added_favorite_tracks, 1);
        assert!(summary.merged_playlists >= 1);
        assert_eq!(summary.merged_playlist_tracks, 2);
        assert!(summary.updated_album_play_stats >= 1);
        assert!(summary.updated_track_play_stats >= 2);
        assert_eq!(summary.updated_lyric_offsets, 1);
        assert_eq!(bridge.library_changed_count(), 1);

        // 3. Verify Desktop SQLite persisted merged favorites, playlists, MAX(play_count), and lyric offsets
        assert!(db
            .get_local_album("alb-j2")
            .expect("get alb-j2")
            .expect("alb-j2 exists")
            .is_favorite);
        assert!(db
            .get_local_track("trk-j2")
            .expect("get trk-j2")
            .expect("trk-j2 exists")
            .is_favorite);
        assert_eq!(
            db.get_lyric_offset("trk-j1").expect("trk-j1 lyric offset"),
            250
        );
        assert_eq!(
            db.get_lyric_offset("trk-j2").expect("trk-j2 lyric offset"),
            -450
        );

        let history = db.get_play_history().expect("get play history");
        assert_eq!(
            history
                .album_stats
                .iter()
                .find(|s| s.album_id == "alb-j1")
                .map(|s| s.play_count),
            Some(2)
        );
        assert_eq!(
            history
                .album_stats
                .iter()
                .find(|s| s.album_id == "alb-j2")
                .map(|s| s.play_count),
            Some(7)
        );
        assert_eq!(
            history
                .track_stats
                .iter()
                .find(|s| s.track_id == "trk-j1")
                .map(|s| s.play_count),
            Some(5)
        );
        assert_eq!(
            history
                .track_stats
                .iter()
                .find(|s| s.track_id == "trk-j2")
                .map(|s| s.play_count),
            Some(9)
        );

        // 4. Verify returned bidirectional bundle includes merged state from both devices
        let returned: CollectionJournalBundle =
            serde_json::from_value(body["journal"].clone()).expect("parse returned journal");
        assert_eq!(returned.format_version, 1);
        assert_eq!(returned.device_id, status.device_id);
        assert_eq!(returned.favorite_albums.len(), 2);
        assert_eq!(returned.favorite_tracks.len(), 2);
        assert!(returned
            .playlists
            .iter()
            .any(|p| p.name == "Desktop Jazz"));
        assert!(returned
            .playlists
            .iter()
            .any(|p| p.name == "Portable Late Night" && p.tracks.len() == 2));
        assert!(returned
            .album_play_stats
            .iter()
            .any(|s| s.album.title == "Kind of Blue" && s.play_count == 2));
        assert!(returned
            .album_play_stats
            .iter()
            .any(|s| s.album.title == "Time Out" && s.play_count == 7));
        assert!(returned
            .track_play_stats
            .iter()
            .any(|s| s.track.title == "So What" && s.play_count == 5));
        assert!(returned
            .track_play_stats
            .iter()
            .any(|s| s.track.title == "Take Five" && s.play_count == 9));
        assert!(returned
            .lyric_offsets
            .iter()
            .any(|o| o.track.title == "So What" && o.offset_ms == 250));
        assert!(returned
            .lyric_offsets
            .iter()
            .any(|o| o.track.title == "Take Five" && o.offset_ms == -450));

        server.stop().await;
    }

    #[tokio::test]
    async fn api_journal_sync_accepts_android_bundle_folder_leaf_and_returns_dual_journal_and_bundle_with_dr() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let db = Database::new_in_memory().expect("in-memory db");
        let now = Utc::now().timestamp();

        let koln_dir = tmp.path().join("ECM 1064 - Keith Jarrett");
        let preset_dir = tmp.path().join("Blue Note - Somethin Else");
        std::fs::create_dir_all(&koln_dir).expect("create koln_dir");
        std::fs::create_dir_all(&preset_dir).expect("create preset_dir");
        let koln_track = koln_dir.join("01_part_i.flac");
        let preset_track = preset_dir.join("01_autumn_leaves.flac");
        std::fs::write(&koln_track, b"fLaC1064").expect("write koln_track");
        std::fs::write(&preset_track, b"fLaC1595").expect("write preset_track");

        db.upsert_local_album(&LocalAlbum {
            id: "alb-ecm-1064".to_string(),
            title: "The Koln Concert".to_string(),
            artist: "Keith Jarrett".to_string(),
            format_badge: "FLAC 24bit/96kHz".to_string(),
            sample_rate: 96_000,
            bit_depth: 24,
            folder_path: koln_dir.to_string_lossy().into_owned(),
            track_count: 1,
            total_duration_secs: 1560.0,
            is_favorite: false,
            added_at: now,
            official_dr: 0,
            ..Default::default()
        })
        .expect("upsert alb-ecm-1064");

        db.upsert_local_album(&LocalAlbum {
            id: "alb-bn-1595".to_string(),
            title: "Somethin' Else".to_string(),
            artist: "Cannonball Adderley".to_string(),
            format_badge: "FLAC 24bit/192kHz".to_string(),
            sample_rate: 192_000,
            bit_depth: 24,
            folder_path: preset_dir.to_string_lossy().into_owned(),
            track_count: 1,
            total_duration_secs: 655.0,
            is_favorite: false,
            added_at: now - 5,
            official_dr: 13,
            ..Default::default()
        })
        .expect("upsert alb-bn-1595");

        db.replace_album_tracks(
            "alb-ecm-1064",
            &[LocalTrack {
                id: "trk-koln-1".to_string(),
                album_id: "alb-ecm-1064".to_string(),
                disc_no: 1,
                track_no: 1,
                title: "Koln, January 24, 1975 Part I".to_string(),
                artist: "Keith Jarrett".to_string(),
                file_path: koln_track.to_string_lossy().into_owned(),
                duration_secs: 1560.0,
                format: "FLAC".to_string(),
                sample_rate: 96_000,
                bit_depth: 24,
                channels: 2,
                ..Default::default()
            }],
        )
        .expect("insert trk-koln-1");

        db.replace_album_tracks(
            "alb-bn-1595",
            &[LocalTrack {
                id: "trk-bn-1".to_string(),
                album_id: "alb-bn-1595".to_string(),
                disc_no: 1,
                track_no: 1,
                title: "Autumn Leaves".to_string(),
                artist: "Cannonball Adderley".to_string(),
                file_path: preset_track.to_string_lossy().into_owned(),
                duration_secs: 655.0,
                format: "FLAC".to_string(),
                sample_rate: 192_000,
                bit_depth: 24,
                channels: 2,
                ..Default::default()
            }],
        )
        .expect("insert trk-bn-1");

        let bridge = Arc::new(MockPcLanBridge::new(LanNowPlayingSnapshot::default()));
        let server = PcLanServer::new(db.clone());
        server.set_bridge(Arc::clone(&bridge) as Arc<dyn PcLanBridge>);
        let status = server.start_on_ports(0, 0).await.expect("start server");
        let base = format!("http://127.0.0.1:{}", status.http_port);
        let client = test_http_client();

        // Pre-sync: /api/library exposes officialDr=13 on preset album and null on unmeasured album
        let pre_lib: Value = client
            .get(format!("{base}/api/library"))
            .header(PC_LAN_PIN_HEADER, &status.pin)
            .send()
            .await
            .expect("pre-sync /api/library")
            .json()
            .await
            .expect("pre-sync library json");
        let pre_albums = pre_lib["albums"].as_array().expect("pre albums");
        assert!(
            pre_albums
                .iter()
                .find(|a| a["id"] == "alb-ecm-1064")
                .expect("koln in pre library")["officialDr"]
                .is_null()
        );
        assert_eq!(
            pre_albums
                .iter()
                .find(|a| a["id"] == "alb-bn-1595")
                .expect("bn in pre library")["officialDr"],
            13
        );

        // Real Android v11/v12 envelope: `{"bundle": ...}` using `folderLeaf` and optional fields omitted
        let android_envelope = serde_json::json!({
            "bundle": {
                "formatVersion": 1,
                "deviceName": "FiiO M15S",
                "deviceId": "android-dap-v12",
                "favoriteAlbums": [
                    {
                        "folderLeaf": "ECM 1064 - Keith Jarrett",
                        "title": "The Koln Concert",
                        "artist": "Keith Jarrett"
                    }
                ],
                "albumDrScores": [
                    {
                        "album": {
                            "folderLeaf": "ECM 1064 - Keith Jarrett",
                            "title": "The Koln Concert",
                            "artist": "Keith Jarrett"
                        },
                        "officialDr": 14
                    }
                ]
            }
        });

        let resp = client
            .post(format!("{base}/api/journal/sync"))
            .header(PC_LAN_PIN_HEADER, &status.pin)
            .json(&android_envelope)
            .send()
            .await
            .expect("post android journal bundle");
        assert_eq!(resp.status().as_u16(), 200);

        let body: Value = resp.json().await.expect("parse dual envelope json");
        assert_eq!(body["ok"], true);
        assert!(body.get("journal").is_some(), "response must contain 'journal'");
        assert!(body.get("bundle").is_some(), "response must contain 'bundle'");
        assert_eq!(
            body["journal"], body["bundle"],
            "'journal' and 'bundle' envelopes must be identical"
        );

        let summary: JournalMergeSummary =
            serde_json::from_value(body["summary"].clone()).expect("parse summary");
        assert_eq!(summary.added_favorite_albums, 1);
        assert_eq!(summary.updated_album_dr_scores, 1);
        assert_eq!(bridge.library_changed_count(), 1);

        // Verify persisted into Desktop SQLite
        let persisted_koln = db
            .get_local_album("alb-ecm-1064")
            .expect("query alb-ecm-1064")
            .expect("alb-ecm-1064 exists");
        assert!(persisted_koln.is_favorite);
        assert_eq!(persisted_koln.official_dr, 14);

        // Verify returned merged bundle carries DR scores for both albums
        let returned_bundle: CollectionJournalBundle =
            serde_json::from_value(body["bundle"].clone()).expect("parse returned bundle");
        assert!(returned_bundle
            .album_dr_scores
            .iter()
            .any(|e| e.album.title == "The Koln Concert" && e.official_dr == 14));
        assert!(returned_bundle
            .album_dr_scores
            .iter()
            .any(|e| e.album.title == "Somethin' Else" && e.official_dr == 13));

        // Verify `/api/library` and `/api/album` now expose persisted `officialDr: 14`
        let post_lib: Value = client
            .get(format!("{base}/api/library"))
            .header(PC_LAN_PIN_HEADER, &status.pin)
            .send()
            .await
            .expect("post-sync /api/library")
            .json()
            .await
            .expect("post-sync library json");
        assert_eq!(
            post_lib["albums"]
                .as_array()
                .expect("post albums")
                .iter()
                .find(|a| a["id"] == "alb-ecm-1064")
                .expect("koln in post library")["officialDr"],
            14
        );

        let post_alb: Value = client
            .get(format!("{base}/api/album?id=alb-ecm-1064"))
            .header(PC_LAN_PIN_HEADER, &status.pin)
            .send()
            .await
            .expect("post-sync /api/album")
            .json()
            .await
            .expect("post-sync album json");
        assert_eq!(post_alb["album"]["officialDr"], 14);

        // Also verify `{"journal": ...}` wrapper is accepted idempotently
        let wrapped_journal = serde_json::json!({
            "journal": {
                "formatVersion": 1,
                "favoriteAlbums": [
                    {
                        "folderLeaf": "ECM 1064 - Keith Jarrett",
                        "title": "The Koln Concert",
                        "artist": "Keith Jarrett"
                    }
                ]
            }
        });
        let resp2 = client
            .post(format!("{base}/api/journal/sync"))
            .header(PC_LAN_PIN_HEADER, &status.pin)
            .json(&wrapped_journal)
            .send()
            .await
            .expect("post journal-wrapped bundle");
        assert_eq!(resp2.status().as_u16(), 200);
        let body2: Value = resp2.json().await.expect("parse resp2 json");
        assert_eq!(body2["journal"], body2["bundle"]);

        server.stop().await;
    }

    #[tokio::test]
    async fn api_lyrics_returns_synced_lrc_and_offset_and_404_for_unknown_track() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let db = Database::new_in_memory().expect("in-memory db");
        let now = Utc::now().timestamp();

        let album_dir = tmp.path().join("Lyrics_Test_Album");
        std::fs::create_dir_all(&album_dir).expect("create album_dir");

        let flac_with_lrc = album_dir.join("01_midnight_song.flac");
        let lrc_path = album_dir.join("01_midnight_song.lrc");
        let flac_no_lrc = album_dir.join("02_instrumental.flac");
        std::fs::write(&flac_with_lrc, b"fLaC0001").expect("write flac1");
        std::fs::write(&flac_no_lrc, b"fLaC0002").expect("write flac2");
        std::fs::write(
            &lrc_path,
            "[ti:Midnight Song]\n[00:05.50]First synced lyric line\n[00:12.25]Second synced lyric line\n",
        )
        .expect("write sibling lrc");

        db.upsert_local_album(&LocalAlbum {
            id: "alb-lrc".to_string(),
            title: "Midnight Lyrics".to_string(),
            artist: "Nocturne Quartet".to_string(),
            format_badge: "FLAC 24bit/96kHz".to_string(),
            sample_rate: 96_000,
            bit_depth: 24,
            folder_path: album_dir.to_string_lossy().into_owned(),
            track_count: 2,
            total_duration_secs: 420.0,
            is_favorite: false,
            added_at: now,
            ..Default::default()
        })
        .expect("upsert alb-lrc");

        db.replace_album_tracks(
            "alb-lrc",
            &[
                LocalTrack {
                    id: "trk-lrc-1".to_string(),
                    album_id: "alb-lrc".to_string(),
                    disc_no: 1,
                    track_no: 1,
                    title: "Midnight Song".to_string(),
                    artist: "Nocturne Quartet".to_string(),
                    file_path: flac_with_lrc.to_string_lossy().into_owned(),
                    duration_secs: 210.0,
                    format: "FLAC".to_string(),
                    sample_rate: 96_000,
                    bit_depth: 24,
                    channels: 2,
                    ..Default::default()
                },
                LocalTrack {
                    id: "trk-lrc-2".to_string(),
                    album_id: "alb-lrc".to_string(),
                    disc_no: 1,
                    track_no: 2,
                    title: "Instrumental".to_string(),
                    artist: "Nocturne Quartet".to_string(),
                    file_path: flac_no_lrc.to_string_lossy().into_owned(),
                    duration_secs: 210.0,
                    format: "FLAC".to_string(),
                    sample_rate: 96_000,
                    bit_depth: 24,
                    channels: 2,
                    ..Default::default()
                },
            ],
        )
        .expect("insert lrc tracks");

        db.set_lyric_offset("trk-lrc-1", -350)
            .expect("persist lyric offset");

        let server = PcLanServer::new(db);
        let status = server.start_on_ports(0, 0).await.expect("start server");
        let base = format!("http://127.0.0.1:{}", status.http_port);
        let client = test_http_client();

        // 1. Missing PIN -> 401
        let unauth = client
            .get(format!("{base}/api/lyrics?trackId=trk-lrc-1"))
            .send()
            .await
            .expect("unauth lyrics");
        assert_eq!(unauth.status().as_u16(), 401);

        // 2. Missing trackId -> 400; POST -> 405
        let bad_req = client
            .get(format!("{base}/api/lyrics"))
            .header(PC_LAN_PIN_HEADER, &status.pin)
            .send()
            .await
            .expect("missing trackId");
        assert_eq!(bad_req.status().as_u16(), 400);

        let wrong_method = client
            .post(format!("{base}/api/lyrics?trackId=trk-lrc-1"))
            .header(PC_LAN_PIN_HEADER, &status.pin)
            .send()
            .await
            .expect("post lyrics");
        assert_eq!(wrong_method.status().as_u16(), 405);

        // 3. Unknown trackId / path traversal string -> 404
        let not_found = client
            .get(format!("{base}/api/lyrics?trackId=unknown-track"))
            .header(PC_LAN_PIN_HEADER, &status.pin)
            .send()
            .await
            .expect("unknown track lyrics");
        assert_eq!(not_found.status().as_u16(), 404);

        let traversal = client
            .get(format!("{base}/api/lyrics?trackId=../../etc/passwd"))
            .header(PC_LAN_PIN_HEADER, &status.pin)
            .send()
            .await
            .expect("traversal lyrics");
        assert_eq!(traversal.status().as_u16(), 404);

        // 4. Known track with sibling .lrc + SQLite offset -> 200 OK with synced lines and offset
        let ok_resp = client
            .get(format!("{base}/api/lyrics?trackId=trk-lrc-1"))
            .header(PC_LAN_PIN_HEADER, &status.pin)
            .send()
            .await
            .expect("get lyrics trk-lrc-1");
        assert_eq!(ok_resp.status().as_u16(), 200);
        let parsed: RemoteLyricsResponse = ok_resp.json().await.expect("parse RemoteLyricsResponse");
        assert!(parsed.ok);
        assert_eq!(parsed.track_id, "trk-lrc-1");
        assert!(parsed.has_lyrics);
        assert_eq!(parsed.lyric_source.as_deref(), Some("lrcFile"));
        assert_eq!(parsed.lyric_offset_ms, -350);
        assert_eq!(parsed.synced_lyrics.len(), 2);
        assert!((parsed.synced_lyrics[0].time_secs - 5.5).abs() < 1e-3);
        assert_eq!(parsed.synced_lyrics[0].text, "First synced lyric line");
        assert!((parsed.synced_lyrics[1].time_secs - 12.25).abs() < 1e-3);
        assert_eq!(parsed.synced_lyrics[1].text, "Second synced lyric line");
        assert!(parsed.plain_lyrics.is_none());

        // 5. Known track without lyrics -> 200 OK with has_lyrics = false
        let no_lrc_resp = client
            .get(format!("{base}/api/lyrics?trackId=trk-lrc-2"))
            .header(PC_LAN_PIN_HEADER, &status.pin)
            .send()
            .await
            .expect("get lyrics trk-lrc-2");
        assert_eq!(no_lrc_resp.status().as_u16(), 200);
        let no_lrc: RemoteLyricsResponse = no_lrc_resp.json().await.expect("parse empty lyrics");
        assert!(no_lrc.ok);
        assert_eq!(no_lrc.track_id, "trk-lrc-2");
        assert!(!no_lrc.has_lyrics);
        assert!(no_lrc.synced_lyrics.is_empty());
        assert!(no_lrc.plain_lyrics.is_none());

        server.stop().await;
    }

    #[tokio::test]
    async fn api_booklet_and_booklet_file_support_pdf_image_riplog_range_206_and_zero_path_leak() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let db = Database::new_in_memory().expect("in-memory db");
        let now = Utc::now().timestamp();

        let album_dir = tmp.path().join("Blue_Note_Booklet_Album");
        let scans_dir = album_dir.join("scans");
        std::fs::create_dir_all(&scans_dir).expect("create scans_dir");

        // Real `%PDF-1.4` digital booklet >= 512 bytes (MIN_BOOKLET_PDF_BYTES)
        let pdf_path = album_dir.join("Booklet.pdf");
        let mut pdf_bytes = Vec::with_capacity(1024);
        pdf_bytes.extend_from_slice(b"%PDF-1.4\n%HiResDesk Digital Booklet\n");
        while pdf_bytes.len() < 1024 {
            pdf_bytes.push(((pdf_bytes.len() * 17 + 3) % 251) as u8);
        }
        std::fs::write(&pdf_path, &pdf_bytes).expect("write Booklet.pdf");

        // Valid PNG scan image >= 5 KiB (MIN_BOOKLET_IMAGE_BYTES) inside `scans/`
        let png_path = scans_dir.join("page_01.png");
        let mut png_bytes = Vec::with_capacity(6144);
        png_bytes.extend_from_slice(b"\x89PNG\r\n\x1a\n");
        while png_bytes.len() < 6144 {
            png_bytes.push(((png_bytes.len() * 29 + 11) % 251) as u8);
        }
        std::fs::write(&png_path, &png_bytes).expect("write page_01.png");

        // EAC rip `.log`
        let log_path = album_dir.join("rip_eac.log");
        let log_content = "Exact Audio Copy V1.6 from 23. October 2020\n\
            EAC extraction logfile\n\
            All tracks accurately ripped\n\
            No errors occurred\n\
            End of status report\n";
        std::fs::write(&log_path, log_content).expect("write rip_eac.log");

        db.upsert_local_album(&LocalAlbum {
            id: "alb-booklet".to_string(),
            title: "Blue Note Booklet Edition".to_string(),
            artist: "Art Blakey".to_string(),
            format_badge: "FLAC 24bit/192kHz".to_string(),
            sample_rate: 192_000,
            bit_depth: 24,
            folder_path: album_dir.to_string_lossy().into_owned(),
            track_count: 1,
            total_duration_secs: 600.0,
            is_favorite: false,
            added_at: now,
            ..Default::default()
        })
        .expect("upsert alb-booklet");

        let server = PcLanServer::new(db);
        let status = server.start_on_ports(0, 0).await.expect("start server");
        let base = format!("http://127.0.0.1:{}", status.http_port);
        let client = test_http_client();

        // 1. Auth, missing params, and 405 checks
        let unauth_cat = client
            .get(format!("{base}/api/booklet?albumId=alb-booklet"))
            .send()
            .await
            .expect("unauth booklet");
        assert_eq!(unauth_cat.status().as_u16(), 401);

        let unauth_file = client
            .get(format!("{base}/api/booklet/file?albumId=alb-booklet&index=0"))
            .send()
            .await
            .expect("unauth booklet file");
        assert_eq!(unauth_file.status().as_u16(), 401);

        let post_cat = client
            .post(format!("{base}/api/booklet?albumId=alb-booklet"))
            .header(PC_LAN_PIN_HEADER, &status.pin)
            .send()
            .await
            .expect("post booklet");
        assert_eq!(post_cat.status().as_u16(), 405);

        let post_file = client
            .post(format!("{base}/api/booklet/file?albumId=alb-booklet&index=0"))
            .header(PC_LAN_PIN_HEADER, &status.pin)
            .send()
            .await
            .expect("post booklet file");
        assert_eq!(post_file.status().as_u16(), 405);

        let bad_idx = client
            .get(format!("{base}/api/booklet/file?albumId=alb-booklet&index=abc"))
            .header(PC_LAN_PIN_HEADER, &status.pin)
            .send()
            .await
            .expect("invalid index");
        assert_eq!(bad_idx.status().as_u16(), 400);

        let missing_alb = client
            .get(format!("{base}/api/booklet?albumId=no-such-album"))
            .header(PC_LAN_PIN_HEADER, &status.pin)
            .send()
            .await
            .expect("missing album booklet");
        assert_eq!(missing_alb.status().as_u16(), 404);

        // 2. GET /api/booklet?albumId=alb-booklet -> lists PDF, PNG, and sanitized rip log with ZERO path leak
        let cat_resp = client
            .get(format!("{base}/api/booklet?albumId=alb-booklet"))
            .header(PC_LAN_PIN_HEADER, &status.pin)
            .send()
            .await
            .expect("get /api/booklet");
        assert_eq!(cat_resp.status().as_u16(), 200);
        let cat_text = cat_resp.text().await.expect("booklet response text");

        let raw_folder = album_dir.to_string_lossy().into_owned();
        let fwd_folder = raw_folder.replace('\\', "/");
        let escaped_folder = raw_folder.replace('\\', "\\\\");
        assert!(
            !cat_text.contains(&raw_folder)
                && !cat_text.contains(&fwd_folder)
                && !cat_text.contains(&escaped_folder),
            "GET /api/booklet must NEVER leak raw album folder paths (got: {cat_text})"
        );
        assert!(
            !cat_text.contains(":\\\\") && !cat_text.contains(":/"),
            "GET /api/booklet must NEVER leak Windows drive paths (got: {cat_text})"
        );

        let catalog: RemoteBookletCatalog =
            serde_json::from_str(&cat_text).expect("parse RemoteBookletCatalog");
        assert!(catalog.ok);
        assert_eq!(catalog.album_id, "alb-booklet");
        assert_eq!(catalog.album_title, "Blue Note Booklet Edition");
        assert_eq!(catalog.files.len(), 2);

        assert_eq!(catalog.files[0].index, 0);
        assert_eq!(catalog.files[0].kind, "pdf");
        assert_eq!(catalog.files[0].file_name, "Booklet.pdf");
        assert_eq!(catalog.files[0].size_bytes, pdf_bytes.len() as u64);
        assert_eq!(catalog.files[0].mime_type, "application/pdf");
        assert_eq!(
            catalog.files[0].url,
            "/api/booklet/file?albumId=alb-booklet&index=0"
        );

        assert_eq!(catalog.files[1].index, 1);
        assert_eq!(catalog.files[1].kind, "image");
        assert_eq!(catalog.files[1].file_name, "page_01.png");
        assert_eq!(catalog.files[1].size_bytes, png_bytes.len() as u64);
        assert_eq!(catalog.files[1].mime_type, "image/png");
        assert_eq!(
            catalog.files[1].url,
            "/api/booklet/file?albumId=alb-booklet&index=1"
        );

        assert_eq!(catalog.rip_logs.len(), 1);
        assert_eq!(catalog.rip_logs[0].file_name, "rip_eac.log");
        assert_eq!(catalog.rip_logs[0].path, "rip_eac.log");
        assert_eq!(catalog.rip_logs[0].tool_hint, "EAC");
        assert!(catalog.rip_logs[0].content.contains("Exact Audio Copy"));

        // 3. GET /api/booklet/file?albumId=alb-booklet&index=0 -> 200 OK exact PDF bytes
        let pdf_full = client
            .get(format!("{base}/api/booklet/file?albumId=alb-booklet&index=0"))
            .header(PC_LAN_PIN_HEADER, &status.pin)
            .send()
            .await
            .expect("get booklet pdf 200");
        assert_eq!(pdf_full.status().as_u16(), 200);
        assert_eq!(
            pdf_full
                .headers()
                .get("content-type")
                .and_then(|v| v.to_str().ok()),
            Some("application/pdf")
        );
        assert_eq!(
            pdf_full
                .headers()
                .get("accept-ranges")
                .and_then(|v| v.to_str().ok()),
            Some("bytes")
        );
        assert_eq!(
            pdf_full
                .headers()
                .get("content-length")
                .and_then(|v| v.to_str().ok()),
            Some(pdf_bytes.len().to_string().as_str())
        );
        assert_eq!(
            pdf_full.bytes().await.expect("pdf full body").as_ref(),
            pdf_bytes.as_slice()
        );

        // 4. Range: bytes=0-7 -> 206 Partial Content exact bytes (`%PDF-1.4`) + application/pdf
        let pdf_206 = client
            .get(format!("{base}/api/booklet/file?albumId=alb-booklet&index=0"))
            .header(PC_LAN_PIN_HEADER, &status.pin)
            .header("Range", "bytes=0-7")
            .send()
            .await
            .expect("get booklet pdf 206");
        assert_eq!(pdf_206.status().as_u16(), 206);
        assert_eq!(
            pdf_206
                .headers()
                .get("content-type")
                .and_then(|v| v.to_str().ok()),
            Some("application/pdf")
        );
        assert_eq!(
            pdf_206
                .headers()
                .get("content-range")
                .and_then(|v| v.to_str().ok()),
            Some(format!("bytes 0-7/{}", pdf_bytes.len()).as_str())
        );
        assert_eq!(
            pdf_206
                .headers()
                .get("content-length")
                .and_then(|v| v.to_str().ok()),
            Some("8")
        );
        assert_eq!(
            pdf_206.bytes().await.expect("pdf 206 body").as_ref(),
            &pdf_bytes[0..=7]
        );

        // 5. Out-of-bounds Range -> 416 Range Not Satisfiable
        let pdf_416 = client
            .get(format!("{base}/api/booklet/file?albumId=alb-booklet&index=0"))
            .header(PC_LAN_PIN_HEADER, &status.pin)
            .header("Range", format!("bytes={}-", pdf_bytes.len()))
            .send()
            .await
            .expect("get booklet pdf 416");
        assert_eq!(pdf_416.status().as_u16(), 416);

        // 6. HEAD returns accurate headers only with empty body
        let pdf_head = client
            .head(format!("{base}/api/booklet/file?albumId=alb-booklet&index=0"))
            .header(PC_LAN_PIN_HEADER, &status.pin)
            .send()
            .await
            .expect("head booklet pdf");
        assert_eq!(pdf_head.status().as_u16(), 200);
        assert_eq!(
            pdf_head
                .headers()
                .get("content-type")
                .and_then(|v| v.to_str().ok()),
            Some("application/pdf")
        );
        assert_eq!(
            pdf_head
                .headers()
                .get("content-length")
                .and_then(|v| v.to_str().ok()),
            Some(pdf_bytes.len().to_string().as_str())
        );
        assert_eq!(
            pdf_head
                .headers()
                .get("accept-ranges")
                .and_then(|v| v.to_str().ok()),
            Some("bytes")
        );
        assert!(pdf_head.bytes().await.expect("head body").is_empty());

        // 7. GET /api/booklet/file?albumId=alb-booklet&index=1 -> 200 OK exact PNG bytes
        let png_full = client
            .get(format!("{base}/api/booklet/file?albumId=alb-booklet&index=1"))
            .header(PC_LAN_PIN_HEADER, &status.pin)
            .send()
            .await
            .expect("get booklet png 200");
        assert_eq!(png_full.status().as_u16(), 200);
        assert_eq!(
            png_full
                .headers()
                .get("content-type")
                .and_then(|v| v.to_str().ok()),
            Some("image/png")
        );
        assert_eq!(
            png_full.bytes().await.expect("png full body").as_ref(),
            png_bytes.as_slice()
        );

        // 8. Out-of-range index=99 -> 404 Not Found
        let oob_idx = client
            .get(format!("{base}/api/booklet/file?albumId=alb-booklet&index=99"))
            .header(PC_LAN_PIN_HEADER, &status.pin)
            .send()
            .await
            .expect("get booklet index 99");
        assert_eq!(oob_idx.status().as_u16(), 404);

        server.stop().await;
    }

    #[tokio::test]
    async fn api_booklet_outputs_dual_files_and_booklets_and_ripper_tool_hint() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let db = Database::new_in_memory().expect("in-memory db");
        let now = Utc::now().timestamp();

        let album_dir = tmp.path().join("V13_Dual_Booklet_Album");
        let scans_dir = album_dir.join("scans");
        std::fs::create_dir_all(&scans_dir).expect("create scans dir");

        let pdf_path = album_dir.join("LinerNotes.pdf");
        let mut pdf_bytes = Vec::with_capacity(1024);
        pdf_bytes.extend_from_slice(b"%PDF-1.7\n%Dual-Key Booklet Test\n");
        pdf_bytes.resize(1024, b'A');
        std::fs::write(&pdf_path, &pdf_bytes).expect("write pdf");

        let png_path = scans_dir.join("back_inlay.png");
        let mut png_bytes = Vec::with_capacity(6144);
        png_bytes.extend_from_slice(b"\x89PNG\r\n\x1a\n");
        png_bytes.resize(6144, 0x5A);
        std::fs::write(&png_path, &png_bytes).expect("write png");

        let log_path = album_dir.join("eac_verify.log");
        std::fs::write(
            &log_path,
            "Exact Audio Copy V1.6 from 23. October 2020\n\
             EAC extraction logfile\n\
             All tracks accurately ripped\n\
             No errors occurred\n",
        )
        .expect("write rip log");

        db.upsert_local_album(&LocalAlbum {
            id: "alb-dual-bk".to_string(),
            title: "Dual Key Edition".to_string(),
            artist: "Quartet V13".to_string(),
            format_badge: "FLAC 24bit/192kHz".to_string(),
            sample_rate: 192_000,
            bit_depth: 24,
            folder_path: album_dir.to_string_lossy().into_owned(),
            track_count: 1,
            total_duration_secs: 300.0,
            is_favorite: false,
            added_at: now,
            ..Default::default()
        })
        .expect("upsert dual booklet album");

        let server = PcLanServer::new(db);
        let status = server.start_on_ports(0, 0).await.expect("start server");
        let base = format!("http://127.0.0.1:{}", status.http_port);
        let client = test_http_client();

        let resp = client
            .get(format!("{base}/api/booklet?albumId=alb-dual-bk"))
            .header(PC_LAN_PIN_HEADER, &status.pin)
            .send()
            .await
            .expect("get /api/booklet");
        assert_eq!(resp.status().as_u16(), 200);
        let raw_text = resp.text().await.expect("booklet text");

        // Zero host path leakage
        let raw_folder = album_dir.to_string_lossy().into_owned();
        let fwd_folder = raw_folder.replace('\\', "/");
        let escaped_folder = raw_folder.replace('\\', "\\\\");
        assert!(!raw_text.contains(&raw_folder));
        assert!(!raw_text.contains(&fwd_folder));
        assert!(!raw_text.contains(&escaped_folder));
        assert!(!raw_text.contains(":\\\\") && !raw_text.contains(":/"));

        let json: Value = serde_json::from_str(&raw_text).expect("parse json value");
        assert_eq!(json["ok"], true);
        let files_arr = json["files"].as_array().expect("files array present");
        let booklets_arr = json["booklets"].as_array().expect("booklets array present");
        assert_eq!(files_arr.len(), 2);
        assert_eq!(booklets_arr.len(), 2);
        assert_eq!(
            json["files"], json["booklets"],
            "JSON must emit identical 'files' and 'booklets' arrays"
        );

        let logs_arr = json["ripLogs"].as_array().expect("ripLogs array");
        assert_eq!(logs_arr.len(), 1);
        assert_eq!(logs_arr[0]["fileName"], "eac_verify.log");
        assert_eq!(logs_arr[0]["path"], "eac_verify.log");
        assert_eq!(logs_arr[0]["toolHint"], "EAC");
        assert_eq!(logs_arr[0]["ripper"], "EAC");

        let catalog: RemoteBookletCatalog =
            serde_json::from_str(&raw_text).expect("deserialize RemoteBookletCatalog");
        assert_eq!(catalog.files.len(), 2);
        assert_eq!(catalog.booklets.len(), 2);
        assert_eq!(catalog.rip_logs[0].tool_hint, "EAC");
        assert_eq!(catalog.rip_logs[0].ripper, "EAC");
        assert_eq!(catalog.rip_logs[0].path, "eac_verify.log");

        // Confirm journal_summary_has_changes accounts for merged_track_bookmarks
        let bookmark_only_summary = JournalMergeSummary {
            merged_track_bookmarks: 1,
            ..Default::default()
        };
        assert!(journal_summary_has_changes(&bookmark_only_summary));
        assert!(!journal_summary_has_changes(&JournalMergeSummary::default()));

        server.stop().await;
    }

    #[tokio::test]
    async fn api_reverse_diff_and_upload_streams_syncpart_atomically_and_debounces_album_scan() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let db = Database::new_in_memory().expect("in-memory db");
        let mut settings = crate::models::AppSettings::default();
        settings.default_download_dir = tmp.path().to_string_lossy().into_owned();
        db.save_settings(&settings).expect("save download dir settings");

        let album_rel_dir = "Miles Davis - Kind of Blue";
        let album_disk_dir = tmp.path().join(album_rel_dir);
        std::fs::create_dir_all(&album_disk_dir).expect("create existing album dir");
        let existing_bytes = vec![0x42u8; 128];
        std::fs::write(album_disk_dir.join("00_existing.flac"), &existing_bytes)
            .expect("write existing flac");

        let bridge = Arc::new(MockPcLanBridge::new(LanNowPlayingSnapshot::default()));
        let server = PcLanServer::new(db);
        server.set_bridge(Arc::clone(&bridge) as Arc<dyn PcLanBridge>);
        server.set_test_scan_debounce_ms(250);
        let status = server.start_on_ports(0, 0).await.expect("start server");
        let base = format!("http://127.0.0.1:{}", status.http_port);
        let client = test_http_client();

        // 1. Enriched /api/status reports protocolVersion=3, targetDir, freeBytes & totalBytes
        let st_json: Value = client
            .get(format!("{base}/api/status"))
            .header(PC_LAN_PIN_HEADER, &status.pin)
            .send()
            .await
            .expect("get /api/status")
            .json()
            .await
            .expect("parse /api/status");
        assert_eq!(st_json["protocolVersion"], 3);
        assert_eq!(st_json["targetDir"], settings.default_download_dir);
        #[cfg(windows)]
        {
            assert!(st_json["totalBytes"].as_u64().unwrap_or(0) > 0);
            assert!(st_json["freeBytes"].as_u64().unwrap_or(0) > 0);
        }

        // 2. Auth and 405 enforcement on /api/diff and /api/upload
        let diff_unauth = client
            .post(format!("{base}/api/diff"))
            .json(&serde_json::json!({ "files": [] }))
            .send()
            .await
            .expect("unauth diff");
        assert_eq!(diff_unauth.status().as_u16(), 401);

        let upload_unauth = client
            .put(format!("{base}/api/upload"))
            .header(PC_LAN_REL_HEADER, "Test/01.flac")
            .body(vec![1u8; 16])
            .send()
            .await
            .expect("unauth upload");
        assert_eq!(upload_unauth.status().as_u16(), 401);

        let diff_405 = client
            .get(format!("{base}/api/diff"))
            .header(PC_LAN_PIN_HEADER, &status.pin)
            .send()
            .await
            .expect("get /api/diff 405");
        assert_eq!(diff_405.status().as_u16(), 405);

        let upload_405 = client
            .get(format!("{base}/api/upload"))
            .header(PC_LAN_PIN_HEADER, &status.pin)
            .send()
            .await
            .expect("get /api/upload 405");
        assert_eq!(upload_405.status().as_u16(), 405);

        // 3. POST /api/diff computes missingAlbums, missingFiles, needUpload, invalidFiles, existingCount
        let mut track1_bytes = Vec::with_capacity(140_000);
        track1_bytes.extend_from_slice(b"fLaC");
        for i in 4..140_000usize {
            track1_bytes.push(((i * 17 + 9) % 256) as u8);
        }
        let mut track2_bytes = Vec::with_capacity(8_192);
        track2_bytes.extend_from_slice(b"fLaC");
        for i in 4..8_192usize {
            track2_bytes.push(((i * 29 + 3) % 256) as u8);
        }

        let diff_resp = client
            .post(format!("{base}/api/diff"))
            .header(PC_LAN_PIN_HEADER, &status.pin)
            .json(&serde_json::json!({
                "albums": [album_rel_dir, "Bill Evans - Waltz for Debby"],
                "files": [
                    { "rel": format!("{album_rel_dir}/00_existing.flac"), "size": existing_bytes.len() },
                    { "rel": format!("{album_rel_dir}/01 So What.flac"), "size": track1_bytes.len() },
                    { "path": format!("{album_rel_dir}/02 Freddie Freeloader.flac"), "sizeBytes": track2_bytes.len() },
                    { "relativePath": "../escape.flac", "size": 10 },
                    { "rel": format!("{album_rel_dir}/bad.exe"), "size": 10 }
                ]
            }))
            .send()
            .await
            .expect("post /api/diff");
        assert_eq!(diff_resp.status().as_u16(), 200);
        let diff_json: Value = diff_resp.json().await.expect("parse /api/diff");
        assert_eq!(diff_json["ok"], true);
        assert_eq!(diff_json["existingCount"], 1);
        assert_eq!(diff_json["targetDir"], settings.default_download_dir);
        assert_eq!(
            diff_json["missingAlbums"],
            serde_json::json!(["Bill Evans - Waltz for Debby"])
        );
        let expected_missing = serde_json::json!([
            format!("{album_rel_dir}/01 So What.flac"),
            format!("{album_rel_dir}/02 Freddie Freeloader.flac")
        ]);
        assert_eq!(diff_json["missingFiles"], expected_missing);
        assert_eq!(diff_json["needUpload"], expected_missing);
        let invalid = diff_json["invalidFiles"].as_array().expect("invalidFiles array");
        assert_eq!(invalid.len(), 2);

        // Also verify bare Vec<String> payload format
        let bare_diff: Value = client
            .post(format!("{base}/api/diff"))
            .header(PC_LAN_PIN_HEADER, &status.pin)
            .json(&vec![
                format!("{album_rel_dir}/00_existing.flac"),
                format!("{album_rel_dir}/01 So What.flac"),
            ])
            .send()
            .await
            .expect("bare diff")
            .json()
            .await
            .expect("bare diff json");
        assert_eq!(bare_diff["existingCount"], 1);
        assert_eq!(
            bare_diff["missingFiles"],
            serde_json::json!([format!("{album_rel_dir}/01 So What.flac")])
        );

        // 4. Two sequential PUT /api/upload calls into the same album folder:
        //    Upload #1 uses Content-Length + URL-encoded X-HiRes-Rel header (> 128 KiB multi-chunk)
        let rel1 = format!("{album_rel_dir}/01 So What.flac");
        let encoded_rel1 = urlencoding::encode(&rel1).into_owned();
        let up1_resp = client
            .put(format!("{base}/api/upload"))
            .header(PC_LAN_PIN_HEADER, &status.pin)
            .header(PC_LAN_REL_HEADER, encoded_rel1)
            .body(track1_bytes.clone())
            .send()
            .await
            .expect("put upload #1");
        assert_eq!(up1_resp.status().as_u16(), 200);
        let up1_json: Value = up1_resp.json().await.expect("upload #1 json");
        assert_eq!(up1_json["ok"], true);
        assert_eq!(up1_json["rel"], rel1);
        assert_eq!(up1_json["bytesWritten"], track1_bytes.len() as u64);

        //    Upload #2 uses Transfer-Encoding: chunked + ?rel= query param right away (within 120ms debounce)
        let rel2 = format!("{album_rel_dir}/02 Freddie Freeloader.flac");
        let encoded_rel2 = urlencoding::encode(&rel2).into_owned();
        let chunks2: Vec<Result<Vec<u8>, std::io::Error>> = track2_bytes
            .chunks(2048)
            .map(|c| Ok(c.to_vec()))
            .collect();
        let up2_resp = client
            .put(format!("{base}/api/upload?rel={encoded_rel2}"))
            .header(PC_LAN_PIN_HEADER, &status.pin)
            .body(reqwest::Body::wrap_stream(futures_util::stream::iter(chunks2)))
            .send()
            .await
            .expect("put upload #2 chunked");
        assert_eq!(up2_resp.status().as_u16(), 200);
        let up2_json: Value = up2_resp.json().await.expect("upload #2 json");
        assert_eq!(up2_json["ok"], true);
        assert_eq!(up2_json["rel"], rel2);
        assert_eq!(up2_json["bytesWritten"], track2_bytes.len() as u64);

        // 5. Verify bit-exact files on disk and ZERO leftover `.syncpart` files
        assert_eq!(
            std::fs::read(album_disk_dir.join("01 So What.flac")).expect("read track1"),
            track1_bytes
        );
        assert_eq!(
            std::fs::read(album_disk_dir.join("02 Freddie Freeloader.flac")).expect("read track2"),
            track2_bytes
        );
        for entry in walkdir::WalkDir::new(tmp.path()).into_iter().flatten() {
            let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
            assert!(
                !name.ends_with(".syncpart"),
                "no leftover .syncpart allowed, found: {}",
                entry.path().display()
            );
        }

        // 6. Verify debounced `scan_imported_album_dir` fires ONCE for the album directory
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while tokio::time::Instant::now() < deadline {
            if !bridge.scanned_album_dirs().is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        // Sleep past another full debounce window to confirm no duplicate scan fires
        tokio::time::sleep(Duration::from_millis(350)).await;
        let scanned = bridge.scanned_album_dirs();
        assert_eq!(
            scanned.len(),
            1,
            "debounced scan_imported_album_dir must fire exactly ONCE (got: {scanned:?})"
        );
        assert_eq!(scanned[0], album_disk_dir);

        // 7. Re-diff reports all 3 files existing and zero missing
        let post_diff: Value = client
            .post(format!("{base}/api/diff"))
            .header(PC_LAN_PIN_HEADER, &status.pin)
            .json(&serde_json::json!({
                "files": [
                    { "rel": format!("{album_rel_dir}/00_existing.flac"), "size": existing_bytes.len() },
                    { "rel": rel1, "size": track1_bytes.len() },
                    { "rel": rel2, "size": track2_bytes.len() }
                ]
            }))
            .send()
            .await
            .expect("post re-diff")
            .json()
            .await
            .expect("post re-diff json");
        assert_eq!(post_diff["existingCount"], 3);
        assert!(post_diff["missingFiles"].as_array().expect("missing").is_empty());

        server.stop().await;
    }

    #[tokio::test]
    async fn api_reverse_upload_blocks_traversal_junk_bad_ext_and_returns_507_on_low_disk() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let db = Database::new_in_memory().expect("in-memory db");
        let mut settings = crate::models::AppSettings::default();
        settings.default_download_dir = tmp.path().to_string_lossy().into_owned();
        db.save_settings(&settings).expect("save download dir settings");

        let server = PcLanServer::new(db);
        let status = server.start_on_ports(0, 0).await.expect("start server");
        let base = format!("http://127.0.0.1:{}", status.http_port);
        let client = test_http_client();

        // 1. Traversal & system junk rejected with 400 Bad Request
        let bad_paths = [
            ("../escape.flac", "invalid_rel_path"),
            ("Album/../../escape.flac", "invalid_rel_path"),
            ("/abs/escape.flac", "invalid_rel_path"),
            ("C:/Windows/escape.flac", "invalid_rel_path"),
            ("Album/._junk.flac", "invalid_rel_path"),
            ("Album/.DS_Store", "invalid_rel_path"),
            ("Album/track.flac.syncpart", "invalid_rel_path"),
            ("Album/malware.exe", "unsupported_file_type"),
            ("Album/script.bat", "unsupported_file_type"),
        ];

        for (raw_rel, expected_err) in bad_paths {
            let encoded = urlencoding::encode(raw_rel).into_owned();
            let resp = client
                .put(format!("{base}/api/upload"))
                .header(PC_LAN_PIN_HEADER, &status.pin)
                .header(PC_LAN_REL_HEADER, encoded)
                .body(vec![0xABu8; 4096])
                .send()
                .await
                .unwrap_or_else(|e| panic!("PUT {raw_rel} failed at transport layer: {e}"));
            assert_eq!(
                resp.status().as_u16(),
                400,
                "expected 400 for {raw_rel}, got {}",
                resp.status()
            );
            let body: Value = resp.json().await.expect("parse 400 json");
            assert_eq!(
                body["error"], expected_err,
                "unexpected error code for {raw_rel}"
            );
        }

        // 2. Low-disk override -> /api/status reflects override & PUT /api/upload returns 507 with zero leftover .syncpart
        let low_free = 10 * 1024 * 1024; // 10 MiB < 64 MiB reserve
        server.set_test_free_space_override(Some(low_free));

        let st_low: Value = client
            .get(format!("{base}/api/status"))
            .header(PC_LAN_PIN_HEADER, &status.pin)
            .send()
            .await
            .expect("get status under low-disk override")
            .json()
            .await
            .expect("parse status json");
        assert_eq!(st_low["freeBytes"], low_free);

        let resp_507 = client
            .put(format!("{base}/api/upload"))
            .header(PC_LAN_PIN_HEADER, &status.pin)
            .header(
                PC_LAN_REL_HEADER,
                urlencoding::encode("Valid_Album/01_track.flac").into_owned(),
            )
            .body(vec![0x55u8; 32 * 1024])
            .send()
            .await
            .expect("put under low disk should receive 507 without TCP RST");
        assert_eq!(resp_507.status().as_u16(), 507);
        let body_507: Value = resp_507.json().await.expect("parse 507 json");
        assert_eq!(body_507["error"], "insufficient_storage");

        // Verify zero files and zero leftover `.syncpart` files exist on disk
        let disk_files: Vec<PathBuf> = walkdir::WalkDir::new(tmp.path())
            .into_iter()
            .flatten()
            .filter(|e| e.file_type().is_file())
            .map(|e| e.into_path())
            .collect();
        assert!(
            disk_files.is_empty(),
            "rejected & 507 uploads must leave zero files or .syncpart behind (found: {disk_files:?})"
        );

        server.stop().await;
    }

    #[tokio::test]
    async fn api_library_generation_cache_hits_under_5ms_and_invalidates_on_mutation() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let db = Database::new_in_memory().expect("in-memory db");
        let now = Utc::now().timestamp();

        const ALBUM_COUNT: usize = 500;
        const TRACKS_PER_ALBUM: usize = 5;
        const EXPECTED_TRACKS: u64 = (ALBUM_COUNT * TRACKS_PER_ALBUM) as u64;

        let mut first_album: Option<LocalAlbum> = None;
        for alb_idx in 0..ALBUM_COUNT {
            let album_id = format!("bench-alb-{alb_idx:04}");
            let album_dir = tmp.path().join(format!("Bench_Album_{alb_idx:04}"));
            let album = LocalAlbum {
                id: album_id.clone(),
                title: format!("Benchmark Album {alb_idx:04}"),
                artist: format!("Benchmark Ensemble {:02}", alb_idx % 25),
                format_badge: "FLAC 24bit/96kHz".to_string(),
                sample_rate: 96_000,
                bit_depth: 24,
                cover_path: None,
                cover_updated_at: 0,
                folder_path: album_dir.to_string_lossy().into_owned(),
                track_count: TRACKS_PER_ALBUM as u32,
                total_duration_secs: (TRACKS_PER_ALBUM as f64) * 240.0,
                is_favorite: false,
                added_at: now - (alb_idx as i64),
                ..Default::default()
            };
            db.upsert_local_album(&album).expect("upsert bench album");
            if alb_idx == 0 {
                first_album = Some(album);
            }

            let mut tracks = Vec::with_capacity(TRACKS_PER_ALBUM);
            for tr_idx in 1..=TRACKS_PER_ALBUM {
                let file_path = album_dir.join(format!("{tr_idx:02}_track.flac"));
                tracks.push(LocalTrack {
                    id: format!("bench-trk-{alb_idx:04}-{tr_idx:02}"),
                    album_id: album_id.clone(),
                    disc_no: 1,
                    track_no: tr_idx as u32,
                    title: format!("Movement {tr_idx:02}"),
                    artist: format!("Benchmark Ensemble {:02}", alb_idx % 25),
                    file_path: file_path.to_string_lossy().into_owned(),
                    cue_path: None,
                    start_secs: 0.0,
                    end_secs: None,
                    duration_secs: 240.0,
                    format: "FLAC".to_string(),
                    sample_rate: 96_000,
                    bit_depth: 24,
                    channels: 2,
                    bitrate_kbps: 2800,
                    is_favorite: false,
                    cover_path: None,
                    ..Default::default()
                });
            }
            db.replace_album_tracks(&album_id, &tracks)
                .expect("insert bench tracks");
        }

        let server = PcLanServer::new(db.clone());
        let status = server.start_on_ports(0, 0).await.expect("start server");
        assert_eq!(status.album_count, ALBUM_COUNT as u32);
        assert_eq!(status.track_count, EXPECTED_TRACKS as u32);

        let base = format!("http://127.0.0.1:{}", status.http_port);
        let client = test_http_client();

        // Fresh server start must hold an empty snapshot cache
        assert!(
            lookup_cached_library_snapshot(
                &server.library_snapshot_cache,
                db.library_generation(),
                server.server_library_gen.load(Ordering::Acquire),
            )
            .is_none(),
            "fresh server start must have an empty library snapshot cache"
        );

        // 1. Cold GET /api/library
        let cold_start = std::time::Instant::now();
        let cold_resp = client
            .get(format!("{base}/api/library"))
            .header(PC_LAN_PIN_HEADER, &status.pin)
            .send()
            .await
            .expect("cold GET /api/library");
        assert_eq!(cold_resp.status().as_u16(), 200);
        let cold_body = cold_resp.bytes().await.expect("cold body bytes");
        let cold_ms = cold_start.elapsed().as_secs_f64() * 1_000.0;

        let cold_json: Value = serde_json::from_slice(&cold_body).expect("parse cold library json");
        let cold_albums = cold_json["albums"].as_array().expect("cold albums array");
        assert_eq!(cold_albums.len(), ALBUM_COUNT);
        assert_eq!(cold_json["trackCount"].as_u64(), Some(EXPECTED_TRACKS));
        let cold_first = cold_albums
            .iter()
            .find(|a| a["id"] == "bench-alb-0000")
            .expect("bench-alb-0000 in cold response");
        assert_eq!(cold_first["title"], "Benchmark Album 0000");
        assert_eq!(cold_first["isFavorite"], false);

        // 2. Direct in-process cache lookup timing (< 1 ms)
        let lookup_start = std::time::Instant::now();
        let cached_arc = lookup_cached_library_snapshot(
            &server.library_snapshot_cache,
            db.library_generation(),
            server.server_library_gen.load(Ordering::Acquire),
        )
        .expect("library snapshot cache should be populated after cold GET");
        let lookup_elapsed = lookup_start.elapsed();
        assert_eq!(cached_arc.as_slice(), cold_body.as_ref());
        assert!(
            lookup_elapsed < Duration::from_millis(1),
            "in-process cache lookup should take < 1ms, got {:?}",
            lookup_elapsed
        );

        // 3. 5 warm cached GET /api/library requests -> byte-identical payload & fast response
        let mut warm_times_ms = Vec::with_capacity(5);
        for run in 0..5 {
            let warm_start = std::time::Instant::now();
            let warm_resp = client
                .get(format!("{base}/api/library"))
                .header(PC_LAN_PIN_HEADER, &status.pin)
                .send()
                .await
                .unwrap_or_else(|e| panic!("warm GET /api/library #{run} failed: {e}"));
            assert_eq!(warm_resp.status().as_u16(), 200);
            let warm_body = warm_resp.bytes().await.expect("warm body bytes");
            let elapsed_ms = warm_start.elapsed().as_secs_f64() * 1_000.0;
            assert_eq!(
                warm_body.as_ref(),
                cold_body.as_ref(),
                "warm cached GET /api/library #{run} must return byte-identical JSON"
            );
            warm_times_ms.push(elapsed_ms);
        }

        let warm_avg_ms = warm_times_ms.iter().sum::<f64>() / (warm_times_ms.len() as f64);
        let mut sorted_warm = warm_times_ms.clone();
        sorted_warm.sort_by(|a, b| a.total_cmp(b));
        let warm_median_ms = sorted_warm[sorted_warm.len() / 2];

        eprintln!(
            "[bench] GET /api/library ({ALBUM_COUNT} albums / {EXPECTED_TRACKS} tracks): cold={cold_ms:.2}ms, warm_median={warm_median_ms:.2}ms, warm_avg={warm_avg_ms:.2}ms, in_process_cache_lookup={:.3}ms",
            lookup_elapsed.as_secs_f64() * 1_000.0
        );

        assert!(
            warm_median_ms < 50.0,
            "warm cached GET /api/library median must stay well under 50ms in debug, got {warm_median_ms:.2}ms (cold={cold_ms:.2}ms)"
        );
        assert!(
            warm_median_ms < cold_ms || warm_median_ms <= 25.0,
            "warm cached GET /api/library ({warm_median_ms:.2}ms) must beat cold ({cold_ms:.2}ms) or stay <= 25ms"
        );

        // Verify HEAD /api/library on warm cache returns identical Content-Length and empty body
        let head_resp = client
            .head(format!("{base}/api/library"))
            .header(PC_LAN_PIN_HEADER, &status.pin)
            .send()
            .await
            .expect("HEAD /api/library");
        assert_eq!(head_resp.status().as_u16(), 200);
        assert_eq!(
            head_resp
                .headers()
                .get("content-length")
                .and_then(|v| v.to_str().ok()),
            Some(cold_body.len().to_string().as_str())
        );
        assert!(head_resp.bytes().await.expect("head body").is_empty());

        // 4. Direct DB mutation advances db.library_generation() -> automatic invalidation
        let gen_before_mutation = db.library_generation();
        let fav_now = db
            .toggle_album_favorite("bench-alb-0000")
            .expect("toggle favorite on bench-alb-0000");
        assert!(fav_now);
        let mut first_album = first_album.expect("first bench album captured");
        first_album.title = "Benchmark Album 0000 (Remastered)".to_string();
        db.upsert_local_album(&first_album)
            .expect("update title on bench-alb-0000");
        let gen_after_mutation = db.library_generation();
        assert!(
            gen_after_mutation > gen_before_mutation,
            "direct DB mutation must increment db.library_generation() ({gen_before_mutation} -> {gen_after_mutation})"
        );

        let after_mut_resp = client
            .get(format!("{base}/api/library"))
            .header(PC_LAN_PIN_HEADER, &status.pin)
            .send()
            .await
            .expect("GET /api/library after DB mutation");
        assert_eq!(after_mut_resp.status().as_u16(), 200);
        let after_mut_body = after_mut_resp.bytes().await.expect("after mutation body");
        assert_ne!(after_mut_body.as_ref(), cold_body.as_ref());
        let after_mut_json: Value =
            serde_json::from_slice(&after_mut_body).expect("parse mutated library json");
        let mutated_album = after_mut_json["albums"]
            .as_array()
            .expect("mutated albums array")
            .iter()
            .find(|a| a["id"] == "bench-alb-0000")
            .expect("bench-alb-0000 in post-mutation response");
        assert_eq!(mutated_album["isFavorite"], true);
        assert_eq!(mutated_album["title"], "Benchmark Album 0000 (Remastered)");

        // 5. Explicit server.invalidate_library_cache() advances server_gen & clears snapshot
        assert!(
            lookup_cached_library_snapshot(
                &server.library_snapshot_cache,
                db.library_generation(),
                server.server_library_gen.load(Ordering::Acquire),
            )
            .is_some(),
            "cache should be warm again after post-mutation GET /api/library"
        );
        let server_gen_before = server.server_library_gen.load(Ordering::Acquire);
        server.invalidate_library_cache();
        let server_gen_after = server.server_library_gen.load(Ordering::Acquire);
        assert!(server_gen_after > server_gen_before);
        assert!(
            server
                .library_snapshot_cache
                .read()
                .unwrap_or_else(|p| p.into_inner())
                .is_none(),
            "invalidate_library_cache() must clear cached snapshot bytes"
        );

        let post_inval_resp = client
            .get(format!("{base}/api/library"))
            .header(PC_LAN_PIN_HEADER, &status.pin)
            .send()
            .await
            .expect("GET /api/library after explicit invalidation");
        assert_eq!(post_inval_resp.status().as_u16(), 200);
        let post_inval_body = post_inval_resp.bytes().await.expect("post invalidation body");
        assert_eq!(post_inval_body.as_ref(), after_mut_body.as_ref());
        assert!(
            lookup_cached_library_snapshot(
                &server.library_snapshot_cache,
                db.library_generation(),
                server.server_library_gen.load(Ordering::Acquire),
            )
            .is_some(),
            "cache should repopulate under new server_gen after GET /api/library"
        );

        server.stop().await;
    }

    #[tokio::test]
    async fn api_album_on_10000_probe_rows_uses_targeted_sizes_and_cached_playlists() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let db = Database::new_in_memory().expect("in-memory db");
        let now = Utc::now().timestamp();

        let album_dir = tmp.path().join("Target_HiRes_Album");
        let album_id = "alb-probe-target".to_string();
        let expected_sizes: [u64; 5] = [
            42_111_001,
            53_222_002,
            64_333_003,
            75_444_004,
            86_555_005,
        ];
        let expected_total_bytes: u64 = expected_sizes.iter().sum();

        let album = LocalAlbum {
            id: album_id.clone(),
            title: "Targeted Probe Suite".to_string(),
            artist: "Chamber Reference".to_string(),
            format_badge: "FLAC 24bit/96kHz".to_string(),
            sample_rate: 96_000,
            bit_depth: 24,
            cover_path: None,
            cover_updated_at: 0,
            folder_path: album_dir.to_string_lossy().into_owned(),
            track_count: expected_sizes.len() as u32,
            total_duration_secs: (expected_sizes.len() as f64) * 210.0,
            is_favorite: false,
            added_at: now,
            ..Default::default()
        };
        db.upsert_local_album(&album).expect("upsert target album");

        let mut target_tracks = Vec::with_capacity(expected_sizes.len());
        let mut target_track_ids = Vec::with_capacity(expected_sizes.len());
        for (idx, _sz) in expected_sizes.iter().enumerate() {
            let track_no = (idx + 1) as u32;
            let track_id = format!("trk-probe-target-{track_no:02}");
            // Files are intentionally NOT created on disk so sizes must come from SQLite probe cache.
            let file_path = album_dir.join(format!("{track_no:02}_Movement.flac"));
            target_track_ids.push(track_id.clone());
            target_tracks.push(LocalTrack {
                id: track_id,
                album_id: album_id.clone(),
                disc_no: 1,
                track_no,
                title: format!("Movement {track_no:02}"),
                artist: "Chamber Reference".to_string(),
                file_path: file_path.to_string_lossy().into_owned(),
                cue_path: None,
                start_secs: 0.0,
                end_secs: None,
                duration_secs: 210.0,
                format: "FLAC".to_string(),
                sample_rate: 96_000,
                bit_depth: 24,
                channels: 2,
                bitrate_kbps: 2950,
                is_favorite: false,
                cover_path: None,
                ..Default::default()
            });
        }
        db.replace_album_tracks(&album_id, &target_tracks)
            .expect("insert target album tracks");

        // Seed 10,000 rows in `local_file_probe_cache`, each with ~1.8 KB realistic `meta_json`.
        const TOTAL_PROBE_ROWS: usize = 10_000;
        let padding = "x".repeat(1700);
        let meta_json = format!(
            r#"{{"title":"Bench Track","artist":"Bench Artist","album":"Bench Album","format":"FLAC","sampleRate":96000,"bitDepth":24,"padding":"{padding}"}}"#
        );
        assert!(
            meta_json.len() >= 1750,
            "expected ~1.8 KB meta_json, got {} bytes",
            meta_json.len()
        );

        let mut probe_entries: Vec<(String, u64, i64, String)> =
            Vec::with_capacity(TOTAL_PROBE_ROWS);
        for (idx, tr) in target_tracks.iter().enumerate() {
            let db_key = if idx == expected_sizes.len() - 1 {
                // Store last track under normalized lowercase forward-slash key to exercise fallback.
                normalize_slashes(&tr.file_path)
                    .trim_end_matches('/')
                    .to_lowercase()
            } else {
                tr.file_path.clone()
            };
            probe_entries.push((db_key, expected_sizes[idx], now, meta_json.clone()));
        }
        for i in expected_sizes.len()..TOTAL_PROBE_ROWS {
            probe_entries.push((
                format!("d:/bulk_library/album_{:04}/track_{:02}.flac", i / 10, i % 10),
                10_000_000 + (i as u64) * 1024,
                now,
                meta_json.clone(),
            ));
        }
        assert_eq!(probe_entries.len(), TOTAL_PROBE_ROWS);
        db.upsert_local_probe_cache_batch(&probe_entries)
            .expect("seed 10000 probe cache rows");

        let playlist = db
            .create_playlist("Audiophile Reference")
            .expect("create playlist");
        db.add_tracks_to_playlist_batch(&playlist.id, &target_track_ids)
            .expect("add target tracks to playlist");

        let server = PcLanServer::new(db.clone());
        let status = server.start_on_ports(0, 0).await.expect("start server");
        let base = format!("http://127.0.0.1:{}", status.http_port);
        let client = test_http_client();

        assert!(
            lookup_cached_library_snapshot(
                &server.playlists_snapshot_cache,
                db.library_generation(),
                server.server_library_gen.load(Ordering::Acquire),
            )
            .is_none(),
            "fresh server start must have an empty playlists snapshot cache"
        );

        // 1. Benchmark GET /api/album?id=... against 10,000 probe rows (targeted IN-query only)
        let album_start = std::time::Instant::now();
        let album_resp = client
            .get(format!("{base}/api/album?id={album_id}"))
            .header(PC_LAN_PIN_HEADER, &status.pin)
            .send()
            .await
            .expect("GET /api/album");
        assert_eq!(album_resp.status().as_u16(), 200);
        let album_json: Value = album_resp.json().await.expect("parse album detail json");
        let album_ms = album_start.elapsed().as_secs_f64() * 1_000.0;

        let tracks_arr = album_json["tracks"].as_array().expect("album tracks array");
        assert_eq!(tracks_arr.len(), expected_sizes.len());
        for (idx, expected_sz) in expected_sizes.iter().enumerate() {
            assert_eq!(
                tracks_arr[idx]["sizeBytes"].as_u64(),
                Some(*expected_sz),
                "track #{idx} must return exact targeted probe sizeBytes"
            );
        }
        assert_eq!(
            album_json["album"]["totalBytes"].as_u64(),
            Some(expected_total_bytes)
        );
        eprintln!(
            "[bench] GET /api/album ({TOTAL_PROBE_ROWS} probe rows, {} album tracks): {album_ms:.2}ms",
            expected_sizes.len()
        );

        // 2. Cold GET /api/playlists
        let cold_pl_start = std::time::Instant::now();
        let cold_pl_resp = client
            .get(format!("{base}/api/playlists"))
            .header(PC_LAN_PIN_HEADER, &status.pin)
            .send()
            .await
            .expect("cold GET /api/playlists");
        assert_eq!(cold_pl_resp.status().as_u16(), 200);
        let cold_pl_body = cold_pl_resp.bytes().await.expect("cold playlists body");
        let cold_pl_ms = cold_pl_start.elapsed().as_secs_f64() * 1_000.0;

        let cold_pl_json: Value =
            serde_json::from_slice(&cold_pl_body).expect("parse cold playlists json");
        assert_eq!(cold_pl_json["ok"], true);
        let cold_pls = cold_pl_json["playlists"]
            .as_array()
            .expect("playlists array");
        assert_eq!(cold_pls.len(), 1);
        assert_eq!(cold_pls[0]["name"], "Audiophile Reference");
        let cold_pl_tracks = cold_pls[0]["tracks"]
            .as_array()
            .expect("playlist tracks array");
        assert_eq!(cold_pl_tracks.len(), expected_sizes.len());
        for (idx, expected_sz) in expected_sizes.iter().enumerate() {
            assert_eq!(
                cold_pl_tracks[idx]["sizeBytes"].as_u64(),
                Some(*expected_sz),
                "playlist track #{idx} must return exact probe sizeBytes"
            );
        }

        // 3. Direct in-process playlists snapshot cache lookup (< 1 ms)
        let lookup_start = std::time::Instant::now();
        let cached_pl_arc = lookup_cached_library_snapshot(
            &server.playlists_snapshot_cache,
            db.library_generation(),
            server.server_library_gen.load(Ordering::Acquire),
        )
        .expect("playlists snapshot cache must be populated after cold GET");
        let lookup_elapsed = lookup_start.elapsed();
        assert_eq!(cached_pl_arc.as_slice(), cold_pl_body.as_ref());
        assert!(
            lookup_elapsed < Duration::from_millis(1),
            "in-process playlists cache lookup should take < 1ms, got {:?}",
            lookup_elapsed
        );

        // 4. Warm cached GET /api/playlists requests -> byte-identical & < 15 ms
        let mut warm_pl_times_ms = Vec::with_capacity(5);
        for run in 0..5 {
            let warm_start = std::time::Instant::now();
            let warm_resp = client
                .get(format!("{base}/api/playlists"))
                .header(PC_LAN_PIN_HEADER, &status.pin)
                .send()
                .await
                .unwrap_or_else(|e| panic!("warm GET /api/playlists #{run} failed: {e}"));
            assert_eq!(warm_resp.status().as_u16(), 200);
            let warm_body = warm_resp.bytes().await.expect("warm playlists body");
            let elapsed_ms = warm_start.elapsed().as_secs_f64() * 1_000.0;
            assert_eq!(
                warm_body.as_ref(),
                cold_pl_body.as_ref(),
                "warm cached GET /api/playlists #{run} must return byte-identical JSON"
            );
            warm_pl_times_ms.push(elapsed_ms);
        }

        let warm_avg_ms =
            warm_pl_times_ms.iter().sum::<f64>() / (warm_pl_times_ms.len() as f64);
        let mut sorted_warm = warm_pl_times_ms.clone();
        sorted_warm.sort_by(|a, b| a.total_cmp(b));
        let warm_median_ms = sorted_warm[sorted_warm.len() / 2];

        eprintln!(
            "[bench] GET /api/playlists ({TOTAL_PROBE_ROWS} probe rows): cold={cold_pl_ms:.2}ms, warm_median={warm_median_ms:.2}ms, warm_avg={warm_avg_ms:.2}ms, in_process_cache_lookup={:.3}ms",
            lookup_elapsed.as_secs_f64() * 1_000.0
        );
        assert!(
            warm_median_ms < 15.0,
            "warm cached GET /api/playlists median must stay under 15ms, got {warm_median_ms:.2}ms (cold={cold_pl_ms:.2}ms)"
        );

        // Verify HEAD /api/playlists on warm cache returns identical Content-Length and empty body
        let head_resp = client
            .head(format!("{base}/api/playlists"))
            .header(PC_LAN_PIN_HEADER, &status.pin)
            .send()
            .await
            .expect("HEAD /api/playlists");
        assert_eq!(head_resp.status().as_u16(), 200);
        assert_eq!(
            head_resp
                .headers()
                .get("content-length")
                .and_then(|v| v.to_str().ok()),
            Some(cold_pl_body.len().to_string().as_str())
        );
        assert!(head_resp.bytes().await.expect("head body").is_empty());

        // 5. Mutate playlist -> immediate generation invalidation
        let gen_before = db.library_generation();
        let renamed = db
            .rename_playlist(&playlist.id, "Audiophile Reference (v2)")
            .expect("rename playlist");
        assert_eq!(renamed.name, "Audiophile Reference (v2)");
        let gen_after = db.library_generation();
        assert!(
            gen_after > gen_before,
            "playlist mutation must increment db.library_generation() ({gen_before} -> {gen_after})"
        );
        assert!(
            lookup_cached_library_snapshot(
                &server.playlists_snapshot_cache,
                gen_after,
                server.server_library_gen.load(Ordering::Acquire),
            )
            .is_none(),
            "playlist mutation must immediately invalidate cached playlists snapshot"
        );

        let post_mut_resp = client
            .get(format!("{base}/api/playlists"))
            .header(PC_LAN_PIN_HEADER, &status.pin)
            .send()
            .await
            .expect("GET /api/playlists after mutation");
        assert_eq!(post_mut_resp.status().as_u16(), 200);
        let post_mut_body = post_mut_resp.bytes().await.expect("post mutation body");
        assert_ne!(post_mut_body.as_ref(), cold_pl_body.as_ref());
        let post_mut_json: Value =
            serde_json::from_slice(&post_mut_body).expect("parse mutated playlists json");
        assert_eq!(
            post_mut_json["playlists"][0]["name"],
            "Audiophile Reference (v2)"
        );

        // 6. Explicit server.invalidate_library_cache() clears playlists_snapshot_cache as well
        assert!(
            lookup_cached_library_snapshot(
                &server.playlists_snapshot_cache,
                db.library_generation(),
                server.server_library_gen.load(Ordering::Acquire),
            )
            .is_some(),
            "playlists snapshot cache should repopulate after post-mutation GET"
        );
        server.invalidate_library_cache();
        assert!(
            server
                .playlists_snapshot_cache
                .read()
                .unwrap_or_else(|p| p.into_inner())
                .is_none(),
            "invalidate_library_cache() must clear cached playlists snapshot"
        );

        server.stop().await;
    }

    #[tokio::test]
    async fn lan_server_rejects_newlineless_oversized_line_without_oom() {
        // 1. Direct bounded-reader unit assertion: 128 KiB of 'A' without '\n' fails at 16 KiB cap
        //    with AppError::SecurityViolation and zero bytes pushed into the target String.
        let pair_listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind loopback test listener");
        let pair_addr = pair_listener.local_addr().expect("pair local addr");
        let mut client_half = TcpStream::connect(pair_addr)
            .await
            .expect("connect loopback pair");
        let (server_half, _) = pair_listener.accept().await.expect("accept loopback pair");

        let writer_task = tokio::spawn(async move {
            let flood = vec![b'A'; 128 * 1024];
            let _ = client_half.write_all(&flood).await;
            // Hold write half open without FIN/newline to prove reader does not wait for EOF.
            tokio::time::sleep(Duration::from_secs(2)).await;
        });

        let mut bounded_reader = BufReader::with_capacity(8 * 1024, server_half);
        let mut line_buf = String::new();
        let bounded_start = std::time::Instant::now();
        let bounded_res = read_bounded_line_with_timeout(
            &mut bounded_reader,
            &mut line_buf,
            Duration::from_secs(2),
            MAX_REQUEST_LINE_BYTES,
        )
        .await;
        assert!(
            matches!(bounded_res, Err(AppError::SecurityViolation(_))),
            "expected SecurityViolation for 128 KiB newlineless line, got {bounded_res:?}"
        );
        assert!(
            line_buf.is_empty() && line_buf.capacity() == 0,
            "bounded line reader must not allocate or populate target String past 16 KiB"
        );
        assert!(
            bounded_start.elapsed() < Duration::from_secs(1),
            "bounded line reader must reject immediately without waiting for timeout"
        );
        drop(bounded_reader);
        writer_task.abort();

        // 2. Live PcLanServer raw TCP attack: send 128 KiB of 'A' with NO '\n' (and no FIN)
        //    and assert the server closes/rejects promptly while staying healthy for GET /api/status.
        let db = Database::new_in_memory().expect("in-memory db");
        let server = PcLanServer::new(db);
        let status = server.start_on_ports(0, 0).await.expect("start server");
        let base = format!("http://127.0.0.1:{}", status.http_port);

        let mut raw_stream = TcpStream::connect(("127.0.0.1", status.http_port))
            .await
            .expect("connect raw TCP to live server");
        let oversized = vec![b'A'; 128 * 1024];
        let attack_start = std::time::Instant::now();

        let write_outcome =
            tokio::time::timeout(Duration::from_secs(2), raw_stream.write_all(&oversized))
                .await
                .expect("raw write of 128 KiB must not hang");
        if write_outcome.is_ok() {
            let mut resp_buf = [0u8; 512];
            let read_outcome = tokio::time::timeout(
                Duration::from_secs(2),
                raw_stream.read(&mut resp_buf),
            )
            .await
            .expect("server must close/reject newlineless 128 KiB line promptly without hitting 30s idle timeout");
            match read_outcome {
                Ok(0) | Err(_) => {}
                Ok(n) => {
                    let text = String::from_utf8_lossy(&resp_buf[..n]);
                    assert!(
                        text.starts_with("HTTP/1.1 4"),
                        "unexpected non-4xx response for oversized newlineless line: {text}"
                    );
                }
            }
        }
        let reject_elapsed = attack_start.elapsed();
        assert!(
            reject_elapsed < Duration::from_secs(2),
            "live server must reject 128 KiB newlineless flood promptly, took {:?}",
            reject_elapsed
        );
        drop(raw_stream);

        // 3. Verify the live server remains completely healthy for a valid subsequent GET /api/status
        let client = test_http_client();
        let status_resp = client
            .get(format!("{base}/api/status"))
            .header(PC_LAN_PIN_HEADER, &status.pin)
            .send()
            .await
            .expect("subsequent GET /api/status after oversized line attack");
        assert_eq!(status_resp.status().as_u16(), 200);
        let status_json: Value = status_resp.json().await.expect("parse status json");
        assert_eq!(status_json["httpPort"], status.http_port);
        assert_eq!(status_json["protocolVersion"], PC_LAN_PROTOCOL_VERSION);

        server.stop().await;
    }
}
