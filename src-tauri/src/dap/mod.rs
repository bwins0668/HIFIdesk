pub mod batch_ops;
pub mod dedup_cover;
pub mod diff_sync;
pub mod fs_backend;
pub mod lan_backend;
pub mod pc_lan_server;
pub mod scheduler;
pub mod tags;
pub mod usb_diag;
pub mod wpd;

#[cfg(test)]
mod tests;

use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use chrono::Utc;
use md5::{Digest, Md5};
use once_cell::sync::Lazy;
use regex::Regex;
use tauri::{AppHandle, Emitter};
use tracing::{debug, info, warn};
use uuid::Uuid;
use walkdir::WalkDir;

use crate::artwork::world_cover::BatchCoverRematchSummary;
use crate::artwork::ArtworkService;
use crate::audio::scanner::{build_album_format_badge, probe_audio_file, LibraryService};
use crate::audio::AudioService;
use crate::db::Database;
use crate::error::{AppError, AppResult};
use crate::models::{
    AlbumCoverUpdateResult, CachedDapTrackMeta, DapAlbum, DapCacheProgressEvent, DapCacheStats,
    DapDeleteRequest, DapDeleteResult, DapDeviceInfo, DapEnrichProgressEvent, DapFolderEntry,
    DapImportToLocalResult, DapJunkCleanupResult, DapJunkProgressEvent, DapLibrarySnapshot,
    DapModifyResult, DapStatusEvent, DapStorageInfo, DapStorageKind, DapSyncProgressEvent,
    DapSyncRequest, DapSyncResult, DapTrack, DapTransport, DapUpdateAlbumRequest,
    DapUpdateTrackRequest, DownloadTask, HandoffTrackDescriptor, JournalMergeSummary,
    JournalSyncResult, LanDiscoveredDap, LanFavoritesSyncResult, LanHandoffRequest,
    LanNowPlayingSnapshot, LanPairRequest, LanTransportCommand, LibraryScanSummary, LocalAlbum,
    LocalTrack, OnlineCoverCandidate, PlaybackState, RemoteBookletCatalog, RemoteLyricsResponse,
};

pub const DAP_STATUS_CHANGED_EVENT: &str = "dap:status-changed";
pub const DAP_LIBRARY_UPDATED_EVENT: &str = "dap:library-updated";
pub const DAP_SYNC_PROGRESS_EVENT: &str = "dap:sync-progress";
pub const DAP_ENRICH_PROGRESS_EVENT: &str = "dap:enrich-progress";
pub const DAP_JUNK_PROGRESS_EVENT: &str = "dap:junk-progress";
pub const DAP_CACHE_PROGRESS_EVENT: &str = "dap:cache-progress";
pub const LIBRARY_COVER_UPDATED_EVENT: &str = "library:cover-updated";

/// 2 GiB LRU cap for `%LOCALAPPDATA%\HiResDesk\dap_cache`.
pub const DAP_CACHE_MAX_BYTES: u64 = 2 * 1024 * 1024 * 1024;
const DAP_PENDING_PREFIX: &str = "dap-pending://";
const ENRICH_COVER_COOLDOWN_SECS: i64 = 7 * 86_400;
const ENRICH_ONLINE_MIN_SCORE: f32 = 0.45;
const ENRICH_INITIAL_PREFIX_BYTES: usize = 256 * 1024;

static DSD_SPEC_HINT_RE: Lazy<Option<Regex>> = Lazy::new(|| {
    Regex::new(r"(?i)(?:^|[^0-9A-Za-z])dsd\s*[-_/]?\s*(64|128|256|512)(?:$|[^0-9])").ok()
});
static EXPLICIT_BIT_KHZ_RE: Lazy<Option<Regex>> = Lazy::new(|| {
    Regex::new(r"(?i)(?:^|[^0-9])(16|24|32)\s*-?\s*bit\s*[/\-_\s·]+\s*(\d{2,3}(?:\.\d)?)\s*k?hz")
        .ok()
});
static REVERSED_KHZ_BIT_RE: Lazy<Option<Regex>> = Lazy::new(|| {
    Regex::new(r"(?i)(?:^|[^0-9])(\d{2,3}(?:\.\d)?)\s*khz\s*[/\-_\s·]+\s*(16|24|32)\s*-?\s*bit")
        .ok()
});
static SHORTHAND_BIT_KHZ_RE: Lazy<Option<Regex>> = Lazy::new(|| {
    Regex::new(
        r"(?i)(?:^|[^0-9])(16|24|32)\s*[-_/]\s*(44\.1|44|48|88\.2|88|96|176\.4|176|192|352\.8|352|384|705\.6|768)(?:k?hz)?(?:$|[^0-9.])",
    )
    .ok()
});

pub const DAP_AUDIO_EXTENSIONS: &[&str] = &[
    "flac", "wav", "dsf", "dff", "ape", "m4a", "alac", "mp3", "ogg", "opus", "wv", "aiff", "aif",
    "aac",
];

pub const DAP_COMPANION_EXTENSIONS: &[&str] = &["cue", "lrc", "jpg", "jpeg", "png", "webp", "bmp"];
pub const DAP_COVER_EXTENSIONS: &[&str] = &["jpg", "jpeg", "png", "webp"];
pub const DAP_COVER_SUBDIRS: &[&str] = &["artwork", "scans", "covers", "cover", "booklet"];

const SKIPPED_ANDROID_DIRS: &[&str] = &[
    "android",
    "dcim",
    "pictures",
    "camera",
    "movies",
    "lost.dir",
    "system volume information",
    "$recycle.bin",
];

/// Single file scheduled to be synced to a DAP device.
#[derive(Debug, Clone)]
pub struct SyncFileItem {
    pub src_path: PathBuf,
    pub rel_path: String,
    pub size_bytes: u64,
}

struct DapServiceInner {
    db: Database,
    library: LibraryService,
    audio: Arc<AudioService>,
    artwork: Mutex<Option<Arc<ArtworkService>>>,
    app_handle: Mutex<Option<AppHandle>>,
    snapshot: Mutex<DapLibrarySnapshot>,
    active_device_id: Mutex<Option<String>>,
    scheduler: scheduler::DapIoScheduler,
    cache_dir: PathBuf,
    covers_dir: PathBuf,
    enrich_gen: AtomicU64,
    enrich_running: AtomicBool,
    cover_rematch_running: AtomicBool,
    cover_rematch_cancel: AtomicBool,
    lan_sync_cancel: Arc<AtomicBool>,
    lan_target_dirs: Mutex<HashMap<String, String>>,
    pending_lan_covers: Mutex<HashMap<String, HashMap<String, String>>>,
    pending_wpd_covers: Mutex<HashMap<String, HashMap<String, Vec<wpd::WpdCoverCandidate>>>>,
    junk_object_ids: Mutex<HashMap<String, Vec<String>>>,
}

/// Unified Portable Hi-Res DAP orchestration service managing dual WPD/MTP + Filesystem
/// transports, hot-plug auto-detection, SQLite instant cache hydration, background header/cover
/// enrichment, metadata edits, AppleDouble cleanup, deletion, playback, local import, and sync.
#[derive(Clone)]
pub struct DapService {
    inner: Arc<DapServiceInner>,
}

impl DapService {
    pub fn new(db: Database, library: LibraryService, audio: Arc<AudioService>) -> Self {
        let data_dir = Database::default_data_dir();
        Self::with_cache_and_covers_dir(
            db,
            library,
            audio,
            data_dir.join("dap_cache"),
            data_dir.join("dap_covers"),
        )
    }

    pub fn with_cache_dir(
        db: Database,
        library: LibraryService,
        audio: Arc<AudioService>,
        cache_dir: PathBuf,
    ) -> Self {
        let covers_dir = cache_dir
            .parent()
            .map(|p| p.join("dap_covers"))
            .unwrap_or_else(|| cache_dir.join("dap_covers"));
        Self::with_cache_and_covers_dir(db, library, audio, cache_dir, covers_dir)
    }

    pub fn with_cache_and_covers_dir(
        db: Database,
        library: LibraryService,
        audio: Arc<AudioService>,
        cache_dir: PathBuf,
        covers_dir: PathBuf,
    ) -> Self {
        let svc = Self {
            inner: Arc::new(DapServiceInner {
                db,
                library,
                audio,
                artwork: Mutex::new(None),
                app_handle: Mutex::new(None),
                snapshot: Mutex::new(DapLibrarySnapshot::default()),
                active_device_id: Mutex::new(None),
                scheduler: scheduler::DapIoScheduler::new(Arc::new(Mutex::new(()))),
                cache_dir,
                covers_dir,
                enrich_gen: AtomicU64::new(0),
                enrich_running: AtomicBool::new(false),
                cover_rematch_running: AtomicBool::new(false),
                cover_rematch_cancel: AtomicBool::new(false),
                lan_sync_cancel: Arc::new(AtomicBool::new(false)),
                lan_target_dirs: Mutex::new(HashMap::new()),
                pending_lan_covers: Mutex::new(HashMap::new()),
                pending_wpd_covers: Mutex::new(HashMap::new()),
                junk_object_ids: Mutex::new(HashMap::new()),
            }),
        };

        // Register lazy MTP/FS track materializer (foreground priority) and priority-aware
        // background next-track prefetcher on AudioService using Weak references to avoid
        // an Arc reference cycle between AudioService and DapServiceInner.
        let weak_inner = Arc::downgrade(&svc.inner);
        svc.inner
            .audio
            .set_track_materializer(Arc::new(move |local_track: &LocalTrack| {
                let inner = weak_inner.upgrade().ok_or_else(|| {
                    AppError::Internal("DAP 服务已释放，无法缓存播放器曲目".to_string())
                })?;
                let dap = DapService { inner };
                dap.materialize_local_track(local_track)
            }));

        let weak_inner_prefetch = Arc::downgrade(&svc.inner);
        svc.inner.audio.set_track_prefetcher(Arc::new(
            move |local_track: &LocalTrack, current_pos_secs: f64, current_dur_secs: f64| {
                let inner = weak_inner_prefetch.upgrade().ok_or_else(|| {
                    AppError::Internal("DAP 服务已释放，无法预缓存播放器曲目".to_string())
                })?;
                let dap = DapService { inner };
                dap.prefetch_local_track(local_track, current_pos_secs, current_dur_secs)
            },
        ));

        svc
    }

    pub fn attach_app_handle(&self, handle: AppHandle) {
        if let Ok(mut guard) = self.inner.app_handle.lock() {
            *guard = Some(handle);
        }
    }

    pub fn set_artwork_service(&self, artwork: Arc<ArtworkService>) {
        if let Ok(mut guard) = self.inner.artwork.lock() {
            *guard = Some(artwork);
        }
    }

    /// Background hot-plug watcher polling every 2500ms with non-blocking `io_lock.try_lock()`
    /// so active transfers/edits/scans never experience lock contention.
    pub fn spawn_hotplug_watcher(&self) {
        let service = self.clone();
        tauri::async_runtime::spawn(async move {
            // Proactively disable spacedesk Android USB hijack on startup so FiiO M21 plug-ins stay in MTP.
            let _ = tokio::task::spawn_blocking(usb_diag::ensure_spacedesk_android_usb_disabled).await;

            // Brief startup delay so main window mounts event listeners cleanly
            tokio::time::sleep(Duration::from_millis(1200)).await;

            let mut last_active_fp: Option<(String, Vec<(String, u64)>)> = None;
            let mut last_available_ids: Vec<String> = Vec::new();
            let mut last_diag_kind: Option<String> = None;
            let mut initialized = false;

            loop {
                let svc = service.clone();
                let prev_active = last_active_fp.clone();
                let prev_avail = last_available_ids.clone();
                let prev_diag = last_diag_kind.clone();

                let tick = tokio::task::spawn_blocking(move || {
                    svc.hotplug_poll_tick(prev_active, prev_avail, prev_diag, !initialized)
                })
                .await;

                if let Ok(Some((next_active, next_avail, next_diag))) = tick {
                    last_active_fp = next_active;
                    last_available_ids = next_avail;
                    last_diag_kind = next_diag;
                    initialized = true;
                }

                tokio::time::sleep(Duration::from_millis(2500)).await;
            }
        });
    }

    fn hotplug_poll_tick(
        &self,
        prev_active: Option<(String, Vec<(String, u64)>)>,
        prev_avail: Vec<String>,
        prev_diag_kind: Option<String>,
        is_first_tick: bool,
    ) -> Option<(Option<(String, Vec<(String, u64)>)>, Vec<String>, Option<String>)> {
        let Some(_io_guard) = self.inner.scheduler.try_acquire_hotplug() else {
            return None;
        };

        let devices = self.enumerate_all_devices_locked();
        let avail_ids: Vec<String> = devices.iter().map(|d| d.device_id.clone()).collect();
        let chosen = self.pick_default_device(&devices, None);
        let usb_diagnostic = usb_diag::detect_usb_diagnostic(chosen.as_ref());
        let next_diag_kind = usb_diagnostic.as_ref().map(|d| d.kind.clone());
        let next_active_fp = chosen.as_ref().map(|d| {
            let mut storage_fp: Vec<(String, u64)> = d
                .storages
                .iter()
                .map(|s| (s.storage_id.clone(), s.total_bytes))
                .collect();
            storage_fp.sort_by(|a, b| a.0.cmp(&b.0));
            (d.device_id.clone(), storage_fp)
        });

        let active_changed = next_active_fp != prev_active;
        let avail_changed = avail_ids != prev_avail;
        let diag_changed = next_diag_kind != prev_diag_kind;

        if !active_changed && !avail_changed && !diag_changed && !is_first_tick {
            return Some((next_active_fp, avail_ids, next_diag_kind));
        }

        if let Some(dev) = chosen {
            if active_changed || is_first_tick {
                let auto_detected =
                    dev.is_fiio_matched || dev.transport == DapTransport::LanWifi;
                info!(
                    "DAP hot-plug detected: {} ({:?}, storages={})",
                    dev.name,
                    dev.transport,
                    dev.storages.len()
                );
                if let Ok(snap) = self.scan_device_locked(&dev, devices.clone(), auto_detected) {
                    let _ = snap;
                }
            } else if avail_changed || diag_changed {
                if let Ok(mut snap) = self.inner.snapshot.lock() {
                    snap.available_devices = devices.clone();
                    snap.usb_diagnostic = usb_diagnostic.clone();
                }
                self.emit_status(DapStatusEvent {
                    connected: true,
                    scanning: false,
                    auto_detected: false,
                    device: Some(dev),
                    available_devices: devices,
                    message: usb_diagnostic
                        .as_ref()
                        .map(|d| d.title.clone())
                        .unwrap_or_else(|| "可用播放器设备列表已更新".to_string()),
                    usb_diagnostic,
                });
            }
        } else if prev_active.is_some() || avail_changed || diag_changed || is_first_tick {
            // Previously active device disconnected, available list changed, or USB diagnostic changed.
            self.inner.enrich_gen.fetch_add(1, Ordering::SeqCst);
            if let Ok(mut active) = self.inner.active_device_id.lock() {
                *active = None;
            }
            let empty_snap = DapLibrarySnapshot {
                device: None,
                available_devices: devices.clone(),
                albums: Vec::new(),
                tracks: Vec::new(),
                total_albums: 0,
                total_tracks: 0,
                total_music_bytes: 0,
                scanned_at: Utc::now().timestamp(),
                scanning: false,
                enriching: false,
                enrich_done: 0,
                enrich_total: 0,
                hidden_junk_count: 0,
                hidden_junk_bytes: 0,
                from_cache: false,
                usb_diagnostic: usb_diagnostic.clone(),
            };
            if let Ok(mut snap) = self.inner.snapshot.lock() {
                *snap = empty_snap.clone();
            }
            self.emit_library_updated(&empty_snap);
            self.emit_status(DapStatusEvent {
                connected: false,
                scanning: false,
                auto_detected: false,
                device: None,
                available_devices: devices,
                message: usb_diagnostic
                    .as_ref()
                    .map(|d| d.title.clone())
                    .unwrap_or_else(|| {
                        if prev_active.is_some() {
                            "播放器已断开连接".to_string()
                        } else {
                            "等待连接便携播放器或 TF 存储卡".to_string()
                        }
                    }),
                usb_diagnostic,
            });
        }

        Some((next_active_fp, avail_ids, next_diag_kind))
    }

    /// Enumerate all connected WPD/MTP + Removable Drive + Custom Folder DAP devices.
    pub fn list_devices(&self) -> AppResult<Vec<DapDeviceInfo>> {
        let _guard = self.lock_io()?;
        let devices = self.enumerate_all_devices_locked();
        if let Ok(mut snap) = self.inner.snapshot.lock() {
            snap.available_devices = devices.clone();
        }
        Ok(devices)
    }

    pub fn get_snapshot(&self) -> AppResult<DapLibrarySnapshot> {
        let live_ready = {
            let snap = self
                .inner
                .snapshot
                .lock()
                .map_err(|_| AppError::Internal("DAP snapshot lock poisoned".to_string()))?;
            if snap.scanned_at > 0 || snap.scanning {
                Some(snap.clone())
            } else {
                None
            }
        };
        if let Some(mut ready) = live_ready {
            hydrate_dap_snapshot_cover_thumbs(&mut ready);
            return Ok(ready);
        }

        // Instant < 30ms hydration from SQLite snapshot cache if a preferred/active device is known,
        // while a non-blocking background thread diffs live device files.
        let cached_dev_id = self
            .inner
            .active_device_id
            .lock()
            .ok()
            .and_then(|g| g.clone())
            .or_else(|| {
                self.inner
                    .db
                    .get_settings()
                    .ok()
                    .and_then(|s| s.preferred_dap_device_id)
            });

        if let Some(dev_id) = cached_dev_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            if let Ok(Some(mut cached)) = self.inner.db.load_dap_snapshot_cache(dev_id) {
                hydrate_dap_snapshot_cover_thumbs(&mut cached);
                cached.from_cache = true;
                cached.scanning = true;
                cached.enriching = false;
                if let Ok(mut snap) = self.inner.snapshot.lock() {
                    if snap.scanned_at == 0 && !snap.scanning {
                        *snap = cached.clone();
                    } else {
                        let mut existing = snap.clone();
                        drop(snap);
                        hydrate_dap_snapshot_cover_thumbs(&mut existing);
                        return Ok(existing);
                    }
                }
                self.emit_library_updated(&cached);

                let svc = self.clone();
                let _ = std::thread::Builder::new()
                    .name("dap-live-diff".to_string())
                    .spawn(move || {
                        for attempt in 0..3 {
                            if attempt > 0 {
                                std::thread::sleep(Duration::from_secs(4));
                            }
                            let Ok(guard) = svc.inner.scheduler.acquire_background_slice() else {
                                break;
                            };
                            let scan_res = svc.scan_library_locked(None, true);
                            drop(guard);
                            // Retry once more after yielding if preempted by a foreground waiter.
                            let still_has_fg = svc.inner.scheduler.has_foreground_waiters();
                            if scan_res.is_ok() && !still_has_fg {
                                break;
                            }
                        }
                    });

                return Ok(cached);
            }
        }

