//! Lightweight Tokio TCP HTTP/1.1 LAN Wi-Fi Diff-Sync & Web Drag-and-Drop receiver (`0.0.0.0:28920`).
//!
//! Endpoints:
//! - `GET /` (and `GET /index.html`): serves embedded dark-graphite HTML5 drag-and-drop folder uploader.
//! - `GET /api/status`: requires 4-digit pairing PIN (`X-HiRes-Pin` / `?pin=`), returns live
//!   [`LanSyncStatus`] + `lastClientIp` + `statvfs` free space telemetry as JSON.
//! - `POST /api/diff`: requires pairing PIN, accepts `{ "albums": [...], "files": [...] }` (or JSON
//!   string array of album paths) and returns missing album folders / relative file paths not yet
//!   present on the DAP (skipping junk/disallowed extensions).
//! - `PUT /api/upload?rel=<safe_path>`: requires pairing PIN, enforces extension allowlist,
//!   zip-slip & junk (`._*`, `.url`) rejection, `statvfs` free-space guard, and 30s idle connection
//!   timeout; streams lossless files (64 KiB buffer, zero RAM bloat, supports both `Content-Length`
//!   and `Transfer-Encoding: chunked` + `Expect: 100-continue`) atomically into
//!   `<target_music_dir>/<rel>`, records the peer TCP client IP (`last_client_ip`), debounces
//!   `on_album_received` per `album_dir` (`1.2s` quiet window or immediate flush on album directory
//!   switch / server stop), and emits `"library:lan-imported"` so Kotlin refreshes the library.

use std::collections::{HashMap, HashSet};
use std::io::SeekFrom;
use std::net::{IpAddr, SocketAddr, UdpSocket};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tokio::fs::{self, File};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncSeekExt, AsyncWriteExt, BufReader, BufWriter};
use tokio::net::{TcpListener, TcpStream, UdpSocket as TokioUdpSocket};
use tokio::sync::{watch, Semaphore};
use tracing::{info, warn};
use walkdir::WalkDir;

use crate::audio::decoder::{AudioDecoder, DecoderOpenOptions};
use crate::db::Database;
use crate::ecosystem::dual_storage;
use crate::error::{AppError, AppResult};
use crate::models::{emit_event, EventSink, LanSyncStatus, LocalAlbum, LocalTrack};

pub const DEFAULT_LAN_SYNC_PORT: u16 = 28920;

/// UDP zero-config LAN discovery port active ONLY while [`LanSyncServer`] is running.
pub const DEFAULT_LAN_DISCOVERY_UDP_PORT: u16 = 28921;

/// Unauthenticated UDP discovery request magic sent by Windows desktop `HiResDesk`.
pub const DISCOVER_PROBE_MAGIC: &str = "HIRESDESK_DISCOVER_V1";

/// Unauthenticated UDP discovery reply magic returned by Android DAP (NEVER contains `pairingPin`).
pub const DISCOVER_REPLY_MAGIC: &str = "HIRESDESK_DAP_V1";

/// Wireless Direct protocol version (`v8` ensures bidirectional desktop/DAP parity on
/// `/api/booklet` (`booklets` + `files`, `ripper` + `toolHint`), `/api/lyrics` (`timeSecs` + `timeMs`),
/// and `DAP -> PC` reverse lossless archival over `POST /api/diff` + `PUT /api/upload`).
pub const LAN_PROTOCOL_VERSION: u32 = 8;

/// Event topic emitted whenever a remote peer hands off playback (`POST /api/handoff`).
pub const PLAYBACK_HANDOFF_RECEIVED_EVENT: &str = "playback:handoff-received";

/// Event topic emitted whenever `POST /api/playlists/sync` creates or updates local playlists.
pub const LIBRARY_PLAYLISTS_SYNCED_EVENT: &str = "library:playlists-synced";

/// Event topic emitted whenever `POST /api/favorites/sync` merges favorite tracks/albums from a LAN peer.
pub const LIBRARY_FAVORITES_SYNCED_EVENT: &str = "library:favorites-synced";

/// Default quiet-window debounce (`1.2s`) before triggering `on_album_received` + `"library:lan-imported"`
/// for an uploaded album folder (eliminating 20 redundant scans on a 20-track album).
pub const DEFAULT_ALBUM_SCAN_DEBOUNCE_MS: u64 = 1200;

/// Event topic emitted whenever a LAN-uploaded album batch completes its debounce window (or switches albums).
pub const LIBRARY_LAN_IMPORTED_EVENT: &str = "library:lan-imported";

/// HTTP header carrying the 4-digit pairing PIN for LAN sync API requests.
pub const LAN_PIN_HEADER: &str = "X-HiRes-Pin";

/// HTTP header carrying a URI-encoded relative upload path (`PUT /api/upload`) so deep CJK paths
/// never hit request-line URL length limits.
pub const LAN_REL_HEADER: &str = "X-HiRes-Rel";

/// Default idle read/write timeout per HTTP connection (`30s`).
pub const DEFAULT_IDLE_TIMEOUT_SECS: u64 = 30;

/// Minimum free storage reserve kept intact by the `statvfs` free-space guard (`64 MiB`).
pub const MIN_FREE_SPACE_RESERVE_BYTES: u64 = 64 * 1024 * 1024;

/// Embedded self-contained dark-graphite HTML5 drag-and-drop folder uploader served at `GET /`.
pub const LAN_WEB_UI_HTML: &str = include_str!("lan_web_ui.html");

/// Audio, cover, cue, booklet, and sidecar metadata file extensions permitted for LAN upload.
pub const ALLOWED_UPLOAD_EXTENSIONS: &[&str] = &[
    "flac", "wav", "wave", "dsf", "dff", "iso", "aif", "aiff", "ape", "wv", "m4a", "alac", "mp3",
    "aac", "ogg", "opus", "cue", "lrc", "txt", "log", "pdf", "jpg", "jpeg", "png", "webp", "bmp",
];

const MAX_REQUEST_LINE_BYTES: usize = 16 * 1024;
const MAX_HEADER_BYTES: usize = 64 * 1024;
const MAX_HEADER_COUNT: usize = 128;
const MAX_CHUNK_LINE_BYTES: usize = 256;
const MAX_DIFF_BODY_BYTES: usize = 4 * 1024 * 1024;
const STREAM_BUF_BYTES: usize = 64 * 1024;
/// Maximum concurrent HTTP connections handled simultaneously on 4GB RAM DAPs.
const MAX_CONCURRENT_HTTP_CONNECTIONS: usize = 16;
/// Maximum total accepted TCP tasks (active + queued waiting for a connection permit).
const MAX_ACCEPTED_HTTP_TASKS: usize = 48;
/// Maximum concurrent fast-reject tasks sending 503 when `MAX_ACCEPTED_HTTP_TASKS` is saturated.
const MAX_CONCURRENT_BUSY_REJECTS: usize = 8;
/// Maximum concurrent streaming file uploads writing to exFAT MicroSD (`2 * 192 KiB < 512 KiB` RAM).
const MAX_CONCURRENT_UPLOAD_STREAMS: usize = 2;
const STATUS_EMIT_INTERVAL: Duration = Duration::from_millis(200);
const IDLE_CONNECTION_TIMEOUT: Duration = Duration::from_secs(DEFAULT_IDLE_TIMEOUT_SECS);
const REQUEST_HEAD_TOTAL_TIMEOUT: Duration = Duration::from_secs(15);
const CONN_PERMIT_ACQUIRE_TIMEOUT: Duration = Duration::from_secs(10);
const UPLOAD_PERMIT_ACQUIRE_TIMEOUT: Duration = Duration::from_secs(60);
const CHUNKED_SPACE_CHECK_INTERVAL_BYTES: u64 = 4 * 1024 * 1024;
const SWEEP_SYNCPART_MAX_DEPTH: usize = 8;
const SWEEP_SYNCPART_ENTRY_BUDGET: usize = 100_000;

/// Configure accepted LAN TCP sockets with `TCP_NODELAY` plus OS-level keepalive &
/// `TCP_USER_TIMEOUT` (Linux/Android) so dead Wi-Fi peers or half-open sockets reclaim quickly.
fn configure_accepted_lan_socket(stream: &TcpStream) {
    let _ = stream.set_nodelay(true);
    #[cfg(unix)]
    {
        use std::os::unix::io::AsRawFd;
        let fd = stream.as_raw_fd();
        let enable: libc::c_int = 1;
        // SAFETY: `fd` is a valid live TCP socket owned by `stream`, and `enable` is a valid c_int.
        unsafe {
            let _ = libc::setsockopt(
                fd,
                libc::SOL_SOCKET,
                libc::SO_KEEPALIVE,
                (&enable as *const libc::c_int).cast::<libc::c_void>(),
                std::mem::size_of::<libc::c_int>() as libc::socklen_t,
            );
        }
        #[cfg(any(target_os = "linux", target_os = "android"))]
        {
            const TCP_USER_TIMEOUT_OPT: libc::c_int = 18;
            let keepidle: libc::c_int = 15;
            let keepintvl: libc::c_int = 5;
            let keepcnt: libc::c_int = 3;
            let user_timeout_ms: libc::c_int = 30_000;
            // SAFETY: `fd` is a valid live TCP socket and each option points to a stack c_int.
            unsafe {
                let _ = libc::setsockopt(
                    fd,
                    libc::IPPROTO_TCP,
                    libc::TCP_KEEPIDLE,
                    (&keepidle as *const libc::c_int).cast::<libc::c_void>(),
                    std::mem::size_of::<libc::c_int>() as libc::socklen_t,
                );
                let _ = libc::setsockopt(
                    fd,
                    libc::IPPROTO_TCP,
                    libc::TCP_KEEPINTVL,
                    (&keepintvl as *const libc::c_int).cast::<libc::c_void>(),
                    std::mem::size_of::<libc::c_int>() as libc::socklen_t,
                );
                let _ = libc::setsockopt(
                    fd,
                    libc::IPPROTO_TCP,
                    libc::TCP_KEEPCNT,
                    (&keepcnt as *const libc::c_int).cast::<libc::c_void>(),
                    std::mem::size_of::<libc::c_int>() as libc::socklen_t,
                );
                let _ = libc::setsockopt(
                    fd,
                    libc::IPPROTO_TCP,
                    TCP_USER_TIMEOUT_OPT,
                    (&user_timeout_ms as *const libc::c_int).cast::<libc::c_void>(),
                    std::mem::size_of::<libc::c_int>() as libc::socklen_t,
                );
            }
        }
    }
}

pub type AutoScanCallback = Arc<dyn Fn(PathBuf) + Send + Sync + 'static>;

/// Single file entry in `POST /api/diff`, accepting either a legacy bare relative path string
/// (`"Artist/Album/01.flac"`) or a size-aware object (`{ "rel": "Artist/Album/01.flac", "size": 12345 }`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum LanDiffFileEntry {
    PathOnly(String),
    WithSize {
        rel: String,
        #[serde(default)]
        size: Option<u64>,
    },
}

impl LanDiffFileEntry {
    pub fn rel(&self) -> &str {
        match self {
            Self::PathOnly(s) => s.as_str(),
            Self::WithSize { rel, .. } => rel.as_str(),
        }
    }

    pub fn expected_size(&self) -> Option<u64> {
        match self {
            Self::PathOnly(_) => None,
            Self::WithSize { size, .. } => *size,
        }
    }
}

impl From<String> for LanDiffFileEntry {
    fn from(s: String) -> Self {
        Self::PathOnly(s)
    }
}

impl From<&str> for LanDiffFileEntry {
    fn from(s: &str) -> Self {
        Self::PathOnly(s.to_string())
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LanDiffRequest {
    #[serde(default)]
    pub albums: Vec<String>,
    #[serde(default)]
    pub files: Vec<LanDiffFileEntry>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LanDiffResponse {
    pub missing_albums: Vec<String>,
    pub missing_files: Vec<String>,
    #[serde(default)]
    pub invalid_files: Vec<String>,
    pub existing_count: u32,
    pub target_dir: String,
}

/// Event payload emitted on [`LIBRARY_LAN_IMPORTED_EVENT`] (`"library:lan-imported"`) once a
/// debounced album upload settles or switches to the next album folder.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LanAlbumImportedEvent {
    pub album_dir: String,
    pub track_count: u32,
    pub client_ip: Option<String>,
}

/// Extended status snapshot bundling [`LanSyncStatus`] with the captured peer TCP client IP
/// and active 4-digit pairing PIN (for local DAP UI display).
///
/// Note for `@w19-rust-hub`: [`LanSyncServer::status_json`] and all `"lan:sync-status"` events
/// automatically inject `"lastClientIp"` and `"pairingPin"` into the serialized JSON object
/// without duplicate keys whether or not `models::LanSyncStatus` declares those fields.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LanSyncStatusSnapshot {
    pub status: LanSyncStatus,
    pub last_client_ip: Option<String>,
    #[serde(default)]
    pub pairing_pin: Option<String>,
}

/// Generate a CSPRNG-backed 4-digit zero-padded pairing PIN using `uuid::Uuid::new_v4()`.
pub fn generate_pairing_pin() -> String {
    let bytes = *uuid::Uuid::new_v4().as_bytes();
    let num = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) % 10_000;
    format!("{num:04}")
}

/// Constant-time comparison for pairing PIN verification.
fn verify_pin_constant_time(expected: &str, candidate: &str) -> bool {
    let a = expected.trim().as_bytes();
    let b = candidate.trim().as_bytes();
    if a.len() != 4 || b.len() != 4 {
        return false;
    }
    let mut diff = 0u8;
    for i in 0..4 {
        diff |= a[i] ^ b[i];
    }
    diff == 0
}

/// Normalize peer socket address into a clean IP string (unwrapping dual-stack `::ffff:a.b.c.d` to IPv4).
fn normalize_peer_ip(peer: SocketAddr) -> String {
    match peer.ip() {
        IpAddr::V4(v4) => v4.to_string(),
        IpAddr::V6(v6) => v6
            .to_ipv4_mapped()
            .map(|v4| v4.to_string())
            .unwrap_or_else(|| v6.to_string()),
    }
}

fn build_lan_status_json(
    status: &LanSyncStatus,
    last_client_ip: &Option<String>,
    pairing_pin: Option<&str>,
) -> serde_json::Value {
    let mut val = serde_json::to_value(status).unwrap_or_else(|_| serde_json::json!({}));
    if let Some(obj) = val.as_object_mut() {
        obj.insert(
            "lastClientIp".to_string(),
            serde_json::to_value(last_client_ip).unwrap_or(serde_json::Value::Null),
        );
        if let Some(pin) = pairing_pin {
            obj.insert("pairingPin".to_string(), serde_json::json!(pin));
        }
    }
    val
}

fn emit_lan_sync_status(
    sink: &dyn EventSink,
    status: &LanSyncStatus,
    last_client_ip: &Option<String>,
    pairing_pin: Option<&str>,
) {
    let payload = build_lan_status_json(status, last_client_ip, pairing_pin);
    if let Ok(json) = serde_json::to_string(&payload) {
        sink.emit_json("lan:sync-status", &json);
    }
}

/// Return true if `segment` is macOS AppleDouble (`._*`) or OS junk metadata.
pub fn is_junk_segment_name(segment: &str) -> bool {
    let lower = segment.trim().to_ascii_lowercase();
    lower.starts_with("._")
        || matches!(
            lower.as_str(),
            ".ds_store" | "thumbs.db" | "desktop.ini" | "__macosx"
        )
        || lower.ends_with(".url")
        || lower.ends_with(".lnk")
        || lower.ends_with(".syncpart")
}

/// Return true if `path` has an extension in [`ALLOWED_UPLOAD_EXTENSIONS`] and is not a junk file.
pub fn is_allowed_upload_path(path: &Path) -> bool {
    let Some(file_name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    if is_junk_segment_name(file_name) {
        return false;
    }
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    let lower_ext = ext.to_ascii_lowercase();
    ALLOWED_UPLOAD_EXTENSIONS.contains(&lower_ext.as_str())
}

/// Replace FAT/exFAT-forbidden filename characters with `_` deterministically so
/// `/api/diff` and `/api/upload` always map titles such as `"Mahler: Symphony No. 5"` identically.
fn sanitize_exfat_segment(segment: &str) -> String {
    let mut out = String::with_capacity(segment.len());
    for ch in segment.chars() {
        match ch {
            ':' | '?' | '*' | '"' | '<' | '>' | '|' => out.push('_'),
            _ => out.push(ch),
        }
    }
    out
}

/// Strictly sanitize an already-decoded raw relative path (used directly by `POST /api/diff`
/// without running `urlencoding::decode`, and invoked after URL-decoding by `PUT /api/upload`).
///
/// Rejects path traversal (`..`), absolute / drive-rooted paths, control characters, and OS junk
/// names while mapping FAT/exFAT-forbidden characters (`:`, `?`, `*`, `"`, `<`, `>`, `|`) to `_`.
pub fn sanitize_raw_relative_sync_path(raw: &str) -> AppResult<PathBuf> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(AppError::SecurityViolation("上传路径不能为空".to_string()));
    }
    if trimmed.contains('\0') || trimmed.chars().any(|c| c.is_control()) {
        return Err(AppError::SecurityViolation(
            "上传路径包含非法控制字符".to_string(),
        ));
    }

    let unified = trimmed.replace('\\', "/");
    if unified.starts_with('/') || unified.starts_with("//") {
        return Err(AppError::SecurityViolation(format!(
            "拒绝绝对路径上传: {trimmed}"
        )));
    }
    // Reject Windows drive-letter prefixes such as `C:\...` or `C:/...` even on Unix targets,
    // without falsely rejecting album titles like `A: Live`.
    if unified.len() >= 2
        && unified.as_bytes()[0].is_ascii_alphabetic()
        && unified.as_bytes()[1] == b':'
        && (unified.len() == 2 || unified.as_bytes()[2] == b'/')
    {
        return Err(AppError::SecurityViolation(format!(
            "拒绝带盘符的绝对路径: {trimmed}"
        )));
    }

    let mut clean = PathBuf::new();
    for segment in unified.split('/') {
        if segment.is_empty() {
            continue;
        }
        if segment == "." || segment == ".." {
            return Err(AppError::SecurityViolation(format!(
                "检测到路径穿越攻击 (zip-slip): {trimmed}"
            )));
        }
        if is_junk_segment_name(segment) {
            return Err(AppError::SecurityViolation(format!(
                "拒绝系统垃圾或不支持的文件名: {segment}"
            )));
        }
        let safe_seg = sanitize_exfat_segment(segment);
        if safe_seg.is_empty() || safe_seg == "." || safe_seg == ".." || is_junk_segment_name(&safe_seg) {
            return Err(AppError::SecurityViolation(format!(
                "规范化后的路径段非法: {segment}"
            )));
        }
        clean.push(&safe_seg);
    }

    if clean.as_os_str().is_empty() {
        return Err(AppError::SecurityViolation(
            "规范化后的上传路径为空".to_string(),
        ));
    }

    // Double-check every path component via `std::path::Component`
    for comp in clean.components() {
        if !matches!(comp, Component::Normal(_)) {
            return Err(AppError::SecurityViolation(format!(
                "非法路径组件: {trimmed}"
            )));
        }
    }

    Ok(clean)
}

/// URL-decode a query/header relative path (`PUT /api/upload`) and apply the exact same
/// raw path & exFAT sanitization used by `POST /api/diff`.
pub fn sanitize_relative_sync_path(raw: &str) -> AppResult<PathBuf> {
    let decoded = urlencoding::decode(raw.trim())
        .map_err(|e| AppError::SecurityViolation(format!("无效的路径 URL 编码: {e}")))?;
    sanitize_raw_relative_sync_path(&decoded)
}

fn is_album_sidecar_subdir(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    matches!(
        name.trim().to_ascii_lowercase().as_str(),
        "artwork" | "scans" | "scan" | "booklet" | "covers" | "cover"
    )
}

/// Resolve `scan_dir` to the leaf album or multi-disc boxset directory (parent of tracks, or
/// parent of `CD1`/`Disc 1`/sidecar artwork subfolders) instead of top-level `Artist/`.
/// Never walks all the way up to `target_root` when a disc folder sits directly at depth 1.
fn resolve_leaf_album_scan_dir(target_root: &Path, rel_path: &Path) -> (PathBuf, String) {
    let Some(mut rel_dir) = rel_path.parent().filter(|p| !p.as_os_str().is_empty()) else {
        return (target_root.to_path_buf(), String::new());
    };

    for _ in 0..2 {
        let Some(parent_rel) = rel_dir.parent().filter(|p| !p.as_os_str().is_empty()) else {
            break;
        };
        if crate::audio::scanner::is_disc_subfolder(rel_dir) || is_album_sidecar_subdir(rel_dir) {
            rel_dir = parent_rel;
        } else {
            break;
        }
    }

    let scan_dir = target_root.join(rel_dir);
    let album_key = normalize_rel_lookup_key(&rel_dir.to_string_lossy());
    (scan_dir, album_key)
}

fn is_sweep_skipped_system_dir(name: &str) -> bool {
    matches!(
        name.trim().to_ascii_lowercase().as_str(),
        "android"
            | "dcim"
            | "pictures"
            | "movies"
            | "alarms"
            | "notifications"
            | "ringtones"
            | "lost.dir"
            | "system volume information"
            | "$recycle.bin"
            | ".thumbnails"
    )
}

/// Sweep orphaned `*.syncpart` partial upload files inside `target_root` left behind by prior
/// interrupted sessions, skipping any currently active upload temp path in `active_tmp_paths`.
fn sweep_stale_syncpart_files(
    target_root: &Path,
    active_tmp_paths: &Arc<Mutex<HashSet<String>>>,
) -> usize {
    if !target_root.is_dir() {
        return 0;
    }
    let mut removed = 0usize;
    let mut visited = 0usize;
    let mut it = WalkDir::new(target_root)
        .follow_links(false)
        .max_depth(SWEEP_SYNCPART_MAX_DEPTH)
        .into_iter();

    while let Some(entry_res) = it.next() {
        visited += 1;
        if visited > SWEEP_SYNCPART_ENTRY_BUDGET {
            break;
        }
        let Ok(entry) = entry_res else {
            continue;
        };
        if entry.depth() == 0 {
            continue;
        }
        let Some(name) = entry.file_name().to_str() else {
            continue;
        };
        if entry.file_type().is_dir() {
            if is_sweep_skipped_system_dir(name) {
                it.skip_current_dir();
            }
            continue;
        }
        if entry.file_type().is_file() && name.to_ascii_lowercase().ends_with(".syncpart") {
            let key = normalize_rel_lookup_key(&entry.path().to_string_lossy());
            let is_active = active_tmp_paths
                .lock()
                .map(|g| g.contains(&key))
                .unwrap_or(false);
            if !is_active && std::fs::remove_file(entry.path()).is_ok() {
                removed += 1;
            }
        }
    }
    if removed > 0 {
        info!(
            "Swept {removed} stale .syncpart file(s) from '{}'",
            target_root.display()
        );
    }
    removed
}

