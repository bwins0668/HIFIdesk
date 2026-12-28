use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::io::ErrorKind;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use chrono::Utc;
use futures_util::future::join_all;
use futures_util::stream::{self, StreamExt};
use reqwest::header::{HeaderMap, HeaderName, HeaderValue, CONTENT_LENGTH, CONTENT_TYPE};
use reqwest::{Body, Client, StatusCode};
use serde::{Deserialize, Serialize};
use tokio::io::AsyncReadExt;
use tokio::sync::mpsc;
use tracing::{debug, info, warn};
use uuid::Uuid;

use crate::audio::media_assets::{parse_lrc_text, LyricLine, RipLogItem};
use crate::dap::{
    compute_album_avg_bitrate, dap_track_meta_cache_key,
    estimate_unprobed_track_bitrate_and_duration, format_badge_from_tracks,
    infer_filename_metadata, infer_folder_metadata, is_appledouble_or_hidden_junk,
    is_portable_dap_match, parse_spec_hint_for_track, sort_dap_tracks, stable_dap_id, tags,
    SyncFileItem,
};
use crate::db::Database;
use crate::error::{AppError, AppResult};
use crate::models::{
    CachedDapTrackMeta, CollectionJournalBundle, DapAlbum, DapDeviceInfo, DapStorageInfo,
    DapStorageKind, DapTrack, DapTransport, HandoffTrackDescriptor, JournalMergeSummary,
    LanDiscoveredDap, LanHandoffRequest, LanNowPlayingSnapshot, LanTransportCommand,
    RemoteBookletCatalog, RemoteBookletFileItem, RemoteLyricsResponse,
};

pub const LAN_DISCOVERY_PORT: u16 = 28921;
pub const LAN_DEFAULT_HTTP_PORT: u16 = 28920;
pub const LAN_DISCOVERY_MAGIC: &[u8] = b"HIRESDESK_DISCOVER_V1";
pub const LAN_BEACON_MAGIC: &str = "HIRESDESK_DAP_V1";
pub const LAN_ENDPOINTS_SECRET_KEY: &str = "lan_dap_endpoints_v1";
pub const LAN_STORAGE_ID: &str = "lan_primary";
pub const LAN_DEVICE_PREFIX: &str = "lan::";
pub const LAN_ALBUM_OBJECT_PREFIX: &str = "lan_album::";
pub const LAN_TRACK_OBJECT_PREFIX: &str = "lan_track::";
pub const LAN_UPLOAD_CHUNK_BYTES: usize = 64 * 1024;
pub const LAN_UPLOAD_CONCURRENCY: usize = 2;

const LAN_CONNECT_TIMEOUT_MS: u64 = 1800;
const LAN_PROBE_TIMEOUT_MS: u64 = 800;
const LAN_STATUS_TIMEOUT_MS: u64 = 2500;
const LAN_LIBRARY_TIMEOUT_SECS: u64 = 10;
const LAN_ALBUM_TIMEOUT_SECS: u64 = 10;
const LAN_COVER_TIMEOUT_SECS: u64 = 10;
const LAN_DIFF_TIMEOUT_SECS: u64 = 15;
const LAN_SYNC_META_TIMEOUT_SECS: u64 = 12;
const LAN_JOURNAL_SYNC_TIMEOUT_SECS: u64 = 15;
const LAN_HANDOFF_TIMEOUT_SECS: u64 = 6;
const LAN_LYRICS_TIMEOUT_SECS: u64 = 6;
const LAN_BOOKLET_TIMEOUT_SECS: u64 = 8;
const LAN_PAUSE_TIMEOUT_MS: u64 = 1500;
const LAN_POOL_MAX_IDLE_PER_HOST: usize = 4;
const LAN_POOL_IDLE_TIMEOUT_SECS: u64 = 30;
const LAN_TCP_KEEPALIVE_SECS: u64 = 15;
const LAN_MAX_SMALL_JSON_BYTES: usize = 2 * 1024 * 1024;
const LAN_MAX_LYRICS_JSON_BYTES: usize = 4 * 1024 * 1024;
const LAN_MAX_COVER_BYTES: usize = 15 * 1024 * 1024;
const LAN_MAX_MEDIUM_JSON_BYTES: usize = 16 * 1024 * 1024;
const LAN_MAX_JOURNAL_JSON_BYTES: usize = 32 * 1024 * 1024;
const LAN_MAX_LIBRARY_JSON_BYTES: usize = 64 * 1024 * 1024;

/// Persisted paired wireless DAP endpoint stored in the encrypted local KV secret store.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SavedLanEndpoint {
    pub device_id: String,
    pub device_name: String,
    pub last_ip: String,
    pub port: u16,
    pub pin: String,
    pub paired_at: i64,
}

/// Alias for `SavedLanEndpoint` used by cross-device playback handoff APIs.
pub type LanEndpoint = SavedLanEndpoint;

/// Parsed response from `GET /api/status`.
#[derive(Debug, Clone)]
pub struct LanStatusInfo {
    pub device: DapDeviceInfo,
    pub target_dir: Option<String>,
    pub protocol_version: u32,
}

/// Detailed probe result over saved paired endpoints distinguishing reachable, PIN-expired, and offline.
#[derive(Debug, Default)]
pub struct SavedLanProbeReport {
    pub online_devices: Vec<DapDeviceInfo>,
    pub pin_required_ids: HashSet<String>,
    pub target_dirs: HashMap<String, String>,
}

/// Bridge async LAN HTTP calls from synchronous `DapService` methods without deadlocking Tokio.
pub(crate) fn block_on_lan<F: Future>(fut: F) -> F::Output {
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        tokio::task::block_in_place(|| handle.block_on(fut))
    } else {
        tauri::async_runtime::block_on(fut)
    }
}

static LAN_HTTP_CLIENT: OnceLock<Option<Client>> = OnceLock::new();

/// Return the process-wide shared async `reqwest::Client` strictly bypassing Windows system
/// proxies (`.no_proxy()`), reusing pooled keep-alive connections across LAN endpoints, and
/// omitting a global total request timeout so streaming lossless/DSD uploads are never killed.
/// Callers attach exact per-request `.timeout(...)` deadlines on each `RequestBuilder`.
pub(crate) fn lan_client() -> AppResult<&'static Client> {
    LAN_HTTP_CLIENT
        .get_or_init(|| {
            Client::builder()
                .no_proxy()
                .connect_timeout(Duration::from_millis(LAN_CONNECT_TIMEOUT_MS))
                .tcp_keepalive(Duration::from_secs(LAN_TCP_KEEPALIVE_SECS))
                .pool_max_idle_per_host(LAN_POOL_MAX_IDLE_PER_HOST)
                .pool_idle_timeout(Duration::from_secs(LAN_POOL_IDLE_TIMEOUT_SECS))
                .build()
                .ok()
        })
        .as_ref()
        .ok_or_else(|| AppError::Network("初始化局域网客户端失败".to_string()))
}

/// Normalize a raw device ID or IP into canonical `lan::<id>` format.
pub fn canonical_lan_device_id(raw_id_or_ip: &str) -> String {
    let trimmed = raw_id_or_ip.trim();
    if let Some(rest) = trimmed.strip_prefix(LAN_DEVICE_PREFIX) {
        let clean = rest.trim();
        if !clean.is_empty() {
            return format!("{LAN_DEVICE_PREFIX}{clean}");
        }
    }
    if trimmed.is_empty() {
        format!("{LAN_DEVICE_PREFIX}unknown")
    } else {
        format!("{LAN_DEVICE_PREFIX}{trimmed}")
    }
}

pub fn is_lan_device_id(device_id: &str) -> bool {
    device_id.trim().starts_with(LAN_DEVICE_PREFIX)
}

/// Parse user-provided IP / host string (tolerant of `http://` prefix or `host:port`) and optional port.
pub fn parse_lan_host_and_port(raw_ip: &str, port: Option<u16>) -> AppResult<(String, u16)> {
    let mut s = raw_ip.trim();
    if s.is_empty() {
        return Err(AppError::InvalidInput("无线播放器 IP 地址不能为空".to_string()));
    }
    if let Some(rest) = s
        .strip_prefix("http://")
        .or_else(|| s.strip_prefix("HTTP://"))
        .or_else(|| s.strip_prefix("https://"))
        .or_else(|| s.strip_prefix("HTTPS://"))
    {
        s = rest;
    }
    if let Some((before_slash, _)) = s.split_once('/') {
        s = before_slash;
    }
    s = s.trim();

    let (host, embedded_port) = if s.starts_with('[') {
        if let Some(end_bracket) = s.find(']') {
            let h = &s[1..end_bracket];
            let rest = &s[end_bracket + 1..];
            let p = rest
                .strip_prefix(':')
                .and_then(|p_str| p_str.parse::<u16>().ok())
                .filter(|&v| v > 0);
            (h.trim().to_string(), p)
        } else {
            return Err(AppError::InvalidInput(format!("无效的主机地址: {raw_ip}")));
        }
    } else if s.matches(':').count() == 1 {
        if let Some((h, p_str)) = s.split_once(':') {
            let parsed = p_str.trim().parse::<u16>().ok().filter(|&v| v > 0);
            (h.trim().to_string(), parsed)
        } else {
            (s.to_string(), None)
        }
    } else {
        (s.to_string(), None)
    };

    if host.is_empty()
        || host.chars().any(|c| {
            c.is_whitespace() || c.is_control() || matches!(c, '/' | '\\' | '@' | '?' | '#')
        })
    {
        return Err(AppError::InvalidInput(format!("无效的局域网地址: {raw_ip}")));
    }

    let resolved_port = port
        .filter(|&p| p > 0)
        .or(embedded_port)
        .unwrap_or(LAN_DEFAULT_HTTP_PORT);

    Ok((host, resolved_port))
}

fn format_base_url(ip: &str, port: u16) -> String {
    if ip.contains(':') && !ip.starts_with('[') {
        format!("http://[{ip}]:{port}")
    } else {
        format!("http://{ip}:{port}")
    }
}

pub(crate) fn join_lan_rel_path(target_rel_dir: &str, item_rel_path: &str) -> String {
    let base = target_rel_dir.replace('\\', "/");
    let base = base.trim().trim_matches('/');
    let item = item_rel_path.replace('\\', "/");
    let item = item.trim().trim_matches('/');
    if base.is_empty() {
        item.to_string()
    } else if item.is_empty() {
        base.to_string()
    } else {
        format!("{base}/{item}")
    }
}

fn normalize_remote_rel_path(raw: &str) -> String {
    raw.replace('\\', "/").trim().trim_matches('/').to_string()
}

/// Replace FAT/exFAT-forbidden characters (`:`, `?`, `*`, `"`, `<`, `>`, `|`) with `_`
/// on each relative path segment, matching Android DAP `lan_sync::sanitize_exfat_segment` verbatim.
pub fn sanitize_exfat_rel_path(raw: &str) -> String {
    let unified = raw.replace('\\', "/");
    let mut out_segments = Vec::new();
    for seg in unified.split('/') {
        let trimmed = seg.trim();
        if trimmed.is_empty() {
            continue;
        }
        let mut clean = String::with_capacity(trimmed.len());
        for ch in trimmed.chars() {
            match ch {
                ':' | '?' | '*' | '"' | '<' | '>' | '|' => clean.push('_'),
                _ => clean.push(ch),
            }
        }
        if !clean.is_empty() {
            out_segments.push(clean);
        }
    }
    out_segments.join("/")
}

/// Resolve the effective relative root directory for LAN sync so we never double-prepend `Music/`
/// when the remote Android DAP's `status.target_dir` already points to the DAP music root.
pub fn resolve_lan_sync_root_dir(
    configured_root: &str,
    remote_target_dir: Option<&str>,
) -> String {
    let clean_cfg = normalize_remote_rel_path(configured_root);
    let Some(remote_raw) = remote_target_dir.map(str::trim).filter(|s| !s.is_empty()) else {
        return clean_cfg;
    };
    if clean_cfg.is_empty() {
        return String::new();
    }

    let remote_norm = remote_raw.replace('\\', "/");
    let remote_trimmed = remote_norm.trim_end_matches('/');
    let remote_leaf = remote_trimmed.rsplit('/').next().unwrap_or("").trim();

    let mut cfg_segs = clean_cfg.split('/').filter(|s| !s.is_empty());
    let first_seg = cfg_segs.next().unwrap_or("");
    let rest: Vec<&str> = cfg_segs.collect();

    if !remote_leaf.is_empty() && first_seg.eq_ignore_ascii_case(remote_leaf) {
        return rest.join("/");
    }

    let remote_is_rooted_dir = remote_trimmed.starts_with('/')
        || (remote_trimmed.len() >= 2 && remote_trimmed.as_bytes()[1] == b':');
    if remote_is_rooted_dir && first_seg.eq_ignore_ascii_case("music") {
        return rest.join("/");
    }

    clean_cfg
}

/// Encode raw remote album ID + relative dir into `DapAlbum.folder_object_id`.
pub fn encode_lan_album_object_id(raw_album_id: &str, rel_dir: &str) -> String {
    let clean_id = raw_album_id.trim();
    let clean_rel = normalize_remote_rel_path(rel_dir);
    format!("{LAN_ALBUM_OBJECT_PREFIX}{clean_id}::{clean_rel}")
}

/// Decode `lan_album::<raw_album_id>::<rel_dir>` into `(raw_album_id, rel_dir)`.
pub fn decode_lan_album_object_id(object_id: &str) -> Option<(String, String)> {
    let rest = object_id.trim().strip_prefix(LAN_ALBUM_OBJECT_PREFIX)?;
    let (raw_id, rel_dir) = rest.split_once("::")?;
    let clean_id = raw_id.trim();
    if clean_id.is_empty() {
        return None;
    }
    Some((clean_id.to_string(), rel_dir.trim().to_string()))
}

/// Encode raw remote track ID + relative path into `DapTrack.object_id`.
pub fn encode_lan_track_object_id(raw_track_id: &str, rel_path: &str) -> String {
    let clean_id = raw_track_id.trim();
    let clean_rel = normalize_remote_rel_path(rel_path);
    format!("{LAN_TRACK_OBJECT_PREFIX}{clean_id}::{clean_rel}")
}

/// Decode `lan_track::<raw_track_id>::<rel_path>` into `(raw_track_id, rel_path)`.
pub fn decode_lan_track_object_id(object_id: &str) -> Option<(String, String)> {
    let rest = object_id.trim().strip_prefix(LAN_TRACK_OBJECT_PREFIX)?;
    let (raw_id, rel_path) = rest.split_once("::")?;
    let clean_id = raw_id.trim();
    if clean_id.is_empty() {
        return None;
    }
    Some((clean_id.to_string(), rel_path.trim().to_string()))
}

/// Build direct HTTP 206 Range streaming URL for a track on a paired LAN Wi-Fi DAP.
pub fn build_lan_stream_url(endpoint: &SavedLanEndpoint, pin: &str, raw_track_id: &str) -> String {
    let base = format_base_url(&endpoint.last_ip, endpoint.port);
    let effective_pin = if !pin.trim().is_empty() {
        pin.trim()
    } else {
        endpoint.pin.trim()
    };
    let encoded_track_id = urlencoding::encode(raw_track_id.trim());
    let encoded_pin = urlencoding::encode(effective_pin);
    format!("{base}/api/stream?trackId={encoded_track_id}&pin={encoded_pin}")
}

fn build_pin_headers(pin: &str) -> AppResult<HeaderMap> {
    let mut headers = HeaderMap::new();
    let trimmed = pin.trim();
    let val = HeaderValue::from_str(trimmed)
        .map_err(|_| AppError::LanPinRequired("配对码包含无效字符".to_string()))?;
    headers.insert(HeaderName::from_static("x-hires-pin"), val);
    Ok(headers)
}

fn check_lan_auth_status(status: StatusCode) -> AppResult<()> {
    if status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN {
        return Err(AppError::LanPinRequired(
            "配对码无效或已刷新，请重新输入 4 位配对码".to_string(),
        ));
    }
    Ok(())
}

// ============================================================================
// Encrypted Pairing Store (`kv_secrets` key `"lan_dap_endpoints_v1"`)
// ============================================================================

pub fn load_saved_lan_endpoints(db: &Database) -> Vec<SavedLanEndpoint> {
    let raw = match db.get_secret(LAN_ENDPOINTS_SECRET_KEY) {
        Ok(Some(json)) if !json.trim().is_empty() => json,
        Ok(_) => return Vec::new(),
        Err(err) => {
            warn!("读取已配对无线播放器列表失败: {err}");
            return Vec::new();
        }
    };

    let parsed: Vec<SavedLanEndpoint> = match serde_json::from_str(&raw) {
        Ok(list) => list,
        Err(err) => {
            warn!("解析已配对无线播放器列表失败，已忽略损坏记录: {err}");
            return Vec::new();
        }
    };

    let mut seen = HashSet::new();
    let mut out = Vec::with_capacity(parsed.len());
    for mut ep in parsed {
        ep.device_id = canonical_lan_device_id(&ep.device_id);
        ep.last_ip = ep.last_ip.trim().to_string();
        ep.pin = ep.pin.trim().to_string();
        if ep.last_ip.is_empty() || ep.port == 0 {
            continue;
        }
        if seen.insert(ep.device_id.clone()) {
            out.push(ep);
        }
    }
    out
}

pub fn save_lan_endpoints(db: &Database, endpoints: &[SavedLanEndpoint]) -> AppResult<()> {
    let json = serde_json::to_string(endpoints)?;
    db.set_secret(LAN_ENDPOINTS_SECRET_KEY, &json)
}

pub fn upsert_saved_lan_endpoint(
    db: &Database,
    mut endpoint: SavedLanEndpoint,
) -> AppResult<Vec<SavedLanEndpoint>> {
    endpoint.device_id = canonical_lan_device_id(&endpoint.device_id);
    endpoint.last_ip = endpoint.last_ip.trim().to_string();
    endpoint.pin = endpoint.pin.trim().to_string();
    if endpoint.paired_at <= 0 {
        endpoint.paired_at = Utc::now().timestamp();
    }

    let mut list = load_saved_lan_endpoints(db);
    list.retain(|existing| {
        existing.device_id != endpoint.device_id
            && !(existing.last_ip.eq_ignore_ascii_case(&endpoint.last_ip)
                && existing.port == endpoint.port)
    });
    list.push(endpoint);
    save_lan_endpoints(db, &list)?;
    Ok(list)
}

pub fn remove_saved_lan_endpoint(
    db: &Database,
    device_id: &str,
) -> AppResult<Vec<SavedLanEndpoint>> {
    let target = canonical_lan_device_id(device_id);
    let raw_trimmed = device_id.trim();
    let mut list = load_saved_lan_endpoints(db);
    list.retain(|ep| ep.device_id != target && ep.device_id != raw_trimmed);
    save_lan_endpoints(db, &list)?;
    Ok(list)
}

pub fn find_saved_lan_endpoint(db: &Database, device_id: &str) -> Option<SavedLanEndpoint> {
    let target = canonical_lan_device_id(device_id);
    let raw_trimmed = device_id.trim();
    load_saved_lan_endpoints(db)
        .into_iter()
        .find(|ep| ep.device_id == target || ep.device_id == raw_trimmed)
}

// ============================================================================
// UDP Broadcast Discovery (`:28921`) + Saved Endpoint HTTP Probe
// ============================================================================

#[derive(Debug, Deserialize)]
struct LanBeaconPayload {
    #[serde(default)]
    magic: String,
    #[serde(default, alias = "deviceName", alias = "device_name", alias = "name")]
    device_name: String,
    #[serde(default, alias = "deviceId", alias = "device_id", alias = "id")]
    device_id: String,
    #[serde(default, alias = "httpPort", alias = "http_port", alias = "port")]
    http_port: Option<u16>,
    #[serde(
        default,
        alias = "protocolVersion",
        alias = "protocol_version",
        alias = "version"
    )]
    protocol_version: Option<u32>,
    #[serde(default, alias = "requiresPin", alias = "requires_pin")]
    requires_pin: Option<bool>,
}

fn primary_local_ipv4_broadcast_24() -> Option<Ipv4Addr> {
    let probe = UdpSocket::bind("0.0.0.0:0").ok()?;
    probe.connect("10.255.255.255:80").ok()?;
    match probe.local_addr().ok()? {
        SocketAddr::V4(v4) => {
            let octets = v4.ip().octets();
            if octets[0] == 127 || octets == [0, 0, 0, 0] {
                None
            } else {
                Some(Ipv4Addr::new(octets[0], octets[1], octets[2], 255))
            }
        }
        SocketAddr::V6(_) => None,
    }
}

fn find_matching_saved<'a>(
    saved: &'a [SavedLanEndpoint],
    device_id: &str,
    ip: &str,
    port: u16,
) -> Option<&'a SavedLanEndpoint> {
    saved.iter().find(|ep| {
        ep.device_id == device_id
            || (ep.last_ip.eq_ignore_ascii_case(ip) && ep.port == port)
    })
}

/// Discover LAN Wi-Fi DAPs via UDP `:28921` broadcast plus direct HTTP probing of saved paired endpoints.
pub fn discover_lan_daps(
    saved: &[SavedLanEndpoint],
    timeout: Duration,
) -> Vec<LanDiscoveredDap> {
    discover_lan_daps_on_port(saved, LAN_DISCOVERY_PORT, timeout)
}

/// Parameterized UDP discovery helper supporting ephemeral local ports in unit tests.
pub fn discover_lan_daps_on_port(
    saved: &[SavedLanEndpoint],
    target_port: u16,
    timeout: Duration,
) -> Vec<LanDiscoveredDap> {
    let effective_timeout = if timeout.is_zero() {
        Duration::from_millis(600)
    } else {
        timeout
    };
    let mut discovered_by_id: HashMap<String, LanDiscoveredDap> = HashMap::new();

    if let Ok(socket) = UdpSocket::bind("0.0.0.0:0") {
        let _ = socket.set_broadcast(true);

        let mut targets: Vec<SocketAddr> = Vec::with_capacity(3);
        targets.push(SocketAddr::V4(SocketAddrV4::new(
            Ipv4Addr::BROADCAST,
            target_port,
        )));
        if let Some(subnet_bcast) = primary_local_ipv4_broadcast_24() {
            let addr = SocketAddr::V4(SocketAddrV4::new(subnet_bcast, target_port));
            if !targets.contains(&addr) {
                targets.push(addr);
            }
        }
        // When invoked on a non-default ephemeral port (unit tests), also probe loopback directly.
        if target_port != LAN_DISCOVERY_PORT {
            let loopback = SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, target_port));
            if !targets.contains(&loopback) {
                targets.push(loopback);
            }
        }

        let send_probe_burst = |sock: &UdpSocket, addrs: &[SocketAddr]| {
            for addr in addrs {
                let _ = sock.send_to(LAN_DISCOVERY_MAGIC, addr);
            }
        };

        let started = Instant::now();
        let second_burst_at = Duration::from_millis(250);
        send_probe_burst(&socket, &targets);
        let mut second_sent = false;
        let mut buf = [0u8; 2048];

        while started.elapsed() < effective_timeout {
            if !second_sent && started.elapsed() >= second_burst_at {
                send_probe_burst(&socket, &targets);
                second_sent = true;
            }

            let remaining = effective_timeout.saturating_sub(started.elapsed());
            if remaining.is_zero() {
                break;
            }
            let wait_slice = if !second_sent {
                second_burst_at
                    .saturating_sub(started.elapsed())
                    .min(remaining)
                    .max(Duration::from_millis(15))
            } else {
                remaining.min(Duration::from_millis(100))
            };
            let _ = socket.set_read_timeout(Some(wait_slice));

            match socket.recv_from(&mut buf) {
                Ok((len, peer)) => {
                    let slice = &buf[..len];
                    let Ok(payload) = serde_json::from_slice::<LanBeaconPayload>(slice) else {
                        continue;
                    };
                    if payload.magic.trim() != LAN_BEACON_MAGIC {
                        continue;
                    }
                    let ip = peer.ip().to_string();
                    let http_port = payload
                        .http_port
                        .filter(|&p| p > 0)
                        .unwrap_or(LAN_DEFAULT_HTTP_PORT);
                    let protocol_version = payload.protocol_version.unwrap_or(3);
                    let raw_id = if !payload.device_id.trim().is_empty() {
                        payload.device_id.trim()
                    } else {
                        ip.as_str()
                    };
                    let device_id = canonical_lan_device_id(raw_id);
                    let device_name = if !payload.device_name.trim().is_empty() {
                        payload.device_name.trim().to_string()
                    } else {
                        format!("无线播放器 ({ip})")
                    };
                    let matched_saved = find_matching_saved(saved, &device_id, &ip, http_port);
                    let paired = matched_saved.is_some();
                    let requires_pin = payload.requires_pin.unwrap_or(true);

                    discovered_by_id.insert(
                        device_id.clone(),
                        LanDiscoveredDap {
                            device_id,
                            device_name,
                            ip,
                            http_port,
                            protocol_version,
                            paired,
                            requires_pin,
                        },
                    );
                }
                Err(err)
                    if matches!(
                        err.kind(),
                        ErrorKind::WouldBlock
                            | ErrorKind::TimedOut
                            | ErrorKind::Interrupted
                            | ErrorKind::ConnectionReset
                    ) =>
                {
                    continue;
                }
                Err(err) => {
                    debug!("UDP 局域网发现读取中止: {err}");
                    break;
                }
            }
        }
    }

    // Probe saved paired endpoints directly via HTTP GET /api/status (800ms timeout)
    // so AP-isolated Wi-Fi routers that block UDP broadcast still discover paired players.
    if !saved.is_empty() {
        let probe_results = block_on_lan(probe_saved_endpoints_for_discovery_async(
            saved,
            Duration::from_millis(LAN_PROBE_TIMEOUT_MS),
        ));
        for found in probe_results {
            discovered_by_id
                .entry(found.device_id.clone())
                .and_modify(|existing| {
                    existing.paired = true;
                    if existing.device_name.trim().is_empty() {
                        existing.device_name = found.device_name.clone();
                    }
                    if !found.requires_pin {
                        existing.requires_pin = false;
                    }
                })
                .or_insert(found);
        }
    }

    let mut result: Vec<LanDiscoveredDap> = discovered_by_id.into_values().collect();
    result.sort_by(|a, b| {
        b.paired
            .cmp(&a.paired)
            .then_with(|| {
                a.device_name
                    .to_ascii_lowercase()
                    .cmp(&b.device_name.to_ascii_lowercase())
            })
            .then_with(|| a.ip.cmp(&b.ip))
    });
    result
}

async fn probe_saved_endpoints_for_discovery_async(
    saved: &[SavedLanEndpoint],
    timeout: Duration,
) -> Vec<LanDiscoveredDap> {
    let Ok(client) = lan_client() else {
        return Vec::new();
    };

    let futs = saved.iter().map(|ep| {
        let ep = ep.clone();
        async move {
            match fetch_lan_status_with_client(
                client,
                &ep.last_ip,
                ep.port,
                &ep.pin,
                Some(&ep.device_name),
                Some(&ep.device_id),
                None,
                timeout,
            )
            .await
            {
                Ok(info) => Some(LanDiscoveredDap {
                    device_id: info.device.device_id,
                    device_name: info.device.name,
                    ip: ep.last_ip,
                    http_port: ep.port,
                    protocol_version: info.protocol_version,
                    paired: true,
                    requires_pin: false,
                }),
                Err(AppError::LanPinRequired(_)) => Some(LanDiscoveredDap {
                    device_id: ep.device_id,
                    device_name: if ep.device_name.trim().is_empty() {
                        format!("无线播放器 ({})", ep.last_ip)
                    } else {
                        ep.device_name
                    },
                    ip: ep.last_ip,
                    http_port: ep.port,
                    protocol_version: 3,
                    paired: true,
                    requires_pin: true,
                }),
                Err(_) => None,
            }
        }
    });

    join_all(futs).await.into_iter().flatten().collect()
}

/// Concurrently probe saved paired endpoints and return online `DapDeviceInfo`s plus any device IDs
/// that responded with HTTP 401/403 (`LanPinRequired`).
pub fn probe_saved_lan_endpoints(
    saved: &[SavedLanEndpoint],
    preferred_id: Option<&str>,
    timeout: Duration,
) -> SavedLanProbeReport {
    if saved.is_empty() {
        return SavedLanProbeReport::default();
    }
    let pref_owned = preferred_id.map(str::to_string);
    block_on_lan(async move {
        let Ok(client) = lan_client() else {
            return SavedLanProbeReport::default();
        };
        let futs = saved.iter().map(|ep| {
            let ep = ep.clone();
            let pref = pref_owned.clone();
            async move {
                let res = fetch_lan_status_with_client(
                    client,
                    &ep.last_ip,
                    ep.port,
                    &ep.pin,
                    Some(&ep.device_name),
                    Some(&ep.device_id),
                    pref.as_deref(),
                    timeout,
                )
                .await;
                (ep.device_id, res)
            }
        });

        let mut report = SavedLanProbeReport::default();
        for (saved_id, res) in join_all(futs).await {
            match res {
                Ok(info) => {
                    if let Some(dir) = info.target_dir {
                        report
                            .target_dirs
                            .insert(info.device.device_id.clone(), dir);
                    }
                    report.online_devices.push(info.device);
                }
                Err(AppError::LanPinRequired(_)) => {
                    report.pin_required_ids.insert(saved_id);
                }
                Err(_) => {}
            }
        }
        report
    })
}

// ============================================================================
// `:28920` HTTP Protocol — `GET /api/status`
// ============================================================================

#[derive(Debug, Default, Deserialize)]
pub(crate) struct LanStatusPayload {
    #[serde(default, alias = "deviceId", alias = "id")]
    pub device_id: String,
    #[serde(default, alias = "deviceName", alias = "name")]
    pub device_name: String,
    #[serde(default)]
    pub model: String,
    #[serde(default, alias = "brand")]
    pub manufacturer: String,
    #[serde(
        default,
        alias = "freeBytes",
        alias = "availableBytes",
        alias = "available_bytes"
    )]
    pub free_bytes: u64,
    #[serde(default, alias = "totalBytes")]
    pub total_bytes: u64,
    #[serde(default, alias = "usedBytes")]
    pub used_bytes: Option<u64>,
    #[serde(
        default,
        alias = "targetDir",
        alias = "musicDir",
        alias = "music_dir",
        alias = "targetRootDir",
        alias = "target_root_dir"
    )]
    pub target_dir: Option<String>,
    #[serde(default, alias = "targetMusicDir")]
    pub target_music_dir: Option<String>,
    #[serde(default, alias = "storageName")]
    pub storage_name: Option<String>,
    #[serde(default, alias = "protocolVersion", alias = "version")]
    pub protocol_version: Option<u32>,
}

pub fn fetch_lan_status(
    ip: &str,
    port: u16,
    pin: &str,
    fallback_name: Option<&str>,
    fallback_device_id: Option<&str>,
    preferred_id: Option<&str>,
) -> AppResult<LanStatusInfo> {
    let ip_owned = ip.to_string();
    let pin_owned = pin.to_string();
    let fb_name = fallback_name.map(str::to_string);
    let fb_id = fallback_device_id.map(str::to_string);
    let pref = preferred_id.map(str::to_string);
    block_on_lan(async move {
        let client = lan_client()?;
        fetch_lan_status_with_client(
            client,
            &ip_owned,
            port,
            &pin_owned,
            fb_name.as_deref(),
            fb_id.as_deref(),
            pref.as_deref(),
            Duration::from_millis(LAN_STATUS_TIMEOUT_MS),
        )
        .await
    })
}

#[allow(clippy::too_many_arguments)]
async fn fetch_lan_status_with_client(
    client: &Client,
    ip: &str,
    port: u16,
    pin: &str,
    fallback_name: Option<&str>,
    fallback_device_id: Option<&str>,
    preferred_id: Option<&str>,
    request_timeout: Duration,
) -> AppResult<LanStatusInfo> {
    let url = format!("{}/api/status", format_base_url(ip, port));
    let headers = build_pin_headers(pin)?;

    let resp = client
        .get(&url)
        .headers(headers)
        .timeout(request_timeout)
        .send()
        .await
        .map_err(|e| AppError::Network(format!("无法连接无线播放器 {ip}:{port}: {e}")))?;

    let status = resp.status();
    check_lan_auth_status(status)?;
    if !status.is_success() {
        return Err(AppError::Network(format!(
            "无线播放器状态接口返回异常 ({status})"
        )));
    }

    let raw_bytes =
        crate::artwork::read_bounded_bytes(resp, LAN_MAX_SMALL_JSON_BYTES, request_timeout)
            .await
            .map_err(|e| AppError::Network(format!("读取无线播放器状态响应失败: {e}")))?;
    let payload: LanStatusPayload = serde_json::from_slice(&raw_bytes)
        .map_err(|e| AppError::Parse(format!("解析无线播放器状态失败: {e}")))?;

    let raw_id = if !payload.device_id.trim().is_empty() {
        payload.device_id.trim()
    } else if let Some(fb) = fallback_device_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        fb
    } else {
        ip
    };
    let device_id = canonical_lan_device_id(raw_id);

    let name = if !payload.device_name.trim().is_empty() {
        payload.device_name.trim().to_string()
    } else if let Some(fb) = fallback_name.map(str::trim).filter(|s| !s.is_empty()) {
        fb.to_string()
    } else {
        format!("无线播放器 ({ip})")
    };

    let model = if !payload.model.trim().is_empty() {
        payload.model.trim().to_string()
    } else {
        "Wi-Fi 无线播放器".to_string()
    };

    let manufacturer = if !payload.manufacturer.trim().is_empty() {
        payload.manufacturer.trim().to_string()
    } else {
        "LAN Wi-Fi".to_string()
    };

    let target_dir = payload
        .target_dir
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| {
            payload
                .target_music_dir
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        });

    let storage_name = payload
        .storage_name
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            if let Some(ref dir) = target_dir {
                format!("无线存储 ({dir})")
            } else {
                "无线存储".to_string()
            }
        });

    let used_bytes = payload
        .used_bytes
        .unwrap_or_else(|| payload.total_bytes.saturating_sub(payload.free_bytes));

    let is_matched = is_portable_dap_match(&device_id, &name, &model, "", &manufacturer, preferred_id);

    let device = DapDeviceInfo {
        device_id,
        name,
        model,
        manufacturer,
        transport: DapTransport::LanWifi,
        is_fiio_matched: is_matched,
        connected: true,
        root_path_hint: Some(format!("{ip}:{port}")),
        storages: vec![DapStorageInfo {
            storage_id: LAN_STORAGE_ID.to_string(),
            name: storage_name,
            kind: DapStorageKind::SdCard,
            file_system: "Wi-Fi HTTP".to_string(),
            total_bytes: payload.total_bytes,
            free_bytes: payload.free_bytes,
            used_bytes,
            read_only: false,
        }],
    };

    Ok(LanStatusInfo {
        device,
        target_dir,
        protocol_version: payload.protocol_version.unwrap_or(3),
    })
}

// ============================================================================
// `:28920` HTTP Protocol — `GET /api/library` (with 404/501 graceful fallback)
// ============================================================================

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum LanLibraryWirePayload {
    Structured(LanLibraryStructured),
    FlatTracks(Vec<LanRemoteTrack>),
}