        let _guard = self.lock_io()?;
        self.scan_library_locked(None, true)
    }

    pub fn fix_usb_conflict(&self) -> AppResult<DapLibrarySnapshot> {
        let _ = usb_diag::ensure_spacedesk_android_usb_disabled();
        self.scan_library(None)
    }

    pub fn select_device(&self, device_id: &str) -> AppResult<DapLibrarySnapshot> {
        let trimmed = device_id.trim();
        if trimmed.is_empty() {
            return Err(AppError::InvalidInput("device_id 不能为空".to_string()));
        }
        let mut settings = self.inner.db.get_settings().unwrap_or_default();
        settings.preferred_dap_device_id = Some(trimmed.to_string());
        self.inner.db.save_settings(&settings)?;

        if let Ok(mut active) = self.inner.active_device_id.lock() {
            *active = Some(trimmed.to_string());
        }
        self.scan_library(Some(trimmed))
    }

    pub fn scan_library(&self, device_id: Option<&str>) -> AppResult<DapLibrarySnapshot> {
        let _guard = self.lock_io()?;
        self.scan_library_locked(device_id, false)
    }

    pub fn bind_custom_folder(&self, folder_path: &str) -> AppResult<DapLibrarySnapshot> {
        let trimmed = folder_path.trim();
        if trimmed.is_empty() {
            return Err(AppError::InvalidInput("目录路径不能为空".to_string()));
        }
        let path = PathBuf::from(trimmed);
        if !path.is_dir() {
            return Err(AppError::InvalidInput(format!(
                "目录不存在或不可访问: {trimmed}"
            )));
        }

        let norm_new = normalize_path_key(&path);
        let mut settings = self.inner.db.get_settings().unwrap_or_default();
        let already = settings
            .dap_custom_roots
            .iter()
            .any(|p| normalize_path_key(Path::new(p)) == norm_new);
        if !already {
            settings
                .dap_custom_roots
                .push(path.to_string_lossy().into_owned());
        }

        let _guard = self.lock_io()?;
        let dev_id = fs_backend::custom_folder_device_id(&path);
        settings.preferred_dap_device_id = Some(dev_id.clone());
        self.inner.db.save_settings(&settings)?;

        // Match either custom folder ID or removable drive covering the same root.
        let devices = self.enumerate_all_devices_locked();
        let matched = devices
            .iter()
            .find(|d| {
                d.device_id == dev_id
                    || d.root_path_hint
                        .as_deref()
                        .is_some_and(|h| normalize_path_key(Path::new(h)) == norm_new)
            })
            .cloned()
            .ok_or_else(|| AppError::NotFound(format!("无法加载绑定目录: {trimmed}")))?;

        if matched.device_id != dev_id {
            settings.preferred_dap_device_id = Some(matched.device_id.clone());
            self.inner.db.save_settings(&settings)?;
        }

        self.scan_device_locked(&matched, devices, false)
    }

    pub fn unbind_custom_folder(&self, folder_path: &str) -> AppResult<DapLibrarySnapshot> {
        let trimmed = folder_path.trim();
        let norm_target = normalize_path_key(Path::new(trimmed));
        let target_custom_id = fs_backend::custom_folder_device_id(Path::new(trimmed));

        let mut settings = self.inner.db.get_settings().unwrap_or_default();
        settings
            .dap_custom_roots
            .retain(|p| normalize_path_key(Path::new(p)) != norm_target);
        if settings.preferred_dap_device_id.as_deref() == Some(target_custom_id.as_str()) {
            settings.preferred_dap_device_id = None;
        }
        self.inner.db.save_settings(&settings)?;

        if let Ok(mut active) = self.inner.active_device_id.lock() {
            if active.as_deref() == Some(target_custom_id.as_str()) {
                *active = None;
            }
        }

        let _guard = self.lock_io()?;
        self.scan_library_locked(None, false)
    }

    /// Discover LAN Wi-Fi DAP devices via UDP `:28921` broadcast plus direct HTTP probing of
    /// saved paired endpoints (supporting AP-isolated routers).
    pub fn discover_lan_devices(&self) -> AppResult<Vec<LanDiscoveredDap>> {
        let saved = lan_backend::load_saved_lan_endpoints(&self.inner.db);
        Ok(lan_backend::discover_lan_daps(
            &saved,
            Duration::from_millis(1200),
        ))
    }

    /// Pair and connect a LAN Wi-Fi DAP (`GET /api/status` with `X-HiRes-Pin`), persisting the
    /// endpoint credentials into the encrypted local secret store and scanning its library.
    pub fn pair_lan_device(&self, req: LanPairRequest) -> AppResult<DapLibrarySnapshot> {
        let (ip, port) = lan_backend::parse_lan_host_and_port(&req.ip, req.port)?;
        let saved_list = lan_backend::load_saved_lan_endpoints(&self.inner.db);
        let existing_for_addr = saved_list
            .iter()
            .find(|ep| ep.last_ip.eq_ignore_ascii_case(&ip) && ep.port == port);

        let pin = {
            let trimmed = req.pin.trim();
            if !trimmed.is_empty() {
                trimmed.to_string()
            } else {
                existing_for_addr
                    .map(|ep| ep.pin.clone())
                    .unwrap_or_default()
            }
        };

        let fallback_name = req
            .device_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| existing_for_addr.map(|ep| ep.device_name.as_str()));
        let fallback_id = existing_for_addr.map(|ep| ep.device_id.as_str());

        let status_info = lan_backend::fetch_lan_status(
            &ip,
            port,
            &pin,
            fallback_name,
            fallback_id,
            None,
        )?;

        if let Some(ref remote_dir) = status_info.target_dir {
            if let Ok(mut map) = self.inner.lan_target_dirs.lock() {
                map.insert(status_info.device.device_id.clone(), remote_dir.clone());
            }
        }

        let endpoint = lan_backend::SavedLanEndpoint {
            device_id: status_info.device.device_id.clone(),
            device_name: status_info.device.name.clone(),
            last_ip: ip,
            port,
            pin,
            paired_at: Utc::now().timestamp(),
        };
        lan_backend::upsert_saved_lan_endpoint(&self.inner.db, endpoint)?;

        let mut settings = self.inner.db.get_settings().unwrap_or_default();
        settings.preferred_dap_device_id = Some(status_info.device.device_id.clone());
        self.inner.db.save_settings(&settings)?;

        let _guard = self.lock_io()?;
        if let Ok(mut active) = self.inner.active_device_id.lock() {
            *active = Some(status_info.device.device_id.clone());
        }

        let mut devices = self.enumerate_all_devices_locked();
        if let Some(pos) = devices
            .iter()
            .position(|d| d.device_id == status_info.device.device_id)
        {
            devices[pos] = status_info.device.clone();
        } else {
            devices.insert(0, status_info.device.clone());
        }

        self.scan_device_locked(&status_info.device, devices, false)
    }

    /// Disconnect and forget a paired LAN Wi-Fi DAP endpoint, falling back cleanly to any
    /// connected USB/TF DAP or disconnected state.
    pub fn disconnect_lan_device(&self, device_id: &str) -> AppResult<DapLibrarySnapshot> {
        let mut target_id = device_id.trim().to_string();
        if target_id.is_empty() {
            if let Ok(snap) = self.inner.snapshot.lock() {
                if let Some(dev) = snap
                    .device
                    .as_ref()
                    .filter(|d| d.transport == DapTransport::LanWifi)
                {
                    target_id = dev.device_id.clone();
                }
            }
        }
        if target_id.is_empty() {
            return Err(AppError::InvalidInput("无线播放器设备 ID 不能为空".to_string()));
        }

        let canonical_target = lan_backend::canonical_lan_device_id(&target_id);
        lan_backend::remove_saved_lan_endpoint(&self.inner.db, &target_id)?;
        if let Ok(mut map) = self.inner.lan_target_dirs.lock() {
            map.remove(&target_id);
            map.remove(&canonical_target);
        }
        if let Ok(mut map) = self.inner.pending_lan_covers.lock() {
            map.remove(&target_id);
            map.remove(&canonical_target);
        }

        let mut settings = self.inner.db.get_settings().unwrap_or_default();
        if settings.preferred_dap_device_id.as_deref().is_some_and(|p| {
            p == target_id || p == canonical_target
        }) {
            settings.preferred_dap_device_id = None;
            self.inner.db.save_settings(&settings)?;
        }

        if let Ok(mut active) = self.inner.active_device_id.lock() {
            if active
                .as_deref()
                .is_some_and(|a| a == target_id || a == canonical_target)
            {
                *active = None;
            }
        }

        let _guard = self.lock_io()?;
        self.scan_library_locked(None, false)
    }

    /// Lazily load full track list for an album on a connected LAN Wi-Fi DAP
    /// (`GET /api/album?id=<urlencoded>`), merging the tracks into both the live
    /// in-memory `DapLibrarySnapshot` and SQLite snapshot cache.
    pub fn load_lan_album_tracks(
        &self,
        device_id: &str,
        album_id: &str,
    ) -> AppResult<Vec<DapTrack>> {
        let clean_album_id = album_id.trim().strip_prefix("dap::").unwrap_or(album_id.trim());
        if clean_album_id.is_empty() {
            return Err(AppError::InvalidInput("专辑 ID 不能为空".to_string()));
        }

        let effective_device_id = {
            let trimmed = device_id.trim();
            if !trimmed.is_empty() {
                lan_backend::canonical_lan_device_id(trimmed)
            } else {
                let snap = self
                    .inner
                    .snapshot
                    .lock()
                    .map_err(|_| AppError::Internal("DAP snapshot lock poisoned".to_string()))?;
                snap.device
                    .as_ref()
                    .filter(|d| d.transport == DapTransport::LanWifi)
                    .map(|d| d.device_id.clone())
                    .ok_or_else(|| {
                        AppError::NotFound("当前未连接无线播放器，无法读取远端曲目".to_string())
                    })?
            }
        };

        let endpoint = self.resolve_lan_endpoint(&effective_device_id)?;

        // Resolve raw remote album ID from cached snapshot's `folder_object_id` (or `album_id` itself).
        let matched_album: Option<DapAlbum> = self
            .inner
            .snapshot
            .lock()
            .ok()
            .and_then(|snap| {
                snap.albums
                    .iter()
                    .find(|a| {
                        a.device_id == effective_device_id
                            && (a.id == clean_album_id
                                || lan_backend::decode_lan_album_object_id(&a.folder_object_id)
                                    .is_some_and(|(raw, _)| raw == clean_album_id))
                    })
                    .cloned()
            });

        let raw_remote_album_id = matched_album
            .as_ref()
            .and_then(|alb| lan_backend::decode_lan_album_object_id(&alb.folder_object_id))
            .map(|(raw_id, _)| raw_id)
            .unwrap_or_else(|| clean_album_id.to_string());

        let mut fetched =
            lan_backend::fetch_lan_album_tracks(&endpoint, &endpoint.pin, &raw_remote_album_id)?;

        let canonical_album_id = matched_album
            .as_ref()
            .map(|a| a.id.clone())
            .unwrap_or_else(|| {
                fetched
                    .first()
                    .map(|t| t.album_id.clone())
                    .unwrap_or_else(|| {
                        stable_dap_id(&format!("{effective_device_id}|alb|{raw_remote_album_id}"))
                    })
            });

        for tr in &mut fetched {
            tr.device_id = effective_device_id.clone();
            tr.album_id = canonical_album_id.clone();
            if let Some(ref alb) = matched_album {
                tr.storage_id = alb.storage_id.clone();
                tr.storage_name = alb.storage_name.clone();
                tr.parent_object_id = alb.folder_object_id.clone();
                if tr.album_title.trim().is_empty() {
                    tr.album_title = alb.title.clone();
                }
                if tr.artist.trim().is_empty() || is_unknown_dap_artist(&tr.artist) {
                    if !is_unknown_dap_artist(&alb.artist) {
                        tr.artist = alb.artist.clone();
                    }
                }
            }
        }
        sort_dap_tracks(&mut fetched);

        // Merge into live DapLibrarySnapshot and SQLite snapshot cache.
        let updated_snapshot = {
            let mut snap = self
                .inner
                .snapshot
                .lock()
                .map_err(|_| AppError::Internal("DAP snapshot lock poisoned".to_string()))?;

            snap.tracks
                .retain(|t| !(t.device_id == effective_device_id && t.album_id == canonical_album_id));
            snap.tracks.extend(fetched.clone());

            if let Some(alb) = snap
                .albums
                .iter_mut()
                .find(|a| a.device_id == effective_device_id && a.id == canonical_album_id)
            {
                if !fetched.is_empty() {
                    let (_, _, dir_hint) = infer_folder_metadata(&alb.folder_name);
                    let (badge, sr, bd) =
                        format_badge_from_tracks(&fetched, dir_hint.as_deref());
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
                        alb.bitrate_kbps = compute_album_avg_bitrate(&fetched);
                    }
                    alb.track_count = fetched.len() as u32;
                    let tracks_dur: f64 = fetched.iter().map(|t| t.duration_secs.max(0.0)).sum();
                    if tracks_dur > 0.0 {
                        alb.total_duration_secs = tracks_dur;
                    }
                    if alb.total_bytes == 0 {
                        alb.total_bytes = fetched.iter().map(|t| t.size_bytes).sum();
                    }
                }
            }

            let sum_alb_tracks: u32 = snap.albums.iter().map(|a| a.track_count).sum();
            snap.total_tracks = (snap.tracks.len() as u32).max(sum_alb_tracks);
            let sum_alb_bytes: u64 = snap.albums.iter().map(|a| a.total_bytes).sum();
            let sum_trk_bytes: u64 = snap.tracks.iter().map(|t| t.size_bytes).sum();
            snap.total_music_bytes = sum_alb_bytes.max(sum_trk_bytes);
            snap.clone()
        };

        let _ = self
            .inner
            .db
            .save_dap_snapshot_cache(&effective_device_id, &updated_snapshot);
        self.emit_library_updated(&updated_snapshot);

        Ok(fetched)
    }

    /// Bidirectionally exchange favorite tracks/albums with a connected LAN Wi-Fi DAP
    /// (`POST /api/favorites/sync`), matching returned remote favorites against local tracks
    /// by normalized relative path with `(title, artist, album)` / `(title, artist)` fallback.
    pub fn sync_favorites_with_player(
        &self,
        device_id: Option<&str>,
    ) -> AppResult<LanFavoritesSyncResult> {
        let device = {
            let explicit = device_id.map(str::trim).filter(|s| !s.is_empty());
            let from_snap = self.inner.snapshot.lock().ok().and_then(|snap| {
                if let Some(req_id) = explicit {
                    let canon = lan_backend::canonical_lan_device_id(req_id);
                    snap.device
                        .as_ref()
                        .filter(|d| d.device_id == req_id || d.device_id == canon)
                        .cloned()
                        .or_else(|| {
                            snap.available_devices
                                .iter()
                                .find(|d| d.device_id == req_id || d.device_id == canon)
                                .cloned()
                        })
                } else {
                    snap.device
                        .as_ref()
                        .filter(|d| d.transport == DapTransport::LanWifi)
                        .cloned()
                        .or_else(|| {
                            snap.available_devices
                                .iter()
                                .find(|d| d.transport == DapTransport::LanWifi)
                                .cloned()
                        })
                }
            });

            match from_snap {
                Some(dev) => dev,
                None => {
                    let _guard = self.lock_io()?;
                    self.resolve_device_locked(explicit)?
                }
            }
        };

        if device.transport != DapTransport::LanWifi {
            return Err(AppError::InvalidInput(
                "收藏同步仅支持无线局域网连接的便携播放器".to_string(),
            ));
        }
        let endpoint = self.resolve_lan_endpoint(&device.device_id)?;

        let all_local_albums = self.inner.db.list_local_albums(None, None, false)?;
        let album_by_id: HashMap<&str, &crate::models::LocalAlbum> = all_local_albums
            .iter()
            .map(|a| (a.id.as_str(), a))
            .collect();

        let local_fav_tracks = self.inner.db.list_favorite_tracks()?;
        let local_fav_albums = self.inner.db.list_local_albums(None, None, true)?;

        let existing_fav_track_ids: HashSet<String> =
            local_fav_tracks.iter().map(|t| t.id.clone()).collect();
        let existing_fav_album_ids: HashSet<String> =
            local_fav_albums.iter().map(|a| a.id.clone()).collect();

        let outbound_tracks: Vec<lan_backend::LanFavoriteTrackPayload> = local_fav_tracks
            .iter()
            .map(|tr| {
                let alb = album_by_id.get(tr.album_id.as_str()).copied();
                let rel = build_local_track_portable_rel(tr, alb.map(|a| a.folder_path.as_str()));
                lan_backend::LanFavoriteTrackPayload {
                    relative_path: (!rel.is_empty()).then_some(rel),
                    title: Some(tr.title.clone()),
                    artist: Some(tr.artist.clone()),
                    album: alb.map(|a| a.title.clone()),
                }
            })
            .collect();

        let outbound_albums: Vec<lan_backend::LanFavoriteAlbumPayload> = local_fav_albums
            .iter()
            .map(|alb| {
                let leaf = Path::new(&alb.folder_path)
                    .file_name()
                    .and_then(|n| n.to_str())
                    .map(lan_backend::sanitize_exfat_rel_path)
                    .filter(|s| !s.is_empty());
                lan_backend::LanFavoriteAlbumPayload {
                    relative_path: leaf.clone(),
                    relative_dir: None,
                    folder_name: leaf,
                    title: Some(alb.title.clone()),
                    artist: Some(alb.artist.clone()),
                }
            })
            .collect();

        let req_payload = lan_backend::LanFavoritesSyncPayload {
            tracks: outbound_tracks,
            albums: outbound_albums,
        };

        let remote_resp =
            lan_backend::sync_lan_favorites(&endpoint, &endpoint.pin, &req_payload)?;

        if !remote_resp.supported {
            return Ok(LanFavoritesSyncResult {
                device_name: device.name,
                pushed_count: 0,
                pulled_count: 0,
                matched_local_count: 0,
                total_remote_count: 0,
                note: "播放器当前版本暂不支持收藏同步".to_string(),
            });
        }

        // Index local tracks & albums for bidirectional pull matching.
        let all_local_tracks = self.inner.db.list_all_local_tracks(None, None)?;
        let mut track_rel_index: HashMap<String, String> =
            HashMap::with_capacity(all_local_tracks.len() * 3);
        let mut track_suffix2_index: HashMap<String, String> =
            HashMap::with_capacity(all_local_tracks.len() * 2);
        let mut track_full_meta_index: HashMap<(String, String, String), String> =
            HashMap::with_capacity(all_local_tracks.len());
        let mut track_ta_index: HashMap<(String, String), String> =
            HashMap::with_capacity(all_local_tracks.len());

        for tr in &all_local_tracks {
            let alb = album_by_id.get(tr.album_id.as_str()).copied();
            let portable_rel =
                build_local_track_portable_rel(tr, alb.map(|a| a.folder_path.as_str()));
            if !portable_rel.is_empty() {
                let key_lower = portable_rel.to_ascii_lowercase();
                track_rel_index
                    .entry(key_lower.clone())
                    .or_insert_with(|| tr.id.clone());
                let segs: Vec<&str> = key_lower.split('/').filter(|s| !s.is_empty()).collect();
                if segs.len() >= 2 {
                    let s2 = format!("{}/{}", segs[segs.len() - 2], segs[segs.len() - 1]);
                    track_suffix2_index
                        .entry(s2)
                        .or_insert_with(|| tr.id.clone());
                }
            }

            let full_norm = tr
                .file_path
                .trim()
                .replace('\\', "/")
                .trim_matches('/')
                .to_ascii_lowercase();
            if !full_norm.is_empty() {
                track_rel_index
                    .entry(full_norm.clone())
                    .or_insert_with(|| tr.id.clone());
                let segs: Vec<&str> = full_norm.split('/').filter(|s| !s.is_empty()).collect();
                if segs.len() >= 2 {
                    let s2 = format!("{}/{}", segs[segs.len() - 2], segs[segs.len() - 1]);
                    track_suffix2_index
                        .entry(s2.clone())
                        .or_insert_with(|| tr.id.clone());
                    let s2_san = lan_backend::sanitize_exfat_rel_path(&s2).to_ascii_lowercase();
                    track_suffix2_index
                        .entry(s2_san)
                        .or_insert_with(|| tr.id.clone());
                }
            }

            let tn = normalize_favorite_match_token(&tr.title);
            let an = normalize_favorite_match_token(&tr.artist);
            let aln = alb
                .map(|a| normalize_favorite_match_token(&a.title))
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

        let mut matched_local_track_ids: Vec<String> = Vec::new();
        let mut seen_matched_tracks: HashSet<String> = HashSet::new();
        let mut newly_fav_track_ids: Vec<String> = Vec::new();

        for remote_tr in &remote_resp.tracks {
            let mut resolved: Option<String> = None;
            if let Some(raw_rel) = remote_tr
                .relative_path
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let norm = raw_rel
                    .replace('\\', "/")
                    .trim_matches('/')
                    .to_ascii_lowercase();
                let san = lan_backend::sanitize_exfat_rel_path(raw_rel).to_ascii_lowercase();
                resolved = track_rel_index
                    .get(&norm)
                    .or_else(|| track_rel_index.get(&san))
                    .cloned()
                    .or_else(|| {
                        let segs: Vec<&str> = san.split('/').filter(|s| !s.is_empty()).collect();
                        if segs.len() >= 2 {
                            let s2 =
                                format!("{}/{}", segs[segs.len() - 2], segs[segs.len() - 1]);
                            track_suffix2_index.get(&s2).cloned()
                        } else {
                            None
                        }
                    });
            }

            if resolved.is_none() {
                if let Some(tn) = remote_tr
                    .title
                    .as_deref()
                    .map(normalize_favorite_match_token)
                    .filter(|s| !s.is_empty())
                {
                    let an = remote_tr
                        .artist
                        .as_deref()
                        .map(normalize_favorite_match_token)
                        .unwrap_or_default();
                    let aln = remote_tr
                        .album
                        .as_deref()
                        .map(normalize_favorite_match_token)
                        .unwrap_or_default();
                    resolved = track_full_meta_index
                        .get(&(tn.clone(), an.clone(), aln))
                        .cloned()
                        .or_else(|| track_ta_index.get(&(tn, an)).cloned());
                }
            }

            if let Some(tid) = resolved {
                if seen_matched_tracks.insert(tid.clone()) {
                    if !existing_fav_track_ids.contains(&tid) {
                        newly_fav_track_ids.push(tid.clone());
                    }
                    matched_local_track_ids.push(tid);
                }
            }
        }

        if !newly_fav_track_ids.is_empty() {
            let _ = self
                .inner
                .db
                .set_tracks_favorite_batch(&newly_fav_track_ids, true)?;
        }

        // Also merge returned favorite albums when present.
        if !remote_resp.albums.is_empty() {
            let mut alb_folder_index: HashMap<String, String> =
                HashMap::with_capacity(all_local_albums.len() * 2);
            let mut alb_meta_index: HashMap<(String, String), String> =
                HashMap::with_capacity(all_local_albums.len());
            for alb in &all_local_albums {
                if let Some(leaf) = Path::new(&alb.folder_path)
                    .file_name()
                    .and_then(|n| n.to_str())
                {
                    let k = lan_backend::sanitize_exfat_rel_path(leaf).to_ascii_lowercase();
                    if !k.is_empty() {
                        alb_folder_index.entry(k).or_insert_with(|| alb.id.clone());
                    }
                }
                let tn = normalize_favorite_match_token(&alb.title);
                let an = normalize_favorite_match_token(&alb.artist);
                if !tn.is_empty() {
                    alb_meta_index
                        .entry((tn, an))
                        .or_insert_with(|| alb.id.clone());
                }
            }

            let mut newly_fav_album_ids: Vec<String> = Vec::new();
            let mut seen_aids: HashSet<String> = HashSet::new();
            for remote_alb in &remote_resp.albums {
                let mut resolved: Option<String> = None;
                for raw_path in [
                    remote_alb.folder_name.as_deref(),
                    remote_alb.relative_dir.as_deref(),
                    remote_alb.relative_path.as_deref(),
                ]
                .into_iter()
                .flatten()
                {
                    let san = lan_backend::sanitize_exfat_rel_path(raw_path).to_ascii_lowercase();
                    let leaf = san.rsplit('/').next().unwrap_or(&san);
                    if let Some(aid) = alb_folder_index.get(leaf) {
                        resolved = Some(aid.clone());
                        break;
                    }
                }
                if resolved.is_none() {
                    if let Some(tn) = remote_alb
                        .title
                        .as_deref()
                        .map(normalize_favorite_match_token)
                        .filter(|s| !s.is_empty())
                    {
                        let an = remote_alb
                            .artist
                            .as_deref()
                            .map(normalize_favorite_match_token)
                            .unwrap_or_default();
                        resolved = alb_meta_index.get(&(tn, an)).cloned();
                    }
                }
                if let Some(aid) = resolved {
                    if seen_aids.insert(aid.clone()) && !existing_fav_album_ids.contains(&aid) {
                        newly_fav_album_ids.push(aid);
                    }
                }
            }
            if !newly_fav_album_ids.is_empty() {
                let _ = self
                    .inner
                    .db
                    .set_albums_favorite_batch(&newly_fav_album_ids, true)?;
            }
        }

        let pushed_count = remote_resp
            .added_tracks
            .unwrap_or(local_fav_tracks.len() as u32);
        let pulled_count = newly_fav_track_ids.len() as u32;
        let matched_local_count = matched_local_track_ids.len() as u32;
        let total_remote_count = remote_resp.tracks.len() as u32;

        let note = if pulled_count > 0 || pushed_count > 0 {
            format!(
                "已推送 {} 项至 {}，本地新增合并 {} 项（远端共 {} 项）",
                pushed_count, device.name, pulled_count, total_remote_count
            )
        } else {
            format!(
                "收藏列表已与 {} 保持一致（远端共 {} 项）",
                device.name, total_remote_count
            )
        };

        Ok(LanFavoritesSyncResult {
            device_name: device.name,
            pushed_count,
            pulled_count,
            matched_local_count,
            total_remote_count,
            note,
        })
    }

    /// Resolve active connected `LanWifi` DAP connection credentials `(ip, port, pin, device_name)`.
    pub fn active_lan_connection_info(
        &self,
        device_id: Option<&str>,
    ) -> AppResult<(String, u16, String, String)> {
        let (endpoint, device_name) = self.resolve_active_lan_endpoint(device_id)?;
        Ok((endpoint.last_ip, endpoint.port, endpoint.pin, device_name))
    }

    /// Fetch live now-playing state from the active connected LAN player, populating `device_name`
    /// from the paired endpoint when omitted by the player.
    pub fn get_player_now_playing(
        &self,
        device_id: Option<&str>,
    ) -> AppResult<LanNowPlayingSnapshot> {
        let (endpoint, device_name) = self.resolve_active_lan_endpoint(device_id)?;
        let mut snap = lan_backend::fetch_lan_now_playing(&endpoint, &endpoint.pin)?;
        if snap.device_name.trim().is_empty() {
            snap.device_name = device_name;
        }
        Ok(snap)
    }

    /// Send a HiRes Remote transport command to the active connected LAN player, populating
    /// `device_name` from the paired endpoint when omitted by the player.
    pub fn send_remote_transport(
        &self,
        device_id: Option<&str>,
        cmd: &LanTransportCommand,
    ) -> AppResult<LanNowPlayingSnapshot> {
        let (endpoint, device_name) = self.resolve_active_lan_endpoint(device_id)?;
        let mut snap = lan_backend::send_lan_transport_command(&endpoint, &endpoint.pin, cmd)?;
        if snap.device_name.trim().is_empty() {
            snap.device_name = device_name;
        }
        Ok(snap)
    }

    /// Bidirectionally synchronize the cross-platform Collection Journal (favorites, playlists,
    /// play stats, and lyric timing offsets) with the active connected LAN player via
    /// `POST /api/journal/sync`, gracefully falling back to `sync_favorites_with_player` when
    /// connected to an older player build without `/api/journal/sync`.
    pub fn sync_journal_with_player(
        &self,
        device_id: Option<&str>,
    ) -> AppResult<JournalSyncResult> {
        let (endpoint, device_name) = self.resolve_active_lan_endpoint(device_id)?;
        let local_device_name = std::env::var("COMPUTERNAME")
            .ok()
            .or_else(|| std::env::var("HOSTNAME").ok())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "HiResDesk PC".to_string());
        let local_device_id = match self.inner.db.get_secret("pc_lan_device_id_v1") {
            Ok(Some(saved)) if !saved.trim().is_empty() => saved.trim().to_string(),
            _ => {
                let fresh = Uuid::new_v4().to_string();
                let _ = self.inner.db.set_secret("pc_lan_device_id_v1", &fresh);
                fresh
            }
        };

        let local_bundle = crate::journal_sync::export_journal_bundle(
            &self.inner.db,
            &local_device_name,
            &local_device_id,
        )?;

        let (remote_journal, remote_summary, supported) =
            lan_backend::sync_lan_journal(&endpoint, &endpoint.pin, &local_bundle)?;

        if supported {
            let summary = if let Some(remote_bundle) = remote_journal {
                crate::journal_sync::merge_journal_bundle(&self.inner.db, &remote_bundle)?
            } else {
                JournalMergeSummary::default()
            };
            return Ok(JournalSyncResult {
                device_name,
                summary,
                remote_summary,
                note: "已完成双向典藏日志同步".to_string(),
            });
        }

        let fav_res = self.sync_favorites_with_player(
            device_id.or(Some(endpoint.device_id.as_str())),
        )?;
        let summary = JournalMergeSummary {
            added_favorite_tracks: fav_res.pulled_count,
            ..Default::default()
        };
        let fallback_remote_summary = if fav_res.pushed_count > 0 {
            Some(JournalMergeSummary {
                added_favorite_tracks: fav_res.pushed_count,
                ..Default::default()
            })
        } else {
            None
        };
        Ok(JournalSyncResult {
            device_name: if !fav_res.device_name.trim().is_empty() {
                fav_res.device_name
            } else {
                device_name
            },
            summary,
            remote_summary: fallback_remote_summary,
            note: "播放器为旧版本，已自动回退为双向收藏同步".to_string(),
        })
    }

    /// Push desktop playback state and queue to the active connected LAN player, returning the
    /// target player's display name.
    pub fn push_handoff_to_player(
        &self,
        device_id: Option<&str>,
        req: &LanHandoffRequest,
    ) -> AppResult<String> {
        let (endpoint, device_name) = self.resolve_active_lan_endpoint(device_id)?;
        let _ = lan_backend::push_lan_handoff(&endpoint, &endpoint.pin, req)?;
        Ok(device_name)
    }

    /// Best-effort non-fatal pause on the active connected LAN player after pulling playback.
    pub fn pause_lan_player_best_effort(&self, device_id: Option<&str>) {
        if let Ok((endpoint, _)) = self.resolve_active_lan_endpoint(device_id) {
            lan_backend::pause_lan_player_best_effort(&endpoint, &endpoint.pin);
        }
    }

    /// Fetch synced or plain lyrics for a track from the active connected LAN player
    /// (`GET /api/lyrics?trackId=...`). Accepts `dap::<dev_id>::lan_track::<raw_id>::<rel>`,
    /// `lan_track::<raw_id>::<rel>`, `dap::handoff::<raw_id>`, stream URLs containing `trackId=`,
    /// snapshot `DapTrack.id`, or bare `<raw_id>`.
    pub fn get_remote_lyrics(
        &self,
        device_id: Option<&str>,
        track_id: &str,
    ) -> AppResult<RemoteLyricsResponse> {
        let trimmed = track_id.trim();
        if trimmed.is_empty() {
            return Err(AppError::InvalidInput("曲目 ID 不能为空".to_string()));
        }

        let explicit_dev = device_id.map(str::trim).filter(|s| !s.is_empty());
        let (endpoint, _) = if let Some(dev_id) = explicit_dev {
            self.resolve_active_lan_endpoint(Some(dev_id))?
        } else if let Some(embedded_dev) = extract_embedded_lan_device_id(trimmed) {
            match self.resolve_active_lan_endpoint(Some(embedded_dev)) {
                Ok(found) => found,
                Err(AppError::NotFound(_)) => self.resolve_active_lan_endpoint(None)?,
                Err(err) => return Err(err),
            }
        } else {
            self.resolve_active_lan_endpoint(None)?
        };

        let raw_id = self.extract_remote_lan_track_id(&endpoint.device_id, trimmed);
        if raw_id.trim().is_empty() {
            return Err(AppError::InvalidInput("无法解析远端曲目 ID".to_string()));
        }
        lan_backend::fetch_lan_track_lyrics(&endpoint, &endpoint.pin, &raw_id)
    }

    /// Fetch digital booklet PDF/image catalog and rip logs for an album from the active connected
    /// LAN player (`GET /api/booklet?albumId=...`). Resolves live snapshot `DapAlbum.id` ->
    /// `folder_object_id` (`lan_album::<raw_id>::<rel>`), unwraps `lan_album::<raw_id>::...`,
    /// extracts `albumId=` from URLs, or passes bare `<raw_id>` directly.
    pub fn get_remote_booklet(
        &self,
        device_id: Option<&str>,
        album_id: &str,
    ) -> AppResult<RemoteBookletCatalog> {
        let trimmed = album_id.trim();
        if trimmed.is_empty() {
            return Err(AppError::InvalidInput("专辑 ID 不能为空".to_string()));
        }

        let explicit_dev = device_id.map(str::trim).filter(|s| !s.is_empty());
        let (endpoint, _) = if let Some(dev_id) = explicit_dev {
            self.resolve_active_lan_endpoint(Some(dev_id))?
        } else if let Some(embedded_dev) = extract_embedded_lan_device_id(trimmed) {
            match self.resolve_active_lan_endpoint(Some(embedded_dev)) {
                Ok(found) => found,
                Err(AppError::NotFound(_)) => self.resolve_active_lan_endpoint(None)?,
                Err(err) => return Err(err),
            }
        } else {
            self.resolve_active_lan_endpoint(None)?
        };

        let raw_album_id = self.extract_remote_lan_album_id(&endpoint.device_id, trimmed);
        if raw_album_id.trim().is_empty() {
            return Err(AppError::InvalidInput("无法解析远端专辑 ID".to_string()));
        }
        lan_backend::fetch_lan_album_booklet(&endpoint, &endpoint.pin, &raw_album_id)
    }

    fn extract_remote_lan_track_id(&self, endpoint_device_id: &str, raw_input: &str) -> String {
        let mut candidate = raw_input.trim().to_string();

        if let Some(from_url) = extract_query_param_ci(&candidate, &["trackId", "track_id"]) {
            candidate = from_url;
        }

        if let Some(raw_id) = unwrap_lan_track_object_raw_id(&candidate) {
            return raw_id;
        }

        if let Some(rest) = candidate.strip_prefix("dap::handoff::") {
            let trimmed = rest.trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }

        let stripped = candidate.strip_prefix("dap::").unwrap_or(&candidate).trim();
        if !stripped.is_empty() {
            if let Ok(snap) = self.inner.snapshot.lock() {
                if let Some(found) = snap
                    .tracks
                    .iter()
                    .find(|t| t.device_id == endpoint_device_id && t.id == stripped)
                    .or_else(|| {
                        snap.tracks.iter().find(|t| {
                            t.id == stripped
                                && lan_backend::decode_lan_track_object_id(&t.object_id).is_some()
                        })
                    })
                {
                    if let Some((raw_id, _)) =
                        lan_backend::decode_lan_track_object_id(&found.object_id)
                    {
                        return raw_id;
                    }
                }
            }
        }

        candidate
    }

    fn extract_remote_lan_album_id(&self, endpoint_device_id: &str, raw_input: &str) -> String {
        let mut candidate = raw_input.trim().to_string();

        if let Some(from_url) = extract_query_param_ci(&candidate, &["albumId", "album_id", "id"]) {
            candidate = from_url;
        }

        if let Some(raw_id) = unwrap_lan_album_object_raw_id(&candidate) {
            return raw_id;
        }

        let clean = candidate.strip_prefix("dap::").unwrap_or(&candidate).trim();
        if let Ok(snap) = self.inner.snapshot.lock() {
            if let Some(found) = snap
                .albums
                .iter()
                .find(|a| {
                    a.device_id == endpoint_device_id
                        && (a.id == clean
                            || a.folder_object_id == clean
                            || lan_backend::decode_lan_album_object_id(&a.folder_object_id)
                                .is_some_and(|(raw, _)| raw == clean))
                })
                .or_else(|| {
                    snap.albums.iter().find(|a| {
                        (a.id == clean || a.folder_object_id == clean)
                            && lan_backend::decode_lan_album_object_id(&a.folder_object_id)
                                .is_some()
                    })
                })
            {
                if let Some((raw_id, _)) =
                    lan_backend::decode_lan_album_object_id(&found.folder_object_id)
                {
                    return raw_id;
                }
            }

            let title_hint = clean
                .strip_prefix("handoff::album::")
                .map(str::trim)
                .filter(|s| !s.is_empty());
            if let Some(hint) = title_hint {
                if let Some(found) = snap.albums.iter().find(|a| {
                    a.device_id == endpoint_device_id
                        && a.title.trim().eq_ignore_ascii_case(hint)
                }) {
                    if let Some((raw_id, _)) =
                        lan_backend::decode_lan_album_object_id(&found.folder_object_id)
                    {
                        return raw_id;
                    }
                }
                return hint.to_string();
            }

            if !clean.is_empty() {
                if let Some(found) = snap.albums.iter().find(|a| {
                    a.device_id == endpoint_device_id
                        && a.title.trim().eq_ignore_ascii_case(clean)
                }) {
                    if let Some((raw_id, _)) =
                        lan_backend::decode_lan_album_object_id(&found.folder_object_id)
                    {
                        return raw_id;
                    }
                }
            }
        }

        if !clean.is_empty() {
            clean.to_string()
        } else {
            candidate
        }
    }

    fn resolve_active_lan_endpoint(
        &self,
        device_id: Option<&str>,
    ) -> AppResult<(lan_backend::SavedLanEndpoint, String)> {
        let explicit = device_id.map(str::trim).filter(|s| !s.is_empty());

        let from_snap: Option<DapDeviceInfo> = self.inner.snapshot.lock().ok().and_then(|snap| {
            if let Some(req_id) = explicit {
                let canon = lan_backend::canonical_lan_device_id(req_id);
                snap.device
                    .as_ref()
                    .filter(|d| d.device_id == req_id || d.device_id == canon)
                    .cloned()
                    .or_else(|| {
                        snap.available_devices
                            .iter()
                            .find(|d| d.device_id == req_id || d.device_id == canon)
                            .cloned()
                    })
            } else {
                snap.device
                    .as_ref()
                    .filter(|d| d.transport == DapTransport::LanWifi)
                    .cloned()
                    .or_else(|| {
                        snap.available_devices
                            .iter()
                            .find(|d| d.transport == DapTransport::LanWifi)
                            .cloned()
                    })
            }
        });

        let device = match from_snap {
            Some(dev) => dev,
            None => {
                let _guard = self.lock_io()?;
                let (devices, pin_required_ids) =
                    self.enumerate_all_devices_with_lan_status_locked();
                if let Some(req_id) = explicit {
                    let canon = lan_backend::canonical_lan_device_id(req_id);
                    if let Some(found) = devices
                        .into_iter()
                        .find(|d| d.device_id == req_id || d.device_id == canon)
                    {
                        found
                    } else if let Some(pin_err) =
                        self.check_lan_pin_required_miss(Some(req_id), &pin_required_ids)
                    {
                        return Err(pin_err);
                    } else {
                        return Err(AppError::NotFound(format!(
                            "未检测到已连接的无线播放器: {req_id}"
                        )));
                    }
                } else if let Some(found) = devices
                    .into_iter()
                    .find(|d| d.transport == DapTransport::LanWifi)
                {
                    found
                } else if let Some(pin_err) =
                    self.check_lan_pin_required_miss(None, &pin_required_ids)
                {
                    return Err(pin_err);
                } else {
                    return Err(AppError::NotFound(
                        "当前未连接无线播放器，请先在播放器页面通过 Wi-Fi 配对连接".to_string(),
                    ));
                }
            }
        };

        if device.transport != DapTransport::LanWifi {
            return Err(AppError::InvalidInput(
                "播放接力仅支持无线局域网连接的便携播放器".to_string(),
            ));
        }

        let endpoint = self.resolve_lan_endpoint(&device.device_id)?;
        let device_name = if !device.name.trim().is_empty() {
            device.name
        } else if !endpoint.device_name.trim().is_empty() {
            endpoint.device_name.clone()
        } else {
            format!("无线播放器 ({})", endpoint.last_ip)
        };

        Ok((endpoint, device_name))
    }

    /// Sync a local SQLite playlist to the connected DAP (USB / MTP / LAN Wi-Fi):
    /// transfers any missing audio tracks under `<target_root>/<album_folder>/<file>` and writes
    /// a portable relative-path `.m3u8` playlist at `<target_root>/Playlists/<sanitized_name>.m3u8`.
    pub fn sync_playlist_to_player(
        &self,
        playlist_id: &str,
        device_id: Option<&str>,
    ) -> AppResult<DapSyncResult> {
        struct TempFileCleanupGuard(PathBuf);
        impl Drop for TempFileCleanupGuard {
            fn drop(&mut self) {
                let _ = fs::remove_file(&self.0);
            }
        }

        let pid = playlist_id.trim();
        if pid.is_empty() {
            return Err(AppError::InvalidInput("歌单 ID 不能为空".to_string()));
        }

        let playlist = self
            .inner
            .db
            .list_playlists()?
            .into_iter()
            .find(|p| p.id == pid)
            .ok_or_else(|| AppError::NotFound(format!("未找到歌单: {pid}")))?;

        let tracks = self.inner.db.get_playlist_tracks(pid)?;
        if tracks.is_empty() {
            return Err(AppError::NotFound("歌单中没有可同步的曲目".to_string()));
        }

        self.inner.enrich_gen.fetch_add(1, Ordering::SeqCst);
        let _guard = self.lock_io()?;
        let settings = self.inner.db.get_settings().unwrap_or_default();
        let device = self.resolve_device_locked(device_id)?;
        let storage = select_target_storage(
            &device,
            None,
            settings.dap_target_storage_id.as_deref(),
        )?
        .clone();

        let root_dir = {
            let s = settings.dap_target_root_dir.trim();
            if s.is_empty() {
                "Music"
            } else {
                s
            }
        };
        let target_root_rel = if device.transport == DapTransport::LanWifi {
            let endpoint = self.resolve_lan_endpoint(&device.device_id)?;
            let remote_dir = self.resolve_lan_target_dir(&device.device_id, &endpoint);
            let effective_root =
                lan_backend::resolve_lan_sync_root_dir(root_dir, remote_dir.as_deref());
            join_clean_relative_path(&effective_root, "")?
        } else {
            join_clean_relative_path(root_dir, "")?
        };

        // Build audio sync items and portable relative-path `.m3u8` entries (`../<album_folder>/<file>`).
        let mut album_folder_cache: HashMap<String, String> = HashMap::new();
        let mut album_title_cache: HashMap<String, String> = HashMap::new();
        let mut audio_items: Vec<SyncFileItem> = Vec::new();
        let mut lan_playlist_tracks: Vec<lan_backend::LanPlaylistTrackPayload> = Vec::new();
        let mut path_to_rel: HashMap<String, String> = HashMap::new();
        let mut used_rel_lower: HashSet<String> = HashSet::new();
        let mut m3u8_content = String::from("#EXTM3U\n");
        let clean_pl_title = playlist.name.trim().replace(['\r', '\n'], " ");
        m3u8_content.push_str(&format!("#PLAYLIST:{clean_pl_title}\n"));

        for track in &tracks {
            let src_path = PathBuf::from(&track.file_path);
            let Ok(meta) = fs::metadata(&src_path) else {
                continue;
            };
            if !meta.is_file() {
                continue;
            }

            let album_title = if let Some(cached_title) = album_title_cache.get(&track.album_id) {
                cached_title.clone()
            } else {
                let fetched_title = self
                    .inner
                    .db
                    .get_local_album(&track.album_id)
                    .ok()
                    .flatten()
                    .map(|a| a.title)
                    .unwrap_or_default();
                album_title_cache.insert(track.album_id.clone(), fetched_title.clone());
                fetched_title
            };

            let norm_src_key = normalize_path_key(&src_path);
            let audio_rel_path = if let Some(existing_rel) = path_to_rel.get(&norm_src_key) {
                existing_rel.clone()
            } else {
                let raw_fname = src_path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("track");
                let clean_fname = sanitize_dap_entry_name(raw_fname)
                    .unwrap_or_else(|_| format!("{}.flac", stable_dap_id(&track.id)));

                let base_album_folder = if let Some(cached) = album_folder_cache.get(&track.album_id)
                {
                    cached.clone()
                } else {
                    let inferred = self
                        .inner
                        .db
                        .get_local_album(&track.album_id)
                        .ok()
                        .flatten()
                        .and_then(|alb| {
                            Path::new(&alb.folder_path)
                                .file_name()
                                .and_then(|n| n.to_str())
                                .and_then(|s| sanitize_dap_entry_name(s).ok())
                                .or_else(|| {
                                    sanitize_dap_entry_name(&format!(
                                        "{} - {}",
                                        alb.artist, alb.title
                                    ))
                                    .ok()
                                })
                        })
                        .or_else(|| {
                            src_path
                                .parent()
                                .and_then(|p| p.file_name())
                                .and_then(|n| n.to_str())
                                .and_then(|s| sanitize_dap_entry_name(s).ok())
                        })
                        .unwrap_or_else(|| "Playlist_Tracks".to_string());
                    album_folder_cache.insert(track.album_id.clone(), inferred.clone());
                    inferred
                };

                let mut candidate_rel = format!("{base_album_folder}/{clean_fname}");
                if !used_rel_lower.insert(candidate_rel.to_ascii_lowercase()) {
                    let short_hash: String = stable_dap_id(&norm_src_key).chars().take(6).collect();
                    candidate_rel = format!("{base_album_folder}_{short_hash}/{clean_fname}");
                    used_rel_lower.insert(candidate_rel.to_ascii_lowercase());
                }

                path_to_rel.insert(norm_src_key, candidate_rel.clone());
                audio_items.push(SyncFileItem {
                    src_path: src_path.clone(),
                    rel_path: candidate_rel.clone(),
                    size_bytes: meta.len(),
                });
                candidate_rel
            };

            let lan_rel = lan_backend::sanitize_exfat_rel_path(&lan_backend::join_lan_rel_path(
                &target_root_rel,
                &audio_rel_path,
            ));
            lan_playlist_tracks.push(lan_backend::LanPlaylistTrackPayload {
                rel: lan_rel,
                title: track.title.clone(),
                artist: track.artist.clone(),
                album: album_title,
                track_no: track.track_no,
            });

            let dur_int = if track.duration_secs.is_finite() && track.duration_secs > 0.0 {
                track.duration_secs.round() as i64
            } else {
                -1
            };
            let artist_clean = track.artist.trim().replace(['\r', '\n'], " ");
            let title_clean = track.title.trim().replace(['\r', '\n'], " ");
            let display_label = if !artist_clean.is_empty() && !title_clean.is_empty() {
                format!("{artist_clean} - {title_clean}")
            } else if !title_clean.is_empty() {
                title_clean
            } else {
                audio_rel_path
                    .rsplit('/')
                    .next()
                    .unwrap_or(&audio_rel_path)
                    .to_string()
            };
            m3u8_content.push_str(&format!("#EXTINF:{dur_int},{display_label}\n"));
            m3u8_content.push_str(&format!("../{audio_rel_path}\n"));
        }

        if audio_items.is_empty() {
            return Err(AppError::NotFound(
                "歌单中的音频文件均不存在于本地磁盘，无法同步".to_string(),
            ));
        }

        let sanitized_pl_name = sanitize_dap_entry_name(&playlist.name).unwrap_or_else(|_| {
            let short_id: String = stable_dap_id(&playlist.id).chars().take(8).collect();
            format!("playlist_{short_id}")
        });
        let temp_m3u8_path = std::env::temp_dir().join(format!(
            "hiresdesk_playlist_{}.m3u8",
            Uuid::new_v4().simple()
        ));
        fs::write(&temp_m3u8_path, m3u8_content.as_bytes())
            .map_err(|e| AppError::Io(format!("生成临时歌单文件失败: {e}")))?;
        let _temp_guard = TempFileCleanupGuard(temp_m3u8_path.clone());

        let m3u8_size = m3u8_content.len() as u64;
        let m3u8_rel_path = format!("Playlists/{sanitized_pl_name}.m3u8");
        let m3u8_items = vec![SyncFileItem {
            src_path: temp_m3u8_path,
            rel_path: m3u8_rel_path.clone(),
            size_bytes: m3u8_size,
        }];

        let bytes_total: u64 = audio_items
            .iter()
            .map(|f| f.size_bytes)
            .sum::<u64>()
            .saturating_add(m3u8_size);
        let files_total = (audio_items.len() + 1) as u32;

        if device.transport != DapTransport::LanWifi {
            let required_bytes = self
                .estimate_required_sync_bytes(&device, &target_root_rel, &audio_items, false)
                .saturating_add(m3u8_size);
            if (storage.total_bytes > 0 || storage.free_bytes > 0)
                && required_bytes > storage.free_bytes
            {
                return Err(AppError::DiskSpaceInsufficient {
                    required_bytes,
                    available_bytes: storage.free_bytes,
                });
            }
        }

        let job_id = format!("dap_sync_pl_{}", Uuid::new_v4().simple());
        let source_key = format!("playlist:{pid}");
        let display_title = format!("歌单 · {}", playlist.name);

        self.emit_sync_progress(DapSyncProgressEvent {
            job_id: job_id.clone(),
            source_key: source_key.clone(),
            title: display_title.clone(),
            stage: "Preparing".to_string(),
            current_file: String::new(),
            files_done: 0,
            files_total,
            bytes_transferred: 0,
            bytes_total,
            speed_bytes_per_sec: 0,
            progress: 0.0,
            message: format!("准备同步歌单「{}」至 {}...", playlist.name, device.name),
        });

        let started_at = Instant::now();
        let mut last_emit = Instant::now()
            .checked_sub(Duration::from_secs(1))
            .unwrap_or_else(Instant::now);
        let mut last_done_count = u32::MAX;
        let mut tracked_files_done: u32 = 0;
        let mut tracked_bytes_transferred: u64 = 0;
        let mut tracked_current_file = String::new();

        let transfer_res: AppResult<(u32, u32, u64)> = (|| {
            let mut emit_step = |current_file: &str, files_done: u32, transferred: u64| {
                tracked_files_done = files_done;
                tracked_bytes_transferred = transferred;
                tracked_current_file = current_file.to_string();

                let now = Instant::now();
                if files_done != last_done_count
                    || now.duration_since(last_emit) >= Duration::from_millis(120)
                {
                    last_emit = now;
                    last_done_count = files_done;
                    let elapsed = started_at.elapsed().as_secs_f64().max(0.05);
                    let speed = (transferred as f64 / elapsed) as u64;
                    let pct = if bytes_total > 0 {
                        ((transferred as f64 / bytes_total as f64) * 95.0).clamp(0.0, 95.0)
                    } else if files_total > 0 {
                        ((files_done as f64 / files_total as f64) * 95.0).clamp(0.0, 95.0)
                    } else {
                        0.0
                    };
                    self.emit_sync_progress(DapSyncProgressEvent {
                        job_id: job_id.clone(),
                        source_key: source_key.clone(),
                        title: display_title.clone(),
                        stage: "Syncing".to_string(),
                        current_file: current_file.to_string(),
                        files_done,
                        files_total,
                        bytes_transferred: transferred,
                        bytes_total,
                        speed_bytes_per_sec: speed,
                        progress: pct,
                        message: format!("正在同步 {current_file} ({files_done}/{files_total})"),
                    });
                }
            };

            let (c1, s1, b1) = match device.transport {
                DapTransport::WpdMtp => {
                    let pnp_id = wpd::decode_wpd_pnp_id(&device.device_id).ok_or_else(|| {
                        AppError::InvalidInput(format!("无效的 WPD 设备 ID: {}", device.device_id))
                    })?;
                    wpd::sync_files_to_wpd(
                        pnp_id,
                        &storage.storage_id,
                        &target_root_rel,
                        &audio_items,
                        false,
                        &mut emit_step,
                    )?
                }
                DapTransport::Filesystem => {
                    let root = device_root_path(&device)?;
                    fs_backend::sync_files_to_fs(
                        &root,
                        &target_root_rel,
                        &audio_items,
                        false,
                        &mut emit_step,
                    )?
                }
                DapTransport::LanWifi => {
                    let endpoint = self.resolve_lan_endpoint(&device.device_id)?;
                    self.inner.lan_sync_cancel.store(false, Ordering::SeqCst);
                    let avail_free = if storage.total_bytes > 0 || storage.free_bytes > 0 {
                        Some(storage.free_bytes)
                    } else {
                        None
                    };
                    lan_backend::sync_files_to_lan(
                        &endpoint,
                        &target_root_rel,
                        &audio_items,
                        false,
                        avail_free,
                        Arc::clone(&self.inner.lan_sync_cancel),
                        &mut emit_step,
                    )?
                }
            };

            let base_done = c1.saturating_add(s1);
            let mut emit_m3u8 = |fname: &str, done: u32, transferred: u64| {
                emit_step(fname, base_done.saturating_add(done), b1.saturating_add(transferred));
            };

            let (c2, s2, b2) = match device.transport {
                DapTransport::WpdMtp => {
                    let pnp_id = wpd::decode_wpd_pnp_id(&device.device_id).ok_or_else(|| {
                        AppError::InvalidInput(format!("无效的 WPD 设备 ID: {}", device.device_id))
                    })?;
                    wpd::sync_files_to_wpd(
                        pnp_id,
                        &storage.storage_id,
                        &target_root_rel,
                        &m3u8_items,
                        true,
                        &mut emit_m3u8,
                    )?
                }
                DapTransport::Filesystem => {
                    let root = device_root_path(&device)?;
                    fs_backend::sync_files_to_fs(
                        &root,
                        &target_root_rel,
                        &m3u8_items,
                        true,
                        &mut emit_m3u8,
                    )?
                }
                DapTransport::LanWifi => {
                    let endpoint = self.resolve_lan_endpoint(&device.device_id)?;
                    match lan_backend::sync_lan_playlist(
                        &endpoint,
                        &endpoint.pin,
                        &playlist.name,
                        &m3u8_content,
                        &lan_playlist_tracks,
                        true,
                    )? {
                        lan_backend::LanPlaylistSyncOutcome::SyncedNative { .. } => {
                            emit_m3u8(&format!("{sanitized_pl_name}.m3u8"), 1, m3u8_size);
                            (1, 0, m3u8_size)
                        }
                        lan_backend::LanPlaylistSyncOutcome::UnsupportedFallback => {
                            lan_backend::sync_files_to_lan(
                                &endpoint,
                                &target_root_rel,
                                &m3u8_items,
                                true,
                                None,
                                Arc::clone(&self.inner.lan_sync_cancel),
                                &mut emit_m3u8,
                            )?
                        }
                    }
                }
            };

            Ok((
                c1.saturating_add(c2),
                s1.saturating_add(s2),
                b1.saturating_add(b2),
            ))
        })();

        let (files_copied, files_skipped, bytes_transferred) = match transfer_res {
            Ok(stats) => stats,
            Err(err) => {
                self.emit_sync_progress(DapSyncProgressEvent {
                    job_id,
                    source_key,
                    title: display_title,
                    stage: "Failed".to_string(),
                    current_file: tracked_current_file,
                    files_done: tracked_files_done,
                    files_total,
                    bytes_transferred: tracked_bytes_transferred,
                    bytes_total,
                    speed_bytes_per_sec: 0,
                    progress: if bytes_total > 0 {
                        ((tracked_bytes_transferred as f64 / bytes_total as f64) * 95.0)
                            .clamp(0.0, 95.0)
                    } else {
                        0.0
                    },
                    message: format!("歌单同步失败: {err}"),
                });
                return Err(err);
            }
        };

        self.emit_sync_progress(DapSyncProgressEvent {
            job_id: job_id.clone(),
            source_key: source_key.clone(),
            title: display_title.clone(),
            stage: "Scanning".to_string(),
            current_file: String::new(),
            files_done: files_total,
            files_total,
            bytes_transferred,
            bytes_total,
            speed_bytes_per_sec: 0,
            progress: 96.0,
            message: format!("歌单传输完成，正在刷新 {} 曲库...", device.name),
        });

        let snapshot = self.scan_library_locked(Some(&device.device_id), false)?;
        let final_target_rel = lan_backend::join_lan_rel_path(&target_root_rel, &m3u8_rel_path);

        self.emit_sync_progress(DapSyncProgressEvent {
            job_id: job_id.clone(),
            source_key,
            title: display_title,
            stage: "Completed".to_string(),
            current_file: String::new(),
            files_done: files_total,
            files_total,
            bytes_transferred,
            bytes_total,
            speed_bytes_per_sec: 0,
            progress: 100.0,
            message: format!(
                "歌单已同步至 {}（传输 {} 个，跳过 {} 个）",
                device.name, files_copied, files_skipped
            ),
        });

        Ok(DapSyncResult {
            job_id,
            device_name: device.name,
            storage_name: storage.name,
            target_relative_path: final_target_rel,
            files_copied,
            files_skipped,
            bytes_transferred,
            snapshot,
        })
    }

    pub fn browse_folder(
        &self,
        device_id: &str,
        storage_id: &str,
        parent_object_id: Option<&str>,
    ) -> AppResult<Vec<DapFolderEntry>> {
        let _guard = self.lock_io()?;
        let device = self.resolve_device_locked(Some(device_id))?;
        match device.transport {
            DapTransport::WpdMtp => {
                let pnp_id = wpd::decode_wpd_pnp_id(&device.device_id).ok_or_else(|| {
                    AppError::InvalidInput(format!("无效的 WPD 设备 ID: {}", device.device_id))
                })?;
                wpd::browse_wpd_folder(pnp_id, storage_id, parent_object_id)
            }
            DapTransport::Filesystem => {
                let root = device_root_path(&device)?;
                fs_backend::browse_fs_folder(&root, storage_id, parent_object_id)
            }
            DapTransport::LanWifi => Err(AppError::InvalidInput(
                "无线连接模式暂不支持此操作".to_string(),
            )),
        }
    }

    pub fn create_folder(
        &self,
        device_id: &str,
        storage_id: &str,
        parent_object_id: Option<&str>,
        folder_name: &str,
    ) -> AppResult<DapFolderEntry> {
        let _guard = self.lock_io()?;
        let device = self.resolve_device_locked(Some(device_id))?;
        match device.transport {
            DapTransport::WpdMtp => {
                let pnp_id = wpd::decode_wpd_pnp_id(&device.device_id).ok_or_else(|| {
                    AppError::InvalidInput(format!("无效的 WPD 设备 ID: {}", device.device_id))
                })?;
                wpd::create_wpd_folder(pnp_id, storage_id, parent_object_id, folder_name)
            }
            DapTransport::Filesystem => {
                let root = device_root_path(&device)?;
                fs_backend::create_fs_folder(&root, storage_id, parent_object_id, folder_name)
            }
            DapTransport::LanWifi => Err(AppError::InvalidInput(
                "无线连接模式暂不支持此操作".to_string(),
            )),
        }
    }

    pub fn update_track(&self, req: DapUpdateTrackRequest) -> AppResult<DapModifyResult> {
        self.inner.enrich_gen.fetch_add(1, Ordering::SeqCst);
        let _guard = self.lock_io()?;
        let device = self.resolve_device_locked(Some(&req.device_id))?;

        let (tags_written, renamed) = match device.transport {
            DapTransport::WpdMtp => {
                let pnp_id = wpd::decode_wpd_pnp_id(&device.device_id).ok_or_else(|| {
                    AppError::InvalidInput(format!("无效的 WPD 设备 ID: {}", device.device_id))
                })?;
                wpd::update_wpd_track(pnp_id, &req, &self.inner.cache_dir)?
            }
            DapTransport::Filesystem => {
                let root = device_root_path(&device)?;
                let storage_id = fs_backend::fs_storage_id(&device.device_id);
                fs_backend::update_fs_track(&root, &storage_id, &req)?
            }
            DapTransport::LanWifi => {
                return Err(AppError::InvalidInput(
                    "无线连接模式暂不支持此操作".to_string(),
                ));
            }
        };

        let snapshot = self.scan_library_locked(Some(&device.device_id), false)?;
        let message = match (tags_written, renamed) {
            (true, true) => "曲目标签已写入并完成文件重命名".to_string(),
            (true, false) => "曲目内嵌标签已更新".to_string(),
            (false, true) => "曲目文件已重命名".to_string(),
            (false, false) => "未检测到需要修改的字段".to_string(),
        };

        Ok(DapModifyResult {
            updated_count: if tags_written || renamed { 1 } else { 0 },
            tags_written,
            renamed,
            message,
            snapshot,
        })
    }

    pub fn update_album(&self, req: DapUpdateAlbumRequest) -> AppResult<DapModifyResult> {
        self.inner.enrich_gen.fetch_add(1, Ordering::SeqCst);
        let _guard = self.lock_io()?;
        let device = self.resolve_device_locked(Some(&req.device_id))?;

        let (updated_count, tags_written, renamed) = match device.transport {
            DapTransport::WpdMtp => {
                let pnp_id = wpd::decode_wpd_pnp_id(&device.device_id).ok_or_else(|| {
                    AppError::InvalidInput(format!("无效的 WPD 设备 ID: {}", device.device_id))
                })?;
                wpd::update_wpd_album(pnp_id, &req, &self.inner.cache_dir)?
            }
            DapTransport::Filesystem => {
                let root = device_root_path(&device)?;
                let storage_id = fs_backend::fs_storage_id(&device.device_id);
                fs_backend::update_fs_album(&root, &storage_id, &req)?
            }
            DapTransport::LanWifi => {
                return Err(AppError::InvalidInput(
                    "无线连接模式暂不支持此操作".to_string(),
                ));
            }
        };

        let snapshot = self.scan_library_locked(Some(&device.device_id), false)?;
        let message = match (tags_written, renamed) {
            (true, true) => format!("已更新 {updated_count} 首曲目标签并重命名专辑文件夹"),
            (true, false) => format!("已批量更新 {updated_count} 首曲目的专辑/艺术家标签"),
            (false, true) => "专辑文件夹已重命名".to_string(),
            (false, false) => "未检测到需要修改的专辑信息".to_string(),
        };

        Ok(DapModifyResult {
            updated_count,
            tags_written,
            renamed,
            message,
            snapshot,
        })
    }

    pub fn delete_items(&self, req: DapDeleteRequest) -> AppResult<DapDeleteResult> {
        if req.object_ids.is_empty() {
            return Err(AppError::InvalidInput("未选择任何要删除的项目".to_string()));
        }

        self.inner.enrich_gen.fetch_add(1, Ordering::SeqCst);

        // Extract path hints & matching playable track/cache references from the current snapshot
        // BEFORE locking I/O so `libmpv` handles and local `dap_cache` copies release immediately,
        // and stale MTP session ObjectIDs can self-heal via `(storage, relative_path)`.
        let (wpd_hints, affected_album_ids, affected_track_ids, cached_files_to_remove, estimated_bytes) =
            self.collect_delete_plan_from_snapshot(&req.device_id, &req.object_ids);

        for aid in &affected_album_ids {
            self.inner.audio.release_for_library_delete(
                Some(&format!("dap::{aid}")),
                None,
                &cached_files_to_remove,
            );
        }
        for tid in &affected_track_ids {
            self.inner.audio.release_for_library_delete(
                None,
                Some(&format!("dap::{tid}")),
                &cached_files_to_remove,
            );
        }
        for cp in &cached_files_to_remove {
            if cp.is_file() {
                let _ = fs::remove_file(cp);
            }
        }

        let _guard = self.lock_io()?;
        let device = self.resolve_device_locked(Some(&req.device_id))?;

        let (raw_deleted_count, raw_freed_bytes) = match device.transport {
            DapTransport::WpdMtp => {
                let pnp_id = wpd::decode_wpd_pnp_id(&device.device_id).ok_or_else(|| {
                    AppError::InvalidInput(format!("无效的 WPD 设备 ID: {}", device.device_id))
                })?;
                wpd::delete_wpd_objects_with_hints(pnp_id, &req.object_ids, &wpd_hints)?
            }
            DapTransport::Filesystem => {
                let root = device_root_path(&device)?;
                let storage_id = fs_backend::fs_storage_id(&device.device_id);
                fs_backend::delete_fs_items(&root, &storage_id, &req.object_ids)?
            }
            DapTransport::LanWifi => {
                return Err(AppError::InvalidInput(
                    "无线连接模式暂不支持此操作".to_string(),
                ));
            }
        };

        let freed_bytes = if raw_freed_bytes > 0 {
            raw_freed_bytes
        } else {
            estimated_bytes
        };
        let deleted_count = raw_deleted_count.max(req.object_ids.len() as u32);

        // Incremental O(N) `< 2ms` snapshot prune instead of a 45-second 16,000-object USB MTP rescan!
        // Falls back to `scan_library_locked` only if no snapshot was loaded yet (`scanned_at == 0`).
        let snapshot = if let Some(pruned) =
            self.prune_deleted_items_from_snapshot(&device, &req.object_ids, &wpd_hints, freed_bytes)
        {
            pruned
        } else {
            self.scan_library_locked(Some(&device.device_id), false)?
        };

        let message = format!(
            "已从 {} 删除 {} 项（释放 {:.1} MB）",
            device.name,
            deleted_count,
            (freed_bytes as f64) / (1024.0 * 1024.0)
        );

        Ok(DapDeleteResult {
            deleted_count,
            freed_bytes,
            message,
            snapshot,
        })
    }

    fn collect_delete_plan_from_snapshot(
        &self,
        device_id: &str,
        object_ids: &[String],
    ) -> (
        Vec<wpd::WpdDeleteTargetHint>,
        Vec<String>,
        Vec<String>,
        Vec<PathBuf>,
        u64,
    ) {
        let mut hints = Vec::new();
        let mut album_ids = Vec::new();
        let mut track_ids = Vec::new();
        let mut cache_paths = Vec::new();
        let mut est_bytes: u64 = 0;

        let Ok(snap) = self.inner.snapshot.lock() else {
            return (hints, album_ids, track_ids, cache_paths, 0);
        };

        let target_set: HashSet<&str> = object_ids
            .iter()
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .collect();
        if target_set.is_empty() {
            return (hints, album_ids, track_ids, cache_paths, 0);
        }

        let mut deleted_dir_prefixes: Vec<(String, String)> = Vec::new();

        for alb in &snap.albums {
            if !device_id.trim().is_empty() && alb.device_id != device_id {
                continue;
            }
            if target_set.contains(alb.folder_object_id.trim()) {
                album_ids.push(alb.id.clone());
                est_bytes = est_bytes.saturating_add(alb.total_bytes);
                let clean_rel = alb.relative_path.trim().trim_matches('/').to_string();
                let effective_rel = if clean_rel.is_empty() {
                    alb.folder_name.trim().to_string()
                } else {
                    clean_rel
                };
                if !effective_rel.is_empty() {
                    deleted_dir_prefixes.push((alb.storage_id.clone(), effective_rel.clone()));
                }
                hints.push(wpd::WpdDeleteTargetHint {
                    object_id: alb.folder_object_id.clone(),
                    storage_id: alb.storage_id.clone(),
                    storage_name: alb.storage_name.clone(),
                    relative_path: effective_rel,
                    is_dir: true,
                });
            }
        }

        let deleted_album_id_set: HashSet<&str> = album_ids.iter().map(String::as_str).collect();

        for tr in &snap.tracks {
            if !device_id.trim().is_empty() && tr.device_id != device_id {
                continue;
            }
            let direct_hit = target_set.contains(tr.object_id.trim());
            let parent_hit = target_set.contains(tr.parent_object_id.trim())
                || deleted_album_id_set.contains(tr.album_id.as_str())
                || deleted_dir_prefixes.iter().any(|(sid, pref)| {
                    sid == &tr.storage_id && rel_path_is_equal_or_under(&tr.relative_path, pref)
                });

            if direct_hit {
                est_bytes = est_bytes.saturating_add(tr.size_bytes);
                hints.push(wpd::WpdDeleteTargetHint {
                    object_id: tr.object_id.clone(),
                    storage_id: tr.storage_id.clone(),
                    storage_name: tr.storage_name.clone(),
                    relative_path: tr.relative_path.trim().trim_matches('/').to_string(),
                    is_dir: false,
                });
            }

            if direct_hit || parent_hit {
                track_ids.push(tr.id.clone());
                if let Ok(cp) =
                    self.dap_track_cache_path(&tr.device_id, &tr.object_id, &tr.file_name)
                {
                    cache_paths.push(cp);
                }
            }
        }

        (hints, album_ids, track_ids, cache_paths, est_bytes)
    }

    fn prune_deleted_items_from_snapshot(
        &self,
        device: &DapDeviceInfo,
        object_ids: &[String],
        hints: &[wpd::WpdDeleteTargetHint],
        freed_bytes: u64,
    ) -> Option<DapLibrarySnapshot> {
        let target_oids: HashSet<&str> = object_ids
            .iter()
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .collect();
        if target_oids.is_empty() {
            return None;
        }

        let mut deleted_dir_prefixes: Vec<(String, String)> = Vec::new();
        let mut deleted_file_paths: Vec<(String, String)> = Vec::new();
        for h in hints {
            let clean_rel = h.relative_path.trim().trim_matches('/').to_string();
            if clean_rel.is_empty() {
                continue;
            }
            if h.is_dir {
                deleted_dir_prefixes.push((h.storage_id.clone(), clean_rel));
            } else {
                deleted_file_paths.push((h.storage_id.clone(), clean_rel));
            }
        }
        for oid in &target_oids {
            if let Some(fs_rel) = oid.strip_prefix("fs_path::") {
                let clean_rel = fs_rel.trim().trim_matches('/').to_string();
                if !clean_rel.is_empty() {
                    let fs_sid = fs_backend::fs_storage_id(&device.device_id);
                    deleted_dir_prefixes.push((fs_sid.clone(), clean_rel.clone()));
                    deleted_file_paths.push((fs_sid, clean_rel));
                }
            }
        }

        let mut affected_storage_ids: HashSet<String> = HashSet::new();

        let updated_snapshot = {
            let Ok(mut snap) = self.inner.snapshot.lock() else {
                return None;
            };
            let matches_dev = snap
                .device
                .as_ref()
                .is_some_and(|d| d.device_id == device.device_id);
            if !matches_dev || snap.scanned_at == 0 {
                return None;
            }

            // Collect directory prefixes for any album whose `folder_object_id` or `parent_object_id` was targeted
            let mut explicit_deleted_album_ids: HashSet<String> = HashSet::new();
            for alb in &snap.albums {
                if alb.device_id != device.device_id {
                    continue;
                }
                let hit = target_oids.contains(alb.folder_object_id.trim())
                    || target_oids.contains(alb.parent_object_id.trim())
                    || deleted_dir_prefixes.iter().any(|(sid, pref)| {
                        (sid.is_empty() || sid == &alb.storage_id)
                            && rel_path_is_equal_or_under(&alb.relative_path, pref)
                    });
                if hit {
                    explicit_deleted_album_ids.insert(alb.id.clone());
                    affected_storage_ids.insert(alb.storage_id.clone());
                    let rel = alb.relative_path.trim().trim_matches('/').to_string();
                    if !rel.is_empty() {
                        deleted_dir_prefixes.push((alb.storage_id.clone(), rel));
                    }
                }
            }

            // Prune deleted tracks
            snap.tracks.retain(|tr| {
                if tr.device_id != device.device_id {
                    return true;
                }
                let removed = target_oids.contains(tr.object_id.trim())
                    || target_oids.contains(tr.parent_object_id.trim())
                    || explicit_deleted_album_ids.contains(&tr.album_id)
                    || deleted_file_paths.iter().any(|(sid, fp)| {
                        (sid.is_empty() || sid == &tr.storage_id)
                            && tr.relative_path.trim().trim_matches('/').eq_ignore_ascii_case(fp)
                    })
                    || deleted_dir_prefixes.iter().any(|(sid, pref)| {
                        (sid.is_empty() || sid == &tr.storage_id)
                            && rel_path_is_equal_or_under(&tr.relative_path, pref)
                    });
                if removed {
                    affected_storage_ids.insert(tr.storage_id.clone());
                }
                !removed
            });

            // Group remaining tracks by album_id to recompute partially trimmed albums & drop empty albums
            let mut tracks_by_album: HashMap<String, Vec<DapTrack>> = HashMap::new();
            for tr in &snap.tracks {
                if tr.device_id == device.device_id {
                    tracks_by_album
                        .entry(tr.album_id.clone())
                        .or_default()
                        .push(tr.clone());
                }
            }

            let mut removed_album_ids: Vec<String> = Vec::new();
            snap.albums.retain_mut(|alb| {
                if alb.device_id != device.device_id {
                    return true;
                }
                if explicit_deleted_album_ids.contains(&alb.id) {
                    removed_album_ids.push(alb.id.clone());
                    return false;
                }
                let Some(rem_tracks) = tracks_by_album.get(&alb.id) else {
                    removed_album_ids.push(alb.id.clone());
                    return false;
                };
                if rem_tracks.is_empty() {
                    removed_album_ids.push(alb.id.clone());
                    return false;
                }
                if rem_tracks.len() as u32 != alb.track_count {
                    let (_, _, hint) = infer_folder_metadata(&alb.folder_name);
                    let (badge, sr, bd) = format_badge_from_tracks(rem_tracks, hint.as_deref());
                    alb.track_count = rem_tracks.len() as u32;
                    alb.total_bytes = rem_tracks.iter().map(|t| t.size_bytes).sum();
                    alb.total_duration_secs =
                        rem_tracks.iter().map(|t| t.duration_secs.max(0.0)).sum();
                    alb.format_badge = badge;
                    alb.sample_rate = sr;
                    alb.bit_depth = bd;
                    alb.bitrate_kbps = compute_album_avg_bitrate(rem_tracks);
                }
                true
            });

            if let Ok(mut pmap) = self.inner.pending_wpd_covers.lock() {
                if let Some(dev_map) = pmap.get_mut(&device.device_id) {
                    for aid in &removed_album_ids {
                        dev_map.remove(aid);
                    }
                }
            }
            if let Ok(mut jmap) = self.inner.junk_object_ids.lock() {
                if let Some(jlist) = jmap.get_mut(&device.device_id) {
                    let before = jlist.len();
                    jlist.retain(|jid| !target_oids.contains(jid.trim()));
                    let diff = before.saturating_sub(jlist.len()) as u32;
                    if diff > 0 {
                        snap.hidden_junk_count = snap.hidden_junk_count.saturating_sub(diff);
                    }
                }
            }

            snap.total_albums = snap.albums.len() as u32;
            snap.total_tracks = snap.tracks.len() as u32;
            snap.total_music_bytes = snap.tracks.iter().map(|t| t.size_bytes).sum();
            snap.from_cache = false;

            // Update storage free space immediately using live device storage info (or additive fallback)
            let mut updated_dev = device.clone();
            if freed_bytes > 0 {
                for st in &mut updated_dev.storages {
                    if affected_storage_ids.contains(&st.storage_id)
                        || affected_storage_ids.is_empty()
                    {
                        if let Some(prev_st) = snap
                            .device
                            .as_ref()
                            .and_then(|d| d.storages.iter().find(|p| p.storage_id == st.storage_id))
                        {
                            // If WPD reported the same pre-delete free_bytes cache, credit freed_bytes
                            if st.free_bytes <= prev_st.free_bytes {
                                st.free_bytes = st
                                    .free_bytes
                                    .saturating_add(freed_bytes)
                                    .min(st.total_bytes.max(st.free_bytes));
                            }
                        }
                        break;
                    }
                }
            }
            for avail in &mut snap.available_devices {
                if avail.device_id == updated_dev.device_id {
                    *avail = updated_dev.clone();
                }
            }
            snap.device = Some(updated_dev);

            snap.clone()
        };

        let _ = self
            .inner
            .db
            .save_dap_snapshot_cache(&device.device_id, &updated_snapshot);
        self.emit_library_updated(&updated_snapshot);

        Some(updated_snapshot)
    }

    /// Request cooperative cancellation of an active AppleDouble / hidden junk cleanup pass.
    pub fn cancel_junk_cleanup(&self) {
        self.inner.scheduler.request_junk_cancel();
    }

    /// Compare the local SQLite music library against the connected DAP library snapshot
    /// to identify missing, partial, and synced albums along with target storage free space.
    pub fn compute_diff(
        &self,
        db: &Database,
        preferred_storage_id: Option<&str>,
    ) -> AppResult<diff_sync::DapDiffSummary> {
        let local_albums = db.list_local_albums(None, None, false)?;
        let all_tracks = db.list_all_local_tracks(None, None)?;
        let raw_probe_sizes = db.load_probe_file_sizes_map().unwrap_or_default();
        let mut probe_sizes: HashMap<String, u64> =
            HashMap::with_capacity(raw_probe_sizes.len());
        for (raw_path, sz) in raw_probe_sizes {
            if sz == 0 {
                continue;
            }
            let lex_key = lexical_path_key(&raw_path);
            if !lex_key.is_empty() && lex_key != raw_path {
                probe_sizes.entry(lex_key).or_insert(sz);
            }
            probe_sizes.insert(raw_path, sz);
        }

        let mut tracks_by_album: HashMap<&str, Vec<&LocalTrack>> =
            HashMap::with_capacity(local_albums.len());
        for tr in &all_tracks {
            tracks_by_album
                .entry(tr.album_id.as_str())
                .or_default()
                .push(tr);
        }

        let mut album_bytes_map: HashMap<String, u64> = HashMap::with_capacity(local_albums.len());
        for album in &local_albums {
            let tracks = tracks_by_album
                .get(album.id.as_str())
                .map(|v| v.as_slice())
                .unwrap_or(&[]);
            let mut seen_files: HashSet<String> = HashSet::with_capacity(tracks.len());
            let mut total_bytes: u64 = 0;

            for track in tracks {
                let lex_key = lexical_path_key(&track.file_path);
                if lex_key.is_empty() || !seen_files.insert(lex_key.clone()) {
                    continue;
                }
                let size = probe_sizes
                    .get(&lex_key)
                    .or_else(|| probe_sizes.get(&track.file_path))
                    .copied()
                    .filter(|&sz| sz > 0)
                    .unwrap_or_else(|| {
                        fs::metadata(&track.file_path).map(|m| m.len()).unwrap_or(0)
                    });
                total_bytes = total_bytes.saturating_add(size);
            }

            album_bytes_map.insert(album.id.clone(), total_bytes);
        }

        let mut snapshot = self
            .inner
            .snapshot
            .lock()
            .map_err(|_| AppError::Internal("DAP snapshot lock poisoned".to_string()))?
            .clone();
        if snapshot.device.is_none() && snapshot.scanned_at == 0 {
            if let Ok(hydrated) = self.get_snapshot() {
                snapshot = hydrated;
            }
        }

        let effective_storage = preferred_storage_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| {
                db.get_settings()
                    .ok()
                    .and_then(|s| s.dap_target_storage_id)
                    .filter(|s| !s.trim().is_empty())
            });

        Ok(diff_sync::compute_local_to_dap_diff(
            &local_albums,
            &album_bytes_map,
            &snapshot,
            effective_storage.as_deref(),
        ))
    }

    /// 1-click safe cleaner for macOS AppleDouble (`._*`) & OS hidden junk files (`.DS_Store`,
    /// `Thumbs.db`, `desktop.ini`, `__MACOSX`) on the target DAP device.
    /// Runs in preemptible 64-item background slices so foreground playback wins MTP I/O in <80ms,
    /// supports instant cooperative cancellation, and NEVER deletes real audio files or storage roots.
    pub fn clean_junk_files(&self, device_id: &str) -> AppResult<DapJunkCleanupResult> {
        struct JunkProgressFinalizer<'a> {
            dap: &'a DapService,
            deleted: u32,
            done: u32,
            total: u32,
            failed: u32,
            progress: f64,
            cancelled: bool,
            message: String,
            finalized: bool,
        }

        impl<'a> JunkProgressFinalizer<'a> {
            fn emit_final(mut self, message: String) {
                self.message = message;
                self.finalized = true;
                self.dap.emit_junk_progress(DapJunkProgressEvent {
                    running: false,
                    deleted: self.deleted,
                    done: self.done,
                    total: self.total,
                    failed: self.failed,
                    progress: self.progress,
                    cancelled: self.cancelled,
                    message: self.message.clone(),
                });
            }
        }

        impl Drop for JunkProgressFinalizer<'_> {
            fn drop(&mut self) {
                if !self.finalized {
                    self.dap.emit_junk_progress(DapJunkProgressEvent {
                        running: false,
                        deleted: self.deleted,
                        done: self.done,
                        total: self.total,
                        failed: self.failed,
                        progress: self.progress,
                        cancelled: self.cancelled,
                        message: if self.message.is_empty() {
                            "隐藏垃圾文件清理已结束".to_string()
                        } else {
                            self.message.clone()
                        },
                    });
                }
            }
        }

        self.inner.scheduler.reset_junk_cancel();
        self.inner.enrich_gen.fetch_add(1, Ordering::SeqCst);

        let mut finalizer = JunkProgressFinalizer {
            dap: self,
            deleted: 0,
            done: 0,
            total: 0,
            failed: 0,
            progress: 0.0,
            cancelled: false,
            message: String::new(),
            finalized: false,
        };

        let explicit_dev = if device_id.trim().is_empty() {
            None
        } else {
            Some(device_id)
        };

        // Resolve device and candidate junk IDs under a short background slice, then release immediately.
        let (device, candidate_ids) = {
            let _slice = self.inner.scheduler.acquire_background_slice()?;
            let dev = self.resolve_device_locked(explicit_dev)?;
            let mut ids = self
                .inner
                .junk_object_ids
                .lock()
                .ok()
                .and_then(|map| map.get(&dev.device_id).cloned())
                .unwrap_or_default();

            if ids.is_empty() {
                ids = match dev.transport {
                    DapTransport::WpdMtp => {
                        let pnp_id = wpd::decode_wpd_pnp_id(&dev.device_id).ok_or_else(|| {
                            AppError::InvalidInput(format!(
                                "无效的 WPD 设备 ID: {}",
                                dev.device_id
                            ))
                        })?;
                        wpd::find_wpd_junk_objects(pnp_id)?
                    }
                    DapTransport::Filesystem => {
                        let root = device_root_path(&dev)?;
                        fs_backend::find_fs_junk_objects(&root)?
                    }
                    DapTransport::LanWifi => {
                        return Err(AppError::InvalidInput(
                            "无线连接模式暂不支持此操作".to_string(),
                        ));
                    }
                };
            }
            (dev, ids)
        };

        let protected_storage_ids: HashSet<String> = device
            .storages
            .iter()
            .map(|s| s.storage_id.clone())
            .collect();

        let filter_safe_ids = |raw: Vec<String>| -> Vec<String> {
            let mut seen = HashSet::new();
            let mut out = Vec::with_capacity(raw.len());
            for oid in raw {
                let trimmed = oid.trim();
                if trimmed.is_empty()
                    || trimmed.eq_ignore_ascii_case("DEVICE")
                    || trimmed == "fs_path::"
                    || protected_storage_ids.contains(trimmed)
                {
                    continue;
                }
                // Extra safety guard for FS object IDs: verify leaf name is confirmed junk.
                if let Some(rel) = trimmed.strip_prefix("fs_path::") {
                    let leaf = rel.rsplit('/').next().unwrap_or(rel);
                    if !is_appledouble_or_hidden_junk(leaf) {
                        continue;
                    }
                }
                if seen.insert(trimmed.to_string()) {
                    out.push(trimmed.to_string());
                }
            }
            out
        };

        let safe_ids = filter_safe_ids(candidate_ids);
        let total = safe_ids.len() as u32;
        finalizer.total = total;

        let prev_junk_bytes = self
            .inner
            .snapshot
            .lock()
            .ok()
            .map(|s| s.hidden_junk_bytes)
            .unwrap_or(0);

        let mut deleted_count: u32 = 0;
        let mut failed_count: u32 = 0;
        let mut freed_bytes: u64 = 0;
        let mut processed_items: usize = 0;
        let mut cancelled = false;

        if !safe_ids.is_empty() {
            self.emit_junk_progress(DapJunkProgressEvent {
                running: true,
                deleted: 0,
                done: 0,
                total,
                failed: 0,
                progress: 0.0,
                cancelled: false,
                message: format!("准备清理 {} 个隐藏垃圾文件...", total),
            });

            match device.transport {
                DapTransport::WpdMtp => {
                    let pnp_id = wpd::decode_wpd_pnp_id(&device.device_id).ok_or_else(|| {
                        AppError::InvalidInput(format!(
                            "无效的 WPD 设备 ID: {}",
                            device.device_id
                        ))
                    })?;

                    for chunk in safe_ids.chunks(64) {
                        if self.inner.scheduler.is_junk_cancelled() {
                            cancelled = true;
                            break;
                        }

                        let slice_guard = self.inner.scheduler.acquire_background_slice()?;
                        if self.inner.scheduler.is_junk_cancelled() {
                            drop(slice_guard);
                            cancelled = true;
                            break;
                        }
                        let chunk_res = wpd::delete_wpd_leaf_batch(pnp_id, chunk);
                        drop(slice_guard);

                        match chunk_res {
                            Ok(chunk_deleted) => {
                                deleted_count = deleted_count.saturating_add(chunk_deleted);
                                let chunk_failed = (chunk.len() as u32).saturating_sub(chunk_deleted);
                                failed_count = failed_count.saturating_add(chunk_failed);
                                processed_items = processed_items.saturating_add(chunk.len());
                            }
                            Err(err) => {
                                if wpd::is_wpd_transport_unavailable_error(&err) {
                                    finalizer.deleted = deleted_count;
                                    finalizer.done = (processed_items as u32).min(total);
                                    finalizer.failed = failed_count;
                                    finalizer.progress = if total > 0 {
                                        ((processed_items as f64 / total as f64) * 100.0)
                                            .clamp(0.0, 100.0)
                                    } else {
                                        0.0
                                    };
                                    finalizer.message = format!("清理失败: {err}");
                                    return Err(err);
                                }
                                warn!("WPD junk chunk delete failed: {err}");
                                failed_count = failed_count.saturating_add(chunk.len() as u32);
                                processed_items = processed_items.saturating_add(chunk.len());
                            }
                        }

                        let done = (processed_items as u32).min(total);
                        let progress = if total > 0 {
                            ((done as f64 / total as f64) * 100.0).clamp(0.0, 100.0)
                        } else {
                            100.0
                        };
                        finalizer.deleted = deleted_count;
                        finalizer.done = done;
                        finalizer.failed = failed_count;
                        finalizer.progress = progress;
                        self.emit_junk_progress(DapJunkProgressEvent {
                            running: true,
                            deleted: deleted_count,
                            done,
                            total,
                            failed: failed_count,
                            progress,
                            cancelled: false,
                            message: format!("已清理 {deleted_count} / {total} 个隐藏垃圾文件"),
                        });
                    }

                    freed_bytes = if !cancelled && failed_count == 0 {
                        prev_junk_bytes
                    } else if total > 0 {
                        ((prev_junk_bytes as u128 * deleted_count as u128) / total as u128) as u64
                    } else {
                        0
                    };
                }
                DapTransport::Filesystem => {
                    let root = device_root_path(&device)?;
                    let storage_id = fs_backend::fs_storage_id(&device.device_id);

                    for chunk in safe_ids.chunks(64) {
                        if self.inner.scheduler.is_junk_cancelled() {
                            cancelled = true;
                            break;
                        }

                        let slice_guard = self.inner.scheduler.acquire_background_slice()?;
                        if self.inner.scheduler.is_junk_cancelled() {
                            drop(slice_guard);
                            cancelled = true;
                            break;
                        }
                        let chunk_res = fs_backend::delete_fs_items(&root, &storage_id, chunk);
                        drop(slice_guard);

                        match chunk_res {
                            Ok((chunk_deleted, chunk_freed)) => {
                                deleted_count = deleted_count.saturating_add(chunk_deleted);
                                freed_bytes = freed_bytes.saturating_add(chunk_freed);
                                processed_items = processed_items.saturating_add(chunk.len());
                            }
                            Err(err) => {
                                warn!("FS junk chunk delete failed: {err}");
                                failed_count = failed_count.saturating_add(chunk.len() as u32);
                                processed_items = processed_items.saturating_add(chunk.len());
                            }
                        }

                        let done = (processed_items as u32).min(total);
                        let progress = if total > 0 {
                            ((done as f64 / total as f64) * 100.0).clamp(0.0, 100.0)
                        } else {
                            100.0
                        };
                        finalizer.deleted = deleted_count;
                        finalizer.done = done;
                        finalizer.failed = failed_count;
                        finalizer.progress = progress;
                        self.emit_junk_progress(DapJunkProgressEvent {
                            running: true,
                            deleted: deleted_count,
                            done,
                            total,
                            failed: failed_count,
                            progress,
                            cancelled: false,
                            message: format!("已清理 {deleted_count} / {total} 个隐藏垃圾文件"),
                        });
                    }
                }
                DapTransport::LanWifi => {
                    return Err(AppError::InvalidInput(
                        "无线连接模式暂不支持此操作".to_string(),
                    ));
                }
            }
        }

        let remaining_ids: Vec<String> = if cancelled && processed_items < safe_ids.len() {
            safe_ids[processed_items..].to_vec()
        } else {
            Vec::new()
        };

        if let Ok(mut map) = self.inner.junk_object_ids.lock() {
            if remaining_ids.is_empty() {
                map.remove(&device.device_id);
            } else {
                map.insert(device.device_id.clone(), remaining_ids.clone());
            }
        }

        let updated_snapshot = {
            let mut snap = self
                .inner
                .snapshot
                .lock()
                .map_err(|_| AppError::Internal("DAP snapshot lock poisoned".to_string()))?;
            if remaining_ids.is_empty() {
                snap.hidden_junk_count = 0;
                snap.hidden_junk_bytes = 0;
            } else {
                snap.hidden_junk_count = remaining_ids.len() as u32;
                snap.hidden_junk_bytes = prev_junk_bytes.saturating_sub(freed_bytes);
            }
            snap.clone()
        };

        let _ = self
            .inner
            .db
            .save_dap_snapshot_cache(&device.device_id, &updated_snapshot);
        self.emit_library_updated(&updated_snapshot);

        let message = if cancelled {
            format!(
                "已取消清理（已完成清理 {} 个隐藏垃圾文件，剩余 {} 个）",
                deleted_count,
                remaining_ids.len()
            )
        } else if deleted_count == 0 {
            "未发现需要清理的隐藏垃圾文件".to_string()
        } else {
            format!(
                "已从 {} 清理 {} 个隐藏垃圾文件（释放 {:.2} MB）",
                device.name,
                deleted_count,
                (freed_bytes as f64) / (1024.0 * 1024.0)
            )
        };

        let done = (processed_items as u32).min(total);
        finalizer.deleted = deleted_count;
        finalizer.done = done;
        finalizer.failed = failed_count;
        finalizer.cancelled = cancelled;
        finalizer.progress = if cancelled && total > 0 {
            ((done as f64 / total as f64) * 100.0).clamp(0.0, 100.0)
        } else {
            100.0
        };
        finalizer.emit_final(message.clone());

        Ok(DapJunkCleanupResult {
            deleted_count,
            freed_bytes,
            message,
            snapshot: updated_snapshot,
        })
    }

    /// Spawn a non-blocking, generation-guarded background enrichment worker that fills missing
    /// album covers (pending WPD folder cover -> 256 KiB embedded header cover -> ArtworkService
    /// online cover fallback) and exact audio specs (`sample_rate`, `bit_depth`, `bitrate_kbps`,
    /// `duration_secs`), yielding `io_lock` between every album so playback & browsing stay responsive.
    pub fn trigger_enrich(
        &self,
        device_id: Option<&str>,
        force_online_covers: bool,
    ) -> AppResult<()> {
        let (device, work_album_ids) = {
            let snap = self
                .inner
                .snapshot
                .lock()
                .map_err(|_| AppError::Internal("DAP snapshot lock poisoned".to_string()))?;
            let Some(dev) = snap.device.clone() else {
                return Ok(());
            };
            if let Some(req_id) = device_id.map(str::trim).filter(|s| !s.is_empty()) {
                if dev.device_id != req_id {
                    return Ok(());
                }
            }

            let settings = self.inner.db.get_settings().unwrap_or_default();
            let cached_meta = self
                .inner
                .db
                .load_dap_track_meta_map(&dev.device_id)
                .unwrap_or_default();
            let artwork_attached = self
                .inner
                .artwork
                .lock()
                .ok()
                .is_some_and(|g| g.is_some());
            let can_try_online =
                artwork_attached && (settings.auto_fetch_online_covers || force_online_covers);
            let pending_ids: HashSet<String> = self
                .inner
                .pending_wpd_covers
                .lock()
                .ok()
                .and_then(|m| m.get(&dev.device_id).map(|inner| inner.keys().cloned().collect()))
                .unwrap_or_default();
            let pending_lan_ids: HashSet<String> = self
                .inner
                .pending_lan_covers
                .lock()
                .ok()
                .and_then(|m| m.get(&dev.device_id).map(|inner| inner.keys().cloned().collect()))
                .unwrap_or_default();

            let mut tracks_by_album: HashMap<&str, Vec<&DapTrack>> = HashMap::new();
            for tr in &snap.tracks {
                if tr.device_id == dev.device_id {
                    tracks_by_album
                        .entry(tr.album_id.as_str())
                        .or_default()
                        .push(tr);
                }
            }

            let mut ids = Vec::new();
            for alb in &snap.albums {
                if alb.device_id != dev.device_id {
                    continue;
                }
                let alb_tracks = tracks_by_album
                    .get(alb.id.as_str())
                    .map(|v| v.as_slice())
                    .unwrap_or(&[]);
                let has_valid_cover = alb
                    .cover_path
                    .as_deref()
                    .is_some_and(|p| Path::new(p).is_file());
                let tracks_missing_meta = alb_tracks
                    .iter()
                    .any(|t| t.sample_rate == 0 || t.bitrate_kbps == 0 || t.duration_secs <= 0.0);
                let needs_specs = alb.sample_rate == 0 || alb.bitrate_kbps == 0 || tracks_missing_meta;
                let has_pending_folder_cover = pending_ids.contains(&alb.id);

                let needs_work = match dev.transport {
                    DapTransport::WpdMtp => {
                        let rep_cached_locally = alb_tracks.first().is_some_and(|t| {
                            self.dap_track_cache_path(&dev.device_id, &t.object_id, &t.file_name)
                                .ok()
                                .is_some_and(|p| is_valid_dap_cache_hit(&p, t.size_bytes))
                        });
                        let rep_uncached_in_db = alb_tracks.first().is_some_and(|t| {
                            let key = dap_track_meta_cache_key(
                                &t.device_id,
                                &t.relative_path,
                                t.size_bytes,
                                t.modified_at,
                            );
                            !cached_meta.contains_key(&key)
                        });
                        (!has_valid_cover
                            && (has_pending_folder_cover
                                || (rep_cached_locally && rep_uncached_in_db)
                                || can_try_online))
                            || (rep_cached_locally && rep_uncached_in_db && needs_specs)
                    }
                    DapTransport::Filesystem => {
                        let rep_uncached_for_cover = !has_valid_cover
                            && alb_tracks.first().is_some_and(|t| {
                                let key = dap_track_meta_cache_key(
                                    &t.device_id,
                                    &t.relative_path,
                                    t.size_bytes,
                                    t.modified_at,
                                );
                                !cached_meta.contains_key(&key)
                            });
                        needs_specs || (!has_valid_cover && (rep_uncached_for_cover || can_try_online))
                    }
                    DapTransport::LanWifi => {
                        !has_valid_cover
                            && (pending_lan_ids.contains(&alb.id) || can_try_online)
                    }
                };

                if needs_work {
                    ids.push(alb.id.clone());
                }
            }
            (dev, ids)
        };

        if work_album_ids.is_empty() {
            if let Ok(mut snap) = self.inner.snapshot.lock() {
                snap.enriching = false;
                snap.enrich_done = 0;
                snap.enrich_total = 0;
            }
            self.emit_enrich_progress(DapEnrichProgressEvent {
                device_id: device.device_id,
                running: false,
                done: 0,
                total: 0,
                covers_found: 0,
                specs_probed: 0,
                current_item: String::new(),
            });
            return Ok(());
        }

        let total = work_album_ids.len() as u32;
        let my_gen = self.inner.enrich_gen.fetch_add(1, Ordering::SeqCst) + 1;
        self.inner.enrich_running.store(true, Ordering::SeqCst);

        if let Ok(mut snap) = self.inner.snapshot.lock() {
            snap.enriching = true;
            snap.enrich_done = 0;
            snap.enrich_total = total;
        }
        self.emit_enrich_progress(DapEnrichProgressEvent {
            device_id: device.device_id.clone(),
            running: true,
            done: 0,
            total,
            covers_found: 0,
            specs_probed: 0,
            current_item: String::new(),
        });

        let svc = self.clone();
        std::thread::Builder::new()
            .name("dap-enrich".to_string())
            .spawn(move || {
                svc.run_enrich_worker(device, work_album_ids, my_gen, force_online_covers);
            })
            .map_err(|e| AppError::Internal(format!("启动播放器后台元数据补全线程失败: {e}")))?;

        Ok(())
    }

    fn acquire_io_yielding(&self, my_gen: u64) -> Option<std::sync::MutexGuard<'_, ()>> {
        if self.inner.enrich_gen.load(Ordering::SeqCst) != my_gen {
            return None;
        }
        let guard = self.inner.scheduler.acquire_background_slice().ok()?;
        if self.inner.enrich_gen.load(Ordering::SeqCst) != my_gen {
            return None;
        }
        Some(guard)
    }

    fn run_enrich_worker(
        &self,
        device: DapDeviceInfo,
        work_album_ids: Vec<String>,
        my_gen: u64,
        force_online_covers: bool,
    ) {
        struct EnrichRunningGuard {
            inner: Arc<DapServiceInner>,
            my_gen: u64,
        }
        impl Drop for EnrichRunningGuard {
            fn drop(&mut self) {
                if self.inner.enrich_gen.load(Ordering::SeqCst) == self.my_gen {
                    self.inner.enrich_running.store(false, Ordering::SeqCst);
                }
            }
        }
        let _running_guard = EnrichRunningGuard {
            inner: Arc::clone(&self.inner),
            my_gen,
        };

        let total = work_album_ids.len() as u32;
        let pnp_id_opt = wpd::decode_wpd_pnp_id(&device.device_id).map(str::to_string);
        let fs_root_opt = device_root_path(&device).ok();
        let lan_endpoint_opt = if device.transport == DapTransport::LanWifi {
            self.resolve_lan_endpoint(&device.device_id).ok()
        } else {
            None
        };
        let settings = self.inner.db.get_settings().unwrap_or_default();
        let mut cached_meta = self
            .inner
            .db
            .load_dap_track_meta_map(&device.device_id)
            .unwrap_or_default();

        let mut pending_meta_batch: Vec<CachedDapTrackMeta> = Vec::new();
        let mut covers_found: u32 = 0;
        let mut specs_probed: u32 = 0;
        let mut dirty_albums_since_flush: u32 = 0;
        let mut last_flush = Instant::now();
        let mut wpd_data_pipe_unavailable = false;
        let mut lan_auth_failed = false;

        for (idx, album_id) in work_album_ids.iter().enumerate() {
            if self.inner.enrich_gen.load(Ordering::SeqCst) != my_gen {
                return;
            }

            let (album, album_tracks) = {
                let Ok(snap) = self.inner.snapshot.lock() else {
                    return;
                };
                let Some(alb) = snap
                    .albums
                    .iter()
                    .find(|a| a.id == *album_id && a.device_id == device.device_id)
                    .cloned()
                else {
                    continue;
                };
                let mut trs: Vec<DapTrack> = snap
                    .tracks
                    .iter()
                    .filter(|t| t.album_id == *album_id && t.device_id == device.device_id)
                    .cloned()
                    .collect();
                sort_dap_tracks(&mut trs);
                (alb, trs)
            };

            let mut resolved_cover: Option<(String, i64)> = None;
            let mut has_cover_now = album
                .cover_path
                .as_deref()
                .is_some_and(|p| Path::new(p).is_file());
            let mut cover_newly_found = false;

            // Step A2: Background Wireless LAN Cover Hydration (`GET /api/cover?albumId=...&pin=...`,
            // throttled and strictly lock-free over HTTP).
            if !has_cover_now && !lan_auth_failed && device.transport == DapTransport::LanWifi {
                if let Some(ref ep) = lan_endpoint_opt {
                    let pending_raw_aid = self
                        .inner
                        .pending_lan_covers
                        .lock()
                        .ok()
                        .and_then(|m| {
                            m.get(&device.device_id)
                                .and_then(|inner| inner.get(&album.id).cloned())
                        });
                    if let Some(raw_aid) = pending_raw_aid {
                        let hash = stable_dap_id(&format!("{}|{}", device.device_id, album.id));
                        let dest_base = self.inner.covers_dir.join(format!("lan_{hash}"));
                        match lan_backend::download_lan_album_cover(
                            ep,
                            &ep.pin,
                            &raw_aid,
                            &dest_base,
                        ) {
                            Ok(Some(saved_path)) => {
                                if let Ok(mut m) = self.inner.pending_lan_covers.lock() {
                                    if let Some(inner) = m.get_mut(&device.device_id) {
                                        inner.remove(&album.id);
                                    }
                                }
                                resolved_cover = Some((
                                    saved_path.to_string_lossy().into_owned(),
                                    Utc::now().timestamp(),
                                ));
                                has_cover_now = true;
                                cover_newly_found = true;
                                covers_found = covers_found.saturating_add(1);
                            }
                            Ok(None) => {
                                if let Ok(mut m) = self.inner.pending_lan_covers.lock() {
                                    if let Some(inner) = m.get_mut(&device.device_id) {
                                        inner.remove(&album.id);
                                    }
                                }
                            }
                            Err(AppError::LanPinRequired(_)) => {
                                lan_auth_failed = true;
                            }
                            Err(err) => {
                                debug!(
                                    "LAN cover fetch failed for album '{}': {err}",
                                    album.title
                                );
                            }
                        }
                        if idx + 1 < work_album_ids.len() {
                            std::thread::sleep(Duration::from_millis(25));
                        }
                    }
                }
            }

            // Step A: Pending WPD Folder Cover full-EOF download (single short per-album io_lock hold).
            // If WPD reports 0x80070141 / unreachable / disconnected, trip `wpd_data_pipe_unavailable`
            // so we skip remaining MTP transfers immediately and proceed to HTTPS online covers.
            if !has_cover_now && !wpd_data_pipe_unavailable && device.transport == DapTransport::WpdMtp {
                let candidates = self
                    .inner
                    .pending_wpd_covers
                    .lock()
                    .ok()
                    .and_then(|m| {
                        m.get(&device.device_id)
                            .and_then(|inner| inner.get(&album.id).cloned())
                    })
                    .unwrap_or_default();
                if !candidates.is_empty() {
                    if let Some(ref pnp_id) = pnp_id_opt {
                        let Some(io_guard) = self.acquire_io_yielding(my_gen) else {
                            return;
                        };
                        let cov_res = wpd::cache_wpd_cover_candidates(
                            pnp_id,
                            &device.device_id,
                            &candidates,
                            &self.inner.covers_dir,
                        );
                        drop(io_guard);

                        match cov_res {
                            Ok(Some((cov_path, updated_at))) => {
                                if let Ok(mut m) = self.inner.pending_wpd_covers.lock() {
                                    if let Some(inner) = m.get_mut(&device.device_id) {
                                        inner.remove(&album.id);
                                    }
                                }
                                resolved_cover = Some((cov_path, updated_at));
                                has_cover_now = true;
                                cover_newly_found = true;
                                covers_found = covers_found.saturating_add(1);
                            }
                            Ok(None) => {
                                if let Ok(mut m) = self.inner.pending_wpd_covers.lock() {
                                    if let Some(inner) = m.get_mut(&device.device_id) {
                                        inner.remove(&album.id);
                                    }
                                }
                            }
                            Err(err) => {
                                if wpd::is_wpd_transport_unavailable_error(&err) {
                                    warn!(
                                        "WPD data pipe unavailable ({err}); skipping remaining WPD cover transfers and falling back to online covers"
                                    );
                                    wpd_data_pipe_unavailable = true;
                                } else {
                                    debug!(
                                        "WPD cover transfer failed for album '{}': {err}",
                                        album.title
                                    );
                                }
                            }
                        }
                    }
                }
            }

            if self.inner.enrich_gen.load(Ordering::SeqCst) != my_gen {
                return;
            }

            // Step B: Local 256 KiB Representative Track Header + Embedded Cover Probe.
            // Runs ONLY on local files (`DapTransport::Filesystem` or WPD tracks ALREADY cached
            // locally in `dap_cache`). NEVER calls early-truncated WPD `GetStream` over MTP!
            let mut updated_tracks: HashMap<String, (u32, u16, u16, f64, u32)> = HashMap::new();
            let needs_specs = album.sample_rate == 0
                || album.bitrate_kbps == 0
                || album_tracks
                    .iter()
                    .any(|t| t.sample_rate == 0 || t.bitrate_kbps == 0 || t.duration_secs <= 0.0);

            if let Some(rep_track) = album_tracks.first() {
                let rep_key = dap_track_meta_cache_key(
                    &rep_track.device_id,
                    &rep_track.relative_path,
                    rep_track.size_bytes,
                    rep_track.modified_at,
                );
                let cached_rep = cached_meta.get(&rep_key);
                let should_probe = (needs_specs || !has_cover_now)
                    && (cached_rep.is_none()
                        || (needs_specs
                            && cached_rep.is_some_and(|c| c.bitrate_kbps == 0 || c.sample_rate == 0)));

                if should_probe {
                    let mut probed_opt: Option<tags::ProbedStreamMeta> = None;
                    let mut fs_extracted_cover: Option<(Vec<u8>, &'static str)> = None;
                    let mut local_probe_attempted = false;

                    match device.transport {
                        DapTransport::WpdMtp => {
                            // Only probe locally cached audio in `dap_cache` (zero MTP traffic!).
                            let cached_local = self
                                .dap_track_cache_path(
                                    &device.device_id,
                                    &rep_track.object_id,
                                    &rep_track.file_name,
                                )
                                .ok()
                                .filter(|p| is_valid_dap_cache_hit(p, rep_track.size_bytes));
                            if let Some(local_file) = cached_local {
                                local_probe_attempted = true;
                                if let Ok(prefix) =
                                    read_local_file_prefix(&local_file, ENRICH_INITIAL_PREFIX_BYTES)
                                {
                                    probed_opt = tags::probe_audio_header_prefix(
                                        &prefix,
                                        rep_track.size_bytes,
                                        &rep_track.file_name,
                                    );
                                }
                                if !has_cover_now
                                    && probed_opt
                                        .as_ref()
                                        .and_then(|p| p.embedded_cover.as_ref())
                                        .is_none()
                                {
                                    if let Ok(Some(cov)) = tags::extract_audio_cover(&local_file) {
                                        if tags::detect_valid_image_magic(&cov.0).is_some() {
                                            fs_extracted_cover = Some(cov);
                                        }
                                    }
                                }
                            }
                        }
                        DapTransport::Filesystem => {
                            if let Some(ref root) = fs_root_opt {
                                let storage_id = fs_backend::fs_storage_id(&device.device_id);
                                if let Ok((abs_path, _)) = fs_backend::resolve_fs_object_path(
                                    root,
                                    &storage_id,
                                    Some(&rep_track.object_id),
                                ) {
                                    let Some(io_guard) = self.acquire_io_yielding(my_gen) else {
                                        return;
                                    };
                                    local_probe_attempted = true;
                                    if let Ok(prefix) =
                                        read_local_file_prefix(&abs_path, ENRICH_INITIAL_PREFIX_BYTES)
                                    {
                                        probed_opt = tags::probe_audio_header_prefix(
                                            &prefix,
                                            rep_track.size_bytes,
                                            &rep_track.file_name,
                                        );
                                    }
                                    if !has_cover_now
                                        && probed_opt
                                            .as_ref()
                                            .and_then(|p| p.embedded_cover.as_ref())
                                            .is_none()
                                    {
                                        if let Ok(Some(cov)) = tags::extract_audio_cover(&abs_path) {
                                            if tags::detect_valid_image_magic(&cov.0).is_some() {
                                                fs_extracted_cover = Some(cov);
                                            }
                                        }
                                    }
                                    drop(io_guard);
                                }
                            }
                        }
                        DapTransport::LanWifi => {}
                    }

                    let embedded_cover = probed_opt
                        .as_mut()
                        .and_then(|p| p.embedded_cover.take())
                        .or(fs_extracted_cover);

                    if !has_cover_now {
                        if let Some((img_bytes, img_ext)) = embedded_cover {
                            if let Ok(saved) = self.save_cached_dap_cover_bytes(
                                &device.device_id,
                                &album.id,
                                "emb",
                                &img_bytes,
                                img_ext,
                            ) {
                                resolved_cover = Some((saved, Utc::now().timestamp()));
                                has_cover_now = true;
                                cover_newly_found = true;
                                covers_found = covers_found.saturating_add(1);
                            }
                        }
                    }

                    let effective_cover_str = resolved_cover
                        .as_ref()
                        .map(|(p, _)| p.clone())
                        .or_else(|| album.cover_path.clone());

                    if let Some(meta) = probed_opt {
                        let sr = if meta.sample_rate > 0 {
                            meta.sample_rate
                        } else {
                            rep_track.sample_rate
                        };
                        let bd = if meta.bit_depth > 0 {
                            meta.bit_depth
                        } else {
                            rep_track.bit_depth
                        };
                        let ch = if meta.channels > 0 {
                            meta.channels
                        } else {
                            rep_track.channels
                        };
                        let dur = if meta.duration_secs > 0.0 {
                            meta.duration_secs
                        } else {
                            rep_track.duration_secs
                        };
                        let br = if meta.bitrate_kbps > 0 {
                            meta.bitrate_kbps
                        } else if dur > 0.0 && rep_track.size_bytes > 0 {
                            (((rep_track.size_bytes as f64) * 8.0) / dur / 1000.0).round() as u32
                        } else {
                            rep_track.bitrate_kbps
                        };

                        if sr > 0 || br > 0 || dur > 0.0 {
                            specs_probed = specs_probed.saturating_add(1);
                        }

                        updated_tracks.insert(rep_track.id.clone(), (sr, bd, ch, dur, br));
                        let rep_entry = CachedDapTrackMeta {
                            cache_key: rep_key.clone(),
                            device_id: device.device_id.clone(),
                            sample_rate: sr,
                            bit_depth: bd,
                            channels: ch,
                            duration_secs: dur,
                            bitrate_kbps: br,
                            cover_path: effective_cover_str.clone(),
                        };
                        cached_meta.insert(rep_key.clone(), rep_entry.clone());
                        pending_meta_batch.push(rep_entry);

                        // Propagate probed specs & proportional duration to sibling tracks in this album.
                        for sib in album_tracks.iter().skip(1) {
                            let s_sr = if sib.sample_rate > 0 { sib.sample_rate } else { sr };
                            let s_bd = if sib.bit_depth > 0 { sib.bit_depth } else { bd };
                            let s_ch = if sib.channels > 0 { sib.channels } else { ch };
                            let s_br = if sib.bitrate_kbps > 0 { sib.bitrate_kbps } else { br };
                            let s_dur = if sib.duration_secs > 0.0 {
                                sib.duration_secs
                            } else if s_br > 0 && sib.size_bytes > 0 {
                                ((sib.size_bytes as f64) * 8.0) / ((s_br as f64) * 1000.0)
                            } else {
                                sib.duration_secs
                            };

                            if s_sr != sib.sample_rate
                                || s_bd != sib.bit_depth
                                || s_ch != sib.channels
                                || s_br != sib.bitrate_kbps
                                || (s_dur - sib.duration_secs).abs() > 0.01
                            {
                                updated_tracks
                                    .insert(sib.id.clone(), (s_sr, s_bd, s_ch, s_dur, s_br));
                                let sib_key = dap_track_meta_cache_key(
                                    &sib.device_id,
                                    &sib.relative_path,
                                    sib.size_bytes,
                                    sib.modified_at,
                                );
                                let sib_entry = CachedDapTrackMeta {
                                    cache_key: sib_key.clone(),
                                    device_id: device.device_id.clone(),
                                    sample_rate: s_sr,
                                    bit_depth: s_bd,
                                    channels: s_ch,
                                    duration_secs: s_dur,
                                    bitrate_kbps: s_br,
                                    cover_path: effective_cover_str.clone(),
                                };
                                cached_meta.insert(sib_key, sib_entry.clone());
                                pending_meta_batch.push(sib_entry);
                            }
                        }
                    } else if local_probe_attempted {
                        // Record negative probe entry only when a local file was actually inspected.
                        let rep_entry = CachedDapTrackMeta {
                            cache_key: rep_key.clone(),
                            device_id: device.device_id.clone(),
                            sample_rate: rep_track.sample_rate,
                            bit_depth: rep_track.bit_depth,
                            channels: rep_track.channels,
                            duration_secs: rep_track.duration_secs,
                            bitrate_kbps: rep_track.bitrate_kbps,
                            cover_path: effective_cover_str,
                        };
                        cached_meta.insert(rep_key, rep_entry.clone());
                        pending_meta_batch.push(rep_entry);
                    }
                }
            }

            if self.inner.enrich_gen.load(Ordering::SeqCst) != my_gen {
                return;
            }

            // Step C: Online Cover Fallback (NEVER hold io_lock during HTTP requests!)
            if !has_cover_now && (settings.auto_fetch_online_covers || force_online_covers) {
                let artwork_opt = self.inner.artwork.lock().ok().and_then(|g| g.clone());
                if let Some(artwork) = artwork_opt {
                    let attempt_key = format!("dap::{}", album.id);
                    let now_ts = Utc::now().timestamp();
                    let in_cooldown = !force_online_covers
                        && self
                            .inner
                            .db
                            .get_cover_fetch_attempt(&attempt_key)
                            .ok()
                            .flatten()
                            .is_some_and(|(ts, _)| {
                                now_ts.saturating_sub(ts) < ENRICH_COVER_COOLDOWN_SECS
                            });

                    if !in_cooldown {
                        let search_res = tauri::async_runtime::block_on(
                            artwork.search_online_covers(&album.artist, &album.title, None),
                        );
                        let mut found_online = false;
                        if let Ok(candidates) = search_res {
                            if let Some(best) = candidates
                                .into_iter()
                                .find(|c| c.score >= ENRICH_ONLINE_MIN_SCORE)
                            {
                                if let Ok((img_bytes, ext)) = tauri::async_runtime::block_on(
                                    artwork.download_image_bytes(&best.image_url),
                                ) {
                                    let valid_ext: &str = match tags::detect_valid_image_magic(&img_bytes) {
                                        Some(detected) => detected,
                                        None => ext.as_str(),
                                    };
                                    if let Ok(saved) = self.save_cached_dap_cover_bytes(
                                        &device.device_id,
                                        &album.id,
                                        "online",
                                        &img_bytes,
                                        valid_ext,
                                    ) {
                                        resolved_cover = Some((saved, Utc::now().timestamp()));
                                        cover_newly_found = true;
                                        found_online = true;
                                        covers_found = covers_found.saturating_add(1);
                                        let _ = self.inner.db.record_cover_fetch_attempt(
                                            &attempt_key,
                                            "found",
                                            Some(&best.source),
                                        );
                                    }
                                }
                            }
                        }
                        if !found_online {
                            let _ = self.inner.db.record_cover_fetch_attempt(
                                &attempt_key,
                                "not_found",
                                None,
                            );
                        }
                    }
                }
            }

            // Persist newly resolved folder/online cover path into dap_track_meta_cache for rep_track.
            if let Some((ref cov_path, _)) = resolved_cover {
                if let Some(rep_track) = album_tracks.first() {
                    let rep_key = dap_track_meta_cache_key(
                        &rep_track.device_id,
                        &rep_track.relative_path,
                        rep_track.size_bytes,
                        rep_track.modified_at,
                    );
                    let (sr, bd, ch, dur, br) = updated_tracks
                        .get(&rep_track.id)
                        .copied()
                        .unwrap_or((
                            rep_track.sample_rate,
                            rep_track.bit_depth,
                            rep_track.channels,
                            rep_track.duration_secs,
                            rep_track.bitrate_kbps,
                        ));
                    let entry = CachedDapTrackMeta {
                        cache_key: rep_key.clone(),
                        device_id: device.device_id.clone(),
                        sample_rate: sr,
                        bit_depth: bd,
                        channels: ch,
                        duration_secs: dur,
                        bitrate_kbps: br,
                        cover_path: Some(cov_path.clone()),
                    };
                    cached_meta.insert(rep_key, entry.clone());
                    pending_meta_batch.push(entry);
                }
            }

            if self.inner.enrich_gen.load(Ordering::SeqCst) != my_gen {
                return;
            }

            let resolved_cover_thumb = resolved_cover.as_ref().and_then(|(cov_path, _)| {
                if cover_newly_found {
                    crate::artwork::thumb_cache::resolve_or_generate_thumb_320_blocking(Some(
                        cov_path.as_str(),
                    ))
                } else {
                    crate::artwork::thumb_cache::resolve_fast_or_warm_thumb_320(Some(
                        cov_path.as_str(),
                    ))
                }
            });

            // Apply updated tracks & album cover/specs into in-memory snapshot.
            let done_count = (idx + 1) as u32;
            let mut snapshot_for_emit: Option<DapLibrarySnapshot> = None;
            if let Ok(mut snap) = self.inner.snapshot.lock() {
                if !updated_tracks.is_empty() {
                    for tr in &mut snap.tracks {
                        if tr.device_id == device.device_id && tr.album_id == *album_id {
                            if let Some(&(sr, bd, ch, dur, br)) = updated_tracks.get(&tr.id) {
                                tr.sample_rate = sr;
                                tr.bit_depth = bd;
                                tr.channels = ch;
                                tr.duration_secs = dur;
                                tr.bitrate_kbps = br;
                            }
                        }
                    }
                }

                let fresh_album_tracks: Vec<DapTrack> = snap
                    .tracks
                    .iter()
                    .filter(|t| t.device_id == device.device_id && t.album_id == *album_id)
                    .cloned()
                    .collect();

                if let Some(alb) = snap
                    .albums
                    .iter_mut()
                    .find(|a| a.id == *album_id && a.device_id == device.device_id)
                {
                    if let Some((ref cov_path, cov_ts)) = resolved_cover {
                        alb.cover_path = Some(cov_path.clone());
                        alb.cover_thumb_path = resolved_cover_thumb.clone();
                        alb.cover_updated_at = cov_ts;
                    }
                    if !fresh_album_tracks.is_empty() {
                        let (_, _, dir_hint) = infer_folder_metadata(&alb.folder_name);
                        let (badge, sr, bd) =
                            format_badge_from_tracks(&fresh_album_tracks, dir_hint.as_deref());
                        alb.format_badge = badge;
                        alb.sample_rate = sr;
                        alb.bit_depth = bd;
                        alb.bitrate_kbps = compute_album_avg_bitrate(&fresh_album_tracks);
                        alb.total_duration_secs = fresh_album_tracks
                            .iter()
                            .map(|t| t.duration_secs.max(0.0))
                            .sum();
                    }
                }

                snap.enrich_done = done_count;
                snap.enrich_total = total;

                dirty_albums_since_flush = dirty_albums_since_flush.saturating_add(1);
                if dirty_albums_since_flush >= 5
                    || last_flush.elapsed() >= Duration::from_millis(1200)
                    || done_count == total
                {
                    snapshot_for_emit = Some(snap.clone());
                }
            }

            if cover_newly_found {
                if let Some((ref cov_path, cov_ts)) = resolved_cover {
                    self.inner.audio.update_album_cover_in_queue(
                        &format!("dap::{}", album.id),
                        Some(cov_path.clone()),
                    );
                    self.emit_cover_updated(&AlbumCoverUpdateResult {
                        album_id: album.id.clone(),
                        cover_path: Some(cov_path.clone()),
                        cover_thumb_path: resolved_cover_thumb,
                        cover_updated_at: cov_ts,
                        written_to_folder: false,
                        embedded_tracks_updated: 0,
                    });
                }
            }

            // Step D: Batch Persist & Throttled Emit (every 5 albums or 1.2s)
            if let Some(snap_to_emit) = snapshot_for_emit {
                if !pending_meta_batch.is_empty() {
                    let _ = self.inner.db.upsert_dap_track_meta_batch(&pending_meta_batch);
                    pending_meta_batch.clear();
                }
                let _ = self
                    .inner
                    .db
                    .save_dap_snapshot_cache(&device.device_id, &snap_to_emit);
                self.emit_enrich_progress(DapEnrichProgressEvent {
                    device_id: device.device_id.clone(),
                    running: done_count < total,
                    done: done_count,
                    total,
                    covers_found,
                    specs_probed,
                    current_item: album.title.clone(),
                });
                self.emit_library_updated(&snap_to_emit);
                dirty_albums_since_flush = 0;
                last_flush = Instant::now();
            }

            // Polite inter-album yield so playback/browsing can acquire io_lock without stalls.
            if device.transport == DapTransport::WpdMtp
                && !wpd_data_pipe_unavailable
                && done_count < total
            {
                std::thread::sleep(Duration::from_millis(15));
            }
        }

        // Finalize enrichment state if not superseded by a newer scan/mutation.
        if self.inner.enrich_gen.load(Ordering::SeqCst) == my_gen {
            if !pending_meta_batch.is_empty() {
                let _ = self.inner.db.upsert_dap_track_meta_batch(&pending_meta_batch);
            }
            let final_snap = self.inner.snapshot.lock().ok().map(|mut snap| {
                snap.enriching = false;
                snap.enrich_done = total;
                snap.enrich_total = total;
                snap.clone()
            });
            if let Some(ref snap) = final_snap {
                let _ = self
                    .inner
                    .db
                    .save_dap_snapshot_cache(&device.device_id, snap);
                self.emit_library_updated(snap);
            }
            self.emit_enrich_progress(DapEnrichProgressEvent {
                device_id: device.device_id,
                running: false,
                done: total,
                total,
                covers_found,
                specs_probed,
                current_item: String::new(),
            });
        }
    }

    fn save_cached_dap_cover_bytes(
        &self,
        device_id: &str,
        album_id: &str,
        prefix: &str,
        image_bytes: &[u8],
        ext: &str,
    ) -> AppResult<String> {
        let (norm_ext, _) = normalize_cover_ext_and_mime(ext)?;
        fs::create_dir_all(&self.inner.covers_dir)?;
        let hash = stable_dap_id(&format!("{device_id}|{album_id}"));
        let final_path = self
            .inner
            .covers_dir
            .join(format!("{prefix}_{hash}.{norm_ext}"));
        let tmp_path = self
            .inner
            .covers_dir
            .join(format!(".hrd_cov_{}.tmp", Uuid::new_v4().simple()));
        fs::write(&tmp_path, image_bytes)?;
        if final_path.exists() {
            let _ = fs::remove_file(&final_path);
        }
        fs::rename(&tmp_path, &final_path).map_err(|e| {
            let _ = fs::remove_file(&tmp_path);
            AppError::Io(format!("写入播放器封面缓存失败: {e}"))
        })?;
        Ok(final_path.to_string_lossy().into_owned())
    }

    pub fn sync_to_player(&self, req: DapSyncRequest) -> AppResult<DapSyncResult> {
        self.sync_to_player_with_cancel(req, None)
    }

    pub(crate) fn sync_to_player_with_cancel(
        &self,
        req: DapSyncRequest,
        cancel_override: Option<Arc<AtomicBool>>,
    ) -> AppResult<DapSyncResult> {
        self.inner.enrich_gen.fetch_add(1, Ordering::SeqCst);
        let _guard = self.lock_io()?;
        let settings = self.inner.db.get_settings().unwrap_or_default();
        let device = self.resolve_device_locked(req.device_id.as_deref())?;
        let storage = select_target_storage(
            &device,
            req.storage_id.as_deref(),
            settings.dap_target_storage_id.as_deref(),
        )?
        .clone();

        let (files, default_subfolder, source_key, display_title) =
            self.resolve_sync_sources(&req)?;
        if files.is_empty() {
            return Err(AppError::NotFound(
                "未找到可同步到播放器的音频文件".to_string(),
            ));
        }

        let subfolder = req
            .dest_subfolder_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(sanitize_dap_entry_name)
            .transpose()?
            .unwrap_or(default_subfolder);

        let root_dir = req
            .target_root_dir
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| {
                let s = settings.dap_target_root_dir.trim();
                if s.is_empty() {
                    "Music"
                } else {
                    s
                }
            });

        let target_rel_path = if device.transport == DapTransport::LanWifi {
            let endpoint = self.resolve_lan_endpoint(&device.device_id)?;
            let remote_dir = self.resolve_lan_target_dir(&device.device_id, &endpoint);
            let effective_root =
                lan_backend::resolve_lan_sync_root_dir(root_dir, remote_dir.as_deref());
            join_clean_relative_path(&effective_root, &subfolder)?
        } else {
            join_clean_relative_path(root_dir, &subfolder)?
        };
        let bytes_total: u64 = files.iter().map(|f| f.size_bytes).sum();
        let files_total = files.len() as u32;

        // Pre-check available free space before starting transfer.
        // For LanWifi diff sync, free space is validated against actual missing bytes after POST /api/diff.
        if !(device.transport == DapTransport::LanWifi && !req.overwrite_existing) {
            let required_bytes = self.estimate_required_sync_bytes(
                &device,
                &target_rel_path,
                &files,
                req.overwrite_existing,
            );
            if (storage.total_bytes > 0 || storage.free_bytes > 0)
                && required_bytes > storage.free_bytes
            {
                return Err(AppError::DiskSpaceInsufficient {
                    required_bytes,
                    available_bytes: storage.free_bytes,
                });
            }
        }

        let job_id = format!("dap_sync_{}", Uuid::new_v4().simple());
        self.emit_sync_progress(DapSyncProgressEvent {
            job_id: job_id.clone(),
            source_key: source_key.clone(),
            title: display_title.clone(),
            stage: "Preparing".to_string(),
            current_file: String::new(),
            files_done: 0,
            files_total,
            bytes_transferred: 0,
            bytes_total,
            speed_bytes_per_sec: 0,
            progress: 0.0,
            message: format!("准备同步 {} 个文件至 {}...", files_total, device.name),
        });

        let started_at = Instant::now();
        let mut last_emit = Instant::now()
            .checked_sub(Duration::from_secs(1))
            .unwrap_or_else(Instant::now);
        let mut last_done_count = u32::MAX;
        let mut tracked_files_done: u32 = 0;
        let mut tracked_bytes_transferred: u64 = 0;
        let mut tracked_current_file = String::new();

        let transfer_res: AppResult<(u32, u32, u64)> = (|| {
            let mut progress_cb = |current_file: &str, files_done: u32, transferred: u64| {
                tracked_files_done = files_done;
                tracked_bytes_transferred = transferred;
                tracked_current_file = current_file.to_string();

                let now = Instant::now();
                if files_done != last_done_count
                    || now.duration_since(last_emit) >= Duration::from_millis(120)
                {
                    last_emit = now;
                    last_done_count = files_done;
                    let elapsed = started_at.elapsed().as_secs_f64().max(0.05);
                    let speed = (transferred as f64 / elapsed) as u64;
                    let pct = if bytes_total > 0 {
                        ((transferred as f64 / bytes_total as f64) * 95.0).clamp(0.0, 95.0)
                    } else if files_total > 0 {
                        ((files_done as f64 / files_total as f64) * 95.0).clamp(0.0, 95.0)
                    } else {
                        0.0
                    };
                    self.emit_sync_progress(DapSyncProgressEvent {
                        job_id: job_id.clone(),
                        source_key: source_key.clone(),
                        title: display_title.clone(),
                        stage: "Syncing".to_string(),
                        current_file: current_file.to_string(),
                        files_done,
                        files_total,
                        bytes_transferred: transferred,
                        bytes_total,
                        speed_bytes_per_sec: speed,
                        progress: pct,
                        message: format!("正在同步 {current_file} ({files_done}/{files_total})"),
                    });
                }
            };

            match device.transport {
                DapTransport::WpdMtp => {
                    let pnp_id = wpd::decode_wpd_pnp_id(&device.device_id).ok_or_else(|| {
                        AppError::InvalidInput(format!("无效的 WPD 设备 ID: {}", device.device_id))
                    })?;
                    wpd::sync_files_to_wpd(
                        pnp_id,
                        &storage.storage_id,
                        &target_rel_path,
                        &files,
                        req.overwrite_existing,
                        &mut progress_cb,
                    )
                }
                DapTransport::Filesystem => {
                    let root = device_root_path(&device)?;
                    fs_backend::sync_files_to_fs(
                        &root,
                        &target_rel_path,
                        &files,
                        req.overwrite_existing,
                        &mut progress_cb,
                    )
                }
                DapTransport::LanWifi => {
                    let endpoint = self.resolve_lan_endpoint(&device.device_id)?;
                    let cancel_flag = match cancel_override {
                        Some(flag) => flag,
                        None => {
                            self.inner.lan_sync_cancel.store(false, Ordering::SeqCst);
                            Arc::clone(&self.inner.lan_sync_cancel)
                        }
                    };
                    let avail_free = if storage.total_bytes > 0 || storage.free_bytes > 0 {
                        Some(storage.free_bytes)
                    } else {
                        None
                    };
                    lan_backend::sync_files_to_lan(
                        &endpoint,
                        &target_rel_path,
                        &files,
                        req.overwrite_existing,
                        avail_free,
                        cancel_flag,
                        &mut progress_cb,
                    )
                }
            }
        })();

        let (files_copied, files_skipped, bytes_transferred) = match transfer_res {
            Ok(stats) => stats,
            Err(err) => {
                self.emit_sync_progress(DapSyncProgressEvent {
                    job_id,
                    source_key,
                    title: display_title,
                    stage: "Failed".to_string(),
                    current_file: tracked_current_file,
                    files_done: tracked_files_done,
                    files_total,
                    bytes_transferred: tracked_bytes_transferred,
                    bytes_total,
                    speed_bytes_per_sec: 0,
                    progress: if bytes_total > 0 {
                        ((tracked_bytes_transferred as f64 / bytes_total as f64) * 95.0)
                            .clamp(0.0, 95.0)
                    } else {
                        0.0
                    },
                    message: format!("同步失败: {err}"),
                });
                return Err(err);
            }
        };

        if let Some(ref task_id) = req.download_task_id {
            let _ = self.inner.db.mark_task_dap_synced(task_id, true);
        }

        self.emit_sync_progress(DapSyncProgressEvent {
            job_id: job_id.clone(),
            source_key: source_key.clone(),
            title: display_title.clone(),
            stage: "Scanning".to_string(),
            current_file: String::new(),
            files_done: files_total,
            files_total,
            bytes_transferred,
            bytes_total,
            speed_bytes_per_sec: 0,
            progress: 96.0,
            message: format!("传输完成，正在刷新 {} 曲库...", device.name),
        });

        let snapshot = match self.scan_library_locked(Some(&device.device_id), false) {
            Ok(snap) => snap,
            Err(err) => {
                self.emit_sync_progress(DapSyncProgressEvent {
                    job_id,
                    source_key,
                    title: display_title,
                    stage: "Failed".to_string(),
                    current_file: String::new(),
                    files_done: files_total,
                    files_total,
                    bytes_transferred,
                    bytes_total,
                    speed_bytes_per_sec: 0,
                    progress: 96.0,
                    message: format!("同步后刷新曲库失败: {err}"),
                });
                return Err(err);
            }
        };

        self.emit_sync_progress(DapSyncProgressEvent {
            job_id: job_id.clone(),
            source_key,
            title: display_title,
            stage: "Completed".to_string(),
            current_file: String::new(),
            files_done: files_total,
            files_total,
            bytes_transferred,
            bytes_total,
            speed_bytes_per_sec: 0,
            progress: 100.0,
            message: format!(
                "已同步至 {}（复制 {} 个，跳过 {} 个）",
                device.name, files_copied, files_skipped
            ),
        });

        Ok(DapSyncResult {
            job_id,
            device_name: device.name,
            storage_name: storage.name,
            target_relative_path: target_rel_path,
            files_copied,
            files_skipped,
            bytes_transferred,
            snapshot,
        })
    }

    /// Invoked automatically by `PipelineManager` after a download finishes extracting
    /// when `task.sync_to_dap || settings.auto_sync_downloads_to_dap`.
    /// Returns `Ok(true)` if synced, `Ok(false)` if no DAP device is currently connected.
    pub fn auto_sync_completed_download(
        &self,
        task: &DownloadTask,
        output_dir: &Path,
    ) -> AppResult<bool> {
        let picked = {
            let _guard = self.lock_io()?;
            let devices = self.enumerate_all_devices_locked();
            self.pick_default_device(&devices, None)
        };
        let Some(target_device) = picked else {
            return Ok(false);
        };

        let folder_name = output_dir
            .file_name()
            .and_then(|n| n.to_str())
            .map(|s| s.to_string());

        let req = DapSyncRequest {
            device_id: Some(target_device.device_id),
            storage_id: None,
            target_root_dir: None,
            local_album_id: None,
            local_track_ids: None,
            download_task_id: Some(task.id.clone()),
            local_paths: Some(vec![output_dir.to_string_lossy().into_owned()]),
            dest_subfolder_name: folder_name,
            overwrite_existing: false,
        };
        let _ = self.sync_to_player(req)?;
        Ok(true)
    }

    /// Play a DAP track by ID, loading its full sorted sibling album queue into `AudioService`.
    /// The requested track is materialized immediately (or played directly for filesystem DAPs);
    /// sibling MTP tracks stay lazy (`dap-pending://...` unless already cached) so `AudioService`
    /// prefetches the next track in the background without blocking playback start.
    pub fn play_track(&self, device_id: &str, track_id: &str) -> AppResult<PlaybackState> {
        let clean_track_id = track_id.strip_prefix("dap::").unwrap_or(track_id);
        let track = self.find_track_in_snapshot_or_scan(device_id, clean_track_id)?;
        let device = self.resolve_device_for_playback(&track.device_id)?;

        let (mut sibling_tracks, album_cover) = {
            let snap = self
                .inner
                .snapshot
                .lock()
                .map_err(|_| AppError::Internal("DAP snapshot lock poisoned".to_string()))?;
            let siblings: Vec<DapTrack> = snap
                .tracks
                .iter()
                .filter(|t| t.album_id == track.album_id && t.device_id == track.device_id)
                .cloned()
                .collect();
            let cover = snap
                .albums
                .iter()
                .find(|a| a.id == track.album_id && a.device_id == track.device_id)
                .and_then(|a| a.cover_path.clone());
            (siblings, cover)
        };

        if sibling_tracks.is_empty() {
            sibling_tracks.push(track.clone());
        } else {
            sort_dap_tracks(&mut sibling_tracks);
        }

        let start_index = sibling_tracks
            .iter()
            .position(|t| t.id == track.id)
            .unwrap_or(0);

        let queue: Vec<LocalTrack> = sibling_tracks
            .iter()
            .map(|t| self.build_lazy_local_track(&device, t, album_cover.clone()))
            .collect();

        self.inner.audio.play_queue(queue, start_index)
    }

    /// Play an entire DAP album (optionally starting from `start_track_id`), populating album
    /// cover art on every queued track and materializing the starting track immediately.
    pub fn play_album(
        &self,
        device_id: &str,
        album_id: &str,
        start_track_id: Option<&str>,
    ) -> AppResult<PlaybackState> {
        let clean_album_id = album_id.strip_prefix("dap::").unwrap_or(album_id);
        let (album, mut album_tracks) =
            self.find_album_and_tracks_in_snapshot_or_scan(device_id, clean_album_id)?;
        let device = self.resolve_device_for_playback(&album.device_id)?;
        if album_tracks.is_empty() && device.transport == DapTransport::LanWifi {
            album_tracks = self.load_lan_album_tracks(&album.device_id, &album.id)?;
        }
        if album_tracks.is_empty() {
            return Err(AppError::NotFound(format!(
                "播放器专辑中没有可播放的曲目: {album_id}"
            )));
        }

        sort_dap_tracks(&mut album_tracks);
        let start_index = start_track_id
            .map(|s| s.strip_prefix("dap::").unwrap_or(s))
            .and_then(|sid| {
                album_tracks
                    .iter()
                    .position(|t| track_matches_dap_query_id(t, sid))
            })
            .unwrap_or(0);

        let queue: Vec<LocalTrack> = album_tracks
            .iter()
            .map(|t| self.build_lazy_local_track(&device, t, album.cover_path.clone()))
            .collect();

        self.inner.audio.play_queue(queue, start_index)
    }

    /// Play an explicit list of DAP track IDs starting at `start_track_id`.
    pub fn play_queue_tracks(
        &self,
        device_id: &str,
        track_ids: Vec<String>,
        start_track_id: &str,
    ) -> AppResult<PlaybackState> {
        if track_ids.is_empty() {
            return Err(AppError::InvalidInput("播放队列不能为空".to_string()));
        }

        let normalized_ids: Vec<String> = track_ids
            .iter()
            .map(|id| id.strip_prefix("dap::").unwrap_or(id).to_string())
            .collect();
        let clean_start = start_track_id
            .strip_prefix("dap::")
            .unwrap_or(start_track_id);

        // Ensure snapshot has tracks for the requested device.
        let needs_scan = {
            let snap = self
                .inner
                .snapshot
                .lock()
                .map_err(|_| AppError::Internal("DAP snapshot lock poisoned".to_string()))?;
            !normalized_ids.iter().any(|id| {
                snap.tracks.iter().any(|t| {
                    track_matches_dap_query_id(t, id)
                        && (device_id.is_empty() || t.device_id == device_id)
                })
            })
        };
        if needs_scan {
            let target_dev = if device_id.trim().is_empty() {
                None
            } else {
                Some(device_id)
            };
            let _ = self.scan_library(target_dev)?;
        }

        let (matched_tracks, album_covers, resolved_dev_id) = {
            let snap = self
                .inner
                .snapshot
                .lock()
                .map_err(|_| AppError::Internal("DAP snapshot lock poisoned".to_string()))?;
            let covers: HashMap<String, Option<String>> = snap
                .albums
                .iter()
                .map(|a| (a.id.clone(), a.cover_path.clone()))
                .collect();
            let mut list = Vec::with_capacity(normalized_ids.len());
            for id in &normalized_ids {
                if let Some(tr) = snap.tracks.iter().find(|t| {
                    track_matches_dap_query_id(t, id)
                        && (device_id.is_empty() || t.device_id == device_id)
                }) {
                    list.push(tr.clone());
                }
            }
            let dev_id = list
                .first()
                .map(|t| t.device_id.clone())
                .unwrap_or_else(|| device_id.to_string());
            (list, covers, dev_id)
        };

        if matched_tracks.is_empty() {
            return Err(AppError::NotFound(
                "播放队列中未找到匹配的播放器曲目".to_string(),
            ));
        }

        let device = self.resolve_device_for_playback(&resolved_dev_id)?;
        let start_index = matched_tracks
            .iter()
            .position(|t| track_matches_dap_query_id(t, clean_start))
            .unwrap_or(0);

        let queue: Vec<LocalTrack> = matched_tracks
            .iter()
            .map(|t| {
                let cover = album_covers.get(&t.album_id).cloned().flatten();
                self.build_lazy_local_track(&device, t, cover)
            })
            .collect();

        self.inner.audio.play_queue(queue, start_index)
    }

    /// Set or replace an album's cover art on a Filesystem or WPD/MTP DAP device.
    /// Writes `cover.<ext>` into the album folder (removing conflicting old `cover.*`),
    /// optionally embeds artwork into supported audio tracks, refreshes the in-memory
    /// snapshot + active player queue, and emits `dap:library-updated` and `library:cover-updated`.
    pub fn set_album_cover_bytes(
        &self,
        device_id: &str,
        album_id: &str,
        bytes: &[u8],
        ext: &str,
        embed_to_tracks: bool,
    ) -> AppResult<AlbumCoverUpdateResult> {
        if bytes.is_empty() {
            return Err(AppError::InvalidInput("封面图片数据为空".to_string()));
        }
        let (norm_ext, mime) = normalize_cover_ext_and_mime(ext)?;
        let clean_album_id = album_id.strip_prefix("dap::").unwrap_or(album_id);

        let _guard = self.lock_io()?;
        let album = self.find_album_locked(device_id, clean_album_id)?;
        let device = self.resolve_device_locked(Some(&album.device_id))?;

        let (cover_path, written_to_folder, embedded_tracks_updated) = match device.transport {
            DapTransport::Filesystem => {
                let root = device_root_path(&device)?;
                let storage_id = fs_backend::fs_storage_id(&device.device_id);
                fs_backend::set_fs_album_cover(
                    &root,
                    &storage_id,
                    &album.folder_object_id,
                    bytes,
                    norm_ext,
                    mime,
                    embed_to_tracks,
                )?
            }
            DapTransport::WpdMtp => {
                let pnp_id = wpd::decode_wpd_pnp_id(&device.device_id).ok_or_else(|| {
                    AppError::InvalidInput(format!("无效的 WPD 设备 ID: {}", device.device_id))
                })?;
                wpd::set_wpd_album_cover(
                    &device.device_id,
                    pnp_id,
                    &album.folder_object_id,
                    bytes,
                    norm_ext,
                    mime,
                    embed_to_tracks,
                    &self.inner.cache_dir,
                    &self.inner.covers_dir,
                )?
            }
            DapTransport::LanWifi => {
                let saved = self.save_cached_dap_cover_bytes(
                    &device.device_id,
                    &album.id,
                    "lan",
                    bytes,
                    norm_ext,
                )?;
                (PathBuf::from(saved), false, 0)
            }
        };

        let updated_at = Utc::now().timestamp();
        let cover_path_str = Some(cover_path.to_string_lossy().into_owned());
        let cover_thumb_path =
            crate::artwork::thumb_cache::resolve_or_generate_thumb_320_blocking(
                cover_path_str.as_deref(),
            );

        let updated_snapshot = {
            let mut snap = self
                .inner
                .snapshot
                .lock()
                .map_err(|_| AppError::Internal("DAP snapshot lock poisoned".to_string()))?;
            if let Some(alb) = snap
                .albums
                .iter_mut()
                .find(|a| a.id == album.id && a.device_id == album.device_id)
            {
                alb.cover_path = cover_path_str.clone();
                alb.cover_thumb_path = cover_thumb_path.clone();
                alb.cover_updated_at = updated_at;
            }
            snap.clone()
        };

        self.inner.audio.update_album_cover_in_queue(
            &format!("dap::{}", album.id),
            cover_path_str.clone(),
        );

        // Lock the updated cover into SQLite snapshot & track metadata cache.
        let _ = self
            .inner
            .db
            .save_dap_snapshot_cache(&album.device_id, &updated_snapshot);
        if let Some(first_track) = updated_snapshot
            .tracks
            .iter()
            .find(|t| t.album_id == album.id && t.device_id == album.device_id)
        {
            let entry = CachedDapTrackMeta {
                cache_key: dap_track_meta_cache_key(
                    &first_track.device_id,
                    &first_track.relative_path,
                    first_track.size_bytes,
                    first_track.modified_at,
                ),
                device_id: first_track.device_id.clone(),
                sample_rate: first_track.sample_rate,
                bit_depth: first_track.bit_depth,
                channels: first_track.channels,
                duration_secs: first_track.duration_secs,
                bitrate_kbps: first_track.bitrate_kbps,
                cover_path: cover_path_str.clone(),
            };
            let _ = self.inner.db.upsert_dap_track_meta_batch(&[entry]);
        }

        let result = AlbumCoverUpdateResult {
            album_id: album.id,
            cover_path: cover_path_str,
            cover_thumb_path,
            cover_updated_at: updated_at,
            written_to_folder,
            embedded_tracks_updated,
        };

        self.emit_library_updated(&updated_snapshot);
        self.emit_cover_updated(&result);

        Ok(result)
    }

    /// Return current file count and total bytes stored in `dap_cache`.
    pub fn get_cache_stats(&self) -> AppResult<DapCacheStats> {
        compute_dap_cache_stats(&self.inner.cache_dir)
    }

    /// Clear cached DAP audio files from `dap_cache`, preserving the currently playing file
    /// (if any) to avoid interrupting active playback.
    pub fn clear_cache(&self) -> AppResult<DapCacheStats> {
        let protected = self.inner.audio.current_playing_file_path();
        let protected_key = protected.as_deref().map(normalize_path_key);

        if self.inner.cache_dir.is_dir() {
            if let Ok(rd) = fs::read_dir(&self.inner.cache_dir) {
                for entry in rd.flatten() {
                    let p = entry.path();
                    if !p.is_file() {
                        continue;
                    }
                    let Some(fname) = p.file_name().and_then(|n| n.to_str()) else {
                        continue;
                    };
                    if is_transient_cache_temp_file(fname) {
                        continue;
                    }
                    if protected_key
                        .as_deref()
                        .is_some_and(|pk| normalize_path_key(&p) == pk)
                    {
                        continue;
                    }
                    let _ = fs::remove_file(&p);
                }
            }
        }

        compute_dap_cache_stats(&self.inner.cache_dir)
    }

    /// Scan the active (or specified) DAP device for exact duplicates, audiophile quality-wash
    /// upgrades (`DSD > 24/32-bit Hi-Res PCM > 16-bit Lossless > Lossy`), and optional fuzzy
    /// similar tracks/albums — strictly offline from snapshot/local cache with zero USB MTP IStream I/O.
    pub fn scan_dap_full_dedup(
        &self,
        device_id: Option<&str>,
        include_similar: bool,
    ) -> AppResult<dedup_cover::DapFullDedupReport> {
        self.scan_dap_full_dedup_impl(device_id, include_similar)
    }

    /// Execute deduplication cleanup (`"tracks"` or `"albums"`) on a DAP device while strictly
    /// protecting `keep_ids`, non-deletable objects, and shared album folders.
    pub fn execute_dap_dedup_cleanup(
        &self,
        req: dedup_cover::DapDedupCleanupRequest,
    ) -> AppResult<dedup_cover::DapDedupCleanupResult> {
        self.execute_dap_dedup_cleanup_impl(req)
    }

    /// 6-source forensic online cover search for a DAP album (supporting `CD1/Disc 1` ancestor
    /// recovery, pressing catalog-number CAA lookup, and `_Artist-Title` filename rescue).
    pub async fn search_dap_precision_covers(
        &self,
        device_id: &str,
        album_id: Option<&str>,
        artist: &str,
        album: &str,
        custom_query: Option<&str>,
    ) -> AppResult<Vec<OnlineCoverCandidate>> {
        self.search_dap_precision_covers_impl(device_id, album_id, artist, album, custom_query)
            .await
    }

    /// High-precision 1-click single-album cover rematch for a DAP album with pixel dimension
    /// & aspect-ratio validation and automatic read-only device fallback to local cover cache.
    pub async fn rematch_dap_album_cover(
        &self,
        device_id: &str,
        album_id: &str,
        write_to_device_folder: bool,
        embed_to_tracks: bool,
    ) -> AppResult<AlbumCoverUpdateResult> {
        self.rematch_dap_album_cover_impl(
            device_id,
            album_id,
            write_to_device_folder,
            embed_to_tracks,
        )
        .await
    }

    /// Batch high-precision cover re-matching across `"selected"`, `"missing_only"`, or
    /// `"all_overwrite"` DAP albums without holding `io_lock` during HTTP requests.
    pub async fn batch_rematch_dap_covers(
        &self,
        req: dedup_cover::DapBatchCoverRematchRequest,
    ) -> AppResult<BatchCoverRematchSummary> {
        self.batch_rematch_dap_covers_impl(req).await
    }

    /// Cooperatively cancel an active `batch_rematch_dap_covers` job.
    pub fn cancel_dap_cover_rematch(&self) -> bool {
        self.cancel_dap_cover_rematch_impl()
    }

    fn materialize_local_track(&self, local_track: &LocalTrack) -> AppResult<PathBuf> {
        let dap_track_id = local_track.id.strip_prefix("dap::");
        let raw_path = local_track.file_path.trim();
        if raw_path.starts_with("http://") || raw_path.starts_with("https://") {
            return Ok(PathBuf::from(raw_path));
        }
        if !raw_path.is_empty() && !raw_path.starts_with(DAP_PENDING_PREFIX) {
            let existing = PathBuf::from(raw_path);
            if existing.is_file() {
                touch_file_mtime(&existing);
                if let Some(tid) = dap_track_id {
                    if let Some(track) = self.find_track_in_snapshot_only(tid) {
                        self.lock_in_probed_track_meta(&track, &existing);
                    }
                }
                return Ok(existing);
            }
        }

        let dap_track_id = dap_track_id.ok_or_else(|| {
            AppError::NotFound(format!("Audio file does not exist on disk: {}", raw_path))
        })?;

        let hint_device_id = parse_dap_pending_device_id(raw_path).unwrap_or("");
        let track = self.find_track_in_snapshot_or_scan(hint_device_id, dap_track_id)?;
        let materialized = self.materialize_dap_track(&track)?;
        let mat_str = materialized.to_string_lossy();
        if !mat_str.starts_with("http://") && !mat_str.starts_with("https://") {
            self.lock_in_probed_track_meta(&track, &materialized);
        }
        Ok(materialized)
    }

    fn find_track_in_snapshot_only(&self, track_id: &str) -> Option<DapTrack> {
        self.inner.snapshot.lock().ok().and_then(|snap| {
            snap.tracks
                .iter()
                .find(|t| track_matches_dap_query_id(t, track_id))
                .cloned()
        })
    }

    /// Probe exact metadata & optional embedded cover from a locally materialized DAP track file,
    /// persist exact specs to `dap_track_meta_cache`, propagate `(sample_rate, bit_depth)` to
    /// sibling tracks in the same album, and update in-memory snapshot + active player queue.
    fn lock_in_probed_track_meta(&self, track: &DapTrack, local_path: &Path) {
        let (existing_cover, sibling_tracks) = self
            .inner
            .snapshot
            .lock()
            .ok()
            .map(|snap| {
                let cov = snap
                    .albums
                    .iter()
                    .find(|a| a.id == track.album_id && a.device_id == track.device_id)
                    .and_then(|a| a.cover_path.clone());
                let sibs: Vec<DapTrack> = snap
                    .tracks
                    .iter()
                    .filter(|t| {
                        t.album_id == track.album_id
                            && t.device_id == track.device_id
                            && t.id != track.id
                    })
                    .cloned()
                    .collect();
                (cov, sibs)
            })
            .unwrap_or((None, Vec::new()));

        let album_lacks_cover = existing_cover
            .as_deref()
            .is_none_or(|p| !Path::new(p).is_file());

        let probed = probe_audio_file(local_path, album_lacks_cover);
        let sr = if probed.sample_rate > 0 {
            probed.sample_rate
        } else {
            track.sample_rate
        };
        let bd = if probed.bit_depth > 0 {
            probed.bit_depth
        } else {
            track.bit_depth
        };
        let ch = if probed.channels > 0 {
            probed.channels
        } else {
            track.channels
        };
        let dur = if probed.duration_secs > 0.0 {
            probed.duration_secs
        } else {
            track.duration_secs
        };
        let file_size = if track.size_bytes > 0 {
            track.size_bytes
        } else {
            fs::metadata(local_path).map(|m| m.len()).unwrap_or(0)
        };
        let br = if probed.bitrate_kbps > 0 {
            probed.bitrate_kbps
        } else if dur > 0.0 && file_size > 0 {
            (((file_size as f64) * 8.0) / dur / 1000.0).round() as u32
        } else {
            track.bitrate_kbps
        };

        let mut newly_extracted_cover: Option<(String, i64)> = None;
        if album_lacks_cover {
            if let Some((img_bytes, img_ext)) = probed.embedded_cover {
                let valid_ext: &str = match tags::detect_valid_image_magic(&img_bytes) {
                    Some(detected) => detected,
                    None => img_ext,
                };
                if tags::detect_valid_image_magic(&img_bytes).is_some() {
                    if let Ok(saved) = self.save_cached_dap_cover_bytes(
                        &track.device_id,
                        &track.album_id,
                        "emb",
                        &img_bytes,
                        valid_ext,
                    ) {
                        newly_extracted_cover = Some((saved, Utc::now().timestamp()));
                    }
                }
            }
        }

        if sr == 0 && dur <= 0.0 && br == 0 && newly_extracted_cover.is_none() {
            return;
        }

        let effective_cover = newly_extracted_cover
            .as_ref()
            .map(|(p, _)| p.clone())
            .or(existing_cover);

        let mut meta_batch = Vec::with_capacity(1 + sibling_tracks.len());
        meta_batch.push(CachedDapTrackMeta {
            cache_key: dap_track_meta_cache_key(
                &track.device_id,
                &track.relative_path,
                track.size_bytes,
                track.modified_at,
            ),
            device_id: track.device_id.clone(),
            sample_rate: sr,
            bit_depth: bd,
            channels: ch,
            duration_secs: dur,
            bitrate_kbps: br,
            cover_path: effective_cover.clone(),
        });

        let mut sib_updates: HashMap<String, (u32, u16, u16, f64, u32)> = HashMap::new();
        for sib in &sibling_tracks {
            let needs_spec_prop =
                (sr > 0 && sib.sample_rate == 0) || (bd > 0 && sib.bit_depth == 0);
            if !needs_spec_prop && newly_extracted_cover.is_none() {
                continue;
            }
            let s_sr = if sib.sample_rate > 0 { sib.sample_rate } else { sr };
            let s_bd = if sib.bit_depth > 0 { sib.bit_depth } else { bd };
            let s_ch = if sib.channels > 0 { sib.channels } else { ch };
            let (s_br, s_dur) = if needs_spec_prop && sib.size_bytes > 0 {
                let (_, _, est_br, est_dur) = estimate_unprobed_track_bitrate_and_duration(
                    &sib.format,
                    sib.size_bytes,
                    s_sr,
                    s_bd,
                    s_ch,
                    0.0,
                );
                (
                    if est_br > 0 { est_br } else { sib.bitrate_kbps },
                    if est_dur > 0.0 {
                        est_dur
                    } else {
                        sib.duration_secs
                    },
                )
            } else {
                (sib.bitrate_kbps, sib.duration_secs)
            };

            if needs_spec_prop {
                sib_updates.insert(sib.id.clone(), (s_sr, s_bd, s_ch, s_dur, s_br));
            }
            meta_batch.push(CachedDapTrackMeta {
                cache_key: dap_track_meta_cache_key(
                    &sib.device_id,
                    &sib.relative_path,
                    sib.size_bytes,
                    sib.modified_at,
                ),
                device_id: sib.device_id.clone(),
                sample_rate: s_sr,
                bit_depth: s_bd,
                channels: s_ch,
                duration_secs: s_dur,
                bitrate_kbps: s_br,
                cover_path: effective_cover.clone(),
            });
        }

        let _ = self.inner.db.upsert_dap_track_meta_batch(&meta_batch);

        let changed = sr != track.sample_rate
            || bd != track.bit_depth
            || ch != track.channels
            || br != track.bitrate_kbps
            || (dur - track.duration_secs).abs() > 0.5
            || !sib_updates.is_empty()
            || newly_extracted_cover.is_some();
        if !changed {
            return;
        }

        let newly_extracted_thumb = newly_extracted_cover.as_ref().and_then(|(cov_path, _)| {
            crate::artwork::thumb_cache::resolve_or_generate_thumb_320_blocking(Some(
                cov_path.as_str(),
            ))
        });

        let updated_snap = self.inner.snapshot.lock().ok().map(|mut snap| {
            for tr in &mut snap.tracks {
                if tr.device_id != track.device_id || tr.album_id != track.album_id {
                    continue;
                }
                if tr.id == track.id {
                    tr.sample_rate = sr;
                    tr.bit_depth = bd;
                    tr.channels = ch;
                    tr.duration_secs = dur;
                    tr.bitrate_kbps = br;
                } else if let Some(&(s_sr, s_bd, s_ch, s_dur, s_br)) = sib_updates.get(&tr.id) {
                    tr.sample_rate = s_sr;
                    tr.bit_depth = s_bd;
                    tr.channels = s_ch;
                    tr.duration_secs = s_dur;
                    tr.bitrate_kbps = s_br;
                }
            }
            let alb_tracks: Vec<DapTrack> = snap
                .tracks
                .iter()
                .filter(|t| t.album_id == track.album_id && t.device_id == track.device_id)
                .cloned()
                .collect();
            if let Some(alb) = snap
                .albums
                .iter_mut()
                .find(|a| a.id == track.album_id && a.device_id == track.device_id)
            {
                if let Some((ref cov_path, cov_ts)) = newly_extracted_cover {
                    alb.cover_path = Some(cov_path.clone());
                    alb.cover_thumb_path = newly_extracted_thumb.clone();
                    alb.cover_updated_at = cov_ts;
                }
                let (_, _, hint) = infer_folder_metadata(&alb.folder_name);
                let (badge, asr, abd) = format_badge_from_tracks(&alb_tracks, hint.as_deref());
                alb.format_badge = badge;
                alb.sample_rate = asr;
                alb.bit_depth = abd;
                alb.bitrate_kbps = compute_album_avg_bitrate(&alb_tracks);
                alb.total_duration_secs =
                    alb_tracks.iter().map(|t| t.duration_secs.max(0.0)).sum();
            }
            snap.clone()
        });

        if let Some((ref cov_path, cov_ts)) = newly_extracted_cover {
            self.inner.audio.update_album_cover_in_queue(
                &format!("dap::{}", track.album_id),
                Some(cov_path.clone()),
            );
            self.emit_cover_updated(&AlbumCoverUpdateResult {
                album_id: track.album_id.clone(),
                cover_path: Some(cov_path.clone()),
                cover_thumb_path: newly_extracted_thumb,
                cover_updated_at: cov_ts,
                written_to_folder: false,
                embedded_tracks_updated: 0,
            });
        }

        if let Some(ref snap) = updated_snap {
            let _ = self.inner.db.save_dap_snapshot_cache(&track.device_id, snap);
            self.emit_library_updated(snap);
        }
    }

    fn materialize_dap_track(&self, track: &DapTrack) -> AppResult<PathBuf> {
        let device = self.resolve_device_for_playback(&track.device_id)?;
        match device.transport {
            DapTransport::Filesystem => {
                let root = device_root_path(&device)?;
                let storage_id = fs_backend::fs_storage_id(&device.device_id);
                let (p, _) =
                    fs_backend::resolve_fs_object_path(&root, &storage_id, Some(&track.object_id))?;
                if !p.is_file() {
                    return Err(AppError::NotFound(format!(
                        "播放器曲目文件不存在: {}",
                        p.display()
                    )));
                }
                Ok(p)
            }
            DapTransport::WpdMtp => {
                let pnp_id = wpd::decode_wpd_pnp_id(&device.device_id).ok_or_else(|| {
                    AppError::InvalidInput(format!("无效的 WPD 设备 ID: {}", device.device_id))
                })?;
                let cache_path =
                    self.dap_track_cache_path(&device.device_id, &track.object_id, &track.file_name)?;

                // Fast path without holding MTP lock when file is already cached.
                if is_valid_dap_cache_hit(&cache_path, track.size_bytes) {
                    touch_file_mtime(&cache_path);
                    return Ok(cache_path);
                }

                // Foreground priority lock: preempts background junk cleanup / enrich / prefetch in <80ms.
                let _guard = self.inner.scheduler.acquire_foreground()?;
                // Re-check after acquiring lock in case background prefetch just finished it.
                if is_valid_dap_cache_hit(&cache_path, track.size_bytes) {
                    touch_file_mtime(&cache_path);
                    return Ok(cache_path);
                }

                fs::create_dir_all(&self.inner.cache_dir)?;
                let playing = self.inner.audio.current_playing_file_path();
                let mut protected: Vec<&Path> = Vec::new();
                if let Some(ref p) = playing {
                    protected.push(p.as_path());
                }
                let pre_limit = DAP_CACHE_MAX_BYTES.saturating_sub(track.size_bytes);
                let _ = ensure_dap_cache_budget_with_limit(
                    &self.inner.cache_dir,
                    pre_limit,
                    &protected,
                );

                let event_track_id = format!("dap::{}", track.id);
                let total_bytes = track.size_bytes;
                self.emit_cache_progress(DapCacheProgressEvent {
                    running: true,
                    track_id: event_track_id.clone(),
                    title: track.title.clone(),
                    bytes_done: 0,
                    total_bytes,
                    progress: 0.0,
                    speed_bytes_per_sec: 0.0,
                });

                let started = Instant::now();
                let mut last_emit = Instant::now()
                    .checked_sub(Duration::from_millis(200))
                    .unwrap_or_else(Instant::now);
                let mut last_bytes_done: u64 = 0;

                let dl_res = wpd::download_wpd_object_to_path_with_progress(
                    pnp_id,
                    &track.object_id,
                    &cache_path,
                    |bytes_done| {
                        last_bytes_done = bytes_done;
                        if last_emit.elapsed() >= Duration::from_millis(120) {
                            last_emit = Instant::now();
                            let elapsed = started.elapsed().as_secs_f64().max(0.05);
                            let speed = (bytes_done as f64) / elapsed;
                            let progress = if total_bytes > 0 {
                                ((bytes_done as f64 / total_bytes as f64) * 100.0)
                                    .clamp(0.0, 100.0)
                            } else {
                                0.0
                            };
                            self.emit_cache_progress(DapCacheProgressEvent {
                                running: true,
                                track_id: event_track_id.clone(),
                                title: track.title.clone(),
                                bytes_done,
                                total_bytes,
                                progress,
                                speed_bytes_per_sec: speed,
                            });
                        }
                    },
                );
                drop(_guard);

                match dl_res {
                    Ok(downloaded_bytes) => {
                        let final_total = total_bytes.max(downloaded_bytes);
                        self.emit_cache_progress(DapCacheProgressEvent {
                            running: false,
                            track_id: event_track_id,
                            title: track.title.clone(),
                            bytes_done: downloaded_bytes,
                            total_bytes: final_total,
                            progress: 100.0,
                            speed_bytes_per_sec: 0.0,
                        });
                    }
                    Err(err) => {
                        let fail_progress = if total_bytes > 0 {
                            ((last_bytes_done as f64 / total_bytes as f64) * 100.0)
                                .clamp(0.0, 100.0)
                        } else {
                            0.0
                        };
                        self.emit_cache_progress(DapCacheProgressEvent {
                            running: false,
                            track_id: event_track_id,
                            title: track.title.clone(),
                            bytes_done: last_bytes_done,
                            total_bytes,
                            progress: fail_progress,
                            speed_bytes_per_sec: 0.0,
                        });
                        return Err(err);
                    }
                }

                touch_file_mtime(&cache_path);

                protected.push(cache_path.as_path());
                let _ = ensure_dap_cache_budget(&self.inner.cache_dir, &protected);
                drop(protected);

                Ok(cache_path)
            }
            DapTransport::LanWifi => {
                let url = self
                    .resolve_lan_stream_url_for_track(&device.device_id, track)
                    .ok_or_else(|| {
                        AppError::NotFound(format!(
                            "无法构建无线播放器流地址: {}",
                            device.device_id
                        ))
                    })?;
                Ok(PathBuf::from(url))
            }
        }
    }

    /// Background priority-aware next-track prefetch invoked by `AudioService`.
    /// Defers whenever foreground waiters are queued or when a large lossless/DSD track
    /// (> 80 MiB) has not yet reached 55% of current playback progress.
    fn prefetch_local_track(
        &self,
        local_track: &LocalTrack,
        current_pos_secs: f64,
        current_dur_secs: f64,
    ) -> AppResult<Option<PathBuf>> {
        let raw_path = local_track.file_path.trim();
        if raw_path.starts_with("http://") || raw_path.starts_with("https://") {
            return Ok(None);
        }
        if !raw_path.is_empty() && !raw_path.starts_with(DAP_PENDING_PREFIX) {
            let existing = PathBuf::from(raw_path);
            if existing.is_file() {
                touch_file_mtime(&existing);
                return Ok(Some(existing));
            }
        }

        let Some(dap_track_id) = local_track.id.strip_prefix("dap::") else {
            return Ok(None);
        };
        let Some(track) = self.find_track_in_snapshot_only(dap_track_id) else {
            return Ok(None);
        };

        if !scheduler::should_prefetch_next_dap_track(
            track.size_bytes,
            current_pos_secs,
            current_dur_secs,
            self.inner.scheduler.has_foreground_waiters(),
        ) {
            return Ok(None);
        }

        let device = self.resolve_device_for_playback(&track.device_id)?;
        match device.transport {
            DapTransport::Filesystem => {
                let root = device_root_path(&device)?;
                let storage_id = fs_backend::fs_storage_id(&device.device_id);
                let (p, _) =
                    fs_backend::resolve_fs_object_path(&root, &storage_id, Some(&track.object_id))?;
                if p.is_file() {
                    Ok(Some(p))
                } else {
                    Ok(None)
                }
            }
            DapTransport::WpdMtp => {
                let pnp_id = wpd::decode_wpd_pnp_id(&device.device_id).ok_or_else(|| {
                    AppError::InvalidInput(format!("无效的 WPD 设备 ID: {}", device.device_id))
                })?;
                let cache_path = self.dap_track_cache_path(
                    &device.device_id,
                    &track.object_id,
                    &track.file_name,
                )?;

                if is_valid_dap_cache_hit(&cache_path, track.size_bytes) {
                    touch_file_mtime(&cache_path);
                    return Ok(Some(cache_path));
                }

                let _slice = self.inner.scheduler.acquire_background_slice()?;
                if self.inner.scheduler.has_foreground_waiters() {
                    return Ok(None);
                }
                if is_valid_dap_cache_hit(&cache_path, track.size_bytes) {
                    touch_file_mtime(&cache_path);
                    return Ok(Some(cache_path));
                }

                fs::create_dir_all(&self.inner.cache_dir)?;
                let playing = self.inner.audio.current_playing_file_path();
                let mut protected: Vec<&Path> = Vec::new();
                if let Some(ref p) = playing {
                    protected.push(p.as_path());
                }
                let pre_limit = DAP_CACHE_MAX_BYTES.saturating_sub(track.size_bytes);
                let _ = ensure_dap_cache_budget_with_limit(
                    &self.inner.cache_dir,
                    pre_limit,
                    &protected,
                );

                wpd::download_wpd_object_to_path(pnp_id, &track.object_id, &cache_path)?;
                drop(_slice);
                touch_file_mtime(&cache_path);

                protected.push(cache_path.as_path());
                let _ = ensure_dap_cache_budget(&self.inner.cache_dir, &protected);
                drop(protected);

                self.lock_in_probed_track_meta(&track, &cache_path);
                Ok(Some(cache_path))
            }
            DapTransport::LanWifi => Ok(None),
        }
    }

    fn dap_track_cache_path(
        &self,
        device_id: &str,
        object_id: &str,
        file_name: &str,
    ) -> AppResult<PathBuf> {
        let hash = stable_dap_id(&format!("{device_id}|{object_id}"));
        let safe_name = sanitize_dap_entry_name(file_name)?;
        Ok(self.inner.cache_dir.join(format!("{hash}_{safe_name}")))
    }

    pub(crate) fn build_lazy_local_track(
        &self,
        device: &DapDeviceInfo,
        track: &DapTrack,
        cover_path: Option<String>,
    ) -> LocalTrack {
        if device.transport == DapTransport::LanWifi {
            let file_path = self
                .resolve_lan_stream_url_for_track(&device.device_id, track)
                .unwrap_or_else(|| {
                    format!("{DAP_PENDING_PREFIX}{}/{}", track.device_id, track.object_id)
                });
            let mut local = dap_track_to_local_track(track, &file_path, cover_path);
            local.id = format!("dap::{}::{}", device.device_id, track.object_id);
            return local;
        }

        let file_path = match device.transport {
            DapTransport::Filesystem => device_root_path(device)
                .ok()
                .and_then(|root| {
                    let storage_id = fs_backend::fs_storage_id(&device.device_id);
                    fs_backend::resolve_fs_object_path(&root, &storage_id, Some(&track.object_id))
                        .ok()
                        .map(|(p, _)| p.to_string_lossy().into_owned())
                })
                .unwrap_or_else(|| format!("{DAP_PENDING_PREFIX}{}/{}", track.device_id, track.object_id)),
            DapTransport::WpdMtp => self
                .dap_track_cache_path(&device.device_id, &track.object_id, &track.file_name)
                .ok()
                .filter(|p| is_valid_dap_cache_hit(p, track.size_bytes))
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_else(|| format!("{DAP_PENDING_PREFIX}{}/{}", track.device_id, track.object_id)),
            DapTransport::LanWifi => unreachable!(),
        };

        dap_track_to_local_track(track, &file_path, cover_path)
    }

    fn resolve_device_for_playback(&self, device_id: &str) -> AppResult<DapDeviceInfo> {
        if let Ok(snap) = self.inner.snapshot.lock() {
            if let Some(ref dev) = snap.device {
                if device_id.is_empty() || dev.device_id == device_id {
                    return Ok(dev.clone());
                }
            }
            if let Some(found) = snap
                .available_devices
                .iter()
                .find(|d| d.device_id == device_id)
            {
                return Ok(found.clone());
            }
        }
        let _guard = self.lock_io()?;
        self.resolve_device_locked(if device_id.is_empty() {
            None
        } else {
            Some(device_id)
        })
    }

    fn find_album_and_tracks_in_snapshot_or_scan(
        &self,
        device_id: &str,
        album_id: &str,
    ) -> AppResult<(DapAlbum, Vec<DapTrack>)> {
        if let Ok(snap) = self.inner.snapshot.lock() {
            if let Some(alb) = snap
                .albums
                .iter()
                .find(|a| a.id == album_id && (device_id.is_empty() || a.device_id == device_id))
                .cloned()
            {
                let trs: Vec<DapTrack> = snap
                    .tracks
                    .iter()
                    .filter(|t| t.album_id == alb.id && t.device_id == alb.device_id)
                    .cloned()
                    .collect();
                return Ok((alb, trs));
            }
        }
        let target_dev = if device_id.trim().is_empty() {
            None
        } else {
            Some(device_id)
        };
        let snap = self.scan_library(target_dev)?;
        let alb = snap
            .albums
            .into_iter()
            .find(|a| a.id == album_id)
            .ok_or_else(|| AppError::NotFound(format!("找不到播放器专辑: {album_id}")))?;
        let trs: Vec<DapTrack> = snap
            .tracks
            .into_iter()
            .filter(|t| t.album_id == alb.id && t.device_id == alb.device_id)
            .collect();
        Ok((alb, trs))
    }

    fn find_album_locked(&self, device_id: &str, album_id: &str) -> AppResult<DapAlbum> {
        if let Ok(snap) = self.inner.snapshot.lock() {
            if let Some(alb) = snap
                .albums
                .iter()
                .find(|a| a.id == album_id && (device_id.is_empty() || a.device_id == device_id))
                .cloned()
            {
                return Ok(alb);
            }
        }
        let target_dev = if device_id.trim().is_empty() {
            None
        } else {
            Some(device_id)
        };
        let snap = self.scan_library_locked(target_dev, false)?;
        snap.albums
            .into_iter()
            .find(|a| a.id == album_id)
            .ok_or_else(|| AppError::NotFound(format!("找不到播放器专辑: {album_id}")))
    }

    /// Import selected files or album folders from the DAP into HiResDesk's local library
    /// (`settings.default_download_dir`) and scan them immediately into SQLite.
    pub fn import_to_local(
        &self,
        device_id: &str,
        object_ids: Vec<String>,
    ) -> AppResult<DapImportToLocalResult> {
        if object_ids.is_empty() {
            return Err(AppError::InvalidInput("未选择任何要导入到本地曲库的项目".to_string()));
        }

        let _guard = self.lock_io()?;
        let device = self.resolve_device_locked(Some(device_id))?;
        let settings = self.inner.db.get_settings().unwrap_or_default();
        let base_local_dir = PathBuf::from(settings.default_download_dir.trim());
        fs::create_dir_all(&base_local_dir)?;

        let dest_dir = self.choose_import_dest_dir(&base_local_dir, &object_ids);

        let (files_imported, bytes_copied) = match device.transport {
            DapTransport::WpdMtp => {
                let pnp_id = wpd::decode_wpd_pnp_id(&device.device_id).ok_or_else(|| {
                    AppError::InvalidInput(format!("无效的 WPD 设备 ID: {}", device.device_id))
                })?;
                wpd::import_wpd_items_to_local(pnp_id, &object_ids, &dest_dir)?
            }
            DapTransport::Filesystem => {
                let root = device_root_path(&device)?;
                let storage_id = fs_backend::fs_storage_id(&device.device_id);
                fs_backend::import_fs_items_to_local(&root, &storage_id, &object_ids, &dest_dir)?
            }
            DapTransport::LanWifi => {
                return Err(AppError::InvalidInput(
                    "无线连接模式暂不支持此操作".to_string(),
                ));
            }
        };

        let scanned = self.inner.library.scan_album_folder(&dest_dir)?;
        let tracks_count: u32 = scanned.iter().map(|a| a.track_count).sum();
        let library_summary = LibraryScanSummary {
            albums_count: scanned.len() as u32,
            tracks_count,
            scanned_dirs: 1,
        };

        Ok(DapImportToLocalResult {
            dest_dir: dest_dir.to_string_lossy().into_owned(),
            files_imported,
            bytes_copied,
            library_summary,
        })
    }

    // ========================================================================
    // Internal Helpers
    // ========================================================================

    fn lock_io(&self) -> AppResult<std::sync::MutexGuard<'_, ()>> {
        self.inner.scheduler.acquire_foreground()
    }

    fn resolve_lan_endpoint(&self, device_id: &str) -> AppResult<lan_backend::SavedLanEndpoint> {
        lan_backend::find_saved_lan_endpoint(&self.inner.db, device_id).ok_or_else(|| {
            AppError::NotFound(format!("未找到已配对的无线播放器记录: {device_id}"))
        })
    }

    fn resolve_lan_target_dir(
        &self,
        device_id: &str,
        endpoint: &lan_backend::SavedLanEndpoint,
    ) -> Option<String> {
        let canonical = lan_backend::canonical_lan_device_id(device_id);
        if let Ok(map) = self.inner.lan_target_dirs.lock() {
            if let Some(dir) = map.get(device_id).or_else(|| map.get(&canonical)) {
                if !dir.trim().is_empty() {
                    return Some(dir.clone());
                }
            }
        }
        if let Ok(status) = lan_backend::fetch_lan_status(
            &endpoint.last_ip,
            endpoint.port,
            &endpoint.pin,
            Some(&endpoint.device_name),
            Some(&endpoint.device_id),
            None,
        ) {
            if let Some(dir) = status.target_dir {
                if let Ok(mut map) = self.inner.lan_target_dirs.lock() {
                    map.insert(canonical, dir.clone());
                }
                return Some(dir);
            }
        }
        None
    }

    fn resolve_lan_stream_url_for_track(
        &self,
        device_id: &str,
        track: &DapTrack,
    ) -> Option<String> {
        let endpoint = self.resolve_lan_endpoint(device_id).ok()?;
        let raw_track_id = lan_backend::decode_lan_track_object_id(&track.object_id)
            .map(|(raw_id, _)| raw_id)
            .unwrap_or_else(|| track.id.clone());
        Some(lan_backend::build_lan_stream_url(
            &endpoint,
            &endpoint.pin,
            &raw_track_id,
        ))
    }

    fn find_cached_lan_cover_on_disk(&self, device_id: &str, album_id: &str) -> Option<String> {
        let hash = stable_dap_id(&format!("{device_id}|{album_id}"));
        for ext in ["jpg", "png", "webp"] {
            let candidate = self.inner.covers_dir.join(format!("lan_{hash}.{ext}"));
            if fs::metadata(&candidate)
                .map(|m| m.is_file() && m.len() >= 16)
                .unwrap_or(false)
            {
                return Some(candidate.to_string_lossy().into_owned());
            }
        }
        None
    }

    fn enumerate_all_devices_locked(&self) -> Vec<DapDeviceInfo> {
        self.enumerate_all_devices_with_lan_status_locked().0
    }

    fn enumerate_all_devices_with_lan_status_locked(
        &self,
    ) -> (Vec<DapDeviceInfo>, HashSet<String>) {
        let settings = self.inner.db.get_settings().unwrap_or_default();
        let preferred = settings.preferred_dap_device_id.as_deref();

        let mut devices = match wpd::list_wpd_devices(preferred) {
            Ok(list) => list,
            Err(err) => {
                debug!("WPD device enumeration skipped/failed: {err}");
                Vec::new()
            }
        };

        let fs_devices = fs_backend::list_fs_devices(&settings.dap_custom_roots, preferred);
        devices.extend(fs_devices);

        let saved_lan = lan_backend::load_saved_lan_endpoints(&self.inner.db);
        let lan_probe = if saved_lan.is_empty() {
            lan_backend::SavedLanProbeReport::default()
        } else {
            lan_backend::probe_saved_lan_endpoints(
                &saved_lan,
                preferred,
                Duration::from_millis(800),
            )
        };
        if !lan_probe.target_dirs.is_empty() {
            if let Ok(mut map) = self.inner.lan_target_dirs.lock() {
                for (dev_id, dir) in lan_probe.target_dirs {
                    map.insert(dev_id, dir);
                }
            }
        }
        devices.extend(lan_probe.online_devices);

        devices.sort_by(|a, b| {
            let a_pref = preferred.is_some_and(|p| p == a.device_id);
            let b_pref = preferred.is_some_and(|p| p == b.device_id);
            let transport_rank = |t: DapTransport| match t {
                DapTransport::WpdMtp => 0u8,
                DapTransport::Filesystem => 1u8,
                DapTransport::LanWifi => 2u8,
            };
            b_pref
                .cmp(&a_pref)
                .then_with(|| b.is_fiio_matched.cmp(&a.is_fiio_matched))
                .then_with(|| transport_rank(a.transport).cmp(&transport_rank(b.transport)))
                .then_with(|| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()))
        });

        (devices, lan_probe.pin_required_ids)
    }

    fn pick_default_device(
        &self,
        devices: &[DapDeviceInfo],
        explicit_id: Option<&str>,
    ) -> Option<DapDeviceInfo> {
        if let Some(id) = explicit_id.map(str::trim).filter(|s| !s.is_empty()) {
            return devices.iter().find(|d| d.device_id == id).cloned();
        }
        if let Ok(active) = self.inner.active_device_id.lock() {
            if let Some(ref aid) = *active {
                if let Some(found) = devices.iter().find(|d| d.device_id == *aid) {
                    return Some(found.clone());
                }
            }
        }
        let settings = self.inner.db.get_settings().unwrap_or_default();
        if let Some(ref pref) = settings.preferred_dap_device_id {
            if let Some(found) = devices.iter().find(|d| d.device_id == *pref) {
                return Some(found.clone());
            }
        }
        // Prefer wired USB/TF matched DAP over wireless when no explicit LAN preference overrides.
        if let Some(wired_fiio) = devices
            .iter()
            .find(|d| d.transport != DapTransport::LanWifi && d.is_fiio_matched)
        {
            return Some(wired_fiio.clone());
        }
        let wpd_devices: Vec<&DapDeviceInfo> = devices
            .iter()
            .filter(|d| d.transport == DapTransport::WpdMtp)
            .collect();
        if wpd_devices.len() == 1 {
            return Some(wpd_devices[0].clone());
        }
        // Auto-reconnect paired wireless DAP when online and no USB DAP overrides.
        if let Some(lan_matched) = devices
            .iter()
            .find(|d| d.transport == DapTransport::LanWifi && d.is_fiio_matched)
        {
            return Some(lan_matched.clone());
        }
        if let Some(lan_any) = devices
            .iter()
            .find(|d| d.transport == DapTransport::LanWifi)
        {
            return Some(lan_any.clone());
        }
        None
    }

    fn check_lan_pin_required_miss(
        &self,
        explicit_id: Option<&str>,
        pin_required_ids: &HashSet<String>,
    ) -> Option<AppError> {
        if pin_required_ids.is_empty() {
            return None;
        }
        if let Some(id) = explicit_id.map(str::trim).filter(|s| !s.is_empty()) {
            let canon = lan_backend::canonical_lan_device_id(id);
            if pin_required_ids.contains(id) || pin_required_ids.contains(&canon) {
                return Some(AppError::LanPinRequired(
                    "无线播放器配对码已失效，请重新输入 4 位配对码".to_string(),
                ));
            }
            return None;
        }
        let active_match = self.inner.active_device_id.lock().ok().and_then(|g| {
            g.as_deref()
                .filter(|id| pin_required_ids.contains(*id))
                .map(str::to_string)
        });
        let pref_match = self
            .inner
            .db
            .get_settings()
            .ok()
            .and_then(|s| s.preferred_dap_device_id)
            .filter(|id| pin_required_ids.contains(id));
        if active_match.is_some() || pref_match.is_some() {
            return Some(AppError::LanPinRequired(
                "无线播放器配对码已失效，请重新输入 4 位配对码".to_string(),
            ));
        }
        None
    }

    fn resolve_device_locked(&self, explicit_id: Option<&str>) -> AppResult<DapDeviceInfo> {
        let (devices, pin_required_ids) = self.enumerate_all_devices_with_lan_status_locked();
        if let Some(found) = self.pick_default_device(&devices, explicit_id) {
            return Ok(found);
        }
        if let Some(pin_err) = self.check_lan_pin_required_miss(explicit_id, &pin_required_ids) {
            return Err(pin_err);
        }
        Err(AppError::NotFound(
            "未检测到已连接的便携播放器，请检查 USB、无线连接或绑定存储卡目录".to_string(),
        ))
    }

    fn scan_library_locked(
        &self,
        device_id: Option<&str>,
        auto_detected: bool,
    ) -> AppResult<DapLibrarySnapshot> {
        let (devices, pin_required_ids) = self.enumerate_all_devices_with_lan_status_locked();
        let chosen = self.pick_default_device(&devices, device_id);

        if let Some(explicit) = device_id.map(str::trim).filter(|s| !s.is_empty()) {
            if chosen.is_none() {
                if let Some(pin_err) =
                    self.check_lan_pin_required_miss(Some(explicit), &pin_required_ids)
                {
                    return Err(pin_err);
                }
                return Err(AppError::NotFound(format!(
                    "指定播放器设备未连接: {explicit}"
                )));
            }
        }

        let Some(dev) = chosen else {
            self.inner.enrich_gen.fetch_add(1, Ordering::SeqCst);
            let usb_diagnostic = usb_diag::detect_usb_diagnostic(None);
            let empty_snap = DapLibrarySnapshot {
                device: None,
                available_devices: devices.clone(),
                albums: Vec::new(),
                tracks: Vec::new(),
                total_albums: 0,
                total_tracks: 0,
                total_music_bytes: 0,
                scanned_at: Utc::now().timestamp(),
                scanning: false,
                enriching: false,
                enrich_done: 0,
                enrich_total: 0,
                hidden_junk_count: 0,
                hidden_junk_bytes: 0,
                from_cache: false,
                usb_diagnostic: usb_diagnostic.clone(),
            };
            if let Ok(mut snap) = self.inner.snapshot.lock() {
                *snap = empty_snap.clone();
            }
            self.emit_library_updated(&empty_snap);
            self.emit_status(DapStatusEvent {
                connected: false,
                scanning: false,
                auto_detected: false,
                device: None,
                available_devices: devices,
                message: usb_diagnostic
                    .as_ref()
                    .map(|d| d.title.clone())
                    .unwrap_or_else(|| "未检测到便携播放器或已绑定的存储目录".to_string()),
                usb_diagnostic,
            });
            return Ok(empty_snap);
        };

        self.scan_device_locked(&dev, devices, auto_detected)
    }

    fn scan_device_locked(
        &self,
        device: &DapDeviceInfo,
        available_devices: Vec<DapDeviceInfo>,
        auto_detected: bool,
    ) -> AppResult<DapLibrarySnapshot> {
        // Cancel any obsolete background enrichment before scanning.
        self.inner.enrich_gen.fetch_add(1, Ordering::SeqCst);
        let usb_diagnostic = usb_diag::detect_usb_diagnostic(Some(device));

        // Instant SQLite cache hydration on hot-plug/first connect so the UI displays cached
        // albums immediately (< 30ms) while the live scan enumerates current device files.
        let mut hydrated_snapshot: Option<DapLibrarySnapshot> = None;
        if let Ok(mut snap) = self.inner.snapshot.lock() {
            let already_loaded_for_dev = snap
                .device
                .as_ref()
                .is_some_and(|d| d.device_id == device.device_id)
                && !snap.albums.is_empty();
            if !already_loaded_for_dev {
                if let Ok(Some(mut cached)) = self.inner.db.load_dap_snapshot_cache(&device.device_id)
                {
                    hydrate_dap_snapshot_cover_thumbs(&mut cached);
                    cached.device = Some(device.clone());
                    cached.available_devices = available_devices.clone();
                    cached.usb_diagnostic = usb_diagnostic.clone();
                    cached.scanning = true;
                    cached.enriching = false;
                    cached.from_cache = true;
                    *snap = cached.clone();
                    hydrated_snapshot = Some(cached);
                } else {
                    snap.scanning = true;
                    snap.device = Some(device.clone());
                    snap.available_devices = available_devices.clone();
                    snap.usb_diagnostic = usb_diagnostic.clone();
                }
            } else {
                snap.scanning = true;
                snap.device = Some(device.clone());
                snap.available_devices = available_devices.clone();
                snap.usb_diagnostic = usb_diagnostic.clone();
            }
        }
        if let Some(ref cached) = hydrated_snapshot {
            self.emit_library_updated(cached);
        }
        self.emit_status(DapStatusEvent {
            connected: true,
            scanning: true,
            auto_detected,
            device: Some(device.clone()),
            available_devices: available_devices.clone(),
            message: format!("正在扫描 {} 曲库...", device.name),
            usb_diagnostic: usb_diagnostic.clone(),
        });

        let cached_meta = self
            .inner
            .db
            .load_dap_track_meta_map(&device.device_id)
            .unwrap_or_default();

        let allow_preempt = auto_detected;
        let scan_res: AppResult<Option<(
            Vec<DapAlbum>,
            Vec<DapTrack>,
            u64,
            u32,
            u64,
            Vec<String>,
            HashMap<String, Vec<wpd::WpdCoverCandidate>>,
        )>> = match device.transport {
            DapTransport::WpdMtp => {
                let pnp_id = wpd::decode_wpd_pnp_id(&device.device_id).ok_or_else(|| {
                    AppError::InvalidInput(format!("无效的 WPD 设备 ID: {}", device.device_id))
                })?;
                let scheduler_ref = &self.inner.scheduler;
                wpd::scan_wpd_library_preemptible(
                    device,
                    pnp_id,
                    &self.inner.covers_dir,
                    &cached_meta,
                    &|| allow_preempt && scheduler_ref.has_foreground_waiters(),
                )
                .map(|opt| {
                    opt.map(|out| {
                        (
                            out.albums,
                            out.tracks,
                            out.total_music_bytes,
                            out.hidden_junk_count,
                            out.hidden_junk_bytes,
                            out.junk_object_ids,
                            out.pending_covers,
                        )
                    })
                })
            }
            DapTransport::Filesystem => {
                let root = device_root_path(device)?;
                fs_backend::scan_fs_library(device, &root, &cached_meta).map(|out| {
                    Some((
                        out.albums,
                        out.tracks,
                        out.total_music_bytes,
                        out.hidden_junk_count,
                        out.hidden_junk_bytes,
                        out.junk_object_ids,
                        HashMap::new(),
                    ))
                })
            }
            DapTransport::LanWifi => {
                let endpoint = self.resolve_lan_endpoint(&device.device_id)?;
                lan_backend::scan_lan_library_detailed(device, &endpoint, &cached_meta).map(
                    |mut out| {
                        if let Some(ref remote_dir) = out.target_dir {
                            if let Ok(mut map) = self.inner.lan_target_dirs.lock() {
                                map.insert(device.device_id.clone(), remote_dir.clone());
                            }
                        }

                        let mut pending_lan_map: HashMap<String, String> = HashMap::new();
                        let remote_cover_map: HashMap<String, String> =
                            out.albums_with_remote_cover.into_iter().collect();
                        for alb in &mut out.albums {
                            let has_local_cov = alb
                                .cover_path
                                .as_deref()
                                .is_some_and(|p| Path::new(p).is_file());
                            if !has_local_cov {
                                if let Some(cached_cov) =
                                    self.find_cached_lan_cover_on_disk(&device.device_id, &alb.id)
                                {
                                    alb.cover_path = Some(cached_cov);
                                } else if let Some(raw_aid) = remote_cover_map.get(&alb.id) {
                                    pending_lan_map.insert(alb.id.clone(), raw_aid.clone());
                                }
                            }
                        }
                        if let Ok(mut pmap) = self.inner.pending_lan_covers.lock() {
                            pmap.insert(device.device_id.clone(), pending_lan_map);
                        }

                        let alb_bytes: u64 = out.albums.iter().map(|a| a.total_bytes).sum();
                        let trk_bytes: u64 = out.tracks.iter().map(|t| t.size_bytes).sum();
                        let total_music_bytes = alb_bytes.max(trk_bytes);
                        Some((
                            out.albums,
                            out.tracks,
                            total_music_bytes,
                            0,
                            0,
                            Vec::new(),
                            HashMap::new(),
                        ))
                    },
                )
            }
        };

        let (
            mut albums,
            mut tracks,
            total_music_bytes,
            hidden_junk_count,
            hidden_junk_bytes,
            junk_ids,
            pending_covers,
        ) = match scan_res {
            Ok(Some(data)) => data,
            Ok(None) => {
                // Preempted mid-background-scan so a foreground user action (Delete / Play / Browse)
                // acquires `io_lock` immediately without waiting 30-60s!
                let current_snap = if let Ok(mut snap) = self.inner.snapshot.lock() {
                    snap.scanning = false;
                    snap.clone()
                } else {
                    DapLibrarySnapshot::default()
                };
                self.emit_library_updated(&current_snap);
                return Ok(current_snap);
            }
            Err(err) => {
                if let Ok(mut snap) = self.inner.snapshot.lock() {
                    snap.scanning = false;
                }
                self.emit_status(DapStatusEvent {
                    connected: true,
                    scanning: false,
                    auto_detected: false,
                    device: Some(device.clone()),
                    available_devices,
                    message: format!("扫描 {} 失败: {err}", device.name),
                    usb_diagnostic,
                });
                return Err(err);
            }
        };

        repair_unknown_artists_from_filenames(&mut albums, &mut tracks);

        if let Ok(mut jmap) = self.inner.junk_object_ids.lock() {
            jmap.insert(device.device_id.clone(), junk_ids);
        }
        if let Ok(mut pmap) = self.inner.pending_wpd_covers.lock() {
            pmap.insert(device.device_id.clone(), pending_covers);
        }

        let sum_album_tracks: u32 = albums.iter().map(|a| a.track_count).sum();
        let total_tracks = (tracks.len() as u32).max(sum_album_tracks);

        let mut snapshot = DapLibrarySnapshot {
            device: Some(device.clone()),
            available_devices: available_devices.clone(),
            total_albums: albums.len() as u32,
            total_tracks,
            total_music_bytes,
            albums,
            tracks,
            scanned_at: Utc::now().timestamp(),
            scanning: false,
            enriching: false,
            enrich_done: 0,
            enrich_total: 0,
            hidden_junk_count,
            hidden_junk_bytes,
            from_cache: false,
            usb_diagnostic: usb_diagnostic.clone(),
        };
        hydrate_dap_snapshot_cover_thumbs(&mut snapshot);

        if let Ok(mut active) = self.inner.active_device_id.lock() {
            *active = Some(device.device_id.clone());
        }
        if let Ok(mut snap) = self.inner.snapshot.lock() {
            *snap = snapshot.clone();
        }

        let _ = self
            .inner
            .db
            .save_dap_snapshot_cache(&device.device_id, &snapshot);

        self.emit_library_updated(&snapshot);
        self.emit_status(DapStatusEvent {
            connected: true,
            scanning: false,
            auto_detected,
            device: Some(device.clone()),
            available_devices,
            message: usb_diagnostic
                .as_ref()
                .map(|d| d.title.clone())
                .unwrap_or_else(|| {
                    format!(
                        "已连接 {}：{} 张专辑 / {} 首曲目",
                        device.name, snapshot.total_albums, snapshot.total_tracks
                    )
                }),
            usb_diagnostic,
        });

        // Automatically spawn non-blocking background enrichment for missing covers/specs/bitrate.
        let _ = self.trigger_enrich(Some(&device.device_id), false);

        Ok(snapshot)
    }

    fn find_track_in_snapshot_or_scan(
        &self,
        device_id: &str,
        track_id: &str,
    ) -> AppResult<DapTrack> {
        if let Ok(snap) = self.inner.snapshot.lock() {
            if let Some(t) = snap.tracks.iter().find(|t| {
                track_matches_dap_query_id(t, track_id)
                    && (device_id.is_empty() || t.device_id == device_id)
            }) {
                return Ok(t.clone());
            }
        }
        let target_dev = if device_id.trim().is_empty() {
            None
        } else {
            Some(device_id)
        };
        let snap = self.scan_library(target_dev)?;
        snap.tracks
            .into_iter()
            .find(|t| track_matches_dap_query_id(t, track_id))
            .ok_or_else(|| AppError::NotFound(format!("找不到播放器曲目: {track_id}")))
    }

    fn choose_import_dest_dir(&self, base_local_dir: &Path, object_ids: &[String]) -> PathBuf {
        if let Ok(snap) = self.inner.snapshot.lock() {
            // If importing an entire album folder, import directly into base_local_dir so the
            // folder name becomes `<base_local_dir>/<album_folder_name>`.
            if object_ids.len() == 1 {
                if let Some(alb) = snap
                    .albums
                    .iter()
                    .find(|a| a.folder_object_id == object_ids[0])
                {
                    if let Ok(clean) = sanitize_dap_entry_name(&alb.folder_name) {
                        return base_local_dir.join(clean);
                    }
                }
            }
            // If importing tracks belonging to a known album, group under that album folder.
            if let Some(track) = snap
                .tracks
                .iter()
                .find(|t| object_ids.iter().any(|oid| oid == &t.object_id))
            {
                let folder_label = if !track.artist.is_empty() && !track.album_title.is_empty() {
                    format!("{} - {}", track.artist, track.album_title)
                } else if !track.album_title.is_empty() {
                    track.album_title.clone()
                } else {
                    "播放器导入".to_string()
                };
                if let Ok(clean) = sanitize_dap_entry_name(&folder_label) {
                    return base_local_dir.join(clean);
                }
            }
        }
        base_local_dir.join("播放器导入")
    }

    fn estimate_required_sync_bytes(
        &self,
        device: &DapDeviceInfo,
        target_rel_path: &str,
        files: &[SyncFileItem],
        overwrite_existing: bool,
    ) -> u64 {
        if overwrite_existing || device.transport != DapTransport::Filesystem {
            return files.iter().map(|f| f.size_bytes).sum();
        }
        let Ok(root) = device_root_path(device) else {
            return files.iter().map(|f| f.size_bytes).sum();
        };
        let mut dest_root = root;
        for seg in target_rel_path.split('/').filter(|s| !s.trim().is_empty()) {
            dest_root.push(seg);
        }
        let mut needed: u64 = 0;
        for item in files {
            let mut dest_file = dest_root.clone();
            for seg in item.rel_path.split('/').filter(|s| !s.trim().is_empty()) {
                dest_file.push(seg);
            }
            let same_existing = fs::metadata(&dest_file)
                .map(|m| m.is_file() && m.len() == item.size_bytes)
                .unwrap_or(false);
            if !same_existing {
                needed = needed.saturating_add(item.size_bytes);
            }
        }
        needed
    }

    fn resolve_sync_sources(
        &self,
        req: &DapSyncRequest,
    ) -> AppResult<(Vec<SyncFileItem>, String, String, String)> {
        // Priority 1: Local album ID
        if let Some(ref album_id) = req
            .local_album_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let album = self
                .inner
                .db
                .get_local_album(album_id)?
                .ok_or_else(|| AppError::NotFound(format!("本地专辑不存在: {album_id}")))?;
            let tracks = self.inner.db.get_album_tracks(album_id)?;
            let album_dir = PathBuf::from(&album.folder_path);

            let mut items = Vec::new();
            let mut seen_keys = HashSet::new();
            let mut dirs_to_check_companions = HashSet::new();

            if album_dir.is_dir() {
                dirs_to_check_companions.insert(album_dir.clone());
            }

            for t in &tracks {
                let p = PathBuf::from(&t.file_path);
                if p.is_file() {
                    if let Some(parent) = p.parent() {
                        dirs_to_check_companions.insert(parent.to_path_buf());
                    }
                    push_sync_item(&mut items, &mut seen_keys, &p, Some(&album_dir));
                }
                if let Some(ref cue) = t.cue_path {
                    let cp = PathBuf::from(cue);
                    if cp.is_file() {
                        push_sync_item(&mut items, &mut seen_keys, &cp, Some(&album_dir));
                    }
                }
            }

            // Collect companion `.cue`, `.lrc`, and cover images from the album folder(s).
            for dir in dirs_to_check_companions {
                if let Ok(rd) = fs::read_dir(&dir) {
                    for entry in rd.flatten() {
                        let p = entry.path();
                        if !p.is_file() {
                            continue;
                        }
                        if let Some(fname) = p.file_name().and_then(|n| n.to_str()) {
                            if is_dap_companion_filename(fname) {
                                push_sync_item(&mut items, &mut seen_keys, &p, Some(&album_dir));
                            }
                        }
                    }
                }
            }

            let default_sub = album_dir
                .file_name()
                .and_then(|n| n.to_str())
                .filter(|s| !s.trim().is_empty())
                .and_then(|s| sanitize_dap_entry_name(s).ok())
                .unwrap_or_else(|| {
                    sanitize_dap_entry_name(&format!("{} - {}", album.artist, album.title))
                        .unwrap_or_else(|_| "HiResDesk_Album".to_string())
                });
            let title = format!("{} - {}", album.artist, album.title);
            return Ok((items, default_sub, format!("album:{album_id}"), title));
        }

        // Priority 2: Specific local track IDs
        if let Some(track_ids) = req.local_track_ids.as_ref().filter(|v| !v.is_empty()) {
            let mut items = Vec::new();
            let mut seen_keys = HashSet::new();
            let mut album_ids = HashSet::new();
            let mut first_parent_dir: Option<PathBuf> = None;
            let mut first_title = String::new();

            for tid in track_ids {
                if let Some(t) = self.inner.db.get_local_track(tid)? {
                    album_ids.insert(t.album_id.clone());
                    if first_title.is_empty() {
                        first_title = t.title.clone();
                    }
                    let p = PathBuf::from(&t.file_path);
                    if p.is_file() {
                        if first_parent_dir.is_none() {
                            first_parent_dir = p.parent().map(PathBuf::from);
                        }
                        push_sync_item(&mut items, &mut seen_keys, &p, None);

                        // Companion matching-stem `.lrc`
                        let lrc_path = p.with_extension("lrc");
                        if lrc_path.is_file() {
                            push_sync_item(&mut items, &mut seen_keys, &lrc_path, None);
                        }
                    }
                    if let Some(ref cue) = t.cue_path {
                        let cp = PathBuf::from(cue);
                        if cp.is_file() {
                            push_sync_item(&mut items, &mut seen_keys, &cp, None);
                        }
                    }
                }
            }

            // Include cover image from the tracks' folder if all belong to one folder.
            if let Some(ref parent) = first_parent_dir {
                if let Ok(rd) = fs::read_dir(parent) {
                    for entry in rd.flatten() {
                        let p = entry.path();
                        if !p.is_file() {
                            continue;
                        }
                        if let Some(fname) = p.file_name().and_then(|n| n.to_str()) {
                            let lower = fname.to_ascii_lowercase();
                            let is_cover_stem = lower.starts_with("cover.")
                                || lower.starts_with("folder.")
                                || lower.starts_with("front.")
                                || lower.starts_with("album.");
                            if is_cover_stem && is_dap_companion_filename(fname) {
                                push_sync_item(&mut items, &mut seen_keys, &p, None);
                                break;
                            }
                        }
                    }
                }
            }

            let default_sub = if album_ids.len() == 1 {
                first_parent_dir
                    .as_deref()
                    .and_then(|d| d.file_name())
                    .and_then(|n| n.to_str())
                    .and_then(|s| sanitize_dap_entry_name(s).ok())
                    .unwrap_or_else(|| "HiResDesk Sync".to_string())
            } else {
                "HiResDesk Sync".to_string()
            };
            let title = if track_ids.len() == 1 && !first_title.is_empty() {
                first_title
            } else {
                format!("{} 首本地曲目", track_ids.len())
            };
            let source_key = if track_ids.len() == 1 {
                format!("track:{}", track_ids[0])
            } else {
                format!("tracks:{}", track_ids[0])
            };
            return Ok((items, default_sub, source_key, title));
        }

        // Priority 3: Completed download task ID (optionally supplemented by local_paths)
        if let Some(ref task_id) = req
            .download_task_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let task_opt = self.inner.db.get_task(task_id)?;
            let dir_from_task = task_opt
                .as_ref()
                .and_then(|t| t.output_dir.as_deref())
                .map(PathBuf::from)
                .filter(|p| p.is_dir());

            let dir = dir_from_task
                .or_else(|| {
                    req.local_paths
                        .as_ref()
                        .and_then(|v| v.first())
                        .map(PathBuf::from)
                        .filter(|p| p.is_dir())
                })
                .ok_or_else(|| {
                    AppError::NotFound(format!("下载任务 {task_id} 尚未生成可同步的输出目录"))
                })?;

            let items = collect_directory_sync_items(&dir);
            let default_sub = dir
                .file_name()
                .and_then(|n| n.to_str())
                .and_then(|s| sanitize_dap_entry_name(s).ok())
                .unwrap_or_else(|| "HiResDesk_Download".to_string());
            let title = task_opt
                .map(|t| format!("{} - {}", t.artist, t.album_title))
                .unwrap_or_else(|| default_sub.clone());

            return Ok((items, default_sub, format!("task:{task_id}"), title));
        }

        // Priority 4: Raw local file/directory paths
        if let Some(paths) = req.local_paths.as_ref().filter(|v| !v.is_empty()) {
            let mut items = Vec::new();
            let mut seen_keys = HashSet::new();
            let mut single_dir_name: Option<String> = None;

            for raw in paths {
                let p = PathBuf::from(raw.trim());
                if p.is_dir() {
                    if paths.len() == 1 {
                        single_dir_name = p
                            .file_name()
                            .and_then(|n| n.to_str())
                            .and_then(|s| sanitize_dap_entry_name(s).ok());
                    }
                    for item in collect_directory_sync_items(&p) {
                        let key = normalize_path_key(&item.src_path);
                        if seen_keys.insert(key) {
                            items.push(item);
                        }
                    }
                } else if p.is_file() {
                    push_sync_item(&mut items, &mut seen_keys, &p, None);
                    let lrc = p.with_extension("lrc");
                    if lrc.is_file() {
                        push_sync_item(&mut items, &mut seen_keys, &lrc, None);
                    }
                }
            }

            let default_sub = single_dir_name.unwrap_or_else(|| "HiResDesk Sync".to_string());
            return Ok((
                items,
                default_sub.clone(),
                format!("paths:{}", paths[0]),
                default_sub,
            ));
        }

        Err(AppError::InvalidInput(
            "同步请求缺少来源（localAlbumId / localTrackIds / downloadTaskId / localPaths）"
                .to_string(),
        ))
    }

    fn emit_status(&self, event: DapStatusEvent) {
        if let Ok(guard) = self.inner.app_handle.lock() {
            if let Some(ref app) = *guard {
                let _ = app.emit(DAP_STATUS_CHANGED_EVENT, &event);
            }
        }
    }

    fn emit_library_updated(&self, snapshot: &DapLibrarySnapshot) {
        if let Ok(guard) = self.inner.app_handle.lock() {
            if let Some(ref app) = *guard {
                let _ = app.emit(DAP_LIBRARY_UPDATED_EVENT, snapshot);
            }
        }
    }

    fn emit_sync_progress(&self, event: DapSyncProgressEvent) {
        if let Ok(guard) = self.inner.app_handle.lock() {
            if let Some(ref app) = *guard {
                let _ = app.emit(DAP_SYNC_PROGRESS_EVENT, &event);
            }
        }
    }

    fn emit_enrich_progress(&self, event: DapEnrichProgressEvent) {
        if let Ok(guard) = self.inner.app_handle.lock() {
            if let Some(ref app) = *guard {
                let _ = app.emit(DAP_ENRICH_PROGRESS_EVENT, &event);
            }
        }
    }

    fn emit_junk_progress(&self, event: DapJunkProgressEvent) {
        if let Ok(guard) = self.inner.app_handle.lock() {
            if let Some(ref app) = *guard {
                let _ = app.emit(DAP_JUNK_PROGRESS_EVENT, &event);
            }
        }
    }

    fn emit_cache_progress(&self, event: DapCacheProgressEvent) {
        if let Ok(guard) = self.inner.app_handle.lock() {
            if let Some(ref app) = *guard {
                let _ = app.emit(DAP_CACHE_PROGRESS_EVENT, &event);
            }
        }
    }

    fn emit_cover_updated(&self, event: &AlbumCoverUpdateResult) {
        if let Ok(guard) = self.inner.app_handle.lock() {
            if let Some(ref app) = *guard {
                let _ = app.emit(LIBRARY_COVER_UPDATED_EVENT, event);
            }
        }
    }
}

