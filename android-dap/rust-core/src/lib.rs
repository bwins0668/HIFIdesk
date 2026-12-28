//! HiResDesk Android DAP Pure-Rust Audiophile Core (`libhires_core.so`).
//!
//! Strict Architectural Redlines:
//! - REDLINE #0 (Zero EQ / Zero Coloration): ZERO equalizer, ZERO ReplayGain, ZERO DSP,
//!   ZERO software volume gain scaling (`1.0` bit-exact integer pass-through, `0.0 dB` locked,
//!   `AudioSignalPath.dsp_state == "DISABLED"`).
//! - REDLINE #1 (100% Pure Rust Core): Zero `tauri`, zero desktop `windows` crates, zero
//!   HTTP/TCP loopback for audio playback.
//! - REDLINE #2 (4GB RAM Snapdragon 680 Discipline): `64 MiB` default `AudioRingBuffer`
//!   (`16/32/64/128 MiB` tiers), 4 MiB SQLite WAL cache, max 1 active download + 1 active
//!   extraction, `on_trim_memory(level)` shrinks ring cap to `16 MiB` and flushes caches.
//! - REDLINE #3 (Android Keystore TEE): At-rest credentials encrypted via JNI `ks:v1:`,
//!   failing closed on Android if uninitialized; `plain:v1:` unconditionally rejected.

pub mod artwork;
pub mod audio;
pub mod baidu;
pub mod crypto_keystore;
pub mod db;
pub mod ecosystem;
pub mod error;
pub mod forensic;
pub mod jni_bridge;
pub mod models;
pub mod pipeline;
pub mod site;
pub mod uac2_usb;

#[cfg(test)]
mod tests;

/// Zero-allocation panic-free lazily compiled regex wrapper (`0` `.unwrap()` / `.expect()` in production).
pub(crate) struct SafeRegex(once_cell::sync::Lazy<Option<regex::Regex>>);

pub(crate) enum SafeSplitIter<'r, 't> {
    Regex(regex::Split<'r, 't>),
    Fallback(std::option::IntoIter<&'t str>),
}

impl<'r, 't> Iterator for SafeSplitIter<'r, 't> {
    type Item = &'t str;
    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        match self {
            Self::Regex(it) => it.next(),
            Self::Fallback(it) => it.next(),
        }
    }
}

impl SafeRegex {
    pub const fn new(init: fn() -> Option<regex::Regex>) -> Self {
        Self(once_cell::sync::Lazy::new(init))
    }

    #[inline]
    pub fn is_match(&self, text: &str) -> bool {
        self.0.as_ref().is_some_and(|re| re.is_match(text))
    }

    #[inline]
    pub fn find<'t>(&self, text: &'t str) -> Option<regex::Match<'t>> {
        self.0.as_ref().and_then(|re| re.find(text))
    }

    #[inline]
    pub fn captures<'t>(&self, text: &'t str) -> Option<regex::Captures<'t>> {
        self.0.as_ref().and_then(|re| re.captures(text))
    }

    #[inline]
    pub fn replace<'t, R: regex::Replacer>(
        &self,
        text: &'t str,
        rep: R,
    ) -> std::borrow::Cow<'t, str> {
        match self.0.as_ref() {
            Some(re) => re.replace(text, rep),
            None => std::borrow::Cow::Borrowed(text),
        }
    }

    #[inline]
    pub fn replace_all<'t, R: regex::Replacer>(
        &self,
        text: &'t str,
        rep: R,
    ) -> std::borrow::Cow<'t, str> {
        match self.0.as_ref() {
            Some(re) => re.replace_all(text, rep),
            None => std::borrow::Cow::Borrowed(text),
        }
    }

    #[inline]
    pub fn find_iter<'r, 't>(
        &'r self,
        text: &'t str,
    ) -> std::iter::Flatten<std::option::IntoIter<regex::Matches<'r, 't>>> {
        self.0.as_ref().map(|re| re.find_iter(text)).into_iter().flatten()
    }

    #[inline]
    pub fn captures_iter<'r, 't>(
        &'r self,
        text: &'t str,
    ) -> std::iter::Flatten<std::option::IntoIter<regex::CaptureMatches<'r, 't>>> {
        self.0
            .as_ref()
            .map(|re| re.captures_iter(text))
            .into_iter()
            .flatten()
    }

    #[inline]
    pub fn split<'r, 't>(&'r self, text: &'t str) -> SafeSplitIter<'r, 't> {
        match self.0.as_ref() {
            Some(re) => SafeSplitIter::Regex(re.split(text)),
            None => SafeSplitIter::Fallback(Some(text).into_iter()),
        }
    }

    #[cfg(test)]
    pub fn is_compiled(&self) -> bool {
        self.0.is_some()
    }
}

#[inline]
pub(crate) fn read_u16_be(slice: &[u8], off: usize) -> Option<u16> {
    let b = slice.get(off..off + 2)?;
    Some(u16::from_be_bytes([b[0], b[1]]))
}