/// Verify on disk that no component of `rel_path` under `target_root` traverses a symbolic link
/// and that the deepest existing ancestor resolves strictly inside `target_root`.
pub fn verify_no_symlink_escape(target_root: &Path, rel_path: &Path) -> AppResult<()> {
    if let Ok(root_meta) = std::fs::symlink_metadata(target_root) {
        if root_meta.file_type().is_symlink() {
            return Err(AppError::SecurityViolation(
                "同步目标根目录不允许为符号链接".to_string(),
            ));
        }
    }

    let canon_root = std::fs::canonicalize(target_root).map_err(|e| {
        AppError::Io(format!(
            "无法校验同步目标根目录 '{}': {e}",
            target_root.display()
        ))
    })?;

    let mut cur = target_root.to_path_buf();
    let mut deepest_existing = target_root.to_path_buf();
    for comp in rel_path.components() {
        let Component::Normal(seg) = comp else {
            return Err(AppError::SecurityViolation(format!(
                "非法路径组件: {}",
                rel_path.display()
            )));
        };
        cur.push(seg);
        if let Ok(meta) = std::fs::symlink_metadata(&cur) {
            if meta.file_type().is_symlink() {
                return Err(AppError::SecurityViolation(format!(
                    "拒绝符号链接路径越界 (symlink escape): {}",
                    rel_path.display()
                )));
            }
            deepest_existing = cur.clone();
        }
    }

    let canon_deepest = std::fs::canonicalize(&deepest_existing).map_err(|e| {
        AppError::SecurityViolation(format!(
            "无法校验上传目标父目录 '{}': {e}",
            deepest_existing.display()
        ))
    })?;
    if !canon_deepest.starts_with(&canon_root) {
        return Err(AppError::SecurityViolation(format!(
            "检测到目录越界 (escaped target_root): {}",
            rel_path.display()
        )));
    }

    Ok(())
}

/// RAII cleanup guard ensuring that if an HTTP upload connection drops, times out, errors,
/// or is aborted mid-stream, its `.syncpart` temporary file is deleted from disk, removed
/// from `active_tmp_paths`, and `debouncer.on_upload_failed` is invoked exactly once.
struct UploadCleanupGuard {
    active_set: Arc<Mutex<HashSet<String>>>,
    key: String,
    tmp_path: PathBuf,
    debouncer: Arc<AlbumImportDebouncer>,
    scan_dir: PathBuf,
    debouncer_settled: bool,
    committed: bool,
}

impl UploadCleanupGuard {
    fn track(
        active_set: Arc<Mutex<HashSet<String>>>,
        tmp_path: PathBuf,
        debouncer: Arc<AlbumImportDebouncer>,
        scan_dir: PathBuf,
    ) -> Self {
        let key = normalize_rel_lookup_key(&tmp_path.to_string_lossy());
        if let Ok(mut g) = active_set.lock() {
            g.insert(key.clone());
        }
        Self {
            active_set,
            key,
            tmp_path,
            debouncer,
            scan_dir,
            debouncer_settled: false,
            committed: false,
        }
    }

    fn mark_failed_now(&mut self) {
        if !self.debouncer_settled {
            self.debouncer.on_upload_failed(&self.scan_dir);
            self.debouncer_settled = true;
        }
    }

    fn commit(&mut self) {
        self.committed = true;
        self.debouncer_settled = true;
    }
}

impl Drop for UploadCleanupGuard {
    fn drop(&mut self) {
        if !self.committed {
            if !self.debouncer_settled {
                self.debouncer.on_upload_failed(&self.scan_dir);
                self.debouncer_settled = true;
            }
            let _ = std::fs::remove_file(&self.tmp_path);
        }
        if let Ok(mut g) = self.active_set.lock() {
            g.remove(&self.key);
        }
    }
}

/// Detect the device's active LAN IPv4 address without sending any network packets.
pub fn detect_local_ipv4() -> Option<String> {
    let socket = UdpSocket::bind("0.0.0.0:0").ok()?;
    if socket.connect("192.168.1.1:80").is_err() {
        socket.connect("8.8.8.8:80").ok()?;
    }
    let ip = socket.local_addr().ok()?.ip();
    if ip.is_ipv4() && !ip.is_loopback() && !ip.is_unspecified() {
        Some(ip.to_string())
    } else {
        None
    }
}

// ============================================================================
// Per-Album Debouncer (1.2s Quiet Window + Immediate Switch / Stop Flush)
// ============================================================================

#[derive(Debug, Clone)]
struct ReadyAlbumFlush {
    scan_dir: PathBuf,
    track_count: u32,
    client_ip: Option<String>,
}

struct PendingAlbumState {
    scan_dir: PathBuf,
    track_count: u32,
    in_flight: usize,
    client_ip: Option<String>,
    generation: u64,
}

#[derive(Default)]
struct DebouncerInner {
    next_gen: u64,
    pending_by_dir: HashMap<String, PendingAlbumState>,
}

struct AlbumImportDebouncer {
    inner: Mutex<DebouncerInner>,
    debounce_duration: Duration,
    sink: Arc<dyn EventSink>,
    callback: Option<AutoScanCallback>,
}

impl AlbumImportDebouncer {
    fn new(
        debounce_duration: Duration,
        sink: Arc<dyn EventSink>,
        callback: Option<AutoScanCallback>,
    ) -> Arc<Self> {
        Arc::new(Self {
            inner: Mutex::new(DebouncerInner::default()),
            debounce_duration,
            sink,
            callback,
        })
    }

    /// Notify debouncer that a new track upload has started for `scan_dir`.
    /// If any *other* `album_dir` has completed tracks waiting idle (`in_flight == 0`) in its
    /// debounce window, flushes those previous idle album(s) immediately while keeping any
    /// concurrently in-flight album entries intact!
    fn on_upload_begin(self: &Arc<Self>, scan_dir: &Path, client_ip: &str) {
        let dir_key = normalize_rel_lookup_key(&scan_dir.to_string_lossy());
        let mut flush_prev: Vec<ReadyAlbumFlush> = Vec::new();

        {
            let mut guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
            guard.next_gen = guard.next_gen.wrapping_add(1);
            let gen = guard.next_gen;

            let idle_other_keys: Vec<String> = guard
                .pending_by_dir
                .iter()
                .filter(|(k, p)| **k != dir_key && p.in_flight == 0 && p.track_count > 0)
                .map(|(k, _)| k.clone())
                .collect();

            for k in idle_other_keys {
                if let Some(old) = guard.pending_by_dir.remove(&k) {
                    flush_prev.push(ReadyAlbumFlush {
                        scan_dir: old.scan_dir,
                        track_count: old.track_count,
                        client_ip: old.client_ip,
                    });
                }
            }

            let entry = guard
                .pending_by_dir
                .entry(dir_key)
                .or_insert_with(|| PendingAlbumState {
                    scan_dir: scan_dir.to_path_buf(),
                    track_count: 0,
                    in_flight: 0,
                    client_ip: Some(client_ip.to_string()),
                    generation: gen,
                });
            entry.in_flight = entry.in_flight.saturating_add(1);
            entry.client_ip = Some(client_ip.to_string());
            entry.generation = gen;
        }

        for ready in flush_prev {
            self.spawn_immediate_flush(ready);
        }
    }

    /// Notify debouncer that an in-flight upload failed so `in_flight` never leaks.
    fn on_upload_failed(self: &Arc<Self>, scan_dir: &Path) {
        let dir_key = normalize_rel_lookup_key(&scan_dir.to_string_lossy());
        let mut schedule: Option<(String, u64)> = None;

        {
            let mut guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
            guard.next_gen = guard.next_gen.wrapping_add(1);
            let gen = guard.next_gen;

            let mut clear_key = false;
            if let Some(p) = guard.pending_by_dir.get_mut(&dir_key) {
                p.in_flight = p.in_flight.saturating_sub(1);
                p.generation = gen;
                if p.in_flight == 0 {
                    if p.track_count > 0 {
                        schedule = Some((dir_key.clone(), gen));
                    } else {
                        clear_key = true;
                    }
                }
            }
            if clear_key {
                guard.pending_by_dir.remove(&dir_key);
            }
        }

        if let Some((key, gen)) = schedule {
            self.spawn_debounce_timer(key, gen);
        }
    }

    /// Notify debouncer that a track upload succeeded for `scan_dir`, starting (or resetting)
    /// the `1.2s` quiet-window timer once no other upload to `scan_dir` is in flight.
    fn on_upload_succeeded(self: &Arc<Self>, scan_dir: PathBuf, client_ip: String) {
        let dir_key = normalize_rel_lookup_key(&scan_dir.to_string_lossy());
        let mut schedule: Option<(String, u64)> = None;

        {
            let mut guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
            guard.next_gen = guard.next_gen.wrapping_add(1);
            let gen = guard.next_gen;

            let entry = guard
                .pending_by_dir
                .entry(dir_key.clone())
                .or_insert_with(|| PendingAlbumState {
                    scan_dir,
                    track_count: 0,
                    in_flight: 0,
                    client_ip: Some(client_ip.clone()),
                    generation: gen,
                });
            entry.in_flight = entry.in_flight.saturating_sub(1);
            entry.track_count = entry.track_count.saturating_add(1);
            entry.client_ip = Some(client_ip);
            entry.generation = gen;
            if entry.in_flight == 0 {
                schedule = Some((dir_key, gen));
            }
        }

        if let Some((key, gen)) = schedule {
            self.spawn_debounce_timer(key, gen);
        }
    }

    fn spawn_debounce_timer(self: &Arc<Self>, dir_key: String, expected_gen: u64) {
        let this = Arc::clone(self);
        let delay = self.debounce_duration;
        tokio::spawn(async move {
            tokio::time::sleep(delay).await;
            let ready = {
                let mut guard = this.inner.lock().unwrap_or_else(|p| p.into_inner());
                let should_take = guard
                    .pending_by_dir
                    .get(&dir_key)
                    .map(|p| p.generation == expected_gen && p.in_flight == 0 && p.track_count > 0)
                    .unwrap_or(false);
                if should_take {
                    guard.pending_by_dir.remove(&dir_key).map(|p| ReadyAlbumFlush {
                        scan_dir: p.scan_dir,
                        track_count: p.track_count,
                        client_ip: p.client_ip,
                    })
                } else {
                    None
                }
            };
            if let Some(item) = ready {
                this.execute_flush_async(item).await;
            }
        });
    }

    fn spawn_immediate_flush(self: &Arc<Self>, ready: ReadyAlbumFlush) {
        let this = Arc::clone(self);
        tokio::spawn(async move {
            this.execute_flush_async(ready).await;
        });
    }

    async fn execute_flush_async(&self, ready: ReadyAlbumFlush) {
        if let Some(ref cb) = self.callback {
            let cb_clone = Arc::clone(cb);
            let dir_for_cb = ready.scan_dir.clone();
            let _ = tokio::task::spawn_blocking(move || {
                cb_clone(dir_for_cb);
            })
            .await;
        }
        let evt = LanAlbumImportedEvent {
            album_dir: ready.scan_dir.to_string_lossy().into_owned(),
            track_count: ready.track_count,
            client_ip: ready.client_ip,
        };
        emit_event(self.sink.as_ref(), LIBRARY_LAN_IMPORTED_EVENT, &evt);
    }

    /// Synchronously flush all pending completed uploads (called during `LanSyncServer::stop`).
    fn flush_now_sync(&self) {
        let ready_items: Vec<ReadyAlbumFlush> = {
            let mut guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
            guard.next_gen = guard.next_gen.wrapping_add(1);
            guard
                .pending_by_dir
                .drain()
                .filter_map(|(_, p)| {
                    if p.track_count > 0 {
                        Some(ReadyAlbumFlush {
                            scan_dir: p.scan_dir,
                            track_count: p.track_count,
                            client_ip: p.client_ip,
                        })
                    } else {
                        None
                    }
                })
                .collect()
        };

        for item in ready_items {
            if let Some(ref cb) = self.callback {
                cb(item.scan_dir.clone());
            }
            let evt = LanAlbumImportedEvent {
                album_dir: item.scan_dir.to_string_lossy().into_owned(),
                track_count: item.track_count,
                client_ip: item.client_ip,
            };
            emit_event(self.sink.as_ref(), LIBRARY_LAN_IMPORTED_EVENT, &evt);
        }
    }
}

// ============================================================================
// LanSyncServer
// ============================================================================

struct CachedLanManifest {
    library_gen: u64,
    target_root: PathBuf,
    device_name: String,
    device_id: String,
    album_items: Vec<serde_json::Value>,
    playlist_items: Vec<serde_json::Value>,
    total_tracks: u32,
}

struct CachedLanPlaylists {
    library_gen: u64,
    target_root: PathBuf,
    items: Vec<serde_json::Value>,
}

struct SyncMetrics {
    status: LanSyncStatus,
    last_client_ip: Option<String>,
    pairing_pin: String,
    device_name: String,
    device_id: String,
    discovery_udp_port: Option<u16>,
    seen_album_dirs: HashSet<String>,
    window_start: Instant,
    window_bytes: u64,
    manifest_cache: Option<CachedLanManifest>,
    playlists_cache: Option<CachedLanPlaylists>,
}

struct ActiveLanHandle {
    shutdown_tx: watch::Sender<bool>,
    task: tokio::task::JoinHandle<()>,
    udp_task: Option<tokio::task::JoinHandle<()>>,
    debouncer: Arc<AlbumImportDebouncer>,
}

const fn default_handoff_disc_one() -> u32 {
    1
}

const fn default_handoff_auto_play() -> bool {
    true
}

/// Wire track descriptor shared by `GET /api/now-playing`, `POST /api/handoff`, and `GET /api/playlists`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HandoffTrackWire {
    #[serde(default, alias = "trackId", alias = "track_id")]
    pub id: String,
    #[serde(default, alias = "album_id")]
    pub album_id: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub artist: String,
    #[serde(default)]
    pub album: String,
    #[serde(default, alias = "track_no")]
    pub track_no: u32,
    #[serde(default = "default_handoff_disc_one", alias = "disc_no")]
    pub disc_no: u32,
    #[serde(default, alias = "relative_path", alias = "path")]
    pub relative_path: String,
    #[serde(default, alias = "file_name")]
    pub file_name: String,
    #[serde(default)]
    pub format: String,
    #[serde(default, alias = "sample_rate")]
    pub sample_rate: u32,
    #[serde(default, alias = "bit_depth")]
    pub bit_depth: u16,
    #[serde(default, alias = "duration_secs")]
    pub duration_secs: f64,
    #[serde(default, alias = "size_bytes")]
    pub size_bytes: u64,
    #[serde(default, alias = "stream_url")]
    pub stream_url: String,
    #[serde(default, alias = "cover_url")]
    pub cover_url: Option<String>,
}

/// Live playback state snapshot served by `GET /api/now-playing` for cross-device HiRes Handoff & Remote.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NowPlayingWireSnapshot {
    pub ok: bool,
    pub is_playing: bool,
    pub position_secs: f64,
    #[serde(default, alias = "duration_secs")]
    pub duration_secs: f64,
    pub loop_mode: String,
    #[serde(default, alias = "queue_index")]
    pub queue_index: usize,
    #[serde(default, alias = "device_name")]
    pub device_name: String,
    #[serde(default, alias = "output_device")]
    pub output_device: String,
    #[serde(default, alias = "bit_perfect")]
    pub bit_perfect: bool,
    #[serde(default, alias = "signal_summary")]
    pub signal_summary: String,
    #[serde(default, alias = "cover_url")]
    pub cover_url: Option<String>,
    #[serde(default, alias = "volume_scalar")]
    pub volume_scalar: Option<f64>,
    #[serde(default, alias = "volume_locked_bit_perfect")]
    pub volume_locked_bit_perfect: bool,
    #[serde(default, alias = "current_track")]
    pub current_track: Option<HandoffTrackWire>,
    #[serde(default)]
    pub queue: Vec<HandoffTrackWire>,
}

/// Remote transport control command accepted by `POST /api/transport` (v6 HiRes Remote).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LanTransportCommandWire {
    #[serde(default)]
    pub action: String,
    #[serde(default, alias = "position_secs")]
    pub position_secs: Option<f64>,
    #[serde(default, alias = "queue_index")]
    pub queue_index: Option<usize>,
    #[serde(default, alias = "loop_mode")]
    pub loop_mode: Option<String>,
    #[serde(default, alias = "album_id")]
    pub album_id: Option<String>,
    #[serde(default, alias = "track_id")]
    pub track_id: Option<String>,
    #[serde(default, alias = "start_index")]
    pub start_index: Option<usize>,
}

/// Incoming cross-device playback handoff payload accepted by `POST /api/handoff`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HandoffRequestWire {
    #[serde(default, alias = "position_secs")]
    pub position_secs: f64,
    #[serde(default = "default_handoff_auto_play", alias = "auto_play")]
    pub auto_play: bool,
    #[serde(default, alias = "loop_mode")]
    pub loop_mode: Option<String>,
    #[serde(default, alias = "queue_index")]
    pub queue_index: Option<usize>,
    #[serde(default, alias = "source_base_url")]
    pub source_base_url: Option<String>,
    #[serde(default, alias = "source_pin")]
    pub source_pin: Option<String>,
    #[serde(default, alias = "current_track")]
    pub current_track: Option<HandoffTrackWire>,
    #[serde(default)]
    pub queue: Vec<HandoffTrackWire>,
}

/// Playback handoff & remote transport bridge injected by `AppCore` into `LanSyncServer` so `:28920`
/// can read live playback state (`GET /api/now-playing`), execute incoming handoffs (`POST /api/handoff`),
/// and process v6 HiRes Remote transport commands (`POST /api/transport`).
pub trait LanHandoffBridge: Send + Sync {
    fn snapshot_now_playing(&self, target_root: &Path, device_name: &str) -> NowPlayingWireSnapshot;
    fn receive_handoff(
        &self,
        req: HandoffRequestWire,
        target_root: &Path,
    ) -> AppResult<serde_json::Value>;
    fn pause_for_handoff(&self) -> AppResult<()>;
    fn execute_transport(
        &self,
        cmd: LanTransportCommandWire,
        target_root: &Path,
        device_name: &str,
    ) -> AppResult<NowPlayingWireSnapshot>;
}

/// Thread-safe manager for the LAN Gigabit Wi-Fi Diff-Sync HTTP/1.1 receiver + UDP `:28921` discovery.
pub struct LanSyncServer {
    sink: Arc<dyn EventSink>,
    db: Mutex<Option<Database>>,
    handoff_bridge: Mutex<Option<Arc<dyn LanHandoffBridge>>>,
    metrics: Arc<Mutex<SyncMetrics>>,
    active: Mutex<Option<ActiveLanHandle>>,
    scan_debounce: Duration,
}

impl LanSyncServer {
    pub fn new(sink: Arc<dyn EventSink>) -> Self {
        Self::with_scan_debounce(
            sink,
            Duration::from_millis(DEFAULT_ALBUM_SCAN_DEBOUNCE_MS),
        )
    }

    /// Construct a `LanSyncServer` with a custom per-album auto-scan debounce interval.
    pub fn with_scan_debounce(sink: Arc<dyn EventSink>, scan_debounce: Duration) -> Self {
        let default_device_id = format!("dap-{}", &uuid::Uuid::new_v4().simple().to_string()[..16]);
        Self {
            sink,
            db: Mutex::new(None),
            handoff_bridge: Mutex::new(None),
            metrics: Arc::new(Mutex::new(SyncMetrics {
                status: LanSyncStatus::default(),
                last_client_ip: None,
                pairing_pin: generate_pairing_pin(),
                device_name: "HiResDesk DAP".to_string(),
                device_id: default_device_id,
                discovery_udp_port: None,
                seen_album_dirs: HashSet::new(),
                window_start: Instant::now(),
                window_bytes: 0,
                manifest_cache: None,
                playlists_cache: None,
            })),
            active: Mutex::new(None),
            scan_debounce,
        }
    }

    /// Attach the local SQLite database powering `GET /api/library` and `POST /api/playlists/sync`.
    pub fn set_database(&self, db: Database) {
        let mut guard = self.db.lock().unwrap_or_else(|p| p.into_inner());
        *guard = Some(db);
        if let Ok(mut m) = self.metrics.lock() {
            m.manifest_cache = None;
            m.playlists_cache = None;
        }
    }

    /// Attach the cross-device playback handoff bridge powering `GET /api/now-playing` and `POST /api/handoff`.
    pub fn set_handoff_bridge(&self, bridge: Arc<dyn LanHandoffBridge>) {
        let mut guard = self
            .handoff_bridge
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        *guard = Some(bridge);
    }

    /// Configure the advertised LAN discovery device name (e.g. `"FiiO M21"`) and stable anonymous device ID.
    pub fn set_device_identity(&self, device_name: Option<&str>, device_id: Option<&str>) {
        let mut m = self.metrics.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(name) = device_name.map(str::trim).filter(|s| !s.is_empty()) {
            m.device_name = name.to_string();
        }
        if let Some(id) = device_id.map(str::trim).filter(|s| !s.is_empty()) {
            m.device_id = id.to_string();
        }
    }

    /// Return the currently bound UDP discovery port while the server is running (`28921` in production).
    pub fn discovery_udp_port(&self) -> Option<u16> {
        self.metrics
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .discovery_udp_port
    }

    pub fn status(&self) -> LanSyncStatus {
        self.metrics
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .status
            .clone()
    }

    /// Return the peer TCP client IP captured from the most recent LAN sync upload/diff client.
    pub fn last_client_ip(&self) -> Option<String> {
        self.metrics
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .last_client_ip
            .clone()
    }

    /// Return the active 4-digit pairing PIN required for `/api/*` requests.
    pub fn pairing_pin(&self) -> String {
        self.metrics
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .pairing_pin
            .clone()
    }

    /// Rotate and return a fresh 4-digit pairing PIN, broadcasting updated status immediately.
    pub fn rotate_pairing_pin(&self) -> String {
        let next_pin = generate_pairing_pin();
        let (status, last_ip) = {
            let mut m = self.metrics.lock().unwrap_or_else(|p| p.into_inner());
            m.pairing_pin = next_pin.clone();
            (m.status.clone(), m.last_client_ip.clone())
        };
        emit_lan_sync_status(self.sink.as_ref(), &status, &last_ip, Some(&next_pin));
        next_pin
    }

    /// Return bundled [`LanSyncStatus`] + `last_client_ip` + active `pairing_pin`.
    pub fn status_snapshot(&self) -> LanSyncStatusSnapshot {
        let m = self.metrics.lock().unwrap_or_else(|p| p.into_inner());
        LanSyncStatusSnapshot {
            status: m.status.clone(),
            last_client_ip: m.last_client_ip.clone(),
            pairing_pin: Some(m.pairing_pin.clone()),
        }
    }

    /// Return [`LanSyncStatus`] serialized as a `camelCase` JSON object with `"lastClientIp"`
    /// and `"pairingPin"` injected for local DAP UI display (`http://<IP>:28920/  PIN: XXXX`).
    pub fn status_json(&self) -> serde_json::Value {
        let m = self.metrics.lock().unwrap_or_else(|p| p.into_inner());
        build_lan_status_json(&m.status, &m.last_client_ip, Some(&m.pairing_pin))
    }

    /// Flush any pending debounced album scan immediately.
    pub fn flush_pending_imports(&self) {
        let debouncer_opt = {
            let guard = self.active.lock().unwrap_or_else(|p| p.into_inner());
            guard.as_ref().map(|h| Arc::clone(&h.debouncer))
        };
        if let Some(debouncer) = debouncer_opt {
            debouncer.flush_now_sync();
        }
    }

    /// Start listening on `0.0.0.0:<port>` (pass `DEFAULT_LAN_SYNC_PORT` = `28920`, or `0` in tests)
    /// and bind the companion UDP zero-config discovery responder (`28921` in production, `0` when `port == 0`).
    #[allow(clippy::needless_update)]
    pub async fn start(
        &self,
        target_music_dir: PathBuf,
        port: u16,
        on_album_received: Option<AutoScanCallback>,
    ) -> AppResult<LanSyncStatus> {
        let udp_port = Some(if port == 0 {
            0
        } else {
            DEFAULT_LAN_DISCOVERY_UDP_PORT
        });
        self.start_with_discovery_port(target_music_dir, port, udp_port, on_album_received)
            .await
    }