// ============================================================================
// Pure Utility & Classification Helpers (Shared by WPD, Filesystem, and Tests)
// ============================================================================

/// Returns `true` for macOS AppleDouble resource forks (`._*`) and common OS hidden junk files/folders.
pub fn is_appledouble_or_hidden_junk(file_name: &str) -> bool {
    let trimmed = file_name.trim();
    if trimmed.is_empty() {
        return false;
    }
    if trimmed.starts_with("._") {
        return true;
    }
    let lower = trimmed.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        ".ds_store"
            | "thumbs.db"
            | "desktop.ini"
            | "__macosx"
            | ".spotlight-v100"
            | ".trashes"
            | ".fseventsd"
            | ".temporaryitems"
    )
}

pub fn is_dap_cover_image_filename(name: &str) -> bool {
    if is_appledouble_or_hidden_junk(name) {
        return false;
    }
    Path::new(name)
        .extension()
        .and_then(|e| e.to_str())
        .map(|ext| {
            let lower = ext.to_ascii_lowercase();
            DAP_COVER_EXTENSIONS.contains(&lower.as_str())
        })
        .unwrap_or(false)
}

pub fn is_dap_cover_subdir(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    DAP_COVER_SUBDIRS.contains(&lower.as_str())
}

/// Priority score for selecting the best cover image (lower is higher priority).
pub fn cover_filename_priority(file_name: &str, in_subdir: bool) -> u8 {
    let stem = Path::new(file_name)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let base = match stem.as_str() {
        "cover" => 0,
        "folder" => 1,
        "front" => 2,
        "album" => 3,
        "artwork" => 4,
        s if s.contains("cover") || s.contains("front") => 5,
        _ => 6,
    };
    if in_subdir {
        base + 10
    } else {
        base
    }
}

