use serde::{Deserialize, Serialize};

// ============================================================================
// Pure-Rust Event Bus Abstraction (Replaces Tauri AppHandle::emit)
// ============================================================================

/// Object-safe asynchronous event sink bridged to Android Kotlin (`NativeBridge.onNativeEvent`).
pub trait EventSink: Send + Sync + 'static {
    fn emit_json(&self, topic: &str, payload_json: &str);
}

/// No-op event sink used in unit tests and headless contexts.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoopEventSink;

impl EventSink for NoopEventSink {
    fn emit_json(&self, _topic: &str, _payload_json: &str) {}
}

/// Serialize `payload` to JSON and dispatch through an `EventSink`.
pub fn emit_event<T: Serialize>(sink: &dyn EventSink, topic: &str, payload: &T) {
    if let Ok(json) = serde_json::to_string(payload) {
        sink.emit_json(topic, &json);
    }
}

// ============================================================================
// Site Auth & Online Hi-Res Catalog DTOs
// ============================================================================

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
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

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FilterOption {
    pub label: String,
    pub param_name: String,
    pub param_value: String,
    pub active: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FilterGroup {
    pub title: String,
    pub options: Vec<FilterOption>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ArtistSummary {
    pub name: String,
    pub avatar_url: Option<String>,
    pub album_count: Option<u32>,
    pub bio: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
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
    #[serde(default)]
    pub owned_in_local: bool,
    #[serde(default)]
    pub upgrade_available: bool,
    #[serde(default)]
    pub local_format_badge: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LatestDayGroup {
    pub date: String,
    pub summary: String,
    pub items: Vec<AlbumCard>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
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

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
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

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DownloadLink {
    pub label: String,
    pub url: String,
    pub share_id: Option<String>,
    pub pwd: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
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
    #[serde(default)]
    pub owned_in_local: bool,
    #[serde(default)]
    pub upgrade_available: bool,
    #[serde(default)]
    pub local_format_badge: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NewReleaseNotice {
    pub latest_date: String,
    pub new_count: u32,
    pub latest_titles: Vec<String>,
}

// ============================================================================
// Baidu Netdisk SVIP & Cloud Lossless Stream DTOs
// ============================================================================

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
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

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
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

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CloudStreamQueueItem {
    pub fs_id: u64,
    pub title: String,
    pub artist: String,
    pub size: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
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

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BaiduConfig {
    pub app_key: String,
    pub has_secret_key: bool,
    pub app_dir_name: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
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

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BaiduOAuthStartResult {
    pub auth_url: String,
    pub redirect_uri: String,
    pub mode: String,
}

// ============================================================================
// Download & Extraction Pipeline DTOs
// ============================================================================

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
    #[serde(default)]
    pub imported_album_ids: Vec<String>,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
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

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PipelineUpdatedEvent {
    pub task: DownloadTask,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tasks: Option<Vec<DownloadTask>>,
}

// ============================================================================
// Local Music Library, Playlists, Play History & Cover Art DTOs
// ============================================================================

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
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
    pub cover_updated_at: i64,
    pub folder_path: String,
    pub track_count: u32,
    pub total_duration_secs: f64,
    pub is_favorite: bool,
    pub added_at: i64,
}

/// Schema v3 enriched local album DTO flattening [`LocalAlbum`] with boxset/edition/spec metadata
/// in a single SQLite query (eliminating N+1 `get_album_brief` lookups).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EnrichedLocalAlbum {
    #[serde(flatten)]
    pub album: LocalAlbum,
    pub disc_count: u32,
    pub release_year: Option<i32>,
    pub edition: String,
    pub work_key: String,
    pub album_artist: String,
    pub source_type: String,
    pub res_tier: String,
    pub container: String,
    #[serde(default)]
    pub composer: String,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub catalog_no: String,
    #[serde(default)]
    pub official_dr: u8,
}

/// Filter rule for a Dynamic Smart Audiophile Collection (`smart_playlists`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SmartCollectionRule {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preset_key: Option<String>,
    #[serde(default)]
    pub containers: Vec<String>,
    #[serde(default)]
    pub min_sample_rate: u32,
    #[serde(default)]
    pub include_dsd: bool,
    #[serde(default)]
    pub min_dr: u8,
    #[serde(default)]
    pub composer_keyword: String,
    #[serde(default)]
    pub label_keyword: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub year_min: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub year_max: Option<i32>,
    #[serde(default)]
    pub favorites_only: bool,
    #[serde(default)]
    pub unplayed_only: bool,
    #[serde(default)]
    pub sort_by: String,
    #[serde(default)]
    pub limit_albums: u32,
}

/// Summary row for a built-in or user-saved Dynamic Smart Collection.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SmartCollectionSummary {
    pub id: String,
    pub name: String,
    pub subtitle: String,
    pub built_in: bool,
    pub rules: SmartCollectionRule,
    pub matching_albums: u32,
    pub matching_tracks: u32,
    pub updated_at: i64,
}

/// Lightweight owned-album digest for fast online catalog ownership & upgrade badge matching.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OwnedAlbumDigest {
    pub album_id: String,
    pub title: String,
    pub artist: String,
    pub work_key: String,
    pub format_badge: String,
    pub sample_rate: u32,
    pub bit_depth: u16,
    pub res_tier: String,
    pub spec_score: i64,
    #[serde(default)]
    pub folder_path: String,
    #[serde(default)]
    pub cover_path: Option<String>,
    #[serde(default)]
    pub track_count: u32,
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
}

/// Paginated SQLite track slice for zero-OOM 30,000+ track scrolling on 4GB RAM DAPs.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PagedTracksResult {
    pub items: Vec<LocalTrack>,
    pub total: u32,
    pub offset: u32,
    pub limit: u32,
}

/// Paginated SQLite album slice for smooth large-library grids on 4GB RAM DAPs.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PagedAlbumsResult {
    pub items: Vec<LocalAlbum>,
    pub total: u32,
    pub offset: u32,
    pub limit: u32,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LibraryScanSummary {
    pub albums_count: u32,
    pub tracks_count: u32,
    pub scanned_dirs: u32,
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

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LibraryDeleteResult {
    pub deleted_album_id: Option<String>,
    pub deleted_track_id: Option<String>,
    pub album_removed: bool,
    pub files_deleted: u32,
    pub folder_removed: bool,
    pub shared_cue_preserved: bool,
    #[serde(default)]
    pub updated_album: Option<LocalAlbum>,
    #[serde(default)]
    pub deleted_physical_paths: Vec<String>,
    #[serde(default)]
    pub invalidated_cover_uris: Vec<String>,
}

/// Result of one-hand Now Playing local delete (standalone track or whole CUE/ISO album image).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NowPlayingDeleteResult {
    pub scope: String,
    pub removed_track_ids: Vec<String>,
    pub removed_album_ids: Vec<String>,
    pub updated_album: Option<LocalAlbum>,
    pub deleted_physical_paths: Vec<String>,
    pub invalidated_cover_uris: Vec<String>,
    pub files_deleted: u32,
    pub folder_removed: bool,
    pub shared_cue_preserved: bool,
    pub advanced_to_track: Option<LocalTrack>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Playlist {
    pub id: String,
    pub name: String,
    pub track_count: u32,
    pub created_at: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AlbumPlayStat {
    pub album_id: String,
    pub play_count: u32,
    pub last_played_at: i64,
}

/// Per-track aggregated play statistics (`track_play_stats`, Schema v3).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct TrackPlayStat {
    pub track_key: String,
    #[serde(default)]
    pub file_path: String,
    #[serde(default)]
    pub cue_path: Option<String>,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub artist: String,
    #[serde(default)]
    pub album_title: String,
    #[serde(default)]
    pub play_count: u32,
    #[serde(default)]
    pub skip_count: u32,
    #[serde(default)]
    pub last_played_at: i64,
    #[serde(default)]
    pub total_listened_secs: f64,
}

/// Individual track playback history log entry (`play_history_log`, Schema v3).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PlayHistoryEntry {
    #[serde(default)]
    pub id: i64,
    pub track_key: String,
    #[serde(default)]
    pub file_path: String,
    #[serde(default)]
    pub cue_path: Option<String>,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub artist: String,
    #[serde(default)]
    pub album_title: String,
    #[serde(default)]
    pub sample_rate: u32,
    #[serde(default)]
    pub bit_depth: u16,
    #[serde(default)]
    pub format: String,
    #[serde(default)]
    pub played_at: i64,
    #[serde(default)]
    pub listened_secs: f64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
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

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AlbumCoverUpdateResult {
    pub album_id: String,
    pub cover_path: Option<String>,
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
}

// ============================================================================
// Bit-Perfect Audio Path, Hardware DAC Matrix & Playback DTOs (ZERO EQ/DSP)
// ============================================================================

/// Supported RAM ring-buffer preload tiers in MiB for 4GB RAM Android DAPs.
pub const RAM_PRELOAD_TIERS_MB: [u32; 4] = [16, 32, 64, 128];

/// Snap arbitrary `ram_preload_max_mb` input to the nearest valid 4GB-RAM tier (`16/32/64/128`).
pub fn sanitize_ram_preload_mb(requested_mb: u32) -> u32 {
    if requested_mb == 0 {
        return 64;
    }
    let mut best = RAM_PRELOAD_TIERS_MB[0];
    let mut best_diff = requested_mb.abs_diff(best);
    for &tier in &RAM_PRELOAD_TIERS_MB[1..] {
        let diff = requested_mb.abs_diff(tier);
        if diff < best_diff {
            best = tier;
            best_diff = diff;
        }
    }
    best
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AudioDeviceInfo {
    pub id: String,
    pub name: String,
    pub is_default: bool,
    #[serde(default)]
    pub is_usb_dac: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DacCapabilities {
    pub device_id: String,
    pub device_name: String,
    pub exclusive_supported: bool,
    pub supported_sample_rates: Vec<u32>,
    pub supported_bit_depths: Vec<u16>,
    pub max_channels: u16,
    pub supports_multichannel: bool,
    pub dop64_supported: bool,
    pub dop128_supported: bool,
    pub probed_at: i64,
}

/// Hardware audio output capabilities for Android DAP (Built-in Direct DAC + USB-C UAC2).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HardwareAudioCapabilities {
    /// `"builtInDirectDac"` | `"usbUac2Exclusive"` | `"androidTrackFallback"`
    pub active_output_mode: String,
    pub device_id: String,
    pub device_name: String,
    pub is_usb_dac_connected: bool,
    pub usb_vendor_id: Option<u16>,
    pub usb_product_id: Option<u16>,
    pub direct_pcm_supported: bool,
    pub uac2_exclusive_supported: bool,
    pub supported_sample_rates: Vec<u32>,
    pub supported_bit_depths: Vec<u16>,
    pub max_channels: u16,
    pub dop64_supported: bool,
    pub dop128_supported: bool,
    pub dop256_supported: bool,
    pub native_dsd_supported: bool,
    pub routed_sample_rate: u32,
    pub fixed_volume_0db: bool,
    pub dsp_disabled: bool,
    pub probed_at: i64,
    #[serde(default)]
    pub hw_volume_supported: bool,
    #[serde(default)]
    pub hw_volume_cur_db: f32,
    #[serde(default)]
    pub hw_volume_min_db: f32,
    #[serde(default)]
    pub hw_volume_max_db: f32,
    #[serde(default)]
    pub hw_volume_step_db: f32,
    #[serde(default)]
    pub hw_volume_muted: bool,
}

impl Default for HardwareAudioCapabilities {
    fn default() -> Self {
        Self {
            active_output_mode: "builtInDirectDac".to_string(),
            device_id: "builtin-dac".to_string(),
            device_name: "Built-in Direct DAC".to_string(),
            is_usb_dac_connected: false,
            usb_vendor_id: None,
            usb_product_id: None,
            direct_pcm_supported: true,
            uac2_exclusive_supported: false,
            supported_sample_rates: vec![
                44_100, 48_000, 88_200, 96_000, 176_400, 192_000, 352_800, 384_000,
            ],
            supported_bit_depths: vec![16, 24, 32],
            max_channels: 2,
            dop64_supported: false,
            dop128_supported: false,
            dop256_supported: false,
            native_dsd_supported: false,
            routed_sample_rate: 0,
            fixed_volume_0db: true,
            dsp_disabled: true,
            probed_at: 0,
            hw_volume_supported: false,
            hw_volume_cur_db: 0.0,
            hw_volume_min_db: -64.0,
            hw_volume_max_db: 0.0,
            hw_volume_step_db: 0.5,
            hw_volume_muted: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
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
    pub dsp_state: String, // Always "DISABLED"
    pub bit_perfect_active: bool,
    pub exclusive_active: bool,
    pub output_device_id: String,
    pub output_device_name: String,
    pub output_sample_rate: u32,
    pub output_format: String,
    pub output_channels: u16,
}

impl Default for AudioSignalPath {
    fn default() -> Self {
        Self {
            quality: "idle".to_string(),
            summary_label: String::new(),
            source_codec: String::new(),
            source_sample_rate: 0,
            source_bit_depth: 0,
            source_channels: 2,
            source_bitrate_kbps: 0,
            decoder_name: String::new(),
            dsp_state: "DISABLED".to_string(),
            bit_perfect_active: false,
            exclusive_active: false,
            output_device_id: String::new(),
            output_device_name: String::new(),
            output_sample_rate: 0,
            output_format: String::new(),
            output_channels: 2,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlaybackProgressEvent {
    pub position_secs: f64,
    pub duration_secs: f64,
    pub bitrate_kbps: u32,
    pub is_playing: bool,
    /// Read-only digital peak meter telemetry (zero DSP/gain mutation).
    #[serde(default = "default_peak_floor_dbfs")]
    pub peak_left_dbfs: f32,
    /// Read-only digital peak meter telemetry (zero DSP/gain mutation).
    #[serde(default = "default_peak_floor_dbfs")]
    pub peak_right_dbfs: f32,
}

impl Default for PlaybackProgressEvent {
    fn default() -> Self {
        Self {
            position_secs: 0.0,
            duration_secs: 0.0,
            bitrate_kbps: 0,
            is_playing: false,
            peak_left_dbfs: default_peak_floor_dbfs(),
            peak_right_dbfs: default_peak_floor_dbfs(),
        }
    }
}

fn default_peak_floor_dbfs() -> f32 {
    -96.0
}

fn default_auto_audio_device() -> String {
    "auto".to_string()
}

fn default_true() -> bool {
    true
}

fn default_false() -> bool {
    false
}

fn default_dac_lock_delay_ms() -> u32 {
    150
}

fn default_dsd_target_sample_rate() -> u32 {
    0
}

fn default_dsd_output_mode() -> String {
    "dop".to_string()
}

fn default_graceful_stop_mode() -> String {
    "off".to_string()
}

fn default_ram_preload_max_mb() -> u32 {
    64
}

fn default_usb_safe_ceiling_db() -> f32 {
    -24.0
}

fn default_download_dir_android() -> String {
    "/storage/emulated/0/Music/HiResDesk".to_string()
}

fn default_folder_template() -> String {
    "{artist} - {album} [{format}]".to_string()
}

fn default_max_concurrent_downloads() -> u8 {
    1
}

fn default_sync_interval_minutes() -> u32 {
    30
}

fn default_baidu_app_dir_name() -> String {
    "HiResDesk".to_string()
}

fn default_dap_target_root_dir() -> String {
    "Music".to_string()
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
    #[serde(default)]
    pub wasapi_exclusive: bool,
    #[serde(default)]
    pub direct_hardware_active: bool,
    #[serde(default)]
    pub usb_uac2_active: bool,
    #[serde(default = "default_true")]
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
    pub device_fallback_reason: Option<String>,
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
    pub cloud_staged_file_path: Option<String>,
    #[serde(default)]
    pub signal_path: AudioSignalPath,
    pub queue: Vec<LocalTrack>,
    pub queue_index: usize,
    #[serde(default)]
    pub queue_revision: u64,
    #[serde(default)]
    pub queue_total: usize,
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
            volume: 100, // Fixed 0.0 dB digital pass-through on Android DAP
            muted: false,
            loop_mode: "list".to_string(),
            codec_info: String::new(),
            sample_rate: 0,
            bit_depth: 0,
            channels: 2,
            bitrate_kbps: 0,
            wasapi_exclusive: true,
            direct_hardware_active: false,
            usb_uac2_active: false,
            bit_perfect_mode: true,
            dsd_output_mode: default_dsd_output_mode(),
            audio_device: "auto".to_string(),
            configured_device_name: String::new(),
            active_audio_device: default_auto_audio_device(),
            active_device_name: String::new(),
            device_fallback_reason: None,
            playback_error: None,
            buffering: false,
            buffering_text: None,
            graceful_stop_mode: default_graceful_stop_mode(),
            graceful_stop_target_at: None,
            ram_preload_active: false,
            ram_preload_bytes: 0,
            dop_active: false,
            pro_audio_active: false,
            channel_guard_enabled: true,
            channel_guard_active: false,
            channel_guard_note: None,
            cloud_staged_file_path: None,
            signal_path: AudioSignalPath::default(),
            queue: Vec::new(),
            queue_index: 0,
            queue_revision: 0,
            queue_total: 0,
        }
    }
}

/// Application settings — 1:1 desktop backup compatibility + Android DAP pure-reference tuning.
///
/// Architectural Redline #0: ZERO EQ, ZERO DSP, ZERO ReplayGain, ZERO software gain fields.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppSettings {
    #[serde(default = "default_download_dir_android")]
    pub default_download_dir: String,
    #[serde(default = "default_folder_template")]
    pub folder_template: String,
    #[serde(default = "default_max_concurrent_downloads")]
    pub max_concurrent_downloads: u8,
    #[serde(default = "default_true")]
    pub auto_delete_archives: bool,
    #[serde(default = "default_true")]
    pub auto_clean_cloud_temp: bool,
    #[serde(default = "default_sync_interval_minutes")]
    pub sync_interval_minutes: u32,
    #[serde(default = "default_true")]
    pub wasapi_exclusive: bool,
    #[serde(default = "default_true")]
    pub bit_perfect_mode: bool,
    #[serde(default = "default_auto_audio_device")]
    pub audio_device_id: String,
    #[serde(default)]
    pub audio_device_name: Option<String>,
    #[serde(default = "default_true")]
    pub auto_switch_usb_dac: bool,
    #[serde(default = "default_dac_lock_delay_ms")]
    pub dac_lock_delay_ms: u32,
    #[serde(default = "default_dsd_target_sample_rate")]
    pub dsd_target_sample_rate: u32,
    #[serde(default)]
    pub extra_library_dirs: Vec<String>,
    #[serde(default = "default_baidu_app_dir_name")]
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
    pub media_keys_enabled: bool,
    #[serde(default)]
    pub close_to_background: bool,
    /// `"dop"` (default) | `"native"` | `"pcm"`
    #[serde(default = "default_dsd_output_mode")]
    pub dsd_output_mode: String,
    /// RAM ring buffer preload ceiling in MiB: supported tiers `16 | 32 | 64 (default) | 128`.
    #[serde(default = "default_ram_preload_max_mb")]
    pub ram_preload_max_mb: u32,
    #[serde(default = "default_true")]
    pub anti_pop_drain_enabled: bool,
    #[serde(default = "default_true")]
    pub channel_guard_enabled: bool,
    /// V02 Pure Black zero-overdraw blind-operation theme (`#000000`).
    #[serde(default = "default_false")]
    pub pure_black_theme: bool,
    /// V06 4.7-inch one-hand bottom thumb-arc search & filter dock.
    #[serde(default = "default_false")]
    pub bottom_thumb_mode: bool,
    /// V08 Split-deck simultaneous cover transport + album tracklist mode.
    #[serde(default = "default_false")]
    pub split_deck_mode: bool,
    /// V02 Zero-image ultra-fast 30,000-track list mode.
    #[serde(default = "default_false")]
    pub zero_image_track_mode: bool,
    /// Read-only digital peak dBFS meter display toggle (zero DSP).
    #[serde(default = "default_false")]
    pub peak_meter_enabled: bool,
    /// Power-user two-tap quick delete on Now Playing stage for standalone local files.
    #[serde(default = "default_false")]
    pub quick_now_playing_delete: bool,
    /// Optional preferred root path on MicroSD or Internal storage.
    #[serde(default)]
    pub preferred_storage_root: Option<String>,
    /// High-sensitivity IEM hearing safety valve: clamp unknown USB DACs to safe hardware dB on first plug.
    #[serde(default = "default_true")]
    pub usb_hw_volume_guard_enabled: bool,
    /// Safe hardware attenuation ceiling (dB, negative) applied on first plug when guard is enabled.
    #[serde(default = "default_usb_safe_ceiling_db")]
    pub usb_hw_volume_safe_ceiling_db: f32,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            default_download_dir: default_download_dir_android(),
            folder_template: default_folder_template(),
            max_concurrent_downloads: default_max_concurrent_downloads(),
            auto_delete_archives: true,
            auto_clean_cloud_temp: true,
            sync_interval_minutes: default_sync_interval_minutes(),
            wasapi_exclusive: true,
            bit_perfect_mode: true,
            audio_device_id: default_auto_audio_device(),
            audio_device_name: None,
            auto_switch_usb_dac: true,
            dac_lock_delay_ms: default_dac_lock_delay_ms(),
            dsd_target_sample_rate: default_dsd_target_sample_rate(),
            extra_library_dirs: Vec::new(),
            baidu_app_dir_name: default_baidu_app_dir_name(),
            preferred_dap_device_id: None,
            dap_target_storage_id: None,
            dap_target_root_dir: default_dap_target_root_dir(),
            dap_custom_roots: Vec::new(),
            auto_sync_downloads_to_dap: false,
            auto_fetch_online_covers: true,
            media_keys_enabled: true,
            close_to_background: false,
            dsd_output_mode: default_dsd_output_mode(),
            ram_preload_max_mb: default_ram_preload_max_mb(),
            anti_pop_drain_enabled: true,
            channel_guard_enabled: true,
            pure_black_theme: false,
            bottom_thumb_mode: false,
            split_deck_mode: false,
            zero_image_track_mode: false,
            peak_meter_enabled: false,
            quick_now_playing_delete: false,
            preferred_storage_root: None,
            usb_hw_volume_guard_enabled: true,
            usb_hw_volume_safe_ceiling_db: default_usb_safe_ceiling_db(),
        }
    }
}

// ============================================================================
// Offline Master Purity, 0-48kHz FFT Ultrasonic Spectrum, Waveform & Media DTOs
// ============================================================================

/// Read-only offline 1024-pt Radix-2 FFT ultrasonic spectrum analysis report.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UltrasonicSpectrumReport {
    /// 48 display bins spanning `0 Hz .. max_freq_hz`, clamped to `[-120.0, 0.0]`.
    pub bins_dbfs: Vec<f64>,
    pub max_freq_hz: u32,
    pub nyquist_hz: u32,
    pub cutoff_freq_hz: Option<u32>,
    #[serde(default)]
    pub f_cut_khz: Option<f64>,
    pub audible_band_mean_dbfs: f64,
    pub ultrasonic_band_mean_dbfs: Option<f64>,
    #[serde(default)]
    pub ultrasonic_floor_dbfs: Option<f64>,
    /// `"nativeHiRes"` | `"suspectedUpsample"` | `"redBook44k"` | `"dsdNative1Bit"` | `"lossyTranscode"`
    pub verdict: String,
    pub verdict_label: String,
}

/// Read-only audiophile master purity & file integrity forensic report.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MasterPurityReport {
    pub file_path: String,
    pub format: String,
    pub container_bit_depth: u16,
    pub effective_bit_depth: u16,
    /// `"trueMaster"` | `"paddedContainer"` | `"dsd1Bit"` | `"standardLossless"` | `"lossy"` | `"corrupted"`
    pub purity_verdict: String,
    pub purity_label: String,
    pub sample_rate: u32,
    pub channels: u16,
    pub total_frames: u64,
    pub dynamic_range_dr: Option<u8>,
    pub peak_dbfs: Option<f64>,
    pub rms_dbfs: Option<f64>,
    pub clipped_samples: u64,
    pub integrity_ok: bool,
    pub integrity_detail: String,
    #[serde(default, alias = "spectrum")]
    pub ultrasonic_spectrum: Option<UltrasonicSpectrumReport>,
}

/// Single mastering edition acoustic profile inside [`EditionDiffReport`].
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EditionDiffSlotReport {
    pub label: String,
    pub title: String,
    pub file_path: String,
    pub format: String,
    pub sample_rate: u32,
    pub channels: u16,
    pub container_bit_depth: u16,
    pub effective_bit_depth: u16,
    pub is_zero_padded_fake_bit_depth: bool,
    pub purity_verdict: String,
    pub purity_label: String,
    pub dr_value: Option<u8>,
    pub peak_dbfs: Option<f64>,
    pub rms_dbfs: Option<f64>,
    pub crest_db: Option<f64>,
    pub clipped_samples: u64,
    pub cutoff_freq_hz: Option<u32>,
    pub max_freq_hz: u32,
    pub bins_dbfs: Vec<f64>,
}

/// Side-by-side Mastering Edition Diff report with coaxial 48-bin spectrum overlay.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EditionDiffReport {
    pub slot_a: EditionDiffSlotReport,
    pub slot_b: EditionDiffSlotReport,
    pub shared_max_freq_hz: u32,
    pub aligned_bins_a: Vec<f64>,
    pub aligned_bins_b: Vec<f64>,
    pub dr_delta: i32,
    pub rms_delta_db: Option<f64>,
    pub clip_delta: i64,
    pub summary_verdict: String,
}