    /// Start listening with an explicit optional UDP discovery port (`Some(28921)` / `Some(0)` / `None`).
    #[allow(clippy::needless_update)]
    pub async fn start_with_discovery_port(
        &self,
        target_music_dir: PathBuf,
        port: u16,
        discovery_udp_port: Option<u16>,
        on_album_received: Option<AutoScanCallback>,
    ) -> AppResult<LanSyncStatus> {
        if target_music_dir.as_os_str().is_empty() {
            return Err(AppError::InvalidInput(
                "局域网同步目标音乐目录不能为空".to_string(),
            ));
        }
        fs::create_dir_all(&target_music_dir).await.map_err(|e| {
            AppError::Io(format!(
                "无法创建同步目标目录 '{}': {e}",
                target_music_dir.display()
            ))
        })?;

        // Deterministically shut down and await any previous TCP/UDP tasks before rebinding.
        let prev_handle = {
            let mut active = self.active.lock().unwrap_or_else(|p| p.into_inner());
            active.take()
        };
        if let Some(h) = prev_handle {
            let _ = h.shutdown_tx.send(true);
            h.task.abort();
            if let Some(udp_h) = h.udp_task {
                udp_h.abort();
                let _ = tokio::time::timeout(Duration::from_millis(100), udp_h).await;
            }
            let _ = tokio::time::timeout(Duration::from_millis(100), h.task).await;
            h.debouncer.flush_now_sync();
        }

        let active_tmp_paths: Arc<Mutex<HashSet<String>>> = Arc::new(Mutex::new(HashSet::new()));
        {
            let sweep_root = target_music_dir.clone();
            let sweep_active = Arc::clone(&active_tmp_paths);
            let sweep_handle = tokio::task::spawn_blocking(move || {
                sweep_stale_syncpart_files(&sweep_root, &sweep_active)
            });
            // Wait briefly so normal folders finish sweeping deterministically before start()
            // returns, without stalling startup on huge 1TB MicroSD cards.
            let _ = tokio::time::timeout(Duration::from_millis(250), sweep_handle).await;
        }

        let bind_addr = format!("0.0.0.0:{port}");
        let listener = TcpListener::bind(&bind_addr)
            .await
            .map_err(|e| AppError::Network(format!("无法监听局域网同步端口 {bind_addr}: {e}")))?;
        let actual_addr: SocketAddr = listener
            .local_addr()
            .map_err(|e| AppError::Network(format!("获取监听地址失败: {e}")))?;
        let actual_port = actual_addr.port();

        let (udp_socket_opt, bound_udp_port) = if let Some(req_udp) = discovery_udp_port {
            let udp_bind = format!("0.0.0.0:{req_udp}");
            match TokioUdpSocket::bind(&udp_bind).await {
                Ok(sock) => {
                    let actual_udp = sock.local_addr().ok().map(|a| a.port());
                    (Some(sock), actual_udp)
                }
                Err(err) => {
                    warn!("LAN discovery UDP bind failed on {udp_bind} (HTTP sync still active): {err}");
                    (None, None)
                }
            }
        } else {
            (None, None)
        };

        let advertised_ip = detect_local_ipv4().unwrap_or_else(|| "127.0.0.1".to_string());
        let advertised_url = format!("http://{advertised_ip}:{actual_port}");
        let pairing_pin = generate_pairing_pin();

        let initial_status = {
            let mut m = self.metrics.lock().unwrap_or_else(|p| p.into_inner());
            m.seen_album_dirs.clear();
            m.last_client_ip = None;
            m.pairing_pin = pairing_pin.clone();
            m.discovery_udp_port = bound_udp_port;
            m.window_start = Instant::now();
            m.window_bytes = 0;
            m.status = LanSyncStatus {
                running: true,
                bind_addr: format!("0.0.0.0:{actual_port}"),
                listen_port: actual_port,
                advertised_url: Some(advertised_url),
                target_music_dir: target_music_dir.to_string_lossy().into_owned(),
                received_files: 0,
                received_albums: 0,
                bytes_received: 0,
                speed_bytes_per_sec: 0,
                current_file: None,
                last_error: None,
                ..LanSyncStatus::default()
            };
            m.status.clone()
        };

        emit_lan_sync_status(self.sink.as_ref(), &initial_status, &None, Some(&pairing_pin));

        let (shutdown_tx, mut shutdown_rx) = watch::channel(false);
        let mut udp_shutdown_rx = shutdown_tx.subscribe();
        let metrics = Arc::clone(&self.metrics);
        let sink = Arc::clone(&self.sink);
        let db_snapshot = self.db.lock().unwrap_or_else(|p| p.into_inner()).clone();
        let handoff_snapshot = self
            .handoff_bridge
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        let root = Arc::new(target_music_dir);
        let debouncer = AlbumImportDebouncer::new(
            self.scan_debounce,
            Arc::clone(&self.sink),
            on_album_received,
        );
        let debouncer_for_loop = Arc::clone(&debouncer);
        let active_tmp_for_loop = Arc::clone(&active_tmp_paths);
        let accepted_sem = Arc::new(Semaphore::new(MAX_ACCEPTED_HTTP_TASKS));
        let busy_reject_sem = Arc::new(Semaphore::new(MAX_CONCURRENT_BUSY_REJECTS));
        let conn_sem = Arc::new(Semaphore::new(MAX_CONCURRENT_HTTP_CONNECTIONS));
        let upload_sem = Arc::new(Semaphore::new(MAX_CONCURRENT_UPLOAD_STREAMS));

        let udp_task = udp_socket_opt.map(|udp_sock| {
            let udp_metrics = Arc::clone(&metrics);
            let actual_udp_port = bound_udp_port.unwrap_or(DEFAULT_LAN_DISCOVERY_UDP_PORT);
            tokio::spawn(async move {
                info!(
                    "LAN discovery UDP responder listening on 0.0.0.0:{actual_udp_port} (httpPort={actual_port})"
                );
                let mut buf = [0u8; 512];
                loop {
                    tokio::select! {
                        _ = udp_shutdown_rx.changed() => {
                            if *udp_shutdown_rx.borrow() {
                                break;
                            }
                        }
                        recv_res = udp_sock.recv_from(&mut buf) => {
                            match recv_res {
                                Ok((n, peer_addr)) => {
                                    if n == 0 {
                                        continue;
                                    }
                                    if is_valid_discovery_probe(&buf[..n]) {
                                        let (dev_name, dev_id) = {
                                            let m = udp_metrics.lock().unwrap_or_else(|p| p.into_inner());
                                            (m.device_name.clone(), m.device_id.clone())
                                        };
                                        let beacon = serde_json::json!({
                                            "magic": DISCOVER_REPLY_MAGIC,
                                            "deviceName": dev_name,
                                            "deviceId": dev_id,
                                            "httpPort": actual_port,
                                            "protocolVersion": LAN_PROTOCOL_VERSION,
                                        });
                                        if let Ok(reply) = serde_json::to_vec(&beacon) {
                                            let _ = udp_sock.send_to(&reply, peer_addr).await;
                                        }
                                    }
                                }
                                Err(err) => {
                                    warn!("LAN discovery UDP recv_from error: {err}");
                                    tokio::time::sleep(Duration::from_millis(50)).await;
                                }
                            }
                        }
                    }
                }
                info!("LAN discovery UDP responder stopped on port {actual_udp_port}");
            })
        });

        let task = tokio::spawn(async move {
            info!("LAN Wi-Fi Diff-Sync receiver listening on 0.0.0.0:{actual_port}");
            loop {
                tokio::select! {
                    _ = shutdown_rx.changed() => {
                        if *shutdown_rx.borrow() {
                            break;
                        }
                    }
                    accepted = listener.accept() => {
                        match accepted {
                            Ok((mut stream, peer_addr)) => {
                                configure_accepted_lan_socket(&stream);
                                let Ok(accepted_permit) = Arc::clone(&accepted_sem).try_acquire_owned() else {
                                    if let Ok(reject_permit) = Arc::clone(&busy_reject_sem).try_acquire_owned() {
                                        tokio::spawn(async move {
                                            let _rp = reject_permit;
                                            let _ = tokio::time::timeout(
                                                Duration::from_secs(2),
                                                write_error_response(
                                                    &mut stream,
                                                    "503 Service Unavailable",
                                                    "SERVER_BUSY",
                                                    "局域网传输服务连接已满，请稍后重试",
                                                ),
                                            )
                                            .await;
                                        });
                                    }
                                    continue;
                                };
                                let m = Arc::clone(&metrics);
                                let s = Arc::clone(&sink);
                                let db_opt = db_snapshot.clone();
                                let hb_opt = handoff_snapshot.clone();
                                let r = Arc::clone(&root);
                                let d = Arc::clone(&debouncer_for_loop);
                                let t = Arc::clone(&active_tmp_for_loop);
                                let c_sem = Arc::clone(&conn_sem);
                                let u_sem = Arc::clone(&upload_sem);
                                tokio::spawn(async move {
                                    let _acc_permit = accepted_permit;
                                    let conn_permit = match tokio::time::timeout(
                                        CONN_PERMIT_ACQUIRE_TIMEOUT,
                                        c_sem.acquire_owned(),
                                    )
                                    .await
                                    {
                                        Ok(Ok(p)) => p,
                                        Ok(Err(_)) => return,
                                        Err(_) => {
                                            let _ = tokio::time::timeout(
                                                Duration::from_secs(2),
                                                write_error_response(
                                                    &mut stream,
                                                    "503 Service Unavailable",
                                                    "SERVER_BUSY",
                                                    "局域网传输服务连接繁忙，请稍后重试",
                                                ),
                                            )
                                            .await;
                                            return;
                                        }
                                    };
                                    if let Err(err) = handle_http_connection(stream, peer_addr, r, m, s, db_opt, hb_opt, d, t, u_sem).await {
                                        warn!("LAN sync HTTP connection error: {err}");
                                    }
                                    drop(conn_permit);
                                });
                            }
                            Err(err) => {
                                warn!("LAN sync accept error: {err}");
                                tokio::time::sleep(Duration::from_millis(50)).await;
                            }
                        }
                    }
                }
            }
            info!("LAN Wi-Fi Diff-Sync receiver stopped on port {actual_port}");
        });

        {
            let mut active = self.active.lock().unwrap_or_else(|p| p.into_inner());
            *active = Some(ActiveLanHandle {
                shutdown_tx,
                task,
                udp_task,
                debouncer,
            });
        }

        Ok(initial_status)
    }

    /// Gracefully stop the LAN Wi-Fi receiver & UDP discovery responder, flush any pending
    /// debounced album scan, and broadcast updated status.
    pub fn stop(&self) -> LanSyncStatus {
        let handle = {
            let mut active = self.active.lock().unwrap_or_else(|p| p.into_inner());
            active.take()
        };
        if let Some(h) = handle {
            let _ = h.shutdown_tx.send(true);
            h.task.abort();
            if let Some(udp_h) = h.udp_task {
                udp_h.abort();
            }
            h.debouncer.flush_now_sync();
        }
        let (status, last_ip, pin) = {
            let mut m = self.metrics.lock().unwrap_or_else(|p| p.into_inner());
            m.status.running = false;
            m.status.speed_bytes_per_sec = 0;
            m.status.current_file = None;
            m.discovery_udp_port = None;
            (m.status.clone(), m.last_client_ip.clone(), m.pairing_pin.clone())
        };
        emit_lan_sync_status(self.sink.as_ref(), &status, &last_ip, Some(&pin));
        status
    }
}

impl Drop for LanSyncServer {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

// ============================================================================
// Minimal Zero-Dependency Async HTTP/1.1 Handler
// ============================================================================

pub(crate) struct ParsedRequestHead {
    pub(crate) method: String,
    pub(crate) path: String,
    pub(crate) query: String,
    pub(crate) content_length: Option<u64>,
    pub(crate) is_chunked: bool,
    pub(crate) expect_continue: bool,
    pub(crate) pin_header: Option<String>,
    pub(crate) rel_header: Option<String>,
    pub(crate) range_header: Option<String>,
}

/// Read a single `\n`-terminated line without ever buffering more than `max_bytes` in RAM
/// (replaces unbounded `AsyncBufReadExt::read_line` to prevent OOM DoS on missing newlines).
async fn read_bounded_line_with_timeout(
    reader: &mut BufReader<TcpStream>,
    buf: &mut String,
    max_bytes: usize,
    timeout: Duration,
    too_long_err: AppError,
) -> AppResult<usize> {
    buf.clear();
    let deadline = tokio::time::Instant::now() + timeout;
    let mut raw = Vec::with_capacity(max_bytes.min(256));

    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return Err(AppError::Network("局域网连接读取超时".to_string()));
        }
        let chunk = tokio::time::timeout(remaining, reader.fill_buf())
            .await
            .map_err(|_| AppError::Network("局域网连接读取超时".to_string()))?
            .map_err(AppError::from)?;

        if chunk.is_empty() {
            break;
        }

        if let Some(nl_pos) = chunk.iter().position(|&b| b == b'\n') {
            let take = nl_pos + 1;
            if raw.len().saturating_add(take) > max_bytes {
                return Err(too_long_err);
            }
            raw.extend_from_slice(&chunk[..take]);
            reader.consume(take);
            break;
        } else {
            let take = chunk.len();
            if raw.len().saturating_add(take) > max_bytes {
                return Err(too_long_err);
            }
            raw.extend_from_slice(chunk);
            reader.consume(take);
        }
    }

    let len = raw.len();
    if len > 0 {
        buf.push_str(&String::from_utf8_lossy(&raw));
    }
    Ok(len)
}

async fn read_with_timeout(
    reader: &mut BufReader<TcpStream>,
    buf: &mut [u8],
) -> AppResult<usize> {
    tokio::time::timeout(IDLE_CONNECTION_TIMEOUT, reader.read(buf))
        .await
        .map_err(|_| AppError::Network("局域网上传读取空闲超时 (30s)".to_string()))?
        .map_err(AppError::from)
}

async fn read_exact_with_timeout(
    reader: &mut BufReader<TcpStream>,
    buf: &mut [u8],
) -> AppResult<()> {
    tokio::time::timeout(IDLE_CONNECTION_TIMEOUT, reader.read_exact(buf))
        .await
        .map_err(|_| AppError::Network("局域网连接读取空闲超时 (30s)".to_string()))?
        .map_err(AppError::from)?;
    Ok(())
}

async fn write_all_with_timeout(stream: &mut TcpStream, data: &[u8]) -> AppResult<()> {
    tokio::time::timeout(IDLE_CONNECTION_TIMEOUT, stream.write_all(data))
        .await
        .map_err(|_| AppError::Network("局域网连接写入超时 (30s)".to_string()))?
        .map_err(AppError::from)?;
    Ok(())
}

async fn read_request_head(
    reader: &mut BufReader<TcpStream>,
) -> AppResult<Option<ParsedRequestHead>> {
    read_request_head_with_budget(reader, REQUEST_HEAD_TOTAL_TIMEOUT).await
}

pub(crate) async fn read_request_head_with_budget(
    reader: &mut BufReader<TcpStream>,
    total_budget: Duration,
) -> AppResult<Option<ParsedRequestHead>> {
    let head_deadline = tokio::time::Instant::now() + total_budget;
    let mut request_line = String::with_capacity(512);
    let n = read_bounded_line_with_timeout(
        reader,
        &mut request_line,
        MAX_REQUEST_LINE_BYTES,
        total_budget,
        AppError::InvalidInput("HTTP 请求行过长".to_string()),
    )
    .await?;
    if n == 0 {
        return Ok(None);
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
    let mut header_count = 0usize;
    let mut content_length = None;
    let mut is_chunked = false;
    let mut expect_continue = false;
    let mut pin_header = None;
    let mut rel_header = None;
    let mut range_header = None;
    let mut line = String::with_capacity(256);

    loop {
        let remaining_budget =
            head_deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining_budget.is_zero() {
            return Err(AppError::Network("HTTP 请求头接收总超时".to_string()));
        }
        let max_line = MAX_REQUEST_LINE_BYTES.min(MAX_HEADER_BYTES.saturating_sub(total_hdr_bytes));
        if max_line == 0 {
            return Err(AppError::SecurityViolation("HTTP 请求头过大".to_string()));
        }
        let got = read_bounded_line_with_timeout(
            reader,
            &mut line,
            max_line,
            remaining_budget,
            AppError::SecurityViolation("HTTP 请求头过大".to_string()),
        )
        .await?;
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
        header_count += 1;
        if header_count > MAX_HEADER_COUNT {
            return Err(AppError::SecurityViolation(
                "HTTP 请求头数量超过上限".to_string(),
            ));
        }
        if let Some((k, v)) = trimmed.split_once(':') {
            let key = k.trim();
            let val = v.trim();
            if key.eq_ignore_ascii_case("content-length") {
                content_length = val.parse::<u64>().ok();
            } else if key.eq_ignore_ascii_case("transfer-encoding")
                && val.to_ascii_lowercase().contains("chunked")
            {
                is_chunked = true;
            } else if key.eq_ignore_ascii_case("expect")
                && val.to_ascii_lowercase().contains("100-continue")
            {
                expect_continue = true;
            } else if key.eq_ignore_ascii_case(LAN_PIN_HEADER) && !val.is_empty() {
                pin_header = Some(val.to_string());
            } else if key.eq_ignore_ascii_case(LAN_REL_HEADER) && !val.is_empty() {
                rel_header = Some(val.to_string());
            } else if key.eq_ignore_ascii_case("range") && !val.is_empty() {
                range_header = Some(val.to_string());
            }
        }
    }

    Ok(Some(ParsedRequestHead {
        method,
        path,
        query,
        content_length,
        is_chunked,
        expect_continue,
        pin_header,
        rel_header,
        range_header,
    }))
}

fn extract_query_param(query: &str, key: &str) -> Option<String> {
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            if k == key {
                return Some(v.to_string());
            }
        }
    }
    None
}

async fn write_html_response(stream: &mut TcpStream, html: &str) -> AppResult<()> {
    let payload = html.as_bytes();
    let header = format!(
        "HTTP/1.1 200 OK\r\n\
         Content-Type: text/html; charset=utf-8\r\n\
         Content-Length: {}\r\n\
         Cache-Control: no-store\r\n\
         X-Content-Type-Options: nosniff\r\n\
         Connection: close\r\n\r\n",
        payload.len()
    );
    write_all_with_timeout(stream, header.as_bytes()).await?;
    write_all_with_timeout(stream, payload).await?;
    stream.flush().await?;
    Ok(())
}

async fn write_cors_preflight(stream: &mut TcpStream) -> AppResult<()> {
    let resp = "HTTP/1.1 204 No Content\r\n\
         Access-Control-Allow-Origin: *\r\n\
         Access-Control-Allow-Methods: GET, POST, PUT, OPTIONS\r\n\
         Access-Control-Allow-Headers: Content-Type, Range, X-HiRes-Pin, X-HiRes-Rel\r\n\
         Access-Control-Expose-Headers: Accept-Ranges, Content-Range, Content-Length\r\n\
         Access-Control-Max-Age: 600\r\n\
         Connection: close\r\n\r\n";
    write_all_with_timeout(stream, resp.as_bytes()).await?;
    stream.flush().await?;
    Ok(())
}

async fn write_json_response<T: Serialize>(
    stream: &mut TcpStream,
    status_line: &str,
    body: &T,
) -> AppResult<()> {
    let payload = serde_json::to_vec(body)?;
    let header = format!(
        "HTTP/1.1 {status_line}\r\n\
         Content-Type: application/json; charset=utf-8\r\n\
         Content-Length: {}\r\n\
         Connection: close\r\n\
         Access-Control-Allow-Origin: *\r\n\
         Access-Control-Allow-Headers: Content-Type, Range, X-HiRes-Pin, X-HiRes-Rel\r\n\r\n",
        payload.len()
    );
    write_all_with_timeout(stream, header.as_bytes()).await?;
    write_all_with_timeout(stream, &payload).await?;
    stream.flush().await?;
    Ok(())
}

async fn write_error_response(
    stream: &mut TcpStream,
    status_line: &str,
    code: &str,
    message: &str,
) -> AppResult<()> {
    write_json_response(
        stream,
        status_line,
        &serde_json::json!({
            "ok": false,
            "code": code,
            "message": message,
        }),
    )
    .await
}

fn normalize_rel_lookup_key(rel: &str) -> String {
    rel.trim()
        .replace('\\', "/")
        .trim_matches('/')
        .to_ascii_lowercase()
}

fn compute_diff_against_dir(target_root: &Path, req: &LanDiffRequest) -> LanDiffResponse {
    let mut existing_top_dirs = HashSet::new();
    if let Ok(entries) = std::fs::read_dir(target_root) {
        for entry in entries.flatten() {
            if entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                if let Some(name) = entry.file_name().to_str() {
                    existing_top_dirs.insert(name.to_ascii_lowercase());
                }
            }
        }
    }

    let mut missing_albums = Vec::new();
    let mut missing_files = Vec::new();
    let mut invalid_files = Vec::new();
    let mut existing_count = 0u32;

    for album_rel in &req.albums {
        let Ok(clean) = sanitize_raw_relative_sync_path(album_rel) else {
            continue;
        };
        if verify_no_symlink_escape(target_root, &clean).is_err() {
            continue;
        }
        let full = target_root.join(&clean);
        let key = normalize_rel_lookup_key(&clean.to_string_lossy());
        let exists = full.is_dir() || existing_top_dirs.contains(&key);
        if exists {
            existing_count += 1;
        } else {
            missing_albums.push(album_rel.clone());
        }
    }

    for file_entry in &req.files {
        let file_rel = file_entry.rel();
        let Ok(clean) = sanitize_raw_relative_sync_path(file_rel) else {
            invalid_files.push(file_rel.to_string());
            continue;
        };
        if !is_allowed_upload_path(&clean)
            || verify_no_symlink_escape(target_root, &clean).is_err()
        {
            invalid_files.push(file_rel.to_string());
            continue;
        }
        let full = target_root.join(&clean);
        let matches_existing = if full.is_file() {
            match file_entry.expected_size() {
                Some(expected_size) => std::fs::metadata(&full)
                    .map(|m| m.len() == expected_size)
                    .unwrap_or(false),
                None => true,
            }
        } else {
            false
        };
        if matches_existing {
            existing_count += 1;
        } else {
            missing_files.push(file_rel.to_string());
        }
    }

    LanDiffResponse {
        missing_albums,
        missing_files,
        invalid_files,
        existing_count,
        target_dir: target_root.to_string_lossy().into_owned(),
    }
}

fn is_valid_discovery_probe(raw: &[u8]) -> bool {
    let Ok(text) = std::str::from_utf8(raw) else {
        return false;
    };
    let trimmed = text.trim_matches(|c: char| c.is_whitespace() || c == '\0');
    if trimmed == DISCOVER_PROBE_MAGIC {
        return true;
    }
    if trimmed.starts_with('{') {
        if let Ok(val) = serde_json::from_str::<serde_json::Value>(trimmed) {
            return val
                .get("magic")
                .and_then(serde_json::Value::as_str)
                .is_some_and(|m| m.trim() == DISCOVER_PROBE_MAGIC);
        }
    }
    false
}