pub fn normalize_cover_ext_and_mime(ext: &str) -> AppResult<(&'static str, &'static str)> {
    match ext.trim().trim_start_matches('.').to_ascii_lowercase().as_str() {
        "jpg" | "jpeg" => Ok(("jpg", "image/jpeg")),
        "png" => Ok(("png", "image/png")),
        "webp" => Ok(("webp", "image/webp")),
        other => Err(AppError::InvalidInput(format!(
            "不支持的封面图片格式 '{other}'，仅支持 jpg / png / webp"
        ))),
    }
}

fn is_transient_cache_temp_file(file_name: &str) -> bool {
    file_name.starts_with(".hrd_")
        || file_name.ends_with(".tmp")
        || file_name.starts_with("edit_")
        || file_name.starts_with("move_")
        || file_name.starts_with("cov_")
        || file_name.starts_with("covemb_")
}

fn is_valid_dap_cache_hit(cache_path: &Path, expected_size: u64) -> bool {
    fs::metadata(cache_path)
        .map(|m| {
            m.is_file()
                && m.len() > 0
                && (expected_size == 0 || m.len() == expected_size)
        })
        .unwrap_or(false)
}

fn touch_file_mtime(path: &Path) {
    if let Ok(file) = OpenOptions::new().write(true).open(path) {
        let _ = file.set_modified(SystemTime::now());
    }
}

