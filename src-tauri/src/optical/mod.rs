pub mod cdda_stream;
pub mod data_disc;
pub mod metadata;
pub mod ripper;
pub mod win_ioctl;

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::Utc;
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter};
use tracing::{debug, warn};

use crate::artwork::optical_cover::{
    resolve_optical_disc_cover, resolve_optical_disc_cover_with_aliases,
    set_optical_disc_cover_from_file, set_optical_disc_cover_from_url,
};
use crate::artwork::ArtworkService;
use crate::audio::mpv::AudioService;
use crate::audio::scanner::LibraryService;
use crate::audio::watcher::WatcherPauseController;
use crate::db::{CachedOpticalDiscRecord, CachedOpticalTrackMeta, Database};
use crate::error::{AppError, AppResult};
use crate::models::{AppSettings, LocalTrack};

pub use self::cdda_stream::OpticalCddaLoopbackServer;
pub use self::data_disc::{find_disc_session_artwork, scan_data_optical_disc, DataDiscScanResult};
pub use self::metadata::{
    compute_freedb_disc_id, compute_musicbrainz_disc_id, fetch_musicbrainz_disc_metadata,
    fetch_musicbrainz_disc_metadata_with_hint, is_placeholder_track_title, merge_toc_and_cdtext,
    ResolvedDiscMetadata,
};
pub use self::ripper::{
    execute_optical_rip_blocking, OpticalRipCancelToken, OpticalRipJob, OpticalRipJobTrack,
    OpticalRipProgressEvent, OpticalRipRequest, OpticalRipResult, OPTICAL_RIP_PROGRESS_EVENT,
};
pub use self::win_ioctl::{
    check_media_verify, eject_media, enumerate_optical_drives, load_media, normalize_drive_letter,
    read_cd_text, read_cdrom_toc, CdTextMetadata, MediaVerifyStatus, RawCdToc, RawOpticalDrive,
    RawTocTrack, CDDA_FRAMES_PER_SEC, CDDA_SECTOR_BYTES,
};

/// Transparent alias matching `crate::audio::scanner::LibraryService` for optical rip auto-import.
pub type LibraryScanner = LibraryService;

pub const OPTICAL_STATUS_CHANGED_EVENT: &str = "optical:status-changed";

const LIBRARY_AUTO_REFRESHED_EVENT: &str = "library:auto-refreshed";
const OPTICAL_HTTP_USER_AGENT: &str = "HiResDesk/5.0 (https://github.com/bwins0668/HIFIdesk)";
const OPTICAL_WATCHER_POLL_INTERVAL: Duration = Duration::from_secs(2);
const CDDA_FORMAT_BADGE: &str = "CD-DA · 16bit / 44.1kHz · 1411 kbps";