fn format_album_spec_for_lan(format_badge: &str, sample_rate: u32, bit_depth: u16) -> String {
    let badge = format_badge.trim();
    if sample_rate >= 2_800_000 {
        let tier = if sample_rate >= 22_000_000 {
            "DSD512"
        } else if sample_rate >= 11_000_000 {
            "DSD256"
        } else if sample_rate >= 5_600_000 {
            "DSD128"
        } else {
            "DSD64"
        };
        let mhz = (sample_rate as f64) / 1_000_000.0;
        return format!("{tier} · 1-bit / {mhz:.1} MHz");
    }
    let codec = badge
        .split_whitespace()
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or("LOSSLESS");
    if sample_rate > 0 {
        let rate_label = if sample_rate % 1000 == 0 {
            format!("{} kHz", sample_rate / 1000)
        } else {
            format!("{:.1} kHz", (sample_rate as f64) / 1000.0)
        };
        if bit_depth > 0 {
            return format!("{codec} · {bit_depth}-bit / {rate_label}");
        }
        return format!("{codec} · {rate_label}");
    }
    if !badge.is_empty() {
        badge.to_string()
    } else {
        "LOSSLESS".to_string()
    }
}

fn compute_relative_dir_for_lan(target_root: &Path, folder_path: &str) -> String {
    let fp = Path::new(folder_path);
    if let Ok(rel) = fp.strip_prefix(target_root) {
        return rel.to_string_lossy().replace('\\', "/");
    }
    let root_key = normalize_rel_lookup_key(&target_root.to_string_lossy());
    let fp_norm = folder_path.trim().replace('\\', "/");
    let fp_key = normalize_rel_lookup_key(&fp_norm);
    if !root_key.is_empty() && fp_key.starts_with(&root_key) {
        let tail = fp_norm
            .trim_start_matches('/')
            .get(root_key.len()..)
            .unwrap_or("")
            .trim_start_matches('/');
        if !tail.is_empty() {
            return tail.to_string();
        }
    }
    fp.file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(folder_path)
        .replace('\\', "/")
}

fn compute_folder_leaf_name(folder_path: &str, rel_dir: &str, fallback_title: &str) -> String {
    Path::new(folder_path)
        .file_name()
        .and_then(|n| n.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            rel_dir
                .rsplit('/')
                .next()
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
        .unwrap_or(fallback_title)
        .to_string()
}

fn album_has_cover_for_lan(alb: &LocalAlbum) -> bool {
    if let Some(ref cp) = alb.cover_path {
        let trimmed = cp.trim();
        if !trimmed.is_empty() {
            return true;
        }
    }
    false
}

fn build_lan_album_summary_json(
    alb: &LocalAlbum,
    target_root: &Path,
    album_bytes: u64,
) -> serde_json::Value {
    let rel_dir = compute_relative_dir_for_lan(target_root, &alb.folder_path);
    let folder_name = compute_folder_leaf_name(&alb.folder_path, &rel_dir, &alb.title);
    let format_spec = format_album_spec_for_lan(&alb.format_badge, alb.sample_rate, alb.bit_depth);
    let has_cover = album_has_cover_for_lan(alb);
    serde_json::json!({
        "id": alb.id,
        "title": alb.title,
        "artist": alb.artist,
        "formatSpec": format_spec,
        "formatBadge": alb.format_badge,
        "sampleRate": alb.sample_rate,
        "bitDepth": alb.bit_depth,
        "trackCount": alb.track_count,
        "totalDurationSecs": alb.total_duration_secs,
        "relativeDir": rel_dir,
        "relativePath": rel_dir,
        "folderName": folder_name,
        "folderPath": alb.folder_path,
        "hasCover": has_cover,
        "isFavorite": alb.is_favorite,
        "totalBytes": album_bytes,
    })
}

fn resolve_sacd_iso_track_no(tr: &LocalTrack) -> Option<u32> {
    if let Some(tno) = crate::audio::sacd_iso::parse_sacd_track_uri(tr.cue_path.as_deref()) {
        return Some(tno);
    }
    let is_sacd = tr.file_path.starts_with("sacd-iso://")
        || crate::audio::scanner::extract_physical_path_from_uri_or_path(&tr.file_path)
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("iso"));
    if is_sacd {
        return Some(tr.track_no.max(1));
    }
    None
}

fn probe_sacd_virtual_dsf_size(phys_path: &Path, track_no: u32) -> Option<u64> {
    if !phys_path.is_file() {
        return None;
    }
    crate::audio::sacd_iso::SacdVirtualDsfReader::open(phys_path, track_no)
        .ok()
        .map(|r| r.total_len())
}

pub(crate) fn compute_track_relative_path_for_lan(target_root: &Path, tr: &LocalTrack) -> String {
    let phys = crate::audio::scanner::extract_physical_path_from_uri_or_path(&tr.file_path);
    let rel_base = compute_relative_dir_for_lan(target_root, &phys.to_string_lossy());
    if let Some(sacd_tno) = resolve_sacd_iso_track_no(tr) {
        let dir = Path::new(&rel_base)
            .parent()
            .map(|p| p.to_string_lossy().replace('\\', "/"))
            .unwrap_or_default();
        let safe_title: String = tr
            .title
            .chars()
            .map(|c| match c {
                '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
                _ => c,
            })
            .collect();
        let ext = if probe_sacd_virtual_dsf_size(&phys, sacd_tno).is_some() {
            "dsf"
        } else {
            "wav"
        };
        let synth_name = format!(
            "{:02} {}.{}",
            tr.track_no.max(1),
            safe_title.trim().if_empty_or("Track"),
            ext
        );
        return if dir.is_empty() {
            synth_name
        } else {
            format!("{dir}/{synth_name}")
        };
    }
    if tr.cue_path.is_some() || tr.file_path.starts_with("sacd-iso://") {
        let dir = Path::new(&rel_base)
            .parent()
            .map(|p| p.to_string_lossy().replace('\\', "/"))
            .unwrap_or_default();
        let safe_title: String = tr
            .title
            .chars()
            .map(|c| match c {
                '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
                _ => c,
            })
            .collect();
        let synth_name = format!(
            "{:02} {}.wav",
            tr.track_no.max(1),
            safe_title.trim().if_empty_or("Track")
        );
        if dir.is_empty() {
            synth_name
        } else {
            format!("{dir}/{synth_name}")
        }
    } else {
        rel_base
    }
}

trait StrFallbackExt {
    fn if_empty_or<'a>(&'a self, fallback: &'a str) -> &'a str;
}

impl StrFallbackExt for str {
    fn if_empty_or<'a>(&'a self, fallback: &'a str) -> &'a str {
        if self.is_empty() {
            fallback
        } else {
            self
        }
    }
}

fn build_lan_library_manifest_cached(
    db: Option<&Database>,
    metrics: &Arc<Mutex<SyncMetrics>>,
    target_root: &Path,
    device_name: &str,
    device_id: &str,
) -> AppResult<serde_json::Value> {
    let (total_bytes, free_bytes, _) = dual_storage::query_volume_space(target_root);
    let cur_gen = db.map(Database::library_generation).unwrap_or(0);

    // Fast path: O(1) memory cache hit when library generation & root have not mutated.
    if cur_gen > 0 {
        let m = metrics.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(ref cached) = m.manifest_cache {
            if cached.library_gen == cur_gen
                && cached.target_root == target_root
                && cached.device_name == device_name
                && cached.device_id == device_id
            {
                return Ok(serde_json::json!({
                    "ok": true,
                    "protocolVersion": LAN_PROTOCOL_VERSION,
                    "deviceName": device_name,
                    "deviceId": device_id,
                    "targetDir": target_root.to_string_lossy(),
                    "freeBytes": free_bytes,
                    "totalBytes": total_bytes,
                    "albumCount": cached.album_items.len(),
                    "trackCount": cached.total_tracks,
                    "albums": cached.album_items,
                    "playlists": cached.playlist_items,
                }));
            }
        }
    }

    let mut album_items = Vec::new();
    let mut playlist_items = Vec::new();
    let mut total_tracks: u32 = 0;

    if let Some(database) = db {
        let albums = database.list_local_albums(None, None, false)?;
        let mut tracks_by_album = database.list_all_tracks_by_album()?;
        let probe_sizes = database.load_probe_file_sizes_map().unwrap_or_default();
        let playlists = database.list_playlists().unwrap_or_default();

        album_items.reserve(albums.len());
        for alb in albums {
            let tracks = tracks_by_album.remove(&alb.id).unwrap_or_default();
            total_tracks = total_tracks.saturating_add(alb.track_count.max(tracks.len() as u32));

            // Count each underlying physical audio file strictly ONCE (prevents N*ISO / N*CUE inflation).
            let mut seen_phys: HashSet<String> = HashSet::new();
            let mut album_bytes: u64 = 0;
            for tr in &tracks {
                let phys_path =
                    crate::audio::scanner::extract_physical_path_from_uri_or_path(&tr.file_path);
                let phys_str = phys_path.to_string_lossy().into_owned();
                let phys_key = normalize_rel_lookup_key(&phys_str);
                if phys_key.is_empty() || !seen_phys.insert(phys_key.clone()) {
                    continue;
                }
                let fsize = probe_sizes
                    .get(&phys_str)
                    .copied()
                    .or_else(|| probe_sizes.get(&phys_key).copied())
                    .or_else(|| std::fs::metadata(&phys_path).ok().map(|m| m.len()))
                    .unwrap_or(0);
                album_bytes = album_bytes.saturating_add(fsize);
            }

            album_items.push(build_lan_album_summary_json(&alb, target_root, album_bytes));
        }

        for pl in playlists {
            playlist_items.push(serde_json::json!({
                "id": pl.id,
                "name": pl.name,
                "trackCount": pl.track_count,
                "createdAt": pl.created_at,
            }));
        }
    }

    let payload = serde_json::json!({
        "ok": true,
        "protocolVersion": LAN_PROTOCOL_VERSION,
        "deviceName": device_name,
        "deviceId": device_id,
        "targetDir": target_root.to_string_lossy(),
        "freeBytes": free_bytes,
        "totalBytes": total_bytes,
        "albumCount": album_items.len(),
        "trackCount": total_tracks,
        "albums": album_items,
        "playlists": playlist_items,
    });

    if cur_gen > 0 {
        let mut m = metrics.lock().unwrap_or_else(|p| p.into_inner());
        m.manifest_cache = Some(CachedLanManifest {
            library_gen: cur_gen,
            target_root: target_root.to_path_buf(),
            device_name: device_name.to_string(),
            device_id: device_id.to_string(),
            album_items,
            playlist_items,
            total_tracks,
        });
    }

    Ok(payload)
}