fn parse_dap_pending_device_id(file_path: &str) -> Option<&str> {
    let rest = file_path.strip_prefix(DAP_PENDING_PREFIX)?;
    let (dev, _) = rest.split_once('/')?;
    if dev.is_empty() {
        None
    } else {
        Some(dev)
    }
}

fn sort_dap_tracks(tracks: &mut [DapTrack]) {
    tracks.sort_by(|a, b| {
        a.disc_no
            .cmp(&b.disc_no)
            .then_with(|| a.track_no.cmp(&b.track_no))
            .then_with(|| {
                a.file_name
                    .to_ascii_lowercase()
                    .cmp(&b.file_name.to_ascii_lowercase())
            })
    });
}

/// Compute count and total byte size of cached DAP track files inside `cache_dir`.
pub fn compute_dap_cache_stats(cache_dir: &Path) -> AppResult<DapCacheStats> {
    if !cache_dir.is_dir() {
        return Ok(DapCacheStats {
            files_count: 0,
            total_bytes: 0,
        });
    }
    let mut files_count: u32 = 0;
    let mut total_bytes: u64 = 0;
    let rd = fs::read_dir(cache_dir)?;
    for entry in rd.flatten() {
        let p = entry.path();
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let Some(fname) = p.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if is_transient_cache_temp_file(fname) {
            continue;
        }
        files_count = files_count.saturating_add(1);
        total_bytes = total_bytes.saturating_add(meta.len());
    }
    Ok(DapCacheStats {
        files_count,
        total_bytes,
    })
}