#[inline]
pub(crate) fn read_u32_le(slice: &[u8], off: usize) -> Option<u32> {
    let b = slice.get(off..off + 4)?;
    Some(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

#[inline]
pub(crate) fn read_u32_be(slice: &[u8], off: usize) -> Option<u32> {
    let b = slice.get(off..off + 4)?;
    Some(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
}

#[inline]
pub(crate) fn read_u64_le(slice: &[u8], off: usize) -> Option<u64> {
    let b = slice.get(off..off + 8)?;
    Some(u64::from_le_bytes([
        b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
    ]))
}

#[inline]
pub(crate) fn read_u64_be(slice: &[u8], off: usize) -> Option<u64> {
    let b = slice.get(off..off + 8)?;
    Some(u64::from_be_bytes([
        b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
    ]))
}

#[inline]
pub(crate) fn read_arr4(slice: &[u8], off: usize) -> Option<[u8; 4]> {
    let b = slice.get(off..off + 4)?;
    Some([b[0], b[1], b[2], b[3]])
}

/// Stream a `reqwest::Response` body into memory with an unconditional hard byte ceiling
/// (`max_bytes`), checking both declared `Content-Length` and incremental chunk totals so
/// chunked or malformed remote payloads can never OOM a 4GB RAM DAP.
pub(crate) async fn read_http_bytes_bounded(
    mut resp: reqwest::Response,
    max_bytes: usize,
    label: &str,
) -> crate::error::AppResult<Vec<u8>> {
    if let Some(cl) = resp.content_length() {
        if cl > max_bytes as u64 {
            return Err(crate::error::AppError::InvalidInput(format!(
                "{label} 超过体积上限 ({cl} > {max_bytes} 字节)"
            )));
        }
    }
    let init_cap = resp
        .content_length()
        .map(|n| n as usize)
        .unwrap_or(8 * 1024)
        .min(max_bytes)
        .min(64 * 1024);
    let mut buf = Vec::with_capacity(init_cap);
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| crate::error::AppError::Network(format!("读取 {label} 数据流失败: {e}")))?
    {
        if buf.len().saturating_add(chunk.len()) > max_bytes {
            return Err(crate::error::AppError::InvalidInput(format!(
                "{label} 响应体超过上限 ({max_bytes} 字节)"
            )));
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(buf)
}

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use chrono::Utc;
use futures_util::StreamExt;
#[cfg(test)]
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::io::AsyncWriteExt;
use tracing::{info, warn};

use crate::artwork::ArtworkService;
use crate::audio::{
    convert_dff_to_dsf, export_tracks_to_m3u8, inspect_dff_source, inspect_sacd_iso,
    probe_audio_file,
    progressive_source::{ProgressiveCloudStager, ProgressiveStageRequest},
    sacd_iso::expand_sacd_iso_tracks_fast,
    scanner::{
        file_has_embedded_cover, find_folder_cover, format_audio_cover_uri,
        is_supported_audio_file,
    },
    ActiveStreamConfig, AudioEngineCoordinator, CueSplitControl, DffRemuxControl, LibraryService,
    RingTrimReport, SacdExtractControl, UpdateLocalTrackMetaRequest, DFF_REMUX_PROGRESS_EVENT,
};
use crate::baidu::BaiduService;
use crate::db::Database;
use crate::ecosystem::{
    export_backup_to_path, import_backup_from_path, natural_str_cmp, AutoScanCallback,
    DualStorageService, FileManagerService, HandoffRequestWire, HandoffTrackWire,
    LanHandoffBridge, LanSyncServer, NowPlayingWireSnapshot, Sha256, UpdaterService,
    DEFAULT_LAN_SYNC_PORT, PLAYBACK_HANDOFF_RECEIVED_EVENT,
};
use crate::error::{AppError, AppResult};
use crate::forensic::{
    export_album_dr_report_txt, measure_album_dr, AlbumDrControl, ALBUM_DR_PROGRESS_EVENT,
};
use crate::models::{
    emit_event, sanitize_ram_preload_mb, AppSettings, AuditionTrack, BaiduAuthStatus,
    CatalogSection, EnqueueTaskRequest, EventSink, HardwareAudioCapabilities, LocalTrack,
    SiteAuthStatus, UpdateLocalAlbumMetaRequest,
};
use crate::pipeline::PipelineManager;
use crate::site::{CatalogQuery, SiteService};
use crate::uac2_usb::{ExternalUsbTransport, Uac2Driver, UsbDacSessionInfo, UsbStreamMode};

/// Canonical event topic for CUE splitting progress (matches `AppViewModel.onNativeEvent`).
pub const CUE_SPLIT_PROGRESS_EVENT: &str = "cue:split-progress";
/// Canonical event topic for SACD ISO -> DSF extraction progress (matches `AppViewModel.onNativeEvent`).
pub const SACD_EXPORT_PROGRESS_EVENT: &str = "sacd:export-progress";

/// Central Rust core runtime owning every audiophile, catalog, pipeline, library, forensic,
/// USB UAC2, dual-storage, LAN sync, and updater service for Android JNI & headless tests.
pub struct AppCore {
    pub runtime: tokio::runtime::Runtime,
    pub files_dir: PathBuf,
    pub cache_dir: PathBuf,
    pub native_lib_dir: Option<PathBuf>,
    pub db: Database,
    pub event_sink: Arc<dyn EventSink>,
    pub site: Arc<SiteService>,
    pub artwork: Arc<ArtworkService>,
    pub baidu: BaiduService,
    pub pipeline: PipelineManager,
    pub library: LibraryService,
    pub audio: AudioEngineCoordinator,
    audio_hook_anchor: Option<Arc<AudioEngineCoordinator>>,
    pub cloud_stager: Arc<ProgressiveCloudStager>,
    pub uac2: Arc<Uac2Driver>,
    pub dual_storage: DualStorageService,
    pub file_manager: FileManagerService,
    pub lan_sync: LanSyncServer,
    pub pc_home: crate::ecosystem::PcHomeLibraryClient,
    pub updater: Arc<UpdaterService>,
    pub cue_split_control: CueSplitControl,
    pub sacd_extract_control: SacdExtractControl,
    pub dff_remux_control: DffRemuxControl,
    pub album_dr_control: AlbumDrControl,
    pub integrity_cancel: Arc<std::sync::atomic::AtomicBool>,
    pub dedup_cancel: crate::audio::full_dedup::DedupScanCancelToken,
}

impl AppCore {
    /// Initialize a persistent production `AppCore` rooted at Android `filesDir` & `cacheDir`.
    pub fn new(
        files_dir: PathBuf,
        cache_dir: PathBuf,
        native_lib_dir: Option<PathBuf>,
        event_sink: Arc<dyn EventSink>,
    ) -> AppResult<Self> {
        fs::create_dir_all(&files_dir)?;
        fs::create_dir_all(&cache_dir)?;

        Database::set_app_data_dir(&files_dir);
        let db = Database::open_in_dir(&files_dir)?;
        let runtime = build_dap_tokio_runtime()?;

        Self::from_parts(runtime, db, files_dir, cache_dir, native_lib_dir, event_sink)
    }

    /// Initialize an isolated in-memory SQLite `AppCore` for offline integration & unit tests.
    pub fn new_in_memory(
        files_dir: PathBuf,
        cache_dir: PathBuf,
        event_sink: Arc<dyn EventSink>,
    ) -> AppResult<Self> {
        fs::create_dir_all(&files_dir)?;
        fs::create_dir_all(&cache_dir)?;

        Database::set_app_data_dir(&files_dir);
        let db = Database::new_in_memory()?;
        let runtime = build_dap_tokio_runtime()?;

        Self::from_parts(runtime, db, files_dir, cache_dir, None, event_sink)
    }

    fn from_parts(
        runtime: tokio::runtime::Runtime,
        db: Database,
        files_dir: PathBuf,
        cache_dir: PathBuf,
        native_lib_dir: Option<PathBuf>,
        event_sink: Arc<dyn EventSink>,
    ) -> AppResult<Self> {
        let covers_dir = cache_dir.join("covers");
        let _ = fs::create_dir_all(&covers_dir);

        let rules_path = files_dir.join("site_rules.json");
        let site = Arc::new(SiteService::new(db.clone(), Some(rules_path))?);
        let artwork = Arc::new(ArtworkService::with_event_sink(
            db.clone(),
            Arc::clone(&event_sink),
            Some(covers_dir.clone()),
        )?);
        let baidu = BaiduService::new(db.clone())?;
        let pipeline = PipelineManager::with_event_sink(
            db.clone(),
            baidu.clone(),
            Arc::clone(&event_sink),
        );
        pipeline.set_runtime_handle(runtime.handle().clone());
        if let Some(ref lib_dir) = native_lib_dir {
            pipeline.set_native_lib_dir(lib_dir.clone());
        }

        let library = LibraryService::with_event_sink(
            db.clone(),
            Arc::clone(&event_sink),
            Some(covers_dir),
        );

        // Wire pipeline completion -> automatic local library indexing & high-res cover caching.
        {
            let lib_for_import = library.clone();
            let site_for_import = Arc::clone(&site);
            pipeline.set_import_hook(Arc::new(move |output_dir: PathBuf| {
                let res = lib_for_import.scan_album_folder(&output_dir).map(|_| ());
                if res.is_ok() {
                    site_for_import.invalidate_caches();
                }
                res
            }));
        }
        {
            let art_for_cover = Arc::clone(&artwork);
            pipeline.set_async_cover_hook_fn(move |cover_url: String, output_dir: PathBuf| {
                let art = Arc::clone(&art_for_cover);
                async move {
                    if cover_url.trim().is_empty() {
                        return Ok(());
                    }
                    art.save_cover_url_to_folder(&cover_url, &output_dir)
                        .await
                        .map(|_| ())
                }
            });
        }

        let audio = AudioEngineCoordinator::with_event_sink(db.clone(), Arc::clone(&event_sink));
        let cloud_stager = Arc::new(ProgressiveCloudStager::new(cache_dir.join("cloud_stream"))?);
        let uac2 = Arc::new(Uac2Driver::new());
        uac2.set_event_sink(Some(Arc::clone(&event_sink)));
        audio.set_usb_transport(Arc::clone(&uac2) as Arc<dyn ExternalUsbTransport>);
        let audio_hook_anchor = Arc::new(audio.clone());
        {
            let audio_weak = Arc::downgrade(&audio_hook_anchor);
            let stager_weak = Arc::downgrade(&cloud_stager);
            uac2.set_disconnect_hook(Some(Arc::new(move |vid, pid, errno| {
                warn!(
                    "Native usbfs reaper detected USB DAC {:04x}:{:04x} disconnect (errno={}); pausing audio before route fallback",
                    vid, pid, errno
                );
                if let Some(audio_ref) = audio_weak.upgrade() {
                    let prev = audio_ref.pause();
                    let gen = audio_ref.next_cloud_stream_generation();
                    if prev.buffering {
                        if let Some(stager) = stager_weak.upgrade() {
                            stager.cancel_active();
                        }
                        audio_ref.fail_or_cancel_buffering(gen, None);
                    }
                    audio_ref.update_hardware_capabilities(HardwareAudioCapabilities::default());
                    audio_ref.set_active_output_route(
                        "builtin-dac",
                        "Built-in Direct DAC",
                        false,
                        true,
                        0,
                    );
                }
            })));
        }
        {
            let uac2_for_hook = Arc::clone(&uac2);
            let audio_weak = Arc::downgrade(&audio_hook_anchor);
            audio.set_stream_config_hook(Some(Arc::new(move |cfg, is_playing| {
                if !uac2_for_hook.is_attached() {
                    return;
                }
                let mode = stream_mode_from_config(cfg);
                let pull_weak = Weak::clone(&audio_weak);
                if let Err(err) = uac2_for_hook.sync_active_stream(
                    is_playing && cfg.active,
                    cfg.sample_rate,
                    cfg.bit_depth,
                    cfg.channels,
                    mode,
                    move |out| {
                        pull_weak
                            .upgrade()
                            .map(|a| a.pull_audio_bytes(out))
                            .unwrap_or(0)
                    },
                ) {
                    warn!(
                        "Failed syncing UAC2 ISO stream via hook ({}Hz, {:?}): {}",
                        cfg.sample_rate, mode, err
                    );
                }
            })));
        }
        let dual_storage = DualStorageService::new(db.clone(), Arc::clone(&event_sink));
        let file_manager = FileManagerService::new(Arc::clone(&event_sink));
        let lan_sync = LanSyncServer::new(Arc::clone(&event_sink));
        lan_sync.set_database(db.clone());
        let lan_device_id = load_or_create_lan_device_id(&files_dir);
        lan_sync.set_device_identity(None, Some(&lan_device_id));
        let pc_home = crate::ecosystem::PcHomeLibraryClient::new(db.clone(), Arc::clone(&event_sink))?;
        let handoff_bridge = Arc::new(CoreLanHandoffBridge {
            db: db.clone(),
            audio: audio.clone(),
            cloud_stager: Arc::clone(&cloud_stager),
            uac2: Arc::clone(&uac2),
            event_sink: Arc::clone(&event_sink),
            lan_http: pc_home.lan_http_client(),
            runtime_handle: runtime.handle().clone(),
        });
        lan_sync.set_handoff_bridge(handoff_bridge);
        let updater = Arc::new(UpdaterService::new(
            cache_dir.clone(),
            Arc::clone(&event_sink),
            None,
        )?);

        // Async startup hygiene: sweep orphaned `_hiresdesk_dl_<id>` directories across
        // existing configured roots without blocking `nativeInit` or MicroSD FUSE.
        {
            let pipeline_for_sweep = pipeline.clone();
            let db_for_sweep = db.clone();
            runtime.spawn_blocking(move || {
                let mut roots: Vec<PathBuf> = Vec::new();
                if let Ok(settings) = db_for_sweep.get_settings() {
                    let dl = settings.default_download_dir.trim();
                    if !dl.is_empty() {
                        let p = PathBuf::from(dl);
                        if p.is_dir() {
                            roots.push(p);
                        }
                    }
                    for extra in settings.extra_library_dirs {
                        let trimmed = extra.trim();
                        if !trimmed.is_empty() {
                            let p = PathBuf::from(trimmed);
                            if p.is_dir() {
                                roots.push(p);
                            }
                        }
                    }
                }
                if !roots.is_empty() {
                    let swept = pipeline_for_sweep.sweep_orphan_work_dirs(&roots);
                    if swept > 0 {
                        info!("Async startup hygiene swept {swept} orphan pipeline work dir(s)");
                    }
                }
            });
        }

        Ok(Self {
            runtime,
            files_dir,
            cache_dir,
            native_lib_dir,
            db,
            event_sink,
            site,
            artwork,
            baidu,
            pipeline,
            library,
            audio,
            audio_hook_anchor: Some(audio_hook_anchor),
            cloud_stager,
            uac2,
            dual_storage,
            file_manager,
            lan_sync,
            pc_home,
            updater,
            cue_split_control: CueSplitControl::new(),
            sacd_extract_control: SacdExtractControl::new(),
            dff_remux_control: DffRemuxControl::new(),
            album_dr_control: AlbumDrControl::new(),
            integrity_cancel: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            dedup_cancel: crate::audio::full_dedup::DedupScanCancelToken::new(),
        })
    }

    /// Replace the active reverse-JNI [`EventSink`] across all event-emitting services.
    pub fn set_event_sink(&mut self, event_sink: Arc<dyn EventSink>) {
        self.artwork.set_event_sink(Arc::clone(&event_sink));
        self.pipeline.set_event_sink(Arc::clone(&event_sink));
        self.library.set_event_sink(Arc::clone(&event_sink));
        self.audio.set_event_sink(Arc::clone(&event_sink));
        self.uac2.set_event_sink(Some(Arc::clone(&event_sink)));
        self.event_sink = event_sink;
    }

    /// 4GB RAM Android `ComponentCallbacks2.onTrimMemory(level)` handler.
    pub fn on_trim_memory(&self, level: i32) -> RingTrimReport {
        self.cloud_stager.cancel_prestage();
        let report = self.audio.on_trim_memory(level);
        self.db.shrink_memory();
        crate::forensic::waveform::clear_waveform_cache();
        if level >= 15 {
            self.site.clear_cache();
            let booklets_dir = self.cache_dir.join("booklets");
            if booklets_dir.is_dir() {
                let _ = fs::remove_dir_all(&booklets_dir);
            }
        }
        report
    }

    /// Attach an Android USB-C UAC1/UAC2 DAC file descriptor and route audio capabilities.
    pub fn attach_usb_dac(
        &self,
        fd: i32,
        vid: u16,
        pid: u16,
        product_name: String,
    ) -> AppResult<UsbDacSessionInfo> {
        let _ = self.uac2.attach(fd, vid, pid, product_name)?;
        let info = self.apply_usb_hw_volume_policy_on_attach(vid, pid);
        self.apply_usb_session_to_audio(&info);
        self.sync_uac2_stream_state();
        Ok(info)
    }

    /// Apply per-`VID:PID` hardware volume memory or first-plug high-sensitivity IEM safe ceiling
    /// (`usb_hw_volume_safe_ceiling_db`, default `-24.0 dB`) immediately after a USB DAC attaches.
    pub fn apply_usb_hw_volume_policy_on_attach(&self, vid: u16, pid: u16) -> UsbDacSessionInfo {
        let hw = self.uac2.hardware_volume_state();
        if !hw.supported {
            return self.uac2.status();
        }
        if let Ok(Some((saved_raw, saved_muted))) = self.db.get_usb_dac_volume(vid, pid) {
            if let Ok(restored) = self.uac2.set_hardware_volume_raw(saved_raw) {
                if saved_muted && restored.mute_supported {
                    let _ = self.uac2.set_hardware_mute(true);
                }
            }
        } else {
            let settings = self.db.get_settings().unwrap_or_default();
            let safe_ceiling_db = if settings.usb_hw_volume_safe_ceiling_db.is_finite() {
                settings.usb_hw_volume_safe_ceiling_db.clamp(-60.0, 0.0)
            } else {
                -24.0
            };
            if settings.usb_hw_volume_guard_enabled && hw.current_db > safe_ceiling_db + 0.5 {
                let target_db = safe_ceiling_db.clamp(hw.min_db, hw.max_db);
                if let Ok(clamped) = self.uac2.set_hardware_volume_db(target_db) {
                    let _ = self.uac2.mark_safety_clamped_on_attach(true);
                    let _ = self
                        .db
                        .save_usb_dac_volume(vid, pid, clamped.current_raw, clamped.muted);
                }
            } else {
                let _ = self
                    .db
                    .save_usb_dac_volume(vid, pid, hw.current_raw, hw.muted);
            }
        }
        let info = self.uac2.status();
        self.apply_usb_session_to_audio(&info);
        info
    }

    /// Detach the active external USB DAC and revert routing to Built-in Direct DAC.
    pub fn detach_usb_dac(&self) -> AppResult<UsbDacSessionInfo> {
        let prev = self.audio.pause();
        let gen = self.audio.next_cloud_stream_generation();
        if prev.buffering {
            self.cloud_stager.cancel_active();
            self.audio.fail_or_cancel_buffering(gen, None);
        }
        let info = self.uac2.detach()?;
        let default_caps = HardwareAudioCapabilities::default();
        self.audio.update_hardware_capabilities(default_caps);
        self.audio.set_active_output_route(
            "builtin-dac",
            "Built-in Direct DAC",
            false,
            true,
            0,
        );
        Ok(info)
    }

    /// Return merged hardware audio capabilities combining built-in direct DAC + live USB UAC2.
    pub fn hardware_capabilities(&self) -> HardwareAudioCapabilities {
        let mut caps = self.audio.get_hardware_capabilities();
        let usb = self.uac2.status();
        if usb.connected {
            caps.active_output_mode = "usbUac2Exclusive".to_string();
            caps.device_id = format!("usb:{:04x}:{:04x}", usb.vid, usb.pid);
            caps.device_name = usb.product_name.clone();
            caps.is_usb_dac_connected = true;
            caps.usb_vendor_id = Some(usb.vid);
            caps.usb_product_id = Some(usb.pid);
            caps.uac2_exclusive_supported = true;
            if !usb.supported_sample_rates.is_empty() {
                caps.supported_sample_rates = usb.supported_sample_rates.clone();
            }
            if !usb.supported_bit_depths.is_empty() {
                caps.supported_bit_depths = usb.supported_bit_depths.clone();
            }
            caps.dop64_supported = usb.supports_dop
                && caps.supported_sample_rates.iter().any(|&r| r >= 176_400);
            caps.dop128_supported = usb.supports_dop
                && caps.supported_sample_rates.iter().any(|&r| r >= 352_800);
            caps.dop256_supported = usb.supports_dop
                && caps.supported_sample_rates.iter().any(|&r| r >= 705_600);
            caps.native_dsd_supported = usb.supports_native_dsd;
            caps.routed_sample_rate = usb.active_sample_rate;
            caps.hw_volume_supported = usb.hw_volume.supported;
            caps.hw_volume_muted = usb.hw_volume.muted;
            caps.hw_volume_cur_db = if usb.hw_volume.supported {
                usb.hw_volume.current_db
            } else {
                0.0
            };
            caps.hw_volume_min_db = usb.hw_volume.min_db;
            caps.hw_volume_max_db = usb.hw_volume.max_db;
            caps.hw_volume_step_db = usb.hw_volume.step_db;
            caps.probed_at = Utc::now().timestamp();
        }
        caps
    }

    fn apply_usb_session_to_audio(&self, info: &UsbDacSessionInfo) {
        let rates = if info.supported_sample_rates.is_empty() {
            vec![44_100, 48_000, 88_200, 96_000, 176_400, 192_000, 352_800, 384_000]
        } else {
            info.supported_sample_rates.clone()
        };
        let bit_depths = if info.supported_bit_depths.is_empty() {
            vec![16, 24, 32]
        } else {
            info.supported_bit_depths.clone()
        };
        let caps = HardwareAudioCapabilities {
            active_output_mode: "usbUac2Exclusive".to_string(),
            device_id: format!("usb:{:04x}:{:04x}", info.vid, info.pid),
            device_name: info.product_name.clone(),
            is_usb_dac_connected: true,
            usb_vendor_id: Some(info.vid),
            usb_product_id: Some(info.pid),
            direct_pcm_supported: true,
            uac2_exclusive_supported: true,
            dop64_supported: info.supports_dop && rates.iter().any(|&r| r >= 176_400),
            dop128_supported: info.supports_dop && rates.iter().any(|&r| r >= 352_800),
            dop256_supported: info.supports_dop && rates.iter().any(|&r| r >= 705_600),
            native_dsd_supported: info.supports_native_dsd,
            supported_sample_rates: rates,
            supported_bit_depths: bit_depths,
            max_channels: info.active_channels.max(2),
            routed_sample_rate: info.active_sample_rate,
            fixed_volume_0db: true,
            dsp_disabled: true,
            hw_volume_supported: info.hw_volume.supported,
            hw_volume_muted: info.hw_volume.muted,
            hw_volume_cur_db: if info.hw_volume.supported {
                info.hw_volume.current_db
            } else {
                0.0
            },
            hw_volume_min_db: info.hw_volume.min_db,
            hw_volume_max_db: info.hw_volume.max_db,
            hw_volume_step_db: info.hw_volume.step_db,
            probed_at: Utc::now().timestamp(),
        };
        self.audio.update_hardware_capabilities(caps);
        self.audio.set_active_output_route(
            &format!("usb:{:04x}:{:04x}", info.vid, info.pid),
            &info.product_name,
            true,
            true,
            info.active_sample_rate,
        );
    }

    fn sync_uac2_stream_state(&self) {
        if !self.uac2.is_attached() {
            return;
        }
        let is_playing = self.audio.is_playing_fast();
        let cfg = self.audio.active_stream_config();
        let mode = stream_mode_from_config(&cfg);
        let pull_weak = self.audio_hook_anchor.as_ref().map(Arc::downgrade);
        if let Err(err) = self.uac2.sync_active_stream(
            is_playing && cfg.active,
            cfg.sample_rate,
            cfg.bit_depth,
            cfg.channels,
            mode,
            move |out| {
                pull_weak
                    .as_ref()
                    .and_then(Weak::upgrade)
                    .map(|a| a.pull_audio_bytes(out))
                    .unwrap_or(0)
            },
        ) {
            warn!(
                "Failed syncing UAC2 ISO stream ({}Hz, {:?}): {}",
                cfg.sample_rate, mode, err
            );
        }
    }

    /// Central 1:1 command dispatcher matching EVERY constant in Kotlin `AppViewModel.NativeCommands`.
    pub fn dispatch_command(&self, cmd: &str, args_json: &str) -> AppResult<Value> {
        let trimmed_args = args_json.trim();
        let args: Value = if trimmed_args.is_empty() {
            Value::Object(serde_json::Map::new())
        } else {
            serde_json::from_str(trimmed_args)
                .map_err(|e| AppError::InvalidInput(format!("命令参数 JSON 无效 ({cmd}): {e}")))?
        };

        match cmd.trim() {
            // ================================================================
            // 1. Online Hi-Res Catalog & Site Auth (`site_*`)
            // ================================================================
            "site_fetch_catalog" => self.cmd_site_fetch_catalog(&args),
            "site_fetch_catalog_url" => self.cmd_site_fetch_catalog_url(&args),
            "site_fetch_album_detail" => self.cmd_site_fetch_album_detail(&args),
            "site_login" => {
                let phone = req_str(&args, &["phone"])?;
                let password = req_str(&args, &["password"])?;
                let remember = opt_bool(&args, &["remember"]).unwrap_or(true);
                let st = self
                    .runtime
                    .block_on(self.site.login(&phone, &password, remember))?;
                to_json(st)
            }
            "site_import_cookies" => {
                let cookie_header = req_str(&args, &["cookieHeader", "cookies"])?;
                let st = self
                    .runtime
                    .block_on(self.site.import_webview_cookies(&cookie_header))?;
                to_json(st)
            }
            "site_logout" => {
                self.runtime.block_on(self.site.logout())?;
                to_json(SiteAuthStatus {
                    logged_in: false,
                    phone_masked: None,
                    checked_at: Utc::now().timestamp(),
                })
            }
            "site_auth_status" => {
                let st = self.runtime.block_on(self.site.auth_status())?;
                to_json(st)
            }
            "site_check_new_releases" => {
                let notice = self.runtime.block_on(self.site.check_new_releases())?;
                to_json(notice)
            }
            "site_export_rules" => {
                let rules = self.site.export_rules_json()?;
                to_json(rules)
            }
            "site_import_rules" => {
                let rules_json = req_str(&args, &["rulesJson", "json"])?;
                let rules = self.site.import_rules_json(&rules_json)?;
                to_json(rules)
            }
            "site_reset_rules" => {
                let rules = self.site.reset_rules()?;
                to_json(rules)
            }

            // ================================================================
            // 2. Baidu Netdisk SVIP & Cloud Streaming (`baidu_*` + cloud play)
            // ================================================================
            "baidu_get_config" => to_json(self.baidu.get_config()?),
            "baidu_save_config" => {
                let app_key = opt_str(&args, &["appKey"]).unwrap_or_default();
                let secret_key = opt_str(&args, &["secretKey"]);
                let app_dir_name = opt_str(&args, &["appDirName"]);
                let cfg = self.baidu.save_config(
                    &app_key,
                    secret_key.as_deref(),
                    app_dir_name.as_deref(),
                )?;
                to_json(cfg)
            }
            "baidu_auth_status" => {
                let st = self.runtime.block_on(self.baidu.get_status())?;
                to_json(st)
            }
            "baidu_start_oauth" => {
                let use_oob = opt_bool(&args, &["useOob"]).unwrap_or(true);
                let res = self.runtime.block_on(
                    self.baidu
                        .start_oauth(use_oob, Some(Arc::clone(&self.event_sink))),
                )?;
                to_json(res)
            }
            "baidu_complete_oauth_code" => {
                let code = req_str(&args, &["code"])?;
                let redirect_uri = opt_str(&args, &["redirectUri"]);
                let st = self.runtime.block_on(
                    self.baidu
                        .complete_oauth_code(&code, redirect_uri.as_deref()),
                )?;
                emit_event(self.event_sink.as_ref(), "baidu:oauth-updated", &st);
                to_json(st)
            }
            "baidu_import_cookies" => {
                let cookie_header = req_str(&args, &["cookieHeader", "cookies"])?;
                let st = self
                    .runtime
                    .block_on(self.baidu.import_web_cookies(&cookie_header))?;
                emit_event(self.event_sink.as_ref(), "baidu:oauth-updated", &st);
                to_json(st)
            }
            "baidu_disconnect" => {
                self.baidu.disconnect()?;
                let st = BaiduAuthStatus::default();
                emit_event(self.event_sink.as_ref(), "baidu:oauth-updated", &st);
                to_json(st)
            }
            "baidu_preview_share" => {
                let share_url = req_str(&args, &["shareUrl", "url"])?;
                let share_pwd = opt_str(&args, &["sharePwd", "pwd"]);
                let preview = self
                    .runtime
                    .block_on(self.baidu.list_share_files(&share_url, share_pwd.as_deref()))?;
                let _ = crate::baidu::transfer::persist_rotated_cookies_to_db(&self.db);
                to_json(preview)
            }
            "playback_play_cloud_stream" => self.cmd_play_cloud_stream(&args),
            "play_cloud_stream_queue" => self.cmd_play_cloud_stream_queue(&args),
            "playback_play_web_audition" => self.cmd_play_web_audition(&args),
            "playback_cancel_cloud_stream" => {
                let gen = self.audio.next_cloud_stream_generation();
                self.cloud_stager.cancel_active();
                self.audio.fail_or_cancel_buffering(gen, None);
                to_json(self.audio.get_state_slim())
            }

            // ================================================================
            // 3. Persistent Download & Extraction Pipeline (`pipeline_*`)
            // ================================================================
            "pipeline_list_tasks" => to_json(self.pipeline.list_tasks()?),
            "pipeline_enqueue" => {
                let req: EnqueueTaskRequest = serde_json::from_value(args).map_err(|e| {
                    AppError::InvalidInput(format!("解析下载入队请求失败: {e}"))
                })?;
                let task = self.pipeline.enqueue_album(req)?;
                to_json(task)
            }
            "pipeline_pause" => {
                let task_id = req_str(&args, &["taskId", "id"])?;
                self.pipeline.pause_task(&task_id)?;
                Ok(json!({ "paused": true, "taskId": task_id }))
            }
            "pipeline_pause_all" => Ok(json!({ "paused": self.pipeline.pause_all()? })),
            "pipeline_resume" => {
                let task_id = req_str(&args, &["taskId", "id"])?;
                self.pipeline.resume_task(&task_id)?;
                Ok(json!({ "resumed": true, "taskId": task_id }))
            }
            "pipeline_resume_all" => Ok(json!({ "resumed": self.pipeline.resume_all()? })),
            "pipeline_retry" => {
                let task_id = req_str(&args, &["taskId", "id"])?;
                self.pipeline.retry_task(&task_id)?;
                Ok(json!({ "retried": true, "taskId": task_id }))
            }
            "pipeline_cancel" => {
                let task_id = req_str(&args, &["taskId", "id"])?;
                let delete_files =
                    opt_bool(&args, &["deleteFiles", "deleteOutputFiles"]).unwrap_or(false);
                self.pipeline.delete_task_with_files(&task_id, delete_files)?;
                Ok(json!({ "cancelled": true, "taskId": task_id }))
            }
            "pipeline_delete_task" => {
                let task_id = req_str(&args, &["taskId", "id"])?;
                let delete_files = opt_bool(
                    &args,
                    &["deleteFiles", "deleteOutputFiles", "deleteFile"],
                )
                .unwrap_or(false);
                self.pipeline.delete_task_with_files(&task_id, delete_files)?;
                Ok(json!({ "deleted": true }))
            }
            "pipeline_submit_password" => {
                let task_id = req_str(&args, &["taskId", "id"])?;
                let password = req_str(&args, &["password"])?;
                self.pipeline.submit_manual_password(&task_id, password)?;
                Ok(json!({ "submitted": true, "taskId": task_id }))
            }
            "pipeline_clear_completed" => {
                let cleared = self.pipeline.clear_completed()?;
                Ok(json!({ "cleared": cleared }))
            }

            // ================================================================
            // 4. Unified Local + MicroSD Music Library (`library_*`)
            // ================================================================
            "library_scan" => {
                if let Some(mounted_hints) = opt_string_vec(&args, &["mountedRoots"]) {
                    crate::ecosystem::register_mounted_storage_hints(&mounted_hints);
                }
                let roots = opt_string_vec(&args, &["roots"]);
                let summary = if let Some(ref custom_roots) = roots {
                    if !custom_roots.is_empty() {
                        let paths: Vec<PathBuf> = custom_roots.iter().map(PathBuf::from).collect();
                        self.library.scan_roots(&paths)?
                    } else {
                        self.library.scan_all()?
                    }
                } else {
                    self.library.scan_all()?
                };
                self.site.invalidate_caches();
                to_json(summary)
            }
            "library_cancel_scan" => {
                self.library.cancel_scan();
                Ok(json!({ "cancelled": true }))
            }
            "library_search_omni" => {
                let query = opt_str(&args, &["query", "keyword"]).unwrap_or_default();
                let artist_limit = opt_u64(&args, &["artistLimit", "limitPerGroup", "limit"])
                    .unwrap_or(12)
                    .clamp(1, 50) as usize;
                let album_limit = opt_u64(&args, &["albumLimit", "limitPerGroup", "limit"])
                    .unwrap_or(12)
                    .clamp(1, 50) as usize;
                let track_limit = opt_u64(&args, &["trackLimit", "limitPerGroup", "limit"])
                    .unwrap_or(24)
                    .clamp(1, 100) as usize;
                let res = self
                    .db
                    .search_library_omni(&query, artist_limit, album_limit, track_limit)?;
                to_json(res)
            }
            "library_list_albums" => {
                let format_filter = opt_str(&args, &["formatFilter", "filter"]);
                let query = opt_str(&args, &["query"]);
                let favorites_only = opt_bool(&args, &["favoritesOnly"]).unwrap_or(false);
                let albums = self.library.list_albums_filtered(
                    format_filter.as_deref(),
                    query.as_deref(),
                    favorites_only,
                )?;
                to_json(albums)
            }
            "library_get_album_brief" => {
                let album_id = req_str(&args, &["albumId", "id"])?;
                let brief = self
                    .db
                    .get_album_brief(&album_id)
                    .map_err(AppError::Internal)?;
                to_json(brief)
            }
            "library_list_albums_paged" => {
                let res_tier = opt_str(&args, &["resTier"]);
                let container = opt_str(&args, &["container"]);
                let format_filter = opt_str(&args, &["formatFilter", "filter"]);
                let query = opt_str(&args, &["query"]);
                let favorites_only = opt_bool(&args, &["favoritesOnly"]).unwrap_or(false);
                let sort_mode = opt_str(&args, &["sortMode", "sort"]);
                let offset = opt_u64(&args, &["offset"]).unwrap_or(0) as u32;
                let limit = opt_u64(&args, &["limit"]).unwrap_or(100) as u32;
                let (items, total) = self
                    .db
                    .list_albums_paged_v3_enriched(
                        res_tier.as_deref(),
                        container.as_deref(),
                        format_filter.as_deref(),
                        query.as_deref(),
                        favorites_only,
                        sort_mode.as_deref(),
                        offset,
                        limit,
                    )
                    .map_err(AppError::Internal)?;
                let alpha_buckets = self.db.compute_album_alpha_buckets(
                    res_tier.as_deref(),
                    container.as_deref(),
                    format_filter.as_deref(),
                    query.as_deref(),
                    favorites_only,
                    sort_mode.as_deref(),
                )?;
                Ok(json!({
                    "items": items,
                    "total": total,
                    "offset": offset,
                    "limit": limit,
                    "alphaBuckets": alpha_buckets,
                }))
            }
            "library_list_owned_digests" => {
                let digests = self
                    .db
                    .list_owned_album_digests()
                    .map_err(AppError::Internal)?;
                to_json(digests)
            }
            "library_list_album_tracks" => {
                let album_id = req_str(&args, &["albumId", "id"])?;
                let tracks = self.library.get_album_tracks(&album_id)?;
                to_json(tracks)
            }
            "library_list_tracks_paged" => {
                let res_tier = opt_str(&args, &["resTier"]);
                let container = opt_str(&args, &["container"]);
                let query = opt_str(&args, &["query"]);
                let format_filter = opt_str(&args, &["formatFilter", "filter"]);
                let sort_mode = opt_str(&args, &["sortMode", "sort"]);
                let offset = opt_u64(&args, &["offset"]).unwrap_or(0) as u32;
                let limit = opt_u64(&args, &["limit"]).unwrap_or(120) as u32;
                let page = self.db.list_tracks_paged_v3(
                    res_tier.as_deref(),
                    container.as_deref(),
                    query.as_deref(),
                    format_filter.as_deref(),
                    sort_mode.as_deref(),
                    offset,
                    limit,
                )?;
                to_json(page)
            }
            "library_track_alpha_buckets" => {
                let res_tier = opt_str(&args, &["resTier"]);
                let container = opt_str(&args, &["container"]);
                let query = opt_str(&args, &["query"]);
                let format_filter = opt_str(&args, &["formatFilter", "filter"]);
                let sort_mode = opt_str(&args, &["sortMode", "sort"]);
                to_json(self.db.compute_track_alpha_buckets_v3(
                    res_tier.as_deref(),
                    container.as_deref(),
                    query.as_deref(),
                    format_filter.as_deref(),
                    sort_mode.as_deref(),
                )?)
            }
            "library_list_artists_summary" => {
                let dimension = opt_str(&args, &["dimension", "dim"]);
                let query = opt_str(&args, &["query"]);
                let sort = opt_str(&args, &["sort", "sortMode"]);
                let offset = opt_u64(&args, &["offset"]).unwrap_or(0) as usize;
                let limit = opt_u64(&args, &["limit"]).unwrap_or(120) as usize;
                let (items, total) = self
                    .db
                    .list_dimension_summary_sorted_with_total(
                        dimension.as_deref(),
                        query.as_deref(),
                        sort.as_deref(),
                        offset,
                        limit,
                    )
                    .map_err(AppError::Internal)?;
                let alpha_buckets = self
                    .db
                    .compute_dimension_alpha_buckets(dimension.as_deref(), query.as_deref())?;
                Ok(json!({
                    "dimension": dimension.unwrap_or_else(|| "artist".to_string()),
                    "items": items,
                    "total": total,
                    "offset": offset,
                    "limit": limit,
                    "alphaBuckets": alpha_buckets,
                }))
            }
            "library_list_artist_albums" => {
                let dimension = opt_str(&args, &["dimension", "dim"]);
                let artist = req_str(&args, &["artist", "name"])?;
                let mut albums = self
                    .db
                    .list_dimension_albums_enriched(dimension.as_deref(), &artist)
                    .map_err(AppError::Internal)?;
                if let Some(offset) = opt_u64(&args, &["offset"]).map(|n| n as usize) {
                    if offset > 0 {
                        if offset >= albums.len() {
                            albums.clear();
                        } else {
                            albums.drain(..offset);
                        }
                    }
                }
                if let Some(limit) = opt_u64(&args, &["limit"]).map(|n| n as usize) {
                    if limit > 0 && albums.len() > limit {
                        albums.truncate(limit);
                    }
                }
                to_json(albums)
            }
            "library_list_artist_tracks" => {
                let dimension = opt_str(&args, &["dimension", "dim"]);
                let artist = req_str(&args, &["artist", "name"])?;
                let offset = opt_u64(&args, &["offset"]).unwrap_or(0) as usize;
                let limit = opt_u64(&args, &["limit"]).unwrap_or(500) as usize;
                let tracks = self
                    .db
                    .list_dimension_tracks(dimension.as_deref(), &artist, offset, limit)
                    .map_err(AppError::Internal)?;
                to_json(tracks)
            }
            "library_play_folder_prefix" => {
                let folder_path = req_str(&args, &["folderPath", "path", "prefix"])?;
                let limit = opt_u64(&args, &["limit"]).unwrap_or(500) as usize;
                let tracks = self
                    .db
                    .list_tracks_by_folder_prefix(&folder_path, limit)
                    .map_err(AppError::Internal)?;
                if tracks.is_empty() {
                    return Err(AppError::NotFound(format!(
                        "目录 '{folder_path}' 下没有已索引的可播放曲目"
                    )));
                }
                let state = self.audio.play_queue(tracks, 0)?;
                self.sync_uac2_stream_state();
                let _ = self.audio.save_session();
                to_json(state)
            }
            "library_preview_tag_filename_norm" => {
                let album_id = req_str(&args, &["albumId", "id"])?;
                let dir_str = opt_str(&args, &["direction", "mode"])
                    .unwrap_or_else(|| "tags_to_filename".to_string());
                let direction = crate::audio::tag_filename_norm::NormDirection::parse(&dir_str)?;
                let template = opt_str(&args, &["template"]);
                let preview = crate::audio::tag_filename_norm::preview_album_normalization(
                    &self.db,
                    &album_id,
                    direction,
                    template.as_deref(),
                )?;
                to_json(preview)
            }
            "library_apply_tag_filename_norm" => {
                let album_id = req_str(&args, &["albumId", "id"])?;
                let dir_str = opt_str(&args, &["direction", "mode"])
                    .unwrap_or_else(|| "tags_to_filename".to_string());
                let direction = crate::audio::tag_filename_norm::NormDirection::parse(&dir_str)?;
                let template = opt_str(&args, &["template"]);
                let res = crate::audio::tag_filename_norm::apply_album_normalization(
                    &self.db,
                    &album_id,
                    direction,
                    template.as_deref(),
                )?;
                to_json(res)
            }
            "library_find_alternate_masterings" => {
                let track_id = opt_str(&args, &["trackId", "id"]).unwrap_or_default();
                let file_path = opt_str(&args, &["filePath", "path"]).unwrap_or_default();
                let title = opt_str(&args, &["title"]).unwrap_or_default();
                let artist = opt_str(&args, &["artist"]).unwrap_or_default();
                let work_key = opt_str(&args, &["workKey"]).unwrap_or_default();
                let id_or_path = if !track_id.is_empty() {
                    track_id.as_str()
                } else {
                    file_path.as_str()
                };
                let alts = self
                    .db
                    .find_alternate_masterings_for_track(id_or_path, &title, &artist, &work_key)
                    .map_err(AppError::Internal)?;
                to_json(alts)
            }
            "library_list_play_history" => {
                let offset = opt_u64(&args, &["offset"]).unwrap_or(0) as usize;
                let limit = opt_u64(&args, &["limit"]).unwrap_or(100) as usize;
                let rows = self
                    .db
                    .list_play_history(offset, limit)
                    .map_err(AppError::Internal)?;
                to_json(rows)
            }
            "library_list_most_played_tracks" => {
                let offset = opt_u64(&args, &["offset"]).unwrap_or(0) as usize;
                let limit = opt_u64(&args, &["limit"]).unwrap_or(100) as usize;
                let rows = self
                    .db
                    .list_most_played_tracks(offset, limit)
                    .map_err(AppError::Internal)?;
                to_json(rows)
            }
            "library_play_filtered" => {
                let start_track_id = opt_str(&args, &["startTrackId", "trackId", "id"]);
                let res_tier = opt_str(&args, &["resTier"]);
                let container = opt_str(&args, &["container"]);
                let query = opt_str(&args, &["query"]);
                let format_filter = opt_str(&args, &["formatFilter", "filter"]);
                let sort_mode = opt_str(&args, &["sortMode", "sort"]);
                let mut tracks = self.db.list_filtered_tracks_for_queue_v3(
                    res_tier.as_deref(),
                    container.as_deref(),
                    query.as_deref(),
                    format_filter.as_deref(),
                    sort_mode.as_deref(),
                )?;
                let start_idx = if let Some(ref tid) = start_track_id {
                    if let Some(pos) = tracks.iter().position(|t| t.id == *tid) {
                        pos
                    } else if let Some(target) = self.db.get_local_track(tid)? {
                        tracks.insert(0, target);
                        0
                    } else {
                        0
                    }
                } else {
                    0
                };
                if tracks.is_empty() {
                    return Err(AppError::NotFound(
                        "当前筛选条件下没有可播放的曲目".to_string(),
                    ));
                }
                let state = self.audio.play_queue(tracks, start_idx)?;
                self.sync_uac2_stream_state();
                let _ = self.audio.save_session();
                to_json(state)
            }
            "library_list_favorite_tracks" => to_json(self.library.list_favorite_tracks()?),
            "library_browse_folders" => {
                let opt_path = opt_str(&args, &["path", "folderPath"]);
                to_json(self.library.browse_indexed_folders(opt_path.as_deref())?)
            }
            "library_delete_batch" => {
                let track_ids = opt_string_vec(&args, &["trackIds"]).unwrap_or_default();
                let album_ids = opt_string_vec(&args, &["albumIds"]).unwrap_or_default();
                let delete_files = opt_bool(
                    &args,
                    &["deleteFiles", "deletePhysicalFiles", "deleteFile"],
                )
                .unwrap_or(false);
                let res = self.library.delete_batch(
                    &track_ids,
                    &album_ids,
                    delete_files,
                    Some(&self.audio),
                )?;
                self.sync_uac2_stream_state();
                self.site.invalidate_caches();
                let _ = self.audio.save_session();
                to_json(res)
            }
            "library_update_track_meta" => {
                let req: UpdateLocalTrackMetaRequest =
                    serde_json::from_value(args).map_err(|e| {
                        AppError::InvalidInput(format!("解析单曲标签更新请求失败: {e}"))
                    })?;
                to_json(self.library.update_track_meta(req)?)
            }
            "library_toggle_album_favorite" => {
                let album_id = req_str(&args, &["albumId", "id"])?;
                let is_fav = self.library.toggle_album_favorite(&album_id)?;
                Ok(json!({ "albumId": album_id, "isFavorite": is_fav }))
            }
            "library_toggle_track_favorite" => {
                let track_id = req_str(&args, &["trackId", "id"])?;
                let is_fav = self.library.toggle_track_favorite(&track_id)?;
                Ok(json!({ "trackId": track_id, "isFavorite": is_fav }))
            }
            "library_delete_album" => {
                let album_id = req_str(&args, &["albumId", "id"])?;
                let delete_files =
                    opt_bool(&args, &["deleteFiles", "deletePhysicalFiles"]).unwrap_or(false);
                let res =
                    self.library
                        .delete_album(&album_id, delete_files, Some(&self.audio))?;
                self.sync_uac2_stream_state();
                self.site.invalidate_caches();
                let _ = self.audio.save_session();
                to_json(res)
            }
            "library_delete_track" => {
                let track_id = req_str(&args, &["trackId", "id"])?;
                let delete_file =
                    opt_bool(&args, &["deleteFile", "deleteFiles", "deletePhysicalFiles"])
                        .unwrap_or(false);
                let res =
                    self.library
                        .delete_track(&track_id, delete_file, Some(&self.audio))?;
                self.sync_uac2_stream_state();
                self.site.invalidate_caches();
                let _ = self.audio.save_session();
                to_json(res)
            }
            "library_update_album_meta" => {
                let req: UpdateLocalAlbumMetaRequest = serde_json::from_value(args).map_err(|e| {
                    AppError::InvalidInput(format!("解析专辑元数据更新请求失败: {e}"))
                })?;
                let updated = self.library.update_album_meta(req)?;
                to_json(updated)
            }
            "library_play_stats" => to_json(self.library.list_album_play_stats()?),
            "library_prune_missing" => {
                let res = self.library.prune_missing_entries()?;
                self.site.invalidate_caches();
                to_json(res)
            }
            "library_scan_full_dedup" => {
                let opts = serde_json::from_value::<crate::audio::full_dedup::DedupScanOptions>(
                    args,
                )
                .unwrap_or_default();
                self.dedup_cancel.reset();
                let report = crate::audio::full_dedup::scan_full_library_dedup_with_options(
                    &self.db,
                    opts,
                    &self.dedup_cancel,
                    |ev| {
                        emit_event(
                            self.event_sink.as_ref(),
                            crate::audio::full_dedup::DEDUP_SCAN_PROGRESS_EVENT,
                            &ev,
                        );
                    },
                )?;
                to_json(report)
            }
            "library_cancel_dedup_scan" => {
                self.dedup_cancel.cancel();
                Ok(json!(true))
            }
            "library_execute_dedup_cleanup" => {
                let req: crate::audio::full_dedup::DedupCleanupRequest =
                    serde_json::from_value(args).map_err(|e| {
                        AppError::InvalidInput(format!("解析去重清理请求失败: {e}"))
                    })?;
                let res = crate::audio::full_dedup::execute_dedup_cleanup(
                    &self.library,
                    &self.db,
                    &self.audio,
                    &req,
                )?;
                self.sync_uac2_stream_state();
                self.site.invalidate_caches();
                if res.deleted_tracks > 0 || res.deleted_albums > 0 || res.files_deleted > 0 {
                    crate::forensic::waveform::clear_waveform_cache();
                }
                let _ = self.audio.save_session();
                to_json(res)
            }

            // ================================================================
            // 5. Playlists & M3U8 Export (`playlist_*`)
            // ================================================================
            "playlist_list" => to_json(self.library.list_playlists()?),
            "playlist_tracks" => {
                let playlist_id = req_str(&args, &["playlistId", "id"])?;
                to_json(self.library.get_playlist_tracks(&playlist_id)?)
            }
            "playlist_create" => {
                let name = req_str(&args, &["name"])?;
                let mut pl = self.library.create_playlist(&name)?;
                if let Some(track_ids) = opt_string_vec(&args, &["trackIds"]) {
                    if !track_ids.is_empty() {
                        pl.track_count = self
                            .db
                            .add_tracks_to_playlist_batch(&pl.id, &track_ids)
                            .unwrap_or(0);
                    }
                }
                to_json(pl)
            }
            "playlist_rename" => {
                let playlist_id = req_str(&args, &["playlistId", "id"])?;
                let name = req_str(&args, &["name", "newName"])?;
                self.library.rename_playlist(&playlist_id, &name)?;
                Ok(json!({ "renamed": true }))
            }
            "playlist_delete" => {
                let playlist_id = req_str(&args, &["playlistId", "id"])?;
                self.library.delete_playlist(&playlist_id)?;
                Ok(json!({ "deleted": true }))
            }
            "playlist_add_tracks" | "playlist_add_track" => {
                let playlist_id = req_str(&args, &["playlistId", "id"])?;
                let mut ids = opt_string_vec(&args, &["trackIds"]).unwrap_or_default();
                if ids.is_empty() {
                    if let Some(single) = opt_str(&args, &["trackId"]) {
                        ids.push(single);
                    }
                }
                if ids.is_empty() {
                    return Err(AppError::InvalidInput(
                        "缺少待添加曲目 ID (trackIds / trackId)".to_string(),
                    ));
                }
                let added = self.db.add_tracks_to_playlist_batch(&playlist_id, &ids)?;
                Ok(json!({ "added": added }))
            }
            "playlist_remove_track" => {
                let playlist_id = req_str(&args, &["playlistId"])?;
                let track_id = req_str(&args, &["trackId"])?;
                self.library.remove_from_playlist(&playlist_id, &track_id)?;
                Ok(json!({ "removed": true }))
            }
            "playlist_export_m3u8" => {
                let output_path = req_str(&args, &["outputPath", "destPath"])?;
                let name = opt_str(&args, &["name", "playlistName"])
                    .unwrap_or_else(|| "HiResDesk Queue".to_string());
                let tracks: Vec<LocalTrack> =
                    if let Some(track_ids) = opt_string_vec(&args, &["trackIds"]) {
                        self.resolve_tracks_by_ids(&track_ids)
                    } else if let Some(pid) = opt_str(&args, &["playlistId"]) {
                        self.library.get_playlist_tracks(&pid)?
                    } else {
                        self.audio.get_queue_snapshot().1
                    };
                let count = export_tracks_to_m3u8(&name, &tracks, Path::new(&output_path))?;
                Ok(json!({ "exportedTracks": count, "outputPath": output_path }))
            }
            "playlist_save_current_queue" => {
                let name = req_str(&args, &["name"])?;
                let ids = self.audio.queue_track_ids_snapshot();
                if ids.is_empty() {
                    return Err(AppError::InvalidInput("当前播放队列为空".to_string()));
                }
                let mut pl = self.library.create_playlist(&name)?;
                pl.track_count = self
                    .db
                    .add_tracks_to_playlist_batch(&pl.id, &ids)
                    .unwrap_or(0);
                to_json(pl)
            }
            "playlist_export_current_queue_m3u8" => {
                let dest_path = req_str(&args, &["destPath", "outputPath", "path"])?;
                let name = opt_str(&args, &["name", "playlistName"])
                    .unwrap_or_else(|| "HiResDesk Queue".to_string());
                let (_rev, queue, _idx) = self.audio.get_queue_snapshot();
                let count = export_tracks_to_m3u8(&name, &queue, Path::new(&dest_path))?;
                Ok(json!({ "exportedTracks": count, "outputPath": dest_path }))
            }

            // ================================================================
            // 6. Bit-Perfect Playback & Queue Controls (`playback_*`)
            // ================================================================
            "playback_get_state" => to_json(self.audio.get_state_slim()),
            "playback_get_queue_window" => {
                let offset = opt_u64(&args, &["offset"]).unwrap_or(0) as usize;
                let limit = opt_u64(&args, &["limit"]).unwrap_or(40) as usize;
                Ok(self.audio.get_queue_window(offset, limit))
            }
            "audio_complete_hardware_drain" => {
                let reason = opt_str(&args, &["reason"]).unwrap_or_default();
                let accepted = self.audio.complete_hardware_drain(&reason);
                Ok(json!({ "accepted": accepted, "reason": reason }))
            }
            "playback_get_queue" => {
                let (rev, queue, idx) = self.audio.get_queue_snapshot();
                Ok(json!({
                    "queueRevision": rev,
                    "queueIndex": idx,
                    "queueTotal": queue.len(),
                    "queue": queue,
                }))
            }
            "playback_play_album" => {
                let album_id = req_str(&args, &["albumId", "id"])?;
                let start_track_id = opt_str(&args, &["startTrackId", "trackId"]);
                let state = self
                    .audio
                    .play_album(&album_id, start_track_id.as_deref())?;
                self.sync_uac2_stream_state();
                let _ = self.audio.save_session();
                to_json(state)
            }
            "playback_play_track" => self.cmd_playback_play_track(&args),
            "playback_play_next" => {
                let track_ids = opt_string_vec(&args, &["trackIds"]).unwrap_or_default();
                let tracks = self.resolve_tracks_by_ids(&track_ids);
                if tracks.is_empty() {
                    return Err(AppError::NotFound("未找到可插队的本地曲目".to_string()));
                }
                let state = self.audio.play_next(tracks)?;
                self.sync_uac2_stream_state();
                let _ = self.audio.save_session();
                to_json(state)
            }
            "playback_append_queue" => {
                let track_ids = opt_string_vec(&args, &["trackIds"]).unwrap_or_default();
                let tracks = self.resolve_tracks_by_ids(&track_ids);
                if tracks.is_empty() {
                    return Err(AppError::NotFound("未找到可追加的本地曲目".to_string()));
                }
                let state = self.audio.append_to_queue(tracks)?;
                self.sync_uac2_stream_state();
                let _ = self.audio.save_session();
                to_json(state)
            }
            "playback_move_queue" => {
                let from_idx = opt_u64(&args, &["fromIndex", "from"]).ok_or_else(|| {
                    AppError::InvalidInput("缺少 fromIndex 参数".to_string())
                })? as usize;
                let to_idx = opt_u64(&args, &["toIndex", "to"]).ok_or_else(|| {
                    AppError::InvalidInput("缺少 toIndex 参数".to_string())
                })? as usize;
                let state = self.audio.move_queue_item(from_idx, to_idx)?;
                let _ = self.audio.save_session();
                to_json(state)
            }
            "playback_coalesce_clock_domain" => {
                let res = self.audio.coalesce_upcoming_queue_by_clock_domain()?;
                let _ = self.audio.save_session();
                Ok(res)
            }
            "playback_list_bookmarks" => {
                let track_id = req_str(&args, &["trackId", "id"])?;
                let items = self
                    .db
                    .list_track_bookmarks(&track_id)
                    .map_err(AppError::Database)?;
                to_json(items)
            }
            "playback_add_bookmark" => {
                let track_id = req_str(&args, &["trackId", "id"])?;
                let position_secs = opt_f64(&args, &["positionSecs", "position"])
                    .or_else(|| opt_f64(&args, &["positionMs"]).map(|ms| ms / 1000.0))
                    .unwrap_or(0.0);
                let label = opt_str(&args, &["label", "name"]).unwrap_or_default();
                let bm = self
                    .db
                    .upsert_track_bookmark(&track_id, position_secs, &label)
                    .map_err(AppError::Database)?;
                to_json(bm)
            }
            "playback_delete_bookmark" => {
                let bookmark_id = req_str(&args, &["bookmarkId", "id"])?;
                let removed = self
                    .db
                    .delete_track_bookmark(&bookmark_id)
                    .map_err(AppError::Database)?;
                Ok(json!({ "deleted": removed, "id": bookmark_id }))
            }
            "playback_remove_queue" => {
                let idx = opt_u64(&args, &["index"]).ok_or_else(|| {
                    AppError::InvalidInput("缺少 index 参数".to_string())
                })? as usize;
                let state = self.audio.remove_queue_index(idx)?;
                self.sync_uac2_stream_state();
                let _ = self.audio.save_session();
                to_json(state)
            }
            "playback_clear_queue" => {
                self.cloud_stager.cancel_prestage();
                crate::audio::progressive_source::clear_wireless_track_sources();
                let state = self.audio.clear_queue();
                self.sync_uac2_stream_state();
                let _ = self.audio.save_session();
                to_json(state)
            }
            "playback_jump_queue" => {
                let idx = opt_u64(&args, &["index", "queueIndex"]).ok_or_else(|| {
                    AppError::InvalidInput("缺少 index 参数".to_string())
                })? as usize;
                let state = self.audio.jump_to_queue_index(idx)?;
                self.sync_uac2_stream_state();
                let _ = self.audio.save_session();
                to_json(state)
            }
            "playback_play" => {
                let state = self.audio.resume()?;
                self.sync_uac2_stream_state();
                to_json(state)
            }
            "playback_pause" => {
                let state = self.audio.pause();
                self.sync_uac2_stream_state();
                let _ = self.audio.save_session();
                to_json(state)
            }
            "playback_stop" => {
                self.cloud_stager.cancel_prestage();
                let state = self.audio.stop();
                self.sync_uac2_stream_state();
                let _ = self.audio.save_session();
                to_json(state)
            }
            "playback_toggle" => {
                let state = self.audio.toggle_play()?;
                self.sync_uac2_stream_state();
                let _ = self.audio.save_session();
                to_json(state)
            }
            "playback_next" => {
                let state = self.audio.next_track()?;
                self.sync_uac2_stream_state();
                let _ = self.audio.save_session();
                to_json(state)
            }
            "playback_prev" => {
                let state = self.audio.prev_track()?;
                self.sync_uac2_stream_state();
                let _ = self.audio.save_session();
                to_json(state)
            }
            "playback_seek" => {
                let pos = opt_f64(&args, &["positionSecs", "position", "secs"]).unwrap_or(0.0);
                let state = self.audio.seek(pos)?;
                let _ = self.audio.save_session();
                to_json(state)
            }
            "playback_set_loop_mode" => {
                let mode = req_str(&args, &["mode", "loopMode"])?;
                let state = self.audio.set_loop_mode(&mode);
                let _ = self.audio.save_session();
                to_json(state)
            }
            "playback_set_graceful_stop" => {
                let mode = req_str(&args, &["mode", "gracefulStopMode"])?;
                let state = self.audio.set_graceful_stop(&mode);
                to_json(state)
            }
            "playback_save_session" => {
                self.audio.save_session()?;
                Ok(json!({ "saved": true }))
            }
            "playback_delete_current" => {
                let track_id = opt_str(&args, &["trackId", "id"]);
                let file_path = opt_str(&args, &["filePath", "path"]);
                let cue_path = opt_str(&args, &["cuePath"]);
                let scope = opt_str(&args, &["scope", "mode"])
                    .unwrap_or_else(|| "singleTrack".to_string());
                let delete_files = opt_bool(
                    &args,
                    &["deletePhysicalFiles", "deleteFiles", "deleteFile"],
                )
                .unwrap_or(true);
                let res = self.library.delete_now_playing_target(
                    track_id.as_deref(),
                    file_path.as_deref(),
                    cue_path.as_deref(),
                    &scope,
                    delete_files,
                    &self.audio,
                )?;
                self.sync_uac2_stream_state();
                self.site.invalidate_caches();
                let _ = self.audio.save_session();
                to_json(res)
            }

            // ================================================================
            // 7. Pressing A/B Blind Master Comparator (`ab_*`)
            // ================================================================
            "ab_get_state" => to_json(self.audio.ab_state()),
            "ab_set_slot" => {
                let slot = req_str(&args, &["slot"])?;
                let track_id = req_str(&args, &["trackId", "id"])?;
                let edition_label = opt_str(&args, &["editionLabel"]);
                let track = self
                    .db
                    .get_local_track(&track_id)?
                    .ok_or_else(|| AppError::NotFound(format!("未找到曲目: {track_id}")))?;
                let state = if slot.trim().eq_ignore_ascii_case("B") {
                    self.audio.ab_set_track_b(track, edition_label)?
                } else {
                    self.audio.ab_set_track_a(track, edition_label)?
                };
                to_json(state)
            }
            "ab_switch" => {
                let target = opt_str(&args, &["target", "slot"]);
                let plan = if let Some(ref t) = target {
                    if !t.trim().is_empty() {
                        self.audio.ab_switch_slot(t)?
                    } else {
                        self.audio.ab_toggle_slot()?
                    }
                } else {
                    self.audio.ab_toggle_slot()?
                };
                self.sync_uac2_stream_state();
                let playback = self.audio.get_state_slim();
                Ok(json!({
                    "abState": plan.state,
                    "playback": playback,
                    "targetSlot": plan.target_slot,
                    "seekPositionSecs": plan.seek_position_secs,
                }))
            }
            "ab_set_blind_mode" => {
                let reveal = opt_bool(&args, &["reveal"]).unwrap_or(false);
                let state = if reveal {
                    self.audio.ab_reveal()
                } else {
                    let blind = opt_bool(&args, &["blind", "enabled"]).unwrap_or(false);
                    self.audio.ab_set_blind_mode(blind)
                };
                to_json(state)
            }
            "ab_set_abx_mode" => {
                let enabled = opt_bool(&args, &["enabled", "abx"]).unwrap_or(true);
                let state = self.audio.ab_set_abx_mode(enabled)?;
                self.sync_uac2_stream_state();
                Ok(json!({
                    "abState": state,
                    "playback": self.audio.get_state_slim(),
                }))
            }
            "ab_submit_guess" => {
                let guess = req_str(&args, &["guess", "slot"])?;
                let state = self.audio.ab_submit_guess(&guess)?;
                self.sync_uac2_stream_state();
                Ok(json!({
                    "abState": state,
                    "playback": self.audio.get_state_slim(),
                }))
            }
            "ab_reset_stats" => {
                let state = self.audio.ab_reset_stats()?;
                self.sync_uac2_stream_state();
                Ok(json!({
                    "abState": state,
                    "playback": self.audio.get_state_slim(),
                }))
            }
            "ab_clear" => to_json(self.audio.ab_clear()),

            // ================================================================
            // 7b. Wireless Direct PC Home Library (`pc_library_*`, :28930/:28931)
            // ================================================================
            "pc_library_status" => to_json(self.pc_home.snapshot()),
            "pc_library_discover" => {
                let udp_port = opt_u64(&args, &["udpPort", "port"])
                    .map(|p| p as u16)
                    .unwrap_or(crate::ecosystem::PC_DISCOVERY_UDP_PORT);
                let timeout_ms = opt_u64(&args, &["timeoutMs"]).unwrap_or(650).clamp(150, 3000);
                let hosts = self
                    .pc_home
                    .discover_pcs_sync(udp_port, Duration::from_millis(timeout_ms))?;
                let saved = self.pc_home.load_saved_pairing().map(|p| {
                    json!({
                        "host": p.host,
                        "httpPort": p.http_port,
                        "deviceName": p.device_name,
                        "deviceId": p.device_id,
                    })
                });
                Ok(json!({
                    "hosts": hosts,
                    "savedPairing": saved,
                    "snapshot": self.pc_home.snapshot(),
                }))
            }
            "pc_library_connect" => {
                let host = req_str(&args, &["host", "ip"])?;
                let port = opt_u64(&args, &["port", "httpPort"]).map(|p| p as u16);
                let pin = req_str(&args, &["pin"])?;
                let device_name = opt_str(&args, &["deviceName"]);
                let snap = self.runtime.block_on(self.pc_home.connect_and_fetch_library(
                    &host,
                    port,
                    &pin,
                    device_name.as_deref(),
                ))?;
                to_json(snap)
            }
            "pc_library_auto_reconnect" => {
                let snap = self.runtime.block_on(self.pc_home.auto_reconnect())?;
                to_json(snap)
            }
            "pc_library_disconnect" => {
                let forget = opt_bool(&args, &["forget", "clearSaved"]).unwrap_or(false);
                to_json(self.pc_home.disconnect(forget)?)
            }
            "pc_library_get_album" => {
                let album_id = req_str(&args, &["albumId", "id"])?;
                let detail = self
                    .runtime
                    .block_on(self.pc_home.fetch_album_detail(&album_id))?;
                to_json(detail)
            }
            "pc_library_play_album" => self.cmd_pc_library_play_album(&args),
            "pc_library_download_album" => self.cmd_pc_library_download_album(&args),
            "pc_library_sync_favorites" => {
                let res = self.runtime.block_on(self.pc_home.sync_favorites_with_pc())?;
                emit_event(
                    self.event_sink.as_ref(),
                    crate::ecosystem::LIBRARY_FAVORITES_SYNCED_EVENT,
                    &res,
                );
                Ok(res)
            }
            "pc_library_list_playlists" => {
                let playlists = self.runtime.block_on(self.pc_home.fetch_pc_playlists())?;
                to_json(playlists)
            }
            "pc_library_sync_playlists" => {
                self.runtime.block_on(self.pc_home.sync_playlists_with_pc())
            }
            "pc_library_play_playlist" => self.cmd_pc_library_play_playlist(&args),
            "pc_library_handoff_to_pc" => self.cmd_pc_library_handoff_to_pc(&args),
            "pc_library_handoff_from_pc" => self.cmd_pc_library_handoff_from_pc(&args),
            "pc_remote_get_now_playing" => {
                let snap = self
                    .runtime
                    .block_on(self.pc_home.fetch_pc_now_playing_enriched())?;
                to_json(snap)
            }
            "pc_remote_transport" => {
                let cmd: crate::ecosystem::LanTransportCommandWire =
                    serde_json::from_value(args.clone())
                        .map_err(|e| AppError::InvalidInput(format!("无效的遥控指令参数: {e}")))?;
                if cmd.action.trim().is_empty() {
                    return Err(AppError::InvalidInput("缺少 action 参数".to_string()));
                }
                let snap = self.runtime.block_on(self.pc_home.send_pc_transport(&cmd))?;
                to_json(snap)
            }
            "pc_library_sync_journal" => {
                let dev_name = opt_str(&args, &["deviceName"])
                    .unwrap_or_else(|| "HiResDesk DAP".to_string());
                self.runtime
                    .block_on(self.pc_home.sync_journal_with_pc(&dev_name))
            }
            "pc_home_get_lyrics" => {
                let track_id = req_str(&args, &["trackId", "id"])?;
                self.runtime
                    .block_on(self.pc_home.fetch_remote_lyrics(&track_id))
            }
            "pc_home_get_booklet" => {
                let album_id = req_str(&args, &["albumId", "id"])?;
                self.runtime
                    .block_on(self.pc_home.fetch_remote_booklet_manifest(&album_id))
            }
            "pc_home_fetch_booklet_file" => {
                let album_id = req_str(&args, &["albumId", "id"])?;
                let index = opt_u64(&args, &["index"]).unwrap_or(0) as usize;
                let file_name = opt_str(&args, &["fileName", "name"])
                    .unwrap_or_else(|| format!("booklet_{index}.pdf"));
                self.runtime.block_on(self.pc_home.download_remote_booklet_file(
                    &album_id,
                    index,
                    &file_name,
                    &self.cache_dir,
                ))
            }
            "pc_home_upload_album" => {
                let album_id = req_str(&args, &["albumId", "id"])?;
                self.runtime
                    .block_on(self.pc_home.upload_local_album_to_pc(&album_id))
            }
            "pc_home_cancel_upload" => {
                self.pc_home.cancel_upload();
                Ok(json!({ "cancelled": true }))
            }
            "library_list_smart_collections" => {
                let items = self
                    .db
                    .list_smart_collections()
                    .map_err(AppError::Database)?;
                to_json(items)
            }
            "library_query_smart_collection" => {
                let id = opt_str(&args, &["id", "collectionId"]);
                let rules: Option<crate::models::SmartCollectionRule> = args
                    .get("rules")
                    .and_then(|v| serde_json::from_value(v.clone()).ok());
                let (albums, tracks) = self
                    .db
                    .query_smart_collection(id.as_deref(), rules.as_ref())
                    .map_err(AppError::Database)?;
                Ok(json!({
                    "albums": albums,
                    "tracks": tracks,
                }))
            }
            "library_save_smart_collection" => {
                let id = opt_str(&args, &["id", "collectionId"]);
                let name = req_str(&args, &["name"])?;
                let rules: crate::models::SmartCollectionRule = args
                    .get("rules")
                    .cloned()
                    .ok_or_else(|| AppError::InvalidInput("缺少 rules 参数".to_string()))
                    .and_then(|v| {
                        serde_json::from_value(v)
                            .map_err(|e| AppError::InvalidInput(format!("无效专题规则: {e}")))
                    })?;
                let saved_id = self
                    .db
                    .save_smart_collection(id.as_deref(), &name, &rules)
                    .map_err(AppError::Database)?;
                Ok(json!({ "ok": true, "id": saved_id }))
            }
            "library_delete_smart_collection" => {
                let id = req_str(&args, &["id", "collectionId"])?;
                let deleted = self
                    .db
                    .delete_smart_collection(&id)
                    .map_err(AppError::Database)?;
                Ok(json!({ "ok": true, "deleted": deleted }))
            }

            // ================================================================
            // 8. Offline Read-Only Forensic Analysis (`forensic_*`)
            // ================================================================
            "forensic_get_rip_logs" => {
                let target_path = if let Some(fp) = opt_str(&args, &["folderPath", "filePath", "path"]) {
                    PathBuf::from(fp)
                } else if let Some(aid) = opt_str(&args, &["albumId"]) {
                    let alb = self
                        .db
                        .get_local_album(&aid)?
                        .ok_or_else(|| AppError::NotFound(format!("未找到专辑: {aid}")))?;
                    PathBuf::from(alb.folder_path)
                } else if let Some(tid) = opt_str(&args, &["trackId", "id"]) {
                    let tr = self
                        .db
                        .get_local_track(&tid)?
                        .ok_or_else(|| AppError::NotFound(format!("未找到曲目: {tid}")))?;
                    if let Ok(Some(alb)) = self.db.get_local_album(&tr.album_id) {
                        PathBuf::from(alb.folder_path)
                    } else {
                        PathBuf::from(tr.file_path)
                    }
                } else {
                    return Err(AppError::InvalidInput(
                        "缺少 folderPath / filePath / albumId / trackId 参数".to_string(),
                    ));
                };
                let logs = crate::forensic::scan_album_rip_logs(&target_path);
                to_json(logs)
            }
            "forensic_inspect_purity" | "purity_inspect" => {
                let file_path = req_str(&args, &["filePath", "path"])?;
                let cue_path = opt_str(&args, &["cuePath"]);
                let start_secs = opt_f64(&args, &["startSecs", "start"]);
                let end_secs = opt_f64(&args, &["endSecs", "end"]);
                let report = crate::forensic::purity::inspect_track_purity_with_cue(
                    Path::new(&file_path),
                    cue_path.as_deref(),
                    start_secs,
                    end_secs,
                )?;
                to_json(report)
            }
            "forensic_measure_album_dr" => {
                let album_id = req_str(&args, &["albumId", "id"])?;
                let album = self
                    .db
                    .get_local_album(&album_id)?
                    .ok_or_else(|| AppError::NotFound(format!("未找到专辑: {album_id}")))?;
                let tracks = self.db.get_album_tracks(&album.id)?;
                if tracks.is_empty() {
                    return Err(AppError::InvalidInput("该专辑下没有可测量的音轨".to_string()));
                }
                self.album_dr_control.reset();
                let sink = Arc::clone(&self.event_sink);
                let report = measure_album_dr(&album, &tracks, &self.album_dr_control, move |evt| {
                    emit_event(sink.as_ref(), ALBUM_DR_PROGRESS_EVENT, &evt);
                })?;
                if report.official_album_dr > 0 {
                    let _ = self
                        .db
                        .set_album_official_dr(&album.id, report.official_album_dr);
                }
                to_json(report)
            }
            "forensic_verify_track_integrity" => {
                let file_path = req_str(&args, &["filePath", "path"])?;
                let track_no = opt_u64(&args, &["trackNo"]).map(|n| n as u32);
                let album_folder = opt_str(&args, &["albumFolder", "folderPath"]);
                self.integrity_cancel
                    .store(false, std::sync::atomic::Ordering::Release);
                let report = crate::forensic::verify_track_integrity(
                    &file_path,
                    track_no,
                    album_folder.as_deref(),
                    &self.integrity_cancel,
                )?;
                to_json(report)
            }
            "forensic_verify_album_integrity" => {
                let album_id = req_str(&args, &["albumId", "id"])?;
                self.integrity_cancel
                    .store(false, std::sync::atomic::Ordering::Release);
                let sink = Arc::clone(&self.event_sink);
                let aid_for_evt = album_id.clone();
                let report = crate::forensic::verify_album_integrity(
                    &self.db,
                    &album_id,
                    &self.integrity_cancel,
                    move |done, total, current_track| {
                        emit_event(
                            sink.as_ref(),
                            crate::forensic::FORENSIC_INTEGRITY_PROGRESS_EVENT,
                            &json!({
                                "albumId": aid_for_evt,
                                "done": done,
                                "total": total,
                                "currentTrack": current_track,
                                "running": done < total,
                            }),
                        );
                    },
                )?;
                to_json(report)
            }
            "forensic_cancel_integrity" => {
                self.integrity_cancel
                    .store(true, std::sync::atomic::Ordering::Release);
                Ok(json!({ "cancelled": true }))
            }
            "forensic_compare_editions" => {
                let resolve_slot = |id_keys: &[&str],
                                    fp_keys: &[&str],
                                    cue_keys: &[&str],
                                    start_keys: &[&str],
                                    end_keys: &[&str],
                                    label_keys: &[&str],
                                    title_keys: &[&str],
                                    default_label: &str|
                 -> AppResult<(String, String, String, Option<String>, Option<f64>, Option<f64>)> {
                    if let Some(tid) = opt_str(&args, id_keys) {
                        if let Some(tr) = self.db.get_local_track(&tid)? {
                            let label = opt_str(&args, label_keys)
                                .unwrap_or_else(|| default_label.to_string());
                            let title = opt_str(&args, title_keys).unwrap_or(tr.title);
                            return Ok((
                                label,
                                title,
                                tr.file_path,
                                tr.cue_path,
                                if tr.start_secs > 0.0 || tr.end_secs.is_some() {
                                    Some(tr.start_secs)
                                } else {
                                    None
                                },
                                tr.end_secs,
                            ));
                        }
                    }
                    let fp = req_str(&args, fp_keys)?;
                    let label =
                        opt_str(&args, label_keys).unwrap_or_else(|| default_label.to_string());
                    let title = opt_str(&args, title_keys).unwrap_or_default();
                    let cue = opt_str(&args, cue_keys);
                    let start = opt_f64(&args, start_keys);
                    let end = opt_f64(&args, end_keys);
                    Ok((label, title, fp, cue, start, end))
                };

                let (la, ta, fpa, ca, sa, ea) = resolve_slot(
                    &["trackIdA"],
                    &["filePathA", "pathA"],
                    &["cuePathA"],
                    &["startSecsA"],
                    &["endSecsA"],
                    &["labelA"],
                    &["titleA"],
                    "版本 A",
                )?;
                let (lb, tb, fpb, cb, sb, eb) = resolve_slot(
                    &["trackIdB"],
                    &["filePathB", "pathB"],
                    &["cuePathB"],
                    &["startSecsB"],
                    &["endSecsB"],
                    &["labelB"],
                    &["titleB"],
                    "版本 B",
                )?;
                let target_a = crate::forensic::EditionDiffTarget {
                    label: &la,
                    title: &ta,
                    file_path: &fpa,
                    cue_path: ca.as_deref(),
                    start_secs: sa,
                    end_secs: ea,
                };
                let target_b = crate::forensic::EditionDiffTarget {
                    label: &lb,
                    title: &tb,
                    file_path: &fpb,
                    cue_path: cb.as_deref(),
                    start_secs: sb,
                    end_secs: eb,
                };
                let report = crate::forensic::compare_mastering_editions(&target_a, &target_b)?;
                to_json(report)
            }
            "forensic_cancel_album_dr" => {
                self.album_dr_control.cancel();
                Ok(json!({ "cancelled": true }))
            }
            "forensic_export_album_dr_txt" => {
                let report_text = req_str(&args, &["reportText", "text"])?;
                let folder_path = if let Some(fp) = opt_str(&args, &["folderPath", "path"]) {
                    PathBuf::from(fp)
                } else if let Some(aid) = opt_str(&args, &["albumId", "id"]) {
                    let album = self
                        .db
                        .get_local_album(&aid)?
                        .ok_or_else(|| AppError::NotFound(format!("未找到专辑: {aid}")))?;
                    PathBuf::from(album.folder_path)
                } else {
                    return Err(AppError::InvalidInput("缺少 folderPath 或 albumId 参数".to_string()));
                };
                let saved_path = export_album_dr_report_txt(&folder_path, &report_text)?;
                Ok(json!({
                    "ok": true,
                    "savedPath": saved_path.to_string_lossy(),
                }))
            }
            "forensic_waveform" | "waveform_get" => {
                let file_path = req_str(&args, &["filePath", "path"])?;
                let cue_path = opt_str(&args, &["cuePath"]);
                let bars = opt_u64(&args, &["bars", "barCount"]).unwrap_or(128) as usize;
                let start_secs = opt_f64(&args, &["startSecs", "start"]);
                let end_secs = opt_f64(&args, &["endSecs", "end"]);
                let cache_id = crate::forensic::waveform::build_waveform_cache_key(
                    Path::new(&file_path),
                    cue_path.as_deref(),
                    start_secs,
                    end_secs,
                );
                let cache_key_str = format!(
                    "{}|{}|{}|{}|{}|{}|{}",
                    cache_id.file_path,
                    cache_id.cue_path,
                    cache_id.start_ms,
                    cache_id.end_ms,
                    cache_id.mtime_secs,
                    cache_id.size_bytes,
                    bars
                );
                if let Ok(Some(cached)) = self.db.get_waveform_cache(&cache_key_str) {
                    if let Ok(peaks) = serde_json::from_str::<Vec<f32>>(&cached.bars_json) {
                        if peaks.len() == bars {
                            return Ok(json!({
                                "filePath": file_path,
                                "peaks": peaks,
                            }));
                        }
                    }
                }
                let envelope = crate::forensic::waveform::compute_waveform_envelope_with_cue(
                    Path::new(&file_path),
                    cue_path.as_deref(),
                    bars,
                    start_secs,
                    end_secs,
                )?;
                if let Ok(bars_json) = serde_json::to_string(&envelope.peaks) {
                    let row = crate::db::WaveformCacheRow {
                        cache_key: cache_key_str,
                        file_path: file_path.clone(),
                        cue_path: cue_path.clone(),
                        start_secs: start_secs.unwrap_or(0.0),
                        end_secs,
                        mtime_secs: cache_id.mtime_secs as i64,
                        size_bytes: cache_id.size_bytes as i64,
                        bars_json,
                        updated_at: Utc::now().timestamp(),
                    };
                    let _ = self.db.put_waveform_cache(&row);
                }
                to_json(envelope)
            }
            "forensic_media_assets" | "media_assets" => {
                let track_id = opt_str(&args, &["trackId"]).unwrap_or_default();
                let file_path = req_str(&args, &["filePath", "path"])?;
                let opt_track = self.db.get_local_track(&track_id).ok().flatten();
                let album_folder: Option<PathBuf> = opt_track
                    .as_ref()
                    .and_then(|t| self.db.get_local_album(&t.album_id).ok().flatten())
                    .map(|a| PathBuf::from(a.folder_path))
                    .or_else(|| Path::new(&file_path).parent().map(Path::to_path_buf));
                let title_hint = opt_str(&args, &["title"])
                    .or_else(|| opt_track.as_ref().map(|t| t.title.clone()));
                let artist_hint = opt_str(&args, &["artist"])
                    .or_else(|| opt_track.as_ref().map(|t| t.artist.clone()));
                let cue_hint = opt_str(&args, &["cuePath"])
                    .or_else(|| opt_track.as_ref().and_then(|t| t.cue_path.clone()));
                let track_no_hint = opt_u64(&args, &["trackNo"])
                    .map(|n| n as u32)
                    .or_else(|| opt_track.as_ref().map(|t| t.track_no));
                let disc_no_hint = opt_u64(&args, &["discNo"])
                    .map(|n| n as u32)
                    .or_else(|| opt_track.as_ref().map(|t| t.disc_no));
                let is_virtual = opt_bool(&args, &["isVirtualSlice"]).unwrap_or_else(|| {
                    cue_hint.is_some()
                        || opt_track
                            .as_ref()
                            .is_some_and(crate::audio::is_virtual_cue_or_iso_track)
                });
                let lyric_hint = crate::forensic::media_assets::TrackLyricHint {
                    title: title_hint.as_deref(),
                    artist: artist_hint.as_deref(),
                    track_no: track_no_hint,
                    disc_no: disc_no_hint,
                    cue_path: cue_hint.as_deref(),
                    is_virtual_slice: is_virtual,
                };
                let mut assets = crate::forensic::media_assets::load_track_media_assets_for_track(
                    &track_id,
                    Path::new(&file_path),
                    album_folder.as_deref(),
                    Some(&self.cache_dir),
                    Some(&lyric_hint),
                );
                let cache_key = crate::forensic::media_assets::build_track_lyric_cache_key(
                    &track_id,
                    &file_path,
                    track_no_hint,
                    title_hint.as_deref(),
                    artist_hint.as_deref(),
                );
                if assets.synced_lyrics.is_empty() && assets.plain_lyrics.is_none() {
                    if let Some((synced, plain)) =
                        crate::forensic::media_assets::load_cached_online_lyrics(
                            &self.files_dir,
                            &cache_key,
                        )
                    {
                        assets.synced_lyrics = synced;
                        assets.plain_lyrics = plain;
                        assets.lyric_source = Some("onlineCache".to_string());
                        assets.can_save_lrc_to_album = album_folder.is_some();
                    } else if file_path.starts_with("http://")
                        || file_path.starts_with("https://")
                        || track_id.starts_with("pc:")
                    {
                        let remote_tid = track_id
                            .strip_prefix("pc:")
                            .map(str::to_string)
                            .or_else(|| {
                                file_path.split('?').nth(1).and_then(|q| {
                                    q.split('&').find_map(|kv| {
                                        let (k, v) = kv.split_once('=')?;
                                        if k == "trackId" || k == "id" {
                                            urlencoding::decode(v).ok().map(|c| c.into_owned())
                                        } else {
                                            None
                                        }
                                    })
                                })
                            });
                        if let Some(rtid) = remote_tid.filter(|s| !s.trim().is_empty()) {
                            if let Ok(val) = self.runtime.block_on(self.pc_home.fetch_remote_lyrics(&rtid)) {
                                if let Some(arr) = val.get("syncedLyrics").and_then(|v| v.as_array()) {
                                    let lines: Vec<crate::models::LyricLine> = arr
                                        .iter()
                                        .filter_map(|item| {
                                            let text = item.get("text")?.as_str()?.to_string();
                                            let t_secs = item
                                                .get("timeSecs")
                                                .and_then(|v| v.as_f64())
                                                .or_else(|| {
                                                    item.get("timeMs")
                                                        .and_then(|v| v.as_f64())
                                                        .map(|ms| ms / 1000.0)
                                                })?;
                                            if !t_secs.is_finite() {
                                                return None;
                                            }
                                            Some(crate::models::LyricLine {
                                                time_secs: t_secs,
                                                text,
                                            })
                                        })
                                        .collect();
                                    if !lines.is_empty() {
                                        assets.synced_lyrics = lines;
                                        assets.lyric_source = Some("pcRemote".to_string());
                                    }
                                }
                                if assets.synced_lyrics.is_empty() {
                                    if let Some(plain) = val.get("plainLyrics").and_then(|v| v.as_str()).filter(|s| !s.trim().is_empty()) {
                                        assets.plain_lyrics = Some(plain.to_string());
                                        assets.lyric_source = Some("pcRemote".to_string());
                                    }
                                }
                            }
                        }
                    }
                }
                let offset_key = if !track_id.is_empty() {
                    track_id.as_str()
                } else {
                    cache_key.as_str()
                };
                assets.lyric_offset_ms = self
                    .db
                    .get_track_lyric_offset_ms(offset_key)
                    .unwrap_or(0);
                to_json(assets)
            }
            "lyrics_fetch_online" => {
                let track_id = opt_str(&args, &["trackId"]).unwrap_or_default();
                let opt_track = if !track_id.is_empty() {
                    self.db.get_local_track(&track_id).ok().flatten()
                } else {
                    None
                };
                let file_path = opt_str(&args, &["filePath", "path"])
                    .or_else(|| opt_track.as_ref().map(|t| t.file_path.clone()))
                    .unwrap_or_default();
                let title = opt_str(&args, &["title"])
                    .or_else(|| opt_track.as_ref().map(|t| t.title.clone()))
                    .unwrap_or_default();
                let artist = opt_str(&args, &["artist"])
                    .or_else(|| opt_track.as_ref().map(|t| t.artist.clone()))
                    .unwrap_or_default();
                let album = opt_str(&args, &["album"]).or_else(|| {
                    opt_track
                        .as_ref()
                        .and_then(|t| self.db.get_local_album(&t.album_id).ok().flatten())
                        .map(|a| a.title)
                });
                let track_no = opt_u64(&args, &["trackNo"])
                    .map(|n| n as u32)
                    .or_else(|| opt_track.as_ref().map(|t| t.track_no));
                let duration_secs = opt_f64(&args, &["durationSecs", "duration"])
                    .or_else(|| opt_track.as_ref().map(|t| t.duration_secs));
                let force_refresh = opt_bool(&args, &["forceRefresh"]).unwrap_or(false);
                let cache_key = crate::forensic::media_assets::build_track_lyric_cache_key(
                    &track_id,
                    &file_path,
                    track_no,
                    (!title.is_empty()).then_some(title.as_str()),
                    (!artist.is_empty()).then_some(artist.as_str()),
                );

                let (lyrics_opt, source_label) = if !force_refresh {
                    if let Some(cached) = crate::forensic::media_assets::load_cached_online_lyrics(
                        &self.files_dir,
                        &cache_key,
                    ) {
                        (Some(cached), Some("onlineCache"))
                    } else {
                        let fetched = self.runtime.block_on(
                            crate::forensic::media_assets::fetch_online_lyrics_lrclib(
                                &self.files_dir,
                                &cache_key,
                                &title,
                                &artist,
                                album.as_deref(),
                                duration_secs,
                            ),
                        );
                        (fetched, Some("onlineLrclib"))
                    }
                } else {
                    let fetched = self.runtime.block_on(
                        crate::forensic::media_assets::fetch_online_lyrics_lrclib(
                            &self.files_dir,
                            &cache_key,
                            &title,
                            &artist,
                            album.as_deref(),
                            duration_secs,
                        ),
                    );
                    (fetched, Some("onlineLrclib"))
                };

                let offset_key = if !track_id.is_empty() {
                    track_id.as_str()
                } else {
                    cache_key.as_str()
                };
                let offset_ms = self.db.get_track_lyric_offset_ms(offset_key).unwrap_or(0);
                let (synced_lyrics, plain_lyrics, found, lyric_source) = match lyrics_opt {
                    Some((synced, plain)) => (synced, plain, true, source_label),
                    None => (Vec::new(), None, false, None),
                };
                let can_save = found && !file_path.is_empty();
                Ok(json!({
                    "found": found,
                    "syncedLyrics": synced_lyrics,
                    "plainLyrics": plain_lyrics,
                    "lyricSource": lyric_source,
                    "lyricOffsetMs": offset_ms,
                    "canSaveLrcToAlbum": can_save,
                }))
            }
            "lyrics_set_offset" => {
                let track_id = req_str(&args, &["trackId", "id"])?;
                let raw_offset = args
                    .get("offsetMs")
                    .or_else(|| args.get("offset"))
                    .and_then(Value::as_i64)
                    .unwrap_or(0);
                let saved_offset = self
                    .db
                    .set_track_lyric_offset_ms(&track_id, raw_offset)?;
                Ok(json!({
                    "trackId": track_id,
                    "offsetMs": saved_offset,
                }))
            }
            "lyrics_save_to_album" => {
                let track_id = opt_str(&args, &["trackId"]).unwrap_or_default();
                let opt_track = if !track_id.is_empty() {
                    self.db.get_local_track(&track_id).ok().flatten()
                } else {
                    None
                };
                let file_path = opt_str(&args, &["filePath", "path"])
                    .or_else(|| opt_track.as_ref().map(|t| t.file_path.clone()))
                    .ok_or_else(|| AppError::InvalidInput("缺少曲目路径 filePath".to_string()))?;
                let album_folder: Option<PathBuf> = opt_track
                    .as_ref()
                    .and_then(|t| self.db.get_local_album(&t.album_id).ok().flatten())
                    .map(|a| PathBuf::from(a.folder_path))
                    .or_else(|| Path::new(&file_path).parent().map(Path::to_path_buf));
                let title = opt_str(&args, &["title"])
                    .or_else(|| opt_track.as_ref().map(|t| t.title.clone()))
                    .unwrap_or_default();
                let artist = opt_str(&args, &["artist"])
                    .or_else(|| opt_track.as_ref().map(|t| t.artist.clone()))
                    .unwrap_or_default();
                let track_no = opt_u64(&args, &["trackNo"])
                    .map(|n| n as u32)
                    .or_else(|| opt_track.as_ref().map(|t| t.track_no));
                let is_virtual = opt_bool(&args, &["isVirtualSlice"]).unwrap_or_else(|| {
                    opt_str(&args, &["cuePath"]).is_some()
                        || opt_track
                            .as_ref()
                            .is_some_and(crate::audio::is_virtual_cue_or_iso_track)
                });
                let cache_key = crate::forensic::media_assets::build_track_lyric_cache_key(
                    &track_id,
                    &file_path,
                    track_no,
                    (!title.is_empty()).then_some(title.as_str()),
                    (!artist.is_empty()).then_some(artist.as_str()),
                );
                let saved = crate::forensic::media_assets::save_cached_lrc_to_album_dir(
                    &self.files_dir,
                    &cache_key,
                    Path::new(&file_path),
                    album_folder.as_deref(),
                    is_virtual,
                    track_no,
                    (!title.is_empty()).then_some(title.as_str()),
                )?;
                Ok(json!({
                    "savedPath": saved.to_string_lossy().into_owned(),
                }))
            }

            // ================================================================
            // 9. Multi-Source Artwork Manager (`artwork_*`)
            // ================================================================
            "artwork_search_covers" => {
                let title = opt_str(&args, &["title", "album"]).unwrap_or_default();
                let artist = opt_str(&args, &["artist"]).unwrap_or_default();
                let custom_query = opt_str(&args, &["customQuery", "query"]);
                let cands = self.runtime.block_on(self.artwork.search_online_covers(
                    &artist,
                    &title,
                    custom_query.as_deref(),
                ))?;
                to_json(cands)
            }
            "artwork_apply_cover" => {
                let album_id = req_str(&args, &["albumId", "id"])?;
                let write_to_folder = opt_bool(&args, &["writeToFolder"]).unwrap_or(true);
                let embed_tracks =
                    opt_bool(&args, &["embedTracks", "embedToTracks"]).unwrap_or(true);
                let res = if let Some(image_url) = opt_str(&args, &["imageUrl", "url"]) {
                    self.runtime.block_on(
                        self.artwork.apply_cover_url_to_local_album_with_opts(
                            &album_id,
                            &image_url,
                            write_to_folder,
                            embed_tracks,
                        ),
                    )?
                } else if let Some(file_path) = opt_str(&args, &["filePath", "path"]) {
                    self.runtime.block_on(
                        self.artwork.apply_cover_file_to_local_album_with_opts(
                            &album_id,
                            &file_path,
                            write_to_folder,
                            embed_tracks,
                        ),
                    )?
                } else {
                    return Err(AppError::InvalidInput(
                        "必须提供 imageUrl 或 filePath 以应用封面".to_string(),
                    ));
                };
                to_json(res)
            }
            "artwork_extract_embedded" => {
                if opt_str(&args, &["albumId", "id"]).is_none() {
                    if let Some(file_path) = opt_str(&args, &["filePath", "path"]) {
                        let path_opt = self
                            .artwork
                            .extract_single_file_embedded_cover_cached(Path::new(&file_path))?;
                        return Ok(json!({
                            "coverPath": path_opt.map(|p| p.to_string_lossy().into_owned()),
                        }));
                    }
                }
                let album_id = req_str(&args, &["albumId", "id"])?;
                let write_to_folder = opt_bool(&args, &["writeToFolder"]).unwrap_or(true);
                let res = self.runtime.block_on(
                    self.artwork
                        .extract_embedded_cover_for_local_album_with_opts(&album_id, write_to_folder),
                )?;
                to_json(res)
            }
            "artwork_auto_fetch_covers" => {
                let force_retry = opt_bool(&args, &["forceRetry"]).unwrap_or(false);
                let summary = self
                    .runtime
                    .block_on(self.artwork.auto_fetch_missing_covers(force_retry))?;
                to_json(summary)
            }

            // ================================================================
            // 10. Lossless Toolbox: CUE 588-Sample Splitter & SACD ISO Extractor (`tools_*`)
            // ================================================================
            "tools_preview_cue_split" => {
                let cue_path = req_str(&args, &["cuePath", "path"])?;
                let preview = crate::audio::preview_cue_split(Path::new(&cue_path))?;
                to_json(preview)
            }
            "tools_split_cue" => {
                let cue_path = req_str(&args, &["cuePath", "path"])?;
                let output_dir = opt_str(&args, &["outputDir"]).map(PathBuf::from);
                self.cue_split_control.reset();
                let sink = Arc::clone(&self.event_sink);
                let mut res = crate::audio::execute_cue_split(
                    Path::new(&cue_path),
                    output_dir.as_deref(),
                    &self.cue_split_control,
                    move |evt| emit_event(sink.as_ref(), CUE_SPLIT_PROGRESS_EVENT, &evt),
                )?;
                if !res.cancelled && res.tracks_split > 0 && !res.output_dir.is_empty() {
                    if let Ok(albums) = self.library.scan_album_folder(Path::new(&res.output_dir)) {
                        res.imported_album_count = albums.len() as u32;
                        self.site.invalidate_caches();
                    }
                }
                to_json(res)
            }
            "tools_cancel_cue_split" => {
                self.cue_split_control.cancel();
                Ok(json!({ "cancelled": true }))
            }
            "tools_inspect_sacd_iso" => {
                let iso_path = req_str(&args, &["isoPath", "path"])?;
                let info = crate::audio::inspect_sacd_iso(Path::new(&iso_path))?;
                to_json(info)
            }
            "tools_extract_sacd_iso" => {
                let iso_path = req_str(&args, &["isoPath", "path"])?;
                let output_dir = opt_str(&args, &["outputDir"]).map(PathBuf::from);
                let track_numbers: Option<Vec<u32>> = args
                    .get("trackNumbers")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(Value::as_u64)
                            .map(|n| n as u32)
                            .collect::<Vec<_>>()
                    })
                    .filter(|v| !v.is_empty());

                self.sacd_extract_control.reset();
                let sink = Arc::clone(&self.event_sink);
                let res = crate::audio::extract_sacd_iso_to_dsf(
                    Path::new(&iso_path),
                    output_dir.as_deref(),
                    track_numbers.as_deref(),
                    &self.sacd_extract_control,
                    move |evt| emit_event(sink.as_ref(), SACD_EXPORT_PROGRESS_EVENT, &evt),
                )?;
                if !res.cancelled && res.tracks_extracted > 0 && !res.output_dir.is_empty() {
                    let _ = self.library.scan_album_folder(Path::new(&res.output_dir));
                    self.site.invalidate_caches();
                }
                to_json(res)
            }
            "tools_cancel_sacd_extract" => {
                self.sacd_extract_control.cancel();
                Ok(json!({ "cancelled": true }))
            }
            "tools_inspect_dff_remux" => {
                let input_path = req_str(&args, &["inputPath", "dffPath", "path"])?;
                let preview = inspect_dff_source(Path::new(&input_path))?;
                to_json(preview)
            }
            "tools_execute_dff_to_dsf" => {
                let input_path = req_str(&args, &["inputPath", "dffPath", "path"])?;
                let output_dir = opt_str(&args, &["outputDir"]).map(PathBuf::from);
                self.dff_remux_control.reset();
                let sink = Arc::clone(&self.event_sink);
                let res = convert_dff_to_dsf(
                    Path::new(&input_path),
                    output_dir.as_deref(),
                    &self.dff_remux_control,
                    move |evt| emit_event(sink.as_ref(), DFF_REMUX_PROGRESS_EVENT, &evt),
                )?;
                if !res.cancelled && res.tracks_converted > 0 && !res.output_dir.is_empty() {
                    let _ = self.library.scan_album_folder(Path::new(&res.output_dir));
                    self.site.invalidate_caches();
                }
                to_json(res)
            }
            "tools_cancel_dff_to_dsf" => {
                self.dff_remux_control.cancel();
                Ok(json!({ "cancelled": true }))
            }

            // ================================================================
            // 11. Dual Storage, POSIX File Manager, Junk Cleaner & LAN Sync
            // ================================================================
            "storage_snapshot" => {
                if let Some(mounted_hints) = opt_string_vec(&args, &["mountedRoots"]) {
                    crate::ecosystem::register_mounted_storage_hints(&mounted_hints);
                }
                let scan_junk = opt_bool(&args, &["scanJunk"]).unwrap_or(false);
                let mut snap = self.dual_storage.inspect(scan_junk)?;
                if let Some(has_access) = opt_bool(&args, &["hasAllFilesAccess"]) {
                    snap.has_all_files_permission = has_access;
                }
                to_json(snap)
            }
            "storage_clean_junk" => {
                let roots = opt_string_vec(&args, &["roots", "targetRoots"]);
                let res = self.dual_storage.clean_junk(roots)?;
                to_json(res)
            }
            "storage_cancel_junk" => {
                self.dual_storage.cancel_junk_cleanup();
                Ok(json!({ "cancelled": true }))
            }
            "fs_list_dir" => {
                let path = req_str(&args, &["path", "dirPath"])?;
                let vols = self.dual_storage.inspect(false)?.volumes;
                to_json(self.file_manager.list_dir(Path::new(&path), &vols)?)
            }
            "fs_create_dir" => {
                let parent = req_str(&args, &["parentPath", "parent"])?;
                let name = req_str(&args, &["name", "folderName"])?;
                Ok(json!({
                    "path": self.file_manager.create_dir(Path::new(&parent), &name)?
                }))
            }
            "fs_rename" => {
                let path = req_str(&args, &["path"])?;
                let new_name = req_str(&args, &["newName", "name"])?;
                let (old_p, new_p) =
                    self.file_manager.rename_entry(Path::new(&path), &new_name)?;
                let rebased = self
                    .db
                    .rebase_directory_tree_paths(&old_p, &new_p)
                    .unwrap_or(0);
                Ok(json!({
                    "oldPath": old_p,
                    "newPath": new_p,
                    "rebasedRows": rebased,
                }))
            }
            "fs_delete" => {
                let paths = opt_string_vec(&args, &["paths"]).unwrap_or_default();
                if paths.is_empty() {
                    return Err(AppError::InvalidInput("待删除路径列表不能为空".to_string()));
                }
                let target_paths: Vec<PathBuf> = paths.iter().map(PathBuf::from).collect();
                self.audio
                    .release_for_library_delete(None, None, &target_paths);
                self.sync_uac2_stream_state();
                let res = self.file_manager.delete_entries(&paths)?;
                let _ = self.library.prune_missing_entries();
                self.site.invalidate_caches();
                to_json(res)
            }
            "fs_transfer" => self.cmd_fs_transfer(&args),
            "fs_cancel_transfer" => {
                self.file_manager.cancel_transfer();
                Ok(json!({ "cancelled": true }))
            }
            "fs_play_folder" => self.cmd_fs_play_folder(&args),
            "fs_expand_container" => self.cmd_fs_expand_container(&args),
            "lan_sync_status" => Ok(self.lan_sync.status_json()),
            "lan_sync_start" => {
                if let Some(dev_name) = opt_str(&args, &["deviceName", "modelName"]) {
                    self.lan_sync.set_device_identity(Some(&dev_name), None);
                }
                let target_dir = opt_str(&args, &["targetDir", "targetMusicDir"])
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| {
                        self.db
                            .get_settings()
                            .map(|s| s.default_download_dir)
                            .unwrap_or_else(|_| AppSettings::default().default_download_dir)
                    });
                let port = opt_u64(&args, &["port"])
                    .and_then(|p| u16::try_from(p).ok())
                    .unwrap_or(DEFAULT_LAN_SYNC_PORT);
                let lib_clone = self.library.clone();
                let site_clone = Arc::clone(&self.site);
                let cb: AutoScanCallback = Arc::new(move |album_dir: PathBuf| {
                    if let Err(err) = lib_clone.scan_album_folder(&album_dir) {
                        warn!(
                            "LAN sync auto-scan skipped for {}: {}",
                            album_dir.display(),
                            err
                        );
                    } else {
                        site_clone.invalidate_caches();
                    }
                });
                let _ = self.runtime.block_on(self.lan_sync.start(
                    PathBuf::from(target_dir),
                    port,
                    Some(cb),
                ))?;
                Ok(self.lan_sync.status_json())
            }
            "lan_sync_stop" => {
                let _ = self.lan_sync.stop();
                Ok(self.lan_sync.status_json())
            }

            // ================================================================
            // 12. Settings, Hardware Caps, Backup & Verified APK Updater
            // ================================================================
            "settings_get" => to_json(self.db.get_settings()?),
            "settings_save" => {
                let mut settings: AppSettings = serde_json::from_value(args).map_err(|e| {
                    AppError::InvalidInput(format!("解析应用设置失败: {e}"))
                })?;
                settings.ram_preload_max_mb = sanitize_ram_preload_mb(settings.ram_preload_max_mb);
                settings.max_concurrent_downloads = settings.max_concurrent_downloads.clamp(1, 2);
                settings.usb_hw_volume_safe_ceiling_db =
                    if settings.usb_hw_volume_safe_ceiling_db.is_finite() {
                        settings.usb_hw_volume_safe_ceiling_db.clamp(-60.0, 0.0)
                    } else {
                        -24.0
                    };
                self.db.save_settings(&settings)?;
                self.audio.apply_settings(&settings);
                to_json(settings)
            }
            "audio_hardware_caps" => to_json(self.hardware_capabilities()),
            "audio_sync_hal_caps" => self.cmd_audio_sync_hal_caps(&args),
            "uac2_status" => to_json(self.uac2.status()),
            "uac_get_hw_volume" => to_json(self.uac2.hardware_volume_state()),
            "uac_set_hw_volume" => {
                let st = if let Some(raw_i64) = args
                    .get("volumeRaw")
                    .or_else(|| args.get("raw"))
                    .and_then(Value::as_i64)
                {
                    self.uac2
                        .set_hardware_volume_raw(raw_i64.clamp(i16::MIN as i64, i16::MAX as i64) as i16)?
                } else {
                    let db = opt_f64(&args, &["volumeDb", "db"]).ok_or_else(|| {
                        AppError::InvalidInput("缺少 volumeDb 或 volumeRaw 参数".to_string())
                    })? as f32;
                    self.uac2.set_hardware_volume_db(db)?
                };
                let usb = self.uac2.status();
                if usb.connected {
                    let _ = self
                        .db
                        .save_usb_dac_volume(usb.vid, usb.pid, st.current_raw, st.muted);
                    self.apply_usb_session_to_audio(&usb);
                }
                to_json(st)
            }
            "uac_step_hw_volume" => {
                let delta = args
                    .get("delta")
                    .or_else(|| args.get("deltaSteps"))
                    .and_then(Value::as_i64)
                    .unwrap_or(0)
                    .clamp(-32, 32) as i32;
                let step_db = opt_f64(&args, &["stepDb"]).map(|v| v as f32);
                let st = self.uac2.step_hardware_volume(delta, step_db)?;
                let usb = self.uac2.status();
                if usb.connected {
                    let _ = self
                        .db
                        .save_usb_dac_volume(usb.vid, usb.pid, st.current_raw, st.muted);
                    self.apply_usb_session_to_audio(&usb);
                }
                to_json(st)
            }
            "uac_set_hw_mute" => {
                let muted = opt_bool(&args, &["muted", "mute"]).unwrap_or(false);
                let st = self.uac2.set_hardware_mute(muted)?;
                let usb = self.uac2.status();
                if usb.connected {
                    let _ = self
                        .db
                        .save_usb_dac_volume(usb.vid, usb.pid, st.current_raw, st.muted);
                    self.apply_usb_session_to_audio(&usb);
                }
                to_json(st)
            }
            "backup_export" => {
                let dest_path = req_str(&args, &["destPath", "path"])?;
                let rules_json = self.site.export_rules_json().ok();
                let bytes_written =
                    export_backup_to_path(&self.db, rules_json, Path::new(&dest_path))?;
                Ok(json!({
                    "bytesWritten": bytes_written,
                    "destPath": dest_path,
                }))
            }
            "backup_import" => {
                let src_path = req_str(&args, &["srcPath", "path"])?;
                let (summary, restored_rules) =
                    import_backup_from_path(&self.db, Path::new(&src_path))?;
                if let Some(rules_json) = restored_rules {
                    let _ = self.site.import_rules_json(&rules_json);
                }
                if let Ok(settings) = self.db.get_settings() {
                    self.audio.apply_settings(&settings);
                }
                to_json(summary)
            }
            "backup_export_journal_snapshot" => {
                let dest_path = req_str(&args, &["destPath", "path"])?;
                let dev_name = opt_str(&args, &["deviceName"])
                    .unwrap_or_else(|| "HiResDesk DAP".to_string());
                let bytes_written = crate::ecosystem::export_journal_snapshot_to_path(
                    &self.db,
                    &dev_name,
                    Path::new(&dest_path),
                )?;
                Ok(json!({
                    "ok": true,
                    "bytesWritten": bytes_written,
                    "destPath": dest_path,
                }))
            }
            "backup_import_journal_snapshot" => {
                let src_path = req_str(&args, &["srcPath", "path"])?;
                let summary = crate::ecosystem::import_journal_snapshot_from_path(
                    &self.db,
                    Path::new(&src_path),
                )?;
                emit_event(
                    self.event_sink.as_ref(),
                    crate::ecosystem::LIBRARY_JOURNAL_SYNCED_EVENT,
                    &serde_json::json!({ "summary": summary, "source": "snapshot_file" }),
                );
                to_json(summary)
            }
            "updater_check" => {
                let check = if let Some(ver) = opt_str(&args, &["currentVersion", "version"]) {
                    let custom = UpdaterService::new(
                        self.cache_dir.clone(),
                        Arc::clone(&self.event_sink),
                        Some(ver),
                    )?;
                    self.runtime.block_on(custom.check_update())?
                } else {
                    self.runtime.block_on(self.updater.check_update())?
                };
                to_json(check)
            }
            "updater_download" => {
                let download_url = req_str(&args, &["downloadUrl", "url"])?;
                let expected_sha256 = opt_str(&args, &["expectedSha256", "sha256"]);
                let expected_size = opt_u64(&args, &["expectedSize", "assetSize"]).unwrap_or(0);
                let asset_name = opt_str(&args, &["assetName"]);
                let latest_version = opt_str(&args, &["latestVersion", "version"]);
                let res = self.runtime.block_on(self.updater.download_apk(
                    &download_url,
                    expected_sha256.as_deref(),
                    expected_size,
                    asset_name.as_deref(),
                    latest_version.as_deref(),
                ))?;
                to_json(res)
            }

            other => Err(AppError::InvalidInput(format!(
                "未知的原生命令: {other}"
            ))),
        }
    }

    fn cmd_site_fetch_catalog(&self, args: &Value) -> AppResult<Value> {
        let section = parse_catalog_section(opt_str(args, &["section"]).as_deref());
        let force_refresh = opt_bool(args, &["forceRefresh"]).unwrap_or(false);
        let keyword = opt_str(args, &["query", "keyword"]);
        let mut param_name = opt_str(args, &["paramName"]);
        let mut param_value = opt_str(args, &["paramValue"]);
        let mut label_id = opt_str(args, &["labelId"]);

        let mut extra_filters: BTreeMap<String, String> = BTreeMap::new();
        if let Some(filter_obj) = args.get("filters").and_then(Value::as_object) {
            for (k, v) in filter_obj {
                let key = k.trim();
                let val = v.as_str().map(str::trim).unwrap_or("");
                if !key.is_empty() && !val.is_empty() {
                    extra_filters.insert(key.to_string(), val.to_string());
                }
            }
        }

        let rules = self.site.current_rules();
        if !extra_filters.is_empty() {
            if let Some(lid) = extra_filters.remove(&rules.query_params.label_id_param) {
                if label_id.is_none() {
                    label_id = Some(lid);
                }
            }
            if param_name.is_none() && param_value.is_none() {
                if let Some((k, v)) = extra_filters.iter().next() {
                    param_name = Some(k.clone());
                    param_value = Some(v.clone());
                }
                if let Some(ref k) = param_name {
                    extra_filters.remove(k);
                }
            }
        }

        let query = CatalogQuery {
            section,
            keyword,
            param_name,
            param_value,
            label_id,
            force_refresh,
        };

        let page = if extra_filters.is_empty() {
            self.runtime.block_on(self.site.fetch_catalog(query))?
        } else {
            let mut url = self.site.build_catalog_url(&query)?;
            for (k, v) in extra_filters {
                let sep = if url.contains('?') { '&' } else { '?' };
                url.push(sep);
                url.push_str(&urlencoding::encode(&k));
                url.push('=');
                url.push_str(&urlencoding::encode(&v));
            }
            self.runtime
                .block_on(self.site.fetch_catalog_by_url(section, &url, force_refresh))?
        };

        to_json(page)
    }

    fn cmd_site_fetch_catalog_url(&self, args: &Value) -> AppResult<Value> {
        let url = req_str(args, &["url", "cursorUrl"])?;
        let section = parse_catalog_section(opt_str(args, &["section"]).as_deref());
        let force_refresh = opt_bool(args, &["forceRefresh"]).unwrap_or(false);
        let page = self
            .runtime
            .block_on(self.site.fetch_catalog_by_url(section, &url, force_refresh))?;
        to_json(page)
    }

    fn cmd_site_fetch_album_detail(&self, args: &Value) -> AppResult<Value> {
        let album_id = opt_str(args, &["albumId", "id"]).unwrap_or_default();
        let detail_url = opt_str(args, &["detailUrl", "url"]);
        let force_refresh = opt_bool(args, &["forceRefresh"]).unwrap_or(false);
        let detail = self.runtime.block_on(self.site.fetch_album_detail(
            &album_id,
            detail_url.as_deref(),
            force_refresh,
        ))?;
        to_json(detail)
    }

    fn cmd_playback_play_track(&self, args: &Value) -> AppResult<Value> {
        let track_id = req_str(args, &["trackId", "id"])?;
        let album_id = opt_str(args, &["albumId"]);
        let queue_ids = opt_string_vec(args, &["queueTrackIds"]);

        let state = if let Some(qids) = queue_ids.filter(|v| !v.is_empty()) {
            let mut tracks = self.resolve_tracks_by_ids(&qids);
            let start_idx = if let Some(pos) = tracks.iter().position(|t| t.id == track_id) {
                pos
            } else {
                let target = self
                    .db
                    .get_local_track(&track_id)?
                    .ok_or_else(|| AppError::NotFound(format!("未找到曲目: {track_id}")))?;
                tracks.insert(0, target);
                0
            };
            self.audio.play_queue(tracks, start_idx)?
        } else if let Some(aid) = album_id.filter(|s| !s.trim().is_empty()) {
            let album_tracks = self.db.get_album_tracks(&aid)?;
            if album_tracks.iter().any(|t| t.id == track_id) {
                self.audio.play_album(&aid, Some(&track_id))?
            } else {
                let target = self
                    .db
                    .get_local_track(&track_id)?
                    .ok_or_else(|| AppError::NotFound(format!("未找到曲目: {track_id}")))?;
                self.audio.play_track(target)?
            }
        } else {
            let target = self
                .db
                .get_local_track(&track_id)?
                .ok_or_else(|| AppError::NotFound(format!("未找到曲目: {track_id}")))?;
            self.audio.play_track(target)?
        };

        self.sync_uac2_stream_state();
        let _ = self.audio.save_session();
        to_json(state)
    }

    fn cmd_pc_library_play_album(&self, args: &Value) -> AppResult<Value> {
        let album_id = req_str(args, &["albumId", "id"])?;
        let track_id_opt = opt_str(args, &["trackId"]);
        let start_index_opt = opt_u64(args, &["startIndex", "index"]).map(|v| v as usize);

        let detail = if let Some(cached) = self.pc_home.cached_album_detail(&album_id) {
            cached
        } else {
            self.runtime
                .block_on(self.pc_home.fetch_album_detail(&album_id))?
        };
        if detail.tracks.is_empty() {
            return Err(AppError::InvalidInput("该电脑专辑下没有可播放音轨".to_string()));
        }

        let start_idx = track_id_opt
            .as_deref()
            .and_then(|tid| detail.tracks.iter().position(|t| t.id == tid))
            .or(start_index_opt)
            .unwrap_or(0)
            .min(detail.tracks.len() - 1);

        let client = self.pc_home.lan_http_client();
        let mut queue_items: Vec<WirelessQueueItem> = Vec::with_capacity(detail.tracks.len());
        for (i, tr) in detail.tracks.iter().enumerate() {
            let filename = infer_pc_stream_filename(&tr.file_name, &tr.format, tr.track_no.max((i + 1) as u32));
            let cache_key = format!("pc_home_{}_{}", detail.album.id, tr.id);
            let planned = self.cloud_stager.planned_cache_path(&cache_key, Some(&filename));
            let mut req = ProgressiveStageRequest::new(cache_key.clone(), tr.stream_url.clone())
                .with_filename(filename.clone())
                .with_http_client(client.clone());
            if tr.size_bytes > 0 {
                req = req.with_expected_size(tr.size_bytes);
            }
            let local_tr = LocalTrack {
                id: format!("pc_{}", tr.id),
                album_id: format!("pc_alb_{}", detail.album.id),
                disc_no: tr.disc_no.max(1),
                track_no: if tr.track_no > 0 { tr.track_no } else { (i + 1) as u32 },
                title: tr.title.clone(),
                artist: if tr.artist.trim().is_empty() {
                    detail.album.artist.clone()
                } else {
                    tr.artist.clone()
                },
                file_path: planned.to_string_lossy().into_owned(),
                cue_path: None,
                start_secs: 0.0,
                end_secs: None,
                duration_secs: tr.duration_secs,
                format: tr.format.clone(),
                sample_rate: tr.sample_rate,
                bit_depth: tr.bit_depth,
                channels: 2,
                bitrate_kbps: tr.bitrate_kbps,
                is_favorite: tr.is_favorite,
                cover_path: detail.album.cover_url.clone(),
            };
            queue_items.push(WirelessQueueItem {
                track: local_tr,
                stage_req: Some((planned, req, filename)),
            });
        }

        let initial_state = launch_wireless_queue_playback(
            self.runtime.handle(),
            &self.audio,
            &self.cloud_stager,
            &self.uac2,
            queue_items,
            start_idx,
            None,
            true,
        )?;
        to_json(initial_state)
    }

    fn cmd_pc_library_play_playlist(&self, args: &Value) -> AppResult<Value> {
        let playlist_id = req_str(args, &["playlistId", "id", "name"])?;
        let start_index = opt_u64(args, &["startIndex", "index"]).unwrap_or(0) as usize;
        let mut playlists = self.pc_home.cached_playlists();
        if playlists.is_empty() {
            playlists = self.runtime.block_on(self.pc_home.fetch_pc_playlists())?;
        }
        let pl = playlists
            .into_iter()
            .find(|p| p.id == playlist_id || p.name.eq_ignore_ascii_case(&playlist_id))
            .ok_or_else(|| AppError::NotFound(format!("未找到电脑歌单: {playlist_id}")))?;
        if pl.tracks.is_empty() {
            return Err(AppError::InvalidInput("该电脑歌单为空".to_string()));
        }
        let target_root = self.resolve_primary_music_root();
        let client = self.pc_home.lan_http_client();
        let mut queue_items: Vec<WirelessQueueItem> = Vec::with_capacity(pl.tracks.len());

        for (i, tr) in pl.tracks.iter().enumerate() {
            let wire = HandoffTrackWire {
                id: tr.id.clone(),
                album_id: tr.album_id.clone(),
                title: tr.title.clone(),
                artist: tr.artist.clone(),
                album: tr.album.clone(),
                track_no: tr.track_no,
                disc_no: tr.disc_no,
                relative_path: tr.relative_path.clone(),
                file_name: tr.file_name.clone(),
                format: tr.format.clone(),
                sample_rate: tr.sample_rate,
                bit_depth: tr.bit_depth,
                duration_secs: tr.duration_secs,
                size_bytes: tr.size_bytes,
                stream_url: tr.stream_url.clone(),
                cover_url: None,
            };
            if let Some(local_tr) = resolve_handoff_track_locally(&self.db, &target_root, &wire) {
                queue_items.push(WirelessQueueItem {
                    track: local_tr,
                    stage_req: None,
                });
            } else if !tr.stream_url.trim().is_empty() {
                let filename =
                    infer_pc_stream_filename(&tr.file_name, &tr.format, tr.track_no.max((i + 1) as u32));
                let cache_key = format!("pc_pl_{}_{}", pl.id, tr.id);
                let planned = self.cloud_stager.planned_cache_path(&cache_key, Some(&filename));
                let mut req = ProgressiveStageRequest::new(cache_key, tr.stream_url.clone())
                    .with_filename(filename.clone())
                    .with_http_client(client.clone());
                if tr.size_bytes > 0 {
                    req = req.with_expected_size(tr.size_bytes);
                }
                let local_tr = LocalTrack {
                    id: format!("pc_pl_{}_{}", pl.id, tr.id),
                    album_id: format!("pc_alb_{}", tr.album_id),
                    disc_no: tr.disc_no.max(1),
                    track_no: if tr.track_no > 0 { tr.track_no } else { (i + 1) as u32 },
                    title: tr.title.clone(),
                    artist: tr.artist.clone(),
                    file_path: planned.to_string_lossy().into_owned(),
                    cue_path: None,
                    start_secs: 0.0,
                    end_secs: None,
                    duration_secs: tr.duration_secs,
                    format: tr.format.clone(),
                    sample_rate: tr.sample_rate,
                    bit_depth: tr.bit_depth,
                    channels: 2,
                    bitrate_kbps: tr.bitrate_kbps,
                    is_favorite: tr.is_favorite,
                    cover_path: None,
                };
                queue_items.push(WirelessQueueItem {
                    track: local_tr,
                    stage_req: Some((planned, req, filename)),
                });
            }
        }

        if queue_items.is_empty() {
            return Err(AppError::InvalidInput("该歌单曲目缺少无线流地址且本机未缓存".to_string()));
        }
        let idx = start_index.min(queue_items.len() - 1);
        let initial_state = launch_wireless_queue_playback(
            self.runtime.handle(),
            &self.audio,
            &self.cloud_stager,
            &self.uac2,
            queue_items,
            idx,
            None,
            true,
        )?;
        to_json(initial_state)
    }

    fn cmd_pc_library_handoff_to_pc(&self, _args: &Value) -> AppResult<Value> {
        let target_root = self.resolve_primary_music_root();
        let snap = build_now_playing_wire_snapshot(&self.db, &self.audio, &target_root, "HiResDesk DAP");
        let Some(current) = snap.current_track else {
            return Err(AppError::InvalidInput("当前没有正在播放的曲目可推送接力".to_string()));
        };

        let lan_st = self.lan_sync.status();
        let (source_base_url, source_pin) = if lan_st.running {
            let base = lan_st.advertised_url.clone().or_else(|| {
                crate::ecosystem::detect_local_ipv4()
                    .map(|ip| format!("http://{ip}:{}", lan_st.listen_port))
            });
            (base, Some(self.lan_sync.pairing_pin()))
        } else {
            (None, None)
        };

        let payload = HandoffRequestWire {
            position_secs: snap.position_secs,
            auto_play: true,
            loop_mode: Some(snap.loop_mode),
            queue_index: Some(snap.queue_index),
            source_base_url,
            source_pin,
            current_track: Some(current.clone()),
            queue: snap.queue,
        };

        let pc_resp = self
            .runtime
            .block_on(self.pc_home.push_handoff_to_pc(&payload))?;
        let _ = self.audio.pause();

        Ok(json!({
            "ok": true,
            "direction": "toPc",
            "title": current.title,
            "positionSecs": payload.position_secs,
            "peerResponse": pc_resp,
        }))
    }

    fn cmd_pc_library_handoff_from_pc(&self, _args: &Value) -> AppResult<Value> {
        let (pairing, pc_snap) = self
            .runtime
            .block_on(self.pc_home.fetch_pc_now_playing())?;
        let Some(current) = pc_snap.current_track else {
            return Err(AppError::InvalidInput("电脑端当前没有播放中的曲目".to_string()));
        };

        let target_root = self.resolve_primary_music_root();
        let req = HandoffRequestWire {
            position_secs: pc_snap.position_secs,
            auto_play: true,
            loop_mode: Some(pc_snap.loop_mode),
            queue_index: Some(pc_snap.queue_index),
            source_base_url: Some(format!("http://{}:{}", pairing.host, pairing.http_port)),
            source_pin: Some(pairing.pin.clone()),
            current_track: Some(current),
            queue: pc_snap.queue,
        };

        let result = execute_incoming_handoff(
            &self.db,
            &self.audio,
            &self.cloud_stager,
            &self.uac2,
            &self.event_sink,
            self.pc_home.lan_http_client(),
            self.runtime.handle(),
            req,
            &target_root,
        )?;
        self.runtime
            .block_on(self.pc_home.notify_pc_pause_after_pickup(&pairing));
        Ok(result)
    }

    fn resolve_primary_music_root(&self) -> PathBuf {
        let settings = self.db.get_settings().unwrap_or_default();
        let dl = settings.default_download_dir.trim();
        if !dl.is_empty() {
            return PathBuf::from(dl);
        }
        if let Ok(overview) = self.dual_storage.inspect(false) {
            let d = overview.default_download_dir.trim();
            if !d.is_empty() {
                return PathBuf::from(d);
            }
            if let Some(v) = overview
                .volumes
                .iter()
                .find(|v| !v.music_path.trim().is_empty())
            {
                return PathBuf::from(&v.music_path);
            }
        }
        self.files_dir.join("Music")
    }

    fn cmd_pc_library_download_album(&self, args: &Value) -> AppResult<Value> {
        let album_id = req_str(args, &["albumId", "id"])?;
        let target_root = if let Some(dir) = opt_str(args, &["targetDir"]) {
            PathBuf::from(dir)
        } else {
            let settings = self.db.get_settings().unwrap_or_default();
            let dl = settings.default_download_dir.trim();
            if !dl.is_empty() {
                PathBuf::from(dl)
            } else if let Ok(overview) = self.dual_storage.inspect(false) {
                let d = overview.default_download_dir.trim();
                if !d.is_empty() {
                    PathBuf::from(d)
                } else {
                    overview
                        .volumes
                        .iter()
                        .find(|v| !v.music_path.trim().is_empty())
                        .map(|v| PathBuf::from(&v.music_path))
                        .unwrap_or_else(|| self.files_dir.join("Music"))
                }
            } else {
                self.files_dir.join("Music")
            }
        };

        let res = self
            .runtime
            .block_on(self.pc_home.download_album_to_local(&album_id, &target_root))?;

        let scan_dir = PathBuf::from(&res.dest_dir);
        let _ = self.library.scan_roots(&[scan_dir]);
        emit_event(
            self.event_sink.as_ref(),
            crate::ecosystem::LIBRARY_LAN_IMPORTED_EVENT,
            &json!({
                "albumDir": res.dest_dir,
                "albumTitle": res.album_title,
                "trackCount": res.downloaded_tracks,
                "source": "pc_home_library",
            }),
        );
        to_json(res)
    }

    fn cmd_play_cloud_stream(&self, args: &Value) -> AppResult<Value> {
        let share_url = req_str(args, &["shareUrl"])?;
        let share_pwd = opt_str(args, &["sharePwd", "pwd"]);
        let fs_id = opt_u64(args, &["fsId"]).ok_or_else(|| {
            AppError::InvalidInput("缺少百度网盘文件 fsId 参数".to_string())
        })?;
        let title = opt_str(args, &["title"]).unwrap_or_else(|| format!("Track {fs_id}"));
        let artist = opt_str(args, &["artist"]).unwrap_or_default();
        let cover_url = opt_str(args, &["coverUrl"]);

        let (stream_url, filename) = self.runtime.block_on(self.baidu.resolve_cloud_stream_url(
            &share_url,
            share_pwd.as_deref(),
            fs_id,
        ))?;

        let audition = AuditionTrack {
            title: title.clone(),
            artist: artist.clone(),
            url: stream_url.clone(),
            cover_url: cover_url.clone(),
            share_url: Some(share_url.clone()),
            share_pwd: share_pwd.clone(),
            fs_id: Some(fs_id),
            is_cloud_stream: true,
        };

        let gen = self.audio.next_cloud_stream_generation();

        // Immediately reflect buffering metadata to Kotlin UI, then stage lossless bytes
        // into cacheDir/cloud_stream so AudioDecoder decodes natively without any HTTP loopback.
        let initial_state = self.audio.play_audition(audition.clone())?;

        let client = self.baidu.download_client().clone();
        let audio = self.audio.clone();
        let audio_for_err = self.audio.clone();
        let uac2 = Arc::clone(&self.uac2);
        let stager = Arc::clone(&self.cloud_stager);

        self.runtime.spawn(async move {
            if let Err(err) = stage_and_play_cloud_stream(
                client,
                audio,
                uac2,
                stager,
                audition,
                filename,
                gen,
            )
            .await
            {
                warn!("Cloud stream staging failed for fs_id={fs_id}: {err}");
                audio_for_err.fail_or_cancel_buffering(gen, Some(err.to_string()));
            }
        });

        to_json(initial_state)
    }

    fn cmd_play_web_audition(&self, args: &Value) -> AppResult<Value> {
        let raw_url = req_str(args, &["url", "streamUrl", "audioUrl"])?;
        let detail_url = opt_str(args, &["detailUrl", "referer"]);
        let title = opt_str(args, &["title"]).unwrap_or_else(|| "在线试听".to_string());
        let artist = opt_str(args, &["artist"]).unwrap_or_default();
        let cover_url = opt_str(args, &["coverUrl", "cover"]);

        // Fast-path if already pointing to a staged local file
        if Path::new(&raw_url).is_file() {
            let local_aud = AuditionTrack {
                title,
                artist,
                url: raw_url,
                cover_url,
                share_url: None,
                share_pwd: None,
                fs_id: None,
                is_cloud_stream: false,
            };
            let state = self.audio.play_audition(local_aud)?;
            self.sync_uac2_stream_state();
            return to_json(state);
        }

        let rules = self.site.current_rules();
        let resolved_url = crate::site::parser::resolve_site_stream_url(
            &raw_url,
            detail_url.as_deref(),
            &rules,
        )
        .unwrap_or_else(|| {
            let trimmed = raw_url.trim();
            if trimmed.starts_with("//") {
                format!("https:{trimmed}")
            } else if trimmed.starts_with('/') {
                format!("https://hr.cnhifi.net{trimmed}")
            } else {
                trimmed.to_string()
            }
        });

        let parsed = url::Url::parse(&resolved_url)
            .map_err(|e| AppError::InvalidInput(format!("无效的在线试听 URL: {e}")))?;
        if parsed.scheme() != "https" && parsed.scheme() != "http" {
            return Err(AppError::InvalidInput(format!(
                "不支持的在线试听协议: {}",
                parsed.scheme()
            )));
        }

        let audition = AuditionTrack {
            title,
            artist,
            url: resolved_url,
            cover_url,
            share_url: None,
            share_pwd: None,
            fs_id: None,
            is_cloud_stream: false,
        };

        let gen = self.audio.next_cloud_stream_generation();
        let initial_state = self.audio.play_audition(audition.clone())?;
        let _ = self
            .audio
            .update_cloud_buffering_text(gen, "正在缓冲在线试听音轨...".to_string());

        let client = self.baidu.download_client().clone();
        let audio = self.audio.clone();
        let audio_for_err = self.audio.clone();
        let uac2 = Arc::clone(&self.uac2);
        let stager = Arc::clone(&self.cloud_stager);

        self.runtime.spawn(async move {
            if let Err(err) =
                stage_and_play_web_audition(client, audio, uac2, stager, audition, gen).await
            {
                warn!("Web audition staging failed: {err}");
                audio_for_err.fail_or_cancel_buffering(gen, Some(err.to_string()));
            }
        });

        to_json(initial_state)
    }

    fn cmd_audio_sync_hal_caps(&self, args: &Value) -> AppResult<Value> {
        if !self.uac2.is_attached() {
            let defaults = HardwareAudioCapabilities::default();
            let device_name = opt_str(args, &["deviceName", "activeOutputName"])
                .unwrap_or_else(|| defaults.device_name.clone());
            let route_type = opt_str(args, &["activeRouteType", "activeOutputType"])
                .unwrap_or_else(|| "builtinDirect".to_string());
            let direct_pcm = opt_bool(args, &["directPcmSupported"]).unwrap_or(true);
            let usb_connected = opt_bool(
                args,
                &["isUsbDacConnected", "usbDacConnected", "usbUac2Connected"],
            )
            .unwrap_or(false)
                || route_type.eq_ignore_ascii_case("usb_dac")
                || route_type.eq_ignore_ascii_case("usbUac2");
            let uac2_excl =
                opt_bool(args, &["uac2ExclusiveActive", "uac2ExclusiveSupported"]).unwrap_or(false);

            let device_id = opt_str(args, &["deviceId"]).unwrap_or_else(|| {
                match route_type.to_ascii_lowercase().as_str() {
                    "bluetooth" => "bluetooth-output".to_string(),
                    "speaker" => "builtin-speaker".to_string(),
                    "wired_direct" => "wired-direct".to_string(),
                    "usb_dac" | "usbuac2" => "usb-dac".to_string(),
                    _ => "builtin-dac".to_string(),
                }
            });

            let active_output_mode = opt_str(args, &["activeOutputMode"]).unwrap_or_else(|| {
                if usb_connected && uac2_excl {
                    "usbUac2Exclusive".to_string()
                } else if direct_pcm {
                    "builtInDirectDac".to_string()
                } else {
                    "androidTrackFallback".to_string()
                }
            });

            let supported_sample_rates: Vec<u32> = args
                .get("supportedSampleRates")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_u64)
                        .filter_map(|n| u32::try_from(n).ok())
                        .filter(|&n| n > 0)
                        .collect::<Vec<_>>()
                })
                .filter(|v| !v.is_empty())
                .unwrap_or(defaults.supported_sample_rates);

            let supported_bit_depths: Vec<u16> = args
                .get("supportedBitDepths")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_u64)
                        .filter_map(|n| u16::try_from(n).ok())
                        .filter(|&n| n > 0)
                        .collect::<Vec<_>>()
                })
                .filter(|v| !v.is_empty())
                .unwrap_or(defaults.supported_bit_depths);

            // Raw DoP v1.1 (0x05/0xFA) is ONLY supported over External USB-C UAC2 kernel-bypass (`usbfs`).
            // Android Built-in AudioTrack (`direct_pcm` without `uac2_excl`) renders PCM_32BIT strictly as
            // linear signed 32-bit PCM and would play raw DoP carrier frames as full-scale static.
            let can_dop = usb_connected && uac2_excl;
            let dop64 = can_dop
                && opt_bool(args, &["dop64Supported", "supportsDop64"]).unwrap_or(false);
            let dop128 = can_dop
                && opt_bool(args, &["dop128Supported", "supportsDop128"]).unwrap_or(false);
            let dop256 = can_dop
                && opt_bool(args, &["dop256Supported", "supportsDop256"]).unwrap_or(false);
            let native_dsd = opt_bool(args, &["nativeDsdSupported"]).unwrap_or(false);
            let routed_sr = opt_u64(args, &["routedSampleRate"]).unwrap_or(0) as u32;
            let max_channels = opt_u64(args, &["maxChannels"])
                .and_then(|n| u16::try_from(n).ok())
                .map(|n| n.max(1))
                .unwrap_or(2);
            let usb_vid = opt_u64(args, &["usbVendorId", "usbDacVid"])
                .filter(|&v| v > 0 && v <= u16::MAX as u64)
                .map(|v| v as u16);
            let usb_pid = opt_u64(args, &["usbProductId", "usbDacPid"])
                .filter(|&v| v > 0 && v <= u16::MAX as u64)
                .map(|v| v as u16);

            let caps = HardwareAudioCapabilities {
                active_output_mode,
                device_id: device_id.clone(),
                device_name: device_name.clone(),
                is_usb_dac_connected: usb_connected,
                usb_vendor_id: usb_vid,
                usb_product_id: usb_pid,
                direct_pcm_supported: direct_pcm,
                uac2_exclusive_supported: usb_connected && uac2_excl,
                supported_sample_rates,
                supported_bit_depths,
                max_channels,
                dop64_supported: dop64,
                dop128_supported: dop128,
                dop256_supported: dop256,
                native_dsd_supported: native_dsd,
                routed_sample_rate: routed_sr,
                fixed_volume_0db: true,
                dsp_disabled: true,
                hw_volume_supported: false,
                hw_volume_muted: false,
                hw_volume_cur_db: 0.0,
                hw_volume_min_db: -64.0,
                hw_volume_max_db: 0.0,
                hw_volume_step_db: 0.5,
                probed_at: Utc::now().timestamp(),
            };
            self.audio.update_hardware_capabilities(caps);
            self.audio.set_active_output_route(
                &device_id,
                &device_name,
                usb_connected && uac2_excl,
                direct_pcm,
                routed_sr,
            );
        }
        to_json(self.hardware_capabilities())
    }

    fn cmd_fs_transfer(&self, args: &Value) -> AppResult<Value> {
        let sources = opt_string_vec(args, &["sources", "paths"]).unwrap_or_default();
        if sources.is_empty() {
            return Err(AppError::InvalidInput(
                "待复制或移动的源路径列表不能为空".to_string(),
            ));
        }
        let target = req_str(args, &["targetDir", "target"])?;
        let is_move = opt_bool(args, &["isMove", "move"]).unwrap_or(false);

        if is_move {
            let source_paths: Vec<PathBuf> = sources.iter().map(PathBuf::from).collect();
            self.audio
                .release_for_library_delete(None, None, &source_paths);
            self.sync_uac2_stream_state();
        }

        let res = self
            .file_manager
            .transfer_entries(&sources, Path::new(&target), is_move)?;

        if is_move {
            for (src, dst) in sources.iter().zip(res.dest_paths.iter()) {
                let _ = self.db.rebase_directory_tree_paths(src, dst);
            }
            let _ = self.library.prune_missing_entries();
        }

        // Index transferred album folders / target directory into SQLite library
        let mut scanned_dirs: HashSet<PathBuf> = HashSet::new();
        for dest in &res.dest_paths {
            let dp = Path::new(dest);
            if dp.is_dir() {
                if scanned_dirs.insert(dp.to_path_buf()) {
                    let _ = self.library.scan_album_folder(dp);
                }
            } else if let Some(parent) = dp.parent() {
                if scanned_dirs.insert(parent.to_path_buf()) {
                    let _ = self.library.scan_album_folder(parent);
                }
            }
        }
        if scanned_dirs.is_empty() && Path::new(&target).is_dir() {
            let _ = self.library.scan_album_folder(Path::new(&target));
        }
        self.site.invalidate_caches();

        to_json(res)
    }

    fn cmd_fs_play_folder(&self, args: &Value) -> AppResult<Value> {
        let raw_folder = req_str(args, &["folderPath", "path"])?;
        let mut opt_start = opt_str(args, &["startFilePath", "filePath", "startPath"]);
        let opt_start_track_no = opt_u64(args, &["startTrackNo", "trackNo"])
            .and_then(|n| u32::try_from(n).ok())
            .filter(|&n| n > 0);
        let opt_start_disc_no = opt_u64(args, &["startDiscNo", "discNo"])
            .and_then(|n| u32::try_from(n).ok())
            .filter(|&n| n > 0);
        let opt_start_index = opt_u64(args, &["startIndex", "index"]).map(|n| n as usize);
        let raw_path = Path::new(&raw_folder);

        let folder_path: PathBuf = if raw_path.is_file() {
            if opt_start.is_none() {
                opt_start = Some(raw_folder.clone());
            }
            raw_path
                .parent()
                .map(Path::to_path_buf)
                .ok_or_else(|| AppError::InvalidInput("无法解析文件所在父目录".to_string()))?
        } else {
            raw_path.to_path_buf()
        };

        if !folder_path.is_dir() {
            return Err(AppError::NotFound(format!(
                "目录不存在: {}",
                folder_path.display()
            )));
        }

        let mut tracks: Vec<LocalTrack> = Vec::new();

        // Fast-path (< 1ms): if SQLite already has indexed album(s) at or under `folder_path`,
        // load their tracks directly with zero disk re-probe and zero SQLite churn.
        let folder_key = normalize_path_match_key(&folder_path.to_string_lossy());
        if let Ok(all_albums) = self.db.list_local_albums_by_folder(&folder_path.to_string_lossy()) {
            let mut matched_albums = all_albums;
            if !matched_albums.is_empty() {
                matched_albums.sort_by(|a, b| natural_str_cmp(&a.folder_path, &b.folder_path));
                for alb in &matched_albums {
                    if let Ok(alb_tracks) = self.db.get_album_tracks(&alb.id) {
                        for t in alb_tracks {
                            if crate::audio::scanner::extract_physical_path_from_uri_or_path(
                                &t.file_path,
                            )
                            .is_file()
                            {
                                tracks.push(t);
                            }
                        }
                    }
                }
            }
        }

        if tracks.is_empty() {
            if let Ok(all_albums) = self.db.list_local_albums(None, None, false) {
                let mut matched_albums: Vec<_> = all_albums
                    .into_iter()
                    .filter(|a| {
                        let ak = normalize_path_match_key(&a.folder_path);
                        ak == folder_key
                            || (ak.len() > folder_key.len()
                                && ak.starts_with(&folder_key)
                                && ak.as_bytes().get(folder_key.len()) == Some(&b'/'))
                    })
                    .collect();
                if !matched_albums.is_empty() {
                    matched_albums.sort_by(|a, b| natural_str_cmp(&a.folder_path, &b.folder_path));
                    for alb in &matched_albums {
                        if let Ok(alb_tracks) = self.db.get_album_tracks(&alb.id) {
                            for t in alb_tracks {
                                if crate::audio::scanner::extract_physical_path_from_uri_or_path(
                                    &t.file_path,
                                )
                                .is_file()
                                {
                                    tracks.push(t);
                                }
                            }
                        }
                    }
                }
            }
        }

        // Unindexed folder browse playback: strictly `max_depth(1)`, ZERO SQLite pollution,
        // and per-track sidecar / own embedded `audio-cover://` resolution BEFORE any folder cover fallback.
        if tracks.is_empty() {
            let is_shared_dir = crate::audio::scanner::is_shared_or_singles_dir(&folder_path);
            let folder_cover = if is_shared_dir {
                None
            } else {
                find_folder_cover(&folder_path).map(|p| p.to_string_lossy().into_owned())
            };
            let mut entries: Vec<PathBuf> = fs::read_dir(&folder_path)
                .map_err(AppError::from)?
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.is_file())
                .filter(|p| {
                    let ext = p
                        .extension()
                        .and_then(|e| e.to_str())
                        .unwrap_or("")
                        .to_ascii_lowercase();
                    is_supported_audio_file(p) || ext == "cue" || ext == "iso"
                })
                .collect();
            entries.sort_by(|a, b| natural_str_cmp(&a.to_string_lossy(), &b.to_string_lossy()));
            tracks = synthesize_adhoc_tracks_from_files(&entries);
            for t in &mut tracks {
                if t.cover_path.is_none() {
                    let tp = crate::audio::scanner::extract_physical_path_from_uri_or_path(
                        &t.file_path,
                    );
                    if let Some(sidecar) = crate::audio::scanner::find_stem_sidecar_cover_file(&tp) {
                        t.cover_path = Some(sidecar.to_string_lossy().into_owned());
                    } else if tp.is_file() && file_has_embedded_cover(&tp) {
                        t.cover_path = Some(format_audio_cover_uri(&tp));
                    } else if let Some(ref fc) = folder_cover {
                        t.cover_path = Some(fc.clone());
                    }
                }
            }
        }

        if tracks.is_empty() {
            return Err(AppError::NotFound(format!(
                "目录 '{}' 中没有可播放的无损音频文件",
                folder_path.display()
            )));
        }

        let start_idx = resolve_folder_play_start_index(
            &tracks,
            opt_start.as_deref(),
            opt_start_track_no,
            opt_start_disc_no,
            opt_start_index,
        );

        let state = self.audio.play_queue(tracks, start_idx)?;
        self.sync_uac2_stream_state();
        let _ = self.audio.save_session();
        to_json(state)
    }

    fn cmd_fs_expand_container(&self, args: &Value) -> AppResult<Value> {
        let raw_path = req_str(args, &["path", "filePath"])?;
        let path = Path::new(&raw_path);
        if !path.is_file() {
            return Err(AppError::NotFound(format!(
                "容器文件不存在: {}",
                path.display()
            )));
        }
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let folder_cover = path
            .parent()
            .and_then(find_folder_cover)
            .map(|p| p.to_string_lossy().into_owned());

        let mut tracks: Vec<LocalTrack> = match ext.as_str() {
            "iso" => {
                let summaries =
                    expand_sacd_iso_tracks_fast(path).map_err(AppError::Internal)?;
                let iso_str = path.to_string_lossy().into_owned();
                summaries
                    .into_iter()
                    .map(|s| LocalTrack {
                        id: format!("iso-exp-{}-{}", s.start_lsn, s.track_no),
                        album_id: String::new(),
                        disc_no: 1,
                        track_no: s.track_no,
                        title: s.title,
                        artist: s.artist,
                        file_path: iso_str.clone(),
                        cue_path: Some(s.cue_uri),
                        start_secs: 0.0,
                        end_secs: None,
                        duration_secs: s.duration_secs,
                        format: if s.is_dst {
                            "SACD DST".to_string()
                        } else {
                            "DSD64".to_string()
                        },
                        sample_rate: s.sample_rate.max(2_822_400),
                        bit_depth: 1,
                        channels: s.channels.max(2),
                        bitrate_kbps: 5645,
                        is_favorite: false,
                        cover_path: folder_cover.clone(),
                    })
                    .collect()
            }
            "cue" => synthesize_adhoc_tracks_from_files(&[path.to_path_buf()]),
            _ => {
                return Err(AppError::InvalidInput(format!(
                    "不支持展开的容器格式: .{ext}"
                )));
            }
        };

        for t in &mut tracks {
            if t.cover_path.is_none() {
                t.cover_path = folder_cover.clone();
            }
        }
        to_json(tracks)
    }

    fn cmd_play_cloud_stream_queue(&self, args: &Value) -> AppResult<Value> {
        let share_url = req_str(args, &["shareUrl"])?;
        let share_pwd = opt_str(args, &["sharePwd", "pwd"]);
        let start_index = opt_u64(args, &["startIndex", "index"]).unwrap_or(0) as usize;
        let cover_url = args
            .get("albumDetail")
            .and_then(|d| d.get("coverUrl"))
            .and_then(Value::as_str)
            .map(str::to_string)
            .or_else(|| opt_str(args, &["coverUrl"]));
        let default_artist = args
            .get("albumDetail")
            .and_then(|d| d.get("artist"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| opt_str(args, &["artist"]))
            .unwrap_or_default();

        let entries = args
            .get("entries")
            .and_then(Value::as_array)
            .ok_or_else(|| AppError::InvalidInput("缺少云端播放列表 entries".to_string()))?;
        if entries.is_empty() {
            return Err(AppError::InvalidInput("云端播放列表不能为空".to_string()));
        }

        let idx = start_index.min(entries.len() - 1);
        let target = &entries[idx];
        let fs_id = target
            .get("fsId")
            .and_then(Value::as_u64)
            .ok_or_else(|| AppError::InvalidInput("云端条目缺少 fsId".to_string()))?;
        let title = target
            .get("title")
            .or_else(|| target.get("filename"))
            .and_then(Value::as_str)
            .unwrap_or("Cloud Track")
            .to_string();
        let artist = target
            .get("artist")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| default_artist.clone());
        let expected_size = target.get("size").and_then(Value::as_u64).unwrap_or(0);

        let (stream_url, filename) = self.runtime.block_on(self.baidu.resolve_cloud_stream_url(
            &share_url,
            share_pwd.as_deref(),
            fs_id,
        ))?;
        let _ = crate::baidu::transfer::persist_rotated_cookies_to_db(&self.db);

        let audition = AuditionTrack {
            title,
            artist,
            url: stream_url.clone(),
            cover_url,
            share_url: Some(share_url.clone()),
            share_pwd: share_pwd.clone(),
            fs_id: Some(fs_id),
            is_cloud_stream: true,
        };

        let gen = self.audio.next_cloud_stream_generation();
        let initial_state = self.audio.play_audition(audition.clone())?;

        let stager = Arc::clone(&self.cloud_stager);
        let client = self.baidu.download_client().clone();
        let audio = self.audio.clone();
        let audio_for_err = self.audio.clone();
        let uac2 = Arc::clone(&self.uac2);

        self.runtime.spawn(async move {
            let cache_key = format!("cloud_fs_{fs_id}");
            let mut req = ProgressiveStageRequest::new(cache_key, stream_url)
                .with_filename(filename.clone())
                .with_user_agent(crate::baidu::oauth::BAIDU_SVIP_P2SP_UA)
                .with_http_client(client);
            if expected_size > 0 {
                req = req.with_expected_size(expected_size);
            }
            let session = match stager.start_or_attach(req).await {
                Ok(s) => s,
                Err(err) => {
                    audio_for_err.fail_or_cancel_buffering(gen, Some(err.to_string()));
                    return;
                }
            };
            if audio.current_cloud_stream_generation() != gen {
                session.cancel();
                return;
            }

            // `AudioDecoder::open` reads via raw `std::fs::File` (not `ProgressiveFileReader`),
            // so await full non-sparse completion across the 4 Range workers before opening
            // playback to guarantee zero sparse zero-filled holes mid-stream.
            let mut last_bytes = session.downloaded_bytes();
            let mut last_progress_at = Instant::now();
            let mut last_ui_tick = Instant::now() - Duration::from_millis(300);
            let stall_timeout = Duration::from_secs(30);

            while !session.is_complete() {
                if audio.current_cloud_stream_generation() != gen {
                    session.cancel();
                    return;
                }
                if session.is_cancelled() {
                    audio_for_err.fail_or_cancel_buffering(gen, None);
                    return;
                }
                if let Some(err) = session.error() {
                    audio_for_err.fail_or_cancel_buffering(gen, Some(err));
                    return;
                }

                let dl = session.downloaded_bytes();
                let total = session.total_bytes();
                if dl > last_bytes {
                    last_bytes = dl;
                    last_progress_at = Instant::now();
                } else if last_progress_at.elapsed() >= stall_timeout {
                    session.cancel();
                    audio_for_err.fail_or_cancel_buffering(
                        gen,
                        Some("云端无损流缓冲超时，请稍后重试".to_string()),
                    );
                    return;
                }

                if last_ui_tick.elapsed() >= Duration::from_millis(220) {
                    last_ui_tick = Instant::now();
                    let total_opt = (total > 0).then_some(total);
                    let msg = format_buffering_progress("正在缓冲云端无损流...", dl, total_opt);
                    if !audio.update_cloud_buffering_text(gen, msg) {
                        session.cancel();
                        return;
                    }
                }

                tokio::time::sleep(Duration::from_millis(50)).await;
            }

            if audio.current_cloud_stream_generation() != gen {
                return;
            }

            let mut staged = session.staged_path();
            // Single oversized files (> 512 MiB) stay at `.part` inside ProgressiveCloudStager;
            // promote to the real audio extension so AudioDecoder::open dispatches .dsf/.dff/.flac cleanly.
            if staged
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("part"))
            {
                let ext = Path::new(&filename)
                    .extension()
                    .and_then(|e| e.to_str())
                    .map(|s| s.to_ascii_lowercase())
                    .filter(|s| s.len() <= 8 && s.chars().all(|c| c.is_ascii_alphanumeric()))
                    .unwrap_or_else(|| "flac".to_string());
                let dest = stager.stage_external_stream_path(&format!("stream_{fs_id}.{ext}"));
                let _ = tokio::fs::remove_file(&dest).await;
                if tokio::fs::rename(&staged, &dest).await.is_ok() {
                    session.cancel();
                    stager.register_completed_external_file(dest.clone());
                    staged = dest;
                }
            }

            let staged_str = staged.to_string_lossy().into_owned();
            audio.set_cloud_staged_file_path(Some(staged_str.clone()));
            let mut ready_aud = audition;
            ready_aud.url = staged_str;
            if let Err(err) = audio.play_audition(ready_aud) {
                audio_for_err.fail_or_cancel_buffering(gen, Some(err.to_string()));
                return;
            }
            if uac2.is_attached() {
                let cfg = audio.active_stream_config();
                let mode = stream_mode_from_config(&cfg);
                let audio_pull = audio.clone();
                let _ = uac2.sync_active_stream(
                    audio.is_playing_fast() && cfg.active,
                    cfg.sample_rate,
                    cfg.bit_depth,
                    cfg.channels,
                    mode,
                    move |out| audio_pull.pull_audio_bytes(out),
                );
            }
        });

        to_json(initial_state)
    }

    fn resolve_tracks_by_ids(&self, ids: &[String]) -> Vec<LocalTrack> {
        self.db.get_local_tracks_by_ids_ordered(ids).unwrap_or_default()
    }
}