/// Millisecond-precision audiophile bookmark anchor persisted in SQLite `track_bookmarks`.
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

/// Per-track acoustic dynamic range row inside [`AlbumDrReport`].
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AlbumDrTrackRow {
    pub track_id: String,
    pub disc_no: u32,
    pub track_no: u32,
    pub title: String,
    pub duration_secs: f64,
    pub format: String,
    pub sample_rate: u32,
    pub container_bit_depth: u16,
    pub effective_bit_depth: u16,
    pub dr_value: Option<u8>,
    pub peak_dbfs: Option<f64>,
    pub rms_dbfs: Option<f64>,
    pub clipped_samples: u64,
}

/// Live progress event emitted during offline Album DR acoustic measurement.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AlbumDrProgressEvent {
    pub album_id: String,
    pub done: u32,
    pub total: u32,
    pub current_track: String,
    pub running: bool,
}

/// Complete offline Album DR acoustic archive & monospace `DR_Report.txt` export payload.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AlbumDrReport {
    pub album_id: String,
    pub album_title: String,
    pub artist: String,
    pub folder_path: String,
    pub format_summary: String,
    pub official_album_dr: u8,
    pub mean_dr: f64,
    pub min_dr: u8,
    pub max_dr: u8,
    pub scanned_tracks: u32,
    pub total_tracks: u32,
    pub cancelled: bool,
    pub tracks: Vec<AlbumDrTrackRow>,
    pub report_text: String,
}