/// Prune least-recently-modified/accessed files in `cache_dir` until total cached bytes <= 2 GiB,
/// avoiding deleting any path listed in `protected_paths`.
pub fn ensure_dap_cache_budget(
    cache_dir: &Path,
    protected_paths: &[&Path],
) -> AppResult<DapCacheStats> {
    ensure_dap_cache_budget_with_limit(cache_dir, DAP_CACHE_MAX_BYTES, protected_paths)
}

/// Prune least-recently-modified/accessed files in `cache_dir` until total size <= `max_bytes`,
/// skipping any path in `protected_paths` (such as the currently playing track).
pub fn ensure_dap_cache_budget_with_limit(
    cache_dir: &Path,
    max_bytes: u64,
    protected_paths: &[&Path],
) -> AppResult<DapCacheStats> {
    if !cache_dir.is_dir() {
        return Ok(DapCacheStats {
            files_count: 0,
            total_bytes: 0,
        });
    }

    let protected_keys: HashSet<String> = protected_paths
        .iter()
        .map(|p| normalize_path_key(p))
        .collect();

    struct CacheEntry {
        path: PathBuf,
        key: String,
        size: u64,
        last_used: SystemTime,
    }

    let mut entries: Vec<CacheEntry> = Vec::new();
    let mut total_bytes: u64 = 0;

    for item in fs::read_dir(cache_dir)?.flatten() {
        let path = item.path();
        let Ok(meta) = item.metadata() else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let Some(fname) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if is_transient_cache_temp_file(fname) {
            continue;
        }
        let size = meta.len();
        let last_used = meta
            .modified()
            .ok()
            .or_else(|| meta.accessed().ok())
            .unwrap_or(UNIX_EPOCH);
        total_bytes = total_bytes.saturating_add(size);
        entries.push(CacheEntry {
            key: normalize_path_key(&path),
            path,
            size,
            last_used,
        });
    }

    let mut files_count = entries.len() as u32;
    if total_bytes <= max_bytes {
        return Ok(DapCacheStats {
            files_count,
            total_bytes,
        });
    }

    // Oldest (least recently used) first.
    entries.sort_by(|a, b| a.last_used.cmp(&b.last_used).then_with(|| a.key.cmp(&b.key)));

    for entry in entries {
        if total_bytes <= max_bytes {
            break;
        }
        if protected_keys.contains(&entry.key) {
            continue;
        }
        if fs::remove_file(&entry.path).is_ok() {
            total_bytes = total_bytes.saturating_sub(entry.size);
            files_count = files_count.saturating_sub(1);
        }
    }

    Ok(DapCacheStats {
        files_count,
        total_bytes,
    })
}