impl Drop for AppCore {
    fn drop(&mut self) {
        self.audio.set_stream_config_hook(None);
        self.uac2.set_disconnect_hook(None);
        self.uac2.stop_streaming();
        self.audio_hook_anchor.take();
    }
}

#[inline]
fn stream_mode_from_config(cfg: &ActiveStreamConfig) -> UsbStreamMode {
    if cfg.is_native_dsd {
        UsbStreamMode::NativeDsd
    } else if cfg.is_dop {
        UsbStreamMode::Dop
    } else {
        UsbStreamMode::Pcm
    }
}

fn normalize_path_match_key(raw: &str) -> String {
    let stripped = raw.trim().strip_prefix(r"\\?\").unwrap_or(raw.trim());
    stripped
        .replace('\\', "/")
        .trim_end_matches('/')
        .to_lowercase()
}

fn track_matches_target_key(t: &LocalTrack, target_key: &str) -> bool {
    if normalize_path_match_key(&t.file_path) == target_key {
        return true;
    }
    let phys_file = crate::audio::scanner::extract_physical_path_from_uri_or_path(&t.file_path);
    if normalize_path_match_key(&phys_file.to_string_lossy()) == target_key {
        return true;
    }
    if let Some(ref cue) = t.cue_path {
        if normalize_path_match_key(cue) == target_key {
            return true;
        }
        let phys_cue = crate::audio::scanner::extract_physical_path_from_uri_or_path(cue);
        if normalize_path_match_key(&phys_cue.to_string_lossy()) == target_key {
            return true;
        }
    }
    false
}

fn find_matching_track_index(tracks: &[LocalTrack], target_raw: &str) -> Option<usize> {
    let phys_target = crate::audio::scanner::extract_physical_path_from_uri_or_path(target_raw);
    let target_key = if !phys_target.as_os_str().is_empty() {
        normalize_path_match_key(&phys_target.to_string_lossy())
    } else {
        normalize_path_match_key(target_raw)
    };
    if target_key.is_empty() {
        return None;
    }
    tracks.iter().position(|t| track_matches_target_key(t, &target_key))
}

fn resolve_folder_play_start_index(
    tracks: &[LocalTrack],
    opt_start_path: Option<&str>,
    opt_start_track_no: Option<u32>,
    opt_start_disc_no: Option<u32>,
    opt_start_index: Option<usize>,
) -> usize {
    if tracks.is_empty() {
        return 0;
    }
    if let Some(target_raw) = opt_start_path {
        let phys_target = crate::audio::scanner::extract_physical_path_from_uri_or_path(target_raw);
        let target_key = if !phys_target.as_os_str().is_empty() {
            normalize_path_match_key(&phys_target.to_string_lossy())
        } else {
            normalize_path_match_key(target_raw)
        };
        if !target_key.is_empty() {
            if let Some(want_no) = opt_start_track_no {
                if let Some(want_disc) = opt_start_disc_no {
                    if let Some(pos) = tracks.iter().position(|t| {
                        track_matches_target_key(t, &target_key)
                            && t.track_no == want_no
                            && t.disc_no == want_disc
                    }) {
                        return pos;
                    }
                }
                if let Some(pos) = tracks.iter().position(|t| {
                    track_matches_target_key(t, &target_key) && t.track_no == want_no
                }) {
                    return pos;
                }
            }
            if let Some(rel_idx) = opt_start_index {
                let matching: Vec<usize> = tracks
                    .iter()
                    .enumerate()
                    .filter_map(|(i, t)| track_matches_target_key(t, &target_key).then_some(i))
                    .collect();
                if matching.len() > 1 {
                    if let Some(&picked) = matching.get(rel_idx) {
                        return picked;
                    }
                }
            }
            if let Some(pos) = find_matching_track_index(tracks, target_raw) {
                return pos;
            }
        }
    }
    if let Some(want_no) = opt_start_track_no {
        if let Some(want_disc) = opt_start_disc_no {
            if let Some(pos) = tracks
                .iter()
                .position(|t| t.track_no == want_no && t.disc_no == want_disc)
            {
                return pos;
            }
        }
        if let Some(pos) = tracks.iter().position(|t| t.track_no == want_no) {
            return pos;
        }
    }
    if let Some(idx) = opt_start_index {
        return idx.min(tracks.len() - 1);
    }
    0
}

fn synthesize_adhoc_tracks_from_files(files: &[PathBuf]) -> Vec<LocalTrack> {
    let mut out = Vec::new();
    for (idx, file_path) in files.iter().enumerate() {
        let ext = file_path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if ext == "iso" {
            if let Ok(disc) = inspect_sacd_iso(file_path) {
                let iso_str = file_path.to_string_lossy().into_owned();
                for t in disc.tracks {
                    out.push(LocalTrack {
                        id: format!("adhoc-sacd-{}-{}", idx, t.track_no),
                        album_id: String::new(),
                        disc_no: 1,
                        track_no: t.track_no,
                        title: if t.title.trim().is_empty() {
                            format!("Track {:02}", t.track_no)
                        } else {
                            t.title
                        },
                        artist: if t.artist.trim().is_empty() {
                            disc.artist.clone()
                        } else {
                            t.artist
                        },
                        file_path: iso_str.clone(),
                        cue_path: Some(crate::audio::format_sacd_track_uri(t.track_no)),
                        start_secs: 0.0,
                        end_secs: None,
                        duration_secs: t.duration_secs,
                        format: "DSD64".to_string(),
                        sample_rate: 2_822_400,
                        bit_depth: 1,
                        channels: 2,
                        bitrate_kbps: 5645,
                        is_favorite: false,
                        cover_path: None,
                    });
                }
                continue;
            }
        } else if ext == "cue" {
            if let Ok(sheet) = crate::audio::cue::parse_cue_file_with_duration_resolver(
                file_path,
                |af| {
                    let m = probe_audio_file(af, false);
                    (m.duration_secs > 0.0).then_some(m.duration_secs)
                },
            ) {
                let cue_str = file_path.to_string_lossy().into_owned();
                for ct in &sheet.tracks {
                    if !ct.audio_file.is_file() {
                        continue;
                    }
                    let meta = probe_audio_file(&ct.audio_file, false);
                    let audio_str = ct.audio_file.to_string_lossy().into_owned();
                    out.push(LocalTrack {
                        id: format!("adhoc-cue-{}-{}", idx, ct.track_no),
                        album_id: String::new(),
                        disc_no: ct.disc_no.max(1),
                        track_no: ct.track_no,
                        title: if ct.title.trim().is_empty() {
                            format!("Track {:02}", ct.track_no)
                        } else {
                            ct.title.clone()
                        },
                        artist: ct
                            .performer
                            .clone()
                            .or_else(|| sheet.album_performer.clone())
                            .unwrap_or_default(),
                        file_path: audio_str,
                        cue_path: Some(cue_str.clone()),
                        start_secs: ct.start_secs,
                        end_secs: ct.end_secs,
                        duration_secs: ct.duration_secs,
                        format: if meta.format.is_empty() {
                            "FLAC".to_string()
                        } else {
                            meta.format
                        },
                        sample_rate: meta.sample_rate,
                        bit_depth: meta.bit_depth,
                        channels: meta.channels.max(2),
                        bitrate_kbps: meta.bitrate_kbps,
                        is_favorite: false,
                        cover_path: None,
                    });
                }
                continue;
            }
        } else {
            let meta = probe_audio_file(file_path, false);
            let fallback_title = file_path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("Audio Track")
                .to_string();
            out.push(LocalTrack {
                id: format!("adhoc-file-{}", idx),
                album_id: String::new(),
                disc_no: meta.disc_no.unwrap_or(1).max(1),
                track_no: meta.track_no.unwrap_or((idx + 1) as u32),
                title: meta.title.filter(|s| !s.trim().is_empty()).unwrap_or(fallback_title),
                artist: meta.artist.unwrap_or_default(),
                file_path: file_path.to_string_lossy().into_owned(),
                cue_path: None,
                start_secs: 0.0,
                end_secs: None,
                duration_secs: meta.duration_secs,
                format: if meta.format.is_empty() {
                    ext.to_ascii_uppercase()
                } else {
                    meta.format
                },
                sample_rate: meta.sample_rate,
                bit_depth: meta.bit_depth,
                channels: meta.channels.max(2),
                bitrate_kbps: meta.bitrate_kbps,
                is_favorite: false,
                cover_path: None,
            });
        }
    }
    out
}

fn format_buffering_progress(prefix: &str, downloaded: u64, total_opt: Option<u64>) -> String {
    let mb_done = (downloaded as f64) / (1024.0 * 1024.0);
    if let Some(total) = total_opt.filter(|&t| t > 0) {
        let pct = ((downloaded as f64 / total as f64) * 100.0).clamp(0.0, 99.0);
        let mb_total = (total as f64) / (1024.0 * 1024.0);
        format!("{prefix} {pct:.0}% ({mb_done:.1} / {mb_total:.1} MB)")
    } else {
        format!("{prefix} {mb_done:.1} MB")
    }
}

async fn stage_and_play_cloud_stream(
    client: reqwest::Client,
    audio: AudioEngineCoordinator,
    uac2: Arc<Uac2Driver>,
    stager: Arc<ProgressiveCloudStager>,
    mut audition: AuditionTrack,
    filename: String,
    gen: u64,
) -> AppResult<()> {
    if audio.current_cloud_stream_generation() != gen {
        return Ok(());
    }
    if let Some(prev) = stager.active_session() {
        prev.cancel();
    }

    let ext = Path::new(&filename)
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .filter(|s| s.len() <= 8 && s.chars().all(|c| c.is_ascii_alphanumeric()))
        .unwrap_or_else(|| "flac".to_string());
    let fs_id = audition.fs_id.unwrap_or(0);
    let final_name = format!("stream_{fs_id}.{ext}");
    let final_path = stager.stage_external_stream_path(&final_name);

    if !final_path.is_file() {
        let primary_ua = if audition.url.contains("baidupcs.com") {
            crate::baidu::oauth::BAIDU_SVIP_P2SP_UA
        } else {
            "pan.baidu.com"
        };
        let mut resp = client
            .get(&audition.url)
            .header(reqwest::header::USER_AGENT, primary_ua)
            .send()
            .await
            .map_err(|e| AppError::Network(format!("拉取云端无损流失败: {e}")))?;
        if (resp.status() == reqwest::StatusCode::FORBIDDEN
            || resp.status() == reqwest::StatusCode::UNAUTHORIZED)
            && primary_ua != "pan.baidu.com"
        {
            resp = client
                .get(&audition.url)
                .header(reqwest::header::USER_AGENT, "pan.baidu.com")
                .send()
                .await
                .map_err(|e| AppError::Network(format!("拉取云端无损流重试失败: {e}")))?;
        }
        if !resp.status().is_success() {
            return Err(AppError::Network(format!(
                "云端无损流返回 HTTP {}",
                resp.status().as_u16()
            )));
        }
        if audio.current_cloud_stream_generation() != gen {
            return Ok(());
        }

        let total_opt = resp.content_length();
        if let Some(total) = total_opt.filter(|&t| t > 0) {
            stager.evict_lru_to_budget(total);
            stager.ensure_free_space(total)?;
        }

        let part_path = stager.stage_external_stream_path(&format!("stream_{fs_id}.{ext}.part"));
        let mut downloaded: u64 = 0;
        let mut last_tick = Instant::now() - Duration::from_millis(300);

        let mut file = tokio::fs::File::create(&part_path).await?;
        let mut body = resp.bytes_stream();
        while let Some(chunk) = body.next().await {
            if audio.current_cloud_stream_generation() != gen {
                drop(file);
                let _ = tokio::fs::remove_file(&part_path).await;
                return Ok(());
            }
            let bytes = match chunk {
                Ok(b) => b,
                Err(e) => {
                    drop(file);
                    let _ = tokio::fs::remove_file(&part_path).await;
                    return Err(AppError::Network(format!("读取云端流中断: {e}")));
                }
            };
            if let Err(e) = file.write_all(&bytes).await {
                drop(file);
                let _ = tokio::fs::remove_file(&part_path).await;
                return Err(AppError::from(e));
            }
            downloaded = downloaded.saturating_add(bytes.len() as u64);
            if last_tick.elapsed() >= Duration::from_millis(220) {
                last_tick = Instant::now();
                let msg = format_buffering_progress("正在缓冲云端无损流...", downloaded, total_opt);
                if !audio.update_cloud_buffering_text(gen, msg) {
                    drop(file);
                    let _ = tokio::fs::remove_file(&part_path).await;
                    return Ok(());
                }
            }
        }
        if let Err(e) = file.flush().await {
            drop(file);
            let _ = tokio::fs::remove_file(&part_path).await;
            return Err(AppError::from(e));
        }
        drop(file);
        if audio.current_cloud_stream_generation() != gen {
            let _ = tokio::fs::remove_file(&part_path).await;
            return Ok(());
        }
        let _ = tokio::fs::remove_file(&final_path).await;
        tokio::fs::rename(&part_path, &final_path).await?;
    }

    stager.register_completed_external_file(final_path.clone());

    if audio.current_cloud_stream_generation() != gen {
        return Ok(());
    }

    let staged_str = final_path.to_string_lossy().into_owned();
    audio.set_cloud_staged_file_path(Some(staged_str.clone()));
    audition.url = staged_str;
    info!("Cloud lossless stream ready at {}", audition.url);
    audio.play_audition(audition)?;

    if uac2.is_attached() {
        let cfg = audio.active_stream_config();
        let mode = stream_mode_from_config(&cfg);
        let audio_pull = audio.clone();
        let _ = uac2.sync_active_stream(
            audio.is_playing_fast() && cfg.active,
            cfg.sample_rate,
            cfg.bit_depth,
            cfg.channels,
            mode,
            move |out| audio_pull.pull_audio_bytes(out),
        );
    }
    Ok(())
}

fn infer_web_audition_ext(url_str: &str, content_type: Option<&str>, magic: &[u8]) -> &'static str {
    if magic.len() >= 4 {
        if &magic[..4] == b"fLaC" {
            return "flac";
        }
        if &magic[..4] == b"RIFF" {
            return "wav";
        }
        if &magic[..4] == b"DSD " {
            return "dsf";
        }
        if &magic[..4] == b"FRM8" {
            return "dff";
        }
        if &magic[..4] == b"OggS" {
            return "ogg";
        }
        if &magic[..4] == b"FORM" {
            return "aiff";
        }
    }
    if magic.len() >= 8 && &magic[4..8] == b"ftyp" {
        return "m4a";
    }
    if let Ok(parsed) = url::Url::parse(url_str) {
        if let Some(ext) = Path::new(parsed.path()).extension().and_then(|e| e.to_str()) {
            match ext.to_ascii_lowercase().as_str() {
                "flac" => return "flac",
                "wav" => return "wav",
                "mp3" => return "mp3",
                "m4a" | "aac" | "mp4" => return "m4a",
                "ogg" => return "ogg",
                "dsf" => return "dsf",
                "dff" => return "dff",
                "aiff" | "aif" => return "aiff",
                _ => {}
            }
        }
    }
    if let Some(ct) = content_type {
        let lower = ct.to_ascii_lowercase();
        if lower.contains("flac") {
            return "flac";
        }
        if lower.contains("wav") {
            return "wav";
        }
        if lower.contains("mp4") || lower.contains("aac") || lower.contains("m4a") {
            return "m4a";
        }
        if lower.contains("ogg") {
            return "ogg";
        }
    }
    "mp3"
}