#[derive(Debug, Default, Deserialize)]
struct LanLibraryStructured {
    #[serde(default)]
    albums: Vec<LanRemoteAlbum>,
    #[serde(default, alias = "items", alias = "files")]
    tracks: Vec<LanRemoteTrack>,
    #[serde(default, alias = "targetDir")]
    target_dir: Option<String>,
    #[serde(default, alias = "targetMusicDir")]
    target_music_dir: Option<String>,
    #[serde(default, alias = "trackCount")]
    track_count: Option<u32>,
}

#[derive(Debug, Default, Deserialize)]
struct LanRemoteAlbum {
    #[serde(default)]
    id: Option<String>,
    #[serde(default, alias = "albumTitle", alias = "album_title")]
    title: String,
    #[serde(default, alias = "albumArtist", alias = "album_artist")]
    artist: String,
    #[serde(default, alias = "folderName")]
    folder_name: String,
    #[serde(default, alias = "relativeDir")]
    relative_dir: String,
    #[serde(
        default,
        alias = "relativePath",
        alias = "relPath",
        alias = "rel_path",
        alias = "path"
    )]
    relative_path: String,
    #[serde(default, alias = "folderPath")]
    folder_path: String,
    #[serde(default, alias = "formatBadge", alias = "format")]
    format_badge: String,
    #[serde(default, alias = "formatSpec")]
    format_spec: String,
    #[serde(default, alias = "hasCover")]
    has_cover: bool,
    #[serde(default, alias = "sampleRate")]
    sample_rate: u32,
    #[serde(default, alias = "bitDepth")]
    bit_depth: u16,
    #[serde(default, alias = "bitrateKbps")]
    bitrate_kbps: u32,
    #[serde(default, alias = "trackCount")]
    track_count: u32,
    #[serde(
        default,
        alias = "totalBytes",
        alias = "sizeBytes",
        alias = "size_bytes"
    )]
    total_bytes: u64,
    #[serde(
        default,
        alias = "totalDurationSecs",
        alias = "durationSecs",
        alias = "duration_secs"
    )]
    total_duration_secs: f64,
    #[serde(default)]
    tracks: Vec<LanRemoteTrack>,
}

impl LanRemoteAlbum {
    fn effective_relative_dir(&self) -> String {
        let primary = normalize_remote_rel_path(&self.relative_dir);
        if !primary.is_empty() {
            return primary;
        }
        let secondary = normalize_remote_rel_path(&self.relative_path);
        if !secondary.is_empty() {
            return secondary;
        }
        if !self.folder_path.trim().is_empty() {
            let norm_fp = self.folder_path.trim().replace('\\', "/");
            return norm_fp
                .trim_end_matches('/')
                .rsplit('/')
                .next()
                .unwrap_or("")
                .trim()
                .to_string();
        }
        String::new()
    }
}

#[derive(Debug, Default, Deserialize)]
struct LanRemoteTrack {
    #[serde(default)]
    id: Option<String>,
    #[serde(default, alias = "albumId")]
    album_id: Option<String>,
    #[serde(default, alias = "albumTitle", alias = "album")]
    album_title: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    artist: String,
    #[serde(default, alias = "fileName", alias = "name")]
    file_name: String,
    #[serde(
        default,
        alias = "relativePath",
        alias = "relPath",
        alias = "rel_path",
        alias = "path"
    )]
    relative_path: String,
    #[serde(default, alias = "filePath")]
    file_path: String,
    #[serde(default, alias = "discNo")]
    disc_no: Option<u32>,
    #[serde(default, alias = "trackNo")]
    track_no: Option<u32>,
    #[serde(default, alias = "durationSecs", alias = "duration")]
    duration_secs: f64,
    #[serde(default, alias = "sizeBytes", alias = "size")]
    size_bytes: u64,
    #[serde(default)]
    format: String,
    #[serde(default, alias = "sampleRate")]
    sample_rate: u32,
    #[serde(default, alias = "bitDepth")]
    bit_depth: u16,
    #[serde(default)]
    channels: u16,
    #[serde(default, alias = "bitrateKbps", alias = "bitrate")]
    bitrate_kbps: u32,
    #[serde(default, alias = "modifiedAt")]
    modified_at: i64,
}

impl LanRemoteTrack {
    fn effective_relative_path(&self) -> String {
        let primary = normalize_remote_rel_path(&self.relative_path);
        if !primary.is_empty() {
            return primary;
        }
        normalize_remote_rel_path(&self.file_path)
    }
}

/// Detailed result from `GET /api/library`, preserving remote `targetDir`, reported track count,
/// and the list of `(canonical_album_id, raw_remote_album_id)` entries whose `hasCover == true`.
#[derive(Debug, Clone, Default)]
pub struct LanLibraryScanOutput {
    pub albums: Vec<DapAlbum>,
    pub tracks: Vec<DapTrack>,
    pub total_tracks_reported: u32,
    pub target_dir: Option<String>,
    pub albums_with_remote_cover: Vec<(String, String)>,
}

/// Fetch remote wireless DAP library (`GET /api/library`).
/// Returns `Ok((Vec::new(), Vec::new()))` seamlessly on HTTP `404` or `501` so older Android DAP
/// firmware without `/api/library` still connects and supports `/api/diff` + `/api/upload`.
pub fn scan_lan_library(
    device: &DapDeviceInfo,
    endpoint: &SavedLanEndpoint,
    cached_meta: &HashMap<String, CachedDapTrackMeta>,
) -> AppResult<(Vec<DapAlbum>, Vec<DapTrack>)> {
    let detailed = scan_lan_library_detailed(device, endpoint, cached_meta)?;
    Ok((detailed.albums, detailed.tracks))
}

pub fn scan_lan_library_detailed(
    device: &DapDeviceInfo,
    endpoint: &SavedLanEndpoint,
    cached_meta: &HashMap<String, CachedDapTrackMeta>,
) -> AppResult<LanLibraryScanOutput> {
    let device_cloned = device.clone();
    let ep_cloned = endpoint.clone();
    let cache_cloned = cached_meta.clone();
    block_on_lan(async move {
        scan_lan_library_detailed_async(&device_cloned, &ep_cloned, &cache_cloned).await
    })
}

pub async fn scan_lan_library_async(
    device: &DapDeviceInfo,
    endpoint: &SavedLanEndpoint,
    cached_meta: &HashMap<String, CachedDapTrackMeta>,
) -> AppResult<(Vec<DapAlbum>, Vec<DapTrack>)> {
    let detailed = scan_lan_library_detailed_async(device, endpoint, cached_meta).await?;
    Ok((detailed.albums, detailed.tracks))
}

pub async fn scan_lan_library_detailed_async(
    device: &DapDeviceInfo,
    endpoint: &SavedLanEndpoint,
    cached_meta: &HashMap<String, CachedDapTrackMeta>,
) -> AppResult<LanLibraryScanOutput> {
    let client = lan_client()?;
    let request_timeout = Duration::from_secs(LAN_LIBRARY_TIMEOUT_SECS);
    let url = format!(
        "{}/api/library",
        format_base_url(&endpoint.last_ip, endpoint.port)
    );
    let headers = build_pin_headers(&endpoint.pin)?;

    let resp = client
        .get(&url)
        .headers(headers)
        .timeout(request_timeout)
        .send()
        .await
        .map_err(|e| AppError::Network(format!("读取无线播放器曲库失败: {e}")))?;

    let status = resp.status();
    check_lan_auth_status(status)?;
    if status == StatusCode::NOT_FOUND || status == StatusCode::NOT_IMPLEMENTED {
        info!(
            "无线播放器 {} 暂未提供 /api/library ({status})，已降级为仅同步模式",
            device.name
        );
        return Ok(LanLibraryScanOutput::default());
    }
    if !status.is_success() {
        return Err(AppError::Network(format!(
            "读取无线播放器曲库返回异常 ({status})"
        )));
    }

    let raw_bytes =
        crate::artwork::read_bounded_bytes(resp, LAN_MAX_LIBRARY_JSON_BYTES, request_timeout)
            .await
            .map_err(|e| AppError::Network(format!("读取无线播放器曲库内容失败: {e}")))?;
    if raw_bytes.is_empty() {
        return Ok(LanLibraryScanOutput::default());
    }

    let wire: LanLibraryWirePayload = serde_json::from_slice(&raw_bytes)
        .map_err(|e| AppError::Parse(format!("解析无线播放器曲库 JSON 失败: {e}")))?;

    Ok(convert_wire_library(device, wire, cached_meta))
}

#[inline]
fn sanitize_finite_nonneg_secs(v: f64) -> f64 {
    if v.is_finite() && v > 0.0 {
        v
    } else {
        0.0
    }
}

fn convert_wire_library(
    device: &DapDeviceInfo,
    wire: LanLibraryWirePayload,
    cached_meta: &HashMap<String, CachedDapTrackMeta>,
) -> LanLibraryScanOutput {
    let storage = device.storages.first();
    let storage_id = storage
        .map(|s| s.storage_id.clone())
        .unwrap_or_else(|| LAN_STORAGE_ID.to_string());
    let storage_name = storage
        .map(|s| s.name.clone())
        .unwrap_or_else(|| "无线存储".to_string());
    let storage_kind = storage.map(|s| s.kind).unwrap_or(DapStorageKind::SdCard);

    let (raw_albums, mut raw_tracks, target_dir, reported_track_count) = match wire {
        LanLibraryWirePayload::Structured(s) => (
            s.albums,
            s.tracks,
            s.target_dir
                .map(|d| d.trim().to_string())
                .filter(|d| !d.is_empty())
                .or_else(|| {
                    s.target_music_dir
                        .map(|d| d.trim().to_string())
                        .filter(|d| !d.is_empty())
                }),
            s.track_count.unwrap_or(0),
        ),
        LanLibraryWirePayload::FlatTracks(t) => (Vec::new(), t, None, 0),
    };

    let mut albums_by_id: HashMap<String, DapAlbum> = HashMap::new();
    let mut album_id_by_rel_dir: HashMap<String, String> = HashMap::new();
    let mut album_id_by_raw_id: HashMap<String, String> = HashMap::new();
    let mut albums_with_remote_cover: Vec<(String, String)> = Vec::new();

    for mut ra in raw_albums {
        let rel_dir = ra.effective_relative_dir();
        let folder_name = if !ra.folder_name.trim().is_empty() {
            ra.folder_name.trim().to_string()
        } else if !rel_dir.is_empty() {
            rel_dir
                .rsplit('/')
                .next()
                .unwrap_or(&storage_name)
                .to_string()
        } else if !ra.folder_path.trim().is_empty() {
            Path::new(ra.folder_path.trim())
                .file_name()
                .and_then(|n| n.to_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(&storage_name)
                .to_string()
        } else if !ra.title.trim().is_empty() {
            ra.title.trim().to_string()
        } else {
            storage_name.clone()
        };

        let (dir_artist, dir_title, dir_hint) = infer_folder_metadata(&folder_name);
        let raw_album_id = ra
            .id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);

        let folder_object_id = if let Some(ref raw_id) = raw_album_id {
            let rel_for_oid = if rel_dir.is_empty() {
                folder_name.as_str()
            } else {
                rel_dir.as_str()
            };
            encode_lan_album_object_id(raw_id, rel_for_oid)
        } else if rel_dir.is_empty() {
            format!("lan_dir::{folder_name}")
        } else {
            format!("lan_dir::{rel_dir}")
        };
        let parent_object_id = rel_dir
            .rsplit_once('/')
            .map(|(p, _)| format!("lan_dir::{p}"))
            .unwrap_or_else(|| storage_id.clone());

        let canonical_aid = raw_album_id
            .as_deref()
            .map(|raw| stable_dap_id(&format!("{}|alb|{}", device.device_id, raw)))
            .unwrap_or_else(|| {
                stable_dap_id(&format!(
                    "{}|{}|{}",
                    device.device_id, storage_id, folder_object_id
                ))
            });

        if let Some(ref raw_id) = raw_album_id {
            album_id_by_raw_id.insert(raw_id.clone(), canonical_aid.clone());
            if ra.has_cover {
                albums_with_remote_cover.push((canonical_aid.clone(), raw_id.clone()));
            }
        }
        if !rel_dir.is_empty() {
            album_id_by_rel_dir.insert(rel_dir.to_ascii_lowercase(), canonical_aid.clone());
        }

        let title = if !ra.title.trim().is_empty() {
            ra.title.trim().to_string()
        } else {
            dir_title
        };
        let artist = if !ra.artist.trim().is_empty() {
            ra.artist.trim().to_string()
        } else {
            dir_artist.unwrap_or_else(|| "Unknown Artist".to_string())
        };
        let format_badge = if !ra.format_badge.trim().is_empty() {
            ra.format_badge.trim().to_string()
        } else if !ra.format_spec.trim().is_empty() {
            ra.format_spec.trim().to_string()
        } else {
            dir_hint.unwrap_or_default()
        };

        for mut nested_track in ra.tracks.drain(..) {
            if nested_track.album_id.is_none() {
                nested_track.album_id = Some(canonical_aid.clone());
            }
            if nested_track.album_title.trim().is_empty() {
                nested_track.album_title = title.clone();
            }
            if nested_track.artist.trim().is_empty() {
                nested_track.artist = artist.clone();
            }
            if nested_track.relative_path.trim().is_empty() && !nested_track.file_name.trim().is_empty()
            {
                nested_track.relative_path = join_lan_rel_path(&rel_dir, &nested_track.file_name);
            }
            raw_tracks.push(nested_track);
        }

        albums_by_id.insert(
            canonical_aid.clone(),
            DapAlbum {
                id: canonical_aid,
                device_id: device.device_id.clone(),
                storage_id: storage_id.clone(),
                storage_name: storage_name.clone(),
                storage_kind,
                folder_object_id,
                parent_object_id,
                title,
                artist,
                folder_name,
                relative_path: rel_dir,
                format_badge,
                sample_rate: ra.sample_rate,
                bit_depth: ra.bit_depth,
                bitrate_kbps: ra.bitrate_kbps,
                track_count: ra.track_count,
                total_bytes: ra.total_bytes,
                total_duration_secs: sanitize_finite_nonneg_secs(ra.total_duration_secs),
                cover_path: None,
                cover_thumb_path: None,
                cover_updated_at: 0,
            },
        );
    }

    let mut tracks_by_album: HashMap<String, Vec<DapTrack>> = HashMap::new();
    let mut cached_cover_by_album: HashMap<String, String> = HashMap::new();

    for (idx, rt) in raw_tracks.into_iter().enumerate() {
        let mut rel_path = rt.effective_relative_path();
        let file_name = if !rt.file_name.trim().is_empty() {
            rt.file_name.trim().to_string()
        } else if !rel_path.is_empty() {
            rel_path.rsplit('/').next().unwrap_or("track").to_string()
        } else if !rt.title.trim().is_empty() {
            rt.title.trim().to_string()
        } else {
            format!("track_{}", idx + 1)
        };

        if is_appledouble_or_hidden_junk(&file_name) {
            continue;
        }
        if rel_path.is_empty() {
            rel_path = file_name.clone();
        }

        let rel_dir = rel_path
            .rsplit_once('/')
            .map(|(dir, _)| dir.to_string())
            .unwrap_or_default();
        let folder_name = if !rel_dir.is_empty() {
            rel_dir
                .rsplit('/')
                .next()
                .unwrap_or(&storage_name)
                .to_string()
        } else if !rt.album_title.trim().is_empty() {
            rt.album_title.trim().to_string()
        } else {
            storage_name.clone()
        };

        let (dir_artist, dir_album, _) = infer_folder_metadata(&folder_name);

        let resolved_album_id = rt
            .album_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .and_then(|raw| {
                if albums_by_id.contains_key(raw) {
                    Some(raw.to_string())
                } else {
                    album_id_by_raw_id.get(raw).cloned()
                }
            })
            .or_else(|| {
                if !rel_dir.is_empty() {
                    album_id_by_rel_dir.get(&rel_dir.to_ascii_lowercase()).cloned()
                } else {
                    None
                }
            })
            .unwrap_or_else(|| {
                let folder_oid = if rel_dir.is_empty() {
                    format!("lan_dir::{folder_name}")
                } else {
                    format!("lan_dir::{rel_dir}")
                };
                let aid = stable_dap_id(&format!(
                    "{}|{}|{}",
                    device.device_id, storage_id, folder_oid
                ));
                if !rel_dir.is_empty() {
                    album_id_by_rel_dir.insert(rel_dir.to_ascii_lowercase(), aid.clone());
                }
                albums_by_id.entry(aid.clone()).or_insert_with(|| {
                    let parent_oid = rel_dir
                        .rsplit_once('/')
                        .map(|(p, _)| format!("lan_dir::{p}"))
                        .unwrap_or_else(|| storage_id.clone());
                    DapAlbum {
                        id: aid.clone(),
                        device_id: device.device_id.clone(),
                        storage_id: storage_id.clone(),
                        storage_name: storage_name.clone(),
                        storage_kind,
                        folder_object_id: folder_oid,
                        parent_object_id: parent_oid,
                        title: if !rt.album_title.trim().is_empty() {
                            rt.album_title.trim().to_string()
                        } else {
                            dir_album.clone()
                        },
                        artist: if !rt.artist.trim().is_empty() {
                            rt.artist.trim().to_string()
                        } else {
                            dir_artist
                                .clone()
                                .unwrap_or_else(|| "Unknown Artist".to_string())
                        },
                        folder_name: folder_name.clone(),
                        relative_path: rel_dir.clone(),
                        format_badge: String::new(),
                        sample_rate: 0,
                        bit_depth: 0,
                        bitrate_kbps: 0,
                        track_count: 0,
                        total_bytes: 0,
                        total_duration_secs: 0.0,
                        cover_path: None,
                        cover_thumb_path: None,
                        cover_updated_at: 0,
                    }
                });
                aid
            });

        let (fname_track_no, fname_title, fname_fmt) = infer_filename_metadata(&file_name);
        let title = if !rt.title.trim().is_empty() {
            rt.title.trim().to_string()
        } else {
            fname_title
        };
        let artist = if !rt.artist.trim().is_empty() {
            rt.artist.trim().to_string()
        } else {
            dir_artist.unwrap_or_else(|| "Unknown Artist".to_string())
        };
        let album_title = if !rt.album_title.trim().is_empty() {
            rt.album_title.trim().to_string()
        } else {
            albums_by_id
                .get(&resolved_album_id)
                .map(|a| a.title.clone())
                .unwrap_or(dir_album)
        };
        let format = if !rt.format.trim().is_empty() {
            rt.format.trim().to_ascii_uppercase()
        } else {
            fname_fmt
        };

        let mut sample_rate = rt.sample_rate;
        let mut bit_depth = rt.bit_depth;
        let mut channels = if rt.channels > 0 { rt.channels } else { 2 };
        let mut duration_secs = sanitize_finite_nonneg_secs(rt.duration_secs);
        let mut bitrate_kbps = rt.bitrate_kbps;

        let meta_key = dap_track_meta_cache_key(
            &device.device_id,
            &rel_path,
            rt.size_bytes,
            rt.modified_at,
        );
        if let Some(cached) = cached_meta.get(&meta_key) {
            if sample_rate == 0 && cached.sample_rate > 0 {
                sample_rate = cached.sample_rate;
            }
            if bit_depth == 0 && cached.bit_depth > 0 {
                bit_depth = cached.bit_depth;
            }
            if channels == 0 && cached.channels > 0 {
                channels = cached.channels;
            }
            let cached_duration_secs = sanitize_finite_nonneg_secs(cached.duration_secs);
            if duration_secs <= 0.0 && cached_duration_secs > 0.0 {
                duration_secs = cached_duration_secs;
            }
            if bitrate_kbps == 0 && cached.bitrate_kbps > 0 {
                bitrate_kbps = cached.bitrate_kbps;
            }
            if let Some(ref cov) = cached.cover_path {
                if Path::new(cov).is_file() {
                    cached_cover_by_album
                        .entry(resolved_album_id.clone())
                        .or_insert_with(|| cov.clone());
                }
            }
        }

        if sample_rate == 0 && bit_depth == 0 {
            if let Some((hsr, hbd)) = parse_spec_hint_for_track(
                &rel_path,
                &folder_name,
                &artist,
                &album_title,
                &file_name,
            ) {
                sample_rate = hsr;
                bit_depth = hbd;
            }
        }
        if rt.size_bytes > 0 && (bitrate_kbps == 0 || duration_secs <= 0.0) {
            let (est_sr, est_bd, est_br, est_dur) = estimate_unprobed_track_bitrate_and_duration(
                &format,
                rt.size_bytes,
                sample_rate,
                bit_depth,
                channels,
                duration_secs,
            );
            if sample_rate == 0 && est_sr > 0 {
                sample_rate = est_sr;
            }
            if bit_depth == 0 && est_bd > 0 {
                bit_depth = est_bd;
            }
            if bitrate_kbps == 0 && est_br > 0 {
                bitrate_kbps = est_br;
            }
            let safe_est_dur = sanitize_finite_nonneg_secs(est_dur);
            if duration_secs <= 0.0 && safe_est_dur > 0.0 {
                duration_secs = safe_est_dur;
            }
        }

        let raw_track_id = rt
            .id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let object_id = match raw_track_id {
            Some(raw_id) => encode_lan_track_object_id(raw_id, &rel_path),
            None => format!("lan_file::{rel_path}"),
        };
        let parent_object_id = albums_by_id
            .get(&resolved_album_id)
            .map(|a| a.folder_object_id.clone())
            .unwrap_or_else(|| storage_id.clone());
        let track_id = raw_track_id
            .map(|raw| stable_dap_id(&format!("{}|trk|{}", device.device_id, raw)))
            .unwrap_or_else(|| stable_dap_id(&format!("{}|{}", device.device_id, object_id)));

        let track = DapTrack {
            id: track_id,
            device_id: device.device_id.clone(),
            storage_id: storage_id.clone(),
            storage_name: storage_name.clone(),
            object_id,
            parent_object_id,
            album_id: resolved_album_id.clone(),
            album_title,
            title,
            artist,
            file_name,
            relative_path: rel_path,
            disc_no: rt.disc_no.unwrap_or(1).max(1),
            track_no: rt
                .track_no
                .or(fname_track_no)
                .unwrap_or((idx + 1) as u32),
            duration_secs,
            size_bytes: rt.size_bytes,
            format,
            sample_rate,
            bit_depth,
            channels,
            bitrate_kbps,
            modified_at: rt.modified_at,
            can_delete: false,
        };

        tracks_by_album
            .entry(resolved_album_id)
            .or_default()
            .push(track);
    }

    let mut albums: Vec<DapAlbum> = Vec::with_capacity(albums_by_id.len());
    let mut tracks: Vec<DapTrack> = Vec::new();

    for (aid, mut alb) in albums_by_id {
        if let Some(cov) = cached_cover_by_album.get(&aid) {
            alb.cover_path = Some(cov.clone());
        }
        if let Some(mut alb_tracks) = tracks_by_album.remove(&aid) {
            sort_dap_tracks(&mut alb_tracks);
            let (_, _, dir_hint) = infer_folder_metadata(&alb.folder_name);
            let (badge, sr, bd) = format_badge_from_tracks(&alb_tracks, dir_hint.as_deref());
            if alb.format_badge.trim().is_empty() {
                alb.format_badge = badge;
            }
            if alb.sample_rate == 0 {
                alb.sample_rate = sr;
            }
            if alb.bit_depth == 0 {
                alb.bit_depth = bd;
            }
            if alb.bitrate_kbps == 0 {
                alb.bitrate_kbps = compute_album_avg_bitrate(&alb_tracks);
            }
            alb.track_count = alb_tracks.len() as u32;
            alb.total_bytes = alb_tracks.iter().map(|t| t.size_bytes).sum();
            alb.total_duration_secs = sanitize_finite_nonneg_secs(
                alb_tracks
                    .iter()
                    .map(|t| sanitize_finite_nonneg_secs(t.duration_secs))
                    .sum(),
            );
            tracks.extend(alb_tracks);
        } else {
            alb.total_duration_secs = sanitize_finite_nonneg_secs(alb.total_duration_secs);
        }
        albums.push(alb);
    }

    albums.sort_by(|a, b| {
        a.artist
            .to_ascii_lowercase()
            .cmp(&b.artist.to_ascii_lowercase())
            .then_with(|| {
                a.title
                    .to_ascii_lowercase()
                    .cmp(&b.title.to_ascii_lowercase())
            })
    });

    let sum_album_tracks: u32 = albums.iter().map(|a| a.track_count).sum();
    let total_tracks_reported = reported_track_count
        .max(sum_album_tracks)
        .max(tracks.len() as u32);

    LanLibraryScanOutput {
        albums,
        tracks,
        total_tracks_reported,
        target_dir,
        albums_with_remote_cover,
    }
}

// ============================================================================
// `:28920` HTTP Protocol — `GET /api/album`, `GET /api/cover`,
// `POST /api/playlists/sync`, `POST /api/favorites/sync`
// ============================================================================

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum LanAlbumDetailWire {
    Structured(LanAlbumDetailPayload),
    FlatTracks(Vec<LanRemoteTrack>),
}

#[derive(Debug, Default, Deserialize)]
struct LanAlbumDetailPayload {
    #[serde(default)]
    album: Option<LanRemoteAlbum>,
    #[serde(default, alias = "items")]
    tracks: Vec<LanRemoteTrack>,
}

/// Fetch full track list for a wireless DAP album (`GET /api/album?id=<urlencoded>`),
/// preserving raw remote track IDs inside `object_id = lan_track::<raw_track_id>::<rel_path>`.
pub fn fetch_lan_album_tracks(
    endpoint: &SavedLanEndpoint,
    pin: &str,
    raw_album_id: &str,
) -> AppResult<Vec<DapTrack>> {
    let ep = endpoint.clone();
    let pin_owned = pin.to_string();
    let album_id_owned = raw_album_id.to_string();
    block_on_lan(async move {
        fetch_lan_album_tracks_async(&ep, &pin_owned, &album_id_owned).await
    })
}

pub async fn fetch_lan_album_tracks_async(
    endpoint: &SavedLanEndpoint,
    pin: &str,
    raw_album_id: &str,
) -> AppResult<Vec<DapTrack>> {
    let raw_aid = raw_album_id.trim();
    if raw_aid.is_empty() {
        return Err(AppError::InvalidInput("远端专辑 ID 不能为空".to_string()));
    }
    let effective_pin = if !pin.trim().is_empty() {
        pin.trim()
    } else {
        endpoint.pin.trim()
    };

    let client = lan_client()?;
    let request_timeout = Duration::from_secs(LAN_ALBUM_TIMEOUT_SECS);
    let url = format!(
        "{}/api/album?id={}",
        format_base_url(&endpoint.last_ip, endpoint.port),
        urlencoding::encode(raw_aid)
    );
    let headers = build_pin_headers(effective_pin)?;

    let resp = client
        .get(&url)
        .headers(headers)
        .timeout(request_timeout)
        .send()
        .await
        .map_err(|e| AppError::Network(format!("读取无线播放器专辑曲目失败: {e}")))?;

    let status = resp.status();
    check_lan_auth_status(status)?;
    if status == StatusCode::NOT_FOUND {
        return Err(AppError::NotFound(format!("无线播放器上未找到专辑: {raw_aid}")));
    }
    if !status.is_success() {
        return Err(AppError::Network(format!(
            "读取无线播放器专辑曲目返回异常 ({status})"
        )));
    }

    let raw_bytes =
        crate::artwork::read_bounded_bytes(resp, LAN_MAX_MEDIUM_JSON_BYTES, request_timeout)
            .await
            .map_err(|e| AppError::Network(format!("读取无线播放器专辑曲目响应失败: {e}")))?;
    if raw_bytes.is_empty() {
        return Ok(Vec::new());
    }

    let wire: LanAlbumDetailWire = serde_json::from_slice(&raw_bytes)
        .map_err(|e| AppError::Parse(format!("解析无线播放器专辑详情 JSON 失败: {e}")))?;

    let (remote_album, raw_tracks) = match wire {
        LanAlbumDetailWire::Structured(s) => (s.album, s.tracks),
        LanAlbumDetailWire::FlatTracks(t) => (None, t),
    };

    let device_id = canonical_lan_device_id(&endpoint.device_id);
    let storage_id = LAN_STORAGE_ID.to_string();
    let storage_name = "无线存储".to_string();
    let canonical_aid = stable_dap_id(&format!("{device_id}|alb|{raw_aid}"));

    let alb_rel_dir = remote_album
        .as_ref()
        .map(LanRemoteAlbum::effective_relative_dir)
        .unwrap_or_default();
    let alb_title_fallback = remote_album
        .as_ref()
        .map(|a| a.title.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_default();
    let alb_artist_fallback = remote_album
        .as_ref()
        .map(|a| a.artist.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Unknown Artist".to_string());
    let parent_object_id = encode_lan_album_object_id(raw_aid, &alb_rel_dir);

    let mut out = Vec::with_capacity(raw_tracks.len());
    for (idx, rt) in raw_tracks.into_iter().enumerate() {
        let mut rel_path = rt.effective_relative_path();
        let file_name = if !rt.file_name.trim().is_empty() {
            rt.file_name.trim().to_string()
        } else if !rel_path.is_empty() {
            rel_path.rsplit('/').next().unwrap_or("track").to_string()
        } else if !rt.title.trim().is_empty() {
            rt.title.trim().to_string()
        } else {
            format!("track_{}", idx + 1)
        };
        if is_appledouble_or_hidden_junk(&file_name) {
            continue;
        }
        if rel_path.is_empty() {
            rel_path = join_lan_rel_path(&alb_rel_dir, &file_name);
        }

        let rel_dir = rel_path
            .rsplit_once('/')
            .map(|(dir, _)| dir.to_string())
            .unwrap_or_else(|| alb_rel_dir.clone());
        let folder_name = rel_dir
            .rsplit('/')
            .next()
            .filter(|s| !s.is_empty())
            .unwrap_or(&alb_title_fallback)
            .to_string();

        let (dir_artist, dir_album, _) = infer_folder_metadata(&folder_name);
        let (fname_track_no, fname_title, fname_fmt) = infer_filename_metadata(&file_name);

        let title = if !rt.title.trim().is_empty() {
            rt.title.trim().to_string()
        } else {
            fname_title
        };
        let artist = if !rt.artist.trim().is_empty() {
            rt.artist.trim().to_string()
        } else if !alb_artist_fallback.is_empty() {
            alb_artist_fallback.clone()
        } else {
            dir_artist.unwrap_or_else(|| "Unknown Artist".to_string())
        };
        let album_title = if !rt.album_title.trim().is_empty() {
            rt.album_title.trim().to_string()
        } else if !alb_title_fallback.is_empty() {
            alb_title_fallback.clone()
        } else {
            dir_album
        };
        let format = if !rt.format.trim().is_empty() {
            rt.format.trim().to_ascii_uppercase()
        } else {
            fname_fmt
        };

        let mut sample_rate = rt.sample_rate;
        let mut bit_depth = rt.bit_depth;
        let channels = if rt.channels > 0 { rt.channels } else { 2 };
        let mut duration_secs = sanitize_finite_nonneg_secs(rt.duration_secs);
        let mut bitrate_kbps = rt.bitrate_kbps;

        if sample_rate == 0 && bit_depth == 0 {
            if let Some((hsr, hbd)) = parse_spec_hint_for_track(
                &rel_path,
                &folder_name,
                &artist,
                &album_title,
                &file_name,
            ) {
                sample_rate = hsr;
                bit_depth = hbd;
            }
        }
        if rt.size_bytes > 0 && (bitrate_kbps == 0 || duration_secs <= 0.0) {
            let (est_sr, est_bd, est_br, est_dur) = estimate_unprobed_track_bitrate_and_duration(
                &format,
                rt.size_bytes,
                sample_rate,
                bit_depth,
                channels,
                duration_secs,
            );
            if sample_rate == 0 && est_sr > 0 {
                sample_rate = est_sr;
            }
            if bit_depth == 0 && est_bd > 0 {
                bit_depth = est_bd;
            }
            if bitrate_kbps == 0 && est_br > 0 {
                bitrate_kbps = est_br;
            }
            let safe_est_dur = sanitize_finite_nonneg_secs(est_dur);
            if duration_secs <= 0.0 && safe_est_dur > 0.0 {
                duration_secs = safe_est_dur;
            }
        }

        let raw_track_id = rt.id.as_deref().map(str::trim).filter(|s| !s.is_empty());
        let object_id = match raw_track_id {
            Some(raw_id) => encode_lan_track_object_id(raw_id, &rel_path),
            None => format!("lan_file::{rel_path}"),
        };
        let track_id = raw_track_id
            .map(|raw| stable_dap_id(&format!("{device_id}|trk|{raw}")))
            .unwrap_or_else(|| stable_dap_id(&format!("{device_id}|{object_id}")));

        out.push(DapTrack {
            id: track_id,
            device_id: device_id.clone(),
            storage_id: storage_id.clone(),
            storage_name: storage_name.clone(),
            object_id,
            parent_object_id: parent_object_id.clone(),
            album_id: canonical_aid.clone(),
            album_title,
            title,
            artist,
            file_name,
            relative_path: rel_path,
            disc_no: rt.disc_no.unwrap_or(1).max(1),
            track_no: rt
                .track_no
                .or(fname_track_no)
                .unwrap_or((idx + 1) as u32),
            duration_secs,
            size_bytes: rt.size_bytes,
            format,
            sample_rate,
            bit_depth,
            channels,
            bitrate_kbps,
            modified_at: rt.modified_at,
            can_delete: false,
        });
    }

    sort_dap_tracks(&mut out);
    Ok(out)
}

/// Download a remote album cover from `GET /api/cover?albumId=<urlencoded>&pin=<urlencoded>`
/// (also sending `X-HiRes-Pin` header), validate JPEG/PNG/WebP magic bytes, and atomically write
/// via temp file -> rename to `dest_path` (appending the detected image extension when `dest_path`
/// has no extension). Returns `Ok(None)` cleanly on HTTP `404` / `204`.
pub fn download_lan_album_cover(
    endpoint: &SavedLanEndpoint,
    pin: &str,
    raw_album_id: &str,
    dest_path: &Path,
) -> AppResult<Option<PathBuf>> {
    let ep = endpoint.clone();
    let pin_owned = pin.to_string();
    let aid_owned = raw_album_id.to_string();
    let dest_owned = dest_path.to_path_buf();
    block_on_lan(async move {
        download_lan_album_cover_async(&ep, &pin_owned, &aid_owned, &dest_owned).await
    })
}

pub async fn download_lan_album_cover_async(
    endpoint: &SavedLanEndpoint,
    pin: &str,
    raw_album_id: &str,
    dest_path: &Path,
) -> AppResult<Option<PathBuf>> {
    let raw_aid = raw_album_id.trim();
    if raw_aid.is_empty() {
        return Ok(None);
    }
    let effective_pin = if !pin.trim().is_empty() {
        pin.trim()
    } else {
        endpoint.pin.trim()
    };

    let client = lan_client()?;
    let request_timeout = Duration::from_secs(LAN_COVER_TIMEOUT_SECS);
    let url = format!(
        "{}/api/cover?albumId={}&pin={}",
        format_base_url(&endpoint.last_ip, endpoint.port),
        urlencoding::encode(raw_aid),
        urlencoding::encode(effective_pin),
    );
    let headers = build_pin_headers(effective_pin)?;

    let resp = client
        .get(&url)
        .headers(headers)
        .timeout(request_timeout)
        .send()
        .await
        .map_err(|e| AppError::Network(format!("拉取无线播放器专辑封面失败: {e}")))?;

    let status = resp.status();
    check_lan_auth_status(status)?;
    if status == StatusCode::NOT_FOUND || status == StatusCode::NO_CONTENT {
        return Ok(None);
    }
    if !status.is_success() {
        return Err(AppError::Network(format!(
            "拉取无线播放器专辑封面返回异常 ({status})"
        )));
    }

    let bytes = crate::artwork::read_bounded_bytes(resp, LAN_MAX_COVER_BYTES, request_timeout)
        .await
        .map_err(|e| AppError::Network(format!("读取无线播放器封面字节失败: {e}")))?;

    let Some(detected_ext) = tags::detect_valid_image_magic(&bytes) else {
        return Err(AppError::Parse(
            "无线播放器返回的封面不是有效的 JPEG/PNG/WebP 图片".to_string(),
        ));
    };

    let final_path = if dest_path.extension().is_some() {
        dest_path.to_path_buf()
    } else {
        dest_path.with_extension(detected_ext)
    };

    let Some(parent) = final_path.parent() else {
        return Err(AppError::InvalidInput("无效的封面缓存路径".to_string()));
    };
    std::fs::create_dir_all(parent)?;
    let tmp_path = parent.join(format!(".hrd_lan_cov_{}.tmp", Uuid::new_v4().simple()));
    std::fs::write(&tmp_path, &bytes)?;
    if final_path.exists() {
        let _ = std::fs::remove_file(&final_path);
    }
    std::fs::rename(&tmp_path, &final_path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp_path);
        AppError::Io(format!("写入无线播放器封面缓存失败: {e}"))
    })?;

    Ok(Some(final_path))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LanPlaylistTrackPayload {
    pub rel: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub track_no: u32,
}

#[derive(Debug, Serialize)]
struct LanPlaylistSyncRequestWire<'a> {
    name: &'a str,
    m3u8: &'a str,
    tracks: &'a [LanPlaylistTrackPayload],
    replace: bool,
}