pub fn is_dap_audio_filename(name: &str) -> bool {
    if is_appledouble_or_hidden_junk(name) {
        return false;
    }
    Path::new(name)
        .extension()
        .and_then(|e| e.to_str())
        .map(|ext| {
            let lower = ext.to_ascii_lowercase();
            DAP_AUDIO_EXTENSIONS.contains(&lower.as_str())
        })
        .unwrap_or(false)
}

pub fn is_dap_companion_filename(name: &str) -> bool {
    if is_appledouble_or_hidden_junk(name) {
        return false;
    }
    Path::new(name)
        .extension()
        .and_then(|e| e.to_str())
        .map(|ext| {
            let lower = ext.to_ascii_lowercase();
            DAP_COMPANION_EXTENSIONS.contains(&lower.as_str())
        })
        .unwrap_or(false)
}

pub fn is_skipped_android_dir(dir_name: &str) -> bool {
    let trimmed = dir_name.trim();
    if trimmed.is_empty() || trimmed.starts_with('.') {
        return true;
    }
    let lower = trimmed.to_ascii_lowercase();
    SKIPPED_ANDROID_DIRS.contains(&lower.as_str())
}

/// Returns `true` if `text` contains a known Hi-Res portable DAP brand or model identifier.
pub fn contains_portable_dap_hint(text: &str) -> bool {
    if text.contains("飞傲")
        || text.contains("山灵")
        || text.contains("海贝")
        || text.contains("艾巴索")
        || text.contains("凯音")
        || text.contains("乐彼")
        || text.contains("乐图")
    {
        return true;
    }
    let lower = text.to_ascii_lowercase();
    const SUBSTRINGS: &[&str] = &[
        // FiiO
        "fiio",
        "vid_2972",
        "khaje",
        // Sony Walkman
        "walkman",
        "nw-zx",
        "nw-wm",
        "nw-a",
        "nw-e",
        // Shanling
        "shanling",
        // HiBy
        "hiby",
        // iBasso
        "ibasso",
        "dx160",
        "dx170",
        "dx180",
        "dx240",
        "dx260",
        "dx320",
        "dx340",
        // Astell&Kern
        "astell",
        "iriver",
        "sp2000",
        "sp3000",
        "sr25",
        "sr35",
        "se180",
        "se300",
        // Cayin
        "cayin",
        // Lotoo
        "lotoo",
        // Hidizs
        "hidizs",
        "ap80",
        // xDuoo
        "xduoo",
        // Colorfly
        "colorfly",
        // Questyle
        "questyle",
        // Moondrop
        "moondrop",
        "miad01",
        // ONIX
        "onix",
        // Cowon
        "cowon",
        "plenue",
    ];
    if SUBSTRINGS.iter().any(|kw| lower.contains(kw)) {
        return true;
    }

    const WORD_TOKENS: &[&str] = &[
        // FiiO
        "m21", "jm21", "m11", "m15", "m17", "m23", // HiBy
        "r3", "r4", "r5", "r6", "r8", "rs2", "rs6", "rs8", // Astell&Kern
        "kann", // Cayin
        "n3", "n6", "n7", "n8", // Luxury & Precision
        "lp6", "p6", // Lotoo
        "paw",
    ];
    WORD_TOKENS
        .iter()
        .any(|tok| contains_word_token(&lower, tok))
}

/// Determine whether a WPD/USB/FS device matches a universal Hi-Res portable DAP (FiiO, Sony
/// Walkman, Shanling, HiBy, iBasso, Astell&Kern, Cayin, Lotoo, etc.) or the user's preferred ID.
pub fn is_portable_dap_match(
    device_or_pnp_id: &str,
    name: &str,
    model: &str,
    desc: &str,
    manufacturer: &str,
    preferred_id: Option<&str>,
) -> bool {
    if let Some(pref) = preferred_id.map(str::trim).filter(|s| !s.is_empty()) {
        if device_or_pnp_id.eq_ignore_ascii_case(pref) {
            return true;
        }
    }

    let combined = format!("{device_or_pnp_id} {name} {model} {desc} {manufacturer}");
    contains_portable_dap_hint(&combined)
}

/// Backward-compatible alias backed by `is_portable_dap_match`.
pub fn is_fiio_device_match(
    device_or_pnp_id: &str,
    name: &str,
    model: &str,
    desc: &str,
    manufacturer: &str,
    preferred_id: Option<&str>,
) -> bool {
    is_portable_dap_match(
        device_or_pnp_id,
        name,
        model,
        desc,
        manufacturer,
        preferred_id,
    )
}

/// Parse audio spec hints `(sample_rate_hz, bit_depth)` from folder/album text such as
/// `[KK 24-96]`, `[24-192]`, `[24_96]`, `[16-44.1]`, `24bit/96kHz`, `24bit 192kHz`,
/// `16bit-44.1kHz`, `DSD64`, `DSD128`, `DSD256`, `DSD512`.
pub fn parse_spec_hint_from_text(text: &str) -> Option<(u32, u16)> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }

    if let Some(caps) = DSD_SPEC_HINT_RE
        .as_ref()
        .and_then(|re| re.captures(trimmed))
    {
        let tier = caps.get(1).map(|m| m.as_str()).unwrap_or("");
        let sr = match tier {
            "64" => 2_822_400,
            "128" => 5_644_800,
            "256" => 11_289_600,
            "512" => 22_579_200,
            _ => 0,
        };
        if sr > 0 {
            return Some((sr, 1));
        }
    }

    if let Some(caps) = EXPLICIT_BIT_KHZ_RE
        .as_ref()
        .and_then(|re| re.captures(trimmed))
    {
        let bd: u16 = caps.get(1)?.as_str().parse().ok()?;
        let sr = parse_standard_khz_token(caps.get(2)?.as_str())?;
        return Some((sr, bd));
    }

    if let Some(caps) = REVERSED_KHZ_BIT_RE
        .as_ref()
        .and_then(|re| re.captures(trimmed))
    {
        let sr = parse_standard_khz_token(caps.get(1)?.as_str())?;
        let bd: u16 = caps.get(2)?.as_str().parse().ok()?;
        return Some((sr, bd));
    }

    if let Some(caps) = SHORTHAND_BIT_KHZ_RE
        .as_ref()
        .and_then(|re| re.captures(trimmed))
    {
        let bd: u16 = caps.get(1)?.as_str().parse().ok()?;
        let sr = parse_standard_khz_token(caps.get(2)?.as_str())?;
        return Some((sr, bd));
    }

    None
}

fn parse_standard_khz_token(tok: &str) -> Option<u32> {
    match tok.trim() {
        "44" | "44.1" => Some(44_100),
        "48" => Some(48_000),
        "88" | "88.2" => Some(88_200),
        "96" => Some(96_000),
        "176" | "176.4" => Some(176_400),
        "192" => Some(192_000),
        "352" | "352.8" => Some(352_800),
        "384" => Some(384_000),
        "705.6" => Some(705_600),
        "768" => Some(768_000),
        _ => None,
    }
}

/// Run `parse_spec_hint_from_text` across a track's filename, immediate folder name, full relative
/// path (catching parent release folders like `[KK 24-96]NineOne/NARCHIVE [E] 2024/...`), album,
/// and artist metadata.
pub fn parse_spec_hint_for_track(
    relative_path: &str,
    folder_name: &str,
    artist: &str,
    album: &str,
    file_name: &str,
) -> Option<(u32, u16)> {
    for candidate in [file_name, folder_name, relative_path, album, artist] {
        if let Some(spec) = parse_spec_hint_from_text(candidate) {
            return Some(spec);
        }
    }
    None
}

/// Deterministically estimate `(sample_rate, bit_depth, bitrate_kbps, duration_secs)` for an
/// unprobed DAP track purely from its format, file size, and available spec hints (zero MTP I/O).
pub fn estimate_unprobed_track_bitrate_and_duration(
    format: &str,
    size_bytes: u64,
    sample_rate: u32,
    bit_depth: u16,
    channels: u16,
    duration_secs: f64,
) -> (u32, u16, u32, f64) {
    if size_bytes == 0 {
        return (sample_rate, bit_depth, 0, duration_secs);
    }

    if duration_secs > 0.0 {
        let br = (((size_bytes as f64) * 8.0) / duration_secs / 1000.0).round() as u32;
        return (sample_rate, bit_depth, br, duration_secs);
    }

    let ch = channels.max(2) as u64;
    let fmt = format.trim().to_ascii_uppercase();

    if fmt == "DSF" || fmt == "DFF" || fmt.starts_with("DSD") {
        let sr = if sample_rate > 0 {
            sample_rate
        } else {
            2_822_400
        };
        let bd = if bit_depth > 0 { bit_depth } else { 1 };
        let br = (((sr as f64) * (ch as f64)) / 1000.0).round() as u32;
        let dur = if br > 0 {
            ((size_bytes as f64) * 8.0) / ((br as f64) * 1000.0)
        } else {
            0.0
        };
        return (sr, bd, br, dur);
    }

    if fmt == "WAV" || fmt == "AIFF" || fmt == "AIF" {
        let sr = if sample_rate > 0 { sample_rate } else { 44_100 };
        let bd = if bit_depth > 0 { bit_depth } else { 16 };
        let br = (((sr as u64) * (bd.max(16) as u64) * ch) / 1000) as u32;
        let dur = if br > 0 {
            ((size_bytes.saturating_sub(44) as f64) * 8.0) / ((br as f64) * 1000.0)
        } else {
            0.0
        };
        return (sr, bd, br, dur);
    }

    if matches!(fmt.as_str(), "FLAC" | "ALAC" | "APE" | "WV") {
        if sample_rate > 0 && bit_depth > 0 {
            let br = (((sample_rate as f64) * (bit_depth as f64) * (ch as f64) * 58.0) / 100_000.0)
                .round() as u32;
            let dur = if br > 0 {
                ((size_bytes as f64) * 8.0) / ((br as f64) * 1000.0)
            } else {
                0.0
            };
            return (sample_rate, bit_depth, br, dur);
        }
        let baseline_br = 920u32;
        let dur = ((size_bytes as f64) * 8.0) / ((baseline_br as f64) * 1000.0);
        return (sample_rate, bit_depth, baseline_br, dur);
    }

    if matches!(fmt.as_str(), "MP3" | "AAC" | "M4A" | "OGG" | "OPUS") {
        let fallback_br = if fmt == "MP3" { 320u32 } else { 256u32 };
        let dur = ((size_bytes as f64) * 8.0) / ((fallback_br as f64) * 1000.0);
        return (sample_rate, bit_depth, fallback_br, dur);
    }

    (sample_rate, bit_depth, 0, duration_secs)
}

/// Average non-zero track bitrate (`kbps`) across an album's tracks.
pub fn compute_album_avg_bitrate(tracks: &[DapTrack]) -> u32 {
    let mut sum: u64 = 0;
    let mut count: u64 = 0;
    for t in tracks {
        if t.bitrate_kbps > 0 {
            sum = sum.saturating_add(t.bitrate_kbps as u64);
            count += 1;
        }
    }
    if count == 0 {
        0
    } else {
        (sum / count) as u32
    }
}

/// Deterministic SQLite cache key for `dap_track_meta_cache` resilient across USB reconnects.
pub fn dap_track_meta_cache_key(
    device_id: &str,
    relative_path: &str,
    size_bytes: u64,
    modified_at: i64,
) -> String {
    stable_dap_id(&format!(
        "{device_id}|{}|{size_bytes}|{modified_at}",
        relative_path.to_ascii_lowercase()
    ))
}

fn read_local_file_prefix(path: &Path, max_bytes: usize) -> AppResult<Vec<u8>> {
    let mut f = File::open(path)?;
    let file_len = f.metadata().map(|m| m.len() as usize).unwrap_or(max_bytes);
    let cap = file_len.min(max_bytes);
    let mut buf = vec![0u8; cap];
    let mut total = 0usize;
    while total < cap {
        let n = f.read(&mut buf[total..])?;
        if n == 0 {
            break;
        }
        total += n;
    }
    buf.truncate(total);
    Ok(buf)
}

fn contains_word_token(haystack_lower: &str, token: &str) -> bool {
    let bytes = haystack_lower.as_bytes();
    let tlen = token.len();
    let mut start = 0;
    while let Some(pos) = haystack_lower[start..].find(token) {
        let idx = start + pos;
        let left_ok = idx == 0 || !bytes[idx - 1].is_ascii_alphanumeric();
        let right_idx = idx + tlen;
        let right_ok = right_idx >= bytes.len() || !bytes[right_idx].is_ascii_alphanumeric();
        if left_ok && right_ok {
            return true;
        }
        start = idx + tlen;
    }
    false
}

/// Infer `(artist, album_title, format_hint)` from folder names such as
/// `"Miles Davis - Kind of Blue [FLAC 24bit-192kHz]"` or `"陈奕迅 - H3M [DSD64]"`.
pub fn infer_folder_metadata(folder_name: &str) -> (Option<String>, String, Option<String>) {
    let trimmed = folder_name.trim();
    if trimmed.is_empty() {
        return (None, "Unknown Album".to_string(), None);
    }

    let (head, format_hint) = if let (Some(open), Some(close)) = (trimmed.rfind('['), trimmed.rfind(']')) {
        if close > open {
            let hint = trimmed[open + 1..close].trim();
            let before = trimmed[..open].trim();
            if !before.is_empty() && !hint.is_empty() {
                (before, Some(hint.to_string()))
            } else {
                (trimmed, None)
            }
        } else {
            (trimmed, None)
        }
    } else {
        (trimmed, None)
    };

    if let Some((left, right)) = head.split_once(" - ") {
        let artist = left.trim();
        let album = right.trim();
        if !artist.is_empty() && !album.is_empty() {
            return (Some(artist.to_string()), album.to_string(), format_hint);
        }
    }

    (None, head.to_string(), format_hint)
}

/// Extract `(artist, title)` from DAP filenames such as
/// `"_Taylor Swift-Dancing With Our Hands Tied.dsf"` using `diff_sync::parse_leading_underscore_artist_title`.
pub fn infer_filename_artist_title(file_name: &str) -> Option<(String, String)> {
    let stem = Path::new(file_name)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(file_name)
        .trim();
    diff_sync::parse_leading_underscore_artist_title(stem)
}

fn is_unknown_dap_artist(artist: &str) -> bool {
    let lower = artist.trim().to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "" | "unknown" | "unknown artist" | "未知艺术家" | "未知歌手" | "未知艺人"
    )
}

fn repair_unknown_artists_from_filenames(albums: &mut [DapAlbum], tracks: &mut [DapTrack]) {
    let mut album_artists: HashMap<String, HashMap<String, usize>> = HashMap::new();

    for track in tracks.iter_mut() {
        if is_unknown_dap_artist(&track.artist) {
            if let Some((parsed_artist, parsed_title)) =
                infer_filename_artist_title(&track.file_name)
            {
                track.artist = parsed_artist;
                let stem = Path::new(&track.file_name)
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or(&track.file_name)
                    .trim();
                if track.title.trim().is_empty()
                    || track.title.trim().starts_with('_')
                    || track.title.trim() == stem
                {
                    track.title = parsed_title;
                }
            }
        }

        if !is_unknown_dap_artist(&track.artist) {
            *album_artists
                .entry(track.album_id.clone())
                .or_default()
                .entry(track.artist.clone())
                .or_insert(0) += 1;
        }
    }

    for album in albums.iter_mut() {
        if is_unknown_dap_artist(&album.artist) {
            if let Some(counts) = album_artists.get(&album.id) {
                if let Some((dominant_artist, _)) = counts
                    .iter()
                    .max_by(|(a_name, a_cnt), (b_name, b_cnt)| {
                        a_cnt.cmp(b_cnt).then_with(|| b_name.cmp(a_name))
                    })
                {
                    album.artist = dominant_artist.clone();
                }
            }
        }
    }
}

/// Infer `(track_no, title, upper_format)` from filenames such as
/// `"01 - So What.flac"`, `"02. 富士山下.dsf"`, `"1-03 Track Name.wav"`, or
/// `"_Taylor Swift-Dancing With Our Hands Tied.dsf"`.
pub fn infer_filename_metadata(file_name: &str) -> (Option<u32>, String, String) {
    let path = Path::new(file_name);
    let ext_upper = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_uppercase())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "AUDIO".to_string());

    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(file_name)
        .trim();

    let mut extracted_track_no: Option<u32> = None;
    let mut fallback_title: Option<String> = None;

    // Handle `1-02 Title` disc-track prefix
    if let Some((disc_part, rest)) = stem.split_once('-') {
        if disc_part.len() <= 2 && disc_part.chars().all(|c| c.is_ascii_digit()) {
            let digits_len = rest.bytes().take_while(|b| b.is_ascii_digit()).count();
            if digits_len > 0 && digits_len <= 3 {
                if let Ok(num) = rest[..digits_len].parse::<u32>() {
                    let title = rest[digits_len..].trim_start_matches(['.', '-', '_', ' ']);
                    if !title.is_empty() {
                        extracted_track_no = Some(num);
                        fallback_title = Some(title.to_string());
                    }
                }
            }
        }
    }

    // Standard `01 - Title`, `01. Title`, `01_Title`, `01 Title`
    if extracted_track_no.is_none() {
        let digits_len = stem.bytes().take_while(|b| b.is_ascii_digit()).count();
        if digits_len > 0 && digits_len <= 3 {
            if let Ok(num) = stem[..digits_len].parse::<u32>() {
                extracted_track_no = Some(num);
                let rest = stem[digits_len..].trim_start_matches(['.', '-', '_', ' ']);
                if !rest.is_empty() {
                    fallback_title = Some(rest.to_string());
                } else {
                    fallback_title = Some(stem.to_string());
                }
            }
        }
    }

    if let Some((_, parsed_title)) = diff_sync::parse_leading_underscore_artist_title(stem) {
        return (extracted_track_no, parsed_title, ext_upper);
    }

    (
        extracted_track_no,
        fallback_title.unwrap_or_else(|| stem.to_string()),
        ext_upper,
    )
}

pub fn format_badge_from_tracks(
    tracks: &[DapTrack],
    folder_format_hint: Option<&str>,
) -> (String, u32, u16) {
    let mut sample_rate = tracks.iter().map(|t| t.sample_rate).max().unwrap_or(0);
    let mut bit_depth = tracks.iter().map(|t| t.bit_depth).max().unwrap_or(0);
    let rep_format = tracks
        .first()
        .map(|t| t.format.as_str())
        .unwrap_or("AUDIO");

    if sample_rate == 0 && bit_depth == 0 {
        if let Some((hsr, hbd)) = folder_format_hint.and_then(parse_spec_hint_from_text) {
            sample_rate = hsr;
            bit_depth = hbd;
        }
    }

    let badge = if sample_rate > 0 || bit_depth > 0 {
        build_album_format_badge(rep_format, sample_rate, bit_depth)
    } else if let Some(hint) = folder_format_hint.filter(|h| !h.trim().is_empty()) {
        hint.trim().to_string()
    } else {
        let upper = rep_format.trim().to_ascii_uppercase();
        if upper == "DSF" || upper == "DFF" {
            "DSD".to_string()
        } else if upper.is_empty() {
            "AUDIO".to_string()
        } else {
            upper
        }
    };

    (badge, sample_rate, bit_depth)
}