async fn stage_and_play_web_audition(
    client: reqwest::Client,
    audio: AudioEngineCoordinator,
    uac2: Arc<Uac2Driver>,
    stager: Arc<ProgressiveCloudStager>,
    mut audition: AuditionTrack,
    gen: u64,
) -> AppResult<()> {
    if audio.current_cloud_stream_generation() != gen {
        return Ok(());
    }
    if let Some(prev) = stager.active_session() {
        prev.cancel();
    }

    let mut hasher = Sha256::new();
    hasher.update(audition.url.as_bytes());
    let full_hex = hasher.finalize_hex();
    let short_hash = &full_hex[..20];

    // Check if an already-cached web_<hash>.<ext> exists on disk
    let mut cached_hit: Option<PathBuf> = None;
    for cand_ext in ["mp3", "flac", "wav", "m4a", "ogg", "dsf", "dff", "aiff"] {
        let file_name = format!("web_{short_hash}.{cand_ext}");
        let cand = stager.cache_dir().join(&file_name);
        if cand.is_file() {
            cached_hit = Some(stager.stage_external_stream_path(&file_name));
            break;
        }
    }

    let final_path = if let Some(hit) = cached_hit {
        hit
    } else {
        let resp = client
            .get(&audition.url)
            .header(reqwest::header::REFERER, "https://hr.cnhifi.net/")
            .header(
                reqwest::header::USER_AGENT,
                "Mozilla/5.0 (Linux; Android 13; HiResDAP) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/124.0.0.0 Mobile Safari/537.36",
            )
            .send()
            .await
            .map_err(|e| AppError::Network(format!("拉取在线试听音轨失败: {e}")))?;

        if !resp.status().is_success() {
            return Err(AppError::Network(format!(
                "在线试听服务返回 HTTP {}",
                resp.status().as_u16()
            )));
        }
        if audio.current_cloud_stream_generation() != gen {
            return Ok(());
        }

        let total_opt = resp.content_length();
        if let Some(total) = total_opt.filter(|&t| t > 0) {
            stager.evict_lru_to_budget(total);
            stager.ensure_free_space(total)?;
        }

        let content_type = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);

        let part_path = stager.stage_external_stream_path(&format!("web_{short_hash}_{gen}.part"));
        let mut file = tokio::fs::File::create(&part_path).await?;
        let mut body = resp.bytes_stream();
        let mut downloaded: u64 = 0;
        let mut magic_head: Vec<u8> = Vec::with_capacity(12);
        let mut last_tick = Instant::now() - Duration::from_millis(300);

        while let Some(chunk) = body.next().await {
            if audio.current_cloud_stream_generation() != gen {
                drop(file);
                let _ = tokio::fs::remove_file(&part_path).await;
                return Ok(());
            }
            let bytes = match chunk {
                Ok(b) => b,
                Err(e) => {
                    drop(file);
                    let _ = tokio::fs::remove_file(&part_path).await;
                    return Err(AppError::Network(format!("读取在线试听流中断: {e}")));
                }
            };
            if magic_head.len() < 12 {
                let take = (12 - magic_head.len()).min(bytes.len());
                magic_head.extend_from_slice(&bytes[..take]);
            }
            if let Err(e) = file.write_all(&bytes).await {
                drop(file);
                let _ = tokio::fs::remove_file(&part_path).await;
                return Err(AppError::from(e));
            }
            downloaded = downloaded.saturating_add(bytes.len() as u64);
            if last_tick.elapsed() >= Duration::from_millis(220) {
                last_tick = Instant::now();
                let msg = format_buffering_progress("正在缓冲在线试听...", downloaded, total_opt);
                if !audio.update_cloud_buffering_text(gen, msg) {
                    drop(file);
                    let _ = tokio::fs::remove_file(&part_path).await;
                    return Ok(());
                }
            }
        }
        if let Err(e) = file.flush().await {
            drop(file);
            let _ = tokio::fs::remove_file(&part_path).await;
            return Err(AppError::from(e));
        }
        drop(file);

        if downloaded == 0 {
            let _ = tokio::fs::remove_file(&part_path).await;
            return Err(AppError::Network("在线试听音频流返回空内容".to_string()));
        }
        if audio.current_cloud_stream_generation() != gen {
            let _ = tokio::fs::remove_file(&part_path).await;
            return Ok(());
        }

        let ext = infer_web_audition_ext(&audition.url, content_type.as_deref(), &magic_head);
        let dest = stager.stage_external_stream_path(&format!("web_{short_hash}.{ext}"));
        let _ = tokio::fs::remove_file(&dest).await;
        tokio::fs::rename(&part_path, &dest).await?;
        dest
    };

    stager.register_completed_external_file(final_path.clone());

    if audio.current_cloud_stream_generation() != gen {
        return Ok(());
    }

    audition.url = final_path.to_string_lossy().into_owned();
    info!("Web audition track ready at {}", audition.url);
    audio.play_audition(audition)?;

    if uac2.is_attached() {
        let cfg = audio.active_stream_config();
        let mode = stream_mode_from_config(&cfg);
        let audio_pull = audio.clone();
        let _ = uac2.sync_active_stream(
            audio.is_playing_fast() && cfg.active,
            cfg.sample_rate,
            cfg.bit_depth,
            cfg.channels,
            mode,
            move |out| audio_pull.pull_audio_bytes(out),
        );
    }
    Ok(())
}

