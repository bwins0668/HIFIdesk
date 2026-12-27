use serde::{Deserialize, Serialize};
use std::path::PathBuf;

pub use crate::artwork::{
    BatchCoverRematchRequest, BatchCoverRematchSummary, CoverRematchProgressEvent,
};
pub use crate::audio::ab_compare::AbxTrialRecord;
pub use crate::audio::batch_ops::{
    BatchDeleteSummary, BatchRenamePreviewItem, BatchRenameRequest, BatchRenameResult,
    DuplicateEditionGroup, DuplicateEditionMember,
};
pub use crate::audio::batch_purity::{
    BatchPurityItem, BatchPurityProgressEvent, BatchPurityReport,
};
pub use crate::audio::dac_caps::DacCapabilities;
pub use crate::audio::full_dedup::{
    DedupAlbumGroup, DedupAlbumMember, DedupCleanupPair, DedupCleanupRequest, DedupCleanupResult,
    DedupScanProgressEvent, DedupTrackGroup, DedupTrackMember, FullLibraryDedupReport,
};
pub use crate::audio::history::{AlbumPlayStat, LibraryPlayHistorySnapshot, TrackPlayStat};
pub use crate::audio::idle_release::{ClassifiedOutputFallback, OutputFallbackKind};
pub use crate::audio::media_assets::{
    AlbumBookletAssets, BookletImageItem, BookletPdfItem, LyricLine, RipLogItem, TrackMediaAssets,
};
pub use crate::audio::playlist_ops::PlaylistBatchResult;
pub use crate::audio::watcher::LibraryRootHealth;
pub use crate::dap::batch_ops::{DapBatchProgressEvent, DapBatchResult, DapBatchTagRequest};
pub use crate::optical::ripper::{OpticalRipProgressEvent, OpticalRipRequest, OpticalRipResult};
pub use crate::optical::{
    OpticalDiscSnapshot, OpticalDriveInfo, OpticalMediaState, OpticalTrack,
    OpticalUpdateMetaRequest,
};
pub use crate::pipeline::batch_manage::PipelineBatchResult;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SiteAuthStatus {
    pub logged_in: bool,
    pub phone_masked: Option<String>,
    pub checked_at: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CatalogSection {
    Home,
    Hires,
    Class,
    Chanpai,
    FreeAudition,
    Latest,
    Search,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FilterOption {
    pub label: String,
    pub param_name: String,
    pub param_value: String,
    pub active: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FilterGroup {
    pub title: String,
    pub options: Vec<FilterOption>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ArtistSummary {
    pub name: String,
    pub avatar_url: Option<String>,
    pub album_count: Option<u32>,
    pub bio: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AlbumCard {
    pub id: String,
    pub title: String,
    pub artist: String,
    pub cover_url: String,
    pub format_badge: String,
    pub is_hires: bool,
    pub is_vip_exclusive: bool,
    pub is_free: bool,
    pub update_date: Option<String>,
    pub detail_url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LatestDayGroup {
    pub date: String,
    pub summary: String,
    pub items: Vec<AlbumCard>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LabelCard {
    pub id: String,
    pub name: String,
    pub cover_url: String,
    pub description: String,
    pub url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogPage {
    pub section: CatalogSection,
    pub items: Vec<AlbumCard>,
    pub latest_groups: Vec<LatestDayGroup>,
    pub labels: Vec<LabelCard>,
    pub filter_groups: Vec<FilterGroup>,
    pub artist_summary: Option<ArtistSummary>,
    pub next_cursor_url: Option<String>,
    pub fetched_at: i64,
    pub from_cache: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuditionTrack {
    pub title: String,
    pub artist: String,
    pub url: String,
    pub cover_url: Option<String>,
    #[serde(default)]
    pub share_url: Option<String>,
    #[serde(default)]
    pub share_pwd: Option<String>,
    #[serde(default)]
    pub fs_id: Option<u64>,
    #[serde(default)]
    pub is_cloud_stream: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BaiduShareFileEntry {
    pub fs_id: u64,
    pub filename: String,
    pub path: String,
    pub size: u64,
    pub is_dir: bool,
    pub is_audio: bool,
    pub is_archive: bool,
    pub format_label: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BaiduSharePreview {
    pub share_url: String,
    pub share_id: String,
    pub uk: String,
    pub files: Vec<BaiduShareFileEntry>,
    pub audio_count: u32,
    pub archive_count: u32,
    pub total_bytes: u64,
    pub has_direct_audio: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CloudStreamQueueItem {
    pub fs_id: u64,
    pub title: String,
    pub artist: String,
    pub size: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CloudStreamPlayRequest {
    pub share_url: String,
    pub share_pwd: Option<String>,
    pub fs_id: u64,
    pub title: String,
    pub artist: String,
    pub album_title: String,
    pub cover_url: Option<String>,
    pub queue: Option<Vec<CloudStreamQueueItem>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DownloadLink {
    pub label: String,
    pub url: String,
    pub share_id: Option<String>,
    pub pwd: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AlbumDetail {
    pub id: String,
    pub title: String,
    pub artist: String,
    pub cover_url: String,
    pub format_spec: String,
    pub price_text: Option<String>,
    pub specs: Vec<(String, String)>,
    pub description_html: String,
    pub description_text: String,
    pub audition_tracks: Vec<AuditionTrack>,
    pub download_links: Vec<DownloadLink>,
    pub unzip_password: Option<String>,
    pub detail_url: String,
    #[serde(default)]
    pub tracklist: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BaiduConfig {
    pub app_key: String,
    pub has_secret_key: bool,
    pub app_dir_name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BaiduAuthStatus {
    pub configured: bool,
    pub oauth_connected: bool,
    pub web_session_ready: bool,
    pub user_name: Option<String>,
    pub vip_type: u8,
    pub total_bytes: u64,
    pub used_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BaiduOAuthStartResult {
    pub auth_url: String,
    pub redirect_uri: String,
    pub mode: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TaskStage {
    Queued,
    Parsing,
    Transferring,
    FetchingLink,
    Downloading,
    Verifying,
    Extracting,
    Importing,
    Cleaning,
    Completed,
    Paused,
    NeedPassword,
    NeedBaiduLogin,
    Failed,
}

impl TaskStage {
    pub fn as_str(&self) -> &'static str {
        match self {
            TaskStage::Queued => "Queued",
            TaskStage::Parsing => "Parsing",
            TaskStage::Transferring => "Transferring",
            TaskStage::FetchingLink => "FetchingLink",
            TaskStage::Downloading => "Downloading",
            TaskStage::Verifying => "Verifying",
            TaskStage::Extracting => "Extracting",
            TaskStage::Importing => "Importing",
            TaskStage::Cleaning => "Cleaning",
            TaskStage::Completed => "Completed",
            TaskStage::Paused => "Paused",
            TaskStage::NeedPassword => "NeedPassword",
            TaskStage::NeedBaiduLogin => "NeedBaiduLogin",
            TaskStage::Failed => "Failed",
        }
    }

    pub fn from_str_lossy(s: &str) -> Self {
        match s {
            "Queued" => TaskStage::Queued,
            "Parsing" => TaskStage::Parsing,
            "Transferring" => TaskStage::Transferring,
            "FetchingLink" => TaskStage::FetchingLink,
            "Downloading" => TaskStage::Downloading,
            "Verifying" => TaskStage::Verifying,
            "Extracting" => TaskStage::Extracting,
            "Importing" => TaskStage::Importing,
            "Cleaning" => TaskStage::Cleaning,
            "Completed" => TaskStage::Completed,
            "Paused" => TaskStage::Paused,
            "NeedPassword" => TaskStage::NeedPassword,
            "NeedBaiduLogin" => TaskStage::NeedBaiduLogin,
            _ => TaskStage::Failed,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DownloadTask {
    pub id: String,
    pub album_id: String,
    pub album_title: String,
    pub artist: String,
    pub cover_url: String,
    pub format_badge: String,
    pub share_url: String,
    pub share_pwd: Option<String>,
    pub unzip_password: Option<String>,
    pub target_dir: String,
    pub output_dir: Option<String>,
    pub stage: TaskStage,
    pub progress: f64,
    pub speed_bytes_per_sec: u64,
    pub downloaded_bytes: u64,
    pub total_bytes: u64,
    pub eta_seconds: Option<u64>,
    pub message: String,
    pub error_detail: Option<String>,
    pub cloud_temp_path: Option<String>,
    pub local_archive_paths: Vec<String>,
    #[serde(default)]
    pub selected_fs_ids: Option<Vec<u64>>,
    #[serde(default)]
    pub selected_track_names: Option<Vec<String>>,
    #[serde(default)]
    pub sync_to_dap: bool,
    #[serde(default)]
    pub dap_synced: bool,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EnqueueTaskRequest {
    pub album_id: String,
    pub album_title: String,
    pub artist: String,
    pub cover_url: String,
    pub format_badge: String,
    pub share_url: String,
    pub share_pwd: Option<String>,
    pub unzip_password: Option<String>,
    pub target_dir: Option<String>,
    #[serde(default)]
    pub selected_fs_ids: Option<Vec<u64>>,
    #[serde(default)]
    pub selected_track_names: Option<Vec<String>>,
    #[serde(default)]
    pub sync_to_dap: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalAlbum {
    pub id: String,
    pub title: String,
    pub artist: String,
    pub format_badge: String,
    pub sample_rate: u32,
    pub bit_depth: u16,
    pub cover_path: Option<String>,
    #[serde(default)]
    pub cover_thumb_path: Option<String>,
    #[serde(default)]
    pub cover_updated_at: i64,
    pub folder_path: String,
    pub track_count: u32,
    pub total_duration_secs: f64,
    pub is_favorite: bool,
    pub added_at: i64,
    #[serde(default)]
    pub composer: String,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub catalog_no: String,
    #[serde(default)]
    pub release_year: u32,
    #[serde(default)]
    pub official_dr: u8,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalTrack {
    pub id: String,
    pub album_id: String,
    pub disc_no: u32,
    pub track_no: u32,
    pub title: String,
    pub artist: String,
    pub file_path: String,
    pub cue_path: Option<String>,
    pub start_secs: f64,
    pub end_secs: Option<f64>,
    pub duration_secs: f64,
    pub format: String,
    pub sample_rate: u32,
    pub bit_depth: u16,
    pub channels: u16,
    pub bitrate_kbps: u32,
    pub is_favorite: bool,
    #[serde(default)]
    pub cover_path: Option<String>,
    #[serde(default)]
    pub cover_thumb_path: Option<String>,
    #[serde(default)]
    pub composer: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LibraryFolderNode {
    pub path: String,
    pub name: String,
    pub parent_path: Option<String>,
    pub is_root: bool,
    pub subfolder_count: u32,
    pub direct_track_count: u32,
    pub total_track_count: u32,
    pub format_summary: String,
    pub cover_path: Option<String>,
    #[serde(default)]
    pub cover_thumb_path: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LibraryFolderBrowseResult {
    pub current_path: Option<String>,
    pub parent_path: Option<String>,
    pub roots: Vec<String>,
    pub folders: Vec<LibraryFolderNode>,
    pub tracks: Vec<LocalTrack>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LibraryScanSummary {
    pub albums_count: u32,
    pub tracks_count: u32,
    pub scanned_dirs: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LibraryDeleteResult {
    pub deleted_album_id: Option<String>,
    pub deleted_track_id: Option<String>,
    pub album_removed: bool,
    pub files_deleted: u32,
    pub folder_removed: bool,
    pub shared_cue_preserved: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Playlist {
    pub id: String,
    pub name: String,
    pub track_count: u32,
    pub created_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AudioDeviceInfo {
    pub id: String,
    pub name: String,
    pub is_default: bool,
    #[serde(default)]
    pub is_usb_dac: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AudioSignalPath {
    pub quality: String, // "bitPerfect" | "highQualityLossless" | "osMixerResampled" | "idle"
    pub summary_label: String,
    pub source_codec: String,
    pub source_sample_rate: u32,
    pub source_bit_depth: u16,
    pub source_channels: u16,
    pub source_bitrate_kbps: u32,
    pub decoder_name: String,
    pub dsp_state: String,
    pub bit_perfect_active: bool,
    pub exclusive_active: bool,
    pub output_device_id: String,
    pub output_device_name: String,
    pub output_sample_rate: u32,
    pub output_format: String,
    pub output_channels: u16,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlaybackProgressEvent {
    pub position_secs: f64,
    pub duration_secs: f64,
    pub bitrate_kbps: u32,
    pub is_playing: bool,
}

fn default_auto_audio_device() -> String {
    "auto".to_string()
}

fn default_true() -> bool {
    true
}

fn default_dac_lock_delay_ms() -> u32 {
    150
}

fn default_dsd_target_sample_rate() -> u32 {
    176_400
}

fn default_dsd_output_mode() -> String {
    "pcm".to_string()
}

fn default_graceful_stop_mode() -> String {
    "off".to_string()
}

fn default_ram_preload_max_mb() -> u32 {
    512
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlaybackState {
    pub is_playing: bool,
    pub is_audition: bool,
    pub current_track: Option<LocalTrack>,
    pub audition_track: Option<AuditionTrack>,
    pub position_secs: f64,
    pub duration_secs: f64,
    pub volume: u8,
    pub muted: bool,
    pub loop_mode: String,
    pub codec_info: String,
    pub sample_rate: u32,
    pub bit_depth: u16,
    pub channels: u16,
    #[serde(default)]
    pub bitrate_kbps: u32,
    pub wasapi_exclusive: bool,
    #[serde(default)]
    pub bit_perfect_mode: bool,
    #[serde(default = "default_dsd_output_mode")]
    pub dsd_output_mode: String,
    pub audio_device: String,
    #[serde(default)]
    pub configured_device_name: String,
    #[serde(default = "default_auto_audio_device")]
    pub active_audio_device: String,
    #[serde(default)]
    pub active_device_name: String,
    #[serde(default)]
    pub standby_device_name: Option<String>,
    #[serde(default)]
    pub device_fallback_reason: Option<String>,
    #[serde(default)]
    pub idle_exclusive_released: bool,
    #[serde(default)]
    pub playback_error: Option<String>,
    #[serde(default)]
    pub buffering: bool,
    #[serde(default)]
    pub buffering_text: Option<String>,
    #[serde(default = "default_graceful_stop_mode")]
    pub graceful_stop_mode: String,
    #[serde(default)]
    pub graceful_stop_target_at: Option<i64>,
    #[serde(default = "default_true")]
    pub graceful_stop_wait_track_end: bool,
    #[serde(default)]
    pub ram_preload_active: bool,
    #[serde(default)]
    pub ram_preload_bytes: u64,
    #[serde(default)]
    pub dop_active: bool,
    #[serde(default)]
    pub pro_audio_active: bool,
    #[serde(default = "default_true")]
    pub channel_guard_enabled: bool,
    #[serde(default)]
    pub channel_guard_active: bool,
    #[serde(default)]
    pub channel_guard_note: Option<String>,
    #[serde(default)]
    pub signal_path: AudioSignalPath,
    pub queue: Vec<LocalTrack>,
    pub queue_index: usize,
    #[serde(default)]
    pub queue_revision: u64,
    #[serde(default)]
    pub queue_total: usize,
    #[serde(default)]
    pub queue_omitted: bool,
}

impl PlaybackState {
    /// Build a slim event/control snapshot omitting `queue` without cloning `Vec<LocalTrack>`.
    pub fn slim_without_queue(&self) -> Self {
        let total = self.queue.len().max(self.queue_total);
        Self {
            is_playing: self.is_playing,
            is_audition: self.is_audition,
            current_track: self.current_track.clone(),
            audition_track: self.audition_track.clone(),
            position_secs: self.position_secs,
            duration_secs: self.duration_secs,
            volume: self.volume,
            muted: self.muted,
            loop_mode: self.loop_mode.clone(),
            codec_info: self.codec_info.clone(),
            sample_rate: self.sample_rate,
            bit_depth: self.bit_depth,
            channels: self.channels,
            bitrate_kbps: self.bitrate_kbps,
            wasapi_exclusive: self.wasapi_exclusive,
            bit_perfect_mode: self.bit_perfect_mode,
            dsd_output_mode: self.dsd_output_mode.clone(),
            audio_device: self.audio_device.clone(),
            configured_device_name: self.configured_device_name.clone(),
            active_audio_device: self.active_audio_device.clone(),
            active_device_name: self.active_device_name.clone(),
            standby_device_name: self.standby_device_name.clone(),
            device_fallback_reason: self.device_fallback_reason.clone(),
            idle_exclusive_released: self.idle_exclusive_released,
            playback_error: self.playback_error.clone(),
            buffering: self.buffering,
            buffering_text: self.buffering_text.clone(),
            graceful_stop_mode: self.graceful_stop_mode.clone(),
            graceful_stop_target_at: self.graceful_stop_target_at,
            graceful_stop_wait_track_end: self.graceful_stop_wait_track_end,
            ram_preload_active: self.ram_preload_active,
            ram_preload_bytes: self.ram_preload_bytes,
            dop_active: self.dop_active,
            pro_audio_active: self.pro_audio_active,
            channel_guard_enabled: self.channel_guard_enabled,
            channel_guard_active: self.channel_guard_active,
            channel_guard_note: self.channel_guard_note.clone(),
            signal_path: self.signal_path.clone(),
            queue: Vec::new(),
            queue_index: self.queue_index,
            queue_revision: self.queue_revision,
            queue_total: total,
            queue_omitted: total > 0,
        }
    }
}

impl Default for PlaybackState {
    fn default() -> Self {
        Self {
            is_playing: false,
            is_audition: false,
            current_track: None,
            audition_track: None,
            position_secs: 0.0,
            duration_secs: 0.0,
            volume: 85,
            muted: false,
            loop_mode: "list".to_string(),
            codec_info: String::new(),
            sample_rate: 0,
            bit_depth: 0,
            channels: 2,
            bitrate_kbps: 0,
            wasapi_exclusive: false,
            bit_perfect_mode: false,
            dsd_output_mode: default_dsd_output_mode(),
            audio_device: "auto".to_string(),
            configured_device_name: String::new(),
            active_audio_device: default_auto_audio_device(),
            active_device_name: String::new(),
            standby_device_name: None,
            device_fallback_reason: None,
            idle_exclusive_released: false,
            playback_error: None,
            buffering: false,
            buffering_text: None,
            graceful_stop_mode: default_graceful_stop_mode(),
            graceful_stop_target_at: None,
            graceful_stop_wait_track_end: true,
            ram_preload_active: false,
            ram_preload_bytes: 0,
            dop_active: false,
            pro_audio_active: false,
            channel_guard_enabled: true,
            channel_guard_active: false,
            channel_guard_note: None,
            signal_path: AudioSignalPath::default(),
            queue: Vec::new(),
            queue_index: 0,
            queue_revision: 0,
            queue_total: 0,
            queue_omitted: false,
        }
    }
}

fn default_dap_target_root_dir() -> String {
    "Music".to_string()
}

fn default_optical_auto_action() -> String {
    "notify".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppSettings {
    pub default_download_dir: String,
    pub folder_template: String,
    pub max_concurrent_downloads: u8,
    pub auto_delete_archives: bool,
    pub auto_clean_cloud_temp: bool,
    pub sync_interval_minutes: u32,
    pub wasapi_exclusive: bool,
    #[serde(default = "default_true")]
    pub bit_perfect_mode: bool,
    pub audio_device_id: String,
    #[serde(default)]
    pub audio_device_name: Option<String>,
    #[serde(default = "default_true")]
    pub auto_switch_usb_dac: bool,
    #[serde(default = "default_dac_lock_delay_ms")]
    pub dac_lock_delay_ms: u32,
    #[serde(default = "default_dsd_target_sample_rate")]
    pub dsd_target_sample_rate: u32,
    pub extra_library_dirs: Vec<String>,
    pub baidu_app_dir_name: String,
    #[serde(default)]
    pub preferred_dap_device_id: Option<String>,
    #[serde(default)]
    pub dap_target_storage_id: Option<String>,
    #[serde(default = "default_dap_target_root_dir")]
    pub dap_target_root_dir: String,
    #[serde(default)]
    pub dap_custom_roots: Vec<String>,
    #[serde(default)]
    pub auto_sync_downloads_to_dap: bool,
    #[serde(default = "default_true")]
    pub auto_fetch_online_covers: bool,
    #[serde(default = "default_true")]
    pub auto_match_online_lyrics: bool,
    #[serde(default = "default_true")]
    pub media_keys_enabled: bool,
    #[serde(default)]
    pub close_to_background: bool,
    #[serde(default = "default_dsd_output_mode")]
    pub dsd_output_mode: String,
    #[serde(default = "default_ram_preload_max_mb")]
    pub ram_preload_max_mb: u32,
    #[serde(default = "default_true")]
    pub anti_pop_drain_enabled: bool,
    #[serde(default = "default_true")]
    pub channel_guard_enabled: bool,
    #[serde(default = "default_true")]
    pub release_exclusive_on_pause: bool,
    #[serde(default)]
    pub optical_rip_target_dir: Option<String>,
    #[serde(default = "default_optical_auto_action")]
    pub optical_auto_action: String,
    #[serde(default)]
    pub pc_lan_share_enabled: bool,
}

impl Default for AppSettings {
    fn default() -> Self {
        let download_dir = std::env::var_os("USERPROFILE")
            .map(|p| PathBuf::from(p).join("Music").join("HiResDesk"))
            .unwrap_or_else(|| PathBuf::from(r"C:\Music\HiResDesk"))
            .to_string_lossy()
            .to_string();

        Self {
            default_download_dir: download_dir,
            folder_template: "{artist} - {album} [{format}]".to_string(),
            max_concurrent_downloads: 2,
            auto_delete_archives: true,
            auto_clean_cloud_temp: true,
            sync_interval_minutes: 30,
            wasapi_exclusive: false,
            bit_perfect_mode: true,
            audio_device_id: "auto".to_string(),
            audio_device_name: None,
            auto_switch_usb_dac: true,
            dac_lock_delay_ms: default_dac_lock_delay_ms(),
            dsd_target_sample_rate: default_dsd_target_sample_rate(),
            extra_library_dirs: Vec::new(),
            baidu_app_dir_name: "HiResDesk".to_string(),
            preferred_dap_device_id: None,
            dap_target_storage_id: None,
            dap_target_root_dir: default_dap_target_root_dir(),
            dap_custom_roots: Vec::new(),
            auto_sync_downloads_to_dap: false,
            auto_fetch_online_covers: true,
            auto_match_online_lyrics: true,
            media_keys_enabled: true,
            close_to_background: false,
            dsd_output_mode: default_dsd_output_mode(),
            ram_preload_max_mb: default_ram_preload_max_mb(),
            anti_pop_drain_enabled: true,
            channel_guard_enabled: true,
            release_exclusive_on_pause: true,
            optical_rip_target_dir: None,
            optical_auto_action: default_optical_auto_action(),
            pc_lan_share_enabled: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OnlineCoverCandidate {
    pub id: String,
    pub source: String,
    pub title: String,
    pub artist: String,
    pub image_url: String,
    pub preview_url: String,
    pub width: u32,
    pub height: u32,
    pub score: f32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AlbumCoverUpdateResult {
    pub album_id: String,
    pub cover_path: Option<String>,
    #[serde(default)]
    pub cover_thumb_path: Option<String>,
    pub cover_updated_at: i64,
    pub written_to_folder: bool,
    pub embedded_tracks_updated: u32,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AutoFetchCoversSummary {
    pub checked_count: u32,
    pub updated_count: u32,
    pub skipped_count: u32,
    pub failed_count: u32,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CoverAutoProgressEvent {
    pub running: bool,
    pub done: u32,
    pub total: u32,
    pub updated: u32,
    pub current_album_title: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateLocalAlbumMetaRequest {
    pub album_id: String,
    pub title: String,
    pub artist: String,
    #[serde(default)]
    pub rename_folder: bool,
    #[serde(default)]
    pub new_folder_name: Option<String>,
    #[serde(default)]
    pub update_embedded_tags: bool,
    #[serde(default)]
    pub composer: Option<String>,
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub catalog_no: Option<String>,
    #[serde(default)]
    pub release_year: Option<u32>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DapCacheStats {
    pub files_count: u32,
    pub total_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NewReleaseNotice {
    pub latest_date: String,
    pub new_count: u32,
    pub latest_titles: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PipelineUpdatedEvent {
    pub task: DownloadTask,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tasks: Option<Vec<DownloadTask>>,
}

// ============================================================================
// Portable DAP / Player Integration Types
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DapTransport {
    WpdMtp,
    Filesystem,
    LanWifi,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LanDiscoveredDap {
    pub device_id: String,
    pub device_name: String,
    pub ip: String,
    pub http_port: u16,
    pub protocol_version: u32,
    pub paired: bool,
    pub requires_pin: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LanPairRequest {
    pub ip: String,
    #[serde(default)]
    pub port: Option<u16>,
    pub pin: String,
    #[serde(default)]
    pub device_name: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PcLanServerStatus {
    pub enabled: bool,
    pub running: bool,
    pub local_ip: Option<String>,
    pub http_port: u16,
    pub udp_port: u16,
    pub pin: String,
    pub device_name: String,
    pub device_id: String,
    pub album_count: u32,
    pub track_count: u32,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LanFavoritesSyncResult {
    pub device_name: String,
    pub pushed_count: u32,
    pub pulled_count: u32,
    pub matched_local_count: u32,
    pub total_remote_count: u32,
    pub note: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DapStorageKind {
    Internal,
    SdCard,
    CustomFolder,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DapStorageInfo {
    pub storage_id: String,
    pub name: String,
    pub kind: DapStorageKind,
    pub file_system: String,
    pub total_bytes: u64,
    pub free_bytes: u64,
    pub used_bytes: u64,
    pub read_only: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DapDeviceInfo {
    pub device_id: String,
    pub name: String,
    pub model: String,
    pub manufacturer: String,
    pub transport: DapTransport,
    pub is_fiio_matched: bool,
    pub connected: bool,
    pub root_path_hint: Option<String>,
    pub storages: Vec<DapStorageInfo>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DapAlbum {
    pub id: String,
    pub device_id: String,
    pub storage_id: String,
    pub storage_name: String,
    pub storage_kind: DapStorageKind,
    pub folder_object_id: String,
    pub parent_object_id: String,
    pub title: String,
    pub artist: String,
    pub folder_name: String,
    pub relative_path: String,
    pub format_badge: String,
    pub sample_rate: u32,
    pub bit_depth: u16,
    #[serde(default)]
    pub bitrate_kbps: u32,
    pub track_count: u32,
    pub total_bytes: u64,
    pub total_duration_secs: f64,
    #[serde(default)]
    pub cover_path: Option<String>,
    #[serde(default)]
    pub cover_thumb_path: Option<String>,
    #[serde(default)]
    pub cover_updated_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DapTrack {
    pub id: String,
    pub device_id: String,
    pub storage_id: String,
    pub storage_name: String,
    pub object_id: String,
    pub parent_object_id: String,
    pub album_id: String,
    pub album_title: String,
    pub title: String,
    pub artist: String,
    pub file_name: String,
    pub relative_path: String,
    pub disc_no: u32,
    pub track_no: u32,
    pub duration_secs: f64,
    pub size_bytes: u64,
    pub format: String,
    pub sample_rate: u32,
    pub bit_depth: u16,
    pub channels: u16,
    pub bitrate_kbps: u32,
    pub modified_at: i64,
    pub can_delete: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DapFolderEntry {
    pub object_id: String,
    pub parent_object_id: String,
    pub storage_id: String,
    pub name: String,
    pub relative_path: String,
    pub is_dir: bool,
    pub is_audio: bool,
    pub size_bytes: u64,
    pub modified_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DapUsbDiagnostic {
    pub kind: String,
    pub title: String,
    pub detail: String,
    pub auto_healed_spacedesk: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DapLibrarySnapshot {
    pub device: Option<DapDeviceInfo>,
    pub available_devices: Vec<DapDeviceInfo>,
    pub albums: Vec<DapAlbum>,
    pub tracks: Vec<DapTrack>,
    pub total_albums: u32,
    pub total_tracks: u32,
    pub total_music_bytes: u64,
    pub scanned_at: i64,
    pub scanning: bool,
    #[serde(default)]
    pub enriching: bool,
    #[serde(default)]
    pub enrich_done: u32,
    #[serde(default)]
    pub enrich_total: u32,
    #[serde(default)]
    pub hidden_junk_count: u32,
    #[serde(default)]
    pub hidden_junk_bytes: u64,
    #[serde(default)]
    pub from_cache: bool,
    #[serde(default)]
    pub usb_diagnostic: Option<DapUsbDiagnostic>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CachedDapTrackMeta {
    pub cache_key: String,
    pub device_id: String,
    pub sample_rate: u32,
    pub bit_depth: u16,
    pub channels: u16,
    pub duration_secs: f64,
    pub bitrate_kbps: u32,
    pub cover_path: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DapEnrichProgressEvent {
    pub device_id: String,
    pub running: bool,
    pub done: u32,
    pub total: u32,
    pub covers_found: u32,
    pub specs_probed: u32,
    pub current_item: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DapJunkProgressEvent {
    pub running: bool,
    pub deleted: u32,
    #[serde(default)]
    pub done: u32,
    pub total: u32,
    pub failed: u32,
    #[serde(default)]
    pub progress: f64,
    pub cancelled: bool,
    pub message: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DapCacheProgressEvent {
    pub running: bool,
    pub track_id: String,
    pub title: String,
    pub bytes_done: u64,
    pub total_bytes: u64,
    pub progress: f64,
    pub speed_bytes_per_sec: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DapJunkCleanupResult {
    pub deleted_count: u32,
    pub freed_bytes: u64,
    pub message: String,
    pub snapshot: DapLibrarySnapshot,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DapUpdateTrackRequest {
    pub device_id: String,
    pub track_id: String,
    pub object_id: String,
    #[serde(default)]
    pub new_file_name: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub artist: Option<String>,
    #[serde(default)]
    pub album: Option<String>,
    #[serde(default)]
    pub track_no: Option<u32>,
    #[serde(default)]
    pub disc_no: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DapUpdateAlbumRequest {
    pub device_id: String,
    pub album_id: String,
    pub folder_object_id: String,
    #[serde(default)]
    pub new_folder_name: Option<String>,
    #[serde(default)]
    pub album_title: Option<String>,
    #[serde(default)]
    pub artist: Option<String>,
    #[serde(default)]
    pub update_embedded_tags: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DapModifyResult {
    pub updated_count: u32,
    pub tags_written: bool,
    pub renamed: bool,
    pub message: String,
    pub snapshot: DapLibrarySnapshot,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DapDeleteRequest {
    pub device_id: String,
    pub object_ids: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DapDeleteResult {
    pub deleted_count: u32,
    pub freed_bytes: u64,
    pub message: String,
    pub snapshot: DapLibrarySnapshot,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DapSyncRequest {
    #[serde(default)]
    pub device_id: Option<String>,
    #[serde(default)]
    pub storage_id: Option<String>,
    #[serde(default)]
    pub target_root_dir: Option<String>,
    #[serde(default)]
    pub local_album_id: Option<String>,
    #[serde(default)]
    pub local_track_ids: Option<Vec<String>>,
    #[serde(default)]
    pub download_task_id: Option<String>,
    #[serde(default)]
    pub local_paths: Option<Vec<String>>,
    #[serde(default)]
    pub dest_subfolder_name: Option<String>,
    #[serde(default)]
    pub overwrite_existing: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DapSyncResult {
    pub job_id: String,
    pub device_name: String,
    pub storage_name: String,
    pub target_relative_path: String,
    pub files_copied: u32,
    pub files_skipped: u32,
    pub bytes_transferred: u64,
    pub snapshot: DapLibrarySnapshot,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DapImportToLocalResult {
    pub dest_dir: String,
    pub files_imported: u32,
    pub bytes_copied: u64,
    pub library_summary: LibraryScanSummary,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DapStatusEvent {
    pub connected: bool,
    pub scanning: bool,
    pub auto_detected: bool,
    pub device: Option<DapDeviceInfo>,
    pub available_devices: Vec<DapDeviceInfo>,
    pub message: String,
    #[serde(default)]
    pub usb_diagnostic: Option<DapUsbDiagnostic>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DapSyncProgressEvent {
    pub job_id: String,
    pub source_key: String,
    pub title: String,
    pub stage: String,
    pub current_file: String,
    pub files_done: u32,
    pub files_total: u32,
    pub bytes_transferred: u64,
    pub bytes_total: u64,
    pub speed_bytes_per_sec: u64,
    pub progress: f64,
    pub message: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LibraryScanProgressEvent {
    pub running: bool,
    pub stage: String, // "discovering" | "indexing" | "completed"
    pub dirs_done: u32,
    pub dirs_total: u32,
    pub files_done: u32,
    pub files_total: u32,
    pub albums_indexed: u32,
    pub tracks_indexed: u32,
    pub progress: f64,
    pub eta_seconds: Option<u64>,
    pub current_dir: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppUpdateCheckResult {
    pub current_version: String,
    pub latest_version: String,
    pub has_update: bool,
    pub asset_name: Option<String>,
    pub asset_size: u64,
    pub download_url: Option<String>,
    pub expected_sha256: Option<String>,
    pub release_url: String,
    pub published_at: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppUpdateProgressEvent {
    pub stage: String, // "checking" | "upToDate" | "downloading" | "verifying" | "applying" | "restarting" | "failed"
    pub progress: f64,
    pub downloaded_bytes: u64,
    pub total_bytes: u64,
    pub speed_bytes_per_sec: u64,
    pub current_version: String,
    pub latest_version: Option<String>,
    pub message: String,
}

// ============================================================================
// v10.0 Handoff, Album DR & Lossless Repackager Shared DTOs
// ============================================================================

fn default_disc_one() -> u32 {
    1
}

fn default_stereo_channels() -> u16 {
    2
}

fn default_true_bool() -> bool {
    true
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HandoffTrackDescriptor {
    pub id: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub track_no: u32,
    #[serde(default = "default_disc_one")]
    pub disc_no: u32,
    #[serde(default)]
    pub relative_path: String,
    #[serde(default)]
    pub format: String,
    #[serde(default)]
    pub sample_rate: u32,
    #[serde(default)]
    pub bit_depth: u16,
    #[serde(default = "default_stereo_channels")]
    pub channels: u16,
    #[serde(default)]
    pub bitrate_kbps: u32,
    #[serde(default)]
    pub duration_secs: f64,
    #[serde(default)]
    pub stream_url: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LanNowPlayingSnapshot {
    #[serde(default)]
    pub ok: bool,
    #[serde(default)]
    pub is_playing: bool,
    #[serde(default)]
    pub position_secs: f64,
    #[serde(default)]
    pub loop_mode: String,
    #[serde(default)]
    pub device_name: String,
    #[serde(default)]
    pub current_track: Option<HandoffTrackDescriptor>,
    #[serde(default)]
    pub queue: Vec<HandoffTrackDescriptor>,
    #[serde(default)]
    pub queue_index: usize,
    #[serde(default)]
    pub duration_secs: f64,
    #[serde(default)]
    pub output_device: String,
    #[serde(default)]
    pub bit_perfect: bool,
    #[serde(default)]
    pub signal_summary: String,
    #[serde(default)]
    pub cover_url: Option<String>,
    #[serde(default)]
    pub volume_scalar: Option<f64>,
    #[serde(default)]
    pub volume_locked_bit_perfect: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LanHandoffRequest {
    #[serde(default)]
    pub position_secs: f64,
    #[serde(default = "default_true_bool")]
    pub auto_play: bool,
    #[serde(default)]
    pub loop_mode: String,
    #[serde(default)]
    pub source_base_url: Option<String>,
    #[serde(default)]
    pub source_pin: Option<String>,
    #[serde(default)]
    pub source_device_name: Option<String>,
    #[serde(default)]
    pub current_track: Option<HandoffTrackDescriptor>,
    #[serde(default)]
    pub queue: Vec<HandoffTrackDescriptor>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LanHandoffResult {
    pub ok: bool,
    pub direction: String,
    pub track_title: String,
    pub position_secs: f64,
    pub matched_local: bool,
    pub queue_count: usize,
    pub device_name: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AlbumDrTrackEntry {
    pub track_id: String,
    pub disc_no: u32,
    pub track_no: u32,
    pub title: String,
    pub duration_secs: f64,
    pub format: String,
    pub sample_rate: u32,
    pub container_bit_depth: u16,
    pub effective_bit_depth: u16,
    pub dynamic_range_dr: Option<u8>,
    pub peak_dbfs: Option<f64>,
    pub rms_dbfs: Option<f64>,
    pub clipped_samples: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AlbumDrReport {
    pub album_id: String,
    pub album_title: String,
    pub artist: String,
    pub folder_path: String,
    pub format_summary: String,
    pub track_count: u32,
    pub measured_tracks: u32,
    pub official_dr: Option<u8>,
    pub analyzed_at: String,
    pub tracks: Vec<AlbumDrTrackEntry>,
    pub report_text: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RepackageTrackCandidate {
    pub track_id: String,
    pub disc_no: u32,
    pub track_no: u32,
    pub title: String,
    pub source_path: String,
    pub source_format: String,
    pub target_format: String,
    pub mode: String,
    pub sample_rate: u32,
    pub bit_depth: u16,
    pub size_bytes: u64,
    pub eligible: bool,
    pub skip_reason: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RepackagePreview {
    pub album_id: String,
    pub album_title: String,
    pub folder_path: String,
    pub available_modes: Vec<String>,
    pub default_mode: Option<String>,
    pub tracks: Vec<RepackageTrackCandidate>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RepackageExecuteRequest {
    pub album_id: String,
    pub mode: String,
    #[serde(default)]
    pub track_ids: Option<Vec<String>>,
    #[serde(default)]
    pub replace_source: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RepackageProgressEvent {
    pub running: bool,
    pub album_id: String,
    pub mode: String,
    pub current_track: String,
    pub stage: String,
    pub tracks_done: u32,
    pub tracks_total: u32,
    pub progress: f64,
    pub cancelled: bool,
    pub message: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RepackageTrackOutcome {
    pub track_id: String,
    pub title: String,
    pub source_path: String,
    pub output_path: String,
    pub hash_algorithm: String,
    pub source_hash: String,
    pub verified_output_hash: String,
    pub bytes_before: u64,
    pub bytes_after: u64,
    pub source_replaced: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RepackageExecuteResult {
    pub album_id: String,
    pub mode: String,
    pub converted_count: u32,
    pub skipped_count: u32,
    pub cancelled: bool,
    pub bytes_before: u64,
    pub bytes_after: u64,
    pub outcomes: Vec<RepackageTrackOutcome>,
}

// ============================================================================
// v11.0 Shared DTOs (LAN Remote Transport, Tag/Filename Sync & Collection Journal)
// ============================================================================

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LanTransportCommand {
    pub action: String,
    #[serde(default)]
    pub position_secs: Option<f64>,
    #[serde(default)]
    pub index: Option<usize>,
    #[serde(default)]
    pub loop_mode: Option<String>,
    #[serde(default)]
    pub album_id: Option<String>,
    #[serde(default)]
    pub start_index: Option<usize>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TagFilenamePreviewRequest {
    pub album_id: String,
    pub direction: String,
    pub template: String,
    #[serde(default)]
    pub only_fill_empty: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TagFilenameDiffItem {
    pub track_id: String,
    pub file_path: String,
    pub old_file_name: String,
    pub new_file_name: String,
    pub old_disc_no: u32,
    pub new_disc_no: u32,
    pub old_track_no: u32,
    pub new_track_no: u32,
    pub old_title: String,
    pub new_title: String,
    pub old_artist: String,
    pub new_artist: String,
    pub changed: bool,
    pub skipped: bool,
    pub skip_reason: Option<String>,
    pub conflict_error: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TagFilenamePreviewResult {
    pub album_id: String,
    pub album_title: String,
    pub direction: String,
    pub template: String,
    pub changeable_count: u32,
    pub skipped_count: u32,
    pub conflict_count: u32,
    pub items: Vec<TagFilenameDiffItem>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TagFilenameApplyRequest {
    pub album_id: String,
    pub direction: String,
    pub template: String,
    #[serde(default)]
    pub only_fill_empty: bool,
    #[serde(default)]
    pub track_ids: Option<Vec<String>>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TagFilenameApplyResult {
    pub album_id: String,
    pub direction: String,
    pub updated_count: u32,
    pub skipped_count: u32,
    pub preserved_track_ids: u32,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JournalAlbumEntry {
    #[serde(default, alias = "album_leaf")]
    pub album_leaf: String,
    #[serde(default, alias = "folder_leaf")]
    pub folder_leaf: String,
    #[serde(default)]
    pub relative_hint: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub artist: String,
    #[serde(default, alias = "official_dr")]
    pub official_dr: Option<u8>,
}

impl JournalAlbumEntry {
    pub fn effective_leaf(&self) -> &str {
        let a = self.album_leaf.trim();
        if !a.is_empty() {
            a
        } else {
            self.folder_leaf.trim()
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JournalTrackEntry {
    #[serde(default)]
    pub album_leaf: String,
    #[serde(default)]
    pub file_name: String,
    #[serde(default)]
    pub relative_hint: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub artist: String,
    #[serde(default)]
    pub album: String,
    #[serde(default)]
    pub disc_no: u32,
    #[serde(default)]
    pub track_no: u32,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JournalPlaylistEntry {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub created_at: i64,
    #[serde(default)]
    pub tracks: Vec<JournalTrackEntry>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JournalAlbumPlayStat {
    #[serde(default)]
    pub album: JournalAlbumEntry,
    #[serde(default)]
    pub play_count: u32,
    #[serde(default)]
    pub last_played_at: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JournalTrackPlayStat {
    #[serde(default)]
    pub track: JournalTrackEntry,
    #[serde(default)]
    pub play_count: u32,
    #[serde(default)]
    pub last_played_at: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JournalLyricOffsetEntry {
    #[serde(default)]
    pub track: JournalTrackEntry,
    #[serde(default)]
    pub offset_ms: i64,
    #[serde(default)]
    pub updated_at: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JournalAlbumDrEntry {
    #[serde(default)]
    pub album: JournalAlbumEntry,
    #[serde(default, alias = "official_dr")]
    pub official_dr: u8,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JournalTrackBookmarkEntry {
    #[serde(default)]
    pub track: JournalTrackEntry,
    #[serde(default)]
    pub position_secs: f64,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub updated_at: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CollectionJournalBundle {
    #[serde(default)]
    pub format_version: u32,
    #[serde(default)]
    pub exported_at: i64,
    #[serde(default)]
    pub device_name: String,
    #[serde(default)]
    pub device_id: String,
    #[serde(default)]
    pub favorite_albums: Vec<JournalAlbumEntry>,
    #[serde(default)]
    pub favorite_tracks: Vec<JournalTrackEntry>,
    #[serde(default)]
    pub playlists: Vec<JournalPlaylistEntry>,
    #[serde(default)]
    pub album_play_stats: Vec<JournalAlbumPlayStat>,
    #[serde(default)]
    pub track_play_stats: Vec<JournalTrackPlayStat>,
    #[serde(default)]
    pub lyric_offsets: Vec<JournalLyricOffsetEntry>,
    #[serde(default)]
    pub album_dr_scores: Vec<JournalAlbumDrEntry>,
    #[serde(default)]
    pub album_drs: Vec<JournalAlbumEntry>,
    #[serde(default)]
    pub track_bookmarks: Vec<JournalTrackBookmarkEntry>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JournalMergeSummary {
    #[serde(default)]
    pub added_favorite_albums: u32,
    #[serde(default)]
    pub added_favorite_tracks: u32,
    #[serde(default)]
    pub merged_playlists: u32,
    #[serde(default)]
    pub merged_playlist_tracks: u32,
    #[serde(default)]
    pub updated_album_play_stats: u32,
    #[serde(default)]
    pub updated_track_play_stats: u32,
    #[serde(default)]
    pub updated_lyric_offsets: u32,
    #[serde(default)]
    pub updated_album_dr_scores: u32,
    #[serde(default)]
    pub merged_track_bookmarks: u32,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JournalSyncResult {
    pub device_name: String,
    pub summary: JournalMergeSummary,
    pub remote_summary: Option<JournalMergeSummary>,
    pub note: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JournalExportResult {
    pub path: String,
    pub bytes_written: u64,
    pub favorite_albums: u32,
    pub favorite_tracks: u32,
    pub playlists: u32,
    pub play_stat_entries: u32,
    pub lyric_offsets: u32,
}

// ============================================================================
// v12.0 Shared DTOs (Integrity Verification, Stereo Telemetry, Smart Playlists,
// Remote Lyrics & Booklet Catalog)
// ============================================================================

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TrackIntegrityEntry {
    pub track_id: String,
    pub disc_no: u32,
    pub track_no: u32,
    pub title: String,
    pub format: String,
    pub status: String,
    pub status_label: String,
    pub embedded_md5: Option<String>,
    pub computed_md5: Option<String>,
    pub crc32_hex: String,
    pub crc32_skip_null_hex: Option<String>,
    pub log_crc_hex: Option<String>,
    pub log_crc_status: String,
    pub log_crc_label: String,
    pub expected_frames: u64,
    pub decoded_frames: u64,
    pub detail: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AlbumIntegrityReport {
    pub album_id: String,
    pub album_title: String,
    pub folder_path: String,
    pub total_tracks: u32,
    pub passed_tracks: u32,
    pub failed_tracks: u32,
    pub log_matched_tracks: u32,
    pub log_mismatched_tracks: u32,
    pub rip_log_found: bool,
    pub rip_log_name: Option<String>,
    pub cancelled: bool,
    pub analyzed_at: String,
    pub tracks: Vec<TrackIntegrityEntry>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IntegrityProgressEvent {
    pub running: bool,
    pub album_id: String,
    pub current_track: String,
    pub tracks_done: u32,
    pub tracks_total: u32,
    pub progress: f64,
    pub cancelled: bool,
    pub message: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StereoTelemetrySnapshot {
    pub available: bool,
    pub track_id: String,
    pub position_secs: f64,
    pub channels: u16,
    pub is_dsd: bool,
    pub left_peak_dbfs: f64,
    pub right_peak_dbfs: f64,
    pub left_rms_dbfs: f64,
    pub right_rms_dbfs: f64,
    pub crest_factor_db: f64,
    pub phase_correlation: f64,
    pub clipping: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SmartPlaylistRules {
    #[serde(default)]
    pub formats: Vec<String>,
    #[serde(default)]
    pub min_sample_rate: Option<u32>,
    #[serde(default)]
    pub min_bit_depth: Option<u16>,
    #[serde(default)]
    pub min_dr: Option<u8>,
    #[serde(default)]
    pub master_hires_or_dsd: bool,
    #[serde(default)]
    pub composer_keyword: Option<String>,
    #[serde(default)]
    pub label_keyword: Option<String>,
    #[serde(default)]
    pub year_from: Option<u32>,
    #[serde(default)]
    pub year_to: Option<u32>,
    #[serde(default)]
    pub favorites_only: bool,
    #[serde(default)]
    pub unplayed_only: bool,
    #[serde(default)]
    pub unplayed_older_than_days: Option<u32>,
    #[serde(default)]
    pub min_play_count: Option<u32>,
    #[serde(default)]
    pub played_within_days: Option<u32>,
    #[serde(default)]
    pub limit: Option<u32>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SmartPlaylistRecord {
    pub id: String,
    pub name: String,
    pub rules: SmartPlaylistRules,
    pub sort_order: String,
    pub is_builtin: bool,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SmartPlaylistUpsertRequest {
    #[serde(default)]
    pub id: Option<String>,
    pub name: String,
    pub rules: SmartPlaylistRules,
    #[serde(default)]
    pub sort_order: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SmartPlaylistEvaluation {
    pub playlist: SmartPlaylistRecord,
    pub album_count: u32,
    pub track_count: u32,
    pub total_duration_secs: f64,
    pub albums: Vec<LocalAlbum>,
    pub tracks: Vec<LocalTrack>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteLyricsResponse {
    pub ok: bool,
    pub track_id: String,
    pub has_lyrics: bool,
    pub lyric_source: Option<String>,
    pub lyric_offset_ms: i64,
    pub synced_lyrics: Vec<crate::audio::media_assets::LyricLine>,
    pub plain_lyrics: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteBookletFileItem {
    pub index: usize,
    pub kind: String,
    pub file_name: String,
    pub size_bytes: u64,
    pub mime_type: String,
    pub url: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteBookletCatalog {
    #[serde(default)]
    pub ok: bool,
    #[serde(default)]
    pub album_id: String,
    #[serde(default)]
    pub album_title: String,
    #[serde(default)]
    pub files: Vec<RemoteBookletFileItem>,
    #[serde(default)]
    pub booklets: Vec<RemoteBookletFileItem>,
    #[serde(default)]
    pub rip_logs: Vec<crate::audio::media_assets::RipLogItem>,
}

// ============================================================================
// v13.0 Shared DTOs (Edition Diff Laboratory & Track Reference Bookmarks)
// ============================================================================

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EditionDiffRequest {
    #[serde(default)]
    pub track_a_id: Option<String>,
    #[serde(default)]
    pub file_a_path: Option<String>,
    #[serde(default)]
    pub label_a: Option<String>,
    #[serde(default)]
    pub track_b_id: Option<String>,
    #[serde(default)]
    pub file_b_path: Option<String>,
    #[serde(default)]
    pub label_b: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EditionTrackMetrics {
    pub track_id: Option<String>,
    pub title: String,
    pub artist: String,
    pub album_title: String,
    pub edition_label: String,
    pub file_path: String,
    pub format: String,
    pub sample_rate: u32,
    pub channels: u16,
    pub duration_secs: f64,
    pub container_bit_depth: u16,
    pub effective_bit_depth: u16,
    pub is_bit_padded: bool,
    pub is_dsd: bool,
    pub purity_verdict: String,
    pub purity_label: String,
    pub dynamic_range_dr: Option<u8>,
    pub peak_dbfs: Option<f64>,
    pub rms_dbfs: Option<f64>,
    pub crest_factor_db: Option<f64>,
    pub clipped_samples: u64,
    pub spectrum_bins_dbfs: Vec<f64>,
    pub aligned_bins_dbfs: Vec<f64>,
    pub valid_bin_count: usize,
    pub nyquist_hz: u32,
    pub cutoff_freq_hz: Option<u32>,
    pub audible_band_mean_dbfs: f64,
    pub ultrasonic_band_mean_dbfs: Option<f64>,
    pub spectrum_verdict: String,
    pub spectrum_verdict_label: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EditionDiffReport {
    pub track_a: EditionTrackMetrics,
    pub track_b: EditionTrackMetrics,
    pub shared_max_freq_hz: u32,
    pub dr_delta: Option<i16>,
    pub rms_delta_db: Option<f64>,
    pub peak_delta_db: Option<f64>,
    pub ultrasonic_delta_db: Option<f64>,
    pub clipped_delta: i64,
    pub loudness_war_warning: bool,
    pub fake_hires_warning: bool,
    pub summary_verdict: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TrackBookmark {
    pub id: String,
    pub track_id: String,
    pub position_secs: f64,
    pub label: String,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TrackBookmarkUpsertRequest {
    #[serde(default)]
    pub id: Option<String>,
    pub track_id: String,
    pub position_secs: f64,
    #[serde(default)]
    pub label: Option<String>,
}