/// Prefer explicit request storage -> saved setting storage -> writable `SdCard` (largest) ->
/// writable `CustomFolder` -> writable `Internal`.
pub fn select_target_storage<'a>(
    device: &'a DapDeviceInfo,
    req_storage_id: Option<&str>,
    settings_storage_id: Option<&str>,
) -> AppResult<&'a DapStorageInfo> {
    if device.storages.is_empty() {
        return Err(AppError::NotFound(format!(
            "设备 {} 未挂载可用存储卷（请确认播放器已解锁并选择「文件传输/MTP」模式）",
            device.name
        )));
    }

    if let Some(req_id) = req_storage_id.map(str::trim).filter(|s| !s.is_empty()) {
        let found = device
            .storages
            .iter()
            .find(|s| s.storage_id == req_id)
            .ok_or_else(|| AppError::NotFound(format!("未找到指定存储卷: {req_id}")))?;
        if found.read_only {
            return Err(AppError::InvalidInput(format!(
                "目标存储卷 '{}' 为只读模式，无法写入",
                found.name
            )));
        }
        return Ok(found);
    }

    if let Some(pref_id) = settings_storage_id.map(str::trim).filter(|s| !s.is_empty()) {
        if let Some(found) = device
            .storages
            .iter()
            .find(|s| s.storage_id == pref_id && !s.read_only)
        {
            return Ok(found);
        }
    }

    // Prefer writable SdCard with largest total capacity, then CustomFolder, then Internal.
    for kind in [
        DapStorageKind::SdCard,
        DapStorageKind::CustomFolder,
        DapStorageKind::Internal,
    ] {
        if let Some(best) = device
            .storages
            .iter()
            .filter(|s| !s.read_only && s.kind == kind)
            .max_by_key(|s| s.total_bytes)
        {
            return Ok(best);
        }
    }

    Err(AppError::InvalidInput(format!(
        "设备 {} 的所有存储卷均为只读模式",
        device.name
    )))
}

pub fn sanitize_dap_entry_name(name: &str) -> AppResult<String> {
    let trimmed = name.trim();
    if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
        return Err(AppError::InvalidInput("文件或目录名不能为空或为保留目录".to_string()));
    }
    if trimmed.contains('/') || trimmed.contains('\\') || trimmed.contains('\0') {
        return Err(AppError::InvalidInput(format!(
            "名称中不允许包含路径分隔符: {trimmed}"
        )));
    }

    let mut out = String::with_capacity(trimmed.len());
    for ch in trimmed.chars() {
        match ch {
            ':' => out.push_str(" - "),
            '*' | '?' | '"' | '<' | '>' | '|' => out.push('_'),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    let cleaned = out.trim().trim_end_matches('.').trim().to_string();
    if cleaned.is_empty() || cleaned == "." || cleaned == ".." {
        return Err(AppError::InvalidInput("清理后的文件名为空".to_string()));
    }
    Ok(cleaned)
}

pub fn validate_new_file_name(current_name: &str, requested: &str) -> AppResult<String> {
    let mut clean = sanitize_dap_entry_name(requested)?;
    let has_req_ext = Path::new(&clean)
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| !e.is_empty());
    if !has_req_ext {
        if let Some(orig_ext) = Path::new(current_name)
            .extension()
            .and_then(|e| e.to_str())
            .filter(|e| !e.is_empty())
        {
            clean.push('.');
            clean.push_str(orig_ext);
        }
    }
    Ok(clean)
}

pub fn stable_dap_id(input: &str) -> String {
    let mut hasher = Md5::new();
    hasher.update(input.as_bytes());
    hex::encode(hasher.finalize())
}

pub fn rel_path_is_equal_or_under(candidate_rel: &str, dir_prefix_rel: &str) -> bool {
    let cand = candidate_rel.trim().trim_matches('/');
    let pref = dir_prefix_rel.trim().trim_matches('/');
    if cand.is_empty() || pref.is_empty() {
        return false;
    }
    if cand.eq_ignore_ascii_case(pref) {
        return true;
    }
    cand.len() > pref.len()
        && cand.as_bytes().get(pref.len()) == Some(&b'/')
        && cand[..pref.len()].eq_ignore_ascii_case(pref)
}

fn normalize_path_key(path: &Path) -> String {
    let canonical = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let s = canonical.to_string_lossy();
    let stripped = s.strip_prefix(r"\\?\").unwrap_or(&s);
    let mut normalized = stripped.replace('\\', "/");
    if normalized.len() > 1 && !(normalized.len() == 3 && normalized.ends_with(":/")) {
        while normalized.ends_with('/') && normalized.len() > 1 {
            normalized.pop();
        }
    }
    if cfg!(target_os = "windows") {
        normalized.to_ascii_lowercase()
    } else {
        normalized
    }
}

fn lexical_path_key(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let stripped = trimmed.strip_prefix(r"\\?\").unwrap_or(trimmed);
    let mut normalized = stripped.replace('\\', "/");
    if normalized.len() > 1 && !(normalized.len() == 3 && normalized.ends_with(":/")) {
        while normalized.ends_with('/') && normalized.len() > 1 {
            normalized.pop();
        }
    }
    if cfg!(target_os = "windows") {
        normalized.to_ascii_lowercase()
    } else {
        normalized
    }
}

fn device_root_path(device: &DapDeviceInfo) -> AppResult<PathBuf> {
    let hint = device
        .root_path_hint
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            AppError::Internal(format!("文件系统设备 {} 缺少根目录路径", device.name))
        })?;
    Ok(PathBuf::from(hint))
}

fn join_clean_relative_path(root_dir: &str, subfolder: &str) -> AppResult<String> {
    let mut parts = Vec::new();
    for raw in [root_dir, subfolder] {
        for seg in raw.replace('\\', "/").split('/') {
            let trimmed = seg.trim();
            if trimmed.is_empty() {
                continue;
            }
            parts.push(sanitize_dap_entry_name(trimmed)?);
        }
    }
    Ok(parts.join("/"))
}

fn push_sync_item(
    items: &mut Vec<SyncFileItem>,
    seen_keys: &mut HashSet<String>,
    file_path: &Path,
    base_dir: Option<&Path>,
) {
    let key = normalize_path_key(file_path);
    if !seen_keys.insert(key) {
        return;
    }
    let Ok(meta) = fs::metadata(file_path) else {
        return;
    };
    if !meta.is_file() {
        return;
    }
    let rel = base_dir
        .and_then(|b| file_path.strip_prefix(b).ok())
        .map(|r| r.to_string_lossy().replace('\\', "/"))
        .unwrap_or_else(|| {
            file_path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("track")
                .to_string()
        });
    items.push(SyncFileItem {
        src_path: file_path.to_path_buf(),
        rel_path: rel,
        size_bytes: meta.len(),
    });
}

fn collect_directory_sync_items(dir: &Path) -> Vec<SyncFileItem> {
    let mut items = Vec::new();
    let mut seen_keys = HashSet::new();
    for entry in WalkDir::new(dir).follow_links(false).into_iter().flatten() {
        let p = entry.path();
        if !entry.file_type().is_file() {
            continue;
        }
        let Some(fname) = p.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if is_dap_audio_filename(fname) || is_dap_companion_filename(fname) {
            push_sync_item(&mut items, &mut seen_keys, p, Some(dir));
        }
    }
    items.sort_by(|a, b| a.rel_path.to_ascii_lowercase().cmp(&b.rel_path.to_ascii_lowercase()));
    items
}

fn track_matches_dap_query_id(t: &DapTrack, query_id: &str) -> bool {
    t.id == query_id
        || t.object_id == query_id
        || format!("{}::{}", t.device_id, t.object_id) == query_id
}

fn normalize_favorite_match_token(raw: &str) -> String {
    raw.trim()
        .chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

fn build_local_track_portable_rel(track: &LocalTrack, album_folder: Option<&str>) -> String {
    let file_path = Path::new(&track.file_path);
    let file_name = file_path
        .file_name()
        .and_then(|n| n.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("");
    let folder_leaf = album_folder
        .and_then(|fp| Path::new(fp).file_name().and_then(|n| n.to_str()))
        .or_else(|| {
            file_path
                .parent()
                .and_then(|p| p.file_name())
                .and_then(|n| n.to_str())
        })
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let combined = match (folder_leaf, file_name.is_empty()) {
        (Some(dir), false) => format!("{dir}/{file_name}"),
        (None, false) => file_name.to_string(),
        _ => String::new(),
    };
    lan_backend::sanitize_exfat_rel_path(&combined)
}

fn hydrate_dap_snapshot_cover_thumbs(snapshot: &mut DapLibrarySnapshot) {
    for album in &mut snapshot.albums {
        album.cover_thumb_path = crate::artwork::thumb_cache::resolve_fast_or_warm_thumb_320(
            album.cover_path.as_deref(),
        );
    }
}

fn dap_track_to_local_track(
    track: &DapTrack,
    playable_path: &str,
    cover_path: Option<String>,
) -> LocalTrack {
    let cover_thumb_path =
        crate::artwork::thumb_cache::resolve_fast_or_warm_thumb_320(cover_path.as_deref());
    LocalTrack {
        id: format!("dap::{}", track.id),
        album_id: format!("dap::{}", track.album_id),
        disc_no: track.disc_no,
        track_no: track.track_no,
        title: track.title.clone(),
        artist: track.artist.clone(),
        file_path: playable_path.to_string(),
        cue_path: None,
        start_secs: 0.0,
        end_secs: None,
        duration_secs: track.duration_secs,
        format: track.format.clone(),
        sample_rate: track.sample_rate,
        bit_depth: track.bit_depth,
        channels: track.channels,
        bitrate_kbps: track.bitrate_kbps,
        is_favorite: false,
        cover_path,
        cover_thumb_path,
        ..Default::default()
    }
}

// ============================================================================
// Cross-Device Playback Handoff Queue Resolution
// ============================================================================

struct LocalHandoffEntry {
    track: LocalTrack,
    norm_full_path: String,
    san_full_path: String,
    title_norm: String,
    artist_norm: String,
    album_norm: String,
}

struct LocalHandoffIndex {
    entries: Vec<LocalHandoffEntry>,
    by_id: HashMap<String, usize>,
    by_portable_rel: HashMap<String, Vec<usize>>,
    by_suffix2: HashMap<String, Vec<usize>>,
    by_filename: HashMap<String, Vec<usize>>,
    by_title_artist_album_no: HashMap<(String, String, String, u32), Vec<usize>>,
    by_title_artist_album: HashMap<(String, String, String), Vec<usize>>,
    by_title_artist: HashMap<(String, String), Vec<usize>>,
    by_title_album: HashMap<(String, String), Vec<usize>>,
}

fn push_unique_index(map: &mut HashMap<String, Vec<usize>>, key: String, idx: usize) {
    if key.is_empty() {
        return;
    }
    let list = map.entry(key).or_default();
    if list.last().copied() != Some(idx) {
        list.push(idx);
    }
}

fn normalize_handoff_rel_path(raw: &str) -> String {
    raw.trim()
        .replace('\\', "/")
        .trim_matches('/')
        .to_ascii_lowercase()
}

fn extract_suffix2_lower(norm_path: &str) -> Option<String> {
    let segs: Vec<&str> = norm_path.split('/').filter(|s| !s.is_empty()).collect();
    if segs.len() >= 2 {
        Some(format!("{}/{}", segs[segs.len() - 2], segs[segs.len() - 1]))
    } else {
        None
    }
}

fn entry_exists_on_disk(entry: &LocalHandoffEntry) -> bool {
    let fp = entry.track.file_path.trim();
    !fp.is_empty() && Path::new(fp).is_file()
}

fn entry_compatible_for_path_match(
    entry: &LocalHandoffEntry,
    want_title: &str,
    want_track_no: u32,
) -> bool {
    if entry.track.cue_path.is_none() {
        return true;
    }
    (!want_title.is_empty() && entry.title_norm == want_title)
        || (want_track_no > 0 && entry.track.track_no == want_track_no)
}

impl LocalHandoffIndex {
    fn build(db: &Database) -> AppResult<Self> {
        let local_albums: Vec<LocalAlbum> = db.list_local_albums(None, None, false)?;
        let local_tracks: Vec<LocalTrack> = db.list_all_local_tracks(None, None)?;

        let album_by_id: HashMap<&str, &LocalAlbum> = local_albums
            .iter()
            .map(|a| (a.id.as_str(), a))
            .collect();

        let cap = local_tracks.len();
        let mut entries = Vec::with_capacity(cap);
        let mut by_id = HashMap::with_capacity(cap);
        let mut by_portable_rel: HashMap<String, Vec<usize>> = HashMap::with_capacity(cap * 2);
        let mut by_suffix2: HashMap<String, Vec<usize>> = HashMap::with_capacity(cap * 2);
        let mut by_filename: HashMap<String, Vec<usize>> = HashMap::with_capacity(cap * 2);
        let mut by_title_artist_album_no: HashMap<(String, String, String, u32), Vec<usize>> =
            HashMap::with_capacity(cap);
        let mut by_title_artist_album: HashMap<(String, String, String), Vec<usize>> =
            HashMap::with_capacity(cap);
        let mut by_title_artist: HashMap<(String, String), Vec<usize>> =
            HashMap::with_capacity(cap);
        let mut by_title_album: HashMap<(String, String), Vec<usize>> =
            HashMap::with_capacity(cap);

        for tr in local_tracks {
            let idx = entries.len();
            let alb = album_by_id.get(tr.album_id.as_str()).copied();

            let norm_full_path = normalize_handoff_rel_path(&tr.file_path);
            let san_full_path =
                lan_backend::sanitize_exfat_rel_path(&tr.file_path).to_ascii_lowercase();
            let portable_rel =
                build_local_track_portable_rel(&tr, alb.map(|a| a.folder_path.as_str()))
                    .to_ascii_lowercase();

            let file_name_lower = Path::new(&tr.file_path)
                .file_name()
                .and_then(|n| n.to_str())
                .map(|s| s.trim().to_ascii_lowercase())
                .unwrap_or_default();
            let san_file_name_lower =
                lan_backend::sanitize_exfat_rel_path(&file_name_lower).to_ascii_lowercase();

            let title_norm = normalize_favorite_match_token(&tr.title);
            let artist_norm = normalize_favorite_match_token(&tr.artist);
            let album_norm = alb
                .map(|a| normalize_favorite_match_token(&a.title))
                .unwrap_or_default();

            by_id.insert(tr.id.clone(), idx);

            if !portable_rel.is_empty() {
                push_unique_index(&mut by_portable_rel, portable_rel.clone(), idx);
                if let Some(s2) = extract_suffix2_lower(&portable_rel) {
                    push_unique_index(&mut by_suffix2, s2, idx);
                }
            }
            if let Some(s2) = extract_suffix2_lower(&norm_full_path) {
                push_unique_index(&mut by_suffix2, s2, idx);
            }
            if let Some(s2_san) = extract_suffix2_lower(&san_full_path) {
                push_unique_index(&mut by_suffix2, s2_san, idx);
            }

            if !file_name_lower.is_empty() {
                push_unique_index(&mut by_filename, file_name_lower, idx);
            }
            if !san_file_name_lower.is_empty() {
                push_unique_index(&mut by_filename, san_file_name_lower, idx);
            }

            if !title_norm.is_empty() {
                if !artist_norm.is_empty() {
                    if !album_norm.is_empty() {
                        if tr.track_no > 0 {
                            by_title_artist_album_no
                                .entry((
                                    title_norm.clone(),
                                    artist_norm.clone(),
                                    album_norm.clone(),
                                    tr.track_no,
                                ))
                                .or_default()
                                .push(idx);
                        }
                        by_title_artist_album
                            .entry((
                                title_norm.clone(),
                                artist_norm.clone(),
                                album_norm.clone(),
                            ))
                            .or_default()
                            .push(idx);
                    }
                    by_title_artist
                        .entry((title_norm.clone(), artist_norm.clone()))
                        .or_default()
                        .push(idx);
                }
                if !album_norm.is_empty() {
                    by_title_album
                        .entry((title_norm.clone(), album_norm.clone()))
                        .or_default()
                        .push(idx);
                }
            }

            entries.push(LocalHandoffEntry {
                track: tr,
                norm_full_path,
                san_full_path,
                title_norm,
                artist_norm,
                album_norm,
            });
        }

        Ok(Self {
            entries,
            by_id,
            by_portable_rel,
            by_suffix2,
            by_filename,
            by_title_artist_album_no,
            by_title_artist_album,
            by_title_artist,
            by_title_album,
        })
    }

    fn pick_best_from_candidates(
        &self,
        indices: &[usize],
        want_title: &str,
        want_artist: &str,
        want_album: &str,
        want_track_no: u32,
        check_path_compat: bool,
    ) -> Option<LocalTrack> {
        let mut valid: Vec<usize> = Vec::new();
        for &idx in indices {
            if valid.contains(&idx) {
                continue;
            }
            let entry = &self.entries[idx];
            if !entry_exists_on_disk(entry) {
                continue;
            }
            if check_path_compat && !entry_compatible_for_path_match(entry, want_title, want_track_no) {
                continue;
            }
            valid.push(idx);
        }
        if valid.is_empty() {
            return None;
        }
        if valid.len() == 1 {
            return Some(self.entries[valid[0]].track.clone());
        }

        // Disambiguate multiple disk-backed matches by album + artist + track_no affinity.
        let mut best_idx = valid[0];
        let mut best_score: i32 = -1;
        for idx in valid {
            let e = &self.entries[idx];
            let mut score: i32 = 0;
            if !want_album.is_empty() && e.album_norm == want_album {
                score += 4;
            }
            if !want_artist.is_empty() && e.artist_norm == want_artist {
                score += 3;
            }
            if !want_title.is_empty() && e.title_norm == want_title {
                score += 2;
            }
            if want_track_no > 0 && e.track.track_no == want_track_no {
                score += 1;
            }
            if score > best_score {
                best_score = score;
                best_idx = idx;
            }
        }
        Some(self.entries[best_idx].track.clone())
    }

    fn match_descriptor(&self, desc: &HandoffTrackDescriptor) -> Option<LocalTrack> {
        let want_id = desc.id.trim();
        let want_rel = normalize_handoff_rel_path(&desc.relative_path);
        let want_rel_san =
            lan_backend::sanitize_exfat_rel_path(&desc.relative_path).to_ascii_lowercase();
        let want_title = normalize_favorite_match_token(&desc.title);
        let want_artist = normalize_favorite_match_token(&desc.artist);
        let want_album = normalize_favorite_match_token(&desc.album);

        // 1a. Exact local track ID match (verifying file exists on disk).
        if !want_id.is_empty() {
            if let Some(&idx) = self.by_id.get(want_id) {
                let entry = &self.entries[idx];
                if entry_exists_on_disk(entry) {
                    return Some(entry.track.clone());
                }
            }
        }

        // 1b. Normalized multi-segment `relative_path` suffix match.
        if !want_rel.is_empty() && want_rel.contains('/') {
            let mut rel_candidates: Vec<usize> = Vec::new();
            if let Some(list) = self.by_portable_rel.get(&want_rel) {
                rel_candidates.extend_from_slice(list);
            }
            if !want_rel_san.is_empty() && want_rel_san != want_rel {
                if let Some(list) = self.by_portable_rel.get(&want_rel_san) {
                    rel_candidates.extend_from_slice(list);
                }
            }
            if let Some(found) = self.pick_best_from_candidates(
                &rel_candidates,
                &want_title,
                &want_artist,
                &want_album,
                desc.track_no,
                true,
            ) {
                return Some(found);
            }

            // Full `/`-separated suffix match against local paths sharing the leaf filename.
            let leaf = want_rel.rsplit('/').next().unwrap_or("");
            let leaf_san = want_rel_san.rsplit('/').next().unwrap_or("");
            let slash_want = format!("/{want_rel}");
            let slash_want_san = format!("/{want_rel_san}");

            let mut suffix_matches: Vec<usize> = Vec::new();
            for key in [leaf, leaf_san] {
                if key.is_empty() {
                    continue;
                }
                if let Some(list) = self.by_filename.get(key) {
                    for &idx in list {
                        let e = &self.entries[idx];
                        let matched = e.norm_full_path == want_rel
                            || e.norm_full_path.ends_with(&slash_want)
                            || (!want_rel_san.is_empty()
                                && (e.san_full_path == want_rel_san
                                    || e.san_full_path.ends_with(&slash_want_san)));
                        if matched {
                            suffix_matches.push(idx);
                        }
                    }
                }
            }
            if let Some(found) = self.pick_best_from_candidates(
                &suffix_matches,
                &want_title,
                &want_artist,
                &want_album,
                desc.track_no,
                true,
            ) {
                return Some(found);
            }

            // 2-segment suffix (`<album_folder>/<file_name>`) catches differing root prefixes (e.g. `Music/...`).
            let mut s2_candidates: Vec<usize> = Vec::new();
            if let Some(s2) = extract_suffix2_lower(&want_rel) {
                if let Some(list) = self.by_suffix2.get(&s2) {
                    s2_candidates.extend_from_slice(list);
                }
            }
            if let Some(s2_san) = extract_suffix2_lower(&want_rel_san) {
                if let Some(list) = self.by_suffix2.get(&s2_san) {
                    s2_candidates.extend_from_slice(list);
                }
            }
            if let Some(found) = self.pick_best_from_candidates(
                &s2_candidates,
                &want_title,
                &want_artist,
                &want_album,
                desc.track_no,
                true,
            ) {
                return Some(found);
            }
        }

        // 1c. Exact filename match (when unambiguous OR matching album/artist).
        if !want_rel.is_empty() {
            let leaf = want_rel.rsplit('/').next().unwrap_or("");
            let leaf_san = want_rel_san.rsplit('/').next().unwrap_or("");
            if leaf.contains('.') || leaf_san.contains('.') {
                let mut fname_valid: Vec<usize> = Vec::new();
                for key in [leaf, leaf_san] {
                    if key.is_empty() {
                        continue;
                    }
                    if let Some(list) = self.by_filename.get(key) {
                        for &idx in list {
                            if fname_valid.contains(&idx) {
                                continue;
                            }
                            let e = &self.entries[idx];
                            if entry_exists_on_disk(e)
                                && entry_compatible_for_path_match(e, &want_title, desc.track_no)
                            {
                                fname_valid.push(idx);
                            }
                        }
                    }
                }
                if fname_valid.len() == 1 {
                    return Some(self.entries[fname_valid[0]].track.clone());
                }
                if fname_valid.len() > 1 {
                    let meta_matched: Vec<usize> = fname_valid
                        .into_iter()
                        .filter(|&idx| {
                            let e = &self.entries[idx];
                            let alb_hit = !want_album.is_empty() && e.album_norm == want_album;
                            let art_hit = !want_artist.is_empty() && e.artist_norm == want_artist;
                            alb_hit || art_hit
                        })
                        .collect();
                    if let Some(found) = self.pick_best_from_candidates(
                        &meta_matched,
                        &want_title,
                        &want_artist,
                        &want_album,
                        desc.track_no,
                        false,
                    ) {
                        return Some(found);
                    }
                }
            }
        }

        // 1d. Normalized metadata fallback: (title, artist, album, track_no) -> (title, artist, album) -> (title, artist).
        if !want_title.is_empty() {
            if !want_artist.is_empty() && !want_album.is_empty() && desc.track_no > 0 {
                if let Some(list) = self.by_title_artist_album_no.get(&(
                    want_title.clone(),
                    want_artist.clone(),
                    want_album.clone(),
                    desc.track_no,
                )) {
                    if let Some(found) = self.pick_best_from_candidates(
                        list,
                        &want_title,
                        &want_artist,
                        &want_album,
                        desc.track_no,
                        false,
                    ) {
                        return Some(found);
                    }
                }
            }

            if !want_artist.is_empty() && !want_album.is_empty() {
                if let Some(list) = self.by_title_artist_album.get(&(
                    want_title.clone(),
                    want_artist.clone(),
                    want_album.clone(),
                )) {
                    if let Some(found) = self.pick_best_from_candidates(
                        list,
                        &want_title,
                        &want_artist,
                        &want_album,
                        desc.track_no,
                        false,
                    ) {
                        return Some(found);
                    }
                }
            }

            if !want_artist.is_empty() {
                if let Some(list) = self
                    .by_title_artist
                    .get(&(want_title.clone(), want_artist.clone()))
                {
                    if let Some(found) = self.pick_best_from_candidates(
                        list,
                        &want_title,
                        &want_artist,
                        &want_album,
                        desc.track_no,
                        false,
                    ) {
                        return Some(found);
                    }
                }
            } else if !want_album.is_empty() {
                if let Some(list) = self
                    .by_title_album
                    .get(&(want_title.clone(), want_album.clone()))
                {
                    if let Some(found) = self.pick_best_from_candidates(
                        list,
                        &want_title,
                        &want_artist,
                        &want_album,
                        desc.track_no,
                        false,
                    ) {
                        return Some(found);
                    }
                }
            }
        }

        None
    }
}

fn find_handoff_current_index(
    descriptors: &[HandoffTrackDescriptor],
    cur: &HandoffTrackDescriptor,
) -> Option<usize> {
    let cur_id = cur.id.trim();
    if !cur_id.is_empty() {
        if let Some(pos) = descriptors.iter().position(|d| d.id.trim() == cur_id) {
            return Some(pos);
        }
    }

    let cur_rel = normalize_handoff_rel_path(&cur.relative_path);
    if !cur_rel.is_empty() {
        if let Some(pos) = descriptors
            .iter()
            .position(|d| normalize_handoff_rel_path(&d.relative_path) == cur_rel)
        {
            return Some(pos);
        }
    }

    let cur_title = normalize_favorite_match_token(&cur.title);
    if !cur_title.is_empty() {
        let cur_artist = normalize_favorite_match_token(&cur.artist);
        let cur_album = normalize_favorite_match_token(&cur.album);
        if !cur_album.is_empty() {
            if let Some(pos) = descriptors.iter().position(|d| {
                normalize_favorite_match_token(&d.title) == cur_title
                    && (cur_artist.is_empty()
                        || normalize_favorite_match_token(&d.artist) == cur_artist)
                    && normalize_favorite_match_token(&d.album) == cur_album
                    && (cur.track_no == 0 || d.track_no == 0 || d.track_no == cur.track_no)
            }) {
                return Some(pos);
            }
        }
        if let Some(pos) = descriptors.iter().position(|d| {
            normalize_favorite_match_token(&d.title) == cur_title
                && (cur_artist.is_empty()
                    || normalize_favorite_match_token(&d.artist) == cur_artist)
                && (cur.track_no == 0 || d.track_no == 0 || d.track_no == cur.track_no)
        }) {
            return Some(pos);
        }
    }

    None
}

fn resolve_handoff_base_url(
    source_base_url: Option<&str>,
    fallback_peer_ip: Option<&str>,
) -> Option<String> {
    if let Some(raw) = source_base_url.map(str::trim).filter(|s| !s.is_empty()) {
        let clean = raw.trim_end_matches('/');
        if clean.starts_with("http://") || clean.starts_with("https://") {
            return Some(clean.to_string());
        }
        return Some(format!("http://{clean}"));
    }

    let peer_raw = fallback_peer_ip.map(str::trim).filter(|s| !s.is_empty())?;
    let peer_ip = peer_raw
        .strip_prefix("::ffff:")
        .or_else(|| peer_raw.strip_prefix("::FFFF:"))
        .unwrap_or(peer_raw);
    let port = lan_backend::LAN_DEFAULT_HTTP_PORT;
    if peer_ip.contains(':') && !peer_ip.starts_with('[') {
        Some(format!("http://[{peer_ip}]:{port}"))
    } else {
        Some(format!("http://{peer_ip}:{port}"))
    }
}

fn url_has_pin_query_param(url: &str) -> bool {
    let Some((_, query)) = url.split_once('?') else {
        return false;
    };
    let query_no_frag = query.split('#').next().unwrap_or(query);
    query_no_frag.split('&').any(|pair| {
        pair.split_once('=')
            .is_some_and(|(k, v)| k.eq_ignore_ascii_case("pin") && !v.is_empty())
    })
}

fn extract_query_param_ci(raw: &str, keys: &[&str]) -> Option<String> {
    let query_and_frag = if let Some((_, after_q)) = raw.split_once('?') {
        after_q
    } else if let Some((prefix_key, _)) = raw.split_once('=') {
        if keys.iter().any(|k| prefix_key.eq_ignore_ascii_case(k)) {
            raw
        } else {
            return None;
        }
    } else {
        return None;
    };
    let query = query_and_frag
        .split_once('#')
        .map(|(q, _)| q)
        .unwrap_or(query_and_frag);
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            if keys.iter().any(|target| k.eq_ignore_ascii_case(target)) {
                let decoded = urlencoding::decode(v)
                    .map(|c| c.into_owned())
                    .unwrap_or_else(|_| v.to_string());
                let trimmed = decoded.trim();
                if !trimmed.is_empty() {
                    return Some(trimmed.to_string());
                }
            }
        }
    }
    None
}

fn extract_embedded_lan_device_id(raw_id: &str) -> Option<&str> {
    let rest = raw_id.trim().strip_prefix("dap::")?;
    let dev_part = rest
        .split_once("::lan_track::")
        .or_else(|| rest.split_once("::lan_album::"))?
        .0
        .trim();
    if !dev_part.is_empty() && lan_backend::is_lan_device_id(dev_part) {
        Some(dev_part)
    } else {
        None
    }
}

fn unwrap_lan_track_object_raw_id(s: &str) -> Option<String> {
    let trimmed = s.trim();
    let tail = if trimmed.starts_with(lan_backend::LAN_TRACK_OBJECT_PREFIX) {
        Some(trimmed)
    } else {
        trimmed
            .find("::lan_track::")
            .map(|idx| &trimmed[idx + 2..])
    }?;
    if let Some((raw_id, _)) = lan_backend::decode_lan_track_object_id(tail) {
        return Some(raw_id);
    }
    let after = tail.strip_prefix(lan_backend::LAN_TRACK_OBJECT_PREFIX)?;
    let raw = after.split("::").next().unwrap_or("").trim();
    if raw.is_empty() {
        None
    } else {
        Some(raw.to_string())
    }
}

fn unwrap_lan_album_object_raw_id(s: &str) -> Option<String> {
    let trimmed = s.trim();
    let tail = if trimmed.starts_with(lan_backend::LAN_ALBUM_OBJECT_PREFIX) {
        Some(trimmed)
    } else {
        trimmed
            .find("::lan_album::")
            .map(|idx| &trimmed[idx + 2..])
    }?;
    if let Some((raw_id, _)) = lan_backend::decode_lan_album_object_id(tail) {
        return Some(raw_id);
    }
    let after = tail.strip_prefix(lan_backend::LAN_ALBUM_OBJECT_PREFIX)?;
    let raw = after.split("::").next().unwrap_or("").trim();
    if raw.is_empty() {
        None
    } else {
        Some(raw.to_string())
    }
}

fn build_handoff_stream_url(
    desc: &HandoffTrackDescriptor,
    base_url: Option<&str>,
    source_pin: Option<&str>,
) -> Option<String> {
    let raw_stream = desc.stream_url.trim();
    let mut url = if raw_stream.starts_with("http://") || raw_stream.starts_with("https://") {
        raw_stream.to_string()
    } else if let Some(base) = base_url {
        let clean_base = base.trim_end_matches('/');
        if !raw_stream.is_empty() {
            if raw_stream.starts_with('/') {
                format!("{clean_base}{raw_stream}")
            } else {
                format!("{clean_base}/{raw_stream}")
            }
        } else if !desc.id.trim().is_empty() {
            format!(
                "{clean_base}/api/stream?trackId={}",
                urlencoding::encode(desc.id.trim())
            )
        } else {
            return None;
        }
    } else {
        return None;
    };

    if let Some(pin) = source_pin.map(str::trim).filter(|s| !s.is_empty()) {
        if !url_has_pin_query_param(&url) {
            let sep = if url.contains('?') { '&' } else { '?' };
            url.push(sep);
            url.push_str("pin=");
            url.push_str(&urlencoding::encode(pin));
        }
    }

    Some(url)
}

fn build_handoff_remote_local_track(
    desc: &HandoffTrackDescriptor,
    idx: usize,
    resolved_http_url: String,
) -> LocalTrack {
    let trimmed_id = desc.id.trim();
    let id = format!(
        "dap::handoff::{}",
        if !trimmed_id.is_empty() {
            trimmed_id
        } else {
            "track"
        }
    );
    let album_id = format!("dap::handoff::album::{}", desc.album.trim());

    let fallback_leaf = desc
        .relative_path
        .replace('\\', "/")
        .rsplit('/')
        .next()
        .unwrap_or("")
        .trim()
        .to_string();
    let (inferred_no, inferred_title, inferred_fmt) = if !fallback_leaf.is_empty() {
        infer_filename_metadata(&fallback_leaf)
    } else {
        (None, "Unknown Track".to_string(), "AUDIO".to_string())
    };

    let title = if !desc.title.trim().is_empty() {
        desc.title.trim().to_string()
    } else {
        inferred_title
    };
    let artist = if !desc.artist.trim().is_empty() {
        desc.artist.trim().to_string()
    } else {
        "Unknown Artist".to_string()
    };
    let format = if !desc.format.trim().is_empty() {
        desc.format.trim().to_ascii_uppercase()
    } else {
        inferred_fmt
    };

    LocalTrack {
        id,
        album_id,
        disc_no: desc.disc_no.max(1),
        track_no: if desc.track_no > 0 {
            desc.track_no
        } else {
            inferred_no.unwrap_or((idx + 1) as u32)
        },
        title,
        artist,
        file_path: resolved_http_url,
        cue_path: None,
        start_secs: 0.0,
        end_secs: None,
        duration_secs: if desc.duration_secs.is_finite() {
            desc.duration_secs.max(0.0)
        } else {
            0.0
        },
        format,
        sample_rate: desc.sample_rate,
        bit_depth: desc.bit_depth,
        channels: if desc.channels > 0 { desc.channels } else { 2 },
        bitrate_kbps: desc.bitrate_kbps,
        is_favorite: false,
        cover_path: None,
        ..Default::default()
    }
}

/// Resolve an incoming or pulled playback handoff queue against Desktop SQLite first (verifying
/// each matched file exists on disk), falling back transparently to wireless HTTP 206 stream URLs.
/// Returns `(resolved_tracks, start_index, matched_local_for_current)`.
pub fn resolve_handoff_queue_tracks(
    db: &Database,
    req: &LanHandoffRequest,
    fallback_peer_ip: Option<&str>,
) -> AppResult<(Vec<LocalTrack>, usize, bool)> {
    let mut descriptors: Vec<HandoffTrackDescriptor> = req.queue.clone();
    let current_idx: usize = if descriptors.is_empty() {
        let Some(cur) = req.current_track.clone() else {
            return Err(AppError::InvalidInput(
                "接力请求中缺少可播放曲目".to_string(),
            ));
        };
        descriptors.push(cur);
        0
    } else if let Some(ref cur) = req.current_track {
        if let Some(pos) = find_handoff_current_index(&descriptors, cur) {
            if descriptors[pos].stream_url.trim().is_empty() && !cur.stream_url.trim().is_empty() {
                descriptors[pos].stream_url = cur.stream_url.clone();
            }
            if descriptors[pos].relative_path.trim().is_empty()
                && !cur.relative_path.trim().is_empty()
            {
                descriptors[pos].relative_path = cur.relative_path.clone();
            }
            pos
        } else {
            descriptors.insert(0, cur.clone());
            0
        }
    } else {
        0
    };

    let local_index = LocalHandoffIndex::build(db)?;
    let base_url = resolve_handoff_base_url(req.source_base_url.as_deref(), fallback_peer_ip);

    let mut resolved_tracks: Vec<LocalTrack> = Vec::with_capacity(descriptors.len());
    let mut start_index: usize = 0;
    let mut matched_local_for_current = false;
    let mut current_resolved = false;

    for (idx, desc) in descriptors.iter().enumerate() {
        if let Some(local_tr) = local_index.match_descriptor(desc) {
            if idx == current_idx {
                start_index = resolved_tracks.len();
                matched_local_for_current = true;
                current_resolved = true;
            }
            resolved_tracks.push(local_tr);
        } else if let Some(http_url) =
            build_handoff_stream_url(desc, base_url.as_deref(), req.source_pin.as_deref())
        {
            if idx == current_idx {
                start_index = resolved_tracks.len();
                matched_local_for_current = false;
                current_resolved = true;
            }
            resolved_tracks.push(build_handoff_remote_local_track(desc, idx, http_url));
        }
    }

    if resolved_tracks.is_empty() {
        return Err(AppError::NotFound(
            "未在本地曲库找到接力曲目，且缺少可用的无线流地址".to_string(),
        ));
    }

    if !current_resolved {
        start_index = 0;
        matched_local_for_current = !resolved_tracks[0].id.starts_with("dap::handoff::");
    }

    Ok((resolved_tracks, start_index, matched_local_for_current))
}