fn build_dap_tokio_runtime() -> AppResult<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .thread_name("hires-dap-rt")
        .build()
        .map_err(|e| AppError::Internal(format!("创建 Tokio 运行时失败: {e}")))
}

fn load_or_create_lan_device_id(files_dir: &Path) -> String {
    let id_file = files_dir.join("lan_device_id");
    if let Ok(raw) = fs::read_to_string(&id_file) {
        let trimmed = raw.trim();
        if trimmed.len() >= 8 && trimmed.len() <= 64 {
            return trimmed.to_string();
        }
    }
    let generated = format!("dap-{}", &uuid::Uuid::new_v4().simple().to_string()[..16]);
    let _ = fs::write(&id_file, &generated);
    generated
}

fn parse_catalog_section(raw: Option<&str>) -> CatalogSection {
    match raw.map(str::trim).unwrap_or("Home").to_ascii_lowercase().as_str() {
        "hires" => CatalogSection::Hires,
        "class" => CatalogSection::Class,
        "chanpai" => CatalogSection::Chanpai,
        "freeaudition" | "free_audition" | "free-audition" => CatalogSection::FreeAudition,
        "latest" => CatalogSection::Latest,
        "search" => CatalogSection::Search,
        _ => CatalogSection::Home,
    }
}

fn to_json<T: serde::Serialize>(val: T) -> AppResult<Value> {
    serde_json::to_value(val).map_err(AppError::from)
}

