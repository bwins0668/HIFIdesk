//! Wireless Direct client for HiResDesk Desktop PC Home Library (`:28930` HTTP + `:28931` UDP).
//!
//! Turns any Android DAP into a bit-perfect wireless endpoint over home Wi-Fi:
//! - Zero-config UDP `:28931` discovery (`"HIRESDESK_PC_DISCOVER_V1"` -> `"HIRESDESK_PC_V1"`).
//! - Manual `IP:28930` + 4-digit PIN pairing persisted encrypted in SQLite `kv_secrets`
//!   (backed by Android Keystore hardware TEE `ks:v1:` on device).
//! - Dedicated `.no_proxy()` `reqwest::Client` so system VPN/HTTP proxies never hijack LAN traffic.
//! - Browse PC albums (`GET /api/library`), album tracks (`GET /api/album?id=...`), covers
//!   (`GET /api/cover?albumId=...&pin=...`), bit-perfect progressive streaming
//!   (`GET /api/stream?trackId=...&pin=...`), bidirectional favorites merge (`POST /api/favorites/sync`),
//!   and 1-tap `64 KiB` chunked offline album caching (`下载至本机`) with incremental library import.

use std::collections::{HashMap, HashSet};
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::StreamExt;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use tokio::fs::{self, File};
use tokio::io::{AsyncReadExt, AsyncWriteExt, BufWriter};
use tracing::{info, warn};

use crate::audio::scanner::extract_physical_path_from_uri_or_path;
use crate::db::Database;
use crate::ecosystem::dual_storage;
use crate::ecosystem::lan_sync::{
    detect_local_ipv4, HandoffRequestWire, LanTransportCommandWire, NowPlayingWireSnapshot,
    LAN_PIN_HEADER, LAN_REL_HEADER, LIBRARY_PLAYLISTS_SYNCED_EVENT, MIN_FREE_SPACE_RESERVE_BYTES,
};
use crate::error::{AppError, AppResult};
use crate::models::{emit_event, EventSink, LocalAlbum, LocalTrack};

pub const PC_DEFAULT_HTTP_PORT: u16 = 28930;
pub const PC_DISCOVERY_UDP_PORT: u16 = 28931;
pub const PC_DISCOVER_PROBE_MAGIC: &[u8] = b"HIRESDESK_PC_DISCOVER_V1";
pub const PC_BEACON_MAGIC: &str = "HIRESDESK_PC_V1";
pub const PC_PAIRING_SECRET_KEY: &str = "pc_home_library_pairing_v1";
pub const PC_LIBRARY_DOWNLOAD_PROGRESS_EVENT: &str = "pc_library:download-progress";
pub const PC_LIBRARY_UPLOAD_PROGRESS_EVENT: &str = "pc_library:upload-progress";

const DOWNLOAD_CHUNK_BUF_BYTES: usize = 64 * 1024;
const UPLOAD_CHUNK_BUF_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PcSavedPairing {
    pub host: String,
    #[serde(default = "default_pc_http_port")]
    pub http_port: u16,
    pub pin: String,
    #[serde(default)]
    pub device_name: String,
    #[serde(default)]
    pub device_id: String,
}