// ============================================================================
// Public Optical Transport DTOs
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum OpticalMediaState {
    #[default]
    NoDrive,
    Empty,
    Loading,
    AudioCd,
    DataDisc,
    Error,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OpticalDriveInfo {
    pub drive_letter: String,
    pub friendly_name: String,
    pub vendor: String,
    pub product: String,
    pub revision: String,
    pub media_present: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OpticalTrack {
    pub id: String,
    pub disc_id: String,
    pub track_no: u32,
    pub disc_no: u32,
    pub title: String,
    pub artist: String,
    pub isrc: Option<String>,
    pub start_lba: u32,
    pub sector_count: u32,
    pub start_secs: f64,
    pub end_secs: Option<f64>,
    pub duration_secs: f64,
    pub format: String,
    pub sample_rate: u32,
    pub bit_depth: u16,
    pub channels: u16,
    pub bitrate_kbps: u32,
    pub stream_url: String,
    pub cue_path: Option<String>,
    pub ram_cached: bool,
}

impl OpticalTrack {
    pub fn to_playable_local_track(&self, cover_path: Option<&str>) -> LocalTrack {
        LocalTrack {
            id: self.id.clone(),
            album_id: format!("optical::{}", self.disc_id),
            disc_no: self.disc_no,
            track_no: self.track_no,
            title: self.title.clone(),
            artist: self.artist.clone(),
            file_path: self.stream_url.clone(),
            cue_path: self.cue_path.clone(),
            start_secs: self.start_secs,
            end_secs: self.end_secs,
            duration_secs: self.duration_secs,
            format: self.format.clone(),
            sample_rate: self.sample_rate,
            bit_depth: self.bit_depth,
            channels: self.channels,
            bitrate_kbps: self.bitrate_kbps,
            is_favorite: false,
            cover_path: cover_path.map(str::to_string),
            ..Default::default()
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OpticalDiscSnapshot {
    pub state: OpticalMediaState,
    pub drives: Vec<OpticalDriveInfo>,
    pub active_drive: Option<String>,
    pub disc_id: Option<String>,
    pub freedb_id: Option<String>,
    pub disc_kind: Option<String>,
    pub album_title: String,
    pub artist: String,
    pub year: Option<String>,
    pub label: Option<String>,
    pub catalog_no: Option<String>,
    pub format_badge: String,
    pub sample_rate: u32,
    pub bit_depth: u16,
    pub track_count: u32,
    pub total_duration_secs: f64,
    pub total_bytes: u64,
    pub has_cd_text: bool,
    pub metadata_source: String,
    pub cover_path: Option<String>,
    pub cover_updated_at: i64,
    pub cover_loading: bool,
    pub booklet_images: Vec<String>,
    pub tracks: Vec<OpticalTrack>,
    pub ripping: bool,
    pub error_message: Option<String>,
    pub updated_at: i64,
}

impl Default for OpticalDiscSnapshot {
    fn default() -> Self {
        Self {
            state: OpticalMediaState::NoDrive,
            drives: Vec::new(),
            active_drive: None,
            disc_id: None,
            freedb_id: None,
            disc_kind: None,
            album_title: String::new(),
            artist: String::new(),
            year: None,
            label: None,
            catalog_no: None,
            format_badge: String::new(),
            sample_rate: 0,
            bit_depth: 0,
            track_count: 0,
            total_duration_secs: 0.0,
            total_bytes: 0,
            has_cd_text: false,
            metadata_source: String::new(),
            cover_path: None,
            cover_updated_at: 0,
            cover_loading: false,
            booklet_images: Vec::new(),
            tracks: Vec::new(),
            ripping: false,
            error_message: None,
            updated_at: 0,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OpticalUpdateMetaRequest {
    pub disc_id: String,
    pub album_title: String,
    pub artist: String,
    pub year: Option<String>,
    pub label: Option<String>,
    pub catalog_no: Option<String>,
    pub track_titles: Option<Vec<(u32, String, String)>>,
}

// ============================================================================
// Internal Runtime State & RAII Ripping Guard
// ============================================================================

#[derive(Default)]
struct OpticalRuntimeState {
    snapshot: OpticalDiscSnapshot,
    preferred_drive: Option<String>,
    inspected_drive_sig: Option<(String, u32)>,
    active_toc: Option<RawCdToc>,
    active_cdtext: Option<CdTextMetadata>,
    active_release_mbid: Option<String>,
    active_release_group_mbid: Option<String>,
    active_artist_aliases: Vec<String>,
    active_session_cover: Option<PathBuf>,
    disc_gen: u64,
}

struct OpticalServiceInner {
    db: Database,
    artwork: ArtworkService,
    cdda_server: OpticalCddaLoopbackServer,
    http_client: reqwest::Client,
    app_handle: Mutex<Option<AppHandle>>,
    watcher_ctl: Mutex<Option<WatcherPauseController>>,
    state: Mutex<OpticalRuntimeState>,
    probe_mutex: tokio::sync::Mutex<()>,
    watcher_started: AtomicBool,
    ripping: AtomicBool,
    rip_cancel: OpticalRipCancelToken,
}

struct RipActiveGuard {
    service: OpticalService,
}

impl Drop for RipActiveGuard {
    fn drop(&mut self) {
        self.service.inner.ripping.store(false, Ordering::SeqCst);
        let maybe_snap = if let Ok(mut st) = self.service.inner.state.lock() {
            st.snapshot.ripping = false;
            st.snapshot.updated_at = now_ts();
            sync_ram_cached_flags(&mut st.snapshot, &self.service.inner.cdda_server);
            Some(st.snapshot.clone())
        } else {
            None
        };
        if let Some(snap) = maybe_snap {
            self.service.emit_status_changed(&snap);
        }
    }
}

// ============================================================================
// `OpticalService`: Hardware Hotplug, TOC/Data Inspection, Playback & Ripping
// ============================================================================

#[derive(Clone)]
pub struct OpticalService {
    inner: Arc<OpticalServiceInner>,
}

impl OpticalService {
    pub fn new(db: Database, artwork: ArtworkService) -> AppResult<Self> {
        let cdda_server = OpticalCddaLoopbackServer::start()?;
        Self::with_cdda_server(db, artwork, cdda_server)
    }

    pub fn with_cdda_server(
        db: Database,
        artwork: ArtworkService,
        cdda_server: OpticalCddaLoopbackServer,
    ) -> AppResult<Self> {
        let http_client = reqwest::Client::builder()
            .timeout(Duration::from_secs(8))
            .connect_timeout(Duration::from_secs(5))
            .user_agent(OPTICAL_HTTP_USER_AGENT)
            .redirect(reqwest::redirect::Policy::limited(6))
            .build()
            .map_err(|e| AppError::Network(format!("初始化光盘元数据 HTTP 客户端失败: {e}")))?;

        Ok(Self {
            inner: Arc::new(OpticalServiceInner {
                db,
                artwork,
                cdda_server,
                http_client,
                app_handle: Mutex::new(None),
                watcher_ctl: Mutex::new(None),
                state: Mutex::new(OpticalRuntimeState::default()),
                probe_mutex: tokio::sync::Mutex::new(()),
                watcher_started: AtomicBool::new(false),
                ripping: AtomicBool::new(false),
                rip_cancel: OpticalRipCancelToken::new(),
            }),
        })
    }

    pub fn attach_app_handle(&self, handle: AppHandle) {
        if let Ok(mut slot) = self.inner.app_handle.lock() {
            *slot = Some(handle);
        }
    }

    pub fn attach_watcher_controller(&self, ctl: WatcherPauseController) {
        if let Ok(mut slot) = self.inner.watcher_ctl.lock() {
            *slot = Some(ctl);
        }
    }

    pub fn start_background_watcher(&self) {
        if self
            .inner
            .watcher_started
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return;
        }

        let service = self.clone();
        spawn_async(async move {
            loop {
                if !service.is_ripping() {
                    if let Err(err) = service.probe_and_reconcile(false).await {
                        debug!("Optical background watcher probe skipped: {err}");
                    }
                }
                tokio::time::sleep(OPTICAL_WATCHER_POLL_INTERVAL).await;
            }
        });
    }

    #[inline]
    pub fn is_ripping(&self) -> bool {
        self.inner.ripping.load(Ordering::SeqCst)
    }

    pub async fn get_status(&self, force_reprobe: bool) -> AppResult<OpticalDiscSnapshot> {
        if self.is_ripping() {
            return self.current_live_snapshot();
        }
        let needs_initial = self
            .inner
            .state
            .lock()
            .map(|st| st.snapshot.updated_at == 0)
            .unwrap_or(true);

        if force_reprobe || needs_initial {
            self.probe_and_reconcile(force_reprobe).await
        } else {
            self.current_live_snapshot()
        }
    }

    pub async fn select_drive(&self, drive_letter: &str) -> AppResult<OpticalDiscSnapshot> {
        if self.is_ripping() {
            return Err(AppError::InvalidInput(
                "正在执行光盘无损抓轨，请等待完成或取消抓轨后再切换光驱".to_string(),
            ));
        }

        let letter_char = normalize_drive_letter(drive_letter)?;
        let target_drive = format!("{}:", letter_char.to_ascii_uppercase());

        let check_drive = target_drive.clone();
        let exists = tokio::task::spawn_blocking(move || {
            enumerate_optical_drives()
                .into_iter()
                .any(|d| d.drive_letter.eq_ignore_ascii_case(&check_drive))
        })
        .await
        .map_err(|e| AppError::Internal(format!("光驱枚举任务异常: {e}")))?;

        if !exists {
            return Err(AppError::NotFound(format!(
                "未检测到光驱盘符 {target_drive}"
            )));
        }

        {
            let mut st = self.lock_state()?;
            st.preferred_drive = Some(target_drive);
            st.inspected_drive_sig = None;
        }

        self.probe_and_reconcile(true).await
    }

    pub async fn eject_disc(
        &self,
        drive_letter: Option<&str>,
        audio: Option<&AudioService>,
    ) -> AppResult<OpticalDiscSnapshot> {
        let target_drive = self.resolve_target_drive_letter(drive_letter).await?;
        let target_prefix = format!("{}\\", target_drive.trim_end_matches('\\'));

        // 1. If `AudioService` is playing or holding an `optical::` track (or a file on `G:\`),
        // stop playback first so OS/loopback handles release cleanly.
        if let Some(aud) = audio {
            let pb = aud.get_state();
            let active_is_optical = pb.current_track.as_ref().is_some_and(|t| {
                t.id.starts_with("optical::")
                    || t.album_id.starts_with("optical::")
                    || t.file_path.contains("/optical/")
                    || has_drive_prefix_ci(&t.file_path, &target_prefix)
                    || t.cue_path
                        .as_deref()
                        .is_some_and(|cp| has_drive_prefix_ci(cp, &target_prefix))
            });
            if active_is_optical {
                let _ = aud.stop();
            }
        }

        // 2. Immediately cancel any background CD-DA RAM prefetch & release sector cache.
        self.inner.cdda_server.clear_disc();

        // 3. Cancel any active rip and give the blocking ripper worker a moment to close `\\.\X:`.
        if self.is_ripping() {
            self.inner.rip_cancel.cancel();
            for _ in 0..40 {
                if !self.is_ripping() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(40)).await;
            }
        }

        let _probe_guard = self.inner.probe_mutex.lock().await;

        let eject_target = target_drive.clone();
        let drives_info = tokio::task::spawn_blocking(move || -> AppResult<Vec<OpticalDriveInfo>> {
            eject_media(&eject_target)?;
            let raw_drives = enumerate_optical_drives();
            let mut infos = Vec::with_capacity(raw_drives.len());
            for raw in raw_drives {
                let media_present = if raw.drive_letter.eq_ignore_ascii_case(&eject_target) {
                    false
                } else {
                    check_media_verify(&raw.drive_letter).media_present
                };
                infos.push(raw_to_drive_info(&raw, media_present));
            }
            Ok(infos)
        })
        .await
        .map_err(|e| AppError::Internal(format!("光驱弹出线程异常: {e}")))??;

        let empty_snap = {
            let mut st = self.lock_state()?;
            st.disc_gen = st.disc_gen.wrapping_add(1);
            st.inspected_drive_sig = None;
            st.active_toc = None;
            st.active_release_mbid = None;
            st.active_release_group_mbid = None;
            st.active_artist_aliases.clear();
            st.active_session_cover = None;

            let next_state = if drives_info.is_empty() {
                OpticalMediaState::NoDrive
            } else {
                OpticalMediaState::Empty
            };
            let next_active = if drives_info
                .iter()
                .any(|d| d.drive_letter.eq_ignore_ascii_case(&target_drive))
            {
                Some(target_drive)
            } else {
                drives_info.first().map(|d| d.drive_letter.clone())
            };

            let snap = OpticalDiscSnapshot {
                state: next_state,
                drives: drives_info,
                active_drive: next_active,
                ripping: self.is_ripping(),
                updated_at: now_ts(),
                ..Default::default()
            };
            st.snapshot = snap.clone();
            snap
        };

        self.emit_status_changed(&empty_snap);
        Ok(empty_snap)
    }

    pub async fn load_tray(&self, drive_letter: Option<&str>) -> AppResult<OpticalDiscSnapshot> {
        if self.is_ripping() {
            return Err(AppError::InvalidInput(
                "正在执行光盘无损抓轨，无法操作光驱碟仓".to_string(),
            ));
        }

        let target_drive = self.resolve_target_drive_letter(drive_letter).await?;
        let load_target = target_drive.clone();
        tokio::task::spawn_blocking(move || load_media(&load_target))
            .await
            .map_err(|e| AppError::Internal(format!("光驱进仓线程异常: {e}")))??;

        tokio::time::sleep(Duration::from_millis(350)).await;
        self.probe_and_reconcile(true).await
    }

    pub fn get_playable_tracks(&self, track_numbers: Option<&[u32]>) -> AppResult<Vec<LocalTrack>> {
        let (playable, prefetch_targets) = {
            let mut st = self.lock_state()?;
            if !matches!(
                st.snapshot.state,
                OpticalMediaState::AudioCd | OpticalMediaState::DataDisc
            ) || st.snapshot.tracks.is_empty()
            {
                return Err(AppError::NotFound(
                    "当前光驱中未加载可播放的音频光盘".to_string(),
                ));
            }

            sync_ram_cached_flags(&mut st.snapshot, &self.inner.cdda_server);

            let selected_refs: Vec<&OpticalTrack> = match track_numbers {
                Some(nums) if !nums.is_empty() => {
                    let by_no: HashMap<u32, &OpticalTrack> = st
                        .snapshot
                        .tracks
                        .iter()
                        .map(|t| (t.track_no, t))
                        .collect();
                    let mut seen = HashSet::with_capacity(nums.len());
                    let mut ordered = Vec::with_capacity(nums.len());
                    for &no in nums {
                        if seen.insert(no) {
                            if let Some(&tr) = by_no.get(&no) {
                                ordered.push(tr);
                            }
                        }
                    }
                    ordered
                }
                _ => st.snapshot.tracks.iter().collect(),
            };

            if selected_refs.is_empty() {
                return Err(AppError::NotFound("未找到所选的光盘曲目".to_string()));
            }

            let cover_ref = st.snapshot.cover_path.as_deref();
            let is_audio_cd = st.snapshot.state == OpticalMediaState::AudioCd;
            let mut playable = Vec::with_capacity(selected_refs.len());
            let mut prefetch = Vec::new();

            for tr in selected_refs {
                playable.push(tr.to_playable_local_track(cover_ref));
                if is_audio_cd && prefetch.len() < 2 {
                    if let Ok(no_u8) = u8::try_from(tr.track_no) {
                        prefetch.push((tr.disc_id.clone(), no_u8));
                    }
                }
            }

            (playable, prefetch)
        };

        if !self.is_ripping() {
            for (disc_id, track_no) in prefetch_targets {
                self.inner
                    .cdda_server
                    .prefetch_track_async(&disc_id, track_no);
            }
        }

        Ok(playable)
    }

    pub async fn update_disc_meta(
        &self,
        req: OpticalUpdateMetaRequest,
    ) -> AppResult<OpticalDiscSnapshot> {
        let disc_id = req.disc_id.trim().to_string();
        if disc_id.is_empty() {
            return Err(AppError::InvalidInput("光盘 DiscID 不能为空".to_string()));
        }
        let album_title = req.album_title.trim().to_string();
        if album_title.is_empty() {
            return Err(AppError::InvalidInput("专辑名称不能为空".to_string()));
        }
        let artist_trimmed = req.artist.trim();
        let artist = if artist_trimmed.is_empty() {
            "Unknown Artist".to_string()
        } else {
            artist_trimmed.to_string()
        };
        let year = clean_opt_str(req.year);
        let label = clean_opt_str(req.label);
        let catalog_no = clean_opt_str(req.catalog_no);

        let mut track_overrides: HashMap<u32, (String, String)> = HashMap::new();
        if let Some(items) = req.track_titles {
            for (track_no, title, tr_artist) in items {
                track_overrides.insert(track_no, (title, tr_artist));
            }
        }

        let db_for_read = self.inner.db.clone();
        let disc_id_for_read = disc_id.clone();
        let existing_cached = tokio::task::spawn_blocking(move || {
            db_for_read.get_optical_disc_cache(&disc_id_for_read)
        })
        .await
        .map_err(|e| AppError::Internal(format!("读取光盘缓存任务异常: {e}")))??;

        let now = now_ts();
        let (record_to_save, updated_snap, matched_live) = {
            let mut st = self.lock_state()?;
            let is_live_disc = st.snapshot.disc_id.as_deref() == Some(disc_id.as_str());

            let cached_tracks: Vec<CachedOpticalTrackMeta> = if is_live_disc {
                st.snapshot.album_title = album_title.clone();
                st.snapshot.artist = artist.clone();
                st.snapshot.year = year.clone();
                st.snapshot.label = label.clone();
                st.snapshot.catalog_no = catalog_no.clone();
                st.snapshot.metadata_source = "user".to_string();

                for tr in &mut st.snapshot.tracks {
                    if let Some((ov_title, ov_artist)) = track_overrides.get(&tr.track_no) {
                        let clean_t = ov_title.trim();
                        if !clean_t.is_empty() {
                            tr.title = clean_t.to_string();
                        }
                        let clean_a = ov_artist.trim();
                        if !clean_a.is_empty() {
                            tr.artist = clean_a.to_string();
                        } else if tr.artist.trim().is_empty() {
                            tr.artist = artist.clone();
                        }
                    }
                }
                st.snapshot.updated_at = now;
                sync_ram_cached_flags(&mut st.snapshot, &self.inner.cdda_server);

                st.snapshot
                    .tracks
                    .iter()
                    .map(|t| CachedOpticalTrackMeta {
                        track_no: t.track_no,
                        title: t.title.clone(),
                        artist: t.artist.clone(),
                        isrc: t.isrc.clone(),
                    })
                    .collect()
            } else if let Some(ref prev) = existing_cached {
                let mut merged = prev.tracks.clone();
                for tr in &mut merged {
                    if let Some((ov_title, ov_artist)) = track_overrides.get(&tr.track_no) {
                        let clean_t = ov_title.trim();
                        if !clean_t.is_empty() {
                            tr.title = clean_t.to_string();
                        }
                        let clean_a = ov_artist.trim();
                        if !clean_a.is_empty() {
                            tr.artist = clean_a.to_string();
                        }
                    }
                }
                for (&no, (ov_title, ov_artist)) in &track_overrides {
                    if !merged.iter().any(|t| t.track_no == no) {
                        let clean_t = ov_title.trim();
                        let clean_a = ov_artist.trim();
                        merged.push(CachedOpticalTrackMeta {
                            track_no: no,
                            title: if clean_t.is_empty() {
                                format!("Track {no:02}")
                            } else {
                                clean_t.to_string()
                            },
                            artist: if clean_a.is_empty() {
                                artist.clone()
                            } else {
                                clean_a.to_string()
                            },
                            isrc: None,
                        });
                    }
                }
                merged.sort_by_key(|t| t.track_no);
                merged
            } else {
                let mut fresh: Vec<CachedOpticalTrackMeta> = track_overrides
                    .into_iter()
                    .map(|(no, (ov_title, ov_artist))| {
                        let clean_t = ov_title.trim();
                        let clean_a = ov_artist.trim();
                        CachedOpticalTrackMeta {
                            track_no: no,
                            title: if clean_t.is_empty() {
                                format!("Track {no:02}")
                            } else {
                                clean_t.to_string()
                            },
                            artist: if clean_a.is_empty() {
                                artist.clone()
                            } else {
                                clean_a.to_string()
                            },
                            isrc: None,
                        }
                    })
                    .collect();
                fresh.sort_by_key(|t| t.track_no);
                fresh
            };

            let release_mbid = if is_live_disc {
                st.active_release_mbid.clone().or_else(|| {
                    existing_cached
                        .as_ref()
                        .and_then(|c| c.release_mbid.clone())
                })
            } else {
                existing_cached
                    .as_ref()
                    .and_then(|c| c.release_mbid.clone())
            };

            let (cover_path, cover_updated_at) = if is_live_disc {
                (st.snapshot.cover_path.clone(), st.snapshot.cover_updated_at)
            } else if let Some(ref prev) = existing_cached {
                (prev.cover_path.clone(), prev.cover_updated_at)
            } else {
                (None, 0)
            };

            let record = CachedOpticalDiscRecord {
                disc_id: disc_id.clone(),
                title: album_title,
                artist,
                year,
                label,
                catalog_no,
                release_mbid,
                metadata_source: "user".to_string(),
                tracks: cached_tracks,
                cover_path,
                cover_updated_at,
                user_edited: true,
                updated_at: now,
            };

            (record, st.snapshot.clone(), is_live_disc)
        };

        let db_for_write = self.inner.db.clone();
        tokio::task::spawn_blocking(move || db_for_write.upsert_optical_disc_cache(&record_to_save))
            .await
            .map_err(|e| AppError::Internal(format!("写入光盘缓存任务异常: {e}")))??;

        if matched_live {
            self.emit_status_changed(&updated_snap);
        }

        Ok(updated_snap)
    }

    pub async fn refresh_online_cover(&self, force: bool) -> AppResult<OpticalDiscSnapshot> {
        let (
            expected_gen,
            disc_id,
            mut artist,
            mut artist_aliases,
            mut album_title,
            mut release_mbid,
            mut release_group_mbid,
            active_toc,
            active_cdtext,
            tracks_have_placeholders,
            session_cover,
            loading_snap,
        ) = {
            let mut st = self.lock_state()?;
            let Some(disc_id) = st.snapshot.disc_id.clone() else {
                return Err(AppError::NotFound(
                    "当前没有已加载的光盘，无法匹配封面与曲目".to_string(),
                ));
            };
            if !matches!(
                st.snapshot.state,
                OpticalMediaState::AudioCd | OpticalMediaState::DataDisc
            ) {
                return Err(AppError::NotFound(
                    "当前光盘状态不支持在线匹配封面与曲目".to_string(),
                ));
            }
            let placeholders = snapshot_tracks_have_placeholders(&st.snapshot.tracks);
            st.snapshot.cover_loading = true;
            st.snapshot.updated_at = now_ts();
            (
                st.disc_gen,
                disc_id,
                st.snapshot.artist.clone(),
                st.active_artist_aliases.clone(),
                st.snapshot.album_title.clone(),
                st.active_release_mbid.clone(),
                st.active_release_group_mbid.clone(),
                st.active_toc.clone(),
                st.active_cdtext.clone(),
                placeholders,
                st.active_session_cover.clone(),
                st.snapshot.clone(),
            )
        };

        self.emit_status_changed(&loading_snap);

        // Re-match BOTH disc/track metadata AND high-res cover whenever:
        // - user explicitly clicked re-match (`force == true`), OR
        // - `release_mbid` / album title is missing/generic, OR
        // - individual track rows still hold generic `"Track 01"` placeholders!
        if (force
            || release_mbid.is_none()
            || is_generic_cd_title(&album_title)
            || tracks_have_placeholders)
            && active_toc.is_some()
        {
            if let Some(ref toc) = active_toc {
                let mb_hint = if force {
                    None
                } else {
                    release_mbid.as_deref()
                };
                if let Some(mb) = fetch_musicbrainz_disc_metadata_with_hint(
                    &self.inner.http_client,
                    toc,
                    active_cdtext.as_ref(),
                    mb_hint,
                )
                .await
                {
                    if mb.release_mbid.is_some() {
                        release_mbid = mb.release_mbid.clone();
                    }
                    if mb.release_group_mbid.is_some() {
                        release_group_mbid = mb.release_group_mbid.clone();
                    }
                    if !mb.artist_aliases.is_empty() {
                        artist_aliases = mb.artist_aliases.clone();
                    }
                    let db_check = self.inner.db.clone();
                    let id_check = disc_id.clone();
                    let user_edited = tokio::task::spawn_blocking(move || {
                        db_check
                            .get_optical_disc_cache(&id_check)
                            .ok()
                            .flatten()
                            .map(|c| c.user_edited)
                            .unwrap_or(false)
                    })
                    .await
                    .unwrap_or(false);

                    let mut mid_snap_emit: Option<OpticalDiscSnapshot> = None;
                    if let Ok(mut st) = self.lock_state() {
                        if st.disc_gen == expected_gen
                            && st.snapshot.disc_id.as_deref() == Some(&disc_id)
                        {
                            st.active_release_mbid = release_mbid.clone();
                            st.active_release_group_mbid = release_group_mbid.clone();
                            st.active_artist_aliases = artist_aliases.clone();

                            let preserve_custom =
                                user_edited || st.snapshot.metadata_source == "user";
                            apply_resolved_disc_metadata_to_snapshot(
                                &mut st.snapshot,
                                &mb,
                                preserve_custom,
                            );
                            album_title = st.snapshot.album_title.clone();
                            artist = st.snapshot.artist.clone();
                            st.snapshot.updated_at = now_ts();
                            sync_ram_cached_flags(&mut st.snapshot, &self.inner.cdda_server);
                            mid_snap_emit = Some(st.snapshot.clone());
                        }
                    }

                    if let Some(ref mid) = mid_snap_emit {
                        self.emit_status_changed(mid);
                    }
                }
            }
        }

        let session_for_first_try = if force {
            None
        } else {
            session_cover.as_deref()
        };

        let mut resolved = resolve_optical_disc_cover_with_aliases(
            &self.inner.artwork,
            &self.inner.db,
            &disc_id,
            &artist,
            &artist_aliases,
            &album_title,
            release_mbid.as_deref(),
            release_group_mbid.as_deref(),
            session_for_first_try,
            force,
        )
        .await?;

        if resolved.is_none() && force && session_cover.is_some() {
            let already_has_cover = self
                .lock_state()
                .ok()
                .and_then(|st| st.snapshot.cover_path.clone())
                .is_some_and(|p| Path::new(&p).is_file());
            if !already_has_cover {
                resolved = resolve_optical_disc_cover_with_aliases(
                    &self.inner.artwork,
                    &self.inner.db,
                    &disc_id,
                    &artist,
                    &artist_aliases,
                    &album_title,
                    release_mbid.as_deref(),
                    release_group_mbid.as_deref(),
                    session_cover.as_deref(),
                    false,
                )
                .await?;
            }
        }

        let mut record_to_persist: Option<CachedOpticalDiscRecord> = None;
        let final_snap = {
            let mut st = self.lock_state()?;
            if st.disc_gen == expected_gen && st.snapshot.disc_id.as_deref() == Some(&disc_id) {
                st.snapshot.cover_loading = false;
                if let Some((cp, ts)) = resolved {
                    st.snapshot.cover_path = Some(cp);
                    st.snapshot.cover_updated_at = ts;
                }
                st.snapshot.updated_at = now_ts();
                sync_ram_cached_flags(&mut st.snapshot, &self.inner.cdda_server);

                let is_user = st.snapshot.metadata_source == "user";
                record_to_persist = Some(snapshot_to_cache_record(
                    &st.snapshot,
                    &disc_id,
                    st.active_release_mbid.clone(),
                    is_user,
                ));
            }
            st.snapshot.clone()
        };

        if let Some(record) = record_to_persist {
            let db_save = self.inner.db.clone();
            let _ =
                tokio::task::spawn_blocking(move || db_save.upsert_optical_disc_cache(&record))
                    .await;
        }

        self.emit_status_changed(&final_snap);
        Ok(final_snap)
    }

    pub async fn set_cover_url(
        &self,
        disc_id: &str,
        image_url: &str,
    ) -> AppResult<OpticalDiscSnapshot> {
        let clean_disc_id = disc_id.trim();
        let clean_url = image_url.trim();
        if clean_disc_id.is_empty() {
            return Err(AppError::InvalidInput("光盘 DiscID 不能为空".to_string()));
        }
        if clean_url.is_empty() {
            return Err(AppError::InvalidInput("封面图片 URL 不能为空".to_string()));
        }

        let (cover_path, cover_updated_at) = set_optical_disc_cover_from_url(
            &self.inner.artwork,
            &self.inner.db,
            clean_disc_id,
            clean_url,
        )
        .await?;

        self.apply_updated_cover_to_live_snapshot(clean_disc_id, cover_path, cover_updated_at)
    }

    pub async fn set_cover_file(
        &self,
        disc_id: &str,
        source_file_path: &str,
    ) -> AppResult<OpticalDiscSnapshot> {
        let clean_disc_id = disc_id.trim().to_string();
        let clean_file = source_file_path.trim().to_string();
        if clean_disc_id.is_empty() {
            return Err(AppError::InvalidInput("光盘 DiscID 不能为空".to_string()));
        }
        if clean_file.is_empty() {
            return Err(AppError::InvalidInput("本地封面路径不能为空".to_string()));
        }

        let db = self.inner.db.clone();
        let id_for_task = clean_disc_id.clone();
        let (cover_path, cover_updated_at) = tokio::task::spawn_blocking(move || {
            set_optical_disc_cover_from_file(&db, &id_for_task, Path::new(&clean_file))
        })
        .await
        .map_err(|e| AppError::Internal(format!("写入本地光盘封面线程异常: {e}")))??;

        self.apply_updated_cover_to_live_snapshot(&clean_disc_id, cover_path, cover_updated_at)
    }

    pub async fn start_rip(
        &self,
        req: OpticalRipRequest,
        scanner: &LibraryScanner,
    ) -> AppResult<OpticalRipResult> {
        if self
            .inner
            .ripping
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return Err(AppError::InvalidInput(
                "当前已有正在进行的光盘无损抓轨任务".to_string(),
            ));
        }

        let _rip_guard = RipActiveGuard {
            service: self.clone(),
        };
        let _watcher_pause = self
            .inner
            .watcher_ctl
            .lock()
            .ok()
            .and_then(|g| g.as_ref().map(WatcherPauseController::pause));

        self.inner.rip_cancel.reset();

        let target_root_dir = self.resolve_rip_target_root_dir(req.target_root_dir.as_deref());

        let (job, ripping_snap) = {
            let mut st = self.lock_state()?;
            if !matches!(
                st.snapshot.state,
                OpticalMediaState::AudioCd | OpticalMediaState::DataDisc
            ) || st.snapshot.tracks.is_empty()
            {
                return Err(AppError::NotFound(
                    "当前光驱中未加载可抓轨的光盘".to_string(),
                ));
            }

            let disc_id = st
                .snapshot
                .disc_id
                .clone()
                .ok_or_else(|| AppError::NotFound("当前光盘缺少有效 DiscID".to_string()))?;

            let drive_letter = if let Some(ref raw_dl) = req
                .drive_letter
                .as_ref()
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
            {
                let ch = normalize_drive_letter(raw_dl)?;
                format!("{}:", ch.to_ascii_uppercase())
            } else {
                st.snapshot
                    .active_drive
                    .clone()
                    .ok_or_else(|| AppError::NotFound("未找到活动光驱盘符".to_string()))?
            };

            let is_cdda = st.snapshot.state == OpticalMediaState::AudioCd;
            let selected_tracks: Vec<&OpticalTrack> = match req.track_numbers.as_deref() {
                Some(nums) if !nums.is_empty() => {
                    let wanted: HashSet<u32> = nums.iter().copied().collect();
                    st.snapshot
                        .tracks
                        .iter()
                        .filter(|t| wanted.contains(&t.track_no))
                        .collect()
                }
                _ => st.snapshot.tracks.iter().collect(),
            };

            if selected_tracks.is_empty() {
                return Err(AppError::InvalidInput(
                    "未选择任何有效的抓轨曲目".to_string(),
                ));
            }

            let job_tracks: Vec<OpticalRipJobTrack> = selected_tracks
                .into_iter()
                .map(|tr| OpticalRipJobTrack {
                    track_no: tr.track_no,
                    disc_no: tr.disc_no,
                    title: tr.title.clone(),
                    artist: tr.artist.clone(),
                    isrc: tr.isrc.clone(),
                    is_cdda,
                    start_lba: tr.start_lba,
                    sector_count: tr.sector_count,
                    channels: tr.channels.max(1),
                    source_file_path: if is_cdda {
                        None
                    } else {
                        Some(tr.stream_url.clone())
                    },
                    format: tr.format.clone(),
                })
                .collect();

            st.snapshot.ripping = true;
            st.snapshot.updated_at = now_ts();
            let snap = st.snapshot.clone();

            let job = OpticalRipJob {
                disc_id,
                drive_letter,
                album_title: st.snapshot.album_title.clone(),
                artist: st.snapshot.artist.clone(),
                year: st.snapshot.year.clone(),
                cover_path: st.snapshot.cover_path.clone(),
                target_root_dir,
                secure_double_read: req.secure_double_read,
                tracks: job_tracks,
            };

            (job, snap)
        };

        self.emit_status_changed(&ripping_snap);

        let tracks_total = job.tracks.len() as u32;
        let job_disc_id = job.disc_id.clone();
        let cancel_token = self.inner.rip_cancel.clone();
        let service_for_prog = self.clone();
        let last_event: Arc<Mutex<Option<OpticalRipProgressEvent>>> = Arc::new(Mutex::new(None));
        let last_event_for_cb = Arc::clone(&last_event);

        let rip_outcome = tokio::task::spawn_blocking(move || {
            execute_optical_rip_blocking(job, &cancel_token, move |ev| {
                if let Ok(mut slot) = last_event_for_cb.lock() {
                    *slot = Some(ev.clone());
                }
                service_for_prog.emit_rip_progress(&ev);
            })
        })
        .await
        .map_err(|e| AppError::Internal(format!("光盘无损抓轨工作线程异常: {e}")))?;

        let mut res = match rip_outcome {
            Ok(r) => r,
            Err(err) => {
                let prev = last_event.lock().ok().and_then(|mut g| g.take());
                if prev.as_ref().map(|ev| ev.running).unwrap_or(true) {
                    self.emit_rip_progress(&OpticalRipProgressEvent {
                        running: false,
                        disc_id: job_disc_id,
                        current_track_no: prev.as_ref().map(|e| e.current_track_no).unwrap_or(0),
                        current_track_title: String::new(),
                        tracks_done: prev.as_ref().map(|e| e.tracks_done).unwrap_or(0),
                        tracks_total,
                        progress: prev.as_ref().map(|e| e.progress).unwrap_or(0.0),
                        speed_multiplier: 0.0,
                        verified_sectors: prev.as_ref().map(|e| e.verified_sectors).unwrap_or(0),
                        retried_sectors: prev.as_ref().map(|e| e.retried_sectors).unwrap_or(0),
                        cancelled: self.inner.rip_cancel.is_cancelled(),
                        message: format!("抓轨中止: {err}"),
                    });
                }
                return Err(err);
            }
        };

        // Ensure UI always receives a terminal `running: false` event if the ripper finished while last event had `running: true`.
        if let Ok(mut slot) = last_event.lock() {
            if slot.as_ref().map(|ev| ev.running).unwrap_or(true) {
                let prev = slot.take();
                self.emit_rip_progress(&OpticalRipProgressEvent {
                    running: false,
                    disc_id: res.disc_id.clone(),
                    current_track_no: prev
                        .as_ref()
                        .map(|e| e.current_track_no)
                        .unwrap_or(tracks_total),
                    current_track_title: String::new(),
                    tracks_done: res.tracks_ripped,
                    tracks_total,
                    progress: if res.cancelled {
                        prev.as_ref().map(|e| e.progress).unwrap_or(0.0)
                    } else {
                        100.0
                    },
                    speed_multiplier: 0.0,
                    verified_sectors: prev.as_ref().map(|e| e.verified_sectors).unwrap_or(0),
                    retried_sectors: res.retried_sectors,
                    cancelled: res.cancelled,
                    message: res.message.clone(),
                });
            }
        }

        // Auto-import ripped album folder into the local Hi-Res music library.
        if !res.cancelled && res.tracks_ripped > 0 && !res.output_dir.trim().is_empty() {
            let scanner_cloned = scanner.clone();
            let out_dir = PathBuf::from(res.output_dir.trim());
            match tokio::task::spawn_blocking(move || scanner_cloned.scan_album_folder(&out_dir))
                .await
            {
                Ok(Ok(albums)) => {
                    if res.imported_album_id.is_none() {
                        res.imported_album_id = albums.first().map(|a| a.id.clone());
                    }
                    self.emit_library_auto_refreshed();
                }
                Ok(Err(err)) => {
                    warn!(
                        "Optical rip auto-import scan failed for '{}': {err}",
                        res.output_dir
                    );
                    self.emit_library_auto_refreshed();
                }
                Err(err) => {
                    warn!("Optical rip auto-import join error: {err}");
                }
            }
        }

        let _ = req.sync_to_dap;
        Ok(res)
    }

    pub fn cancel_rip(&self) -> bool {
        let was_ripping = self.is_ripping();
        self.inner.rip_cancel.cancel();
        was_ripping
    }

    // ========================================================================
    // Internal Hardware Probe, TOC/Data Inspection & Async Enrichment
    // ========================================================================

    fn lock_state(&self) -> AppResult<std::sync::MutexGuard<'_, OpticalRuntimeState>> {
        self.inner
            .state
            .lock()
            .map_err(|_| AppError::Internal("OpticalService state mutex poisoned".to_string()))
    }

    fn current_live_snapshot(&self) -> AppResult<OpticalDiscSnapshot> {
        let mut st = self.lock_state()?;
        st.snapshot.ripping = self.is_ripping();
        sync_ram_cached_flags(&mut st.snapshot, &self.inner.cdda_server);
        Ok(st.snapshot.clone())
    }

    fn apply_updated_cover_to_live_snapshot(
        &self,
        disc_id: &str,
        cover_path: String,
        cover_updated_at: i64,
    ) -> AppResult<OpticalDiscSnapshot> {
        let (snap, matched) = {
            let mut st = self.lock_state()?;
            let is_live = st.snapshot.disc_id.as_deref() == Some(disc_id);
            if is_live {
                st.snapshot.cover_path = Some(cover_path);
                st.snapshot.cover_updated_at = cover_updated_at;
                st.snapshot.cover_loading = false;
                st.snapshot.updated_at = now_ts();
                sync_ram_cached_flags(&mut st.snapshot, &self.inner.cdda_server);
            }
            (st.snapshot.clone(), is_live)
        };
        if matched {
            self.emit_status_changed(&snap);
        }
        Ok(snap)
    }

    async fn resolve_target_drive_letter(&self, explicit: Option<&str>) -> AppResult<String> {
        if let Some(raw) = explicit.map(str::trim).filter(|s| !s.is_empty()) {
            let ch = normalize_drive_letter(raw)?;
            return Ok(format!("{}:", ch.to_ascii_uppercase()));
        }

        if let Ok(st) = self.lock_state() {
            if let Some(ref active) = st.snapshot.active_drive {
                if !active.trim().is_empty() {
                    return Ok(active.clone());
                }
            }
            if let Some(ref pref) = st.preferred_drive {
                if !pref.trim().is_empty() {
                    return Ok(pref.clone());
                }
            }
        }

        let first = tokio::task::spawn_blocking(|| {
            enumerate_optical_drives()
                .into_iter()
                .next()
                .map(|d| d.drive_letter)
        })
        .await
        .map_err(|e| AppError::Internal(format!("光驱枚举任务异常: {e}")))?;

        first.ok_or_else(|| AppError::NotFound("当前未检测到任何外置或内置光驱".to_string()))
    }

    fn resolve_rip_target_root_dir(&self, explicit: Option<&str>) -> PathBuf {
        if let Some(dir) = explicit.map(str::trim).filter(|s| !s.is_empty()) {
            return PathBuf::from(dir);
        }
        if let Ok(settings) = self.inner.db.get_settings() {
            let trimmed = settings.default_download_dir.trim();
            if !trimmed.is_empty() {
                return PathBuf::from(trimmed);
            }
        }
        PathBuf::from(AppSettings::default().default_download_dir)
    }

    fn emit_status_changed(&self, snapshot: &OpticalDiscSnapshot) {
        if let Ok(guard) = self.inner.app_handle.lock() {
            if let Some(app) = guard.as_ref() {
                let _ = app.emit(OPTICAL_STATUS_CHANGED_EVENT, snapshot);
            }
        }
    }

    fn emit_rip_progress(&self, event: &OpticalRipProgressEvent) {
        if let Ok(guard) = self.inner.app_handle.lock() {
            if let Some(app) = guard.as_ref() {
                let _ = app.emit(OPTICAL_RIP_PROGRESS_EVENT, event);
            }
        }
    }

    fn emit_library_auto_refreshed(&self) {
        if let Ok(guard) = self.inner.app_handle.lock() {
            if let Some(app) = guard.as_ref() {
                let _ = app.emit(LIBRARY_AUTO_REFRESHED_EVENT, ());
            }
        }
    }

    async fn probe_and_reconcile(&self, force_reprobe: bool) -> AppResult<OpticalDiscSnapshot> {
        let _probe_guard = self.inner.probe_mutex.lock().await;

        // Re-check ripping or active CD-DA sector sweeping after acquiring `probe_mutex`:
        // NEVER send ATAPI `CHECK_VERIFY2` / `CreateFileW` to the USB optical drive while it is
        // actively reading audio sectors into the Memory-Play RAM buffer!
        if self.is_ripping() {
            return self.current_live_snapshot();
        }
        if !force_reprobe && self.inner.cdda_server.is_drive_io_active() {
            let mut emit_snap: Option<OpticalDiscSnapshot> = None;
            let current = {
                let mut st = self.lock_state()?;
                if matches!(
                    st.snapshot.state,
                    OpticalMediaState::AudioCd | OpticalMediaState::DataDisc
                ) {
                    if sync_ram_cached_flags(&mut st.snapshot, &self.inner.cdda_server) {
                        st.snapshot.updated_at = now_ts();
                        emit_snap = Some(st.snapshot.clone());
                    }
                    Some(st.snapshot.clone())
                } else {
                    None
                }
            };
            if let Some(snap) = current {
                if let Some(ref changed_snap) = emit_snap {
                    self.emit_status_changed(changed_snap);
                }
                return Ok(snap);
            }
        }

        let probed: Vec<(RawOpticalDrive, MediaVerifyStatus)> = tokio::task::spawn_blocking(|| {
            let drives = enumerate_optical_drives();
            drives
                .into_iter()
                .map(|d| {
                    let verify = check_media_verify(&d.drive_letter);
                    (d, verify)
                })
                .collect()
        })
        .await
        .map_err(|e| AppError::Internal(format!("光驱状态探测线程异常: {e}")))?;

        let drives_info: Vec<OpticalDriveInfo> = probed
            .iter()
            .map(|(raw, verify)| raw_to_drive_info(raw, verify.media_present))
            .collect();

        // Case 1: Zero optical drives connected.
        if probed.is_empty() {
            let mut emit_snap: Option<OpticalDiscSnapshot> = None;
            let current = {
                let mut st = self.lock_state()?;
                let changed = st.snapshot.state != OpticalMediaState::NoDrive
                    || !st.snapshot.drives.is_empty()
                    || st.snapshot.active_drive.is_some()
                    || st.snapshot.updated_at == 0
                    || force_reprobe;
                if changed {
                    self.inner.cdda_server.clear_disc();
                    st.disc_gen = st.disc_gen.wrapping_add(1);
                    st.inspected_drive_sig = None;
                    st.active_toc = None;
                    st.active_release_mbid = None;
                    st.active_release_group_mbid = None;
                    st.active_session_cover = None;
                    st.snapshot = OpticalDiscSnapshot {
                        state: OpticalMediaState::NoDrive,
                        drives: Vec::new(),
                        active_drive: None,
                        ripping: self.is_ripping(),
                        updated_at: now_ts(),
                        ..Default::default()
                    };
                    emit_snap = Some(st.snapshot.clone());
                }
                st.snapshot.clone()
            };

            if let Some(ref snap) = emit_snap {
                self.emit_status_changed(snap);
            }
            return Ok(current);
        }

        // Case 2: Select active drive among connected drives.
        let (chosen_idx, prev_drives_differ, already_inspected, prev_state, prev_updated_at) = {
            let st = self.lock_state()?;
            let idx = choose_active_drive_index(
                &probed,
                st.preferred_drive.as_deref(),
                st.snapshot.active_drive.as_deref(),
            );
            let chosen_letter = &probed[idx].0.drive_letter;
            let chosen_verify = probed[idx].1;
            let drives_differ = !drive_lists_equal(&st.snapshot.drives, &drives_info);
            let same_sig = st.inspected_drive_sig.as_ref().is_some_and(|(dl, cc)| {
                dl.eq_ignore_ascii_case(chosen_letter) && *cc == chosen_verify.change_count
            });
            (
                idx,
                drives_differ,
                same_sig,
                st.snapshot.state,
                st.snapshot.updated_at,
            )
        };

        let (active_raw, active_verify) = probed[chosen_idx].clone();
        let active_letter = active_raw.drive_letter.clone();

        // Case 2A: Active optical drive has NO disc inserted (disc removed or tray empty).
        if !active_verify.media_present {
            let mut emit_snap: Option<OpticalDiscSnapshot> = None;
            let current = {
                let mut st = self.lock_state()?;
                let active_changed = st
                    .snapshot
                    .active_drive
                    .as_deref()
                    .map(|a| !a.eq_ignore_ascii_case(&active_letter))
                    .unwrap_or(true);
                let state_changed = st.snapshot.state != OpticalMediaState::Empty;

                if state_changed
                    || active_changed
                    || prev_drives_differ
                    || prev_updated_at == 0
                    || force_reprobe
                {
                    if state_changed || active_changed || st.inspected_drive_sig.is_some() {
                        self.inner.cdda_server.clear_disc();
                    }
                    st.disc_gen = st.disc_gen.wrapping_add(1);
                    st.inspected_drive_sig = None;
                    st.active_toc = None;
                    st.active_release_mbid = None;
                    st.active_release_group_mbid = None;
                    st.active_session_cover = None;
                    st.snapshot = OpticalDiscSnapshot {
                        state: OpticalMediaState::Empty,
                        drives: drives_info,
                        active_drive: Some(active_letter),
                        ripping: self.is_ripping(),
                        updated_at: now_ts(),
                        ..Default::default()
                    };
                    emit_snap = Some(st.snapshot.clone());
                }
                st.snapshot.clone()
            };

            if let Some(ref snap) = emit_snap {
                self.emit_status_changed(snap);
            }
            return Ok(current);
        }

        // Case 2B: Media present and `(drive_letter, change_count)` already inspected — zero hardware TOC spin-up!
        if !force_reprobe
            && already_inspected
            && matches!(
                prev_state,
                OpticalMediaState::AudioCd | OpticalMediaState::DataDisc | OpticalMediaState::Error
            )
        {
            let mut emit_snap: Option<OpticalDiscSnapshot> = None;
            let current = {
                let mut st = self.lock_state()?;
                let ram_changed =
                    sync_ram_cached_flags(&mut st.snapshot, &self.inner.cdda_server);
                let ripping_now = self.is_ripping();
                let rip_changed = st.snapshot.ripping != ripping_now;
                st.snapshot.ripping = ripping_now;
                if prev_drives_differ {
                    st.snapshot.drives = drives_info;
                }
                if prev_drives_differ || ram_changed || rip_changed {
                    st.snapshot.updated_at = now_ts();
                    emit_snap = Some(st.snapshot.clone());
                }
                st.snapshot.clone()
            };

            if let Some(ref snap) = emit_snap {
                self.emit_status_changed(snap);
            }
            return Ok(current);
        }

        // Case 2C: Disc inserted / swapped / forced reprobe -> emit `Loading` immediately and inspect!
        self.inspect_inserted_disc(active_raw, active_verify, drives_info, force_reprobe)
            .await
    }

    async fn inspect_inserted_disc(
        &self,
        active_raw: RawOpticalDrive,
        active_verify: MediaVerifyStatus,
        drives_info: Vec<OpticalDriveInfo>,
        force_reprobe: bool,
    ) -> AppResult<OpticalDiscSnapshot> {
        self.inner.cdda_server.clear_disc();

        let active_letter = active_raw.drive_letter.clone();
        let root_path = active_raw.root_path.clone();

        let (expected_gen, loading_snap) = {
            let mut st = self.lock_state()?;
            st.disc_gen = st.disc_gen.wrapping_add(1);
            let gen_id = st.disc_gen;
            st.inspected_drive_sig = Some((active_letter.clone(), active_verify.change_count));
            st.active_toc = None;
            st.active_release_mbid = None;
            st.active_release_group_mbid = None;
            st.active_artist_aliases.clear();
            st.active_session_cover = None;

            let snap = OpticalDiscSnapshot {
                state: OpticalMediaState::Loading,
                drives: drives_info.clone(),
                active_drive: Some(active_letter.clone()),
                ripping: self.is_ripping(),
                updated_at: now_ts(),
                ..Default::default()
            };
            st.snapshot = snap.clone();
            (gen_id, snap)
        };

        self.emit_status_changed(&loading_snap);

        let letter_for_toc = active_letter.clone();
        let toc_res = tokio::task::spawn_blocking(move || read_cdrom_toc(&letter_for_toc))
            .await
            .map_err(|e| AppError::Internal(format!("读取光盘 TOC 线程异常: {e}")))?;

        if let Ok(toc) = toc_res {
            if toc.has_audio_tracks {
                return self
                    .finish_audio_cd_inspection(
                        expected_gen,
                        active_letter,
                        root_path,
                        drives_info,
                        toc,
                        force_reprobe,
                    )
                    .await;
            }
        }

        // Fallback / Data Optical Disc (`DVD-R / BD-R / Data CD` or TOC without Red Book audio tracks).
        self.finish_data_disc_inspection(expected_gen, active_letter, root_path, drives_info)
            .await
    }

    async fn finish_audio_cd_inspection(
        &self,
        expected_gen: u64,
        active_letter: String,
        root_path: String,
        drives_info: Vec<OpticalDriveInfo>,
        toc: RawCdToc,
        force_reprobe: bool,
    ) -> AppResult<OpticalDiscSnapshot> {
        let db = self.inner.db.clone();
        let cdda_server = self.inner.cdda_server.clone();
        let letter_for_block = active_letter.clone();
        let root_for_block = root_path.clone();
        let toc_for_block = toc.clone();

        let prepared = tokio::task::spawn_blocking(move || -> AppResult<_> {
            let disc_id = compute_musicbrainz_disc_id(&toc_for_block)?;
            let freedb_id = compute_freedb_disc_id(&toc_for_block);
            let cached_opt = db.get_optical_disc_cache(&disc_id).ok().flatten();
            let cdtext_opt = read_cd_text(&letter_for_block);

            let has_cd_text = cdtext_opt.as_ref().is_some_and(|ct| {
                ct.album_title
                    .as_deref()
                    .is_some_and(|s| !s.trim().is_empty())
                    || ct
                        .album_artist
                        .as_deref()
                        .is_some_and(|s| !s.trim().is_empty())
                    || !ct.track_titles.is_empty()
                    || !ct.track_artists.is_empty()
            });

            let base_meta = merge_toc_and_cdtext(&toc_for_block, cdtext_opt.as_ref());
            cdda_server.register_disc_tracks(&disc_id, &letter_for_block, &toc_for_block.tracks);

            let (session_cover, booklet_images) = if toc_for_block.has_data_tracks {
                let (primary, booklets) = find_disc_session_artwork(Path::new(&root_for_block));
                let booklet_paths = booklets
                    .into_iter()
                    .map(|p| p.to_string_lossy().into_owned())
                    .collect::<Vec<_>>();
                (primary, booklet_paths)
            } else {
                (None, Vec::new())
            };

            Ok((
                disc_id,
                freedb_id,
                cached_opt,
                cdtext_opt,
                has_cd_text,
                base_meta,
                session_cover,
                booklet_images,
            ))
        })
        .await
        .map_err(|e| AppError::Internal(format!("解析音频 CD 元数据线程异常: {e}")))??;

        let (
            disc_id,
            freedb_id,
            cached_opt,
            cdtext_opt,
            has_cd_text,
            base_meta,
            session_cover,
            booklet_images,
        ) = prepared;

        let now = now_ts();
        let use_cached_meta = cached_opt.as_ref().is_some_and(|c| {
            c.user_edited
                || c.metadata_source == "musicbrainz"
                || (!is_generic_cd_title(&c.title) && is_generic_cd_title(&base_meta.album_title))
        });

        let (
            album_title,
            artist,
            year,
            label,
            catalog_no,
            release_mbid,
            metadata_source,
            user_edited,
        ) = if let Some(c) = cached_opt.as_ref().filter(|_| use_cached_meta) {
            let src = if c.user_edited {
                "user".to_string()
            } else if c.metadata_source.trim().is_empty() {
                "cache".to_string()
            } else {
                c.metadata_source.clone()
            };
            (
                if c.title.trim().is_empty() {
                    base_meta.album_title.clone()
                } else {
                    c.title.clone()
                },
                if c.artist.trim().is_empty() {
                    fallback_artist(&base_meta.artist)
                } else {
                    c.artist.clone()
                },
                c.year.clone().or_else(|| base_meta.year.clone()),
                c.label.clone().or_else(|| base_meta.label.clone()),
                c.catalog_no
                    .clone()
                    .or_else(|| base_meta.catalog_no.clone()),
                c.release_mbid
                    .clone()
                    .or_else(|| base_meta.release_mbid.clone()),
                src,
                c.user_edited,
            )
        } else {
            (
                if base_meta.album_title.trim().is_empty() {
                    "Audio CD".to_string()
                } else {
                    base_meta.album_title.clone()
                },
                fallback_artist(&base_meta.artist),
                base_meta.year.clone(),
                base_meta.label.clone(),
                base_meta.catalog_no.clone(),
                base_meta.release_mbid.clone(),
                base_meta.metadata_source.clone(),
                false,
            )
        };

        let cached_track_map: HashMap<u32, &CachedOpticalTrackMeta> = cached_opt
            .as_ref()
            .filter(|_| use_cached_meta)
            .map(|c| c.tracks.iter().map(|t| (t.track_no, t)).collect())
            .unwrap_or_default();
        let base_track_map: HashMap<u8, &self::metadata::ResolvedDiscTrackMeta> =
            base_meta.tracks.iter().map(|t| (t.track_no, t)).collect();

        let mut tracks = Vec::new();
        let mut total_bytes: u64 = 0;
        let mut total_duration_secs: f64 = 0.0;

        for raw_track in toc.tracks.iter().filter(|t| t.is_audio) {
            let track_no = u32::from(raw_track.track_no);
            let base_tr = base_track_map.get(&raw_track.track_no);
            let cached_tr = cached_track_map.get(&track_no);

            let title = cached_tr
                .map(|t| t.title.trim())
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .or_else(|| {
                    base_tr
                        .map(|t| t.title.trim())
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                })
                .unwrap_or_else(|| format!("Track {track_no:02}"));

            let track_artist = cached_tr
                .map(|t| t.artist.trim())
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .or_else(|| {
                    base_tr
                        .map(|t| t.artist.trim())
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                })
                .unwrap_or_else(|| artist.clone());

            let isrc = cached_tr
                .and_then(|t| t.isrc.clone())
                .or_else(|| base_tr.and_then(|t| t.isrc.clone()));

            let channels = if raw_track.channels == 0 {
                2
            } else {
                raw_track.channels
            };
            let bitrate_kbps = (44_100u32 * 16 * u32::from(channels)) / 1000;
            let duration_secs = (raw_track.sector_count as f64) / (CDDA_FRAMES_PER_SEC as f64);
            total_duration_secs += duration_secs;
            total_bytes = total_bytes
                .saturating_add((raw_track.sector_count as u64) * (CDDA_SECTOR_BYTES as u64));

            tracks.push(OpticalTrack {
                id: format!("optical::{disc_id}::{track_no:02}"),
                disc_id: disc_id.clone(),
                track_no,
                disc_no: 1,
                title,
                artist: track_artist,
                isrc,
                start_lba: raw_track.start_lba,
                sector_count: raw_track.sector_count,
                start_secs: 0.0,
                end_secs: None,
                duration_secs,
                format: "CD-DA".to_string(),
                sample_rate: 44_100,
                bit_depth: 16,
                channels,
                bitrate_kbps,
                stream_url: self
                    .inner
                    .cdda_server
                    .track_stream_url(&disc_id, raw_track.track_no),
                cue_path: None,
                ram_cached: self
                    .inner
                    .cdda_server
                    .is_track_cached_in_ram(&disc_id, raw_track.track_no),
            });
        }

        let (cover_path, cover_updated_at) = if let Some((cp, ts)) = cached_opt
            .as_ref()
            .and_then(|c| c.cover_path.as_ref().map(|p| (p, c.cover_updated_at)))
            .filter(|(p, _)| Path::new(p.as_str()).is_file())
        {
            (Some(cp.clone()), ts.max(1))
        } else if let Some(ref sc) = session_cover.as_ref().filter(|p| p.is_file()) {
            (Some(sc.to_string_lossy().into_owned()), now)
        } else {
            (None, 0)
        };

        let need_mb_query = !user_edited
            && (force_reprobe
                || cached_opt
                    .as_ref()
                    .map(|c| {
                        (c.metadata_source != "musicbrainz" && c.metadata_source != "gnudb")
                            || is_generic_cd_title(&c.title)
                            || cached_tracks_have_placeholders(&c.tracks)
                    })
                    .unwrap_or(true));
        let need_cover_query = cover_path.is_none() || session_cover.is_some();
        let cover_loading = cover_path.is_none();

        let disc_kind = Some(if toc.has_data_tracks {
            "Enhanced CD".to_string()
        } else {
            "Red Book Audio CD".to_string()
        });

        let immediate_snap = OpticalDiscSnapshot {
            state: OpticalMediaState::AudioCd,
            drives: drives_info,
            active_drive: Some(active_letter),
            disc_id: Some(disc_id.clone()),
            freedb_id: Some(freedb_id),
            disc_kind,
            album_title: album_title.clone(),
            artist: artist.clone(),
            year: year.clone(),
            label: label.clone(),
            catalog_no: catalog_no.clone(),
            format_badge: CDDA_FORMAT_BADGE.to_string(),
            sample_rate: 44_100,
            bit_depth: 16,
            track_count: tracks.len() as u32,
            total_duration_secs,
            total_bytes,
            has_cd_text,
            metadata_source: metadata_source.clone(),
            cover_path: cover_path.clone(),
            cover_updated_at,
            cover_loading,
            booklet_images,
            tracks,
            ripping: self.is_ripping(),
            error_message: None,
            updated_at: now,
        };

        {
            let mut st = self.lock_state()?;
            if st.disc_gen != expected_gen {
                return Ok(st.snapshot.clone());
            }
            st.active_toc = Some(toc.clone());
            st.active_cdtext = cdtext_opt.clone();
            st.active_release_mbid = release_mbid.clone();
            st.active_release_group_mbid = base_meta.release_group_mbid.clone();
            st.active_session_cover = session_cover.clone();
            st.snapshot = immediate_snap.clone();
        }

        // Emit immediate `< 400ms` AudioCd snapshot so tracklist renders right away!
        self.emit_status_changed(&immediate_snap);

        // Persist baseline offline cache entry if none existed yet.
        if cached_opt.is_none() {
            let baseline_record = snapshot_to_cache_record(
                &immediate_snap,
                &disc_id,
                release_mbid.clone(),
                false,
            );
            let db_for_init = self.inner.db.clone();
            let _ = tokio::task::spawn_blocking(move || {
                db_for_init.upsert_optical_disc_cache(&baseline_record)
            })
            .await;
        }

        // Spawn non-blocking MusicBrainz + 4-tier 1200x1200 cover enrichment!
        if need_mb_query || need_cover_query {
            let service = self.clone();
            let disc_id_bg = disc_id.clone();
            let toc_bg = toc;
            let cdtext_bg = cdtext_opt;
            let session_cover_bg = session_cover;
            let initial_release_mbid = release_mbid;
            let initial_rg_mbid = base_meta.release_group_mbid;

            spawn_async(async move {
                service
                    .enrich_audio_cd_async(
                        expected_gen,
                        disc_id_bg,
                        toc_bg,
                        cdtext_bg,
                        session_cover_bg,
                        need_mb_query,
                        initial_release_mbid,
                        initial_rg_mbid,
                    )
                    .await;
            });
        }

        Ok(immediate_snap)
    }

    #[allow(clippy::too_many_arguments)]
    async fn enrich_audio_cd_async(
        &self,
        expected_gen: u64,
        disc_id: String,
        toc: RawCdToc,
        cdtext_opt: Option<CdTextMetadata>,
        session_cover: Option<PathBuf>,
        run_mb_query: bool,
        mut release_mbid: Option<String>,
        mut release_group_mbid: Option<String>,
    ) {
        let mb_resolved = if run_mb_query {
            fetch_musicbrainz_disc_metadata_with_hint(
                &self.inner.http_client,
                &toc,
                cdtext_opt.as_ref(),
                release_mbid.as_deref(),
            )
            .await
        } else {
            None
        };

        // Re-check DB `user_edited` in case user edited metadata while MusicBrainz was in flight.
        let db_check = self.inner.db.clone();
        let id_check = disc_id.clone();
        let latest_cached = tokio::task::spawn_blocking(move || {
            db_check.get_optical_disc_cache(&id_check).ok().flatten()
        })
        .await
        .ok()
        .flatten();
        let user_edited_now = latest_cached.as_ref().is_some_and(|c| c.user_edited);

        let mut artist_aliases: Vec<String> = Vec::new();
        if let Some(ref mb) = mb_resolved {
            if mb.release_mbid.is_some() {
                release_mbid = mb.release_mbid.clone();
            }
            if mb.release_group_mbid.is_some() {
                release_group_mbid = mb.release_group_mbid.clone();
            }
            artist_aliases = mb.artist_aliases.clone();
        }

        let mut mid_emit: Option<OpticalDiscSnapshot> = None;
        let (album_for_cover, artist_for_cover) = {
            let Ok(mut st) = self.lock_state() else {
                return;
            };
            if st.disc_gen != expected_gen || st.snapshot.disc_id.as_deref() != Some(&disc_id) {
                return;
            }

            st.active_release_mbid = release_mbid.clone();
            st.active_release_group_mbid = release_group_mbid.clone();
            if !artist_aliases.is_empty() {
                st.active_artist_aliases = artist_aliases.clone();
            }

            if let Some(ref mb) = mb_resolved {
                let preserve_custom = user_edited_now || st.snapshot.metadata_source == "user";
                if !preserve_custom || snapshot_tracks_have_placeholders(&st.snapshot.tracks) {
                    apply_resolved_disc_metadata_to_snapshot(
                        &mut st.snapshot,
                        mb,
                        preserve_custom,
                    );
                    st.snapshot.updated_at = now_ts();
                    sync_ram_cached_flags(&mut st.snapshot, &self.inner.cdda_server);
                    mid_emit = Some(st.snapshot.clone());
                }
            }

            (st.snapshot.album_title.clone(), st.snapshot.artist.clone())
        };

        if let Some(ref snap) = mid_emit {
            self.emit_status_changed(snap);
        }

        let cover_res = resolve_optical_disc_cover_with_aliases(
            &self.inner.artwork,
            &self.inner.db,
            &disc_id,
            &artist_for_cover,
            &artist_aliases,
            &album_for_cover,
            release_mbid.as_deref(),
            release_group_mbid.as_deref(),
            session_cover.as_deref(),
            false,
        )
        .await;

        let mut record_to_persist: Option<CachedOpticalDiscRecord> = None;
        let mut final_emit: Option<OpticalDiscSnapshot> = None;

        if let Ok(mut st) = self.lock_state() {
            if st.disc_gen == expected_gen && st.snapshot.disc_id.as_deref() == Some(&disc_id) {
                st.snapshot.cover_loading = false;
                if let Ok(Some((cp, ts))) = cover_res {
                    st.snapshot.cover_path = Some(cp);
                    st.snapshot.cover_updated_at = ts;
                }
                st.snapshot.updated_at = now_ts();
                sync_ram_cached_flags(&mut st.snapshot, &self.inner.cdda_server);

                let is_user = user_edited_now || st.snapshot.metadata_source == "user";
                record_to_persist = Some(snapshot_to_cache_record(
                    &st.snapshot,
                    &disc_id,
                    st.active_release_mbid.clone(),
                    is_user,
                ));
                final_emit = Some(st.snapshot.clone());
            }
        }

        if let Some(record) = record_to_persist {
            let db_save = self.inner.db.clone();
            let _ =
                tokio::task::spawn_blocking(move || db_save.upsert_optical_disc_cache(&record))
                    .await;
        }

        if let Some(ref snap) = final_emit {
            self.emit_status_changed(snap);
        }
    }

    async fn finish_data_disc_inspection(
        &self,
        expected_gen: u64,
        active_letter: String,
        root_path: String,
        drives_info: Vec<OpticalDriveInfo>,
    ) -> AppResult<OpticalDiscSnapshot> {
        let db = self.inner.db.clone();
        let root_for_scan = root_path.clone();

        let scan_outcome = tokio::task::spawn_blocking(move || {
            let scan_res = scan_data_optical_disc(Path::new(&root_for_scan))?;
            let cached_opt = if !scan_res.disc_id.is_empty() {
                db.get_optical_disc_cache(&scan_res.disc_id).ok().flatten()
            } else {
                None
            };
            Ok::<_, AppError>((scan_res, cached_opt))
        })
        .await
        .map_err(|e| AppError::Internal(format!("扫描数据光盘线程异常: {e}")))?;

        let (scan_res, cached_opt) = match scan_outcome {
            Ok(pair) => pair,
            Err(err) => {
                let err_snap = OpticalDiscSnapshot {
                    state: OpticalMediaState::Error,
                    drives: drives_info,
                    active_drive: Some(active_letter),
                    ripping: self.is_ripping(),
                    error_message: Some(format!("读取光盘内容失败: {err}")),
                    updated_at: now_ts(),
                    ..Default::default()
                };
                if let Ok(mut st) = self.lock_state() {
                    if st.disc_gen == expected_gen {
                        st.snapshot = err_snap.clone();
                    } else {
                        return Ok(st.snapshot.clone());
                    }
                }
                self.emit_status_changed(&err_snap);
                return Ok(err_snap);
            }
        };

        if scan_res.tracks.is_empty() {
            let empty_data_snap = OpticalDiscSnapshot {
                state: OpticalMediaState::Error,
                drives: drives_info,
                active_drive: Some(active_letter),
                disc_kind: Some("数据光盘".to_string()),
                album_title: scan_res.album_title,
                ripping: self.is_ripping(),
                error_message: Some(
                    "该数据光盘中未检测到可播放的无损音频、CUE 分轨或 SACD 镜像文件".to_string(),
                ),
                updated_at: now_ts(),
                ..Default::default()
            };
            if let Ok(mut st) = self.lock_state() {
                if st.disc_gen == expected_gen {
                    st.snapshot = empty_data_snap.clone();
                } else {
                    return Ok(st.snapshot.clone());
                }
            }
            self.emit_status_changed(&empty_data_snap);
            return Ok(empty_data_snap);
        }

        let disc_id = scan_res.disc_id.clone();
        let now = now_ts();

        let (album_title, artist, year, label, catalog_no, metadata_source) =
            if let Some(c) = cached_opt.as_ref().filter(|c| c.user_edited) {
            (
                if c.title.trim().is_empty() {
                    scan_res.album_title.clone()
                } else {
                    c.title.clone()
                },
                if c.artist.trim().is_empty() {
                    fallback_artist(&scan_res.artist)
                } else {
                    c.artist.clone()
                },
                c.year.clone(),
                c.label.clone(),
                c.catalog_no.clone(),
                "user".to_string(),
            )
        } else {
            (
                if scan_res.album_title.trim().is_empty() {
                    "Hi-Res 数据光盘".to_string()
                } else {
                    scan_res.album_title.clone()
                },
                fallback_artist(&scan_res.artist),
                cached_opt.as_ref().and_then(|c| c.year.clone()),
                cached_opt.as_ref().and_then(|c| c.label.clone()),
                cached_opt.as_ref().and_then(|c| c.catalog_no.clone()),
                "tags".to_string(),
            )
        };

        let all_unique_nonzero = {
            let mut seen = HashSet::with_capacity(scan_res.tracks.len());
            scan_res
                .tracks
                .iter()
                .all(|t| t.track_no > 0 && seen.insert(t.track_no))
        };

        let cached_track_map: HashMap<u32, &CachedOpticalTrackMeta> = cached_opt
            .as_ref()
            .filter(|c| c.user_edited)
            .map(|c| c.tracks.iter().map(|t| (t.track_no, t)).collect())
            .unwrap_or_default();

        let mut tracks = Vec::with_capacity(scan_res.tracks.len());
        for (idx, dt) in scan_res.tracks.iter().enumerate() {
            let effective_no = if all_unique_nonzero {
                dt.track_no
            } else {
                (idx + 1) as u32
            };
            let cached_tr = cached_track_map.get(&effective_no);
            let title = cached_tr
                .map(|t| t.title.trim())
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| {
                    if dt.title.trim().is_empty() {
                        format!("Track {effective_no:02}")
                    } else {
                        dt.title.clone()
                    }
                });
            let tr_artist = cached_tr
                .map(|t| t.artist.trim())
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| {
                    if dt.artist.trim().is_empty() {
                        artist.clone()
                    } else {
                        dt.artist.clone()
                    }
                });

            tracks.push(OpticalTrack {
                id: format!("optical::{disc_id}::{effective_no:02}"),
                disc_id: disc_id.clone(),
                track_no: effective_no,
                disc_no: dt.disc_no.max(1),
                title,
                artist: tr_artist,
                isrc: cached_tr.and_then(|t| t.isrc.clone()),
                start_lba: 0,
                sector_count: 0,
                start_secs: dt.start_secs,
                end_secs: dt.end_secs,
                duration_secs: dt.duration_secs,
                format: dt.format.clone(),
                sample_rate: dt.sample_rate,
                bit_depth: dt.bit_depth,
                channels: dt.channels.max(1),
                bitrate_kbps: dt.bitrate_kbps,
                stream_url: dt.file_path.clone(),
                cue_path: dt.cue_path.clone(),
                ram_cached: false,
            });
        }

        let disc_session_cover_buf = scan_res
            .cover_path
            .as_deref()
            .filter(|p| Path::new(p).is_file())
            .map(PathBuf::from);

        let (cover_path, cover_updated_at) = if let Some((cp, ts)) = cached_opt
            .as_ref()
            .and_then(|c| c.cover_path.as_ref().map(|p| (p, c.cover_updated_at)))
            .filter(|(p, _)| Path::new(p.as_str()).is_file())
        {
            (Some(cp.clone()), ts.max(1))
        } else if let Some(ref sc) = disc_session_cover_buf {
            (Some(sc.to_string_lossy().into_owned()), now)
        } else {
            (None, 0)
        };

        let need_online_cover = cover_path.is_none();

        let data_snap = OpticalDiscSnapshot {
            state: OpticalMediaState::DataDisc,
            drives: drives_info,
            active_drive: Some(active_letter),
            disc_id: Some(disc_id.clone()),
            freedb_id: None,
            disc_kind: Some("Hi-Res 数据光盘".to_string()),
            album_title: album_title.clone(),
            artist: artist.clone(),
            year,
            label,
            catalog_no,
            format_badge: scan_res.format_badge,
            sample_rate: scan_res.sample_rate,
            bit_depth: scan_res.bit_depth,
            track_count: tracks.len() as u32,
            total_duration_secs: scan_res.total_duration_secs,
            total_bytes: scan_res.total_bytes,
            has_cd_text: false,
            metadata_source,
            cover_path: cover_path.clone(),
            cover_updated_at,
            cover_loading: need_online_cover,
            booklet_images: scan_res.booklet_images,
            tracks,
            ripping: self.is_ripping(),
            error_message: None,
            updated_at: now,
        };

        {
            let mut st = self.lock_state()?;
            if st.disc_gen != expected_gen {
                return Ok(st.snapshot.clone());
            }
            st.active_toc = None;
            st.active_release_mbid = None;
            st.active_release_group_mbid = None;
            st.active_session_cover = disc_session_cover_buf;
            st.snapshot = data_snap.clone();
        }

        self.emit_status_changed(&data_snap);

        if cached_opt.is_none() {
            let record = snapshot_to_cache_record(&data_snap, &disc_id, None, false);
            let db_save = self.inner.db.clone();
            let _ = tokio::task::spawn_blocking(move || db_save.upsert_optical_disc_cache(&record))
                .await;
        }

        if need_online_cover {
            let service = self.clone();
            let disc_id_bg = disc_id;
            let artist_bg = artist;
            let album_bg = album_title;
            spawn_async(async move {
                let res = resolve_optical_disc_cover(
                    &service.inner.artwork,
                    &service.inner.db,
                    &disc_id_bg,
                    &artist_bg,
                    &album_bg,
                    None,
                    None,
                    None,
                    false,
                )
                .await;

                let mut emit_snap: Option<OpticalDiscSnapshot> = None;
                if let Ok(mut st) = service.lock_state() {
                    if st.disc_gen == expected_gen
                        && st.snapshot.disc_id.as_deref() == Some(&disc_id_bg)
                    {
                        st.snapshot.cover_loading = false;
                        if let Ok(Some((cp, ts))) = res {
                            st.snapshot.cover_path = Some(cp);
                            st.snapshot.cover_updated_at = ts;
                        }
                        st.snapshot.updated_at = now_ts();
                        emit_snap = Some(st.snapshot.clone());
                    }
                }
                if let Some(ref snap) = emit_snap {
                    service.emit_status_changed(snap);
                }
            });
        }

        Ok(data_snap)
    }
}

// ============================================================================
// Pure Helper Functions
// ============================================================================

#[inline]
fn now_ts() -> i64 {
    Utc::now().timestamp()
}

fn spawn_async<F>(fut: F)
where
    F: Future<Output = ()> + Send + 'static,
{
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        handle.spawn(fut);
    } else {
        tauri::async_runtime::spawn(fut);
    }
}

fn clean_opt_str(val: Option<String>) -> Option<String> {
    val.map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

fn fallback_artist(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        "Unknown Artist".to_string()
    } else {
        trimmed.to_string()
    }
}

fn is_generic_cd_title(title: &str) -> bool {
    let lower = title.trim().to_ascii_lowercase();
    lower.is_empty()
        || lower == "audio cd"
        || lower == "unknown album"
        || lower == "unknown"
        || lower == "cd-da"
}

fn snapshot_tracks_have_placeholders(tracks: &[OpticalTrack]) -> bool {
    if tracks.is_empty() {
        return true;
    }
    let placeholder_count = tracks
        .iter()
        .filter(|t| is_placeholder_track_title(&t.title, t.track_no))
        .count();
    placeholder_count * 2 >= tracks.len()
}

fn cached_tracks_have_placeholders(tracks: &[CachedOpticalTrackMeta]) -> bool {
    if tracks.is_empty() {
        return true;
    }
    let placeholder_count = tracks
        .iter()
        .filter(|t| is_placeholder_track_title(&t.title, t.track_no))
        .count();
    placeholder_count * 2 >= tracks.len()
}

fn apply_resolved_disc_metadata_to_snapshot(
    snapshot: &mut OpticalDiscSnapshot,
    mb: &ResolvedDiscMetadata,
    preserve_custom: bool,
) {
    if !preserve_custom || is_generic_cd_title(&snapshot.album_title) {
        if !mb.album_title.trim().is_empty() && !is_generic_cd_title(&mb.album_title) {
            snapshot.album_title = mb.album_title.clone();
        }
    }
    if !preserve_custom
        || snapshot.artist.trim().is_empty()
        || snapshot.artist == "Unknown Artist"
    {
        if !mb.artist.trim().is_empty() && mb.artist != "Unknown Artist" {
            snapshot.artist = mb.artist.clone();
        }
    }
    if (!preserve_custom || snapshot.year.is_none()) && mb.year.is_some() {
        snapshot.year = mb.year.clone();
    }
    if (!preserve_custom || snapshot.label.is_none()) && mb.label.is_some() {
        snapshot.label = mb.label.clone();
    }
    if (!preserve_custom || snapshot.catalog_no.is_none()) && mb.catalog_no.is_some() {
        snapshot.catalog_no = mb.catalog_no.clone();
    }
    if !preserve_custom && !mb.metadata_source.trim().is_empty() {
        snapshot.metadata_source = mb.metadata_source.clone();
    }

    let mb_tracks: HashMap<u32, &self::metadata::ResolvedDiscTrackMeta> = mb
        .tracks
        .iter()
        .map(|t| (u32::from(t.track_no), t))
        .collect();
    let fallback_album_artist = snapshot.artist.clone();

    for tr in &mut snapshot.tracks {
        if let Some(mt) = mb_tracks.get(&tr.track_no) {
            let mt_title = mt.title.trim();
            if !mt_title.is_empty()
                && !is_placeholder_track_title(mt_title, tr.track_no)
                && (!preserve_custom || is_placeholder_track_title(&tr.title, tr.track_no))
            {
                tr.title = mt_title.to_string();
            }

            let mt_artist = mt.artist.trim();
            if !mt_artist.is_empty()
                && mt_artist != "Unknown Artist"
                && (!preserve_custom
                    || tr.artist.trim().is_empty()
                    || tr.artist == "Unknown Artist")
            {
                tr.artist = mt_artist.to_string();
            } else if tr.artist.trim().is_empty() || tr.artist == "Unknown Artist" {
                tr.artist = fallback_album_artist.clone();
            }

            if (tr.isrc.is_none() || !preserve_custom) && mt.isrc.is_some() {
                tr.isrc = mt.isrc.clone();
            }
        }
    }
}

fn has_drive_prefix_ci(path: &str, drive_root_prefix: &str) -> bool {
    let clean_path = path.trim().trim_start_matches(r"\\?\");
    if clean_path.len() < drive_root_prefix.len() {
        return false;
    }
    clean_path
        .get(..drive_root_prefix.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(drive_root_prefix))
}

fn raw_to_drive_info(raw: &RawOpticalDrive, media_present: bool) -> OpticalDriveInfo {
    OpticalDriveInfo {
        drive_letter: raw.drive_letter.clone(),
        friendly_name: raw.friendly_name.clone(),
        vendor: raw.vendor.clone(),
        product: raw.product.clone(),
        revision: raw.revision.clone(),
        media_present,
    }
}

fn drive_lists_equal(a: &[OpticalDriveInfo], b: &[OpticalDriveInfo]) -> bool {
    a.len() == b.len()
        && a.iter().zip(b.iter()).all(|(x, y)| {
            x.drive_letter == y.drive_letter
                && x.media_present == y.media_present
                && x.friendly_name == y.friendly_name
        })
}

fn choose_active_drive_index(
    probed: &[(RawOpticalDrive, MediaVerifyStatus)],
    preferred_drive: Option<&str>,
    current_active: Option<&str>,
) -> usize {
    if let Some(pref) = preferred_drive {
        if let Some(idx) = probed
            .iter()
            .position(|(d, _)| d.drive_letter.eq_ignore_ascii_case(pref))
        {
            return idx;
        }
    }

    if let Some(cur) = current_active {
        if let Some(idx) = probed
            .iter()
            .position(|(d, v)| d.drive_letter.eq_ignore_ascii_case(cur) && v.media_present)
        {
            return idx;
        }
    }

    if let Some(idx) = probed.iter().position(|(_, v)| v.media_present) {
        return idx;
    }

    if let Some(cur) = current_active {
        if let Some(idx) = probed
            .iter()
            .position(|(d, _)| d.drive_letter.eq_ignore_ascii_case(cur))
        {
            return idx;
        }
    }

    0
}

fn sync_ram_cached_flags(
    snapshot: &mut OpticalDiscSnapshot,
    cdda_server: &OpticalCddaLoopbackServer,
) -> bool {
    if snapshot.state != OpticalMediaState::AudioCd {
        return false;
    }
    let mut changed = false;
    for tr in &mut snapshot.tracks {
        if let Ok(no_u8) = u8::try_from(tr.track_no) {
            let cached = cdda_server.is_track_cached_in_ram(&tr.disc_id, no_u8);
            if tr.ram_cached != cached {
                tr.ram_cached = cached;
                changed = true;
            }
        }
    }
    changed
}

fn snapshot_to_cache_record(
    snapshot: &OpticalDiscSnapshot,
    disc_id: &str,
    release_mbid: Option<String>,
    user_edited: bool,
) -> CachedOpticalDiscRecord {
    CachedOpticalDiscRecord {
        disc_id: disc_id.to_string(),
        title: snapshot.album_title.clone(),
        artist: snapshot.artist.clone(),
        year: snapshot.year.clone(),
        label: snapshot.label.clone(),
        catalog_no: snapshot.catalog_no.clone(),
        release_mbid,
        metadata_source: snapshot.metadata_source.clone(),
        tracks: snapshot
            .tracks
            .iter()
            .map(|t| CachedOpticalTrackMeta {
                track_no: t.track_no,
                title: t.title.clone(),
                artist: t.artist.clone(),
                isrc: t.isrc.clone(),
            })
            .collect(),
        cover_path: snapshot.cover_path.clone(),
        cover_updated_at: snapshot.cover_updated_at,
        user_edited,
        updated_at: now_ts(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn optical_media_state_and_snapshot_serialize_camel_case() {
        assert_eq!(
            serde_json::to_value(OpticalMediaState::NoDrive).unwrap(),
            serde_json::json!("noDrive")
        );
        assert_eq!(
            serde_json::to_value(OpticalMediaState::Empty).unwrap(),
            serde_json::json!("empty")
        );
        assert_eq!(
            serde_json::to_value(OpticalMediaState::Loading).unwrap(),
            serde_json::json!("loading")
        );
        assert_eq!(
            serde_json::to_value(OpticalMediaState::AudioCd).unwrap(),
            serde_json::json!("audioCd")
        );
        assert_eq!(
            serde_json::to_value(OpticalMediaState::DataDisc).unwrap(),
            serde_json::json!("dataDisc")
        );
        assert_eq!(
            serde_json::to_value(OpticalMediaState::Error).unwrap(),
            serde_json::json!("error")
        );

        let snap = OpticalDiscSnapshot::default();
        let val = serde_json::to_value(&snap).unwrap();
        assert_eq!(val["state"], serde_json::json!("noDrive"));
        assert!(val.get("activeDrive").is_some());
        assert!(val.get("albumTitle").is_some());
        assert!(val.get("formatBadge").is_some());
        assert!(val.get("bookletImages").is_some());
        assert!(val.get("coverLoading").is_some());
    }

    #[test]
    fn optical_track_converts_cleanly_to_playable_local_track() {
        let track = OpticalTrack {
            id: "optical::disc123::01".to_string(),
            disc_id: "disc123".to_string(),
            track_no: 1,
            disc_no: 1,
            title: "Waltz for Debby".to_string(),
            artist: "Bill Evans Trio".to_string(),
            isrc: Some("USFI86100010".to_string()),
            start_lba: 0,
            sector_count: 18_750,
            start_secs: 0.0,
            end_secs: None,
            duration_secs: 250.0,
            format: "CD-DA".to_string(),
            sample_rate: 44_100,
            bit_depth: 16,
            channels: 2,
            bitrate_kbps: 1411,
            stream_url: "http://127.0.0.1:49152/optical/disc123/01.wav".to_string(),
            cue_path: None,
            ram_cached: true,
        };

        let local = track.to_playable_local_track(Some(r"C:\covers\disc123.jpg"));
        assert_eq!(local.id, "optical::disc123::01");
        assert_eq!(local.album_id, "optical::disc123");
        assert_eq!(local.disc_no, 1);
        assert_eq!(local.track_no, 1);
        assert_eq!(
            local.file_path,
            "http://127.0.0.1:49152/optical/disc123/01.wav"
        );
        assert_eq!(local.cue_path, None);
        assert!((local.duration_secs - 250.0).abs() < 1e-9);
        assert_eq!(local.sample_rate, 44_100);
        assert_eq!(local.bit_depth, 16);
        assert_eq!(local.channels, 2);
        assert_eq!(local.bitrate_kbps, 1411);
        assert!(!local.is_favorite);
        assert_eq!(
            local.cover_path.as_deref(),
            Some(r"C:\covers\disc123.jpg")
        );
    }

    #[tokio::test]
    async fn update_disc_meta_persists_user_edited_cache_and_updates_live_snapshot() {
        let db = Database::new_in_memory().unwrap();
        let artwork = ArtworkService::new(db.clone()).unwrap();
        let reader: self::cdda_stream::SectorReaderFn =
            Arc::new(|_drive, _lba, count| Ok(vec![0u8; (count as usize) * CDDA_SECTOR_BYTES]));
        let cdda = OpticalCddaLoopbackServer::start_with_reader(reader).unwrap();
        let svc = OpticalService::with_cdda_server(db.clone(), artwork, cdda).unwrap();

        {
            let mut st = svc.lock_state().unwrap();
            st.snapshot.state = OpticalMediaState::AudioCd;
            st.snapshot.disc_id = Some("disc-ut-01".to_string());
            st.snapshot.album_title = "Audio CD".to_string();
            st.snapshot.artist = "Unknown Artist".to_string();
            st.snapshot.tracks = vec![OpticalTrack {
                id: "optical::disc-ut-01::01".to_string(),
                disc_id: "disc-ut-01".to_string(),
                track_no: 1,
                disc_no: 1,
                title: "Track 01".to_string(),
                artist: "Unknown Artist".to_string(),
                isrc: None,
                start_lba: 0,
                sector_count: 75,
                start_secs: 0.0,
                end_secs: None,
                duration_secs: 1.0,
                format: "CD-DA".to_string(),
                sample_rate: 44_100,
                bit_depth: 16,
                channels: 2,
                bitrate_kbps: 1411,
                stream_url: "http://127.0.0.1:9/optical/disc-ut-01/01.wav".to_string(),
                cue_path: None,
                ram_cached: false,
            }];
            st.snapshot.track_count = 1;
        }

        let updated = svc
            .update_disc_meta(OpticalUpdateMetaRequest {
                disc_id: "disc-ut-01".to_string(),
                album_title: "Kind of Blue".to_string(),
                artist: "Miles Davis".to_string(),
                year: Some("1959".to_string()),
                label: Some("Columbia".to_string()),
                catalog_no: Some("CL 1355".to_string()),
                track_titles: Some(vec![(
                    1,
                    "So What".to_string(),
                    "Miles Davis Sextet".to_string(),
                )]),
            })
            .await
            .unwrap();

        assert_eq!(updated.album_title, "Kind of Blue");
        assert_eq!(updated.artist, "Miles Davis");
        assert_eq!(updated.metadata_source, "user");
        assert_eq!(updated.tracks[0].title, "So What");
        assert_eq!(updated.tracks[0].artist, "Miles Davis Sextet");

        let cached = db
            .get_optical_disc_cache("disc-ut-01")
            .unwrap()
            .expect("cached optical disc record");
        assert!(cached.user_edited);
        assert_eq!(cached.title, "Kind of Blue");
        assert_eq!(cached.tracks[0].title, "So What");

        let playable = svc.get_playable_tracks(Some(&[1])).unwrap();
        assert_eq!(playable.len(), 1);
        assert_eq!(playable[0].title, "So What");
        assert!(!svc.cancel_rip());
    }
}
