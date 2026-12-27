//! 4GB-RAM-tuned SQLite WAL persistence layer for HiResDesk Android DAP.
//!
//! - Uses strict 4 MiB SQLite page cache (`PRAGMA cache_size = -4000;`), WAL mode,
//!   `synchronous = NORMAL`, and `temp_store = MEMORY`.
//! - All credentials and archive passwords are encrypted at rest via
//!   [`crate::crypto_keystore::encrypt_secret`] / [`crate::crypto_keystore::decrypt_secret`]
//!   (Android Keystore TEE `ks:v1:` in production).
//! - Exposes cursor/offset paginated queries (`list_tracks_paged`, `list_albums_paged`)
//!   so 30,000+ track libraries on 1TB MicroSD cards never exhaust 4GB DAP memory.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use chrono::Utc;
use once_cell::sync::Lazy;
use rusqlite::{params, Connection, OpenFlags, OptionalExtension};
use uuid::Uuid;

use crate::audio::pinyin_sort::{
    compute_alpha_bucket, compute_alpha_bucket_str, compute_pinyin_sort_key,
};
use crate::crypto_keystore;
use crate::error::{AppError, AppResult};
use crate::models::{
    sanitize_ram_preload_mb, AlbumPlayStat, AppSettings, DownloadTask, EnrichedLocalAlbum,
    LocalAlbum, LocalTrack, OwnedAlbumDigest, PagedTracksResult, PlayHistoryEntry, Playlist,
    TaskStage, TrackPlayStat,
};

const DEFAULT_PAGE_LIMIT: u32 = 100;
const MAX_PAGE_LIMIT: u32 = 500;
const TRACK_ID_BATCH_CHUNK: usize = 500;
const WAVEFORM_CACHE_MAX_ROWS: i64 = 2_000;
const PLAY_HISTORY_LOG_MAX_ROWS: i64 = 2_000;

const ALBUM_SELECT_COLUMNS: &str =
    "la.id, la.title, la.artist, la.format_badge, la.sample_rate, la.bit_depth, \
     la.cover_path, la.cover_updated_at, la.folder_path, la.track_count, la.total_duration_secs, \
     la.is_favorite, la.added_at";

const ALBUM_ENRICHED_SELECT_COLUMNS: &str =
    "la.id, la.title, la.artist, la.format_badge, la.sample_rate, la.bit_depth, \
     la.cover_path, la.cover_updated_at, la.folder_path, la.track_count, la.total_duration_secs, \
     la.is_favorite, la.added_at, \
     la.disc_count, la.release_year, la.edition, la.work_key, la.album_artist, \
     la.source_type, la.res_tier, la.container, la.composer, la.label, la.catalog_no, \
     la.official_dr";

const ALBUM_BRIEF_SELECT_COLUMNS: &str =
    "la.id, la.title, la.artist, la.album_artist, la.format_badge, la.sample_rate, la.bit_depth, \
     la.cover_path, la.cover_updated_at, la.folder_path, la.track_count, la.total_duration_secs, \
     la.is_favorite, la.added_at, la.edition, la.release_year, la.disc_count, la.source_type, \
     la.work_key, la.res_tier, la.container, la.title_alpha_bucket, la.artist_alpha_bucket, \
     la.composer, la.label, la.catalog_no, la.official_dr";

const TRACK_SELECT_COLUMNS: &str =
    "lt.id, lt.album_id, lt.disc_no, lt.track_no, lt.title, lt.artist, \
     lt.file_path, lt.cue_path, lt.start_secs, lt.end_secs, lt.duration_secs, \
     lt.format, lt.sample_rate, lt.bit_depth, lt.channels, lt.bitrate_kbps, \
     lt.is_favorite, COALESCE(NULLIF(lt.cover_path, ''), la.cover_path)";

/// Lightweight single-row album metadata DTO (Schema v3) for fast playback service lookups.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalAlbumBriefRow {
    pub id: String,
    pub title: String,
    pub artist: String,
    pub album_artist: String,
    pub format_badge: String,
    pub sample_rate: u32,
    pub bit_depth: u16,
    pub cover_path: Option<String>,
    pub cover_updated_at: i64,
    pub folder_path: String,
    pub track_count: u32,
    pub total_duration_secs: f64,
    pub is_favorite: bool,
    pub added_at: i64,
    pub edition: String,
    pub release_year: Option<i32>,
    pub disc_count: u32,
    pub source_type: String,
    pub work_key: String,
    pub res_tier: String,
    pub container: String,
    pub title_alpha_bucket: String,
    pub artist_alpha_bucket: String,
    #[serde(default)]
    pub composer: String,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub catalog_no: String,
    #[serde(default)]
    pub official_dr: u8,
}

/// Aggregated artist row (Schema v3) for paginated artist directory.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ArtistSummaryRow {
    pub artist: String,
    pub artist_sort_key: String,
    pub artist_alpha_bucket: String,
    pub album_count: u32,
    pub track_count: u32,
    pub total_duration_secs: f64,
    pub cover_path: Option<String>,
    pub max_sample_rate: u32,
    pub max_bit_depth: u16,
}

/// Alias matching the Kotlin `LibraryArtistSummary` DTO name for paginated artist directory queries.
pub type LibraryArtistSummary = ArtistSummaryRow;

/// Incremental directory scan cache entry (`scan_dir_cache`, Schema v3).
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScanDirCacheRow {
    pub dir_path: String,
    pub dir_mtime_secs: i64,
    pub dir_mtime_nanos: i64,
    pub file_count: i64,
    pub total_bytes: i64,
    pub last_scan_generation: i64,
    pub cached_sacd_json: Option<String>,
}

/// Persisted decoded waveform cache entry (`waveform_cache`, Schema v3).
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WaveformCacheRow {
    pub cache_key: String,
    pub file_path: String,
    pub cue_path: Option<String>,
    pub start_secs: f64,
    pub end_secs: Option<f64>,
    pub mtime_secs: i64,
    pub size_bytes: i64,
    pub bars_json: String,
    pub updated_at: i64,
}

/// Per-track aggregated play statistics (`track_play_stats`, Schema v3).
pub type TrackPlayStatRow = TrackPlayStat;

/// Individual track playback history log entry (`play_history_log`, Schema v3).
pub type PlayHistoryEntryRow = PlayHistoryEntry;

/// Atomic batch inputs for [`Database::apply_listening_journal_merge_tx`].
#[derive(Debug, Clone, Default)]
pub struct JournalMergeOps {
    pub favorite_track_ids: Vec<String>,
    pub favorite_album_ids: Vec<String>,
    pub playlists: Vec<(String, Vec<String>)>,
    pub track_play_stats: Vec<TrackPlayStat>,
    pub album_play_stats: Vec<AlbumPlayStat>,
    pub lyric_offsets: Vec<(String, i64, i64)>,
    pub album_official_drs: Vec<(String, u8)>,
    pub track_bookmarks: Vec<(String, f64, String, i64, i64)>,
}

/// Optional Schema v3 metadata sidecar for album upserts without requiring `models.rs` changes.
#[derive(Debug, Clone, Default)]
pub struct AlbumV3Meta<'a> {
    pub album_artist: &'a str,
    pub edition: &'a str,
    pub release_year: Option<i32>,
    pub disc_count: u32,
    pub source_type: &'a str,
    pub work_key: &'a str,
    pub res_tier: &'a str,
    pub container: &'a str,
    pub composer: &'a str,
    pub label: &'a str,
    pub catalog_no: &'a str,
    pub scan_generation: i64,
}

/// Compute a normalized lowercase Pinyin/Romaji sort key, falling back to lowercase text for symbol-only names.
fn compute_nonempty_sort_key(input: &str) -> String {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let key = compute_pinyin_sort_key(trimmed);
    if key.is_empty() {
        trimmed.to_lowercase()
    } else {
        key
    }
}

/// Compute canonical `'A'..='Z'` or `'#'` alpha bucket string via `pinyin_sort`.
fn compute_bucket_string(input: &str) -> String {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return "#".to_string();
    }
    let b = compute_alpha_bucket_str(trimmed);
    if b.is_empty() {
        "#".to_string()
    } else {
        b
    }
}

/// Classify resolution tier (`cd` | `hires` | `ultra` | `dxd` | `dsd64` | `dsd128` | `dsd256_plus` | `sacd_iso`).
pub fn classify_res_tier(
    format_or_badge: &str,
    sample_rate: u32,
    bit_depth: u16,
    cue_path: Option<&str>,
    file_path: Option<&str>,
    source_type: Option<&str>,
) -> &'static str {
    let upper = format_or_badge.to_ascii_uppercase();
    let fp_low = file_path.unwrap_or("").to_ascii_lowercase();
    let cue_low = cue_path.unwrap_or("").to_ascii_lowercase();
    let is_sacd_source = source_type
        .map(|s| s.eq_ignore_ascii_case("sacd_iso") || s.eq_ignore_ascii_case("sacd"))
        .unwrap_or(false)
        || upper.contains("SACD")
        || upper.contains("ISO")
        || fp_low.ends_with(".iso")
        || fp_low.starts_with("sacd-iso://")
        || cue_low.starts_with("sacd-iso://")
        || cue_low.starts_with("sacd://");
    if is_sacd_source {
        return "sacd_iso";
    }

    let is_dsd = upper.contains("DSD")
        || upper.contains("DSF")
        || upper.contains("DFF")
        || upper.contains("DST")
        || fp_low.ends_with(".dsf")
        || fp_low.ends_with(".dff")
        || sample_rate >= 2_822_400;
    if is_dsd {
        if sample_rate >= 11_289_600
            || upper.contains("DSD256")
            || upper.contains("DSD512")
            || upper.contains("DSD1024")
        {
            return "dsd256_plus";
        }
        if sample_rate >= 5_644_800 || upper.contains("DSD128") {
            return "dsd128";
        }
        return "dsd64";
    }

    if sample_rate >= 352_800 || upper.contains("DXD") {
        return "dxd";
    }
    if sample_rate >= 176_400 {
        return "ultra";
    }
    if sample_rate >= 88_200 || bit_depth >= 24 {
        return "hires";
    }
    "cd"
}

/// Classify container group (`flac` | `wav_aiff` | `dsf_dff` | `sacd_dst` | `alac_m4a` | `lossy`).
pub fn classify_container(
    format_or_badge: &str,
    file_path: Option<&str>,
    source_type: Option<&str>,
) -> &'static str {
    let upper = format_or_badge.to_ascii_uppercase();
    let fp_low = file_path.unwrap_or("").to_ascii_lowercase();
    let is_sacd = source_type
        .map(|s| s.eq_ignore_ascii_case("sacd_iso") || s.eq_ignore_ascii_case("sacd"))
        .unwrap_or(false)
        || upper.contains("DST")
        || upper.contains("SACD")
        || upper.contains("ISO")
        || fp_low.ends_with(".iso")
        || fp_low.starts_with("sacd-iso://");
    if is_sacd {
        return "sacd_dst";
    }
    if upper.contains("DSF")
        || upper.contains("DFF")
        || upper.contains("DSD")
        || fp_low.ends_with(".dsf")
        || fp_low.ends_with(".dff")
    {
        return "dsf_dff";
    }
    if upper.contains("FLAC") || fp_low.ends_with(".flac") {
        return "flac";
    }
    if upper.contains("WAV")
        || upper.contains("AIFF")
        || upper.contains("AIF")
        || upper.contains("RF64")
        || upper.contains("BW64")
        || upper.contains("DXD")
        || upper.contains("PCM")
        || fp_low.ends_with(".wav")
        || fp_low.ends_with(".aiff")
        || fp_low.ends_with(".aif")
    {
        return "wav_aiff";
    }
    if upper.contains("ALAC")
        || upper.contains("M4A")
        || upper.contains("MP4")
        || fp_low.ends_with(".m4a")
        || fp_low.ends_with(".alac")
    {
        return "alac_m4a";
    }
    if upper.contains("MP3")
        || upper.contains("OGG")
        || upper.contains("OPUS")
        || upper.contains("WMA")
        || upper.contains("AAC")
        || upper.contains("VORBIS")
        || fp_low.ends_with(".mp3")
        || fp_low.ends_with(".ogg")
        || fp_low.ends_with(".opus")
        || fp_low.ends_with(".wma")
        || fp_low.ends_with(".aac")
    {
        return "lossy";
    }
    "flac"
}

/// O(1) `A..Z` / `#` alphabetical jump offset across all matching tracks in SQLite.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TrackAlphaBucket {
    pub bucket: String,
    pub offset_index: u32,
}

/// Persisted audio header probe cache entry from `local_file_probe_cache`.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CachedAudioProbe {
    pub file_path: String,
    pub size_bytes: u64,
    pub modified_at: i64,
    pub meta_json: String,
}

impl CachedAudioProbe {
    /// Convert into `(size_bytes, modified_at, meta_json)` tuple matching [`Database::load_local_probe_cache_map`].
    pub fn into_tuple(self) -> (u64, i64, String) {
        (self.size_bytes, self.modified_at, self.meta_json)
    }
}

/// Atomic delta produced by batch library track/album deletion.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeletedLibraryDelta {
    pub removed_track_ids: Vec<String>,
    pub removed_album_ids: Vec<String>,
    pub updated_albums: Vec<LocalAlbum>,
    pub files_deleted: u32,
    pub shared_cue_preserved: bool,
}

static APP_DATA_DIR: Lazy<RwLock<Option<PathBuf>>> = Lazy::new(|| RwLock::new(None));

const WAL_READER_POOL_SIZE: usize = 3;

#[derive(Clone)]
pub struct Database {
    conn: Arc<Mutex<Connection>>,
    readers: Arc<Vec<Mutex<Connection>>>,
    reader_cursor: Arc<AtomicUsize>,
    library_gen: Arc<AtomicU64>,
    probe_cache_rows_loaded: Arc<AtomicU64>,
}

impl Database {
    /// Configure the process-wide Android `filesDir` used by [`Database::default_data_dir`].
    pub fn set_app_data_dir(dir: impl AsRef<Path>) {
        let mut guard = APP_DATA_DIR
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *guard = Some(dir.as_ref().to_path_buf());
    }

    /// Return the configured app data directory (Android `filesDir`), falling back to a local directory.
    pub fn default_data_dir() -> PathBuf {
        let guard = APP_DATA_DIR
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(dir) = guard.as_ref() {
            return dir.clone();
        }
        std::env::temp_dir().join("hires-dap-data")
    }

    /// Open or create the default `hires_dap.db` inside [`Database::default_data_dir`].
    pub fn open_default() -> AppResult<Self> {
        Self::open_in_dir(&Self::default_data_dir())
    }

    /// Open or create `hires_dap.db` inside the provided Android app `filesDir`.
    pub fn open_in_dir(data_dir: &Path) -> AppResult<Self> {
        let db_path = data_dir.join("hires_dap.db");
        Self::open(&db_path)
    }

    /// Open or create a SQLite database at `path` with 4GB-RAM WAL tuning and a dedicated
    /// 3-connection read-only WAL pool so foreground UI queries never block behind writes.
    pub fn open(path: &Path) -> AppResult<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(path)?;
        let mut db = Self {
            conn: Arc::new(Mutex::new(conn)),
            readers: Arc::new(Vec::new()),
            reader_cursor: Arc::new(AtomicUsize::new(0)),
            library_gen: Arc::new(AtomicU64::new(1)),
            probe_cache_rows_loaded: Arc::new(AtomicU64::new(0)),
        };
        db.init_schema()?;

        let mut reader_conns = Vec::with_capacity(WAL_READER_POOL_SIZE);
        for _ in 0..WAL_READER_POOL_SIZE {
            if let Ok(rc) = Connection::open_with_flags(
                path,
                OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
            ) {
                if rc
                    .execute_batch(
                        r#"
                        PRAGMA query_only = ON;
                        PRAGMA temp_store = MEMORY;
                        PRAGMA mmap_size = 33554432;
                        PRAGMA cache_size = -4000;
                        PRAGMA busy_timeout = 5000;
                        "#,
                    )
                    .is_ok()
                {
                    reader_conns.push(Mutex::new(rc));
                }
            }
        }
        db.readers = Arc::new(reader_conns);
        Ok(db)
    }

    /// Open an isolated in-memory SQLite database (unit tests).
    pub fn new_in_memory() -> AppResult<Self> {
        let conn = Connection::open_in_memory()?;
        let db = Self {
            conn: Arc::new(Mutex::new(conn)),
            readers: Arc::new(Vec::new()),
            reader_cursor: Arc::new(AtomicUsize::new(0)),
            library_gen: Arc::new(AtomicU64::new(1)),
            probe_cache_rows_loaded: Arc::new(AtomicU64::new(0)),
        };
        db.init_schema()?;
        Ok(db)
    }

    /// Fallback local path helper for non-Android host contexts.
    pub fn default_db_path(base_dir: &Path) -> PathBuf {
        base_dir.join("hires_dap.db")
    }

    fn lock(&self) -> AppResult<std::sync::MutexGuard<'_, Connection>> {
        self.conn
            .lock()
            .map_err(|_| AppError::Database("Database mutex poisoned".to_string()))
    }

    /// Acquire a read-only WAL connection from the reader pool (falls back to the writer
    /// connection for in-memory databases). Uses non-blocking `try_lock()` probing across all
    /// reader slots before waiting so concurrent UI reads never serialize unnecessarily.
    fn read_lock(&self) -> AppResult<std::sync::MutexGuard<'_, Connection>> {
        let count = self.readers.len();
        if count == 0 {
            return self.lock();
        }
        let start = self.reader_cursor.fetch_add(1, Ordering::Relaxed) % count;
        for step in 0..count {
            let idx = (start + step) % count;
            if let Ok(guard) = self.readers[idx].try_lock() {
                return Ok(guard);
            }
        }
        self.readers[start]
            .lock()
            .map_err(|_| AppError::Database("Database reader mutex poisoned".to_string()))
    }

    /// Current monotonic library mutation generation (used for O(1) LAN manifest cache invalidation).
    #[inline]
    pub fn library_generation(&self) -> u64 {
        self.library_gen.load(Ordering::Acquire)
    }

    /// Increment monotonic library mutation generation after albums/tracks/favorites/playlists change.
    #[inline]
    pub fn bump_library_generation(&self) {
        self.library_gen.fetch_add(1, Ordering::AcqRel);
    }

    /// Number of active read-only WAL connections (3 for file-backed DBs, 0 for in-memory DBs).
    #[inline]
    pub fn wal_reader_count(&self) -> usize {
        self.readers.len()
    }

    /// Total rows loaded from `local_file_probe_cache` with full `meta_json` payload.
    #[inline]
    pub fn probe_cache_rows_loaded(&self) -> u64 {
        self.probe_cache_rows_loaded.load(Ordering::Acquire)
    }

    /// Reset the diagnostic probe-cache row load counter (used by incremental scan benchmarks/tests).
    #[inline]
    pub fn reset_probe_cache_rows_loaded(&self) {
        self.probe_cache_rows_loaded.store(0, Ordering::Release);
    }

    pub fn checkpoint_wal(&self) {
        if let Ok(conn) = self.lock() {
            let _ = conn.execute_batch("PRAGMA wal_checkpoint(PASSIVE);");
        }
    }

    /// Ask SQLite to release spare page-cache memory (called from `onTrimMemory`).
    pub fn shrink_memory(&self) {
        if let Ok(conn) = self.lock() {
            let _ = conn.execute_batch("PRAGMA wal_checkpoint(PASSIVE); PRAGMA shrink_memory;");
        }
        for reader in self.readers.iter() {
            if let Ok(rc) = reader.try_lock() {
                let _ = rc.execute_batch("PRAGMA shrink_memory;");
            }
        }
    }

    fn table_columns(conn: &Connection, table: &str) -> AppResult<HashSet<String>> {
        let mut cols = HashSet::new();
        let mut stmt = conn.prepare(&format!("PRAGMA table_info({table})"))?;
        let rows = stmt.query_map([], |row| row.get::<_, String>(1))?;
        for col in rows.flatten() {
            cols.insert(col);
        }
        Ok(cols)
    }

    fn ensure_column(
        conn: &Connection,
        table: &str,
        col_name: &str,
        col_def: &str,
        existing: &mut HashSet<String>,
    ) -> AppResult<()> {
        if existing.contains(col_name) {
            return Ok(());
        }
        let sql = format!("ALTER TABLE {table} ADD COLUMN {col_name} {col_def}");
        match conn.execute(&sql, []) {
            Ok(_) => {
                existing.insert(col_name.to_string());
                Ok(())
            }
            Err(err) => {
                let msg = err.to_string().to_ascii_lowercase();
                if msg.contains("duplicate column") {
                    existing.insert(col_name.to_string());
                    Ok(())
                } else {
                    Err(err.into())
                }
            }
        }
    }

    fn album_folder_path_has_unique(conn: &Connection) -> AppResult<bool> {
        let mut has_unique = false;

        // Authoritative check: any unique index covering `folder_path` (including autoindex from UNIQUE constraint)
        let unique_indexes: Vec<String> = {
            let mut stmt = conn.prepare("PRAGMA index_list(local_albums)")?;
            let rows = stmt.query_map([], |row| {
                let name: String = row.get(1)?;
                let is_unique: i64 = row.get(2)?;
                Ok((name, is_unique != 0))
            })?;
            let mut out = Vec::new();
            for row in rows.flatten() {
                if row.1 {
                    out.push(row.0);
                }
            }
            out
        };

        for idx_name in unique_indexes {
            let escaped = idx_name.replace('\'', "''");
            let mut stmt = conn.prepare(&format!("PRAGMA index_info('{escaped}')"))?;
            let rows = stmt.query_map([], |row| row.get::<_, Option<String>>(2))?;
            for col in rows.flatten().flatten() {
                if col.eq_ignore_ascii_case("folder_path") {
                    has_unique = true;
                    break;
                }
            }
            if has_unique {
                return Ok(true);
            }
        }

        // Fallback DDL check via sqlite_master
        let table_sql: Option<String> = conn
            .query_row(
                "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = 'local_albums'",
                [],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(sql) = table_sql {
            let lower = sql.to_ascii_lowercase();
            for line in lower.lines() {
                let trimmed = line.trim();
                if trimmed.contains("folder_path") && trimmed.contains("unique") {
                    return Ok(true);
                }
            }
            let compact: String = lower.chars().filter(|c| !c.is_whitespace()).collect();
            if compact.contains("unique(folder_path)") {
                return Ok(true);
            }
        }

        Ok(false)
    }

    fn rebuild_local_albums_drop_unique(conn: &Connection) -> AppResult<()> {
        let existing = Self::table_columns(conn, "local_albums")?;

        let expr = |col: &str, fallback: &str| -> String {
            if existing.contains(col) {
                format!("COALESCE({col}, {fallback})")
            } else {
                fallback.to_string()
            }
        };
        let nullable_expr = |col: &str| -> String {
            if existing.contains(col) {
                col.to_string()
            } else {
                "NULL".to_string()
            }
        };
        let non_empty_expr = |col: &str, fallback: &str| -> String {
            if existing.contains(col) {
                format!("COALESCE(NULLIF({col}, ''), {fallback})")
            } else {
                fallback.to_string()
            }
        };

        let insert_sql = format!(
            "INSERT INTO local_albums_v3 (
                id, title, artist, format_badge, sample_rate, bit_depth,
                cover_path, cover_updated_at, folder_path, track_count, total_duration_secs,
                is_favorite, added_at,
                album_artist, edition, release_year, disc_count, source_type,
                work_key, res_tier, container, title_sort_key, title_alpha_bucket,
                artist_sort_key, artist_alpha_bucket, scan_generation
            )
            SELECT
                id, title, artist, format_badge,
                COALESCE(sample_rate, 0),
                COALESCE(bit_depth, 0),
                cover_path,
                {cover_updated_at},
                folder_path,
                COALESCE(track_count, 0),
                COALESCE(total_duration_secs, 0.0),
                COALESCE(is_favorite, 0),
                COALESCE(added_at, 0),
                {album_artist},
                {edition},
                {release_year},
                {disc_count},
                {source_type},
                {work_key},
                {res_tier},
                {container},
                {title_sort_key},
                {title_alpha_bucket},
                {artist_sort_key},
                {artist_alpha_bucket},
                {scan_generation}
            FROM local_albums",
            cover_updated_at = expr("cover_updated_at", "0"),
            album_artist = expr("album_artist", "''"),
            edition = expr("edition", "''"),
            release_year = nullable_expr("release_year"),
            disc_count = expr("disc_count", "1"),
            source_type = non_empty_expr("source_type", "'folder'"),
            work_key = expr("work_key", "''"),
            res_tier = expr("res_tier", "''"),
            container = expr("container", "''"),
            title_sort_key = expr("title_sort_key", "''"),
            title_alpha_bucket = non_empty_expr("title_alpha_bucket", "'#'"),
            artist_sort_key = expr("artist_sort_key", "''"),
            artist_alpha_bucket = non_empty_expr("artist_alpha_bucket", "'#'"),
            scan_generation = expr("scan_generation", "0"),
        );

        // PRAGMA foreign_keys MUST be toggled outside a transaction.
        conn.execute_batch("PRAGMA foreign_keys = OFF;")?;
        let rebuild_result: AppResult<()> = (|| {
            conn.execute_batch("BEGIN IMMEDIATE;")?;
            let step: AppResult<()> = (|| {
                conn.execute_batch(
                    r#"
                    DROP TABLE IF EXISTS local_albums_v3;
                    CREATE TABLE local_albums_v3 (
                        id TEXT PRIMARY KEY,
                        title TEXT NOT NULL,
                        artist TEXT NOT NULL,
                        format_badge TEXT NOT NULL,
                        sample_rate INTEGER NOT NULL DEFAULT 0,
                        bit_depth INTEGER NOT NULL DEFAULT 0,
                        cover_path TEXT,
                        cover_updated_at INTEGER NOT NULL DEFAULT 0,
                        folder_path TEXT NOT NULL,
                        track_count INTEGER NOT NULL DEFAULT 0,
                        total_duration_secs REAL NOT NULL DEFAULT 0.0,
                        is_favorite INTEGER NOT NULL DEFAULT 0,
                        added_at INTEGER NOT NULL,
                        album_artist TEXT NOT NULL DEFAULT '',
                        edition TEXT NOT NULL DEFAULT '',
                        release_year INTEGER,
                        disc_count INTEGER NOT NULL DEFAULT 1,
                        source_type TEXT NOT NULL DEFAULT 'folder',
                        work_key TEXT NOT NULL DEFAULT '',
                        res_tier TEXT NOT NULL DEFAULT '',
                        container TEXT NOT NULL DEFAULT '',
                        title_sort_key TEXT NOT NULL DEFAULT '',
                        title_alpha_bucket TEXT NOT NULL DEFAULT '#',
                        artist_sort_key TEXT NOT NULL DEFAULT '',
                        artist_alpha_bucket TEXT NOT NULL DEFAULT '#',
                        scan_generation INTEGER NOT NULL DEFAULT 0
                    );
                    "#,
                )?;
                conn.execute(&insert_sql, [])?;
                conn.execute_batch(
                    r#"
                    DROP TABLE local_albums;
                    ALTER TABLE local_albums_v3 RENAME TO local_albums;
                    "#,
                )?;
                Ok(())
            })();
            match step {
                Ok(()) => {
                    conn.execute_batch("COMMIT;")?;
                    Ok(())
                }
                Err(err) => {
                    let _ = conn.execute_batch("ROLLBACK;");
                    Err(err)
                }
            }
        })();
        let _ = conn.execute_batch("PRAGMA foreign_keys = ON;");
        rebuild_result
    }

    fn backfill_v3_sort_and_spec_columns(conn: &Connection) -> AppResult<()> {
        let albums_to_fill: Vec<(String, String, String, String, String, i64, i64, String, String)> = {
            let mut stmt = conn.prepare(
                "SELECT id, title, artist, album_artist, format_badge, sample_rate, bit_depth, folder_path, source_type
                 FROM local_albums
                 WHERE res_tier = ''
                    OR container = ''
                    OR title_alpha_bucket = ''
                    OR artist_alpha_bucket = ''
                    OR (TRIM(title) != '' AND title_sort_key = '')
                    OR (TRIM(COALESCE(NULLIF(album_artist, ''), artist)) != '' AND artist_sort_key = '')",
            )?;
            let rows = stmt.query_map([], |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                    row.get(6)?,
                    row.get(7)?,
                    row.get(8)?,
                ))
            })?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row?);
            }
            out
        };

        let tracks_to_fill: Vec<(String, String, String, String, String, i64, i64, String, Option<String>)> = {
            let mut stmt = conn.prepare(
                "SELECT id, title, artist, album_artist, format, sample_rate, bit_depth, file_path, cue_path
                 FROM local_tracks
                 WHERE res_tier = ''
                    OR container = ''
                    OR title_alpha_bucket = ''
                    OR artist_alpha_bucket = ''
                    OR (TRIM(title) != '' AND title_sort_key = '')
                    OR (TRIM(COALESCE(NULLIF(album_artist, ''), artist)) != '' AND artist_sort_key = '')",
            )?;
            let rows = stmt.query_map([], |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                    row.get(6)?,
                    row.get(7)?,
                    row.get(8)?,
                ))
            })?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row?);
            }
            out
        };

        if albums_to_fill.is_empty() && tracks_to_fill.is_empty() {
            return Ok(());
        }

        conn.execute_batch("BEGIN IMMEDIATE;")?;
        let step: AppResult<()> = (|| {
            if !albums_to_fill.is_empty() {
                let mut upd = conn.prepare(
                    "UPDATE local_albums
                     SET title_sort_key = ?2,
                         title_alpha_bucket = ?3,
                         artist_sort_key = ?4,
                         artist_alpha_bucket = ?5,
                         res_tier = ?6,
                         container = ?7
                     WHERE id = ?1",
                )?;
                for (id, title, artist, album_artist, badge, sr, bd, folder, source_type) in
                    albums_to_fill
                {
                    let eff_artist = if album_artist.trim().is_empty() {
                        artist.as_str()
                    } else {
                        album_artist.as_str()
                    };
                    let title_sort_key = compute_nonempty_sort_key(&title);
                    let title_alpha_bucket = compute_bucket_string(&title);
                    let artist_sort_key = compute_nonempty_sort_key(eff_artist);
                    let artist_alpha_bucket = compute_bucket_string(eff_artist);
                    let sr_u32 = sr.max(0) as u32;
                    let bd_u16 = bd.max(0) as u16;
                    let res_tier = classify_res_tier(
                        &badge,
                        sr_u32,
                        bd_u16,
                        None,
                        Some(&folder),
                        Some(&source_type),
                    );
                    let container = classify_container(&badge, Some(&folder), Some(&source_type));
                    upd.execute(params![
                        id,
                        title_sort_key,
                        title_alpha_bucket,
                        artist_sort_key,
                        artist_alpha_bucket,
                        res_tier,
                        container,
                    ])?;
                }
            }

            if !tracks_to_fill.is_empty() {
                let mut upd = conn.prepare(
                    "UPDATE local_tracks
                     SET title_sort_key = ?2,
                         title_alpha_bucket = ?3,
                         artist_sort_key = ?4,
                         artist_alpha_bucket = ?5,
                         res_tier = ?6,
                         container = ?7
                     WHERE id = ?1",
                )?;
                for (id, title, artist, album_artist, fmt, sr, bd, file_path, cue_path) in
                    tracks_to_fill
                {
                    let eff_artist = if album_artist.trim().is_empty() {
                        artist.as_str()
                    } else {
                        album_artist.as_str()
                    };
                    let title_sort_key = compute_nonempty_sort_key(&title);
                    let title_alpha_bucket = compute_bucket_string(&title);
                    let artist_sort_key = compute_nonempty_sort_key(eff_artist);
                    let artist_alpha_bucket = compute_bucket_string(eff_artist);
                    let sr_u32 = sr.max(0) as u32;
                    let bd_u16 = bd.max(0) as u16;
                    let res_tier = classify_res_tier(
                        &fmt,
                        sr_u32,
                        bd_u16,
                        cue_path.as_deref(),
                        Some(&file_path),
                        None,
                    );
                    let container = classify_container(&fmt, Some(&file_path), None);
                    upd.execute(params![
                        id,
                        title_sort_key,
                        title_alpha_bucket,
                        artist_sort_key,
                        artist_alpha_bucket,
                        res_tier,
                        container,
                    ])?;
                }
            }
            Ok(())
        })();

        match step {
            Ok(()) => {
                conn.execute_batch("COMMIT;")?;
                Ok(())
            }
            Err(err) => {
                let _ = conn.execute_batch("ROLLBACK;");
                Err(err)
            }
        }
    }

    fn init_schema(&self) -> AppResult<()> {
        let conn = self.lock()?;
        conn.execute_batch(
            r#"
            PRAGMA journal_mode = WAL;
            PRAGMA synchronous = NORMAL;
            PRAGMA temp_store = MEMORY;
            PRAGMA mmap_size = 33554432;
            PRAGMA cache_size = -8000;
            PRAGMA foreign_keys = ON;
            PRAGMA busy_timeout = 5000;
            "#,
        )?;

        let user_ver: i64 = conn
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .unwrap_or(0);

        if user_ver < 5 {
            conn.execute_batch(
                r#"
                CREATE TABLE IF NOT EXISTS kv_secrets (
                    key TEXT PRIMARY KEY,
                    value_enc TEXT NOT NULL,
                    updated_at INTEGER NOT NULL
                );

                CREATE TABLE IF NOT EXISTS settings (
                    id INTEGER PRIMARY KEY CHECK (id = 1),
                    json TEXT NOT NULL,
                    updated_at INTEGER NOT NULL
                );

                CREATE TABLE IF NOT EXISTS tasks (
                    id TEXT PRIMARY KEY,
                    album_id TEXT NOT NULL,
                    album_title TEXT NOT NULL,
                    artist TEXT NOT NULL,
                    cover_url TEXT NOT NULL,
                    format_badge TEXT NOT NULL,
                    share_url TEXT NOT NULL,
                    share_pwd_enc TEXT,
                    unzip_password_enc TEXT,
                    target_dir TEXT NOT NULL,
                    output_dir TEXT,
                    stage TEXT NOT NULL,
                    progress REAL NOT NULL DEFAULT 0.0,
                    speed_bytes_per_sec INTEGER NOT NULL DEFAULT 0,
                    downloaded_bytes INTEGER NOT NULL DEFAULT 0,
                    total_bytes INTEGER NOT NULL DEFAULT 0,
                    eta_seconds INTEGER,
                    message TEXT NOT NULL DEFAULT '',
                    error_detail TEXT,
                    cloud_temp_path TEXT,
                    local_archive_paths_json TEXT NOT NULL DEFAULT '[]',
                    selected_fs_ids_json TEXT,
                    selected_track_names_json TEXT,
                    sync_to_dap INTEGER NOT NULL DEFAULT 0,
                    dap_synced INTEGER NOT NULL DEFAULT 0,
                    created_at INTEGER NOT NULL,
                    updated_at INTEGER NOT NULL
                );

                CREATE TABLE IF NOT EXISTS local_albums (
                    id TEXT PRIMARY KEY,
                    title TEXT NOT NULL,
                    artist TEXT NOT NULL,
                    format_badge TEXT NOT NULL,
                    sample_rate INTEGER NOT NULL DEFAULT 0,
                    bit_depth INTEGER NOT NULL DEFAULT 0,
                    cover_path TEXT,
                    cover_updated_at INTEGER NOT NULL DEFAULT 0,
                    folder_path TEXT NOT NULL,
                    track_count INTEGER NOT NULL DEFAULT 0,
                    total_duration_secs REAL NOT NULL DEFAULT 0.0,
                    is_favorite INTEGER NOT NULL DEFAULT 0,
                    added_at INTEGER NOT NULL,
                    album_artist TEXT NOT NULL DEFAULT '',
                    edition TEXT NOT NULL DEFAULT '',
                    release_year INTEGER,
                    disc_count INTEGER NOT NULL DEFAULT 1,
                    source_type TEXT NOT NULL DEFAULT 'folder',
                    work_key TEXT NOT NULL DEFAULT '',
                    res_tier TEXT NOT NULL DEFAULT '',
                    container TEXT NOT NULL DEFAULT '',
                    title_sort_key TEXT NOT NULL DEFAULT '',
                    title_alpha_bucket TEXT NOT NULL DEFAULT '#',
                    artist_sort_key TEXT NOT NULL DEFAULT '',
                    artist_alpha_bucket TEXT NOT NULL DEFAULT '#',
                    composer TEXT NOT NULL DEFAULT '',
                    label TEXT NOT NULL DEFAULT '',
                    catalog_no TEXT NOT NULL DEFAULT '',
                    composer_sort_key TEXT NOT NULL DEFAULT '',
                    composer_alpha_bucket TEXT NOT NULL DEFAULT '#',
                    label_sort_key TEXT NOT NULL DEFAULT '',
                    label_alpha_bucket TEXT NOT NULL DEFAULT '#',
                    official_dr INTEGER NOT NULL DEFAULT 0,
                    scan_generation INTEGER NOT NULL DEFAULT 0
                );

                CREATE TABLE IF NOT EXISTS cover_fetch_attempts (
                    album_id TEXT PRIMARY KEY,
                    last_attempt_at INTEGER NOT NULL,
                    status TEXT NOT NULL,
                    source TEXT
                );

                CREATE TABLE IF NOT EXISTS local_tracks (
                    id TEXT PRIMARY KEY,
                    album_id TEXT NOT NULL REFERENCES local_albums(id) ON DELETE CASCADE,
                    disc_no INTEGER NOT NULL DEFAULT 1,
                    track_no INTEGER NOT NULL DEFAULT 1,
                    title TEXT NOT NULL,
                    artist TEXT NOT NULL,
                    file_path TEXT NOT NULL,
                    cue_path TEXT,
                    start_secs REAL NOT NULL DEFAULT 0.0,
                    end_secs REAL,
                    duration_secs REAL NOT NULL DEFAULT 0.0,
                    format TEXT NOT NULL DEFAULT '',
                    sample_rate INTEGER NOT NULL DEFAULT 0,
                    bit_depth INTEGER NOT NULL DEFAULT 0,
                    channels INTEGER NOT NULL DEFAULT 2,
                    bitrate_kbps INTEGER NOT NULL DEFAULT 0,
                    is_favorite INTEGER NOT NULL DEFAULT 0,
                    cover_path TEXT,
                    album_artist TEXT NOT NULL DEFAULT '',
                    title_sort_key TEXT NOT NULL DEFAULT '',
                    title_alpha_bucket TEXT NOT NULL DEFAULT '#',
                    artist_sort_key TEXT NOT NULL DEFAULT '',
                    artist_alpha_bucket TEXT NOT NULL DEFAULT '#',
                    res_tier TEXT NOT NULL DEFAULT '',
                    container TEXT NOT NULL DEFAULT '',
                    composer TEXT NOT NULL DEFAULT ''
                );

                CREATE TABLE IF NOT EXISTS playlists (
                    id TEXT PRIMARY KEY,
                    name TEXT NOT NULL,
                    created_at INTEGER NOT NULL
                );

                CREATE TABLE IF NOT EXISTS playlist_tracks (
                    playlist_id TEXT NOT NULL REFERENCES playlists(id) ON DELETE CASCADE,
                    track_id TEXT NOT NULL REFERENCES local_tracks(id) ON DELETE CASCADE,
                    position INTEGER NOT NULL,
                    added_at INTEGER NOT NULL,
                    PRIMARY KEY (playlist_id, track_id)
                );

                CREATE TABLE IF NOT EXISTS site_cache (
                    cache_key TEXT PRIMARY KEY,
                    payload_json TEXT NOT NULL,
                    fetched_at INTEGER NOT NULL,
                    etag TEXT
                );

                CREATE TABLE IF NOT EXISTS local_file_probe_cache (
                    file_path TEXT PRIMARY KEY,
                    size_bytes INTEGER NOT NULL,
                    modified_at INTEGER NOT NULL,
                    meta_json TEXT NOT NULL
                );

                CREATE TABLE IF NOT EXISTS album_play_stats (
                    album_id TEXT PRIMARY KEY,
                    play_count INTEGER NOT NULL DEFAULT 0,
                    last_played_at INTEGER NOT NULL DEFAULT 0
                );

                CREATE TABLE IF NOT EXISTS scan_dir_cache (
                    dir_path TEXT PRIMARY KEY,
                    dir_mtime_secs INTEGER NOT NULL DEFAULT 0,
                    dir_mtime_nanos INTEGER NOT NULL DEFAULT 0,
                    file_count INTEGER NOT NULL DEFAULT 0,
                    total_bytes INTEGER NOT NULL DEFAULT 0,
                    last_scan_generation INTEGER NOT NULL DEFAULT 0,
                    cached_sacd_json TEXT
                );

                CREATE TABLE IF NOT EXISTS waveform_cache (
                    cache_key TEXT PRIMARY KEY,
                    file_path TEXT NOT NULL DEFAULT '',
                    cue_path TEXT,
                    start_secs REAL NOT NULL DEFAULT 0.0,
                    end_secs REAL,
                    mtime_secs INTEGER NOT NULL DEFAULT 0,
                    size_bytes INTEGER NOT NULL DEFAULT 0,
                    bars_json TEXT NOT NULL,
                    updated_at INTEGER NOT NULL DEFAULT 0
                );

                CREATE TABLE IF NOT EXISTS track_play_stats (
                    track_key TEXT PRIMARY KEY,
                    file_path TEXT NOT NULL DEFAULT '',
                    cue_path TEXT,
                    title TEXT NOT NULL DEFAULT '',
                    artist TEXT NOT NULL DEFAULT '',
                    album_title TEXT NOT NULL DEFAULT '',
                    play_count INTEGER NOT NULL DEFAULT 0,
                    skip_count INTEGER NOT NULL DEFAULT 0,
                    last_played_at INTEGER NOT NULL DEFAULT 0,
                    total_listened_secs REAL NOT NULL DEFAULT 0.0
                );

                CREATE TABLE IF NOT EXISTS play_history_log (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    track_key TEXT NOT NULL,
                    file_path TEXT NOT NULL DEFAULT '',
                    cue_path TEXT,
                    title TEXT NOT NULL DEFAULT '',
                    artist TEXT NOT NULL DEFAULT '',
                    album_title TEXT NOT NULL DEFAULT '',
                    sample_rate INTEGER NOT NULL DEFAULT 0,
                    bit_depth INTEGER NOT NULL DEFAULT 0,
                    format TEXT NOT NULL DEFAULT '',
                    played_at INTEGER NOT NULL,
                    listened_secs REAL NOT NULL DEFAULT 0.0
                );
                "#,
            )?;

            // Idempotent Schema v3: drop `local_albums.folder_path UNIQUE` if present (preserving all rows & IDs)
            if Self::album_folder_path_has_unique(&conn)? {
                Self::rebuild_local_albums_drop_unique(&conn)?;
            }

            // Forward-compatible column migrations for existing databases
            let mut task_cols = Self::table_columns(&conn, "tasks")?;
            Self::ensure_column(&conn, "tasks", "selected_fs_ids_json", "TEXT", &mut task_cols)?;
            Self::ensure_column(&conn, "tasks", "selected_track_names_json", "TEXT", &mut task_cols)?;
            Self::ensure_column(
                &conn,
                "tasks",
                "sync_to_dap",
                "INTEGER NOT NULL DEFAULT 0",
                &mut task_cols,
            )?;
            Self::ensure_column(
                &conn,
                "tasks",
                "dap_synced",
                "INTEGER NOT NULL DEFAULT 0",
                &mut task_cols,
            )?;

            let mut album_cols = Self::table_columns(&conn, "local_albums")?;
            Self::ensure_column(
                &conn,
                "local_albums",
                "cover_updated_at",
                "INTEGER NOT NULL DEFAULT 0",
                &mut album_cols,
            )?;
            Self::ensure_column(
                &conn,
                "local_albums",
                "album_artist",
                "TEXT NOT NULL DEFAULT ''",
                &mut album_cols,
            )?;
            Self::ensure_column(
                &conn,
                "local_albums",
                "edition",
                "TEXT NOT NULL DEFAULT ''",
                &mut album_cols,
            )?;
            Self::ensure_column(
                &conn,
                "local_albums",
                "release_year",
                "INTEGER",
                &mut album_cols,
            )?;
            Self::ensure_column(
                &conn,
                "local_albums",
                "disc_count",
                "INTEGER NOT NULL DEFAULT 1",
                &mut album_cols,
            )?;
            Self::ensure_column(
                &conn,
                "local_albums",
                "source_type",
                "TEXT NOT NULL DEFAULT 'folder'",
                &mut album_cols,
            )?;
            Self::ensure_column(
                &conn,
                "local_albums",
                "work_key",
                "TEXT NOT NULL DEFAULT ''",
                &mut album_cols,
            )?;
            Self::ensure_column(
                &conn,
                "local_albums",
                "res_tier",
                "TEXT NOT NULL DEFAULT ''",
                &mut album_cols,
            )?;
            Self::ensure_column(
                &conn,
                "local_albums",
                "container",
                "TEXT NOT NULL DEFAULT ''",
                &mut album_cols,
            )?;
            Self::ensure_column(
                &conn,
                "local_albums",
                "title_sort_key",
                "TEXT NOT NULL DEFAULT ''",
                &mut album_cols,
            )?;
            Self::ensure_column(
                &conn,
                "local_albums",
                "title_alpha_bucket",
                "TEXT NOT NULL DEFAULT '#'",
                &mut album_cols,
            )?;
            Self::ensure_column(
                &conn,
                "local_albums",
                "artist_sort_key",
                "TEXT NOT NULL DEFAULT ''",
                &mut album_cols,
            )?;
            Self::ensure_column(
                &conn,
                "local_albums",
                "artist_alpha_bucket",
                "TEXT NOT NULL DEFAULT '#'",
                &mut album_cols,
            )?;
            Self::ensure_column(
                &conn,
                "local_albums",
                "scan_generation",
                "INTEGER NOT NULL DEFAULT 0",
                &mut album_cols,
            )?;
            Self::ensure_column(
                &conn,
                "local_albums",
                "composer",
                "TEXT NOT NULL DEFAULT ''",
                &mut album_cols,
            )?;
            Self::ensure_column(
                &conn,
                "local_albums",
                "label",
                "TEXT NOT NULL DEFAULT ''",
                &mut album_cols,
            )?;
            Self::ensure_column(
                &conn,
                "local_albums",
                "catalog_no",
                "TEXT NOT NULL DEFAULT ''",
                &mut album_cols,
            )?;
            Self::ensure_column(
                &conn,
                "local_albums",
                "composer_sort_key",
                "TEXT NOT NULL DEFAULT ''",
                &mut album_cols,
            )?;
            Self::ensure_column(
                &conn,
                "local_albums",
                "composer_alpha_bucket",
                "TEXT NOT NULL DEFAULT '#'",
                &mut album_cols,
            )?;
            Self::ensure_column(
                &conn,
                "local_albums",
                "label_sort_key",
                "TEXT NOT NULL DEFAULT ''",
                &mut album_cols,
            )?;
            Self::ensure_column(
                &conn,
                "local_albums",
                "label_alpha_bucket",
                "TEXT NOT NULL DEFAULT '#'",
                &mut album_cols,
            )?;

            let mut track_cols = Self::table_columns(&conn, "local_tracks")?;
            Self::ensure_column(&conn, "local_tracks", "cover_path", "TEXT", &mut track_cols)?;
            Self::ensure_column(
                &conn,
                "local_tracks",
                "album_artist",
                "TEXT NOT NULL DEFAULT ''",
                &mut track_cols,
            )?;
            Self::ensure_column(
                &conn,
                "local_tracks",
                "title_sort_key",
                "TEXT NOT NULL DEFAULT ''",
                &mut track_cols,
            )?;
            Self::ensure_column(
                &conn,
                "local_tracks",
                "title_alpha_bucket",
                "TEXT NOT NULL DEFAULT '#'",
                &mut track_cols,
            )?;
            Self::ensure_column(
                &conn,
                "local_tracks",
                "artist_sort_key",
                "TEXT NOT NULL DEFAULT ''",
                &mut track_cols,
            )?;
            Self::ensure_column(
                &conn,
                "local_tracks",
                "artist_alpha_bucket",
                "TEXT NOT NULL DEFAULT '#'",
                &mut track_cols,
            )?;
            Self::ensure_column(
                &conn,
                "local_tracks",
                "res_tier",
                "TEXT NOT NULL DEFAULT ''",
                &mut track_cols,
            )?;
            Self::ensure_column(
                &conn,
                "local_tracks",
                "container",
                "TEXT NOT NULL DEFAULT ''",
                &mut track_cols,
            )?;
            Self::ensure_column(
                &conn,
                "local_tracks",
                "composer",
                "TEXT NOT NULL DEFAULT ''",
                &mut track_cols,
            )?;

            // Ensure all v2, v3, v5, and v11 indexes exist AFTER table rebuild / column migrations.
            conn.execute_batch(
                r#"
                CREATE INDEX IF NOT EXISTS idx_local_albums_added ON local_albums(added_at DESC);
                CREATE INDEX IF NOT EXISTS idx_local_albums_fav ON local_albums(is_favorite);
                CREATE INDEX IF NOT EXISTS idx_local_albums_folder_path ON local_albums(folder_path);
                CREATE INDEX IF NOT EXISTS idx_local_albums_artist_nocase ON local_albums(artist COLLATE NOCASE);
                CREATE INDEX IF NOT EXISTS idx_local_albums_composer_nocase ON local_albums(composer COLLATE NOCASE);
                CREATE INDEX IF NOT EXISTS idx_local_albums_label_nocase ON local_albums(label COLLATE NOCASE);
                CREATE INDEX IF NOT EXISTS idx_local_albums_catalog_no_nocase ON local_albums(catalog_no COLLATE NOCASE);
                CREATE INDEX IF NOT EXISTS idx_local_tracks_composer_nocase ON local_tracks(composer COLLATE NOCASE);
                CREATE INDEX IF NOT EXISTS idx_local_albums_album_artist_nocase ON local_albums(album_artist COLLATE NOCASE);
                CREATE INDEX IF NOT EXISTS idx_local_albums_title_sort ON local_albums(title_sort_key COLLATE NOCASE, id);
                CREATE INDEX IF NOT EXISTS idx_local_albums_artist_sort ON local_albums(artist_sort_key COLLATE NOCASE, title_sort_key COLLATE NOCASE);
                CREATE INDEX IF NOT EXISTS idx_local_albums_title_bucket ON local_albums(title_alpha_bucket, title_sort_key COLLATE NOCASE);
                CREATE INDEX IF NOT EXISTS idx_local_albums_artist_bucket ON local_albums(artist_alpha_bucket, artist_sort_key COLLATE NOCASE);
                CREATE INDEX IF NOT EXISTS idx_local_albums_res_tier ON local_albums(res_tier);
                CREATE INDEX IF NOT EXISTS idx_local_albums_container ON local_albums(container);
                CREATE INDEX IF NOT EXISTS idx_local_albums_work_key ON local_albums(work_key);
                CREATE INDEX IF NOT EXISTS idx_local_albums_scan_gen ON local_albums(scan_generation);

                CREATE INDEX IF NOT EXISTS idx_local_tracks_album ON local_tracks(album_id, disc_no, track_no);
                CREATE INDEX IF NOT EXISTS idx_local_tracks_format ON local_tracks(format);
                CREATE INDEX IF NOT EXISTS idx_local_tracks_fav ON local_tracks(is_favorite);
                CREATE INDEX IF NOT EXISTS idx_local_tracks_title_nocase ON local_tracks(title COLLATE NOCASE);
                CREATE INDEX IF NOT EXISTS idx_local_tracks_file_path ON local_tracks(file_path);
                CREATE INDEX IF NOT EXISTS idx_local_tracks_artist_nocase ON local_tracks(artist COLLATE NOCASE);
                CREATE INDEX IF NOT EXISTS idx_local_tracks_album_artist_nocase ON local_tracks(album_artist COLLATE NOCASE);
                CREATE INDEX IF NOT EXISTS idx_local_tracks_cue_path ON local_tracks(cue_path);
                CREATE INDEX IF NOT EXISTS idx_local_tracks_title_sort ON local_tracks(title_sort_key COLLATE NOCASE, disc_no, track_no, id);
                CREATE INDEX IF NOT EXISTS idx_local_tracks_artist_sort ON local_tracks(artist_sort_key COLLATE NOCASE, title_sort_key COLLATE NOCASE);
                CREATE INDEX IF NOT EXISTS idx_local_tracks_title_bucket ON local_tracks(title_alpha_bucket, title_sort_key COLLATE NOCASE);
                CREATE INDEX IF NOT EXISTS idx_local_tracks_artist_bucket ON local_tracks(artist_alpha_bucket, artist_sort_key COLLATE NOCASE);
                CREATE INDEX IF NOT EXISTS idx_local_tracks_res_tier ON local_tracks(res_tier);
                CREATE INDEX IF NOT EXISTS idx_local_tracks_container ON local_tracks(container);

                CREATE INDEX IF NOT EXISTS idx_album_play_stats_last_played ON album_play_stats(last_played_at DESC);
                CREATE INDEX IF NOT EXISTS idx_scan_dir_cache_gen ON scan_dir_cache(last_scan_generation);
                CREATE INDEX IF NOT EXISTS idx_waveform_cache_file_path ON waveform_cache(file_path);
                CREATE INDEX IF NOT EXISTS idx_waveform_cache_updated ON waveform_cache(updated_at DESC);
                CREATE INDEX IF NOT EXISTS idx_track_play_stats_last_played ON track_play_stats(last_played_at DESC);
                CREATE INDEX IF NOT EXISTS idx_track_play_stats_play_count ON track_play_stats(play_count DESC, last_played_at DESC);
                CREATE INDEX IF NOT EXISTS idx_track_play_stats_file_path ON track_play_stats(file_path);
                CREATE INDEX IF NOT EXISTS idx_play_history_log_played_at ON play_history_log(played_at DESC, id DESC);
                CREATE INDEX IF NOT EXISTS idx_play_history_log_track_key ON play_history_log(track_key);
                CREATE INDEX IF NOT EXISTS idx_play_history_log_file_path ON play_history_log(file_path);
                "#,
            )?;

            // Backfill pinyin sort keys, alpha buckets, res_tier, and container on existing rows
            Self::backfill_v3_sort_and_spec_columns(&conn)?;

            conn.pragma_update(None, "user_version", 5)?;
        }

        if user_ver < 6 {
            conn.execute_batch(
                r#"
                CREATE TABLE IF NOT EXISTS usb_dac_volume_memory (
                    vid_pid TEXT PRIMARY KEY,
                    last_raw INTEGER NOT NULL,
                    muted INTEGER NOT NULL DEFAULT 0,
                    updated_at INTEGER NOT NULL
                );

                CREATE TABLE IF NOT EXISTS track_lyric_offsets (
                    track_key TEXT PRIMARY KEY,
                    offset_ms INTEGER NOT NULL DEFAULT 0,
                    updated_at INTEGER NOT NULL
                );
                "#,
            )?;
            conn.pragma_update(None, "user_version", 6)?;
        }

        if user_ver < 7 {
            let mut album_cols = Self::table_columns(&conn, "local_albums")?;
            Self::ensure_column(
                &conn,
                "local_albums",
                "composer",
                "TEXT NOT NULL DEFAULT ''",
                &mut album_cols,
            )?;
            Self::ensure_column(
                &conn,
                "local_albums",
                "label",
                "TEXT NOT NULL DEFAULT ''",
                &mut album_cols,
            )?;
            Self::ensure_column(
                &conn,
                "local_albums",
                "catalog_no",
                "TEXT NOT NULL DEFAULT ''",
                &mut album_cols,
            )?;
            Self::ensure_column(
                &conn,
                "local_albums",
                "composer_sort_key",
                "TEXT NOT NULL DEFAULT ''",
                &mut album_cols,
            )?;
            Self::ensure_column(
                &conn,
                "local_albums",
                "composer_alpha_bucket",
                "TEXT NOT NULL DEFAULT '#'",
                &mut album_cols,
            )?;
            Self::ensure_column(
                &conn,
                "local_albums",
                "label_sort_key",
                "TEXT NOT NULL DEFAULT ''",
                &mut album_cols,
            )?;
            Self::ensure_column(
                &conn,
                "local_albums",
                "label_alpha_bucket",
                "TEXT NOT NULL DEFAULT '#'",
                &mut album_cols,
            )?;

            let mut track_cols = Self::table_columns(&conn, "local_tracks")?;
            Self::ensure_column(
                &conn,
                "local_tracks",
                "composer",
                "TEXT NOT NULL DEFAULT ''",
                &mut track_cols,
            )?;

            conn.execute_batch(
                r#"
                CREATE INDEX IF NOT EXISTS idx_local_albums_composer_nocase ON local_albums(composer COLLATE NOCASE);
                CREATE INDEX IF NOT EXISTS idx_local_albums_label_nocase ON local_albums(label COLLATE NOCASE);
                CREATE INDEX IF NOT EXISTS idx_local_albums_catalog_no_nocase ON local_albums(catalog_no COLLATE NOCASE);
                CREATE INDEX IF NOT EXISTS idx_local_albums_composer_sort ON local_albums(composer_sort_key COLLATE NOCASE, title_sort_key COLLATE NOCASE);
                CREATE INDEX IF NOT EXISTS idx_local_albums_label_sort ON local_albums(label_sort_key COLLATE NOCASE, title_sort_key COLLATE NOCASE);
                CREATE INDEX IF NOT EXISTS idx_local_tracks_composer_nocase ON local_tracks(composer COLLATE NOCASE);
                "#,
            )?;
            conn.pragma_update(None, "user_version", 7)?;
        }

        if user_ver < 8 {
            let mut album_cols = Self::table_columns(&conn, "local_albums")?;
            Self::ensure_column(
                &conn,
                "local_albums",
                "official_dr",
                "INTEGER NOT NULL DEFAULT 0",
                &mut album_cols,
            )?;

            conn.execute_batch(
                r#"
                CREATE TABLE IF NOT EXISTS smart_playlists (
                    id TEXT PRIMARY KEY,
                    name TEXT NOT NULL,
                    rules_json TEXT NOT NULL,
                    sort_order INTEGER NOT NULL DEFAULT 0,
                    created_at INTEGER NOT NULL,
                    updated_at INTEGER NOT NULL
                );
                CREATE INDEX IF NOT EXISTS idx_local_albums_official_dr ON local_albums(official_dr);
                "#,
            )?;
            conn.pragma_update(None, "user_version", 8)?;
        }

        if user_ver < 9 {
            conn.execute_batch(
                r#"
                CREATE TABLE IF NOT EXISTS track_bookmarks (
                    id TEXT PRIMARY KEY,
                    track_id TEXT NOT NULL,
                    position_secs REAL NOT NULL,
                    label TEXT NOT NULL DEFAULT '',
                    created_at INTEGER NOT NULL,
                    updated_at INTEGER NOT NULL
                );
                CREATE INDEX IF NOT EXISTS idx_track_bookmarks_track_pos
                    ON track_bookmarks(track_id, position_secs ASC);
                "#,
            )?;
            conn.pragma_update(None, "user_version", 9)?;
        }

        // Idempotent v16 composite covering index upgrade (keeps user_version == 9 intact
        // while eliminating redundant single-column prefix indexes and temp B-tree sorts).
        Self::ensure_v16_composite_indexes(&conn)?;

        Ok(())
    }

    fn ensure_v16_composite_indexes(conn: &Connection) -> AppResult<()> {
        let existing_tables: HashSet<String> = {
            let mut stmt = conn.prepare(
                "SELECT name FROM sqlite_master WHERE type = 'table'",
            )?;
            let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
            rows.flatten().collect()
        };

        if existing_tables.contains("local_albums") {
            let album_cols = Self::table_columns(conn, "local_albums")?;
            let has_v3_cols = album_cols.contains("title_sort_key")
                && album_cols.contains("title_alpha_bucket")
                && album_cols.contains("artist_sort_key")
                && album_cols.contains("artist_alpha_bucket")
                && album_cols.contains("res_tier")
                && album_cols.contains("container")
                && album_cols.contains("album_artist");
            if has_v3_cols {
                conn.execute_batch(
                    r#"
                    DROP INDEX IF EXISTS idx_local_albums_added;
                    DROP INDEX IF EXISTS idx_local_albums_fav;
                    DROP INDEX IF EXISTS idx_local_albums_res_tier;
                    DROP INDEX IF EXISTS idx_local_albums_container;
                    DROP INDEX IF EXISTS idx_local_albums_title_bucket;
                    DROP INDEX IF EXISTS idx_local_albums_artist_bucket;

                    CREATE INDEX IF NOT EXISTS idx_local_albums_added_sort
                        ON local_albums(added_at DESC, title_sort_key COLLATE NOCASE ASC, id ASC);
                    CREATE INDEX IF NOT EXISTS idx_local_albums_title_bucket_sort
                        ON local_albums(title_alpha_bucket ASC, title_sort_key COLLATE NOCASE ASC, id ASC);
                    CREATE INDEX IF NOT EXISTS idx_local_albums_artist_bucket_sort
                        ON local_albums(artist_alpha_bucket ASC, artist_sort_key COLLATE NOCASE ASC, title_sort_key COLLATE NOCASE ASC, id ASC);
                    CREATE INDEX IF NOT EXISTS idx_local_albums_spec_sort
                        ON local_albums(sample_rate DESC, bit_depth DESC, title_sort_key COLLATE NOCASE ASC, id ASC);
                    CREATE INDEX IF NOT EXISTS idx_local_albums_fav_added_sort
                        ON local_albums(is_favorite, added_at DESC, title_sort_key COLLATE NOCASE ASC, id ASC);
                    CREATE INDEX IF NOT EXISTS idx_local_albums_res_tier_added
                        ON local_albums(res_tier, added_at DESC, title_sort_key COLLATE NOCASE ASC, id ASC);
                    CREATE INDEX IF NOT EXISTS idx_local_albums_res_tier_title
                        ON local_albums(res_tier, title_alpha_bucket ASC, title_sort_key COLLATE NOCASE ASC, id ASC);
                    CREATE INDEX IF NOT EXISTS idx_local_albums_res_tier_spec
                        ON local_albums(res_tier, sample_rate DESC, bit_depth DESC, title_sort_key COLLATE NOCASE ASC, id ASC);
                    CREATE INDEX IF NOT EXISTS idx_local_albums_container_added
                        ON local_albums(container, added_at DESC, title_sort_key COLLATE NOCASE ASC, id ASC);
                    CREATE INDEX IF NOT EXISTS idx_local_albums_container_title
                        ON local_albums(container, title_alpha_bucket ASC, title_sort_key COLLATE NOCASE ASC, id ASC);
                    CREATE INDEX IF NOT EXISTS idx_local_albums_container_spec
                        ON local_albums(container, sample_rate DESC, bit_depth DESC, title_sort_key COLLATE NOCASE ASC, id ASC);
                    CREATE INDEX IF NOT EXISTS idx_local_albums_eff_artist
                        ON local_albums(TRIM(COALESCE(NULLIF(album_artist, ''), artist)));
                    "#,
                )?;
            }
        }

        if existing_tables.contains("local_tracks") {
            let track_cols = Self::table_columns(conn, "local_tracks")?;
            let has_v3_track_cols = track_cols.contains("title_sort_key")
                && track_cols.contains("title_alpha_bucket")
                && track_cols.contains("artist_sort_key")
                && track_cols.contains("artist_alpha_bucket")
                && track_cols.contains("res_tier")
                && track_cols.contains("container");
            if has_v3_track_cols {
                conn.execute_batch(
                    r#"
                    DROP INDEX IF EXISTS idx_local_tracks_album;
                    DROP INDEX IF EXISTS idx_local_tracks_title_bucket;
                    DROP INDEX IF EXISTS idx_local_tracks_artist_bucket;
                    DROP INDEX IF EXISTS idx_local_tracks_res_tier;
                    DROP INDEX IF EXISTS idx_local_tracks_container;

                    CREATE INDEX IF NOT EXISTS idx_local_tracks_album_order
                        ON local_tracks(album_id, disc_no ASC, track_no ASC, title COLLATE NOCASE ASC);
                    CREATE INDEX IF NOT EXISTS idx_local_tracks_title_bucket_sort
                        ON local_tracks(title_alpha_bucket ASC, title_sort_key COLLATE NOCASE ASC, disc_no ASC, track_no ASC, id ASC);
                    CREATE INDEX IF NOT EXISTS idx_local_tracks_artist_bucket_sort
                        ON local_tracks(artist_alpha_bucket ASC, artist_sort_key COLLATE NOCASE ASC, title_sort_key COLLATE NOCASE ASC, disc_no ASC, track_no ASC, id ASC);
                    CREATE INDEX IF NOT EXISTS idx_local_tracks_spec_sort
                        ON local_tracks(sample_rate DESC, bit_depth DESC, title_sort_key COLLATE NOCASE ASC, disc_no ASC, track_no ASC, id ASC);
                    CREATE INDEX IF NOT EXISTS idx_local_tracks_res_tier_title
                        ON local_tracks(res_tier, title_alpha_bucket ASC, title_sort_key COLLATE NOCASE ASC, disc_no ASC, track_no ASC, id ASC);
                    CREATE INDEX IF NOT EXISTS idx_local_tracks_container_title
                        ON local_tracks(container, title_alpha_bucket ASC, title_sort_key COLLATE NOCASE ASC, disc_no ASC, track_no ASC, id ASC);
                    "#,
                )?;
            }
        }

        if existing_tables.contains("playlist_tracks") {
            conn.execute_batch(
                r#"
                CREATE INDEX IF NOT EXISTS idx_playlist_tracks_order
                    ON playlist_tracks(playlist_id, position ASC, added_at ASC);
                "#,
            )?;
        }

        if existing_tables.contains("album_play_stats") {
            conn.execute_batch(
                r#"
                DROP INDEX IF EXISTS idx_album_play_stats_last_played;
                CREATE INDEX IF NOT EXISTS idx_album_play_stats_last_played_v2
                    ON album_play_stats(last_played_at DESC, play_count DESC, album_id ASC);
                CREATE INDEX IF NOT EXISTS idx_album_play_stats_play_count
                    ON album_play_stats(play_count DESC, last_played_at DESC, album_id ASC);
                "#,
            )?;
        }

        if existing_tables.contains("track_play_stats") {
            conn.execute_batch(
                r#"
                DROP INDEX IF EXISTS idx_track_play_stats_play_count;
                CREATE INDEX IF NOT EXISTS idx_track_play_stats_play_count_v2
                    ON track_play_stats(play_count DESC, last_played_at DESC, track_key ASC);
                "#,
            )?;
        }

        Ok(())
    }

    #[cfg(test)]
    pub fn explain_query_plan_lines(&self, sql: &str) -> Result<Vec<String>, String> {
        let conn = self.read_lock().map_err(|e| e.to_string())?;
        let eqp = format!("EXPLAIN QUERY PLAN {sql}");
        let mut stmt = conn.prepare(&eqp).map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |row| row.get::<_, String>(3))
            .map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_err(|e| e.to_string())?);
        }
        Ok(out)
    }

    // -------------------------------------------------------------------------
    // Android Keystore Encrypted KV Secrets
    // -------------------------------------------------------------------------

    pub fn set_secret(&self, key: &str, plaintext: &str) -> AppResult<()> {
        let encrypted = crypto_keystore::encrypt_secret(plaintext)?;
        let now = Utc::now().timestamp();
        let conn = self.lock()?;
        conn.execute(
            "INSERT INTO kv_secrets (key, value_enc, updated_at) VALUES (?1, ?2, ?3)
             ON CONFLICT(key) DO UPDATE SET value_enc = excluded.value_enc, updated_at = excluded.updated_at",
            params![key, encrypted, now],
        )?;
        Ok(())
    }

    pub fn get_secret(&self, key: &str) -> AppResult<Option<String>> {
        let conn = self.lock()?;
        let enc: Option<String> = conn
            .query_row(
                "SELECT value_enc FROM kv_secrets WHERE key = ?1",
                params![key],
                |row| row.get(0),
            )
            .optional()?;
        match enc {
            Some(c) => Ok(Some(crypto_keystore::decrypt_secret(&c)?)),
            None => Ok(None),
        }
    }

    pub fn delete_secret(&self, key: &str) -> AppResult<()> {
        let conn = self.lock()?;
        conn.execute("DELETE FROM kv_secrets WHERE key = ?1", params![key])?;
        Ok(())
    }

    pub fn has_secret(&self, key: &str) -> AppResult<bool> {
        let conn = self.lock()?;
        let exists: i64 = conn.query_row(
            "SELECT COUNT(1) FROM kv_secrets WHERE key = ?1",
            params![key],
            |row| row.get(0),
        )?;
        Ok(exists > 0)
    }

    // -------------------------------------------------------------------------
    // App Settings
    // -------------------------------------------------------------------------

    pub fn get_settings(&self) -> AppResult<AppSettings> {
        let conn = self.read_lock()?;
        let raw: Option<String> = conn
            .query_row("SELECT json FROM settings WHERE id = 1", [], |row| {
                row.get(0)
            })
            .optional()?;
        let mut parsed: AppSettings = match raw {
            Some(json) => serde_json::from_str(&json).unwrap_or_default(),
            None => AppSettings::default(),
        };
        parsed.ram_preload_max_mb = sanitize_ram_preload_mb(parsed.ram_preload_max_mb);
        Ok(parsed)
    }

    pub fn save_settings(&self, settings: &AppSettings) -> AppResult<()> {
        let mut sanitized = settings.clone();
        sanitized.ram_preload_max_mb = sanitize_ram_preload_mb(sanitized.ram_preload_max_mb);
        let json = serde_json::to_string(&sanitized)?;
        let now = Utc::now().timestamp();
        let conn = self.lock()?;
        conn.execute(
            "INSERT INTO settings (id, json, updated_at) VALUES (1, ?1, ?2)
             ON CONFLICT(id) DO UPDATE SET json = excluded.json, updated_at = excluded.updated_at",
            params![json, now],
        )?;
        Ok(())
    }

    // -------------------------------------------------------------------------
    // Download & Extraction Tasks (passwords encrypted via crypto_keystore)
    // -------------------------------------------------------------------------

    pub fn upsert_task(&self, task: &DownloadTask) -> AppResult<()> {
        let share_pwd_enc = match &task.share_pwd {
            Some(p) if !p.is_empty() => Some(crypto_keystore::encrypt_secret(p)?),
            _ => None,
        };
        let unzip_pwd_enc = match &task.unzip_password {
            Some(p) if !p.is_empty() => Some(crypto_keystore::encrypt_secret(p)?),
            _ => None,
        };
        let archive_paths_json = serde_json::to_string(&task.local_archive_paths)?;
        let selected_fs_ids_json = match &task.selected_fs_ids {
            Some(ids) if !ids.is_empty() => Some(serde_json::to_string(ids)?),
            _ => None,
        };
        let selected_track_names_json = match &task.selected_track_names {
            Some(names) if !names.is_empty() => Some(serde_json::to_string(names)?),
            _ => None,
        };

        let conn = self.lock()?;
        conn.execute(
            r#"
            INSERT INTO tasks (
                id, album_id, album_title, artist, cover_url, format_badge,
                share_url, share_pwd_enc, unzip_password_enc, target_dir, output_dir,
                stage, progress, speed_bytes_per_sec, downloaded_bytes, total_bytes,
                eta_seconds, message, error_detail, cloud_temp_path,
                local_archive_paths_json, selected_fs_ids_json, selected_track_names_json,
                sync_to_dap, dap_synced,
                created_at, updated_at
            ) VALUES (
                ?1, ?2, ?3, ?4, ?5, ?6,
                ?7, ?8, ?9, ?10, ?11,
                ?12, ?13, ?14, ?15, ?16,
                ?17, ?18, ?19, ?20,
                ?21, ?22, ?23,
                ?24, ?25,
                ?26, ?27
            )
            ON CONFLICT(id) DO UPDATE SET
                album_title = excluded.album_title,
                artist = excluded.artist,
                cover_url = excluded.cover_url,
                format_badge = excluded.format_badge,
                share_url = excluded.share_url,
                share_pwd_enc = excluded.share_pwd_enc,
                unzip_password_enc = excluded.unzip_password_enc,
                target_dir = excluded.target_dir,
                output_dir = excluded.output_dir,
                stage = excluded.stage,
                progress = excluded.progress,
                speed_bytes_per_sec = excluded.speed_bytes_per_sec,
                downloaded_bytes = excluded.downloaded_bytes,
                total_bytes = excluded.total_bytes,
                eta_seconds = excluded.eta_seconds,
                message = excluded.message,
                error_detail = excluded.error_detail,
                cloud_temp_path = excluded.cloud_temp_path,
                local_archive_paths_json = excluded.local_archive_paths_json,
                selected_fs_ids_json = excluded.selected_fs_ids_json,
                selected_track_names_json = excluded.selected_track_names_json,
                sync_to_dap = excluded.sync_to_dap,
                dap_synced = excluded.dap_synced,
                updated_at = excluded.updated_at
            "#,
            params![
                task.id,
                task.album_id,
                task.album_title,
                task.artist,
                task.cover_url,
                task.format_badge,
                task.share_url,
                share_pwd_enc,
                unzip_pwd_enc,
                task.target_dir,
                task.output_dir,
                task.stage.as_str(),
                task.progress,
                task.speed_bytes_per_sec as i64,
                task.downloaded_bytes as i64,
                task.total_bytes as i64,
                task.eta_seconds.map(|v| v as i64),
                task.message,
                task.error_detail,
                task.cloud_temp_path,
                archive_paths_json,
                selected_fs_ids_json,
                selected_track_names_json,
                if task.sync_to_dap { 1 } else { 0 },
                if task.dap_synced { 1 } else { 0 },
                task.created_at,
                task.updated_at,
            ],
        )?;
        Ok(())
    }

    fn row_to_task(row: &rusqlite::Row<'_>) -> rusqlite::Result<DownloadTask> {
        let share_pwd_enc: Option<String> = row.get(7)?;
        let unzip_pwd_enc: Option<String> = row.get(8)?;
        let stage_str: String = row.get(11)?;
        let speed: i64 = row.get(13)?;
        let downloaded: i64 = row.get(14)?;
        let total: i64 = row.get(15)?;
        let eta: Option<i64> = row.get(16)?;
        let archive_json: String = row.get(20)?;
        let selected_fs_ids_json: Option<String> = row.get(21)?;
        let selected_track_names_json: Option<String> = row.get(22)?;
        let sync_to_dap: i64 = row.get(23)?;
        let dap_synced: i64 = row.get(24)?;

        let share_pwd = share_pwd_enc.and_then(|c| crypto_keystore::decrypt_secret(&c).ok());
        let unzip_password = unzip_pwd_enc.and_then(|c| crypto_keystore::decrypt_secret(&c).ok());
        let local_archive_paths: Vec<String> =
            serde_json::from_str(&archive_json).unwrap_or_default();
        let selected_fs_ids: Option<Vec<u64>> = selected_fs_ids_json
            .and_then(|raw| serde_json::from_str::<Vec<u64>>(&raw).ok())
            .filter(|v| !v.is_empty());
        let selected_track_names: Option<Vec<String>> = selected_track_names_json
            .and_then(|raw| serde_json::from_str::<Vec<String>>(&raw).ok())
            .filter(|v| !v.is_empty());

        Ok(DownloadTask {
            id: row.get(0)?,
            album_id: row.get(1)?,
            album_title: row.get(2)?,
            artist: row.get(3)?,
            cover_url: row.get(4)?,
            format_badge: row.get(5)?,
            share_url: row.get(6)?,
            share_pwd,
            unzip_password,
            target_dir: row.get(9)?,
            output_dir: row.get(10)?,
            stage: TaskStage::from_str_lossy(&stage_str),
            progress: row.get(12)?,
            speed_bytes_per_sec: speed.max(0) as u64,
            downloaded_bytes: downloaded.max(0) as u64,
            total_bytes: total.max(0) as u64,
            eta_seconds: eta.map(|v| v.max(0) as u64),
            message: row.get(17)?,
            error_detail: row.get(18)?,
            cloud_temp_path: row.get(19)?,
            local_archive_paths,
            selected_fs_ids,
            selected_track_names,
            sync_to_dap: sync_to_dap != 0,
            dap_synced: dap_synced != 0,
            imported_album_ids: Vec::new(),
            created_at: row.get(25)?,
            updated_at: row.get(26)?,
        })
    }

    pub fn get_task(&self, id: &str) -> AppResult<Option<DownloadTask>> {
        let conn = self.lock()?;
        let task = conn
            .query_row(
                "SELECT id, album_id, album_title, artist, cover_url, format_badge,
                        share_url, share_pwd_enc, unzip_password_enc, target_dir, output_dir,
                        stage, progress, speed_bytes_per_sec, downloaded_bytes, total_bytes,
                        eta_seconds, message, error_detail, cloud_temp_path,
                        local_archive_paths_json, selected_fs_ids_json, selected_track_names_json,
                        sync_to_dap, dap_synced,
                        created_at, updated_at
                 FROM tasks WHERE id = ?1",
                params![id],
                Self::row_to_task,
            )
            .optional()?;
        Ok(task)
    }

    pub fn list_tasks(&self) -> AppResult<Vec<DownloadTask>> {
        let conn = self.read_lock()?;
        let mut stmt = conn.prepare(
            "SELECT id, album_id, album_title, artist, cover_url, format_badge,
                    share_url, share_pwd_enc, unzip_password_enc, target_dir, output_dir,
                    stage, progress, speed_bytes_per_sec, downloaded_bytes, total_bytes,
                    eta_seconds, message, error_detail, cloud_temp_path,
                    local_archive_paths_json, selected_fs_ids_json, selected_track_names_json,
                    sync_to_dap, dap_synced,
                    created_at, updated_at
             FROM tasks ORDER BY created_at DESC",
        )?;
        let rows = stmt.query_map([], Self::row_to_task)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    pub fn mark_task_dap_synced(&self, task_id: &str, synced: bool) -> AppResult<()> {
        let now = Utc::now().timestamp();
        let conn = self.lock()?;
        conn.execute(
            "UPDATE tasks SET dap_synced = ?2, updated_at = ?3 WHERE id = ?1",
            params![task_id, if synced { 1 } else { 0 }, now],
        )?;
        Ok(())
    }

    pub fn delete_task(&self, id: &str) -> AppResult<()> {
        let conn = self.lock()?;
        conn.execute("DELETE FROM tasks WHERE id = ?1", params![id])?;
        Ok(())
    }

    pub fn clear_completed_tasks(&self) -> AppResult<u32> {
        let conn = self.lock()?;
        let count = conn.execute("DELETE FROM tasks WHERE stage = 'Completed'", [])?;
        Ok(count as u32)
    }

    /// Fast runtime progress tick update that avoids invoking Android Keystore JNI
    /// encryption on every 200ms download tick.
    pub fn update_task_progress_light(&self, task: &DownloadTask) -> AppResult<()> {
        let archive_paths_json = serde_json::to_string(&task.local_archive_paths)?;
        let conn = self.lock()?;
        conn.execute(
            r#"
            UPDATE tasks SET
                output_dir = ?2,
                stage = ?3,
                progress = ?4,
                speed_bytes_per_sec = ?5,
                downloaded_bytes = ?6,
                total_bytes = ?7,
                eta_seconds = ?8,
                message = ?9,
                error_detail = ?10,
                cloud_temp_path = ?11,
                local_archive_paths_json = ?12,
                updated_at = ?13
            WHERE id = ?1
            "#,
            params![
                task.id,
                task.output_dir,
                task.stage.as_str(),
                task.progress,
                task.speed_bytes_per_sec as i64,
                task.downloaded_bytes as i64,
                task.total_bytes as i64,
                task.eta_seconds.map(|v| v as i64),
                task.message,
                task.error_detail,
                task.cloud_temp_path,
                archive_paths_json,
                task.updated_at,
            ],
        )?;
        Ok(())
    }

    // -------------------------------------------------------------------------
    // Local Music Library: Albums & Paginated Queries
    // -------------------------------------------------------------------------

    pub fn upsert_local_album(&self, album: &LocalAlbum) -> AppResult<()> {
        let meta = AlbumV3Meta::default();
        self.upsert_local_album_v3(album, &meta)
            .map_err(AppError::Database)
    }

    /// Upsert an album along with Schema v3 metadata (Pinyin sort keys/buckets, boxset/edition/spec/scan_generation).
    /// Uses `ON CONFLICT(id)` because `local_albums.folder_path UNIQUE` is dropped in v3.
    pub fn upsert_local_album_v3(
        &self,
        album: &LocalAlbum,
        meta: &AlbumV3Meta<'_>,
    ) -> Result<(), String> {
        let eff_album_artist = meta.album_artist.trim();
        let eff_artist_for_sort = if eff_album_artist.is_empty() {
            album.artist.as_str()
        } else {
            eff_album_artist
        };
        let eff_source_type = if meta.source_type.trim().is_empty() {
            let fp_low = album.folder_path.to_ascii_lowercase();
            let badge_low = album.format_badge.to_ascii_lowercase();
            if fp_low.ends_with(".iso")
                || fp_low.starts_with("sacd-iso://")
                || badge_low.contains("sacd")
            {
                "sacd_iso"
            } else {
                "folder"
            }
        } else {
            meta.source_type.trim()
        };
        let eff_res_tier = if meta.res_tier.trim().is_empty() {
            classify_res_tier(
                &album.format_badge,
                album.sample_rate,
                album.bit_depth,
                None,
                Some(&album.folder_path),
                Some(eff_source_type),
            )
        } else {
            meta.res_tier.trim()
        };
        let eff_container = if meta.container.trim().is_empty() {
            classify_container(
                &album.format_badge,
                Some(&album.folder_path),
                Some(eff_source_type),
            )
        } else {
            meta.container.trim()
        };
        let title_sort_key = compute_nonempty_sort_key(&album.title);
        let title_alpha_bucket = compute_bucket_string(&album.title);
        let artist_sort_key = compute_nonempty_sort_key(eff_artist_for_sort);
        let artist_alpha_bucket = compute_bucket_string(eff_artist_for_sort);
        let eff_composer = meta.composer.trim();
        let eff_label = meta.label.trim();
        let eff_catalog_no = meta.catalog_no.trim();
        let composer_sort_key = compute_nonempty_sort_key(eff_composer);
        let composer_alpha_bucket = compute_bucket_string(eff_composer);
        let label_sort_key = compute_nonempty_sort_key(eff_label);
        let label_alpha_bucket = compute_bucket_string(eff_label);
        let disc_count = meta.disc_count.max(1);

        let conn = self.lock().map_err(|e| e.to_string())?;
        conn.execute(
            r#"
            INSERT INTO local_albums (
                id, title, artist, format_badge, sample_rate, bit_depth,
                cover_path, cover_updated_at, folder_path, track_count, total_duration_secs,
                is_favorite, added_at,
                album_artist, edition, release_year, disc_count, source_type,
                work_key, res_tier, container,
                title_sort_key, title_alpha_bucket, artist_sort_key, artist_alpha_bucket,
                composer, label, catalog_no,
                composer_sort_key, composer_alpha_bucket, label_sort_key, label_alpha_bucket,
                scan_generation
            ) VALUES (
                ?1, ?2, ?3, ?4, ?5, ?6,
                ?7, ?8, ?9, ?10, ?11,
                ?12, ?13,
                ?14, ?15, ?16, ?17, ?18,
                ?19, ?20, ?21,
                ?22, ?23, ?24, ?25,
                ?26, ?27, ?28,
                ?29, ?30, ?31, ?32,
                ?33
            )
            ON CONFLICT(id) DO UPDATE SET
                title = excluded.title,
                artist = excluded.artist,
                format_badge = excluded.format_badge,
                sample_rate = excluded.sample_rate,
                bit_depth = excluded.bit_depth,
                cover_path = excluded.cover_path,
                cover_updated_at = CASE
                    WHEN excluded.cover_updated_at > 0 THEN excluded.cover_updated_at
                    WHEN excluded.cover_path IS NULL THEN 0
                    WHEN local_albums.cover_path IS NOT excluded.cover_path THEN CAST(strftime('%s', 'now') AS INTEGER)
                    ELSE local_albums.cover_updated_at
                END,
                folder_path = excluded.folder_path,
                track_count = excluded.track_count,
                total_duration_secs = excluded.total_duration_secs,
                album_artist = CASE WHEN excluded.album_artist != '' THEN excluded.album_artist ELSE local_albums.album_artist END,
                edition = CASE WHEN excluded.edition != '' THEN excluded.edition ELSE local_albums.edition END,
                release_year = COALESCE(excluded.release_year, local_albums.release_year),
                disc_count = CASE WHEN excluded.disc_count > 1 OR local_albums.disc_count <= 1 THEN excluded.disc_count ELSE local_albums.disc_count END,
                source_type = CASE WHEN excluded.source_type != '' THEN excluded.source_type ELSE local_albums.source_type END,
                work_key = CASE WHEN excluded.work_key != '' THEN excluded.work_key ELSE local_albums.work_key END,
                res_tier = excluded.res_tier,
                container = excluded.container,
                title_sort_key = excluded.title_sort_key,
                title_alpha_bucket = excluded.title_alpha_bucket,
                artist_sort_key = excluded.artist_sort_key,
                artist_alpha_bucket = excluded.artist_alpha_bucket,
                composer = CASE WHEN excluded.composer != '' THEN excluded.composer ELSE local_albums.composer END,
                label = CASE WHEN excluded.label != '' THEN excluded.label ELSE local_albums.label END,
                catalog_no = CASE WHEN excluded.catalog_no != '' THEN excluded.catalog_no ELSE local_albums.catalog_no END,
                composer_sort_key = CASE WHEN excluded.composer != '' THEN excluded.composer_sort_key ELSE local_albums.composer_sort_key END,
                composer_alpha_bucket = CASE WHEN excluded.composer != '' THEN excluded.composer_alpha_bucket ELSE local_albums.composer_alpha_bucket END,
                label_sort_key = CASE WHEN excluded.label != '' THEN excluded.label_sort_key ELSE local_albums.label_sort_key END,
                label_alpha_bucket = CASE WHEN excluded.label != '' THEN excluded.label_alpha_bucket ELSE local_albums.label_alpha_bucket END,
                scan_generation = CASE WHEN excluded.scan_generation > 0 THEN excluded.scan_generation ELSE local_albums.scan_generation END
            "#,
            params![
                album.id,
                album.title,
                album.artist,
                album.format_badge,
                album.sample_rate as i64,
                album.bit_depth as i64,
                album.cover_path,
                album.cover_updated_at,
                album.folder_path,
                album.track_count as i64,
                album.total_duration_secs,
                if album.is_favorite { 1 } else { 0 },
                album.added_at,
                eff_album_artist,
                meta.edition.trim(),
                meta.release_year.map(i64::from),
                disc_count as i64,
                eff_source_type,
                meta.work_key.trim(),
                eff_res_tier,
                eff_container,
                title_sort_key,
                title_alpha_bucket,
                artist_sort_key,
                artist_alpha_bucket,
                eff_composer,
                eff_label,
                eff_catalog_no,
                composer_sort_key,
                composer_alpha_bucket,
                label_sort_key,
                label_alpha_bucket,
                meta.scan_generation,
            ],
        )
        .map_err(|e| e.to_string())?;
        self.bump_library_generation();
        Ok(())
    }

    /// Update only Schema v3 metadata fields (and refresh sort keys/buckets/spec tiers) for an existing album.
    pub fn update_album_v3_meta(&self, album_id: &str, meta: &AlbumV3Meta<'_>) -> Result<(), String> {
        let conn = self.lock().map_err(|e| e.to_string())?;
        let row: Option<(String, String, String, i64, i64, String)> = conn
            .query_row(
                "SELECT title, artist, format_badge, sample_rate, bit_depth, folder_path
                 FROM local_albums WHERE id = ?1",
                params![album_id],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                    ))
                },
            )
            .optional()
            .map_err(|e| e.to_string())?;
        let Some((title, artist, badge, sr, bd, folder_path)) = row else {
            return Err(format!("Album {album_id} not found"));
        };

        let eff_album_artist = meta.album_artist.trim();
        let eff_artist_for_sort = if eff_album_artist.is_empty() {
            artist.as_str()
        } else {
            eff_album_artist
        };
        let eff_source_type = if meta.source_type.trim().is_empty() {
            "folder"
        } else {
            meta.source_type.trim()
        };
        let eff_res_tier = if meta.res_tier.trim().is_empty() {
            classify_res_tier(
                &badge,
                sr.max(0) as u32,
                bd.max(0) as u16,
                None,
                Some(&folder_path),
                Some(eff_source_type),
            )
        } else {
            meta.res_tier.trim()
        };
        let eff_container = if meta.container.trim().is_empty() {
            classify_container(&badge, Some(&folder_path), Some(eff_source_type))
        } else {
            meta.container.trim()
        };

        let eff_composer = meta.composer.trim();
        let eff_label = meta.label.trim();
        let eff_catalog_no = meta.catalog_no.trim();
        conn.execute(
            "UPDATE local_albums
             SET album_artist = ?2,
                 edition = ?3,
                 release_year = ?4,
                 disc_count = ?5,
                 source_type = ?6,
                 work_key = ?7,
                 res_tier = ?8,
                 container = ?9,
                 title_sort_key = ?10,
                 title_alpha_bucket = ?11,
                 artist_sort_key = ?12,
                 artist_alpha_bucket = ?13,
                 composer = CASE WHEN ?15 != '' THEN ?15 ELSE composer END,
                 label = CASE WHEN ?16 != '' THEN ?16 ELSE label END,
                 catalog_no = CASE WHEN ?17 != '' THEN ?17 ELSE catalog_no END,
                 composer_sort_key = CASE WHEN ?15 != '' THEN ?18 ELSE composer_sort_key END,
                 composer_alpha_bucket = CASE WHEN ?15 != '' THEN ?19 ELSE composer_alpha_bucket END,
                 label_sort_key = CASE WHEN ?16 != '' THEN ?20 ELSE label_sort_key END,
                 label_alpha_bucket = CASE WHEN ?16 != '' THEN ?21 ELSE label_alpha_bucket END,
                 scan_generation = CASE WHEN ?14 > 0 THEN ?14 ELSE scan_generation END
             WHERE id = ?1",
            params![
                album_id,
                eff_album_artist,
                meta.edition.trim(),
                meta.release_year.map(i64::from),
                meta.disc_count.max(1) as i64,
                eff_source_type,
                meta.work_key.trim(),
                eff_res_tier,
                eff_container,
                compute_nonempty_sort_key(&title),
                compute_bucket_string(&title),
                compute_nonempty_sort_key(eff_artist_for_sort),
                compute_bucket_string(eff_artist_for_sort),
                meta.scan_generation,
                eff_composer,
                eff_label,
                eff_catalog_no,
                compute_nonempty_sort_key(eff_composer),
                compute_bucket_string(eff_composer),
                compute_nonempty_sort_key(eff_label),
                compute_bucket_string(eff_label),
            ],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// Persist per-track `composer` tags in batch after `replace_album_tracks_v3` without breaking
    /// existing `LocalTrack` struct literals.
    pub fn set_album_track_composers(
        &self,
        album_id: &str,
        by_track_id: &HashMap<String, String>,
        album_fallback_composer: &str,
    ) -> Result<(), String> {
        let fallback = album_fallback_composer.trim();
        if by_track_id.is_empty() && fallback.is_empty() {
            return Ok(());
        }
        let mut conn = self.lock().map_err(|e| e.to_string())?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        if !fallback.is_empty() {
            tx.execute(
                "UPDATE local_tracks SET composer = ?2 WHERE album_id = ?1 AND composer = ''",
                params![album_id, fallback],
            )
            .map_err(|e| e.to_string())?;
        }
        if !by_track_id.is_empty() {
            let mut stmt = tx
                .prepare("UPDATE local_tracks SET composer = ?2 WHERE id = ?1")
                .map_err(|e| e.to_string())?;
            for (tid, comp) in by_track_id {
                let c = comp.trim();
                if !c.is_empty() {
                    stmt.execute(params![tid, c]).map_err(|e| e.to_string())?;
                }
            }
        }
        tx.commit().map_err(|e| e.to_string())?;
        Ok(())
    }

    /// Lightweight generation marker for unchanged albums skipped by `scan_dir_cache`.
    pub fn bump_album_scan_generation(&self, album_id: &str, generation: i64) -> Result<(), String> {
        let conn = self.lock().map_err(|e| e.to_string())?;
        conn.execute(
            "UPDATE local_albums SET scan_generation = ?2 WHERE id = ?1",
            params![album_id, generation],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    fn row_to_album(row: &rusqlite::Row<'_>) -> rusqlite::Result<LocalAlbum> {
        let sr: i64 = row.get(4)?;
        let bd: i64 = row.get(5)?;
        let tc: i64 = row.get(9)?;
        let fav: i64 = row.get(11)?;
        Ok(LocalAlbum {
            id: row.get(0)?,
            title: row.get(1)?,
            artist: row.get(2)?,
            format_badge: row.get(3)?,
            sample_rate: sr.max(0) as u32,
            bit_depth: bd.max(0) as u16,
            cover_path: row.get(6)?,
            cover_updated_at: row.get(7)?,
            folder_path: row.get(8)?,
            track_count: tc.max(0) as u32,
            total_duration_secs: row.get(10)?,
            is_favorite: fav != 0,
            added_at: row.get(12)?,
        })
    }

    fn row_to_enriched_album(row: &rusqlite::Row<'_>) -> rusqlite::Result<EnrichedLocalAlbum> {
        let album = Self::row_to_album(row)?;
        let disc_count: i64 = row.get(13)?;
        let release_year: Option<i64> = row.get(14)?;
        let official_dr: i64 = row.get(24)?;
        Ok(EnrichedLocalAlbum {
            album,
            disc_count: disc_count.max(1) as u32,
            release_year: release_year.map(|v| v as i32),
            edition: row.get(15)?,
            work_key: row.get(16)?,
            album_artist: row.get(17)?,
            source_type: row.get(18)?,
            res_tier: row.get(19)?,
            container: row.get(20)?,
            composer: row.get(21)?,
            label: row.get(22)?,
            catalog_no: row.get(23)?,
            official_dr: official_dr.clamp(0, 30) as u8,
        })
    }

    fn row_to_album_brief(row: &rusqlite::Row<'_>) -> rusqlite::Result<LocalAlbumBriefRow> {
        let sr: i64 = row.get(5)?;
        let bd: i64 = row.get(6)?;
        let tc: i64 = row.get(10)?;
        let fav: i64 = row.get(12)?;
        let year: Option<i64> = row.get(15)?;
        let disc_count: i64 = row.get(16)?;
        let official_dr: i64 = row.get(26)?;
        Ok(LocalAlbumBriefRow {
            id: row.get(0)?,
            title: row.get(1)?,
            artist: row.get(2)?,
            album_artist: row.get(3)?,
            format_badge: row.get(4)?,
            sample_rate: sr.max(0) as u32,
            bit_depth: bd.max(0) as u16,
            cover_path: row.get(7)?,
            cover_updated_at: row.get(8)?,
            folder_path: row.get(9)?,
            track_count: tc.max(0) as u32,
            total_duration_secs: row.get(11)?,
            is_favorite: fav != 0,
            added_at: row.get(13)?,
            edition: row.get(14)?,
            release_year: year.map(|v| v as i32),
            disc_count: disc_count.max(1) as u32,
            source_type: row.get(17)?,
            work_key: row.get(18)?,
            res_tier: row.get(19)?,
            container: row.get(20)?,
            title_alpha_bucket: row.get(21)?,
            artist_alpha_bucket: row.get(22)?,
            composer: row.get(23)?,
            label: row.get(24)?,
            catalog_no: row.get(25)?,
            official_dr: official_dr.clamp(0, 30) as u8,
        })
    }

    /// Single-row indexed album lookup for `HiResPlaybackService` (never loads entire library).
    pub fn get_album_brief(&self, album_id: &str) -> Result<Option<LocalAlbumBriefRow>, String> {
        let conn = self.read_lock().map_err(|e| e.to_string())?;
        let sql = format!(
            "SELECT {ALBUM_BRIEF_SELECT_COLUMNS}
             FROM local_albums la
             WHERE la.id = ?1"
        );
        conn.query_row(&sql, params![album_id], Self::row_to_album_brief)
            .optional()
            .map_err(|e| e.to_string())
    }

    pub fn get_local_album(&self, id: &str) -> AppResult<Option<LocalAlbum>> {
        let conn = self.read_lock()?;
        let sql = format!(
            "SELECT {ALBUM_SELECT_COLUMNS}
             FROM local_albums la WHERE la.id = ?1"
        );
        let album = conn
            .query_row(&sql, params![id], Self::row_to_album)
            .optional()?;
        Ok(album)
    }

    pub fn get_local_album_by_folder(&self, folder_path: &str) -> AppResult<Option<LocalAlbum>> {
        let conn = self.lock()?;
        let sql = format!(
            "SELECT {ALBUM_SELECT_COLUMNS}
             FROM local_albums la
             WHERE la.folder_path = ?1
             ORDER BY la.added_at DESC, la.id ASC
             LIMIT 1"
        );
        let album = conn
            .query_row(&sql, params![folder_path], Self::row_to_album)
            .optional()?;
        Ok(album)
    }

    /// Return all albums stored at `folder_path` (supports multiple standalone `/SACD/*.iso` albums).
    pub fn list_local_albums_by_folder(&self, folder_path: &str) -> AppResult<Vec<LocalAlbum>> {
        let conn = self.read_lock()?;
        let sql = format!(
            "SELECT {ALBUM_SELECT_COLUMNS}
             FROM local_albums la
             WHERE la.folder_path = ?1
             ORDER BY la.title_sort_key COLLATE NOCASE ASC, la.id ASC"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(params![folder_path], Self::row_to_album)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// O(1) leading-index probe checking whether any row has a blank classification column
    /// (always `false` on normal migrated/upserted databases; only `true` on raw legacy rows).
    fn table_has_blank_col(conn: &Connection, table: &'static str, col: &'static str) -> bool {
        let sql = format!("SELECT 1 FROM {table} WHERE {col} = '' LIMIT 1");
        conn.query_row(&sql, [], |_| Ok(1i64))
            .optional()
            .ok()
            .flatten()
            .is_some()
    }

    fn append_spec_matrix_clauses(
        where_sql: &mut String,
        is_album_table: bool,
        res_tier: Option<&str>,
        container: Option<&str>,
        allow_blank_res_tier_fallback: bool,
        allow_blank_container_fallback: bool,
    ) {
        let (p, fmt_col, sr_col, bd_col, iso_expr, cue_expr) = if is_album_table {
            (
                "la.",
                "la.format_badge",
                "la.sample_rate",
                "la.bit_depth",
                "(la.source_type = 'sacd_iso' OR UPPER(la.format_badge) LIKE '%SACD%' OR UPPER(la.format_badge) LIKE '%ISO%' OR LOWER(la.folder_path) LIKE '%.iso')",
                "EXISTS (SELECT 1 FROM local_tracks ct WHERE ct.album_id = la.id AND ct.cue_path IS NOT NULL AND TRIM(ct.cue_path) != '' AND LOWER(ct.cue_path) NOT LIKE 'sacd%')",
            )
        } else {
            (
                "lt.",
                "lt.format",
                "lt.sample_rate",
                "lt.bit_depth",
                "(UPPER(lt.format) LIKE '%SACD%' OR UPPER(lt.format) LIKE '%ISO%' OR LOWER(lt.file_path) LIKE '%.iso' OR LOWER(lt.file_path) LIKE 'sacd-iso://%' OR LOWER(COALESCE(lt.cue_path, '')) LIKE 'sacd%')",
                "(lt.cue_path IS NOT NULL AND TRIM(lt.cue_path) != '' AND LOWER(lt.cue_path) NOT LIKE 'sacd%')",
            )
        };

        if let Some(tier) = res_tier
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("all"))
        {
            match tier.to_ascii_lowercase().as_str() {
                "cd" => {
                    if !allow_blank_res_tier_fallback {
                        where_sql.push_str(&format!(" AND {p}res_tier = 'cd'"));
                    } else {
                        where_sql.push_str(&format!(
                            " AND ({p}res_tier = 'cd' OR ({p}res_tier = '' AND {sr_col} <= 48000 AND {bd_col} <= 16 AND UPPER({fmt_col}) NOT LIKE '%DSD%' AND UPPER({fmt_col}) NOT LIKE '%DSF%' AND UPPER({fmt_col}) NOT LIKE '%DFF%' AND UPPER({fmt_col}) NOT LIKE '%DST%' AND UPPER({fmt_col}) NOT LIKE '%SACD%'))"
                        ));
                    }
                }
                "hires" | "hi-res" => {
                    if !allow_blank_res_tier_fallback {
                        where_sql.push_str(&format!(" AND {p}res_tier = 'hires'"));
                    } else {
                        where_sql.push_str(&format!(
                            " AND ({p}res_tier = 'hires' OR ({p}res_tier = '' AND UPPER({fmt_col}) NOT LIKE '%DSD%' AND UPPER({fmt_col}) NOT LIKE '%DSF%' AND UPPER({fmt_col}) NOT LIKE '%DFF%' AND UPPER({fmt_col}) NOT LIKE '%SACD%' AND ({sr_col} >= 88200 OR {bd_col} >= 24) AND {sr_col} < 176400))"
                        ));
                    }
                }
                "ultra" => {
                    if !allow_blank_res_tier_fallback {
                        where_sql.push_str(&format!(" AND {p}res_tier = 'ultra'"));
                    } else {
                        where_sql.push_str(&format!(
                            " AND ({p}res_tier = 'ultra' OR ({p}res_tier = '' AND UPPER({fmt_col}) NOT LIKE '%DSD%' AND {sr_col} >= 176400 AND {sr_col} < 352800))"
                        ));
                    }
                }
                "dxd" => {
                    if !allow_blank_res_tier_fallback {
                        where_sql.push_str(&format!(" AND {p}res_tier = 'dxd'"));
                    } else {
                        where_sql.push_str(&format!(
                            " AND ({p}res_tier = 'dxd' OR ({p}res_tier = '' AND (UPPER({fmt_col}) LIKE '%DXD%' OR ({sr_col} >= 352800 AND {sr_col} < 2822400))))"
                        ));
                    }
                }
                "dsd64" => {
                    if !allow_blank_res_tier_fallback {
                        where_sql.push_str(&format!(" AND {p}res_tier = 'dsd64'"));
                    } else {
                        where_sql.push_str(&format!(
                            " AND ({p}res_tier = 'dsd64' OR ({p}res_tier = '' AND UPPER({fmt_col}) LIKE '%DSD64%'))"
                        ));
                    }
                }
                "dsd128" => {
                    if !allow_blank_res_tier_fallback {
                        where_sql.push_str(&format!(" AND {p}res_tier = 'dsd128'"));
                    } else {
                        where_sql.push_str(&format!(
                            " AND ({p}res_tier = 'dsd128' OR ({p}res_tier = '' AND (UPPER({fmt_col}) LIKE '%DSD128%' OR {sr_col} = 5644800)))"
                        ));
                    }
                }
                "dsd256_plus" | "dsd256+" | "dsd256" | "dsd512" => {
                    if !allow_blank_res_tier_fallback {
                        where_sql.push_str(&format!(" AND {p}res_tier = 'dsd256_plus'"));
                    } else {
                        where_sql.push_str(&format!(
                            " AND ({p}res_tier = 'dsd256_plus' OR ({p}res_tier = '' AND ({sr_col} >= 11289600 OR UPPER({fmt_col}) LIKE '%DSD256%' OR UPPER({fmt_col}) LIKE '%DSD512%')))"
                        ));
                    }
                }
                "sacd_iso" | "sacd" | "iso" => {
                    if !allow_blank_res_tier_fallback {
                        where_sql.push_str(&format!(" AND {p}res_tier = 'sacd_iso'"));
                    } else {
                        where_sql.push_str(&format!(" AND ({p}res_tier = 'sacd_iso' OR {iso_expr})"));
                    }
                }
                "cue" => {
                    where_sql.push_str(&format!(" AND {cue_expr}"));
                }
                "dsd" | "dsd_native" => {
                    if !allow_blank_res_tier_fallback {
                        where_sql.push_str(&format!(
                            " AND {p}res_tier IN ('dsd64', 'dsd128', 'dsd256_plus', 'sacd_iso')"
                        ));
                    } else {
                        where_sql.push_str(&format!(
                            " AND ({p}res_tier IN ('dsd64', 'dsd128', 'dsd256_plus', 'sacd_iso') OR {p}container IN ('dsf_dff', 'sacd_dst') OR {sr_col} >= 2822400 OR UPPER({fmt_col}) LIKE '%DSD%' OR UPPER({fmt_col}) LIKE '%DSF%' OR UPPER({fmt_col}) LIKE '%DFF%' OR UPPER({fmt_col}) LIKE '%DST%' OR UPPER({fmt_col}) LIKE '%SACD%' OR {iso_expr})"
                        ));
                    }
                }
                "hires_96_plus" | "96khz+" => {
                    where_sql.push_str(&format!(
                        " AND ({sr_col} >= 96000 OR {p}res_tier IN ('ultra', 'dxd', 'dsd64', 'dsd128', 'dsd256_plus', 'sacd_iso'))"
                    ));
                }
                "unplayed" => {
                    if is_album_table {
                        where_sql.push_str(
                            " AND NOT EXISTS (SELECT 1 FROM album_play_stats aps_u WHERE aps_u.album_id = la.id AND aps_u.play_count > 0)",
                        );
                    } else {
                        where_sql.push_str(
                            " AND NOT EXISTS (SELECT 1 FROM track_play_stats tps_u WHERE tps_u.file_path = lt.file_path AND tps_u.play_count > 0)",
                        );
                    }
                }
                _ => {}
            }
        }

        if let Some(cont) = container
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("all"))
        {
            match cont.to_ascii_lowercase().as_str() {
                "flac" => {
                    if !allow_blank_container_fallback {
                        where_sql.push_str(&format!(" AND {p}container = 'flac'"));
                    } else {
                        where_sql.push_str(&format!(
                            " AND ({p}container = 'flac' OR ({p}container = '' AND UPPER({fmt_col}) LIKE '%FLAC%'))"
                        ));
                    }
                }
                "wav_aiff" | "wav/aiff" | "wav" | "aiff" | "aif" => {
                    if !allow_blank_container_fallback {
                        where_sql.push_str(&format!(" AND {p}container = 'wav_aiff'"));
                    } else {
                        where_sql.push_str(&format!(
                            " AND ({p}container = 'wav_aiff' OR ({p}container = '' AND (UPPER({fmt_col}) LIKE '%WAV%' OR UPPER({fmt_col}) LIKE '%AIFF%' OR UPPER({fmt_col}) LIKE '%AIF%' OR UPPER({fmt_col}) LIKE '%DXD%' OR UPPER({fmt_col}) LIKE '%RF64%' OR UPPER({fmt_col}) LIKE '%BW64%')))"
                        ));
                    }
                }
                "dsf_dff" | "dsf/dff" | "dsf" | "dff" => {
                    if !allow_blank_container_fallback {
                        where_sql.push_str(&format!(" AND {p}container = 'dsf_dff'"));
                    } else {
                        where_sql.push_str(&format!(
                            " AND ({p}container = 'dsf_dff' OR ({p}container = '' AND (UPPER({fmt_col}) LIKE '%DSF%' OR UPPER({fmt_col}) LIKE '%DFF%' OR (UPPER({fmt_col}) LIKE '%DSD%' AND UPPER({fmt_col}) NOT LIKE '%DST%' AND UPPER({fmt_col}) NOT LIKE '%SACD%'))))"
                        ));
                    }
                }
                "sacd_dst" | "dst" | "sacd" => {
                    if !allow_blank_container_fallback {
                        where_sql.push_str(&format!(" AND {p}container = 'sacd_dst'"));
                    } else {
                        where_sql.push_str(&format!(
                            " AND ({p}container = 'sacd_dst' OR ({p}container = '' AND (UPPER({fmt_col}) LIKE '%DST%' OR UPPER({fmt_col}) LIKE '%SACD%' OR {iso_expr})))"
                        ));
                    }
                }
                "dsd" => {
                    if !allow_blank_container_fallback {
                        where_sql.push_str(&format!(
                            " AND {p}container IN ('dsf_dff', 'sacd_dst')"
                        ));
                    } else {
                        where_sql.push_str(&format!(
                            " AND ({p}container IN ('dsf_dff', 'sacd_dst') OR {p}res_tier IN ('dsd64', 'dsd128', 'dsd256_plus', 'sacd_iso') OR UPPER({fmt_col}) LIKE '%DSD%' OR UPPER({fmt_col}) LIKE '%DSF%' OR UPPER({fmt_col}) LIKE '%DFF%' OR UPPER({fmt_col}) LIKE '%DST%' OR UPPER({fmt_col}) LIKE '%SACD%' OR {iso_expr})"
                        ));
                    }
                }
                "alac_m4a" | "alac/m4a" | "alac" | "m4a" => {
                    if !allow_blank_container_fallback {
                        where_sql.push_str(&format!(" AND {p}container = 'alac_m4a'"));
                    } else {
                        where_sql.push_str(&format!(
                            " AND ({p}container = 'alac_m4a' OR ({p}container = '' AND (UPPER({fmt_col}) LIKE '%ALAC%' OR UPPER({fmt_col}) LIKE '%M4A%')))"
                        ));
                    }
                }
                "lossy" | "mp3" | "ogg" => {
                    if !allow_blank_container_fallback {
                        where_sql.push_str(&format!(" AND {p}container = 'lossy'"));
                    } else {
                        where_sql.push_str(&format!(
                            " AND ({p}container = 'lossy' OR ({p}container = '' AND (UPPER({fmt_col}) LIKE '%MP3%' OR UPPER({fmt_col}) LIKE '%OGG%' OR UPPER({fmt_col}) LIKE '%OPUS%' OR UPPER({fmt_col}) LIKE '%AAC%' OR UPPER({fmt_col}) LIKE '%WMA%')))"
                        ));
                    }
                }
                _ => {}
            }
        }
    }

    fn build_album_where_clause(
        conn: &Connection,
        format_filter: Option<&str>,
        query: Option<&str>,
        favorites_only: bool,
    ) -> (String, Vec<rusqlite::types::Value>) {
        Self::build_album_where_clause_v3(conn, None, None, format_filter, query, favorites_only)
    }

    fn build_album_where_clause_v3(
        conn: &Connection,
        res_tier: Option<&str>,
        container: Option<&str>,
        format_filter: Option<&str>,
        query: Option<&str>,
        favorites_only: bool,
    ) -> (String, Vec<rusqlite::types::Value>) {
        let mut where_sql = String::from(" WHERE 1=1");
        let mut bind_params: Vec<rusqlite::types::Value> = Vec::new();
        let needs_tier_check = res_tier.is_some() || format_filter.is_some();
        let needs_cont_check = container.is_some() || format_filter.is_some();
        let blank_res = needs_tier_check && Self::table_has_blank_col(conn, "local_albums", "res_tier");
        let blank_cont =
            needs_cont_check && Self::table_has_blank_col(conn, "local_albums", "container");

        if favorites_only {
            where_sql.push_str(" AND la.is_favorite = 1");
        }
        Self::append_spec_matrix_clauses(
            &mut where_sql,
            true,
            res_tier,
            container,
            blank_res,
            blank_cont,
        );

        if let Some(fmt) = format_filter
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("all"))
        {
            let lower = fmt.to_ascii_lowercase();
            match lower.as_str() {
                "dsd" => {
                    // SACD DST & ISO match cleanly inside DSD.
                    Self::append_spec_matrix_clauses(
                        &mut where_sql,
                        true,
                        Some("dsd"),
                        None,
                        blank_res,
                        blank_cont,
                    );
                }
                "hires" | "hi-res" => {
                    if !blank_res {
                        where_sql.push_str(
                            " AND la.res_tier IN ('hires', 'ultra', 'dxd', 'dsd64', 'dsd128', 'dsd256_plus', 'sacd_iso')",
                        );
                    } else {
                        where_sql.push_str(
                            " AND (la.res_tier IN ('hires', 'ultra', 'dxd', 'dsd64', 'dsd128', 'dsd256_plus', 'sacd_iso')
                                OR UPPER(la.format_badge) LIKE '%DSD%'
                                OR UPPER(la.format_badge) LIKE '%DSF%'
                                OR UPPER(la.format_badge) LIKE '%DFF%'
                                OR UPPER(la.format_badge) LIKE '%SACD%'
                                OR la.sample_rate >= 88200
                                OR la.bit_depth >= 24)",
                        );
                    }
                }
                "cd" | "ultra" | "dxd" | "dsd64" | "dsd128" | "dsd256_plus" | "dsd256+"
                | "sacd_iso" | "cue" | "dsd_native" | "hires_96_plus" | "unplayed" => {
                    Self::append_spec_matrix_clauses(
                        &mut where_sql,
                        true,
                        Some(&lower),
                        None,
                        blank_res,
                        blank_cont,
                    );
                }
                "flac" | "wav_aiff" | "wav/aiff" | "wav" | "aiff" | "dsf_dff" | "dsf/dff"
                | "sacd_dst" | "dst" | "alac_m4a" | "alac/m4a" | "lossy" => {
                    Self::append_spec_matrix_clauses(
                        &mut where_sql,
                        true,
                        None,
                        Some(&lower),
                        blank_res,
                        blank_cont,
                    );
                }
                "favorites" | "favorite" => {
                    where_sql.push_str(" AND la.is_favorite = 1");
                }
                _ => {
                    let upper = fmt.to_uppercase();
                    bind_params.push(rusqlite::types::Value::Text(format!("%{upper}%")));
                    let idx = bind_params.len();
                    where_sql.push_str(&format!(" AND UPPER(la.format_badge) LIKE ?{idx}"));
                }
            }
        }
        if let Some(q) = query.map(str::trim).filter(|s| !s.is_empty()) {
            let pattern = format!("%{}%", q.to_lowercase());
            bind_params.push(rusqlite::types::Value::Text(pattern));
            let idx = bind_params.len();
            let pinyin_q = compute_pinyin_sort_key(q);
            if !pinyin_q.is_empty() && pinyin_q != q.to_lowercase() {
                bind_params.push(rusqlite::types::Value::Text(format!("%{pinyin_q}%")));
                let pidx = bind_params.len();
                where_sql.push_str(&format!(
                    " AND (LOWER(la.title) LIKE ?{idx}
                        OR LOWER(la.artist) LIKE ?{idx}
                        OR LOWER(la.album_artist) LIKE ?{idx}
                        OR LOWER(la.edition) LIKE ?{idx}
                        OR LOWER(la.composer) LIKE ?{idx}
                        OR LOWER(la.label) LIKE ?{idx}
                        OR LOWER(la.catalog_no) LIKE ?{idx}
                        OR CAST(COALESCE(la.release_year, '') AS TEXT) LIKE ?{idx}
                        OR LOWER(la.title_sort_key) LIKE ?{pidx}
                        OR LOWER(la.artist_sort_key) LIKE ?{pidx}
                        OR LOWER(la.composer_sort_key) LIKE ?{pidx}
                        OR LOWER(la.label_sort_key) LIKE ?{pidx})"
                ));
            } else {
                where_sql.push_str(&format!(
                    " AND (LOWER(la.title) LIKE ?{idx}
                        OR LOWER(la.artist) LIKE ?{idx}
                        OR LOWER(la.album_artist) LIKE ?{idx}
                        OR LOWER(la.edition) LIKE ?{idx}
                        OR LOWER(la.composer) LIKE ?{idx}
                        OR LOWER(la.label) LIKE ?{idx}
                        OR LOWER(la.catalog_no) LIKE ?{idx}
                        OR CAST(COALESCE(la.release_year, '') AS TEXT) LIKE ?{idx}
                        OR LOWER(la.title_sort_key) LIKE ?{idx}
                        OR LOWER(la.artist_sort_key) LIKE ?{idx}
                        OR LOWER(la.composer_sort_key) LIKE ?{idx}
                        OR LOWER(la.label_sort_key) LIKE ?{idx})"
                ));
            }
        }

        (where_sql, bind_params)
    }

    fn album_needs_play_stats_join(sort_mode: Option<&str>) -> bool {
        matches!(
            sort_mode
                .map(str::trim)
                .unwrap_or("")
                .to_ascii_lowercase()
                .as_str(),
            "recent_played" | "most_played"
        )
    }

    fn album_order_by_clause(sort_mode: Option<&str>) -> &'static str {
        // ASCII '#' (0x23) sorts strictly before 'A'..'Z' (0x41..0x5A) natively in BINARY collation,
        // so direct column ordering preserves '#' -> 'A'..'Z' while using composite B-tree indexes
        // with ZERO `USE TEMP B-TREE FOR ORDER BY`.
        match sort_mode
            .map(str::trim)
            .unwrap_or("added")
            .to_ascii_lowercase()
            .as_str()
        {
            "title" | "alpha" => {
                "la.title_alpha_bucket ASC, la.title_sort_key COLLATE NOCASE ASC, la.id ASC"
            }
            "artist" => {
                "la.artist_alpha_bucket ASC, la.artist_sort_key COLLATE NOCASE ASC, la.title_sort_key COLLATE NOCASE ASC, la.id ASC"
            }
            "recent_played" => {
                "COALESCE(aps.last_played_at, 0) DESC, la.added_at DESC, la.title_sort_key COLLATE NOCASE ASC, la.id ASC"
            }
            "most_played" => {
                "COALESCE(aps.play_count, 0) DESC, COALESCE(aps.last_played_at, 0) DESC, la.title_sort_key COLLATE NOCASE ASC, la.id ASC"
            }
            "spec_desc" | "spec" | "quality" => {
                "la.sample_rate DESC, la.bit_depth DESC, la.title_sort_key COLLATE NOCASE ASC, la.id ASC"
            }
            _ => "la.added_at DESC, la.title_sort_key COLLATE NOCASE ASC, la.id ASC",
        }
    }

    pub fn list_local_albums(
        &self,
        format_filter: Option<&str>,
        query: Option<&str>,
        favorites_only: bool,
    ) -> AppResult<Vec<LocalAlbum>> {
        let conn = self.read_lock()?;
        let (where_sql, bind_params) =
            Self::build_album_where_clause(&conn, format_filter, query, favorites_only);
        let sql = format!(
            "SELECT {ALBUM_SELECT_COLUMNS}
             FROM local_albums la{where_sql}
             ORDER BY la.added_at DESC, la.title_sort_key COLLATE NOCASE ASC, la.id ASC"
        );

        let mut stmt = conn.prepare(&sql)?;
        let params_refs: Vec<&dyn rusqlite::ToSql> = bind_params
            .iter()
            .map(|v| v as &dyn rusqlite::ToSql)
            .collect();
        let rows = stmt.query_map(params_refs.as_slice(), Self::row_to_album)?;
        let mut albums = Vec::new();
        for row in rows {
            albums.push(row?);
        }
        Ok(albums)
    }

    /// Paginated album listing returning `(page_items, total_matching_count)`.
    pub fn list_albums_paged(
        &self,
        format_filter: Option<&str>,
        query: Option<&str>,
        favorites_only: bool,
        offset: u32,
        limit: u32,
    ) -> AppResult<(Vec<LocalAlbum>, u32)> {
        self.list_albums_paged_v3(
            None,
            None,
            format_filter,
            query,
            favorites_only,
            Some("added"),
            offset,
            limit,
        )
    }

    /// Schema v3 dual-layer Spec Matrix + multi-sort paginated album query.
    #[allow(clippy::too_many_arguments)]
    pub fn list_albums_paged_v3(
        &self,
        res_tier: Option<&str>,
        container: Option<&str>,
        format_filter: Option<&str>,
        query: Option<&str>,
        favorites_only: bool,
        sort_mode: Option<&str>,
        offset: u32,
        limit: u32,
    ) -> AppResult<(Vec<LocalAlbum>, u32)> {
        let effective_limit = if limit == 0 {
            DEFAULT_PAGE_LIMIT
        } else {
            limit.min(MAX_PAGE_LIMIT)
        };

        let conn = self.read_lock()?;
        let (where_sql, mut bind_params) = Self::build_album_where_clause_v3(
            &conn,
            res_tier,
            container,
            format_filter,
            query,
            favorites_only,
        );
        let order_sql = Self::album_order_by_clause(sort_mode);
        let stats_join = if Self::album_needs_play_stats_join(sort_mode) {
            " LEFT JOIN album_play_stats aps ON aps.album_id = la.id"
        } else {
            ""
        };

        let count_sql = format!("SELECT COUNT(1) FROM local_albums la{where_sql}");
        let count_refs: Vec<&dyn rusqlite::ToSql> = bind_params
            .iter()
            .map(|v| v as &dyn rusqlite::ToSql)
            .collect();
        let total: i64 = conn.query_row(&count_sql, count_refs.as_slice(), |row| row.get(0))?;

        bind_params.push(rusqlite::types::Value::Integer(effective_limit as i64));
        let limit_idx = bind_params.len();
        bind_params.push(rusqlite::types::Value::Integer(offset as i64));
        let offset_idx = bind_params.len();

        let page_sql = format!(
            "SELECT {ALBUM_SELECT_COLUMNS}
             FROM local_albums la{stats_join}{where_sql}
             ORDER BY {order_sql}
             LIMIT ?{limit_idx} OFFSET ?{offset_idx}"
        );

        let mut stmt = conn.prepare(&page_sql)?;
        let page_refs: Vec<&dyn rusqlite::ToSql> = bind_params
            .iter()
            .map(|v| v as &dyn rusqlite::ToSql)
            .collect();
        let rows = stmt.query_map(page_refs.as_slice(), Self::row_to_album)?;
        let mut albums = Vec::new();
        for row in rows {
            albums.push(row?);
        }

        Ok((albums, total.max(0) as u32))
    }

    /// Schema v3 dual-layer Spec Matrix + multi-sort paginated enriched album query.
    /// Fetches `COUNT(*)` + all enriched columns in 2 queries (`101 -> 2` queries, zero N+1 lookups).
    #[allow(clippy::too_many_arguments)]
    pub fn list_albums_paged_v3_enriched(
        &self,
        res_tier: Option<&str>,
        container: Option<&str>,
        format_filter: Option<&str>,
        query: Option<&str>,
        favorites_only: bool,
        sort_mode: Option<&str>,
        offset: u32,
        limit: u32,
    ) -> Result<(Vec<EnrichedLocalAlbum>, u32), String> {
        let effective_limit = if limit == 0 {
            DEFAULT_PAGE_LIMIT
        } else {
            limit.min(MAX_PAGE_LIMIT)
        };

        let conn = self.read_lock().map_err(|e| e.to_string())?;
        let (where_sql, mut bind_params) = Self::build_album_where_clause_v3(
            &conn,
            res_tier,
            container,
            format_filter,
            query,
            favorites_only,
        );
        let order_sql = Self::album_order_by_clause(sort_mode);
        let stats_join = if Self::album_needs_play_stats_join(sort_mode) {
            " LEFT JOIN album_play_stats aps ON aps.album_id = la.id"
        } else {
            ""
        };

        let count_sql = format!("SELECT COUNT(1) FROM local_albums la{where_sql}");
        let count_refs: Vec<&dyn rusqlite::ToSql> = bind_params
            .iter()
            .map(|v| v as &dyn rusqlite::ToSql)
            .collect();
        let total: i64 = conn
            .query_row(&count_sql, count_refs.as_slice(), |row| row.get(0))
            .map_err(|e| e.to_string())?;

        bind_params.push(rusqlite::types::Value::Integer(effective_limit as i64));
        let limit_idx = bind_params.len();
        bind_params.push(rusqlite::types::Value::Integer(offset as i64));
        let offset_idx = bind_params.len();

        let page_sql = format!(
            "SELECT {ALBUM_ENRICHED_SELECT_COLUMNS}
             FROM local_albums la{stats_join}{where_sql}
             ORDER BY {order_sql}
             LIMIT ?{limit_idx} OFFSET ?{offset_idx}"
        );

        let mut stmt = conn.prepare(&page_sql).map_err(|e| e.to_string())?;
        let page_refs: Vec<&dyn rusqlite::ToSql> = bind_params
            .iter()
            .map(|v| v as &dyn rusqlite::ToSql)
            .collect();
        let rows = stmt
            .query_map(page_refs.as_slice(), Self::row_to_enriched_album)
            .map_err(|e| e.to_string())?;
        let mut albums = Vec::new();
        for row in rows {
            albums.push(row.map_err(|e| e.to_string())?);
        }

        Ok((albums, total.max(0) as u32))
    }

    /// Lightweight single-SELECT digest of every owned local album for O(1) online catalog
    /// ownership and DownloadsScreen completed-album matching (zero full-library load on cold start).
    pub fn list_owned_album_digests(&self) -> Result<Vec<OwnedAlbumDigest>, String> {
        let conn = self.read_lock().map_err(|e| e.to_string())?;
        let mut stmt = conn
            .prepare(
                "SELECT id, title, artist, work_key, format_badge, sample_rate, bit_depth, res_tier,
                        folder_path, cover_path, track_count
                 FROM local_albums
                 ORDER BY added_at DESC, title_sort_key COLLATE NOCASE ASC, id ASC",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |row| {
                let album_id: String = row.get(0)?;
                let title: String = row.get(1)?;
                let artist: String = row.get(2)?;
                let work_key: String = row.get(3)?;
                let format_badge: String = row.get(4)?;
                let sr_raw: i64 = row.get(5)?;
                let bd_raw: i64 = row.get(6)?;
                let res_tier: String = row.get(7)?;
                let folder_path: String = row.get(8)?;
                let cover_path: Option<String> = row.get(9)?;
                let tc_raw: i64 = row.get(10)?;
                let sample_rate = sr_raw.max(0) as u32;
                let bit_depth = bd_raw.max(0) as u16;
                let track_count = tc_raw.max(0) as u32;
                let is_dsd = matches!(
                    res_tier.as_str(),
                    "dsd64" | "dsd128" | "dsd256_plus" | "sacd_iso"
                ) || {
                    let upper = format_badge.to_ascii_uppercase();
                    upper.contains("DSD")
                        || upper.contains("SACD")
                        || upper.contains("DSF")
                        || upper.contains("DFF")
                        || upper.contains("DST")
                } || sample_rate >= 2_822_400;
                let dsd_bonus: i64 = if is_dsd { 100_000_000 } else { 0 };
                let spec_score = dsd_bonus
                    .saturating_add(i64::from(sample_rate).saturating_mul(10))
                    .saturating_add(i64::from(bit_depth));
                Ok(OwnedAlbumDigest {
                    album_id,
                    title,
                    artist,
                    work_key,
                    format_badge,
                    sample_rate,
                    bit_depth,
                    res_tier,
                    spec_score,
                    folder_path,
                    cover_path,
                    track_count,
                })
            })
            .map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(|e| e.to_string())?);
        }
        Ok(out)
    }

    /// Compute O(buckets) exact `GROUP BY` alpha jump offsets for albums sorted by `title` or `artist`.
    pub fn compute_album_alpha_buckets(
        &self,
        res_tier: Option<&str>,
        container: Option<&str>,
        format_filter: Option<&str>,
        query: Option<&str>,
        favorites_only: bool,
        sort_mode: Option<&str>,
    ) -> AppResult<Vec<TrackAlphaBucket>> {
        let bucket_col = if sort_mode
            .map(|s| s.eq_ignore_ascii_case("artist"))
            .unwrap_or(false)
        {
            "la.artist_alpha_bucket"
        } else {
            "la.title_alpha_bucket"
        };

        let conn = self.read_lock()?;
        let (where_sql, bind_params) = Self::build_album_where_clause_v3(
            &conn,
            res_tier,
            container,
            format_filter,
            query,
            favorites_only,
        );
        let sql = format!(
            "SELECT bucket, cnt
             FROM (
                 SELECT COALESCE(NULLIF({bucket_col}, ''), '#') AS bucket,
                        COUNT(1) AS cnt,
                        CASE WHEN COALESCE(NULLIF({bucket_col}, ''), '#') = '#' THEN 0 ELSE 1 END AS grp_ord
                 FROM local_albums la{where_sql}
                 GROUP BY bucket
             )
             ORDER BY grp_ord ASC, bucket ASC"
        );
        let mut stmt = conn.prepare(&sql)?;
        let params_refs: Vec<&dyn rusqlite::ToSql> = bind_params
            .iter()
            .map(|v| v as &dyn rusqlite::ToSql)
            .collect();
        let rows = stmt.query_map(params_refs.as_slice(), |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
        })?;

        let mut running = 0u32;
        let mut buckets = Vec::with_capacity(27);
        for row in rows {
            let (bucket, cnt) = row?;
            buckets.push(TrackAlphaBucket {
                bucket,
                offset_index: running,
            });
            running = running.saturating_add(cnt.max(0) as u32);
        }
        Ok(buckets)
    }

    // -------------------------------------------------------------------------
    // Artists Directory (Schema v3 Indexed Aggregations)
    // -------------------------------------------------------------------------

    fn build_artist_where_clause(query: Option<&str>) -> (String, Vec<rusqlite::types::Value>) {
        let mut where_sql =
            String::from(" WHERE TRIM(COALESCE(NULLIF(la.album_artist, ''), la.artist)) != ''");
        let mut bind_params: Vec<rusqlite::types::Value> = Vec::new();
        if let Some(q) = query.map(str::trim).filter(|s| !s.is_empty()) {
            let pat = format!("%{}%", q.to_lowercase());
            bind_params.push(rusqlite::types::Value::Text(pat));
            let idx = bind_params.len();
            let pinyin_q = compute_pinyin_sort_key(q);
            if !pinyin_q.is_empty() && pinyin_q != q.to_lowercase() {
                bind_params.push(rusqlite::types::Value::Text(format!("%{pinyin_q}%")));
                let pidx = bind_params.len();
                where_sql.push_str(&format!(
                    " AND (LOWER(COALESCE(NULLIF(la.album_artist, ''), la.artist)) LIKE ?{idx}
                        OR LOWER(la.artist_sort_key) LIKE ?{pidx})"
                ));
            } else {
                where_sql.push_str(&format!(
                    " AND (LOWER(COALESCE(NULLIF(la.album_artist, ''), la.artist)) LIKE ?{idx}
                        OR LOWER(la.artist_sort_key) LIKE ?{idx})"
                ));
            }
        }
        (where_sql, bind_params)
    }

    fn artist_order_by_clause(sort: Option<&str>) -> &'static str {
        match sort
            .map(str::trim)
            .unwrap_or("alpha")
            .to_ascii_lowercase()
            .as_str()
        {
            "album_count" | "albums" => "album_count DESC, artist_sort_key COLLATE NOCASE ASC",
            "track_count" | "tracks" => "track_count DESC, artist_sort_key COLLATE NOCASE ASC",
            "spec_desc" | "spec" => {
                "max_sample_rate DESC, max_bit_depth DESC, artist_sort_key COLLATE NOCASE ASC"
            }
            _ => {
                "CASE WHEN artist_alpha_bucket = '#' THEN 0 ELSE 1 END ASC, artist_alpha_bucket ASC, artist_sort_key COLLATE NOCASE ASC"
            }
        }
    }

    /// Paginated artist summary aggregated by `COALESCE(NULLIF(album_artist, ''), artist)`.
    pub fn list_artists_summary(
        &self,
        query: &str,
        sort: &str,
        offset: usize,
        limit: usize,
    ) -> Result<Vec<ArtistSummaryRow>, String> {
        let effective_limit = if limit == 0 {
            DEFAULT_PAGE_LIMIT as usize
        } else {
            limit.min(MAX_PAGE_LIMIT as usize)
        };

        let (where_sql, mut bind_params) = Self::build_artist_where_clause(Some(query));
        let order_sql = Self::artist_order_by_clause(Some(sort));

        bind_params.push(rusqlite::types::Value::Integer(effective_limit as i64));
        let limit_idx = bind_params.len();
        bind_params.push(rusqlite::types::Value::Integer(offset as i64));
        let offset_idx = bind_params.len();

        let sql = format!(
            "SELECT
                eff_artist,
                artist_sort_key,
                artist_alpha_bucket,
                album_count,
                track_count,
                total_duration_secs,
                cover_path,
                max_sample_rate,
                max_bit_depth
             FROM (
                SELECT
                    TRIM(COALESCE(NULLIF(la.album_artist, ''), la.artist)) AS eff_artist,
                    MIN(la.artist_sort_key) AS artist_sort_key,
                    MIN(COALESCE(NULLIF(la.artist_alpha_bucket, ''), '#')) AS artist_alpha_bucket,
                    COUNT(1) AS album_count,
                    COALESCE(SUM(la.track_count), 0) AS track_count,
                    COALESCE(SUM(la.total_duration_secs), 0.0) AS total_duration_secs,
                    MAX(CASE WHEN la.cover_path IS NOT NULL AND la.cover_path != '' THEN la.cover_path ELSE NULL END) AS cover_path,
                    COALESCE(MAX(la.sample_rate), 0) AS max_sample_rate,
                    COALESCE(MAX(la.bit_depth), 0) AS max_bit_depth
                FROM local_albums la{where_sql}
                GROUP BY eff_artist
             )
             ORDER BY {order_sql}
             LIMIT ?{limit_idx} OFFSET ?{offset_idx}"
        );

        let conn = self.read_lock().map_err(|e| e.to_string())?;
        let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
        let params_refs: Vec<&dyn rusqlite::ToSql> = bind_params
            .iter()
            .map(|v| v as &dyn rusqlite::ToSql)
            .collect();
        let rows = stmt
            .query_map(params_refs.as_slice(), |row| {
                let ac: i64 = row.get(3)?;
                let tc: i64 = row.get(4)?;
                let sr: i64 = row.get(7)?;
                let bd: i64 = row.get(8)?;
                Ok(ArtistSummaryRow {
                    artist: row.get(0)?,
                    artist_sort_key: row.get(1)?,
                    artist_alpha_bucket: row.get(2)?,
                    album_count: ac.max(0) as u32,
                    track_count: tc.max(0) as u32,
                    total_duration_secs: row.get(5)?,
                    cover_path: row.get(6)?,
                    max_sample_rate: sr.max(0) as u32,
                    max_bit_depth: bd.max(0) as u16,
                })
            })
            .map_err(|e| e.to_string())?;

        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(|e| e.to_string())?);
        }
        Ok(out)
    }

    /// Paginated artist summary returning `(items, total)` via SQL `COUNT(DISTINCT ...)` instead of
    /// scanning thousands of rows twice.
    pub fn list_artists_summary_paged_with_total(
        &self,
        query: Option<&str>,
        offset: usize,
        limit: usize,
    ) -> Result<(Vec<LibraryArtistSummary>, u32), String> {
        self.list_artists_summary_sorted_with_total(query, Some("alpha"), offset, limit)
    }

    /// Paginated artist summary with custom sort mode + exact SQL `COUNT(DISTINCT ...)` total.
    pub fn list_artists_summary_sorted_with_total(
        &self,
        query: Option<&str>,
        sort: Option<&str>,
        offset: usize,
        limit: usize,
    ) -> Result<(Vec<LibraryArtistSummary>, u32), String> {
        let effective_limit = if limit == 0 {
            DEFAULT_PAGE_LIMIT as usize
        } else {
            limit.min(MAX_PAGE_LIMIT as usize)
        };

        let (where_sql, mut bind_params) = Self::build_artist_where_clause(query);
        let order_sql = Self::artist_order_by_clause(sort);

        let conn = self.lock().map_err(|e| e.to_string())?;

        let count_sql = format!(
            "SELECT COUNT(DISTINCT TRIM(COALESCE(NULLIF(la.album_artist, ''), la.artist)))
             FROM local_albums la{where_sql}"
        );
        let count_refs: Vec<&dyn rusqlite::ToSql> = bind_params
            .iter()
            .map(|v| v as &dyn rusqlite::ToSql)
            .collect();
        let total: i64 = conn
            .query_row(&count_sql, count_refs.as_slice(), |row| row.get(0))
            .map_err(|e| e.to_string())?;

        bind_params.push(rusqlite::types::Value::Integer(effective_limit as i64));
        let limit_idx = bind_params.len();
        bind_params.push(rusqlite::types::Value::Integer(offset as i64));
        let offset_idx = bind_params.len();

        let page_sql = format!(
            "SELECT
                eff_artist,
                artist_sort_key,
                artist_alpha_bucket,
                album_count,
                track_count,
                total_duration_secs,
                cover_path,
                max_sample_rate,
                max_bit_depth
             FROM (
                SELECT
                    TRIM(COALESCE(NULLIF(la.album_artist, ''), la.artist)) AS eff_artist,
                    MIN(la.artist_sort_key) AS artist_sort_key,
                    MIN(COALESCE(NULLIF(la.artist_alpha_bucket, ''), '#')) AS artist_alpha_bucket,
                    COUNT(1) AS album_count,
                    COALESCE(SUM(la.track_count), 0) AS track_count,
                    COALESCE(SUM(la.total_duration_secs), 0.0) AS total_duration_secs,
                    MAX(CASE WHEN la.cover_path IS NOT NULL AND la.cover_path != '' THEN la.cover_path ELSE NULL END) AS cover_path,
                    COALESCE(MAX(la.sample_rate), 0) AS max_sample_rate,
                    COALESCE(MAX(la.bit_depth), 0) AS max_bit_depth
                FROM local_albums la{where_sql}
                GROUP BY eff_artist
             )
             ORDER BY {order_sql}
             LIMIT ?{limit_idx} OFFSET ?{offset_idx}"
        );

        let mut stmt = conn.prepare(&page_sql).map_err(|e| e.to_string())?;
        let page_refs: Vec<&dyn rusqlite::ToSql> = bind_params
            .iter()
            .map(|v| v as &dyn rusqlite::ToSql)
            .collect();
        let rows = stmt
            .query_map(page_refs.as_slice(), |row| {
                let ac: i64 = row.get(3)?;
                let tc: i64 = row.get(4)?;
                let sr: i64 = row.get(7)?;
                let bd: i64 = row.get(8)?;
                Ok(ArtistSummaryRow {
                    artist: row.get(0)?,
                    artist_sort_key: row.get(1)?,
                    artist_alpha_bucket: row.get(2)?,
                    album_count: ac.max(0) as u32,
                    track_count: tc.max(0) as u32,
                    total_duration_secs: row.get(5)?,
                    cover_path: row.get(6)?,
                    max_sample_rate: sr.max(0) as u32,
                    max_bit_depth: bd.max(0) as u16,
                })
            })
            .map_err(|e| e.to_string())?;

        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(|e| e.to_string())?);
        }
        Ok((out, total.max(0) as u32))
    }

    /// Compute O(buckets) exact `GROUP BY` alpha jump offsets across distinct artists.
    pub fn compute_artist_alpha_buckets(&self, query: Option<&str>) -> AppResult<Vec<TrackAlphaBucket>> {
        let (where_sql, bind_params) = Self::build_artist_where_clause(query);

        let sql = format!(
            "SELECT bucket, COUNT(1) AS cnt
             FROM (
                 SELECT TRIM(COALESCE(NULLIF(la.album_artist, ''), la.artist)) AS eff_artist,
                        MIN(COALESCE(NULLIF(la.artist_alpha_bucket, ''), '#')) AS bucket
                 FROM local_albums la{where_sql}
                 GROUP BY eff_artist
             )
             GROUP BY bucket
             ORDER BY CASE WHEN bucket = '#' THEN 0 ELSE 1 END ASC, bucket ASC"
        );
        let conn = self.lock()?;
        let mut stmt = conn.prepare(&sql)?;
        let params_refs: Vec<&dyn rusqlite::ToSql> = bind_params
            .iter()
            .map(|v| v as &dyn rusqlite::ToSql)
            .collect();
        let rows = stmt.query_map(params_refs.as_slice(), |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
        })?;

        let mut running = 0u32;
        let mut buckets = Vec::with_capacity(27);
        for row in rows {
            let (bucket, cnt) = row?;
            buckets.push(TrackAlphaBucket {
                bucket,
                offset_index: running,
            });
            running = running.saturating_add(cnt.max(0) as u32);
        }
        Ok(buckets)
    }

    /// Return enriched albums belonging to `artist` (matching `album_artist` or `artist`) in a single SELECT.
    pub fn list_artist_albums_enriched(
        &self,
        artist: &str,
    ) -> Result<Vec<EnrichedLocalAlbum>, String> {
        let target = artist.trim();
        if target.is_empty() {
            return Ok(Vec::new());
        }
        let conn = self.lock().map_err(|e| e.to_string())?;
        let sql = format!(
            "SELECT {ALBUM_ENRICHED_SELECT_COLUMNS}
             FROM local_albums la
             WHERE la.album_artist = ?1 COLLATE NOCASE
                OR la.artist = ?1 COLLATE NOCASE
             ORDER BY COALESCE(la.release_year, 0) DESC, la.title_sort_key COLLATE NOCASE ASC, la.id ASC"
        );
        let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![target], Self::row_to_enriched_album)
            .map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(|e| e.to_string())?);
        }
        Ok(out)
    }

    /// Return albums belonging to `artist` (matching `album_artist` or `artist`).
    pub fn list_artist_albums(
        &self,
        artist: &str,
        offset: usize,
        limit: usize,
    ) -> Result<Vec<LocalAlbum>, String> {
        let target = artist.trim();
        if target.is_empty() {
            return Ok(Vec::new());
        }
        let effective_limit = if limit == 0 {
            DEFAULT_PAGE_LIMIT as usize
        } else {
            limit.min(MAX_PAGE_LIMIT as usize)
        };
        let conn = self.lock().map_err(|e| e.to_string())?;
        let sql = format!(
            "SELECT {ALBUM_SELECT_COLUMNS}
             FROM local_albums la
             WHERE la.album_artist = ?1 COLLATE NOCASE
                OR la.artist = ?1 COLLATE NOCASE
             ORDER BY COALESCE(la.release_year, 0) DESC, la.title_sort_key COLLATE NOCASE ASC, la.id ASC
             LIMIT ?2 OFFSET ?3"
        );
        let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(
                params![target, effective_limit as i64, offset as i64],
                Self::row_to_album,
            )
            .map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(|e| e.to_string())?);
        }
        Ok(out)
    }

    /// Return tracks belonging to `artist` (matching track `artist`, `album_artist`, or parent album artist).
    pub fn list_artist_tracks(
        &self,
        artist: &str,
        offset: usize,
        limit: usize,
    ) -> Result<Vec<LocalTrack>, String> {
        let target = artist.trim();
        if target.is_empty() {
            return Ok(Vec::new());
        }
        let effective_limit = if limit == 0 {
            DEFAULT_PAGE_LIMIT as usize
        } else {
            limit.min(MAX_PAGE_LIMIT as usize)
        };
        let conn = self.lock().map_err(|e| e.to_string())?;
        let sql = format!(
            "WITH matched_track_ids(id) AS (
                 SELECT lt.id
                 FROM local_tracks lt
                 WHERE lt.artist = ?1 COLLATE NOCASE
                    OR lt.album_artist = ?1 COLLATE NOCASE
                 UNION
                 SELECT lt.id
                 FROM local_albums la
                 INNER JOIN local_tracks lt ON lt.album_id = la.id
                 WHERE la.album_artist = ?1 COLLATE NOCASE
                    OR (la.album_artist = '' AND la.artist = ?1 COLLATE NOCASE)
             )
             SELECT {TRACK_SELECT_COLUMNS}
             FROM matched_track_ids m
             INNER JOIN local_tracks lt ON lt.id = m.id
             LEFT JOIN local_albums la ON la.id = lt.album_id
             ORDER BY la.title_sort_key COLLATE NOCASE ASC, lt.disc_no ASC, lt.track_no ASC, lt.id ASC
             LIMIT ?2 OFFSET ?3"
        );
        let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(
                params![target, effective_limit as i64, offset as i64],
                Self::row_to_track,
            )
            .map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(|e| e.to_string())?);
        }
        Ok(out)
    }

    /// Multi-dimensional directory aggregation (`"artist"` | `"composer"` | `"label"`).
    pub fn list_dimension_summary_sorted_with_total(
        &self,
        dimension: Option<&str>,
        query: Option<&str>,
        sort: Option<&str>,
        offset: usize,
        limit: usize,
    ) -> Result<(Vec<ArtistSummaryRow>, u32), String> {
        let dim = dimension
            .map(str::trim)
            .unwrap_or("artist")
            .to_ascii_lowercase();
        let (col, sort_col, bucket_col) = match dim.as_str() {
            "composer" => ("la.composer", "la.composer_sort_key", "la.composer_alpha_bucket"),
            "label" => ("la.label", "la.label_sort_key", "la.label_alpha_bucket"),
            _ => {
                return self.list_artists_summary_sorted_with_total(query, sort, offset, limit);
            }
        };

        let effective_limit = if limit == 0 {
            DEFAULT_PAGE_LIMIT as usize
        } else {
            limit.min(MAX_PAGE_LIMIT as usize)
        };
        let mut where_sql = format!(" WHERE TRIM({col}) != ''");
        let mut bind_params: Vec<rusqlite::types::Value> = Vec::new();
        if let Some(q) = query.map(str::trim).filter(|s| !s.is_empty()) {
            let pattern = format!("%{}%", q.to_lowercase());
            bind_params.push(rusqlite::types::Value::Text(pattern));
            let idx = bind_params.len();
            let pinyin_q = compute_pinyin_sort_key(q);
            if !pinyin_q.is_empty() && pinyin_q != q.to_lowercase() {
                bind_params.push(rusqlite::types::Value::Text(format!("%{pinyin_q}%")));
                let pidx = bind_params.len();
                where_sql.push_str(&format!(
                    " AND (LOWER({col}) LIKE ?{idx} OR LOWER({sort_col}) LIKE ?{pidx})"
                ));
            } else {
                where_sql.push_str(&format!(
                    " AND (LOWER({col}) LIKE ?{idx} OR LOWER({sort_col}) LIKE ?{idx})"
                ));
            }
        }
        let order_sql = match sort
            .map(str::trim)
            .unwrap_or("alpha")
            .to_ascii_lowercase()
            .as_str()
        {
            "albums_desc" | "albums" => "album_count DESC, track_count DESC, artist_sort_key COLLATE NOCASE ASC",
            "tracks_desc" | "tracks" => "track_count DESC, album_count DESC, artist_sort_key COLLATE NOCASE ASC",
            _ => "CASE WHEN artist_alpha_bucket = '#' THEN 0 ELSE 1 END ASC, artist_alpha_bucket ASC, artist_sort_key COLLATE NOCASE ASC, eff_artist COLLATE NOCASE ASC",
        };

        let conn = self.lock().map_err(|e| e.to_string())?;
        let count_sql = format!("SELECT COUNT(DISTINCT TRIM({col})) FROM local_albums la{where_sql}");
        let count_refs: Vec<&dyn rusqlite::ToSql> = bind_params
            .iter()
            .map(|v| v as &dyn rusqlite::ToSql)
            .collect();
        let total: i64 = conn
            .query_row(&count_sql, count_refs.as_slice(), |r| r.get(0))
            .map_err(|e| e.to_string())?;

        bind_params.push(rusqlite::types::Value::Integer(effective_limit as i64));
        let limit_idx = bind_params.len();
        bind_params.push(rusqlite::types::Value::Integer(offset as i64));
        let offset_idx = bind_params.len();

        let page_sql = format!(
            "SELECT
                eff_artist,
                artist_sort_key,
                artist_alpha_bucket,
                album_count,
                track_count,
                total_duration_secs,
                cover_path,
                max_sample_rate,
                max_bit_depth
             FROM (
                SELECT
                    TRIM({col}) AS eff_artist,
                    MIN({sort_col}) AS artist_sort_key,
                    MIN(COALESCE(NULLIF({bucket_col}, ''), '#')) AS artist_alpha_bucket,
                    COUNT(1) AS album_count,
                    COALESCE(SUM(la.track_count), 0) AS track_count,
                    COALESCE(SUM(la.total_duration_secs), 0.0) AS total_duration_secs,
                    MAX(CASE WHEN la.cover_path IS NOT NULL AND la.cover_path != '' THEN la.cover_path ELSE NULL END) AS cover_path,
                    COALESCE(MAX(la.sample_rate), 0) AS max_sample_rate,
                    COALESCE(MAX(la.bit_depth), 0) AS max_bit_depth
                FROM local_albums la{where_sql}
                GROUP BY eff_artist
             )
             ORDER BY {order_sql}
             LIMIT ?{limit_idx} OFFSET ?{offset_idx}"
        );

        let mut stmt = conn.prepare(&page_sql).map_err(|e| e.to_string())?;
        let page_refs: Vec<&dyn rusqlite::ToSql> = bind_params
            .iter()
            .map(|v| v as &dyn rusqlite::ToSql)
            .collect();
        let rows = stmt
            .query_map(page_refs.as_slice(), |row| {
                let ac: i64 = row.get(3)?;
                let tc: i64 = row.get(4)?;
                let sr: i64 = row.get(7)?;
                let bd: i64 = row.get(8)?;
                Ok(ArtistSummaryRow {
                    artist: row.get(0)?,
                    artist_sort_key: row.get(1)?,
                    artist_alpha_bucket: row.get(2)?,
                    album_count: ac.max(0) as u32,
                    track_count: tc.max(0) as u32,
                    total_duration_secs: row.get(5)?,
                    cover_path: row.get(6)?,
                    max_sample_rate: sr.max(0) as u32,
                    max_bit_depth: bd.max(0) as u16,
                })
            })
            .map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(|e| e.to_string())?);
        }
        Ok((out, total.max(0) as u32))
    }

    /// Compute alpha buckets for `"artist"` | `"composer"` | `"label"`.
    pub fn compute_dimension_alpha_buckets(
        &self,
        dimension: Option<&str>,
        query: Option<&str>,
    ) -> AppResult<Vec<TrackAlphaBucket>> {
        let dim = dimension
            .map(str::trim)
            .unwrap_or("artist")
            .to_ascii_lowercase();
        let (col, sort_col, bucket_col) = match dim.as_str() {
            "composer" => ("la.composer", "la.composer_sort_key", "la.composer_alpha_bucket"),
            "label" => ("la.label", "la.label_sort_key", "la.label_alpha_bucket"),
            _ => return self.compute_artist_alpha_buckets(query),
        };
        let mut where_sql = format!(" WHERE TRIM({col}) != ''");
        let mut bind_params: Vec<rusqlite::types::Value> = Vec::new();
        if let Some(q) = query.map(str::trim).filter(|s| !s.is_empty()) {
            let pattern = format!("%{}%", q.to_lowercase());
            bind_params.push(rusqlite::types::Value::Text(pattern));
            let idx = bind_params.len();
            where_sql.push_str(&format!(
                " AND (LOWER({col}) LIKE ?{idx} OR LOWER({sort_col}) LIKE ?{idx})"
            ));
        }
        let sql = format!(
            "SELECT bucket, COUNT(1) AS cnt
             FROM (
                 SELECT TRIM({col}) AS eff_val,
                        MIN(COALESCE(NULLIF({bucket_col}, ''), '#')) AS bucket
                 FROM local_albums la{where_sql}
                 GROUP BY eff_val
             )
             GROUP BY bucket
             ORDER BY CASE WHEN bucket = '#' THEN 0 ELSE 1 END ASC, bucket ASC"
        );
        let conn = self.lock()?;
        let mut stmt = conn.prepare(&sql)?;
        let params_refs: Vec<&dyn rusqlite::ToSql> = bind_params
            .iter()
            .map(|v| v as &dyn rusqlite::ToSql)
            .collect();
        let rows = stmt.query_map(params_refs.as_slice(), |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
        })?;
        let mut running = 0u32;
        let mut buckets = Vec::with_capacity(27);
        for row in rows {
            let (bucket, cnt) = row?;
            buckets.push(TrackAlphaBucket {
                bucket,
                offset_index: running,
            });
            running = running.saturating_add(cnt.max(0) as u32);
        }
        Ok(buckets)
    }

    /// Return enriched albums belonging to a `"artist"` | `"composer"` | `"label"` entry.
    pub fn list_dimension_albums_enriched(
        &self,
        dimension: Option<&str>,
        name: &str,
    ) -> Result<Vec<EnrichedLocalAlbum>, String> {
        let dim = dimension
            .map(str::trim)
            .unwrap_or("artist")
            .to_ascii_lowercase();
        let target = name.trim();
        if target.is_empty() {
            return Ok(Vec::new());
        }
        let where_clause = match dim.as_str() {
            "composer" => "la.composer = ?1 COLLATE NOCASE",
            "label" => "la.label = ?1 COLLATE NOCASE",
            _ => return self.list_artist_albums_enriched(target),
        };
        let conn = self.lock().map_err(|e| e.to_string())?;
        let sql = format!(
            "SELECT {ALBUM_ENRICHED_SELECT_COLUMNS}
             FROM local_albums la
             WHERE {where_clause}
             ORDER BY COALESCE(la.release_year, 0) DESC, la.title_sort_key COLLATE NOCASE ASC, la.id ASC"
        );
        let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![target], Self::row_to_enriched_album)
            .map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(|e| e.to_string())?);
        }
        Ok(out)
    }

    /// Return tracks belonging to a `"artist"` | `"composer"` | `"label"` entry.
    pub fn list_dimension_tracks(
        &self,
        dimension: Option<&str>,
        name: &str,
        offset: usize,
        limit: usize,
    ) -> Result<Vec<LocalTrack>, String> {
        let dim = dimension
            .map(str::trim)
            .unwrap_or("artist")
            .to_ascii_lowercase();
        let target = name.trim();
        if target.is_empty() {
            return Ok(Vec::new());
        }
        let effective_limit = if limit == 0 {
            DEFAULT_PAGE_LIMIT as usize
        } else {
            limit.min(MAX_PAGE_LIMIT as usize)
        };
        let sql = match dim.as_str() {
            "composer" => format!(
                "SELECT {TRACK_SELECT_COLUMNS}
                 FROM local_tracks lt
                 LEFT JOIN local_albums la ON la.id = lt.album_id
                 WHERE lt.composer = ?1 COLLATE NOCASE
                    OR la.composer = ?1 COLLATE NOCASE
                 ORDER BY la.title_sort_key COLLATE NOCASE ASC, lt.disc_no ASC, lt.track_no ASC, lt.id ASC
                 LIMIT ?2 OFFSET ?3"
            ),
            "label" => format!(
                "SELECT {TRACK_SELECT_COLUMNS}
                 FROM local_tracks lt
                 INNER JOIN local_albums la ON la.id = lt.album_id
                 WHERE la.label = ?1 COLLATE NOCASE
                 ORDER BY la.title_sort_key COLLATE NOCASE ASC, lt.disc_no ASC, lt.track_no ASC, lt.id ASC
                 LIMIT ?2 OFFSET ?3"
            ),
            _ => return self.list_artist_tracks(target, offset, limit),
        };
        let conn = self.lock().map_err(|e| e.to_string())?;
        let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(
                params![target, effective_limit as i64, offset as i64],
                Self::row_to_track,
            )
            .map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(|e| e.to_string())?);
        }
        Ok(out)
    }

    /// Atomically update renamed track paths & stable IDs in-place inside a single SQLite
    /// transaction while preserving `is_favorite`, `playlist_tracks` ordering, `audio-cover://` URIs,
    /// `track_play_stats`, `play_history_log`, and `local_file_probe_cache`.
    /// Each tuple is `(old_track_id, new_track_id, old_path, new_path, old_cover_uri, new_cover_uri)`.
    pub fn update_renamed_track_paths_in_place(
        &self,
        album_id: &str,
        renames: &[(String, String, String, String, String, String)],
    ) -> Result<(), String> {
        if renames.is_empty() {
            return Ok(());
        }
        let mut conn = self.lock().map_err(|e| e.to_string())?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;

        // 1. Snapshot and detach playlist memberships for tracks whose IDs are changing.
        let mut saved_playlists: Vec<(String, String, i64, i64)> = Vec::new();
        for (old_id, new_id, _, _, _, _) in renames {
            if old_id == new_id {
                continue;
            }
            {
                let mut stmt = tx
                    .prepare(
                        "SELECT playlist_id, position, added_at FROM playlist_tracks WHERE track_id = ?1",
                    )
                    .map_err(|e| e.to_string())?;
                let rows = stmt
                    .query_map(params![old_id], |r| {
                        Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?))
                    })
                    .map_err(|e| e.to_string())?;
                for row in rows {
                    let (pid, pos, added_at) = row.map_err(|e| e.to_string())?;
                    saved_playlists.push((pid, new_id.clone(), pos, added_at));
                }
            }
            tx.execute(
                "DELETE FROM playlist_tracks WHERE track_id = ?1",
                params![old_id],
            )
            .map_err(|e| e.to_string())?;
        }

        // 2. Phase A: move changing track IDs to collision-free temporary IDs.
        let tmp_prefix = format!("__normtmp_{}_", &uuid::Uuid::new_v4().simple().to_string()[..8]);
        for (idx, (old_id, new_id, _, _, _, _)) in renames.iter().enumerate() {
            if old_id != new_id {
                let tmp_id = format!("{tmp_prefix}{idx}");
                tx.execute(
                    "UPDATE local_tracks SET id = ?1 WHERE id = ?2",
                    params![tmp_id, old_id],
                )
                .map_err(|e| e.to_string())?;
            }
        }

        // 3. Phase B: commit final track IDs, file paths, cover URIs, stats, and probe cache.
        for (idx, (old_id, new_id, old_path, new_path, old_cover, new_cover)) in
            renames.iter().enumerate()
        {
            let cur_id = if old_id != new_id {
                format!("{tmp_prefix}{idx}")
            } else {
                old_id.clone()
            };
            tx.execute(
                "UPDATE local_tracks
                 SET id = ?1,
                     file_path = ?2,
                     cover_path = CASE WHEN cover_path = ?3 THEN ?4 ELSE cover_path END
                 WHERE id = ?5",
                params![new_id, new_path, old_cover, new_cover, cur_id],
            )
            .map_err(|e| e.to_string())?;

            tx.execute(
                "UPDATE local_albums
                 SET cover_path = ?2
                 WHERE id = ?1 AND cover_path = ?3",
                params![album_id, new_cover, old_cover],
            )
            .map_err(|e| e.to_string())?;

            let _ = tx.execute(
                "UPDATE track_play_stats SET file_path = ?1 WHERE file_path = ?2",
                params![new_path, old_path],
            );
            let _ = tx.execute(
                "UPDATE play_history_log SET file_path = ?1 WHERE file_path = ?2",
                params![new_path, old_path],
            );

            let old_norm = crate::audio::scanner::normalize_path_key_lexical(Path::new(old_path));
            let new_norm = crate::audio::scanner::normalize_path_key_lexical(Path::new(new_path));
            if old_norm != new_norm {
                let _ = tx.execute(
                    "UPDATE OR REPLACE local_file_probe_cache SET file_path = ?1 WHERE file_path = ?2",
                    params![new_norm, old_norm],
                );
            }
        }

        // 4. Re-attach saved playlist entries onto the migrated track IDs.
        for (pid, new_id, pos, added_at) in saved_playlists {
            tx.execute(
                "INSERT OR IGNORE INTO playlist_tracks (playlist_id, track_id, position, added_at)
                 VALUES (?1, ?2, ?3, ?4)",
                params![pid, new_id, pos, added_at],
            )
            .map_err(|e| e.to_string())?;
        }

        tx.commit().map_err(|e| e.to_string())?;
        Ok(())
    }

    /// Update parsed `(disc_no, track_no, title, artist)` in-place after `filename_to_tags` writeback,
    /// preserving track IDs, favorites, playlists, and play statistics.
    pub fn update_track_parsed_tags_batch(
        &self,
        updates: &[(String, u32, u32, String, String)],
    ) -> Result<(), String> {
        if updates.is_empty() {
            return Ok(());
        }
        let mut conn = self.lock().map_err(|e| e.to_string())?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        {
            let mut stmt = tx
                .prepare(
                    "UPDATE local_tracks
                     SET disc_no = ?2,
                         track_no = ?3,
                         title = CASE WHEN ?4 != '' THEN ?4 ELSE title END,
                         artist = CASE WHEN ?5 != '' THEN ?5 ELSE artist END,
                         title_sort_key = CASE WHEN ?4 != '' THEN ?6 ELSE title_sort_key END,
                         title_alpha_bucket = CASE WHEN ?4 != '' THEN ?7 ELSE title_alpha_bucket END,
                         artist_sort_key = CASE WHEN ?5 != '' THEN ?8 ELSE artist_sort_key END,
                         artist_alpha_bucket = CASE WHEN ?5 != '' THEN ?9 ELSE artist_alpha_bucket END
                     WHERE id = ?1",
                )
                .map_err(|e| e.to_string())?;
            for (tid, disc_no, track_no, title, artist) in updates {
                let t = title.trim();
                let a = artist.trim();
                stmt.execute(params![
                    tid,
                    (*disc_no).max(1) as i64,
                    (*track_no).max(1) as i64,
                    t,
                    a,
                    compute_nonempty_sort_key(t),
                    compute_bucket_string(t),
                    compute_nonempty_sort_key(a),
                    compute_bucket_string(a),
                ])
                .map_err(|e| e.to_string())?;
            }
        }
        tx.commit().map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn update_local_album_cover(
        &self,
        album_id: &str,
        cover_path: Option<&str>,
        updated_at: i64,
    ) -> AppResult<()> {
        let mut conn = self.lock()?;
        let tx = conn.transaction()?;
        let changed = tx.execute(
            "UPDATE local_albums SET cover_path = ?2, cover_updated_at = ?3 WHERE id = ?1",
            params![album_id, cover_path, updated_at],
        )?;
        if changed == 0 {
            return Err(AppError::NotFound(format!("Album {album_id} not found")));
        }
        tx.execute(
            "UPDATE local_tracks SET cover_path = ?2 WHERE album_id = ?1",
            params![album_id, cover_path],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Update an album's `cover_path` & `cover_updated_at` (also healing `local_tracks.cover_path`).
    pub fn update_album_cover_path(
        &self,
        album_id: &str,
        cover_path: Option<&str>,
        cover_updated_at: i64,
    ) -> AppResult<()> {
        self.update_local_album_cover(album_id, cover_path, cover_updated_at)
    }

    pub fn record_cover_fetch_attempt(
        &self,
        album_id: &str,
        status: &str,
        source: Option<&str>,
    ) -> AppResult<()> {
        let now = Utc::now().timestamp();
        let conn = self.lock()?;
        conn.execute(
            "INSERT INTO cover_fetch_attempts (album_id, last_attempt_at, status, source)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(album_id) DO UPDATE SET
                 last_attempt_at = excluded.last_attempt_at,
                 status = excluded.status,
                 source = excluded.source",
            params![album_id, now, status, source],
        )?;
        Ok(())
    }

    pub fn get_cover_fetch_attempt(&self, album_id: &str) -> AppResult<Option<(i64, String)>> {
        let conn = self.lock()?;
        let entry = conn
            .query_row(
                "SELECT last_attempt_at, status FROM cover_fetch_attempts WHERE album_id = ?1",
                params![album_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        Ok(entry)
    }

    pub fn update_local_album_meta_and_folder(
        &self,
        album_id: &str,
        title: &str,
        artist: &str,
        new_folder_path: Option<&str>,
        new_cover_path: Option<&str>,
        track_path_updates: &[(String, String, Option<String>)],
    ) -> AppResult<LocalAlbum> {
        let mut conn = self.lock()?;
        let tx = conn.transaction()?;

        let existing: Option<(String, String, Option<String>, i64)> = tx
            .query_row(
                "SELECT artist, folder_path, cover_path, cover_updated_at
                 FROM local_albums WHERE id = ?1",
                params![album_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .optional()?;

        let Some((old_artist, old_folder_path, old_cover_path, old_cover_updated_at)) = existing
        else {
            return Err(AppError::NotFound(format!("Album {album_id} not found")));
        };

        let effective_folder_path = new_folder_path.unwrap_or(old_folder_path.as_str());
        let (effective_cover_path, effective_cover_updated_at) = match new_cover_path {
            Some(path) => {
                let ts = if old_cover_path.as_deref() != Some(path) {
                    Utc::now().timestamp()
                } else {
                    old_cover_updated_at
                };
                (Some(path.to_string()), ts)
            }
            None => (old_cover_path, old_cover_updated_at),
        };

        let title_sort_key = compute_nonempty_sort_key(title);
        let title_alpha_bucket = compute_bucket_string(title);
        let artist_sort_key = compute_nonempty_sort_key(artist);
        let artist_alpha_bucket = compute_bucket_string(artist);

        tx.execute(
            "UPDATE local_albums
             SET title = ?2,
                 artist = ?3,
                 folder_path = ?4,
                 cover_path = ?5,
                 cover_updated_at = ?6,
                 title_sort_key = ?7,
                 title_alpha_bucket = ?8,
                 artist_sort_key = ?9,
                 artist_alpha_bucket = ?10
             WHERE id = ?1",
            params![
                album_id,
                title,
                artist,
                effective_folder_path,
                effective_cover_path,
                effective_cover_updated_at,
                title_sort_key,
                title_alpha_bucket,
                artist_sort_key,
                artist_alpha_bucket,
            ],
        )?;

        for (track_id, new_file_path, new_cue_path) in track_path_updates {
            tx.execute(
                "UPDATE local_tracks
                 SET file_path = ?2, cue_path = ?3
                 WHERE id = ?1 AND album_id = ?4",
                params![track_id, new_file_path, new_cue_path, album_id],
            )?;
        }

        if new_cover_path.is_some() {
            tx.execute(
                "UPDATE local_tracks SET cover_path = ?2 WHERE album_id = ?1",
                params![album_id, effective_cover_path],
            )?;
        }

        if artist != old_artist {
            tx.execute(
                "UPDATE local_tracks
                 SET artist = ?2,
                     artist_sort_key = ?4,
                     artist_alpha_bucket = ?5
                 WHERE album_id = ?1
                   AND (artist = ?3 OR TRIM(artist) = '' OR LOWER(TRIM(artist)) = LOWER(TRIM(?3)))",
                params![
                    album_id,
                    artist,
                    old_artist,
                    artist_sort_key,
                    artist_alpha_bucket,
                ],
            )?;
        }

        let updated = tx.query_row(
            "SELECT id, title, artist, format_badge, sample_rate, bit_depth,
                    cover_path, cover_updated_at, folder_path, track_count, total_duration_secs,
                    is_favorite, added_at
             FROM local_albums WHERE id = ?1",
            params![album_id],
            Self::row_to_album,
        )?;

        tx.commit()?;
        Ok(updated)
    }

    fn normalize_cover_search_text(input: &str) -> String {
        let mut out = String::with_capacity(input.len());
        let mut prev_space = true;
        for ch in input.chars() {
            if ch.is_alphanumeric() {
                for lc in ch.to_lowercase() {
                    out.push(lc);
                }
                prev_space = false;
            } else if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        }
        out.trim().to_string()
    }

    fn is_format_noise_token(token: &str) -> bool {
        matches!(
            token,
            "flac"
                | "wav"
                | "dsd"
                | "dsd64"
                | "dsd128"
                | "dsd256"
                | "dsd512"
                | "dsf"
                | "dff"
                | "ape"
                | "alac"
                | "mqa"
                | "mp3"
                | "aiff"
                | "hires"
                | "hi"
                | "res"
                | "24bit"
                | "16bit"
                | "32bit"
                | "44"
                | "1khz"
                | "44khz"
                | "48khz"
                | "88khz"
                | "96khz"
                | "176khz"
                | "192khz"
                | "384khz"
                | "cd"
                | "sacd"
                | "iso"
        )
    }

    fn cached_cover_matches(
        q_artist_norm: &str,
        q_album_norm: &str,
        q_album_tokens: &[String],
        cand_title: &str,
        cand_artist: &str,
    ) -> bool {
        if q_artist_norm.is_empty() && q_album_norm.is_empty() {
            return false;
        }
        let c_title_norm = Self::normalize_cover_search_text(cand_title);
        let c_artist_norm = Self::normalize_cover_search_text(cand_artist);
        let combined = format!("{c_artist_norm} {c_title_norm}");

        let album_match = if q_album_norm.is_empty() {
            false
        } else if c_title_norm.contains(q_album_norm)
            || (c_title_norm.chars().count() >= 2 && q_album_norm.contains(&c_title_norm))
        {
            true
        } else if !q_album_tokens.is_empty() {
            let hits = q_album_tokens
                .iter()
                .filter(|tok| {
                    if tok.chars().count() == 1 && tok.is_ascii() {
                        c_title_norm.split_whitespace().any(|w| w == tok.as_str())
                    } else {
                        c_title_norm.contains(tok.as_str())
                    }
                })
                .count();
            hits > 0 && hits * 2 >= q_album_tokens.len()
        } else {
            false
        };

        let artist_match = if q_artist_norm.is_empty() {
            false
        } else {
            c_artist_norm.contains(q_artist_norm)
                || (c_artist_norm.chars().count() >= 2 && q_artist_norm.contains(&c_artist_norm))
                || combined.contains(q_artist_norm)
        };

        if !q_album_norm.is_empty() && !q_artist_norm.is_empty() {
            album_match && (c_artist_norm.is_empty() || artist_match)
        } else if !q_album_norm.is_empty() {
            album_match
        } else {
            artist_match
        }
    }

    pub fn search_cached_site_covers(
        &self,
        artist: &str,
        album: &str,
    ) -> AppResult<Vec<(String, String, String)>> {
        let q_artist_norm = Self::normalize_cover_search_text(artist);
        let q_album_norm = Self::normalize_cover_search_text(album);
        if q_artist_norm.is_empty() && q_album_norm.is_empty() {
            return Ok(Vec::new());
        }

        let q_album_tokens: Vec<String> = q_album_norm
            .split_whitespace()
            .filter(|t| !t.is_empty() && !Self::is_format_noise_token(t))
            .map(|t| t.to_string())
            .collect();

        let conn = self.lock()?;
        let mut results: Vec<(String, String, String)> = Vec::new();
        let mut seen_urls = HashSet::<String>::new();

        let mut push_candidate = |title: &str, cand_artist: &str, cover_url: &str| {
            if results.len() >= 24 {
                return;
            }
            let url = cover_url.trim();
            let lower = url.to_ascii_lowercase();
            if !(lower.starts_with("http://") || lower.starts_with("https://")) {
                return;
            }
            if !Self::cached_cover_matches(
                &q_artist_norm,
                &q_album_norm,
                &q_album_tokens,
                title,
                cand_artist,
            ) {
                return;
            }
            if seen_urls.insert(url.to_string()) {
                results.push((
                    title.trim().to_string(),
                    cand_artist.trim().to_string(),
                    url.to_string(),
                ));
            }
        };

        // 1. Scan persisted download tasks (`tasks` table)
        if let Ok(mut stmt) = conn.prepare(
            "SELECT album_title, artist, cover_url
             FROM tasks
             WHERE cover_url IS NOT NULL AND cover_url != ''
             ORDER BY updated_at DESC",
        ) {
            if let Ok(rows) = stmt.query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            }) {
                for row in rows.flatten() {
                    push_candidate(&row.0, &row.1, &row.2);
                }
            }
        }

        // 2. Scan persisted site cache payloads (`site_cache`)
        if let Ok(mut stmt) = conn.prepare(
            "SELECT payload_json FROM site_cache ORDER BY fetched_at DESC",
        ) {
            if let Ok(rows) = stmt.query_map([], |row| row.get::<_, String>(0)) {
                for payload_json in rows.flatten() {
                    let Ok(val) = serde_json::from_str::<serde_json::Value>(&payload_json) else {
                        continue;
                    };

                    if let Some(cover) = val.get("coverUrl").and_then(|v| v.as_str()) {
                        let t = val.get("title").and_then(|v| v.as_str()).unwrap_or("");
                        let a = val.get("artist").and_then(|v| v.as_str()).unwrap_or("");
                        push_candidate(t, a, cover);
                    }

                    if let Some(items) = val.get("items").and_then(|v| v.as_array()) {
                        for item in items {
                            if let Some(cover) = item.get("coverUrl").and_then(|v| v.as_str()) {
                                let t = item.get("title").and_then(|v| v.as_str()).unwrap_or("");
                                let a = item.get("artist").and_then(|v| v.as_str()).unwrap_or("");
                                push_candidate(t, a, cover);
                            }
                        }
                    }

                    if let Some(groups) = val.get("latestGroups").and_then(|v| v.as_array()) {
                        for grp in groups {
                            if let Some(items) = grp.get("items").and_then(|v| v.as_array()) {
                                for item in items {
                                    if let Some(cover) =
                                        item.get("coverUrl").and_then(|v| v.as_str())
                                    {
                                        let t = item
                                            .get("title")
                                            .and_then(|v| v.as_str())
                                            .unwrap_or("");
                                        let a = item
                                            .get("artist")
                                            .and_then(|v| v.as_str())
                                            .unwrap_or("");
                                        push_candidate(t, a, cover);
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        Ok(results)
    }

    pub fn list_all_album_folders(&self) -> AppResult<Vec<(String, String)>> {
        let conn = self.lock()?;
        let mut stmt = conn.prepare("SELECT id, folder_path FROM local_albums")?;
        let rows = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    pub fn delete_local_album(&self, id: &str) -> AppResult<()> {
        let mut conn = self.lock()?;
        let tx = conn.transaction()?;

        let folder_opt: Option<String> = tx
            .query_row(
                "SELECT folder_path FROM local_albums WHERE id = ?1",
                params![id],
                |row| row.get(0),
            )
            .optional()?;
        let album_tracks: Vec<(String, String)> = {
            let mut stmt =
                tx.prepare("SELECT id, file_path FROM local_tracks WHERE album_id = ?1")?;
            let rows = stmt.query_map(params![id], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?;
            let mut list = Vec::new();
            for row in rows {
                list.push(row?);
            }
            list
        };

        Self::delete_probe_cache_for_album_tx(&tx, id)?;
        tx.execute("DELETE FROM local_albums WHERE id = ?1", params![id])?;

        if let Some(ref folder) = folder_opt {
            Self::invalidate_scan_dir_cache_for_dir_tx(&tx, folder)?;
        }
        for (tid, fp) in &album_tracks {
            Self::delete_track_side_caches_tx(&tx, tid, fp)?;
        }
        let _ = tx.execute(
            "DELETE FROM album_play_stats WHERE album_id = ?1",
            params![id],
        );
        let _ = tx.execute(
            "DELETE FROM cover_fetch_attempts WHERE album_id = ?1",
            params![id],
        );

        tx.commit()?;
        self.bump_library_generation();
        Ok(())
    }

    // -------------------------------------------------------------------------
    // Album Play Stats (`album_play_stats`)
    // -------------------------------------------------------------------------

    pub fn record_album_play(&self, album_id: &str) -> AppResult<()> {
        let normalized = album_id.trim();
        if normalized.is_empty() || normalized.starts_with("dap::") {
            return Ok(());
        }
        let now = Utc::now().timestamp();
        let conn = self.lock()?;
        conn.execute(
            r#"
            INSERT INTO album_play_stats (album_id, play_count, last_played_at)
            VALUES (?1, 1, ?2)
            ON CONFLICT(album_id) DO UPDATE SET
                play_count = play_count + 1,
                last_played_at = MAX(last_played_at, excluded.last_played_at)
            "#,
            params![normalized, now],
        )?;
        Ok(())
    }

    pub fn list_album_play_stats(&self) -> AppResult<Vec<AlbumPlayStat>> {
        let conn = self.read_lock()?;
        let mut stmt = conn.prepare(
            "SELECT album_id, play_count, last_played_at
             FROM album_play_stats
             ORDER BY last_played_at DESC, play_count DESC, album_id ASC",
        )?;
        let rows = stmt.query_map([], |row| {
            let raw_play_count: i64 = row.get(1)?;
            Ok(AlbumPlayStat {
                album_id: row.get(0)?,
                play_count: raw_play_count.clamp(0, i64::from(u32::MAX)) as u32,
                last_played_at: row.get(2)?,
            })
        })?;
        let mut stats = Vec::new();
        for row in rows {
            stats.push(row?);
        }
        Ok(stats)
    }

    pub fn delete_album_play_stat(&self, album_id: &str) -> AppResult<()> {
        let normalized = album_id.trim();
        if normalized.is_empty() {
            return Ok(());
        }
        let conn = self.lock()?;
        conn.execute(
            "DELETE FROM album_play_stats WHERE album_id = ?1",
            params![normalized],
        )?;
        Ok(())
    }

    /// Idempotently restore a batch of album play statistics in a single transaction, keeping
    /// the maximum `play_count` and `last_played_at` on conflict.
    pub fn restore_album_play_stats_batch(&self, stats: &[AlbumPlayStat]) -> AppResult<usize> {
        if stats.is_empty() {
            return Ok(0);
        }
        let mut conn = self.lock()?;
        let tx = conn.transaction()?;
        let mut restored: usize = 0;
        {
            let mut stmt = tx.prepare(
                r#"
                INSERT INTO album_play_stats (album_id, play_count, last_played_at)
                VALUES (?1, ?2, ?3)
                ON CONFLICT(album_id) DO UPDATE SET
                    play_count = MAX(album_play_stats.play_count, excluded.play_count),
                    last_played_at = MAX(album_play_stats.last_played_at, excluded.last_played_at)
                WHERE excluded.play_count > album_play_stats.play_count
                   OR excluded.last_played_at > album_play_stats.last_played_at
                "#,
            )?;
            for stat in stats {
                let normalized = stat.album_id.trim();
                if normalized.is_empty() || normalized.starts_with("dap::") {
                    continue;
                }
                if stat.play_count == 0 && stat.last_played_at <= 0 {
                    continue;
                }
                let changed = stmt.execute(params![
                    normalized,
                    i64::from(stat.play_count),
                    stat.last_played_at.max(0),
                ])?;
                if changed > 0 {
                    restored = restored.saturating_add(1);
                }
            }
        }
        tx.commit()?;
        Ok(restored)
    }

    // -------------------------------------------------------------------------
    // Local Tracks & 30,000-Track Paged Queries
    // -------------------------------------------------------------------------

    pub fn delete_local_track(&self, track_id: &str) -> AppResult<Option<(String, bool)>> {
        let mut conn = self.lock()?;
        let tx = conn.transaction()?;

        let found: Option<(String, String)> = tx
            .query_row(
                "SELECT album_id, file_path FROM local_tracks WHERE id = ?1",
                params![track_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;

        let Some((album_id, file_path)) = found else {
            return Ok(None);
        };

        let album_folder: Option<String> = tx
            .query_row(
                "SELECT folder_path FROM local_albums WHERE id = ?1",
                params![album_id],
                |row| row.get(0),
            )
            .optional()?;

        tx.execute("DELETE FROM local_tracks WHERE id = ?1", params![track_id])?;
        Self::delete_probe_cache_for_file_tx(&tx, &file_path)?;
        if let Some(ref folder) = album_folder {
            Self::invalidate_scan_dir_cache_for_dir_tx(&tx, folder)?;
        }
        Self::delete_track_side_caches_tx(&tx, track_id, &file_path)?;

        let (remaining, total_duration, max_sr, max_bd, disc_count): (i64, f64, i64, i64, i64) = tx
            .query_row(
                "SELECT COUNT(1),
                        COALESCE(SUM(duration_secs), 0.0),
                        COALESCE(MAX(sample_rate), 0),
                        COALESCE(MAX(bit_depth), 0),
                        MAX(1, COUNT(DISTINCT disc_no))
                 FROM local_tracks
                 WHERE album_id = ?1",
                params![album_id],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                    ))
                },
            )?;

        let album_removed = if remaining <= 0 {
            Self::delete_probe_cache_for_album_tx(&tx, &album_id)?;
            tx.execute("DELETE FROM local_albums WHERE id = ?1", params![album_id])?;
            let _ = tx.execute(
                "DELETE FROM album_play_stats WHERE album_id = ?1",
                params![album_id],
            );
            let _ = tx.execute(
                "DELETE FROM cover_fetch_attempts WHERE album_id = ?1",
                params![album_id],
            );
            true
        } else {
            tx.execute(
                "UPDATE local_albums
                 SET track_count = ?1,
                     total_duration_secs = ?2,
                     sample_rate = ?3,
                     bit_depth = ?4,
                     disc_count = ?5
                 WHERE id = ?6",
                params![
                    remaining,
                    total_duration,
                    max_sr,
                    max_bd,
                    disc_count.max(1),
                    album_id
                ],
            )?;
            false
        };

        tx.commit()?;
        self.bump_library_generation();
        Ok(Some((album_id, album_removed)))
    }

    /// Atomic single-transaction batch deletion of tracks and/or whole albums, cleaning matching
    /// `local_file_probe_cache`, `scan_dir_cache`, `waveform_cache`, `track_play_stats`,
    /// `play_history_log`, `album_play_stats`, and `cover_fetch_attempts` entries, and updating
    /// surviving album counts, durations, specs, and `disc_count`.
    pub fn delete_library_batch(
        &self,
        track_ids: &[String],
        album_ids: &[String],
    ) -> AppResult<DeletedLibraryDelta> {
        if track_ids.is_empty() && album_ids.is_empty() {
            return Ok(DeletedLibraryDelta::default());
        }

        let mut conn = self.lock()?;
        let tx = conn.transaction()?;

        let mut delta = DeletedLibraryDelta::default();
        let mut removed_album_set: HashSet<String> = HashSet::new();
        let mut removed_track_set: HashSet<String> = HashSet::new();
        let mut affected_album_ids: Vec<String> = Vec::new();
        let mut affected_album_set: HashSet<String> = HashSet::new();

        // 1. Delete explicitly requested whole albums first.
        for raw_album_id in album_ids {
            let aid = raw_album_id.trim();
            if aid.is_empty() || !removed_album_set.insert(aid.to_string()) {
                continue;
            }
            let folder_opt: Option<String> = tx
                .query_row(
                    "SELECT folder_path FROM local_albums WHERE id = ?1",
                    params![aid],
                    |row| row.get(0),
                )
                .optional()?;
            let Some(folder_path) = folder_opt else {
                removed_album_set.remove(aid);
                continue;
            };

            let album_tracks: Vec<(String, String)> = {
                let mut stmt =
                    tx.prepare("SELECT id, file_path FROM local_tracks WHERE album_id = ?1")?;
                let rows = stmt.query_map(params![aid], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })?;
                let mut list = Vec::new();
                for row in rows {
                    list.push(row?);
                }
                list
            };
            for (tid, _) in &album_tracks {
                if removed_track_set.insert(tid.clone()) {
                    delta.removed_track_ids.push(tid.clone());
                }
            }

            Self::delete_probe_cache_for_album_tx(&tx, aid)?;
            tx.execute("DELETE FROM local_albums WHERE id = ?1", params![aid])?;
            Self::invalidate_scan_dir_cache_for_dir_tx(&tx, &folder_path)?;
            for (tid, fp) in &album_tracks {
                Self::delete_track_side_caches_tx(&tx, tid, fp)?;
            }
            let _ = tx.execute(
                "DELETE FROM album_play_stats WHERE album_id = ?1",
                params![aid],
            );
            let _ = tx.execute(
                "DELETE FROM cover_fetch_attempts WHERE album_id = ?1",
                params![aid],
            );
            delta.removed_album_ids.push(aid.to_string());
        }

        // 2. Delete explicitly requested individual tracks.
        for raw_track_id in track_ids {
            let tid = raw_track_id.trim();
            if tid.is_empty() || removed_track_set.contains(tid) {
                continue;
            }
            let found: Option<(String, String)> = tx
                .query_row(
                    "SELECT album_id, file_path FROM local_tracks WHERE id = ?1",
                    params![tid],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?;
            let Some((album_id, file_path)) = found else {
                continue;
            };
            let album_folder: Option<String> = tx
                .query_row(
                    "SELECT folder_path FROM local_albums WHERE id = ?1",
                    params![album_id],
                    |row| row.get(0),
                )
                .optional()?;

            tx.execute("DELETE FROM local_tracks WHERE id = ?1", params![tid])?;
            Self::delete_probe_cache_for_file_tx(&tx, &file_path)?;
            if let Some(ref folder) = album_folder {
                Self::invalidate_scan_dir_cache_for_dir_tx(&tx, folder)?;
            }
            Self::delete_track_side_caches_tx(&tx, tid, &file_path)?;

            removed_track_set.insert(tid.to_string());
            delta.removed_track_ids.push(tid.to_string());

            if !removed_album_set.contains(&album_id)
                && affected_album_set.insert(album_id.clone())
            {
                affected_album_ids.push(album_id);
            }
        }

        // 3. Recompute surviving album stats or drop albums whose last track was removed.
        for album_id in affected_album_ids {
            if removed_album_set.contains(&album_id) {
                continue;
            }
            let (remaining, total_duration, max_sr, max_bd, disc_count): (i64, f64, i64, i64, i64) =
                tx.query_row(
                    "SELECT COUNT(1),
                            COALESCE(SUM(duration_secs), 0.0),
                            COALESCE(MAX(sample_rate), 0),
                            COALESCE(MAX(bit_depth), 0),
                            MAX(1, COUNT(DISTINCT disc_no))
                     FROM local_tracks
                     WHERE album_id = ?1",
                    params![album_id],
                    |row| {
                        Ok((
                            row.get(0)?,
                            row.get(1)?,
                            row.get(2)?,
                            row.get(3)?,
                            row.get(4)?,
                        ))
                    },
                )?;

            if remaining <= 0 {
                let folder_opt: Option<String> = tx
                    .query_row(
                        "SELECT folder_path FROM local_albums WHERE id = ?1",
                        params![album_id],
                        |row| row.get(0),
                    )
                    .optional()?;
                Self::delete_probe_cache_for_album_tx(&tx, &album_id)?;
                tx.execute("DELETE FROM local_albums WHERE id = ?1", params![album_id])?;
                if let Some(ref folder) = folder_opt {
                    Self::invalidate_scan_dir_cache_for_dir_tx(&tx, folder)?;
                }
                let _ = tx.execute(
                    "DELETE FROM album_play_stats WHERE album_id = ?1",
                    params![album_id],
                );
                let _ = tx.execute(
                    "DELETE FROM cover_fetch_attempts WHERE album_id = ?1",
                    params![album_id],
                );
                if removed_album_set.insert(album_id.clone()) {
                    delta.removed_album_ids.push(album_id);
                }
            } else {
                tx.execute(
                    "UPDATE local_albums
                     SET track_count = ?1,
                         total_duration_secs = ?2,
                         sample_rate = ?3,
                         bit_depth = ?4,
                         disc_count = ?5
                     WHERE id = ?6",
                    params![
                        remaining,
                        total_duration,
                        max_sr,
                        max_bd,
                        disc_count.max(1),
                        album_id
                    ],
                )?;
                if let Some(updated_album) = tx
                    .query_row(
                        "SELECT id, title, artist, format_badge, sample_rate, bit_depth,
                                cover_path, cover_updated_at, folder_path, track_count, total_duration_secs,
                                is_favorite, added_at
                         FROM local_albums WHERE id = ?1",
                        params![album_id],
                        Self::row_to_album,
                    )
                    .optional()?
                {
                    delta.updated_albums.push(updated_album);
                }
            }
        }

        tx.commit()?;
        self.bump_library_generation();
        Ok(delta)
    }

    /// Update a single local track's metadata (and optional renamed `file_path`) atomically,
    /// invalidating any stale `local_file_probe_cache` entry for the old/new file path.
    pub fn update_local_track_meta(
        &self,
        track_id: &str,
        title: &str,
        artist: &str,
        disc_no: u32,
        track_no: u32,
        new_file_path: Option<&str>,
    ) -> AppResult<LocalTrack> {
        let clean_title = title.trim();
        let clean_artist = artist.trim();
        if clean_title.is_empty() {
            return Err(AppError::InvalidInput("曲目名称不能为空".to_string()));
        }
        if clean_artist.is_empty() {
            return Err(AppError::InvalidInput("艺人名称不能为空".to_string()));
        }

        let safe_disc_no = disc_no.max(1);
        let safe_track_no = track_no.max(1);

        let mut conn = self.lock()?;
        let tx = conn.transaction()?;

        let old_file_path: Option<String> = tx
            .query_row(
                "SELECT file_path FROM local_tracks WHERE id = ?1",
                params![track_id],
                |row| row.get(0),
            )
            .optional()?;
        let Some(old_file_path) = old_file_path else {
            return Err(AppError::NotFound(format!("Track {track_id} not found")));
        };

        let effective_file_path = new_file_path
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(old_file_path.as_str());

        let title_sort_key = compute_nonempty_sort_key(clean_title);
        let title_alpha_bucket = compute_bucket_string(clean_title);
        let artist_sort_key = compute_nonempty_sort_key(clean_artist);
        let artist_alpha_bucket = compute_bucket_string(clean_artist);

        tx.execute(
            "UPDATE local_tracks
             SET title = ?2,
                 artist = ?3,
                 disc_no = ?4,
                 track_no = ?5,
                 file_path = ?6,
                 title_sort_key = ?7,
                 title_alpha_bucket = ?8,
                 artist_sort_key = ?9,
                 artist_alpha_bucket = ?10
             WHERE id = ?1",
            params![
                track_id,
                clean_title,
                clean_artist,
                safe_disc_no as i64,
                safe_track_no as i64,
                effective_file_path,
                title_sort_key,
                title_alpha_bucket,
                artist_sort_key,
                artist_alpha_bucket,
            ],
        )?;

        Self::delete_probe_cache_for_file_tx(&tx, &old_file_path)?;
        if effective_file_path != old_file_path {
            Self::delete_probe_cache_for_file_tx(&tx, effective_file_path)?;
        }

        let select_sql = format!(
            "SELECT {TRACK_SELECT_COLUMNS}
             FROM local_tracks lt
             LEFT JOIN local_albums la ON la.id = lt.album_id
             WHERE lt.id = ?1"
        );
        let updated = tx.query_row(&select_sql, params![track_id], Self::row_to_track)?;

        tx.commit()?;
        Ok(updated)
    }

    /// Rebase all SQLite path references (`local_albums.folder_path`, `local_albums.cover_path`,
    /// `local_tracks.file_path`, `local_tracks.cue_path`, `local_tracks.cover_path`, and
    /// `local_file_probe_cache.file_path`) under `old_dir_prefix` to `new_dir_prefix` inside a
    /// single atomic transaction when a directory/album is moved or renamed in the File Manager.
    pub fn rebase_directory_tree_paths(
        &self,
        old_dir_prefix: &str,
        new_dir_prefix: &str,
    ) -> AppResult<u32> {
        let old_clean = Self::trim_dir_prefix(old_dir_prefix);
        let new_clean = Self::trim_dir_prefix(new_dir_prefix);
        if old_clean.is_empty() || new_clean.is_empty() {
            return Err(AppError::InvalidInput(
                "目录前缀不能为空".to_string(),
            ));
        }
        if old_clean == new_clean {
            return Ok(0);
        }

        let specs_plain = Self::build_prefix_range_specs(&old_clean, false);
        let specs_with_sacd = Self::build_prefix_range_specs(&old_clean, true);

        let mut conn = self.lock()?;
        let tx = conn.transaction()?;
        let mut updated_rows: u32 = 0;

        // 1. Rebase `local_albums.folder_path` and `local_albums.cover_path`
        let album_candidates: Vec<(String, String, Option<String>)> = {
            let mut bind_params: Vec<rusqlite::types::Value> =
                Vec::with_capacity(specs_plain.len() * 6);
            let mut clauses: Vec<String> = Vec::with_capacity(specs_plain.len() * 2);
            Self::append_prefix_range_predicates(
                "folder_path",
                &specs_plain,
                &mut bind_params,
                &mut clauses,
            );
            Self::append_prefix_range_predicates(
                "cover_path",
                &specs_plain,
                &mut bind_params,
                &mut clauses,
            );
            let sql = format!(
                "SELECT id, folder_path, cover_path
                 FROM local_albums
                 WHERE {}",
                clauses.join(" OR ")
            );
            let mut stmt = tx.prepare(&sql)?;
            let params_refs: Vec<&dyn rusqlite::ToSql> = bind_params
                .iter()
                .map(|v| v as &dyn rusqlite::ToSql)
                .collect();
            let rows = stmt.query_map(params_refs.as_slice(), |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?))
            })?;
            let mut list = Vec::new();
            for row in rows {
                list.push(row?);
            }
            list
        };

        if !album_candidates.is_empty() {
            let mut upd = tx.prepare(
                "UPDATE local_albums
                 SET folder_path = ?2,
                     cover_path = ?3
                 WHERE id = ?1",
            )?;
            for (album_id, folder_path, cover_path) in album_candidates {
                let rebased_folder =
                    Self::rebase_single_path(&folder_path, &old_clean, &new_clean);
                let rebased_cover = cover_path
                    .as_deref()
                    .and_then(|cp| Self::rebase_single_path(cp, &old_clean, &new_clean));
                if rebased_folder.is_some() || rebased_cover.is_some() {
                    let next_folder = rebased_folder.as_deref().unwrap_or(folder_path.as_str());
                    let next_cover = match rebased_cover {
                        Some(ref c) => Some(c.as_str()),
                        None => cover_path.as_deref(),
                    };
                    upd.execute(params![album_id, next_folder, next_cover])?;
                    updated_rows = updated_rows.saturating_add(1);
                }
            }
        }

        // 2. Rebase `local_tracks.file_path`, `local_tracks.cue_path`, and `local_tracks.cover_path`
        let track_candidates: Vec<(String, String, Option<String>, Option<String>)> = {
            let mut bind_params: Vec<rusqlite::types::Value> =
                Vec::with_capacity((specs_with_sacd.len() + specs_plain.len() * 2) * 3);
            let mut clauses: Vec<String> =
                Vec::with_capacity(specs_with_sacd.len() + specs_plain.len() * 2);
            Self::append_prefix_range_predicates(
                "file_path",
                &specs_with_sacd,
                &mut bind_params,
                &mut clauses,
            );
            Self::append_prefix_range_predicates(
                "cue_path",
                &specs_plain,
                &mut bind_params,
                &mut clauses,
            );
            Self::append_prefix_range_predicates(
                "cover_path",
                &specs_plain,
                &mut bind_params,
                &mut clauses,
            );
            let sql = format!(
                "SELECT id, file_path, cue_path, cover_path
                 FROM local_tracks
                 WHERE {}",
                clauses.join(" OR ")
            );
            let mut stmt = tx.prepare(&sql)?;
            let params_refs: Vec<&dyn rusqlite::ToSql> = bind_params
                .iter()
                .map(|v| v as &dyn rusqlite::ToSql)
                .collect();
            let rows = stmt.query_map(params_refs.as_slice(), |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
            })?;
            let mut list = Vec::new();
            for row in rows {
                list.push(row?);
            }
            list
        };

        if !track_candidates.is_empty() {
            let mut upd = tx.prepare(
                "UPDATE local_tracks
                 SET file_path = ?2,
                     cue_path = ?3,
                     cover_path = ?4
                 WHERE id = ?1",
            )?;
            for (track_id, file_path, cue_path, cover_path) in track_candidates {
                let rebased_file = Self::rebase_single_path(&file_path, &old_clean, &new_clean);
                let rebased_cue = cue_path
                    .as_deref()
                    .and_then(|cp| Self::rebase_single_path(cp, &old_clean, &new_clean));
                let rebased_cover = cover_path
                    .as_deref()
                    .and_then(|cp| Self::rebase_single_path(cp, &old_clean, &new_clean));
                if rebased_file.is_some() || rebased_cue.is_some() || rebased_cover.is_some() {
                    let next_file = rebased_file.as_deref().unwrap_or(file_path.as_str());
                    let next_cue = match rebased_cue {
                        Some(ref c) => Some(c.as_str()),
                        None => cue_path.as_deref(),
                    };
                    let next_cover = match rebased_cover {
                        Some(ref c) => Some(c.as_str()),
                        None => cover_path.as_deref(),
                    };
                    upd.execute(params![track_id, next_file, next_cue, next_cover])?;
                    updated_rows = updated_rows.saturating_add(1);
                }
            }
        }

        // 3. Rebase `local_file_probe_cache.file_path`
        let cache_candidates: Vec<String> = {
            let mut bind_params: Vec<rusqlite::types::Value> =
                Vec::with_capacity(specs_plain.len() * 3);
            let mut clauses: Vec<String> = Vec::with_capacity(specs_plain.len());
            Self::append_prefix_range_predicates(
                "file_path",
                &specs_plain,
                &mut bind_params,
                &mut clauses,
            );
            let sql = format!(
                "SELECT file_path
                 FROM local_file_probe_cache
                 WHERE {}",
                clauses.join(" OR ")
            );
            let mut stmt = tx.prepare(&sql)?;
            let params_refs: Vec<&dyn rusqlite::ToSql> = bind_params
                .iter()
                .map(|v| v as &dyn rusqlite::ToSql)
                .collect();
            let rows = stmt.query_map(params_refs.as_slice(), |row| row.get::<_, String>(0))?;
            let mut list = Vec::new();
            for row in rows {
                list.push(row?);
            }
            list
        };

        if !cache_candidates.is_empty() {
            let mut del_conflict =
                tx.prepare("DELETE FROM local_file_probe_cache WHERE file_path = ?1")?;
            let mut upd_cache = tx.prepare(
                "UPDATE local_file_probe_cache SET file_path = ?2 WHERE file_path = ?1",
            )?;
            for old_cache_path in cache_candidates {
                if let Some(next_cache_path) =
                    Self::rebase_single_path(&old_cache_path, &old_clean, &new_clean)
                {
                    if next_cache_path != old_cache_path {
                        del_conflict.execute(params![&next_cache_path])?;
                        upd_cache.execute(params![&old_cache_path, &next_cache_path])?;
                        updated_rows = updated_rows.saturating_add(1);
                    }
                }
            }
        }

        tx.commit()?;
        Ok(updated_rows)
    }

    pub fn toggle_album_favorite(&self, id: &str) -> AppResult<bool> {
        let conn = self.lock()?;
        let current: Option<i64> = conn
            .query_row(
                "SELECT is_favorite FROM local_albums WHERE id = ?1",
                params![id],
                |row| row.get(0),
            )
            .optional()?;
        let next = match current {
            Some(v) => v == 0,
            None => return Err(AppError::NotFound(format!("Album {id} not found"))),
        };
        conn.execute(
            "UPDATE local_albums SET is_favorite = ?1 WHERE id = ?2",
            params![if next { 1 } else { 0 }, id],
        )?;
        self.bump_library_generation();
        Ok(next)
    }

    pub fn set_album_favorite(&self, id: &str, favorite: bool) -> AppResult<()> {
        let conn = self.lock()?;
        conn.execute(
            "UPDATE local_albums SET is_favorite = ?1 WHERE id = ?2",
            params![if favorite { 1 } else { 0 }, id],
        )?;
        self.bump_library_generation();
        Ok(())
    }

    pub fn replace_album_tracks(&self, album_id: &str, tracks: &[LocalTrack]) -> AppResult<()> {
        self.replace_album_tracks_v3(album_id, tracks, "")
            .map_err(AppError::Database)
    }

    /// Replace all tracks for `album_id` atomically while populating Schema v3 sort keys,
    /// alpha buckets, `album_artist`, `res_tier`, and `container`.
    pub fn replace_album_tracks_v3(
        &self,
        album_id: &str,
        tracks: &[LocalTrack],
        album_artist: &str,
    ) -> Result<(), String> {
        let mut conn = self.lock().map_err(|e| e.to_string())?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;

        let mut prev_favs: HashMap<String, bool> = HashMap::new();
        {
            let mut stmt = tx
                .prepare("SELECT id, is_favorite FROM local_tracks WHERE album_id = ?1")
                .map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map(params![album_id], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)? != 0))
                })
                .map_err(|e| e.to_string())?;
            for row in rows {
                let (tid, fav) = row.map_err(|e| e.to_string())?;
                prev_favs.insert(tid, fav);
            }

            let mut by_id_stmt = tx
                .prepare("SELECT is_favorite FROM local_tracks WHERE id = ?1")
                .map_err(|e| e.to_string())?;
            for t in tracks {
                if !prev_favs.contains_key(&t.id) {
                    if let Some(fav) = by_id_stmt
                        .query_row(params![t.id], |r| Ok(r.get::<_, i64>(0)? != 0))
                        .optional()
                        .map_err(|e| e.to_string())?
                    {
                        prev_favs.insert(t.id.clone(), fav);
                    }
                }
            }
        }

        let mut prev_playlist_links: Vec<(String, String, i64, i64)> = Vec::new();
        let mut seen_playlist_pairs: HashSet<(String, String)> = HashSet::new();
        {
            let mut stmt = tx
                .prepare(
                    "SELECT pt.playlist_id, pt.track_id, pt.position, pt.added_at
                     FROM playlist_tracks pt
                     INNER JOIN local_tracks lt ON lt.id = pt.track_id
                     WHERE lt.album_id = ?1",
                )
                .map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map(params![album_id], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
                })
                .map_err(|e| e.to_string())?;
            for row in rows {
                let item: (String, String, i64, i64) = row.map_err(|e| e.to_string())?;
                if seen_playlist_pairs.insert((item.0.clone(), item.1.clone())) {
                    prev_playlist_links.push(item);
                }
            }

            let mut pt_by_id_stmt = tx
                .prepare(
                    "SELECT playlist_id, track_id, position, added_at
                     FROM playlist_tracks
                     WHERE track_id = ?1",
                )
                .map_err(|e| e.to_string())?;
            for t in tracks {
                let rows = pt_by_id_stmt
                    .query_map(params![t.id], |r| {
                        Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
                    })
                    .map_err(|e| e.to_string())?;
                for row in rows {
                    let item: (String, String, i64, i64) = row.map_err(|e| e.to_string())?;
                    if seen_playlist_pairs.insert((item.0.clone(), item.1.clone())) {
                        prev_playlist_links.push(item);
                    }
                }
            }
        }

        tx.execute(
            "DELETE FROM local_tracks WHERE album_id = ?1",
            params![album_id],
        )
        .map_err(|e| e.to_string())?;
        {
            let mut del_by_id = tx
                .prepare("DELETE FROM local_tracks WHERE id = ?1")
                .map_err(|e| e.to_string())?;
            for t in tracks {
                del_by_id
                    .execute(params![t.id])
                    .map_err(|e| e.to_string())?;
            }
        }

        let eff_album_artist_clean = album_artist.trim();
        let mut inserted_ids = HashSet::new();
        {
            let mut insert_stmt = tx
                .prepare(
                    r#"
                    INSERT INTO local_tracks (
                        id, album_id, disc_no, track_no, title, artist,
                        file_path, cue_path, start_secs, end_secs, duration_secs,
                        format, sample_rate, bit_depth, channels, bitrate_kbps, is_favorite, cover_path,
                        album_artist, title_sort_key, title_alpha_bucket,
                        artist_sort_key, artist_alpha_bucket, res_tier, container
                    ) VALUES (
                        ?1, ?2, ?3, ?4, ?5, ?6,
                        ?7, ?8, ?9, ?10, ?11,
                        ?12, ?13, ?14, ?15, ?16, ?17, ?18,
                        ?19, ?20, ?21,
                        ?22, ?23, ?24, ?25
                    )
                    "#,
                )
                .map_err(|e| e.to_string())?;

            for t in tracks {
                let fav = prev_favs.get(&t.id).copied().unwrap_or(t.is_favorite);
                let eff_artist = if eff_album_artist_clean.is_empty() {
                    t.artist.as_str()
                } else {
                    eff_album_artist_clean
                };
                let title_sort_key = compute_nonempty_sort_key(&t.title);
                let title_alpha_bucket = compute_bucket_string(&t.title);
                let artist_sort_key = compute_nonempty_sort_key(eff_artist);
                let artist_alpha_bucket = compute_bucket_string(eff_artist);
                let res_tier = classify_res_tier(
                    &t.format,
                    t.sample_rate,
                    t.bit_depth,
                    t.cue_path.as_deref(),
                    Some(&t.file_path),
                    None,
                );
                let container = classify_container(&t.format, Some(&t.file_path), None);
                inserted_ids.insert(t.id.clone());
                insert_stmt
                    .execute(params![
                        t.id,
                        album_id,
                        t.disc_no as i64,
                        t.track_no as i64,
                        t.title,
                        t.artist,
                        t.file_path,
                        t.cue_path,
                        t.start_secs,
                        t.end_secs,
                        t.duration_secs,
                        t.format,
                        t.sample_rate as i64,
                        t.bit_depth as i64,
                        t.channels as i64,
                        t.bitrate_kbps as i64,
                        if fav { 1 } else { 0 },
                        t.cover_path,
                        eff_album_artist_clean,
                        title_sort_key,
                        title_alpha_bucket,
                        artist_sort_key,
                        artist_alpha_bucket,
                        res_tier,
                        container,
                    ])
                    .map_err(|e| e.to_string())?;
            }
        }

        for (pid, tid, pos, added_at) in prev_playlist_links {
            if inserted_ids.contains(&tid) {
                let _ = tx.execute(
                    "INSERT OR IGNORE INTO playlist_tracks (playlist_id, track_id, position, added_at)
                     VALUES (?1, ?2, ?3, ?4)",
                    params![pid, tid, pos, added_at],
                );
            }
        }

        tx.commit().map_err(|e| e.to_string())?;
        self.bump_library_generation();
        Ok(())
    }

    fn row_to_track(row: &rusqlite::Row<'_>) -> rusqlite::Result<LocalTrack> {
        let disc: i64 = row.get(2)?;
        let track_no: i64 = row.get(3)?;
        let sr: i64 = row.get(12)?;
        let bd: i64 = row.get(13)?;
        let ch: i64 = row.get(14)?;
        let br: i64 = row.get(15)?;
        let fav: i64 = row.get(16)?;
        Ok(LocalTrack {
            id: row.get(0)?,
            album_id: row.get(1)?,
            disc_no: disc.max(1) as u32,
            track_no: track_no.max(1) as u32,
            title: row.get(4)?,
            artist: row.get(5)?,
            file_path: row.get(6)?,
            cue_path: row.get(7)?,
            start_secs: row.get(8)?,
            end_secs: row.get(9)?,
            duration_secs: row.get(10)?,
            format: row.get(11)?,
            sample_rate: sr.max(0) as u32,
            bit_depth: bd.max(0) as u16,
            channels: ch.max(0) as u16,
            bitrate_kbps: br.max(0) as u32,
            is_favorite: fav != 0,
            cover_path: row.get(17)?,
        })
    }

    pub fn get_album_tracks(&self, album_id: &str) -> AppResult<Vec<LocalTrack>> {
        let conn = self.read_lock()?;
        let sql = format!(
            "SELECT {TRACK_SELECT_COLUMNS}
             FROM local_tracks lt
             LEFT JOIN local_albums la ON la.id = lt.album_id
             WHERE lt.album_id = ?1
             ORDER BY lt.disc_no ASC, lt.track_no ASC, lt.title COLLATE NOCASE ASC"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(params![album_id], Self::row_to_track)?;
        let mut tracks = Vec::new();
        for row in rows {
            tracks.push(row?);
        }
        Ok(tracks)
    }

    /// Single-query batch fetch of every track across the entire library (eliminates N+1 loops
    /// over 1,947+ albums during LAN manifest, journal export/merge, and PC sync).
    pub fn list_all_local_tracks_batch(&self) -> AppResult<Vec<LocalTrack>> {
        let conn = self.read_lock()?;
        let sql = format!(
            "SELECT {TRACK_SELECT_COLUMNS}
             FROM local_tracks lt
             LEFT JOIN local_albums la ON la.id = lt.album_id
             ORDER BY lt.album_id ASC, lt.disc_no ASC, lt.track_no ASC, lt.title COLLATE NOCASE ASC"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map([], Self::row_to_track)?;
        let mut tracks = Vec::new();
        for row in rows {
            tracks.push(row?);
        }
        Ok(tracks)
    }

    /// Single-query batch fetch grouping all local tracks by `album_id` in memory.
    pub fn list_all_tracks_by_album(&self) -> AppResult<HashMap<String, Vec<LocalTrack>>> {
        let all = self.list_all_local_tracks_batch()?;
        let mut grouped: HashMap<String, Vec<LocalTrack>> = HashMap::new();
        for tr in all {
            grouped.entry(tr.album_id.clone()).or_default().push(tr);
        }
        Ok(grouped)
    }

    pub fn get_local_track(&self, id: &str) -> AppResult<Option<LocalTrack>> {
        let conn = self.lock()?;
        let sql = format!(
            "SELECT {TRACK_SELECT_COLUMNS}
             FROM local_tracks lt
             LEFT JOIN local_albums la ON la.id = lt.album_id
             WHERE lt.id = ?1"
        );
        let track = conn
            .query_row(&sql, params![id], Self::row_to_track)
            .optional()?;
        Ok(track)
    }

    /// Resolve up to thousands of tracks in `< 4ms` by acquiring the SQLite mutex **ONCE**,
    /// chunking `ids` in batches of 500 via `WHERE lt.id IN (?1, ?2, ...)`, and returning
    /// `Vec<LocalTrack>` in the exact requested `ids` order (preserving duplicate queue slots).
    pub fn get_local_tracks_by_ids_ordered(&self, ids: &[String]) -> AppResult<Vec<LocalTrack>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }

        let mut unique_ids: Vec<String> = Vec::with_capacity(ids.len());
        let mut seen: HashSet<String> = HashSet::with_capacity(ids.len());
        for raw_id in ids {
            let trimmed = raw_id.trim();
            if !trimmed.is_empty() && seen.insert(trimmed.to_string()) {
                unique_ids.push(trimmed.to_string());
            }
        }
        if unique_ids.is_empty() {
            return Ok(Vec::new());
        }

        let conn = self.lock()?;
        let mut by_id: HashMap<String, LocalTrack> = HashMap::with_capacity(unique_ids.len());

        for chunk in unique_ids.chunks(TRACK_ID_BATCH_CHUNK) {
            let mut placeholders = String::with_capacity(chunk.len() * 5);
            for idx in 1..=chunk.len() {
                if idx > 1 {
                    placeholders.push_str(", ");
                }
                placeholders.push('?');
                placeholders.push_str(&idx.to_string());
            }

            let sql = format!(
                "SELECT {TRACK_SELECT_COLUMNS}
                 FROM local_tracks lt
                 LEFT JOIN local_albums la ON la.id = lt.album_id
                 WHERE lt.id IN ({placeholders})"
            );
            let mut stmt = conn.prepare(&sql)?;
            let param_refs: Vec<&dyn rusqlite::ToSql> = chunk
                .iter()
                .map(|id| id as &dyn rusqlite::ToSql)
                .collect();
            let rows = stmt.query_map(param_refs.as_slice(), Self::row_to_track)?;
            for row in rows {
                let track = row?;
                by_id.insert(track.id.clone(), track);
            }
        }
        drop(conn);

        let mut ordered = Vec::with_capacity(ids.len());
        for raw_id in ids {
            let trimmed = raw_id.trim();
            if !trimmed.is_empty() {
                if let Some(track) = by_id.get(trimmed) {
                    ordered.push(track.clone());
                }
            }
        }
        Ok(ordered)
    }

    pub fn list_favorite_tracks(&self) -> AppResult<Vec<LocalTrack>> {
        let conn = self.read_lock()?;
        let sql = format!(
            "SELECT {TRACK_SELECT_COLUMNS}
             FROM local_tracks lt
             LEFT JOIN local_albums la ON la.id = lt.album_id
             WHERE lt.is_favorite = 1
             ORDER BY lt.artist COLLATE NOCASE ASC, lt.title COLLATE NOCASE ASC"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map([], Self::row_to_track)?;
        let mut tracks = Vec::new();
        for row in rows {
            tracks.push(row?);
        }
        Ok(tracks)
    }

    fn build_track_where_clause(
        conn: &Connection,
        query: Option<&str>,
        format_filter: Option<&str>,
    ) -> (String, Vec<rusqlite::types::Value>) {
        Self::build_track_where_clause_v3(conn, None, None, query, format_filter)
    }

    fn build_track_where_clause_v3(
        conn: &Connection,
        res_tier: Option<&str>,
        container: Option<&str>,
        query: Option<&str>,
        format_filter: Option<&str>,
    ) -> (String, Vec<rusqlite::types::Value>) {
        let mut where_sql = String::from(" WHERE 1=1");
        let mut bind_params: Vec<rusqlite::types::Value> = Vec::new();
        let needs_tier_check = res_tier.is_some() || format_filter.is_some();
        let needs_cont_check = container.is_some() || format_filter.is_some();
        let blank_res = needs_tier_check && Self::table_has_blank_col(conn, "local_tracks", "res_tier");
        let blank_cont =
            needs_cont_check && Self::table_has_blank_col(conn, "local_tracks", "container");

        Self::append_spec_matrix_clauses(
            &mut where_sql,
            false,
            res_tier,
            container,
            blank_res,
            blank_cont,
        );

        if let Some(fmt) = format_filter
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("all"))
        {
            let lower = fmt.to_ascii_lowercase();
            match lower.as_str() {
                "dsd" => {
                    Self::append_spec_matrix_clauses(
                        &mut where_sql,
                        false,
                        Some("dsd"),
                        None,
                        blank_res,
                        blank_cont,
                    );
                }
                "hires" | "hi-res" => {
                    if !blank_res {
                        where_sql.push_str(
                            " AND lt.res_tier IN ('hires', 'ultra', 'dxd', 'dsd64', 'dsd128', 'dsd256_plus', 'sacd_iso')",
                        );
                    } else {
                        where_sql.push_str(
                            " AND (lt.res_tier IN ('hires', 'ultra', 'dxd', 'dsd64', 'dsd128', 'dsd256_plus', 'sacd_iso')
                                OR UPPER(lt.format) LIKE '%DSD%'
                                OR UPPER(lt.format) IN ('DSF', 'DFF', 'DST', 'SACD')
                                OR lt.sample_rate >= 88200
                                OR lt.bit_depth >= 24)",
                        );
                    }
                }
                "cd" | "ultra" | "dxd" | "dsd64" | "dsd128" | "dsd256_plus" | "dsd256+"
                | "sacd_iso" | "cue" => {
                    Self::append_spec_matrix_clauses(
                        &mut where_sql,
                        false,
                        Some(&lower),
                        None,
                        blank_res,
                        blank_cont,
                    );
                }
                "flac" | "wav_aiff" | "wav/aiff" | "wav" | "aiff" | "dsf_dff" | "dsf/dff"
                | "sacd_dst" | "dst" | "alac_m4a" | "alac/m4a" | "lossy" => {
                    Self::append_spec_matrix_clauses(
                        &mut where_sql,
                        false,
                        None,
                        Some(&lower),
                        blank_res,
                        blank_cont,
                    );
                }
                "favorites" | "favorite" => {
                    where_sql.push_str(" AND lt.is_favorite = 1");
                }
                _ => {
                    let upper = fmt.to_uppercase();
                    bind_params.push(rusqlite::types::Value::Text(format!("%{upper}%")));
                    let idx = bind_params.len();
                    where_sql.push_str(&format!(" AND UPPER(lt.format) LIKE ?{idx}"));
                }
            }
        }

        if let Some(q) = query.map(str::trim).filter(|s| !s.is_empty()) {
            let pattern = format!("%{}%", q.to_lowercase());
            bind_params.push(rusqlite::types::Value::Text(pattern));
            let idx = bind_params.len();
            let pinyin_q = compute_pinyin_sort_key(q);
            if !pinyin_q.is_empty() && pinyin_q != q.to_lowercase() {
                bind_params.push(rusqlite::types::Value::Text(format!("%{pinyin_q}%")));
                let pidx = bind_params.len();
                where_sql.push_str(&format!(
                    " AND (LOWER(lt.title) LIKE ?{idx}
                        OR LOWER(lt.artist) LIKE ?{idx}
                        OR LOWER(lt.album_artist) LIKE ?{idx}
                        OR LOWER(lt.composer) LIKE ?{idx}
                        OR LOWER(lt.file_path) LIKE ?{idx}
                        OR LOWER(COALESCE(la.title, '')) LIKE ?{idx}
                        OR LOWER(COALESCE(la.composer, '')) LIKE ?{idx}
                        OR LOWER(COALESCE(la.label, '')) LIKE ?{idx}
                        OR LOWER(COALESCE(la.catalog_no, '')) LIKE ?{idx}
                        OR LOWER(lt.title_sort_key) LIKE ?{pidx}
                        OR LOWER(lt.artist_sort_key) LIKE ?{pidx})"
                ));
            } else {
                where_sql.push_str(&format!(
                    " AND (LOWER(lt.title) LIKE ?{idx}
                        OR LOWER(lt.artist) LIKE ?{idx}
                        OR LOWER(lt.album_artist) LIKE ?{idx}
                        OR LOWER(lt.composer) LIKE ?{idx}
                        OR LOWER(lt.file_path) LIKE ?{idx}
                        OR LOWER(COALESCE(la.title, '')) LIKE ?{idx}
                        OR LOWER(COALESCE(la.composer, '')) LIKE ?{idx}
                        OR LOWER(COALESCE(la.label, '')) LIKE ?{idx}
                        OR LOWER(COALESCE(la.catalog_no, '')) LIKE ?{idx}
                        OR LOWER(lt.title_sort_key) LIKE ?{idx}
                        OR LOWER(lt.artist_sort_key) LIKE ?{idx})"
                ));
            }
        }

        (where_sql, bind_params)
    }

    fn track_needs_play_stats_join(sort_mode: Option<&str>) -> bool {
        matches!(
            sort_mode
                .map(str::trim)
                .unwrap_or("")
                .to_ascii_lowercase()
                .as_str(),
            "recent_played" | "most_played"
        )
    }

    fn track_order_by_clause(sort_mode: Option<&str>) -> &'static str {
        match sort_mode
            .map(str::trim)
            .unwrap_or("title")
            .to_ascii_lowercase()
            .as_str()
        {
            "recent" | "added" => {
                "la.added_at DESC, la.title_sort_key COLLATE NOCASE ASC, lt.disc_no ASC, lt.track_no ASC, lt.id ASC"
            }
            "recent_played" => {
                "COALESCE(tps.last_played_at, 0) DESC, la.added_at DESC, lt.title_sort_key COLLATE NOCASE ASC, lt.id ASC"
            }
            "most_played" => {
                "COALESCE(tps.play_count, 0) DESC, COALESCE(tps.last_played_at, 0) DESC, lt.title_sort_key COLLATE NOCASE ASC, lt.id ASC"
            }
            "spec" | "spec_desc" | "quality" => {
                "lt.sample_rate DESC, lt.bit_depth DESC, lt.title_sort_key COLLATE NOCASE ASC, lt.disc_no ASC, lt.track_no ASC, lt.id ASC"
            }
            "artist" => {
                "lt.artist_alpha_bucket ASC, lt.artist_sort_key COLLATE NOCASE ASC, lt.title_sort_key COLLATE NOCASE ASC, lt.disc_no ASC, lt.track_no ASC, lt.id ASC"
            }
            _ => {
                "lt.title_alpha_bucket ASC, lt.title_sort_key COLLATE NOCASE ASC, lt.disc_no ASC, lt.track_no ASC, lt.id ASC"
            }
        }
    }

    /// Paginated SQLite track query returning `(page_items, total_matching_count)`,
    /// defaulting to Pinyin alphabetical title sort (`"title"` / `"alpha"`).
    ///
    /// Caps `limit` at `MAX_PAGE_LIMIT` (500) so 30,000+ track libraries never OOM UI memory.
    pub fn list_tracks_paged(
        &self,
        query: Option<&str>,
        format_filter: Option<&str>,
        offset: u32,
        limit: u32,
    ) -> AppResult<(Vec<LocalTrack>, u32)> {
        let page = self.list_tracks_paged_sorted(query, format_filter, Some("alpha"), offset, limit)?;
        Ok((page.items, page.total))
    }

    /// Multi-sort paginated SQLite track query (`"title"`/`"alpha"` | `"artist"` | `"added"`/`"recent"` | `"recent_played"` | `"most_played"` | `"spec_desc"`/`"spec"`).
    pub fn list_tracks_paged_sorted(
        &self,
        query: Option<&str>,
        format_filter: Option<&str>,
        sort_mode: Option<&str>,
        offset: u32,
        limit: u32,
    ) -> AppResult<PagedTracksResult> {
        self.list_tracks_paged_v3(None, None, query, format_filter, sort_mode, offset, limit)
    }

    /// Schema v3 dual-layer Spec Matrix + multi-sort paginated track query.
    #[allow(clippy::too_many_arguments)]
    pub fn list_tracks_paged_v3(
        &self,
        res_tier: Option<&str>,
        container: Option<&str>,
        query: Option<&str>,
        format_filter: Option<&str>,
        sort_mode: Option<&str>,
        offset: u32,
        limit: u32,
    ) -> AppResult<PagedTracksResult> {
        let effective_limit = if limit == 0 {
            DEFAULT_PAGE_LIMIT
        } else {
            limit.min(MAX_PAGE_LIMIT)
        };

        let conn = self.read_lock()?;
        let (where_sql, mut bind_params) =
            Self::build_track_where_clause_v3(&conn, res_tier, container, query, format_filter);
        let order_sql = Self::track_order_by_clause(sort_mode);
        let stats_join = if Self::track_needs_play_stats_join(sort_mode) {
            " LEFT JOIN track_play_stats tps ON tps.track_key = lt.id"
        } else {
            ""
        };
        let count_needs_album_join = query.map(str::trim).is_some_and(|s| !s.is_empty());
        let count_album_join = if count_needs_album_join {
            " LEFT JOIN local_albums la ON la.id = lt.album_id"
        } else {
            ""
        };

        let count_sql = format!(
            "SELECT COUNT(1)
             FROM local_tracks lt{count_album_join}{where_sql}"
        );
        let count_refs: Vec<&dyn rusqlite::ToSql> = bind_params
            .iter()
            .map(|v| v as &dyn rusqlite::ToSql)
            .collect();
        let total: i64 = conn.query_row(&count_sql, count_refs.as_slice(), |row| row.get(0))?;

        bind_params.push(rusqlite::types::Value::Integer(effective_limit as i64));
        let limit_idx = bind_params.len();
        bind_params.push(rusqlite::types::Value::Integer(offset as i64));
        let offset_idx = bind_params.len();

        let page_sql = format!(
            "SELECT {TRACK_SELECT_COLUMNS}
             FROM local_tracks lt
             LEFT JOIN local_albums la ON la.id = lt.album_id{stats_join}{where_sql}
             ORDER BY {order_sql}
             LIMIT ?{limit_idx} OFFSET ?{offset_idx}"
        );

        let mut stmt = conn.prepare(&page_sql)?;
        let page_refs: Vec<&dyn rusqlite::ToSql> = bind_params
            .iter()
            .map(|v| v as &dyn rusqlite::ToSql)
            .collect();
        let rows = stmt.query_map(page_refs.as_slice(), Self::row_to_track)?;
        let mut tracks = Vec::new();
        for row in rows {
            tracks.push(row?);
        }

        Ok(PagedTracksResult {
            items: tracks,
            total: total.max(0) as u32,
            offset,
            limit: effective_limit,
        })
    }

    /// Resolve all matching tracks for playback queue construction directly inside SQLite in 1 query
    /// (`< 8ms` for 7,467 tracks without sending 7,467 track IDs across JNI).
    pub fn list_filtered_tracks_for_queue(
        &self,
        query: Option<&str>,
        format_filter: Option<&str>,
        sort_mode: Option<&str>,
    ) -> AppResult<Vec<LocalTrack>> {
        self.list_filtered_tracks_for_queue_v3(None, None, query, format_filter, sort_mode)
    }

    /// Schema v3 queue builder using the exact same `res_tier` & `container` SQL predicates
    /// and multi-sort order as [`Self::list_tracks_paged_v3`].
    pub fn list_filtered_tracks_for_queue_v3(
        &self,
        res_tier: Option<&str>,
        container: Option<&str>,
        query: Option<&str>,
        format_filter: Option<&str>,
        sort_mode: Option<&str>,
    ) -> AppResult<Vec<LocalTrack>> {
        let conn = self.read_lock()?;
        let (where_sql, bind_params) =
            Self::build_track_where_clause_v3(&conn, res_tier, container, query, format_filter);
        let order_sql = Self::track_order_by_clause(sort_mode);
        let stats_join = if Self::track_needs_play_stats_join(sort_mode) {
            " LEFT JOIN track_play_stats tps ON tps.track_key = lt.id"
        } else {
            ""
        };

        let sql = format!(
            "SELECT {TRACK_SELECT_COLUMNS}
             FROM local_tracks lt
             LEFT JOIN local_albums la ON la.id = lt.album_id{stats_join}{where_sql}
             ORDER BY {order_sql}"
        );
        let mut stmt = conn.prepare(&sql)?;
        let params_refs: Vec<&dyn rusqlite::ToSql> = bind_params
            .iter()
            .map(|v| v as &dyn rusqlite::ToSql)
            .collect();
        let rows = stmt.query_map(params_refs.as_slice(), Self::row_to_track)?;
        let mut tracks = Vec::new();
        for row in rows {
            tracks.push(row?);
        }
        Ok(tracks)
    }

    /// Return tracks whose `file_path` lies under `prefix` using indexed B-tree range predicates
    /// (`>= "{base}/" AND < "{base}0"` plus backslash/`sacd-iso://` equivalents).
    pub fn list_tracks_by_folder_prefix(
        &self,
        prefix: &str,
        limit: usize,
    ) -> Result<Vec<LocalTrack>, String> {
        let clean = Self::trim_dir_prefix(prefix);
        if clean.is_empty() {
            return Ok(Vec::new());
        }
        let effective_limit = if limit == 0 {
            DEFAULT_PAGE_LIMIT as usize
        } else {
            limit.min(5000)
        };

        let specs = Self::build_prefix_range_specs(&clean, true);
        let mut bind_params: Vec<rusqlite::types::Value> =
            Vec::with_capacity(specs.len() * 3 + 1);
        let mut clauses: Vec<String> = Vec::with_capacity(specs.len());
        Self::append_prefix_range_predicates(
            "lt.file_path",
            &specs,
            &mut bind_params,
            &mut clauses,
        );
        let p_limit = bind_params.len() + 1;
        bind_params.push(rusqlite::types::Value::Integer(effective_limit as i64));

        let conn = self.lock().map_err(|e| e.to_string())?;
        let sql = format!(
            "SELECT {TRACK_SELECT_COLUMNS}
             FROM local_tracks lt
             LEFT JOIN local_albums la ON la.id = lt.album_id
             WHERE {}
             ORDER BY lt.file_path ASC, lt.disc_no ASC, lt.track_no ASC, lt.id ASC
             LIMIT ?{p_limit}",
            clauses.join(" OR ")
        );
        let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
        let params_refs: Vec<&dyn rusqlite::ToSql> = bind_params
            .iter()
            .map(|v| v as &dyn rusqlite::ToSql)
            .collect();
        let rows = stmt
            .query_map(params_refs.as_slice(), Self::row_to_track)
            .map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(|e| e.to_string())?);
        }
        Ok(out)
    }

    /// Find alternate masterings / editions (e.g., CD 16/44.1 vs Hi-Res 24/96 vs DSD64) of the same track for A/B comparison.
    pub fn find_alternate_masterings_for_track(
        &self,
        track_id_or_path: &str,
        title: &str,
        artist: &str,
        work_key: &str,
    ) -> Result<Vec<LocalTrack>, String> {
        let title_trim = title.trim();
        let artist_trim = artist.trim();
        let wk_trim = work_key.trim();
        if title_trim.is_empty() && wk_trim.is_empty() {
            return Ok(Vec::new());
        }

        let title_key = compute_nonempty_sort_key(title_trim);
        let artist_key = compute_nonempty_sort_key(artist_trim);
        let exclude = track_id_or_path.trim();

        let mut bind_params: Vec<rusqlite::types::Value> = Vec::with_capacity(6);
        bind_params.push(rusqlite::types::Value::Text(exclude.to_string()));
        let p_exclude = bind_params.len();
        bind_params.push(rusqlite::types::Value::Text(title_trim.to_string()));
        let p_title_trim = bind_params.len();

        let p_wk = if !wk_trim.is_empty() {
            bind_params.push(rusqlite::types::Value::Text(wk_trim.to_string()));
            Some(bind_params.len())
        } else {
            None
        };
        let p_title_key = if !title_key.is_empty() {
            bind_params.push(rusqlite::types::Value::Text(title_key));
            Some(bind_params.len())
        } else {
            None
        };
        let p_artist = if !artist_trim.is_empty() && (p_title_key.is_some() || !title_trim.is_empty())
        {
            bind_params.push(rusqlite::types::Value::Text(artist_key));
            let p_ak = bind_params.len();
            bind_params.push(rusqlite::types::Value::Text(artist_trim.to_string()));
            let p_at = bind_params.len();
            Some((p_ak, p_at))
        } else {
            None
        };

        let mut union_branches: Vec<String> = Vec::with_capacity(3);
        if let Some(wk_idx) = p_wk {
            if let Some(tk_idx) = p_title_key {
                union_branches.push(format!(
                    "SELECT lt.id
                     FROM local_albums la
                     INNER JOIN local_tracks lt ON lt.album_id = la.id
                     WHERE la.work_key = ?{wk_idx}
                       AND (lt.title_sort_key = ?{tk_idx} COLLATE NOCASE
                            OR lt.title = ?{p_title_trim} COLLATE NOCASE)"
                ));
            } else {
                union_branches.push(format!(
                    "SELECT lt.id
                     FROM local_albums la
                     INNER JOIN local_tracks lt ON lt.album_id = la.id
                     WHERE la.work_key = ?{wk_idx}"
                ));
            }
        }

        let artist_clause = if let Some((ak_idx, at_idx)) = p_artist {
            format!(
                " AND (lt.artist_sort_key = ?{ak_idx} COLLATE NOCASE
                       OR lt.artist = ?{at_idx} COLLATE NOCASE
                       OR lt.album_artist = ?{at_idx} COLLATE NOCASE
                       OR la.album_artist = ?{at_idx} COLLATE NOCASE
                       OR la.artist = ?{at_idx} COLLATE NOCASE)"
            )
        } else {
            String::new()
        };

        if let Some(tk_idx) = p_title_key {
            union_branches.push(format!(
                "SELECT lt.id
                 FROM local_tracks lt
                 LEFT JOIN local_albums la ON la.id = lt.album_id
                 WHERE lt.title_sort_key = ?{tk_idx} COLLATE NOCASE{artist_clause}"
            ));
        }

        if !title_trim.is_empty() {
            union_branches.push(format!(
                "SELECT lt.id
                 FROM local_tracks lt
                 LEFT JOIN local_albums la ON la.id = lt.album_id
                 WHERE lt.title = ?{p_title_trim} COLLATE NOCASE{artist_clause}"
            ));
        }

        if union_branches.is_empty() {
            return Ok(Vec::new());
        }

        let conn = self.lock().map_err(|e| e.to_string())?;
        let sql = format!(
            "WITH matched_ids(id) AS (
                 {}
             )
             SELECT {TRACK_SELECT_COLUMNS}
             FROM matched_ids m
             INNER JOIN local_tracks lt ON lt.id = m.id
             LEFT JOIN local_albums la ON la.id = lt.album_id
             WHERE lt.id != ?{p_exclude}
               AND (lt.file_path != ?{p_exclude} OR lt.title != ?{p_title_trim} COLLATE NOCASE)
             ORDER BY lt.sample_rate DESC, lt.bit_depth DESC, lt.format ASC, lt.id ASC
             LIMIT 24",
            union_branches.join("\nUNION\n")
        );
        let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
        let params_refs: Vec<&dyn rusqlite::ToSql> = bind_params
            .iter()
            .map(|v| v as &dyn rusqlite::ToSql)
            .collect();
        let rows = stmt
            .query_map(params_refs.as_slice(), Self::row_to_track)
            .map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(|e| e.to_string())?);
        }
        Ok(out)
    }

    /// Compute exact O(buckets) SQLite `GROUP BY title_alpha_bucket` jump offsets for `"title"`/`"alpha"` sort.
    /// Never truncates Chinese behind English because `title_alpha_bucket` and `title_sort_key` are Pinyin-indexed.
    pub fn compute_track_alpha_buckets(
        &self,
        query: Option<&str>,
        format_filter: Option<&str>,
    ) -> AppResult<Vec<TrackAlphaBucket>> {
        self.compute_track_alpha_buckets_v3(None, None, query, format_filter, Some("title"))
    }

    /// Schema v3 `GROUP BY` alpha jump offsets supporting Spec Matrix filters and `title`/`artist` buckets.
    pub fn compute_track_alpha_buckets_v3(
        &self,
        res_tier: Option<&str>,
        container: Option<&str>,
        query: Option<&str>,
        format_filter: Option<&str>,
        sort_mode: Option<&str>,
    ) -> AppResult<Vec<TrackAlphaBucket>> {
        let bucket_col = if sort_mode
            .map(|s| s.eq_ignore_ascii_case("artist"))
            .unwrap_or(false)
        {
            "lt.artist_alpha_bucket"
        } else {
            "lt.title_alpha_bucket"
        };

        let conn = self.read_lock()?;
        let (where_sql, bind_params) =
            Self::build_track_where_clause_v3(&conn, res_tier, container, query, format_filter);

        let sql = format!(
            "SELECT bucket, cnt
             FROM (
                 SELECT COALESCE(NULLIF({bucket_col}, ''), '#') AS bucket,
                        COUNT(1) AS cnt,
                        CASE WHEN COALESCE(NULLIF({bucket_col}, ''), '#') = '#' THEN 0 ELSE 1 END AS grp_ord
                 FROM local_tracks lt
                 LEFT JOIN local_albums la ON la.id = lt.album_id{where_sql}
                 GROUP BY bucket
             )
             ORDER BY grp_ord ASC, bucket ASC"
        );
        let mut stmt = conn.prepare(&sql)?;
        let params_refs: Vec<&dyn rusqlite::ToSql> = bind_params
            .iter()
            .map(|v| v as &dyn rusqlite::ToSql)
            .collect();
        let rows = stmt.query_map(params_refs.as_slice(), |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
        })?;

        let mut running_offset: u32 = 0;
        let mut buckets: Vec<TrackAlphaBucket> = Vec::with_capacity(27);
        for row in rows {
            let (bucket, cnt) = row?;
            buckets.push(TrackAlphaBucket {
                bucket,
                offset_index: running_offset,
            });
            running_offset = running_offset.saturating_add(cnt.max(0) as u32);
        }
        Ok(buckets)
    }

    #[allow(dead_code)]
    fn classify_track_alpha_bucket(title: &str) -> &'static str {
        const LETTERS: [&str; 26] = [
            "A", "B", "C", "D", "E", "F", "G", "H", "I", "J", "K", "L", "M", "N", "O", "P", "Q",
            "R", "S", "T", "U", "V", "W", "X", "Y", "Z",
        ];
        let ch = compute_alpha_bucket(title.trim());
        if ch.is_ascii_uppercase() {
            let idx = (ch as u8 - b'A') as usize;
            LETTERS[idx]
        } else {
            "#"
        }
    }

    pub fn list_all_local_tracks(
        &self,
        query: Option<&str>,
        limit: Option<u32>,
    ) -> AppResult<Vec<LocalTrack>> {
        let conn = self.read_lock()?;
        let (where_sql, mut bind_params) = Self::build_track_where_clause(&conn, query, None);
        let order_sql = Self::track_order_by_clause(Some("alpha"));
        let mut sql = format!(
            "SELECT {TRACK_SELECT_COLUMNS}
             FROM local_tracks lt
             LEFT JOIN local_albums la ON la.id = lt.album_id{where_sql}
             ORDER BY {order_sql}"
        );

        if let Some(lim) = limit.filter(|&n| n > 0) {
            bind_params.push(rusqlite::types::Value::Integer(lim as i64));
            let idx = bind_params.len();
            sql.push_str(&format!(" LIMIT ?{idx}"));
        }

        let mut stmt = conn.prepare(&sql)?;
        let params_refs: Vec<&dyn rusqlite::ToSql> = bind_params
            .iter()
            .map(|v| v as &dyn rusqlite::ToSql)
            .collect();
        let rows = stmt.query_map(params_refs.as_slice(), Self::row_to_track)?;
        let mut tracks = Vec::new();
        for row in rows {
            tracks.push(row?);
        }
        Ok(tracks)
    }

    pub fn toggle_track_favorite(&self, id: &str) -> AppResult<bool> {
        let conn = self.lock()?;
        let current: Option<i64> = conn
            .query_row(
                "SELECT is_favorite FROM local_tracks WHERE id = ?1",
                params![id],
                |row| row.get(0),
            )
            .optional()?;
        let next = match current {
            Some(v) => v == 0,
            None => return Err(AppError::NotFound(format!("Track {id} not found"))),
        };
        conn.execute(
            "UPDATE local_tracks SET is_favorite = ?1 WHERE id = ?2",
            params![if next { 1 } else { 0 }, id],
        )?;
        self.bump_library_generation();
        Ok(next)
    }

    pub fn set_track_favorite(&self, id: &str, favorite: bool) -> AppResult<()> {
        let conn = self.lock()?;
        conn.execute(
            "UPDATE local_tracks SET is_favorite = ?1 WHERE id = ?2",
            params![if favorite { 1 } else { 0 }, id],
        )?;
        self.bump_library_generation();
        Ok(())
    }

    /// Set `is_favorite` for many tracks inside a single SQLite transaction.
    /// Empty/blank IDs are skipped; returns the number of rows actually updated.
    pub fn set_tracks_favorite_batch(&self, ids: &[String], favorite: bool) -> AppResult<usize> {
        self.set_favorite_batch_in("local_tracks", ids, favorite)
    }

    /// Set `is_favorite` for many albums inside a single SQLite transaction.
    /// Empty/blank IDs are skipped; returns the number of rows actually updated.
    pub fn set_albums_favorite_batch(&self, ids: &[String], favorite: bool) -> AppResult<usize> {
        self.set_favorite_batch_in("local_albums", ids, favorite)
    }

    /// Shared implementation for the favorite batch setters. `table` is always a
    /// compile-time constant chosen by the callers above (never user input).
    fn set_favorite_batch_in(
        &self,
        table: &'static str,
        ids: &[String],
        favorite: bool,
    ) -> AppResult<usize> {
        const CHUNK: usize = 500;
        let cleaned: Vec<&str> = ids
            .iter()
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .collect();
        if cleaned.is_empty() {
            return Ok(0);
        }
        let fav: i64 = if favorite { 1 } else { 0 };
        let mut conn = self.lock()?;
        let tx = conn.transaction()?;
        let mut updated: usize = 0;
        for chunk in cleaned.chunks(CHUNK) {
            let placeholders = (0..chunk.len())
                .map(|i| format!("?{}", i + 2))
                .collect::<Vec<_>>()
                .join(",");
            let sql = format!(
                "UPDATE {table} SET is_favorite = ?1 WHERE id IN ({placeholders})"
            );
            let mut bind: Vec<&dyn rusqlite::ToSql> = Vec::with_capacity(chunk.len() + 1);
            bind.push(&fav);
            for id in chunk {
                bind.push(id as &dyn rusqlite::ToSql);
            }
            updated += tx.execute(&sql, bind.as_slice())?;
        }
        tx.commit()?;
        if updated > 0 {
            self.bump_library_generation();
        }
        Ok(updated)
    }

    pub fn count_library(&self) -> AppResult<(u32, u32)> {
        let conn = self.read_lock()?;
        let albums: i64 =
            conn.query_row("SELECT COUNT(1) FROM local_albums", [], |r| r.get(0))?;
        let tracks: i64 =
            conn.query_row("SELECT COUNT(1) FROM local_tracks", [], |r| r.get(0))?;
        Ok((albums.max(0) as u32, tracks.max(0) as u32))
    }

    // -------------------------------------------------------------------------
    // Playlists
    // -------------------------------------------------------------------------

    pub fn list_playlists(&self) -> AppResult<Vec<Playlist>> {
        let conn = self.read_lock()?;
        let mut stmt = conn.prepare(
            "SELECT p.id, p.name, p.created_at, COUNT(pt.track_id) AS track_count
             FROM playlists p
             LEFT JOIN playlist_tracks pt ON pt.playlist_id = p.id
             GROUP BY p.id
             ORDER BY p.created_at DESC",
        )?;
        let rows = stmt.query_map([], |row| {
            let count: i64 = row.get(3)?;
            Ok(Playlist {
                id: row.get(0)?,
                name: row.get(1)?,
                created_at: row.get(2)?,
                track_count: count.max(0) as u32,
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    pub fn create_playlist(&self, name: &str) -> AppResult<Playlist> {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return Err(AppError::InvalidInput("歌单名称不能为空".to_string()));
        }
        let id = Uuid::new_v4().to_string();
        let now = Utc::now().timestamp();
        let conn = self.lock()?;
        conn.execute(
            "INSERT INTO playlists (id, name, created_at) VALUES (?1, ?2, ?3)",
            params![id, trimmed, now],
        )?;
        self.bump_library_generation();
        Ok(Playlist {
            id,
            name: trimmed.to_string(),
            track_count: 0,
            created_at: now,
        })
    }

    pub fn rename_playlist(&self, playlist_id: &str, new_name: &str) -> AppResult<()> {
        let trimmed = new_name.trim();
        if trimmed.is_empty() {
            return Err(AppError::InvalidInput("歌单名称不能为空".to_string()));
        }
        let conn = self.lock()?;
        let changed = conn.execute(
            "UPDATE playlists SET name = ?2 WHERE id = ?1",
            params![playlist_id, trimmed],
        )?;
        if changed == 0 {
            return Err(AppError::NotFound(format!(
                "Playlist {playlist_id} not found"
            )));
        }
        self.bump_library_generation();
        Ok(())
    }

    pub fn delete_playlist(&self, playlist_id: &str) -> AppResult<()> {
        let conn = self.lock()?;
        conn.execute("DELETE FROM playlists WHERE id = ?1", params![playlist_id])?;
        self.bump_library_generation();
        Ok(())
    }

    pub fn add_to_playlist(&self, playlist_id: &str, track_id: &str) -> AppResult<()> {
        let now = Utc::now().timestamp();
        let conn = self.lock()?;
        let max_pos: i64 = conn.query_row(
            "SELECT COALESCE(MAX(position), 0) FROM playlist_tracks WHERE playlist_id = ?1",
            params![playlist_id],
            |r| r.get(0),
        )?;
        conn.execute(
            "INSERT OR IGNORE INTO playlist_tracks (playlist_id, track_id, position, added_at)
             VALUES (?1, ?2, ?3, ?4)",
            params![playlist_id, track_id, max_pos + 1, now],
        )?;
        self.bump_library_generation();
        Ok(())
    }

    /// Add up to thousands of tracks to `playlist_id` inside a single SQLite transaction,
    /// preserving input order, skipping duplicate or missing track IDs without FK aborts,
    /// and returning the number of newly added tracks.
    pub fn add_tracks_to_playlist_batch(
        &self,
        playlist_id: &str,
        track_ids: &[String],
    ) -> AppResult<u32> {
        let pid = playlist_id.trim();
        if pid.is_empty() {
            return Err(AppError::InvalidInput("歌单 ID 不能为空".to_string()));
        }

        let mut conn = self.lock()?;
        let tx = conn.transaction()?;

        let exists: Option<String> = tx
            .query_row(
                "SELECT id FROM playlists WHERE id = ?1",
                params![pid],
                |row| row.get(0),
            )
            .optional()?;
        if exists.is_none() {
            return Err(AppError::NotFound(format!("Playlist {pid} not found")));
        }

        if track_ids.is_empty() {
            tx.commit()?;
            return Ok(0);
        }

        let mut next_pos: i64 = tx.query_row(
            "SELECT COALESCE(MAX(position), 0) FROM playlist_tracks WHERE playlist_id = ?1",
            params![pid],
            |r| r.get(0),
        )?;

        let now = Utc::now().timestamp();
        let mut added: u32 = 0;
        {
            let mut stmt = tx.prepare(
                "INSERT OR IGNORE INTO playlist_tracks (playlist_id, track_id, position, added_at)
                 SELECT ?1, lt.id, ?3, ?4
                 FROM local_tracks lt
                 WHERE lt.id = ?2",
            )?;
            for raw_tid in track_ids {
                let tid = raw_tid.trim();
                if tid.is_empty() {
                    continue;
                }
                let pos_candidate = next_pos + 1;
                let changed = stmt.execute(params![pid, tid, pos_candidate, now])?;
                if changed > 0 {
                    next_pos = pos_candidate;
                    added = added.saturating_add(1);
                }
            }
        }

        tx.commit()?;
        if added > 0 {
            self.bump_library_generation();
        }
        Ok(added)
    }

    /// Atomically replace all tracks in `playlist_id` with `ordered_track_ids` inside a single
    /// SQLite transaction (preserving order, deduplicating IDs, ignoring missing local tracks).
    pub fn replace_playlist_tracks(
        &self,
        playlist_id: &str,
        ordered_track_ids: &[String],
    ) -> AppResult<u32> {
        let pid = playlist_id.trim();
        if pid.is_empty() {
            return Err(AppError::InvalidInput("歌单 ID 不能为空".to_string()));
        }

        let mut conn = self.lock()?;
        let tx = conn.transaction()?;

        let exists: Option<String> = tx
            .query_row(
                "SELECT id FROM playlists WHERE id = ?1",
                params![pid],
                |row| row.get(0),
            )
            .optional()?;
        if exists.is_none() {
            return Err(AppError::NotFound(format!("Playlist {pid} not found")));
        }

        tx.execute(
            "DELETE FROM playlist_tracks WHERE playlist_id = ?1",
            params![pid],
        )?;

        let now = Utc::now().timestamp();
        let mut inserted: u32 = 0;
        let mut seen = HashSet::with_capacity(ordered_track_ids.len());
        {
            let mut stmt = tx.prepare(
                "INSERT OR IGNORE INTO playlist_tracks (playlist_id, track_id, position, added_at)
                 SELECT ?1, lt.id, ?3, ?4
                 FROM local_tracks lt
                 WHERE lt.id = ?2",
            )?;
            for raw_tid in ordered_track_ids {
                let tid = raw_tid.trim();
                if tid.is_empty() || !seen.insert(tid.to_string()) {
                    continue;
                }
                let pos = (inserted as i64) + 1;
                let changed = stmt.execute(params![pid, tid, pos, now])?;
                if changed > 0 {
                    inserted = inserted.saturating_add(1);
                }
            }
        }

        tx.commit()?;
        self.bump_library_generation();
        Ok(inserted)
    }

    /// Retrieve persisted UAC hardware register volume `(last_raw_1_256_db, muted)` for `VID:PID`.
    pub fn get_usb_dac_volume(&self, vid: u16, pid: u16) -> AppResult<Option<(i16, bool)>> {
        if vid == 0 && pid == 0 {
            return Ok(None);
        }
        let key = format!("{vid:04x}:{pid:04x}");
        let conn = self.lock()?;
        let row: Option<(i64, i64)> = conn
            .query_row(
                "SELECT last_raw, muted FROM usb_dac_volume_memory WHERE vid_pid = ?1",
                params![key],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        Ok(row.map(|(raw, muted)| {
            (raw.clamp(i16::MIN as i64, i16::MAX as i64) as i16, muted != 0)
        }))
    }

    /// Persist UAC hardware register volume `(cur_raw_1_256_db, muted)` for `VID:PID`.
    pub fn save_usb_dac_volume(
        &self,
        vid: u16,
        pid: u16,
        cur_raw: i16,
        muted: bool,
    ) -> AppResult<()> {
        if vid == 0 && pid == 0 {
            return Ok(());
        }
        let key = format!("{vid:04x}:{pid:04x}");
        let now = Utc::now().timestamp();
        let conn = self.lock()?;
        conn.execute(
            "INSERT INTO usb_dac_volume_memory (vid_pid, last_raw, muted, updated_at)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(vid_pid) DO UPDATE SET
                 last_raw = excluded.last_raw,
                 muted = excluded.muted,
                 updated_at = excluded.updated_at",
            params![key, cur_raw as i64, i64::from(muted), now],
        )?;
        Ok(())
    }

    /// Export all persisted lyric offsets (`(track_key, offset_ms, updated_at)`).
    pub fn export_all_track_lyric_offsets(&self) -> AppResult<Vec<(String, i64, i64)>> {
        let conn = self.lock()?;
        let mut stmt = conn.prepare(
            "SELECT track_key, offset_ms, updated_at FROM track_lyric_offsets WHERE offset_ms != 0",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, i64>(2)?,
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Execute an atomic cross-platform listening journal merge inside a single SQLite transaction.
    pub fn apply_listening_journal_merge_tx(
        &self,
        ops: &JournalMergeOps,
    ) -> Result<crate::ecosystem::journal_sync::JournalMergeSummary, String> {
        let mut conn = self.lock().map_err(|e| e.to_string())?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        let now = Utc::now().timestamp();

        let mut merged_fav_tracks = 0usize;
        for tid in &ops.favorite_track_ids {
            let changed = tx
                .execute(
                    "UPDATE local_tracks SET is_favorite = 1 WHERE id = ?1 AND is_favorite = 0",
                    params![tid],
                )
                .map_err(|e| e.to_string())?;
            merged_fav_tracks += changed;
        }

        let mut merged_fav_albums = 0usize;
        for aid in &ops.favorite_album_ids {
            let changed = tx
                .execute(
                    "UPDATE local_albums SET is_favorite = 1 WHERE id = ?1 AND is_favorite = 0",
                    params![aid],
                )
                .map_err(|e| e.to_string())?;
            merged_fav_albums += changed;
        }

        let mut merged_playlists = 0usize;
        let mut merged_playlist_tracks = 0usize;
        for (pl_name, track_ids) in &ops.playlists {
            let existing_id: Option<String> = tx
                .query_row(
                    "SELECT id FROM playlists WHERE name = ?1 COLLATE NOCASE LIMIT 1",
                    params![pl_name],
                    |r| r.get(0),
                )
                .optional()
                .map_err(|e| e.to_string())?;
            let pid = if let Some(ref id) = existing_id {
                id.clone()
            } else {
                let new_id = uuid::Uuid::new_v4().to_string();
                tx.execute(
                    "INSERT INTO playlists (id, name, created_at) VALUES (?1, ?2, ?3)",
                    params![new_id, pl_name, now],
                )
                .map_err(|e| e.to_string())?;
                merged_playlists += 1;
                new_id
            };
            let mut next_pos: i64 = tx
                .query_row(
                    "SELECT COALESCE(MAX(position), 0) FROM playlist_tracks WHERE playlist_id = ?1",
                    params![pid],
                    |r| r.get(0),
                )
                .unwrap_or(0)
                + 1;
            let mut added_here = 0usize;
            for tid in track_ids {
                let changed = tx
                    .execute(
                        "INSERT OR IGNORE INTO playlist_tracks (playlist_id, track_id, position, added_at)
                         VALUES (?1, ?2, ?3, ?4)",
                        params![pid, tid, next_pos, now],
                    )
                    .map_err(|e| e.to_string())?;
                if changed > 0 {
                    next_pos += 1;
                    added_here += 1;
                }
            }
            merged_playlist_tracks += added_here;
            if added_here > 0 && existing_id.is_some() {
                merged_playlists += 1;
            }
        }

        let mut merged_play_stats = 0usize;
        for st in &ops.track_play_stats {
            let changed = tx
                .execute(
                    "INSERT INTO track_play_stats (
                        track_key, file_path, cue_path, title, artist, album_title,
                        play_count, skip_count, last_played_at, total_listened_secs
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
                     ON CONFLICT(track_key) DO UPDATE SET
                        play_count = MAX(track_play_stats.play_count, excluded.play_count),
                        skip_count = MAX(track_play_stats.skip_count, excluded.skip_count),
                        last_played_at = MAX(track_play_stats.last_played_at, excluded.last_played_at),
                        total_listened_secs = MAX(track_play_stats.total_listened_secs, excluded.total_listened_secs)",
                    params![
                        st.track_key,
                        st.file_path,
                        st.cue_path,
                        st.title,
                        st.artist,
                        st.album_title,
                        st.play_count as i64,
                        st.skip_count as i64,
                        st.last_played_at,
                        st.total_listened_secs,
                    ],
                )
                .map_err(|e| e.to_string())?;
            merged_play_stats += changed;
        }

        let mut merged_album_stats = 0usize;
        for st in &ops.album_play_stats {
            let changed = tx
                .execute(
                    "INSERT INTO album_play_stats (album_id, play_count, last_played_at)
                     VALUES (?1, ?2, ?3)
                     ON CONFLICT(album_id) DO UPDATE SET
                        play_count = MAX(album_play_stats.play_count, excluded.play_count),
                        last_played_at = MAX(album_play_stats.last_played_at, excluded.last_played_at)",
                    params![st.album_id, st.play_count as i64, st.last_played_at],
                )
                .map_err(|e| e.to_string())?;
            merged_album_stats += changed;
        }

        let mut merged_lyric_offsets = 0usize;
        for (tkey, offset_ms, updated_at) in &ops.lyric_offsets {
            let changed = tx
                .execute(
                    "INSERT INTO track_lyric_offsets (track_key, offset_ms, updated_at)
                     VALUES (?1, ?2, ?3)
                     ON CONFLICT(track_key) DO UPDATE SET
                        offset_ms = CASE WHEN excluded.updated_at >= track_lyric_offsets.updated_at THEN excluded.offset_ms ELSE track_lyric_offsets.offset_ms END,
                        updated_at = MAX(track_lyric_offsets.updated_at, excluded.updated_at)",
                    params![tkey, *offset_ms, *updated_at],
                )
                .map_err(|e| e.to_string())?;
            merged_lyric_offsets += changed;
        }

        let mut merged_album_drs = 0usize;
        for (album_id, dr) in &ops.album_official_drs {
            let clamped_dr = (*dr).clamp(1, 30) as i64;
            let changed = tx
                .execute(
                    "UPDATE local_albums SET official_dr = ?2 WHERE id = ?1 AND official_dr != ?2",
                    params![album_id, clamped_dr],
                )
                .map_err(|e| e.to_string())?;
            merged_album_drs += changed;
        }

        let mut merged_bookmarks = 0usize;
        for (track_id, pos_secs, label, created_at, updated_at) in &ops.track_bookmarks {
            if track_id.trim().is_empty() || !pos_secs.is_finite() || *pos_secs < 0.0 {
                continue;
            }
            let existing: Option<(String, i64)> = tx
                .query_row(
                    "SELECT id, updated_at FROM track_bookmarks
                     WHERE track_id = ?1 AND ABS(position_secs - ?2) < 0.05
                     LIMIT 1",
                    params![track_id, *pos_secs],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()
                .map_err(|e| e.to_string())?;
            let eff_created = if *created_at > 0 { *created_at } else { now };
            let eff_updated = if *updated_at > 0 { *updated_at } else { eff_created };
            if let Some((eid, prev_upd)) = existing {
                if eff_updated > prev_upd && !label.trim().is_empty() {
                    let changed = tx
                        .execute(
                            "UPDATE track_bookmarks SET label = ?2, updated_at = ?3 WHERE id = ?1",
                            params![eid, label.trim(), eff_updated],
                        )
                        .map_err(|e| e.to_string())?;
                    merged_bookmarks += changed;
                }
            } else {
                let new_id = uuid::Uuid::new_v4().to_string();
                let changed = tx
                    .execute(
                        "INSERT INTO track_bookmarks (id, track_id, position_secs, label, created_at, updated_at)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                        params![new_id, track_id, *pos_secs, label.trim(), eff_created, eff_updated],
                    )
                    .map_err(|e| e.to_string())?;
                merged_bookmarks += changed;
            }
        }

        tx.commit().map_err(|e| e.to_string())?;
        self.bump_library_generation();
        Ok(crate::ecosystem::journal_sync::JournalMergeSummary {
            merged_favorites: merged_fav_tracks + merged_fav_albums,
            merged_favorite_tracks: merged_fav_tracks,
            merged_favorite_albums: merged_fav_albums,
            merged_playlists,
            merged_playlist_tracks,
            merged_play_stats,
            merged_album_stats,
            merged_lyric_offsets,
            merged_album_drs,
            merged_bookmarks,
            unmatched_count: 0,
        })
    }

    /// List all millisecond anchor bookmarks for a track ordered by `position_secs ASC`.
    pub fn list_track_bookmarks(&self, track_id: &str) -> Result<Vec<crate::models::TrackBookmark>, String> {
        let tid = track_id.trim();
        if tid.is_empty() {
            return Ok(Vec::new());
        }
        let conn = self.read_lock().map_err(|e| e.to_string())?;
        let mut stmt = conn
            .prepare(
                "SELECT id, track_id, position_secs, label, created_at, updated_at
                 FROM track_bookmarks
                 WHERE track_id = ?1
                 ORDER BY position_secs ASC, created_at ASC",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![tid], |r| {
                Ok(crate::models::TrackBookmark {
                    id: r.get(0)?,
                    track_id: r.get(1)?,
                    position_secs: r.get(2)?,
                    label: r.get(3)?,
                    created_at: r.get(4)?,
                    updated_at: r.get(5)?,
                })
            })
            .map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(|e| e.to_string())?);
        }
        Ok(out)
    }

    /// List every persisted track bookmark across the entire library (for cross-platform journal export).
    pub fn list_all_track_bookmarks(&self) -> Result<Vec<crate::models::TrackBookmark>, String> {
        let conn = self.read_lock().map_err(|e| e.to_string())?;
        let mut stmt = conn
            .prepare(
                "SELECT id, track_id, position_secs, label, created_at, updated_at
                 FROM track_bookmarks
                 ORDER BY track_id ASC, position_secs ASC",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |r| {
                Ok(crate::models::TrackBookmark {
                    id: r.get(0)?,
                    track_id: r.get(1)?,
                    position_secs: r.get(2)?,
                    label: r.get(3)?,
                    created_at: r.get(4)?,
                    updated_at: r.get(5)?,
                })
            })
            .map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(|e| e.to_string())?);
        }
        Ok(out)
    }

    /// Insert or update (within 50ms proximity) a millisecond anchor bookmark on a track.
    pub fn upsert_track_bookmark(
        &self,
        track_id: &str,
        position_secs: f64,
        label: &str,
    ) -> Result<crate::models::TrackBookmark, String> {
        let tid = track_id.trim();
        if tid.is_empty() {
            return Err("缺少 trackId".to_string());
        }
        if !position_secs.is_finite() {
            return Err("非法书签时间位置 (NaN/Inf)".to_string());
        }
        let clamped_pos = if position_secs >= 0.0 {
            (position_secs * 1000.0).round() / 1000.0
        } else {
            0.0
        };
        let clean_label: String = label.trim().chars().take(48).collect();
        let now = Utc::now().timestamp();
        let conn = self.lock().map_err(|e| e.to_string())?;

        let existing: Option<(String, i64)> = conn
            .query_row(
                "SELECT id, created_at FROM track_bookmarks
                 WHERE track_id = ?1 AND ABS(position_secs - ?2) < 0.05
                 LIMIT 1",
                params![tid, clamped_pos],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_err(|e| e.to_string())?;

        if let Some((eid, created_at)) = existing {
            conn.execute(
                "UPDATE track_bookmarks SET position_secs = ?2, label = ?3, updated_at = ?4 WHERE id = ?1",
                params![eid, clamped_pos, clean_label, now],
            )
            .map_err(|e| e.to_string())?;
            Ok(crate::models::TrackBookmark {
                id: eid,
                track_id: tid.to_string(),
                position_secs: clamped_pos,
                label: clean_label,
                created_at,
                updated_at: now,
            })
        } else {
            let new_id = uuid::Uuid::new_v4().to_string();
            conn.execute(
                "INSERT INTO track_bookmarks (id, track_id, position_secs, label, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![new_id, tid, clamped_pos, clean_label, now, now],
            )
            .map_err(|e| e.to_string())?;
            Ok(crate::models::TrackBookmark {
                id: new_id,
                track_id: tid.to_string(),
                position_secs: clamped_pos,
                label: clean_label,
                created_at: now,
                updated_at: now,
            })
        }
    }

    /// Delete a persisted track bookmark by `id`.
    pub fn delete_track_bookmark(&self, bookmark_id: &str) -> Result<bool, String> {
        let id = bookmark_id.trim();
        if id.is_empty() {
            return Ok(false);
        }
        let conn = self.lock().map_err(|e| e.to_string())?;
        let changed = conn
            .execute("DELETE FROM track_bookmarks WHERE id = ?1", params![id])
            .map_err(|e| e.to_string())?;
        Ok(changed > 0)
    }

    /// Persist measured or synced official DR value (`1..=30`) on a local album.
    pub fn set_album_official_dr(&self, album_id: &str, official_dr: u8) -> Result<(), String> {
        let id = album_id.trim();
        if id.is_empty() || official_dr == 0 {
            return Ok(());
        }
        let clamped = official_dr.clamp(1, 30) as i64;
        let conn = self.lock().map_err(|e| e.to_string())?;
        conn.execute(
            "UPDATE local_albums SET official_dr = ?2 WHERE id = ?1",
            params![id, clamped],
        )
        .map_err(|e| e.to_string())?;
        self.bump_library_generation();
        Ok(())
    }

    /// Load all persisted non-zero official DR values keyed by `album_id`.
    pub fn list_album_official_drs(&self) -> Result<HashMap<String, u8>, String> {
        let conn = self.read_lock().map_err(|e| e.to_string())?;
        let mut stmt = conn
            .prepare("SELECT id, official_dr FROM local_albums WHERE official_dr > 0")
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |r| {
                let id: String = r.get(0)?;
                let dr: i64 = r.get(1)?;
                Ok((id, dr.clamp(1, 30) as u8))
            })
            .map_err(|e| e.to_string())?;
        let mut out = HashMap::new();
        for row in rows {
            let (id, dr) = row.map_err(|e| e.to_string())?;
            out.insert(id, dr);
        }
        Ok(out)
    }

    /// Built-in audiophile dynamic smart collection definitions.
    fn builtin_smart_collections() -> Vec<(String, String, String, crate::models::SmartCollectionRule)> {
        use crate::models::SmartCollectionRule;
        vec![
            (
                "preset:high_dr".to_string(),
                "高动态典藏 (DR12+)".to_string(),
                "已测量官方 DR >= 12 的高动态母带专辑".to_string(),
                SmartCollectionRule {
                    preset_key: Some("high_dr".to_string()),
                    min_dr: 12,
                    sort_by: "dr_desc".to_string(),
                    limit_albums: 200,
                    ..Default::default()
                },
            ),
            (
                "preset:hires_master".to_string(),
                "母带高解析 (96kHz+ & DSD)".to_string(),
                "88.2kHz / 96kHz 以上高解析 PCM 与 DSD64/128/256 专辑".to_string(),
                SmartCollectionRule {
                    preset_key: Some("hires_master".to_string()),
                    min_sample_rate: 88_200,
                    include_dsd: true,
                    sort_by: "spec_desc".to_string(),
                    limit_albums: 200,
                    ..Default::default()
                },
            ),
            (
                "preset:unplayed_gems".to_string(),
                "尘封未听".to_string(),
                "尚未播放过的入库专辑，按入库先后顺序整理".to_string(),
                SmartCollectionRule {
                    preset_key: Some("unplayed_gems".to_string()),
                    unplayed_only: true,
                    sort_by: "added_asc".to_string(),
                    limit_albums: 200,
                    ..Default::default()
                },
            ),
            (
                "preset:recent_heavy".to_string(),
                "近期常听".to_string(),
                "按最近播放时间与播放频次自动聚合".to_string(),
                SmartCollectionRule {
                    preset_key: Some("recent_heavy".to_string()),
                    sort_by: "recent_played".to_string(),
                    limit_albums: 120,
                    ..Default::default()
                },
            ),
        ]
    }

    fn build_smart_collection_where(
        rule: &crate::models::SmartCollectionRule,
    ) -> (String, Vec<rusqlite::types::Value>, &'static str) {
        let mut clauses: Vec<String> = Vec::new();
        let mut params: Vec<rusqlite::types::Value> = Vec::new();

        match rule.preset_key.as_deref() {
            Some("recent_heavy") => {
                clauses.push("COALESCE(aps.play_count, 0) > 0".to_string());
            }
            Some("hires_master") => {
                clauses.push(
                    "(la.sample_rate >= 88200 OR la.bit_depth = 1 OR LOWER(la.res_tier) LIKE 'dsd%' OR LOWER(la.format_badge) LIKE '%dsd%' OR LOWER(la.format_badge) LIKE '%sacd%')".to_string(),
                );
            }
            _ => {
                if rule.min_sample_rate > 0 {
                    if rule.include_dsd {
                        params.push(rusqlite::types::Value::Integer(rule.min_sample_rate as i64));
                        let idx = params.len();
                        clauses.push(format!(
                            "(la.sample_rate >= ?{idx} OR la.bit_depth = 1 OR LOWER(la.res_tier) LIKE 'dsd%' OR LOWER(la.format_badge) LIKE '%dsd%')"
                        ));
                    } else {
                        params.push(rusqlite::types::Value::Integer(rule.min_sample_rate as i64));
                        let idx = params.len();
                        clauses.push(format!("la.sample_rate >= ?{idx}"));
                    }
                } else if rule.include_dsd && rule.containers.is_empty() && rule.min_dr == 0 && !rule.favorites_only && !rule.unplayed_only && rule.composer_keyword.trim().is_empty() && rule.label_keyword.trim().is_empty() && rule.year_min.is_none() && rule.year_max.is_none() {
                    clauses.push("(la.bit_depth = 1 OR LOWER(la.res_tier) LIKE 'dsd%' OR LOWER(la.format_badge) LIKE '%dsd%' OR LOWER(la.format_badge) LIKE '%sacd%')".to_string());
                }
            }
        }

        if !rule.containers.is_empty() {
            let mut ors = Vec::new();
            for raw_c in &rule.containers {
                let c = raw_c.trim().to_ascii_lowercase();
                if c.is_empty() {
                    continue;
                }
                params.push(rusqlite::types::Value::Text(c.clone()));
                let idx = params.len();
                if c == "dsd" || c == "dsf_dff" {
                    ors.push(format!("(LOWER(la.container) = ?{idx} OR LOWER(la.container) = 'dsf_dff' OR LOWER(la.container) = 'sacd_iso' OR LOWER(la.format_badge) LIKE '%dsd%')"));
                } else if c == "wav" || c == "wav_aiff" {
                    ors.push(format!("(LOWER(la.container) = ?{idx} OR LOWER(la.container) = 'wav_aiff' OR LOWER(la.format_badge) LIKE '%wav%' OR LOWER(la.format_badge) LIKE '%aiff%')"));
                } else {
                    params.push(rusqlite::types::Value::Text(format!("%{c}%")));
                    let lidx = params.len();
                    ors.push(format!("(LOWER(la.container) = ?{idx} OR LOWER(la.format_badge) LIKE ?{lidx})"));
                }
            }
            if !ors.is_empty() {
                clauses.push(format!("({})", ors.join(" OR ")));
            }
        }

        if rule.min_dr > 0 {
            params.push(rusqlite::types::Value::Integer(rule.min_dr as i64));
            let idx = params.len();
            clauses.push(format!("la.official_dr >= ?{idx}"));
        }

        let comp_kw = rule.composer_keyword.trim();
        if !comp_kw.is_empty() {
            params.push(rusqlite::types::Value::Text(format!("%{}%", comp_kw.to_lowercase())));
            let idx = params.len();
            clauses.push(format!("(LOWER(la.composer) LIKE ?{idx} OR LOWER(la.artist) LIKE ?{idx})"));
        }

        let lbl_kw = rule.label_keyword.trim();
        if !lbl_kw.is_empty() {
            params.push(rusqlite::types::Value::Text(format!("%{}%", lbl_kw.to_lowercase())));
            let idx = params.len();
            clauses.push(format!("(LOWER(la.label) LIKE ?{idx} OR LOWER(la.catalog_no) LIKE ?{idx})"));
        }

        if let Some(ymin) = rule.year_min {
            params.push(rusqlite::types::Value::Integer(ymin as i64));
            let idx = params.len();
            clauses.push(format!("la.release_year >= ?{idx}"));
        }
        if let Some(ymax) = rule.year_max {
            params.push(rusqlite::types::Value::Integer(ymax as i64));
            let idx = params.len();
            clauses.push(format!("la.release_year <= ?{idx}"));
        }
        if rule.favorites_only {
            clauses.push("la.is_favorite = 1".to_string());
        }
        if rule.unplayed_only {
            clauses.push("COALESCE(aps.play_count, 0) = 0".to_string());
        }

        let where_sql = if clauses.is_empty() {
            String::new()
        } else {
            format!(" WHERE {}", clauses.join(" AND "))
        };
        let order_sql = match rule.sort_by.trim().to_ascii_lowercase().as_str() {
            "dr_desc" => "la.official_dr DESC, la.sample_rate DESC, la.title_sort_key COLLATE NOCASE ASC",
            "spec_desc" => "CASE WHEN la.bit_depth = 1 THEN 1 ELSE 0 END DESC, la.sample_rate DESC, la.bit_depth DESC, la.title_sort_key COLLATE NOCASE ASC",
            "recent_played" => "COALESCE(aps.last_played_at, 0) DESC, COALESCE(aps.play_count, 0) DESC, la.title_sort_key COLLATE NOCASE ASC",
            "most_played" => "COALESCE(aps.play_count, 0) DESC, COALESCE(aps.last_played_at, 0) DESC, la.title_sort_key COLLATE NOCASE ASC",
            "added_asc" => "la.added_at ASC, la.id ASC",
            _ => "la.added_at DESC, la.title_sort_key COLLATE NOCASE ASC",
        };
        (where_sql, params, order_sql)
    }

    /// List the 4 built-in audiophile smart collections plus all user-saved custom smart collections
    /// with live SQLite-indexed album & track counts.
    pub fn list_smart_collections(&self) -> Result<Vec<crate::models::SmartCollectionSummary>, String> {
        let conn = self.lock().map_err(|e| e.to_string())?;
        let mut defs: Vec<(String, String, String, bool, crate::models::SmartCollectionRule, i64)> =
            Self::builtin_smart_collections()
                .into_iter()
                .map(|(id, name, sub, rule)| (id, name, sub, true, rule, 0))
                .collect();

        {
            let mut stmt = conn
                .prepare(
                    "SELECT id, name, rules_json, updated_at FROM smart_playlists
                     ORDER BY sort_order ASC, updated_at DESC, name COLLATE NOCASE ASC",
                )
                .map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map([], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, i64>(3)?,
                    ))
                })
                .map_err(|e| e.to_string())?;
            for row in rows {
                let (id, name, rules_json, updated_at) = row.map_err(|e| e.to_string())?;
                let rule: crate::models::SmartCollectionRule =
                    serde_json::from_str(&rules_json).unwrap_or_default();
                let mut parts: Vec<String> = Vec::new();
                if rule.min_dr > 0 {
                    parts.push(format!("DR{}+", rule.min_dr));
                }
                if rule.min_sample_rate > 0 {
                    parts.push(format!("{}kHz+", rule.min_sample_rate / 1000));
                }
                if rule.include_dsd {
                    parts.push("DSD".to_string());
                }
                if !rule.containers.is_empty() {
                    parts.push(rule.containers.join("/").to_uppercase());
                }
                if !rule.composer_keyword.trim().is_empty() {
                    parts.push(format!("作曲:{}", rule.composer_keyword.trim()));
                }
                if !rule.label_keyword.trim().is_empty() {
                    parts.push(format!("厂牌:{}", rule.label_keyword.trim()));
                }
                if rule.favorites_only {
                    parts.push("仅收藏".to_string());
                }
                if rule.unplayed_only {
                    parts.push("未播放".to_string());
                }
                let subtitle = if parts.is_empty() {
                    "自定义智能专题".to_string()
                } else {
                    parts.join(" · ")
                };
                defs.push((id, name, subtitle, false, rule, updated_at));
            }
        }

        let mut out = Vec::with_capacity(defs.len());
        for (id, name, subtitle, built_in, rule, updated_at) in defs {
            let (where_sql, bind_params, _order_sql) = Self::build_smart_collection_where(&rule);
            let sql = format!(
                "SELECT COUNT(1), COALESCE(SUM(la.track_count), 0)
                 FROM local_albums la
                 LEFT JOIN album_play_stats aps ON aps.album_id = la.id{where_sql}"
            );
            let refs: Vec<&dyn rusqlite::ToSql> = bind_params
                .iter()
                .map(|v| v as &dyn rusqlite::ToSql)
                .collect();
            let (alb_cnt, tr_cnt): (i64, i64) = conn
                .query_row(&sql, refs.as_slice(), |r| Ok((r.get(0)?, r.get(1)?)))
                .unwrap_or((0, 0));
            out.push(crate::models::SmartCollectionSummary {
                id,
                name,
                subtitle,
                built_in,
                rules: rule,
                matching_albums: alb_cnt.max(0) as u32,
                matching_tracks: tr_cnt.max(0) as u32,
                updated_at,
            });
        }
        Ok(out)
    }

    /// Resolve a smart collection by ID (`preset:*` or custom `smart_playlists.id`) or ad-hoc rule,
    /// returning `(matching_albums, matching_tracks)` ready for browsing or 1-tap continuous playback.
    pub fn query_smart_collection(
        &self,
        collection_id: Option<&str>,
        adhoc_rule: Option<&crate::models::SmartCollectionRule>,
    ) -> Result<(Vec<EnrichedLocalAlbum>, Vec<LocalTrack>), String> {
        let rule: crate::models::SmartCollectionRule = if let Some(r) = adhoc_rule {
            r.clone()
        } else if let Some(cid) = collection_id.map(str::trim).filter(|s| !s.is_empty()) {
            if let Some((_, _, _, builtin_rule)) = Self::builtin_smart_collections()
                .into_iter()
                .find(|(id, _, _, _)| id == cid)
            {
                builtin_rule
            } else {
                let conn = self.lock().map_err(|e| e.to_string())?;
                let json: Option<String> = conn
                    .query_row(
                        "SELECT rules_json FROM smart_playlists WHERE id = ?1",
                        params![cid],
                        |r| r.get(0),
                    )
                    .optional()
                    .map_err(|e| e.to_string())?;
                let Some(raw) = json else {
                    return Err(format!("智能专题不存在: {cid}"));
                };
                serde_json::from_str(&raw).map_err(|e| format!("解析智能专题规则失败: {e}"))?
            }
        } else {
            return Err("缺少智能专题 ID 或规则".to_string());
        };

        let limit = if rule.limit_albums == 0 {
            200
        } else {
            rule.limit_albums.min(500)
        };
        let (where_sql, mut bind_params, order_sql) = Self::build_smart_collection_where(&rule);
        bind_params.push(rusqlite::types::Value::Integer(limit as i64));
        let limit_idx = bind_params.len();

        let albums: Vec<EnrichedLocalAlbum> = {
            let conn = self.lock().map_err(|e| e.to_string())?;
            let sql = format!(
                "SELECT {ALBUM_ENRICHED_SELECT_COLUMNS}
                 FROM local_albums la
                 LEFT JOIN album_play_stats aps ON aps.album_id = la.id{where_sql}
                 ORDER BY {order_sql}
                 LIMIT ?{limit_idx}"
            );
            let refs: Vec<&dyn rusqlite::ToSql> = bind_params
                .iter()
                .map(|v| v as &dyn rusqlite::ToSql)
                .collect();
            let mut stmt = conn.prepare(&sql).map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map(refs.as_slice(), Self::row_to_enriched_album)
                .map_err(|e| e.to_string())?;
            let mut list = Vec::new();
            for r in rows {
                list.push(r.map_err(|e| e.to_string())?);
            }
            list
        };

        let mut tracks = Vec::new();
        for alb in &albums {
            if tracks.len() >= 1_500 {
                break;
            }
            if let Ok(mut alb_tracks) = self.get_album_tracks(&alb.album.id) {
                tracks.append(&mut alb_tracks);
            }
        }
        Ok((albums, tracks))
    }

    /// Create or update a custom smart collection in `smart_playlists`.
    pub fn save_smart_collection(
        &self,
        id: Option<&str>,
        name: &str,
        rules: &crate::models::SmartCollectionRule,
    ) -> Result<String, String> {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return Err("专题名称不能为空".to_string());
        }
        let now = Utc::now().timestamp();
        let target_id = id
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.starts_with("preset:"))
            .map(str::to_string)
            .unwrap_or_else(|| format!("smart-{}", uuid::Uuid::new_v4().simple()));
        let rules_json = serde_json::to_string(rules).map_err(|e| e.to_string())?;
        let conn = self.lock().map_err(|e| e.to_string())?;
        conn.execute(
            "INSERT INTO smart_playlists (id, name, rules_json, sort_order, created_at, updated_at)
             VALUES (?1, ?2, ?3, 100, ?4, ?4)
             ON CONFLICT(id) DO UPDATE SET
                name = excluded.name,
                rules_json = excluded.rules_json,
                updated_at = excluded.updated_at",
            params![target_id, trimmed, rules_json, now],
        )
        .map_err(|e| e.to_string())?;
        Ok(target_id)
    }

    /// Delete a user-saved custom smart collection by ID (built-in `preset:*` collections cannot be deleted).
    pub fn delete_smart_collection(&self, id: &str) -> Result<bool, String> {
        let trimmed = id.trim();
        if trimmed.is_empty() || trimmed.starts_with("preset:") {
            return Ok(false);
        }
        let conn = self.lock().map_err(|e| e.to_string())?;
        let changed = conn
            .execute("DELETE FROM smart_playlists WHERE id = ?1", params![trimmed])
            .map_err(|e| e.to_string())?;
        Ok(changed > 0)
    }

    /// Retrieve persisted per-track synced lyrics timeline calibration offset in milliseconds.
    pub fn get_track_lyric_offset_ms(&self, track_key: &str) -> AppResult<i64> {
        let key = track_key.trim();
        if key.is_empty() {
            return Ok(0);
        }
        let conn = self.lock()?;
        let val: Option<i64> = conn
            .query_row(
                "SELECT offset_ms FROM track_lyric_offsets WHERE track_key = ?1",
                params![key],
                |r| r.get(0),
            )
            .optional()?;
        Ok(val.unwrap_or(0).clamp(-30_000, 30_000))
    }

    /// Persist per-track synced lyrics timeline calibration offset in milliseconds (`-30_000..=30_000`).
    pub fn set_track_lyric_offset_ms(&self, track_key: &str, offset_ms: i64) -> AppResult<i64> {
        let key = track_key.trim();
        let clamped = offset_ms.clamp(-30_000, 30_000);
        if key.is_empty() {
            return Ok(clamped);
        }
        let now = Utc::now().timestamp();
        let conn = self.lock()?;
        if clamped == 0 {
            conn.execute(
                "DELETE FROM track_lyric_offsets WHERE track_key = ?1",
                params![key],
            )?;
        } else {
            conn.execute(
                "INSERT INTO track_lyric_offsets (track_key, offset_ms, updated_at)
                 VALUES (?1, ?2, ?3)
                 ON CONFLICT(track_key) DO UPDATE SET
                     offset_ms = excluded.offset_ms,
                     updated_at = excluded.updated_at",
                params![key, clamped, now],
            )?;
        }
        Ok(clamped)
    }

    /// Cross-dimensional aggregated local library search across Artists, Albums (including
    /// parent albums of matching tracks), and Tracks in a single fast SQLite round-trip.
    pub fn search_library_omni(
        &self,
        query: &str,
        artist_limit: usize,
        album_limit: usize,
        track_limit: usize,
    ) -> AppResult<serde_json::Value> {
        let q = query.trim();
        if q.is_empty() {
            return Ok(serde_json::json!({
                "query": "",
                "artists": [],
                "artistsTotal": 0,
                "albums": [],
                "albumsTotal": 0,
                "tracks": [],
                "tracksTotal": 0,
            }));
        }

        let (artists, artists_total) = self
            .list_artists_summary_paged_with_total(Some(q), 0, artist_limit.clamp(1, 100))
            .map_err(AppError::Database)?;

        let (mut albums, mut albums_total) = self
            .list_albums_paged_v3_enriched(
                None,
                None,
                None,
                Some(q),
                false,
                Some("title"),
                0,
                album_limit.clamp(1, 100) as u32,
            )
            .map_err(AppError::Database)?;

        let tracks_page = self.list_tracks_paged_v3(
            None,
            None,
            Some(q),
            None,
            Some("title"),
            0,
            track_limit.clamp(1, 200) as u32,
        )?;

        // Surface parent albums whose track titles matched the query even if the album title did not.
        if albums.len() < album_limit.clamp(1, 100) && !tracks_page.items.is_empty() {
            let mut seen_album_ids: HashSet<String> =
                albums.iter().map(|a| a.album.id.clone()).collect();
            let extra_album_ids: Vec<String> = tracks_page
                .items
                .iter()
                .map(|t| t.album_id.clone())
                .filter(|aid| !aid.is_empty() && seen_album_ids.insert(aid.clone()))
                .take(album_limit.saturating_sub(albums.len()))
                .collect();

            for aid in extra_album_ids {
                if let Ok(Some(brief)) = self.get_album_brief(&aid) {
                    albums.push(EnrichedLocalAlbum {
                        album: LocalAlbum {
                            id: brief.id,
                            title: brief.title,
                            artist: brief.artist,
                            format_badge: brief.format_badge,
                            sample_rate: brief.sample_rate,
                            bit_depth: brief.bit_depth,
                            cover_path: brief.cover_path,
                            cover_updated_at: brief.cover_updated_at,
                            folder_path: brief.folder_path,
                            track_count: brief.track_count,
                            total_duration_secs: brief.total_duration_secs,
                            is_favorite: brief.is_favorite,
                            added_at: brief.added_at,
                        },
                        disc_count: brief.disc_count,
                        release_year: brief.release_year,
                        edition: brief.edition,
                        work_key: brief.work_key,
                        album_artist: brief.album_artist,
                        source_type: brief.source_type,
                        res_tier: brief.res_tier,
                        container: brief.container,
                        composer: brief.composer,
                        label: brief.label,
                        catalog_no: brief.catalog_no,
                        official_dr: brief.official_dr,
                    });
                    albums_total = albums_total.saturating_add(1);
                }
            }
        }

        Ok(serde_json::json!({
            "query": q,
            "artists": artists,
            "artistsTotal": artists_total,
            "albums": albums,
            "albumsTotal": albums_total,
            "tracks": tracks_page.items,
            "tracksTotal": tracks_page.total,
        }))
    }

    pub fn remove_from_playlist(&self, playlist_id: &str, track_id: &str) -> AppResult<()> {
        let conn = self.lock()?;
        conn.execute(
            "DELETE FROM playlist_tracks WHERE playlist_id = ?1 AND track_id = ?2",
            params![playlist_id, track_id],
        )?;
        self.bump_library_generation();
        Ok(())
    }

    /// Remove duplicate `track_id` rows from a playlist (keeping the lowest position),
    /// then renumber positions to a dense 1..n sequence preserving order.
    /// Returns the number of removed rows. With the current `(playlist_id, track_id)`
    /// primary key this is normally a no-op removal, but positions are still compacted.
    pub fn deduplicate_playlist(&self, playlist_id: &str) -> AppResult<usize> {
        let pid = playlist_id.trim();
        if pid.is_empty() {
            return Err(AppError::InvalidInput("歌单 ID 不能为空".to_string()));
        }
        let mut conn = self.lock()?;
        let tx = conn.transaction()?;

        let rows: Vec<(i64, String, i64)> = {
            let mut stmt = tx.prepare(
                "SELECT rowid, track_id, position FROM playlist_tracks
                 WHERE playlist_id = ?1
                 ORDER BY position ASC, added_at ASC, rowid ASC",
            )?;
            let mapped = stmt.query_map(params![pid], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?))
            })?;
            let mut v = Vec::new();
            for row in mapped {
                v.push(row?);
            }
            v
        };

        let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
        let mut keep: Vec<(i64, i64)> = Vec::with_capacity(rows.len());
        let mut removed: usize = 0;
        {
            let mut del = tx.prepare("DELETE FROM playlist_tracks WHERE rowid = ?1")?;
            for (rowid, tid, pos) in rows {
                if seen.insert(tid) {
                    keep.push((rowid, pos));
                } else {
                    removed += del.execute(params![rowid])?;
                }
            }
        }

        {
            let mut upd =
                tx.prepare("UPDATE playlist_tracks SET position = ?1 WHERE rowid = ?2")?;
            for (idx, (rowid, pos)) in keep.iter().enumerate() {
                let want = idx as i64 + 1;
                if *pos != want {
                    upd.execute(params![want, rowid])?;
                }
            }
        }

        tx.commit()?;
        if removed > 0 {
            self.bump_library_generation();
        }
        Ok(removed)
    }

    pub fn get_playlist_tracks(&self, playlist_id: &str) -> AppResult<Vec<LocalTrack>> {
        let conn = self.read_lock()?;
        let sql = format!(
            "SELECT {TRACK_SELECT_COLUMNS}
             FROM playlist_tracks pt
             INNER JOIN local_tracks lt ON lt.id = pt.track_id
             LEFT JOIN local_albums la ON la.id = lt.album_id
             WHERE pt.playlist_id = ?1
             ORDER BY pt.position ASC, pt.added_at ASC"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(params![playlist_id], Self::row_to_track)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Single-query WAL read-pool fetch grouping every playlist's ordered tracks by `playlist_id`
    /// (eliminating N+1 `get_playlist_tracks` queries during `GET /api/playlists`).
    pub fn list_all_playlist_tracks_by_playlist(&self) -> AppResult<HashMap<String, Vec<LocalTrack>>> {
        let conn = self.read_lock()?;
        let sql = format!(
            "SELECT {TRACK_SELECT_COLUMNS}, pt.playlist_id
             FROM playlist_tracks pt
             INNER JOIN local_tracks lt ON lt.id = pt.track_id
             LEFT JOIN local_albums la ON la.id = lt.album_id
             ORDER BY pt.playlist_id ASC, pt.position ASC, pt.added_at ASC"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map([], |row| {
            let track = Self::row_to_track(row)?;
            let playlist_id: String = row.get(18)?;
            Ok((playlist_id, track))
        })?;
        let mut grouped: HashMap<String, Vec<LocalTrack>> = HashMap::new();
        for row in rows {
            let (pid, tr) = row?;
            grouped.entry(pid).or_default().push(tr);
        }
        Ok(grouped)
    }

    // -------------------------------------------------------------------------
    // Site Cache (`site_cache`)
    // -------------------------------------------------------------------------

    pub fn set_site_cache(
        &self,
        cache_key: &str,
        payload_json: &str,
        fetched_at: i64,
        etag: Option<&str>,
    ) -> AppResult<()> {
        let conn = self.lock()?;
        conn.execute(
            "INSERT INTO site_cache (cache_key, payload_json, fetched_at, etag)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(cache_key) DO UPDATE SET
                 payload_json = excluded.payload_json,
                 fetched_at = excluded.fetched_at,
                 etag = excluded.etag",
            params![cache_key, payload_json, fetched_at, etag],
        )?;
        Ok(())
    }

    pub fn get_site_cache(&self, cache_key: &str) -> AppResult<Option<(String, i64, Option<String>)>> {
        let conn = self.lock()?;
        let entry = conn
            .query_row(
                "SELECT payload_json, fetched_at, etag FROM site_cache WHERE cache_key = ?1",
                params![cache_key],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?;
        Ok(entry)
    }

    pub fn delete_site_cache(&self, cache_key: &str) -> AppResult<()> {
        let conn = self.lock()?;
        conn.execute(
            "DELETE FROM site_cache WHERE cache_key = ?1",
            params![cache_key],
        )?;
        Ok(())
    }

    pub fn clear_site_cache(&self) -> AppResult<()> {
        let conn = self.lock()?;
        conn.execute("DELETE FROM site_cache", [])?;
        Ok(())
    }

    // -------------------------------------------------------------------------
    // Local File Probe Cache (`local_file_probe_cache`)
    // -------------------------------------------------------------------------

    pub fn load_local_probe_cache_map(&self) -> AppResult<HashMap<String, (u64, i64, String)>> {
        let conn = self.read_lock()?;
        let mut stmt = conn.prepare(
            "SELECT file_path, size_bytes, modified_at, meta_json
             FROM local_file_probe_cache",
        )?;
        let rows = stmt.query_map([], |row| {
            let file_path: String = row.get(0)?;
            let size_bytes: i64 = row.get(1)?;
            let modified_at: i64 = row.get(2)?;
            let meta_json: String = row.get(3)?;
            Ok((file_path, (size_bytes.max(0) as u64, modified_at, meta_json)))
        })?;
        let mut map = HashMap::new();
        for row in rows {
            let (file_path, entry) = row?;
            map.insert(file_path, entry);
        }
        self.probe_cache_rows_loaded
            .fetch_add(map.len() as u64, Ordering::AcqRel);
        Ok(map)
    }

    /// Targeted WAL read-pool probe-size lookup for a bounded set of file paths
    /// (`< 2 KB` RAM & `< 0.5 ms` for single-album `/api/album` or playlist catalog queries;
    /// reads ZERO `meta_json` columns).
    pub fn load_probe_file_sizes_for_paths(&self, paths: &[String]) -> AppResult<HashMap<String, u64>> {
        if paths.is_empty() {
            return Ok(HashMap::new());
        }
        let mut unique: Vec<String> = Vec::with_capacity(paths.len() * 2);
        let mut seen: HashSet<String> = HashSet::with_capacity(paths.len() * 2);
        for raw in paths {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                continue;
            }
            if seen.insert(trimmed.to_string()) {
                unique.push(trimmed.to_string());
            }
            let norm = Self::normalize_probe_cache_key_str(trimmed);
            if !norm.is_empty() && seen.insert(norm.clone()) {
                unique.push(norm);
            }
            let slash_low = trimmed.replace('\\', "/").to_ascii_lowercase();
            if !slash_low.is_empty() && seen.insert(slash_low.clone()) {
                unique.push(slash_low);
            }
        }
        if unique.is_empty() {
            return Ok(HashMap::new());
        }

        let conn = self.read_lock()?;
        let mut map = HashMap::with_capacity(unique.len() * 2);
        for chunk in unique.chunks(TRACK_ID_BATCH_CHUNK) {
            let mut placeholders = String::with_capacity(chunk.len() * 5);
            for idx in 1..=chunk.len() {
                if idx > 1 {
                    placeholders.push_str(", ");
                }
                placeholders.push('?');
                placeholders.push_str(&idx.to_string());
            }
            let sql = format!(
                "SELECT file_path, size_bytes
                 FROM local_file_probe_cache
                 WHERE file_path IN ({placeholders})"
            );
            let mut stmt = conn.prepare(&sql)?;
            let param_refs: Vec<&dyn rusqlite::ToSql> = chunk
                .iter()
                .map(|p| p as &dyn rusqlite::ToSql)
                .collect();
            let rows = stmt.query_map(param_refs.as_slice(), |row| {
                let fp: String = row.get(0)?;
                let sz: i64 = row.get(1)?;
                Ok((fp, sz.max(0) as u64))
            })?;
            for row in rows {
                let (fp, sz) = row?;
                let norm = fp.replace('\\', "/").to_ascii_lowercase();
                map.insert(fp, sz);
                map.entry(norm).or_insert(sz);
            }
        }
        Ok(map)
    }

    /// Targeted WAL read-pool probe-cache lookup loading full `(size_bytes, modified_at, meta_json)`
    /// strictly for the specified file paths (used by incremental scanner ONLY for cache-miss dirs).
    pub fn load_local_probe_cache_for_paths(
        &self,
        paths: &[String],
    ) -> AppResult<HashMap<String, (u64, i64, String)>> {
        if paths.is_empty() {
            return Ok(HashMap::new());
        }
        let mut unique: Vec<String> = Vec::with_capacity(paths.len() * 2);
        let mut seen: HashSet<String> = HashSet::with_capacity(paths.len() * 2);
        for raw in paths {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                continue;
            }
            if seen.insert(trimmed.to_string()) {
                unique.push(trimmed.to_string());
            }
            let norm = Self::normalize_probe_cache_key_str(trimmed);
            if !norm.is_empty() && seen.insert(norm.clone()) {
                unique.push(norm);
            }
        }
        if unique.is_empty() {
            return Ok(HashMap::new());
        }

        let conn = self.read_lock()?;
        let mut map = HashMap::with_capacity(unique.len());
        let mut loaded_rows: u64 = 0;
        for chunk in unique.chunks(TRACK_ID_BATCH_CHUNK) {
            let mut placeholders = String::with_capacity(chunk.len() * 5);
            for idx in 1..=chunk.len() {
                if idx > 1 {
                    placeholders.push_str(", ");
                }
                placeholders.push('?');
                placeholders.push_str(&idx.to_string());
            }
            let sql = format!(
                "SELECT file_path, size_bytes, modified_at, meta_json
                 FROM local_file_probe_cache
                 WHERE file_path IN ({placeholders})"
            );
            let mut stmt = conn.prepare(&sql)?;
            let param_refs: Vec<&dyn rusqlite::ToSql> = chunk
                .iter()
                .map(|p| p as &dyn rusqlite::ToSql)
                .collect();
            let rows = stmt.query_map(param_refs.as_slice(), |row| {
                let file_path: String = row.get(0)?;
                let size_bytes: i64 = row.get(1)?;
                let modified_at: i64 = row.get(2)?;
                let meta_json: String = row.get(3)?;
                Ok((file_path, (size_bytes.max(0) as u64, modified_at, meta_json)))
            })?;
            for row in rows {
                let (file_path, entry) = row?;
                loaded_rows = loaded_rows.saturating_add(1);
                map.insert(file_path, entry);
            }
        }
        if loaded_rows > 0 {
            self.probe_cache_rows_loaded
                .fetch_add(loaded_rows, Ordering::AcqRel);
        }
        Ok(map)
    }

    /// Lightweight two-column probe-size map (`file_path -> size_bytes`) skipping 20,000+ bulky
    /// `meta_json` allocations during LAN manifest & full-dedup scans. Inserts both exact and
    /// normalized forward-slash lowercase lookup keys so Windows/Android paths resolve in O(1).
    pub fn load_probe_file_sizes_map(&self) -> AppResult<HashMap<String, u64>> {
        let conn = self.read_lock()?;
        let mut stmt = conn.prepare(
            "SELECT file_path, size_bytes
             FROM local_file_probe_cache",
        )?;
        let rows = stmt.query_map([], |row| {
            let file_path: String = row.get(0)?;
            let size_bytes: i64 = row.get(1)?;
            Ok((file_path, size_bytes.max(0) as u64))
        })?;
        let mut map = HashMap::new();
        for row in rows {
            let (file_path, sz) = row?;
            let norm = file_path.replace('\\', "/").to_ascii_lowercase();
            map.insert(file_path, sz);
            map.entry(norm).or_insert(sz);
        }
        Ok(map)
    }

    /// Folder-scoped audio probe cache loader (`< 0.3ms` for single-album post-download import or
    /// moved-folder rescan — uses B-tree PRIMARY KEY range scan instead of full-table LIKE scan).
    pub fn load_local_probe_cache_for_prefix(
        &self,
        folder_prefix: &str,
    ) -> AppResult<HashMap<String, CachedAudioProbe>> {
        let clean = Self::trim_dir_prefix(folder_prefix);
        if clean.is_empty() {
            return Ok(HashMap::new());
        }

        let specs = Self::build_prefix_range_specs(&clean, false);
        let mut bind_params: Vec<rusqlite::types::Value> = Vec::with_capacity(specs.len() * 3);
        let mut clauses: Vec<String> = Vec::with_capacity(specs.len());
        Self::append_prefix_range_predicates("file_path", &specs, &mut bind_params, &mut clauses);

        let conn = self.read_lock()?;
        let sql = format!(
            "SELECT file_path, size_bytes, modified_at, meta_json
             FROM local_file_probe_cache
             WHERE {}",
            clauses.join(" OR ")
        );
        let mut stmt = conn.prepare(&sql)?;
        let params_refs: Vec<&dyn rusqlite::ToSql> = bind_params
            .iter()
            .map(|v| v as &dyn rusqlite::ToSql)
            .collect();
        let rows = stmt.query_map(params_refs.as_slice(), |row| {
            let file_path: String = row.get(0)?;
            let size_bytes: i64 = row.get(1)?;
            let modified_at: i64 = row.get(2)?;
            let meta_json: String = row.get(3)?;
            Ok(CachedAudioProbe {
                file_path,
                size_bytes: size_bytes.max(0) as u64,
                modified_at,
                meta_json,
            })
        })?;

        let mut map = HashMap::new();
        for row in rows {
            let probe = row?;
            map.insert(probe.file_path.clone(), probe);
        }
        if !map.is_empty() {
            self.probe_cache_rows_loaded
                .fetch_add(map.len() as u64, Ordering::AcqRel);
        }
        Ok(map)
    }

    /// Build B-tree indexable `(exact, lower_inclusive, upper_exclusive)` directory prefix bounds
    /// avoiding ASCII case-insensitive `LIKE 'prefix/%'` full-table scans.
    ///
    /// - Slash paths: `lower = "{base}/"`, `upper = "{base}0"` (ASCII `'0' == '/' + 1`).
    /// - Backslash paths (when input contains `\` or on Windows):
    ///   `lower = "{base}\\"`, `upper = "{base}]"` (ASCII `']' == '\\' + 1`).
    fn build_prefix_range_specs(clean: &str, include_sacd: bool) -> Vec<(String, String, String)> {
        let mut specs: Vec<(String, String, String)> = Vec::with_capacity(4);
        let mut seen: HashSet<String> = HashSet::with_capacity(4);

        let mut push_slash = |exact: String| {
            if seen.insert(exact.clone()) {
                let base = exact.strip_suffix('/').unwrap_or(exact.as_str());
                let lower = format!("{base}/");
                let upper = format!("{base}0");
                specs.push((exact, lower, upper));
            }
        };

        let slash = clean.replace('\\', "/");
        push_slash(slash.clone());
        if cfg!(target_os = "windows") {
            push_slash(slash.to_ascii_lowercase());
        }

        if include_sacd {
            push_slash(format!("sacd-iso://{slash}"));
            if cfg!(target_os = "windows") {
                push_slash(format!("sacd-iso://{}", slash.to_ascii_lowercase()));
            }
        }

        if clean.contains('\\') || cfg!(target_os = "windows") {
            let bs = clean.replace('/', "\\");
            if seen.insert(bs.clone()) {
                let base = bs.strip_suffix('\\').unwrap_or(bs.as_str());
                let lower = format!("{base}\\");
                let upper = format!("{base}]");
                specs.push((bs, lower, upper));
            }
        }

        specs
    }

    fn append_prefix_range_predicates(
        col: &str,
        specs: &[(String, String, String)],
        params: &mut Vec<rusqlite::types::Value>,
        clauses: &mut Vec<String>,
    ) {
        for (exact, lower, upper) in specs {
            let p_exact = params.len() + 1;
            params.push(rusqlite::types::Value::Text(exact.clone()));
            let p_lower = params.len() + 1;
            params.push(rusqlite::types::Value::Text(lower.clone()));
            let p_upper = params.len() + 1;
            params.push(rusqlite::types::Value::Text(upper.clone()));
            clauses.push(format!(
                "{col} = ?{p_exact} OR ({col} >= ?{p_lower} AND {col} < ?{p_upper})"
            ));
        }
    }

    fn trim_dir_prefix(raw: &str) -> String {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return String::new();
        }
        let stripped = trimmed.strip_prefix(r"\\?\").unwrap_or(trimmed);
        let mut out = stripped.to_string();
        while out.len() > 1
            && !(out.len() == 3
                && out.as_bytes()[1] == b':'
                && matches!(out.as_bytes()[2], b'/' | b'\\'))
            && (out.ends_with('/') || out.ends_with('\\'))
        {
            out.pop();
        }
        out
    }

    fn normalize_probe_cache_key_str(raw: &str) -> String {
        let clean = Self::trim_dir_prefix(raw).replace('\\', "/");
        if cfg!(target_os = "windows") {
            clean.to_ascii_lowercase()
        } else {
            clean
        }
    }

    fn extract_physical_path_str(raw: &str) -> &str {
        let trimmed = raw.trim();
        let without_scheme = trimmed
            .strip_prefix("sacd-iso://")
            .or_else(|| trimmed.strip_prefix("SACD-ISO://"))
            .unwrap_or(trimmed);
        let without_frag = without_scheme.split('#').next().unwrap_or(without_scheme);
        without_frag.split('?').next().unwrap_or(without_frag).trim()
    }

    fn normalize_lexical_dir(raw: &str) -> String {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return String::new();
        }
        let stripped = trimmed.strip_prefix(r"\\?\").unwrap_or(trimmed);
        let mut out = stripped.replace('\\', "/");
        while out.contains("//") {
            out = out.replace("//", "/");
        }
        if out.len() > 1 && !(out.len() == 3 && out.ends_with(":/")) {
            while out.ends_with('/') && out.len() > 1 {
                out.pop();
            }
        }
        out
    }

    fn parent_dir_of_file(phys: &str) -> Option<String> {
        let norm = Self::normalize_lexical_dir(phys);
        if norm.is_empty() || norm == "/" {
            return None;
        }
        let slash_pos = norm.rfind('/')?;
        if slash_pos == 0 {
            Some("/".to_string())
        } else if slash_pos == 2 && norm.as_bytes()[1] == b':' {
            Some(norm[..=slash_pos].to_string())
        } else {
            Some(norm[..slash_pos].to_string())
        }
    }

    fn invalidate_scan_dir_cache_for_dir_tx(
        tx: &rusqlite::Transaction<'_>,
        raw_dir: &str,
    ) -> AppResult<()> {
        let trimmed = raw_dir.trim();
        if trimmed.is_empty() {
            return Ok(());
        }
        let norm = Self::normalize_lexical_dir(trimmed);
        if norm.is_empty() {
            return Ok(());
        }
        let lower = norm.to_ascii_lowercase();
        let iso_raw = format!("iso-dir|{trimmed}");
        let iso_norm = format!("iso-dir|{norm}");
        let iso_lower = format!("iso-dir|{lower}");
        tx.execute(
            "DELETE FROM scan_dir_cache
             WHERE dir_path IN (?1, ?2, ?3, ?4, ?5, ?6)",
            params![trimmed, norm, lower, iso_raw, iso_norm, iso_lower],
        )?;
        Ok(())
    }

    fn delete_track_side_caches_tx(
        tx: &rusqlite::Transaction<'_>,
        track_id: &str,
        raw_file_path: &str,
    ) -> AppResult<()> {
        let trimmed = raw_file_path.trim();
        let phys = Self::extract_physical_path_str(trimmed);
        let slash_raw = trimmed.replace('\\', "/");
        let slash_phys = phys.replace('\\', "/");

        if !trimmed.is_empty() {
            tx.execute(
                "DELETE FROM waveform_cache
                 WHERE file_path IN (?1, ?2, ?3, ?4)",
                params![trimmed, slash_raw, phys, slash_phys],
            )?;
        }

        let shared_by_surviving: bool = if !trimmed.is_empty() {
            tx.query_row(
                "SELECT EXISTS(
                     SELECT 1 FROM local_tracks
                     WHERE file_path IN (?1, ?2, ?3, ?4)
                 )",
                params![trimmed, slash_raw, phys, slash_phys],
                |row| row.get::<_, i64>(0),
            )
            .unwrap_or(0)
                != 0
        } else {
            false
        };

        let tid = track_id.trim();
        if !tid.is_empty() && !trimmed.is_empty() && !shared_by_surviving {
            tx.execute(
                "DELETE FROM track_play_stats
                 WHERE track_key = ?1 OR file_path IN (?2, ?3, ?4, ?5)",
                params![tid, trimmed, slash_raw, phys, slash_phys],
            )?;
            tx.execute(
                "DELETE FROM play_history_log
                 WHERE track_key = ?1 OR file_path IN (?2, ?3, ?4, ?5)",
                params![tid, trimmed, slash_raw, phys, slash_phys],
            )?;
        } else if !tid.is_empty() {
            tx.execute(
                "DELETE FROM track_play_stats WHERE track_key = ?1",
                params![tid],
            )?;
            tx.execute(
                "DELETE FROM play_history_log WHERE track_key = ?1",
                params![tid],
            )?;
        } else if !trimmed.is_empty() && !shared_by_surviving {
            tx.execute(
                "DELETE FROM track_play_stats WHERE file_path IN (?1, ?2, ?3, ?4)",
                params![trimmed, slash_raw, phys, slash_phys],
            )?;
            tx.execute(
                "DELETE FROM play_history_log WHERE file_path IN (?1, ?2, ?3, ?4)",
                params![trimmed, slash_raw, phys, slash_phys],
            )?;
        }

        if let Some(parent) = Self::parent_dir_of_file(phys) {
            Self::invalidate_scan_dir_cache_for_dir_tx(tx, &parent)?;
        }
        Ok(())
    }

    fn delete_probe_cache_for_file_tx(
        tx: &rusqlite::Transaction<'_>,
        raw_file_path: &str,
    ) -> AppResult<()> {
        let trimmed = raw_file_path.trim();
        if trimmed.is_empty() {
            return Ok(());
        }
        let stripped = trimmed.strip_prefix("sacd-iso://").unwrap_or(trimmed);
        let base = stripped.split('#').next().unwrap_or(stripped).trim();
        if base.is_empty() {
            return Ok(());
        }
        let slash_key = base.replace('\\', "/");
        let lower_slash_key = slash_key.to_ascii_lowercase();
        tx.execute(
            "DELETE FROM local_file_probe_cache
             WHERE file_path = ?1 OR file_path = ?2 OR file_path = ?3",
            params![base, slash_key, lower_slash_key],
        )?;
        Ok(())
    }

    fn delete_probe_cache_for_album_tx(
        tx: &rusqlite::Transaction<'_>,
        album_id: &str,
    ) -> AppResult<()> {
        let mut track_files: Vec<String> = Vec::new();
        {
            let mut stmt =
                tx.prepare("SELECT DISTINCT file_path FROM local_tracks WHERE album_id = ?1")?;
            let rows = stmt.query_map(params![album_id], |row| row.get::<_, String>(0))?;
            for row in rows {
                track_files.push(row?);
            }
        }
        for fp in &track_files {
            Self::delete_probe_cache_for_file_tx(tx, fp)?;
        }

        let folder_opt: Option<String> = tx
            .query_row(
                "SELECT folder_path FROM local_albums WHERE id = ?1",
                params![album_id],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(folder) = folder_opt {
            let clean = Self::trim_dir_prefix(&folder);
            if !clean.is_empty() && clean != "/" {
                let specs = Self::build_prefix_range_specs(&clean, false);
                let mut bind_params: Vec<rusqlite::types::Value> =
                    Vec::with_capacity(specs.len() * 3);
                let mut clauses: Vec<String> = Vec::with_capacity(specs.len());
                Self::append_prefix_range_predicates(
                    "file_path",
                    &specs,
                    &mut bind_params,
                    &mut clauses,
                );
                let sql = format!(
                    "DELETE FROM local_file_probe_cache WHERE {}",
                    clauses.join(" OR ")
                );
                let params_refs: Vec<&dyn rusqlite::ToSql> = bind_params
                    .iter()
                    .map(|v| v as &dyn rusqlite::ToSql)
                    .collect();
                tx.execute(&sql, params_refs.as_slice())?;
            }
        }
        Ok(())
    }

    fn rebase_single_path(
        raw_path: &str,
        old_dir_clean: &str,
        new_dir_clean: &str,
    ) -> Option<String> {
        if let Some(sacd_rest) = raw_path.strip_prefix("sacd-iso://") {
            let rebased_inner = Self::rebase_single_path(sacd_rest, old_dir_clean, new_dir_clean)?;
            return Some(format!("sacd-iso://{rebased_inner}"));
        }

        let path_trimmed = raw_path.trim();
        if path_trimmed.is_empty() {
            return None;
        }

        let path_slash = path_trimmed.replace('\\', "/");
        let old_slash = old_dir_clean.replace('\\', "/");

        let matched_tail: Option<&str> = if path_slash == old_slash {
            Some("")
        } else if old_slash == "/" && path_slash.starts_with('/') {
            Some(&path_slash[1..])
        } else if path_slash.len() > old_slash.len()
            && path_slash.starts_with(&old_slash)
            && path_slash.as_bytes()[old_slash.len()] == b'/'
        {
            Some(&path_slash[old_slash.len() + 1..])
        } else if cfg!(target_os = "windows") {
            // Case-insensitive fallback for Windows normalized `local_file_probe_cache` keys
            let p_low = path_slash.to_ascii_lowercase();
            let o_low = old_slash.to_ascii_lowercase();
            if p_low == o_low {
                Some("")
            } else if p_low.len() > o_low.len()
                && p_low.starts_with(&o_low)
                && p_low.as_bytes()[o_low.len()] == b'/'
            {
                Some(&path_slash[o_low.len() + 1..])
            } else {
                None
            }
        } else {
            None
        };

        let tail = matched_tail?;

        // Preserve slash/case convention of the stored column (e.g. normalized probe-cache keys).
        let use_backslash = path_trimmed.contains('\\') && !path_trimmed.contains('/');
        let lowercase_norm_key = cfg!(target_os = "windows")
            && !use_backslash
            && path_trimmed == Self::normalize_probe_cache_key_str(path_trimmed)
            && old_dir_clean.chars().any(|c| c.is_ascii_uppercase());

        let base = if use_backslash {
            new_dir_clean.replace('/', "\\")
        } else if lowercase_norm_key {
            new_dir_clean.replace('\\', "/").to_ascii_lowercase()
        } else {
            new_dir_clean.replace('\\', "/")
        };

        let sep = if use_backslash { '\\' } else { '/' };
        if tail.is_empty() {
            Some(base)
        } else {
            let formatted_tail = if use_backslash {
                tail.replace('/', "\\")
            } else if lowercase_norm_key {
                tail.to_ascii_lowercase()
            } else {
                tail.to_string()
            };
            if base.ends_with(sep) {
                Some(format!("{base}{formatted_tail}"))
            } else {
                Some(format!("{base}{sep}{formatted_tail}"))
            }
        }
    }

    pub fn upsert_local_probe_cache_batch(
        &self,
        entries: &[(String, u64, i64, String)],
    ) -> AppResult<()> {
        if entries.is_empty() {
            return Ok(());
        }
        let mut conn = self.lock()?;
        let tx = conn.transaction()?;
        {
            let mut stmt = tx.prepare(
                "INSERT INTO local_file_probe_cache (file_path, size_bytes, modified_at, meta_json)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(file_path) DO UPDATE SET
                     size_bytes = excluded.size_bytes,
                     modified_at = excluded.modified_at,
                     meta_json = excluded.meta_json",
            )?;
            for (file_path, size_bytes, modified_at, meta_json) in entries {
                stmt.execute(params![
                    file_path,
                    *size_bytes as i64,
                    *modified_at,
                    meta_json,
                ])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn prune_missing_local_probe_cache(&self, live_paths: &HashSet<String>) -> AppResult<u32> {
        let mut conn = self.lock()?;
        let stale_paths: Vec<String> = {
            let mut stmt = conn.prepare("SELECT file_path FROM local_file_probe_cache")?;
            let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
            rows.flatten()
                .filter(|path| !live_paths.contains(path))
                .collect()
        };
        if stale_paths.is_empty() {
            return Ok(0);
        }
        let tx = conn.transaction()?;
        let mut removed = 0u32;
        {
            let mut del = tx.prepare("DELETE FROM local_file_probe_cache WHERE file_path = ?1")?;
            for path in &stale_paths {
                removed += del.execute(params![path])? as u32;
            }
        }
        tx.commit()?;
        Ok(removed)
    }

    // -------------------------------------------------------------------------
    // Track Play Stats & History (`track_play_stats`, `play_history_log`)
    // -------------------------------------------------------------------------

    #[allow(clippy::too_many_arguments)]
    pub fn record_track_play_event(
        &self,
        track_key: &str,
        file_path: &str,
        cue_path: Option<&str>,
        title: &str,
        artist: &str,
        album_title: &str,
        sample_rate: u32,
        bit_depth: u16,
        format: &str,
        listened_secs: f64,
        is_skip: bool,
    ) -> Result<(), String> {
        let key = track_key.trim();
        if key.is_empty() {
            return Ok(());
        }
        let now = Utc::now().timestamp();
        let safe_listened = if listened_secs.is_finite() && listened_secs > 0.0 {
            listened_secs
        } else {
            0.0
        };
        let play_inc: i64 = if is_skip { 0 } else { 1 };
        let skip_inc: i64 = if is_skip { 1 } else { 0 };

        let mut conn = self.lock().map_err(|e| e.to_string())?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;

        tx.execute(
            r#"
            INSERT INTO track_play_stats (
                track_key, file_path, cue_path, title, artist, album_title,
                play_count, skip_count, last_played_at, total_listened_secs
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
            ON CONFLICT(track_key) DO UPDATE SET
                file_path = CASE WHEN excluded.file_path != '' THEN excluded.file_path ELSE track_play_stats.file_path END,
                cue_path = COALESCE(excluded.cue_path, track_play_stats.cue_path),
                title = CASE WHEN excluded.title != '' THEN excluded.title ELSE track_play_stats.title END,
                artist = CASE WHEN excluded.artist != '' THEN excluded.artist ELSE track_play_stats.artist END,
                album_title = CASE WHEN excluded.album_title != '' THEN excluded.album_title ELSE track_play_stats.album_title END,
                play_count = track_play_stats.play_count + excluded.play_count,
                skip_count = track_play_stats.skip_count + excluded.skip_count,
                last_played_at = MAX(track_play_stats.last_played_at, excluded.last_played_at),
                total_listened_secs = track_play_stats.total_listened_secs + excluded.total_listened_secs
            "#,
            params![
                key,
                file_path,
                cue_path,
                title,
                artist,
                album_title,
                play_inc,
                skip_inc,
                now,
                safe_listened,
            ],
        )
        .map_err(|e| e.to_string())?;

        if !is_skip {
            tx.execute(
                r#"
                INSERT INTO play_history_log (
                    track_key, file_path, cue_path, title, artist, album_title,
                    sample_rate, bit_depth, format, played_at, listened_secs
                ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
                "#,
                params![
                    key,
                    file_path,
                    cue_path,
                    title,
                    artist,
                    album_title,
                    sample_rate as i64,
                    bit_depth as i64,
                    format,
                    now,
                    safe_listened,
                ],
            )
            .map_err(|e| e.to_string())?;

            let cutoff: Option<(i64, i64)> = tx
                .query_row(
                    "SELECT played_at, id FROM play_history_log
                     ORDER BY played_at DESC, id DESC
                     LIMIT 1 OFFSET ?1",
                    params![PLAY_HISTORY_LOG_MAX_ROWS],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()
                .map_err(|e| e.to_string())?;
            if let Some((cut_played_at, cut_id)) = cutoff {
                tx.execute(
                    "DELETE FROM play_history_log
                     WHERE played_at < ?1 OR (played_at = ?1 AND id <= ?2)",
                    params![cut_played_at, cut_id],
                )
                .map_err(|e| e.to_string())?;
            }
        }

        tx.commit().map_err(|e| e.to_string())?;
        Ok(())
    }

    /// Export all aggregated per-track play statistics for `.hiresbackup` serialization.
    pub fn export_all_track_play_stats(&self) -> AppResult<Vec<TrackPlayStat>> {
        let conn = self.read_lock()?;
        let mut stmt = conn.prepare(
            "SELECT track_key, file_path, cue_path, title, artist, album_title,
                    play_count, skip_count, last_played_at, total_listened_secs
             FROM track_play_stats
             ORDER BY last_played_at DESC, play_count DESC, track_key ASC",
        )?;
        let rows = stmt.query_map([], |row| {
            let pc: i64 = row.get(6)?;
            let sc: i64 = row.get(7)?;
            let listened: f64 = row.get(9)?;
            Ok(TrackPlayStat {
                track_key: row.get(0)?,
                file_path: row.get(1)?,
                cue_path: row.get(2)?,
                title: row.get(3)?,
                artist: row.get(4)?,
                album_title: row.get(5)?,
                play_count: pc.clamp(0, i64::from(u32::MAX)) as u32,
                skip_count: sc.clamp(0, i64::from(u32::MAX)) as u32,
                last_played_at: row.get(8)?,
                total_listened_secs: if listened.is_finite() && listened > 0.0 {
                    listened
                } else {
                    0.0
                },
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Export up to `limit` (capped at `2000`) recent track playback history entries for `.hiresbackup`.
    pub fn export_all_play_history(&self, limit: usize) -> AppResult<Vec<PlayHistoryEntry>> {
        let cap = if limit == 0 {
            PLAY_HISTORY_LOG_MAX_ROWS as usize
        } else {
            limit.min(PLAY_HISTORY_LOG_MAX_ROWS as usize)
        };
        let conn = self.lock()?;
        let mut stmt = conn.prepare(
            "SELECT id, track_key, file_path, cue_path, title, artist, album_title,
                    sample_rate, bit_depth, format, played_at, listened_secs
             FROM play_history_log
             ORDER BY played_at DESC, id DESC
             LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![cap as i64], |row| {
            let sr: i64 = row.get(7)?;
            let bd: i64 = row.get(8)?;
            let listened: f64 = row.get(11)?;
            Ok(PlayHistoryEntry {
                id: row.get(0)?,
                track_key: row.get(1)?,
                file_path: row.get(2)?,
                cue_path: row.get(3)?,
                title: row.get(4)?,
                artist: row.get(5)?,
                album_title: row.get(6)?,
                sample_rate: sr.max(0) as u32,
                bit_depth: bd.max(0) as u16,
                format: row.get(9)?,
                played_at: row.get(10)?,
                listened_secs: if listened.is_finite() && listened > 0.0 {
                    listened
                } else {
                    0.0
                },
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Idempotently restore a batch of per-track play statistics in a single transaction,
    /// retaining maximum counts/timestamps/listened duration on conflict.
    pub fn restore_track_play_stats_batch(&self, stats: &[TrackPlayStat]) -> AppResult<usize> {
        if stats.is_empty() {
            return Ok(0);
        }
        let mut conn = self.lock()?;
        let tx = conn.transaction()?;
        let mut restored: usize = 0;
        {
            let mut stmt = tx.prepare(
                r#"
                INSERT INTO track_play_stats (
                    track_key, file_path, cue_path, title, artist, album_title,
                    play_count, skip_count, last_played_at, total_listened_secs
                ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
                ON CONFLICT(track_key) DO UPDATE SET
                    file_path = CASE WHEN excluded.file_path != '' THEN excluded.file_path ELSE track_play_stats.file_path END,
                    cue_path = COALESCE(excluded.cue_path, track_play_stats.cue_path),
                    title = CASE WHEN excluded.title != '' THEN excluded.title ELSE track_play_stats.title END,
                    artist = CASE WHEN excluded.artist != '' THEN excluded.artist ELSE track_play_stats.artist END,
                    album_title = CASE WHEN excluded.album_title != '' THEN excluded.album_title ELSE track_play_stats.album_title END,
                    play_count = MAX(track_play_stats.play_count, excluded.play_count),
                    skip_count = MAX(track_play_stats.skip_count, excluded.skip_count),
                    last_played_at = MAX(track_play_stats.last_played_at, excluded.last_played_at),
                    total_listened_secs = MAX(track_play_stats.total_listened_secs, excluded.total_listened_secs)
                WHERE excluded.play_count > track_play_stats.play_count
                   OR excluded.skip_count > track_play_stats.skip_count
                   OR excluded.last_played_at > track_play_stats.last_played_at
                   OR excluded.total_listened_secs > track_play_stats.total_listened_secs
                "#,
            )?;
            for stat in stats {
                let key = stat.track_key.trim();
                if key.is_empty() {
                    continue;
                }
                let safe_listened =
                    if stat.total_listened_secs.is_finite() && stat.total_listened_secs > 0.0 {
                        stat.total_listened_secs
                    } else {
                        0.0
                    };
                let changed = stmt.execute(params![
                    key,
                    stat.file_path.as_str(),
                    stat.cue_path.as_deref(),
                    stat.title.as_str(),
                    stat.artist.as_str(),
                    stat.album_title.as_str(),
                    i64::from(stat.play_count),
                    i64::from(stat.skip_count),
                    stat.last_played_at.max(0),
                    safe_listened,
                ])?;
                if changed > 0 {
                    restored = restored.saturating_add(1);
                }
            }
        }
        tx.commit()?;
        Ok(restored)
    }

    /// Idempotently restore playback history entries in a single transaction, deduplicating by
    /// `(track_key, played_at)` and enforcing the `2000`-row cap at the end of the batch.
    pub fn restore_play_history_batch(&self, entries: &[PlayHistoryEntry]) -> AppResult<usize> {
        if entries.is_empty() {
            return Ok(0);
        }
        let mut conn = self.lock()?;
        let tx = conn.transaction()?;

        let mut existing_keys: HashSet<(String, i64)> = HashSet::new();
        {
            let mut stmt = tx.prepare("SELECT track_key, played_at FROM play_history_log")?;
            let rows = stmt.query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
            })?;
            for row in rows {
                existing_keys.insert(row?);
            }
        }

        let mut pending: Vec<&PlayHistoryEntry> = entries
            .iter()
            .filter(|e| !e.track_key.trim().is_empty() && e.played_at > 0)
            .collect();
        pending.sort_by(|a, b| a.played_at.cmp(&b.played_at).then_with(|| a.id.cmp(&b.id)));
        let cap = PLAY_HISTORY_LOG_MAX_ROWS as usize;
        let start_idx = pending.len().saturating_sub(cap);

        let mut restored: usize = 0;
        {
            let mut stmt = tx.prepare(
                r#"
                INSERT INTO play_history_log (
                    track_key, file_path, cue_path, title, artist, album_title,
                    sample_rate, bit_depth, format, played_at, listened_secs
                ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
                "#,
            )?;
            for entry in &pending[start_idx..] {
                let key = entry.track_key.trim();
                if !existing_keys.insert((key.to_string(), entry.played_at)) {
                    continue;
                }
                let safe_listened = if entry.listened_secs.is_finite() && entry.listened_secs > 0.0
                {
                    entry.listened_secs
                } else {
                    0.0
                };
                stmt.execute(params![
                    key,
                    entry.file_path.as_str(),
                    entry.cue_path.as_deref(),
                    entry.title.as_str(),
                    entry.artist.as_str(),
                    entry.album_title.as_str(),
                    i64::from(entry.sample_rate),
                    i64::from(entry.bit_depth),
                    entry.format.as_str(),
                    entry.played_at,
                    safe_listened,
                ])?;
                restored = restored.saturating_add(1);
            }
        }

        if restored > 0 {
            let cutoff: Option<(i64, i64)> = tx
                .query_row(
                    "SELECT played_at, id FROM play_history_log
                     ORDER BY played_at DESC, id DESC
                     LIMIT 1 OFFSET ?1",
                    params![PLAY_HISTORY_LOG_MAX_ROWS],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            if let Some((cut_played_at, cut_id)) = cutoff {
                tx.execute(
                    "DELETE FROM play_history_log
                     WHERE played_at < ?1 OR (played_at = ?1 AND id <= ?2)",
                    params![cut_played_at, cut_id],
                )?;
            }
        }

        tx.commit()?;
        Ok(restored)
    }

    pub fn list_play_history(
        &self,
        offset: usize,
        limit: usize,
    ) -> Result<Vec<PlayHistoryEntryRow>, String> {
        let effective_limit = if limit == 0 {
            DEFAULT_PAGE_LIMIT as usize
        } else {
            limit.min(MAX_PAGE_LIMIT as usize)
        };
        let conn = self.read_lock().map_err(|e| e.to_string())?;
        let mut stmt = conn
            .prepare(
                "SELECT id, track_key, file_path, cue_path, title, artist, album_title,
                        sample_rate, bit_depth, format, played_at, listened_secs
                 FROM play_history_log
                 ORDER BY played_at DESC, id DESC
                 LIMIT ?1 OFFSET ?2",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![effective_limit as i64, offset as i64], |row| {
                let sr: i64 = row.get(7)?;
                let bd: i64 = row.get(8)?;
                Ok(PlayHistoryEntryRow {
                    id: row.get(0)?,
                    track_key: row.get(1)?,
                    file_path: row.get(2)?,
                    cue_path: row.get(3)?,
                    title: row.get(4)?,
                    artist: row.get(5)?,
                    album_title: row.get(6)?,
                    sample_rate: sr.max(0) as u32,
                    bit_depth: bd.max(0) as u16,
                    format: row.get(9)?,
                    played_at: row.get(10)?,
                    listened_secs: row.get(11)?,
                })
            })
            .map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(|e| e.to_string())?);
        }
        Ok(out)
    }

    pub fn list_most_played_tracks(
        &self,
        offset: usize,
        limit: usize,
    ) -> Result<Vec<TrackPlayStatRow>, String> {
        let effective_limit = if limit == 0 {
            DEFAULT_PAGE_LIMIT as usize
        } else {
            limit.min(MAX_PAGE_LIMIT as usize)
        };
        let conn = self.read_lock().map_err(|e| e.to_string())?;
        let mut stmt = conn
            .prepare(
                "SELECT track_key, file_path, cue_path, title, artist, album_title,
                        play_count, skip_count, last_played_at, total_listened_secs
                 FROM track_play_stats
                 WHERE play_count > 0
                 ORDER BY play_count DESC, last_played_at DESC, track_key ASC
                 LIMIT ?1 OFFSET ?2",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![effective_limit as i64, offset as i64], |row| {
                let pc: i64 = row.get(6)?;
                let sc: i64 = row.get(7)?;
                Ok(TrackPlayStatRow {
                    track_key: row.get(0)?,
                    file_path: row.get(1)?,
                    cue_path: row.get(2)?,
                    title: row.get(3)?,
                    artist: row.get(4)?,
                    album_title: row.get(5)?,
                    play_count: pc.clamp(0, i64::from(u32::MAX)) as u32,
                    skip_count: sc.clamp(0, i64::from(u32::MAX)) as u32,
                    last_played_at: row.get(8)?,
                    total_listened_secs: row.get(9)?,
                })
            })
            .map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(|e| e.to_string())?);
        }
        Ok(out)
    }

    // -------------------------------------------------------------------------
    // Waveform Cache (`waveform_cache`)
    // -------------------------------------------------------------------------

    pub fn get_waveform_cache(&self, cache_key: &str) -> Result<Option<WaveformCacheRow>, String> {
        let key = cache_key.trim();
        if key.is_empty() {
            return Ok(None);
        }
        let conn = self.lock().map_err(|e| e.to_string())?;
        conn.query_row(
            "SELECT cache_key, file_path, cue_path, start_secs, end_secs,
                    mtime_secs, size_bytes, bars_json, updated_at
             FROM waveform_cache WHERE cache_key = ?1",
            params![key],
            |row| {
                Ok(WaveformCacheRow {
                    cache_key: row.get(0)?,
                    file_path: row.get(1)?,
                    cue_path: row.get(2)?,
                    start_secs: row.get(3)?,
                    end_secs: row.get(4)?,
                    mtime_secs: row.get(5)?,
                    size_bytes: row.get(6)?,
                    bars_json: row.get(7)?,
                    updated_at: row.get(8)?,
                })
            },
        )
        .optional()
        .map_err(|e| e.to_string())
    }

    pub fn put_waveform_cache(&self, row: &WaveformCacheRow) -> Result<(), String> {
        let key = row.cache_key.trim();
        if key.is_empty() {
            return Ok(());
        }
        let updated_at = if row.updated_at > 0 {
            row.updated_at
        } else {
            Utc::now().timestamp()
        };
        let mut conn = self.lock().map_err(|e| e.to_string())?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        tx.execute(
            r#"
            INSERT INTO waveform_cache (
                cache_key, file_path, cue_path, start_secs, end_secs,
                mtime_secs, size_bytes, bars_json, updated_at
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
            ON CONFLICT(cache_key) DO UPDATE SET
                file_path = excluded.file_path,
                cue_path = excluded.cue_path,
                start_secs = excluded.start_secs,
                end_secs = excluded.end_secs,
                mtime_secs = excluded.mtime_secs,
                size_bytes = excluded.size_bytes,
                bars_json = excluded.bars_json,
                updated_at = excluded.updated_at
            "#,
            params![
                key,
                row.file_path,
                row.cue_path,
                row.start_secs,
                row.end_secs,
                row.mtime_secs,
                row.size_bytes,
                row.bars_json,
                updated_at,
            ],
        )
        .map_err(|e| e.to_string())?;

        let cutoff: Option<(i64, i64)> = tx
            .query_row(
                "SELECT updated_at, rowid FROM waveform_cache
                 ORDER BY updated_at DESC, rowid DESC
                 LIMIT 1 OFFSET ?1",
                params![WAVEFORM_CACHE_MAX_ROWS],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_err(|e| e.to_string())?;
        if let Some((cut_updated_at, cut_rowid)) = cutoff {
            tx.execute(
                "DELETE FROM waveform_cache
                 WHERE updated_at < ?1 OR (updated_at = ?1 AND rowid <= ?2)",
                params![cut_updated_at, cut_rowid],
            )
            .map_err(|e| e.to_string())?;
        }
        tx.commit().map_err(|e| e.to_string())?;
        Ok(())
    }

    // -------------------------------------------------------------------------
    // Incremental Directory Scan Cache (`scan_dir_cache`) & Generation Pruning
    // -------------------------------------------------------------------------

    pub fn get_scan_dir_cache(&self, dir_path: &str) -> Result<Option<ScanDirCacheRow>, String> {
        let key = dir_path.trim();
        if key.is_empty() {
            return Ok(None);
        }
        let conn = self.read_lock().map_err(|e| e.to_string())?;
        conn.query_row(
            "SELECT dir_path, dir_mtime_secs, dir_mtime_nanos, file_count,
                    total_bytes, last_scan_generation, cached_sacd_json
             FROM scan_dir_cache WHERE dir_path = ?1",
            params![key],
            |row| {
                Ok(ScanDirCacheRow {
                    dir_path: row.get(0)?,
                    dir_mtime_secs: row.get(1)?,
                    dir_mtime_nanos: row.get(2)?,
                    file_count: row.get(3)?,
                    total_bytes: row.get(4)?,
                    last_scan_generation: row.get(5)?,
                    cached_sacd_json: row.get(6)?,
                })
            },
        )
        .optional()
        .map_err(|e| e.to_string())
    }

    /// Batch-load all `scan_dir_cache` rows via the WAL read-only pool in a single query,
    /// eliminating N+1 per-directory SQLite roundtrips on 1,947+ album hot incremental rescans.
    pub fn load_all_scan_dir_cache_map(&self) -> Result<HashMap<String, ScanDirCacheRow>, String> {
        let conn = self.read_lock().map_err(|e| e.to_string())?;
        let mut stmt = conn
            .prepare(
                "SELECT dir_path, dir_mtime_secs, dir_mtime_nanos, file_count,
                        total_bytes, last_scan_generation, cached_sacd_json
                 FROM scan_dir_cache",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |row| {
                Ok(ScanDirCacheRow {
                    dir_path: row.get(0)?,
                    dir_mtime_secs: row.get(1)?,
                    dir_mtime_nanos: row.get(2)?,
                    file_count: row.get(3)?,
                    total_bytes: row.get(4)?,
                    last_scan_generation: row.get(5)?,
                    cached_sacd_json: row.get(6)?,
                })
            })
            .map_err(|e| e.to_string())?;
        let mut map = HashMap::new();
        for row in rows {
            if let Ok(entry) = row {
                map.insert(entry.dir_path.clone(), entry);
            }
        }
        Ok(map)
    }

    /// Batch-upsert `scan_dir_cache` rows in bounded 64-row write transactions so bulk scans
    /// amortize commit overhead without holding the SQLite write lock across long periods.
    pub fn put_scan_dir_cache_batch(&self, rows: &[ScanDirCacheRow]) -> Result<(), String> {
        if rows.is_empty() {
            return Ok(());
        }
        for chunk in rows.chunks(64) {
            let mut conn = self.lock().map_err(|e| e.to_string())?;
            let tx = conn.transaction().map_err(|e| e.to_string())?;
            {
                let mut stmt = tx
                    .prepare(
                        r#"
                        INSERT INTO scan_dir_cache (
                            dir_path, dir_mtime_secs, dir_mtime_nanos, file_count,
                            total_bytes, last_scan_generation, cached_sacd_json
                        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                        ON CONFLICT(dir_path) DO UPDATE SET
                            dir_mtime_secs = excluded.dir_mtime_secs,
                            dir_mtime_nanos = excluded.dir_mtime_nanos,
                            file_count = excluded.file_count,
                            total_bytes = excluded.total_bytes,
                            last_scan_generation = excluded.last_scan_generation,
                            cached_sacd_json = excluded.cached_sacd_json
                        "#,
                    )
                    .map_err(|e| e.to_string())?;
                for row in chunk {
                    let key = row.dir_path.trim();
                    if key.is_empty() {
                        continue;
                    }
                    stmt.execute(params![
                        key,
                        row.dir_mtime_secs,
                        row.dir_mtime_nanos,
                        row.file_count,
                        row.total_bytes,
                        row.last_scan_generation,
                        row.cached_sacd_json,
                    ])
                    .map_err(|e| e.to_string())?;
                }
            }
            tx.commit().map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    pub fn put_scan_dir_cache(&self, row: &ScanDirCacheRow) -> Result<(), String> {
        let key = row.dir_path.trim();
        if key.is_empty() {
            return Ok(());
        }
        let conn = self.lock().map_err(|e| e.to_string())?;
        conn.execute(
            r#"
            INSERT INTO scan_dir_cache (
                dir_path, dir_mtime_secs, dir_mtime_nanos, file_count,
                total_bytes, last_scan_generation, cached_sacd_json
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
            ON CONFLICT(dir_path) DO UPDATE SET
                dir_mtime_secs = excluded.dir_mtime_secs,
                dir_mtime_nanos = excluded.dir_mtime_nanos,
                file_count = excluded.file_count,
                total_bytes = excluded.total_bytes,
                last_scan_generation = excluded.last_scan_generation,
                cached_sacd_json = excluded.cached_sacd_json
            "#,
            params![
                key,
                row.dir_mtime_secs,
                row.dir_mtime_nanos,
                row.file_count,
                row.total_bytes,
                row.last_scan_generation,
                row.cached_sacd_json,
            ],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// Prune stale albums (and their probe cache / play stats / dir cache rows) whose `scan_generation < generation`.
    /// When `root_prefix` is provided, only rows inside that directory prefix are pruned.
    pub fn prune_albums_before_generation(
        &self,
        generation: i64,
        root_prefix: Option<&str>,
    ) -> Result<u32, String> {
        let mut conn = self.lock().map_err(|e| e.to_string())?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;

        let scoped_prefix = root_prefix
            .map(Self::trim_dir_prefix)
            .filter(|s| !s.is_empty());

        let stale_album_ids: Vec<String> = if let Some(ref clean) = scoped_prefix {
            let specs = Self::build_prefix_range_specs(clean, false);
            let mut bind_params: Vec<rusqlite::types::Value> =
                Vec::with_capacity(specs.len() * 3 + 1);
            bind_params.push(rusqlite::types::Value::Integer(generation));
            let mut clauses: Vec<String> = Vec::with_capacity(specs.len());
            Self::append_prefix_range_predicates(
                "folder_path",
                &specs,
                &mut bind_params,
                &mut clauses,
            );
            let sql = format!(
                "SELECT id FROM local_albums
                 WHERE scan_generation < ?1
                   AND ({})",
                clauses.join(" OR ")
            );
            let mut stmt = tx.prepare(&sql).map_err(|e| e.to_string())?;
            let params_refs: Vec<&dyn rusqlite::ToSql> = bind_params
                .iter()
                .map(|v| v as &dyn rusqlite::ToSql)
                .collect();
            let rows = stmt
                .query_map(params_refs.as_slice(), |row| row.get::<_, String>(0))
                .map_err(|e| e.to_string())?;
            let mut ids = Vec::new();
            for row in rows {
                ids.push(row.map_err(|e| e.to_string())?);
            }
            ids
        } else {
            let mut stmt = tx
                .prepare("SELECT id FROM local_albums WHERE scan_generation < ?1")
                .map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map(params![generation], |row| row.get::<_, String>(0))
                .map_err(|e| e.to_string())?;
            let mut ids = Vec::new();
            for row in rows {
                ids.push(row.map_err(|e| e.to_string())?);
            }
            ids
        };

        for album_id in &stale_album_ids {
            Self::delete_probe_cache_for_album_tx(&tx, album_id).map_err(|e| e.to_string())?;
            tx.execute("DELETE FROM local_albums WHERE id = ?1", params![album_id])
                .map_err(|e| e.to_string())?;
            let _ = tx.execute(
                "DELETE FROM album_play_stats WHERE album_id = ?1",
                params![album_id],
            );
        }

        if let Some(ref clean) = scoped_prefix {
            let specs = Self::build_prefix_range_specs(clean, false);
            let mut bind_params: Vec<rusqlite::types::Value> =
                Vec::with_capacity(specs.len() * 3 + 1);
            bind_params.push(rusqlite::types::Value::Integer(generation));
            let mut clauses: Vec<String> = Vec::with_capacity(specs.len());
            Self::append_prefix_range_predicates(
                "dir_path",
                &specs,
                &mut bind_params,
                &mut clauses,
            );
            let sql = format!(
                "DELETE FROM scan_dir_cache
                 WHERE last_scan_generation < ?1
                   AND ({})",
                clauses.join(" OR ")
            );
            let params_refs: Vec<&dyn rusqlite::ToSql> = bind_params
                .iter()
                .map(|v| v as &dyn rusqlite::ToSql)
                .collect();
            let _ = tx.execute(&sql, params_refs.as_slice());
        } else {
            let _ = tx.execute(
                "DELETE FROM scan_dir_cache WHERE last_scan_generation < ?1",
                params![generation],
            );
        }

        tx.commit().map_err(|e| e.to_string())?;
        Ok(stale_album_ids.len() as u32)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sqlite_pragmas_enforce_4mb_cache_and_wal() {
        let tmp = tempfile::tempdir().unwrap();
        let db = Database::open_in_dir(tmp.path()).unwrap();
        let conn = db.lock().unwrap();

        let journal_mode: String = conn
            .query_row("PRAGMA journal_mode;", [], |r| r.get(0))
            .unwrap();
        assert_eq!(journal_mode.to_ascii_lowercase(), "wal");

        let cache_size: i64 = conn
            .query_row("PRAGMA cache_size;", [], |r| r.get(0))
            .unwrap();
        assert_eq!(cache_size, -8000);
        assert_eq!(db.wal_reader_count(), 3);
    }

    #[test]
    fn secrets_are_encrypted_at_rest_and_never_plain_v1() {
        let db = Database::new_in_memory().unwrap();
        db.set_secret("baidu_bduss", "super-secret-bduss-value")
            .unwrap();
        assert!(db.has_secret("baidu_bduss").unwrap());
        assert_eq!(
            db.get_secret("baidu_bduss").unwrap().as_deref(),
            Some("super-secret-bduss-value")
        );

        let raw: String = db
            .lock()
            .unwrap()
            .query_row(
                "SELECT value_enc FROM kv_secrets WHERE key = 'baidu_bduss'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(!raw.contains("super-secret-bduss-value"));
        assert!(!raw.starts_with("plain:v1:"));

        db.delete_secret("baidu_bduss").unwrap();
        assert!(!db.has_secret("baidu_bduss").unwrap());
    }

    #[test]
    fn paged_albums_and_tracks_support_filtering_and_exact_totals() {
        let db = Database::new_in_memory().unwrap();
        let now = Utc::now().timestamp();

        let alb_flac = LocalAlbum {
            id: "alb-1".to_string(),
            title: "Kind of Blue".to_string(),
            artist: "Miles Davis".to_string(),
            format_badge: "FLAC 24bit/192kHz".to_string(),
            sample_rate: 192_000,
            bit_depth: 24,
            cover_path: Some("/storage/emulated/0/Music/KOB/cover.jpg".to_string()),
            cover_updated_at: now,
            folder_path: "/storage/emulated/0/Music/KOB".to_string(),
            track_count: 3,
            total_duration_secs: 900.0,
            is_favorite: true,
            added_at: now + 10,
        };
        let alb_dsd = LocalAlbum {
            id: "alb-2".to_string(),
            title: "Midnight Sugar".to_string(),
            artist: "Tsuyoshi Yamamoto".to_string(),
            format_badge: "DSD64".to_string(),
            sample_rate: 2_822_400,
            bit_depth: 1,
            cover_path: None,
            cover_updated_at: 0,
            folder_path: "/storage/ABCD-1234/Music/MidnightSugar".to_string(),
            track_count: 2,
            total_duration_secs: 600.0,
            is_favorite: false,
            added_at: now,
        };
        db.upsert_local_album(&alb_flac).unwrap();
        db.upsert_local_album(&alb_dsd).unwrap();

        let flac_tracks: Vec<LocalTrack> = (1..=3)
            .map(|n| LocalTrack {
                id: format!("tr-f-{n}"),
                album_id: "alb-1".to_string(),
                disc_no: 1,
                track_no: n,
                title: format!("Jazz Track {n}"),
                artist: "Miles Davis".to_string(),
                file_path: format!("/storage/emulated/0/Music/KOB/0{n}.flac"),
                cue_path: None,
                start_secs: 0.0,
                end_secs: None,
                duration_secs: 300.0,
                format: "FLAC".to_string(),
                sample_rate: 192_000,
                bit_depth: 24,
                channels: 2,
                bitrate_kbps: 4800,
                is_favorite: false,
                cover_path: None,
            })
            .collect();
        let dsd_tracks: Vec<LocalTrack> = (1..=2)
            .map(|n| LocalTrack {
                id: format!("tr-d-{n}"),
                album_id: "alb-2".to_string(),
                disc_no: 1,
                track_no: n,
                title: format!("Piano Track {n}"),
                artist: "Tsuyoshi Yamamoto".to_string(),
                file_path: format!("/storage/ABCD-1234/Music/MidnightSugar/0{n}.dsf"),
                cue_path: None,
                start_secs: 0.0,
                end_secs: None,
                duration_secs: 300.0,
                format: "DSF".to_string(),
                sample_rate: 2_822_400,
                bit_depth: 1,
                channels: 2,
                bitrate_kbps: 5644,
                is_favorite: false,
                cover_path: None,
            })
            .collect();
        db.replace_album_tracks("alb-1", &flac_tracks).unwrap();
        db.replace_album_tracks("alb-2", &dsd_tracks).unwrap();

        let (page1, total_all) = db.list_tracks_paged(None, None, 0, 2).unwrap();
        assert_eq!(total_all, 5);
        assert_eq!(page1.len(), 2);
        assert_eq!(page1[0].id, "tr-f-1");
        assert_eq!(page1[1].id, "tr-f-2");

        let (page2, total_all_2) = db.list_tracks_paged(None, None, 2, 2).unwrap();
        assert_eq!(total_all_2, 5);
        assert_eq!(page2.len(), 2);
        assert_eq!(page2[0].id, "tr-f-3");
        assert_eq!(page2[1].id, "tr-d-1");

        let (dsd_only, dsd_total) = db.list_tracks_paged(None, Some("DSD"), 0, 10).unwrap();
        assert_eq!(dsd_total, 2);
        assert_eq!(dsd_only.len(), 2);

        let (alb_page, alb_total) = db
            .list_albums_paged(None, Some("yamamoto"), false, 0, 10)
            .unwrap();
        assert_eq!(alb_total, 1);
        assert_eq!(alb_page[0].id, "alb-2");

        let (fav_albums, fav_total) = db.list_albums_paged(None, None, true, 0, 10).unwrap();
        assert_eq!(fav_total, 1);
        assert_eq!(fav_albums[0].id, "alb-1");

        // Play stats
        db.record_album_play("alb-1").unwrap();
        db.record_album_play("alb-1").unwrap();
        let stats = db.list_album_play_stats().unwrap();
        assert_eq!(stats.len(), 1);
        assert_eq!(stats[0].album_id, "alb-1");
        assert_eq!(stats[0].play_count, 2);
    }

    #[test]
    fn settings_tasks_playlists_and_site_cache_crud() {
        let db = Database::new_in_memory().unwrap();
        let now = Utc::now().timestamp();

        let mut settings = db.get_settings().unwrap();
        assert_eq!(settings.ram_preload_max_mb, 64);
        assert_eq!(settings.dsd_output_mode, "dop");
        settings.ram_preload_max_mb = 128;
        settings.pure_black_theme = true;
        db.save_settings(&settings).unwrap();
        let reloaded = db.get_settings().unwrap();
        assert_eq!(reloaded.ram_preload_max_mb, 128);
        assert!(reloaded.pure_black_theme);

        let task = DownloadTask {
            id: "task-1".to_string(),
            album_id: "alb-online".to_string(),
            album_title: "Blue Train".to_string(),
            artist: "John Coltrane".to_string(),
            cover_url: "https://example.com/blue.jpg".to_string(),
            format_badge: "FLAC 24bit/192kHz".to_string(),
            share_url: "https://pan.baidu.com/s/1abc".to_string(),
            share_pwd: Some("abcd".to_string()),
            unzip_password: Some("secret-pwd".to_string()),
            target_dir: "/storage/ABCD-1234/Music".to_string(),
            output_dir: None,
            stage: TaskStage::Queued,
            progress: 0.0,
            speed_bytes_per_sec: 0,
            downloaded_bytes: 0,
            total_bytes: 1024,
            eta_seconds: None,
            message: "Queued".to_string(),
            error_detail: None,
            cloud_temp_path: None,
            local_archive_paths: vec![],
            selected_fs_ids: Some(vec![101, 102]),
            selected_track_names: Some(vec!["Blue Train".to_string()]),
            sync_to_dap: false,
            dap_synced: false,
            imported_album_ids: Vec::new(),
            created_at: now,
            updated_at: now,
        };
        db.upsert_task(&task).unwrap();
        let loaded = db.get_task("task-1").unwrap().unwrap();
        assert_eq!(loaded.share_pwd.as_deref(), Some("abcd"));
        assert_eq!(loaded.unzip_password.as_deref(), Some("secret-pwd"));

        db.set_site_cache("catalog:home", r#"{"ok":true}"#, now, None)
            .unwrap();
        let (json, ts, _) = db.get_site_cache("catalog:home").unwrap().unwrap();
        assert_eq!(json, r#"{"ok":true}"#);
        assert_eq!(ts, now);

        let pl = db.create_playlist("夜间试音").unwrap();
        db.rename_playlist(&pl.id, "深夜试音").unwrap();
        assert_eq!(db.list_playlists().unwrap()[0].name, "深夜试音");
    }

    #[test]
    fn batch_track_resolution_chunks_500_and_preserves_exact_order_and_duplicates() {
        let db = Database::new_in_memory().unwrap();
        let now = Utc::now().timestamp();

        let album = LocalAlbum {
            id: "alb-big".to_string(),
            title: "Box Set 1205".to_string(),
            artist: "Glenn Gould".to_string(),
            format_badge: "FLAC 24bit/96kHz".to_string(),
            sample_rate: 96_000,
            bit_depth: 24,
            cover_path: Some("/storage/external_sd/Music/Gould/cover.jpg".to_string()),
            cover_updated_at: now,
            folder_path: "/storage/external_sd/Music/Gould".to_string(),
            track_count: 1205,
            total_duration_secs: 72_300.0,
            is_favorite: false,
            added_at: now,
        };
        db.upsert_local_album(&album).unwrap();

        let tracks: Vec<LocalTrack> = (1..=1205u32)
            .map(|n| LocalTrack {
                id: format!("trk-{n:04}"),
                album_id: "alb-big".to_string(),
                disc_no: 1 + (n - 1) / 100,
                track_no: 1 + (n - 1) % 100,
                title: format!("Variation {n:04}"),
                artist: "Glenn Gould".to_string(),
                file_path: format!("/storage/external_sd/Music/Gould/{n:04}.flac"),
                cue_path: None,
                start_secs: 0.0,
                end_secs: None,
                duration_secs: 60.0,
                format: "FLAC".to_string(),
                sample_rate: 96_000,
                bit_depth: 24,
                channels: 2,
                bitrate_kbps: 2800,
                is_favorite: false,
                cover_path: None,
            })
            .collect();
        db.replace_album_tracks("alb-big", &tracks).unwrap();

        // Request > 1,000 IDs (3 SQLite chunks of 500 + 500 + 205) in reverse order + duplicates + missing ID
        let mut requested_ids: Vec<String> = (1..=1205u32)
            .rev()
            .map(|n| format!("trk-{n:04}"))
            .collect();
        requested_ids.insert(3, "missing-ghost-id".to_string());
        requested_ids.push("trk-1205".to_string()); // duplicate at tail

        let resolved = db.get_local_tracks_by_ids_ordered(&requested_ids).unwrap();
        assert_eq!(resolved.len(), 1206);
        assert_eq!(resolved[0].id, "trk-1205");
        assert_eq!(resolved[1].id, "trk-1204");
        assert_eq!(resolved[2].id, "trk-1203");
        assert_eq!(resolved[3].id, "trk-1202");
        assert_eq!(resolved[1204].id, "trk-0001");
        assert_eq!(resolved[1205].id, "trk-1205");
        assert_eq!(
            resolved[0].cover_path.as_deref(),
            Some("/storage/external_sd/Music/Gould/cover.jpg")
        );
    }

    #[test]
    fn tracks_default_alpha_sort_multisort_queue_filter_and_alpha_buckets() {
        let db = Database::new_in_memory().unwrap();
        let now = Utc::now().timestamp();

        // Intentionally assign MD5-like album IDs in opposite alphabetical order (`zz` vs `00`)
        let alb_z_id = LocalAlbum {
            id: "zz99-md5-album".to_string(),
            title: "Alpha Master".to_string(),
            artist: "Bill Evans".to_string(),
            format_badge: "FLAC 24bit/192kHz".to_string(),
            sample_rate: 192_000,
            bit_depth: 24,
            cover_path: None,
            cover_updated_at: 0,
            folder_path: "/storage/external_sd/Music/AlphaMaster".to_string(),
            track_count: 2,
            total_duration_secs: 400.0,
            is_favorite: false,
            added_at: now + 100, // newer album
        };
        let alb_0_id = LocalAlbum {
            id: "0011-md5-album".to_string(),
            title: "Zebra Sessions".to_string(),
            artist: "Aaron Neville".to_string(),
            format_badge: "DSD128".to_string(),
            sample_rate: 5_644_800,
            bit_depth: 1,
            cover_path: None,
            cover_updated_at: 0,
            folder_path: "/storage/external_sd/Music/ZebraSessions".to_string(),
            track_count: 3,
            total_duration_secs: 600.0,
            is_favorite: false,
            added_at: now, // older album
        };
        db.upsert_local_album(&alb_z_id).unwrap();
        db.upsert_local_album(&alb_0_id).unwrap();

        db.replace_album_tracks(
            "zz99-md5-album",
            &[
                LocalTrack {
                    id: "t-autumn".to_string(),
                    album_id: "zz99-md5-album".to_string(),
                    disc_no: 1,
                    track_no: 1,
                    title: "Autumn Leaves".to_string(),
                    artist: "Bill Evans".to_string(),
                    file_path: "/storage/external_sd/Music/AlphaMaster/01.flac".to_string(),
                    cue_path: None,
                    start_secs: 0.0,
                    end_secs: None,
                    duration_secs: 200.0,
                    format: "FLAC".to_string(),
                    sample_rate: 192_000,
                    bit_depth: 24,
                    channels: 2,
                    bitrate_kbps: 4600,
                    is_favorite: false,
                    cover_path: None,
                },
                LocalTrack {
                    id: "t-cn-zhou".to_string(),
                    album_id: "zz99-md5-album".to_string(),
                    disc_no: 1,
                    track_no: 2,
                    title: "周杰伦晴天".to_string(),
                    artist: "Jay Chou".to_string(),
                    file_path: "/storage/external_sd/Music/AlphaMaster/02.flac".to_string(),
                    cue_path: None,
                    start_secs: 0.0,
                    end_secs: None,
                    duration_secs: 200.0,
                    format: "FLAC".to_string(),
                    sample_rate: 44_100,
                    bit_depth: 16,
                    channels: 2,
                    bitrate_kbps: 900,
                    is_favorite: false,
                    cover_path: None,
                },
            ],
        )
        .unwrap();

        db.replace_album_tracks(
            "0011-md5-album",
            &[
                LocalTrack {
                    id: "t-num".to_string(),
                    album_id: "0011-md5-album".to_string(),
                    disc_no: 1,
                    track_no: 1,
                    title: "1984 Overture".to_string(),
                    artist: "Aaron Neville".to_string(),
                    file_path: "/storage/external_sd/Music/ZebraSessions/01.dsf".to_string(),
                    cue_path: None,
                    start_secs: 0.0,
                    end_secs: None,
                    duration_secs: 200.0,
                    format: "DSF".to_string(),
                    sample_rate: 5_644_800,
                    bit_depth: 1,
                    channels: 2,
                    bitrate_kbps: 11289,
                    is_favorite: false,
                    cover_path: None,
                },
                LocalTrack {
                    id: "t-waltz".to_string(),
                    album_id: "0011-md5-album".to_string(),
                    disc_no: 1,
                    track_no: 2,
                    title: "Waltz for Debby".to_string(),
                    artist: "Aaron Neville".to_string(),
                    file_path: "/storage/external_sd/Music/ZebraSessions/02.dsf".to_string(),
                    cue_path: None,
                    start_secs: 0.0,
                    end_secs: None,
                    duration_secs: 200.0,
                    format: "DSF".to_string(),
                    sample_rate: 5_644_800,
                    bit_depth: 1,
                    channels: 2,
                    bitrate_kbps: 11289,
                    is_favorite: false,
                    cover_path: None,
                },
                LocalTrack {
                    id: "t-cn-dan".to_string(),
                    album_id: "0011-md5-album".to_string(),
                    disc_no: 1,
                    track_no: 3,
                    title: "单依纯独白".to_string(),
                    artist: "Shan Yichun".to_string(),
                    file_path: "/storage/external_sd/Music/ZebraSessions/03.flac".to_string(),
                    cue_path: None,
                    start_secs: 0.0,
                    end_secs: None,
                    duration_secs: 200.0,
                    format: "FLAC".to_string(),
                    sample_rate: 96_000,
                    bit_depth: 24,
                    channels: 2,
                    bitrate_kbps: 2800,
                    is_favorite: false,
                    cover_path: None,
                },
            ],
        )
        .unwrap();

        // 1. Default `list_tracks_paged` sorts by Pinyin title (`1984`, `Autumn`, `单依纯独白` [D], `Waltz`, `周杰伦晴天` [Z]), NOT UTF-8 or MD5 `album_id`!
        let (alpha_items, total) = db.list_tracks_paged(None, None, 0, 20).unwrap();
        assert_eq!(total, 5);
        assert_eq!(alpha_items[0].id, "t-num");
        assert_eq!(alpha_items[1].id, "t-autumn");
        assert_eq!(alpha_items[2].id, "t-cn-dan");
        assert_eq!(alpha_items[3].id, "t-waltz");
        assert_eq!(alpha_items[4].id, "t-cn-zhou");

        // 2. Multi-sort modes: recent, spec, artist
        let recent = db
            .list_tracks_paged_sorted(None, None, Some("recent"), 0, 20)
            .unwrap();
        assert_eq!(recent.items[0].album_id, "zz99-md5-album");
        assert_eq!(recent.items[1].album_id, "zz99-md5-album");
        assert_eq!(recent.items[2].album_id, "0011-md5-album");

        let spec = db
            .list_tracks_paged_sorted(None, None, Some("spec"), 0, 20)
            .unwrap();
        assert_eq!(spec.items[0].sample_rate, 5_644_800);
        assert_eq!(spec.items[1].sample_rate, 5_644_800);
        assert_eq!(spec.items[2].sample_rate, 192_000);
        assert_eq!(spec.items[3].sample_rate, 96_000);
        assert_eq!(spec.items[4].sample_rate, 44_100);

        let by_artist = db
            .list_tracks_paged_sorted(None, None, Some("artist"), 0, 20)
            .unwrap();
        assert_eq!(by_artist.items[0].artist, "Aaron Neville");

        // 3. Server-side queue builder matches `list_tracks_paged_sorted` 1:1
        let queue_spec = db
            .list_filtered_tracks_for_queue(None, Some("FLAC"), Some("spec"))
            .unwrap();
        assert_eq!(queue_spec.len(), 3);
        assert_eq!(queue_spec[0].id, "t-autumn");
        assert_eq!(queue_spec[1].id, "t-cn-dan");
        assert_eq!(queue_spec[2].id, "t-cn-zhou");

        // 4. Alpha buckets map exact 0-based SQLite GROUP BY offsets (`#`:0, `A`:1, `S`:2 [单依纯 -> Shan], `W`:3, `Z`:4)
        let buckets = db.compute_track_alpha_buckets(None, None).unwrap();
        let b_map: HashMap<String, u32> = buckets
            .into_iter()
            .map(|b| (b.bucket, b.offset_index))
            .collect();
        assert_eq!(b_map.get("#"), Some(&0));
        assert_eq!(b_map.get("A"), Some(&1));
        assert_eq!(b_map.get("S"), Some(&2));
        assert_eq!(b_map.get("W"), Some(&3));
        assert_eq!(b_map.get("Z"), Some(&4));
    }

    #[test]
    fn folder_scoped_probe_cache_escapes_wildcards_and_isolates_siblings() {
        let db = Database::new_in_memory().unwrap();
        db.upsert_local_probe_cache_batch(&[
            (
                "/storage/external_sd/Music/Miles_100% [DSD]/01.dsf".to_string(),
                10_000,
                1700000001,
                r#"{"format":"DSD64"}"#.to_string(),
            ),
            (
                "/storage/external_sd/Music/Miles_100% [DSD]/CD1/02.dsf".to_string(),
                20_000,
                1700000002,
                r#"{"format":"DSD64"}"#.to_string(),
            ),
            // Sibling folders that would match if `%` / `_` were unescaped or `/` boundary omitted:
            (
                "/storage/external_sd/Music/Miles_100% [DSD] Deluxe/01.dsf".to_string(),
                30_000,
                1700000003,
                r#"{"format":"DSD128"}"#.to_string(),
            ),
            (
                "/storage/external_sd/Music/MilesX100999 [DSD]/01.dsf".to_string(),
                40_000,
                1700000004,
                r#"{"format":"FLAC"}"#.to_string(),
            ),
        ])
        .unwrap();

        let scoped = db
            .load_local_probe_cache_for_prefix("/storage/external_sd/Music/Miles_100% [DSD]/")
            .unwrap();
        assert_eq!(scoped.len(), 2);
        let p1 = scoped
            .get("/storage/external_sd/Music/Miles_100% [DSD]/01.dsf")
            .unwrap();
        assert_eq!(p1.size_bytes, 10_000);
        assert_eq!(p1.modified_at, 1700000001);
        assert!(scoped.contains_key("/storage/external_sd/Music/Miles_100% [DSD]/CD1/02.dsf"));
    }

    #[test]
    fn delete_cleanup_batch_delta_track_meta_update_tree_rebase_and_playlist_batch() {
        let db = Database::new_in_memory().unwrap();
        let now = Utc::now().timestamp();

        let alb1 = LocalAlbum {
            id: "alb-cd1".to_string(),
            title: "雾之恋".to_string(),
            artist: "谭咏麟".to_string(),
            format_badge: "FLAC 16bit/44.1kHz".to_string(),
            sample_rate: 44_100,
            bit_depth: 16,
            cover_path: Some("/storage/external_sd/CD1/Alan/cover.jpg".to_string()),
            cover_updated_at: now,
            folder_path: "/storage/external_sd/CD1/Alan".to_string(),
            track_count: 3,
            total_duration_secs: 750.0,
            is_favorite: false,
            added_at: now,
        };
        let alb_sibling = LocalAlbum {
            id: "alb-cd10".to_string(),
            title: "Sibling CD10".to_string(),
            artist: "Other".to_string(),
            format_badge: "FLAC 16bit/44.1kHz".to_string(),
            sample_rate: 44_100,
            bit_depth: 16,
            cover_path: Some("/data/user/0/net.cnhifi.hiresdap/cache/covers/alb-cd10.jpg".to_string()),
            cover_updated_at: now,
            folder_path: "/storage/external_sd/CD10/Other".to_string(),
            track_count: 1,
            total_duration_secs: 200.0,
            is_favorite: false,
            added_at: now,
        };
        db.upsert_local_album(&alb1).unwrap();
        db.upsert_local_album(&alb_sibling).unwrap();

        db.replace_album_tracks(
            "alb-cd1",
            &[
                LocalTrack {
                    id: "alan-1".to_string(),
                    album_id: "alb-cd1".to_string(),
                    disc_no: 1,
                    track_no: 1,
                    title: "傲骨".to_string(),
                    artist: "谭咏麟".to_string(),
                    file_path: "/storage/external_sd/CD1/Alan/01.flac".to_string(),
                    cue_path: Some("/storage/external_sd/CD1/Alan/disc.cue".to_string()),
                    start_secs: 0.0,
                    end_secs: Some(250.0),
                    duration_secs: 250.0,
                    format: "FLAC".to_string(),
                    sample_rate: 44_100,
                    bit_depth: 16,
                    channels: 2,
                    bitrate_kbps: 900,
                    is_favorite: false,
                    cover_path: Some("/storage/external_sd/CD1/Alan/cover.jpg".to_string()),
                },
                LocalTrack {
                    id: "alan-2".to_string(),
                    album_id: "alb-cd1".to_string(),
                    disc_no: 1,
                    track_no: 2,
                    title: "爱的替身".to_string(),
                    artist: "谭咏麟".to_string(),
                    file_path: "/storage/external_sd/CD1/Alan/02.flac".to_string(),
                    cue_path: None,
                    start_secs: 0.0,
                    end_secs: None,
                    duration_secs: 250.0,
                    format: "FLAC".to_string(),
                    sample_rate: 44_100,
                    bit_depth: 16,
                    channels: 2,
                    bitrate_kbps: 900,
                    is_favorite: false,
                    cover_path: Some("/storage/external_sd/CD1/Alan/cover.jpg".to_string()),
                },
                LocalTrack {
                    id: "alan-3".to_string(),
                    album_id: "alb-cd1".to_string(),
                    disc_no: 1,
                    track_no: 3,
                    title: "雾之恋".to_string(),
                    artist: "谭咏麟".to_string(),
                    file_path: "/storage/external_sd/CD1/Alan/03.flac".to_string(),
                    cue_path: Some("sacd://track/3".to_string()),
                    start_secs: 0.0,
                    end_secs: None,
                    duration_secs: 250.0,
                    format: "FLAC".to_string(),
                    sample_rate: 44_100,
                    bit_depth: 16,
                    channels: 2,
                    bitrate_kbps: 900,
                    is_favorite: false,
                    cover_path: Some("/storage/external_sd/CD1/Alan/cover.jpg".to_string()),
                },
            ],
        )
        .unwrap();

        db.replace_album_tracks(
            "alb-cd10",
            &[LocalTrack {
                id: "other-1".to_string(),
                album_id: "alb-cd10".to_string(),
                disc_no: 1,
                track_no: 1,
                title: "Untouched Track".to_string(),
                artist: "Other".to_string(),
                file_path: "/storage/external_sd/CD10/Other/01.flac".to_string(),
                cue_path: None,
                start_secs: 0.0,
                end_secs: None,
                duration_secs: 200.0,
                format: "FLAC".to_string(),
                sample_rate: 44_100,
                bit_depth: 16,
                channels: 2,
                bitrate_kbps: 900,
                is_favorite: false,
                cover_path: None,
            }],
        )
        .unwrap();

        db.upsert_local_probe_cache_batch(&[
            (
                "/storage/external_sd/CD1/Alan/01.flac".to_string(),
                111,
                now,
                "{}".to_string(),
            ),
            (
                "/storage/external_sd/CD1/Alan/02.flac".to_string(),
                222,
                now,
                "{}".to_string(),
            ),
            (
                "/storage/external_sd/CD1/Alan/03.flac".to_string(),
                333,
                now,
                "{}".to_string(),
            ),
            (
                "/storage/external_sd/CD10/Other/01.flac".to_string(),
                444,
                now,
                "{}".to_string(),
            ),
        ])
        .unwrap();

        // 1. O(1) directory tree rebase updates albums, tracks (file/cue/cover), and probe cache atomically
        let rebased_rows = db
            .rebase_directory_tree_paths("/storage/external_sd/CD1", "/storage/emulated/0/Lossless")
            .unwrap();
        assert!(rebased_rows >= 7);

        let moved_alb = db.get_local_album("alb-cd1").unwrap().unwrap();
        assert_eq!(moved_alb.folder_path, "/storage/emulated/0/Lossless/Alan");
        assert_eq!(
            moved_alb.cover_path.as_deref(),
            Some("/storage/emulated/0/Lossless/Alan/cover.jpg")
        );

        let moved_t1 = db.get_local_track("alan-1").unwrap().unwrap();
        assert_eq!(moved_t1.file_path, "/storage/emulated/0/Lossless/Alan/01.flac");
        assert_eq!(
            moved_t1.cue_path.as_deref(),
            Some("/storage/emulated/0/Lossless/Alan/disc.cue")
        );
        assert_eq!(
            moved_t1.cover_path.as_deref(),
            Some("/storage/emulated/0/Lossless/Alan/cover.jpg")
        );

        let moved_t3 = db.get_local_track("alan-3").unwrap().unwrap();
        assert_eq!(moved_t3.cue_path.as_deref(), Some("sacd://track/3"));

        // Sibling `/storage/external_sd/CD10` MUST NOT be touched!
        let untouched_alb = db.get_local_album("alb-cd10").unwrap().unwrap();
        assert_eq!(untouched_alb.folder_path, "/storage/external_sd/CD10/Other");

        let cache_after_rebase = db.load_local_probe_cache_map().unwrap();
        assert!(cache_after_rebase.contains_key("/storage/emulated/0/Lossless/Alan/01.flac"));
        assert!(!cache_after_rebase.contains_key("/storage/external_sd/CD1/Alan/01.flac"));
        assert!(cache_after_rebase.contains_key("/storage/external_sd/CD10/Other/01.flac"));

        // 2. Single-track meta update + file rename + probe cache invalidation
        let edited = db
            .update_local_track_meta(
                "alan-2",
                "爱的替身 (24K Gold)",
                "谭咏麟 Alan Tam",
                2,
                5,
                Some("/storage/emulated/0/Lossless/Alan/05_愛的替身.flac"),
            )
            .unwrap();
        assert_eq!(edited.title, "爱的替身 (24K Gold)");
        assert_eq!(edited.artist, "谭咏麟 Alan Tam");
        assert_eq!(edited.disc_no, 2);
        assert_eq!(edited.track_no, 5);
        assert_eq!(
            edited.file_path,
            "/storage/emulated/0/Lossless/Alan/05_愛的替身.flac"
        );
        assert!(!db
            .load_local_probe_cache_map()
            .unwrap()
            .contains_key("/storage/emulated/0/Lossless/Alan/02.flac"));

        // 3. Batch playlist insertion in 1 transaction (skips duplicates & missing track IDs safely)
        let pl = db.create_playlist("港乐金曲").unwrap();
        let added_count = db
            .add_tracks_to_playlist_batch(
                &pl.id,
                &[
                    "alan-3".to_string(),
                    "alan-1".to_string(),
                    "alan-3".to_string(), // duplicate
                    "non-existent-id".to_string(), // skipped without FK error
                ],
            )
            .unwrap();
        assert_eq!(added_count, 2);
        let pl_tracks = db.get_playlist_tracks(&pl.id).unwrap();
        assert_eq!(pl_tracks.len(), 2);
        assert_eq!(pl_tracks[0].id, "alan-3");
        assert_eq!(pl_tracks[1].id, "alan-1");

        // 4. `delete_local_track` cleans matching probe cache row
        let del_res = db.delete_local_track("alan-1").unwrap();
        assert_eq!(del_res, Some(("alb-cd1".to_string(), false)));
        assert!(!db
            .load_local_probe_cache_map()
            .unwrap()
            .contains_key("/storage/emulated/0/Lossless/Alan/01.flac"));

        // 5. `delete_library_batch` produces atomic `DeletedLibraryDelta` & cleans remaining probe cache
        let delta = db
            .delete_library_batch(&["alan-2".to_string()], &["alb-cd10".to_string()])
            .unwrap();
        assert!(delta.removed_album_ids.contains(&"alb-cd10".to_string()));
        assert!(delta.removed_track_ids.contains(&"alan-2".to_string()));
        assert!(delta.removed_track_ids.contains(&"other-1".to_string()));
        assert_eq!(delta.updated_albums.len(), 1);
        assert_eq!(delta.updated_albums[0].id, "alb-cd1");
        assert_eq!(delta.updated_albums[0].track_count, 1);
        assert!(!db
            .load_local_probe_cache_map()
            .unwrap()
            .contains_key("/storage/external_sd/CD10/Other/01.flac"));

        // 6. `delete_local_album` cleans remaining album probe cache entries
        db.delete_local_album("alb-cd1").unwrap();
        assert!(db.load_local_probe_cache_map().unwrap().is_empty());
    }

    #[test]
    fn schema_v3_migration_drops_folder_unique_preserves_rows_and_scales_queries() {
        let tmp = tempfile::tempdir().unwrap();
        let db_path = tmp.path().join("hires_dap.db");

        // Seed a legacy v2 database WITH `folder_path TEXT NOT NULL UNIQUE` and existing rows
        {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute_batch(
                r#"
                CREATE TABLE local_albums (
                    id TEXT PRIMARY KEY,
                    title TEXT NOT NULL,
                    artist TEXT NOT NULL,
                    format_badge TEXT NOT NULL,
                    sample_rate INTEGER NOT NULL DEFAULT 0,
                    bit_depth INTEGER NOT NULL DEFAULT 0,
                    cover_path TEXT,
                    cover_updated_at INTEGER NOT NULL DEFAULT 0,
                    folder_path TEXT NOT NULL UNIQUE,
                    track_count INTEGER NOT NULL DEFAULT 0,
                    total_duration_secs REAL NOT NULL DEFAULT 0.0,
                    is_favorite INTEGER NOT NULL DEFAULT 0,
                    added_at INTEGER NOT NULL
                );
                CREATE TABLE local_tracks (
                    id TEXT PRIMARY KEY,
                    album_id TEXT NOT NULL REFERENCES local_albums(id) ON DELETE CASCADE,
                    disc_no INTEGER NOT NULL DEFAULT 1,
                    track_no INTEGER NOT NULL DEFAULT 1,
                    title TEXT NOT NULL,
                    artist TEXT NOT NULL,
                    file_path TEXT NOT NULL,
                    cue_path TEXT,
                    start_secs REAL NOT NULL DEFAULT 0.0,
                    end_secs REAL,
                    duration_secs REAL NOT NULL DEFAULT 0.0,
                    format TEXT NOT NULL DEFAULT '',
                    sample_rate INTEGER NOT NULL DEFAULT 0,
                    bit_depth INTEGER NOT NULL DEFAULT 0,
                    channels INTEGER NOT NULL DEFAULT 2,
                    bitrate_kbps INTEGER NOT NULL DEFAULT 0,
                    is_favorite INTEGER NOT NULL DEFAULT 0,
                    cover_path TEXT
                );
                INSERT INTO local_albums VALUES (
                    'legacy-1', '王菲 阿菲正传', '王菲', 'AIFF 24bit/96kHz',
                    96000, 24, NULL, 0, '/storage/SD/Faye', 1, 240.0, 1, 1700000000
                );
                INSERT INTO local_tracks VALUES (
                    'legacy-t1', 'legacy-1', 1, 1, '天空', '王菲',
                    '/storage/SD/Faye/01.aiff', NULL, 0.0, NULL, 240.0,
                    'AIFF', 96000, 24, 2, 4608, 1, NULL
                );
                "#,
            )
            .unwrap();
        }

        // Open twice to confirm idempotency
        let db = Database::open(&db_path).unwrap();
        drop(db);
        let db = Database::open(&db_path).unwrap();

        // Existing row preserved + v3 columns backfilled
        let brief = db.get_album_brief("legacy-1").unwrap().unwrap();
        assert_eq!(brief.title, "王菲 阿菲正传");
        assert_eq!(brief.res_tier, "hires");
        assert_eq!(brief.container, "wav_aiff");
        assert_eq!(brief.title_alpha_bucket, "W");
        assert!(db.get_local_track("legacy-t1").unwrap().is_some());

        // Standalone `/SACD/*.iso` albums sharing identical `folder_path` coexist cleanly!
        let iso1 = LocalAlbum {
            id: "sacd-1".to_string(),
            title: "Pink Floyd DSOTM".to_string(),
            artist: "Pink Floyd".to_string(),
            format_badge: "SACD DST".to_string(),
            sample_rate: 2_822_400,
            bit_depth: 1,
            cover_path: None,
            cover_updated_at: 0,
            folder_path: "/storage/SD/SACD".to_string(),
            track_count: 10,
            total_duration_secs: 2580.0,
            is_favorite: false,
            added_at: 1700000100,
        };
        let iso2 = LocalAlbum {
            id: "sacd-2".to_string(),
            title: "Miles Davis Kind of Blue".to_string(),
            artist: "Miles Davis".to_string(),
            format_badge: "SACD ISO".to_string(),
            sample_rate: 2_822_400,
            bit_depth: 1,
            cover_path: None,
            cover_updated_at: 0,
            folder_path: "/storage/SD/SACD".to_string(),
            track_count: 5,
            total_duration_secs: 2700.0,
            is_favorite: false,
            added_at: 1700000200,
        };
        db.upsert_local_album_v3(
            &iso1,
            &AlbumV3Meta {
                album_artist: "Pink Floyd",
                edition: "SACD",
                release_year: Some(2003),
                disc_count: 1,
                source_type: "sacd_iso",
                work_key: "pinkfloyd_dsotm",
                res_tier: "sacd_iso",
                container: "sacd_dst",
                scan_generation: 2,
                ..Default::default()
            },
        )
        .unwrap();
        db.upsert_local_album_v3(
            &iso2,
            &AlbumV3Meta {
                album_artist: "Miles Davis",
                edition: "Mobile Fidelity",
                release_year: Some(2015),
                disc_count: 1,
                source_type: "sacd_iso",
                work_key: "miles_kob",
                res_tier: "sacd_iso",
                container: "sacd_dst",
                scan_generation: 2,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(db.list_local_albums_by_folder("/storage/SD/SACD").unwrap().len(), 2);

        // Dual-layer Spec Matrix checks: SACD DST inside DSD; AIFF inside WAV/AIFF
        let (dsd_albs, dsd_cnt) = db
            .list_albums_paged_v3(None, None, Some("DSD"), None, false, Some("spec_desc"), 0, 20)
            .unwrap();
        assert_eq!(dsd_cnt, 2);
        assert_eq!(dsd_albs.len(), 2);

        let (wav_albs, wav_cnt) = db
            .list_albums_paged_v3(None, Some("wav_aiff"), None, None, false, Some("title"), 0, 20)
            .unwrap();
        assert_eq!(wav_cnt, 1);
        assert_eq!(wav_albs[0].id, "legacy-1");

        // Play history, waveform cache, scan_dir_cache, artists, prune
        db.record_track_play_event(
            "legacy-t1",
            "/storage/SD/Faye/01.aiff",
            None,
            "天空",
            "王菲",
            "王菲 阿菲正传",
            96_000,
            24,
            "AIFF",
            240.0,
            false,
        )
        .unwrap();
        assert_eq!(db.list_play_history(0, 10).unwrap().len(), 1);
        assert_eq!(db.list_most_played_tracks(0, 10).unwrap()[0].play_count, 1);

        let wf = WaveformCacheRow {
            cache_key: "wf-1".to_string(),
            file_path: "/storage/SD/Faye/01.aiff".to_string(),
            cue_path: None,
            start_secs: 0.0,
            end_secs: None,
            mtime_secs: 1700000000,
            size_bytes: 123456,
            bars_json: "[0.2,0.5]".to_string(),
            updated_at: 1700000300,
        };
        db.put_waveform_cache(&wf).unwrap();
        assert_eq!(db.get_waveform_cache("wf-1").unwrap().unwrap().bars_json, "[0.2,0.5]");

        let sc = ScanDirCacheRow {
            dir_path: "/storage/SD/SACD".to_string(),
            dir_mtime_secs: 1700000200,
            dir_mtime_nanos: 123,
            file_count: 2,
            total_bytes: 8_000_000_000,
            last_scan_generation: 2,
            cached_sacd_json: Some("{}".to_string()),
        };
        db.put_scan_dir_cache(&sc).unwrap();
        assert_eq!(
            db.get_scan_dir_cache("/storage/SD/SACD").unwrap().unwrap().file_count,
            2
        );

        let artists = db.list_artists_summary("", "artist", 0, 20).unwrap();
        assert_eq!(artists.len(), 3);
        assert_eq!(db.list_artist_albums("Pink Floyd", 0, 10).unwrap().len(), 1);

        let pruned = db.prune_albums_before_generation(2, None).unwrap();
        assert_eq!(pruned, 1);
        assert!(db.get_album_brief("legacy-1").unwrap().is_none());
        assert!(db.get_album_brief("sacd-1").unwrap().is_some());
    }

    #[test]
    fn v4_enriched_albums_artists_total_queue_v3_digests_and_cover_update() {
        let db = Database::new_in_memory().unwrap();
        let now = Utc::now().timestamp();

        let alb_box = LocalAlbum {
            id: "alb-box".to_string(),
            title: "阿菲正传".to_string(),
            artist: "王菲".to_string(),
            format_badge: "WAV 16bit/44.1kHz".to_string(),
            sample_rate: 44_100,
            bit_depth: 16,
            cover_path: Some("audio-cover://%2Fstorage%2FSD%2FFaye%2F01.wav".to_string()),
            cover_updated_at: now,
            folder_path: "/storage/SD/Faye".to_string(),
            track_count: 2,
            total_duration_secs: 480.0,
            is_favorite: true,
            added_at: now + 10,
        };
        let alb_dsd = LocalAlbum {
            id: "alb-dsd".to_string(),
            title: "Kind of Blue".to_string(),
            artist: "Miles Davis".to_string(),
            format_badge: "DSD128".to_string(),
            sample_rate: 5_644_800,
            bit_depth: 1,
            cover_path: None,
            cover_updated_at: 0,
            folder_path: "/storage/SD/Miles".to_string(),
            track_count: 1,
            total_duration_secs: 540.0,
            is_favorite: false,
            added_at: now + 20,
        };
        db.upsert_local_album_v3(
            &alb_box,
            &AlbumV3Meta {
                album_artist: "王菲",
                edition: "3CD Boxset",
                release_year: Some(2009),
                disc_count: 3,
                source_type: "folder",
                work_key: "faye_afzz",
                res_tier: "cd",
                container: "wav_aiff",
                scan_generation: 1,
                ..Default::default()
            },
        )
        .unwrap();
        db.upsert_local_album_v3(
            &alb_dsd,
            &AlbumV3Meta {
                album_artist: "Miles Davis",
                edition: "MoFi DSD128",
                release_year: Some(1959),
                disc_count: 1,
                source_type: "folder",
                work_key: "miles_kob",
                res_tier: "dsd128",
                container: "dsf_dff",
                scan_generation: 1,
                ..Default::default()
            },
        )
        .unwrap();

        db.replace_album_tracks_v3(
            "alb-box",
            &[
                LocalTrack {
                    id: "faye-1".to_string(),
                    album_id: "alb-box".to_string(),
                    disc_no: 1,
                    track_no: 1,
                    title: "容易受伤的女人".to_string(),
                    artist: "王菲".to_string(),
                    file_path: "/storage/SD/Faye/CD1/01.wav".to_string(),
                    cue_path: None,
                    start_secs: 0.0,
                    end_secs: None,
                    duration_secs: 240.0,
                    format: "WAV".to_string(),
                    sample_rate: 44_100,
                    bit_depth: 16,
                    channels: 2,
                    bitrate_kbps: 1411,
                    is_favorite: false,
                    cover_path: Some("audio-cover://%2Fstorage%2FSD%2FFaye%2F01.wav".to_string()),
                },
                LocalTrack {
                    id: "faye-2".to_string(),
                    album_id: "alb-box".to_string(),
                    disc_no: 2,
                    track_no: 1,
                    title: "天空".to_string(),
                    artist: "王菲".to_string(),
                    file_path: "/storage/SD/Faye/CD2/01.wav".to_string(),
                    cue_path: None,
                    start_secs: 0.0,
                    end_secs: None,
                    duration_secs: 240.0,
                    format: "WAV".to_string(),
                    sample_rate: 44_100,
                    bit_depth: 16,
                    channels: 2,
                    bitrate_kbps: 1411,
                    is_favorite: false,
                    cover_path: None,
                },
            ],
            "王菲",
        )
        .unwrap();
        db.replace_album_tracks_v3(
            "alb-dsd",
            &[LocalTrack {
                id: "miles-1".to_string(),
                album_id: "alb-dsd".to_string(),
                disc_no: 1,
                track_no: 1,
                title: "So What".to_string(),
                artist: "Miles Davis".to_string(),
                file_path: "/storage/SD/Miles/01.dsf".to_string(),
                cue_path: None,
                start_secs: 0.0,
                end_secs: None,
                duration_secs: 540.0,
                format: "DSF".to_string(),
                sample_rate: 5_644_800,
                bit_depth: 1,
                channels: 2,
                bitrate_kbps: 11289,
                is_favorite: false,
                cover_path: None,
            }],
            "Miles Davis",
        )
        .unwrap();

        // 1. Single-query enriched paged albums
        let (enriched, total) = db
            .list_albums_paged_v3_enriched(None, None, None, None, false, Some("added"), 0, 10)
            .unwrap();
        assert_eq!(total, 2);
        assert_eq!(enriched.len(), 2);
        assert_eq!(enriched[0].album.id, "alb-dsd");
        assert_eq!(enriched[0].edition, "MoFi DSD128");
        assert_eq!(enriched[0].res_tier, "dsd128");
        assert_eq!(enriched[1].album.id, "alb-box");
        assert_eq!(enriched[1].disc_count, 3);
        assert_eq!(enriched[1].release_year, Some(2009));
        assert_eq!(enriched[1].work_key, "faye_afzz");

        // 2. Single-query enriched artist albums
        let faye_albs = db.list_artist_albums_enriched("王菲").unwrap();
        assert_eq!(faye_albs.len(), 1);
        assert_eq!(faye_albs[0].disc_count, 3);
        assert_eq!(faye_albs[0].container, "wav_aiff");

        // 3. Paginated artists with exact SQL COUNT(DISTINCT ...)
        let (page1, artist_total) = db
            .list_artists_summary_paged_with_total(None, 0, 1)
            .unwrap();
        assert_eq!(artist_total, 2);
        assert_eq!(page1.len(), 1);
        assert_eq!(page1[0].artist, "Miles Davis");

        let (filtered_artists, filtered_total) = db
            .list_artists_summary_paged_with_total(Some("王菲"), 0, 10)
            .unwrap();
        assert_eq!(filtered_total, 1);
        assert_eq!(filtered_artists.len(), 1);
        assert_eq!(filtered_artists[0].artist, "王菲");

        // 4. Queue v3 mirrors res_tier & container predicates
        let dsd_queue = db
            .list_filtered_tracks_for_queue_v3(Some("dsd128"), Some("dsf_dff"), None, None, None)
            .unwrap();
        assert_eq!(dsd_queue.len(), 1);
        assert_eq!(dsd_queue[0].id, "miles-1");

        let wav_queue = db
            .list_filtered_tracks_for_queue_v3(Some("cd"), Some("wav_aiff"), None, None, None)
            .unwrap();
        assert_eq!(wav_queue.len(), 2);

        // 5. Owned album digests with spec_score ranking
        let digests = db.list_owned_album_digests().unwrap();
        assert_eq!(digests.len(), 2);
        let d_dsd = digests.iter().find(|d| d.album_id == "alb-dsd").unwrap();
        let d_cd = digests.iter().find(|d| d.album_id == "alb-box").unwrap();
        assert!(d_dsd.spec_score > d_cd.spec_score);
        assert_eq!(d_cd.spec_score, 44_100 * 10 + 16);

        // 6. Cover path update heals album & track cover_path
        db.update_album_cover_path("alb-box", Some("/storage/SD/Faye/cover.jpg"), now + 99)
            .unwrap();
        let healed_alb = db.get_local_album("alb-box").unwrap().unwrap();
        assert_eq!(
            healed_alb.cover_path.as_deref(),
            Some("/storage/SD/Faye/cover.jpg")
        );
        assert_eq!(healed_alb.cover_updated_at, now + 99);
        let healed_tr = db.get_local_track("faye-1").unwrap().unwrap();
        assert_eq!(
            healed_tr.cover_path.as_deref(),
            Some("/storage/SD/Faye/cover.jpg")
        );
    }

    #[test]
    fn v4_delete_cascade_cleans_side_tables_and_recomputes_specs_and_disc_count() {
        let db = Database::new_in_memory().unwrap();
        let now = Utc::now().timestamp();

        let alb = LocalAlbum {
            id: "alb-multi".to_string(),
            title: "Multi Disc Master".to_string(),
            artist: "Test Artist".to_string(),
            format_badge: "FLAC 24bit/192kHz".to_string(),
            sample_rate: 192_000,
            bit_depth: 24,
            cover_path: None,
            cover_updated_at: 0,
            folder_path: "/storage/SD/Multi".to_string(),
            track_count: 2,
            total_duration_secs: 500.0,
            is_favorite: false,
            added_at: now,
        };
        db.upsert_local_album_v3(
            &alb,
            &AlbumV3Meta {
                album_artist: "Test Artist",
                disc_count: 2,
                source_type: "folder",
                res_tier: "ultra",
                container: "flac",
                ..Default::default()
            },
        )
        .unwrap();
        db.replace_album_tracks_v3(
            "alb-multi",
            &[
                LocalTrack {
                    id: "md-1".to_string(),
                    album_id: "alb-multi".to_string(),
                    disc_no: 1,
                    track_no: 1,
                    title: "High Spec Disc 1".to_string(),
                    artist: "Test Artist".to_string(),
                    file_path: "/storage/SD/Multi/CD1/01.flac".to_string(),
                    cue_path: None,
                    start_secs: 0.0,
                    end_secs: None,
                    duration_secs: 300.0,
                    format: "FLAC".to_string(),
                    sample_rate: 192_000,
                    bit_depth: 24,
                    channels: 2,
                    bitrate_kbps: 4600,
                    is_favorite: false,
                    cover_path: None,
                },
                LocalTrack {
                    id: "md-2".to_string(),
                    album_id: "alb-multi".to_string(),
                    disc_no: 2,
                    track_no: 1,
                    title: "Red Book Disc 2".to_string(),
                    artist: "Test Artist".to_string(),
                    file_path: "/storage/SD/Multi/CD2/01.flac".to_string(),
                    cue_path: None,
                    start_secs: 0.0,
                    end_secs: None,
                    duration_secs: 200.0,
                    format: "FLAC".to_string(),
                    sample_rate: 44_100,
                    bit_depth: 16,
                    channels: 2,
                    bitrate_kbps: 900,
                    is_favorite: false,
                    cover_path: None,
                },
            ],
            "Test Artist",
        )
        .unwrap();

        // Populate side tables: scan_dir_cache (folder, disc parent, iso-dir), waveform_cache,
        // track_play_stats, play_history_log, album_play_stats, cover_fetch_attempts
        for dir in [
            "/storage/SD/Multi",
            "/storage/SD/Multi/CD1",
            "iso-dir|/storage/SD/Multi/CD1",
            "/storage/SD/Multi/CD2",
            "iso-dir|/storage/SD/Multi",
        ] {
            db.put_scan_dir_cache(&ScanDirCacheRow {
                dir_path: dir.to_string(),
                dir_mtime_secs: now,
                dir_mtime_nanos: 0,
                file_count: 1,
                total_bytes: 1000,
                last_scan_generation: 1,
                cached_sacd_json: None,
            })
            .unwrap();
        }
        db.put_waveform_cache(&WaveformCacheRow {
            cache_key: "wf-md-1".to_string(),
            file_path: "/storage/SD/Multi/CD1/01.flac".to_string(),
            cue_path: None,
            start_secs: 0.0,
            end_secs: None,
            mtime_secs: now,
            size_bytes: 1000,
            bars_json: "[0.5]".to_string(),
            updated_at: now,
        })
        .unwrap();
        db.put_waveform_cache(&WaveformCacheRow {
            cache_key: "wf-md-2".to_string(),
            file_path: "/storage/SD/Multi/CD2/01.flac".to_string(),
            cue_path: None,
            start_secs: 0.0,
            end_secs: None,
            mtime_secs: now,
            size_bytes: 1000,
            bars_json: "[0.4]".to_string(),
            updated_at: now,
        })
        .unwrap();
        db.record_track_play_event(
            "md-1",
            "/storage/SD/Multi/CD1/01.flac",
            None,
            "High Spec Disc 1",
            "Test Artist",
            "Multi Disc Master",
            192_000,
            24,
            "FLAC",
            120.0,
            false,
        )
        .unwrap();
        db.record_track_play_event(
            "md-2",
            "/storage/SD/Multi/CD2/01.flac",
            None,
            "Red Book Disc 2",
            "Test Artist",
            "Multi Disc Master",
            44_100,
            16,
            "FLAC",
            90.0,
            false,
        )
        .unwrap();
        db.record_album_play("alb-multi").unwrap();
        db.record_cover_fetch_attempt("alb-multi", "not_found", Some("itunes"))
            .unwrap();

        // Delete disc 1 track: surviving album must recompute sample_rate, bit_depth, disc_count!
        let res = db.delete_local_track("md-1").unwrap();
        assert_eq!(res, Some(("alb-multi".to_string(), false)));

        let brief = db.get_album_brief("alb-multi").unwrap().unwrap();
        assert_eq!(brief.track_count, 1);
        assert!((brief.total_duration_secs - 200.0).abs() < 1e-6);
        assert_eq!(brief.sample_rate, 44_100);
        assert_eq!(brief.bit_depth, 16);
        assert_eq!(brief.disc_count, 1);

        assert!(db.get_scan_dir_cache("/storage/SD/Multi").unwrap().is_none());
        assert!(db.get_scan_dir_cache("/storage/SD/Multi/CD1").unwrap().is_none());
        assert!(db
            .get_scan_dir_cache("iso-dir|/storage/SD/Multi/CD1")
            .unwrap()
            .is_none());
        assert!(db.get_waveform_cache("wf-md-1").unwrap().is_none());
        assert!(db.get_waveform_cache("wf-md-2").unwrap().is_some());
        assert_eq!(db.list_play_history(0, 10).unwrap().len(), 1);
        assert_eq!(db.list_most_played_tracks(0, 10).unwrap().len(), 1);
        assert_eq!(db.list_most_played_tracks(0, 10).unwrap()[0].track_key, "md-2");

        // Delete entire album: remaining caches + album_play_stats + cover_fetch_attempts all cleared!
        db.delete_local_album("alb-multi").unwrap();
        assert!(db.get_scan_dir_cache("/storage/SD/Multi/CD2").unwrap().is_none());
        assert!(db.get_scan_dir_cache("iso-dir|/storage/SD/Multi").unwrap().is_none());
        assert!(db.get_waveform_cache("wf-md-2").unwrap().is_none());
        assert!(db.list_play_history(0, 10).unwrap().is_empty());
        assert!(db.list_most_played_tracks(0, 10).unwrap().is_empty());
        assert!(db.list_album_play_stats().unwrap().is_empty());
        assert!(db.get_cover_fetch_attempt("alb-multi").unwrap().is_none());
    }

    #[test]
    fn v4_lru_caps_trim_waveform_cache_and_play_history_to_2000() {
        let db = Database::new_in_memory().unwrap();

        // Seed 2,000 rows into both tables in a single fast SQLite transaction
        {
            let mut conn = db.lock().unwrap();
            let tx = conn.transaction().unwrap();
            {
                let mut wf_stmt = tx
                    .prepare(
                        "INSERT INTO waveform_cache (
                            cache_key, file_path, cue_path, start_secs, end_secs,
                            mtime_secs, size_bytes, bars_json, updated_at
                         ) VALUES (?1, ?2, NULL, 0.0, NULL, 100, 100, '[0.1]', ?3)",
                    )
                    .unwrap();
                let mut hist_stmt = tx
                    .prepare(
                        "INSERT INTO play_history_log (
                            track_key, file_path, cue_path, title, artist, album_title,
                            sample_rate, bit_depth, format, played_at, listened_secs
                         ) VALUES (?1, ?2, NULL, 'T', 'A', 'Alb', 44100, 16, 'FLAC', ?3, 10.0)",
                    )
                    .unwrap();
                for i in 0..2_000i64 {
                    wf_stmt
                        .execute(params![
                            format!("wf-seed-{i:04}"),
                            format!("/music/seed_{i:04}.flac"),
                            1_000_000 + i
                        ])
                        .unwrap();
                    hist_stmt
                        .execute(params![
                            format!("tk-seed-{i:04}"),
                            format!("/music/seed_{i:04}.flac"),
                            1_000_000 + i
                        ])
                        .unwrap();
                }
            }
            tx.commit().unwrap();
        }

        // Insert 5 newer waveform rows via public API -> oldest 5 evicted, total stays capped at 2,000
        for i in 0..5i64 {
            db.put_waveform_cache(&WaveformCacheRow {
                cache_key: format!("wf-new-{i}"),
                file_path: format!("/music/new_{i}.flac"),
                cue_path: None,
                start_secs: 0.0,
                end_secs: None,
                mtime_secs: 200,
                size_bytes: 200,
                bars_json: "[0.9]".to_string(),
                updated_at: 2_000_000 + i,
            })
            .unwrap();
        }
        let wf_total: i64 = db
            .lock()
            .unwrap()
            .query_row("SELECT COUNT(1) FROM waveform_cache", [], |r| r.get(0))
            .unwrap();
        assert_eq!(wf_total, 2_000);
        assert!(db.get_waveform_cache("wf-seed-0000").unwrap().is_none());
        assert!(db.get_waveform_cache("wf-seed-0004").unwrap().is_none());
        assert!(db.get_waveform_cache("wf-seed-0005").unwrap().is_some());
        assert!(db.get_waveform_cache("wf-new-4").unwrap().is_some());

        // Insert 5 newer play history rows via public API -> oldest 5 evicted, total stays capped at 2,000
        for i in 0..5i64 {
            db.record_track_play_event(
                &format!("tk-new-{i}"),
                &format!("/music/new_{i}.flac"),
                None,
                "New Track",
                "Artist",
                "Album",
                96_000,
                24,
                "FLAC",
                60.0,
                false,
            )
            .unwrap();
        }
        let hist_total: i64 = db
            .lock()
            .unwrap()
            .query_row("SELECT COUNT(1) FROM play_history_log", [], |r| r.get(0))
            .unwrap();
        assert_eq!(hist_total, 2_000);
        let newest = db.list_play_history(0, 5).unwrap();
        assert_eq!(newest[0].track_key, "tk-new-4");
        let oldest_exists: i64 = db
            .lock()
            .unwrap()
            .query_row(
                "SELECT COUNT(1) FROM play_history_log WHERE track_key IN ('tk-seed-0000', 'tk-seed-0004')",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(oldest_exists, 0);
    }

    #[test]
    fn v5_user_version_gate_btree_prefix_artist_masterings_and_stats_backup_helpers() {
        let tmp = tempfile::tempdir().unwrap();
        let db_path = tmp.path().join("v5_perf.db");
        let now = Utc::now().timestamp();

        let db = Database::open(&db_path).unwrap();
        let ver: i64 = db
            .lock()
            .unwrap()
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .unwrap();
        assert_eq!(ver, 9);

        // Insert a raw row with blank `res_tier` AFTER user_version == 9 and re-open:
        // the cold-start gate MUST skip `backfill_v3_sort_and_spec_columns`.
        db.lock()
            .unwrap()
            .execute(
                "INSERT INTO local_albums (
                    id, title, artist, format_badge, sample_rate, bit_depth,
                    folder_path, track_count, total_duration_secs, is_favorite, added_at
                 ) VALUES (
                    'gate-probe', 'Gate Probe', 'Gate Artist', 'FLAC 24bit/96kHz',
                    96000, 24, '/storage/SD/Gate', 1, 100.0, 0, ?1
                 )",
                params![now],
            )
            .unwrap();
        drop(db);

        let db = Database::open(&db_path).unwrap();
        let res_tier_after_reopen: String = db
            .lock()
            .unwrap()
            .query_row(
                "SELECT res_tier FROM local_albums WHERE id = 'gate-probe'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(res_tier_after_reopen, "");

        // Seed albums & tracks to test B-tree prefix queries, artist NOCASE queries,
        // alternate masterings, and scoped generation pruning.
        let alb_cd = LocalAlbum {
            id: "alb-cd".to_string(),
            title: "Kind of Blue".to_string(),
            artist: "Miles Davis".to_string(),
            format_badge: "FLAC 16bit/44.1kHz".to_string(),
            sample_rate: 44_100,
            bit_depth: 16,
            cover_path: None,
            cover_updated_at: 0,
            folder_path: "/storage/SD/CD1/Miles".to_string(),
            track_count: 1,
            total_duration_secs: 560.0,
            is_favorite: false,
            added_at: now,
        };
        let alb_hires = LocalAlbum {
            id: "alb-hires".to_string(),
            title: "Kind of Blue (Remaster)".to_string(),
            artist: "Miles Davis".to_string(),
            format_badge: "FLAC 24bit/192kHz".to_string(),
            sample_rate: 192_000,
            bit_depth: 24,
            cover_path: None,
            cover_updated_at: 0,
            folder_path: "/storage/SD/CD10/Miles".to_string(),
            track_count: 1,
            total_duration_secs: 560.0,
            is_favorite: false,
            added_at: now + 1,
        };
        db.upsert_local_album_v3(
            &alb_cd,
            &AlbumV3Meta {
                album_artist: "Miles Davis",
                work_key: "miles_kob",
                res_tier: "cd",
                container: "flac",
                scan_generation: 1,
                ..Default::default()
            },
        )
        .unwrap();
        db.upsert_local_album_v3(
            &alb_hires,
            &AlbumV3Meta {
                album_artist: "Miles Davis",
                work_key: "miles_kob",
                res_tier: "ultra",
                container: "flac",
                scan_generation: 1,
                ..Default::default()
            },
        )
        .unwrap();
        db.replace_album_tracks_v3(
            "alb-cd",
            &[LocalTrack {
                id: "tr-cd".to_string(),
                album_id: "alb-cd".to_string(),
                disc_no: 1,
                track_no: 1,
                title: "So What".to_string(),
                artist: "Miles Davis".to_string(),
                file_path: "/storage/SD/CD1/Miles/01.flac".to_string(),
                cue_path: None,
                start_secs: 0.0,
                end_secs: None,
                duration_secs: 560.0,
                format: "FLAC".to_string(),
                sample_rate: 44_100,
                bit_depth: 16,
                channels: 2,
                bitrate_kbps: 900,
                is_favorite: false,
                cover_path: None,
            }],
            "Miles Davis",
        )
        .unwrap();
        db.replace_album_tracks_v3(
            "alb-hires",
            &[LocalTrack {
                id: "tr-hires".to_string(),
                album_id: "alb-hires".to_string(),
                disc_no: 1,
                track_no: 1,
                title: "So What".to_string(),
                artist: "Miles Davis".to_string(),
                file_path: "/storage/SD/CD10/Miles/01.flac".to_string(),
                cue_path: None,
                start_secs: 0.0,
                end_secs: None,
                duration_secs: 560.0,
                format: "FLAC".to_string(),
                sample_rate: 192_000,
                bit_depth: 24,
                channels: 2,
                bitrate_kbps: 4600,
                is_favorite: false,
                cover_path: None,
            }],
            "Miles Davis",
        )
        .unwrap();

        // Prefix B-tree range must match `/storage/SD/CD1` and exclude `/storage/SD/CD10`
        let cd1_tracks = db
            .list_tracks_by_folder_prefix("/storage/SD/CD1", 10)
            .unwrap();
        assert_eq!(cd1_tracks.len(), 1);
        assert_eq!(cd1_tracks[0].id, "tr-cd");

        // Artist NOCASE queries (trimmed & case-insensitive)
        assert_eq!(
            db.list_artist_albums("  miles davis  ", 0, 10).unwrap().len(),
            2
        );
        assert_eq!(
            db.list_artist_tracks("  MILES DAVIS ", 0, 10).unwrap().len(),
            2
        );

        // Alternate masterings via indexed work_key / title_sort_key UNION
        let alts = db
            .find_alternate_masterings_for_track("tr-cd", "So What", "Miles Davis", "miles_kob")
            .unwrap();
        assert_eq!(alts.len(), 1);
        assert_eq!(alts[0].id, "tr-hires");

        // Scoped generation prune under `/storage/SD/CD1` only removes `alb-cd`, leaving `alb-hires`
        let pruned = db
            .prune_albums_before_generation(2, Some("/storage/SD/CD1"))
            .unwrap();
        assert_eq!(pruned, 1);
        assert!(db.get_local_album("alb-cd").unwrap().is_none());
        assert!(db.get_local_album("alb-hires").unwrap().is_some());

        // Export & idempotent restore helpers for album stats, track stats, and play history
        let restored_alb = db
            .restore_album_play_stats_batch(&[AlbumPlayStat {
                album_id: "alb-hires".to_string(),
                play_count: 4,
                last_played_at: now + 50,
            }])
            .unwrap();
        assert_eq!(restored_alb, 1);
        assert_eq!(
            db.restore_album_play_stats_batch(&[AlbumPlayStat {
                album_id: "alb-hires".to_string(),
                play_count: 4,
                last_played_at: now + 50,
            }])
            .unwrap(),
            0
        );

        let sample_track_stat = TrackPlayStat {
            track_key: "tr-hires".to_string(),
            file_path: "/storage/SD/CD10/Miles/01.flac".to_string(),
            cue_path: None,
            title: "So What".to_string(),
            artist: "Miles Davis".to_string(),
            album_title: "Kind of Blue (Remaster)".to_string(),
            play_count: 7,
            skip_count: 1,
            last_played_at: now + 60,
            total_listened_secs: 3200.5,
        };
        assert_eq!(
            db.restore_track_play_stats_batch(&[sample_track_stat.clone()])
                .unwrap(),
            1
        );
        assert_eq!(
            db.restore_track_play_stats_batch(&[sample_track_stat.clone()])
                .unwrap(),
            0
        );
        let exported_stats = db.export_all_track_play_stats().unwrap();
        assert_eq!(exported_stats.len(), 1);
        assert_eq!(exported_stats[0].play_count, 7);
        assert_eq!(exported_stats[0].skip_count, 1);

        let sample_hist = vec![
            PlayHistoryEntry {
                id: 1,
                track_key: "tr-hires".to_string(),
                file_path: "/storage/SD/CD10/Miles/01.flac".to_string(),
                cue_path: None,
                title: "So What".to_string(),
                artist: "Miles Davis".to_string(),
                album_title: "Kind of Blue (Remaster)".to_string(),
                sample_rate: 192_000,
                bit_depth: 24,
                format: "FLAC".to_string(),
                played_at: now + 10,
                listened_secs: 500.0,
            },
            PlayHistoryEntry {
                id: 2,
                track_key: "tr-hires".to_string(),
                file_path: "/storage/SD/CD10/Miles/01.flac".to_string(),
                cue_path: None,
                title: "So What".to_string(),
                artist: "Miles Davis".to_string(),
                album_title: "Kind of Blue (Remaster)".to_string(),
                sample_rate: 192_000,
                bit_depth: 24,
                format: "FLAC".to_string(),
                played_at: now + 60,
                listened_secs: 560.0,
            },
        ];
        assert_eq!(db.restore_play_history_batch(&sample_hist).unwrap(), 2);
        assert_eq!(db.restore_play_history_batch(&sample_hist).unwrap(), 0);
        let exported_hist = db.export_all_play_history(2_000).unwrap();
        assert_eq!(exported_hist.len(), 2);
        assert_eq!(exported_hist[0].played_at, now + 60);
    }
}