const fn default_pc_http_port() -> u16 {
    PC_DEFAULT_HTTP_PORT
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PcDiscoveredHost {
    pub host: String,
    pub http_port: u16,
    pub device_name: String,
    pub device_id: String,
    pub protocol_version: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PcRemoteAlbum {
    pub id: String,
    pub title: String,
    pub artist: String,
    #[serde(default)]
    pub format_spec: String,
    #[serde(default)]
    pub format_badge: String,
    #[serde(default)]
    pub sample_rate: u32,
    #[serde(default)]
    pub bit_depth: u16,
    #[serde(default)]
    pub track_count: u32,
    #[serde(default)]
    pub total_duration_secs: f64,
    #[serde(default)]
    pub relative_path: String,
    #[serde(default)]
    pub folder_name: String,
    #[serde(default)]
    pub has_cover: bool,
    #[serde(default)]
    pub is_favorite: bool,
    #[serde(default)]
    pub total_bytes: u64,
    #[serde(default)]
    pub cover_url: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PcRemoteTrack {
    pub id: String,
    pub album_id: String,
    pub title: String,
    pub artist: String,
    #[serde(default)]
    pub album: String,
    #[serde(default)]
    pub track_no: u32,
    #[serde(default = "default_disc_one")]
    pub disc_no: u32,
    #[serde(default)]
    pub file_name: String,
    #[serde(default)]
    pub relative_path: String,
    #[serde(default)]
    pub format: String,
    #[serde(default)]
    pub sample_rate: u32,
    #[serde(default)]
    pub bit_depth: u16,
    #[serde(default)]
    pub bitrate_kbps: u32,
    #[serde(default)]
    pub duration_secs: f64,
    #[serde(default)]
    pub size_bytes: u64,
    #[serde(default)]
    pub is_favorite: bool,
    #[serde(default)]
    pub stream_url: String,
}

const fn default_disc_one() -> u32 {
    1
}

/// RAII drop guard deleting a temporary `.pcdlpart` / `.part` file on error, disk-full, or
/// async future cancellation unless `disarm()` is called after atomic `rename`.
pub(crate) struct TempPartFileGuard {
    path: Option<PathBuf>,
}

impl TempPartFileGuard {
    pub(crate) fn new(path: PathBuf) -> Self {
        Self { path: Some(path) }
    }

    pub(crate) fn disarm(&mut self) {
        self.path = None;
    }
}

impl Drop for TempPartFileGuard {
    fn drop(&mut self) {
        if let Some(p) = self.path.take() {
            let _ = std::fs::remove_file(p);
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PcRemoteAlbumDetail {
    pub album: PcRemoteAlbum,
    pub tracks: Vec<PcRemoteTrack>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PcRemotePlaylist {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub track_count: u32,
    #[serde(default)]
    pub tracks: Vec<PcRemoteTrack>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PcLibrarySnapshot {
    pub connected: bool,
    pub host: Option<String>,
    pub http_port: u16,
    pub device_name: Option<String>,
    pub device_id: Option<String>,
    pub album_count: usize,
    pub track_count: u32,
    pub albums: Vec<PcRemoteAlbum>,
    #[serde(default)]
    pub playlists: Vec<PcRemotePlaylist>,
    pub has_saved_pairing: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PcDownloadAlbumResult {
    pub album_id: String,
    pub album_title: String,
    pub dest_dir: String,
    pub downloaded_tracks: u32,
    pub total_tracks: u32,
    pub bytes_written: u64,
    pub cover_saved: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawUdpBeacon {
    #[serde(default)]
    magic: String,
    #[serde(default, alias = "device_name", alias = "name")]
    device_name: String,
    #[serde(default, alias = "device_id")]
    device_id: String,
    #[serde(default = "default_pc_http_port", alias = "http_port", alias = "port")]
    http_port: u16,
    #[serde(default = "default_proto_v1", alias = "protocol_version")]
    protocol_version: u32,
}

const fn default_proto_v1() -> u32 {
    1
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawPcAlbum {
    #[serde(default, alias = "albumId", alias = "album_id")]
    id: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    artist: String,
    #[serde(default, alias = "format_spec")]
    format_spec: String,
    #[serde(default, alias = "format_badge")]
    format_badge: String,
    #[serde(default, alias = "sample_rate")]
    sample_rate: u32,
    #[serde(default, alias = "bit_depth")]
    bit_depth: u16,
    #[serde(default, alias = "track_count")]
    track_count: u32,
    #[serde(default, alias = "durationSecs", alias = "total_duration_secs")]
    total_duration_secs: f64,
    #[serde(default, alias = "relative_path", alias = "relPath")]
    relative_path: Option<String>,
    #[serde(default, alias = "relative_dir")]
    relative_dir: Option<String>,
    #[serde(default, alias = "folder_name")]
    folder_name: String,
    #[serde(default, alias = "has_cover")]
    has_cover: Option<bool>,
    #[serde(default, alias = "is_favorite")]
    is_favorite: bool,
    #[serde(default, alias = "sizeBytes", alias = "total_bytes")]
    total_bytes: u64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawPcTrack {
    #[serde(default, alias = "trackId", alias = "track_id")]
    id: String,
    #[serde(default, alias = "album_id")]
    album_id: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    artist: String,
    #[serde(default)]
    album: String,
    #[serde(default, alias = "track_no")]
    track_no: u32,
    #[serde(default = "default_disc_one", alias = "disc_no")]
    disc_no: u32,
    #[serde(default, alias = "file_name")]
    file_name: String,
    #[serde(default, alias = "relative_path", alias = "path")]
    relative_path: String,
    #[serde(default)]
    format: String,
    #[serde(default, alias = "sample_rate")]
    sample_rate: u32,
    #[serde(default, alias = "bit_depth")]
    bit_depth: u16,
    #[serde(default, alias = "bitrate_kbps")]
    bitrate_kbps: u32,
    #[serde(default, alias = "duration_secs")]
    duration_secs: f64,
    #[serde(default, alias = "size_bytes")]
    size_bytes: u64,
    #[serde(default, alias = "is_favorite")]
    is_favorite: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawPcPlaylist {
    #[serde(default)]
    id: String,
    #[serde(default)]
    name: String,
    #[serde(default, alias = "track_count")]
    track_count: u32,
    #[serde(default)]
    tracks: Vec<RawPcTrack>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawPcPlaylistsResp {
    #[serde(default)]
    playlists: Vec<RawPcPlaylist>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawPcLibraryResp {
    #[serde(default, alias = "device_name")]
    device_name: Option<String>,
    #[serde(default, alias = "device_id")]
    device_id: Option<String>,
    #[serde(default, alias = "track_count")]
    track_count: Option<u32>,
    #[serde(default)]
    albums: Vec<RawPcAlbum>,
    #[serde(default)]
    playlists: Vec<RawPcPlaylist>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawPcAlbumDetailResp {
    album: Option<RawPcAlbum>,
    #[serde(default)]
    tracks: Vec<RawPcTrack>,
}

#[derive(Default)]
struct PcClientSessionState {
    active_pairing: Option<PcSavedPairing>,
    cached_albums: Vec<PcRemoteAlbum>,
    cached_album_details: HashMap<String, PcRemoteAlbumDetail>,
    cached_playlists: Vec<PcRemotePlaylist>,
    total_tracks: u32,
}

#[derive(Clone)]
pub struct PcHomeLibraryClient {
    http: Client,
    upload_http: Client,
    db: Database,
    sink: Arc<dyn EventSink>,
    state: Arc<Mutex<PcClientSessionState>>,
    upload_cancel: Arc<AtomicBool>,
}

impl PcHomeLibraryClient {
    pub fn new(db: Database, sink: Arc<dyn EventSink>) -> AppResult<Self> {
        let http = Client::builder()
            .no_proxy()
            .connect_timeout(Duration::from_secs(3))
            .read_timeout(Duration::from_secs(30))
            .pool_idle_timeout(Duration::from_secs(30))
            .pool_max_idle_per_host(4)
            .tcp_nodelay(true)
            .build()
            .map_err(|e| AppError::Network(format!("初始化局域网客户端失败: {e}")))?;

        let upload_http = Client::builder()
            .no_proxy()
            .connect_timeout(Duration::from_secs(8))
            .timeout(Duration::from_secs(600))
            .pool_idle_timeout(Duration::from_secs(30))
            .pool_max_idle_per_host(2)
            .tcp_nodelay(true)
            .build()
            .unwrap_or_else(|_| http.clone());

        Ok(Self {
            http,
            upload_http,
            db,
            sink,
            state: Arc::new(Mutex::new(PcClientSessionState::default())),
            upload_cancel: Arc::new(AtomicBool::new(false)),
        })
    }

    /// Cooperatively cancel an active `DAP -> PC` reverse archival upload on the next `64 KiB` chunk.
    pub fn cancel_upload(&self) {
        self.upload_cancel.store(true, Ordering::SeqCst);
    }

    /// Expose dedicated `.no_proxy()` LAN HTTP client for `ProgressiveCloudStager` range streaming.
    pub fn lan_http_client(&self) -> Client {
        self.http.clone()
    }

    pub fn load_saved_pairing(&self) -> Option<PcSavedPairing> {
        let raw = self.db.get_secret(PC_PAIRING_SECRET_KEY).ok().flatten()?;
        serde_json::from_str::<PcSavedPairing>(&raw).ok()
    }

    pub fn save_pairing(&self, pairing: &PcSavedPairing) -> AppResult<()> {
        let json = serde_json::to_string(pairing)?;
        self.db.set_secret(PC_PAIRING_SECRET_KEY, &json)
    }

    pub fn clear_saved_pairing(&self) -> AppResult<()> {
        self.db.delete_secret(PC_PAIRING_SECRET_KEY)
    }

    pub fn active_pairing(&self) -> Option<PcSavedPairing> {
        self.state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .active_pairing
            .clone()
    }

    pub fn snapshot(&self) -> PcLibrarySnapshot {
        let saved = self.load_saved_pairing().is_some();
        let st = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let (connected, host, http_port, device_name, device_id) = match &st.active_pairing {
            Some(p) => (
                true,
                Some(p.host.clone()),
                p.http_port,
                if p.device_name.is_empty() {
                    Some(p.host.clone())
                } else {
                    Some(p.device_name.clone())
                },
                (!p.device_id.is_empty()).then(|| p.device_id.clone()),
            ),
            None => (false, None, PC_DEFAULT_HTTP_PORT, None, None),
        };
        PcLibrarySnapshot {
            connected,
            host,
            http_port,
            device_name,
            device_id,
            album_count: st.cached_albums.len(),
            track_count: st.total_tracks,
            albums: st.cached_albums.clone(),
            playlists: st.cached_playlists.clone(),
            has_saved_pairing: saved,
        }
    }

    /// Broadcast UDP `"HIRESDESK_PC_DISCOVER_V1"` on port `udp_port` (default `28931`)
    /// and collect responding desktop PCs advertising `"HIRESDESK_PC_V1"`.
    pub fn discover_pcs_sync(
        &self,
        udp_port: u16,
        timeout: Duration,
    ) -> AppResult<Vec<PcDiscoveredHost>> {
        let sock = UdpSocket::bind("0.0.0.0:0")
            .map_err(|e| AppError::Network(format!("绑定 UDP 发现套接字失败: {e}")))?;
        let _ = sock.set_broadcast(true);
        let _ = sock.set_read_timeout(Some(Duration::from_millis(120)));

        let mut targets: Vec<SocketAddr> = vec![SocketAddr::V4(SocketAddrV4::new(
            Ipv4Addr::BROADCAST,
            udp_port,
        ))];
        if let Some(local_ip) = detect_local_ipv4() {
            if let Ok(ip) = local_ip.parse::<Ipv4Addr>() {
                let o = ip.octets();
                let subnet_bcast = Ipv4Addr::new(o[0], o[1], o[2], 255);
                targets.push(SocketAddr::V4(SocketAddrV4::new(subnet_bcast, udp_port)));
            }
        }
        // Also send direct unicast probe to previously paired PC IP (in case router filters broadcast)
        if let Some(saved) = self.load_saved_pairing() {
            if let Ok(ip) = saved.host.trim().parse::<Ipv4Addr>() {
                targets.push(SocketAddr::V4(SocketAddrV4::new(ip, udp_port)));
            }
        }
        // Also allow localhost discovery in tests / emulator loopback
        targets.push(SocketAddr::V4(SocketAddrV4::new(
            Ipv4Addr::LOCALHOST,
            udp_port,
        )));

        let mut dedup_targets = HashSet::new();
        for addr in &targets {
            if dedup_targets.insert(*addr) {
                let _ = sock.send_to(PC_DISCOVER_PROBE_MAGIC, addr);
            }
        }

        let deadline = std::time::Instant::now() + timeout;
        let mut second_burst_sent = false;
        let half_mark = std::time::Instant::now() + timeout / 2;
        let mut found: HashMap<String, PcDiscoveredHost> = HashMap::new();
        let mut buf = [0u8; 2048];

        while std::time::Instant::now() < deadline {
            if !second_burst_sent && std::time::Instant::now() >= half_mark {
                second_burst_sent = true;
                for addr in &dedup_targets {
                    let _ = sock.send_to(PC_DISCOVER_PROBE_MAGIC, addr);
                }
            }
            match sock.recv_from(&mut buf) {
                Ok((n, peer)) if n > 0 => {
                    if let Ok(beacon) = serde_json::from_slice::<RawUdpBeacon>(&buf[..n]) {
                        if beacon.magic.trim() == PC_BEACON_MAGIC {
                            let host = peer.ip().to_string();
                            let port = if beacon.http_port == 0 {
                                PC_DEFAULT_HTTP_PORT
                            } else {
                                beacon.http_port
                            };
                            let key = if beacon.device_id.trim().is_empty() {
                                format!("{host}:{port}")
                            } else {
                                beacon.device_id.trim().to_string()
                            };
                            let name = if beacon.device_name.trim().is_empty() {
                                format!("HiResDesk PC ({host})")
                            } else {
                                beacon.device_name.trim().to_string()
                            };
                            found.insert(
                                key,
                                PcDiscoveredHost {
                                    host,
                                    http_port: port,
                                    device_name: name,
                                    device_id: beacon.device_id.trim().to_string(),
                                    protocol_version: beacon.protocol_version.max(1),
                                },
                            );
                        }
                    }
                }
                Ok(_) => {}
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) => {}
                Err(_) => break,
            }
        }

        let mut list: Vec<PcDiscoveredHost> = found.into_values().collect();
        list.sort_by(|a, b| a.device_name.cmp(&b.device_name).then(a.host.cmp(&b.host)));
        Ok(list)
    }

    /// Connect to a PC Home Library (`host:port` + 4-digit PIN), verify PIN via `GET /api/library`,
    /// persist encrypted credentials into `kv_secrets`, and return the live library snapshot.
    pub async fn connect_and_fetch_library(
        &self,
        raw_host: &str,
        port_opt: Option<u16>,
        pin: &str,
        device_name_hint: Option<&str>,
    ) -> AppResult<PcLibrarySnapshot> {
        let (host, port) = parse_host_and_port(raw_host, port_opt.unwrap_or(PC_DEFAULT_HTTP_PORT))?;
        let clean_pin = pin.trim();
        if clean_pin.is_empty() {
            return Err(AppError::InvalidInput("请输入电脑端显示的配对 PIN 码".to_string()));
        }

        let url = format!(
            "http://{host}:{port}/api/library?pin={}",
            urlencoding::encode(clean_pin)
        );
        let resp = self
            .http
            .get(&url)
            .header(LAN_PIN_HEADER, clean_pin)
            .send()
            .await
            .map_err(|e| AppError::Network(format!("无法连接电脑曲库 ({host}:{port}): {e}")))?;

        let status = resp.status();
        if status.as_u16() == 401 || status.as_u16() == 403 {
            return Err(AppError::InvalidInput(
                "配对 PIN 码错误，请核对电脑端显示的 4 位配对码".to_string(),
            ));
        }
        if !status.is_success() {
            return Err(AppError::Network(format!(
                "电脑曲库返回异常状态 HTTP {}",
                status.as_u16()
            )));
        }

        let parsed: RawPcLibraryResp = resp
            .json()
            .await
            .map_err(|e| AppError::Parse(format!("解析电脑曲库清单失败: {e}")))?;

        let dev_name = parsed
            .device_name
            .filter(|s| !s.trim().is_empty())
            .or_else(|| device_name_hint.map(str::trim).filter(|s| !s.is_empty()).map(str::to_string))
            .unwrap_or_else(|| format!("HiResDesk PC ({host})"));
        let dev_id = parsed.device_id.unwrap_or_default();

        let albums: Vec<PcRemoteAlbum> = parsed
            .albums
            .into_iter()
            .map(|raw| convert_raw_pc_album(raw, &host, port, clean_pin))
            .collect();
        let embedded_playlists: Vec<PcRemotePlaylist> = parsed
            .playlists
            .into_iter()
            .map(|raw| convert_raw_pc_playlist(raw, &host, port, clean_pin))
            .collect();
        let total_tracks = parsed.track_count.unwrap_or_else(|| {
            albums.iter().map(|a| a.track_count).sum()
        });

        let pairing = PcSavedPairing {
            host: host.clone(),
            http_port: port,
            pin: clean_pin.to_string(),
            device_name: dev_name,
            device_id: dev_id,
        };
        if let Err(err) = self.save_pairing(&pairing) {
            warn!("Failed persisting encrypted PC Home Library pairing: {err}");
        }

        {
            let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
            st.active_pairing = Some(pairing);
            st.cached_albums = albums;
            st.cached_album_details.clear();
            st.cached_playlists = embedded_playlists;
            st.total_tracks = total_tracks;
        }

        // Best-effort refresh full playlists with tracks from `GET /api/playlists`
        let _ = self.fetch_pc_playlists().await;

        info!("Connected to PC Home Library {host}:{port}");
        Ok(self.snapshot())
    }

    pub async fn auto_reconnect(&self) -> AppResult<PcLibrarySnapshot> {
        if let Some(active) = self.active_pairing() {
            return self
                .connect_and_fetch_library(
                    &active.host,
                    Some(active.http_port),
                    &active.pin,
                    Some(&active.device_name),
                )
                .await;
        }
        let Some(saved) = self.load_saved_pairing() else {
            return Ok(self.snapshot());
        };
        self.connect_and_fetch_library(
            &saved.host,
            Some(saved.http_port),
            &saved.pin,
            Some(&saved.device_name),
        )
        .await
    }

    pub fn disconnect(&self, forget_saved: bool) -> AppResult<PcLibrarySnapshot> {
        {
            let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
            st.active_pairing = None;
            st.cached_albums.clear();
            st.cached_album_details.clear();
            st.cached_playlists.clear();
            st.total_tracks = 0;
        }
        if forget_saved {
            let _ = self.clear_saved_pairing();
        }
        Ok(self.snapshot())
    }

    pub async fn fetch_album_detail(&self, album_id: &str) -> AppResult<PcRemoteAlbumDetail> {
        let pairing = self
            .active_pairing()
            .ok_or_else(|| AppError::InvalidInput("尚未连接电脑曲库".to_string()))?;
        let url = format!(
            "http://{}:{}/api/album?id={}&pin={}",
            pairing.host,
            pairing.http_port,
            urlencoding::encode(album_id),
            urlencoding::encode(&pairing.pin),
        );
        let resp = self
            .http
            .get(&url)
            .header(LAN_PIN_HEADER, &pairing.pin)
            .send()
            .await
            .map_err(|e| AppError::Network(format!("获取电脑专辑详情失败: {e}")))?;

        if !resp.status().is_success() {
            return Err(AppError::Network(format!(
                "获取电脑专辑详情失败 (HTTP {})",
                resp.status().as_u16()
            )));
        }

        let parsed: RawPcAlbumDetailResp = resp
            .json()
            .await
            .map_err(|e| AppError::Parse(format!("解析电脑专辑详情失败: {e}")))?;

        let album = match parsed.album {
            Some(raw) => convert_raw_pc_album(raw, &pairing.host, pairing.http_port, &pairing.pin),
            None => self
                .state
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .cached_albums
                .iter()
                .find(|a| a.id == album_id)
                .cloned()
                .ok_or_else(|| AppError::NotFound("未找到电脑专辑元数据".to_string()))?,
        };

        let tracks: Vec<PcRemoteTrack> = parsed
            .tracks
            .into_iter()
            .map(|raw| {
                let tid = raw.id.clone();
                let stream_url = format!(
                    "http://{}:{}/api/stream?trackId={}&pin={}",
                    pairing.host,
                    pairing.http_port,
                    urlencoding::encode(&tid),
                    urlencoding::encode(&pairing.pin),
                );
                PcRemoteTrack {
                    id: tid,
                    album_id: if raw.album_id.is_empty() {
                        album.id.clone()
                    } else {
                        raw.album_id
                    },
                    title: raw.title,
                    artist: if raw.artist.is_empty() {
                        album.artist.clone()
                    } else {
                        raw.artist
                    },
                    album: if raw.album.is_empty() {
                        album.title.clone()
                    } else {
                        raw.album
                    },
                    track_no: raw.track_no,
                    disc_no: raw.disc_no.max(1),
                    file_name: raw.file_name,
                    relative_path: raw.relative_path,
                    format: raw.format,
                    sample_rate: raw.sample_rate,
                    bit_depth: raw.bit_depth,
                    bitrate_kbps: raw.bitrate_kbps,
                    duration_secs: raw.duration_secs,
                    size_bytes: raw.size_bytes,
                    is_favorite: raw.is_favorite,
                    stream_url,
                }
            })
            .collect();

        let detail = PcRemoteAlbumDetail { album, tracks };
        {
            let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
            st.cached_album_details
                .insert(album_id.to_string(), detail.clone());
        }
        Ok(detail)
    }

    pub fn cached_album_detail(&self, album_id: &str) -> Option<PcRemoteAlbumDetail> {
        self.state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .cached_album_details
            .get(album_id)
            .cloned()
    }

    /// Download a complete PC album into `<target_music_root>/<Artist>/<Album>/` in `64 KiB`
    /// streaming chunks (`<= 128 KiB` RAM) with cover artwork, returning destination folder for
    /// immediate incremental library scan. Always emits a terminal progress event on failure
    /// and cleans up any incomplete `.pcdlpart` / `.part` file via RAII drop guard.
    pub async fn download_album_to_local(
        &self,
        album_id: &str,
        target_music_root: &Path,
    ) -> AppResult<PcDownloadAlbumResult> {
        let pairing = self
            .active_pairing()
            .ok_or_else(|| AppError::InvalidInput("尚未连接电脑曲库".to_string()))?;
        let detail = self.fetch_album_detail(album_id).await?;
        if detail.tracks.is_empty() {
            return Err(AppError::InvalidInput("该电脑专辑下没有可下载音轨".to_string()));
        }

        let (total_space, free_space, _) = dual_storage::query_volume_space(target_music_root);
        let est_bytes: u64 = detail.tracks.iter().map(|t| t.size_bytes).sum();
        if total_space > 0
            && free_space < est_bytes.saturating_add(MIN_FREE_SPACE_RESERVE_BYTES)
        {
            return Err(AppError::Io("目标存储剩余空间不足，无法离线缓存该专辑".to_string()));
        }

        let artist_dir = sanitize_fs_segment(&detail.album.artist, "Unknown Artist");
        let album_dir = sanitize_fs_segment(&detail.album.title, "Unknown Album");
        let dest_album_dir = target_music_root.join(&artist_dir).join(&album_dir);
        fs::create_dir_all(&dest_album_dir).await?;

        let total_tracks = detail.tracks.len() as u32;
        let mut completed_tracks = 0u32;
        let mut total_written = 0u64;

        emit_event(
            self.sink.as_ref(),
            PC_LIBRARY_DOWNLOAD_PROGRESS_EVENT,
            &serde_json::json!({
                "albumId": detail.album.id,
                "albumTitle": detail.album.title,
                "completedTracks": 0,
                "totalTracks": total_tracks,
                "bytesDownloaded": 0,
                "done": false,
                "error": serde_json::Value::Null,
            }),
        );

        let multi_disc = detail
            .tracks
            .iter()
            .map(|t| t.disc_no.max(1))
            .collect::<HashSet<_>>()
            .len()
            > 1;

        for (idx, tr) in detail.tracks.iter().enumerate() {
            let track_res: AppResult<()> = async {
                let track_dir = if multi_disc {
                    let d = dest_album_dir.join(format!("CD{}", tr.disc_no.max(1)));
                    fs::create_dir_all(&d).await?;
                    d
                } else {
                    dest_album_dir.clone()
                };

                let raw_name = if !tr.file_name.trim().is_empty() {
                    tr.file_name.trim().to_string()
                } else {
                    let ext = infer_ext_from_format(&tr.format);
                    format!(
                        "{:02} {}.{}",
                        if tr.track_no > 0 { tr.track_no } else { (idx + 1) as u32 },
                        sanitize_fs_segment(&tr.title, "Track"),
                        ext
                    )
                };
                let clean_name = sanitize_fs_segment(&raw_name, &format!("{:02}.flac", idx + 1));
                let final_path = track_dir.join(&clean_name);
                let tmp_path = track_dir.join(format!(".{clean_name}.pcdlpart"));

                let resp = self
                    .http
                    .get(&tr.stream_url)
                    .header(LAN_PIN_HEADER, &pairing.pin)
                    .send()
                    .await
                    .map_err(|e| AppError::Network(format!("下载音轨失败 ({clean_name}): {e}")))?;

                if !resp.status().is_success() {
                    return Err(AppError::Network(format!(
                        "下载音轨失败 ({clean_name}): HTTP {}",
                        resp.status().as_u16()
                    )));
                }

                let mut part_guard = TempPartFileGuard::new(tmp_path.clone());
                let file = File::create(&tmp_path).await?;
                let mut writer = BufWriter::with_capacity(DOWNLOAD_CHUNK_BUF_BYTES, file);
                let mut byte_stream = resp.bytes_stream();
                while let Some(chunk_res) = byte_stream.next().await {
                    let chunk = chunk_res.map_err(|e| {
                        AppError::Network(format!("读取流数据中断 ({clean_name}): {e}"))
                    })?;
                    writer.write_all(&chunk).await?;
                    total_written = total_written.saturating_add(chunk.len() as u64);
                }
                writer.flush().await?;
                let inner = writer.into_inner();
                inner.sync_all().await?;
                drop(inner);

                if final_path.exists() {
                    let _ = fs::remove_file(&final_path).await;
                }
                fs::rename(&tmp_path, &final_path).await?;
                part_guard.disarm();
                Ok(())
            }
            .await;

            if let Err(err) = track_res {
                emit_event(
                    self.sink.as_ref(),
                    PC_LIBRARY_DOWNLOAD_PROGRESS_EVENT,
                    &serde_json::json!({
                        "albumId": detail.album.id,
                        "albumTitle": detail.album.title,
                        "completedTracks": completed_tracks,
                        "totalTracks": total_tracks,
                        "bytesDownloaded": total_written,
                        "done": true,
                        "error": err.to_string(),
                    }),
                );
                return Err(err);
            }

            completed_tracks = completed_tracks.saturating_add(1);
            emit_event(
                self.sink.as_ref(),
                PC_LIBRARY_DOWNLOAD_PROGRESS_EVENT,
                &serde_json::json!({
                    "albumId": detail.album.id,
                    "albumTitle": detail.album.title,
                    "completedTracks": completed_tracks,
                    "totalTracks": total_tracks,
                    "bytesDownloaded": total_written,
                    "done": false,
                    "error": serde_json::Value::Null,
                }),
            );
        }

        // Best-effort bounded streaming cover artwork download (<= 16 MiB) with atomic rename.
        const MAX_COVER_BYTES: usize = 16 * 1024 * 1024;
        let mut cover_saved = false;
        if let Some(ref cover_url) = detail.album.cover_url {
            if let Ok(c_resp) = self
                .http
                .get(cover_url)
                .header(LAN_PIN_HEADER, &pairing.pin)
                .send()
                .await
            {
                if c_resp.status().is_success()
                    && c_resp
                        .content_length()
                        .is_none_or(|cl| cl > 0 && cl <= MAX_COVER_BYTES as u64)
                {
                    let ext = c_resp
                        .headers()
                        .get(reqwest::header::CONTENT_TYPE)
                        .and_then(|v| v.to_str().ok())
                        .map(|ct| {
                            if ct.contains("png") {
                                "png"
                            } else if ct.contains("webp") {
                                "webp"
                            } else {
                                "jpg"
                            }
                        })
                        .unwrap_or("jpg");
                    let cover_dest = dest_album_dir.join(format!("cover.{ext}"));
                    let cover_tmp = dest_album_dir.join(format!(
                        ".cover_tmp_{}.part",
                        uuid::Uuid::new_v4().simple()
                    ));
                    let mut cover_guard = TempPartFileGuard::new(cover_tmp.clone());
                    if let Ok(cf) = File::create(&cover_tmp).await {
                        let mut c_writer = BufWriter::with_capacity(DOWNLOAD_CHUNK_BUF_BYTES, cf);
                        let mut c_stream = c_resp.bytes_stream();
                        let mut c_written: usize = 0;
                        let mut c_ok = true;
                        while let Some(chunk_res) = c_stream.next().await {
                            match chunk_res {
                                Ok(chunk) => {
                                    c_written = c_written.saturating_add(chunk.len());
                                    if c_written > MAX_COVER_BYTES
                                        || c_writer.write_all(&chunk).await.is_err()
                                    {
                                        c_ok = false;
                                        break;
                                    }
                                }
                                Err(_) => {
                                    c_ok = false;
                                    break;
                                }
                            }
                        }
                        if c_ok && c_written > 0 && c_writer.flush().await.is_ok() {
                            drop(c_writer);
                            if cover_dest.exists() {
                                let _ = fs::remove_file(&cover_dest).await;
                            }
                            if fs::rename(&cover_tmp, &cover_dest).await.is_ok() {
                                cover_guard.disarm();
                                cover_saved = true;
                            }
                        }
                    }
                }
            }
        }

        emit_event(
            self.sink.as_ref(),
            PC_LIBRARY_DOWNLOAD_PROGRESS_EVENT,
            &serde_json::json!({
                "albumId": detail.album.id,
                "albumTitle": detail.album.title,
                "completedTracks": completed_tracks,
                "totalTracks": total_tracks,
                "bytesDownloaded": total_written,
                "done": true,
                "error": serde_json::Value::Null,
            }),
        );

        Ok(PcDownloadAlbumResult {
            album_id: detail.album.id,
            album_title: detail.album.title,
            dest_dir: dest_album_dir.to_string_lossy().into_owned(),
            downloaded_tracks: completed_tracks,
            total_tracks,
            bytes_written: total_written,
            cover_saved,
        })
    }

    /// Bidirectional favorites merge with connected PC Home Library (`POST /api/favorites/sync`).
    pub async fn sync_favorites_with_pc(&self) -> AppResult<serde_json::Value> {
        let pairing = self
            .active_pairing()
            .ok_or_else(|| AppError::InvalidInput("尚未连接电脑曲库".to_string()))?;

        let db_clone = self.db.clone();
        let outgoing_payload = tokio::task::spawn_blocking(move || -> AppResult<serde_json::Value> {
            let fav_tracks = db_clone.list_favorite_tracks().unwrap_or_default();
            let all_albums = db_clone.list_local_albums(None, None, false).unwrap_or_default();
            let mut album_names: HashMap<String, String> = HashMap::with_capacity(all_albums.len());
            let mut fav_albums = Vec::new();
            for a in all_albums {
                album_names.insert(a.id.clone(), a.title.clone());
                if a.is_favorite {
                    fav_albums.push(a);
                }
            }
            let tracks_json: Vec<serde_json::Value> = fav_tracks
                .iter()
                .map(|t| {
                    let alb_title = album_names.get(&t.album_id).cloned().unwrap_or_default();
                    serde_json::json!({
                        "relativePath": Path::new(&t.file_path).file_name().and_then(|n| n.to_str()).unwrap_or(""),
                        "title": t.title,
                        "artist": t.artist,
                        "album": alb_title,
                    })
                })
                .collect();
            let albums_json: Vec<serde_json::Value> = fav_albums
                .iter()
                .map(|a| {
                    serde_json::json!({
                        "relativePath": Path::new(&a.folder_path).file_name().and_then(|n| n.to_str()).unwrap_or(&a.title),
                        "title": a.title,
                        "artist": a.artist,
                    })
                })
                .collect();
            Ok(serde_json::json!({
                "tracks": tracks_json,
                "albums": albums_json,
            }))
        })
        .await
        .map_err(|e| AppError::Internal(format!("读取本机收藏失败: {e}")))??;

        let url = format!(
            "http://{}:{}/api/favorites/sync?pin={}",
            pairing.host,
            pairing.http_port,
            urlencoding::encode(&pairing.pin),
        );
        let resp = self
            .http
            .post(&url)
            .header(LAN_PIN_HEADER, &pairing.pin)
            .json(&outgoing_payload)
            .send()
            .await
            .map_err(|e| AppError::Network(format!("同步电脑收藏失败: {e}")))?;
        if !resp.status().is_success() {
            return Err(AppError::Network(format!(
                "电脑端同步收藏返回 HTTP {}",
                resp.status().as_u16()
            )));
        }

        let merged: serde_json::Value = resp
            .json()
            .await
            .map_err(|e| AppError::Parse(format!("解析收藏同步结果失败: {e}")))?;

        // Merge returned PC favorites back into local SQLite
        let db_merge = self.db.clone();
        let merged_clone = merged.clone();
        let (local_added_tracks, local_added_albums) =
            tokio::task::spawn_blocking(move || -> AppResult<(usize, usize)> {
                let all_albums = db_merge.list_local_albums(None, None, false)?;
                let mut album_by_meta: HashMap<(String, String), String> =
                    HashMap::with_capacity(all_albums.len());
                for alb in &all_albums {
                    let k = (norm_token(&alb.title), norm_token(&alb.artist));
                    if !k.0.is_empty() {
                        album_by_meta.entry(k).or_insert_with(|| alb.id.clone());
                    }
                }
                let all_tracks = db_merge.list_all_local_tracks_batch()?;
                let mut track_by_meta: HashMap<(String, String), String> =
                    HashMap::with_capacity(all_tracks.len());
                for tr in all_tracks {
                    let tk = (norm_token(&tr.title), norm_token(&tr.artist));
                    if !tk.0.is_empty() {
                        track_by_meta.entry(tk).or_insert_with(|| tr.id.clone());
                    }
                }
                let mut t_ids = Vec::new();
                if let Some(arr) = merged_clone.get("tracks").and_then(|v| v.as_array()) {
                    for item in arr {
                        let t = item.get("title").and_then(|v| v.as_str()).unwrap_or("");
                        let a = item.get("artist").and_then(|v| v.as_str()).unwrap_or("");
                        if let Some(id) = track_by_meta.get(&(norm_token(t), norm_token(a))) {
                            t_ids.push(id.clone());
                        }
                    }
                }
                let mut a_ids = Vec::new();
                if let Some(arr) = merged_clone.get("albums").and_then(|v| v.as_array()) {
                    for item in arr {
                        let t = item.get("title").and_then(|v| v.as_str()).unwrap_or("");
                        let a = item.get("artist").and_then(|v| v.as_str()).unwrap_or("");
                        if let Some(id) = album_by_meta.get(&(norm_token(t), norm_token(a))) {
                            a_ids.push(id.clone());
                        }
                    }
                }
                let added_t = db_merge.set_tracks_favorite_batch(&t_ids, true)?;
                let added_a = db_merge.set_albums_favorite_batch(&a_ids, true)?;
                Ok((added_t, added_a))
            })
            .await
            .map_err(|e| AppError::Internal(format!("写入本机收藏失败: {e}")))??;

        Ok(serde_json::json!({
            "ok": true,
            "localAddedTracks": local_added_tracks,
            "localAddedAlbums": local_added_albums,
            "remoteAddedTracks": merged.get("addedTracks").and_then(|v| v.as_u64()).unwrap_or(0),
            "remoteAddedAlbums": merged.get("addedAlbums").and_then(|v| v.as_u64()).unwrap_or(0),
        }))
    }

    pub fn cached_playlists(&self) -> Vec<PcRemotePlaylist> {
        self.state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .cached_playlists
            .clone()
    }

    /// Fetch remote playlists (`GET /api/playlists`) from the connected PC Home Library.
    pub async fn fetch_pc_playlists(&self) -> AppResult<Vec<PcRemotePlaylist>> {
        let pairing = self
            .active_pairing()
            .ok_or_else(|| AppError::InvalidInput("尚未连接电脑曲库".to_string()))?;
        let url = format!(
            "http://{}:{}/api/playlists?pin={}",
            pairing.host,
            pairing.http_port,
            urlencoding::encode(&pairing.pin),
        );
        let resp = match self
            .http
            .get(&url)
            .header(LAN_PIN_HEADER, &pairing.pin)
            .send()
            .await
        {
            Ok(r) => r,
            Err(e) => return Err(AppError::Network(format!("获取电脑歌单失败: {e}"))),
        };
        if resp.status().as_u16() == 404 || resp.status().as_u16() == 405 {
            return Ok(self.cached_playlists());
        }
        if !resp.status().is_success() {
            return Err(AppError::Network(format!(
                "获取电脑歌单失败 (HTTP {})",
                resp.status().as_u16()
            )));
        }
        let parsed: RawPcPlaylistsResp = resp
            .json()
            .await
            .map_err(|e| AppError::Parse(format!("解析电脑歌单列表失败: {e}")))?;
        let playlists: Vec<PcRemotePlaylist> = parsed
            .playlists
            .into_iter()
            .map(|raw| convert_raw_pc_playlist(raw, &pairing.host, pairing.http_port, &pairing.pin))
            .collect();
        {
            let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
            st.cached_playlists = playlists.clone();
        }
        Ok(playlists)
    }

    /// Bidirectional playlist sync: pulls PC playlists into local SQLite (linking any locally
    /// stored tracks while keeping wireless stream mapping in `cached_playlists`) and pushes
    /// local DAP playlists to PC via `POST /api/playlists/sync`.
    pub async fn sync_playlists_with_pc(&self) -> AppResult<serde_json::Value> {
        let pairing = self
            .active_pairing()
            .ok_or_else(|| AppError::InvalidInput("尚未连接电脑曲库".to_string()))?;

        let remote_playlists = self.fetch_pc_playlists().await.unwrap_or_default();

        // 1. Pull remote playlists into local SQLite
        let db_pull = self.db.clone();
        let remote_for_pull = remote_playlists.clone();
        let (pulled_playlists, matched_local_tracks) = tokio::task::spawn_blocking(move || -> AppResult<(usize, usize)> {
            let all_albums = db_pull.list_local_albums(None, None, false)?;
            let mut album_titles: HashMap<String, String> = HashMap::with_capacity(all_albums.len());
            for alb in &all_albums {
                album_titles.insert(alb.id.clone(), alb.title.clone());
            }
            let all_tracks = db_pull.list_all_local_tracks_batch()?;
            let mut track_by_rel: HashMap<String, String> = HashMap::with_capacity(all_tracks.len() * 2);
            let mut track_by_ta: HashMap<(String, String), String> = HashMap::with_capacity(all_tracks.len());
            let mut track_by_atn: HashMap<(String, u32), String> = HashMap::with_capacity(all_tracks.len());
            for tr in all_tracks {
                let phys = crate::audio::scanner::extract_physical_path_from_uri_or_path(&tr.file_path);
                let phys_norm = phys.to_string_lossy().replace('\\', "/").to_ascii_lowercase();
                if let Some(fname) = phys.file_name().and_then(|n| n.to_str()) {
                    let fk = fname.trim().to_ascii_lowercase();
                    if !fk.is_empty() {
                        track_by_rel.entry(fk).or_insert_with(|| tr.id.clone());
                    }
                }
                let segs: Vec<&str> = phys_norm.split('/').filter(|s| !s.is_empty()).collect();
                if segs.len() >= 2 {
                    let s2 = format!("{}/{}", segs[segs.len() - 2], segs[segs.len() - 1]);
                    track_by_rel.entry(s2).or_insert_with(|| tr.id.clone());
                }
                let tn = norm_token(&tr.title);
                let an = norm_token(&tr.artist);
                if !tn.is_empty() {
                    track_by_ta.entry((tn, an)).or_insert_with(|| tr.id.clone());
                }
                if let Some(alb_title) = album_titles.get(&tr.album_id) {
                    let aln = norm_token(alb_title);
                    if !aln.is_empty() && tr.track_no > 0 {
                        track_by_atn.entry((aln, tr.track_no)).or_insert_with(|| tr.id.clone());
                    }
                }
            }

            let existing = db_pull.list_playlists().unwrap_or_default();
            let mut pulled = 0usize;
            let mut matched_total = 0usize;
            for rpl in &remote_for_pull {
                let name = rpl.name.trim();
                if name.is_empty() {
                    continue;
                }
                let mut local_ids = Vec::new();
                for tr in &rpl.tracks {
                    let rel_norm = tr.relative_path.trim().replace('\\', "/").to_ascii_lowercase();
                    let segs: Vec<&str> = rel_norm.split('/').filter(|s| !s.is_empty()).collect();
                    let s2 = if segs.len() >= 2 {
                        Some(format!("{}/{}", segs[segs.len() - 2], segs[segs.len() - 1]))
                    } else {
                        None
                    };
                    let fn_key = tr.file_name.trim().to_ascii_lowercase();
                    let resolved = s2
                        .as_deref()
                        .and_then(|k| track_by_rel.get(k))
                        .or_else(|| (!fn_key.is_empty()).then(|| track_by_rel.get(&fn_key)).flatten())
                        .or_else(|| {
                            let tn = norm_token(&tr.title);
                            let an = norm_token(&tr.artist);
                            (!tn.is_empty()).then(|| track_by_ta.get(&(tn, an))).flatten()
                        })
                        .or_else(|| {
                            let aln = norm_token(&tr.album);
                            (!aln.is_empty() && tr.track_no > 0)
                                .then(|| track_by_atn.get(&(aln, tr.track_no)))
                                .flatten()
                        });
                    if let Some(tid) = resolved {
                        local_ids.push(tid.clone());
                    }
                }

                let target_pl = if let Some(ex) = existing.iter().find(|p| p.name.trim().eq_ignore_ascii_case(name)) {
                    ex.clone()
                } else {
                    db_pull.create_playlist(name)?
                };
                if !local_ids.is_empty() {
                    let _ = db_pull.replace_playlist_tracks(&target_pl.id, &local_ids)?;
                    matched_total = matched_total.saturating_add(local_ids.len());
                }
                pulled = pulled.saturating_add(1);
            }
            Ok((pulled, matched_total))
        })
        .await
        .map_err(|e| AppError::Internal(format!("写入同步歌单失败: {e}")))??;

        // 2. Push local DAP playlists to PC `POST /api/playlists/sync` (best-effort if PC supports it)
        let db_push = self.db.clone();
        let outgoing_playlists = tokio::task::spawn_blocking(move || -> AppResult<Vec<serde_json::Value>> {
            let playlists = db_push.list_playlists().unwrap_or_default();
            let albums = db_push.list_local_albums(None, None, false).unwrap_or_default();
            let album_titles: HashMap<String, String> =
                albums.into_iter().map(|a| (a.id, a.title)).collect();
            let mut items = Vec::with_capacity(playlists.len());
            for pl in playlists {
                let tracks = db_push.get_playlist_tracks(&pl.id).unwrap_or_default();
                let mut m3u_lines = vec!["#EXTM3U".to_string()];
                let mut tr_json = Vec::with_capacity(tracks.len());
                for tr in tracks {
                    let phys = crate::audio::scanner::extract_physical_path_from_uri_or_path(&tr.file_path);
                    let fname = phys.file_name().and_then(|n| n.to_str()).unwrap_or(&tr.title).to_string();
                    m3u_lines.push(fname.clone());
                    let alb_title = album_titles.get(&tr.album_id).cloned().unwrap_or_default();
                    tr_json.push(serde_json::json!({
                        "rel": fname,
                        "title": tr.title,
                        "artist": tr.artist,
                        "album": alb_title,
                        "trackNo": tr.track_no,
                    }));
                }
                items.push(serde_json::json!({
                    "name": pl.name,
                    "m3u8": m3u_lines.join("\n"),
                    "tracks": tr_json,
                    "replace": false,
                }));
            }
            Ok(items)
        })
        .await
        .map_err(|e| AppError::Internal(format!("读取本机歌单失败: {e}")))??;

        let mut pushed_playlists = 0usize;
        if !outgoing_playlists.is_empty() {
            let sync_url = format!(
                "http://{}:{}/api/playlists/sync?pin={}",
                pairing.host,
                pairing.http_port,
                urlencoding::encode(&pairing.pin),
            );
            if let Ok(resp) = self
                .http
                .post(&sync_url)
                .header(LAN_PIN_HEADER, &pairing.pin)
                .json(&serde_json::json!({ "playlists": outgoing_playlists }))
                .send()
                .await
            {
                if resp.status().is_success() {
                    if let Ok(val) = resp.json::<serde_json::Value>().await {
                        pushed_playlists = val
                            .get("syncedPlaylists")
                            .and_then(|v| v.as_array())
                            .map(|a| a.len())
                            .unwrap_or(outgoing_playlists.len());
                    }
                }
            }
        }

        if pulled_playlists > 0 {
            emit_event(
                self.sink.as_ref(),
                LIBRARY_PLAYLISTS_SYNCED_EVENT,
                &serde_json::json!({
                    "syncedCount": pulled_playlists,
                    "source": "pc_home_library",
                }),
            );
        }

        Ok(serde_json::json!({
            "ok": true,
            "pulledPlaylists": pulled_playlists,
            "pushedPlaylists": pushed_playlists,
            "matchedLocalTracks": matched_local_tracks,
            "remotePlaylists": remote_playlists,
        }))
    }

    /// Fetch live now-playing snapshot from the connected PC (`GET /api/now-playing`).
    pub async fn fetch_pc_now_playing(&self) -> AppResult<(PcSavedPairing, NowPlayingWireSnapshot)> {
        let pairing = self
            .active_pairing()
            .ok_or_else(|| AppError::InvalidInput("尚未连接电脑曲库".to_string()))?;
        let url = format!(
            "http://{}:{}/api/now-playing?pin={}",
            pairing.host,
            pairing.http_port,
            urlencoding::encode(&pairing.pin),
        );
        let resp = self
            .http
            .get(&url)
            .header(LAN_PIN_HEADER, &pairing.pin)
            .send()
            .await
            .map_err(|e| AppError::Network(format!("获取电脑当前播放失败: {e}")))?;
        if resp.status().as_u16() == 404 {
            return Err(AppError::Network(
                "电脑端当前版本尚未开启跨端听歌接力 (/api/now-playing)".to_string(),
            ));
        }
        if !resp.status().is_success() {
            return Err(AppError::Network(format!(
                "电脑端返回状态 HTTP {}",
                resp.status().as_u16()
            )));
        }
        let snap: NowPlayingWireSnapshot = resp
            .json()
            .await
            .map_err(|e| AppError::Parse(format!("解析电脑当前播放状态失败: {e}")))?;
        Ok((pairing, snap))
    }

    /// Push current DAP playback state to the connected PC (`POST /api/handoff`).
    pub async fn push_handoff_to_pc(&self, payload: &HandoffRequestWire) -> AppResult<serde_json::Value> {
        let pairing = self
            .active_pairing()
            .ok_or_else(|| AppError::InvalidInput("尚未连接电脑曲库".to_string()))?;
        let url = format!(
            "http://{}:{}/api/handoff?pin={}",
            pairing.host,
            pairing.http_port,
            urlencoding::encode(&pairing.pin),
        );
        let resp = self
            .http
            .post(&url)
            .header(LAN_PIN_HEADER, &pairing.pin)
            .json(payload)
            .send()
            .await
            .map_err(|e| AppError::Network(format!("推送听歌接力至电脑失败: {e}")))?;
        if resp.status().as_u16() == 404 {
            return Err(AppError::Network(
                "电脑端尚未开启跨端听歌接力 (/api/handoff)".to_string(),
            ));
        }
        if !resp.status().is_success() {
            return Err(AppError::Network(format!(
                "电脑端接力请求失败 (HTTP {})",
                resp.status().as_u16()
            )));
        }
        let val: serde_json::Value = resp
            .json()
            .await
            .unwrap_or_else(|_| serde_json::json!({ "ok": true }));
        Ok(val)
    }

    /// Fetch live now-playing snapshot from the connected PC (`GET /api/now-playing`) with
    /// normalized absolute authenticated `coverUrl` / `streamUrl` for HiRes Remote display.
    pub async fn fetch_pc_now_playing_enriched(&self) -> AppResult<NowPlayingWireSnapshot> {
        let (pairing, mut snap) = self.fetch_pc_now_playing().await?;
        normalize_remote_now_playing_urls(&mut snap, &pairing);
        Ok(snap)
    }

    /// Send a v6 HiRes Remote transport command (`POST /api/transport`) to the connected PC
    /// (`play`, `pause`, `toggle`, `prev`, `next`, `seek`, `playQueueIndex`, `setLoopMode`, `playAlbum`).
    pub async fn send_pc_transport(
        &self,
        cmd: &LanTransportCommandWire,
    ) -> AppResult<NowPlayingWireSnapshot> {
        let pairing = self
            .active_pairing()
            .ok_or_else(|| AppError::InvalidInput("尚未连接电脑曲库".to_string()))?;
        let url = format!(
            "http://{}:{}/api/transport?pin={}",
            pairing.host,
            pairing.http_port,
            urlencoding::encode(&pairing.pin),
        );
        let resp = self
            .http
            .post(&url)
            .header(LAN_PIN_HEADER, &pairing.pin)
            .json(cmd)
            .send()
            .await
            .map_err(|e| AppError::Network(format!("发送无线遥控指令失败: {e}")))?;

        if resp.status().as_u16() == 404 {
            if cmd.action.eq_ignore_ascii_case("pause") {
                self.notify_pc_pause_after_pickup(&pairing).await;
                return self.fetch_pc_now_playing_enriched().await;
            }
            return Err(AppError::Network(
                "电脑端当前版本尚未开启 HiRes Remote 遥控接口 (/api/transport)".to_string(),
            ));
        }
        if !resp.status().is_success() {
            return Err(AppError::Network(format!(
                "电脑端遥控指令返回 HTTP {}",
                resp.status().as_u16()
            )));
        }

        let raw_val: serde_json::Value = resp
            .json()
            .await
            .unwrap_or_else(|_| serde_json::json!({ "ok": true }));
        if raw_val.get("isPlaying").is_some() || raw_val.get("currentTrack").is_some() {
            if let Ok(mut snap) = serde_json::from_value::<NowPlayingWireSnapshot>(raw_val) {
                normalize_remote_now_playing_urls(&mut snap, &pairing);
                return Ok(snap);
            }
        }
        self.fetch_pc_now_playing_enriched().await
    }

    /// Bidirectional cross-platform listening journal merge with connected PC (`POST /api/journal/sync`).
    /// Never transmits secrets, cookies, passwords, or PINs inside the bundle payload.
    pub async fn sync_journal_with_pc(&self, local_device_name: &str) -> AppResult<serde_json::Value> {
        let pairing = self
            .active_pairing()
            .ok_or_else(|| AppError::InvalidInput("尚未连接电脑曲库".to_string()))?;

        let db_export = self.db.clone();
        let dev_name = local_device_name.to_string();
        let outgoing_bundle = tokio::task::spawn_blocking(move || {
            crate::ecosystem::journal_sync::export_listening_journal(&db_export, &dev_name)
        })
        .await
        .map_err(|e| AppError::Internal(format!("导出本机典藏日志失败: {e}")))??;

        let url = format!(
            "http://{}:{}/api/journal/sync?pin={}",
            pairing.host,
            pairing.http_port,
            urlencoding::encode(&pairing.pin),
        );
        let resp = self
            .http
            .post(&url)
            .header(LAN_PIN_HEADER, &pairing.pin)
            .json(&outgoing_bundle)
            .send()
            .await
            .map_err(|e| AppError::Network(format!("同步跨端典藏日志失败: {e}")))?;

        if resp.status().as_u16() == 404 {
            return Err(AppError::Network(
                "电脑端当前版本尚未开启跨端典藏日志合并 (/api/journal/sync)".to_string(),
            ));
        }
        if !resp.status().is_success() {
            return Err(AppError::Network(format!(
                "电脑端典藏日志合并返回 HTTP {}",
                resp.status().as_u16()
            )));
        }

        let val: serde_json::Value = resp
            .json()
            .await
            .map_err(|e| AppError::Parse(format!("解析电脑端典藏日志响应失败: {e}")))?;

        let remote_bundle_opt = val
            .get("journal")
            .or_else(|| val.get("bundle"))
            .cloned()
            .and_then(|b| {
                serde_json::from_value::<crate::ecosystem::journal_sync::ListeningJournalBundle>(b)
                    .ok()
            })
            .or_else(|| {
                serde_json::from_value::<crate::ecosystem::journal_sync::ListeningJournalBundle>(
                    val.clone(),
                )
                .ok()
            });

        let local_summary = if let Some(remote_bundle) = remote_bundle_opt {
            let db_merge = self.db.clone();
            tokio::task::spawn_blocking(move || {
                crate::ecosystem::journal_sync::merge_listening_journal(&db_merge, &remote_bundle)
            })
            .await
            .map_err(|e| AppError::Internal(format!("合并远端典藏日志失败: {e}")))??
        } else {
            crate::ecosystem::journal_sync::JournalMergeSummary::default()
        };

        emit_event(
            self.sink.as_ref(),
            crate::ecosystem::journal_sync::LIBRARY_JOURNAL_SYNCED_EVENT,
            &serde_json::json!({
                "summary": local_summary,
                "source": "pc_home_library",
            }),
        );

        Ok(serde_json::json!({
            "ok": true,
            "mergedFavorites": local_summary.merged_favorites,
            "mergedFavoriteTracks": local_summary.merged_favorite_tracks,
            "mergedFavoriteAlbums": local_summary.merged_favorite_albums,
            "mergedPlaylists": local_summary.merged_playlists,
            "mergedPlaylistTracks": local_summary.merged_playlist_tracks,
            "mergedAlbumDrs": local_summary.merged_album_drs,
            "mergedPlayStats": local_summary.merged_play_stats,
            "mergedAlbumStats": local_summary.merged_album_stats,
            "mergedLyricOffsets": local_summary.merged_lyric_offsets,
            "unmatchedCount": local_summary.unmatched_count,
            "remoteSummary": val.get("summary").cloned().unwrap_or(serde_json::Value::Null),
        }))
    }

    /// Fetch synchronized/plain lyrics for a remote PC track (`GET /api/lyrics?trackId=...`).
    pub async fn fetch_remote_lyrics(&self, track_id: &str) -> AppResult<serde_json::Value> {
        let pairing = self
            .active_pairing()
            .ok_or_else(|| AppError::InvalidInput("尚未连接电脑曲库".to_string()))?;
        let tid = track_id.trim();
        if tid.is_empty() {
            return Ok(serde_json::json!({
                "ok": true,
                "trackId": "",
                "hasLyrics": false,
                "lyricSource": serde_json::Value::Null,
                "lyricOffsetMs": 0,
                "syncedLyrics": [],
                "plainLyrics": serde_json::Value::Null,
            }));
        }
        let url = format!(
            "http://{}:{}/api/lyrics?trackId={}&pin={}",
            pairing.host,
            pairing.http_port,
            urlencoding::encode(tid),
            urlencoding::encode(&pairing.pin),
        );
        let resp = self
            .http
            .get(&url)
            .header(LAN_PIN_HEADER, &pairing.pin)
            .send()
            .await
            .map_err(|e| AppError::Network(format!("读取电脑端歌词失败: {e}")))?;

        if resp.status().as_u16() == 404 {
            return Ok(serde_json::json!({
                "ok": true,
                "trackId": tid,
                "hasLyrics": false,
                "lyricSource": serde_json::Value::Null,
                "lyricOffsetMs": 0,
                "syncedLyrics": [],
                "plainLyrics": serde_json::Value::Null,
            }));
        }
        if !resp.status().is_success() {
            return Err(AppError::Network(format!(
                "电脑端歌词接口返回 HTTP {}",
                resp.status().as_u16()
            )));
        }
        let val = resp
            .json::<serde_json::Value>()
            .await
            .map_err(|e| AppError::Parse(format!("解析电脑端歌词响应失败: {e}")))?;
        Ok(normalize_remote_lyrics_payload(val))
    }

    /// Fetch booklet PDF/image manifest & EAC/XLD rip logs for a remote PC album (`GET /api/booklet?albumId=...`).
    pub async fn fetch_remote_booklet_manifest(&self, album_id: &str) -> AppResult<serde_json::Value> {
        let pairing = self
            .active_pairing()
            .ok_or_else(|| AppError::InvalidInput("尚未连接电脑曲库".to_string()))?;
        let aid = album_id.trim();
        if aid.is_empty() {
            return Ok(serde_json::json!({
                "ok": true,
                "albumId": "",
                "booklets": [],
                "files": [],
                "ripLogs": [],
            }));
        }
        let url = format!(
            "http://{}:{}/api/booklet?albumId={}&pin={}",
            pairing.host,
            pairing.http_port,
            urlencoding::encode(aid),
            urlencoding::encode(&pairing.pin),
        );
        let resp = self
            .http
            .get(&url)
            .header(LAN_PIN_HEADER, &pairing.pin)
            .send()
            .await
            .map_err(|e| AppError::Network(format!("读取电脑端画册清单失败: {e}")))?;

        if resp.status().as_u16() == 404 {
            return Ok(serde_json::json!({
                "ok": true,
                "albumId": aid,
                "booklets": [],
                "files": [],
                "ripLogs": [],
            }));
        }
        if !resp.status().is_success() {
            return Err(AppError::Network(format!(
                "电脑端画册接口返回 HTTP {}",
                resp.status().as_u16()
            )));
        }
        let val = resp
            .json::<serde_json::Value>()
            .await
            .map_err(|e| AppError::Parse(format!("解析电脑端画册响应失败: {e}")))?;
        Ok(normalize_remote_booklet_payload(val))
    }

    /// Reverse wireless archival (`DAP -> PC`): incrementally archive a local album from this DAP
    /// back to the paired Desktop PC (`:28930`) via `POST /api/diff` + `64 KiB` chunked streaming
    /// `PUT /api/upload` (`<= 256 KiB` heap footprint, deduplicating virtual CUE/SACD backing files).
    pub async fn upload_local_album_to_pc(&self, album_id: &str) -> AppResult<serde_json::Value> {
        let pairing = self
            .active_pairing()
            .ok_or_else(|| AppError::InvalidInput("尚未连接电脑曲库，请先在「电脑」页配对".to_string()))?;
        let aid = album_id.trim();
        let album = self
            .db
            .get_local_album(aid)?
            .ok_or_else(|| AppError::NotFound(format!("未找到本地专辑: {aid}")))?;
        let tracks = self.db.get_album_tracks(&album.id)?;
        let files = collect_local_album_archival_files(&album, &tracks);
        if files.is_empty() {
            return Err(AppError::NotFound("该专辑目录下未找到可回传的无损或画册文件".to_string()));
        }

        self.upload_cancel.store(false, Ordering::SeqCst);
        let total_candidates = files.len();
        let diff_payload = serde_json::json!({
            "albums": [],
            "files": files
                .iter()
                .map(|(_, rel, sz)| serde_json::json!({ "rel": rel, "size": sz }))
                .collect::<Vec<_>>(),
        });

        let diff_url = format!("http://{}:{}/api/diff", pairing.host, pairing.http_port);
        let diff_resp = self
            .http
            .post(&diff_url)
            .header(LAN_PIN_HEADER, &pairing.pin)
            .json(&diff_payload)
            .send()
            .await
            .map_err(|e| AppError::Network(format!("请求电脑端差异清单失败: {e}")))?;

        let diff_status = diff_resp.status().as_u16();
        if diff_status == 401 || diff_status == 403 {
            return Err(AppError::InvalidInput("电脑端配对码已失效，请重新连接电脑曲库".to_string()));
        }
        if diff_status == 404 || diff_status == 405 || diff_status == 501 {
            return Err(AppError::InvalidInput(
                "当前连接的电脑端版本较旧，请将桌面端 HiResDesk 升级至 v13.0 以启用随身听无线归档回传"
                    .to_string(),
            ));
        }
        if !(200..300).contains(&diff_status) {
            return Err(AppError::Network(format!(
                "电脑端差异接口返回 HTTP {diff_status}"
            )));
        }

        let diff_val: serde_json::Value = diff_resp
            .json()
            .await
            .map_err(|e| AppError::Parse(format!("解析电脑端差异清单失败: {e}")))?;
        let missing_set = extract_missing_rel_set(&diff_val);
        let to_upload: Vec<(PathBuf, String, u64)> = if missing_set.is_empty()
            && diff_val.get("missingFiles").is_none()
            && diff_val.get("missing").is_none()
            && diff_val.get("needUpload").is_none()
            && !diff_val.is_array()
        {
            files.clone()
        } else {
            files
                .iter()
                .filter(|(_, rel, _)| missing_set.contains(&rel.to_ascii_lowercase()))
                .cloned()
                .collect()
        };

        let skipped_files = total_candidates.saturating_sub(to_upload.len());
        let total_files = to_upload.len();
        let total_bytes: u64 = to_upload.iter().map(|(_, _, sz)| *sz).sum();

        emit_event(
            self.sink.as_ref(),
            PC_LIBRARY_UPLOAD_PROGRESS_EVENT,
            &serde_json::json!({
                "albumId": album.id,
                "albumTitle": album.title,
                "currentFile": "",
                "uploadedFiles": 0,
                "totalFiles": total_files,
                "skippedFiles": skipped_files,
                "uploadedBytes": 0u64,
                "totalBytes": total_bytes,
                "running": total_files > 0,
                "cancelled": false,
            }),
        );

        if to_upload.is_empty() {
            return Ok(serde_json::json!({
                "ok": true,
                "albumId": album.id,
                "albumTitle": album.title,
                "uploadedFiles": 0,
                "skippedFiles": skipped_files,
                "uploadedBytes": 0u64,
                "cancelled": false,
            }));
        }

        let upload_client = &self.upload_http;
        let upload_url = format!("http://{}:{}/api/upload", pairing.host, pairing.http_port);

        let mut uploaded_files = 0usize;
        let mut uploaded_bytes = 0u64;
        let mut cancelled = false;

        for (phys_path, rel_path, file_size) in &to_upload {
            if self.upload_cancel.load(Ordering::Acquire) {
                cancelled = true;
                break;
            }
            let file_name = phys_path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or(rel_path)
                .to_string();

            emit_event(
                self.sink.as_ref(),
                PC_LIBRARY_UPLOAD_PROGRESS_EVENT,
                &serde_json::json!({
                    "albumId": album.id,
                    "albumTitle": album.title,
                    "currentFile": file_name,
                    "uploadedFiles": uploaded_files,
                    "totalFiles": total_files,
                    "skippedFiles": skipped_files,
                    "uploadedBytes": uploaded_bytes,
                    "totalBytes": total_bytes,
                    "running": true,
                    "cancelled": false,
                }),
            );

            let open_file = File::open(phys_path).await?;
            let cancel_flag = Arc::clone(&self.upload_cancel);
            let sink_ref = Arc::clone(&self.sink);
            let alb_id_s = album.id.clone();
            let alb_title_s = album.title.clone();
            let fname_s = file_name.clone();
            let base_bytes = uploaded_bytes;

            let byte_stream = futures_util::stream::unfold(
                (open_file, 0u64, 0u64),
                move |(mut f, mut sent_this_file, mut last_emitted)| {
                    let cancel_flag = Arc::clone(&cancel_flag);
                    let sink_ref = Arc::clone(&sink_ref);
                    let alb_id_s = alb_id_s.clone();
                    let alb_title_s = alb_title_s.clone();
                    let fname_s = fname_s.clone();
                    async move {
                        if cancel_flag.load(Ordering::Acquire) {
                            return Some((
                                Err(std::io::Error::new(
                                    std::io::ErrorKind::Interrupted,
                                    "upload cancelled",
                                )),
                                (f, sent_this_file, last_emitted),
                            ));
                        }
                        let mut buf = vec![0u8; UPLOAD_CHUNK_BUF_BYTES];
                        match f.read(&mut buf).await {
                            Ok(0) => None,
                            Ok(n) => {
                                buf.truncate(n);
                                sent_this_file = sent_this_file.saturating_add(n as u64);
                                if sent_this_file.saturating_sub(last_emitted) >= 512 * 1024 {
                                    last_emitted = sent_this_file;
                                    emit_event(
                                        sink_ref.as_ref(),
                                        PC_LIBRARY_UPLOAD_PROGRESS_EVENT,
                                        &serde_json::json!({
                                            "albumId": alb_id_s,
                                            "albumTitle": alb_title_s,
                                            "currentFile": fname_s,
                                            "uploadedFiles": uploaded_files,
                                            "totalFiles": total_files,
                                            "skippedFiles": skipped_files,
                                            "uploadedBytes": base_bytes.saturating_add(sent_this_file),
                                            "totalBytes": total_bytes,
                                            "running": true,
                                            "cancelled": false,
                                        }),
                                    );
                                }
                                Some((Ok(buf), (f, sent_this_file, last_emitted)))
                            }
                            Err(e) => Some((Err(e), (f, sent_this_file, last_emitted))),
                        }
                    }
                },
            );

            let encoded_rel = urlencoding::encode(rel_path).into_owned();
            let put_res = upload_client
                .put(&upload_url)
                .header(LAN_PIN_HEADER, &pairing.pin)
                .header(LAN_REL_HEADER, encoded_rel)
                .header(reqwest::header::CONTENT_LENGTH, *file_size)
                .body(reqwest::Body::wrap_stream(byte_stream))
                .send()
                .await;

            match put_res {
                Ok(resp) => {
                    let st = resp.status().as_u16();
                    if st == 401 || st == 403 {
                        return Err(AppError::InvalidInput("电脑端配对码已失效".to_string()));
                    }
                    if st == 404 || st == 405 || st == 501 {
                        return Err(AppError::InvalidInput(
                            "当前连接的电脑端版本较旧，请将桌面端 HiResDesk 升级至 v13.0 以启用随身听无线归档回传"
                                .to_string(),
                        ));
                    }
                    if !(200..300).contains(&st) {
                        let detail = crate::pipeline::downloader::read_response_text_bounded(
                            resp,
                            crate::pipeline::downloader::MAX_HTTP_ERROR_SNIPPET_BYTES,
                        )
                        .await
                        .unwrap_or_default();
                        return Err(AppError::Network(format!(
                            "回传文件 {file_name} 失败 (HTTP {st}): {detail}"
                        )));
                    }
                    uploaded_files += 1;
                    uploaded_bytes = uploaded_bytes.saturating_add(*file_size);
                }
                Err(e) => {
                    if self.upload_cancel.load(Ordering::Acquire) {
                        cancelled = true;
                        break;
                    }
                    return Err(AppError::Network(format!("流式回传 {file_name} 失败: {e}")));
                }
            }
        }

        emit_event(
            self.sink.as_ref(),
            PC_LIBRARY_UPLOAD_PROGRESS_EVENT,
            &serde_json::json!({
                "albumId": album.id,
                "albumTitle": album.title,
                "currentFile": "",
                "uploadedFiles": uploaded_files,
                "totalFiles": total_files,
                "skippedFiles": skipped_files,
                "uploadedBytes": uploaded_bytes,
                "totalBytes": total_bytes,
                "running": false,
                "cancelled": cancelled,
            }),
        );

        Ok(serde_json::json!({
            "ok": true,
            "albumId": album.id,
            "albumTitle": album.title,
            "uploadedFiles": uploaded_files,
            "totalFiles": total_files,
            "skippedFiles": skipped_files,
            "uploadedBytes": uploaded_bytes,
            "cancelled": cancelled,
        }))
    }

    /// Stream and cache a remote PC booklet file (`GET /api/booklet/file?albumId=...&index=...`)
    /// into `<cache_dir>/pc_booklets/` (bounded <= 64 MiB) so native `PdfRenderer` can display it.
    pub async fn download_remote_booklet_file(
        &self,
        album_id: &str,
        index: usize,
        file_name: &str,
        cache_dir: &Path,
    ) -> AppResult<serde_json::Value> {
        use futures_util::StreamExt;
        use std::io::Write;

        let pairing = self
            .active_pairing()
            .ok_or_else(|| AppError::InvalidInput("尚未连接电脑曲库".to_string()))?;
        let aid = album_id.trim();
        if aid.is_empty() {
            return Err(AppError::InvalidInput("缺少 albumId 参数".to_string()));
        }

        let safe_name = sanitize_fs_segment(file_name, &format!("booklet_{index}.pdf"));
        let safe_aid = sanitize_fs_segment(aid, "album");
        let dir = cache_dir.join("pc_booklets");
        std::fs::create_dir_all(&dir)?;
        let dest = dir.join(format!("{safe_aid}_{index}_{safe_name}"));

        let url = format!(
            "http://{}:{}/api/booklet/file?albumId={}&index={}&pin={}",
            pairing.host,
            pairing.http_port,
            urlencoding::encode(aid),
            index,
            urlencoding::encode(&pairing.pin),
        );
        let resp = self
            .http
            .get(&url)
            .header(LAN_PIN_HEADER, &pairing.pin)
            .send()
            .await
            .map_err(|e| AppError::Network(format!("下载电脑端画册文件失败: {e}")))?;

        if !resp.status().is_success() {
            return Err(AppError::Network(format!(
                "电脑端画册文件返回 HTTP {}",
                resp.status().as_u16()
            )));
        }
        let mime_type = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("application/pdf")
            .to_string();
        if let Some(cl) = resp.content_length() {
            if cl > 64 * 1024 * 1024 {
                return Err(AppError::InvalidInput("画册文件超过 64 MiB 限制".to_string()));
            }
            if dest.is_file() {
                if let Ok(m) = std::fs::metadata(&dest) {
                    if m.len() == cl && cl > 0 {
                        return Ok(serde_json::json!({
                            "ok": true,
                            "localPath": dest.to_string_lossy(),
                            "mimeType": mime_type,
                            "sizeBytes": cl,
                            "cached": true,
                        }));
                    }
                }
            }
        }

        let tmp = dir.join(format!(".{safe_aid}_{index}_{}.part", uuid::Uuid::new_v4().simple()));
        let mut tmp_guard = TempPartFileGuard::new(tmp.clone());
        let mut out_file = std::fs::File::create(&tmp)?;
        let mut stream = resp.bytes_stream();
        let mut written = 0u64;
        while let Some(chunk_res) = stream.next().await {
            let chunk = chunk_res.map_err(|e| AppError::Network(format!("读取画册数据流失败: {e}")))?;
            written += chunk.len() as u64;
            if written > 64 * 1024 * 1024 {
                drop(out_file);
                return Err(AppError::InvalidInput("画册文件超过 64 MiB 限制".to_string()));
            }
            out_file
                .write_all(&chunk)
                .map_err(|e| AppError::Io(e.to_string()))?;
        }
        out_file.flush()?;
        drop(out_file);
        std::fs::rename(&tmp, &dest)?;
        tmp_guard.disarm();

        Ok(serde_json::json!({
            "ok": true,
            "localPath": dest.to_string_lossy(),
            "mimeType": mime_type,
            "sizeBytes": written,
            "cached": false,
        }))
    }

    /// Best-effort pause notification to PC after DAP picks up playback from PC.
    pub async fn notify_pc_pause_after_pickup(&self, pairing: &PcSavedPairing) {
        let url = format!(
            "http://{}:{}/api/pause?pin={}",
            pairing.host,
            pairing.http_port,
            urlencoding::encode(&pairing.pin),
        );
        let _ = self
            .http
            .post(&url)
            .header(LAN_PIN_HEADER, &pairing.pin)
            .timeout(Duration::from_secs(2))
            .send()
            .await;
    }
}

fn qualify_pc_url(raw: &str, pairing: &PcSavedPairing) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let mut full = if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        trimmed.to_string()
    } else if trimmed.starts_with('/') {
        format!("http://{}:{}{}", pairing.host, pairing.http_port, trimmed)
    } else {
        format!("http://{}:{}/{}", pairing.host, pairing.http_port, trimmed)
    };
    if !full.contains("pin=") && !pairing.pin.is_empty() {
        let sep = if full.contains('?') { '&' } else { '?' };
        full.push(sep);
        full.push_str("pin=");
        full.push_str(&urlencoding::encode(&pairing.pin));
    }
    full
}

fn normalize_remote_now_playing_urls(snap: &mut NowPlayingWireSnapshot, pairing: &PcSavedPairing) {
    if snap.device_name.trim().is_empty() {
        snap.device_name = if pairing.device_name.trim().is_empty() {
            pairing.host.clone()
        } else {
            pairing.device_name.clone()
        };
    }
    if let Some(ref mut tr) = snap.current_track {
        if !tr.stream_url.trim().is_empty() {
            tr.stream_url = qualify_pc_url(&tr.stream_url, pairing);
        }
        if let Some(ref c) = tr.cover_url.clone() {
            let q = qualify_pc_url(c, pairing);
            tr.cover_url = (!q.is_empty()).then_some(q);
        } else if !tr.album_id.trim().is_empty() {
            tr.cover_url = Some(format!(
                "http://{}:{}/api/cover?albumId={}&pin={}",
                pairing.host,
                pairing.http_port,
                urlencoding::encode(&tr.album_id),
                urlencoding::encode(&pairing.pin),
            ));
        }
        if snap.duration_secs <= 0.0 && tr.duration_secs > 0.0 {
            snap.duration_secs = tr.duration_secs;
        }
    }
    if let Some(ref c) = snap.cover_url.clone() {
        let q = qualify_pc_url(c, pairing);
        snap.cover_url = (!q.is_empty()).then_some(q);
    } else if let Some(ref tr) = snap.current_track {
        snap.cover_url = tr.cover_url.clone();
    }
    for qtr in &mut snap.queue {
        if !qtr.stream_url.trim().is_empty() {
            qtr.stream_url = qualify_pc_url(&qtr.stream_url, pairing);
        }
        if let Some(ref c) = qtr.cover_url.clone() {
            let q = qualify_pc_url(c, pairing);
            qtr.cover_url = (!q.is_empty()).then_some(q);
        }
    }
}

fn convert_raw_pc_playlist(
    raw: RawPcPlaylist,
    host: &str,
    port: u16,
    pin: &str,
) -> PcRemotePlaylist {
    let tracks: Vec<PcRemoteTrack> = raw
        .tracks
        .into_iter()
        .map(|tr| {
            let tid = tr.id.clone();
            let stream_url = if tid.is_empty() {
                String::new()
            } else {
                format!(
                    "http://{host}:{port}/api/stream?trackId={}&pin={}",
                    urlencoding::encode(&tid),
                    urlencoding::encode(pin),
                )
            };
            PcRemoteTrack {
                id: tid,
                album_id: tr.album_id,
                title: tr.title,
                artist: tr.artist,
                album: tr.album,
                track_no: tr.track_no,
                disc_no: tr.disc_no.max(1),
                file_name: tr.file_name,
                relative_path: tr.relative_path,
                format: tr.format,
                sample_rate: tr.sample_rate,
                bit_depth: tr.bit_depth,
                bitrate_kbps: tr.bitrate_kbps,
                duration_secs: tr.duration_secs,
                size_bytes: tr.size_bytes,
                is_favorite: tr.is_favorite,
                stream_url,
            }
        })
        .collect();
    let count = if raw.track_count > 0 {
        raw.track_count
    } else {
        tracks.len() as u32
    };
    PcRemotePlaylist {
        id: if raw.id.trim().is_empty() {
            raw.name.clone()
        } else {
            raw.id
        },
        name: raw.name,
        track_count: count,
        tracks,
    }
}

fn parse_host_and_port(raw: &str, default_port: u16) -> AppResult<(String, u16)> {
    let trimmed = raw
        .trim()
        .trim_start_matches("http://")
        .trim_start_matches("https://")
        .split('/')
        .next()
        .unwrap_or("")
        .trim();
    if trimmed.is_empty() {
        return Err(AppError::InvalidInput("请输入电脑局域网 IP 地址".to_string()));
    }
    if let Some((h, p)) = trimmed.rsplit_once(':') {
        if !h.is_empty() {
            if let Ok(port_num) = p.parse::<u16>() {
                if port_num > 0 {
                    return Ok((h.trim().to_string(), port_num));
                }
            }
        }
    }
    Ok((trimmed.to_string(), default_port))
}

fn convert_raw_pc_album(
    raw: RawPcAlbum,
    host: &str,
    port: u16,
    pin: &str,
) -> PcRemoteAlbum {
    let has_cover = raw.has_cover.unwrap_or(true);
    let cover_url = if has_cover && !raw.id.trim().is_empty() {
        Some(format!(
            "http://{host}:{port}/api/cover?albumId={}&pin={}",
            urlencoding::encode(&raw.id),
            urlencoding::encode(pin),
        ))
    } else {
        None
    };
    let relative_path = raw
        .relative_path
        .filter(|s| !s.trim().is_empty())
        .or_else(|| raw.relative_dir.filter(|s| !s.trim().is_empty()))
        .unwrap_or_default();
    let folder_name = if !raw.folder_name.trim().is_empty() {
        raw.folder_name
    } else {
        relative_path
            .rsplit('/')
            .next()
            .filter(|s| !s.is_empty())
            .unwrap_or(&raw.title)
            .to_string()
    };
    let format_spec = if !raw.format_spec.trim().is_empty() {
        raw.format_spec
    } else if raw.sample_rate > 0 && raw.bit_depth > 0 {
        let rate = if raw.sample_rate % 1000 == 0 {
            format!("{} kHz", raw.sample_rate / 1000)
        } else {
            format!("{:.1} kHz", raw.sample_rate as f64 / 1000.0)
        };
        let badge = raw.format_badge.trim();
        if badge.is_empty() {
            format!("{}-bit / {rate}", raw.bit_depth)
        } else {
            format!("{badge} · {}-bit / {rate}", raw.bit_depth)
        }
    } else {
        raw.format_badge.clone()
    };
    PcRemoteAlbum {
        id: raw.id,
        title: raw.title,
        artist: raw.artist,
        format_spec,
        format_badge: raw.format_badge,
        sample_rate: raw.sample_rate,
        bit_depth: raw.bit_depth,
        track_count: raw.track_count,
        total_duration_secs: raw.total_duration_secs,
        relative_path,
        folder_name,
        has_cover,
        is_favorite: raw.is_favorite,
        total_bytes: raw.total_bytes,
        cover_url,
    }
}

fn is_allowed_archival_ext(ext: &str) -> bool {
    matches!(
        ext,
        "flac"
            | "wav"
            | "rf64"
            | "aiff"
            | "aif"
            | "m4a"
            | "alac"
            | "mp3"
            | "ogg"
            | "dsf"
            | "dff"
            | "iso"
            | "cue"
            | "lrc"
            | "log"
            | "txt"
            | "pdf"
            | "jpg"
            | "jpeg"
            | "png"
            | "webp"
    )
}

fn is_archival_junk_name(name: &str) -> bool {
    let low = name.trim().to_ascii_lowercase();
    low.is_empty()
        || low.starts_with('.')
        || low.starts_with("._")
        || matches!(low.as_str(), "thumbs.db" | "desktop.ini" | ".ds_store")
        || low.ends_with(".part")
        || low.ends_with(".tmp")
        || low.ends_with(".url")
        || low.ends_with(".html")
}

/// Normalize remote `/api/lyrics` JSON so every `syncedLyrics` line carries both `timeSecs` and `timeMs`.
pub fn normalize_remote_lyrics_payload(mut val: serde_json::Value) -> serde_json::Value {
    if let Some(arr) = val.get_mut("syncedLyrics").and_then(|v| v.as_array_mut()) {
        for item in arr.iter_mut() {
            let Some(obj) = item.as_object_mut() else {
                continue;
            };
            let secs_opt = obj.get("timeSecs").and_then(|v| v.as_f64());
            let ms_opt = obj.get("timeMs").and_then(|v| v.as_f64());
            match (secs_opt, ms_opt) {
                (None, Some(ms)) if ms.is_finite() => {
                    obj.insert("timeSecs".to_string(), serde_json::json!(ms / 1000.0));
                }
                (Some(secs), None) if secs.is_finite() => {
                    obj.insert(
                        "timeMs".to_string(),
                        serde_json::json!((secs * 1000.0).round() as i64),
                    );
                }
                _ => {}
            }
        }
    }
    val
}

/// Normalize remote `/api/booklet` JSON for 100% Desktop <-> DAP bidirectional wire parity:
/// populates both `"booklets"` & `"files"`, and populates both `"ripper"` & `"toolHint"` on `ripLogs`.
pub fn normalize_remote_booklet_payload(mut val: serde_json::Value) -> serde_json::Value {
    if let Some(obj) = val.as_object_mut() {
        let has_booklets = obj
            .get("booklets")
            .and_then(|v| v.as_array())
            .is_some_and(|a| !a.is_empty());
        let has_files = obj
            .get("files")
            .and_then(|v| v.as_array())
            .is_some_and(|a| !a.is_empty());
        if !has_booklets && has_files {
            if let Some(files_val) = obj.get("files").cloned() {
                obj.insert("booklets".to_string(), files_val);
            }
        } else if has_booklets && !has_files {
            if let Some(booklets_val) = obj.get("booklets").cloned() {
                obj.insert("files".to_string(), booklets_val);
            }
        } else if !obj.contains_key("booklets") {
            obj.insert("booklets".to_string(), serde_json::json!([]));
        }

        if let Some(logs) = obj.get_mut("ripLogs").and_then(|v| v.as_array_mut()) {
            for log in logs.iter_mut() {
                let Some(lobj) = log.as_object_mut() else {
                    continue;
                };
                let ripper = lobj
                    .get("ripper")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                let tool_hint = lobj
                    .get("toolHint")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                match (ripper, tool_hint) {
                    (None, Some(th)) => {
                        lobj.insert("ripper".to_string(), serde_json::json!(th));
                    }
                    (Some(rp), None) => {
                        lobj.insert("toolHint".to_string(), serde_json::json!(rp));
                    }
                    _ => {}
                }
            }
        }
    }
    val
}

fn extract_missing_rel_set(val: &serde_json::Value) -> HashSet<String> {
    let arr_opt = val
        .as_array()
        .or_else(|| val.get("missingFiles").and_then(|v| v.as_array()))
        .or_else(|| val.get("missing").and_then(|v| v.as_array()))
        .or_else(|| val.get("needUpload").and_then(|v| v.as_array()));
    let mut set = HashSet::new();
    if let Some(arr) = arr_opt {
        for item in arr {
            if let Some(s) = item.as_str() {
                let clean = s.trim().replace('\\', "/").trim_start_matches('/').to_ascii_lowercase();
                if !clean.is_empty() {
                    set.insert(clean);
                }
            }
        }
    }
    set
}

/// Enumerate all unique, allowed physical files for a local album ready for `DAP -> PC` archival,
/// deduplicating virtual `.cue` / `SACD .iso` multi-track backing images and skipping junk files.
pub fn collect_local_album_archival_files(
    album: &LocalAlbum,
    tracks: &[LocalTrack],
) -> Vec<(PathBuf, String, u64)> {
    let artist_seg = sanitize_fs_segment(
        if album.artist.trim().is_empty() {
            "Unknown Artist"
        } else {
            &album.artist
        },
        "Unknown Artist",
    );
    let album_seg = sanitize_fs_segment(
        if album.title.trim().is_empty() {
            "Untitled Album"
        } else {
            &album.title
        },
        "Untitled Album",
    );
    let root_folder = Path::new(&album.folder_path);

    let mut seen_phys: HashSet<String> = HashSet::new();
    let mut out: Vec<(PathBuf, String, u64)> = Vec::new();

    let mut push_file = |phys: PathBuf| {
        if !phys.is_file() {
            return;
        }
        let Some(fname) = phys.file_name().and_then(|n| n.to_str()) else {
            return;
        };
        if is_archival_junk_name(fname) {
            return;
        }
        let ext = phys
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if !is_allowed_archival_ext(&ext) {
            return;
        }
        let Ok(meta) = std::fs::metadata(&phys) else {
            return;
        };
        if meta.len() == 0 {
            return;
        }
        let key = phys
            .canonicalize()
            .unwrap_or_else(|_| phys.clone())
            .to_string_lossy()
            .replace('\\', "/")
            .to_ascii_lowercase();
        if !seen_phys.insert(key) {
            return;
        }
        let rel_inside = phys
            .strip_prefix(root_folder)
            .ok()
            .map(|rel| {
                rel.components()
                    .filter_map(|c| c.as_os_str().to_str())
                    .map(|seg| sanitize_fs_segment(seg, "item"))
                    .collect::<Vec<_>>()
                    .join("/")
            })
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| sanitize_fs_segment(fname, "file"));
        let full_rel = format!("{artist_seg}/{album_seg}/{rel_inside}");
        out.push((phys, full_rel, meta.len()));
    };

    for tr in tracks {
        let phys = extract_physical_path_from_uri_or_path(&tr.file_path);
        push_file(phys);
        if let Some(ref cue) = tr.cue_path {
            if !cue.trim().is_empty() && !cue.starts_with("sacd", ) {
                push_file(PathBuf::from(cue));
            }
        }
    }

    if root_folder.is_dir() {
        let mut dirs = vec![root_folder.to_path_buf()];
        if let Ok(rd) = std::fs::read_dir(root_folder) {
            for ent in rd.flatten() {
                let p = ent.path();
                if p.is_dir() {
                    if let Some(dname) = p.file_name().and_then(|n| n.to_str()) {
                        if !is_archival_junk_name(dname) {
                            dirs.push(p);
                        }
                    }
                }
            }
        }
        for d in dirs {
            if let Ok(rd) = std::fs::read_dir(&d) {
                for ent in rd.flatten() {
                    let p = ent.path();
                    if p.is_file() {
                        push_file(p);
                    }
                }
            }
        }
    }

    out.sort_by(|a, b| a.1.cmp(&b.1));
    out
}

fn sanitize_fs_segment(raw: &str, fallback: &str) -> String {
    let cleaned: String = raw
        .trim()
        .chars()
        .map(|c| match c {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' | '\0' => '_',
            _ if c.is_control() => '_',
            _ => c,
        })
        .collect();
    let trimmed = cleaned.trim().trim_matches('.').trim();
    if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
        fallback.to_string()
    } else {
        trimmed.chars().take(120).collect()
    }
}

fn infer_ext_from_format(fmt: &str) -> &'static str {
    let upper = fmt.trim().to_ascii_uppercase();
    if upper.contains("WAV") {
        "wav"
    } else if upper.contains("DSF") || upper.contains("DSD") {
        "dsf"
    } else if upper.contains("DFF") {
        "dff"
    } else if upper.contains("ALAC") || upper.contains("M4A") {
        "m4a"
    } else if upper.contains("AIF") {
        "aiff"
    } else if upper.contains("MP3") {
        "mp3"
    } else {
        "flac"
    }
}

fn norm_token(raw: &str) -> String {
    raw.trim()
        .chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}