fn build_lan_album_detail(
    db: &Database,
    target_root: &Path,
    album_id: &str,
) -> AppResult<Option<serde_json::Value>> {
    let Some(alb) = db.get_local_album(album_id)? else {
        return Ok(None);
    };
    let tracks = db.get_album_tracks(&alb.id)?;
    let phys_paths: Vec<String> = tracks
        .iter()
        .map(|tr| {
            crate::audio::scanner::extract_physical_path_from_uri_or_path(&tr.file_path)
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    let probe_sizes = db
        .load_probe_file_sizes_for_paths(&phys_paths)
        .unwrap_or_default();

    let mut seen_phys: HashSet<String> = HashSet::new();
    let mut album_bytes: u64 = 0;
    let mut track_items = Vec::with_capacity(tracks.len());

    for tr in &tracks {
        let phys_path =
            crate::audio::scanner::extract_physical_path_from_uri_or_path(&tr.file_path);
        let phys_str = phys_path.to_string_lossy().into_owned();
        let fsize = probe_sizes
            .get(&phys_str)
            .copied()
            .or_else(|| std::fs::metadata(&phys_path).ok().map(|m| m.len()))
            .unwrap_or(0);
        let phys_key = normalize_rel_lookup_key(&phys_str);
        if !phys_key.is_empty() && seen_phys.insert(phys_key) {
            album_bytes = album_bytes.saturating_add(fsize);
        }

        let rel_path = compute_track_relative_path_for_lan(target_root, tr);
        let sacd_virtual_dsf_len =
            resolve_sacd_iso_track_no(tr).and_then(|tno| probe_sacd_virtual_dsf_size(&phys_path, tno));
        let is_virtual = tr.cue_path.is_some()
            || tr.start_secs > 0.0
            || tr.file_path.starts_with("sacd-iso://");
        let file_name = if is_virtual {
            Path::new(&rel_path)
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or(if sacd_virtual_dsf_len.is_some() {
                    "track.dsf"
                } else {
                    "track.wav"
                })
                .to_string()
        } else {
            phys_path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or(&tr.title)
                .to_string()
        };
        let advertised_format = if sacd_virtual_dsf_len.is_some() {
            "DSF".to_string()
        } else {
            tr.format.clone()
        };
        let advertised_size = sacd_virtual_dsf_len.unwrap_or(fsize);

        track_items.push(serde_json::json!({
            "id": tr.id,
            "albumId": tr.album_id,
            "title": tr.title,
            "artist": tr.artist,
            "album": alb.title,
            "trackNo": tr.track_no,
            "discNo": tr.disc_no.max(1),
            "fileName": file_name,
            "relativePath": rel_path,
            "format": advertised_format,
            "sampleRate": tr.sample_rate,
            "bitDepth": if sacd_virtual_dsf_len.is_some() { 1 } else { tr.bit_depth },
            "bitrateKbps": tr.bitrate_kbps,
            "durationSecs": tr.duration_secs,
            "sizeBytes": advertised_size,
            "isFavorite": tr.is_favorite,
            "startSecs": tr.start_secs,
            "endSecs": tr.end_secs,
            "isVirtualSlice": is_virtual,
        }));
    }

    let album_json = build_lan_album_summary_json(&alb, target_root, album_bytes);
    Ok(Some(serde_json::json!({
        "ok": true,
        "album": album_json,
        "tracks": track_items,
    })))
}

enum ResolvedLanCover {
    File { path: PathBuf, mime: &'static str },
    Bytes { data: Vec<u8>, mime: &'static str },
}

fn image_mime_from_path(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .as_deref()
    {
        Some("png") => "image/png",
        Some("webp") => "image/webp",
        Some("bmp") => "image/bmp",
        Some("gif") => "image/gif",
        _ => "image/jpeg",
    }
}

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
        Some("m4a") | Some("alac") | Some("aac") => "audio/mp4",
        Some("mp3") => "audio/mpeg",
        Some("ogg") | Some("opus") => "audio/ogg",
        Some("iso") => "application/octet-stream",
        _ => "application/octet-stream",
    }
}

fn resolve_lan_album_cover(db: &Database, album_id: &str) -> AppResult<Option<ResolvedLanCover>> {
    let Some(alb) = db.get_local_album(album_id)? else {
        return Ok(None);
    };

    if let Some(ref raw_cover) = alb.cover_path {
        let trimmed = raw_cover.trim();
        if !trimmed.is_empty() {
            if let Some(audio_path_str) = crate::audio::scanner::decode_audio_cover_uri(trimmed) {
                let p = PathBuf::from(audio_path_str);
                if p.is_file() {
                    if let Ok(Some((bytes, mime))) = crate::audio::scanner::extract_audio_cover(&p)
                    {
                        if !bytes.is_empty() {
                            return Ok(Some(ResolvedLanCover::Bytes { data: bytes, mime }));
                        }
                    }
                }
            } else {
                let cover_file = PathBuf::from(trimmed);
                if cover_file.is_file() {
                    let mime = image_mime_from_path(&cover_file);
                    return Ok(Some(ResolvedLanCover::File {
                        path: cover_file,
                        mime,
                    }));
                }
            }
        }
    }

    let folder = Path::new(&alb.folder_path);
    if folder.is_dir() {
        if let Some(found) = crate::audio::scanner::find_folder_cover(folder) {
            let mime = image_mime_from_path(&found);
            return Ok(Some(ResolvedLanCover::File { path: found, mime }));
        }
    }

    if let Ok(tracks) = db.get_album_tracks(&alb.id) {
        for tr in tracks.iter().take(3) {
            let phys = crate::audio::scanner::extract_physical_path_from_uri_or_path(&tr.file_path);
            if phys.is_file() {
                if let Ok(Some((bytes, mime))) = crate::audio::scanner::extract_audio_cover(&phys) {
                    if !bytes.is_empty() {
                        return Ok(Some(ResolvedLanCover::Bytes { data: bytes, mime }));
                    }
                }
            }
        }
    }

    Ok(None)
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
    if total_len == 0 {
        return ByteRangeOutcome::Unsatisfiable;
    }
    let Some(spec_all) = raw
        .strip_prefix("bytes=")
        .or_else(|| raw.strip_prefix("BYTES="))
    else {
        return ByteRangeOutcome::Full;
    };
    let first_range = spec_all.split(',').next().unwrap_or("").trim();
    let Some((start_str, end_str)) = first_range.split_once('-') else {
        return ByteRangeOutcome::Unsatisfiable;
    };
    let start_str = start_str.trim();
    let end_str = end_str.trim();

    if start_str.is_empty() {
        // Suffix byte-range: `bytes=-500`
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
         Access-Control-Allow-Origin: *\r\n\
         Connection: close\r\n\r\n"
    );
    write_all_with_timeout(stream, header.as_bytes()).await?;
    stream.flush().await?;
    Ok(())
}

fn booklet_mime_from_ext(ext: &str) -> Option<(&'static str, &'static str)> {
    match ext {
        "pdf" => Some(("pdf", "application/pdf")),
        "jpg" | "jpeg" => Some(("image", "image/jpeg")),
        "png" => Some(("image", "image/png")),
        "webp" => Some(("image", "image/webp")),
        _ => None,
    }
}

/// Deterministic sorted booklet manifest for a single local album directory (PDFs first, then images).
/// Strictly bounded to the album root + standard booklet subdirectories (depth <= 2).
fn enumerate_album_booklet_files(
    folder: &Path,
) -> Vec<(PathBuf, String, &'static str, &'static str, u64)> {
    if !folder.is_dir() {
        return Vec::new();
    }
    let mut dirs = vec![folder.to_path_buf()];
    if let Ok(rd) = std::fs::read_dir(folder) {
        for ent in rd.flatten() {
            let p = ent.path();
            if p.is_dir() {
                if let Some(name) = p.file_name().and_then(|n| n.to_str()) {
                    let low = name.to_ascii_lowercase();
                    if matches!(
                        low.as_str(),
                        "scans" | "scan" | "booklet" | "booklets" | "artwork" | "covers" | "cover" | "images" | "art"
                    ) {
                        dirs.push(p);
                    }
                }
            }
        }
    }
    let mut items: Vec<(PathBuf, String, &'static str, &'static str, u64)> = Vec::new();
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    for d in dirs {
        let Ok(rd) = std::fs::read_dir(&d) else {
            continue;
        };
        for ent in rd.flatten() {
            let p = ent.path();
            if !p.is_file() {
                continue;
            }
            let Some(fname) = p.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if fname.starts_with('.') || fname.starts_with("._") {
                continue;
            }
            let ext = p
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            let Some((kind, mime)) = booklet_mime_from_ext(&ext) else {
                continue;
            };
            let Ok(meta) = std::fs::metadata(&p) else {
                continue;
            };
            let len = meta.len();
            if len == 0 || len > 64 * 1024 * 1024 {
                continue;
            }
            let key = p.to_string_lossy().to_ascii_lowercase();
            let fname_owned = fname.to_string();
            if seen.insert(key) {
                items.push((p, fname_owned, kind, mime, len));
            }
        }
    }
    items.sort_by(|a, b| {
        let rank = |k: &str| if k == "pdf" { 0u8 } else { 1u8 };
        rank(a.2)
            .cmp(&rank(b.2))
            .then_with(|| a.1.to_ascii_lowercase().cmp(&b.1.to_ascii_lowercase()))
            .then_with(|| a.0.cmp(&b.0))
    });
    items.truncate(48);
    items
}

async fn stream_booklet_file_with_range(
    stream: &mut TcpStream,
    phys_path: &Path,
    mime: &str,
    range_hdr: Option<&str>,
    head_only: bool,
) -> AppResult<()> {
    let meta = fs::metadata(phys_path).await?;
    let total_len = meta.len();

    let (status_line, start, end, content_range_hdr) = match parse_http_byte_range(range_hdr, total_len) {
        ByteRangeOutcome::Unsatisfiable => {
            return write_416_range_not_satisfiable(stream, total_len).await;
        }
        ByteRangeOutcome::Full => (
            "200 OK",
            0u64,
            total_len.saturating_sub(1),
            String::new(),
        ),
        ByteRangeOutcome::Partial { start, end } => (
            "206 Partial Content",
            start,
            end,
            format!("Content-Range: bytes {start}-{end}/{total_len}\r\n"),
        ),
    };

    let send_len = if total_len == 0 {
        0
    } else {
        end.saturating_sub(start).saturating_add(1)
    };

    let header = format!(
        "HTTP/1.1 {status_line}\r\n\
         Content-Type: {mime}\r\n\
         Content-Length: {send_len}\r\n\
         Accept-Ranges: bytes\r\n\
         {content_range_hdr}\
         Access-Control-Allow-Origin: *\r\n\
         Access-Control-Expose-Headers: Accept-Ranges, Content-Range, Content-Length\r\n\
         Connection: close\r\n\r\n"
    );
    write_all_with_timeout(stream, header.as_bytes()).await?;

    if !head_only && send_len > 0 {
        let mut file = File::open(phys_path).await?;
        if start > 0 {
            file.seek(SeekFrom::Start(start)).await?;
        }
        let mut remaining = send_len;
        let mut buf = vec![0u8; 64 * 1024];
        while remaining > 0 {
            let want = (remaining as usize).min(buf.len());
            let n = file.read(&mut buf[..want]).await?;
            if n == 0 {
                break;
            }
            write_all_with_timeout(stream, &buf[..n]).await?;
            remaining -= n as u64;
        }
    }
    Ok(())
}

async fn stream_physical_audio_file(
    stream: &mut TcpStream,
    phys_path: &Path,
    range_hdr: Option<&str>,
) -> AppResult<()> {
    let meta = fs::metadata(phys_path).await?;
    let total_len = meta.len();
    let mime = audio_mime_from_path(phys_path);

    let (status_line, start, end, content_range_hdr) = match parse_http_byte_range(range_hdr, total_len) {
        ByteRangeOutcome::Unsatisfiable => {
            return write_416_range_not_satisfiable(stream, total_len).await;
        }
        ByteRangeOutcome::Full => (
            "200 OK",
            0u64,
            total_len.saturating_sub(1),
            String::new(),
        ),
        ByteRangeOutcome::Partial { start, end } => (
            "206 Partial Content",
            start,
            end,
            format!("Content-Range: bytes {start}-{end}/{total_len}\r\n"),
        ),
    };

    let send_len = if total_len == 0 {
        0
    } else {
        end.saturating_sub(start).saturating_add(1)
    };

    let header = format!(
        "HTTP/1.1 {status_line}\r\n\
         Content-Type: {mime}\r\n\
         Content-Length: {send_len}\r\n\
         Accept-Ranges: bytes\r\n\
         {content_range_hdr}\
         Access-Control-Allow-Origin: *\r\n\
         Access-Control-Expose-Headers: Accept-Ranges, Content-Range, Content-Length\r\n\
         Connection: close\r\n\r\n"
    );
    write_all_with_timeout(stream, header.as_bytes()).await?;

    if send_len > 0 {
        let mut file = File::open(phys_path).await?;
        if start > 0 {
            file.seek(SeekFrom::Start(start)).await?;
        }
        let mut remaining = send_len;
        let mut buf = vec![0u8; STREAM_BUF_BYTES];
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
    stream.flush().await?;
    Ok(())
}

fn build_pcm_wav_header(
    sample_rate: u32,
    channels: u16,
    bits_per_sample: u16,
    pcm_data_bytes: u64,
) -> [u8; 44] {
    let clamped_data = pcm_data_bytes.min((u32::MAX - 36) as u64) as u32;
    let riff_size = 36u32.saturating_add(clamped_data);
    let block_align = channels.saturating_mul(bits_per_sample / 8).max(1);
    let byte_rate = sample_rate.saturating_mul(block_align as u32);

    let mut hdr = [0u8; 44];
    hdr[0..4].copy_from_slice(b"RIFF");
    hdr[4..8].copy_from_slice(&riff_size.to_le_bytes());
    hdr[8..12].copy_from_slice(b"WAVE");
    hdr[12..16].copy_from_slice(b"fmt ");
    hdr[16..20].copy_from_slice(&16u32.to_le_bytes());
    hdr[20..22].copy_from_slice(&1u16.to_le_bytes()); // Linear PCM
    hdr[22..24].copy_from_slice(&channels.to_le_bytes());
    hdr[24..28].copy_from_slice(&sample_rate.to_le_bytes());
    hdr[28..32].copy_from_slice(&byte_rate.to_le_bytes());
    hdr[32..34].copy_from_slice(&block_align.to_le_bytes());
    hdr[34..36].copy_from_slice(&bits_per_sample.to_le_bytes());
    hdr[36..40].copy_from_slice(b"data");
    hdr[40..44].copy_from_slice(&clamped_data.to_le_bytes());
    hdr
}

/// Stream an uncompressed 1-bit stereo SACD `.iso` track directly as a spec-compliant Sony `.dsf`
/// (`audio/x-dsf`) with full HTTP `200 OK` / `206 Partial Content` / `416 Range Not Satisfiable`
/// support and zero full-file RAM buffering. Returns `Ok(false)` BEFORE sending HTTP headers if
/// the ISO uses DST compression so the caller seamlessly falls back to `stream_virtual_track_wav`.
async fn stream_sacd_virtual_dsf_track(
    stream: &mut TcpStream,
    phys_path: PathBuf,
    track_no: u32,
    range_hdr: Option<&str>,
) -> AppResult<bool> {
    let open_path = phys_path.clone();
    let reader_opt = tokio::task::spawn_blocking(move || {
        crate::audio::sacd_iso::SacdVirtualDsfReader::open(&open_path, track_no).ok()
    })
    .await
    .map_err(|e| AppError::Internal(format!("SACD 虚拟 DSF 轨道打开失败: {e}")))?;

    let Some(mut dsf_reader) = reader_opt else {
        return Ok(false);
    };

    let total_len = dsf_reader.total_len();
    let (status_line, start, end, content_range_hdr) =
        match parse_http_byte_range(range_hdr, total_len) {
            ByteRangeOutcome::Unsatisfiable => {
                write_416_range_not_satisfiable(stream, total_len).await?;
                return Ok(true);
            }
            ByteRangeOutcome::Full => ("200 OK", 0u64, total_len.saturating_sub(1), String::new()),
            ByteRangeOutcome::Partial { start, end } => (
                "206 Partial Content",
                start,
                end,
                format!("Content-Range: bytes {start}-{end}/{total_len}\r\n"),
            ),
        };

    let send_len = if total_len == 0 {
        0
    } else {
        end.saturating_sub(start).saturating_add(1)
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

    if send_len > 0 {
        let (tx, mut rx) = tokio::sync::mpsc::channel::<Vec<u8>>(2);
        let producer = tokio::task::spawn_blocking(move || {
            use std::io::{Read, Seek};
            if start > 0 && dsf_reader.seek(SeekFrom::Start(start)).is_err() {
                return;
            }
            let mut left = send_len;
            let mut buf = vec![0u8; STREAM_BUF_BYTES];
            while left > 0 {
                let want = (left as usize).min(buf.len());
                match dsf_reader.read(&mut buf[..want]) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if tx.blocking_send(buf[..n].to_vec()).is_err() {
                            break;
                        }
                        left = left.saturating_sub(n as u64);
                    }
                }
            }
        });

        while let Some(chunk) = rx.recv().await {
            write_all_with_timeout(stream, &chunk).await?;
        }
        let _ = producer.await;
    }

    stream.flush().await?;
    Ok(true)
}

async fn stream_virtual_track_wav(
    stream: &mut TcpStream,
    track: LocalTrack,
    range_hdr: Option<&str>,
) -> AppResult<()> {
    let phys_path = crate::audio::scanner::extract_physical_path_from_uri_or_path(&track.file_path);
    let track_start_secs = track.start_secs.max(0.0);
    let track_end_opt = track.end_secs.filter(|&e| e > track_start_secs);
    let cue_path = track.cue_path.clone();
    let probe_path = phys_path.clone();

    let (sample_rate, channels, bits_per_sample, bytes_per_frame, pcm_data_bytes) =
        tokio::task::spawn_blocking(move || -> AppResult<(u32, u16, u16, usize, u64)> {
            let opts = DecoderOpenOptions {
                dsd_output_mode: "pcm".to_string(),
                bit_perfect_mode: true,
                direct_or_exclusive: false,
                hardware_supports_dop: false,
                hardware_supports_native_dsd: false,
                prefer_32bit_container: false,
                channel_guard_enabled: true,
                dsd_pcm_target_rate: 88_200,
                supported_sample_rates: Vec::new(),
                sacd_track_no: None,
                cue_path,
                start_secs: track_start_secs,
            };
            let dec = AudioDecoder::open(&probe_path, &opts)?;
            let spec = dec.spec().clone();
            let dur_secs = if let Some(end_s) = track_end_opt {
                (end_s - track_start_secs).max(0.05)
            } else if track.duration_secs > 0.05 {
                track.duration_secs
            } else if spec.duration_secs > track_start_secs {
                (spec.duration_secs - track_start_secs).max(0.05)
            } else {
                1.0
            };
            let frames = ((dur_secs * (spec.output_sample_rate as f64)).round() as u64).max(1);
            let bpf = spec.bytes_per_frame.max(2);
            let total_pcm = frames.saturating_mul(bpf as u64);
            Ok((
                spec.output_sample_rate,
                spec.channels,
                spec.output_format.bit_depth(),
                bpf,
                total_pcm,
            ))
        })
        .await
        .map_err(|e| AppError::Internal(format!("虚拟音轨流式解码初始化失败: {e}")))??;

    let total_len = 44u64.saturating_add(pcm_data_bytes);
    let (status_line, start, end, content_range_hdr) = match parse_http_byte_range(range_hdr, total_len) {
        ByteRangeOutcome::Unsatisfiable => {
            return write_416_range_not_satisfiable(stream, total_len).await;
        }
        ByteRangeOutcome::Full => ("200 OK", 0u64, total_len - 1, String::new()),
        ByteRangeOutcome::Partial { start, end } => (
            "206 Partial Content",
            start,
            end,
            format!("Content-Range: bytes {start}-{end}/{total_len}\r\n"),
        ),
    };

    let send_len = end.saturating_sub(start).saturating_add(1);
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

    let wav_hdr = build_pcm_wav_header(sample_rate, channels, bits_per_sample, pcm_data_bytes);
    let mut cursor = start;
    let mut remaining = send_len;

    if cursor < 44 && remaining > 0 {
        let hdr_start = cursor as usize;
        let hdr_take = (44 - hdr_start).min(remaining as usize);
        write_all_with_timeout(stream, &wav_hdr[hdr_start..hdr_start + hdr_take]).await?;
        cursor += hdr_take as u64;
        remaining -= hdr_take as u64;
    }

    if remaining > 0 {
        let pcm_byte_offset = cursor.saturating_sub(44);
        let frame_offset = pcm_byte_offset / (bytes_per_frame as u64);
        let sub_frame_skip = (pcm_byte_offset % (bytes_per_frame as u64)) as usize;
        let seek_secs = track_start_secs + (frame_offset as f64) / (sample_rate.max(1) as f64);

        let (tx, mut rx) = tokio::sync::mpsc::channel::<Vec<u8>>(2);
        let cue_for_dec = track.cue_path.clone();
        let dec_path = phys_path.clone();
        let producer = tokio::task::spawn_blocking(move || {
            let opts = DecoderOpenOptions {
                dsd_output_mode: "pcm".to_string(),
                bit_perfect_mode: true,
                direct_or_exclusive: false,
                hardware_supports_dop: false,
                hardware_supports_native_dsd: false,
                prefer_32bit_container: false,
                channel_guard_enabled: true,
                dsd_pcm_target_rate: 88_200,
                supported_sample_rates: Vec::new(),
                sacd_track_no: None,
                cue_path: cue_for_dec,
                start_secs: seek_secs,
            };
            let Ok(mut dec) = AudioDecoder::open(&dec_path, &opts) else {
                return;
            };
            if seek_secs > 0.001 {
                let _ = dec.seek_secs(seek_secs);
            }
            let mut left = remaining;
            let mut skip = sub_frame_skip;
            let mut buf = vec![0u8; STREAM_BUF_BYTES];
            while left > 0 {
                let n = match dec.pull_bytes(&mut buf) {
                    Ok(n) if n > 0 => n,
                    _ => break,
                };
                let slice = if skip > 0 {
                    if skip >= n {
                        skip -= n;
                        continue;
                    }
                    let s = &buf[skip..n];
                    skip = 0;
                    s
                } else {
                    &buf[..n]
                };
                let take = (left as usize).min(slice.len());
                if take == 0 {
                    break;
                }
                if tx.blocking_send(slice[..take].to_vec()).is_err() {
                    break;
                }
                left -= take as u64;
            }
            // Pad exact remaining tail with zero silence if decoder stopped a few samples early
            while left > 0 {
                let take = (left as usize).min(STREAM_BUF_BYTES);
                if tx.blocking_send(vec![0u8; take]).is_err() {
                    break;
                }
                left -= take as u64;
            }
        });

        while let Some(chunk) = rx.recv().await {
            write_all_with_timeout(stream, &chunk).await?;
        }
        let _ = producer.await;
    }

    stream.flush().await?;
    Ok(())
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LanFavoriteTrackRef {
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
struct LanFavoriteAlbumRef {
    #[serde(default, alias = "relativeDir", alias = "path", alias = "folderPath")]
    relative_path: Option<String>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    artist: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LanFavoritesSyncPayload {
    #[serde(default)]
    tracks: Vec<LanFavoriteTrackRef>,
    #[serde(default)]
    albums: Vec<LanFavoriteAlbumRef>,
}

fn sync_lan_favorites_into_db(
    db: &Database,
    target_root: &Path,
    payload: LanFavoritesSyncPayload,
) -> AppResult<serde_json::Value> {
    let all_albums = db.list_local_albums(None, None, false)?;
    let mut album_titles_by_id: HashMap<String, String> = HashMap::with_capacity(all_albums.len());
    let mut album_rel_index: HashMap<String, String> = HashMap::with_capacity(all_albums.len() * 2);
    let mut album_meta_index: HashMap<(String, String), String> = HashMap::new();

    for alb in &all_albums {
        album_titles_by_id.insert(alb.id.clone(), alb.title.clone());
        let rel = compute_relative_dir_for_lan(target_root, &alb.folder_path);
        let rel_key = normalize_rel_lookup_key(&rel);
        if !rel_key.is_empty() {
            album_rel_index
                .entry(rel_key)
                .or_insert_with(|| alb.id.clone());
        }
        let leaf_key = normalize_rel_lookup_key(&compute_folder_leaf_name(
            &alb.folder_path,
            &rel,
            &alb.title,
        ));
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
    let all_tracks = db.list_all_local_tracks_batch()?;

    let mut track_rel_index: HashMap<String, String> = HashMap::with_capacity(all_tracks.len() * 2);
    let mut track_suffix2_index: HashMap<String, String> = HashMap::new();
    let mut track_full_meta_index: HashMap<(String, String, String), String> = HashMap::new();
    let mut track_ta_index: HashMap<(String, String), String> = HashMap::new();

    for tr in &all_tracks {
        let rel = compute_track_relative_path_for_lan(target_root, tr);
        let rel_key = normalize_rel_lookup_key(&rel);
        if !rel_key.is_empty() {
            track_rel_index
                .entry(rel_key.clone())
                .or_insert_with(|| tr.id.clone());
            let segs: Vec<&str> = rel_key.split('/').filter(|s| !s.is_empty()).collect();
            if segs.len() >= 2 {
                let s2 = format!("{}/{}", segs[segs.len() - 2], segs[segs.len() - 1]);
                track_suffix2_index
                    .entry(s2)
                    .or_insert_with(|| tr.id.clone());
            }
        }
        let phys = crate::audio::scanner::extract_physical_path_from_uri_or_path(&tr.file_path);
        let phys_key = normalize_rel_lookup_key(&phys.to_string_lossy());
        if !phys_key.is_empty() {
            track_rel_index
                .entry(phys_key.clone())
                .or_insert_with(|| tr.id.clone());
            let segs: Vec<&str> = phys_key.split('/').filter(|s| !s.is_empty()).collect();
            if segs.len() >= 2 {
                let s2 = format!("{}/{}", segs[segs.len() - 2], segs[segs.len() - 1]);
                track_suffix2_index
                    .entry(s2)
                    .or_insert_with(|| tr.id.clone());
            }
        }

        let tn = normalize_meta_match_token(&tr.title);
        let an = normalize_meta_match_token(&tr.artist);
        let aln = album_titles_by_id
            .get(&tr.album_id)
            .map(|s| normalize_meta_match_token(s))
            .unwrap_or_default();
        if !tn.is_empty() {
            track_full_meta_index
                .entry((tn.clone(), an.clone(), aln))
                .or_insert_with(|| tr.id.clone());
            track_ta_index
                .entry((tn, an))
                .or_insert_with(|| tr.id.clone());
        }
    }

    let mut matched_track_ids: Vec<String> = Vec::new();
    let mut seen_tids: HashSet<String> = HashSet::new();
    for item in &payload.tracks {
        let mut resolved: Option<String> = None;
        if let Some(ref raw_rel) = item.relative_path {
            let key = normalize_rel_lookup_key(raw_rel);
            resolved = track_rel_index.get(&key).cloned().or_else(|| {
                let segs: Vec<&str> = key.split('/').filter(|s| !s.is_empty()).collect();
                if segs.len() >= 2 {
                    let s2 = format!("{}/{}", segs[segs.len() - 2], segs[segs.len() - 1]);
                    track_suffix2_index.get(&s2).cloned()
                } else {
                    None
                }
            });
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
        if let Some(tid) = resolved {
            if seen_tids.insert(tid.clone()) {
                matched_track_ids.push(tid);
            }
        }
    }

    let mut matched_album_ids: Vec<String> = Vec::new();
    let mut seen_aids: HashSet<String> = HashSet::new();
    for item in &payload.albums {
        let mut resolved: Option<String> = None;
        if let Some(ref raw_rel) = item.relative_path {
            let key = normalize_rel_lookup_key(raw_rel);
            resolved = album_rel_index.get(&key).cloned().or_else(|| {
                key.rsplit('/')
                    .next()
                    .and_then(|leaf| album_rel_index.get(leaf).cloned())
            });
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
            if seen_aids.insert(aid.clone()) {
                matched_album_ids.push(aid);
            }
        }
    }

    let added_tracks = if matched_track_ids.is_empty() {
        0
    } else {
        db.set_tracks_favorite_batch(&matched_track_ids, true)?
    };
    let added_albums = if matched_album_ids.is_empty() {
        0
    } else {
        db.set_albums_favorite_batch(&matched_album_ids, true)?
    };

    let merged_tracks = db.list_favorite_tracks().unwrap_or_default();
    let merged_albums = db.list_local_albums(None, None, true).unwrap_or_default();

    let merged_tracks_json: Vec<serde_json::Value> = merged_tracks
        .iter()
        .map(|tr| {
            let rel = compute_track_relative_path_for_lan(target_root, tr);
            let album_title = album_titles_by_id
                .get(&tr.album_id)
                .cloned()
                .unwrap_or_default();
            serde_json::json!({
                "id": tr.id,
                "albumId": tr.album_id,
                "relativePath": rel,
                "title": tr.title,
                "artist": tr.artist,
                "album": album_title,
            })
        })
        .collect();

    let merged_albums_json: Vec<serde_json::Value> = merged_albums
        .iter()
        .map(|alb| {
            let rel = compute_relative_dir_for_lan(target_root, &alb.folder_path);
            serde_json::json!({
                "id": alb.id,
                "relativeDir": rel,
                "relativePath": rel,
                "folderName": compute_folder_leaf_name(&alb.folder_path, &rel, &alb.title),
                "title": alb.title,
                "artist": alb.artist,
            })
        })
        .collect();

    Ok(serde_json::json!({
        "ok": true,
        "addedTracks": added_tracks,
        "addedAlbums": added_albums,
        "tracks": merged_tracks_json,
        "albums": merged_albums_json,
    }))
}

#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
enum LanPlaylistTrackRef {
    PathOnly(String),
    Structured {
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

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LanPlaylistItemPayload {
    #[serde(default)]
    name: String,
    #[serde(default)]
    m3u8: Option<String>,
    #[serde(default)]
    tracks: Vec<LanPlaylistTrackRef>,
    #[serde(default = "default_playlist_replace")]
    replace: bool,
}

const fn default_playlist_replace() -> bool {
    true
}

#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
enum LanPlaylistSyncPayload {
    Batch { playlists: Vec<LanPlaylistItemPayload> },
    Single(LanPlaylistItemPayload),
}

fn normalize_meta_match_token(raw: &str) -> String {
    raw.trim()
        .chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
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
        out.push(decoded);
    }
    out
}

fn sync_lan_playlists_into_db(
    db: &Database,
    target_root: &Path,
    items: Vec<LanPlaylistItemPayload>,
) -> AppResult<Vec<serde_json::Value>> {
    let all_albums = db.list_local_albums(None, None, false)?;
    let mut album_titles_by_id: HashMap<String, String> = HashMap::with_capacity(all_albums.len());
    for alb in all_albums {
        album_titles_by_id.insert(alb.id.clone(), alb.title.clone());
    }
    let all_tracks = db.list_all_local_tracks_batch()?;

    let mut exact_rel_index: HashMap<String, String> = HashMap::with_capacity(all_tracks.len() * 2);
    let mut suffix2_index: HashMap<String, Vec<String>> = HashMap::new();
    let mut suffix3_index: HashMap<String, Vec<String>> = HashMap::new();
    let mut title_artist_index: HashMap<(String, String), String> = HashMap::new();
    let mut album_trackno_index: HashMap<(String, u32), String> = HashMap::new();

    for tr in &all_tracks {
        let phys = crate::audio::scanner::extract_physical_path_from_uri_or_path(&tr.file_path);
        let phys_norm = phys.to_string_lossy().replace('\\', "/");
        let full_key = normalize_rel_lookup_key(&phys_norm);
        if !full_key.is_empty() {
            exact_rel_index
                .entry(full_key.clone())
                .or_insert_with(|| tr.id.clone());
        }
        if let Ok(rel) = phys.strip_prefix(target_root) {
            let rel_key = normalize_rel_lookup_key(&rel.to_string_lossy());
            if !rel_key.is_empty() {
                exact_rel_index
                    .entry(rel_key)
                    .or_insert_with(|| tr.id.clone());
            }
        }
        let segs: Vec<&str> = full_key.split('/').filter(|s| !s.is_empty()).collect();
        if segs.len() >= 2 {
            let s2 = format!("{}/{}", segs[segs.len() - 2], segs[segs.len() - 1]);
            suffix2_index.entry(s2).or_default().push(tr.id.clone());
        }
        if segs.len() >= 3 {
            let s3 = format!(
                "{}/{}/{}",
                segs[segs.len() - 3],
                segs[segs.len() - 2],
                segs[segs.len() - 1]
            );
            suffix3_index.entry(s3).or_default().push(tr.id.clone());
        }
        let tn = normalize_meta_match_token(&tr.title);
        let an = normalize_meta_match_token(&tr.artist);
        if !tn.is_empty() {
            title_artist_index
                .entry((tn, an))
                .or_insert_with(|| tr.id.clone());
        }
        if let Some(alb_title) = album_titles_by_id.get(&tr.album_id) {
            let aln = normalize_meta_match_token(alb_title);
            if !aln.is_empty() && tr.track_no > 0 {
                album_trackno_index
                    .entry((aln, tr.track_no))
                    .or_insert_with(|| tr.id.clone());
            }
        }
    }

    let resolve_rel_path = |raw_rel: &str| -> Option<String> {
        let unified = raw_rel.trim().replace('\\', "/");
        let stripped = unified.trim_start_matches("./");
        let norm_key = normalize_rel_lookup_key(stripped);
        if let Some(tid) = exact_rel_index.get(&norm_key) {
            return Some(tid.clone());
        }
        if let Ok(sanitized) = sanitize_raw_relative_sync_path(stripped) {
            let san_key = normalize_rel_lookup_key(&sanitized.to_string_lossy());
            if let Some(tid) = exact_rel_index.get(&san_key) {
                return Some(tid.clone());
            }
            let segs: Vec<&str> = san_key.split('/').filter(|s| !s.is_empty()).collect();
            if segs.len() >= 3 {
                let s3 = format!(
                    "{}/{}/{}",
                    segs[segs.len() - 3],
                    segs[segs.len() - 2],
                    segs[segs.len() - 1]
                );
                if let Some(v) = suffix3_index.get(&s3).and_then(|v| v.first()) {
                    return Some(v.clone());
                }
            }
            if segs.len() >= 2 {
                let s2 = format!("{}/{}", segs[segs.len() - 2], segs[segs.len() - 1]);
                if let Some(v) = suffix2_index.get(&s2).and_then(|v| v.first()) {
                    return Some(v.clone());
                }
            }
        }
        let segs: Vec<&str> = norm_key.split('/').filter(|s| !s.is_empty()).collect();
        if segs.len() >= 3 {
            let s3 = format!(
                "{}/{}/{}",
                segs[segs.len() - 3],
                segs[segs.len() - 2],
                segs[segs.len() - 1]
            );
            if let Some(v) = suffix3_index.get(&s3).and_then(|v| v.first()) {
                return Some(v.clone());
            }
        }
        if segs.len() >= 2 {
            let s2 = format!("{}/{}", segs[segs.len() - 2], segs[segs.len() - 1]);
            if let Some(v) = suffix2_index.get(&s2).and_then(|v| v.first()) {
                return Some(v.clone());
            }
        }
        None
    };

    let existing_playlists = db.list_playlists().unwrap_or_default();
    let mut results = Vec::new();

    for item in items {
        let name = item.name.trim();
        if name.is_empty() {
            continue;
        }
        let mut matched_ids = Vec::new();
        let mut unmatched = Vec::new();

        if let Some(ref m3u8_text) = item.m3u8 {
            for line in parse_m3u8_track_lines(m3u8_text) {
                if let Some(tid) = resolve_rel_path(&line) {
                    matched_ids.push(tid);
                } else {
                    unmatched.push(line);
                }
            }
        }

        for entry in &item.tracks {
            match entry {
                LanPlaylistTrackRef::PathOnly(rel) => {
                    if let Some(tid) = resolve_rel_path(rel) {
                        matched_ids.push(tid);
                    } else {
                        unmatched.push(rel.clone());
                    }
                }
                LanPlaylistTrackRef::Structured {
                    rel,
                    title,
                    artist,
                    album,
                    track_no,
                } => {
                    let resolved = rel
                        .as_deref()
                        .and_then(resolve_rel_path)
                        .or_else(|| {
                            let tn = title.as_deref().map(normalize_meta_match_token)?;
                            if tn.is_empty() {
                                return None;
                            }
                            let an = artist
                                .as_deref()
                                .map(normalize_meta_match_token)
                                .unwrap_or_default();
                            title_artist_index.get(&(tn, an)).cloned()
                        })
                        .or_else(|| {
                            let aln = album.as_deref().map(normalize_meta_match_token)?;
                            let tno = (*track_no)?;
                            album_trackno_index.get(&(aln, tno)).cloned()
                        });
                    if let Some(tid) = resolved {
                        matched_ids.push(tid);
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

        let target_pl = if let Some(existing) = existing_playlists
            .iter()
            .find(|p| p.name.trim().eq_ignore_ascii_case(name))
        {
            existing.clone()
        } else {
            db.create_playlist(name)?
        };

        let track_count = if item.replace {
            db.replace_playlist_tracks(&target_pl.id, &matched_ids)?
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

fn build_lan_playlists_catalog_cached(
    db: &Database,
    metrics: &Arc<Mutex<SyncMetrics>>,
    target_root: &Path,
) -> AppResult<Vec<serde_json::Value>> {
    let cur_gen = db.library_generation();
    if cur_gen > 0 {
        let m = metrics.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(ref cached) = m.playlists_cache {
            if cached.library_gen == cur_gen && cached.target_root == target_root {
                return Ok(cached.items.clone());
            }
        }
    }

    let items = build_lan_playlists_catalog(db, target_root)?;
    if cur_gen > 0 {
        let mut m = metrics.lock().unwrap_or_else(|p| p.into_inner());
        m.playlists_cache = Some(CachedLanPlaylists {
            library_gen: cur_gen,
            target_root: target_root.to_path_buf(),
            items: items.clone(),
        });
    }
    Ok(items)
}

fn build_lan_playlists_catalog(db: &Database, target_root: &Path) -> AppResult<Vec<serde_json::Value>> {
    let playlists = db.list_playlists()?;
    if playlists.is_empty() {
        return Ok(Vec::new());
    }
    let albums = db.list_local_albums(None, None, false).unwrap_or_default();
    let album_titles: HashMap<String, String> =
        albums.into_iter().map(|a| (a.id, a.title)).collect();
    let tracks_by_playlist = db.list_all_playlist_tracks_by_playlist().unwrap_or_default();

    let mut phys_paths_seen: HashSet<String> = HashSet::new();
    let mut phys_paths: Vec<String> = Vec::new();
    for tracks in tracks_by_playlist.values() {
        for tr in tracks {
            let phys = crate::audio::scanner::extract_physical_path_from_uri_or_path(&tr.file_path);
            let phys_str = phys.to_string_lossy().into_owned();
            if !phys_str.is_empty() && phys_paths_seen.insert(phys_str.clone()) {
                phys_paths.push(phys_str);
            }
        }
    }
    let probe_sizes = db
        .load_probe_file_sizes_for_paths(&phys_paths)
        .unwrap_or_default();

    let mut out = Vec::with_capacity(playlists.len());
    for pl in playlists {
        let tracks = tracks_by_playlist
            .get(&pl.id)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let mut m3u8_lines = Vec::with_capacity(tracks.len() + 1);
        m3u8_lines.push("#EXTM3U".to_string());
        let mut track_items = Vec::with_capacity(tracks.len());
        for tr in tracks {
            let rel = compute_track_relative_path_for_lan(target_root, tr);
            if !rel.is_empty() {
                m3u8_lines.push(rel.clone());
            }
            let phys = crate::audio::scanner::extract_physical_path_from_uri_or_path(&tr.file_path);
            let phys_str = phys.to_string_lossy().into_owned();
            let sacd_virtual_dsf_len =
                resolve_sacd_iso_track_no(tr).and_then(|tno| probe_sacd_virtual_dsf_size(&phys, tno));
            let fsize = sacd_virtual_dsf_len.unwrap_or_else(|| {
                probe_sizes
                    .get(&phys_str)
                    .copied()
                    .or_else(|| std::fs::metadata(&phys).ok().map(|m| m.len()))
                    .unwrap_or(0)
            });
            let advertised_format = if sacd_virtual_dsf_len.is_some() {
                "DSF".to_string()
            } else {
                tr.format.clone()
            };
            let file_name = Path::new(&rel)
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or(&tr.title)
                .to_string();
            let album_title = album_titles
                .get(&tr.album_id)
                .cloned()
                .unwrap_or_default();
            track_items.push(serde_json::json!({
                "id": tr.id,
                "albumId": tr.album_id,
                "title": tr.title,
                "artist": tr.artist,
                "album": album_title,
                "trackNo": tr.track_no,
                "discNo": tr.disc_no.max(1),
                "relativePath": rel,
                "fileName": file_name,
                "format": advertised_format,
                "sampleRate": tr.sample_rate,
                "bitDepth": if sacd_virtual_dsf_len.is_some() { 1 } else { tr.bit_depth },
                "durationSecs": tr.duration_secs,
                "sizeBytes": fsize,
                "streamUrl": format!("/api/stream?trackId={}", urlencoding::encode(&tr.id)),
            }));
        }
        out.push(serde_json::json!({
            "id": pl.id,
            "name": pl.name,
            "trackCount": track_items.len(),
            "createdAt": pl.created_at,
            "m3u8": m3u8_lines.join("\n"),
            "tracks": track_items,
        }));
    }
    Ok(out)
}

#[allow(clippy::too_many_arguments)]
async fn handle_http_connection(
    stream: TcpStream,
    peer_addr: SocketAddr,
    target_root: Arc<PathBuf>,
    metrics: Arc<Mutex<SyncMetrics>>,
    sink: Arc<dyn EventSink>,
    db_opt: Option<Database>,
    handoff_opt: Option<Arc<dyn LanHandoffBridge>>,
    debouncer: Arc<AlbumImportDebouncer>,
    active_tmp_paths: Arc<Mutex<HashSet<String>>>,
    upload_sem: Arc<Semaphore>,
) -> AppResult<()> {
    let mut reader = BufReader::with_capacity(STREAM_BUF_BYTES, stream);
    let head = match read_request_head(&mut reader).await {
        Ok(Some(h)) => h,
        Ok(None) => return Ok(()),
        Err(err) => {
            let status_line = match &err {
                AppError::SecurityViolation(_) => "431 Request Header Fields Too Large",
                AppError::Network(_) => "408 Request Timeout",
                _ => "400 Bad Request",
            };
            let _ = tokio::time::timeout(
                Duration::from_secs(2),
                write_error_response(reader.get_mut(), status_line, err.code(), &err.to_string()),
            )
            .await;
            return Err(err);
        }
    };

    if head.method == "OPTIONS" {
        write_cors_preflight(reader.get_mut()).await?;
        return Ok(());
    }

    // Serve the self-contained dark-graphite drag-and-drop web UI without requiring a PIN first.
    if head.method == "GET" && (head.path == "/" || head.path == "/index.html") {
        write_html_response(reader.get_mut(), LAN_WEB_UI_HTML).await?;
        return Ok(());
    }

    // Verify 4-digit pairing PIN (`X-HiRes-Pin` header or `?pin=` query param) for all `/api/*` routes.
    if head.path.starts_with("/api/") {
        let expected_pin = {
            let m = metrics.lock().unwrap_or_else(|p| p.into_inner());
            m.pairing_pin.clone()
        };
        let provided_pin = head.pin_header.clone().or_else(|| {
            extract_query_param(&head.query, "pin")
                .and_then(|v| urlencoding::decode(&v).ok().map(|c| c.into_owned()))
        });
        let pin_ok = provided_pin
            .as_deref()
            .map(|p| verify_pin_constant_time(&expected_pin, p))
            .unwrap_or(false);
        if !pin_ok {
            write_error_response(
                reader.get_mut(),
                "401 Unauthorized",
                "UNAUTHORIZED",
                "配对 PIN 无效或缺失，请输入 DAP 屏幕上显示的 4 位配对码",
            )
            .await?;
            return Ok(());
        }
    }

    if head.expect_continue {
        write_all_with_timeout(reader.get_mut(), b"HTTP/1.1 100 Continue\r\n\r\n").await?;
        reader.get_mut().flush().await?;
    }

    let peer_ip = normalize_peer_ip(peer_addr);

    match (head.method.as_str(), head.path.as_str()) {
        ("GET", "/api/status") => {
            let (status, last_ip, dev_name, dev_id, udp_port) = {
                let m = metrics.lock().unwrap_or_else(|p| p.into_inner());
                (
                    m.status.clone(),
                    m.last_client_ip.clone(),
                    m.device_name.clone(),
                    m.device_id.clone(),
                    m.discovery_udp_port,
                )
            };
            let (total_bytes, free_bytes, _) = dual_storage::query_volume_space(&target_root);
            // Do NOT echo the pairing PIN over HTTP JSON; it is only exposed via local status_json()/getter.
            let mut payload = build_lan_status_json(&status, &last_ip, None);
            if let Some(obj) = payload.as_object_mut() {
                obj.insert(
                    "protocolVersion".to_string(),
                    serde_json::json!(LAN_PROTOCOL_VERSION),
                );
                obj.insert("deviceName".to_string(), serde_json::json!(dev_name));
                obj.insert("deviceId".to_string(), serde_json::json!(dev_id));
                obj.insert("discoveryUdpPort".to_string(), serde_json::json!(udp_port));
                obj.insert("freeBytes".to_string(), serde_json::json!(free_bytes));
                obj.insert("totalBytes".to_string(), serde_json::json!(total_bytes));
                obj.insert(
                    "minReserveBytes".to_string(),
                    serde_json::json!(MIN_FREE_SPACE_RESERVE_BYTES),
                );
                obj.insert(
                    "idleTimeoutSecs".to_string(),
                    serde_json::json!(DEFAULT_IDLE_TIMEOUT_SECS),
                );
            }
            write_json_response(reader.get_mut(), "200 OK", &payload).await?;
        }

        ("GET", "/api/library") => {
            let (dev_name, dev_id) = {
                let mut m = metrics.lock().unwrap_or_else(|p| p.into_inner());
                if m.last_client_ip.is_none() {
                    m.last_client_ip = Some(peer_ip.clone());
                }
                (m.device_name.clone(), m.device_id.clone())
            };
            let root_clone = Arc::clone(&target_root);
            let db_clone = db_opt.clone();
            let metrics_clone = Arc::clone(&metrics);
            let payload = tokio::task::spawn_blocking(move || {
                build_lan_library_manifest_cached(
                    db_clone.as_ref(),
                    &metrics_clone,
                    &root_clone,
                    &dev_name,
                    &dev_id,
                )
            })
            .await
            .map_err(|e| AppError::Internal(format!("生成局域网曲库清单失败: {e}")))??;
            write_json_response(reader.get_mut(), "200 OK", &payload).await?;
        }

        ("GET", "/api/album") => {
            let Some(db_for_album) = db_opt.clone() else {
                write_error_response(
                    reader.get_mut(),
                    "503 Service Unavailable",
                    "DB_UNAVAILABLE",
                    "本地曲库数据库尚未就绪",
                )
                .await?;
                return Ok(());
            };
            let album_id = extract_query_param(&head.query, "id")
                .or_else(|| extract_query_param(&head.query, "albumId"))
                .and_then(|v| urlencoding::decode(&v).ok().map(|c| c.into_owned()))
                .filter(|s| !s.trim().is_empty());
            let Some(album_id) = album_id else {
                write_error_response(
                    reader.get_mut(),
                    "400 Bad Request",
                    "INVALID_INPUT",
                    "缺少 id 参数",
                )
                .await?;
                return Ok(());
            };
            let root_clone = Arc::clone(&target_root);
            let detail = tokio::task::spawn_blocking(move || {
                build_lan_album_detail(&db_for_album, &root_clone, &album_id)
            })
            .await
            .map_err(|e| AppError::Internal(format!("读取专辑详情失败: {e}")))??;
            match detail {
                Some(payload) => write_json_response(reader.get_mut(), "200 OK", &payload).await?,
                None => {
                    write_error_response(
                        reader.get_mut(),
                        "404 Not Found",
                        "NOT_FOUND",
                        "未找到对应专辑",
                    )
                    .await?
                }
            }
        }

        ("GET", "/api/cover") => {
            let Some(db_for_cover) = db_opt.clone() else {
                write_error_response(
                    reader.get_mut(),
                    "503 Service Unavailable",
                    "DB_UNAVAILABLE",
                    "本地曲库数据库尚未就绪",
                )
                .await?;
                return Ok(());
            };
            let album_id = extract_query_param(&head.query, "albumId")
                .or_else(|| extract_query_param(&head.query, "id"))
                .and_then(|v| urlencoding::decode(&v).ok().map(|c| c.into_owned()))
                .filter(|s| !s.trim().is_empty());
            let Some(album_id) = album_id else {
                write_error_response(
                    reader.get_mut(),
                    "400 Bad Request",
                    "INVALID_INPUT",
                    "缺少 albumId 参数",
                )
                .await?;
                return Ok(());
            };
            let resolved = tokio::task::spawn_blocking(move || {
                resolve_lan_album_cover(&db_for_cover, &album_id)
            })
            .await
            .map_err(|e| AppError::Internal(format!("解析专辑封面失败: {e}")))??;

            match resolved {
                Some(ResolvedLanCover::Bytes { data, mime }) => {
                    let header = format!(
                        "HTTP/1.1 200 OK\r\n\
                         Content-Type: {mime}\r\n\
                         Content-Length: {}\r\n\
                         Cache-Control: private, max-age=3600\r\n\
                         Access-Control-Allow-Origin: *\r\n\
                         Connection: close\r\n\r\n",
                        data.len()
                    );
                    write_all_with_timeout(reader.get_mut(), header.as_bytes()).await?;
                    write_all_with_timeout(reader.get_mut(), &data).await?;
                    reader.get_mut().flush().await?;
                }
                Some(ResolvedLanCover::File { path, mime }) => {
                    let meta = fs::metadata(&path).await?;
                    let total_len = meta.len();
                    let header = format!(
                        "HTTP/1.1 200 OK\r\n\
                         Content-Type: {mime}\r\n\
                         Content-Length: {total_len}\r\n\
                         Cache-Control: private, max-age=3600\r\n\
                         Access-Control-Allow-Origin: *\r\n\
                         Connection: close\r\n\r\n"
                    );
                    write_all_with_timeout(reader.get_mut(), header.as_bytes()).await?;
                    let mut file = File::open(&path).await?;
                    let mut buf = vec![0u8; STREAM_BUF_BYTES];
                    loop {
                        let n = file.read(&mut buf).await?;
                        if n == 0 {
                            break;
                        }
                        write_all_with_timeout(reader.get_mut(), &buf[..n]).await?;
                    }
                    reader.get_mut().flush().await?;
                }
                None => {
                    write_error_response(
                        reader.get_mut(),
                        "404 Not Found",
                        "NOT_FOUND",
                        "该专辑无可用封面",
                    )
                    .await?;
                }
            }
        }

        ("GET", "/api/stream") => {
            let Some(db_for_stream) = db_opt.clone() else {
                write_error_response(
                    reader.get_mut(),
                    "503 Service Unavailable",
                    "DB_UNAVAILABLE",
                    "本地曲库数据库尚未就绪",
                )
                .await?;
                return Ok(());
            };
            let track_id = extract_query_param(&head.query, "trackId")
                .or_else(|| extract_query_param(&head.query, "id"))
                .and_then(|v| urlencoding::decode(&v).ok().map(|c| c.into_owned()))
                .filter(|s| !s.trim().is_empty());
            let Some(track_id) = track_id else {
                write_error_response(
                    reader.get_mut(),
                    "400 Bad Request",
                    "INVALID_INPUT",
                    "缺少 trackId 参数",
                )
                .await?;
                return Ok(());
            };
            let raw_mode = extract_query_param(&head.query, "raw")
                .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));
            let track_opt = tokio::task::spawn_blocking(move || db_for_stream.get_local_track(&track_id))
                .await
                .map_err(|e| AppError::Internal(format!("读取曲目失败: {e}")))??;
            let Some(track) = track_opt else {
                write_error_response(
                    reader.get_mut(),
                    "404 Not Found",
                    "NOT_FOUND",
                    "未找到对应曲目",
                )
                .await?;
                return Ok(());
            };

            let phys_path =
                crate::audio::scanner::extract_physical_path_from_uri_or_path(&track.file_path);
            if !phys_path.is_file() {
                write_error_response(
                    reader.get_mut(),
                    "404 Not Found",
                    "FILE_NOT_FOUND",
                    "目标音频文件不存在或存储介质未挂载",
                )
                .await?;
                return Ok(());
            }

            let is_virtual = track.cue_path.is_some()
                || track.start_secs > 0.0
                || track.file_path.starts_with("sacd-iso://");
            if is_virtual && !raw_mode {
                let mut streamed_dsf = false;
                if let Some(sacd_tno) = resolve_sacd_iso_track_no(&track) {
                    streamed_dsf = stream_sacd_virtual_dsf_track(
                        reader.get_mut(),
                        phys_path.clone(),
                        sacd_tno,
                        head.range_header.as_deref(),
                    )
                    .await?;
                }
                if !streamed_dsf {
                    stream_virtual_track_wav(
                        reader.get_mut(),
                        track,
                        head.range_header.as_deref(),
                    )
                    .await?;
                }
            } else {
                stream_physical_audio_file(
                    reader.get_mut(),
                    &phys_path,
                    head.range_header.as_deref(),
                )
                .await?;
            }
        }

        ("GET", "/api/lyrics") => {
            let Some(db_for_lyrics) = db_opt.clone() else {
                write_error_response(
                    reader.get_mut(),
                    "503 Service Unavailable",
                    "DB_UNAVAILABLE",
                    "本地曲库数据库尚未就绪",
                )
                .await?;
                return Ok(());
            };
            let track_id = extract_query_param(&head.query, "trackId")
                .or_else(|| extract_query_param(&head.query, "id"))
                .and_then(|v| urlencoding::decode(&v).ok().map(|c| c.into_owned()))
                .filter(|s| !s.trim().is_empty());
            let Some(track_id) = track_id else {
                write_error_response(
                    reader.get_mut(),
                    "400 Bad Request",
                    "INVALID_INPUT",
                    "缺少 trackId 参数",
                )
                .await?;
                return Ok(());
            };

            let payload = tokio::task::spawn_blocking(move || -> AppResult<Option<serde_json::Value>> {
                let Some(track) = db_for_lyrics.get_local_track(&track_id)? else {
                    return Ok(None);
                };
                let album_folder = db_for_lyrics
                    .get_local_album(&track.album_id)
                    .ok()
                    .flatten()
                    .map(|a| PathBuf::from(a.folder_path))
                    .or_else(|| Path::new(&track.file_path).parent().map(Path::to_path_buf));
                let hint = crate::forensic::media_assets::TrackLyricHint {
                    title: Some(&track.title),
                    artist: Some(&track.artist),
                    track_no: Some(track.track_no),
                    disc_no: Some(track.disc_no),
                    cue_path: track.cue_path.as_deref(),
                    is_virtual_slice: crate::audio::is_virtual_cue_or_iso_track(&track),
                };
                let assets = crate::forensic::media_assets::load_track_media_assets_for_track(
                    &track.id,
                    Path::new(&track.file_path),
                    album_folder.as_deref(),
                    None,
                    Some(&hint),
                );
                let offset_ms = db_for_lyrics
                    .get_track_lyric_offset_ms(&track.id)
                    .unwrap_or(0);
                let has_lyrics = !assets.synced_lyrics.is_empty() || assets.plain_lyrics.is_some();
                let synced_wire: Vec<serde_json::Value> = assets
                    .synced_lyrics
                    .iter()
                    .map(|l| {
                        serde_json::json!({
                            "timeSecs": l.time_secs,
                            "timeMs": (l.time_secs * 1000.0).round() as i64,
                            "text": l.text,
                        })
                    })
                    .collect();
                Ok(Some(serde_json::json!({
                    "ok": true,
                    "trackId": track.id,
                    "hasLyrics": has_lyrics,
                    "lyricSource": assets.lyric_source,
                    "lyricOffsetMs": offset_ms,
                    "syncedLyrics": synced_wire,
                    "plainLyrics": assets.plain_lyrics,
                })))
            })
            .await
            .map_err(|e| AppError::Internal(format!("读取歌词失败: {e}")))??;

            match payload {
                Some(body) => write_json_response(reader.get_mut(), "200 OK", &body).await?,
                None => {
                    write_error_response(
                        reader.get_mut(),
                        "404 Not Found",
                        "NOT_FOUND",
                        "未找到对应曲目",
                    )
                    .await?;
                }
            }
        }

        ("GET", "/api/booklet") => {
            let Some(db_for_booklet) = db_opt.clone() else {
                write_error_response(
                    reader.get_mut(),
                    "503 Service Unavailable",
                    "DB_UNAVAILABLE",
                    "本地曲库数据库尚未就绪",
                )
                .await?;
                return Ok(());
            };
            let album_id = extract_query_param(&head.query, "albumId")
                .or_else(|| extract_query_param(&head.query, "id"))
                .and_then(|v| urlencoding::decode(&v).ok().map(|c| c.into_owned()))
                .filter(|s| !s.trim().is_empty());
            let Some(album_id) = album_id else {
                write_error_response(
                    reader.get_mut(),
                    "400 Bad Request",
                    "INVALID_INPUT",
                    "缺少 albumId 参数",
                )
                .await?;
                return Ok(());
            };

            let payload = tokio::task::spawn_blocking(move || -> AppResult<Option<serde_json::Value>> {
                let Some(album) = db_for_booklet.get_local_album(&album_id)? else {
                    return Ok(None);
                };
                let folder = Path::new(&album.folder_path);
                let items = enumerate_album_booklet_files(folder);
                let encoded_aid = urlencoding::encode(&album.id);
                let booklets: Vec<serde_json::Value> = items
                    .iter()
                    .enumerate()
                    .map(|(idx, (_, fname, kind, mime, size_bytes))| {
                        serde_json::json!({
                            "index": idx,
                            "fileName": fname,
                            "kind": kind,
                            "mimeType": mime,
                            "sizeBytes": size_bytes,
                            "url": format!("/api/booklet/file?albumId={encoded_aid}&index={idx}"),
                        })
                    })
                    .collect();
                let rip_logs_raw = crate::forensic::media_assets::scan_album_rip_logs(folder);
                let rip_logs: Vec<serde_json::Value> = rip_logs_raw
                    .into_iter()
                    .map(|l| {
                        serde_json::json!({
                            "fileName": l.file_name,
                            "path": l.file_name,
                            "sizeBytes": l.size_bytes,
                            "ripper": l.ripper,
                            "toolHint": l.ripper,
                            "encoding": l.encoding,
                            "content": l.content,
                        })
                    })
                    .collect();
                Ok(Some(serde_json::json!({
                    "ok": true,
                    "albumId": album.id,
                    "albumTitle": album.title,
                    "booklets": booklets,
                    "files": booklets,
                    "ripLogs": rip_logs,
                })))
            })
            .await
            .map_err(|e| AppError::Internal(format!("读取画册清单失败: {e}")))??;

            match payload {
                Some(body) => write_json_response(reader.get_mut(), "200 OK", &body).await?,
                None => {
                    write_error_response(
                        reader.get_mut(),
                        "404 Not Found",
                        "NOT_FOUND",
                        "未找到对应专辑",
                    )
                    .await?;
                }
            }
        }

        ("GET" | "HEAD", "/api/booklet/file") => {
            if extract_query_param(&head.query, "path").is_some()
                || extract_query_param(&head.query, "filePath").is_some()
            {
                write_error_response(
                    reader.get_mut(),
                    "400 Bad Request",
                    "SECURITY_VIOLATION",
                    "禁止传递任意文件路径参数，请使用 albumId 与 index",
                )
                .await?;
                return Ok(());
            }
            let Some(db_for_bf) = db_opt.clone() else {
                write_error_response(
                    reader.get_mut(),
                    "503 Service Unavailable",
                    "DB_UNAVAILABLE",
                    "本地曲库数据库尚未就绪",
                )
                .await?;
                return Ok(());
            };
            let album_id = extract_query_param(&head.query, "albumId")
                .or_else(|| extract_query_param(&head.query, "id"))
                .and_then(|v| urlencoding::decode(&v).ok().map(|c| c.into_owned()))
                .filter(|s| !s.trim().is_empty());
            let index_opt = extract_query_param(&head.query, "index")
                .and_then(|v| v.trim().parse::<usize>().ok());
            let (Some(album_id), Some(index)) = (album_id, index_opt) else {
                write_error_response(
                    reader.get_mut(),
                    "400 Bad Request",
                    "INVALID_INPUT",
                    "缺少有效的 albumId 或 index 参数",
                )
                .await?;
                return Ok(());
            };
            let head_only = head.method == "HEAD";
            let resolved = tokio::task::spawn_blocking(move || -> AppResult<Option<(PathBuf, &'static str)>> {
                let Some(album) = db_for_bf.get_local_album(&album_id)? else {
                    return Ok(None);
                };
                let items = enumerate_album_booklet_files(Path::new(&album.folder_path));
                Ok(items.into_iter().nth(index).map(|(p, _, _, mime, _)| (p, mime)))
            })
            .await
            .map_err(|e| AppError::Internal(format!("解析画册文件失败: {e}")))??;

            match resolved {
                Some((phys_path, mime)) => {
                    stream_booklet_file_with_range(
                        reader.get_mut(),
                        &phys_path,
                        mime,
                        head.range_header.as_deref(),
                        head_only,
                    )
                    .await?;
                }
                None => {
                    write_error_response(
                        reader.get_mut(),
                        "404 Not Found",
                        "NOT_FOUND",
                        "未找到对应画册文件索引",
                    )
                    .await?;
                }
            }
        }

        ("POST", "/api/journal/sync") => {
            let dev_name = {
                let mut m = metrics.lock().unwrap_or_else(|p| p.into_inner());
                m.last_client_ip = Some(peer_ip.clone());
                m.device_name.clone()
            };
            let Some(db_for_journal) = db_opt.clone() else {
                write_error_response(
                    reader.get_mut(),
                    "503 Service Unavailable",
                    "DB_UNAVAILABLE",
                    "本地曲库数据库尚未就绪，无法同步典藏日志",
                )
                .await?;
                return Ok(());
            };
            let body_bytes = read_bounded_body(&mut reader, &head, MAX_DIFF_BODY_BYTES).await?;
            let incoming: crate::ecosystem::journal_sync::ListeningJournalBundle =
                if body_bytes.is_empty() {
                    crate::ecosystem::journal_sync::ListeningJournalBundle {
                        format_version: crate::ecosystem::journal_sync::JOURNAL_FORMAT_VERSION,
                        ..Default::default()
                    }
                } else {
                    let parsed = serde_json::from_slice::<serde_json::Value>(&body_bytes)
                        .ok()
                        .and_then(|raw_val| {
                            let target = raw_val
                                .get("journal")
                                .or_else(|| raw_val.get("bundle"))
                                .unwrap_or(&raw_val);
                            serde_json::from_value::<
                                crate::ecosystem::journal_sync::ListeningJournalBundle,
                            >(target.clone())
                            .ok()
                        });
                    match parsed {
                        Some(b) => b,
                        None => {
                            write_error_response(
                                reader.get_mut(),
                                "400 Bad Request",
                                "PARSE",
                                "无效的 /api/journal/sync JSON 请求体",
                            )
                            .await?;
                            return Ok(());
                        }
                    }
                };
            let (summary, merged_bundle) = tokio::task::spawn_blocking(move || {
                let summary =
                    crate::ecosystem::journal_sync::merge_listening_journal(&db_for_journal, &incoming)?;
                let bundle =
                    crate::ecosystem::journal_sync::export_listening_journal(&db_for_journal, &dev_name)?;
                Ok::<_, AppError>((summary, bundle))
            })
            .await
            .map_err(|e| AppError::Internal(format!("合并跨端典藏日志失败: {e}")))??;

            emit_event(
                sink.as_ref(),
                crate::ecosystem::journal_sync::LIBRARY_JOURNAL_SYNCED_EVENT,
                &serde_json::json!({
                    "summary": summary,
                    "clientIp": peer_ip,
                }),
            );
            write_json_response(
                reader.get_mut(),
                "200 OK",
                &serde_json::json!({
                    "ok": true,
                    "summary": summary,
                    "journal": merged_bundle,
                    "bundle": merged_bundle,
                }),
            )
            .await?;
        }

        ("POST", "/api/favorites/sync") => {
            {
                let mut m = metrics.lock().unwrap_or_else(|p| p.into_inner());
                m.last_client_ip = Some(peer_ip.clone());
            }
            let Some(db_for_fav) = db_opt.clone() else {
                write_error_response(
                    reader.get_mut(),
                    "503 Service Unavailable",
                    "DB_UNAVAILABLE",
                    "本地曲库数据库尚未就绪，无法同步收藏",
                )
                .await?;
                return Ok(());
            };
            let body_bytes = read_bounded_body(&mut reader, &head, MAX_DIFF_BODY_BYTES).await?;
            let payload: LanFavoritesSyncPayload = if body_bytes.is_empty() {
                LanFavoritesSyncPayload::default()
            } else {
                match serde_json::from_slice(&body_bytes) {
                    Ok(p) => p,
                    Err(_) => {
                        write_error_response(
                            reader.get_mut(),
                            "400 Bad Request",
                            "PARSE",
                            "无效的 /api/favorites/sync JSON 请求体",
                        )
                        .await?;
                        return Ok(());
                    }
                }
            };
            let root_clone = Arc::clone(&target_root);
            let resp = tokio::task::spawn_blocking(move || {
                sync_lan_favorites_into_db(&db_for_fav, &root_clone, payload)
            })
            .await
            .map_err(|e| AppError::Internal(format!("同步无线收藏失败: {e}")))??;

            emit_event(
                sink.as_ref(),
                LIBRARY_FAVORITES_SYNCED_EVENT,
                &serde_json::json!({
                    "addedTracks": resp["addedTracks"],
                    "addedAlbums": resp["addedAlbums"],
                    "clientIp": peer_ip,
                }),
            );
            write_json_response(reader.get_mut(), "200 OK", &resp).await?;
        }

        ("GET", "/api/playlists") => {
            let Some(db_for_pl) = db_opt.clone() else {
                write_error_response(
                    reader.get_mut(),
                    "503 Service Unavailable",
                    "DB_UNAVAILABLE",
                    "本地曲库数据库尚未就绪",
                )
                .await?;
                return Ok(());
            };
            let root_clone = Arc::clone(&target_root);
            let metrics_clone = Arc::clone(&metrics);
            let playlists = tokio::task::spawn_blocking(move || {
                build_lan_playlists_catalog_cached(&db_for_pl, &metrics_clone, &root_clone)
            })
            .await
            .map_err(|e| AppError::Internal(format!("读取歌单清单失败: {e}")))??;
            write_json_response(
                reader.get_mut(),
                "200 OK",
                &serde_json::json!({
                    "ok": true,
                    "playlists": playlists,
                }),
            )
            .await?;
        }

        ("GET", "/api/now-playing") => {
            let dev_name = {
                let mut m = metrics.lock().unwrap_or_else(|p| p.into_inner());
                if m.last_client_ip.is_none() {
                    m.last_client_ip = Some(peer_ip.clone());
                }
                m.device_name.clone()
            };
            let snap = if let Some(hb) = handoff_opt.clone() {
                let root_clone = Arc::clone(&target_root);
                tokio::task::spawn_blocking(move || hb.snapshot_now_playing(&root_clone, &dev_name))
                    .await
                    .map_err(|e| AppError::Internal(format!("读取当前播放状态失败: {e}")))?
            } else {
                NowPlayingWireSnapshot {
                    ok: true,
                    is_playing: false,
                    position_secs: 0.0,
                    duration_secs: 0.0,
                    loop_mode: "list".to_string(),
                    queue_index: 0,
                    device_name: dev_name,
                    output_device: String::new(),
                    bit_perfect: true,
                    signal_summary: String::new(),
                    cover_url: None,
                    volume_scalar: Some(1.0),
                    volume_locked_bit_perfect: true,
                    current_track: None,
                    queue: Vec::new(),
                }
            };
            write_json_response(reader.get_mut(), "200 OK", &snap).await?;
        }

        ("POST", "/api/handoff") => {
            {
                let mut m = metrics.lock().unwrap_or_else(|p| p.into_inner());
                m.last_client_ip = Some(peer_ip.clone());
            }
            let Some(hb) = handoff_opt.clone() else {
                write_error_response(
                    reader.get_mut(),
                    "503 Service Unavailable",
                    "HANDOFF_UNAVAILABLE",
                    "播放引擎尚未挂载接力通道",
                )
                .await?;
                return Ok(());
            };
            let body_bytes = read_bounded_body(&mut reader, &head, MAX_DIFF_BODY_BYTES).await?;
            let req: HandoffRequestWire = match serde_json::from_slice(&body_bytes) {
                Ok(r) => r,
                Err(_) => {
                    write_error_response(
                        reader.get_mut(),
                        "400 Bad Request",
                        "PARSE",
                        "无效的 /api/handoff JSON 请求体",
                    )
                    .await?;
                    return Ok(());
                }
            };
            let root_clone = Arc::clone(&target_root);
            let res = tokio::task::spawn_blocking(move || hb.receive_handoff(req, &root_clone))
                .await
                .map_err(|e| AppError::Internal(format!("执行跨端听歌接力失败: {e}")))?;
            match res {
                Ok(payload) => write_json_response(reader.get_mut(), "200 OK", &payload).await?,
                Err(err) => {
                    write_error_response(
                        reader.get_mut(),
                        "400 Bad Request",
                        err.code(),
                        &err.to_string(),
                    )
                    .await?;
                }
            }
        }

        ("POST", "/api/pause") | ("POST", "/api/playback/pause") => {
            if let Some(hb) = handoff_opt.clone() {
                let _ = tokio::task::spawn_blocking(move || hb.pause_for_handoff()).await;
            }
            write_json_response(
                reader.get_mut(),
                "200 OK",
                &serde_json::json!({ "ok": true }),
            )
            .await?;
        }

        ("POST", "/api/transport") => {
            let dev_name = {
                let mut m = metrics.lock().unwrap_or_else(|p| p.into_inner());
                m.last_client_ip = Some(peer_ip.clone());
                m.device_name.clone()
            };
            let Some(hb) = handoff_opt.clone() else {
                write_error_response(
                    reader.get_mut(),
                    "503 Service Unavailable",
                    "TRANSPORT_UNAVAILABLE",
                    "播放引擎尚未挂载远程遥控通道",
                )
                .await?;
                return Ok(());
            };
            let body_bytes = read_bounded_body(&mut reader, &head, MAX_DIFF_BODY_BYTES).await?;
            let cmd: LanTransportCommandWire = match serde_json::from_slice(&body_bytes) {
                Ok(c) => c,
                Err(_) => {
                    write_error_response(
                        reader.get_mut(),
                        "400 Bad Request",
                        "PARSE",
                        "无效的 /api/transport JSON 请求体",
                    )
                    .await?;
                    return Ok(());
                }
            };
            let root_clone = Arc::clone(&target_root);
            let res = tokio::task::spawn_blocking(move || {
                hb.execute_transport(cmd, &root_clone, &dev_name)
            })
            .await
            .map_err(|e| AppError::Internal(format!("执行远程播放控制失败: {e}")))?;
            match res {
                Ok(snap) => write_json_response(reader.get_mut(), "200 OK", &snap).await?,
                Err(err) => {
                    write_error_response(
                        reader.get_mut(),
                        "400 Bad Request",
                        err.code(),
                        &err.to_string(),
                    )
                    .await?;
                }
            }
        }

        ("POST", "/api/playlists/sync") => {
            {
                let mut m = metrics.lock().unwrap_or_else(|p| p.into_inner());
                m.last_client_ip = Some(peer_ip.clone());
            }
            let Some(db_for_sync) = db_opt.clone() else {
                write_error_response(
                    reader.get_mut(),
                    "503 Service Unavailable",
                    "DB_UNAVAILABLE",
                    "本地曲库数据库尚未就绪，无法同步歌单",
                )
                .await?;
                return Ok(());
            };
            let body_bytes = read_bounded_body(&mut reader, &head, MAX_DIFF_BODY_BYTES).await?;
            let items: Vec<LanPlaylistItemPayload> =
                if let Ok(parsed) = serde_json::from_slice::<LanPlaylistSyncPayload>(&body_bytes) {
                    match parsed {
                        LanPlaylistSyncPayload::Batch { playlists } => playlists,
                        LanPlaylistSyncPayload::Single(one) => vec![one],
                    }
                } else {
                    let raw_text = String::from_utf8_lossy(&body_bytes).into_owned();
                    let query_name = extract_query_param(&head.query, "name")
                        .and_then(|v| urlencoding::decode(&v).ok().map(|c| c.into_owned()))
                        .filter(|s| !s.trim().is_empty());
                    if let Some(name) = query_name {
                        vec![LanPlaylistItemPayload {
                            name,
                            m3u8: Some(raw_text),
                            tracks: Vec::new(),
                            replace: true,
                        }]
                    } else {
                        write_error_response(
                            reader.get_mut(),
                            "400 Bad Request",
                            "PARSE",
                            "无效的 /api/playlists/sync 请求体（请提供 JSON 或带 ?name= 的 M3U8 文本）",
                        )
                        .await?;
                        return Ok(());
                    }
                };

            let root_clone = Arc::clone(&target_root);
            let db_after = db_for_sync.clone();
            let metrics_clone = Arc::clone(&metrics);
            let (synced, all_playlists) = tokio::task::spawn_blocking(move || {
                let synced = sync_lan_playlists_into_db(&db_for_sync, &root_clone, items)?;
                let all_pl =
                    build_lan_playlists_catalog_cached(&db_after, &metrics_clone, &root_clone)
                        .unwrap_or_default();
                Ok::<_, AppError>((synced, all_pl))
            })
            .await
            .map_err(|e| AppError::Internal(format!("同步无线歌单失败: {e}")))??;

            if !synced.is_empty() {
                emit_event(
                    sink.as_ref(),
                    LIBRARY_PLAYLISTS_SYNCED_EVENT,
                    &serde_json::json!({
                        "syncedCount": synced.len(),
                        "playlists": synced,
                        "clientIp": peer_ip,
                    }),
                );
            }

            write_json_response(
                reader.get_mut(),
                "200 OK",
                &serde_json::json!({
                    "ok": true,
                    "syncedPlaylists": synced,
                    "playlists": all_playlists,
                }),
            )
            .await?;
        }

        ("POST", "/api/diff") => {
            {
                let mut m = metrics.lock().unwrap_or_else(|p| p.into_inner());
                if m.last_client_ip.is_none() {
                    m.last_client_ip = Some(peer_ip.clone());
                }
            }
            let body_bytes = read_bounded_body(&mut reader, &head, MAX_DIFF_BODY_BYTES).await?;
            let req: LanDiffRequest = if let Ok(obj) = serde_json::from_slice(&body_bytes) {
                obj
            } else if let Ok(arr) = serde_json::from_slice::<Vec<String>>(&body_bytes) {
                LanDiffRequest {
                    albums: arr,
                    files: Vec::new(),
                }
            } else {
                write_error_response(
                    reader.get_mut(),
                    "400 Bad Request",
                    "PARSE",
                    "无效的 /api/diff JSON 请求体",
                )
                .await?;
                return Ok(());
            };

            let root_clone = Arc::clone(&target_root);
            let resp =
                tokio::task::spawn_blocking(move || compute_diff_against_dir(&root_clone, &req))
                    .await
                    .map_err(|e| AppError::Internal(format!("diff 计算任务异常: {e}")))?;
            write_json_response(reader.get_mut(), "200 OK", &resp).await?;
        }

        ("PUT", "/api/upload") => {
            let Some(raw_rel) = head
                .rel_header
                .clone()
                .filter(|s| !s.trim().is_empty())
                .or_else(|| extract_query_param(&head.query, "rel"))
            else {
                write_error_response(
                    reader.get_mut(),
                    "400 Bad Request",
                    "INVALID_INPUT",
                    "缺少 rel 相对路径查询参数或 X-HiRes-Rel 请求头",
                )
                .await?;
                return Ok(());
            };

            let rel_path = match sanitize_relative_sync_path(&raw_rel) {
                Ok(p) => p,
                Err(err) => {
                    write_error_response(
                        reader.get_mut(),
                        "400 Bad Request",
                        err.code(),
                        &err.to_string(),
                    )
                    .await?;
                    return Ok(());
                }
            };

            if !is_allowed_upload_path(&rel_path) {
                write_error_response(
                    reader.get_mut(),
                    "400 Bad Request",
                    "UNSUPPORTED_FILE_TYPE",
                    "仅允许上传音频、封面、CUE 或歌词等受支持文件类型",
                )
                .await?;
                return Ok(());
            }

            if let Err(err) = verify_no_symlink_escape(&target_root, &rel_path) {
                write_error_response(
                    reader.get_mut(),
                    "400 Bad Request",
                    err.code(),
                    &err.to_string(),
                )
                .await?;
                return Ok(());
            }

            // Acquire bounded upload stream permit with a finite timeout so stalled uploads
            // never block callers indefinitely on slow exFAT MicroSD cards.
            let _upload_permit = match tokio::time::timeout(
                UPLOAD_PERMIT_ACQUIRE_TIMEOUT,
                upload_sem.acquire(),
            )
            .await
            {
                Ok(Ok(p)) => p,
                Ok(Err(_)) => {
                    return Err(AppError::Internal("LAN 上传并发队列已关闭".to_string()));
                }
                Err(_) => {
                    write_error_response(
                        reader.get_mut(),
                        "503 Service Unavailable",
                        "UPLOAD_BUSY",
                        "当前上传队列繁忙，请稍后重试",
                    )
                    .await?;
                    return Ok(());
                }
            };

            // `statvfs` free-space guard before creating temp files or accepting bytes.
            let (total_bytes, free_bytes, _) = dual_storage::query_volume_space(&target_root);
            if total_bytes > 0 {
                let needed = head
                    .content_length
                    .unwrap_or(0)
                    .saturating_add(MIN_FREE_SPACE_RESERVE_BYTES);
                if free_bytes < needed {
                    write_error_response(
                        reader.get_mut(),
                        "507 Insufficient Storage",
                        "INSUFFICIENT_STORAGE",
                        &format!(
                            "目标存储剩余空间不足（可用 {} 字节，需预留至少 {} MiB）",
                            free_bytes,
                            MIN_FREE_SPACE_RESERVE_BYTES / (1024 * 1024)
                        ),
                    )
                    .await?;
                    return Ok(());
                }
            }

            let dest_path = target_root.join(&rel_path);
            let Some(parent) = dest_path.parent() else {
                write_error_response(
                    reader.get_mut(),
                    "400 Bad Request",
                    "INVALID_INPUT",
                    "无效的目标父目录",
                )
                .await?;
                return Ok(());
            };
            fs::create_dir_all(parent).await?;
            // Re-verify after directory creation to eliminate TOCTOU symlink race before opening `.syncpart`.
            if let Err(err) = verify_no_symlink_escape(&target_root, &rel_path) {
                write_error_response(
                    reader.get_mut(),
                    "400 Bad Request",
                    err.code(),
                    &err.to_string(),
                )
                .await?;
                return Ok(());
            }

            let (scan_dir, album_key) = resolve_leaf_album_scan_dir(&target_root, &rel_path);

            let file_name = dest_path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("upload.bin");
            let tmp_path = parent.join(format!(
                ".{file_name}.{}.syncpart",
                uuid::Uuid::new_v4().simple()
            ));

            let rel_display = rel_path.to_string_lossy().replace('\\', "/");
            {
                let mut m = metrics.lock().unwrap_or_else(|p| p.into_inner());
                m.last_client_ip = Some(peer_ip.clone());
                m.status.current_file = Some(rel_display.clone());
                m.status.last_error = None;
            }

            debouncer.on_upload_begin(&scan_dir, &peer_ip);
            let mut cleanup_guard = UploadCleanupGuard::track(
                Arc::clone(&active_tmp_paths),
                tmp_path.clone(),
                Arc::clone(&debouncer),
                scan_dir.clone(),
            );

            let stream_res = stream_upload_to_file(
                &mut reader,
                &head,
                &target_root,
                &tmp_path,
                &metrics,
                sink.as_ref(),
            )
            .await;

            let written_bytes = match stream_res {
                Ok(n) => n,
                Err(err) => {
                    cleanup_guard.mark_failed_now();
                    let _ = fs::remove_file(&tmp_path).await;
                    let (snapshot, last_ip, pin) = {
                        let mut m = metrics.lock().unwrap_or_else(|p| p.into_inner());
                        m.status.last_error = Some(err.to_string());
                        m.status.current_file = None;
                        (m.status.clone(), m.last_client_ip.clone(), m.pairing_pin.clone())
                    };
                    emit_lan_sync_status(sink.as_ref(), &snapshot, &last_ip, Some(&pin));
                    let status_line = if err.to_string().contains("剩余空间不足") {
                        "507 Insufficient Storage"
                    } else {
                        "500 Internal Server Error"
                    };
                    write_error_response(
                        reader.get_mut(),
                        status_line,
                        err.code(),
                        &err.to_string(),
                    )
                    .await?;
                    return Ok(());
                }
            };

            if dest_path.exists() {
                let _ = fs::remove_file(&dest_path).await;
            }
            if let Err(err) = fs::rename(&tmp_path, &dest_path).await {
                cleanup_guard.mark_failed_now();
                let _ = fs::remove_file(&tmp_path).await;
                return Err(AppError::from(err));
            }
            cleanup_guard.commit();

            let (updated_status, last_ip, pin) = {
                let mut m = metrics.lock().unwrap_or_else(|p| p.into_inner());
                m.status.received_files = m.status.received_files.saturating_add(1);
                if !album_key.is_empty() && m.seen_album_dirs.insert(album_key) {
                    m.status.received_albums = m.status.received_albums.saturating_add(1);
                }
                m.status.current_file = None;
                (m.status.clone(), m.last_client_ip.clone(), m.pairing_pin.clone())
            };
            emit_lan_sync_status(sink.as_ref(), &updated_status, &last_ip, Some(&pin));

            debouncer.on_upload_succeeded(scan_dir, peer_ip.clone());

            write_json_response(
                reader.get_mut(),
                "200 OK",
                &serde_json::json!({
                    "ok": true,
                    "rel": rel_display,
                    "bytesWritten": written_bytes,
                    "destPath": dest_path.to_string_lossy(),
                    "clientIp": peer_ip,
                }),
            )
            .await?;
        }

        _ => {
            write_error_response(
                reader.get_mut(),
                "404 Not Found",
                "NOT_FOUND",
                "未找到对应的局域网同步接口",
            )
            .await?;
        }
    }

    Ok(())
}

async fn read_bounded_body(
    reader: &mut BufReader<TcpStream>,
    head: &ParsedRequestHead,
    max_bytes: usize,
) -> AppResult<Vec<u8>> {
    if head.is_chunked {
        let mut out = Vec::new();
        let mut size_line = String::with_capacity(64);
        loop {
            let got = read_bounded_line_with_timeout(
                reader,
                &mut size_line,
                MAX_CHUNK_LINE_BYTES,
                IDLE_CONNECTION_TIMEOUT,
                AppError::Parse("chunked 分块长度行过长".to_string()),
            )
            .await?;
            if got == 0 {
                break;
            }
            let hex_part = size_line.trim().split(';').next().unwrap_or("").trim();
            let chunk_len = usize::from_str_radix(hex_part, 16)
                .map_err(|_| AppError::Parse("无效的 chunked 长度".to_string()))?;
            if chunk_len == 0 {
                let mut crlf = String::with_capacity(16);
                let _ = read_bounded_line_with_timeout(
                    reader,
                    &mut crlf,
                    MAX_CHUNK_LINE_BYTES,
                    IDLE_CONNECTION_TIMEOUT,
                    AppError::Parse("chunked 结束行过长".to_string()),
                )
                .await;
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
            let _ = read_exact_with_timeout(reader, &mut crlf).await;
        }
        return Ok(out);
    }

    let len = head.content_length.unwrap_or(0) as usize;
    if len > max_bytes {
        return Err(AppError::SecurityViolation(
            "请求体超过允许大小上限".to_string(),
        ));
    }
    let mut buf = vec![0u8; len];
    if len > 0 {
        read_exact_with_timeout(reader, &mut buf).await?;
    }
    Ok(buf)
}

async fn stream_upload_to_file(
    reader: &mut BufReader<TcpStream>,
    head: &ParsedRequestHead,
    target_root: &Path,
    tmp_path: &Path,
    metrics: &Arc<Mutex<SyncMetrics>>,
    sink: &dyn EventSink,
) -> AppResult<u64> {
    let file = File::create(tmp_path).await?;
    let mut writer = BufWriter::with_capacity(STREAM_BUF_BYTES, file);
    let mut buf = vec![0u8; STREAM_BUF_BYTES];
    let mut written: u64 = 0;
    let mut last_space_check_at: u64 = 0;
    let mut last_emit = Instant::now();

    let record_bytes = |n: u64, last_emit: &mut Instant| {
        let emit_snap = {
            let mut m = metrics.lock().unwrap_or_else(|p| p.into_inner());
            m.status.bytes_received = m.status.bytes_received.saturating_add(n);
            m.window_bytes = m.window_bytes.saturating_add(n);
            let elapsed = m.window_start.elapsed().as_secs_f64();
            if elapsed >= 0.25 {
                m.status.speed_bytes_per_sec = (m.window_bytes as f64 / elapsed) as u64;
                if elapsed >= 2.0 {
                    m.window_start = Instant::now();
                    m.window_bytes = 0;
                }
            }
            if last_emit.elapsed() >= STATUS_EMIT_INTERVAL {
                *last_emit = Instant::now();
                Some((m.status.clone(), m.last_client_ip.clone(), m.pairing_pin.clone()))
            } else {
                None
            }
        };
        if let Some((snap, last_ip, pin)) = emit_snap {
            emit_lan_sync_status(sink, &snap, &last_ip, Some(&pin));
        }
    };

    let check_periodic_space = |written_now: u64, last_check: &mut u64| -> AppResult<()> {
        if written_now.saturating_sub(*last_check) >= CHUNKED_SPACE_CHECK_INTERVAL_BYTES {
            *last_check = written_now;
            let (total_bytes, free_bytes, _) = dual_storage::query_volume_space(target_root);
            if total_bytes > 0 && free_bytes < MIN_FREE_SPACE_RESERVE_BYTES {
                return Err(AppError::Io("目标存储剩余空间不足，已中止上传".to_string()));
            }
        }
        Ok(())
    };

    if head.is_chunked {
        let mut size_line = String::with_capacity(64);
        loop {
            let got = read_bounded_line_with_timeout(
                reader,
                &mut size_line,
                MAX_CHUNK_LINE_BYTES,
                IDLE_CONNECTION_TIMEOUT,
                AppError::Parse("chunked 上传分块长度行过长".to_string()),
            )
            .await?;
            if got == 0 {
                break;
            }
            let hex_part = size_line.trim().split(';').next().unwrap_or("").trim();
            let mut remaining = u64::from_str_radix(hex_part, 16)
                .map_err(|_| AppError::Parse("无效的 chunked 上传分块长度".to_string()))?;
            if remaining == 0 {
                let mut trailer = String::with_capacity(16);
                let _ = read_bounded_line_with_timeout(
                    reader,
                    &mut trailer,
                    MAX_CHUNK_LINE_BYTES,
                    IDLE_CONNECTION_TIMEOUT,
                    AppError::Parse("chunked 上传结束行过长".to_string()),
                )
                .await;
                break;
            }
            while remaining > 0 {
                let want = (remaining as usize).min(buf.len());
                let n = read_with_timeout(reader, &mut buf[..want]).await?;
                if n == 0 {
                    return Err(AppError::Network("上传连接提前断开".to_string()));
                }
                writer.write_all(&buf[..n]).await?;
                remaining -= n as u64;
                written = written.saturating_add(n as u64);
                check_periodic_space(written, &mut last_space_check_at)?;
                record_bytes(n as u64, &mut last_emit);
            }
            let mut crlf = [0u8; 2];
            read_exact_with_timeout(reader, &mut crlf).await?;
        }
    } else if let Some(mut remaining) = head.content_length {
        while remaining > 0 {
            let want = (remaining as usize).min(buf.len());
            let n = read_with_timeout(reader, &mut buf[..want]).await?;
            if n == 0 {
                return Err(AppError::Network(
                    "上传流未达 Content-Length 即断开".to_string(),
                ));
            }
            writer.write_all(&buf[..n]).await?;
            remaining -= n as u64;
            written = written.saturating_add(n as u64);
            check_periodic_space(written, &mut last_space_check_at)?;
            record_bytes(n as u64, &mut last_emit);
        }
    } else {
        loop {
            let n = read_with_timeout(reader, &mut buf).await?;
            if n == 0 {
                break;
            }
            writer.write_all(&buf[..n]).await?;
            written = written.saturating_add(n as u64);
            check_periodic_space(written, &mut last_space_check_at)?;
            record_bytes(n as u64, &mut last_emit);
        }
    }

    writer.flush().await?;
    let inner = writer.into_inner();
    inner.sync_all().await?;
    Ok(written)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    struct RecordingSink(Mutex<Vec<(String, String)>>);
    impl EventSink for RecordingSink {
        fn emit_json(&self, topic: &str, payload_json: &str) {
            self.0
                .lock()
                .unwrap()
                .push((topic.to_string(), payload_json.to_string()));
        }
    }

    #[test]
    fn test_sanitize_relative_sync_path_blocks_zip_slip() {
        assert_eq!(
            sanitize_relative_sync_path("Miles%20Davis/01%20So%20What.flac").unwrap(),
            PathBuf::from("Miles Davis").join("01 So What.flac")
        );
        assert!(sanitize_relative_sync_path("../etc/passwd").is_err());
        assert!(sanitize_relative_sync_path("Album/../../evil.flac").is_err());
        assert!(sanitize_relative_sync_path("/absolute/path.flac").is_err());
        assert!(sanitize_relative_sync_path(r"C:\Windows\System32\x.dll").is_err());
        assert!(sanitize_relative_sync_path("").is_err());
        assert!(sanitize_relative_sync_path("Album/a\0b.flac").is_err());
        assert!(sanitize_relative_sync_path("Album/._01 Track.flac").is_err());
        assert!(sanitize_relative_sync_path("Album/.DS_Store").is_err());
        assert!(sanitize_relative_sync_path("Album/readme.url").is_err());
        assert!(is_allowed_upload_path(Path::new("Artist/Album/01.flac")));
        assert!(is_allowed_upload_path(Path::new("Artist/Album/cover.jpg")));
        assert!(is_allowed_upload_path(Path::new("Artist/Album/disc.cue")));
        assert!(is_allowed_upload_path(Path::new("Artist/Album/lyrics.lrc")));
        assert!(!is_allowed_upload_path(Path::new("Artist/Album/._01.flac")));
        assert!(!is_allowed_upload_path(Path::new("Artist/Album/shortcut.url")));
        assert!(!is_allowed_upload_path(Path::new("Artist/Album/malware.exe")));
    }

    #[tokio::test]
    async fn test_lan_sync_status_diff_client_ip_and_debounced_album_auto_scan() {
        let dir = tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("Existing Album")).unwrap();

        let scanned_paths = Arc::new(Mutex::new(Vec::<PathBuf>::new()));
        let scanned_clone = Arc::clone(&scanned_paths);
        let cb: AutoScanCallback = Arc::new(move |p| {
            scanned_clone.lock().unwrap().push(p);
        });

        let sink = Arc::new(RecordingSink(Mutex::new(Vec::new())));
        // Use 120ms debounce in test to deterministically verify coalescing of a 10-track burst
        let server = LanSyncServer::with_scan_debounce(sink.clone(), Duration::from_millis(120));
        let st = server
            .start(dir.path().to_path_buf(), 0, Some(cb))
            .await
            .unwrap();
        assert!(st.running);
        assert!(server.last_client_ip().is_none());

        let pin = server.pairing_pin();
        assert_eq!(pin.len(), 4);
        assert!(pin.chars().all(|c| c.is_ascii_digit()));
        assert_eq!(server.status_json()["pairingPin"].as_str(), Some(pin.as_str()));

        let port = st.listen_port;
        let client = reqwest::Client::new();

        // 0. GET / serves self-contained dark-graphite HTML5 drag-and-drop uploader without PIN
        let web_resp = client
            .get(format!("http://127.0.0.1:{port}/"))
            .send()
            .await
            .unwrap();
        assert_eq!(web_resp.status(), 200);
        let html = web_resp.text().await.unwrap();
        assert!(html.contains("#0C0D10"));
        assert!(html.contains("webkitGetAsEntry"));
        assert!(html.contains("X-HiRes-Pin"));
        assert!(html.contains("X-HiRes-Rel"));
        assert!(html.contains("sessionStorage.removeItem(\"hires_lan_pin\")"));

        // 0b. Missing / invalid PIN rejected with 401
        let unauth_resp = client
            .get(format!("http://127.0.0.1:{port}/api/status"))
            .send()
            .await
            .unwrap();
        assert_eq!(unauth_resp.status(), 401);

        // 1. GET /api/status (authenticated via X-HiRes-Pin)
        let resp = client
            .get(format!("http://127.0.0.1:{port}/api/status"))
            .header(LAN_PIN_HEADER, &pin)
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200);
        let json: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(json["running"], true);
        assert_eq!(json["protocolVersion"], LAN_PROTOCOL_VERSION);
        assert!(json.get("pairingPin").is_none());

        // 2. POST /api/diff (authenticated via ?pin= query param)
        let diff_resp: LanDiffResponse = client
            .post(format!("http://127.0.0.1:{port}/api/diff?pin={pin}"))
            .json(&LanDiffRequest {
                albums: vec!["Existing Album".to_string(), "New HiRes Album".to_string()],
                files: vec![
                    LanDiffFileEntry::from("New HiRes Album/01 Track.flac"),
                    LanDiffFileEntry::from("New HiRes Album/._01 Track.flac"),
                    LanDiffFileEntry::from("New HiRes Album/bad.url"),
                ],
            })
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(diff_resp.existing_count, 1);
        assert_eq!(diff_resp.missing_albums, vec!["New HiRes Album"]);
        assert_eq!(
            diff_resp.missing_files,
            vec!["New HiRes Album/01 Track.flac"]
        );
        assert_eq!(
            diff_resp.invalid_files,
            vec![
                "New HiRes Album/._01 Track.flac",
                "New HiRes Album/bad.url",
            ]
        );

        // 3. Burst upload 6 tracks of "New HiRes Album" -> MUST coalesce into ONE scan (not 6!)
        let payload = vec![0x66u8, 0x4C, 0x61, 0x43, 0x11, 0x22, 0x33, 0x44];
        for track_no in 1..=6 {
            let up_resp = client
                .put(format!(
                    "http://127.0.0.1:{port}/api/upload?rel=New%20HiRes%20Album/{track_no:02}%20Track.flac"
                ))
                .header(LAN_PIN_HEADER, &pin)
                .body(payload.clone())
                .send()
                .await
                .unwrap();
            assert_eq!(up_resp.status(), 200);
        }

        // Verify peer TCP client IP captured
        assert_eq!(server.last_client_ip().as_deref(), Some("127.0.0.1"));
        assert_eq!(
            server.status_json()["lastClientIp"].as_str(),
            Some("127.0.0.1")
        );

        // Wait for the debounce window to settle -> strictly 1 scan + 1 "library:lan-imported" event
        tokio::time::sleep(Duration::from_millis(220)).await;
        assert_eq!(scanned_paths.lock().unwrap().len(), 1);
        assert_eq!(
            scanned_paths.lock().unwrap()[0],
            dir.path().join("New HiRes Album")
        );

        {
            let evts = sink.0.lock().unwrap();
            let imported_evts: Vec<&String> = evts
                .iter()
                .filter(|(t, _)| t == LIBRARY_LAN_IMPORTED_EVENT)
                .map(|(_, p)| p)
                .collect();
            assert_eq!(imported_evts.len(), 1);
            let parsed: LanAlbumImportedEvent = serde_json::from_str(imported_evts[0]).unwrap();
            assert_eq!(parsed.track_count, 6);
            assert_eq!(parsed.client_ip.as_deref(), Some("127.0.0.1"));
        }

        // 4. Switching to a DIFFERENT album ("Second Album") before debounce expires flushes previous immediately,
        //    and stopping the server flushes "Second Album" immediately!
        client
            .put(format!(
                "http://127.0.0.1:{port}/api/upload?rel=AlbumA/01.flac"
            ))
            .header(LAN_PIN_HEADER, &pin)
            .body(payload.clone())
            .send()
            .await
            .unwrap();
        client
            .put(format!(
                "http://127.0.0.1:{port}/api/upload?rel=AlbumB/01.flac"
            ))
            .header(LAN_PIN_HEADER, &pin)
            .body(payload.clone())
            .send()
            .await
            .unwrap();

        // Give spawned immediate-flush task for AlbumA a brief yield
        tokio::time::sleep(Duration::from_millis(30)).await;

        // 5. PUT /api/upload zip-slip, junk, and unsupported extensions MUST be rejected with 400
        let evil_resp = client
            .put(format!(
                "http://127.0.0.1:{port}/api/upload?rel=../escape.flac"
            ))
            .header(LAN_PIN_HEADER, &pin)
            .body("evil")
            .send()
            .await
            .unwrap();
        assert_eq!(evil_resp.status(), 400);

        let junk_resp = client
            .put(format!(
                "http://127.0.0.1:{port}/api/upload?rel=AlbumA/._01.flac"
            ))
            .header(LAN_PIN_HEADER, &pin)
            .body("junk")
            .send()
            .await
            .unwrap();
        assert_eq!(junk_resp.status(), 400);

        let exe_resp = client
            .put(format!(
                "http://127.0.0.1:{port}/api/upload?rel=AlbumA/run.exe"
            ))
            .header(LAN_PIN_HEADER, &pin)
            .body("bad")
            .send()
            .await
            .unwrap();
        assert_eq!(exe_resp.status(), 400);

        let stopped = server.stop();
        assert!(!stopped.running);
        assert_eq!(scanned_paths.lock().unwrap().len(), 3);
    }

    #[tokio::test]
    async fn test_lan_sync_percent_colon_size_diff_header_rel_leaf_scan_dir_and_syncpart_sweep() {
        let dir = tempdir().unwrap();

        // Seed stale `.syncpart` files that MUST be swept on LanSyncServer::start
        let stale_nested = dir.path().join("OrphanAlbum");
        std::fs::create_dir_all(&stale_nested).unwrap();
        let stale_part = stale_nested.join(".01.flac.deadbeef.syncpart");
        std::fs::write(&stale_part, b"stale partial").unwrap();

        let scanned_paths = Arc::new(Mutex::new(Vec::<PathBuf>::new()));
        let scanned_clone = Arc::clone(&scanned_paths);
        let cb: AutoScanCallback = Arc::new(move |p| {
            scanned_clone.lock().unwrap().push(p);
        });

        let sink = Arc::new(RecordingSink(Mutex::new(Vec::new())));
        let server = LanSyncServer::with_scan_debounce(sink, Duration::from_millis(80));
        let st = server
            .start(dir.path().to_path_buf(), 0, Some(cb))
            .await
            .unwrap();
        assert!(!stale_part.exists(), "stale .syncpart MUST be swept on start");

        let port = st.listen_port;
        let pin = server.pairing_pin();
        let client = reqwest::Client::new();

        // 1. Filenames with `%` and `:` (plus FAT-forbidden chars) sanitize identically across /api/diff & /api/upload
        let special_rel = "Mahler: Symphony No. 5/01 100%Bass?.flac";
        let expected_sanitized = PathBuf::from("Mahler_ Symphony No. 5").join("01 100%Bass_.flac");
        assert_eq!(
            sanitize_raw_relative_sync_path(special_rel).unwrap(),
            expected_sanitized
        );
        assert_eq!(
            sanitize_relative_sync_path(&urlencoding::encode(special_rel)).unwrap(),
            expected_sanitized
        );

        let payload_v1 = vec![0x66u8, 0x4C, 0x61, 0x43, 0x01, 0x02, 0x03, 0x04];
        let diff1: LanDiffResponse = client
            .post(format!("http://127.0.0.1:{port}/api/diff"))
            .header(LAN_PIN_HEADER, &pin)
            .json(&serde_json::json!({
                "albums": [],
                "files": [
                    { "rel": special_rel, "size": payload_v1.len() },
                    { "rel": "../evil.flac", "size": 10 }
                ]
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(diff1.existing_count, 0);
        assert_eq!(diff1.missing_files, vec![special_rel]);
        assert_eq!(diff1.invalid_files, vec!["../evil.flac"]);

        // 2. Upload via X-HiRes-Rel header (without ?rel= query param)
        assert_eq!(MAX_REQUEST_LINE_BYTES, 16_384);
        let up_special = client
            .put(format!("http://127.0.0.1:{port}/api/upload"))
            .header(LAN_PIN_HEADER, &pin)
            .header(LAN_REL_HEADER, urlencoding::encode(special_rel).into_owned())
            .body(payload_v1.clone())
            .send()
            .await
            .unwrap();
        assert_eq!(up_special.status(), 200);
        assert!(dir.path().join(&expected_sanitized).is_file());

        // 3. /api/diff skips ONLY when size matches, and re-queues when size differs!
        let diff_same: LanDiffResponse = client
            .post(format!("http://127.0.0.1:{port}/api/diff"))
            .header(LAN_PIN_HEADER, &pin)
            .json(&serde_json::json!({
                "albums": [],
                "files": [{ "rel": special_rel, "size": payload_v1.len() }]
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(diff_same.existing_count, 1);
        assert!(diff_same.missing_files.is_empty());

        let diff_resized: LanDiffResponse = client
            .post(format!("http://127.0.0.1:{port}/api/diff"))
            .header(LAN_PIN_HEADER, &pin)
            .json(&serde_json::json!({
                "albums": [],
                "files": [{ "rel": special_rel, "size": payload_v1.len() + 64 }]
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(diff_resized.existing_count, 0);
        assert_eq!(diff_resized.missing_files, vec![special_rel]);

        // 4. Leaf album & multi-disc boxset scan_dir resolution (NOT top-level Artist/)
        let (leaf_album_dir, _) = resolve_leaf_album_scan_dir(
            dir.path(),
            Path::new("Miles Davis/Kind of Blue/01 So What.flac"),
        );
        assert_eq!(leaf_album_dir, dir.path().join("Miles Davis").join("Kind of Blue"));

        let (boxset_cd1, _) = resolve_leaf_album_scan_dir(
            dir.path(),
            Path::new("Karajan/Beethoven Complete/CD1/01.flac"),
        );
        let (boxset_disc2, _) = resolve_leaf_album_scan_dir(
            dir.path(),
            Path::new("Karajan/Beethoven Complete/Disc 2/01.flac"),
        );
        assert_eq!(
            boxset_cd1,
            dir.path().join("Karajan").join("Beethoven Complete")
        );
        assert_eq!(boxset_disc2, boxset_cd1);

        // Depth-1 CD1 MUST NOT escape up to target_root
        let (shallow_cd1, _) = resolve_leaf_album_scan_dir(dir.path(), Path::new("CD1/01.flac"));
        assert_eq!(shallow_cd1, dir.path().join("CD1"));

        // Upload a 2-disc boxset under Artist/Boxset/{CD1,Disc 2} and verify coalesced leaf scan_dir
        for rel in [
            "Karajan/Beethoven Complete/CD1/01.flac",
            "Karajan/Beethoven Complete/Disc 2/01.flac",
        ] {
            let r = client
                .put(format!("http://127.0.0.1:{port}/api/upload"))
                .header(LAN_PIN_HEADER, &pin)
                .header(LAN_REL_HEADER, urlencoding::encode(rel).into_owned())
                .body(payload_v1.clone())
                .send()
                .await
                .unwrap();
            assert_eq!(r.status(), 200);
        }

        // Allow spawned immediate-flush task for previous album to settle cleanly
        tokio::time::sleep(Duration::from_millis(40)).await;
        let _ = server.stop();
        let scans = scanned_paths.lock().unwrap();
        assert!(scans.contains(&dir.path().join("Mahler_ Symphony No. 5")));
        assert!(scans.contains(&dir.path().join("Karajan").join("Beethoven Complete")));
        assert!(!scans.contains(&dir.path().join("Karajan")));
    }

    #[tokio::test]
    async fn test_dropped_mid_stream_connection_cleans_up_syncpart_immediately() {
        let dir = tempdir().unwrap();
        let sink = Arc::new(RecordingSink(Mutex::new(Vec::new())));
        let server = LanSyncServer::with_scan_debounce(sink, Duration::from_millis(80));
        let st = server.start(dir.path().to_path_buf(), 0, None).await.unwrap();
        let port = st.listen_port;
        let pin = server.pairing_pin();

        // Open raw TCP socket, declare a 4 GiB SACD ISO Content-Length, send 32 KiB, and drop socket
        {
            let mut sock = TcpStream::connect(format!("127.0.0.1:{port}"))
                .await
                .unwrap();
            let req_head = format!(
                "PUT /api/upload?rel=SACD/DroppedDisc.iso HTTP/1.1\r\n\
                 Host: 127.0.0.1:{port}\r\n\
                 X-HiRes-Pin: {pin}\r\n\
                 Content-Length: 4294967296\r\n\r\n"
            );
            sock.write_all(req_head.as_bytes()).await.unwrap();
            sock.write_all(&vec![0x69u8; 32 * 1024]).await.unwrap();
            sock.flush().await.unwrap();
            // Drop socket abruptly mid-stream!
        }

        tokio::time::sleep(Duration::from_millis(80)).await;
        let sacd_dir = dir.path().join("SACD");
        if sacd_dir.is_dir() {
            let leftover: Vec<_> = std::fs::read_dir(&sacd_dir)
                .unwrap()
                .flatten()
                .collect();
            assert!(
                leftover.is_empty(),
                "dropped upload MUST delete .syncpart and never create partial .iso: {leftover:?}"
            );
        }
        let _ = server.stop();
    }
}