fn opt_str(args: &Value, keys: &[&str]) -> Option<String> {
    for key in keys {
        if let Some(s) = args.get(*key).and_then(Value::as_str) {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

fn req_str(args: &Value, keys: &[&str]) -> AppResult<String> {
    opt_str(args, keys).ok_or_else(|| {
        AppError::InvalidInput(format!("缺少必填字符串参数: {}", keys.join(" / ")))
    })
}

fn opt_bool(args: &Value, keys: &[&str]) -> Option<bool> {
    for key in keys {
        if let Some(b) = args.get(*key).and_then(Value::as_bool) {
            return Some(b);
        }
    }
    None
}

fn opt_u64(args: &Value, keys: &[&str]) -> Option<u64> {
    for key in keys {
        if let Some(v) = args.get(*key) {
            if let Some(n) = v.as_u64() {
                return Some(n);
            }
            if let Some(n) = v.as_i64() {
                if n >= 0 {
                    return Some(n as u64);
                }
            }
        }
    }
    None
}

fn opt_f64(args: &Value, keys: &[&str]) -> Option<f64> {
    for key in keys {
        if let Some(n) = args.get(*key).and_then(Value::as_f64) {
            if n.is_finite() {
                return Some(n);
            }
        }
    }
    None
}

fn opt_string_vec(args: &Value, keys: &[&str]) -> Option<Vec<String>> {
    for key in keys {
        if let Some(arr) = args.get(*key).and_then(Value::as_array) {
            let list: Vec<String> = arr
                .iter()
                .filter_map(Value::as_str)
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
            return Some(list);
        }
    }
    None
}

// ============================================================================
// v10.0 Wireless Progressive DSD/PCM Streamer & Cross-Device HiRes Handoff
// ============================================================================

struct CoreLanHandoffBridge {
    db: Database,
    audio: AudioEngineCoordinator,
    cloud_stager: Arc<ProgressiveCloudStager>,
    uac2: Arc<Uac2Driver>,
    event_sink: Arc<dyn EventSink>,
    lan_http: reqwest::Client,
    runtime_handle: tokio::runtime::Handle,
}

impl LanHandoffBridge for CoreLanHandoffBridge {
    fn snapshot_now_playing(
        &self,
        target_root: &Path,
        device_name: &str,
    ) -> NowPlayingWireSnapshot {
        build_now_playing_wire_snapshot(&self.db, &self.audio, target_root, device_name)
    }

    fn receive_handoff(
        &self,
        req: HandoffRequestWire,
        target_root: &Path,
    ) -> AppResult<serde_json::Value> {
        execute_incoming_handoff(
            &self.db,
            &self.audio,
            &self.cloud_stager,
            &self.uac2,
            &self.event_sink,
            self.lan_http.clone(),
            &self.runtime_handle,
            req,
            target_root,
        )
    }

    fn pause_for_handoff(&self) -> AppResult<()> {
        let _ = self.audio.pause();
        Ok(())
    }

    fn execute_transport(
        &self,
        cmd: crate::ecosystem::LanTransportCommandWire,
        target_root: &Path,
        device_name: &str,
    ) -> AppResult<NowPlayingWireSnapshot> {
        let action = cmd.action.trim().to_ascii_lowercase();
        match action.as_str() {
            "play" | "resume" => {
                let _ = self.audio.resume()?;
            }
            "pause" => {
                let _ = self.audio.pause();
            }
            "toggle" | "toggle_play" | "toggleplay" => {
                let _ = self.audio.toggle_play()?;
            }
            "next" => {
                let _ = self.audio.next_track()?;
            }
            "prev" | "previous" => {
                let _ = self.audio.prev_track()?;
            }
            "seek" => {
                let pos = cmd
                    .position_secs
                    .filter(|p| p.is_finite() && *p >= 0.0)
                    .ok_or_else(|| AppError::InvalidInput("seek 指令缺少有效 positionSecs".to_string()))?;
                let _ = self.audio.seek(pos)?;
            }
            "playqueueindex" | "play_queue_index" | "jump" => {
                let idx = cmd
                    .queue_index
                    .ok_or_else(|| AppError::InvalidInput("缺少 queueIndex 参数".to_string()))?;
                let _ = self.audio.jump_to_queue_index(idx)?;
            }
            "setloopmode" | "set_loop_mode" | "loop" => {
                let mode = cmd.loop_mode.as_deref().unwrap_or("list");
                let _ = self.audio.set_loop_mode(mode);
            }
            "playalbum" | "play_album" => {
                let album_id = cmd
                    .album_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| AppError::InvalidInput("playAlbum 缺少 albumId 参数".to_string()))?;
                let tracks = self.db.get_album_tracks(album_id)?;
                if tracks.is_empty() {
                    return Err(AppError::NotFound(format!("未找到专辑曲目: {album_id}")));
                }
                let start_idx = cmd
                    .track_id
                    .as_deref()
                    .and_then(|tid| tracks.iter().position(|t| t.id == tid))
                    .or(cmd.start_index)
                    .unwrap_or(0)
                    .min(tracks.len() - 1);
                let _ = self.audio.play_queue(tracks, start_idx)?;
            }
            other => {
                return Err(AppError::InvalidInput(format!("不支持的遥控动作: {other}")));
            }
        }

        if self.uac2.is_attached() {
            let cfg = self.audio.active_stream_config();
            let mode = stream_mode_from_config(&cfg);
            let audio_pull = self.audio.clone();
            let _ = self.uac2.sync_active_stream(
                self.audio.is_playing_fast() && cfg.active,
                cfg.sample_rate,
                cfg.bit_depth,
                cfg.channels,
                mode,
                move |out| audio_pull.pull_audio_bytes(out),
            );
        }

        Ok(build_now_playing_wire_snapshot(
            &self.db,
            &self.audio,
            target_root,
            device_name,
        ))
    }
}

fn infer_pc_stream_filename(file_name: &str, format: &str, track_no: u32) -> String {
    let trimmed = file_name.trim();
    if !trimmed.is_empty() && trimmed.contains('.') {
        return trimmed.to_string();
    }
    let upper = format.to_ascii_uppercase();
    let ext = if upper.contains("WAV") {
        "wav"
    } else if upper.contains("DFF") {
        "dff"
    } else if upper.contains("DSF") || upper.contains("DSD") {
        "dsf"
    } else if upper.contains("ALAC") || upper.contains("M4A") {
        "m4a"
    } else if upper.contains("AIF") {
        "aiff"
    } else if upper.contains("MP3") {
        "mp3"
    } else {
        "flac"
    };
    format!("pc_track_{}.{ext}", track_no.max(1))
}

struct WirelessQueueItem {
    track: LocalTrack,
    stage_req: Option<(PathBuf, ProgressiveStageRequest, String)>,
}

#[allow(clippy::too_many_arguments)]
fn launch_wireless_queue_playback(
    runtime_handle: &tokio::runtime::Handle,
    audio: &AudioEngineCoordinator,
    stager: &Arc<ProgressiveCloudStager>,
    uac2: &Arc<Uac2Driver>,
    items: Vec<WirelessQueueItem>,
    start_index: usize,
    initial_seek_secs: Option<f64>,
    auto_play: bool,
) -> AppResult<crate::models::PlaybackState> {
    if items.is_empty() {
        return Err(AppError::InvalidInput("无线播放队列为空".to_string()));
    }
    let start_idx = start_index.min(items.len() - 1);
    stager.cancel_prestage();
    crate::audio::progressive_source::clear_wireless_track_sources();

    let mut stage_lookup: std::collections::HashMap<String, ProgressiveStageRequest> =
        std::collections::HashMap::with_capacity(items.len());
    let mut queue_tracks: Vec<LocalTrack> = Vec::with_capacity(items.len());
    for item in &items {
        if let Some((ref planned_path, ref req, _)) = item.stage_req {
            crate::audio::progressive_source::register_wireless_track_source(
                planned_path.clone(),
                stager,
                runtime_handle.clone(),
                req.clone(),
            );
            stage_lookup.insert(item.track.id.clone(), req.clone());
        }
        queue_tracks.push(item.track.clone());
    }

    // If the starting item is already a local TF-card track, play immediately and still spawn the
    // background wireless pre-stage watcher for any subsequent wireless items in the queue!
    let start_stage = items[start_idx].stage_req.clone();
    let gen = audio.next_cloud_stream_generation();

    let initial_state = if start_stage.is_none() {
        let st = audio.play_queue(queue_tracks.clone(), start_idx)?;
        if let Some(seek_pos) = initial_seek_secs.filter(|&p| p.is_finite() && p > 0.05) {
            let _ = audio.seek(seek_pos);
        }
        if !auto_play {
            let _ = audio.pause();
        }
        if uac2.is_attached() {
            let cfg = audio.active_stream_config();
            let mode = stream_mode_from_config(&cfg);
            let audio_pull = audio.clone();
            let _ = uac2.sync_active_stream(
                audio.is_playing_fast() && cfg.active,
                cfg.sample_rate,
                cfg.bit_depth,
                cfg.channels,
                mode,
                move |out| audio_pull.pull_audio_bytes(out),
            );
        }
        st
    } else {
        let first_tr = &items[start_idx].track;
        let placeholder = AuditionTrack {
            title: first_tr.title.clone(),
            artist: first_tr.artist.clone(),
            url: start_stage
                .as_ref()
                .map(|(_, req, _)| req.url.clone())
                .unwrap_or_default(),
            cover_url: first_tr.cover_path.clone(),
            share_url: None,
            share_pwd: None,
            fs_id: None,
            is_cloud_stream: true,
        };
        let st = audio.play_audition(placeholder)?;
        let _ = audio.update_cloud_buffering_text(gen, "正在连接无线无损流...".to_string());
        st
    };

    let stager_c = Arc::clone(stager);
    let audio_c = audio.clone();
    let audio_err = audio.clone();
    let uac2_c = Arc::clone(uac2);

    runtime_handle.spawn(async move {
        if let Some((_planned, req, filename)) = start_stage {
            let is_raw_iso = filename.to_ascii_lowercase().ends_with(".iso");
            let session = match stager_c.start_or_attach(req).await {
                Ok(s) => s,
                Err(err) => {
                    audio_err.fail_or_cancel_buffering(gen, Some(err.to_string()));
                    return;
                }
            };
            if audio_c.current_cloud_stream_generation() != gen {
                session.cancel();
                return;
            }
            if is_raw_iso {
                let mut last_bytes = session.downloaded_bytes();
                let mut last_progress = Instant::now();
                while !session.is_complete() {
                    if audio_c.current_cloud_stream_generation() != gen {
                        session.cancel();
                        return;
                    }
                    if let Some(err) = session.error() {
                        audio_err.fail_or_cancel_buffering(gen, Some(err));
                        return;
                    }
                    let dl = session.downloaded_bytes();
                    if dl > last_bytes {
                        last_bytes = dl;
                        last_progress = Instant::now();
                    } else if last_progress.elapsed() >= Duration::from_secs(20) {
                        session.cancel();
                        audio_err.fail_or_cancel_buffering(gen, Some("无线镜像流缓冲超时".to_string()));
                        return;
                    }
                    tokio::time::sleep(Duration::from_millis(40)).await;
                }
            } else if let Err(err) = session.wait_ready_timeout(Duration::from_secs(15)).await {
                session.cancel();
                audio_err.fail_or_cancel_buffering(gen, Some(err.to_string()));
                return;
            }
            if audio_c.current_cloud_stream_generation() != gen {
                session.cancel();
                return;
            }

            let staged_str = session.staged_path().to_string_lossy().into_owned();
            audio_c.set_cloud_staged_file_path(Some(staged_str));
            if let Err(err) = audio_c.play_queue(queue_tracks.clone(), start_idx) {
                audio_err.fail_or_cancel_buffering(gen, Some(err.to_string()));
                return;
            }
            if let Some(seek_pos) = initial_seek_secs.filter(|&p| p.is_finite() && p > 0.05) {
                let _ = audio_c.seek(seek_pos);
            }
            if !auto_play {
                let _ = audio_c.pause();
            }
            if uac2_c.is_attached() {
                let cfg = audio_c.active_stream_config();
                let mode = stream_mode_from_config(&cfg);
                let audio_pull = audio_c.clone();
                let _ = uac2_c.sync_active_stream(
                    audio_c.is_playing_fast() && cfg.active,
                    cfg.sample_rate,
                    cfg.bit_depth,
                    cfg.channels,
                    mode,
                    move |out| audio_pull.pull_audio_bytes(out),
                );
            }
        }

        // Bounded `< 5ms` gapless next-track pre-staging watcher (max 1 next track).
        if stage_lookup.is_empty() {
            return;
        }
        let mut last_prestaged_key: Option<String> = None;
        loop {
            tokio::time::sleep(Duration::from_millis(400)).await;
            if audio_c.current_cloud_stream_generation() != gen {
                return;
            }
            let slim = audio_c.get_state_slim();
            let Some(ref cur_track) = slim.current_track else {
                stager_c.cancel_prestage();
                return;
            };
            // If current track is no longer part of this wireless queue, stop watching.
            let Some(cur_pos_in_list) = queue_tracks.iter().position(|t| t.id == cur_track.id)
            else {
                return;
            };

            // If we just seamlessly transitioned onto the pre-staged track, promote it atomically.
            if let Some(cur_req) = stage_lookup.get(&cur_track.id) {
                let _ = stager_c.promote_prestage_if_matches(&cur_req.cache_key);
            }

            let next_idx = cur_pos_in_list + 1;
            if next_idx >= queue_tracks.len() {
                continue;
            }
            let next_track = &queue_tracks[next_idx];
            let Some(next_req) = stage_lookup.get(&next_track.id) else {
                continue;
            };

            let current_done = stager_c
                .active_session()
                .map(|s| s.is_complete())
                .unwrap_or(true);
            let remaining_secs = (slim.duration_secs - slim.position_secs).max(0.0);
            let within_prestage_window =
                current_done || (slim.duration_secs > 1.0 && remaining_secs <= 15.0);

            if within_prestage_window
                && last_prestaged_key.as_deref() != Some(next_req.cache_key.as_str())
            {
                last_prestaged_key = Some(next_req.cache_key.clone());
                let _ = stager_c.prestage_next(next_req.clone()).await;
            }
        }
    });

    Ok(initial_state)
}

fn local_track_to_handoff_wire(
    target_root: &Path,
    album_titles: &std::collections::HashMap<String, String>,
    tr: &LocalTrack,
) -> HandoffTrackWire {
    let rel = crate::ecosystem::lan_sync::compute_track_relative_path_for_lan(target_root, tr);
    let phys = crate::audio::scanner::extract_physical_path_from_uri_or_path(&tr.file_path);
    let file_name = Path::new(&rel)
        .file_name()
        .and_then(|n| n.to_str())
        .or_else(|| phys.file_name().and_then(|n| n.to_str()))
        .unwrap_or(&tr.title)
        .to_string();
    let size_bytes = std::fs::metadata(&phys).map(|m| m.len()).unwrap_or(0);
    let album_title = album_titles
        .get(&tr.album_id)
        .cloned()
        .unwrap_or_default();
    HandoffTrackWire {
        id: tr.id.clone(),
        album_id: tr.album_id.clone(),
        title: tr.title.clone(),
        artist: tr.artist.clone(),
        album: album_title,
        track_no: tr.track_no,
        disc_no: tr.disc_no.max(1),
        relative_path: rel,
        file_name,
        format: tr.format.clone(),
        sample_rate: tr.sample_rate,
        bit_depth: tr.bit_depth,
        duration_secs: tr.duration_secs,
        size_bytes,
        stream_url: format!("/api/stream?trackId={}", urlencoding::encode(&tr.id)),
        cover_url: if !tr.album_id.is_empty() {
            Some(format!("/api/cover?albumId={}", urlencoding::encode(&tr.album_id)))
        } else {
            None
        },
    }
}

fn build_now_playing_wire_snapshot(
    db: &Database,
    audio: &AudioEngineCoordinator,
    target_root: &Path,
    device_name: &str,
) -> NowPlayingWireSnapshot {
    let st = audio.get_state();
    let albums = db.list_local_albums(None, None, false).unwrap_or_default();
    let album_titles: std::collections::HashMap<String, String> =
        albums.into_iter().map(|a| (a.id, a.title)).collect();

    let mut queue_wire = Vec::new();
    let mut rel_queue_idx = 0usize;
    if !st.queue.is_empty() {
        let cur_idx = st.queue_index.min(st.queue.len() - 1);
        let start = cur_idx.saturating_sub(32);
        let end = (start + 128).min(st.queue.len());
        rel_queue_idx = cur_idx.saturating_sub(start);
        for tr in &st.queue[start..end] {
            queue_wire.push(local_track_to_handoff_wire(target_root, &album_titles, tr));
        }
    }

    let current_track = if let Some(ref tr) = st.current_track {
        Some(local_track_to_handoff_wire(target_root, &album_titles, tr))
    } else if let Some(ref aud) = st.audition_track {
        Some(HandoffTrackWire {
            id: String::new(),
            album_id: String::new(),
            title: aud.title.clone(),
            artist: aud.artist.clone(),
            album: String::new(),
            track_no: 1,
            disc_no: 1,
            relative_path: String::new(),
            file_name: Path::new(&aud.url)
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("stream.flac")
                .to_string(),
            format: st.signal_path.source_codec.clone(),
            sample_rate: st.signal_path.source_sample_rate,
            bit_depth: st.signal_path.source_bit_depth,
            duration_secs: st.duration_secs,
            size_bytes: 0,
            stream_url: aud.url.clone(),
            cover_url: aud.cover_url.clone(),
        })
    } else {
        None
    };

    let cover_url = current_track.as_ref().and_then(|t| t.cover_url.clone());
    let sp = &st.signal_path;
    let signal_summary = if sp.source_sample_rate > 0 {
        let rate_str = if sp.source_sample_rate >= 2_800_000 {
            format!("{:.1} MHz", sp.source_sample_rate as f64 / 1_000_000.0)
        } else if sp.source_sample_rate % 1000 == 0 {
            format!("{} kHz", sp.source_sample_rate / 1000)
        } else {
            format!("{:.1} kHz", sp.source_sample_rate as f64 / 1000.0)
        };
        let codec = if sp.source_codec.trim().is_empty() {
            "PCM"
        } else {
            sp.source_codec.trim()
        };
        let depth = if sp.source_bit_depth > 0 {
            format!("{}-bit / ", sp.source_bit_depth)
        } else {
            String::new()
        };
        let mode_str = if sp.bit_perfect_active { "硬件直通" } else { "系统混音" };
        format!("{codec} · {depth}{rate_str} · {mode_str}")
    } else {
        String::new()
    };

    NowPlayingWireSnapshot {
        ok: true,
        is_playing: st.is_playing,
        position_secs: st.position_secs,
        duration_secs: st.duration_secs,
        loop_mode: st.loop_mode,
        queue_index: rel_queue_idx,
        device_name: device_name.to_string(),
        output_device: sp.output_device_name.clone(),
        bit_perfect: sp.bit_perfect_active,
        signal_summary,
        cover_url,
        volume_scalar: Some(1.0),
        volume_locked_bit_perfect: true,
        current_track,
        queue: queue_wire,
    }
}

fn norm_handoff_token(raw: &str) -> String {
    raw.trim()
        .chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

fn resolve_handoff_track_locally(
    db: &Database,
    target_root: &Path,
    wire: &HandoffTrackWire,
) -> Option<LocalTrack> {
    let albums = db.list_local_albums(None, None, false).ok()?;
    let mut album_titles: std::collections::HashMap<String, String> =
        std::collections::HashMap::with_capacity(albums.len());
    let mut all_tracks = Vec::new();
    for a in albums {
        album_titles.insert(a.id.clone(), a.title.clone());
        if let Ok(trs) = db.get_album_tracks(&a.id) {
            all_tracks.extend(trs);
        }
    }

    let want_rel = wire
        .relative_path
        .trim()
        .replace('\\', "/")
        .trim_start_matches('/')
        .to_ascii_lowercase();
    let want_s2 = {
        let segs: Vec<&str> = want_rel.split('/').filter(|s| !s.is_empty()).collect();
        if segs.len() >= 2 {
            Some(format!("{}/{}", segs[segs.len() - 2], segs[segs.len() - 1]))
        } else {
            None
        }
    };
    let want_fname = wire.file_name.trim().to_ascii_lowercase();
    let want_title = norm_handoff_token(&wire.title);
    let want_artist = norm_handoff_token(&wire.artist);
    let want_album = norm_handoff_token(&wire.album);

    // Priority 1: exact relativePath or 2-segment suffix (`Album/01 Track.flac`)
    if !want_rel.is_empty() {
        for tr in &all_tracks {
            let local_rel = crate::ecosystem::lan_sync::compute_track_relative_path_for_lan(
                target_root,
                tr,
            )
            .replace('\\', "/")
            .trim_start_matches('/')
            .to_ascii_lowercase();
            if local_rel == want_rel {
                return Some(tr.clone());
            }
            if let Some(ref s2) = want_s2 {
                if local_rel.ends_with(s2) {
                    return Some(tr.clone());
                }
            }
        }
    }

    // Priority 2: normalized (title, artist, album, trackNo)
    if !want_title.is_empty() {
        for tr in &all_tracks {
            let tn = norm_handoff_token(&tr.title);
            let an = norm_handoff_token(&tr.artist);
            let aln = album_titles
                .get(&tr.album_id)
                .map(|s| norm_handoff_token(s))
                .unwrap_or_default();
            if tn == want_title
                && (want_artist.is_empty() || an == want_artist)
                && (want_album.is_empty() || aln == want_album)
                && (wire.track_no == 0 || tr.track_no == wire.track_no)
            {
                return Some(tr.clone());
            }
        }
        // Priority 3: normalized (title, artist)
        for tr in &all_tracks {
            let tn = norm_handoff_token(&tr.title);
            let an = norm_handoff_token(&tr.artist);
            if tn == want_title && (want_artist.is_empty() || an == want_artist) {
                return Some(tr.clone());
            }
        }
    }

    // Priority 4: exact filename match
    if !want_fname.is_empty() {
        for tr in &all_tracks {
            let phys = crate::audio::scanner::extract_physical_path_from_uri_or_path(&tr.file_path);
            if let Some(fname) = phys.file_name().and_then(|n| n.to_str()) {
                if fname.trim().eq_ignore_ascii_case(&want_fname) {
                    return Some(tr.clone());
                }
            }
        }
    }

    None
}

fn build_authenticated_handoff_url(
    base_opt: Option<&str>,
    raw_url: &str,
    track_id: &str,
    pin_opt: Option<&str>,
) -> Option<String> {
    let trimmed_url = raw_url.trim();
    let mut full = if trimmed_url.starts_with("http://") || trimmed_url.starts_with("https://") {
        trimmed_url.to_string()
    } else if let Some(base) = base_opt.map(str::trim).filter(|s| !s.is_empty()) {
        let base_clean = base.trim_end_matches('/');
        if !trimmed_url.is_empty() {
            if trimmed_url.starts_with('/') {
                format!("{base_clean}{trimmed_url}")
            } else {
                format!("{base_clean}/{trimmed_url}")
            }
        } else if !track_id.trim().is_empty() {
            format!("{base_clean}/api/stream?trackId={}", urlencoding::encode(track_id.trim()))
        } else {
            return None;
        }
    } else {
        return None;
    };

    if let Some(pin) = pin_opt.map(str::trim).filter(|s| !s.is_empty()) {
        if !full.contains("pin=") {
            let sep = if full.contains('?') { '&' } else { '?' };
            full.push(sep);
            full.push_str("pin=");
            full.push_str(&urlencoding::encode(pin));
        }
    }
    Some(full)
}

#[allow(clippy::too_many_arguments)]
fn execute_incoming_handoff(
    db: &Database,
    audio: &AudioEngineCoordinator,
    cloud_stager: &Arc<ProgressiveCloudStager>,
    uac2: &Arc<Uac2Driver>,
    event_sink: &Arc<dyn EventSink>,
    lan_http: reqwest::Client,
    runtime_handle: &tokio::runtime::Handle,
    req: HandoffRequestWire,
    target_root: &Path,
) -> AppResult<serde_json::Value> {
    if let Some(ref lm) = req.loop_mode {
        if !lm.trim().is_empty() {
            let _ = audio.set_loop_mode(lm.trim());
        }
    }

    let target_wire = req
        .current_track
        .clone()
        .or_else(|| {
            let idx = req.queue_index.unwrap_or(0);
            req.queue.get(idx).cloned().or_else(|| req.queue.first().cloned())
        })
        .ok_or_else(|| AppError::InvalidInput("听歌接力请求缺少当前曲目信息".to_string()))?;

    let pos_secs = if req.position_secs.is_finite() && req.position_secs > 0.0 {
        req.position_secs
    } else {
        0.0
    };

    // 1. Prefer matching lossless file on local TF card / internal storage
    if let Some(local_current) = resolve_handoff_track_locally(db, target_root, &target_wire) {
        let mut local_queue: Vec<LocalTrack> = Vec::new();
        let mut start_idx = 0usize;
        let mut found_cur = false;
        for q_item in &req.queue {
            if let Some(lt) = resolve_handoff_track_locally(db, target_root, q_item) {
                if lt.id == local_current.id && !found_cur {
                    start_idx = local_queue.len();
                    found_cur = true;
                }
                local_queue.push(lt);
            }
        }
        if !found_cur {
            start_idx = 0;
            local_queue.insert(0, local_current.clone());
        }

        let _ = audio.play_queue(local_queue, start_idx)?;
        if pos_secs > 0.05 {
            let _ = audio.seek(pos_secs);
        }
        if !req.auto_play {
            let _ = audio.pause();
        }
        if uac2.is_attached() {
            let cfg = audio.active_stream_config();
            let mode = stream_mode_from_config(&cfg);
            let audio_pull = audio.clone();
            let _ = uac2.sync_active_stream(
                audio.is_playing_fast() && cfg.active,
                cfg.sample_rate,
                cfg.bit_depth,
                cfg.channels,
                mode,
                move |out| audio_pull.pull_audio_bytes(out),
            );
        }

        let payload = json!({
            "ok": true,
            "deliveryMode": "local",
            "trackId": local_current.id,
            "title": local_current.title,
            "artist": local_current.artist,
            "positionSecs": pos_secs,
            "autoPlay": req.auto_play,
        });
        emit_event(event_sink.as_ref(), PLAYBACK_HANDOFF_RECEIVED_EVENT, &payload);
        return Ok(payload);
    }

    // 2. Wireless HTTP 206 progressive multi-track queue fallback (with `< 5ms` gapless pre-staging!)
    let mut queue_wires: Vec<HandoffTrackWire> = if !req.queue.is_empty() {
        req.queue.clone()
    } else {
        vec![target_wire.clone()]
    };
    let mut start_idx = req
        .queue_index
        .filter(|&i| i < queue_wires.len())
        .or_else(|| {
            (!target_wire.id.is_empty())
                .then(|| queue_wires.iter().position(|w| w.id == target_wire.id))
                .flatten()
        })
        .unwrap_or(0);
    if queue_wires.is_empty() {
        queue_wires.push(target_wire.clone());
        start_idx = 0;
    }

    let mut queue_items: Vec<WirelessQueueItem> = Vec::with_capacity(queue_wires.len());
    for (i, w) in queue_wires.iter().enumerate() {
        if let Some(local_tr) = resolve_handoff_track_locally(db, target_root, w) {
            queue_items.push(WirelessQueueItem {
                track: local_tr,
                stage_req: None,
            });
            continue;
        }
        let Some(stream_url) = build_authenticated_handoff_url(
            req.source_base_url.as_deref(),
            &w.stream_url,
            &w.id,
            req.source_pin.as_deref(),
        ) else {
            if i == start_idx {
                return Err(AppError::NotFound(format!(
                    "本机未找到同名无损曲目「{}」且缺少对端无线流地址",
                    w.title
                )));
            }
            continue;
        };
        let cover_url = w.cover_url.as_deref().and_then(|c| {
            build_authenticated_handoff_url(req.source_base_url.as_deref(), c, "", req.source_pin.as_deref())
        });
        let filename =
            infer_pc_stream_filename(&w.file_name, &w.format, w.track_no.max((i + 1) as u32));
        let cache_key = format!(
            "handoff_{}_{}",
            if w.id.is_empty() {
                norm_handoff_token(&w.title)
            } else {
                w.id.clone()
            },
            w.size_bytes
        );
        let planned = cloud_stager.planned_cache_path(&cache_key, Some(&filename));
        let mut stage_req = ProgressiveStageRequest::new(cache_key, stream_url)
            .with_filename(filename.clone())
            .with_http_client(lan_http.clone());
        if w.size_bytes > 0 {
            stage_req = stage_req.with_expected_size(w.size_bytes);
        }
        let local_tr = LocalTrack {
            id: format!("handoff_{}_{}", if w.id.is_empty() { i.to_string() } else { w.id.clone() }, i),
            album_id: format!("handoff_alb_{}", w.album_id),
            disc_no: w.disc_no.max(1),
            track_no: if w.track_no > 0 { w.track_no } else { (i + 1) as u32 },
            title: w.title.clone(),
            artist: w.artist.clone(),
            file_path: planned.to_string_lossy().into_owned(),
            cue_path: None,
            start_secs: 0.0,
            end_secs: None,
            duration_secs: w.duration_secs,
            format: w.format.clone(),
            sample_rate: w.sample_rate,
            bit_depth: w.bit_depth,
            channels: 2,
            bitrate_kbps: 0,
            is_favorite: false,
            cover_path: cover_url,
        };
        queue_items.push(WirelessQueueItem {
            track: local_tr,
            stage_req: Some((planned, stage_req, filename)),
        });
    }

    if queue_items.is_empty() {
        return Err(AppError::NotFound(format!(
            "本机未找到同名无损曲目「{}」且缺少对端无线流地址",
            target_wire.title
        )));
    }
    let adjusted_start = start_idx.min(queue_items.len() - 1);
    let _ = launch_wireless_queue_playback(
        runtime_handle,
        audio,
        cloud_stager,
        uac2,
        queue_items,
        adjusted_start,
        Some(pos_secs),
        req.auto_play,
    )?;

    let payload = json!({
        "ok": true,
        "deliveryMode": "wirelessStream",
        "trackId": target_wire.id,
        "title": target_wire.title,
        "artist": target_wire.artist,
        "positionSecs": pos_secs,
        "autoPlay": req.auto_play,
    });
    emit_event(event_sink.as_ref(), PLAYBACK_HANDOFF_RECEIVED_EVENT, &payload);
    Ok(payload)
}

/// Helper struct used to verify strongly typed command envelopes in tests.
#[cfg(test)]
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JniCommandEnvelope<T> {
    pub ok: bool,
    pub data: Option<T>,
    pub code: Option<String>,
    pub message: Option<String>,
}

#[cfg(test)]
mod wave2_hub_tests {
    use super::*;
    use crate::jni_bridge::format_result_envelope;
    use crate::models::{DownloadTask, LanSyncStatus, NoopEventSink, PlaybackState, TaskStage};
    use std::f64::consts::PI;
    use tempfile::tempdir;

    fn write_wav_16bit_44k1(path: &Path, total_frames: usize) {
        let channels: u16 = 2;
        let sample_rate: u32 = 44_100;
        let bits_per_sample: u16 = 16;
        let block_align = channels * (bits_per_sample / 8);
        let byte_rate = sample_rate * (block_align as u32);
        let data_bytes = (total_frames as u32) * (block_align as u32);
        let riff_size = 36u32 + data_bytes;

        let mut out = Vec::with_capacity((44 + data_bytes) as usize);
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
        out.extend_from_slice(b"data");
        out.extend_from_slice(&data_bytes.to_le_bytes());

        for n in 0..total_frames {
            let phase = 2.0 * PI * 1000.0 * (n as f64) / (sample_rate as f64);
            let sample = (phase.sin() * 14_000.0) as i16;
            out.extend_from_slice(&sample.to_le_bytes());
            out.extend_from_slice(&sample.to_le_bytes());
        }
        fs::write(path, out).unwrap();
    }

    #[test]
    fn wave2_canonical_jni_commands_and_dto_extensions_contract() {
        let dir = tempdir().unwrap();
        let files_dir = dir.path().join("files");
        let cache_dir = dir.path().join("cache");
        let music_dir = dir.path().join("music");
        let alb_dir = music_dir.join("Bill Evans - Portrait in Jazz");
        fs::create_dir_all(&alb_dir).unwrap();

        write_wav_16bit_44k1(&alb_dir.join("01 Come Rain or Come Shine.wav"), 22_050);
        write_wav_16bit_44k1(&alb_dir.join("02 Autumn Leaves.wav"), 22_050);
        // Plant an AppleDouble junk file to verify storage_snapshot defaults scanJunk = false!
        fs::write(alb_dir.join("._01 Come Rain or Come Shine.wav"), &[0x00, 0x05, 0x16, 0x07])
            .unwrap();

        let core = AppCore::new_in_memory(files_dir, cache_dir.clone(), Arc::new(NoopEventSink))
            .unwrap();

        let mut settings: AppSettings =
            serde_json::from_value(core.dispatch_command("settings_get", "{}").unwrap()).unwrap();
        settings.default_download_dir = music_dir.to_string_lossy().into_owned();
        core.dispatch_command("settings_save", &serde_json::to_string(&settings).unwrap())
            .unwrap();

        // 1. storage_snapshot defaults scanJunk to false (0 junk walked until explicitly requested)
        let snap_fast = core.dispatch_command("storage_snapshot", "{}").unwrap();
        assert_eq!(snap_fast["junkFileCount"], json!(0));
        let snap_explicit = core
            .dispatch_command("storage_snapshot", r#"{"scanJunk":true}"#)
            .unwrap();
        assert_eq!(snap_explicit["junkFileCount"], json!(1));

        // 2. Scan library + test library_list_tracks_paged (sortMode), alpha_buckets, browse_folders, favorites
        let scan = core.dispatch_command("library_scan", "{}").unwrap();
        assert_eq!(scan["albumsCount"], json!(1));
        assert_eq!(scan["tracksCount"], json!(2));

        let paged_env: JniCommandEnvelope<Value> = serde_json::from_str(&format_result_envelope(
            core.dispatch_command(
                "library_list_tracks_paged",
                r#"{"sortMode":"alpha","offset":0,"limit":50}"#,
            ),
        ))
        .unwrap();
        assert!(paged_env.ok);
        let paged_data = paged_env.data.unwrap();
        assert_eq!(paged_data["total"], json!(2));
        let t1_id = paged_data["items"][0]["id"].as_str().unwrap().to_string();
        let t2_id = paged_data["items"][1]["id"].as_str().unwrap().to_string();
        let album_id = paged_data["items"][0]["albumId"].as_str().unwrap().to_string();

        let buckets = core
            .dispatch_command("library_track_alpha_buckets", "{}")
            .unwrap();
        assert!(!buckets.as_array().unwrap().is_empty());

        let folders = core
            .dispatch_command("library_browse_folders", "{}")
            .unwrap();
        assert!(folders["subFolders"].is_array());

        core.dispatch_command(
            "library_toggle_track_favorite",
            &json!({ "trackId": t1_id }).to_string(),
        )
        .unwrap();
        let favs = core
            .dispatch_command("library_list_favorite_tracks", "{}")
            .unwrap();
        assert_eq!(favs.as_array().unwrap().len(), 1);

        // 3. library_play_filtered + PlaybackState.{queueRevision, queueTotal} + playback_get_queue + playback_jump_queue
        let pb_val = core
            .dispatch_command(
                "library_play_filtered",
                &json!({ "startTrackId": t1_id, "sortMode": "alpha" }).to_string(),
            )
            .unwrap();
        let pb: PlaybackState = serde_json::from_value(pb_val).unwrap();
        assert!(pb.queue_revision >= 1);
        assert_eq!(pb.queue_total, 2);

        let q_snap = core.dispatch_command("playback_get_queue", "{}").unwrap();
        assert_eq!(q_snap["queueTotal"], json!(2));
        assert_eq!(q_snap["queueRevision"], json!(pb.queue_revision));

        let jumped: PlaybackState = serde_json::from_value(
            core.dispatch_command("playback_jump_queue", r#"{"index":1}"#)
                .unwrap(),
        )
        .unwrap();
        assert_eq!(jumped.queue_index, 1);
        assert_eq!(jumped.queue_total, 2);
        assert_eq!(jumped.queue_revision, pb.queue_revision);

        let saved = core.dispatch_command("playback_save_session", "{}").unwrap();
        assert_eq!(saved["saved"], json!(true));
        let _ = core.dispatch_command("playback_stop", "{}").unwrap();

        // 4. audio_sync_hal_caps (Built-in wired_direct blocks raw DoP; External UAC2 enables DoP) + playback_cancel_cloud_stream
        let hal_caps = core
            .dispatch_command(
                "audio_sync_hal_caps",
                &json!({
                    "activeOutputName": "FiiO M21 4.4mm Balanced",
                    "activeOutputType": "wired_direct",
                    "directPcmSupported": true,
                    "supportedSampleRates": [44100, 48000, 88200, 96000, 176400, 192000, 352800, 384000, 705600, 768000],
                    "supportedBitDepths": [16, 24, 32],
                    "dop64Supported": true,
                    "dop128Supported": true,
                    "dop256Supported": true,
                    "routedSampleRate": 0
                })
                .to_string(),
            )
            .unwrap();
        assert_eq!(hal_caps["dop64Supported"], json!(false));
        assert_eq!(hal_caps["dop256Supported"], json!(false));
        assert_eq!(hal_caps["directPcmSupported"], json!(true));

        let usb_hal_caps = core
            .dispatch_command(
                "audio_sync_hal_caps",
                &json!({
                    "activeOutputName": "External USB-C UAC2 Reference DAC",
                    "activeOutputType": "usb_dac",
                    "isUsbDacConnected": true,
                    "uac2ExclusiveSupported": true,
                    "directPcmSupported": true,
                    "supportedSampleRates": [44100, 48000, 88200, 96000, 176400, 192000, 352800, 384000, 705600, 768000],
                    "supportedBitDepths": [16, 24, 32],
                    "dop64Supported": true,
                    "dop128Supported": true,
                    "dop256Supported": true,
                    "routedSampleRate": 0
                })
                .to_string(),
            )
            .unwrap();
        assert_eq!(usb_hal_caps["dop256Supported"], json!(true));
        assert_eq!(usb_hal_caps["uac2ExclusiveSupported"], json!(true));

        let cancelled_cloud = core
            .dispatch_command("playback_cancel_cloud_stream", "{}")
            .unwrap();
        assert_eq!(cancelled_cloud["buffering"], json!(false));

        // 5. playlist_add_tracks batch + forensic sub-range + artwork_apply_cover (writeToFolder = false) + track meta update
        let pl = core
            .dispatch_command("playlist_create", r#"{"name":"Batch Jazz"}"#)
            .unwrap();
        let pid = pl["id"].as_str().unwrap().to_string();
        let added = core
            .dispatch_command(
                "playlist_add_tracks",
                &json!({ "playlistId": pid, "trackIds": [t1_id, t2_id] }).to_string(),
            )
            .unwrap();
        assert_eq!(added["added"], json!(2));

        let wav_file = alb_dir.join("02 Autumn Leaves.wav");
        let wf = core
            .dispatch_command(
                "forensic_waveform",
                &json!({ "filePath": wav_file, "bars": 32, "startSecs": 0.0, "endSecs": 0.3 })
                    .to_string(),
            )
            .unwrap();
        assert_eq!(wf["peaks"].as_array().unwrap().len(), 32);

        let pur = core
            .dispatch_command(
                "forensic_inspect_purity",
                &json!({ "filePath": wav_file, "startSecs": 0.0, "endSecs": 0.4 }).to_string(),
            )
            .unwrap();
        assert_eq!(pur["sampleRate"], json!(44_100));

        // Minimal >= 1024-byte PNG for local cover test with writeToFolder = false
        let mut png_bytes: Vec<u8> = vec![
            0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48,
            0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00,
            0x00, 0x90, 0x77, 0x53, 0xDE, 0x00, 0x00, 0x00, 0x0C, 0x49, 0x44, 0x41, 0x54, 0x08,
            0xD7, 0x63, 0xF8, 0xCF, 0xC0, 0x00, 0x00, 0x03, 0x01, 0x01, 0x00, 0x18, 0xDD, 0x8D,
            0xB0, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
        ];
        png_bytes.resize(1200, 0);
        let tmp_cover = cache_dir.join("picked.png");
        fs::write(&tmp_cover, &png_bytes).unwrap();
        let cover_res = core
            .dispatch_command(
                "artwork_apply_cover",
                &json!({
                    "albumId": album_id,
                    "filePath": tmp_cover,
                    "writeToFolder": false,
                    "embedTracks": false
                })
                .to_string(),
            )
            .unwrap();
        assert_eq!(cover_res["writtenToFolder"], json!(false));
        assert!(!alb_dir.join("cover.png").exists());
        assert!(!alb_dir.join("cover.jpg").exists());

        let updated_track = core
            .dispatch_command(
                "library_update_track_meta",
                &json!({
                    "trackId": t1_id,
                    "title": "Come Rain or Come Shine (Remaster)",
                    "artist": "Bill Evans Trio",
                    "trackNo": 1,
                    "discNo": 1
                })
                .to_string(),
            )
            .unwrap();
        assert_eq!(
            updated_track["title"],
            json!("Come Rain or Come Shine (Remaster)")
        );

        // 6. DownloadTask.importedAlbumIds enrichment + pipeline batch pause/resume/delete
        let now = Utc::now().timestamp();
        let completed_task = DownloadTask {
            id: "task_completed_jazz".to_string(),
            album_id: "online_1".to_string(),
            album_title: "Portrait in Jazz".to_string(),
            artist: "Bill Evans".to_string(),
            cover_url: String::new(),
            format_badge: "WAV".to_string(),
            share_url: "https://pan.baidu.com/s/1jazz".to_string(),
            share_pwd: None,
            unzip_password: None,
            target_dir: music_dir.to_string_lossy().into_owned(),
            output_dir: Some(alb_dir.to_string_lossy().into_owned()),
            stage: TaskStage::Completed,
            progress: 100.0,
            speed_bytes_per_sec: 0,
            downloaded_bytes: 1024,
            total_bytes: 1024,
            eta_seconds: Some(0),
            message: "Done".to_string(),
            error_detail: None,
            cloud_temp_path: None,
            local_archive_paths: Vec::new(),
            selected_fs_ids: None,
            selected_track_names: None,
            sync_to_dap: false,
            dap_synced: false,
            imported_album_ids: Vec::new(),
            created_at: now,
            updated_at: now,
        };
        core.db.upsert_task(&completed_task).unwrap();
        let listed_tasks: Vec<DownloadTask> =
            serde_json::from_value(core.dispatch_command("pipeline_list_tasks", "{}").unwrap())
                .unwrap();
        assert_eq!(listed_tasks.len(), 1);
        assert_eq!(listed_tasks[0].imported_album_ids, vec![album_id.clone()]);

        assert_eq!(
            core.dispatch_command("pipeline_pause_all", "{}").unwrap()["paused"],
            json!(0)
        );
        assert_eq!(
            core.dispatch_command("pipeline_resume_all", "{}").unwrap()["resumed"],
            json!(0)
        );
        assert_eq!(
            core.dispatch_command(
                "pipeline_delete_task",
                r#"{"taskId":"task_completed_jazz","deleteFiles":false}"#
            )
            .unwrap()["deleted"],
            json!(true)
        );

        // 7. POSIX File Manager commands + LanSyncStatus.lastClientIp
        crate::ecosystem::register_mounted_storage_hints(&[music_dir
            .to_string_lossy()
            .into_owned()]);
        let listing = core
            .dispatch_command("fs_list_dir", &json!({ "path": music_dir }).to_string())
            .unwrap();
        assert!(!listing["entries"].as_array().unwrap().is_empty());

        let sub_created = core
            .dispatch_command(
                "fs_create_dir",
                &json!({ "parentPath": music_dir, "name": "CopyTarget" }).to_string(),
            )
            .unwrap();
        let copy_target = sub_created["path"].as_str().unwrap().to_string();

        let renamed = core
            .dispatch_command(
                "fs_rename",
                &json!({
                    "path": alb_dir,
                    "newName": "Bill Evans - Portrait in Jazz [2026]"
                })
                .to_string(),
            )
            .unwrap();
        assert!(renamed["rebasedRows"].as_u64().unwrap() >= 1);
        let renamed_alb_dir = renamed["newPath"].as_str().unwrap().to_string();

        let play_folder_state: PlaybackState = serde_json::from_value(
            core.dispatch_command(
                "fs_play_folder",
                &json!({ "folderPath": renamed_alb_dir }).to_string(),
            )
            .unwrap(),
        )
        .unwrap();
        assert!(play_folder_state.is_playing);
        assert_eq!(play_folder_state.queue_total, 2);
        let _ = core.dispatch_command("playback_stop", "{}").unwrap();

        let xfer = core
            .dispatch_command(
                "fs_transfer",
                &json!({
                    "sources": [renamed_alb_dir],
                    "targetDir": copy_target,
                    "isMove": false
                })
                .to_string(),
            )
            .unwrap();
        assert!(xfer["filesTransferred"].as_u64().unwrap() >= 2);
        assert_eq!(
            core.dispatch_command("fs_cancel_transfer", "{}").unwrap()["cancelled"],
            json!(true)
        );
        let fs_del = core
            .dispatch_command("fs_delete", &json!({ "paths": [copy_target] }).to_string())
            .unwrap();
        assert!(fs_del["deletedDirs"].as_u64().unwrap() >= 1);

        let batch_del = core
            .dispatch_command(
                "library_delete_batch",
                &json!({ "trackIds": [t2_id], "albumIds": [], "deleteFiles": true }).to_string(),
            )
            .unwrap();
        assert_eq!(batch_del["removedTrackIds"], json!([t2_id]));

        let lan_st: LanSyncStatus =
            serde_json::from_value(core.dispatch_command("lan_sync_status", "{}").unwrap())
                .unwrap();
        assert!(!lan_st.running);
        assert!(lan_st.last_client_ip.is_none());
    }

    #[test]
    fn v5_wave2_hub_integrations_cover_extract_booklet_trim_lan_order_and_hygiene() {
        struct LanOrderSink {
            db: std::sync::Mutex<Option<Database>>,
            albums_at_lan_imported: std::sync::Mutex<Vec<usize>>,
        }

        impl EventSink for LanOrderSink {
            fn emit_json(&self, topic: &str, _payload_json: &str) {
                if topic == "library:lan-imported" {
                    let count = self
                        .db
                        .lock()
                        .unwrap()
                        .as_ref()
                        .and_then(|db| db.list_local_albums(None, None, false).ok())
                        .map(|v| v.len())
                        .unwrap_or(0);
                    self.albums_at_lan_imported.lock().unwrap().push(count);
                }
            }
        }

        let dir = tempdir().unwrap();
        let files_dir = dir.path().join("files");
        let cache_dir = dir.path().join("cache");
        let music_dir = dir.path().join("music");
        let keep_work_dir = music_dir.join("_hiresdesk_dl_task_keep_paused");
        let orphan_work_dir = music_dir.join("_hiresdesk_dl_task_orphan_dead");
        fs::create_dir_all(&files_dir).unwrap();
        fs::create_dir_all(&cache_dir).unwrap();
        fs::create_dir_all(&keep_work_dir).unwrap();
        fs::create_dir_all(&orphan_work_dir).unwrap();

        // Seed persistent DB with configured root + 1 paused task before AppCore::new startup hygiene.
        {
            let seed_db = Database::open_in_dir(&files_dir).unwrap();
            let mut settings = AppSettings::default();
            settings.default_download_dir = music_dir.to_string_lossy().into_owned();
            seed_db.save_settings(&settings).unwrap();
            let now = Utc::now().timestamp();
            let paused_task = DownloadTask {
                id: "task_keep_paused".to_string(),
                album_id: "online_keep".to_string(),
                album_title: "Keep Album".to_string(),
                artist: "Keep Artist".to_string(),
                cover_url: String::new(),
                format_badge: "FLAC".to_string(),
                share_url: "https://pan.baidu.com/s/1keep".to_string(),
                share_pwd: None,
                unzip_password: None,
                target_dir: music_dir.to_string_lossy().into_owned(),
                output_dir: None,
                stage: TaskStage::Paused,
                progress: 10.0,
                speed_bytes_per_sec: 0,
                downloaded_bytes: 1024,
                total_bytes: 10_240,
                eta_seconds: None,
                message: "Paused".to_string(),
                error_detail: None,
                cloud_temp_path: None,
                local_archive_paths: Vec::new(),
                selected_fs_ids: None,
                selected_track_names: None,
                sync_to_dap: false,
                dap_synced: false,
                imported_album_ids: Vec::new(),
                created_at: now,
                updated_at: now,
            };
            seed_db.upsert_task(&paused_task).unwrap();
        }

        let sink = Arc::new(LanOrderSink {
            db: std::sync::Mutex::new(None),
            albums_at_lan_imported: std::sync::Mutex::new(Vec::new()),
        });
        let core = AppCore::new(files_dir, cache_dir.clone(), None, sink.clone()).unwrap();
        *sink.db.lock().unwrap() = Some(core.db.clone());

        // 1. Async startup hygiene sweeps orphan work dir while keeping paused task work dir.
        let deadline = Instant::now() + Duration::from_secs(3);
        while orphan_work_dir.exists() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(
            !orphan_work_dir.exists(),
            "async startup hygiene must remove orphan _hiresdesk_dl_* dir"
        );
        assert!(
            keep_work_dir.exists(),
            "async startup hygiene must preserve paused task _hiresdesk_dl_* dir"
        );

        // 2. Single-file artwork_extract_embedded via filePath/path without requiring albumId.
        let sample_wav = dir.path().join("sample.wav");
        write_wav_16bit_44k1(&sample_wav, 4_410);
        let single_res = core
            .dispatch_command(
                "artwork_extract_embedded",
                &json!({ "filePath": sample_wav }).to_string(),
            )
            .unwrap();
        assert!(single_res.get("coverPath").is_some());
        assert!(single_res["coverPath"].is_null());
        assert!(core.dispatch_command("artwork_extract_embedded", "{}").is_err());

        // 3. forensic_media_assets avoids double booklets/booklets and on_trim_memory(>=15) prunes booklets.
        let booklets_dir = cache_dir.join("booklets");
        let sample_booklet = booklets_dir.join("sample_hash");
        fs::create_dir_all(&sample_booklet).unwrap();
        fs::write(sample_booklet.join("01_leaflet.jpg"), vec![0xFFu8; 64]).unwrap();

        let _ = core
            .dispatch_command(
                "forensic_media_assets",
                &json!({ "filePath": sample_wav }).to_string(),
            )
            .unwrap();
        assert!(!booklets_dir.join("booklets").exists());

        let _ = core.on_trim_memory(10);
        assert!(booklets_dir.exists(), "level < 15 should keep booklets cache");
        let _ = core.on_trim_memory(15);
        assert!(
            !booklets_dir.exists(),
            "level >= 15 must prune extracted booklets cache"
        );

        // 4. LAN sync AutoScanCallback indexes synchronously BEFORE library:lan-imported fires.
        let lan_st = core
            .dispatch_command(
                "lan_sync_start",
                &json!({ "targetDir": music_dir, "port": 0 }).to_string(),
            )
            .unwrap();
        let port = lan_st["listenPort"].as_u64().unwrap() as u16;
        let pin = lan_st["pairingPin"].as_str().unwrap().to_string();
        let wav_bytes = fs::read(&sample_wav).unwrap();
        let status_code = core.runtime.block_on(async {
            let client = reqwest::Client::builder().no_proxy().build().unwrap();
            client
                .put(format!(
                    "http://127.0.0.1:{port}/api/upload?rel=LanSyncedAlbum%2F01%20Track.wav"
                ))
                .header("X-HiRes-Pin", &pin)
                .body(wav_bytes)
                .send()
                .await
                .unwrap()
                .status()
        });
        assert!(status_code.is_success());

        let _ = core.dispatch_command("lan_sync_stop", "{}").unwrap();
        let observed = sink.albums_at_lan_imported.lock().unwrap().clone();
        assert!(
            !observed.is_empty() && observed[0] >= 1,
            "library:lan-imported must fire strictly after SQLite indexing commits (observed={observed:?})"
        );
    }

    #[test]
    fn v6_wave2_hub_dedup_scan_cancel_and_cleanup_contract() {
        struct DedupCaptureSink {
            topics: std::sync::Mutex<Vec<String>>,
        }

        impl EventSink for DedupCaptureSink {
            fn emit_json(&self, topic: &str, _payload_json: &str) {
                self.topics.lock().unwrap().push(topic.to_string());
            }
        }

        let dir = tempdir().unwrap();
        let files_dir = dir.path().join("files");
        let cache_dir = dir.path().join("cache");
        let music_dir = dir.path().join("music");
        let alb1_dir = music_dir.join("Album A");
        let alb2_dir = music_dir.join("Album B");
        fs::create_dir_all(&alb1_dir).unwrap();
        fs::create_dir_all(&alb2_dir).unwrap();

        let wav_a = alb1_dir.join("01 Autumn Leaves.wav");
        let wav_b = alb2_dir.join("01 Autumn Leaves.wav");
        write_wav_16bit_44k1(&wav_a, 22_050);
        fs::copy(&wav_a, &wav_b).unwrap();

        let sink = Arc::new(DedupCaptureSink {
            topics: std::sync::Mutex::new(Vec::new()),
        });
        let core = AppCore::new_in_memory(files_dir, cache_dir, sink.clone()).unwrap();

        let mut settings: AppSettings =
            serde_json::from_value(core.dispatch_command("settings_get", "{}").unwrap()).unwrap();
        settings.default_download_dir = music_dir.to_string_lossy().into_owned();
        core.dispatch_command("settings_save", &serde_json::to_string(&settings).unwrap())
            .unwrap();

        let scan = core.dispatch_command("library_scan", "{}").unwrap();
        assert_eq!(scan["tracksCount"], json!(2));

        // 1. library_cancel_dedup_scan sets the cancellation token and returns true.
        let cancelled = core
            .dispatch_command("library_cancel_dedup_scan", "{}")
            .unwrap();
        assert_eq!(cancelled, json!(true));
        assert!(core.dedup_cancel.is_cancelled());

        // 2. library_scan_full_dedup resets cancel token, tolerates empty/partial camelCase options,
        //    emits library:dedup-progress events, and finds the duplicate track group.
        let report = core
            .dispatch_command("library_scan_full_dedup", "{}")
            .unwrap();
        assert!(!core.dedup_cancel.is_cancelled());
        assert_eq!(report["scannedTracks"], json!(2));
        assert_eq!(report["includeSimilar"], json!(true));
        assert_eq!(report["preferOriginalDropLive"], json!(true));
        assert_eq!(report["includeStandaloneLive"], json!(false));

        let emitted = sink.topics.lock().unwrap().clone();
        assert!(
            emitted
                .iter()
                .any(|t| t == crate::audio::full_dedup::DEDUP_SCAN_PROGRESS_EVENT),
            "library_scan_full_dedup must emit library:dedup-progress events"
        );

        let groups = report["trackGroups"].as_array().unwrap();
        assert_eq!(groups.len(), 1);
        let members = groups[0]["members"].as_array().unwrap();
        assert_eq!(members.len(), 2);

        let keep_id = members
            .iter()
            .find(|m| m["recommendedKeep"] == json!(true))
            .unwrap()["track"]["id"]
            .as_str()
            .unwrap()
            .to_string();
        let delete_id = members
            .iter()
            .find(|m| m["recommendedKeep"] == json!(false))
            .unwrap()["track"]["id"]
            .as_str()
            .unwrap()
            .to_string();

        let partial_report = core
            .dispatch_command(
                "library_scan_full_dedup",
                r#"{"includeSimilar":false,"includeStandaloneLive":true}"#,
            )
            .unwrap();
        assert_eq!(partial_report["includeSimilar"], json!(false));
        assert_eq!(partial_report["preferOriginalDropLive"], json!(true));
        assert_eq!(partial_report["includeStandaloneLive"], json!(true));

        core.dispatch_command(
            "library_toggle_track_favorite",
            &json!({ "trackId": delete_id }).to_string(),
        )
        .unwrap();

        // 3. library_execute_dedup_cleanup removes the duplicate track + file and migrates favorite.
        let cleanup = core
            .dispatch_command(
                "library_execute_dedup_cleanup",
                &json!({
                    "targetKind": "tracks",
                    "items": [{ "deleteId": delete_id, "keepId": keep_id }],
                    "deleteFiles": true
                })
                .to_string(),
            )
            .unwrap();
        assert_eq!(cleanup["deletedTracks"], json!(1));
        assert_eq!(cleanup["filesDeleted"], json!(1));
        assert_eq!(cleanup["migratedFavorites"], json!(1));
        assert_eq!(cleanup["deletedTrackIds"], json!([delete_id]));

        let kept_track = core.db.get_local_track(&keep_id).unwrap().unwrap();
        assert!(kept_track.is_favorite);
        assert!(core.db.get_local_track(&delete_id).unwrap().is_none());
    }

    #[test]
    fn wave2_v7_fs_play_folder_container_track_no_and_usb_detach_pause_contract() {
        let dir = tempdir().unwrap();
        let files_dir = dir.path().join("files");
        let cache_dir = dir.path().join("cache");
        let cue_dir = dir.path().join("cue_album");
        fs::create_dir_all(&cue_dir).unwrap();

        let wav_path = cue_dir.join("CDImage.wav");
        let cue_path = cue_dir.join("CDImage.cue");
        write_wav_16bit_44k1(&wav_path, 44_100);
        fs::write(
            &cue_path,
            "PERFORMER \"Bill Evans\"\nTITLE \"Waltz for Debby\"\nFILE \"CDImage.wav\" WAVE\n  TRACK 01 AUDIO\n    TITLE \"My Foolish Heart\"\n    INDEX 01 00:00:00\n  TRACK 02 AUDIO\n    TITLE \"Waltz for Debby\"\n    INDEX 01 00:00:25\n  TRACK 03 AUDIO\n    TITLE \"Detour Ahead\"\n    INDEX 01 00:00:50\n",
        )
        .unwrap();

        let core = AppCore::new_in_memory(files_dir, cache_dir, Arc::new(NoopEventSink)).unwrap();
        assert_eq!(crate::ecosystem::updater::CURRENT_APP_VERSION, "17.0.0");
        assert!(crate::SafeRegex::new(|| regex::Regex::new("^17\\.0\\.0$").ok()).is_compiled());

        let expanded: Vec<LocalTrack> = serde_json::from_value(
            core.dispatch_command(
                "fs_expand_container",
                &json!({ "path": cue_path }).to_string(),
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(expanded.len(), 3);
        assert!(expanded[2].id.starts_with("adhoc-"));

        // Tapping Track 3 of an expanded .cue container must start queue at index 2 (Track 3).
        let pb: PlaybackState = serde_json::from_value(
            core.dispatch_command(
                "fs_play_folder",
                &json!({
                    "folderPath": cue_dir,
                    "startFilePath": cue_path,
                    "startTrackNo": 3
                })
                .to_string(),
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(pb.queue_index, 2);
        assert_eq!(pb.current_track.as_ref().unwrap().track_no, 3);
        assert_eq!(pb.current_track.as_ref().unwrap().title, "Detour Ahead");
        assert!(core.audio.is_playing_fast());

        // Calling detach_usb_dac() while playing must unconditionally pause audio and bump cloud generation.
        let gen_before = core.audio.current_cloud_stream_generation();
        let _ = core.detach_usb_dac().unwrap();
        assert!(!core.audio.is_playing_fast());
        assert!(core.audio.current_cloud_stream_generation() > gen_before);
    }
}