/// 128-bar acoustic waveform peak envelope returned to the Now Playing scrub rail.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WaveformEnvelope {
    pub file_path: String,
    pub peaks: Vec<f32>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LyricLine {
    pub time_secs: f64,
    pub text: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BookletImageItem {
    pub path: String,
    pub file_name: String,
    pub size_bytes: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BookletPdfItem {
    pub path: String,
    pub file_name: String,
    pub size_bytes: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TrackMediaAssets {
    pub track_id: String,
    pub synced_lyrics: Vec<LyricLine>,
    pub plain_lyrics: Option<String>,
    /// `"lrcFile"` | `"embedded"` | `"onlineCache"` | `"onlineLrclib"`
    pub lyric_source: Option<String>,
    pub booklet_images: Vec<BookletImageItem>,
    #[serde(default)]
    pub booklet_pdfs: Vec<BookletPdfItem>,
    #[serde(default)]
    pub lyric_offset_ms: i64,
    #[serde(default)]
    pub can_save_lrc_to_album: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RipLogEntry {
    pub file_name: String,
    pub path: String,
    pub size_bytes: u64,
    pub ripper: String,
    pub encoding: String,
    pub content: String,
}

// ============================================================================
// Pressing A/B Reference Comparator DTOs (Zero Gain / Zero EQ)
// ============================================================================

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AbCompareSlot {
    pub track: LocalTrack,
    pub edition_label: String,
    pub spec_badge: String,
    pub ram_ready: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AbCompareState {
    pub active: bool,
    pub slot_a: Option<AbCompareSlot>,
    pub slot_b: Option<AbCompareSlot>,
    pub current_slot: String,
    pub display_channel: String,
    pub blind_mode: bool,
    pub blind_revealed: bool,
    pub blind_swapped: bool,
    #[serde(default)]
    pub abx_mode: bool,
    #[serde(default)]
    pub abx_active_source: String,
    #[serde(default)]
    pub abx_trials: u32,
    #[serde(default)]
    pub abx_hits: u32,
    #[serde(default)]
    pub abx_revealed_x: Option<String>,
    #[serde(default)]
    pub abx_last_guess_correct: Option<bool>,
}

impl Default for AbCompareState {
    fn default() -> Self {
        Self {
            active: false,
            slot_a: None,
            slot_b: None,
            current_slot: "A".to_string(),
            display_channel: "A".to_string(),
            blind_mode: false,
            blind_revealed: false,
            blind_swapped: false,
            abx_mode: false,
            abx_active_source: "A".to_string(),
            abx_trials: 0,
            abx_hits: 0,
            abx_revealed_x: None,
            abx_last_guess_correct: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AbSwitchPlan {
    pub target_track: LocalTrack,
    pub seek_position_secs: f64,
    pub target_slot: String,
    pub state: AbCompareState,
}

// ============================================================================
// Lossless CUE Splitter & SACD ISO Extractor Toolbox DTOs
// ============================================================================

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CueSplitTrackItem {
    pub track_no: u32,
    pub title: String,
    pub artist: String,
    pub start_secs: f64,
    pub end_secs: f64,
    pub duration_secs: f64,
    pub sector_aligned: bool,
    pub output_filename: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CueSplitPreview {
    pub cue_path: String,
    pub audio_path: String,
    pub album_title: String,
    pub artist: String,
    pub source_format: String,
    pub sample_rate: u32,
    pub bit_depth: u16,
    pub channels: u16,
    pub default_output_dir: String,
    pub tracks: Vec<CueSplitTrackItem>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CueSplitProgressEvent {
    pub running: bool,
    pub cue_path: String,
    pub current_track: String,
    pub tracks_done: u32,
    pub tracks_total: u32,
    pub progress: f64,
    pub cancelled: bool,
    pub message: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CueSplitResult {
    pub cue_path: String,
    pub output_dir: String,
    pub files_written: Vec<String>,
    pub tracks_split: u32,
    pub bytes_written: u64,
    pub imported_album_count: u32,
    pub cancelled: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SacdIsoTrackInfo {
    pub track_no: u32,
    pub title: String,
    pub artist: String,
    pub start_lsn: u32,
    pub sector_count: u32,
    pub duration_secs: f64,
    pub sample_rate: u32,
    pub channels: u16,
    pub is_dst: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SacdIsoDiscInfo {
    pub iso_path: String,
    pub album_title: String,
    pub artist: String,
    pub catalog_number: String,
    pub is_dst: bool,
    pub tracks: Vec<SacdIsoTrackInfo>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SacdExtractProgressEvent {
    pub running: bool,
    pub iso_path: String,
    pub current_track: String,
    pub tracks_done: u32,
    pub tracks_total: u32,
    pub progress: f64,
    pub cancelled: bool,
    pub message: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SacdExtractResult {
    pub iso_path: String,
    pub output_dir: String,
    pub files_written: Vec<String>,
    pub tracks_extracted: u32,
    pub bytes_written: u64,
    pub cancelled: bool,
}

// ============================================================================
// Dual Storage (Internal UFS + MicroSD TF), POSIX Junk Cleaner & LAN Sync DTOs
// ============================================================================

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DualStorageVolume {
    pub id: String,
    pub name: String,
    /// `"internal"` | `"sdCard"` | `"custom"`
    pub kind: String,
    pub root_path: String,
    pub music_path: String,
    pub total_bytes: u64,
    pub free_bytes: u64,
    pub used_bytes: u64,
    pub is_removable: bool,
    pub is_writable: bool,
    pub is_primary_target: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DualStorageSnapshot {
    pub volumes: Vec<DualStorageVolume>,
    pub default_download_dir: String,
    pub library_roots: Vec<String>,
    pub has_all_files_permission: bool,
    pub junk_file_count: u32,
    pub junk_total_bytes: u64,
    pub total_albums: u32,
    pub total_tracks: u32,
    pub scanned_at: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JunkCleanupProgress {
    pub running: bool,
    pub deleted: u32,
    pub done: u32,
    pub total: u32,
    pub failed: u32,
    pub freed_bytes: u64,
    pub progress: f64,
    pub cancelled: bool,
    pub message: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JunkCleanupResult {
    pub deleted_count: u32,
    pub failed_count: u32,
    pub freed_bytes: u64,
    pub elapsed_ms: u64,
    pub cancelled: bool,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LanSyncStatus {
    pub running: bool,
    pub bind_addr: String,
    pub listen_port: u16,
    pub advertised_url: Option<String>,
    pub target_music_dir: String,
    pub received_files: u32,
    pub received_albums: u32,
    pub bytes_received: u64,
    pub speed_bytes_per_sec: u64,
    pub current_file: Option<String>,
    #[serde(default)]
    pub last_client_ip: Option<String>,
    pub last_error: Option<String>,
}

impl Default for LanSyncStatus {
    fn default() -> Self {
        Self {
            running: false,
            bind_addr: "0.0.0.0:28920".to_string(),
            listen_port: 28920,
            advertised_url: None,
            target_music_dir: default_download_dir_android(),
            received_files: 0,
            received_albums: 0,
            bytes_received: 0,
            speed_bytes_per_sec: 0,
            current_file: None,
            last_client_ip: None,
            last_error: None,
        }
    }
}

// ============================================================================
// Cross-Platform Backup (.hiresbackup) & GitHub APK Updater DTOs
// ============================================================================

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupPlaylistEntry {
    pub name: String,
    #[serde(default)]
    pub track_paths: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LibraryBackupBundle {
    pub format_version: u32,
    #[serde(default)]
    pub exported_at: i64,
    pub settings: AppSettings,
    #[serde(default)]
    pub favorite_album_folders: Vec<String>,
    #[serde(default)]
    pub favorite_track_paths: Vec<String>,
    #[serde(default)]
    pub playlists: Vec<BackupPlaylistEntry>,
    #[serde(default)]
    pub site_rules_json: Option<String>,
    #[serde(default)]
    pub album_play_stats: Vec<AlbumPlayStat>,
    #[serde(default)]
    pub track_play_stats: Vec<TrackPlayStat>,
    #[serde(default)]
    pub play_history: Vec<PlayHistoryEntry>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupRestoreSummary {
    pub restored_favorites: u32,
    pub restored_playlists: u32,
    pub restored_tracks_linked: u32,
    pub settings_restored: bool,
    #[serde(default)]
    pub restored_play_stats: usize,
    #[serde(default)]
    pub restored_history_entries: usize,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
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
    /// `"checking"` | `"upToDate"` | `"downloading"` | `"verifying"` | `"applying"` | `"restarting"` | `"failed"`
    pub stage: String,
    pub progress: f64,
    pub downloaded_bytes: u64,
    pub total_bytes: u64,
    pub speed_bytes_per_sec: u64,
    pub current_version: String,
    pub latest_version: Option<String>,
    pub message: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_settings_defaults_enforce_4gb_ram_and_zero_eq() {
        let s = AppSettings::default();
        assert_eq!(s.ram_preload_max_mb, 64);
        assert_eq!(s.dsd_output_mode, "dop");
        assert!(s.bit_perfect_mode);
        assert!(s.anti_pop_drain_enabled);
        assert!(!s.pure_black_theme);
        assert!(!s.bottom_thumb_mode);
        assert!(!s.split_deck_mode);
        assert!(!s.peak_meter_enabled);
        assert!(!s.quick_now_playing_delete);

        let json = serde_json::to_string(&s).unwrap();
        assert!(json.contains("\"ramPreloadMaxMb\":64"));
        assert!(json.contains("\"dsdOutputMode\":\"dop\""));
        assert!(json.contains("\"peakMeterEnabled\":false"));
        assert!(json.contains("\"quickNowPlayingDelete\":false"));
        assert!(!json.to_ascii_lowercase().contains("replaygain"));
        assert!(!json.to_ascii_lowercase().contains("equalizer"));

        // Ensure partial desktop backup JSON deserializes cleanly with DAP defaults
        let partial: AppSettings = serde_json::from_str(r#"{"autoDeleteArchives":false}"#).unwrap();
        assert!(!partial.auto_delete_archives);
        assert_eq!(partial.ram_preload_max_mb, 64);
        assert_eq!(partial.dsd_output_mode, "dop");
        assert!(!partial.peak_meter_enabled);
        assert!(!partial.quick_now_playing_delete);
    }

    #[test]
    fn v4_dtos_serialize_with_flattened_album_and_camel_case_fields() {
        let enriched = EnrichedLocalAlbum {
            album: LocalAlbum {
                id: "alb-v4".to_string(),
                title: "Kind of Blue".to_string(),
                artist: "Miles Davis".to_string(),
                format_badge: "SACD ISO".to_string(),
                sample_rate: 2_822_400,
                bit_depth: 1,
                cover_path: None,
                cover_updated_at: 0,
                folder_path: "/storage/SD/SACD".to_string(),
                track_count: 5,
                total_duration_secs: 2700.0,
                is_favorite: true,
                added_at: 1_700_000_000,
            },
            disc_count: 2,
            release_year: Some(1959),
            edition: "MoFi SACD".to_string(),
            work_key: "miles_kob".to_string(),
            album_artist: "Miles Davis".to_string(),
            source_type: "sacd_iso".to_string(),
            res_tier: "sacd_iso".to_string(),
            container: "sacd_dst".to_string(),
            ..Default::default()
        };
        let val = serde_json::to_value(&enriched).unwrap();
        assert_eq!(val["id"], "alb-v4");
        assert_eq!(val["formatBadge"], "SACD ISO");
        assert_eq!(val["discCount"], 2);
        assert_eq!(val["releaseYear"], 1959);
        assert_eq!(val["workKey"], "miles_kob");
        assert_eq!(val["resTier"], "sacd_iso");

        let digest = OwnedAlbumDigest {
            album_id: "alb-v4".to_string(),
            title: "Kind of Blue".to_string(),
            artist: "Miles Davis".to_string(),
            work_key: "miles_kob".to_string(),
            format_badge: "SACD ISO".to_string(),
            sample_rate: 2_822_400,
            bit_depth: 1,
            res_tier: "sacd_iso".to_string(),
            spec_score: 128_224_001,
            folder_path: "/storage/SD/SACD".to_string(),
            cover_path: None,
            track_count: 5,
        };
        let digest_val = serde_json::to_value(&digest).unwrap();
        assert_eq!(digest_val["albumId"], "alb-v4");
        assert_eq!(digest_val["specScore"], 128_224_001);

        let np_del = NowPlayingDeleteResult {
            scope: "singleTrack".to_string(),
            removed_track_ids: vec!["t-1".to_string()],
            removed_album_ids: Vec::new(),
            updated_album: Some(enriched.album.clone()),
            deleted_physical_paths: vec!["/storage/SD/01.flac".to_string()],
            invalidated_cover_uris: vec!["audio-cover://%2Fstorage%2FSD%2F01.flac".to_string()],
            files_deleted: 1,
            folder_removed: false,
            shared_cue_preserved: false,
            advanced_to_track: None,
        };
        let np_val = serde_json::to_value(&np_del).unwrap();
        assert_eq!(np_val["scope"], "singleTrack");
        assert_eq!(np_val["filesDeleted"], 1);
        assert!(np_val["updatedAlbum"].is_object());
    }

    #[test]
    fn sanitize_ram_preload_snaps_to_supported_tiers() {
        assert_eq!(sanitize_ram_preload_mb(0), 64);
        assert_eq!(sanitize_ram_preload_mb(8), 16);
        assert_eq!(sanitize_ram_preload_mb(16), 16);
        assert_eq!(sanitize_ram_preload_mb(32), 32);
        assert_eq!(sanitize_ram_preload_mb(64), 64);
        assert_eq!(sanitize_ram_preload_mb(128), 128);
        assert_eq!(sanitize_ram_preload_mb(512), 128);
    }

    #[test]
    fn master_purity_report_serializes_ultrasonic_spectrum_and_accepts_desktop_alias() {
        let report = MasterPurityReport {
            file_path: "/storage/emulated/0/Music/test.flac".to_string(),
            format: "FLAC".to_string(),
            container_bit_depth: 24,
            effective_bit_depth: 24,
            purity_verdict: "trueMaster".to_string(),
            purity_label: "真母带 PASS".to_string(),
            sample_rate: 96_000,
            channels: 2,
            total_frames: 96_000,
            dynamic_range_dr: Some(12),
            peak_dbfs: Some(-0.4),
            rms_dbfs: Some(-14.2),
            clipped_samples: 0,
            integrity_ok: true,
            integrity_detail: "OK".to_string(),
            ultrasonic_spectrum: Some(UltrasonicSpectrumReport {
                bins_dbfs: vec![-20.0; 48],
                max_freq_hz: 48_000,
                nyquist_hz: 48_000,
                cutoff_freq_hz: Some(42_000),
                f_cut_khz: Some(42.0),
                audible_band_mean_dbfs: -24.5,
                ultrasonic_band_mean_dbfs: Some(-58.0),
                ultrasonic_floor_dbfs: Some(-62.0),
                verdict: "nativeHiRes".to_string(),
                verdict_label: "原生 Hi-Res".to_string(),
            }),
        };

        let val = serde_json::to_value(&report).unwrap();
        assert!(val["ultrasonicSpectrum"].is_object());
        assert_eq!(val["ultrasonicSpectrum"]["verdict"], "nativeHiRes");

        // Verify alias "spectrum" from desktop payloads still deserializes
        let desktop_json = r#"{
            "filePath": "a.flac",
            "format": "FLAC",
            "containerBitDepth": 24,
            "effectiveBitDepth": 24,
            "purityVerdict": "trueMaster",
            "purityLabel": "PASS",
            "sampleRate": 96000,
            "channels": 2,
            "totalFrames": 1000,
            "clippedSamples": 0,
            "integrityOk": true,
            "integrityDetail": "ok",
            "spectrum": {
                "binsDbfs": [-30.0],
                "maxFreqHz": 48000,
                "nyquistHz": 48000,
                "audibleBandMeanDbfs": -30.0,
                "verdict": "nativeHiRes",
                "verdictLabel": "Native"
            }
        }"#;
        let parsed: MasterPurityReport = serde_json::from_str(desktop_json).unwrap();
        assert!(parsed.ultrasonic_spectrum.is_some());
    }

    #[test]
    fn event_sink_is_object_safe() {
        let sink: std::sync::Arc<dyn EventSink> = std::sync::Arc::new(NoopEventSink);
        emit_event(
            sink.as_ref(),
            "test:topic",
            &AlbumPlayStat {
                album_id: "alb-1".to_string(),
                play_count: 1,
                last_played_at: 100,
            },
        );
    }

    #[test]
    fn backup_bundle_v1_backward_compat_defaults_play_stats_and_history() {
        let legacy_json = r#"{
            "formatVersion": 1,
            "exportedAt": 1700000000,
            "settings": {},
            "favoriteAlbumFolders": ["/storage/SD/AlbumA"],
            "favoriteTrackPaths": [],
            "playlists": []
        }"#;
        let bundle: LibraryBackupBundle = serde_json::from_str(legacy_json).unwrap();
        assert_eq!(bundle.format_version, 1);
        assert!(bundle.album_play_stats.is_empty());
        assert!(bundle.track_play_stats.is_empty());
        assert!(bundle.play_history.is_empty());

        let summary_json = r#"{
            "restoredFavorites": 2,
            "restoredPlaylists": 1,
            "restoredTracksLinked": 5,
            "settingsRestored": true
        }"#;
        let summary: BackupRestoreSummary = serde_json::from_str(summary_json).unwrap();
        assert_eq!(summary.restored_play_stats, 0);
        assert_eq!(summary.restored_history_entries, 0);
    }
}