#[derive(Debug, Default, Deserialize)]
struct LanPlaylistSyncItemResult {
    #[serde(default, alias = "matchedTracks")]
    matched_tracks: u32,
    #[serde(default, alias = "unmatchedTracks")]
    unmatched_tracks: u32,
}

#[derive(Debug, Default, Deserialize)]
struct LanPlaylistSyncResponseWire {
    #[serde(default, alias = "syncedPlaylists")]
    synced_playlists: Vec<LanPlaylistSyncItemResult>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LanPlaylistSyncOutcome {
    SyncedNative {
        matched_tracks: u32,
        unmatched_tracks: u32,
    },
    UnsupportedFallback,
}

/// Sync a playlist natively via `POST /api/playlists/sync`, returning
/// `Ok(LanPlaylistSyncOutcome::UnsupportedFallback)` when an older Android DAP returns 404/405/501
/// so the caller can seamlessly fall back to `PUT /api/upload`.
pub fn sync_lan_playlist(
    endpoint: &SavedLanEndpoint,
    pin: &str,
    name: &str,
    m3u8: &str,
    tracks: &[LanPlaylistTrackPayload],
    replace: bool,
) -> AppResult<LanPlaylistSyncOutcome> {
    let ep = endpoint.clone();
    let pin_owned = pin.to_string();
    let name_owned = name.to_string();
    let m3u8_owned = m3u8.to_string();
    let tracks_owned = tracks.to_vec();
    block_on_lan(async move {
        sync_lan_playlist_async(&ep, &pin_owned, &name_owned, &m3u8_owned, &tracks_owned, replace)
            .await
    })
}

pub async fn sync_lan_playlist_async(
    endpoint: &SavedLanEndpoint,
    pin: &str,
    name: &str,
    m3u8: &str,
    tracks: &[LanPlaylistTrackPayload],
    replace: bool,
) -> AppResult<LanPlaylistSyncOutcome> {
    let effective_pin = if !pin.trim().is_empty() {
        pin.trim()
    } else {
        endpoint.pin.trim()
    };

    let client = lan_client()?;
    let request_timeout = Duration::from_secs(LAN_SYNC_META_TIMEOUT_SECS);
    let url = format!(
        "{}/api/playlists/sync",
        format_base_url(&endpoint.last_ip, endpoint.port)
    );
    let headers = build_pin_headers(effective_pin)?;
    let req_body = LanPlaylistSyncRequestWire {
        name,
        m3u8,
        tracks,
        replace,
    };

    let resp = client
        .post(&url)
        .headers(headers)
        .timeout(request_timeout)
        .json(&req_body)
        .send()
        .await
        .map_err(|e| AppError::Network(format!("同步无线歌单失败: {e}")))?;

    let status = resp.status();
    check_lan_auth_status(status)?;
    if status == StatusCode::NOT_FOUND
        || status == StatusCode::METHOD_NOT_ALLOWED
        || status == StatusCode::NOT_IMPLEMENTED
    {
        return Ok(LanPlaylistSyncOutcome::UnsupportedFallback);
    }
    if !status.is_success() {
        return Err(AppError::Network(format!(
            "无线歌单同步接口返回异常 ({status})"
        )));
    }

    let parsed = crate::artwork::read_bounded_json::<LanPlaylistSyncResponseWire>(
        resp,
        LAN_MAX_MEDIUM_JSON_BYTES,
        request_timeout,
    )
    .await
    .unwrap_or_default();
    let first = parsed.synced_playlists.into_iter().next().unwrap_or_default();
    Ok(LanPlaylistSyncOutcome::SyncedNative {
        matched_tracks: first.matched_tracks,
        unmatched_tracks: first.unmatched_tracks,
    })
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LanFavoriteTrackPayload {
    #[serde(default, alias = "path", alias = "filePath", alias = "rel")]
    pub relative_path: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub artist: Option<String>,
    #[serde(default)]
    pub album: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LanFavoriteAlbumPayload {
    #[serde(default, alias = "path", alias = "folderPath", alias = "relative_path")]
    pub relative_path: Option<String>,
    #[serde(default, skip_serializing, alias = "relative_dir")]
    pub relative_dir: Option<String>,
    #[serde(default, alias = "folder_name")]
    pub folder_name: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub artist: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LanFavoritesSyncPayload {
    #[serde(default)]
    pub tracks: Vec<LanFavoriteTrackPayload>,
    #[serde(default)]
    pub albums: Vec<LanFavoriteAlbumPayload>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LanFavoritesSyncResponse {
    #[serde(default)]
    pub ok: bool,
    #[serde(skip)]
    pub supported: bool,
    #[serde(default, alias = "added_tracks")]
    pub added_tracks: Option<u32>,
    #[serde(default, alias = "added_albums")]
    pub added_albums: Option<u32>,
    #[serde(default)]
    pub tracks: Vec<LanFavoriteTrackPayload>,
    #[serde(default)]
    pub albums: Vec<LanFavoriteAlbumPayload>,
}

/// Bidirectional favorites exchange via `POST /api/favorites/sync`.
/// Handles HTTP `404`/`405`/`501` gracefully (`supported = false`) for older Android builds.
pub fn sync_lan_favorites(
    endpoint: &SavedLanEndpoint,
    pin: &str,
    local_favorites_payload: &LanFavoritesSyncPayload,
) -> AppResult<LanFavoritesSyncResponse> {
    let ep = endpoint.clone();
    let pin_owned = pin.to_string();
    let payload_owned = local_favorites_payload.clone();
    block_on_lan(async move {
        sync_lan_favorites_async(&ep, &pin_owned, &payload_owned).await
    })
}

pub async fn sync_lan_favorites_async(
    endpoint: &SavedLanEndpoint,
    pin: &str,
    local_favorites_payload: &LanFavoritesSyncPayload,
) -> AppResult<LanFavoritesSyncResponse> {
    let effective_pin = if !pin.trim().is_empty() {
        pin.trim()
    } else {
        endpoint.pin.trim()
    };

    let client = lan_client()?;
    let request_timeout = Duration::from_secs(LAN_SYNC_META_TIMEOUT_SECS);
    let url = format!(
        "{}/api/favorites/sync",
        format_base_url(&endpoint.last_ip, endpoint.port)
    );
    let headers = build_pin_headers(effective_pin)?;

    let resp = client
        .post(&url)
        .headers(headers)
        .timeout(request_timeout)
        .json(local_favorites_payload)
        .send()
        .await
        .map_err(|e| AppError::Network(format!("同步无线收藏失败: {e}")))?;

    let status = resp.status();
    check_lan_auth_status(status)?;
    if status == StatusCode::NOT_FOUND
        || status == StatusCode::METHOD_NOT_ALLOWED
        || status == StatusCode::NOT_IMPLEMENTED
    {
        return Ok(LanFavoritesSyncResponse {
            ok: false,
            supported: false,
            ..Default::default()
        });
    }
    if !status.is_success() {
        return Err(AppError::Network(format!(
            "无线收藏同步接口返回异常 ({status})"
        )));
    }

    let raw_bytes =
        crate::artwork::read_bounded_bytes(resp, LAN_MAX_MEDIUM_JSON_BYTES, request_timeout)
            .await
            .map_err(|e| AppError::Network(format!("读取无线收藏同步响应失败: {e}")))?;
    let mut parsed: LanFavoritesSyncResponse = serde_json::from_slice(&raw_bytes)
        .map_err(|e| AppError::Parse(format!("解析无线收藏同步响应失败: {e}")))?;
    parsed.supported = true;
    Ok(parsed)
}

// ============================================================================
// `:28920` HTTP Protocol — Cross-Device Playback Handoff, HiRes Remote & Journal Sync
// (`GET /api/now-playing`, `POST /api/transport`, `POST /api/handoff`,
//  `POST /api/pause`, `POST /api/playback/pause`, `POST /api/journal/sync`)
// ============================================================================

fn url_has_query_param(url: &str, param_name: &str) -> bool {
    let without_frag = url.split('#').next().unwrap_or(url);
    let Some((_, query)) = without_frag.split_once('?') else {
        return false;
    };
    query.split('&').any(|pair| {
        let key = pair.split_once('=').map(|(k, _)| k).unwrap_or(pair);
        key.eq_ignore_ascii_case(param_name)
    })
}

fn append_pin_query_if_missing(url: &str, effective_pin: &str) -> String {
    if effective_pin.is_empty() || url_has_query_param(url, "pin") {
        return url.to_string();
    }
    let encoded_pin = urlencoding::encode(effective_pin);
    let (base_part, frag_part) = match url.split_once('#') {
        Some((before, frag)) => (before, Some(frag)),
        None => (url, None),
    };
    let sep = if base_part.contains('?') {
        if base_part.ends_with('?') || base_part.ends_with('&') {
            ""
        } else {
            "&"
        }
    } else {
        "?"
    };
    match frag_part {
        Some(frag) => format!("{base_part}{sep}pin={encoded_pin}#{frag}"),
        None => format!("{base_part}{sep}pin={encoded_pin}"),
    }
}

fn is_loopback_host(host: &str) -> bool {
    host.eq_ignore_ascii_case("localhost")
        || host == "::1"
        || host == "[::1]"
        || host.parse::<Ipv4Addr>().is_ok_and(|ip| ip.is_loopback())
}

/// Resolve a remote `cover_url` (relative `/api/cover?albumId=...` or absolute `http://...`)
/// into a direct WebView-loadable authenticated `http://<host>:<port>...&pin=<urlencoded>` URL.
/// External `https://` URLs are returned verbatim without leaking the LAN pairing PIN, and
/// loopback player URLs (`http://127.0.0.1` / `http://localhost` / `http://[::1]`) are rewritten
/// to `endpoint.last_ip` so remote LAN covers remain reachable from desktop WebView2.
pub(crate) fn normalize_lan_cover_url(
    raw_cover_url: Option<&str>,
    endpoint: &LanEndpoint,
    pin: &str,
) -> Option<String> {
    let trimmed = raw_cover_url.map(str::trim).filter(|s| !s.is_empty())?;
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("data:")
        || lower.starts_with("blob:")
        || lower.starts_with("asset:")
        || lower.starts_with("tauri:")
        || lower.starts_with("https://")
    {
        return Some(trimmed.to_string());
    }

    let effective_pin = if !pin.trim().is_empty() {
        pin.trim()
    } else {
        endpoint.pin.trim()
    };

    let resolved = if lower.starts_with("http://") {
        let mut rewritten = None;
        if let Ok(mut parsed) = url::Url::parse(trimmed) {
            if parsed.host_str().is_some_and(is_loopback_host) {
                let target_host = endpoint.last_ip.trim();
                if !target_host.is_empty() {
                    let host_for_url =
                        if target_host.contains(':') && !target_host.starts_with('[') {
                            format!("[{target_host}]")
                        } else {
                            target_host.to_string()
                        };
                    if parsed.set_host(Some(&host_for_url)).is_ok() {
                        if parsed.port().is_none() && endpoint.port > 0 {
                            let _ = parsed.set_port(Some(endpoint.port));
                        }
                        rewritten = Some(String::from(parsed));
                    }
                }
            }
        }
        rewritten.unwrap_or_else(|| trimmed.to_string())
    } else {
        let base = format_base_url(&endpoint.last_ip, endpoint.port);
        if trimmed.starts_with('/') {
            format!("{base}{trimmed}")
        } else {
            format!("{base}/{trimmed}")
        }
    };

    Some(append_pin_query_if_missing(&resolved, effective_pin))
}

fn default_handoff_wire_disc_one() -> u32 {
    1
}

fn default_handoff_wire_channels_two() -> u16 {
    2
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LanNowPlayingTrackWire {
    #[serde(default, alias = "trackId", alias = "track_id")]
    id: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    artist: String,
    #[serde(default)]
    album: String,
    #[serde(default, alias = "track_no")]
    track_no: u32,
    #[serde(default = "default_handoff_wire_disc_one", alias = "disc_no")]
    disc_no: u32,
    #[serde(default, alias = "relative_path", alias = "path")]
    relative_path: String,
    #[serde(default, alias = "file_name")]
    file_name: String,
    #[serde(default)]
    format: String,
    #[serde(default, alias = "sample_rate")]
    sample_rate: u32,
    #[serde(default, alias = "bit_depth")]
    bit_depth: u16,
    #[serde(default = "default_handoff_wire_channels_two")]
    channels: u16,
    #[serde(default, alias = "bitrate_kbps")]
    bitrate_kbps: u32,
    #[serde(default, alias = "duration_secs")]
    duration_secs: f64,
    #[serde(default, alias = "stream_url")]
    stream_url: String,
}

impl From<LanNowPlayingTrackWire> for HandoffTrackDescriptor {
    fn from(wire: LanNowPlayingTrackWire) -> Self {
        let relative_path = if !wire.relative_path.trim().is_empty() {
            wire.relative_path
        } else {
            wire.file_name
        };
        Self {
            id: wire.id,
            title: wire.title,
            artist: wire.artist,
            album: wire.album,
            track_no: wire.track_no,
            disc_no: wire.disc_no.max(1),
            relative_path,
            format: wire.format,
            sample_rate: wire.sample_rate,
            bit_depth: wire.bit_depth,
            channels: if wire.channels > 0 { wire.channels } else { 2 },
            bitrate_kbps: wire.bitrate_kbps,
            duration_secs: sanitize_finite_nonneg_secs(wire.duration_secs),
            stream_url: wire.stream_url,
        }
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LanNowPlayingSnapshotWire {
    #[serde(default)]
    ok: bool,
    #[serde(default, alias = "is_playing")]
    is_playing: bool,
    #[serde(default, alias = "position_secs")]
    position_secs: f64,
    #[serde(default, alias = "loop_mode")]
    loop_mode: String,
    #[serde(default, alias = "device_name")]
    device_name: String,
    #[serde(default, alias = "current_track")]
    current_track: Option<LanNowPlayingTrackWire>,
    #[serde(default)]
    queue: Vec<LanNowPlayingTrackWire>,
    #[serde(default, alias = "queue_index")]
    queue_index: i64,
    #[serde(default, alias = "duration_secs")]
    duration_secs: f64,
    #[serde(default, alias = "output_device")]
    output_device: String,
    #[serde(default, alias = "bit_perfect")]
    bit_perfect: bool,
    #[serde(default, alias = "signal_summary")]
    signal_summary: String,
    #[serde(default, alias = "cover_url")]
    cover_url: Option<String>,
    #[serde(default, alias = "volume_scalar")]
    volume_scalar: Option<f64>,
    #[serde(default, alias = "volume_locked_bit_perfect")]
    volume_locked_bit_perfect: bool,
    #[serde(default, alias = "nowPlaying", alias = "now_playing")]
    snapshot: Option<Box<LanNowPlayingSnapshotWire>>,
}

impl From<LanNowPlayingSnapshotWire> for LanNowPlayingSnapshot {
    fn from(mut wire: LanNowPlayingSnapshotWire) -> Self {
        let outer_ok = wire.ok;
        let effective = match wire.snapshot.take() {
            Some(inner) => *inner,
            None => wire,
        };
        let current_track = effective.current_track.map(HandoffTrackDescriptor::from);
        let direct_dur = sanitize_finite_nonneg_secs(effective.duration_secs);
        let duration_secs = if direct_dur > 0.0 {
            direct_dur
        } else {
            current_track
                .as_ref()
                .map(|t| sanitize_finite_nonneg_secs(t.duration_secs))
                .unwrap_or(0.0)
        };
        let volume_scalar = effective
            .volume_scalar
            .filter(|v| v.is_finite())
            .map(|v| v.clamp(0.0, 1.0));
        let cover_url = effective
            .cover_url
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());

        Self {
            ok: effective.ok || outer_ok,
            is_playing: effective.is_playing,
            position_secs: if effective.position_secs.is_finite() {
                effective.position_secs.max(0.0)
            } else {
                0.0
            },
            loop_mode: effective.loop_mode,
            device_name: effective.device_name,
            current_track,
            queue: effective
                .queue
                .into_iter()
                .map(HandoffTrackDescriptor::from)
                .collect(),
            queue_index: effective.queue_index.max(0) as usize,
            duration_secs,
            output_device: effective.output_device,
            bit_perfect: effective.bit_perfect,
            signal_summary: effective.signal_summary,
            cover_url,
            volume_scalar,
            volume_locked_bit_perfect: effective.volume_locked_bit_perfect,
        }
    }
}

fn parse_lan_now_playing_snapshot(
    raw_bytes: &[u8],
    endpoint: &LanEndpoint,
    effective_pin: &str,
) -> AppResult<LanNowPlayingSnapshot> {
    let wire: LanNowPlayingSnapshotWire = serde_json::from_slice(raw_bytes)
        .map_err(|e| AppError::Parse(format!("解析无线播放器当前播放状态失败: {e}")))?;
    let mut snap = LanNowPlayingSnapshot::from(wire);
    snap.cover_url = normalize_lan_cover_url(snap.cover_url.as_deref(), endpoint, effective_pin);
    Ok(snap)
}

/// Fetch live playback state snapshot from a paired LAN player
/// (`GET http://<host>:<port>/api/now-playing?pin=<urlencoded>` with `X-HiRes-Pin`).
pub fn fetch_lan_now_playing(
    endpoint: &LanEndpoint,
    pin: &str,
) -> AppResult<LanNowPlayingSnapshot> {
    let ep = endpoint.clone();
    let pin_owned = pin.to_string();
    block_on_lan(async move { fetch_lan_now_playing_async(&ep, &pin_owned).await })
}

pub async fn fetch_lan_now_playing_async(
    endpoint: &LanEndpoint,
    pin: &str,
) -> AppResult<LanNowPlayingSnapshot> {
    let effective_pin = if !pin.trim().is_empty() {
        pin.trim()
    } else {
        endpoint.pin.trim()
    };

    let client = lan_client()?;
    let request_timeout = Duration::from_secs(LAN_HANDOFF_TIMEOUT_SECS);
    let url = format!(
        "{}/api/now-playing?pin={}",
        format_base_url(&endpoint.last_ip, endpoint.port),
        urlencoding::encode(effective_pin),
    );
    let headers = build_pin_headers(effective_pin)?;

    let resp = client
        .get(&url)
        .headers(headers)
        .timeout(request_timeout)
        .send()
        .await
        .map_err(|e| AppError::Network(format!("读取无线播放器当前播放状态失败: {e}")))?;

    let status = resp.status();
    check_lan_auth_status(status)?;
    if status == StatusCode::NOT_FOUND || status == StatusCode::NOT_IMPLEMENTED {
        return Err(AppError::Network(
            "当前播放器版本暂不支持播放接力".to_string(),
        ));
    }
    if !status.is_success() {
        return Err(AppError::Network(format!(
            "读取无线播放器当前播放状态返回异常 ({status})"
        )));
    }

    let raw_bytes =
        crate::artwork::read_bounded_bytes(resp, LAN_MAX_MEDIUM_JSON_BYTES, request_timeout)
            .await
            .map_err(|e| AppError::Network(format!("读取无线播放器当前播放响应失败: {e}")))?;
    parse_lan_now_playing_snapshot(&raw_bytes, endpoint, effective_pin)
}

/// Send a HiRes Remote transport command to a paired LAN player
/// (`POST http://<host>:<port>/api/transport?pin=<urlencoded>` with `X-HiRes-Pin`).
/// On older builds returning `404`/`405`/`501`, `action == "pause"` falls back gracefully to
/// `POST /api/pause` (then `/api/playback/pause`) + `fetch_lan_now_playing`.
pub fn send_lan_transport_command(
    endpoint: &LanEndpoint,
    pin: &str,
    cmd: &LanTransportCommand,
) -> AppResult<LanNowPlayingSnapshot> {
    let ep = endpoint.clone();
    let pin_owned = pin.to_string();
    let cmd_owned = cmd.clone();
    block_on_lan(async move {
        send_lan_transport_command_async(&ep, &pin_owned, &cmd_owned).await
    })
}

pub async fn send_lan_transport_command_async(
    endpoint: &LanEndpoint,
    pin: &str,
    cmd: &LanTransportCommand,
) -> AppResult<LanNowPlayingSnapshot> {
    let effective_pin = if !pin.trim().is_empty() {
        pin.trim()
    } else {
        endpoint.pin.trim()
    };

    let client = lan_client()?;
    let request_timeout = Duration::from_secs(LAN_HANDOFF_TIMEOUT_SECS);
    let base = format_base_url(&endpoint.last_ip, endpoint.port);
    let encoded_pin = urlencoding::encode(effective_pin);
    let url = format!("{base}/api/transport?pin={encoded_pin}");
    let headers = build_pin_headers(effective_pin)?;

    let resp = client
        .post(&url)
        .headers(headers.clone())
        .timeout(request_timeout)
        .json(cmd)
        .send()
        .await
        .map_err(|e| AppError::Network(format!("发送无线遥控指令失败: {e}")))?;

    let status = resp.status();
    check_lan_auth_status(status)?;
    if status == StatusCode::NOT_FOUND
        || status == StatusCode::METHOD_NOT_ALLOWED
        || status == StatusCode::NOT_IMPLEMENTED
    {
        if cmd.action.trim().eq_ignore_ascii_case("pause") {
            let pause_url = format!("{base}/api/pause?pin={encoded_pin}");
            let pause_resp = client
                .post(&pause_url)
                .headers(headers.clone())
                .timeout(request_timeout)
                .send()
                .await
                .map_err(|e| AppError::Network(format!("发送无线暂停指令失败: {e}")))?;
            let pause_status = pause_resp.status();
            check_lan_auth_status(pause_status)?;
            if pause_status == StatusCode::NOT_FOUND
                || pause_status == StatusCode::METHOD_NOT_ALLOWED
                || pause_status == StatusCode::NOT_IMPLEMENTED
            {
                let legacy_pause_url = format!("{base}/api/playback/pause?pin={encoded_pin}");
                let legacy_resp = client
                    .post(&legacy_pause_url)
                    .headers(headers)
                    .timeout(request_timeout)
                    .send()
                    .await
                    .map_err(|e| AppError::Network(format!("发送无线暂停指令失败: {e}")))?;
                let legacy_status = legacy_resp.status();
                check_lan_auth_status(legacy_status)?;
                if !legacy_status.is_success() {
                    return Err(AppError::Network(
                        "当前播放器版本暂不支持无线遥控指令".to_string(),
                    ));
                }
            } else if !pause_status.is_success() {
                return Err(AppError::Network(format!(
                    "发送无线暂停指令返回异常 ({pause_status})"
                )));
            }
            return fetch_lan_now_playing_async(endpoint, effective_pin).await;
        }
        return Err(AppError::Network(
            "当前播放器版本暂不支持无线遥控指令".to_string(),
        ));
    }
    if !status.is_success() {
        let err_detail =
            crate::artwork::read_bounded_bytes(resp, LAN_MAX_SMALL_JSON_BYTES, request_timeout)
                .await
                .ok()
                .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
                .and_then(|v| {
                    v.get("message")
                        .or_else(|| v.get("error"))
                        .and_then(serde_json::Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                });
        return match err_detail {
            Some(detail) => Err(AppError::Network(format!(
                "无线遥控指令执行失败 ({status}): {detail}"
            ))),
            None => Err(AppError::Network(format!(
                "无线遥控接口返回异常 ({status})"
            ))),
        };
    }

    let raw_bytes =
        crate::artwork::read_bounded_bytes(resp, LAN_MAX_MEDIUM_JSON_BYTES, request_timeout)
            .await
            .map_err(|e| AppError::Network(format!("读取无线遥控响应失败: {e}")))?;
    if raw_bytes.is_empty() {
        return fetch_lan_now_playing_async(endpoint, effective_pin).await;
    }
    parse_lan_now_playing_snapshot(&raw_bytes, endpoint, effective_pin)
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct JournalMergeSummaryWire {
    #[serde(default, alias = "added_favorite_albums")]
    added_favorite_albums: u32,
    #[serde(default, alias = "added_favorite_tracks")]
    added_favorite_tracks: u32,
    #[serde(default, alias = "merged_playlists")]
    merged_playlists: u32,
    #[serde(default, alias = "merged_playlist_tracks")]
    merged_playlist_tracks: u32,
    #[serde(default, alias = "updated_album_play_stats")]
    updated_album_play_stats: u32,
    #[serde(default, alias = "updated_track_play_stats")]
    updated_track_play_stats: u32,
    #[serde(default, alias = "updated_lyric_offsets")]
    updated_lyric_offsets: u32,
    #[serde(default, alias = "updated_album_dr_scores")]
    updated_album_dr_scores: u32,
    #[serde(default, alias = "merged_track_bookmarks")]
    merged_track_bookmarks: u32,
}

impl From<JournalMergeSummaryWire> for JournalMergeSummary {
    fn from(w: JournalMergeSummaryWire) -> Self {
        Self {
            added_favorite_albums: w.added_favorite_albums,
            added_favorite_tracks: w.added_favorite_tracks,
            merged_playlists: w.merged_playlists,
            merged_playlist_tracks: w.merged_playlist_tracks,
            updated_album_play_stats: w.updated_album_play_stats,
            updated_track_play_stats: w.updated_track_play_stats,
            updated_lyric_offsets: w.updated_lyric_offsets,
            updated_album_dr_scores: w.updated_album_dr_scores,
            merged_track_bookmarks: w.merged_track_bookmarks,
        }
    }
}

/// Bidirectional Collection Journal sync via
/// `POST http://<host>:<port>/api/journal/sync?pin=<urlencoded>` with `X-HiRes-Pin`.
/// Returns `(remote_journal, remote_summary, supported)` where `supported == false` indicates
/// HTTP `404`/`405`/`501` on older players so callers can gracefully fall back to favorites sync.
pub fn sync_lan_journal(
    endpoint: &LanEndpoint,
    pin: &str,
    local_bundle: &CollectionJournalBundle,
) -> AppResult<(Option<CollectionJournalBundle>, Option<JournalMergeSummary>, bool)> {
    let ep = endpoint.clone();
    let pin_owned = pin.to_string();
    let bundle_owned = local_bundle.clone();
    block_on_lan(async move { sync_lan_journal_async(&ep, &pin_owned, &bundle_owned).await })
}

pub async fn sync_lan_journal_async(
    endpoint: &LanEndpoint,
    pin: &str,
    local_bundle: &CollectionJournalBundle,
) -> AppResult<(Option<CollectionJournalBundle>, Option<JournalMergeSummary>, bool)> {
    let effective_pin = if !pin.trim().is_empty() {
        pin.trim()
    } else {
        endpoint.pin.trim()
    };

    let client = lan_client()?;
    let request_timeout = Duration::from_secs(LAN_JOURNAL_SYNC_TIMEOUT_SECS);
    let url = format!(
        "{}/api/journal/sync?pin={}",
        format_base_url(&endpoint.last_ip, endpoint.port),
        urlencoding::encode(effective_pin),
    );
    let headers = build_pin_headers(effective_pin)?;

    let resp = client
        .post(&url)
        .headers(headers)
        .timeout(request_timeout)
        .json(local_bundle)
        .send()
        .await
        .map_err(|e| AppError::Network(format!("同步无线典藏日志失败: {e}")))?;

    let status = resp.status();
    check_lan_auth_status(status)?;
    if status == StatusCode::NOT_FOUND
        || status == StatusCode::METHOD_NOT_ALLOWED
        || status == StatusCode::NOT_IMPLEMENTED
    {
        return Ok((None, None, false));
    }
    if !status.is_success() {
        let err_detail =
            crate::artwork::read_bounded_bytes(resp, LAN_MAX_SMALL_JSON_BYTES, request_timeout)
                .await
                .ok()
                .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
                .and_then(|v| {
                    v.get("message")
                        .or_else(|| v.get("error"))
                        .and_then(serde_json::Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                });
        return match err_detail {
            Some(detail) => Err(AppError::Network(format!(
                "无线典藏日志同步失败 ({status}): {detail}"
            ))),
            None => Err(AppError::Network(format!(
                "无线典藏日志同步接口返回异常 ({status})"
            ))),
        };
    }

    let raw_bytes =
        crate::artwork::read_bounded_bytes(resp, LAN_MAX_JOURNAL_JSON_BYTES, request_timeout)
            .await
            .map_err(|e| AppError::Network(format!("读取无线典藏日志同步响应失败: {e}")))?;
    if raw_bytes.is_empty() {
        return Ok((None, None, true));
    }
    let parsed_val: serde_json::Value = serde_json::from_slice(&raw_bytes)
        .map_err(|e| AppError::Parse(format!("解析无线典藏日志同步响应失败: {e}")))?;
    if !parsed_val.is_object() {
        return Err(AppError::Parse(
            "无线典藏日志同步响应不是有效的 JSON 对象".to_string(),
        ));
    }

    let raw_bundle_val = parsed_val
        .get("journal")
        .filter(|v| !v.is_null())
        .or_else(|| parsed_val.get("bundle").filter(|v| !v.is_null()));

    let is_bare_bundle = raw_bundle_val.is_none()
        && parsed_val.get("journal").is_none()
        && parsed_val.get("bundle").is_none()
        && (parsed_val.get("formatVersion").is_some()
            || parsed_val.get("format_version").is_some()
            || parsed_val.get("favoriteAlbums").is_some()
            || parsed_val.get("favoriteTracks").is_some()
            || parsed_val.get("playlists").is_some()
            || parsed_val.get("albumPlayStats").is_some()
            || parsed_val.get("trackPlayStats").is_some()
            || parsed_val.get("lyricOffsets").is_some()
            || parsed_val.get("albumDrScores").is_some()
            || parsed_val.get("albumDrs").is_some()
            || parsed_val.get("trackBookmarks").is_some());

    if is_bare_bundle {
        let bundle: CollectionJournalBundle = serde_json::from_value(parsed_val)
            .map_err(|e| AppError::Parse(format!("解析远端典藏日志数据包失败: {e}")))?;
        return Ok((Some(bundle), None, true));
    }

    let remote_journal = match raw_bundle_val {
        Some(val) => Some(
            serde_json::from_value::<CollectionJournalBundle>(val.clone())
                .map_err(|e| AppError::Parse(format!("解析远端典藏日志数据包失败: {e}")))?,
        ),
        None => None,
    };

    let raw_summary_val = parsed_val
        .get("summary")
        .filter(|v| !v.is_null())
        .or_else(|| parsed_val.get("remoteSummary").filter(|v| !v.is_null()))
        .or_else(|| parsed_val.get("remote_summary").filter(|v| !v.is_null()));

    let remote_summary = match raw_summary_val {
        Some(val) => Some(
            serde_json::from_value::<JournalMergeSummaryWire>(val.clone())
                .map(JournalMergeSummary::from)
                .map_err(|e| AppError::Parse(format!("解析无线典藏日志同步摘要失败: {e}")))?,
        ),
        None => None,
    };

    let ok_flag = parsed_val.get("ok").and_then(serde_json::Value::as_bool);
    if ok_flag == Some(false) && remote_journal.is_none() && remote_summary.is_none() {
        if let Some(err_msg) = parsed_val
            .get("error")
            .or_else(|| parsed_val.get("message"))
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return Err(AppError::Network(format!(
                "无线典藏日志同步失败: {err_msg}"
            )));
        }
    }

    Ok((remote_journal, remote_summary, true))
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RemoteLyricLineWire {
    #[serde(default, alias = "time_secs", alias = "time")]
    time_secs: Option<f64>,
    #[serde(default, alias = "time_ms")]
    time_ms: Option<f64>,
    #[serde(default)]
    text: String,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum RemoteSyncedLyricsWire {
    Lines(Vec<RemoteLyricLineWire>),
    RawLrc(String),
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RemoteLyricsResponseWire {
    #[serde(default)]
    ok: Option<bool>,
    #[serde(default, alias = "track_id")]
    track_id: String,
    #[serde(default, alias = "has_lyrics")]
    has_lyrics: Option<bool>,
    #[serde(default, alias = "lyric_source", alias = "source")]
    lyric_source: Option<String>,
    #[serde(
        default,
        alias = "lyric_offset_ms",
        alias = "offsetMs",
        alias = "offset_ms"
    )]
    lyric_offset_ms: i64,
    #[serde(default, alias = "synced_lyrics")]
    synced_lyrics: Option<RemoteSyncedLyricsWire>,
    #[serde(default, alias = "plain_lyrics")]
    plain_lyrics: Option<String>,
}

fn parse_remote_lyrics_response(
    raw_bytes: &[u8],
    raw_track_id: &str,
) -> AppResult<RemoteLyricsResponse> {
    if raw_bytes.is_empty() {
        return Ok(RemoteLyricsResponse {
            ok: true,
            track_id: raw_track_id.to_string(),
            has_lyrics: false,
            ..Default::default()
        });
    }
    let wire: RemoteLyricsResponseWire = serde_json::from_slice(raw_bytes)
        .map_err(|e| AppError::Parse(format!("解析远端歌词响应失败: {e}")))?;

    let mut plain_lyrics = wire
        .plain_lyrics
        .map(|s| s.trim_end().to_string())
        .filter(|s| !s.trim().is_empty());

    let synced_lyrics: Vec<LyricLine> = match wire.synced_lyrics {
        Some(RemoteSyncedLyricsWire::Lines(lines)) => lines
            .into_iter()
            .filter_map(|line| {
                let text = line.text.trim().to_string();
                if text.is_empty() {
                    return None;
                }
                let time_secs = line
                    .time_secs
                    .filter(|t| t.is_finite())
                    .or_else(|| line.time_ms.filter(|ms| ms.is_finite()).map(|ms| ms / 1000.0))
                    .map(|t| t.max(0.0))
                    .unwrap_or(0.0);
                Some(LyricLine { time_secs, text })
            })
            .collect(),
        Some(RemoteSyncedLyricsWire::RawLrc(raw_lrc)) => {
            let (parsed_synced, parsed_plain) = parse_lrc_text(&raw_lrc);
            if plain_lyrics.is_none() {
                plain_lyrics = parsed_plain;
            }
            parsed_synced
        }
        None => Vec::new(),
    };

    let lyric_source = wire
        .lyric_source
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let computed_has = !synced_lyrics.is_empty() || plain_lyrics.is_some();
    let has_lyrics = wire.has_lyrics.unwrap_or(computed_has) || computed_has;
    let track_id = if !wire.track_id.trim().is_empty() {
        wire.track_id.trim().to_string()
    } else {
        raw_track_id.to_string()
    };

    Ok(RemoteLyricsResponse {
        ok: wire.ok.unwrap_or(true),
        track_id,
        has_lyrics,
        lyric_source,
        lyric_offset_ms: wire.lyric_offset_ms,
        synced_lyrics,
        plain_lyrics,
    })
}

/// Fetch synced or plain lyrics for a track from a paired LAN player
/// (`GET http://<host>:<port>/api/lyrics?trackId=<urlencoded>&pin=<urlencoded>` with `X-HiRes-Pin`).
/// Gracefully returns an empty `RemoteLyricsResponse` on HTTP `404`/`405`/`501`.
pub fn fetch_lan_track_lyrics(
    endpoint: &LanEndpoint,
    pin: &str,
    raw_track_id: &str,
) -> AppResult<RemoteLyricsResponse> {
    let ep = endpoint.clone();
    let pin_owned = pin.to_string();
    let track_id_owned = raw_track_id.to_string();
    block_on_lan(async move {
        fetch_lan_track_lyrics_async(&ep, &pin_owned, &track_id_owned).await
    })
}

pub async fn fetch_lan_track_lyrics_async(
    endpoint: &LanEndpoint,
    pin: &str,
    raw_track_id: &str,
) -> AppResult<RemoteLyricsResponse> {
    let clean_track_id = raw_track_id.trim();
    if clean_track_id.is_empty() {
        return Err(AppError::InvalidInput("曲目 ID 不能为空".to_string()));
    }

    let effective_pin = if !pin.trim().is_empty() {
        pin.trim()
    } else {
        endpoint.pin.trim()
    };

    let client = lan_client()?;
    let request_timeout = Duration::from_secs(LAN_LYRICS_TIMEOUT_SECS);
    let url = format!(
        "{}/api/lyrics?trackId={}&pin={}",
        format_base_url(&endpoint.last_ip, endpoint.port),
        urlencoding::encode(clean_track_id),
        urlencoding::encode(effective_pin),
    );
    let headers = build_pin_headers(effective_pin)?;

    let resp = client
        .get(&url)
        .headers(headers)
        .timeout(request_timeout)
        .send()
        .await
        .map_err(|e| AppError::Network(format!("读取无线播放器歌词失败: {e}")))?;

    let status = resp.status();
    check_lan_auth_status(status)?;
    if status == StatusCode::NOT_FOUND
        || status == StatusCode::METHOD_NOT_ALLOWED
        || status == StatusCode::NOT_IMPLEMENTED
    {
        return Ok(RemoteLyricsResponse {
            ok: true,
            track_id: clean_track_id.to_string(),
            has_lyrics: false,
            ..Default::default()
        });
    }
    if !status.is_success() {
        return Err(AppError::Network(format!(
            "读取无线播放器歌词返回异常 ({status})"
        )));
    }

    let raw_bytes =
        crate::artwork::read_bounded_bytes(resp, LAN_MAX_LYRICS_JSON_BYTES, request_timeout)
            .await
            .map_err(|e| AppError::Network(format!("读取无线播放器歌词响应失败: {e}")))?;
    parse_remote_lyrics_response(&raw_bytes, clean_track_id)
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RemoteBookletFileItemWire {
    #[serde(default)]
    index: Option<usize>,
    #[serde(default)]
    kind: String,
    #[serde(default, alias = "file_name", alias = "name")]
    file_name: String,
    #[serde(default, alias = "size_bytes", alias = "size")]
    size_bytes: u64,
    #[serde(default, alias = "mime_type", alias = "mime")]
    mime_type: String,
    #[serde(default)]
    url: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RemoteRipLogItemWire {
    #[serde(default)]
    path: String,
    #[serde(default, alias = "file_name", alias = "name")]
    file_name: String,
    #[serde(default, alias = "size_bytes", alias = "size")]
    size_bytes: u64,
    #[serde(default)]
    encoding: String,
    #[serde(default, alias = "tool_hint")]
    tool_hint: String,
    #[serde(default)]
    ripper: String,
    #[serde(default, alias = "summary_badge")]
    summary_badge: String,
    #[serde(default)]
    content: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RemoteBookletCatalogWire {
    #[serde(default)]
    ok: Option<bool>,
    #[serde(default, alias = "album_id")]
    album_id: String,
    #[serde(default, alias = "album_title", alias = "title")]
    album_title: String,
    #[serde(
        default,
        alias = "items",
        alias = "bookletFiles",
        alias = "booklet_files"
    )]
    files: Vec<RemoteBookletFileItemWire>,
    #[serde(default)]
    booklets: Vec<RemoteBookletFileItemWire>,
    #[serde(default, alias = "rip_logs", alias = "logs")]
    rip_logs: Vec<RemoteRipLogItemWire>,
}

fn normalize_lan_booklet_file_url(
    raw_url: &str,
    endpoint: &LanEndpoint,
    effective_pin: &str,
    album_id: &str,
    index: usize,
) -> String {
    if let Some(normalized) = normalize_lan_cover_url(Some(raw_url), endpoint, effective_pin) {
        return normalized;
    }
    let fallback = format!(
        "{}/api/booklet/file?albumId={}&index={index}",
        format_base_url(&endpoint.last_ip, endpoint.port),
        urlencoding::encode(album_id),
    );
    append_pin_query_if_missing(&fallback, effective_pin)
}

fn parse_remote_booklet_catalog(
    raw_bytes: &[u8],
    endpoint: &LanEndpoint,
    effective_pin: &str,
    raw_album_id: &str,
) -> AppResult<RemoteBookletCatalog> {
    if raw_bytes.is_empty() {
        return Ok(RemoteBookletCatalog {
            ok: true,
            album_id: raw_album_id.to_string(),
            ..Default::default()
        });
    }
    let wire: RemoteBookletCatalogWire = serde_json::from_slice(raw_bytes)
        .map_err(|e| AppError::Parse(format!("解析远端数字画册目录失败: {e}")))?;

    let album_id = if !wire.album_id.trim().is_empty() {
        wire.album_id.trim().to_string()
    } else {
        raw_album_id.to_string()
    };

    let raw_files = if !wire.files.is_empty() {
        wire.files
    } else {
        wire.booklets
    };
    let files: Vec<RemoteBookletFileItem> = raw_files
        .into_iter()
        .enumerate()
        .map(|(pos, item)| {
            let index = item.index.unwrap_or(pos);
            let file_name = item.file_name.trim().to_string();
            let mime_type = item.mime_type.trim().to_string();
            let kind = {
                let raw_kind = item.kind.trim().to_ascii_lowercase();
                if !raw_kind.is_empty() {
                    raw_kind
                } else if mime_type.to_ascii_lowercase().contains("pdf")
                    || file_name.to_ascii_lowercase().ends_with(".pdf")
                {
                    "pdf".to_string()
                } else {
                    "image".to_string()
                }
            };
            let url = normalize_lan_booklet_file_url(
                &item.url,
                endpoint,
                effective_pin,
                &album_id,
                index,
            );
            RemoteBookletFileItem {
                index,
                kind,
                file_name,
                size_bytes: item.size_bytes,
                mime_type,
                url,
            }
        })
        .collect();

    let rip_logs: Vec<RipLogItem> = wire
        .rip_logs
        .into_iter()
        .map(|log| {
            let file_name = log.file_name.trim().to_string();
            let path = if !log.path.trim().is_empty() {
                log.path.trim().to_string()
            } else {
                file_name.clone()
            };
            let resolved_tool = if !log.tool_hint.trim().is_empty() {
                log.tool_hint.trim().to_string()
            } else {
                log.ripper.trim().to_string()
            };
            let summary_badge = if !log.summary_badge.trim().is_empty() {
                log.summary_badge.trim().to_string()
            } else {
                resolved_tool.clone()
            };
            RipLogItem {
                path,
                file_name,
                size_bytes: log.size_bytes,
                encoding: log.encoding,
                tool_hint: resolved_tool.clone(),
                ripper: resolved_tool,
                summary_badge,
                content: log.content,
            }
        })
        .collect();

    Ok(RemoteBookletCatalog {
        ok: wire.ok.unwrap_or(true),
        album_id,
        album_title: wire.album_title.trim().to_string(),
        files: files.clone(),
        booklets: files,
        rip_logs,
    })
}

/// Fetch digital booklet PDF/image catalog and rip logs for an album from a paired LAN player
/// (`GET http://<host>:<port>/api/booklet?albumId=<urlencoded>&pin=<urlencoded>` with `X-HiRes-Pin`).
/// Normalizes every `RemoteBookletFileItem.url` into an authenticated absolute HTTP URL and
/// gracefully returns an empty `RemoteBookletCatalog` on HTTP `404`/`405`/`501`.
pub fn fetch_lan_album_booklet(
    endpoint: &LanEndpoint,
    pin: &str,
    raw_album_id: &str,
) -> AppResult<RemoteBookletCatalog> {
    let ep = endpoint.clone();
    let pin_owned = pin.to_string();
    let album_id_owned = raw_album_id.to_string();
    block_on_lan(async move {
        fetch_lan_album_booklet_async(&ep, &pin_owned, &album_id_owned).await
    })
}

pub async fn fetch_lan_album_booklet_async(
    endpoint: &LanEndpoint,
    pin: &str,
    raw_album_id: &str,
) -> AppResult<RemoteBookletCatalog> {
    let clean_album_id = raw_album_id.trim();
    if clean_album_id.is_empty() {
        return Err(AppError::InvalidInput("专辑 ID 不能为空".to_string()));
    }

    let effective_pin = if !pin.trim().is_empty() {
        pin.trim()
    } else {
        endpoint.pin.trim()
    };

    let client = lan_client()?;
    let request_timeout = Duration::from_secs(LAN_BOOKLET_TIMEOUT_SECS);
    let url = format!(
        "{}/api/booklet?albumId={}&pin={}",
        format_base_url(&endpoint.last_ip, endpoint.port),
        urlencoding::encode(clean_album_id),
        urlencoding::encode(effective_pin),
    );
    let headers = build_pin_headers(effective_pin)?;

    let resp = client
        .get(&url)
        .headers(headers)
        .timeout(request_timeout)
        .send()
        .await
        .map_err(|e| AppError::Network(format!("读取无线播放器数字画册失败: {e}")))?;

    let status = resp.status();
    check_lan_auth_status(status)?;
    if status == StatusCode::NOT_FOUND
        || status == StatusCode::METHOD_NOT_ALLOWED
        || status == StatusCode::NOT_IMPLEMENTED
    {
        return Ok(RemoteBookletCatalog {
            ok: true,
            album_id: clean_album_id.to_string(),
            ..Default::default()
        });
    }
    if !status.is_success() {
        return Err(AppError::Network(format!(
            "读取无线播放器数字画册返回异常 ({status})"
        )));
    }

    let raw_bytes =
        crate::artwork::read_bounded_bytes(resp, LAN_MAX_MEDIUM_JSON_BYTES, request_timeout)
            .await
            .map_err(|e| AppError::Network(format!("读取无线播放器数字画册响应失败: {e}")))?;
    parse_remote_booklet_catalog(&raw_bytes, endpoint, effective_pin, clean_album_id)
}

/// Push current desktop playback state and queue to a paired LAN player
/// (`POST http://<host>:<port>/api/handoff?pin=<urlencoded>` with `X-HiRes-Pin`).
pub fn push_lan_handoff(
    endpoint: &LanEndpoint,
    pin: &str,
    payload: &LanHandoffRequest,
) -> AppResult<serde_json::Value> {
    let ep = endpoint.clone();
    let pin_owned = pin.to_string();
    let payload_owned = payload.clone();
    block_on_lan(async move { push_lan_handoff_async(&ep, &pin_owned, &payload_owned).await })
}

pub async fn push_lan_handoff_async(
    endpoint: &LanEndpoint,
    pin: &str,
    payload: &LanHandoffRequest,
) -> AppResult<serde_json::Value> {
    let effective_pin = if !pin.trim().is_empty() {
        pin.trim()
    } else {
        endpoint.pin.trim()
    };

    let client = lan_client()?;
    let request_timeout = Duration::from_secs(LAN_HANDOFF_TIMEOUT_SECS);
    let url = format!(
        "{}/api/handoff?pin={}",
        format_base_url(&endpoint.last_ip, endpoint.port),
        urlencoding::encode(effective_pin),
    );
    let headers = build_pin_headers(effective_pin)?;

    let resp = client
        .post(&url)
        .headers(headers)
        .timeout(request_timeout)
        .json(payload)
        .send()
        .await
        .map_err(|e| AppError::Network(format!("推送播放接力至无线播放器失败: {e}")))?;

    let status = resp.status();
    check_lan_auth_status(status)?;
    if status == StatusCode::NOT_FOUND || status == StatusCode::NOT_IMPLEMENTED {
        return Err(AppError::Network(
            "当前播放器版本暂不支持播放接力".to_string(),
        ));
    }
    if !status.is_success() {
        let err_detail =
            crate::artwork::read_bounded_bytes(resp, LAN_MAX_SMALL_JSON_BYTES, request_timeout)
                .await
                .ok()
                .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
                .and_then(|v| {
                    v.get("message")
                        .or_else(|| v.get("error"))
                        .and_then(serde_json::Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                });
        return match err_detail {
            Some(detail) => Err(AppError::Network(format!(
                "无线播放器接力失败 ({status}): {detail}"
            ))),
            None => Err(AppError::Network(format!(
                "无线播放器接力接口返回异常 ({status})"
            ))),
        };
    }

    let raw_bytes =
        crate::artwork::read_bounded_bytes(resp, LAN_MAX_MEDIUM_JSON_BYTES, request_timeout)
            .await
            .map_err(|e| AppError::Network(format!("读取无线播放器接力响应失败: {e}")))?;
    if raw_bytes.is_empty() {
        return Ok(serde_json::json!({ "ok": true }));
    }
    let parsed: serde_json::Value = serde_json::from_slice(&raw_bytes)
        .map_err(|e| AppError::Parse(format!("解析无线播放器接力响应失败: {e}")))?;
    Ok(parsed)
}

/// Best-effort non-fatal pause notification to a paired LAN player
/// (`POST http://<host>:<port>/api/pause`, falling back to `/api/playback/pause` on 404/405/501).
/// Uses a strict 1.5s timeout and silently ignores 404/405/network errors.
pub fn pause_lan_player_best_effort(endpoint: &LanEndpoint, pin: &str) {
    let ep = endpoint.clone();
    let pin_owned = pin.to_string();
    block_on_lan(async move {
        pause_lan_player_best_effort_async(&ep, &pin_owned).await;
    });
}

async fn pause_lan_player_best_effort_async(endpoint: &LanEndpoint, pin: &str) {
    let effective_pin = if !pin.trim().is_empty() {
        pin.trim()
    } else {
        endpoint.pin.trim()
    };

    let Ok(client) = lan_client() else {
        return;
    };
    let request_timeout = Duration::from_millis(LAN_PAUSE_TIMEOUT_MS);
    let Ok(headers) = build_pin_headers(effective_pin) else {
        return;
    };

    let base = format_base_url(&endpoint.last_ip, endpoint.port);
    let encoded_pin = urlencoding::encode(effective_pin);
    let primary_url = format!("{base}/api/pause?pin={encoded_pin}");

    match client
        .post(&primary_url)
        .headers(headers.clone())
        .timeout(request_timeout)
        .send()
        .await
    {
        Ok(resp)
            if resp.status() == StatusCode::NOT_FOUND
                || resp.status() == StatusCode::METHOD_NOT_ALLOWED
                || resp.status() == StatusCode::NOT_IMPLEMENTED =>
        {
            let fallback_url = format!("{base}/api/playback/pause?pin={encoded_pin}");
            let _ = client
                .post(&fallback_url)
                .headers(headers)
                .timeout(request_timeout)
                .send()
                .await;
        }
        Ok(_) => {}
        Err(err) => {
            debug!("无线播放器暂停通知已忽略: {err}");
        }
    }
}

// ============================================================================
// `:28920` HTTP Protocol — `POST /api/diff` & `PUT /api/upload` (64 KiB stream)
// ============================================================================

#[derive(Debug, Serialize)]
struct LanDiffFileWireItem {
    rel: String,
    size: u64,
}

#[derive(Debug, Serialize)]
struct LanDiffRequestWire {
    albums: Vec<String>,
    files: Vec<LanDiffFileWireItem>,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum LanDiffWireResponse {
    Paths(Vec<String>),
    Object(LanDiffObject),
}

#[derive(Debug, Default, Deserialize)]
struct LanDiffObject {
    #[serde(default, alias = "missingFiles")]
    missing_files: Option<Vec<String>>,
    #[serde(default, alias = "missingAlbums", alias = "missing_albums")]
    _missing_albums: Option<Vec<String>>,
    #[serde(default, alias = "invalidFiles", alias = "invalid_files")]
    _invalid_files: Option<Vec<String>>,
    #[serde(default, alias = "existingCount", alias = "existing_count")]
    _existing_count: Option<u32>,
    #[serde(default, alias = "targetDir", alias = "target_dir")]
    _target_dir: Option<String>,
    #[serde(default)]
    missing: Option<Vec<String>>,
    #[serde(default, rename = "needUpload", alias = "need_upload")]
    need_upload: Option<Vec<String>>,
}

#[derive(Debug, Clone)]
struct PreparedLanUpload {
    src_path: PathBuf,
    full_rel_path: String,
    display_name: String,
    size_bytes: u64,
}

struct ChunkedFileState {
    file: tokio::fs::File,
    cancel_flag: Arc<AtomicBool>,
    abort_flag: Arc<AtomicBool>,
    transferred_shared: Arc<AtomicU64>,
    files_done_shared: Arc<AtomicU32>,
    display_name: String,
    prog_tx: mpsc::UnboundedSender<(String, u32, u64)>,
    chunk_size: usize,
    eof_or_err: bool,
}

async fn read_up_to_chunk(
    file: &mut tokio::fs::File,
    chunk_size: usize,
) -> std::io::Result<Vec<u8>> {
    let mut buf = vec![0u8; chunk_size];
    let mut filled = 0usize;
    while filled < chunk_size {
        let n = file.read(&mut buf[filled..]).await?;
        if n == 0 {
            break;
        }
        filled += n;
    }
    buf.truncate(filled);
    Ok(buf)
}

/// Filter `SyncFileItem`s against `POST /api/diff`, returning only files that need to be uploaded
/// plus the count of skipped files already present on the wireless DAP.
pub async fn diff_lan_files_async(
    endpoint: &SavedLanEndpoint,
    target_rel_dir: &str,
    files: &[SyncFileItem],
) -> AppResult<(Vec<SyncFileItem>, u32)> {
    if files.is_empty() {
        return Ok((Vec::new(), 0));
    }
    let client = lan_client()?;
    let prepared: Vec<(usize, PreparedLanUpload)> = files
        .iter()
        .enumerate()
        .map(|(idx, item)| {
            let full_rel = sanitize_exfat_rel_path(&join_lan_rel_path(target_rel_dir, &item.rel_path));
            let display_name = Path::new(&item.rel_path)
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or(&item.rel_path)
                .to_string();
            (
                idx,
                PreparedLanUpload {
                    src_path: item.src_path.clone(),
                    full_rel_path: full_rel,
                    display_name,
                    size_bytes: item.size_bytes,
                },
            )
        })
        .collect();

    let (needed_indices, skipped) = post_lan_diff_indices(
        client,
        endpoint,
        &prepared,
        Duration::from_secs(LAN_DIFF_TIMEOUT_SECS),
    )
    .await?;
    let needed_items: Vec<SyncFileItem> = needed_indices
        .into_iter()
        .filter_map(|i| files.get(i).cloned())
        .collect();
    Ok((needed_items, skipped))
}

async fn post_lan_diff_indices(
    client: &Client,
    endpoint: &SavedLanEndpoint,
    prepared: &[(usize, PreparedLanUpload)],
    request_timeout: Duration,
) -> AppResult<(Vec<usize>, u32)> {
    let url = format!(
        "{}/api/diff",
        format_base_url(&endpoint.last_ip, endpoint.port)
    );
    let headers = build_pin_headers(&endpoint.pin)?;
    let req_body = LanDiffRequestWire {
        albums: Vec::new(),
        files: prepared
            .iter()
            .map(|(_, item)| LanDiffFileWireItem {
                rel: sanitize_exfat_rel_path(&item.full_rel_path),
                size: item.size_bytes,
            })
            .collect(),
    };

    let resp = client
        .post(&url)
        .headers(headers)
        .timeout(request_timeout)
        .json(&req_body)
        .send()
        .await
        .map_err(|e| AppError::Network(format!("校验无线播放器差异清单失败: {e}")))?;

    let status = resp.status();
    check_lan_auth_status(status)?;
    if status == StatusCode::NOT_FOUND || status == StatusCode::NOT_IMPLEMENTED {
        return Ok((prepared.iter().map(|(i, _)| *i).collect(), 0));
    }
    if !status.is_success() {
        return Err(AppError::Network(format!(
            "无线播放器差异接口返回异常 ({status})"
        )));
    }

    let raw_bytes =
        crate::artwork::read_bounded_bytes(resp, LAN_MAX_JOURNAL_JSON_BYTES, request_timeout)
            .await
            .map_err(|e| AppError::Network(format!("读取无线播放器差异清单失败: {e}")))?;
    let wire: LanDiffWireResponse = serde_json::from_slice(&raw_bytes)
        .map_err(|e| AppError::Parse(format!("解析无线播放器差异清单失败: {e}")))?;

    let raw_missing: Vec<String> = match wire {
        LanDiffWireResponse::Paths(v) => v,
        LanDiffWireResponse::Object(obj) => obj
            .missing_files
            .or(obj.missing)
            .or(obj.need_upload)
            .unwrap_or_default(),
    };

    let mut exact_set: HashSet<String> = HashSet::with_capacity(raw_missing.len() * 2);
    let mut lower_set: HashSet<String> = HashSet::with_capacity(raw_missing.len() * 2);
    for raw in raw_missing {
        let norm = normalize_remote_rel_path(&raw);
        if !norm.is_empty() {
            lower_set.insert(norm.to_ascii_lowercase());
            exact_set.insert(norm.clone());
        }
        let san = sanitize_exfat_rel_path(&raw);
        if !san.is_empty() {
            lower_set.insert(san.to_ascii_lowercase());
            exact_set.insert(san);
        }
    }

    let mut needed = Vec::with_capacity(prepared.len());
    let mut skipped: u32 = 0;
    for (idx, item) in prepared {
        let norm_full = sanitize_exfat_rel_path(&item.full_rel_path);
        if exact_set.contains(&norm_full) || lower_set.contains(&norm_full.to_ascii_lowercase()) {
            needed.push(*idx);
        } else {
            skipped = skipped.saturating_add(1);
        }
    }

    Ok((needed, skipped))
}

/// Sync a batch of local files to a paired LAN Wi-Fi DAP (`POST /api/diff` + concurrent 2-way
/// `PUT /api/upload` streaming in `64 KiB` chunks with per-chunk cancellation checks).
pub fn sync_files_to_lan<F>(
    endpoint: &SavedLanEndpoint,
    target_rel_dir: &str,
    files: &[SyncFileItem],
    overwrite_existing: bool,
    available_free_bytes: Option<u64>,
    cancel_flag: Arc<AtomicBool>,
    on_progress: F,
) -> AppResult<(u32, u32, u64)>
where
    F: FnMut(&str, u32, u64),
{
    block_on_lan(sync_files_to_lan_async(
        endpoint,
        target_rel_dir,
        files,
        overwrite_existing,
        available_free_bytes,
        cancel_flag,
        on_progress,
    ))
}

pub async fn sync_files_to_lan_async<F>(
    endpoint: &SavedLanEndpoint,
    target_rel_dir: &str,
    files: &[SyncFileItem],
    overwrite_existing: bool,
    available_free_bytes: Option<u64>,
    cancel_flag: Arc<AtomicBool>,
    mut on_progress: F,
) -> AppResult<(u32, u32, u64)>
where
    F: FnMut(&str, u32, u64),
{
    if files.is_empty() {
        return Ok((0, 0, 0));
    }
    if cancel_flag.load(Ordering::SeqCst) {
        return Err(AppError::Cancelled);
    }

    let all_prepared: Vec<(usize, PreparedLanUpload)> = files
        .iter()
        .enumerate()
        .map(|(idx, item)| {
            let full_rel = sanitize_exfat_rel_path(&join_lan_rel_path(target_rel_dir, &item.rel_path));
            let display_name = Path::new(&item.rel_path)
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or(&item.rel_path)
                .to_string();
            (
                idx,
                PreparedLanUpload {
                    src_path: item.src_path.clone(),
                    full_rel_path: full_rel,
                    display_name,
                    size_bytes: item.size_bytes,
                },
            )
        })
        .collect();

    let (items_to_upload, files_skipped) = if overwrite_existing {
        let all: Vec<PreparedLanUpload> = all_prepared.into_iter().map(|(_, p)| p).collect();
        (all, 0u32)
    } else {
        let diff_client = lan_client()?;
        let (needed_indices, skipped) = post_lan_diff_indices(
            diff_client,
            endpoint,
            &all_prepared,
            Duration::from_secs(LAN_DIFF_TIMEOUT_SECS),
        )
        .await?;
        let needed_set: HashSet<usize> = needed_indices.into_iter().collect();
        let to_upload: Vec<PreparedLanUpload> = all_prepared
            .into_iter()
            .filter(|(idx, _)| needed_set.contains(idx))
            .map(|(_, p)| p)
            .collect();
        (to_upload, skipped)
    };

    if cancel_flag.load(Ordering::SeqCst) {
        return Err(AppError::Cancelled);
    }

    if items_to_upload.is_empty() {
        let last_name = files
            .last()
            .and_then(|f| Path::new(&f.rel_path).file_name().and_then(|n| n.to_str()))
            .unwrap_or("");
        on_progress(last_name, files_skipped, 0);
        return Ok((0, files_skipped, 0));
    }

    if let Some(free_bytes) = available_free_bytes {
        let required_bytes: u64 = items_to_upload.iter().map(|i| i.size_bytes).sum();
        if required_bytes > free_bytes {
            return Err(AppError::DiskSpaceInsufficient {
                required_bytes,
                available_bytes: free_bytes,
            });
        }
    }

    // Shared LAN pool has no global total request timeout for large lossless/DSD uploads;
    // connect_timeout(1800ms) + no_proxy() remain enforced on the shared client.
    let upload_client = lan_client()?;
    let base_url = format_base_url(&endpoint.last_ip, endpoint.port);
    let pin_owned = endpoint.pin.clone();

    let abort_flag = Arc::new(AtomicBool::new(false));
    let transferred_bytes = Arc::new(AtomicU64::new(0));
    let files_done = Arc::new(AtomicU32::new(files_skipped));
    let (prog_tx, mut prog_rx) = mpsc::unbounded_channel::<(String, u32, u64)>();

    let cancel_for_stream = Arc::clone(&cancel_flag);
    let abort_for_stream = Arc::clone(&abort_flag);
    let transferred_for_stream = Arc::clone(&transferred_bytes);
    let done_for_stream = Arc::clone(&files_done);

    let mut upload_stream = stream::iter(items_to_upload)
        .map(move |item| {
            let base_url = base_url.clone();
            let pin = pin_owned.clone();
            let cancel = Arc::clone(&cancel_for_stream);
            let abort = Arc::clone(&abort_for_stream);
            let transferred = Arc::clone(&transferred_for_stream);
            let done_counter = Arc::clone(&done_for_stream);
            let tx = prog_tx.clone();
            async move {
                upload_single_file_chunked(
                    upload_client,
                    &base_url,
                    &pin,
                    item,
                    cancel,
                    abort,
                    transferred,
                    done_counter,
                    tx,
                )
                .await
            }
        })
        .buffer_unordered(LAN_UPLOAD_CONCURRENCY);

    let mut files_copied: u32 = 0;
    let mut first_err: Option<AppError> = None;
    let mut prog_closed = false;

    loop {
        tokio::select! {
            biased;
            maybe_prog = prog_rx.recv(), if !prog_closed => {
                match maybe_prog {
                    Some((fname, done, bytes)) => on_progress(&fname, done, bytes),
                    None => prog_closed = true,
                }
            }
            next_res = upload_stream.next() => {
                match next_res {
                    Some(Ok(fname)) => {
                        files_copied = files_copied.saturating_add(1);
                        let done_now = files_done.load(Ordering::SeqCst);
                        let bytes_now = transferred_bytes.load(Ordering::SeqCst);
                        on_progress(&fname, done_now, bytes_now);
                    }
                    Some(Err(err)) => {
                        abort_flag.store(true, Ordering::SeqCst);
                        if first_err.is_none() {
                            first_err = Some(err);
                        }
                        break;
                    }
                    None => {
                        while let Ok((fname, done, bytes)) = prog_rx.try_recv() {
                            on_progress(&fname, done, bytes);
                        }
                        break;
                    }
                }
            }
        }
    }

    if let Some(err) = first_err {
        return Err(err);
    }
    if cancel_flag.load(Ordering::SeqCst) {
        return Err(AppError::Cancelled);
    }

    let final_bytes = transferred_bytes.load(Ordering::SeqCst);
    Ok((files_copied, files_skipped, final_bytes))
}

#[allow(clippy::too_many_arguments)]
async fn upload_single_file_chunked(
    client: &Client,
    base_url: &str,
    pin: &str,
    item: PreparedLanUpload,
    cancel_flag: Arc<AtomicBool>,
    abort_flag: Arc<AtomicBool>,
    transferred_shared: Arc<AtomicU64>,
    files_done_shared: Arc<AtomicU32>,
    prog_tx: mpsc::UnboundedSender<(String, u32, u64)>,
) -> AppResult<String> {
    if cancel_flag.load(Ordering::SeqCst) {
        return Err(AppError::Cancelled);
    }
    if abort_flag.load(Ordering::SeqCst) {
        return Err(AppError::Cancelled);
    }

    let file = tokio::fs::File::open(&item.src_path).await.map_err(|e| {
        AppError::Io(format!("无法打开待上传文件 {}: {e}", item.src_path.display()))
    })?;
    let actual_size = file
        .metadata()
        .await
        .map(|m| m.len())
        .unwrap_or(item.size_bytes);

    let forward_rel = sanitize_exfat_rel_path(&item.full_rel_path);
    let encoded_rel = urlencoding::encode(&forward_rel).into_owned();
    let rel_header = HeaderValue::from_str(&encoded_rel)
        .map_err(|e| AppError::InvalidInput(format!("无效的目标路径编码: {e}")))?;

    let mut headers = build_pin_headers(pin)?;
    headers.insert(HeaderName::from_static("x-hires-rel"), rel_header);
    headers.insert(
        CONTENT_TYPE,
        HeaderValue::from_static("application/octet-stream"),
    );
    let len_header = HeaderValue::from_str(&actual_size.to_string())
        .map_err(|e| AppError::InvalidInput(format!("无效的文件长度头: {e}")))?;
    headers.insert(CONTENT_LENGTH, len_header);

    let stream_state = ChunkedFileState {
        file,
        cancel_flag: Arc::clone(&cancel_flag),
        abort_flag: Arc::clone(&abort_flag),
        transferred_shared,
        files_done_shared: Arc::clone(&files_done_shared),
        display_name: item.display_name.clone(),
        prog_tx,
        chunk_size: LAN_UPLOAD_CHUNK_BYTES,
        eof_or_err: false,
    };

    let chunk_stream = stream::unfold(stream_state, |mut st| async move {
        if st.eof_or_err {
            return None;
        }
        if st.cancel_flag.load(Ordering::SeqCst) || st.abort_flag.load(Ordering::SeqCst) {
            st.eof_or_err = true;
            return Some((
                Err(std::io::Error::new(
                    ErrorKind::Interrupted,
                    "UPLOAD_CANCELLED",
                )),
                st,
            ));
        }

        match read_up_to_chunk(&mut st.file, st.chunk_size).await {
            Ok(chunk) if chunk.is_empty() => None,
            Ok(chunk) => {
                let n = chunk.len() as u64;
                let total_now = st
                    .transferred_shared
                    .fetch_add(n, Ordering::SeqCst)
                    .saturating_add(n);
                let done_now = st.files_done_shared.load(Ordering::SeqCst);
                let _ = st
                    .prog_tx
                    .send((st.display_name.clone(), done_now, total_now));
                Some((Ok::<Vec<u8>, std::io::Error>(chunk), st))
            }
            Err(err) => {
                st.eof_or_err = true;
                Some((Err(err), st))
            }
        }
    });

    let url = format!("{base_url}/api/upload");
    let send_res = client
        .put(&url)
        .headers(headers)
        .body(Body::wrap_stream(chunk_stream))
        .send()
        .await;

    let resp = match send_res {
        Ok(r) => r,
        Err(err) => {
            if cancel_flag.load(Ordering::SeqCst) {
                return Err(AppError::Cancelled);
            }
            return Err(AppError::Network(format!(
                "上传 {} 失败: {err}",
                item.display_name
            )));
        }
    };

    let status = resp.status();
    check_lan_auth_status(status)?;
    if !status.is_success() {
        return Err(AppError::Network(format!(
            "上传 {} 失败（状态码 {status}）",
            item.display_name
        )));
    }

    files_done_shared.fetch_add(1, Ordering::SeqCst);
    Ok(item.display_name)
}

// ============================================================================
// Comprehensive Offline Unit Tests (Ephemeral Loopback UDP + Mock TCP `:28920`)
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use tempfile::TempDir;
    use tokio::io::AsyncWriteExt as _;
    use tokio::net::TcpListener;

    use crate::audio::scanner::LibraryService;
    use crate::audio::AudioService;
    use crate::dap::DapService;
    use crate::models::{
        DapSyncRequest, JournalAlbumEntry, JournalAlbumPlayStat, JournalLyricOffsetEntry,
        JournalPlaylistEntry, JournalTrackEntry, JournalTrackPlayStat, LanPairRequest, LocalAlbum,
        LocalTrack,
    };

    #[derive(Clone)]
    struct MockLanServerState {
        expected_pin: String,
        device_id: String,
        device_name: String,
        free_bytes: u64,
        total_bytes: u64,
        target_dir: Option<String>,
        protocol_version: u32,
        library_status: u16,
        library_json: String,
        diff_mode: String, // "android_v4" | "array" | "missing_obj" | "need_upload_obj"
        existing_rel_paths: Arc<Mutex<HashSet<String>>>,
        last_diff_request: Arc<Mutex<Option<serde_json::Value>>>,
        uploaded_files: Arc<Mutex<Vec<(String, usize, Vec<u8>)>>>,
        upload_chunk_delay_ms: u64,
        album_details: Arc<Mutex<HashMap<String, String>>>,
        cover_bytes: Arc<Mutex<HashMap<String, (Vec<u8>, String)>>>,
        playlists_sync_enabled: bool,
        received_playlists_sync: Arc<Mutex<Vec<serde_json::Value>>>,
        favorites_sync_enabled: bool,
        favorites_response_json: String,
        received_favorites_sync: Arc<Mutex<Vec<serde_json::Value>>>,
        handoff_enabled: bool,
        now_playing_json: String,
        received_handoffs: Arc<Mutex<Vec<serde_json::Value>>>,
        transport_enabled: bool,
        received_transport_cmds: Arc<Mutex<Vec<serde_json::Value>>>,
        journal_sync_enabled: bool,
        journal_response_json: String,
        received_journal_syncs: Arc<Mutex<Vec<serde_json::Value>>>,
        lyrics_enabled: bool,
        lyrics_responses: Arc<Mutex<HashMap<String, String>>>,
        booklet_enabled: bool,
        booklet_responses: Arc<Mutex<HashMap<String, String>>>,
        pause_calls: Arc<Mutex<Vec<String>>>,
        last_pin_header: Arc<Mutex<Option<String>>>,
    }

    impl MockLanServerState {
        fn new(pin: &str) -> Self {
            Self {
                expected_pin: pin.to_string(),
                device_id: "fiio-m21-wifi".to_string(),
                device_name: "FiiO M21 Wireless".to_string(),
                free_bytes: 256_000_000_000,
                total_bytes: 512_000_000_000,
                target_dir: Some("/storage/emulated/0/Music".to_string()),
                protocol_version: 4,
                library_status: 200,
                library_json: r#"{
                    "ok": true,
                    "protocolVersion": 4,
                    "targetDir": "/storage/emulated/0/Music",
                    "albums": [
                        {
                            "id": "alb-1",
                            "title": "Kind of Blue",
                            "artist": "Miles Davis",
                            "folderName": "Miles Davis - Kind of Blue [24-96]",
                            "relativeDir": "Miles Davis - Kind of Blue [24-96]",
                            "relativePath": "Miles Davis - Kind of Blue [24-96]",
                            "folderPath": "/storage/emulated/0/Music/Miles Davis - Kind of Blue [24-96]",
                            "formatSpec": "FLAC · 24-bit / 96 kHz",
                            "formatBadge": "FLAC · 24-bit / 96 kHz",
                            "hasCover": true,
                            "trackCount": 1,
                            "tracks": [
                                {
                                    "id": "trk-1",
                                    "title": "So What",
                                    "artist": "Miles Davis",
                                    "fileName": "01 - So What.flac",
                                    "relativePath": "Miles Davis - Kind of Blue [24-96]/01 - So What.flac",
                                    "trackNo": 1,
                                    "sizeBytes": 42000000,
                                    "sampleRate": 96000,
                                    "bitDepth": 24,
                                    "durationSecs": 562.0
                                }
                            ]
                        }
                    ],
                    "tracks": []
                }"#
                .to_string(),
                diff_mode: "android_v4".to_string(),
                existing_rel_paths: Arc::new(Mutex::new(HashSet::new())),
                last_diff_request: Arc::new(Mutex::new(None)),
                uploaded_files: Arc::new(Mutex::new(Vec::new())),
                upload_chunk_delay_ms: 0,
                album_details: Arc::new(Mutex::new(HashMap::new())),
                cover_bytes: Arc::new(Mutex::new(HashMap::new())),
                playlists_sync_enabled: false,
                received_playlists_sync: Arc::new(Mutex::new(Vec::new())),
                favorites_sync_enabled: false,
                favorites_response_json: r#"{"ok":true,"addedTracks":0,"addedAlbums":0,"tracks":[],"albums":[]}"#.to_string(),
                received_favorites_sync: Arc::new(Mutex::new(Vec::new())),
                handoff_enabled: false,
                now_playing_json: r#"{"ok":true,"isPlaying":false,"positionSecs":0.0,"loopMode":"list","deviceName":"FiiO M21 Wireless","currentTrack":null,"queue":[]}"#.to_string(),
                received_handoffs: Arc::new(Mutex::new(Vec::new())),
                transport_enabled: false,
                received_transport_cmds: Arc::new(Mutex::new(Vec::new())),
                journal_sync_enabled: false,
                journal_response_json: r#"{"ok":true}"#.to_string(),
                received_journal_syncs: Arc::new(Mutex::new(Vec::new())),
                lyrics_enabled: false,
                lyrics_responses: Arc::new(Mutex::new(HashMap::new())),
                booklet_enabled: false,
                booklet_responses: Arc::new(Mutex::new(HashMap::new())),
                pause_calls: Arc::new(Mutex::new(Vec::new())),
                last_pin_header: Arc::new(Mutex::new(None)),
            }
        }
    }

    fn extract_mock_query_param(query: &str, key: &str) -> Option<String> {
        for pair in query.split('&') {
            if let Some((k, v)) = pair.split_once('=') {
                if k == key {
                    return urlencoding::decode(v).ok().map(|c| c.into_owned());
                }
            }
        }
        None
    }

    async fn spawn_mock_lan_server(
        state: MockLanServerState,
    ) -> (u16, tokio::task::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind mock tcp server");
        let port = listener.local_addr().expect("mock tcp local addr").port();

        let handle = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let st = state.clone();
                tokio::spawn(async move {
                    let _ = handle_mock_http_conn(&mut stream, st).await;
                });
            }
        });

        (port, handle)
    }

    async fn handle_mock_http_conn(
        stream: &mut tokio::net::TcpStream,
        state: MockLanServerState,
    ) -> std::io::Result<()> {
        let mut header_buf = Vec::with_capacity(4096);
        let mut tmp = [0u8; 1024];
        let header_end;
        loop {
            let n = stream.read(&mut tmp).await?;
            if n == 0 {
                return Ok(());
            }
            header_buf.extend_from_slice(&tmp[..n]);
            if let Some(pos) = header_buf.windows(4).position(|w| w == b"\r\n\r\n") {
                header_end = pos + 4;
                break;
            }
            if header_buf.len() > 64 * 1024 {
                return Ok(());
            }
        }

        let header_text = String::from_utf8_lossy(&header_buf[..header_end]).to_string();
        let mut lines = header_text.lines();
        let req_line = lines.next().unwrap_or("");
        let mut parts = req_line.split_whitespace();
        let method = parts.next().unwrap_or("");
        let raw_target = parts.next().unwrap_or("/");
        let (path, query) = match raw_target.split_once('?') {
            Some((p, q)) => (p, q),
            None => (raw_target, ""),
        };

        let mut headers: HashMap<String, String> = HashMap::new();
        for line in lines {
            if let Some((k, v)) = line.split_once(':') {
                headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
            }
        }

        let content_length: usize = headers
            .get("content-length")
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);

        let header_pin = headers.get("x-hires-pin").cloned();
        *state.last_pin_header.lock().unwrap() = header_pin.clone();
        let provided_pin = header_pin
            .or_else(|| extract_mock_query_param(query, "pin"))
            .unwrap_or_default();
        if provided_pin != state.expected_pin {
            // Drain bounded request body (up to 256 KiB) before replying 401 so Windows Winsock
            // does not emit a TCP RST (WSAECONNRESET) on unread buffered POST/PUT bytes.
            const MAX_UNAUTH_DRAIN_BYTES: usize = 256 * 1024;
            let mut drained = header_buf.len().saturating_sub(header_end);
            let drain_target = content_length.min(MAX_UNAUTH_DRAIN_BYTES);
            if drained < drain_target {
                let mut sink = [0u8; 8 * 1024];
                while drained < drain_target {
                    let to_read = (drain_target - drained).min(sink.len());
                    match stream.read(&mut sink[..to_read]).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => drained += n,
                    }
                }
            }
            write_http_response(stream, 401, r#"{"error":"invalid pin"}"#).await?;
            return Ok(());
        }

        let mut body = header_buf[header_end..].to_vec();
        if content_length > 0 {
            let mut read_buf = [0u8; 16 * 1024];
            while body.len() < content_length {
                if state.upload_chunk_delay_ms > 0 {
                    tokio::time::sleep(Duration::from_millis(state.upload_chunk_delay_ms)).await;
                }
                let to_read = (content_length - body.len()).min(read_buf.len());
                let n = stream.read(&mut read_buf[..to_read]).await?;
                if n == 0 {
                    // Client cancelled mid-upload!
                    return Ok(());
                }
                body.extend_from_slice(&read_buf[..n]);
            }
        }

        match (method, path) {
            ("GET", "/api/status") => {
                let mut payload = serde_json::json!({
                    "deviceId": state.device_id,
                    "deviceName": state.device_name,
                    "freeBytes": state.free_bytes,
                    "totalBytes": state.total_bytes,
                    "protocolVersion": state.protocol_version,
                });
                if let Some(ref td) = state.target_dir {
                    payload["targetMusicDir"] = serde_json::json!(td);
                    payload["targetDir"] = serde_json::json!(td);
                }
                write_http_response(stream, 200, &payload.to_string()).await?;
            }
            ("GET", "/api/library") => {
                if state.library_status == 200 {
                    write_http_response(stream, 200, &state.library_json).await?;
                } else {
                    write_http_response(stream, state.library_status, r#"{"error":"not supported"}"#)
                        .await?;
                }
            }
            ("GET", "/api/album") => {
                let req_id = extract_mock_query_param(query, "id").unwrap_or_default();
                let found = state.album_details.lock().unwrap().get(&req_id).cloned();
                match found {
                    Some(json) => write_http_response(stream, 200, &json).await?,
                    None => write_http_response(stream, 404, r#"{"error":"album not found"}"#).await?,
                }
            }
            ("GET", "/api/cover") => {
                let req_id = extract_mock_query_param(query, "albumId").unwrap_or_default();
                let found = state.cover_bytes.lock().unwrap().get(&req_id).cloned();
                match found {
                    Some((bytes, mime)) => {
                        let hdr = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: {mime}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            bytes.len()
                        );
                        stream.write_all(hdr.as_bytes()).await?;
                        stream.write_all(&bytes).await?;
                        stream.flush().await?;
                    }
                    None => {
                        write_http_response(stream, 404, r#"{"error":"cover not found"}"#).await?;
                    }
                }
            }
            ("POST", "/api/diff") => {
                let parsed: serde_json::Value =
                    serde_json::from_slice(&body).unwrap_or(serde_json::Value::Null);
                *state.last_diff_request.lock().unwrap() = Some(parsed.clone());

                let files_arr = parsed
                    .get("files")
                    .and_then(|v| v.as_array())
                    .cloned()
                    .unwrap_or_default();
                let mut existing_count: u32 = 0;
                let missing = {
                    let existing = state.existing_rel_paths.lock().unwrap();
                    let mut list = Vec::new();
                    for item in files_arr {
                        if let Some(rel) = item.get("rel").and_then(|v| v.as_str()) {
                            if existing.contains(rel) {
                                existing_count += 1;
                            } else {
                                list.push(rel.to_string());
                            }
                        }
                    }
                    list
                };
                let resp_json = match state.diff_mode.as_str() {
                    "array" => serde_json::to_string(&missing).unwrap(),
                    "need_upload_obj" => {
                        serde_json::json!({ "needUpload": missing }).to_string()
                    }
                    "missing_obj" => serde_json::json!({ "missing": missing }).to_string(),
                    _ => serde_json::json!({
                        "missingAlbums": [],
                        "missingFiles": missing,
                        "invalidFiles": [],
                        "existingCount": existing_count,
                        "targetDir": state.target_dir.clone().unwrap_or_default(),
                    })
                    .to_string(),
                };
                write_http_response(stream, 200, &resp_json).await?;
            }
            ("POST", "/api/playlists/sync") => {
                if !state.playlists_sync_enabled {
                    write_http_response(stream, 404, r#"{"error":"not supported"}"#).await?;
                } else {
                    let parsed: serde_json::Value =
                        serde_json::from_slice(&body).unwrap_or(serde_json::Value::Null);
                    let track_cnt = parsed
                        .get("tracks")
                        .and_then(|v| v.as_array())
                        .map(|a| a.len())
                        .unwrap_or(0);
                    let name = parsed
                        .get("name")
                        .and_then(|v| v.as_str())
                        .unwrap_or("Playlist")
                        .to_string();
                    state.received_playlists_sync.lock().unwrap().push(parsed);
                    let resp = serde_json::json!({
                        "ok": true,
                        "syncedPlaylists": [{
                            "id": "pl-remote-1",
                            "name": name,
                            "trackCount": track_cnt,
                            "matchedTracks": track_cnt,
                            "unmatchedTracks": 0,
                            "unmatched": []
                        }]
                    });
                    write_http_response(stream, 200, &resp.to_string()).await?;
                }
            }
            ("POST", "/api/favorites/sync") => {
                if !state.favorites_sync_enabled {
                    write_http_response(stream, 404, r#"{"error":"not supported"}"#).await?;
                } else {
                    let parsed: serde_json::Value =
                        serde_json::from_slice(&body).unwrap_or(serde_json::Value::Null);
                    state.received_favorites_sync.lock().unwrap().push(parsed);
                    write_http_response(stream, 200, &state.favorites_response_json).await?;
                }
            }
            ("GET", "/api/now-playing") => {
                if !state.handoff_enabled {
                    write_http_response(stream, 404, r#"{"error":"not supported"}"#).await?;
                } else {
                    write_http_response(stream, 200, &state.now_playing_json).await?;
                }
            }
            ("POST", "/api/handoff") => {
                if !state.handoff_enabled {
                    write_http_response(stream, 404, r#"{"error":"not supported"}"#).await?;
                } else {
                    let parsed: serde_json::Value =
                        serde_json::from_slice(&body).unwrap_or(serde_json::Value::Null);
                    state.received_handoffs.lock().unwrap().push(parsed);
                    write_http_response(stream, 200, r#"{"ok":true,"accepted":true}"#).await?;
                }
            }
            ("POST", "/api/transport") => {
                if !state.transport_enabled {
                    write_http_response(stream, 404, r#"{"error":"not supported"}"#).await?;
                } else {
                    let parsed: serde_json::Value =
                        serde_json::from_slice(&body).unwrap_or(serde_json::Value::Null);
                    state
                        .received_transport_cmds
                        .lock()
                        .unwrap()
                        .push(parsed.clone());

                    let mut snap_val: serde_json::Value =
                        serde_json::from_str(&state.now_playing_json)
                            .unwrap_or_else(|_| serde_json::json!({ "ok": true }));
                    let action = parsed.get("action").and_then(|v| v.as_str()).unwrap_or("");
                    match action {
                        "pause" => {
                            snap_val["isPlaying"] = serde_json::json!(false);
                        }
                        "play" => {
                            snap_val["isPlaying"] = serde_json::json!(true);
                        }
                        "seek" => {
                            if let Some(pos) = parsed.get("positionSecs").and_then(|v| v.as_f64()) {
                                snap_val["positionSecs"] = serde_json::json!(pos);
                            }
                        }
                        "playQueueIndex" => {
                            if let Some(idx) = parsed.get("index").and_then(|v| v.as_u64()) {
                                snap_val["queueIndex"] = serde_json::json!(idx);
                                snap_val["isPlaying"] = serde_json::json!(true);
                                if let Some(trk) = snap_val
                                    .get("queue")
                                    .and_then(|q| q.as_array())
                                    .and_then(|arr| arr.get(idx as usize))
                                    .cloned()
                                {
                                    snap_val["currentTrack"] = trk;
                                }
                            }
                        }
                        "setLoopMode" => {
                            if let Some(mode) = parsed.get("loopMode").and_then(|v| v.as_str()) {
                                snap_val["loopMode"] = serde_json::json!(mode);
                            }
                        }
                        _ => {}
                    }
                    write_http_response(stream, 200, &snap_val.to_string()).await?;
                }
            }
            ("POST", "/api/journal/sync") => {
                if !state.journal_sync_enabled {
                    write_http_response(stream, 404, r#"{"error":"not supported"}"#).await?;
                } else {
                    let parsed: serde_json::Value =
                        serde_json::from_slice(&body).unwrap_or(serde_json::Value::Null);
                    state.received_journal_syncs.lock().unwrap().push(parsed);
                    write_http_response(stream, 200, &state.journal_response_json).await?;
                }
            }
            ("GET", "/api/lyrics") => {
                if !state.lyrics_enabled {
                    write_http_response(stream, 404, r#"{"error":"not supported"}"#).await?;
                } else {
                    let req_id = extract_mock_query_param(query, "trackId").unwrap_or_default();
                    let found = state.lyrics_responses.lock().unwrap().get(&req_id).cloned();
                    match found {
                        Some(json) => write_http_response(stream, 200, &json).await?,
                        None => {
                            write_http_response(stream, 404, r#"{"error":"lyrics not found"}"#)
                                .await?;
                        }
                    }
                }
            }
            ("GET", "/api/booklet") => {
                if !state.booklet_enabled {
                    write_http_response(stream, 404, r#"{"error":"not supported"}"#).await?;
                } else {
                    let req_id = extract_mock_query_param(query, "albumId").unwrap_or_default();
                    let found = state
                        .booklet_responses
                        .lock()
                        .unwrap()
                        .get(&req_id)
                        .cloned();
                    match found {
                        Some(json) => write_http_response(stream, 200, &json).await?,
                        None => {
                            write_http_response(stream, 404, r#"{"error":"booklet not found"}"#)
                                .await?;
                        }
                    }
                }
            }
            ("POST", "/api/playback/pause") | ("POST", "/api/pause") => {
                if !state.handoff_enabled {
                    write_http_response(stream, 404, r#"{"error":"not supported"}"#).await?;
                } else {
                    state.pause_calls.lock().unwrap().push(path.to_string());
                    write_http_response(stream, 200, r#"{"ok":true}"#).await?;
                }
            }
            ("PUT", "/api/upload") => {
                let raw_rel = headers.get("x-hires-rel").cloned().unwrap_or_default();
                state
                    .uploaded_files
                    .lock()
                    .unwrap()
                    .push((raw_rel, content_length, body));
                write_http_response(stream, 200, r#"{"ok":true}"#).await?;
            }
            _ => {
                write_http_response(stream, 404, r#"{"error":"not found"}"#).await?;
            }
        }
        Ok(())
    }

    async fn write_http_response(
        stream: &mut tokio::net::TcpStream,
        status: u16,
        body: &str,
    ) -> std::io::Result<()> {
        let reason = match status {
            200 => "OK",
            401 => "Unauthorized",
            403 => "Forbidden",
            404 => "Not Found",
            405 => "Method Not Allowed",
            501 => "Not Implemented",
            _ => "Error",
        };
        let resp = format!(
            "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(resp.as_bytes()).await?;
        stream.flush().await?;
        let _ = stream.shutdown().await;
        Ok(())
    }

    #[test]
    fn pairing_store_roundtrip_and_canonical_ids() {
        let db = Database::new_in_memory().unwrap();
        assert!(load_saved_lan_endpoints(&db).is_empty());
        assert_eq!(canonical_lan_device_id("m21-wifi"), "lan::m21-wifi");
        assert_eq!(canonical_lan_device_id("lan::m21-wifi"), "lan::m21-wifi");

        let ep = SavedLanEndpoint {
            device_id: "m21-wifi".to_string(),
            device_name: "FiiO M21".to_string(),
            last_ip: "192.168.1.88".to_string(),
            port: 28920,
            pin: "4829".to_string(),
            paired_at: 1_700_000_000,
        };
        upsert_saved_lan_endpoint(&db, ep).unwrap();
        let loaded = load_saved_lan_endpoints(&db);
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].device_id, "lan::m21-wifi");
        assert_eq!(loaded[0].pin, "4829");

        remove_saved_lan_endpoint(&db, "lan::m21-wifi").unwrap();
        assert!(load_saved_lan_endpoints(&db).is_empty());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn udp_discovery_and_saved_ap_isolation_probe() {
        // 1) Ephemeral 127.0.0.1:0 UDP responder answering HIRESDESK_DISCOVER_V1 -> HIRESDESK_DAP_V1
        let responder = UdpSocket::bind("127.0.0.1:0").expect("bind udp responder");
        let udp_port = responder.local_addr().unwrap().port();
        responder
            .set_read_timeout(Some(Duration::from_millis(1200)))
            .unwrap();

        let udp_thread = std::thread::spawn(move || {
            let mut buf = [0u8; 512];
            if let Ok((n, src)) = responder.recv_from(&mut buf) {
                if &buf[..n] == LAN_DISCOVERY_MAGIC {
                    let beacon = r#"{"magic":"HIRESDESK_DAP_V1","deviceName":"FiiO M21 UDP","deviceId":"m21-udp-01","httpPort":28920,"protocolVersion":4}"#;
                    let _ = responder.send_to(beacon.as_bytes(), src);
                }
            }
        });

        // 2) Saved endpoint on a separate mock TCP port (simulating AP-isolated router where UDP didn't reach it)
        let mut ap_state = MockLanServerState::new("2468");
        ap_state.device_id = "m21-ap-isolated".to_string();
        ap_state.device_name = "FiiO M21 AP Probe".to_string();
        let (http_port, server_handle) = spawn_mock_lan_server(ap_state).await;

        let saved = vec![
            SavedLanEndpoint {
                device_id: "lan::m21-udp-01".to_string(),
                device_name: "FiiO M21 UDP".to_string(),
                last_ip: "127.0.0.1".to_string(),
                port: 28920,
                pin: "1234".to_string(),
                paired_at: 100,
            },
            SavedLanEndpoint {
                device_id: "lan::m21-ap-isolated".to_string(),
                device_name: "FiiO M21 AP Probe".to_string(),
                last_ip: "127.0.0.1".to_string(),
                port: http_port,
                pin: "2468".to_string(),
                paired_at: 100,
            },
        ];

        let discovered = discover_lan_daps_on_port(&saved, udp_port, Duration::from_millis(550));
        let _ = udp_thread.join();
        server_handle.abort();

        let udp_hit = discovered
            .iter()
            .find(|d| d.device_id == "lan::m21-udp-01")
            .expect("UDP beacon must be discovered");
        assert_eq!(udp_hit.device_name, "FiiO M21 UDP");
        assert_eq!(udp_hit.http_port, 28920);
        assert_eq!(udp_hit.protocol_version, 4);
        assert!(udp_hit.paired);

        let ap_hit = discovered
            .iter()
            .find(|d| d.device_id == "lan::m21-ap-isolated")
            .expect("saved paired endpoint must be discovered via HTTP fallback");
        assert_eq!(ap_hit.device_name, "FiiO M21 AP Probe");
        assert_eq!(ap_hit.http_port, http_port);
        assert!(ap_hit.paired);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn http_status_auth_library_404_fallback_and_diff_shapes() {
        let mut state = MockLanServerState::new("7788");
        state.diff_mode = "missing_obj".to_string();
        state
            .existing_rel_paths
            .lock()
            .unwrap()
            .insert("Music/Album A/01.flac".to_string());
        let (port, handle) = spawn_mock_lan_server(state.clone()).await;

        // 401 -> AppError::LanPinRequired
        let bad_pin = fetch_lan_status("127.0.0.1", port, "0000", None, None, None);
        assert!(matches!(bad_pin, Err(AppError::LanPinRequired(_))));

        // Valid GET /api/status
        let status_info = fetch_lan_status("127.0.0.1", port, "7788", None, None, None)
            .expect("GET /api/status should succeed");
        assert_eq!(status_info.device.transport, DapTransport::LanWifi);
        assert_eq!(status_info.device.device_id, "lan::fiio-m21-wifi");
        assert_eq!(
            status_info.target_dir.as_deref(),
            Some("/storage/emulated/0/Music")
        );
        assert_eq!(status_info.protocol_version, 4);
        assert_eq!(status_info.device.storages[0].storage_id, LAN_STORAGE_ID);
        assert_eq!(status_info.device.storages[0].free_bytes, 256_000_000_000);

        let ep = SavedLanEndpoint {
            device_id: status_info.device.device_id.clone(),
            device_name: status_info.device.name.clone(),
            last_ip: "127.0.0.1".to_string(),
            port,
            pin: "7788".to_string(),
            paired_at: Utc::now().timestamp(),
        };

        // Valid GET /api/library
        let (albums, tracks) =
            scan_lan_library(&status_info.device, &ep, &HashMap::new()).expect("scan_lan_library");
        assert_eq!(albums.len(), 1);
        assert_eq!(tracks.len(), 1);
        assert_eq!(albums[0].title, "Kind of Blue");
        assert_eq!(
            decode_lan_album_object_id(&albums[0].folder_object_id),
            Some((
                "alb-1".to_string(),
                "Miles Davis - Kind of Blue [24-96]".to_string()
            ))
        );
        assert_eq!(
            decode_lan_track_object_id(&tracks[0].object_id),
            Some((
                "trk-1".to_string(),
                "Miles Davis - Kind of Blue [24-96]/01 - So What.flac".to_string()
            ))
        );
        assert_eq!(tracks[0].sample_rate, 96_000);
        assert!(!tracks[0].can_delete);

        // POST /api/diff with legacy {"missing":[...]} fallback
        let tmp = TempDir::new().unwrap();
        let f1 = tmp.path().join("01.flac");
        let f2 = tmp.path().join("02.flac");
        std::fs::write(&f1, b"aaa").unwrap();
        std::fs::write(&f2, b"bbbb").unwrap();
        let items = vec![
            SyncFileItem {
                src_path: f1.clone(),
                rel_path: "01.flac".to_string(),
                size_bytes: 3,
            },
            SyncFileItem {
                src_path: f2.clone(),
                rel_path: "02.flac".to_string(),
                size_bytes: 4,
            },
        ];
        let (needed, skipped) = diff_lan_files_async(&ep, "Music/Album A", &items)
            .await
            .expect("diff should succeed");
        assert_eq!(skipped, 1);
        assert_eq!(needed.len(), 1);
        assert_eq!(needed[0].rel_path, "02.flac");
        handle.abort();

        // Test 404 fallback on GET /api/library + Vec<String> diff shape
        let mut legacy_state = MockLanServerState::new("7788");
        legacy_state.library_status = 404;
        legacy_state.diff_mode = "array".to_string();
        let (port2, handle2) = spawn_mock_lan_server(legacy_state).await;
        let ep2 = SavedLanEndpoint {
            port: port2,
            ..ep.clone()
        };
        let (empty_albums, empty_tracks) =
            scan_lan_library(&status_info.device, &ep2, &HashMap::new())
                .expect("404 /api/library should fall back to empty cleanly");
        assert!(empty_albums.is_empty());
        assert!(empty_tracks.is_empty());

        let (needed2, skipped2) = diff_lan_files_async(&ep2, "Music/Album A", &items)
            .await
            .expect("array diff response should parse");
        assert_eq!(skipped2, 0);
        assert_eq!(needed2.len(), 2);
        handle2.abort();

        // Test {"needUpload":[...]} diff shape
        let mut nu_state = MockLanServerState::new("7788");
        nu_state.diff_mode = "need_upload_obj".to_string();
        nu_state
            .existing_rel_paths
            .lock()
            .unwrap()
            .insert("Music/Album A/02.flac".to_string());
        let (port3, handle3) = spawn_mock_lan_server(nu_state).await;
        let ep3 = SavedLanEndpoint {
            port: port3,
            ..ep
        };
        let (needed3, skipped3) = diff_lan_files_async(&ep3, "Music/Album A", &items)
            .await
            .expect("needUpload diff response should parse");
        assert_eq!(skipped3, 1);
        assert_eq!(needed3.len(), 1);
        assert_eq!(needed3[0].rel_path, "01.flac");
        handle3.abort();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn chunked_64kib_upload_utf8_header_and_mid_transfer_cancel() {
        let state = MockLanServerState::new("5566");
        let (port, handle) = spawn_mock_lan_server(state.clone()).await;

        let tmp = TempDir::new().unwrap();
        // >128 KiB payload (200 KiB + 321 bytes = 4 chunks: 64K + 64K + 64K + 8.3K)
        let payload_len = 200 * 1024 + 321;
        let payload: Vec<u8> = (0..payload_len).map(|i| (i % 251) as u8).collect();
        let audio_file = tmp.path().join("01 富士山下.flac");
        std::fs::write(&audio_file, &payload).unwrap();

        let ep = SavedLanEndpoint {
            device_id: "lan::fiio-m21-wifi".to_string(),
            device_name: "FiiO M21 Wireless".to_string(),
            last_ip: "127.0.0.1".to_string(),
            port,
            pin: "5566".to_string(),
            paired_at: Utc::now().timestamp(),
        };

        let items = vec![SyncFileItem {
            src_path: audio_file.clone(),
            rel_path: "01 富士山下.flac".to_string(),
            size_bytes: payload.len() as u64,
        }];

        let progress_bytes: Arc<Mutex<Vec<u64>>> = Arc::new(Mutex::new(Vec::new()));
        let pb_clone = Arc::clone(&progress_bytes);
        let cancel_flag = Arc::new(AtomicBool::new(false));
        let (copied, skipped, bytes) = sync_files_to_lan(
            &ep,
            "陈奕迅 - H3M",
            &items,
            false,
            Some(1024 * 1024 * 1024),
            cancel_flag,
            move |_fname, _done, transferred| {
                pb_clone.lock().unwrap().push(transferred);
            },
        )
        .expect("chunked upload should succeed");

        assert_eq!(copied, 1);
        assert_eq!(skipped, 0);
        assert_eq!(bytes, payload.len() as u64);

        // Verify 64 KiB streaming increments (at least 3 intermediate chunk reports before full EOF)
        let recorded = progress_bytes.lock().unwrap();
        assert!(
            recorded.iter().any(|&b| b == LAN_UPLOAD_CHUNK_BYTES as u64),
            "expected first 64 KiB chunk progress report, got: {:?}",
            *recorded
        );
        assert!(
            recorded
                .iter()
                .any(|&b| b == (LAN_UPLOAD_CHUNK_BYTES * 2) as u64),
            "expected second 64 KiB chunk progress report, got: {:?}",
            *recorded
        );
        drop(recorded);

        // Verify X-HiRes-Rel UTF-8 URL encoding and exact uploaded bytes
        let uploaded = state.uploaded_files.lock().unwrap();
        assert_eq!(uploaded.len(), 1);
        let expected_rel = "陈奕迅 - H3M/01 富士山下.flac";
        let expected_encoded = urlencoding::encode(expected_rel);
        assert_eq!(uploaded[0].0, expected_encoded.as_ref());
        assert_eq!(uploaded[0].1, payload.len());
        assert_eq!(uploaded[0].2, payload);
        drop(uploaded);
        handle.abort();

        // Mid-transfer cancellation test: 2 MiB file + throttled server so cancel fires on chunk 1
        let mut slow_state = MockLanServerState::new("5566");
        slow_state.upload_chunk_delay_ms = 20;
        let (slow_port, slow_handle) = spawn_mock_lan_server(slow_state.clone()).await;
        let slow_ep = SavedLanEndpoint {
            port: slow_port,
            ..ep
        };

        let large_file = tmp.path().join("02 大文件.flac");
        let large_data = vec![0x5Au8; 2 * 1024 * 1024];
        std::fs::write(&large_file, &large_data).unwrap();
        let cancel_items = vec![SyncFileItem {
            src_path: large_file,
            rel_path: "02 大文件.flac".to_string(),
            size_bytes: large_data.len() as u64,
        }];

        let mid_cancel = Arc::new(AtomicBool::new(false));
        let mid_cancel_cb = Arc::clone(&mid_cancel);
        let cancel_res = sync_files_to_lan(
            &slow_ep,
            "CancelTest",
            &cancel_items,
            true,
            None,
            mid_cancel,
            move |_fname, _done, transferred| {
                if transferred >= LAN_UPLOAD_CHUNK_BYTES as u64 {
                    mid_cancel_cb.store(true, Ordering::SeqCst);
                }
            },
        );
        slow_handle.abort();

        assert!(
            matches!(cancel_res, Err(AppError::Cancelled)),
            "mid-transfer cancellation must return AppError::Cancelled, got: {cancel_res:?}"
        );
        assert!(
            slow_state.uploaded_files.lock().unwrap().is_empty(),
            "cancelled upload must not complete on server"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn pair_disconnect_and_sync_playlist_to_lan_player_with_404_upload_fallback() {
        let state = MockLanServerState::new("1357");
        let (port, handle) = spawn_mock_lan_server(state.clone()).await;

        let tmp = TempDir::new().unwrap();
        let album_dir = tmp.path().join("Miles Davis - Kind of Blue");
        std::fs::create_dir_all(&album_dir).unwrap();
        let track_path = album_dir.join("01 - So What.flac");
        std::fs::write(&track_path, vec![0xABu8; 70 * 1024]).unwrap();

        let db = Database::new_in_memory().unwrap();
        let album = LocalAlbum {
            id: "alb-local-1".to_string(),
            title: "Kind of Blue".to_string(),
            artist: "Miles Davis".to_string(),
            format_badge: "FLAC · 24-bit / 96 kHz".to_string(),
            sample_rate: 96_000,
            bit_depth: 24,
            cover_path: None,
            cover_updated_at: 0,
            folder_path: album_dir.to_string_lossy().into_owned(),
            track_count: 1,
            total_duration_secs: 562.0,
            is_favorite: false,
            added_at: 100,
            ..Default::default()
        };
        db.upsert_local_album(&album).unwrap();
        db.replace_album_tracks(
            &album.id,
            &[LocalTrack {
                id: "trk-local-1".to_string(),
                album_id: album.id.clone(),
                disc_no: 1,
                track_no: 1,
                title: "So What".to_string(),
                artist: "Miles Davis".to_string(),
                file_path: track_path.to_string_lossy().into_owned(),
                cue_path: None,
                start_secs: 0.0,
                end_secs: None,
                duration_secs: 562.0,
                format: "FLAC".to_string(),
                sample_rate: 96_000,
                bit_depth: 24,
                channels: 2,
                bitrate_kbps: 2800,
                is_favorite: false,
                cover_path: None,
                ..Default::default()
            }],
        )
        .unwrap();

        let pl = db.create_playlist("深夜爵士").unwrap();
        db.add_to_playlist(&pl.id, "trk-local-1").unwrap();

        let library = LibraryService::with_covers_dir(db.clone(), tmp.path().join("covers"));
        let audio = Arc::new(AudioService::new(db.clone()));
        let dap = DapService::with_cache_dir(db.clone(), library, audio, tmp.path().join("cache"));

        // Pair with wrong PIN -> LanPinRequired
        let bad_pair = dap.pair_lan_device(LanPairRequest {
            ip: "127.0.0.1".to_string(),
            port: Some(port),
            pin: "9999".to_string(),
            device_name: None,
        });
        assert!(matches!(bad_pair, Err(AppError::LanPinRequired(_))));

        // Pair with valid PIN
        let snap = dap
            .pair_lan_device(LanPairRequest {
                ip: "127.0.0.1".to_string(),
                port: Some(port),
                pin: "1357".to_string(),
                device_name: None,
            })
            .expect("pair_lan_device should succeed");
        let dev = snap.device.expect("paired device should be active");
        assert_eq!(dev.transport, DapTransport::LanWifi);
        assert_eq!(dev.device_id, "lan::fiio-m21-wifi");

        // Sync playlist to paired wireless DAP (server returns 404 on /api/playlists/sync -> PUT /api/upload fallback, no double Music/)
        let sync_res = dap
            .sync_playlist_to_player(&pl.id, Some(&dev.device_id))
            .expect("sync_playlist_to_player should succeed");
        assert_eq!(sync_res.files_copied, 2); // 1 audio track + 1 .m3u8 playlist

        let uploaded = state.uploaded_files.lock().unwrap();
        assert_eq!(uploaded.len(), 2);
        let m3u_entry = uploaded
            .iter()
            .find(|(rel, _, _)| rel.ends_with(".m3u8"))
            .expect("uploaded playlist .m3u8 must exist");
        let m3u_rel = urlencoding::decode(&m3u_entry.0).unwrap().into_owned();
        assert_eq!(m3u_rel, "Playlists/深夜爵士.m3u8");
        let m3u_text = String::from_utf8(m3u_entry.2.clone()).unwrap();
        assert!(m3u_text.starts_with("#EXTM3U\n"));
        assert!(m3u_text.contains("#PLAYLIST:深夜爵士\n"));
        assert!(m3u_text.contains("../Miles Davis - Kind of Blue/01 - So What.flac\n"));
        drop(uploaded);

        // Disconnect wireless DAP removes it cleanly (safe even if a physical USB DAP is attached)
        let after_disc = dap
            .disconnect_lan_device(&dev.device_id)
            .expect("disconnect_lan_device should succeed");
        assert!(
            after_disc
                .device
                .as_ref()
                .is_none_or(|d| d.device_id != dev.device_id)
        );
        assert!(
            !after_disc
                .available_devices
                .iter()
                .any(|d| d.device_id == dev.device_id)
        );
        assert!(load_saved_lan_endpoints(&db).is_empty());

        handle.abort();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn v9_post_diff_wire_exfat_sanitization_and_no_double_music_prefix() {
        // Pure helper assertions for exFAT sanitization and double-prefix avoidance
        assert_eq!(
            sanitize_exfat_rel_path(r#"Mahler: Sym 5/01? "Adagietto"*<1>|2.flac"#),
            "Mahler_ Sym 5/01_ _Adagietto___1__2.flac"
        );
        assert_eq!(
            resolve_lan_sync_root_dir("Music", Some("/storage/1234-5678/Music")),
            ""
        );
        assert_eq!(
            resolve_lan_sync_root_dir("Music/Classical", Some("/storage/1234-5678/Music")),
            "Classical"
        );
        assert_eq!(
            resolve_lan_sync_root_dir("Music", Some("/storage/1234-5678/HiRes")),
            ""
        );
        assert_eq!(
            resolve_lan_sync_root_dir("DSD", Some("/storage/1234-5678/Music")),
            "DSD"
        );
        assert_eq!(resolve_lan_sync_root_dir("Music", None), "Music");

        let state = MockLanServerState::new("4242");
        state
            .existing_rel_paths
            .lock()
            .unwrap()
            .insert("Mahler_ Symphony No. 5/01_ Part I_.flac".to_string());
        let (port, handle) = spawn_mock_lan_server(state.clone()).await;

        let tmp = TempDir::new().unwrap();
        let f1 = tmp.path().join("track1.flac");
        let f2 = tmp.path().join("track2.flac");
        std::fs::write(&f1, b"11111").unwrap();
        std::fs::write(&f2, b"22222222").unwrap();

        let ep = SavedLanEndpoint {
            device_id: "lan::fiio-m21-wifi".to_string(),
            device_name: "FiiO M21 Wireless".to_string(),
            last_ip: "127.0.0.1".to_string(),
            port,
            pin: "4242".to_string(),
            paired_at: Utc::now().timestamp(),
        };

        let items = vec![
            SyncFileItem {
                src_path: f1.clone(),
                rel_path: "01: Part I?.flac".to_string(),
                size_bytes: 5,
            },
            SyncFileItem {
                src_path: f2.clone(),
                rel_path: "02: Part II*.flac".to_string(),
                size_bytes: 8,
            },
        ];

        let (needed, skipped) = diff_lan_files_async(&ep, "Mahler: Symphony No. 5", &items)
            .await
            .expect("Android v4 POST /api/diff should succeed");
        assert_eq!(skipped, 1);
        assert_eq!(needed.len(), 1);
        assert_eq!(needed[0].rel_path, "02: Part II*.flac");

        // Verify exact Android wire request body: {"albums": [], "files": [{"rel": ..., "size": ...}]}
        let captured = state
            .last_diff_request
            .lock()
            .unwrap()
            .clone()
            .expect("mock must capture POST /api/diff body");
        assert_eq!(captured["albums"], serde_json::json!([]));
        assert_eq!(
            captured["files"],
            serde_json::json!([
                { "rel": "Mahler_ Symphony No. 5/01_ Part I_.flac", "size": 5 },
                { "rel": "Mahler_ Symphony No. 5/02_ Part II_.flac", "size": 8 }
            ])
        );

        // Full DapService::sync_to_player test verifying NO double `Music/` prefix when targetDir is `/storage/emulated/0/Music`
        let album_dir = tmp.path().join("Bill Evans - Waltz for Debby");
        std::fs::create_dir_all(&album_dir).unwrap();
        let audio_path = album_dir.join("01 - My Foolish Heart.flac");
        std::fs::write(&audio_path, b"fLaC_payload_bytes").unwrap();

        let db = Database::new_in_memory().unwrap();
        let library = LibraryService::with_covers_dir(db.clone(), tmp.path().join("covers"));
        let audio = Arc::new(AudioService::new(db.clone()));
        let dap = DapService::with_cache_dir(db.clone(), library, audio, tmp.path().join("cache"));

        let snap = dap
            .pair_lan_device(LanPairRequest {
                ip: "127.0.0.1".to_string(),
                port: Some(port),
                pin: "4242".to_string(),
                device_name: None,
            })
            .expect("pair LAN DAP");
        let dev = snap.device.unwrap();

        let sync_res = dap
            .sync_to_player(DapSyncRequest {
                device_id: Some(dev.device_id.clone()),
                storage_id: None,
                target_root_dir: Some("Music".to_string()),
                local_album_id: None,
                local_track_ids: None,
                download_task_id: None,
                local_paths: Some(vec![album_dir.to_string_lossy().into_owned()]),
                dest_subfolder_name: None,
                overwrite_existing: false,
            })
            .expect("LAN album sync should succeed without double Music/ prefix");
        assert_eq!(sync_res.files_copied, 1);

        let uploaded = state.uploaded_files.lock().unwrap();
        assert_eq!(uploaded.len(), 1);
        let decoded_rel = urlencoding::decode(&uploaded[0].0).unwrap().into_owned();
        assert_eq!(
            decoded_rel,
            "Bill Evans - Waltz for Debby/01 - My Foolish Heart.flac"
        );
        assert!(
            !decoded_rel.starts_with("Music/"),
            "must never double-prepend Music/ when remote targetDir already points to Music root"
        );
        handle.abort();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn v9_get_album_lazy_tracks_raw_ids_and_direct_stream_local_track() {
        // Roundtrip encode/decode checks
        let enc_alb = encode_lan_album_object_id("raw-alb-99", "Jazz/Miles Davis - Sketches");
        assert_eq!(enc_alb, "lan_album::raw-alb-99::Jazz/Miles Davis - Sketches");
        assert_eq!(
            decode_lan_album_object_id(&enc_alb),
            Some((
                "raw-alb-99".to_string(),
                "Jazz/Miles Davis - Sketches".to_string()
            ))
        );
        let enc_trk = encode_lan_track_object_id("raw-trk-77", "Jazz/01 Concierto.flac");
        assert_eq!(enc_trk, "lan_track::raw-trk-77::Jazz/01 Concierto.flac");
        assert_eq!(
            decode_lan_track_object_id(&enc_trk),
            Some((
                "raw-trk-77".to_string(),
                "Jazz/01 Concierto.flac".to_string()
            ))
        );

        let mut state = MockLanServerState::new("3690");
        // Lightweight Android v4 /api/library response with empty tracks!
        state.library_json = r#"{
            "ok": true,
            "protocolVersion": 4,
            "targetDir": "/storage/emulated/0/Music",
            "albumCount": 1,
            "trackCount": 2,
            "albums": [
                {
                    "id": "android-alb-uuid-1",
                    "title": "Blue Train",
                    "artist": "John Coltrane",
                    "folderName": "John Coltrane - Blue Train",
                    "relativeDir": "John Coltrane - Blue Train",
                    "relativePath": "John Coltrane - Blue Train",
                    "folderPath": "/storage/emulated/0/Music/John Coltrane - Blue Train",
                    "formatSpec": "FLAC · 24-bit / 192 kHz",
                    "formatBadge": "FLAC 24/192",
                    "sampleRate": 192000,
                    "bitDepth": 24,
                    "trackCount": 2,
                    "totalBytes": 180000000,
                    "totalDurationSecs": 1200.0,
                    "hasCover": false
                }
            ]
        }"#
        .to_string();

        state.album_details.lock().unwrap().insert(
            "android-alb-uuid-1".to_string(),
            r#"{
                "ok": true,
                "album": {
                    "id": "android-alb-uuid-1",
                    "title": "Blue Train",
                    "artist": "John Coltrane",
                    "relativeDir": "John Coltrane - Blue Train",
                    "relativePath": "John Coltrane - Blue Train"
                },
                "tracks": [
                    {
                        "id": "android-trk-uuid-1",
                        "albumId": "android-alb-uuid-1",
                        "title": "Blue Train",
                        "artist": "John Coltrane",
                        "album": "Blue Train",
                        "discNo": 1,
                        "trackNo": 1,
                        "fileName": "01 Blue Train.flac",
                        "relativePath": "John Coltrane - Blue Train/01 Blue Train.flac",
                        "format": "FLAC",
                        "sampleRate": 192000,
                        "bitDepth": 24,
                        "channels": 2,
                        "bitrateKbps": 5400,
                        "durationSecs": 643.0,
                        "sizeBytes": 100000000
                    },
                    {
                        "id": "android-trk-uuid-2",
                        "albumId": "android-alb-uuid-1",
                        "title": "Moment's Notice",
                        "artist": "John Coltrane",
                        "album": "Blue Train",
                        "discNo": 1,
                        "trackNo": 2,
                        "fileName": "02 Moment's Notice.flac",
                        "relativePath": "John Coltrane - Blue Train/02 Moment's Notice.flac",
                        "format": "FLAC",
                        "sampleRate": 192000,
                        "bitDepth": 24,
                        "channels": 2,
                        "bitrateKbps": 5200,
                        "durationSecs": 557.0,
                        "sizeBytes": 80000000
                    }
                ]
            }"#
            .to_string(),
        );

        let (port, handle) = spawn_mock_lan_server(state).await;

        let tmp = TempDir::new().unwrap();
        let db = Database::new_in_memory().unwrap();
        let library = LibraryService::with_covers_dir(db.clone(), tmp.path().join("covers"));
        let audio = Arc::new(AudioService::new(db.clone()));
        let dap = DapService::with_cache_dir(db.clone(), library, audio, tmp.path().join("cache"));

        let snap = dap
            .pair_lan_device(LanPairRequest {
                ip: "127.0.0.1".to_string(),
                port: Some(port),
                pin: "3690".to_string(),
                device_name: None,
            })
            .expect("pair LAN DAP");
        let dev = snap.device.clone().unwrap();
        assert_eq!(snap.albums.len(), 1);
        assert!(snap.tracks.is_empty(), "summary response has lazy tracks");
        assert_eq!(snap.total_tracks, 2);

        let alb = &snap.albums[0];
        assert_eq!(
            decode_lan_album_object_id(&alb.folder_object_id),
            Some((
                "android-alb-uuid-1".to_string(),
                "John Coltrane - Blue Train".to_string()
            ))
        );

        // Lazily hydrate tracks via DapService::load_lan_album_tracks
        let hydrated = dap
            .load_lan_album_tracks(&dev.device_id, &alb.id)
            .expect("load_lan_album_tracks should succeed");
        assert_eq!(hydrated.len(), 2);
        assert_eq!(hydrated[0].title, "Blue Train");
        assert_eq!(hydrated[0].sample_rate, 192_000);
        assert_eq!(hydrated[0].bit_depth, 24);
        assert_eq!(
            hydrated[0].object_id,
            "lan_track::android-trk-uuid-1::John Coltrane - Blue Train/01 Blue Train.flac"
        );
        assert_eq!(
            hydrated[1].object_id,
            "lan_track::android-trk-uuid-2::John Coltrane - Blue Train/02 Moment's Notice.flac"
        );

        // Verify live snapshot and SQLite cache both hold the merged tracks
        let live_snap = dap.get_snapshot().expect("snapshot after lazy load");
        assert_eq!(live_snap.tracks.len(), 2);
        let cached_snap = db
            .load_dap_snapshot_cache(&dev.device_id)
            .unwrap()
            .expect("SQLite snapshot cache must be updated");
        assert_eq!(cached_snap.tracks.len(), 2);

        // Verify LocalTrack constructed for LAN playback uses direct HTTP 206 streaming URL
        let local_stream_track = dap.build_lazy_local_track(&dev, &hydrated[0], None);
        assert_eq!(
            local_stream_track.id,
            format!("dap::{}::{}", dev.device_id, hydrated[0].object_id)
        );
        assert_eq!(
            local_stream_track.file_path,
            format!("http://127.0.0.1:{port}/api/stream?trackId=android-trk-uuid-1&pin=3690")
        );

        handle.abort();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn v9_get_cover_magic_validation_and_atomic_cache_write() {
        let state = MockLanServerState::new("8080");
        let jpeg_bytes: Vec<u8> = {
            let mut b = vec![0xFF, 0xD8, 0xFF, 0xE0];
            b.extend_from_slice(&[0x11u8; 64]);
            b
        };
        let png_bytes: Vec<u8> = {
            let mut b = vec![0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A];
            b.extend_from_slice(&[0x22u8; 64]);
            b
        };
        let webp_bytes: Vec<u8> = {
            let mut b = Vec::new();
            b.extend_from_slice(b"RIFF");
            b.extend_from_slice(&40u32.to_le_bytes());
            b.extend_from_slice(b"WEBP");
            b.extend_from_slice(&[0x33u8; 40]);
            b
        };
        {
            let mut map = state.cover_bytes.lock().unwrap();
            map.insert(
                "alb jpg/1".to_string(),
                (jpeg_bytes.clone(), "image/jpeg".to_string()),
            );
            map.insert(
                "alb-png".to_string(),
                (png_bytes.clone(), "image/png".to_string()),
            );
            map.insert(
                "alb-webp".to_string(),
                (webp_bytes.clone(), "image/webp".to_string()),
            );
            map.insert(
                "alb-invalid".to_string(),
                (b"<html>not an image payload!</html>".to_vec(), "text/html".to_string()),
            );
        }

        let (port, handle) = spawn_mock_lan_server(state).await;
        let ep = SavedLanEndpoint {
            device_id: "lan::fiio-m21-wifi".to_string(),
            device_name: "FiiO M21 Wireless".to_string(),
            last_ip: "127.0.0.1".to_string(),
            port,
            pin: "8080".to_string(),
            paired_at: Utc::now().timestamp(),
        };

        let tmp = TempDir::new().unwrap();
        let covers_dir = tmp.path().join("dap_covers");

        // JPEG (auto-appended .jpg extension from magic bytes, URL-encoded albumId)
        let jpg_saved = download_lan_album_cover(&ep, "8080", "alb jpg/1", &covers_dir.join("lan_a1"))
            .expect("jpeg cover download should succeed")
            .expect("jpeg path returned");
        assert_eq!(jpg_saved.extension().and_then(|e| e.to_str()), Some("jpg"));
        assert_eq!(std::fs::read(&jpg_saved).unwrap(), jpeg_bytes);

        // PNG
        let png_saved = download_lan_album_cover(&ep, "8080", "alb-png", &covers_dir.join("lan_a2"))
            .expect("png cover download should succeed")
            .expect("png path returned");
        assert_eq!(png_saved.extension().and_then(|e| e.to_str()), Some("png"));
        assert_eq!(std::fs::read(&png_saved).unwrap(), png_bytes);

        // WebP
        let webp_saved =
            download_lan_album_cover(&ep, "8080", "alb-webp", &covers_dir.join("lan_a3"))
                .expect("webp cover download should succeed")
                .expect("webp path returned");
        assert_eq!(webp_saved.extension().and_then(|e| e.to_str()), Some("webp"));
        assert_eq!(std::fs::read(&webp_saved).unwrap(), webp_bytes);

        // Missing 404 -> Ok(None)
        let missing =
            download_lan_album_cover(&ep, "8080", "alb-missing", &covers_dir.join("lan_a4"))
                .expect("404 cover must return Ok(None)");
        assert!(missing.is_none());

        // Invalid magic bytes -> rejected cleanly
        let invalid =
            download_lan_album_cover(&ep, "8080", "alb-invalid", &covers_dir.join("lan_a5"));
        assert!(matches!(invalid, Err(AppError::Parse(_))));

        handle.abort();
    }

    #[test]
    fn v9_build_lan_stream_url_format_and_encoding() {
        let ep_v4 = SavedLanEndpoint {
            device_id: "lan::fiio-m21".to_string(),
            device_name: "FiiO M21".to_string(),
            last_ip: "192.168.1.50".to_string(),
            port: 28920,
            pin: "1234".to_string(),
            paired_at: 0,
        };
        assert_eq!(
            build_lan_stream_url(&ep_v4, "5678", "trk-01"),
            "http://192.168.1.50:28920/api/stream?trackId=trk-01&pin=5678"
        );
        // Empty explicit pin falls back to endpoint.pin, special chars URL-encoded
        assert_eq!(
            build_lan_stream_url(&ep_v4, "", "alb/01 富士山下&a=1"),
            "http://192.168.1.50:28920/api/stream?trackId=alb%2F01%20%E5%AF%8C%E5%A3%AB%E5%B1%B1%E4%B8%8B%26a%3D1&pin=1234"
        );

        let ep_v6 = SavedLanEndpoint {
            last_ip: "::1".to_string(),
            ..ep_v4
        };
        assert_eq!(
            build_lan_stream_url(&ep_v6, "9012", "id+1"),
            "http://[::1]:28920/api/stream?trackId=id%2B1&pin=9012"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn v9_native_playlists_sync_and_bidirectional_favorites_sync() {
        let mut state = MockLanServerState::new("2468");
        state.playlists_sync_enabled = true;
        state.favorites_sync_enabled = true;
        state.favorites_response_json = serde_json::json!({
            "ok": true,
            "addedTracks": 1,
            "addedAlbums": 0,
            "tracks": [
                {
                    "id": "rem-1",
                    "relativePath": "Miles Davis - Kind of Blue/01 - So What.flac",
                    "title": "So What",
                    "artist": "Miles Davis",
                    "album": "Kind of Blue"
                },
                {
                    "id": "rem-2",
                    "relativePath": "Miles Davis - Kind of Blue/02 - Freddie Freeloader.flac",
                    "title": "Freddie Freeloader",
                    "artist": "Miles Davis",
                    "album": "Kind of Blue"
                },
                {
                    "id": "rem-3",
                    "relativePath": "DifferentDir/unmatched_name.flac",
                    "title": "Blue in Green",
                    "artist": "Miles Davis",
                    "album": "Kind of Blue"
                }
            ],
            "albums": [
                {
                    "id": "rem-alb-1",
                    "relativeDir": "Miles Davis - Kind of Blue",
                    "relativePath": "Miles Davis - Kind of Blue",
                    "folderName": "Miles Davis - Kind of Blue",
                    "title": "Kind of Blue",
                    "artist": "Miles Davis"
                }
            ]
        })
        .to_string();

        let (port, handle) = spawn_mock_lan_server(state.clone()).await;

        let tmp = TempDir::new().unwrap();
        let album_dir = tmp.path().join("Miles Davis - Kind of Blue");
        std::fs::create_dir_all(&album_dir).unwrap();
        let t1_path = album_dir.join("01 - So What.flac");
        let t2_path = album_dir.join("02 - Freddie Freeloader.flac");
        let t3_path = album_dir.join("03 - Blue in Green.flac");
        std::fs::write(&t1_path, vec![0xAAu8; 4096]).unwrap();
        std::fs::write(&t2_path, vec![0xBBu8; 4096]).unwrap();
        std::fs::write(&t3_path, vec![0xCCu8; 4096]).unwrap();

        let db = Database::new_in_memory().unwrap();
        let album = LocalAlbum {
            id: "alb-kob".to_string(),
            title: "Kind of Blue".to_string(),
            artist: "Miles Davis".to_string(),
            format_badge: "FLAC 24/96".to_string(),
            sample_rate: 96_000,
            bit_depth: 24,
            cover_path: None,
            cover_updated_at: 0,
            folder_path: album_dir.to_string_lossy().into_owned(),
            track_count: 3,
            total_duration_secs: 1500.0,
            is_favorite: false,
            added_at: 100,
            ..Default::default()
        };
        db.upsert_local_album(&album).unwrap();
        db.replace_album_tracks(
            &album.id,
            &[
                LocalTrack {
                    id: "loc-t1".to_string(),
                    album_id: album.id.clone(),
                    disc_no: 1,
                    track_no: 1,
                    title: "So What".to_string(),
                    artist: "Miles Davis".to_string(),
                    file_path: t1_path.to_string_lossy().into_owned(),
                    cue_path: None,
                    start_secs: 0.0,
                    end_secs: None,
                    duration_secs: 562.0,
                    format: "FLAC".to_string(),
                    sample_rate: 96_000,
                    bit_depth: 24,
                    channels: 2,
                    bitrate_kbps: 2800,
                    is_favorite: true, // Already favorited on PC
                    cover_path: None,
                    ..Default::default()
                },
                LocalTrack {
                    id: "loc-t2".to_string(),
                    album_id: album.id.clone(),
                    disc_no: 1,
                    track_no: 2,
                    title: "Freddie Freeloader".to_string(),
                    artist: "Miles Davis".to_string(),
                    file_path: t2_path.to_string_lossy().into_owned(),
                    cue_path: None,
                    start_secs: 0.0,
                    end_secs: None,
                    duration_secs: 586.0,
                    format: "FLAC".to_string(),
                    sample_rate: 96_000,
                    bit_depth: 24,
                    channels: 2,
                    bitrate_kbps: 2800,
                    is_favorite: false, // Will be pulled by relative path
                    cover_path: None,
                    ..Default::default()
                },
                LocalTrack {
                    id: "loc-t3".to_string(),
                    album_id: album.id.clone(),
                    disc_no: 1,
                    track_no: 3,
                    title: "Blue in Green".to_string(),
                    artist: "Miles Davis".to_string(),
                    file_path: t3_path.to_string_lossy().into_owned(),
                    cue_path: None,
                    start_secs: 0.0,
                    end_secs: None,
                    duration_secs: 327.0,
                    format: "FLAC".to_string(),
                    sample_rate: 96_000,
                    bit_depth: 24,
                    channels: 2,
                    bitrate_kbps: 2800,
                    is_favorite: false, // Will be pulled by (title, artist, album) fallback
                    cover_path: None,
                    ..Default::default()
                },
            ],
        )
        .unwrap();

        let pl = db.create_playlist("夜间爵士精选").unwrap();
        db.add_to_playlist(&pl.id, "loc-t1").unwrap();
        db.add_to_playlist(&pl.id, "loc-t2").unwrap();

        let library = LibraryService::with_covers_dir(db.clone(), tmp.path().join("covers"));
        let audio = Arc::new(AudioService::new(db.clone()));
        let dap = DapService::with_cache_dir(db.clone(), library, audio, tmp.path().join("cache"));

        let snap = dap
            .pair_lan_device(LanPairRequest {
                ip: "127.0.0.1".to_string(),
                port: Some(port),
                pin: "2468".to_string(),
                device_name: None,
            })
            .expect("pair LAN DAP");
        let dev = snap.device.unwrap();

        // 1. Native POST /api/playlists/sync
        let pl_sync = dap
            .sync_playlist_to_player(&pl.id, Some(&dev.device_id))
            .expect("native playlist sync should succeed");
        assert_eq!(pl_sync.files_copied, 3); // 2 audio tracks + 1 native playlist

        let received_pls = state.received_playlists_sync.lock().unwrap();
        assert_eq!(received_pls.len(), 1);
        let pl_json = &received_pls[0];
        assert_eq!(pl_json["name"], "夜间爵士精选");
        assert_eq!(pl_json["replace"], true);
        assert!(pl_json["m3u8"].as_str().unwrap().contains("#PLAYLIST:夜间爵士精选\n"));
        assert_eq!(
            pl_json["tracks"],
            serde_json::json!([
                {
                    "rel": "Miles Davis - Kind of Blue/01 - So What.flac",
                    "title": "So What",
                    "artist": "Miles Davis",
                    "album": "Kind of Blue",
                    "track_no": 1
                },
                {
                    "rel": "Miles Davis - Kind of Blue/02 - Freddie Freeloader.flac",
                    "title": "Freddie Freeloader",
                    "artist": "Miles Davis",
                    "album": "Kind of Blue",
                    "track_no": 2
                }
            ])
        );
        drop(received_pls);

        // Verify NO redundant .m3u8 file upload occurred when native POST /api/playlists/sync succeeded
        assert!(
            !state
                .uploaded_files
                .lock()
                .unwrap()
                .iter()
                .any(|(rel, _, _)| rel.ends_with(".m3u8"))
        );

        // 2. Bidirectional POST /api/favorites/sync
        let fav_res = dap
            .sync_favorites_with_player(Some(&dev.device_id))
            .expect("favorites sync should succeed");
        assert_eq!(fav_res.device_name, "FiiO M21 Wireless");
        assert_eq!(fav_res.pushed_count, 1);
        assert_eq!(fav_res.pulled_count, 2);
        assert_eq!(fav_res.matched_local_count, 3);
        assert_eq!(fav_res.total_remote_count, 3);

        let sent_favs = state.received_favorites_sync.lock().unwrap();
        assert_eq!(sent_favs.len(), 1);
        assert_eq!(sent_favs[0]["tracks"].as_array().unwrap().len(), 1);
        assert_eq!(
            sent_favs[0]["tracks"][0]["relativePath"],
            "Miles Davis - Kind of Blue/01 - So What.flac"
        );
        drop(sent_favs);

        // Verify SQLite now has all 3 local tracks + album marked favorite
        let favs_after = db.list_favorite_tracks().unwrap();
        assert_eq!(favs_after.len(), 3);
        assert!(favs_after.iter().any(|t| t.id == "loc-t1"));
        assert!(favs_after.iter().any(|t| t.id == "loc-t2"));
        assert!(favs_after.iter().any(|t| t.id == "loc-t3"));
        assert!(db.get_local_album("alb-kob").unwrap().unwrap().is_favorite);
        handle.abort();

        // 3. Graceful 404 fallback on POST /api/favorites/sync for older Android builds
        let legacy_state = MockLanServerState::new("2468");
        let (port2, handle2) = spawn_mock_lan_server(legacy_state).await;
        let ep_legacy = SavedLanEndpoint {
            device_id: dev.device_id.clone(),
            device_name: dev.name.clone(),
            last_ip: "127.0.0.1".to_string(),
            port: port2,
            pin: "2468".to_string(),
            paired_at: Utc::now().timestamp(),
        };
        upsert_saved_lan_endpoint(&db, ep_legacy).unwrap();

        let fallback_res = dap
            .sync_favorites_with_player(Some(&dev.device_id))
            .expect("404 /api/favorites/sync must degrade gracefully without error");
        assert_eq!(fallback_res.pushed_count, 0);
        assert_eq!(fallback_res.pulled_count, 0);
        assert!(!fallback_res.note.is_empty());
        handle2.abort();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn v10_fetch_now_playing_and_push_handoff_over_mock_server() {
        let mut state = MockLanServerState::new("6789");
        state.handoff_enabled = true;
        state.now_playing_json = serde_json::json!({
            "ok": true,
            "isPlaying": true,
            "positionSecs": 42.5,
            "loopMode": "list",
            "deviceName": "FiiO M21 Wireless",
            "currentTrack": {
                "id": "rem-trk-1",
                "title": "So What",
                "artist": "Miles Davis",
                "album": "Kind of Blue",
                "trackNo": 1,
                "discNo": 1,
                "relativePath": "Miles Davis - Kind of Blue/01 - So What.flac",
                "format": "FLAC",
                "sampleRate": 96000,
                "bitDepth": 24,
                "channels": 2,
                "bitrateKbps": 2800,
                "durationSecs": 562.0,
                "streamUrl": "/api/stream?trackId=rem-trk-1"
            },
            "queue": [
                {
                    "id": "rem-trk-1",
                    "title": "So What",
                    "artist": "Miles Davis",
                    "album": "Kind of Blue",
                    "trackNo": 1,
                    "discNo": 1,
                    "relativePath": "Miles Davis - Kind of Blue/01 - So What.flac",
                    "format": "FLAC",
                    "sampleRate": 96000,
                    "bitDepth": 24,
                    "channels": 2,
                    "bitrateKbps": 2800,
                    "durationSecs": 562.0,
                    "streamUrl": "/api/stream?trackId=rem-trk-1"
                },
                {
                    "id": "rem-trk-2",
                    "title": "Freddie Freeloader",
                    "artist": "Miles Davis",
                    "album": "Kind of Blue",
                    "trackNo": 2,
                    "discNo": 1,
                    "relativePath": "Miles Davis - Kind of Blue/02 - Freddie Freeloader.flac",
                    "format": "FLAC",
                    "sampleRate": 96000,
                    "bitDepth": 24,
                    "channels": 2,
                    "bitrateKbps": 2750,
                    "durationSecs": 586.0,
                    "streamUrl": "/api/stream?trackId=rem-trk-2"
                }
            ]
        })
        .to_string();

        let (port, handle) = spawn_mock_lan_server(state.clone()).await;
        let ep = LanEndpoint {
            device_id: "lan::fiio-m21-wifi".to_string(),
            device_name: "FiiO M21 Wireless".to_string(),
            last_ip: "127.0.0.1".to_string(),
            port,
            pin: "6789".to_string(),
            paired_at: Utc::now().timestamp(),
        };

        // 401 on wrong X-HiRes-Pin for both GET /api/now-playing and POST /api/handoff
        let bad_now = fetch_lan_now_playing(&ep, "0000");
        assert!(
            matches!(bad_now, Err(AppError::LanPinRequired(_))),
            "expected LanPinRequired on 401 now-playing, got: {bad_now:?}"
        );

        let handoff_req = LanHandoffRequest {
            position_secs: 98.25,
            auto_play: true,
            loop_mode: "single".to_string(),
            source_base_url: Some("http://192.168.1.10:28930".to_string()),
            source_pin: Some("1122".to_string()),
            source_device_name: Some("HiResDesk PC".to_string()),
            current_track: Some(HandoffTrackDescriptor {
                id: "pc-trk-1".to_string(),
                title: "Blue in Green".to_string(),
                artist: "Miles Davis".to_string(),
                album: "Kind of Blue".to_string(),
                track_no: 3,
                disc_no: 1,
                relative_path: "Miles Davis - Kind of Blue/03 - Blue in Green.flac".to_string(),
                format: "FLAC".to_string(),
                sample_rate: 96_000,
                bit_depth: 24,
                channels: 2,
                bitrate_kbps: 2600,
                duration_secs: 327.0,
                stream_url: "/api/stream?trackId=pc-trk-1".to_string(),
            }),
            queue: vec![HandoffTrackDescriptor {
                id: "pc-trk-1".to_string(),
                title: "Blue in Green".to_string(),
                artist: "Miles Davis".to_string(),
                album: "Kind of Blue".to_string(),
                track_no: 3,
                disc_no: 1,
                relative_path: "Miles Davis - Kind of Blue/03 - Blue in Green.flac".to_string(),
                format: "FLAC".to_string(),
                sample_rate: 96_000,
                bit_depth: 24,
                channels: 2,
                bitrate_kbps: 2600,
                duration_secs: 327.0,
                stream_url: "/api/stream?trackId=pc-trk-1".to_string(),
            }],
        };

        let bad_push = push_lan_handoff(&ep, "0000", &handoff_req);
        assert!(
            matches!(bad_push, Err(AppError::LanPinRequired(_))),
            "expected LanPinRequired on 401 handoff push, got: {bad_push:?}"
        );

        // Valid GET /api/now-playing with X-HiRes-Pin header
        let snap = fetch_lan_now_playing(&ep, "6789").expect("GET /api/now-playing should succeed");
        assert_eq!(state.last_pin_header.lock().unwrap().as_deref(), Some("6789"));
        assert!(snap.ok);
        assert!(snap.is_playing);
        assert!((snap.position_secs - 42.5).abs() < 1e-6);
        assert_eq!(snap.loop_mode, "list");
        assert_eq!(snap.device_name, "FiiO M21 Wireless");
        assert_eq!(snap.queue.len(), 2);
        let cur = snap.current_track.expect("currentTrack must be present");
        assert_eq!(cur.id, "rem-trk-1");
        assert_eq!(cur.title, "So What");
        assert_eq!(cur.sample_rate, 96_000);

        // Valid POST /api/handoff with JSON payload & X-HiRes-Pin auth
        let push_val = push_lan_handoff(&ep, "6789", &handoff_req)
            .expect("POST /api/handoff should succeed");
        assert_eq!(push_val["ok"], serde_json::json!(true));
        assert_eq!(state.last_pin_header.lock().unwrap().as_deref(), Some("6789"));
        {
            let recorded = state.received_handoffs.lock().unwrap();
            assert_eq!(recorded.len(), 1);
            assert_eq!(recorded[0]["autoPlay"], serde_json::json!(true));
            assert_eq!(recorded[0]["loopMode"], serde_json::json!("single"));
            assert_eq!(
                recorded[0]["sourceBaseUrl"],
                serde_json::json!("http://192.168.1.10:28930")
            );
            assert_eq!(recorded[0]["sourcePin"], serde_json::json!("1122"));
            assert_eq!(
                recorded[0]["currentTrack"]["title"],
                serde_json::json!("Blue in Green")
            );
        }

        // Best-effort pause sends POST /api/pause first cleanly
        pause_lan_player_best_effort(&ep, "6789");
        assert_eq!(
            state.pause_calls.lock().unwrap().as_slice(),
            &["/api/pause".to_string()]
        );

        // Verify DapService handoff facade methods over paired LAN endpoint
        let tmp = TempDir::new().unwrap();
        let db = Database::new_in_memory().unwrap();
        let library = LibraryService::with_covers_dir(db.clone(), tmp.path().join("covers"));
        let audio = Arc::new(AudioService::new(db.clone()));
        let dap = DapService::with_cache_dir(db.clone(), library, audio, tmp.path().join("cache"));

        let paired_snap = dap
            .pair_lan_device(LanPairRequest {
                ip: "127.0.0.1".to_string(),
                port: Some(port),
                pin: "6789".to_string(),
                device_name: None,
            })
            .expect("pair LAN DAP for handoff test");
        let paired_dev = paired_snap.device.expect("paired LAN device");

        let (conn_ip, conn_port, conn_pin, conn_name) = dap
            .active_lan_connection_info(Some(&paired_dev.device_id))
            .expect("active_lan_connection_info should succeed");
        assert_eq!(conn_ip, "127.0.0.1");
        assert_eq!(conn_port, port);
        assert_eq!(conn_pin, "6789");
        assert_eq!(conn_name, "FiiO M21 Wireless");

        let svc_np = dap
            .get_player_now_playing(None)
            .expect("get_player_now_playing should succeed");
        assert_eq!(svc_np.device_name, "FiiO M21 Wireless");
        assert_eq!(svc_np.queue.len(), 2);

        let target_name = dap
            .push_handoff_to_player(None, &handoff_req)
            .expect("push_handoff_to_player should succeed");
        assert_eq!(target_name, "FiiO M21 Wireless");

        dap.pause_lan_player_best_effort(None);
        assert_eq!(state.pause_calls.lock().unwrap().len(), 2);
        handle.abort();

        // Older player returning 404 yields clear unsupported message and non-fatal pause
        let legacy_state = MockLanServerState::new("6789");
        let (legacy_port, legacy_handle) = spawn_mock_lan_server(legacy_state).await;
        let legacy_ep = LanEndpoint {
            port: legacy_port,
            ..ep
        };

        let legacy_np = fetch_lan_now_playing(&legacy_ep, "6789");
        match legacy_np {
            Err(AppError::Network(msg)) => {
                assert!(
                    msg.contains("当前播放器版本暂不支持播放接力"),
                    "unexpected 404 now-playing message: {msg}"
                );
            }
            other => panic!("expected unsupported network error, got: {other:?}"),
        }

        let legacy_push = push_lan_handoff(&legacy_ep, "6789", &handoff_req);
        match legacy_push {
            Err(AppError::Network(msg)) => {
                assert!(
                    msg.contains("当前播放器版本暂不支持播放接力"),
                    "unexpected 404 push message: {msg}"
                );
            }
            other => panic!("expected unsupported network error, got: {other:?}"),
        }

        // Non-fatal pause on 404 never panics
        pause_lan_player_best_effort(&legacy_ep, "6789");
        legacy_handle.abort();
    }

    #[test]
    fn v10_resolve_handoff_tracks_prefers_local_sqlite_and_falls_back_to_http_stream() {
        let tmp = TempDir::new().unwrap();
        let album_dir = tmp.path().join("Miles Davis - Kind of Blue");
        std::fs::create_dir_all(&album_dir).unwrap();

        // Real local FLAC file on disk
        let local_flac_path = album_dir.join("01 - So What.flac");
        let mut flac_stub = Vec::from(&b"fLaC"[..]);
        flac_stub.extend_from_slice(&[0x80, 0x00, 0x00, 34]);
        flac_stub.extend_from_slice(&[0u8; 34]);
        std::fs::write(&local_flac_path, &flac_stub).unwrap();

        // A stale DB path whose file does NOT exist on disk (must NOT be treated as local match!)
        let deleted_flac_path = album_dir.join("03 - Blue in Green.flac");

        let db = Database::new_in_memory().unwrap();
        let album = LocalAlbum {
            id: "alb-local-kob".to_string(),
            title: "Kind of Blue".to_string(),
            artist: "Miles Davis".to_string(),
            format_badge: "FLAC · 24-bit / 96 kHz".to_string(),
            sample_rate: 96_000,
            bit_depth: 24,
            cover_path: None,
            cover_updated_at: 0,
            folder_path: album_dir.to_string_lossy().into_owned(),
            track_count: 2,
            total_duration_secs: 889.0,
            is_favorite: false,
            added_at: 100,
            ..Default::default()
        };
        db.upsert_local_album(&album).unwrap();
        db.replace_album_tracks(
            &album.id,
            &[
                LocalTrack {
                    id: "loc-trk-1".to_string(),
                    album_id: album.id.clone(),
                    disc_no: 1,
                    track_no: 1,
                    title: "So What".to_string(),
                    artist: "Miles Davis".to_string(),
                    file_path: local_flac_path.to_string_lossy().into_owned(),
                    cue_path: None,
                    start_secs: 0.0,
                    end_secs: None,
                    duration_secs: 562.0,
                    format: "FLAC".to_string(),
                    sample_rate: 96_000,
                    bit_depth: 24,
                    channels: 2,
                    bitrate_kbps: 2800,
                    is_favorite: false,
                    cover_path: None,
                    ..Default::default()
                },
                LocalTrack {
                    id: "loc-trk-deleted".to_string(),
                    album_id: album.id.clone(),
                    disc_no: 1,
                    track_no: 3,
                    title: "Blue in Green".to_string(),
                    artist: "Miles Davis".to_string(),
                    file_path: deleted_flac_path.to_string_lossy().into_owned(),
                    cue_path: None,
                    start_secs: 0.0,
                    end_secs: None,
                    duration_secs: 327.0,
                    format: "FLAC".to_string(),
                    sample_rate: 96_000,
                    bit_depth: 24,
                    channels: 2,
                    bitrate_kbps: 2600,
                    is_favorite: false,
                    cover_path: None,
                    ..Default::default()
                },
            ],
        )
        .unwrap();

        let desc_local = HandoffTrackDescriptor {
            id: "dap-trk-1".to_string(),
            title: "So What".to_string(),
            artist: "Miles Davis".to_string(),
            album: "Kind of Blue".to_string(),
            track_no: 1,
            disc_no: 1,
            relative_path: "Music/Miles Davis - Kind of Blue/01 - So What.flac".to_string(),
            format: "FLAC".to_string(),
            sample_rate: 96_000,
            bit_depth: 24,
            channels: 2,
            bitrate_kbps: 2800,
            duration_secs: 562.0,
            stream_url: String::new(),
        };
        let desc_missing = HandoffTrackDescriptor {
            id: "dap-trk-2".to_string(),
            title: "Freddie Freeloader".to_string(),
            artist: "Miles Davis".to_string(),
            album: "Kind of Blue".to_string(),
            track_no: 2,
            disc_no: 1,
            relative_path: "Music/Miles Davis - Kind of Blue/02 - Freddie Freeloader.flac"
                .to_string(),
            format: "FLAC".to_string(),
            sample_rate: 96_000,
            bit_depth: 24,
            channels: 2,
            bitrate_kbps: 2750,
            duration_secs: 586.0,
            stream_url: String::new(),
        };
        let desc_deleted_local = HandoffTrackDescriptor {
            id: "dap-trk-3".to_string(),
            title: "Blue in Green".to_string(),
            artist: "Miles Davis".to_string(),
            album: "Kind of Blue".to_string(),
            track_no: 3,
            disc_no: 1,
            relative_path: "Music/Miles Davis - Kind of Blue/03 - Blue in Green.flac".to_string(),
            format: "FLAC".to_string(),
            sample_rate: 96_000,
            bit_depth: 24,
            channels: 2,
            bitrate_kbps: 2600,
            duration_secs: 327.0,
            stream_url: String::new(),
        };

        // Case 1: current track matches real local file on disk; missing & deleted-disk tracks fall back to HTTP stream
        let req_local_current = LanHandoffRequest {
            position_secs: 35.0,
            auto_play: true,
            loop_mode: "list".to_string(),
            source_base_url: None,
            source_pin: Some("4829".to_string()),
            source_device_name: Some("FiiO M21".to_string()),
            current_track: Some(desc_local.clone()),
            queue: vec![
                desc_local.clone(),
                desc_missing.clone(),
                desc_deleted_local.clone(),
            ],
        };

        let (resolved, start_idx, matched_local) =
            crate::dap::resolve_handoff_queue_tracks(&db, &req_local_current, Some("192.168.1.88"))
                .expect("resolve_handoff_queue_tracks should succeed");
        assert_eq!(resolved.len(), 3);
        assert_eq!(start_idx, 0);
        assert!(matched_local, "existing local FLAC must match locally");
        assert_eq!(resolved[0].id, "loc-trk-1");
        assert_eq!(
            resolved[0].file_path,
            local_flac_path.to_string_lossy().as_ref()
        );

        assert_eq!(resolved[1].id, "dap::handoff::dap-trk-2");
        assert_eq!(resolved[1].album_id, "dap::handoff::album::Kind of Blue");
        assert_eq!(
            resolved[1].file_path,
            "http://192.168.1.88:28920/api/stream?trackId=dap-trk-2&pin=4829"
        );
        assert_eq!(resolved[1].sample_rate, 96_000);
        assert_eq!(resolved[1].bit_depth, 24);
        assert_eq!(resolved[1].bitrate_kbps, 2750);

        // Stale DB row without disk file must also fall back to wireless HTTP stream
        assert_eq!(resolved[2].id, "dap::handoff::dap-trk-3");
        assert_eq!(
            resolved[2].file_path,
            "http://192.168.1.88:28920/api/stream?trackId=dap-trk-3&pin=4829"
        );

        // Case 2: current track is missing locally -> matched_local == false, start_index == 1
        let req_remote_current = LanHandoffRequest {
            current_track: Some(desc_missing.clone()),
            ..req_local_current.clone()
        };
        let (resolved2, start_idx2, matched_local2) =
            crate::dap::resolve_handoff_queue_tracks(&db, &req_remote_current, Some("192.168.1.88"))
                .expect("remote current track resolution should succeed");
        assert_eq!(resolved2.len(), 3);
        assert_eq!(start_idx2, 1);
        assert!(!matched_local2);
        assert_eq!(resolved2[1].id, "dap::handoff::dap-trk-2");

        // Case 3: absolute stream_url appends &pin when absent and preserves existing pin
        let req_abs_url = LanHandoffRequest {
            position_secs: 0.0,
            auto_play: true,
            loop_mode: "list".to_string(),
            source_base_url: None,
            source_pin: Some("4829".to_string()),
            source_device_name: None,
            current_track: Some(HandoffTrackDescriptor {
                id: "abs-1".to_string(),
                title: "All Blues".to_string(),
                artist: "Miles Davis".to_string(),
                album: "Kind of Blue".to_string(),
                track_no: 4,
                disc_no: 1,
                stream_url: "http://10.0.0.5:28920/api/stream?trackId=abs-1".to_string(),
                ..Default::default()
            }),
            queue: Vec::new(),
        };
        let (resolved3, start_idx3, matched_local3) =
            crate::dap::resolve_handoff_queue_tracks(&db, &req_abs_url, None)
                .expect("absolute stream_url fallback should succeed");
        assert_eq!(resolved3.len(), 1);
        assert_eq!(start_idx3, 0);
        assert!(!matched_local3);
        assert_eq!(
            resolved3[0].file_path,
            "http://10.0.0.5:28920/api/stream?trackId=abs-1&pin=4829"
        );

        // Case 4: empty queue and no current_track returns InvalidInput
        let empty_req = LanHandoffRequest::default();
        let empty_err = crate::dap::resolve_handoff_queue_tracks(&db, &empty_req, None);
        assert!(matches!(empty_err, Err(AppError::InvalidInput(_))));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn v11_send_lan_transport_command_and_authenticated_cover_url_resolution() {
        let mut state = MockLanServerState::new("4829");
        state.handoff_enabled = true;
        state.transport_enabled = true;
        state.now_playing_json = serde_json::json!({
            "ok": true,
            "isPlaying": true,
            "positionSecs": 18.0,
            "loopMode": "list",
            "deviceName": "FiiO M21 Wireless",
            "queueIndex": 0,
            "durationSecs": 562.0,
            "outputDevice": "USB-DAC · FiiO K9 Pro ESS",
            "bitPerfect": true,
            "signalSummary": "FLAC · 24-bit / 96 kHz · Bit-Perfect",
            "coverUrl": "/api/cover?albumId=alb-kob-96",
            "volumeScalar": 1.0,
            "volumeLockedBitPerfect": true,
            "currentTrack": {
                "id": "rem-trk-1",
                "title": "So What",
                "artist": "Miles Davis",
                "album": "Kind of Blue",
                "trackNo": 1,
                "discNo": 1,
                "relativePath": "Miles Davis - Kind of Blue/01 - So What.flac",
                "format": "FLAC",
                "sampleRate": 96000,
                "bitDepth": 24,
                "channels": 2,
                "bitrateKbps": 2800,
                "durationSecs": 562.0,
                "streamUrl": "/api/stream?trackId=rem-trk-1"
            },
            "queue": [
                {
                    "id": "rem-trk-1",
                    "title": "So What",
                    "artist": "Miles Davis",
                    "album": "Kind of Blue",
                    "trackNo": 1,
                    "discNo": 1,
                    "relativePath": "Miles Davis - Kind of Blue/01 - So What.flac",
                    "format": "FLAC",
                    "sampleRate": 96000,
                    "bitDepth": 24,
                    "channels": 2,
                    "bitrateKbps": 2800,
                    "durationSecs": 562.0,
                    "streamUrl": "/api/stream?trackId=rem-trk-1"
                },
                {
                    "id": "rem-trk-2",
                    "title": "Freddie Freeloader",
                    "artist": "Miles Davis",
                    "album": "Kind of Blue",
                    "trackNo": 2,
                    "discNo": 1,
                    "relativePath": "Miles Davis - Kind of Blue/02 - Freddie Freeloader.flac",
                    "format": "FLAC",
                    "sampleRate": 96000,
                    "bitDepth": 24,
                    "channels": 2,
                    "bitrateKbps": 2750,
                    "durationSecs": 586.0,
                    "streamUrl": "/api/stream?trackId=rem-trk-2"
                }
            ]
        })
        .to_string();

        let (port, handle) = spawn_mock_lan_server(state.clone()).await;
        let ep = LanEndpoint {
            device_id: "lan::fiio-m21-wifi".to_string(),
            device_name: "FiiO M21 Wireless".to_string(),
            last_ip: "127.0.0.1".to_string(),
            port,
            pin: "4829".to_string(),
            paired_at: Utc::now().timestamp(),
        };

        let expected_cover_url = format!("http://127.0.0.1:{port}/api/cover?albumId=alb-kob-96&pin=4829");

        // Verify direct cover_url normalization edge cases
        assert_eq!(
            normalize_lan_cover_url(Some("/api/cover?albumId=alb-kob-96"), &ep, "4829").as_deref(),
            Some(expected_cover_url.as_str())
        );
        assert_eq!(
            normalize_lan_cover_url(Some("/api/cover"), &ep, "4829").as_deref(),
            Some(format!("http://127.0.0.1:{port}/api/cover?pin=4829").as_str())
        );
        assert_eq!(
            normalize_lan_cover_url(
                Some("http://192.168.1.99:28920/api/cover?albumId=a1"),
                &ep,
                "4829"
            )
            .as_deref(),
            Some("http://192.168.1.99:28920/api/cover?albumId=a1&pin=4829")
        );
        assert_eq!(
            normalize_lan_cover_url(
                Some("http://192.168.1.99:28920/api/cover?albumId=a1&pin=9999"),
                &ep,
                "4829"
            )
            .as_deref(),
            Some("http://192.168.1.99:28920/api/cover?albumId=a1&pin=9999")
        );

        // Verify snake_case aliases for all 8 new remote fields
        let snake_payload = serde_json::json!({
            "ok": true,
            "is_playing": true,
            "position_secs": 33.5,
            "loop_mode": "single",
            "device_name": "Snake DAP",
            "queue_index": 2,
            "duration_secs": 410.0,
            "output_device": "BAL 4.4mm",
            "bit_perfect": true,
            "signal_summary": "DSD128 · Native",
            "cover_url": "/api/cover?albumId=alb-dsd",
            "volume_scalar": 0.72,
            "volume_locked_bit_perfect": true
        })
        .to_string();
        let snake_snap = parse_lan_now_playing_snapshot(snake_payload.as_bytes(), &ep, "4829")
            .expect("snake_case remote snapshot should parse");
        assert_eq!(snake_snap.queue_index, 2);
        assert!((snake_snap.duration_secs - 410.0).abs() < 1e-6);
        assert_eq!(snake_snap.output_device, "BAL 4.4mm");
        assert!(snake_snap.bit_perfect);
        assert_eq!(snake_snap.signal_summary, "DSD128 · Native");
        assert_eq!(
            snake_snap.cover_url.as_deref(),
            Some(format!("http://127.0.0.1:{port}/api/cover?albumId=alb-dsd&pin=4829").as_str())
        );
        assert!((snake_snap.volume_scalar.unwrap_or(0.0) - 0.72).abs() < 1e-6);
        assert!(snake_snap.volume_locked_bit_perfect);

        // 1) fetch_lan_now_playing deserializes all 8 fields + resolves relative coverUrl
        let fetched =
            fetch_lan_now_playing(&ep, "4829").expect("GET /api/now-playing should succeed");
        assert_eq!(fetched.queue_index, 0);
        assert!((fetched.duration_secs - 562.0).abs() < 1e-6);
        assert_eq!(fetched.output_device, "USB-DAC · FiiO K9 Pro ESS");
        assert!(fetched.bit_perfect);
        assert_eq!(
            fetched.signal_summary,
            "FLAC · 24-bit / 96 kHz · Bit-Perfect"
        );
        assert_eq!(
            fetched.cover_url.as_deref(),
            Some(expected_cover_url.as_str())
        );
        assert!((fetched.volume_scalar.unwrap_or(0.0) - 1.0).abs() < 1e-6);
        assert!(fetched.volume_locked_bit_perfect);

        // 2) Wrong PIN -> LanPinRequired
        let play_idx_cmd = LanTransportCommand {
            action: "playQueueIndex".to_string(),
            index: Some(1),
            ..Default::default()
        };
        let bad_transport = send_lan_transport_command(&ep, "0000", &play_idx_cmd);
        assert!(
            matches!(bad_transport, Err(AppError::LanPinRequired(_))),
            "expected LanPinRequired on 401 transport, got: {bad_transport:?}"
        );

        // 3) POST /api/transport playQueueIndex -> updates queueIndex, currentTrack, coverUrl & volumeLockedBitPerfect
        let idx_snap = send_lan_transport_command(&ep, "4829", &play_idx_cmd)
            .expect("POST /api/transport playQueueIndex should succeed");
        assert_eq!(state.last_pin_header.lock().unwrap().as_deref(), Some("4829"));
        assert!(idx_snap.is_playing);
        assert_eq!(idx_snap.queue_index, 1);
        assert_eq!(
            idx_snap.current_track.as_ref().map(|t| t.id.as_str()),
            Some("rem-trk-2")
        );
        assert_eq!(
            idx_snap.cover_url.as_deref(),
            Some(expected_cover_url.as_str())
        );
        assert!(idx_snap.volume_locked_bit_perfect);

        // 4) POST /api/transport seek -> updates positionSecs & preserves authenticated coverUrl
        let seek_cmd = LanTransportCommand {
            action: "seek".to_string(),
            position_secs: Some(123.5),
            ..Default::default()
        };
        let seek_snap = send_lan_transport_command(&ep, "4829", &seek_cmd)
            .expect("POST /api/transport seek should succeed");
        assert!((seek_snap.position_secs - 123.5).abs() < 1e-6);
        assert_eq!(
            seek_snap.cover_url.as_deref(),
            Some(expected_cover_url.as_str())
        );
        assert!(seek_snap.volume_locked_bit_perfect);

        {
            let recorded = state.received_transport_cmds.lock().unwrap();
            assert_eq!(recorded.len(), 2);
            assert_eq!(recorded[0]["action"], serde_json::json!("playQueueIndex"));
            assert_eq!(recorded[0]["index"], serde_json::json!(1));
            assert_eq!(recorded[1]["action"], serde_json::json!("seek"));
            assert_eq!(recorded[1]["positionSecs"], serde_json::json!(123.5));
        }

        // 5) DapService::send_remote_transport facade over paired endpoint
        let tmp = TempDir::new().unwrap();
        let db = Database::new_in_memory().unwrap();
        let library = LibraryService::with_covers_dir(db.clone(), tmp.path().join("covers"));
        let audio = Arc::new(AudioService::new(db.clone()));
        let dap = DapService::with_cache_dir(db.clone(), library, audio, tmp.path().join("cache"));
        dap.pair_lan_device(LanPairRequest {
            ip: "127.0.0.1".to_string(),
            port: Some(port),
            pin: "4829".to_string(),
            device_name: None,
        })
        .expect("pair LAN DAP for remote transport test");

        let svc_snap = dap
            .send_remote_transport(None, &seek_cmd)
            .expect("DapService::send_remote_transport should succeed");
        assert!((svc_snap.position_secs - 123.5).abs() < 1e-6);
        assert_eq!(svc_snap.device_name, "FiiO M21 Wireless");
        assert_eq!(
            svc_snap.cover_url.as_deref(),
            Some(expected_cover_url.as_str())
        );
        handle.abort();

        // 6) Older v10 player returning 404 on /api/transport:
        //    - action == "pause" falls back to POST /api/pause + GET /api/now-playing
        //    - other actions return calm error "当前播放器版本暂不支持无线遥控指令"
        let mut legacy_state = MockLanServerState::new("4829");
        legacy_state.handoff_enabled = true;
        legacy_state.transport_enabled = false;
        legacy_state.now_playing_json = state.now_playing_json.clone();
        let (legacy_port, legacy_handle) = spawn_mock_lan_server(legacy_state.clone()).await;
        let legacy_ep = LanEndpoint {
            port: legacy_port,
            ..ep
        };

        let pause_cmd = LanTransportCommand {
            action: "pause".to_string(),
            ..Default::default()
        };
        let paused_snap = send_lan_transport_command(&legacy_ep, "4829", &pause_cmd)
            .expect("404 /api/transport pause should fall back to POST /api/pause + now-playing");
        assert_eq!(
            legacy_state.pause_calls.lock().unwrap().as_slice(),
            &["/api/pause".to_string()]
        );
        assert_eq!(
            paused_snap.cover_url.as_deref(),
            Some(
                format!("http://127.0.0.1:{legacy_port}/api/cover?albumId=alb-kob-96&pin=4829")
                    .as_str()
            )
        );

        let next_cmd = LanTransportCommand {
            action: "next".to_string(),
            ..Default::default()
        };
        match send_lan_transport_command(&legacy_ep, "4829", &next_cmd) {
            Err(AppError::Network(msg)) => {
                assert!(
                    msg.contains("当前播放器版本暂不支持无线遥控指令"),
                    "unexpected 404 transport message: {msg}"
                );
            }
            other => panic!("expected calm unsupported error, got: {other:?}"),
        }
        legacy_handle.abort();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn v11_sync_lan_journal_roundtrip_and_404_graceful_fallback() {
        let local_bundle = CollectionJournalBundle {
            format_version: 1,
            exported_at: 1_735_000_000,
            device_name: "HiResDesk PC".to_string(),
            device_id: "pc-dev-v11".to_string(),
            favorite_albums: vec![JournalAlbumEntry {
                album_leaf: "Miles Davis - Kind of Blue".to_string(),
                relative_hint: "Miles Davis - Kind of Blue".to_string(),
                title: "Kind of Blue".to_string(),
                artist: "Miles Davis".to_string(),
                ..Default::default()
            }],
            favorite_tracks: vec![JournalTrackEntry {
                album_leaf: "Miles Davis - Kind of Blue".to_string(),
                file_name: "01 - So What.flac".to_string(),
                relative_hint: "Miles Davis - Kind of Blue/01 - So What.flac".to_string(),
                title: "So What".to_string(),
                artist: "Miles Davis".to_string(),
                album: "Kind of Blue".to_string(),
                disc_no: 1,
                track_no: 1,
            }],
            playlists: vec![JournalPlaylistEntry {
                name: "Late Night Jazz".to_string(),
                created_at: 1_734_999_000,
                tracks: vec![JournalTrackEntry {
                    album_leaf: "Miles Davis - Kind of Blue".to_string(),
                    file_name: "01 - So What.flac".to_string(),
                    relative_hint: "Miles Davis - Kind of Blue/01 - So What.flac".to_string(),
                    title: "So What".to_string(),
                    artist: "Miles Davis".to_string(),
                    album: "Kind of Blue".to_string(),
                    disc_no: 1,
                    track_no: 1,
                }],
            }],
            album_play_stats: vec![JournalAlbumPlayStat {
                album: JournalAlbumEntry {
                    album_leaf: "Miles Davis - Kind of Blue".to_string(),
                    relative_hint: "Miles Davis - Kind of Blue".to_string(),
                    title: "Kind of Blue".to_string(),
                    artist: "Miles Davis".to_string(),
                    ..Default::default()
                },
                play_count: 7,
                last_played_at: 1_735_000_000,
            }],
            track_play_stats: vec![JournalTrackPlayStat {
                track: JournalTrackEntry {
                    album_leaf: "Miles Davis - Kind of Blue".to_string(),
                    file_name: "01 - So What.flac".to_string(),
                    relative_hint: "Miles Davis - Kind of Blue/01 - So What.flac".to_string(),
                    title: "So What".to_string(),
                    artist: "Miles Davis".to_string(),
                    album: "Kind of Blue".to_string(),
                    disc_no: 1,
                    track_no: 1,
                },
                play_count: 12,
                last_played_at: 1_735_000_000,
            }],
            lyric_offsets: vec![JournalLyricOffsetEntry {
                track: JournalTrackEntry {
                    album_leaf: "Miles Davis - Kind of Blue".to_string(),
                    file_name: "01 - So What.flac".to_string(),
                    relative_hint: "Miles Davis - Kind of Blue/01 - So What.flac".to_string(),
                    title: "So What".to_string(),
                    artist: "Miles Davis".to_string(),
                    album: "Kind of Blue".to_string(),
                    disc_no: 1,
                    track_no: 1,
                },
                offset_ms: -250,
                updated_at: 1_735_000_000,
            }],
            ..Default::default()
        };

        let remote_bundle_reply = CollectionJournalBundle {
            format_version: 1,
            exported_at: 1_735_000_100,
            device_name: "FiiO M21 Wireless".to_string(),
            device_id: "fiio-m21-wifi".to_string(),
            favorite_albums: vec![],
            favorite_tracks: vec![JournalTrackEntry {
                album_leaf: "Miles Davis - Kind of Blue".to_string(),
                file_name: "02 - Freddie Freeloader.flac".to_string(),
                relative_hint: "Miles Davis - Kind of Blue/02 - Freddie Freeloader.flac".to_string(),
                title: "Freddie Freeloader".to_string(),
                artist: "Miles Davis".to_string(),
                album: "Kind of Blue".to_string(),
                disc_no: 1,
                track_no: 2,
            }],
            playlists: vec![],
            album_play_stats: vec![],
            track_play_stats: vec![JournalTrackPlayStat {
                track: JournalTrackEntry {
                    album_leaf: "Miles Davis - Kind of Blue".to_string(),
                    file_name: "01 - So What.flac".to_string(),
                    relative_hint: "Miles Davis - Kind of Blue/01 - So What.flac".to_string(),
                    title: "So What".to_string(),
                    artist: "Miles Davis".to_string(),
                    album: "Kind of Blue".to_string(),
                    disc_no: 1,
                    track_no: 1,
                },
                play_count: 19,
                last_played_at: 1_735_000_099,
            }],
            lyric_offsets: vec![],
            ..Default::default()
        };

        let remote_summary_reply = JournalMergeSummary {
            added_favorite_albums: 1,
            added_favorite_tracks: 1,
            merged_playlists: 1,
            merged_playlist_tracks: 1,
            updated_album_play_stats: 1,
            updated_track_play_stats: 1,
            updated_lyric_offsets: 1,
            ..Default::default()
        };

        // 1) 200 OK envelope bidirectional exchange
        let mut state = MockLanServerState::new("3579");
        state.journal_sync_enabled = true;
        state.journal_response_json = serde_json::json!({
            "ok": true,
            "summary": remote_summary_reply,
            "journal": remote_bundle_reply,
        })
        .to_string();
        let (port, handle) = spawn_mock_lan_server(state.clone()).await;
        let ep = LanEndpoint {
            device_id: "lan::fiio-m21-wifi".to_string(),
            device_name: "FiiO M21 Wireless".to_string(),
            last_ip: "127.0.0.1".to_string(),
            port,
            pin: "3579".to_string(),
            paired_at: Utc::now().timestamp(),
        };

        // Wrong PIN -> LanPinRequired
        let bad_sync = sync_lan_journal(&ep, "0000", &local_bundle);
        assert!(
            matches!(bad_sync, Err(AppError::LanPinRequired(_))),
            "expected LanPinRequired on 401 journal sync, got: {bad_sync:?}"
        );

        let (remote_opt, summary_opt, supported) =
            sync_lan_journal(&ep, "3579", &local_bundle).expect("POST /api/journal/sync 200 OK");
        assert!(supported);
        assert_eq!(state.last_pin_header.lock().unwrap().as_deref(), Some("3579"));
        let received_journal = remote_opt.expect("remote journal bundle must be returned");
        assert_eq!(received_journal.device_name, "FiiO M21 Wireless");
        assert_eq!(received_journal.favorite_tracks.len(), 1);
        assert_eq!(received_journal.favorite_tracks[0].title, "Freddie Freeloader");
        assert_eq!(received_journal.track_play_stats.len(), 1);
        assert_eq!(received_journal.track_play_stats[0].play_count, 19);

        let received_summary = summary_opt.expect("remote merge summary must be returned");
        assert_eq!(received_summary.added_favorite_albums, 1);
        assert_eq!(received_summary.merged_playlists, 1);
        assert_eq!(received_summary.updated_lyric_offsets, 1);

        {
            let recorded = state.received_journal_syncs.lock().unwrap();
            assert_eq!(recorded.len(), 1);
            assert_eq!(recorded[0]["formatVersion"], serde_json::json!(1));
            assert_eq!(recorded[0]["deviceName"], serde_json::json!("HiResDesk PC"));
            assert_eq!(
                recorded[0]["playlists"][0]["name"],
                serde_json::json!("Late Night Jazz")
            );
            assert_eq!(
                recorded[0]["lyricOffsets"][0]["offsetMs"],
                serde_json::json!(-250)
            );
        }
        handle.abort();

        // 2) 200 OK bare CollectionJournalBundle payload (without outer envelope)
        let mut bare_state = MockLanServerState::new("3579");
        bare_state.journal_sync_enabled = true;
        bare_state.journal_response_json = serde_json::to_string(&remote_bundle_reply).unwrap();
        let (bare_port, bare_handle) = spawn_mock_lan_server(bare_state).await;
        let bare_ep = LanEndpoint {
            port: bare_port,
            ..ep.clone()
        };
        let (bare_bundle, bare_summary, bare_supported) =
            sync_lan_journal(&bare_ep, "3579", &local_bundle)
                .expect("bare CollectionJournalBundle response should parse");
        assert!(bare_supported);
        assert!(bare_summary.is_none());
        assert_eq!(
            bare_bundle.expect("bare bundle present").device_id,
            "fiio-m21-wifi"
        );
        bare_handle.abort();

        // 3) 404 graceful fallback (supported == false) + DapService fallback to sync_favorites_with_player
        let mut legacy_state = MockLanServerState::new("3579");
        legacy_state.journal_sync_enabled = false;
        legacy_state.favorites_sync_enabled = true;
        legacy_state.favorites_response_json = serde_json::json!({
            "ok": true,
            "addedTracks": 0,
            "addedAlbums": 0,
            "tracks": [
                {
                    "relativePath": "Miles Davis - Kind of Blue/01 - So What.flac",
                    "title": "So What",
                    "artist": "Miles Davis",
                    "album": "Kind of Blue"
                }
            ],
            "albums": []
        })
        .to_string();
        let (legacy_port, legacy_handle) = spawn_mock_lan_server(legacy_state.clone()).await;
        let legacy_ep = LanEndpoint {
            port: legacy_port,
            ..ep
        };

        let (legacy_journal, legacy_summary, legacy_supported) =
            sync_lan_journal(&legacy_ep, "3579", &local_bundle)
                .expect("404 /api/journal/sync must degrade gracefully");
        assert!(!legacy_supported);
        assert!(legacy_journal.is_none());
        assert!(legacy_summary.is_none());

        // End-to-end DapService::sync_journal_with_player falls back to sync_favorites_with_player on 404
        let tmp = TempDir::new().unwrap();
        let db = Database::new_in_memory().unwrap();
        let alb_dir = tmp.path().join("Miles Davis - Kind of Blue");
        std::fs::create_dir_all(&alb_dir).unwrap();
        let trk_path = alb_dir.join("01 - So What.flac");
        db.upsert_local_album(&LocalAlbum {
            id: "alb-legacy-fallback".to_string(),
            title: "Kind of Blue".to_string(),
            artist: "Miles Davis".to_string(),
            folder_path: alb_dir.to_string_lossy().into_owned(),
            track_count: 1,
            ..Default::default()
        })
        .unwrap();
        db.replace_album_tracks(
            "alb-legacy-fallback",
            &[LocalTrack {
                id: "trk-legacy-fallback".to_string(),
                album_id: "alb-legacy-fallback".to_string(),
                disc_no: 1,
                track_no: 1,
                title: "So What".to_string(),
                artist: "Miles Davis".to_string(),
                file_path: trk_path.to_string_lossy().into_owned(),
                duration_secs: 562.0,
                format: "FLAC".to_string(),
                sample_rate: 96_000,
                bit_depth: 24,
                channels: 2,
                bitrate_kbps: 2800,
                is_favorite: false,
                ..Default::default()
            }],
        )
        .unwrap();

        let library = LibraryService::with_covers_dir(db.clone(), tmp.path().join("covers"));
        let audio = Arc::new(AudioService::new(db.clone()));
        let dap = DapService::with_cache_dir(db.clone(), library, audio, tmp.path().join("cache"));
        let paired = dap
            .pair_lan_device(LanPairRequest {
                ip: "127.0.0.1".to_string(),
                port: Some(legacy_port),
                pin: "3579".to_string(),
                device_name: None,
            })
            .expect("pair legacy LAN player");
        let dev = paired.device.expect("paired LAN device");

        let fallback_res = dap
            .sync_journal_with_player(Some(&dev.device_id))
            .expect("DapService::sync_journal_with_player 404 fallback must succeed");
        assert_eq!(fallback_res.device_name, "FiiO M21 Wireless");
        assert_eq!(fallback_res.summary.added_favorite_tracks, 1);
        assert_eq!(
            fallback_res.note,
            "播放器为旧版本，已自动回退为双向收藏同步"
        );
        assert_eq!(legacy_state.received_favorites_sync.lock().unwrap().len(), 1);
        legacy_handle.abort();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn v12_sync_lan_journal_reads_android_bundle_key_and_folder_leaf_with_dr() {
        let local_bundle = CollectionJournalBundle {
            format_version: 1,
            exported_at: 1_736_000_000,
            device_name: "HiResDesk PC".to_string(),
            device_id: "pc-dev-v12".to_string(),
            ..Default::default()
        };

        // 1) Android `:28920` response using `"bundle"` key, `"folderLeaf"`, and `"officialDr": 14
        let mut android_state = MockLanServerState::new("6420");
        android_state.journal_sync_enabled = true;
        android_state.journal_response_json = serde_json::json!({
            "ok": true,
            "bundle": {
                "formatVersion": 1,
                "favoriteAlbums": [
                    {
                        "folderLeaf": "ECM 1064",
                        "title": "The Koln Concert",
                        "artist": "Keith Jarrett",
                        "officialDr": 14
                    }
                ]
            }
        })
        .to_string();
        let (android_port, android_handle) = spawn_mock_lan_server(android_state).await;
        let android_ep = LanEndpoint {
            device_id: "lan::fiio-m21-wifi".to_string(),
            device_name: "FiiO M21 Wireless".to_string(),
            last_ip: "127.0.0.1".to_string(),
            port: android_port,
            pin: "6420".to_string(),
            paired_at: Utc::now().timestamp(),
        };

        let (remote_opt, summary_opt, supported) = sync_lan_journal(&android_ep, "6420", &local_bundle)
            .expect("POST /api/journal/sync must parse Android \"bundle\" envelope");
        assert!(supported);
        assert!(summary_opt.is_none());
        let bundle = remote_opt.expect("Android \"bundle\" payload must be parsed");
        assert_eq!(bundle.format_version, 1);
        assert_eq!(bundle.favorite_albums.len(), 1);
        assert_eq!(bundle.favorite_albums[0].folder_leaf, "ECM 1064");
        assert_eq!(bundle.favorite_albums[0].effective_leaf(), "ECM 1064");
        assert_eq!(bundle.favorite_albums[0].title, "The Koln Concert");
        assert_eq!(bundle.favorite_albums[0].artist, "Keith Jarrett");
        assert_eq!(bundle.favorite_albums[0].official_dr, Some(14));
        android_handle.abort();

        // 2) Dual-envelope v12.0 response containing BOTH `"journal"` AND `"bundle"` simultaneously
        let dual_payload = serde_json::json!({
            "formatVersion": 1,
            "favoriteAlbums": [
                {
                    "folderLeaf": "ECM 1064",
                    "title": "The Koln Concert",
                    "artist": "Keith Jarrett",
                    "officialDr": 14
                }
            ]
        });
        let mut dual_state = MockLanServerState::new("6420");
        dual_state.journal_sync_enabled = true;
        dual_state.journal_response_json = serde_json::json!({
            "ok": true,
            "summary": {
                "updatedAlbumDrScores": 2
            },
            "journal": dual_payload.clone(),
            "bundle": dual_payload
        })
        .to_string();
        let (dual_port, dual_handle) = spawn_mock_lan_server(dual_state).await;
        let dual_ep = LanEndpoint {
            port: dual_port,
            ..android_ep
        };

        let (dual_bundle_opt, dual_summary_opt, dual_supported) =
            sync_lan_journal(&dual_ep, "6420", &local_bundle)
                .expect("dual journal+bundle envelope must parse without duplicate-field error");
        assert!(dual_supported);
        let dual_bundle = dual_bundle_opt.expect("dual envelope bundle present");
        assert_eq!(dual_bundle.favorite_albums.len(), 1);
        assert_eq!(dual_bundle.favorite_albums[0].folder_leaf, "ECM 1064");
        assert_eq!(dual_bundle.favorite_albums[0].official_dr, Some(14));
        let dual_summary = dual_summary_opt.expect("dual envelope summary present");
        assert_eq!(dual_summary.updated_album_dr_scores, 2);
        dual_handle.abort();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn v12_fetch_lan_lyrics_and_booklet_normalize_authenticated_urls_and_handle_404() {
        let mut state = MockLanServerState::new("8246");
        state.lyrics_enabled = true;
        state.booklet_enabled = true;

        let (port, handle) = spawn_mock_lan_server(state.clone()).await;

        state.lyrics_responses.lock().unwrap().insert(
            "trk-1".to_string(),
            serde_json::json!({
                "ok": true,
                "trackId": "trk-1",
                "hasLyrics": true,
                "lyricSource": "lrcFile",
                "lyricOffsetMs": -150,
                "syncedLyrics": [
                    { "timeSecs": 12.5, "text": "So what" },
                    { "timeSecs": 24.0, "text": "Miles in blue" }
                ],
                "plainLyrics": "So what\nMiles in blue"
            })
            .to_string(),
        );
        state.lyrics_responses.lock().unwrap().insert(
            "trk-snake".to_string(),
            serde_json::json!({
                "ok": true,
                "track_id": "trk-snake",
                "has_lyrics": true,
                "lyric_source": "embedded",
                "lyric_offset_ms": 200,
                "synced_lyrics": [
                    { "time_secs": 5.25, "text": "Snake case line" }
                ],
                "plain_lyrics": "Snake case line"
            })
            .to_string(),
        );
        state.booklet_responses.lock().unwrap().insert(
            "alb-1".to_string(),
            serde_json::json!({
                "ok": true,
                "albumId": "alb-1",
                "albumTitle": "Kind of Blue",
                "files": [
                    {
                        "index": 0,
                        "kind": "pdf",
                        "fileName": "Digital Booklet.pdf",
                        "sizeBytes": 204800,
                        "mimeType": "application/pdf",
                        "url": "/api/booklet/file?albumId=alb-1&index=0"
                    },
                    {
                        "index": 1,
                        "kind": "image",
                        "fileName": "Inside_Scan_01.jpg",
                        "sizeBytes": 512000,
                        "mimeType": "image/jpeg",
                        "url": "/api/booklet/file?albumId=alb-1&index=1"
                    },
                    {
                        "index": 2,
                        "kind": "image",
                        "fileName": "Back_Cover.png",
                        "sizeBytes": 300000,
                        "mimeType": "image/png",
                        "url": format!("http://127.0.0.1:{port}/api/booklet/file?albumId=alb-1&index=2&pin=8246")
                    }
                ],
                "ripLogs": [
                    {
                        "path": "Exact Audio Copy.log",
                        "fileName": "Exact Audio Copy.log",
                        "sizeBytes": 4096,
                        "encoding": "UTF-8",
                        "toolHint": "EAC",
                        "summaryBadge": "Accurately ripped",
                        "content": "Exact Audio Copy V1.6\nTrack 1\nCopy CRC 1234ABCD"
                    }
                ]
            })
            .to_string(),
        );

        let ep = LanEndpoint {
            device_id: "lan::fiio-m21-wifi".to_string(),
            device_name: "FiiO M21 Wireless".to_string(),
            last_ip: "127.0.0.1".to_string(),
            port,
            pin: "8246".to_string(),
            paired_at: Utc::now().timestamp(),
        };

        // 1) Wrong PIN -> LanPinRequired on both endpoints
        let bad_lyrics = fetch_lan_track_lyrics(&ep, "0000", "trk-1");
        assert!(
            matches!(bad_lyrics, Err(AppError::LanPinRequired(_))),
            "expected LanPinRequired for /api/lyrics, got: {bad_lyrics:?}"
        );
        let bad_booklet = fetch_lan_album_booklet(&ep, "0000", "alb-1");
        assert!(
            matches!(bad_booklet, Err(AppError::LanPinRequired(_))),
            "expected LanPinRequired for /api/booklet, got: {bad_booklet:?}"
        );

        // 2) GET /api/lyrics (camelCase + snake_case aliases)
        let lyrics = fetch_lan_track_lyrics(&ep, "8246", "trk-1")
            .expect("GET /api/lyrics 200 OK");
        assert_eq!(state.last_pin_header.lock().unwrap().as_deref(), Some("8246"));
        assert!(lyrics.ok);
        assert_eq!(lyrics.track_id, "trk-1");
        assert!(lyrics.has_lyrics);
        assert_eq!(lyrics.lyric_source.as_deref(), Some("lrcFile"));
        assert_eq!(lyrics.lyric_offset_ms, -150);
        assert_eq!(lyrics.synced_lyrics.len(), 2);
        assert!((lyrics.synced_lyrics[0].time_secs - 12.5).abs() < 1e-6);
        assert_eq!(lyrics.synced_lyrics[0].text, "So what");
        assert_eq!(lyrics.plain_lyrics.as_deref(), Some("So what\nMiles in blue"));

        let snake_lyrics = fetch_lan_track_lyrics(&ep, "8246", "trk-snake")
            .expect("GET /api/lyrics snake_case response");
        assert!(snake_lyrics.has_lyrics);
        assert_eq!(snake_lyrics.lyric_source.as_deref(), Some("embedded"));
        assert_eq!(snake_lyrics.lyric_offset_ms, 200);
        assert_eq!(snake_lyrics.synced_lyrics.len(), 1);
        assert!((snake_lyrics.synced_lyrics[0].time_secs - 5.25).abs() < 1e-6);

        // 3) GET /api/booklet with authenticated URL normalization (no duplicate pin)
        let booklet = fetch_lan_album_booklet(&ep, "8246", "alb-1")
            .expect("GET /api/booklet 200 OK");
        assert!(booklet.ok);
        assert_eq!(booklet.album_id, "alb-1");
        assert_eq!(booklet.album_title, "Kind of Blue");
        assert_eq!(booklet.files.len(), 3);
        assert_eq!(
            booklet.files[0].url,
            format!("http://127.0.0.1:{port}/api/booklet/file?albumId=alb-1&index=0&pin=8246")
        );
        assert_eq!(
            booklet.files[1].url,
            format!("http://127.0.0.1:{port}/api/booklet/file?albumId=alb-1&index=1&pin=8246")
        );
        assert_eq!(
            booklet.files[2].url,
            format!("http://127.0.0.1:{port}/api/booklet/file?albumId=alb-1&index=2&pin=8246")
        );
        assert_eq!(booklet.rip_logs.len(), 1);
        assert_eq!(booklet.rip_logs[0].file_name, "Exact Audio Copy.log");
        assert_eq!(booklet.rip_logs[0].tool_hint, "EAC");

        // 4) DapService::get_remote_lyrics & get_remote_booklet smart ID extraction
        let tmp = TempDir::new().unwrap();
        let db = Database::new_in_memory().unwrap();
        let library = LibraryService::with_covers_dir(db.clone(), tmp.path().join("covers"));
        let audio = Arc::new(AudioService::new(db.clone()));
        let dap = DapService::with_cache_dir(db, library, audio, tmp.path().join("cache"));
        let paired = dap
            .pair_lan_device(LanPairRequest {
                ip: "127.0.0.1".to_string(),
                port: Some(port),
                pin: "8246".to_string(),
                device_name: None,
            })
            .expect("pair LAN player for v12 lyrics/booklet test");
        let dev = paired.device.expect("paired LAN device");
        let snap_album = paired.albums.first().expect("scanned LAN album");

        let from_full_dap_id = dap
            .get_remote_lyrics(
                Some(&dev.device_id),
                &format!(
                    "dap::{}::lan_track::trk-1::Miles Davis - Kind of Blue [24-96]/01 - So What.flac",
                    dev.device_id
                ),
            )
            .expect("get_remote_lyrics via dap::<dev>::lan_track::<raw>::<rel>");
        assert!(from_full_dap_id.has_lyrics);
        assert_eq!(from_full_dap_id.track_id, "trk-1");

        let from_lan_track = dap
            .get_remote_lyrics(None, "lan_track::trk-1::Miles Davis/01 - So What.flac")
            .expect("get_remote_lyrics via lan_track::<raw>::<rel>");
        assert!(from_lan_track.has_lyrics);

        let from_handoff = dap
            .get_remote_lyrics(None, "dap::handoff::trk-1")
            .expect("get_remote_lyrics via dap::handoff::<raw>");
        assert!(from_handoff.has_lyrics);

        let from_stream_url = dap
            .get_remote_lyrics(
                None,
                &format!("http://127.0.0.1:{port}/api/stream?trackId=trk-1&pin=8246"),
            )
            .expect("get_remote_lyrics via stream URL trackId=");
        assert!(from_stream_url.has_lyrics);

        let from_bare = dap
            .get_remote_lyrics(None, "trk-1")
            .expect("get_remote_lyrics via bare raw track id");
        assert!(from_bare.has_lyrics);

        let booklet_from_snap_id = dap
            .get_remote_booklet(Some(&dev.device_id), &snap_album.id)
            .expect("get_remote_booklet via live snapshot DapAlbum.id");
        assert_eq!(booklet_from_snap_id.files.len(), 3);
        assert_eq!(
            booklet_from_snap_id.files[0].url,
            format!("http://127.0.0.1:{port}/api/booklet/file?albumId=alb-1&index=0&pin=8246")
        );

        let booklet_from_obj_id = dap
            .get_remote_booklet(
                None,
                "lan_album::alb-1::Miles Davis - Kind of Blue [24-96]",
            )
            .expect("get_remote_booklet via lan_album::<raw>::<rel>");
        assert_eq!(booklet_from_obj_id.files.len(), 3);

        let booklet_from_bare = dap
            .get_remote_booklet(None, "alb-1")
            .expect("get_remote_booklet via bare raw album id");
        assert_eq!(booklet_from_bare.files.len(), 3);

        handle.abort();

        // 5) Graceful empty fallback on HTTP 404 (older player builds without /api/lyrics or /api/booklet)
        let legacy_state = MockLanServerState::new("8246");
        let (legacy_port, legacy_handle) = spawn_mock_lan_server(legacy_state).await;
        let legacy_ep = LanEndpoint {
            port: legacy_port,
            ..ep
        };

        let empty_lyrics = fetch_lan_track_lyrics(&legacy_ep, "8246", "trk-missing")
            .expect("404 /api/lyrics must return graceful empty response");
        assert!(empty_lyrics.ok);
        assert_eq!(empty_lyrics.track_id, "trk-missing");
        assert!(!empty_lyrics.has_lyrics);
        assert!(empty_lyrics.synced_lyrics.is_empty());
        assert!(empty_lyrics.plain_lyrics.is_none());

        let empty_booklet = fetch_lan_album_booklet(&legacy_ep, "8246", "alb-missing")
            .expect("404 /api/booklet must return graceful empty catalog");
        assert!(empty_booklet.ok);
        assert_eq!(empty_booklet.album_id, "alb-missing");
        assert!(empty_booklet.files.is_empty());
        assert!(empty_booklet.rip_logs.is_empty());

        legacy_handle.abort();
    }

    #[test]
    fn v13_android_v12_booklet_manifest_and_dual_keys_parse_booklets_and_ripper() {
        let ep = LanEndpoint {
            device_id: "lan::android-v12".to_string(),
            device_name: "HiResDesk Android".to_string(),
            last_ip: "192.168.1.42".to_string(),
            port: 28920,
            pin: "8246".to_string(),
            paired_at: Utc::now().timestamp(),
        };

        // Test A: verbatim Android v12.0 (8011bd2) `/api/booklet` response
        // (`"booklets"` without `"files"` or `"url"`, and `"ripper"` without `"toolHint"` or `"summaryBadge"`).
        let android_v12_payload = serde_json::json!({
            "ok": true,
            "albumId": "alb-android-v12",
            "albumTitle": "The Koln Concert",
            "booklets": [
                {
                    "index": 0,
                    "fileName": "Booklet.pdf",
                    "kind": "pdf",
                    "mimeType": "application/pdf",
                    "sizeBytes": 12345
                }
            ],
            "ripLogs": [
                {
                    "fileName": "EAC.log",
                    "path": "EAC.log",
                    "sizeBytes": 420,
                    "ripper": "EAC",
                    "encoding": "UTF-8",
                    "content": "Exact Audio Copy..."
                }
            ]
        })
        .to_string();

        let catalog = parse_remote_booklet_catalog(
            android_v12_payload.as_bytes(),
            &ep,
            "8246",
            "alb-android-v12",
        )
        .expect("Android v12.0 /api/booklet response must parse cleanly");
        assert!(catalog.ok);
        assert_eq!(catalog.album_id, "alb-android-v12");
        assert_eq!(catalog.album_title, "The Koln Concert");
        assert_eq!(catalog.files.len(), 1);
        assert_eq!(catalog.booklets.len(), 1);
        let expected_android_url =
            "http://192.168.1.42:28920/api/booklet/file?albumId=alb-android-v12&index=0&pin=8246";
        assert_eq!(catalog.files[0].file_name, "Booklet.pdf");
        assert_eq!(catalog.files[0].kind, "pdf");
        assert_eq!(catalog.files[0].mime_type, "application/pdf");
        assert_eq!(catalog.files[0].size_bytes, 12345);
        assert_eq!(catalog.files[0].url, expected_android_url);
        assert_eq!(catalog.booklets[0].url, expected_android_url);
        assert_eq!(catalog.rip_logs.len(), 1);
        assert_eq!(catalog.rip_logs[0].file_name, "EAC.log");
        assert_eq!(catalog.rip_logs[0].path, "EAC.log");
        assert_eq!(catalog.rip_logs[0].size_bytes, 420);
        assert_eq!(catalog.rip_logs[0].encoding, "UTF-8");
        assert_eq!(catalog.rip_logs[0].tool_hint, "EAC");
        assert_eq!(catalog.rip_logs[0].ripper, "EAC");
        assert_eq!(catalog.rip_logs[0].summary_badge, "EAC");
        assert_eq!(catalog.rip_logs[0].content, "Exact Audio Copy...");

        // Test B: v13.0 dual-key JSON containing BOTH `"files"` AND `"booklets"`,
        // and BOTH `"toolHint"` AND `"ripper"` simultaneously (zero serde duplicate-field error).
        let dual_v13_payload = serde_json::json!({
            "ok": true,
            "albumId": "alb-dual-v13",
            "albumTitle": "Kind of Blue",
            "files": [
                {
                    "index": 0,
                    "fileName": "LinerNotes.pdf",
                    "kind": "pdf",
                    "mimeType": "application/pdf",
                    "sizeBytes": 65432,
                    "url": "/api/booklet/file?albumId=alb-dual-v13&index=0"
                }
            ],
            "booklets": [
                {
                    "index": 0,
                    "fileName": "LinerNotes.pdf",
                    "kind": "pdf",
                    "mimeType": "application/pdf",
                    "sizeBytes": 65432,
                    "url": "/api/booklet/file?albumId=alb-dual-v13&index=0"
                }
            ],
            "ripLogs": [
                {
                    "fileName": "XLD.log",
                    "path": "XLD.log",
                    "sizeBytes": 512,
                    "toolHint": "XLD",
                    "ripper": "XLD",
                    "summaryBadge": "Accurately ripped",
                    "encoding": "UTF-8",
                    "content": "X Lossless Decoder..."
                }
            ]
        })
        .to_string();

        let dual_catalog = parse_remote_booklet_catalog(
            dual_v13_payload.as_bytes(),
            &ep,
            "8246",
            "alb-dual-v13",
        )
        .expect("v13.0 dual files+booklets and toolHint+ripper JSON must parse without duplicate-field error");
        assert!(dual_catalog.ok);
        assert_eq!(dual_catalog.album_id, "alb-dual-v13");
        assert_eq!(dual_catalog.files.len(), 1);
        assert_eq!(dual_catalog.booklets.len(), 1);
        let expected_dual_url =
            "http://192.168.1.42:28920/api/booklet/file?albumId=alb-dual-v13&index=0&pin=8246";
        assert_eq!(dual_catalog.files[0].file_name, "LinerNotes.pdf");
        assert_eq!(dual_catalog.files[0].url, expected_dual_url);
        assert_eq!(dual_catalog.booklets[0].url, expected_dual_url);
        assert_eq!(dual_catalog.rip_logs.len(), 1);
        assert_eq!(dual_catalog.rip_logs[0].tool_hint, "XLD");
        assert_eq!(dual_catalog.rip_logs[0].ripper, "XLD");
        assert_eq!(dual_catalog.rip_logs[0].summary_badge, "Accurately ripped");

        // Also verify empty `"files": []` gracefully falls back to populated `"booklets"`.
        let fallback_payload = serde_json::json!({
            "ok": true,
            "albumId": "alb-fallback",
            "files": [],
            "booklets": [
                {
                    "index": 0,
                    "fileName": "Scan.jpg",
                    "kind": "image",
                    "mimeType": "image/jpeg",
                    "sizeBytes": 4096
                }
            ],
            "ripLogs": []
        })
        .to_string();
        let fallback_catalog = parse_remote_booklet_catalog(
            fallback_payload.as_bytes(),
            &ep,
            "8246",
            "alb-fallback",
        )
        .expect("empty files with populated booklets must fall back cleanly");
        assert_eq!(fallback_catalog.files.len(), 1);
        assert_eq!(fallback_catalog.booklets.len(), 1);
        assert_eq!(fallback_catalog.files[0].file_name, "Scan.jpg");
    }

    #[test]
    fn v13_remote_lyrics_handles_time_secs_time_ms_and_dual_fields() {
        let payload = serde_json::json!({
            "ok": true,
            "trackId": "trk-v13-lyrics",
            "hasLyrics": true,
            "lyricSource": "lrcFile",
            "lyricOffsetMs": -100,
            "syncedLyrics": [
                { "timeSecs": 3.5, "text": "Line with timeSecs only" },
                { "timeMs": 12500, "text": "Line with Android timeMs only" },
                { "time_ms": 25750, "text": "Line with snake_case time_ms" },
                { "timeSecs": 40.25, "timeMs": 40250, "text": "Line with both timeSecs and timeMs" },
                { "time_secs": 52.0, "time_ms": 52000, "text": "Line with both snake_case fields" },
                { "timeMs": -500, "text": "Negative timeMs clamps to zero" }
            ],
            "plainLyrics": "Line with timeSecs only\nLine with Android timeMs only"
        })
        .to_string();

        let parsed = parse_remote_lyrics_response(payload.as_bytes(), "trk-v13-lyrics")
            .expect("syncedLyrics with timeSecs, timeMs, and dual fields must parse cleanly");
        assert!(parsed.ok);
        assert_eq!(parsed.track_id, "trk-v13-lyrics");
        assert!(parsed.has_lyrics);
        assert_eq!(parsed.lyric_source.as_deref(), Some("lrcFile"));
        assert_eq!(parsed.lyric_offset_ms, -100);
        assert_eq!(parsed.synced_lyrics.len(), 6);

        assert!((parsed.synced_lyrics[0].time_secs - 3.5).abs() < 1e-6);
        assert_eq!(parsed.synced_lyrics[0].text, "Line with timeSecs only");

        assert!((parsed.synced_lyrics[1].time_secs - 12.5).abs() < 1e-6);
        assert_eq!(parsed.synced_lyrics[1].text, "Line with Android timeMs only");

        assert!((parsed.synced_lyrics[2].time_secs - 25.75).abs() < 1e-6);
        assert_eq!(parsed.synced_lyrics[2].text, "Line with snake_case time_ms");

        assert!((parsed.synced_lyrics[3].time_secs - 40.25).abs() < 1e-6);
        assert_eq!(
            parsed.synced_lyrics[3].text,
            "Line with both timeSecs and timeMs"
        );

        assert!((parsed.synced_lyrics[4].time_secs - 52.0).abs() < 1e-6);
        assert_eq!(
            parsed.synced_lyrics[4].text,
            "Line with both snake_case fields"
        );

        assert!((parsed.synced_lyrics[5].time_secs - 0.0).abs() < 1e-6);
        assert_eq!(parsed.synced_lyrics[5].text, "Negative timeMs clamps to zero");

        // Verify direct LyricLine deserialization also accepts timeMs and simultaneous dual fields.
        let direct_ms: LyricLine =
            serde_json::from_str(r#"{"timeMs":12500,"text":"Direct Android timeMs"}"#)
                .expect("LyricLine must accept timeMs");
        assert!((direct_ms.time_secs - 12.5).abs() < 1e-6);
        assert_eq!(direct_ms.text, "Direct Android timeMs");

        let direct_dual: LyricLine = serde_json::from_str(
            r#"{"timeSecs":18.75,"timeMs":18750,"text":"Direct dual fields"}"#,
        )
        .expect("LyricLine must accept simultaneous timeSecs + timeMs");
        assert!((direct_dual.time_secs - 18.75).abs() < 1e-6);
        assert_eq!(direct_dual.text, "Direct dual fields");
    }

    #[test]
    fn sanitize_non_finite_durations_keeps_snapshot_json_valid() {
        assert_eq!(sanitize_finite_nonneg_secs(f64::INFINITY), 0.0);
        assert_eq!(sanitize_finite_nonneg_secs(f64::NEG_INFINITY), 0.0);
        assert_eq!(sanitize_finite_nonneg_secs(f64::NAN), 0.0);
        assert_eq!(sanitize_finite_nonneg_secs(-42.5), 0.0);
        assert_eq!(sanitize_finite_nonneg_secs(0.0), 0.0);
        assert!((sanitize_finite_nonneg_secs(215.5) - 215.5).abs() < 1e-9);

        let device = DapDeviceInfo {
            device_id: "lan::nonfinite-test".to_string(),
            name: "FiiO M21".to_string(),
            model: "M21".to_string(),
            manufacturer: "FiiO".to_string(),
            transport: DapTransport::LanWifi,
            is_fiio_matched: true,
            connected: true,
            root_path_hint: None,
            storages: vec![DapStorageInfo {
                storage_id: LAN_STORAGE_ID.to_string(),
                name: "SD Card".to_string(),
                kind: DapStorageKind::SdCard,
                file_system: "Wi-Fi HTTP".to_string(),
                total_bytes: 512_000_000_000,
                free_bytes: 256_000_000_000,
                used_bytes: 256_000_000_000,
                read_only: false,
            }],
        };

        let cached_rel_path = "Artist - Mixed/04 - CachedInf.flac";
        let cached_key = dap_track_meta_cache_key(&device.device_id, cached_rel_path, 0, 100);
        let mut cached_meta = HashMap::new();
        cached_meta.insert(
            cached_key.clone(),
            CachedDapTrackMeta {
                cache_key: cached_key,
                device_id: device.device_id.clone(),
                sample_rate: 96_000,
                bit_depth: 24,
                channels: 2,
                duration_secs: f64::INFINITY,
                bitrate_kbps: 2800,
                cover_path: None,
            },
        );

        let wire = LanLibraryWirePayload::Structured(LanLibraryStructured {
            albums: vec![
                LanRemoteAlbum {
                    id: Some("alb-empty-inf".to_string()),
                    title: "Empty Inf Album".to_string(),
                    artist: "Artist".to_string(),
                    folder_name: "Artist - Empty Inf".to_string(),
                    relative_dir: "Artist - Empty Inf".to_string(),
                    total_duration_secs: f64::INFINITY,
                    ..Default::default()
                },
                LanRemoteAlbum {
                    id: Some("alb-mixed".to_string()),
                    title: "Mixed Durations".to_string(),
                    artist: "Artist".to_string(),
                    folder_name: "Artist - Mixed".to_string(),
                    relative_dir: "Artist - Mixed".to_string(),
                    total_duration_secs: f64::NAN,
                    ..Default::default()
                },
                LanRemoteAlbum {
                    id: Some("alb-overflow".to_string()),
                    title: "Overflow Sum".to_string(),
                    artist: "Artist".to_string(),
                    folder_name: "Artist - Overflow".to_string(),
                    relative_dir: "Artist - Overflow".to_string(),
                    total_duration_secs: f64::NEG_INFINITY,
                    ..Default::default()
                },
            ],
            tracks: vec![
                LanRemoteTrack {
                    id: Some("t-inf".to_string()),
                    album_id: Some("alb-mixed".to_string()),
                    title: "Pos Inf".to_string(),
                    artist: "Artist".to_string(),
                    file_name: "01 - PosInf.flac".to_string(),
                    relative_path: "Artist - Mixed/01 - PosInf.flac".to_string(),
                    track_no: Some(1),
                    duration_secs: f64::INFINITY,
                    format: "FLAC".to_string(),
                    ..Default::default()
                },
                LanRemoteTrack {
                    id: Some("t-neginf".to_string()),
                    album_id: Some("alb-mixed".to_string()),
                    title: "Neg Inf".to_string(),
                    artist: "Artist".to_string(),
                    file_name: "02 - NegInf.flac".to_string(),
                    relative_path: "Artist - Mixed/02 - NegInf.flac".to_string(),
                    track_no: Some(2),
                    duration_secs: f64::NEG_INFINITY,
                    format: "FLAC".to_string(),
                    ..Default::default()
                },
                LanRemoteTrack {
                    id: Some("t-nan".to_string()),
                    album_id: Some("alb-mixed".to_string()),
                    title: "NaN".to_string(),
                    artist: "Artist".to_string(),
                    file_name: "03 - NaN.flac".to_string(),
                    relative_path: "Artist - Mixed/03 - NaN.flac".to_string(),
                    track_no: Some(3),
                    duration_secs: f64::NAN,
                    format: "FLAC".to_string(),
                    ..Default::default()
                },
                LanRemoteTrack {
                    id: Some("t-cached-inf".to_string()),
                    album_id: Some("alb-mixed".to_string()),
                    title: "Cached Inf".to_string(),
                    artist: "Artist".to_string(),
                    file_name: "04 - CachedInf.flac".to_string(),
                    relative_path: cached_rel_path.to_string(),
                    track_no: Some(4),
                    duration_secs: 0.0,
                    modified_at: 100,
                    format: "FLAC".to_string(),
                    ..Default::default()
                },
                LanRemoteTrack {
                    id: Some("t-valid".to_string()),
                    album_id: Some("alb-mixed".to_string()),
                    title: "Valid".to_string(),
                    artist: "Artist".to_string(),
                    file_name: "05 - Valid.flac".to_string(),
                    relative_path: "Artist - Mixed/05 - Valid.flac".to_string(),
                    track_no: Some(5),
                    duration_secs: 215.5,
                    format: "FLAC".to_string(),
                    ..Default::default()
                },
                LanRemoteTrack {
                    id: Some("t-huge-1".to_string()),
                    album_id: Some("alb-overflow".to_string()),
                    title: "Huge 1".to_string(),
                    artist: "Artist".to_string(),
                    file_name: "01 - Huge1.flac".to_string(),
                    relative_path: "Artist - Overflow/01 - Huge1.flac".to_string(),
                    track_no: Some(1),
                    duration_secs: f64::MAX / 1.5,
                    format: "FLAC".to_string(),
                    ..Default::default()
                },
                LanRemoteTrack {
                    id: Some("t-huge-2".to_string()),
                    album_id: Some("alb-overflow".to_string()),
                    title: "Huge 2".to_string(),
                    artist: "Artist".to_string(),
                    file_name: "02 - Huge2.flac".to_string(),
                    relative_path: "Artist - Overflow/02 - Huge2.flac".to_string(),
                    track_no: Some(2),
                    duration_secs: f64::MAX / 1.5,
                    format: "FLAC".to_string(),
                    ..Default::default()
                },
            ],
            target_dir: None,
            target_music_dir: None,
            track_count: Some(7),
        });

        let out = convert_wire_library(&device, wire, &cached_meta);
        assert_eq!(out.albums.len(), 3);
        assert_eq!(out.tracks.len(), 7);
        for tr in &out.tracks {
            assert!(
                tr.duration_secs.is_finite() && tr.duration_secs >= 0.0,
                "track '{}' duration_secs must be finite non-negative, got {}",
                tr.title,
                tr.duration_secs
            );
        }
        for alb in &out.albums {
            assert!(
                alb.total_duration_secs.is_finite() && alb.total_duration_secs >= 0.0,
                "album '{}' total_duration_secs must be finite non-negative, got {}",
                alb.title,
                alb.total_duration_secs
            );
        }
        let mixed_alb = out
            .albums
            .iter()
            .find(|a| a.title == "Mixed Durations")
            .expect("mixed album present");
        assert!((mixed_alb.total_duration_secs - 215.5).abs() < 1e-6);

        let empty_alb = out
            .albums
            .iter()
            .find(|a| a.title == "Empty Inf Album")
            .expect("empty inf album present");
        assert_eq!(empty_alb.total_duration_secs, 0.0);

        let overflow_alb = out
            .albums
            .iter()
            .find(|a| a.title == "Overflow Sum")
            .expect("overflow album present");
        assert_eq!(overflow_alb.total_duration_secs, 0.0);

        let snapshot = crate::models::DapLibrarySnapshot {
            device: Some(device),
            available_devices: Vec::new(),
            total_albums: out.albums.len() as u32,
            total_tracks: out.tracks.len() as u32,
            albums: out.albums,
            tracks: out.tracks,
            ..Default::default()
        };
        let json = serde_json::to_string(&snapshot)
            .expect("DapLibrarySnapshot must serialize to valid JSON");
        let parsed: crate::models::DapLibrarySnapshot = serde_json::from_str(&json)
            .expect("DapLibrarySnapshot JSON must round-trip without null f64 poison");
        assert_eq!(parsed.albums.len(), 3);
        assert_eq!(parsed.tracks.len(), 7);
    }

    #[test]
    fn lan_client_reuses_process_wide_singleton_pool() {
        let first = lan_client().expect("initialize shared LAN HTTP client");
        let started = Instant::now();
        for _ in 0..100 {
            let next = lan_client().expect("reuse shared LAN HTTP client");
            assert!(
                std::ptr::eq(first, next),
                "lan_client() must return the exact same &'static reqwest::Client pointer"
            );
        }
        let elapsed_us = started.elapsed().as_micros();
        println!(
            "[BENCH-V17-HTTP] lan_client() 100 calls reused 1 singleton reqwest::Client pointer in {elapsed_us}us (0 Client::builder() rebuilds vs 100 before)"
        );
    }

    #[test]
    fn normalize_lan_cover_url_protects_https_pin_and_rewrites_loopback_host() {
        let ep = LanEndpoint {
            device_id: "lan::dap-living-room".to_string(),
            device_name: "Living Room DAP".to_string(),
            last_ip: "192.168.50.42".to_string(),
            port: 28920,
            pin: "7391".to_string(),
            paired_at: Utc::now().timestamp(),
        };

        // External https:// URLs must NEVER receive ?pin= / &pin=
        assert_eq!(
            normalize_lan_cover_url(
                Some("https://cdn.example.com/covers/album.jpg"),
                &ep,
                "7391"
            )
            .as_deref(),
            Some("https://cdn.example.com/covers/album.jpg")
        );
        assert_eq!(
            normalize_lan_cover_url(
                Some("https://y.gtimg.cn/music/photo_new/T002R800x800M000abc.jpg?max_age=2592000"),
                &ep,
                "7391"
            )
            .as_deref(),
            Some("https://y.gtimg.cn/music/photo_new/T002R800x800M000abc.jpg?max_age=2592000")
        );

        // Loopback player URLs (127.0.0.1 / localhost / [::1]) must rewrite to endpoint.last_ip
        assert_eq!(
            normalize_lan_cover_url(
                Some("http://127.0.0.1:28920/api/cover?albumId=alb-1"),
                &ep,
                "7391"
            )
            .as_deref(),
            Some("http://192.168.50.42:28920/api/cover?albumId=alb-1&pin=7391")
        );
        assert_eq!(
            normalize_lan_cover_url(
                Some("http://localhost:28920/api/cover?albumId=alb-2"),
                &ep,
                "7391"
            )
            .as_deref(),
            Some("http://192.168.50.42:28920/api/cover?albumId=alb-2&pin=7391")
        );
        assert_eq!(
            normalize_lan_cover_url(Some("http://localhost/api/cover?albumId=alb-3"), &ep, "7391")
                .as_deref(),
            Some("http://192.168.50.42:28920/api/cover?albumId=alb-3&pin=7391")
        );
        assert_eq!(
            normalize_lan_cover_url(
                Some("http://[::1]:28920/api/cover?albumId=alb-4"),
                &ep,
                "7391"
            )
            .as_deref(),
            Some("http://192.168.50.42:28920/api/cover?albumId=alb-4&pin=7391")
        );

        // Direct LAN http:// URLs still receive &pin= cleanly
        assert_eq!(
            normalize_lan_cover_url(
                Some("http://192.168.50.99:28920/api/cover?albumId=alb-5"),
                &ep,
                "7391"
            )
            .as_deref(),
            Some("http://192.168.50.99:28920/api/cover?albumId=alb-5&pin=7391")
        );
    }
}
