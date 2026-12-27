use crate::crypto;
use crate::error::{AppError, AppResult};
use crate::models::{
    AppSettings, CachedDapTrackMeta, DapLibrarySnapshot, DownloadTask, LibraryPlayHistorySnapshot,
    LocalAlbum, LocalTrack, Playlist, SmartPlaylistEvaluation, SmartPlaylistRecord,
    SmartPlaylistRules, SmartPlaylistUpsertRequest, TaskStage, TrackBookmark,
    TrackBookmarkUpsertRequest,
};
use chrono::Utc;
use rusqlite::{params, Connection, OpenFlags, OptionalExtension};
use std::collections::HashMap;
use std::ops::{Deref, DerefMut};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, TryLockError};
use std::time::Duration;
use uuid::Uuid;

const READ_POOL_SIZE: usize = 4;
const SQL_IN_CHUNK_SIZE: usize = 400;
const TRACK_BOOKMARK_DEDUP_TOLERANCE_SECS: f64 = 0.150_000_001;

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CachedOpticalTrackMeta {
    pub track_no: u32,
    pub title: String,
    pub artist: String,
    pub isrc: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CachedOpticalDiscRecord {
    pub disc_id: String,
    pub title: String,
    pub artist: String,
    pub year: Option<String>,
    pub label: Option<String>,
    pub catalog_no: Option<String>,
    pub release_mbid: Option<String>,
    pub metadata_source: String,
    pub tracks: Vec<CachedOpticalTrackMeta>,
    pub cover_path: Option<String>,
    pub cover_updated_at: i64,
    pub user_edited: bool,
    pub updated_at: i64,
}

struct WriteConnGuard<'a> {
    guard: MutexGuard<'a, Connection>,
    library_gen: &'a AtomicU64,
}

impl Deref for WriteConnGuard<'_> {
    type Target = Connection;

    fn deref(&self) -> &Self::Target {
        &self.guard
    }
}

impl DerefMut for WriteConnGuard<'_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.guard
    }
}

impl Drop for WriteConnGuard<'_> {
    fn drop(&mut self) {
        self.library_gen.fetch_add(1, Ordering::AcqRel);
    }
}

#[derive(Clone)]
pub struct Database {
    conn: Arc<Mutex<Connection>>,
    read_pool: Arc<Vec<Mutex<Connection>>>,
    read_cursor: Arc<AtomicUsize>,
    library_gen: Arc<AtomicU64>,
}

impl Database {
    pub fn default_data_dir() -> PathBuf {
        std::env::var_os("LOCALAPPDATA")
            .map(|p| PathBuf::from(p).join("HiResDesk"))
            .unwrap_or_else(|| PathBuf::from(".hires-desk-data"))
    }

    pub fn default_db_path() -> PathBuf {
        Self::default_data_dir().join("hires_desk.db")
    }

    pub fn open_default() -> AppResult<Self> {
        let path = Self::default_db_path();
        Self::open(&path)
    }

    pub fn open(path: &Path) -> AppResult<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(path)?;
        conn.busy_timeout(Duration::from_millis(5_000))?;
        let mut db = Self {
            conn: Arc::new(Mutex::new(conn)),
            read_pool: Arc::new(Vec::new()),
            read_cursor: Arc::new(AtomicUsize::new(0)),
            library_gen: Arc::new(AtomicU64::new(1)),
        };
        db.init_schema()?;

        let read_flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let mut readers = Vec::with_capacity(READ_POOL_SIZE);
        for _ in 0..READ_POOL_SIZE {
            match Connection::open_with_flags(path, read_flags) {
                Ok(reader) => {
                    let setup_res = reader
                        .busy_timeout(Duration::from_millis(5_000))
                        .and_then(|()| {
                            reader.execute_batch(
                                "PRAGMA busy_timeout = 5000;
                                 PRAGMA query_only = ON;
                                 PRAGMA temp_store = MEMORY;
                                 PRAGMA mmap_size = 67108864;
                                 PRAGMA cache_size = -16000;",
                            )
                        });
                    match setup_res {
                        Ok(()) => readers.push(Mutex::new(reader)),
                        Err(err) => {
                            tracing::warn!(
                                "Failed to configure SQLite read-only pool connection for {}: {err}",
                                path.display()
                            );
                            break;
                        }
                    }
                }
                Err(err) => {
                    tracing::warn!(
                        "Failed to open SQLite read-only pool connection for {}: {err}",
                        path.display()
                    );
                    break;
                }
            }
        }
        db.read_pool = Arc::new(readers);
        Ok(db)
    }

    pub fn new_in_memory() -> AppResult<Self> {
        let conn = Connection::open_in_memory()?;
        conn.busy_timeout(Duration::from_millis(5_000))?;
        let db = Self {
            conn: Arc::new(Mutex::new(conn)),
            read_pool: Arc::new(Vec::new()),
            read_cursor: Arc::new(AtomicUsize::new(0)),
            library_gen: Arc::new(AtomicU64::new(1)),
        };
        db.init_schema()?;
        Ok(db)
    }

    pub fn library_generation(&self) -> u64 {
        self.library_gen.load(Ordering::Acquire)
    }

    pub fn bump_library_generation(&self) -> u64 {
        self.library_gen.fetch_add(1, Ordering::AcqRel) + 1
    }

    fn lock(&self) -> AppResult<MutexGuard<'_, Connection>> {
        self.conn
            .lock()
            .map_err(|_| AppError::Database("Database mutex poisoned".to_string()))
    }

    fn lock_write(&self) -> AppResult<WriteConnGuard<'_>> {
        let guard = self.lock()?;
        Ok(WriteConnGuard {
            guard,
            library_gen: &self.library_gen,
        })
    }

    fn with_read_conn<T, F>(&self, f: F) -> AppResult<T>
    where
        F: FnOnce(&Connection) -> AppResult<T>,
    {
        if self.read_pool.is_empty() {
            let conn = self.lock()?;
            return f(&conn);
        }
        let len = self.read_pool.len();
        let start = self.read_cursor.fetch_add(1, Ordering::Relaxed) % len;
        for offset in 0..len {
            let idx = (start + offset) % len;
            match self.read_pool[idx].try_lock() {
                Ok(conn) => return f(&conn),
                Err(TryLockError::WouldBlock) => continue,
                Err(TryLockError::Poisoned(_)) => {
                    return Err(AppError::Database(
                        "Database read pool mutex poisoned".to_string(),
                    ));
                }
            }
        }
        let conn = self.read_pool[start]
            .lock()
            .map_err(|_| AppError::Database("Database read pool mutex poisoned".to_string()))?;
        f(&conn)
    }

    pub fn checkpoint_wal(&self) {
        if let Ok(conn) = self.lock() {
            let _ = conn.execute_batch("PRAGMA wal_checkpoint(PASSIVE);");
        }
    }

    fn init_schema(&self) -> AppResult<()> {
        let conn = self.lock()?;
        conn.busy_timeout(Duration::from_millis(5_000))?;
        conn.execute_batch(
            r#"
            PRAGMA busy_timeout = 5000;
            PRAGMA journal_mode = WAL;
            PRAGMA synchronous = NORMAL;
            PRAGMA temp_store = MEMORY;
            PRAGMA mmap_size = 67108864;
            PRAGMA cache_size = -16000;
            PRAGMA foreign_keys = ON;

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
                folder_path TEXT NOT NULL UNIQUE,
                track_count INTEGER NOT NULL DEFAULT 0,
                total_duration_secs REAL NOT NULL DEFAULT 0.0,
                is_favorite INTEGER NOT NULL DEFAULT 0,
                added_at INTEGER NOT NULL,
                composer TEXT NOT NULL DEFAULT '',
                label TEXT NOT NULL DEFAULT '',
                catalog_no TEXT NOT NULL DEFAULT '',
                release_year INTEGER NOT NULL DEFAULT 0,
                official_dr INTEGER NOT NULL DEFAULT 0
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
                composer TEXT NOT NULL DEFAULT ''
            );
            CREATE INDEX IF NOT EXISTS idx_local_tracks_album ON local_tracks(album_id, disc_no, track_no);
            CREATE INDEX IF NOT EXISTS idx_local_tracks_path ON local_tracks(file_path);
            CREATE INDEX IF NOT EXISTS idx_local_tracks_fav ON local_tracks(is_favorite) WHERE is_favorite = 1;
            CREATE INDEX IF NOT EXISTS idx_local_tracks_artist_title ON local_tracks(artist COLLATE NOCASE, title COLLATE NOCASE);
            CREATE INDEX IF NOT EXISTS idx_local_albums_added ON local_albums(added_at DESC);
            CREATE INDEX IF NOT EXISTS idx_local_albums_fav ON local_albums(is_favorite, added_at DESC) WHERE is_favorite = 1;
            CREATE INDEX IF NOT EXISTS idx_local_albums_artist_title ON local_albums(artist COLLATE NOCASE, title COLLATE NOCASE);
            CREATE INDEX IF NOT EXISTS idx_tasks_created_at ON tasks(created_at DESC);
            CREATE INDEX IF NOT EXISTS idx_tasks_stage ON tasks(stage);
            CREATE INDEX IF NOT EXISTS idx_tasks_updated_at ON tasks(updated_at DESC);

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
            CREATE INDEX IF NOT EXISTS idx_playlist_tracks_track ON playlist_tracks(track_id);
            CREATE INDEX IF NOT EXISTS idx_playlist_tracks_order ON playlist_tracks(playlist_id, position ASC, added_at ASC);

            CREATE TABLE IF NOT EXISTS site_cache_meta (
                cache_key TEXT PRIMARY KEY,
                payload_json TEXT NOT NULL,
                fetched_at INTEGER NOT NULL,
                etag TEXT
            );
            CREATE INDEX IF NOT EXISTS idx_site_cache_fetched ON site_cache_meta(fetched_at DESC);

            CREATE TABLE IF NOT EXISTS dap_snapshot_cache (
                device_id TEXT PRIMARY KEY,
                snapshot_json TEXT NOT NULL,
                updated_at INTEGER NOT NULL
            );

            CREATE TABLE IF NOT EXISTS dap_track_meta_cache (
                cache_key TEXT PRIMARY KEY,
                device_id TEXT NOT NULL,
                sample_rate INTEGER NOT NULL,
                bit_depth INTEGER NOT NULL,
                channels INTEGER NOT NULL,
                duration_secs REAL NOT NULL,
                bitrate_kbps INTEGER NOT NULL,
                cover_path TEXT,
                updated_at INTEGER NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_dap_track_meta_dev ON dap_track_meta_cache(device_id);

            CREATE TABLE IF NOT EXISTS local_file_probe_cache (
                file_path TEXT PRIMARY KEY,
                size_bytes INTEGER NOT NULL,
                modified_at INTEGER NOT NULL,
                meta_json TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS scan_dir_cache (
                dir_key TEXT PRIMARY KEY,
                album_id TEXT NOT NULL,
                fingerprint TEXT NOT NULL,
                rule_epoch INTEGER NOT NULL,
                updated_at INTEGER NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_scan_dir_cache_album ON scan_dir_cache(album_id);

            CREATE TABLE IF NOT EXISTS optical_disc_cache (
                disc_id TEXT PRIMARY KEY,
                title TEXT NOT NULL,
                artist TEXT NOT NULL,
                year TEXT,
                label TEXT,
                catalog_no TEXT,
                release_mbid TEXT,
                metadata_source TEXT NOT NULL DEFAULT 'toc',
                tracks_json TEXT NOT NULL DEFAULT '[]',
                cover_path TEXT,
                cover_updated_at INTEGER NOT NULL DEFAULT 0,
                user_edited INTEGER NOT NULL DEFAULT 0,
                updated_at INTEGER NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_optical_disc_updated ON optical_disc_cache(updated_at DESC);

            CREATE TABLE IF NOT EXISTS track_lyric_offsets (
                track_key TEXT PRIMARY KEY,
                offset_ms INTEGER NOT NULL DEFAULT 0,
                updated_at INTEGER NOT NULL
            );

            CREATE TABLE IF NOT EXISTS lyrics_online_cache (
                lookup_key TEXT PRIMARY KEY,
                status TEXT NOT NULL,
                cache_file TEXT,
                updated_at INTEGER NOT NULL
            );

            CREATE TABLE IF NOT EXISTS smart_playlists (
                id TEXT PRIMARY KEY,
                name TEXT NOT NULL,
                rules_json TEXT NOT NULL,
                sort_order TEXT NOT NULL DEFAULT 'recent',
                is_builtin INTEGER NOT NULL DEFAULT 0,
                created_at INTEGER NOT NULL,
                updated_at INTEGER NOT NULL
            );

            CREATE TABLE IF NOT EXISTS track_bookmarks (
                id TEXT PRIMARY KEY,
                track_id TEXT NOT NULL,
                position_secs REAL NOT NULL,
                label TEXT NOT NULL DEFAULT '',
                created_at INTEGER NOT NULL,
                updated_at INTEGER NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_track_bookmarks_track
                ON track_bookmarks(track_id, position_secs ASC);
            "#,
        )?;

        // Smooth forward-compatible migration for existing SQLite databases
        let mut existing_cols = std::collections::HashSet::new();
        {
            let mut stmt = conn.prepare("PRAGMA table_info(tasks)")?;
            let rows = stmt.query_map([], |row| row.get::<_, String>(1))?;
            for col in rows.flatten() {
                existing_cols.insert(col);
            }
        }
        if !existing_cols.contains("selected_fs_ids_json") {
            conn.execute("ALTER TABLE tasks ADD COLUMN selected_fs_ids_json TEXT", [])?;
        }
        if !existing_cols.contains("selected_track_names_json") {
            conn.execute(
                "ALTER TABLE tasks ADD COLUMN selected_track_names_json TEXT",
                [],
            )?;
        }
        if !existing_cols.contains("sync_to_dap") {
            conn.execute(
                "ALTER TABLE tasks ADD COLUMN sync_to_dap INTEGER NOT NULL DEFAULT 0",
                [],
            )?;
        }
        if !existing_cols.contains("dap_synced") {
            conn.execute(
                "ALTER TABLE tasks ADD COLUMN dap_synced INTEGER NOT NULL DEFAULT 0",
                [],
            )?;
        }

        let add_column_if_missing =
            |cols: &std::collections::HashSet<String>, col_name: &str, alter_sql: &str| -> AppResult<()> {
                if !cols.contains(col_name) {
                    if let Err(err) = conn.execute(alter_sql, []) {
                        let msg = err.to_string().to_ascii_lowercase();
                        if !msg.contains("duplicate column") {
                            return Err(err.into());
                        }
                    }
                }
                Ok(())
            };

        let mut album_cols = std::collections::HashSet::new();
        {
            let mut stmt = conn.prepare("PRAGMA table_info(local_albums)")?;
            let rows = stmt.query_map([], |row| row.get::<_, String>(1))?;
            for col in rows.flatten() {
                album_cols.insert(col);
            }
        }
        add_column_if_missing(
            &album_cols,
            "cover_updated_at",
            "ALTER TABLE local_albums ADD COLUMN cover_updated_at INTEGER NOT NULL DEFAULT 0",
        )?;
        add_column_if_missing(
            &album_cols,
            "composer",
            "ALTER TABLE local_albums ADD COLUMN composer TEXT NOT NULL DEFAULT ''",
        )?;
        add_column_if_missing(
            &album_cols,
            "label",
            "ALTER TABLE local_albums ADD COLUMN label TEXT NOT NULL DEFAULT ''",
        )?;
        add_column_if_missing(
            &album_cols,
            "catalog_no",
            "ALTER TABLE local_albums ADD COLUMN catalog_no TEXT NOT NULL DEFAULT ''",
        )?;
        add_column_if_missing(
            &album_cols,
            "release_year",
            "ALTER TABLE local_albums ADD COLUMN release_year INTEGER NOT NULL DEFAULT 0",
        )?;
        add_column_if_missing(
            &album_cols,
            "official_dr",
            "ALTER TABLE local_albums ADD COLUMN official_dr INTEGER NOT NULL DEFAULT 0",
        )?;

        let mut track_cols = std::collections::HashSet::new();
        {
            let mut stmt = conn.prepare("PRAGMA table_info(local_tracks)")?;
            let rows = stmt.query_map([], |row| row.get::<_, String>(1))?;
            for col in rows.flatten() {
                track_cols.insert(col);
            }
        }
        add_column_if_missing(
            &track_cols,
            "composer",
            "ALTER TABLE local_tracks ADD COLUMN composer TEXT NOT NULL DEFAULT ''",
        )?;

        conn.execute_batch(
            "CREATE INDEX IF NOT EXISTS idx_local_albums_composer
                ON local_albums(composer COLLATE NOCASE);
             CREATE INDEX IF NOT EXISTS idx_local_albums_label
                ON local_albums(label COLLATE NOCASE);
             CREATE INDEX IF NOT EXISTS idx_local_albums_year
                ON local_albums(release_year);
             CREATE INDEX IF NOT EXISTS idx_local_albums_dr
                ON local_albums(official_dr);
             CREATE INDEX IF NOT EXISTS idx_local_albums_added_title
                ON local_albums(added_at DESC, title COLLATE NOCASE ASC);
             CREATE INDEX IF NOT EXISTS idx_local_albums_quality
                ON local_albums(sample_rate DESC, bit_depth DESC, added_at DESC);
             CREATE INDEX IF NOT EXISTS idx_local_albums_dr_added
                ON local_albums(official_dr DESC, added_at DESC);
             CREATE INDEX IF NOT EXISTS idx_local_albums_year_added
                ON local_albums(release_year DESC, added_at DESC);
             CREATE INDEX IF NOT EXISTS idx_smart_playlists_sort
                ON smart_playlists(is_builtin DESC, updated_at DESC);",
        )?;

        crate::audio::history::ensure_play_stats_schema(&conn)?;
        conn.execute_batch(
            "CREATE INDEX IF NOT EXISTS idx_local_album_play_stats_ranking
             ON local_album_play_stats(last_played_at DESC, play_count DESC, album_id ASC);",
        )?;

        let seed_now = Utc::now().timestamp();
        let builtin_presets: [(&str, &str, SmartPlaylistRules, &str); 4] = [
            (
                "builtin-high-dr",
                "高动态典藏 (DR12+)",
                SmartPlaylistRules {
                    min_dr: Some(12),
                    ..Default::default()
                },
                "drDesc",
            ),
            (
                "builtin-master-hires",
                "母带高解析 (24-bit/96k+ & DSD)",
                SmartPlaylistRules {
                    master_hires_or_dsd: true,
                    ..Default::default()
                },
                "qualityDesc",
            ),
            (
                "builtin-unplayed-30d",
                "尘封未听 (收录满30天未播)",
                SmartPlaylistRules {
                    unplayed_older_than_days: Some(30),
                    ..Default::default()
                },
                "oldestAdded",
            ),
            (
                "builtin-recent-frequent",
                "近期常听",
                SmartPlaylistRules {
                    min_play_count: Some(1),
                    played_within_days: Some(30),
                    ..Default::default()
                },
                "mostPlayed",
            ),
        ];
        for (id, name, rules, sort_order) in builtin_presets {
            let rules_json = serde_json::to_string(&rules)?;
            conn.execute(
                "INSERT OR IGNORE INTO smart_playlists (
                    id, name, rules_json, sort_order, is_builtin, created_at, updated_at
                 ) VALUES (?1, ?2, ?3, ?4, 1, ?5, ?6)",
                params![id, name, rules_json, sort_order, seed_now, seed_now],
            )?;
        }

        Ok(())
    }

    pub fn with_transaction<T, F>(&self, f: F) -> AppResult<T>
    where
        F: FnOnce(&rusqlite::Transaction<'_>) -> AppResult<T>,
    {
        let mut conn = self.lock()?;
        let tx = conn.transaction()?;
        let result = f(&tx)?;
        tx.commit()?;
        self.bump_library_generation();
        Ok(result)
    }

    // -------------------------------------------------------------------------
    // DPAPI-encrypted KV Secrets
    // -------------------------------------------------------------------------

    pub fn set_secret(&self, key: &str, plaintext: &str) -> AppResult<()> {
        let encrypted = crypto::encrypt_string(plaintext)?;
        let now = Utc::now().timestamp();
        let conn = self.lock_write()?;
        conn.execute(
            "INSERT INTO kv_secrets (key, value_enc, updated_at) VALUES (?1, ?2, ?3)
             ON CONFLICT(key) DO UPDATE SET value_enc = excluded.value_enc, updated_at = excluded.updated_at",
            params![key, encrypted, now],
        )?;
        Ok(())
    }

    pub fn get_secret(&self, key: &str) -> AppResult<Option<String>> {
        let enc: Option<String> = self.with_read_conn(|conn| {
            let val = conn
                .query_row(
                    "SELECT value_enc FROM kv_secrets WHERE key = ?1",
                    params![key],
                    |row| row.get(0),
                )
                .optional()?;
            Ok(val)
        })?;
        match enc {
            Some(c) => match crypto::decrypt_string_or_none(&c, key) {
                Some(plain) => Ok(Some(plain)),
                None => {
                    if let Ok(conn) = self.lock_write() {
                        let _ = conn.execute("DELETE FROM kv_secrets WHERE key = ?1", params![key]);
                    }
                    Ok(None)
                }
            },
            None => Ok(None),
        }
    }

    pub fn delete_secret(&self, key: &str) -> AppResult<()> {
        let conn = self.lock_write()?;
        conn.execute("DELETE FROM kv_secrets WHERE key = ?1", params![key])?;
        Ok(())
    }

    pub fn has_secret(&self, key: &str) -> AppResult<bool> {
        Ok(self.get_secret(key)?.is_some())
    }

    // -------------------------------------------------------------------------
    // App Settings
    // -------------------------------------------------------------------------

    pub fn get_settings(&self) -> AppResult<AppSettings> {
        let raw: Option<String> = self.with_read_conn(|conn| {
            let val = conn
                .query_row("SELECT json FROM settings WHERE id = 1", [], |row| {
                    row.get(0)
                })
                .optional()?;
            Ok(val)
        })?;
        match raw {
            Some(json) => {
                let parsed: AppSettings = serde_json::from_str(&json).unwrap_or_default();
                Ok(parsed)
            }
            None => Ok(AppSettings::default()),
        }
    }

    pub fn save_settings(&self, settings: &AppSettings) -> AppResult<()> {
        let json = serde_json::to_string(settings)?;
        let now = Utc::now().timestamp();
        let conn = self.lock_write()?;
        conn.execute(
            "INSERT INTO settings (id, json, updated_at) VALUES (1, ?1, ?2)
             ON CONFLICT(id) DO UPDATE SET json = excluded.json, updated_at = excluded.updated_at",
            params![json, now],
        )?;
        Ok(())
    }

    // -------------------------------------------------------------------------
    // Download & Extraction Tasks (share_pwd & unzip_password stored DPAPI-encrypted)
    // -------------------------------------------------------------------------

    pub fn upsert_task(&self, task: &DownloadTask) -> AppResult<()> {
        let share_pwd_enc = match &task.share_pwd {
            Some(p) if !p.is_empty() => Some(crypto::encrypt_string(p)?),
            _ => None,
        };
        let unzip_pwd_enc = match &task.unzip_password {
            Some(p) if !p.is_empty() => Some(crypto::encrypt_string(p)?),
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

        let conn = self.lock_write()?;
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

        let share_pwd = share_pwd_enc
            .and_then(|c| crypto::decrypt_string_or_none(&c, "tasks.share_pwd"));
        let unzip_password = unzip_pwd_enc
            .and_then(|c| crypto::decrypt_string_or_none(&c, "tasks.unzip_password"));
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
            created_at: row.get(25)?,
            updated_at: row.get(26)?,
        })
    }

    pub fn get_task(&self, id: &str) -> AppResult<Option<DownloadTask>> {
        self.with_read_conn(|conn| {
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
        })
    }

    pub fn list_tasks(&self) -> AppResult<Vec<DownloadTask>> {
        self.with_read_conn(|conn| {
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
        })
    }

    pub fn mark_task_dap_synced(&self, task_id: &str, synced: bool) -> AppResult<()> {
        let now = Utc::now().timestamp();
        let conn = self.lock_write()?;
        conn.execute(
            "UPDATE tasks SET dap_synced = ?2, updated_at = ?3 WHERE id = ?1",
            params![task_id, if synced { 1 } else { 0 }, now],
        )?;
        Ok(())
    }

    pub fn set_tasks_dap_sync_batch(
        &self,
        task_ids: &[String],
        sync_to_dap: bool,
    ) -> AppResult<u32> {
        if task_ids.is_empty() {
            return Ok(0);
        }
        let now = Utc::now().timestamp();
        let sync_val: i64 = if sync_to_dap { 1 } else { 0 };
        let conn = self.lock_write()?;
        let tx = conn.unchecked_transaction()?;
        let mut updated: u32 = 0;
        {
            let mut stmt = tx.prepare(
                "UPDATE tasks SET sync_to_dap = ?1, updated_at = ?2 WHERE id = ?3",
            )?;
            let mut seen = std::collections::HashSet::with_capacity(task_ids.len());
            for task_id in task_ids {
                if !seen.insert(task_id.as_str()) {
                    continue;
                }
                let affected = stmt.execute(params![sync_val, now, task_id])?;
                updated = updated.saturating_add(affected as u32);
            }
        }
        tx.commit()?;
        Ok(updated)
    }

    pub fn delete_task(&self, id: &str) -> AppResult<()> {
        let conn = self.lock_write()?;
        conn.execute("DELETE FROM tasks WHERE id = ?1", params![id])?;
        Ok(())
    }

    pub fn clear_completed_tasks(&self) -> AppResult<u32> {
        let conn = self.lock_write()?;
        let count = conn.execute("DELETE FROM tasks WHERE stage = 'Completed'", [])?;
        Ok(count as u32)
    }

    /// Fast runtime progress update that avoids re-running Windows DPAPI encryption
    /// on `share_pwd` and `unzip_password` during high-frequency progress ticks.
    pub fn update_task_progress_light(&self, task: &DownloadTask) -> AppResult<()> {
        let archive_paths_json = serde_json::to_string(&task.local_archive_paths)?;
        let conn = self.lock_write()?;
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
    // Local Music Library: Albums & Tracks
    // -------------------------------------------------------------------------

    pub fn upsert_local_album(&self, album: &LocalAlbum) -> AppResult<()> {
        let conn = self.lock_write()?;
        conn.execute(
            r#"
            INSERT INTO local_albums (
                id, title, artist, format_badge, sample_rate, bit_depth,
                cover_path, cover_updated_at, folder_path, track_count, total_duration_secs,
                is_favorite, added_at, composer, label, catalog_no, release_year, official_dr
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18)
            ON CONFLICT(folder_path) DO UPDATE SET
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
                track_count = excluded.track_count,
                total_duration_secs = excluded.total_duration_secs,
                composer = CASE WHEN excluded.composer != '' THEN excluded.composer ELSE local_albums.composer END,
                label = CASE WHEN excluded.label != '' THEN excluded.label ELSE local_albums.label END,
                catalog_no = CASE WHEN excluded.catalog_no != '' THEN excluded.catalog_no ELSE local_albums.catalog_no END,
                release_year = CASE WHEN excluded.release_year > 0 THEN excluded.release_year ELSE local_albums.release_year END,
                official_dr = CASE WHEN excluded.official_dr > 0 THEN excluded.official_dr ELSE local_albums.official_dr END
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
                album.composer.trim(),
                album.label.trim(),
                album.catalog_no.trim(),
                album.release_year as i64,
                album.official_dr.min(24) as i64,
            ],
        )?;
        Ok(())
    }

    pub fn set_album_official_dr(&self, album_id: &str, official_dr: u8) -> AppResult<bool> {
        let trimmed = album_id.trim();
        if trimmed.is_empty() {
            return Err(AppError::InvalidInput("专辑 ID 不能为空".to_string()));
        }
        let clamped = official_dr.min(24) as i64;
        let conn = self.lock_write()?;
        let affected = conn.execute(
            "UPDATE local_albums SET official_dr = ?1 WHERE id = ?2",
            params![clamped, trimmed],
        )?;
        Ok(affected > 0)
    }

    fn row_to_album(row: &rusqlite::Row<'_>) -> rusqlite::Result<LocalAlbum> {
        let sr: i64 = row.get(4)?;
        let bd: i64 = row.get(5)?;
        let cover_path: Option<String> = row.get(6)?;
        let cover_thumb_path =
            crate::artwork::thumb_cache::resolve_fast_or_warm_thumb_320(cover_path.as_deref());
        let tc: i64 = row.get(9)?;
        let fav: i64 = row.get(11)?;
        let release_year: i64 = row.get(16)?;
        let official_dr: i64 = row.get(17)?;
        Ok(LocalAlbum {
            id: row.get(0)?,
            title: row.get(1)?,
            artist: row.get(2)?,
            format_badge: row.get(3)?,
            sample_rate: sr.max(0) as u32,
            bit_depth: bd.max(0) as u16,
            cover_path,
            cover_thumb_path,
            cover_updated_at: row.get(7)?,
            folder_path: row.get(8)?,
            track_count: tc.max(0) as u32,
            total_duration_secs: row.get(10)?,
            is_favorite: fav != 0,
            added_at: row.get(12)?,
            composer: row.get(13)?,
            label: row.get(14)?,
            catalog_no: row.get(15)?,
            release_year: release_year.max(0) as u32,
            official_dr: official_dr.clamp(0, 24) as u8,
        })
    }

    pub fn get_local_album(&self, id: &str) -> AppResult<Option<LocalAlbum>> {
        self.with_read_conn(|conn| {
            let album = conn
                .query_row(
                    "SELECT id, title, artist, format_badge, sample_rate, bit_depth,
                            cover_path, cover_updated_at, folder_path, track_count, total_duration_secs,
                            is_favorite, added_at, composer, label, catalog_no, release_year, official_dr
                     FROM local_albums WHERE id = ?1",
                    params![id],
                    Self::row_to_album,
                )
                .optional()?;
            Ok(album)
        })
    }

    pub fn get_local_album_by_folder(&self, folder_path: &str) -> AppResult<Option<LocalAlbum>> {
        self.with_read_conn(|conn| {
            let album = conn
                .query_row(
                    "SELECT id, title, artist, format_badge, sample_rate, bit_depth,
                            cover_path, cover_updated_at, folder_path, track_count, total_duration_secs,
                            is_favorite, added_at, composer, label, catalog_no, release_year, official_dr
                     FROM local_albums WHERE folder_path = ?1",
                    params![folder_path],
                    Self::row_to_album,
                )
                .optional()?;
            Ok(album)
        })
    }

    pub fn list_local_albums(
        &self,
        format_filter: Option<&str>,
        query: Option<&str>,
        favorites_only: bool,
    ) -> AppResult<Vec<LocalAlbum>> {
        let mut sql = String::from(
            "SELECT id, title, artist, format_badge, sample_rate, bit_depth,
                    cover_path, cover_updated_at, folder_path, track_count, total_duration_secs,
                    is_favorite, added_at, composer, label, catalog_no, release_year, official_dr
             FROM local_albums WHERE 1=1",
        );
        let mut bind_values: Vec<String> = Vec::new();

        if favorites_only {
            sql.push_str(" AND is_favorite = 1");
        }
        if let Some(fmt) = format_filter.map(str::trim).filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("all")) {
            bind_values.push(format!("%{}%", fmt.to_uppercase()));
            sql.push_str(&format!(" AND UPPER(format_badge) LIKE ?{}", bind_values.len()));
        }
        if let Some(q) = query.map(str::trim).filter(|s| !s.is_empty()) {
            let pattern = format!("%{}%", q.to_lowercase());
            bind_values.push(pattern);
            let idx = bind_values.len();
            sql.push_str(&format!(
                " AND (LOWER(title) LIKE ?{idx}
                      OR LOWER(artist) LIKE ?{idx}
                      OR LOWER(composer) LIKE ?{idx}
                      OR LOWER(label) LIKE ?{idx}
                      OR LOWER(catalog_no) LIKE ?{idx}
                      OR (release_year > 0 AND CAST(release_year AS TEXT) LIKE ?{idx}))"
            ));
        }
        sql.push_str(" ORDER BY added_at DESC, title COLLATE NOCASE ASC");

        self.with_read_conn(|conn| {
            let mut stmt = conn.prepare(&sql)?;
            let params_refs: Vec<&dyn rusqlite::ToSql> =
                bind_values.iter().map(|s| s as &dyn rusqlite::ToSql).collect();
            let rows = stmt.query_map(params_refs.as_slice(), Self::row_to_album)?;
            let mut albums = Vec::new();
            for row in rows {
                albums.push(row?);
            }
            Ok(albums)
        })
    }

    pub fn update_album_classical_metadata(
        &self,
        album_id: &str,
        composer: &str,
        label: &str,
        catalog_no: &str,
        release_year: u32,
    ) -> AppResult<()> {
        let comp = composer.trim();
        let lbl = label.trim();
        let cat = catalog_no.trim();
        if comp.is_empty() && lbl.is_empty() && cat.is_empty() && release_year == 0 {
            return Ok(());
        }
        let conn = self.lock_write()?;
        conn.execute(
            "UPDATE local_albums
             SET composer = CASE WHEN ?2 != '' THEN ?2 ELSE composer END,
                 label = CASE WHEN ?3 != '' THEN ?3 ELSE label END,
                 catalog_no = CASE WHEN ?4 != '' THEN ?4 ELSE catalog_no END,
                 release_year = CASE WHEN ?5 > 0 THEN ?5 ELSE release_year END
             WHERE id = ?1",
            params![album_id, comp, lbl, cat, release_year as i64],
        )?;
        Ok(())
    }

    pub fn update_local_album_classical_fields_opt(
        &self,
        album_id: &str,
        composer: Option<&str>,
        label: Option<&str>,
        catalog_no: Option<&str>,
        release_year: Option<u32>,
    ) -> AppResult<LocalAlbum> {
        let mut conn = self.lock_write()?;
        let tx = conn.transaction()?;

        let existing: Option<(String, String, String, i64)> = tx
            .query_row(
                "SELECT composer, label, catalog_no, release_year FROM local_albums WHERE id = ?1",
                params![album_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .optional()?;
        let Some((old_composer, old_label, old_catalog_no, old_release_year)) = existing else {
            return Err(AppError::NotFound(format!("Album {album_id} not found")));
        };

        let next_composer = composer
            .map(|s| s.trim().to_string())
            .unwrap_or(old_composer);
        let next_label = label.map(|s| s.trim().to_string()).unwrap_or(old_label);
        let next_catalog_no = catalog_no
            .map(|s| s.trim().to_string())
            .unwrap_or(old_catalog_no);
        let next_release_year = release_year
            .map(|y| y as i64)
            .unwrap_or(old_release_year);

        tx.execute(
            "UPDATE local_albums
             SET composer = ?2, label = ?3, catalog_no = ?4, release_year = ?5
             WHERE id = ?1",
            params![
                album_id,
                next_composer,
                next_label,
                next_catalog_no,
                next_release_year,
            ],
        )?;
        tx.execute(
            "DELETE FROM scan_dir_cache WHERE album_id = ?1",
            params![album_id],
        )?;

        let updated = tx.query_row(
            "SELECT id, title, artist, format_badge, sample_rate, bit_depth,
                    cover_path, cover_updated_at, folder_path, track_count, total_duration_secs,
                    is_favorite, added_at, composer, label, catalog_no, release_year, official_dr
             FROM local_albums WHERE id = ?1",
            params![album_id],
            Self::row_to_album,
        )?;
        tx.commit()?;
        Ok(updated)
    }

    pub fn update_track_composer(&self, track_id: &str, composer: &str) -> AppResult<()> {
        let clean = composer.trim();
        if clean.is_empty() {
            return Ok(());
        }
        let conn = self.lock_write()?;
        conn.execute(
            "UPDATE local_tracks SET composer = ?2 WHERE id = ?1",
            params![track_id, clean],
        )?;
        Ok(())
    }

    pub fn update_local_album_cover(
        &self,
        album_id: &str,
        cover_path: Option<&str>,
        updated_at: i64,
    ) -> AppResult<()> {
        {
            let mut conn = self.lock_write()?;
            let tx = conn.transaction()?;
            let changed = tx.execute(
                "UPDATE local_albums SET cover_path = ?2, cover_updated_at = ?3 WHERE id = ?1",
                params![album_id, cover_path, updated_at],
            )?;
            if changed == 0 {
                return Err(AppError::NotFound(format!("Album {album_id} not found")));
            }
            tx.execute(
                "DELETE FROM scan_dir_cache WHERE album_id = ?1",
                params![album_id],
            )?;
            tx.commit()?;
        }
        let _ = crate::artwork::thumb_cache::resolve_or_generate_thumb_320_blocking(cover_path);
        Ok(())
    }

    pub fn record_cover_fetch_attempt(
        &self,
        album_id: &str,
        status: &str,
        source: Option<&str>,
    ) -> AppResult<()> {
        let now = Utc::now().timestamp();
        let conn = self.lock_write()?;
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
        self.with_read_conn(|conn| {
            let entry = conn
                .query_row(
                    "SELECT last_attempt_at, status FROM cover_fetch_attempts WHERE album_id = ?1",
                    params![album_id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?;
            Ok(entry)
        })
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
        let mut conn = self.lock_write()?;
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

        tx.execute(
            "UPDATE local_albums
             SET title = ?2, artist = ?3, folder_path = ?4, cover_path = ?5, cover_updated_at = ?6
             WHERE id = ?1",
            params![
                album_id,
                title,
                artist,
                effective_folder_path,
                effective_cover_path,
                effective_cover_updated_at,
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

        if artist != old_artist {
            tx.execute(
                "UPDATE local_tracks
                 SET artist = ?2
                 WHERE album_id = ?1
                   AND (artist = ?3 OR TRIM(artist) = '' OR LOWER(TRIM(artist)) = LOWER(TRIM(?3)))",
                params![album_id, artist, old_artist],
            )?;
        }

        tx.execute(
            "DELETE FROM scan_dir_cache WHERE album_id = ?1",
            params![album_id],
        )?;
        let mut invalidated_dir_keys = std::collections::HashSet::new();
        for folder in [old_folder_path.as_str(), effective_folder_path] {
            for dir_key in Self::expand_path_lookup_keys(folder) {
                invalidated_dir_keys.insert(dir_key);
            }
        }
        if !invalidated_dir_keys.is_empty() {
            let mut del_dir_stmt =
                tx.prepare("DELETE FROM scan_dir_cache WHERE dir_key = ?1")?;
            for dir_key in &invalidated_dir_keys {
                del_dir_stmt.execute(params![dir_key])?;
            }
        }

        let mut updated = tx.query_row(
            "SELECT id, title, artist, format_badge, sample_rate, bit_depth,
                    cover_path, cover_updated_at, folder_path, track_count, total_duration_secs,
                    is_favorite, added_at, composer, label, catalog_no, release_year, official_dr
             FROM local_albums WHERE id = ?1",
            params![album_id],
            Self::row_to_album,
        )?;

        tx.commit()?;
        drop(conn);
        if new_cover_path.is_some() {
            updated.cover_thumb_path =
                crate::artwork::thumb_cache::resolve_or_generate_thumb_320_blocking(
                    updated.cover_path.as_deref(),
                );
        }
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
            if album_match {
                true
            } else if artist_match && !q_album_tokens.is_empty() {
                q_album_tokens
                    .iter()
                    .any(|tok| tok.chars().count() >= 2 && c_title_norm.contains(tok.as_str()))
            } else {
                false
            }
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

        self.with_read_conn(|conn| {
            let mut results: Vec<(String, String, String)> = Vec::new();
            let mut seen_urls = std::collections::HashSet::<String>::new();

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

            // 2. Scan persisted site cache payloads (`site_cache_meta`)
            if let Ok(mut stmt) = conn.prepare(
                "SELECT payload_json FROM site_cache_meta ORDER BY fetched_at DESC",
            ) {
                if let Ok(rows) = stmt.query_map([], |row| row.get::<_, String>(0)) {
                    for payload_json in rows.flatten() {
                        let Ok(val) = serde_json::from_str::<serde_json::Value>(&payload_json)
                        else {
                            continue;
                        };

                        // AlbumDetail-shaped payload
                        if let Some(cover) = val.get("coverUrl").and_then(|v| v.as_str()) {
                            let t = val.get("title").and_then(|v| v.as_str()).unwrap_or("");
                            let a = val.get("artist").and_then(|v| v.as_str()).unwrap_or("");
                            push_candidate(t, a, cover);
                        }

                        // CatalogPage.items
                        if let Some(items) = val.get("items").and_then(|v| v.as_array()) {
                            for item in items {
                                if let Some(cover) = item.get("coverUrl").and_then(|v| v.as_str()) {
                                    let t =
                                        item.get("title").and_then(|v| v.as_str()).unwrap_or("");
                                    let a =
                                        item.get("artist").and_then(|v| v.as_str()).unwrap_or("");
                                    push_candidate(t, a, cover);
                                }
                            }
                        }

                        // CatalogPage.latestGroups[*].items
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
        })
    }

    pub fn list_all_album_folders(&self) -> AppResult<Vec<(String, String)>> {
        self.with_read_conn(|conn| {
            let mut stmt = conn.prepare("SELECT id, folder_path FROM local_albums")?;
            let rows = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row?);
            }
            Ok(out)
        })
    }

    pub fn delete_local_album(&self, id: &str) -> AppResult<()> {
        let mut conn = self.lock_write()?;
        let tx = conn.transaction()?;
        tx.execute(
            "DELETE FROM track_bookmarks
             WHERE track_id IN (SELECT id FROM local_tracks WHERE album_id = ?1)",
            params![id],
        )?;
        tx.execute("DELETE FROM scan_dir_cache WHERE album_id = ?1", params![id])?;
        tx.execute("DELETE FROM local_albums WHERE id = ?1", params![id])?;
        let _ = crate::audio::history::delete_album_play_stat(&tx, id);
        let _ = crate::audio::history::delete_track_play_stats_by_album(&tx, id);
        tx.commit()?;
        Ok(())
    }

    pub fn record_album_play(&self, album_id: &str) -> AppResult<()> {
        let conn = self.lock_write()?;
        crate::audio::history::record_album_play(&conn, album_id, Utc::now().timestamp())
    }

    pub fn list_album_play_stats(&self) -> AppResult<Vec<crate::audio::history::AlbumPlayStat>> {
        self.with_read_conn(crate::audio::history::list_album_play_stats)
    }

    pub fn record_track_play(&self, track_id: &str, album_id: &str) -> AppResult<()> {
        let conn = self.lock_write()?;
        crate::audio::history::record_track_play(
            &conn,
            track_id,
            album_id,
            Utc::now().timestamp(),
        )
    }

    pub fn get_play_history(&self) -> AppResult<LibraryPlayHistorySnapshot> {
        self.with_read_conn(crate::audio::history::get_play_history_snapshot)
    }

    // -------------------------------------------------------------------------
    // Lyrics Offset & Online Lyrics Cache
    // -------------------------------------------------------------------------

    pub fn get_lyric_offset(&self, track_key: &str) -> AppResult<i64> {
        let key = track_key.trim();
        if key.is_empty() {
            return Ok(0);
        }
        let val: Option<i64> = self.with_read_conn(|conn| {
            let v = conn
                .query_row(
                    "SELECT offset_ms FROM track_lyric_offsets WHERE track_key = ?1",
                    params![key],
                    |row| row.get(0),
                )
                .optional()?;
            Ok(v)
        })?;
        Ok(val.unwrap_or(0).clamp(-30_000, 30_000))
    }

    pub fn set_lyric_offset(&self, track_key: &str, offset_ms: i64) -> AppResult<i64> {
        let key = track_key.trim();
        if key.is_empty() {
            return Err(AppError::InvalidInput("曲目标识不能为空".to_string()));
        }
        let clamped = offset_ms.clamp(-30_000, 30_000);
        let now = Utc::now().timestamp();
        let conn = self.lock_write()?;
        conn.execute(
            "INSERT INTO track_lyric_offsets (track_key, offset_ms, updated_at)
             VALUES (?1, ?2, ?3)
             ON CONFLICT(track_key) DO UPDATE SET
                 offset_ms = excluded.offset_ms,
                 updated_at = excluded.updated_at",
            params![key, clamped, now],
        )?;
        Ok(clamped)
    }

    pub fn list_all_lyric_offsets(&self) -> AppResult<Vec<(String, i64, i64)>> {
        self.with_read_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT track_key, offset_ms, updated_at
                 FROM track_lyric_offsets
                 WHERE offset_ms != 0
                 ORDER BY updated_at DESC, track_key ASC",
            )?;
            let rows = stmt.query_map([], |row| {
                let raw_offset: i64 = row.get(1)?;
                Ok((
                    row.get::<_, String>(0)?,
                    raw_offset.clamp(-30_000, 30_000),
                    row.get::<_, i64>(2)?,
                ))
            })?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row?);
            }
            Ok(out)
        })
    }

    pub fn get_lyrics_cache_entry(
        &self,
        lookup_key: &str,
    ) -> AppResult<Option<(String, Option<String>, i64)>> {
        let key = lookup_key.trim();
        if key.is_empty() {
            return Ok(None);
        }
        self.with_read_conn(|conn| {
            let entry = conn
                .query_row(
                    "SELECT status, cache_file, updated_at
                     FROM lyrics_online_cache
                     WHERE lookup_key = ?1",
                    params![key],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )
                .optional()?;
            Ok(entry)
        })
    }

    pub fn set_lyrics_cache_entry(
        &self,
        lookup_key: &str,
        status: &str,
        cache_file: Option<&str>,
        updated_at: i64,
    ) -> AppResult<()> {
        let key = lookup_key.trim();
        let norm_status = status.trim();
        if key.is_empty() || norm_status.is_empty() {
            return Err(AppError::InvalidInput("歌词缓存键或状态不能为空".to_string()));
        }
        let conn = self.lock_write()?;
        conn.execute(
            "INSERT INTO lyrics_online_cache (lookup_key, status, cache_file, updated_at)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(lookup_key) DO UPDATE SET
                 status = excluded.status,
                 cache_file = excluded.cache_file,
                 updated_at = excluded.updated_at",
            params![key, norm_status, cache_file, updated_at],
        )?;
        Ok(())
    }

    pub fn delete_local_track(&self, track_id: &str) -> AppResult<Option<(String, bool)>> {
        let mut conn = self.lock_write()?;
        let tx = conn.transaction()?;

        let album_id: Option<String> = tx
            .query_row(
                "SELECT album_id FROM local_tracks WHERE id = ?1",
                params![track_id],
                |row| row.get(0),
            )
            .optional()?;

        let Some(album_id) = album_id else {
            return Ok(None);
        };

        tx.execute("DELETE FROM local_tracks WHERE id = ?1", params![track_id])?;
        tx.execute(
            "DELETE FROM track_bookmarks WHERE track_id = ?1",
            params![track_id],
        )?;
        tx.execute(
            "DELETE FROM scan_dir_cache WHERE album_id = ?1",
            params![album_id],
        )?;
        let _ = crate::audio::history::delete_track_play_stat(&tx, track_id);

        let (remaining, total_duration): (i64, f64) = tx.query_row(
            "SELECT COUNT(1), COALESCE(SUM(duration_secs), 0.0) FROM local_tracks WHERE album_id = ?1",
            params![album_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;

        let album_removed = if remaining <= 0 {
            tx.execute("DELETE FROM local_albums WHERE id = ?1", params![album_id])?;
            let _ = crate::audio::history::delete_album_play_stat(&tx, &album_id);
            true
        } else {
            tx.execute(
                "UPDATE local_albums SET track_count = ?1, total_duration_secs = ?2 WHERE id = ?3",
                params![remaining, total_duration, album_id],
            )?;
            false
        };

        tx.commit()?;
        Ok(Some((album_id, album_removed)))
    }

    pub fn toggle_album_favorite(&self, id: &str) -> AppResult<bool> {
        let conn = self.lock_write()?;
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
        Ok(next)
    }

    fn normalize_track_path_key(raw_path: &str) -> String {
        let trimmed = raw_path.trim();
        let stripped = trimmed
            .strip_prefix(r"\\?\UNC\")
            .map(|rest| format!(r"\\{rest}"))
            .unwrap_or_else(|| trimmed.strip_prefix(r"\\?\").unwrap_or(trimmed).to_string());
        let unified = stripped.replace('\\', "/");
        let trimmed_end = if unified.len() > 3 {
            unified.trim_end_matches('/')
        } else {
            unified.as_str()
        };
        if cfg!(target_os = "windows") {
            trimmed_end.to_lowercase()
        } else {
            trimmed_end.to_string()
        }
    }

    pub fn replace_album_tracks(&self, album_id: &str, tracks: &[LocalTrack]) -> AppResult<()> {
        let mut conn = self.lock_write()?;
        let tx = conn.transaction()?;

        // Preserve track IDs across path renames/swaps (via `(normalize_path_key(file_path), start_centis)`),
        // along with favorite status, composers, playlist links, play stats, and lyric offsets.
        let mut prev_favs: HashMap<String, bool> = HashMap::new();
        let mut prev_composers: HashMap<String, String> = HashMap::new();
        let mut existing_by_path_start: HashMap<(String, i64), Option<String>> = HashMap::new();
        {
            let mut stmt = tx.prepare(
                "SELECT id, file_path, start_secs, is_favorite, composer
                 FROM local_tracks
                 WHERE album_id = ?1",
            )?;
            let rows = stmt.query_map(params![album_id], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, f64>(2)?,
                    r.get::<_, i64>(3)? != 0,
                    r.get::<_, String>(4)?,
                ))
            })?;
            for row in rows {
                let (tid, file_path, start_secs, fav, composer) = row?;
                prev_favs.insert(tid.clone(), fav);
                if !composer.trim().is_empty() {
                    prev_composers.insert(tid.clone(), composer);
                }
                let path_key = (
                    Self::normalize_track_path_key(&file_path),
                    (start_secs * 100.0).round() as i64,
                );
                existing_by_path_start
                    .entry(path_key)
                    .and_modify(|slot| {
                        // Ambiguous (e.g. multiple SACD ISO tracks sharing file_path & start_secs=0)
                        *slot = None;
                    })
                    .or_insert_with(|| Some(tid));
            }
        }

        let mut prev_playlist_links: Vec<(String, String, i64, i64)> = Vec::new();
        {
            let mut stmt = tx.prepare(
                "SELECT pt.playlist_id, pt.track_id, pt.position, pt.added_at
                 FROM playlist_tracks pt
                 INNER JOIN local_tracks lt ON lt.id = pt.track_id
                 WHERE lt.album_id = ?1",
            )?;
            let rows = stmt.query_map(params![album_id], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
            })?;
            for row in rows {
                prev_playlist_links.push(row?);
            }
        }

        // Two-pass ID assignment:
        // Pass 1: Reuse existing track ID whenever `(normalize_path_key(file_path), start_centis)` uniquely matches.
        // Pass 2: Assign incoming `t.id` (or fresh UUID if already claimed by Pass 1) for remaining tracks.
        let mut resolved_ids: Vec<Option<String>> = vec![None; tracks.len()];
        let mut claimed_ids: std::collections::HashSet<String> =
            std::collections::HashSet::with_capacity(tracks.len());

        for (idx, t) in tracks.iter().enumerate() {
            let path_key = (
                Self::normalize_track_path_key(&t.file_path),
                (t.start_secs * 100.0).round() as i64,
            );
            if let Some(Some(existing_id)) = existing_by_path_start.get(&path_key) {
                if claimed_ids.insert(existing_id.clone()) {
                    resolved_ids[idx] = Some(existing_id.clone());
                }
            }
        }

        for (idx, t) in tracks.iter().enumerate() {
            if resolved_ids[idx].is_some() {
                continue;
            }
            if claimed_ids.insert(t.id.clone()) {
                resolved_ids[idx] = Some(t.id.clone());
            } else {
                let fallback_id = Uuid::new_v4().to_string();
                claimed_ids.insert(fallback_id.clone());
                resolved_ids[idx] = Some(fallback_id);
            }
        }

        tx.execute("DELETE FROM local_tracks WHERE album_id = ?1", params![album_id])?;

        let mut inserted_ids = std::collections::HashSet::with_capacity(tracks.len());
        for (idx, t) in tracks.iter().enumerate() {
            let effective_id = resolved_ids[idx]
                .as_deref()
                .unwrap_or(t.id.as_str())
                .to_string();
            let fav = prev_favs.get(&effective_id).copied().unwrap_or(t.is_favorite);
            let effective_composer = if t.composer.trim().is_empty() {
                prev_composers
                    .get(&effective_id)
                    .map(String::as_str)
                    .unwrap_or("")
            } else {
                t.composer.trim()
            };
            inserted_ids.insert(effective_id.clone());
            tx.execute(
                r#"
                INSERT INTO local_tracks (
                    id, album_id, disc_no, track_no, title, artist,
                    file_path, cue_path, start_secs, end_secs, duration_secs,
                    format, sample_rate, bit_depth, channels, bitrate_kbps, is_favorite, composer
                ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18)
                "#,
                params![
                    effective_id,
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
                    effective_composer,
                ],
            )?;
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

        tx.commit()?;
        Ok(())
    }

    pub fn update_tracks_file_paths_in_place(&self, updates: &[(String, String)]) -> AppResult<u32> {
        if updates.is_empty() {
            return Ok(0);
        }
        let mut conn = self.lock_write()?;
        let tx = conn.transaction()?;
        let mut updated: u32 = 0;
        {
            let mut stmt = tx.prepare("UPDATE local_tracks SET file_path = ?1 WHERE id = ?2")?;
            let mut del_dir_stmt = tx.prepare(
                "DELETE FROM scan_dir_cache
                 WHERE album_id IN (SELECT album_id FROM local_tracks WHERE id = ?1)",
            )?;
            for (track_id, new_file_path) in updates {
                let affected = stmt.execute(params![new_file_path, track_id])?;
                if affected > 0 {
                    del_dir_stmt.execute(params![track_id])?;
                }
                updated = updated.saturating_add(affected as u32);
            }
        }
        tx.commit()?;
        Ok(updated)
    }

    pub fn update_tracks_tags_in_place(
        &self,
        album_id: &str,
        updates: &[(String, u32, u32, String, String)],
    ) -> AppResult<u32> {
        if updates.is_empty() {
            return Ok(0);
        }
        let mut conn = self.lock_write()?;
        let tx = conn.transaction()?;
        let mut updated: u32 = 0;
        {
            let mut stmt = tx.prepare(
                "UPDATE local_tracks
                 SET disc_no = ?1, track_no = ?2, title = ?3, artist = ?4
                 WHERE id = ?5 AND album_id = ?6",
            )?;
            for (track_id, disc_no, track_no, title, artist) in updates {
                let affected = stmt.execute(params![
                    (*disc_no).max(1) as i64,
                    (*track_no).max(1) as i64,
                    title,
                    artist,
                    track_id,
                    album_id,
                ])?;
                updated = updated.saturating_add(affected as u32);
            }
        }
        if updated > 0 {
            tx.execute(
                "DELETE FROM scan_dir_cache WHERE album_id = ?1",
                params![album_id],
            )?;
        }
        tx.commit()?;
        Ok(updated)
    }

    fn row_to_track(row: &rusqlite::Row<'_>) -> rusqlite::Result<LocalTrack> {
        let disc: i64 = row.get(2)?;
        let track_no: i64 = row.get(3)?;
        let sr: i64 = row.get(12)?;
        let bd: i64 = row.get(13)?;
        let ch: i64 = row.get(14)?;
        let br: i64 = row.get(15)?;
        let fav: i64 = row.get(16)?;
        let cover_path: Option<String> = row.get(17)?;
        let cover_thumb_path =
            crate::artwork::thumb_cache::resolve_fast_or_warm_thumb_320(cover_path.as_deref());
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
            cover_path,
            cover_thumb_path,
            composer: row.get(18)?,
        })
    }

    pub fn get_album_tracks(&self, album_id: &str) -> AppResult<Vec<LocalTrack>> {
        self.with_read_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT lt.id, lt.album_id, lt.disc_no, lt.track_no, lt.title, lt.artist,
                        lt.file_path, lt.cue_path, lt.start_secs, lt.end_secs, lt.duration_secs,
                        lt.format, lt.sample_rate, lt.bit_depth, lt.channels, lt.bitrate_kbps,
                        lt.is_favorite, la.cover_path, lt.composer
                 FROM local_tracks lt
                 LEFT JOIN local_albums la ON la.id = lt.album_id
                 WHERE lt.album_id = ?1
                 ORDER BY lt.disc_no ASC, lt.track_no ASC, lt.title COLLATE NOCASE ASC",
            )?;
            let rows = stmt.query_map(params![album_id], Self::row_to_track)?;
            let mut tracks = Vec::new();
            for row in rows {
                tracks.push(row?);
            }
            Ok(tracks)
        })
    }

    pub fn get_local_track(&self, id: &str) -> AppResult<Option<LocalTrack>> {
        self.with_read_conn(|conn| {
            let track = conn
                .query_row(
                    "SELECT lt.id, lt.album_id, lt.disc_no, lt.track_no, lt.title, lt.artist,
                            lt.file_path, lt.cue_path, lt.start_secs, lt.end_secs, lt.duration_secs,
                            lt.format, lt.sample_rate, lt.bit_depth, lt.channels, lt.bitrate_kbps,
                            lt.is_favorite, la.cover_path, lt.composer
                     FROM local_tracks lt
                     LEFT JOIN local_albums la ON la.id = lt.album_id
                     WHERE lt.id = ?1",
                    params![id],
                    Self::row_to_track,
                )
                .optional()?;
            Ok(track)
        })
    }

    pub fn list_favorite_tracks(&self) -> AppResult<Vec<LocalTrack>> {
        self.with_read_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT lt.id, lt.album_id, lt.disc_no, lt.track_no, lt.title, lt.artist,
                        lt.file_path, lt.cue_path, lt.start_secs, lt.end_secs, lt.duration_secs,
                        lt.format, lt.sample_rate, lt.bit_depth, lt.channels, lt.bitrate_kbps,
                        lt.is_favorite, la.cover_path, lt.composer
                 FROM local_tracks lt
                 LEFT JOIN local_albums la ON la.id = lt.album_id
                 WHERE lt.is_favorite = 1
                 ORDER BY lt.artist COLLATE NOCASE ASC, lt.title COLLATE NOCASE ASC",
            )?;
            let rows = stmt.query_map([], Self::row_to_track)?;
            let mut tracks = Vec::new();
            for row in rows {
                tracks.push(row?);
            }
            Ok(tracks)
        })
    }

    pub fn list_all_local_tracks(
        &self,
        query: Option<&str>,
        limit: Option<u32>,
    ) -> AppResult<Vec<LocalTrack>> {
        let mut sql = String::from(
            "SELECT lt.id, lt.album_id, lt.disc_no, lt.track_no, lt.title, lt.artist,
                    lt.file_path, lt.cue_path, lt.start_secs, lt.end_secs, lt.duration_secs,
                    lt.format, lt.sample_rate, lt.bit_depth, lt.channels, lt.bitrate_kbps,
                    lt.is_favorite, la.cover_path, lt.composer
             FROM local_tracks lt
             LEFT JOIN local_albums la ON la.id = lt.album_id",
        );
        let mut bind_params: Vec<rusqlite::types::Value> = Vec::new();

        if let Some(q) = query.map(str::trim).filter(|s| !s.is_empty()) {
            let pattern = format!("%{}%", q.to_lowercase());
            let idx = bind_params.len() + 1;
            bind_params.push(rusqlite::types::Value::Text(pattern));
            sql.push_str(&format!(
                " WHERE (LOWER(lt.title) LIKE ?{idx}
                      OR LOWER(lt.artist) LIKE ?{idx}
                      OR LOWER(lt.composer) LIKE ?{idx}
                      OR LOWER(lt.file_path) LIKE ?{idx}
                      OR LOWER(COALESCE(la.title, '')) LIKE ?{idx}
                      OR LOWER(COALESCE(la.composer, '')) LIKE ?{idx}
                      OR LOWER(COALESCE(la.label, '')) LIKE ?{idx}
                      OR LOWER(COALESCE(la.catalog_no, '')) LIKE ?{idx}
                      OR (COALESCE(la.release_year, 0) > 0 AND CAST(la.release_year AS TEXT) LIKE ?{idx}))"
            ));
        }

        sql.push_str(
            " ORDER BY lt.album_id ASC, lt.disc_no ASC, lt.track_no ASC, lt.title COLLATE NOCASE ASC",
        );

        if let Some(lim) = limit.filter(|&n| n > 0) {
            let idx = bind_params.len() + 1;
            bind_params.push(rusqlite::types::Value::Integer(lim as i64));
            sql.push_str(&format!(" LIMIT ?{idx}"));
        }

        self.with_read_conn(|conn| {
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
        })
    }

    pub fn toggle_track_favorite(&self, id: &str) -> AppResult<bool> {
        let conn = self.lock_write()?;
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
        Ok(next)
    }

    pub fn count_library(&self) -> AppResult<(u32, u32)> {
        self.with_read_conn(|conn| {
            let albums: i64 =
                conn.query_row("SELECT COUNT(1) FROM local_albums", [], |r| r.get(0))?;
            let tracks: i64 =
                conn.query_row("SELECT COUNT(1) FROM local_tracks", [], |r| r.get(0))?;
            Ok((albums.max(0) as u32, tracks.max(0) as u32))
        })
    }

    pub fn set_albums_favorite_batch(
        &self,
        album_ids: &[String],
        favorite: bool,
    ) -> AppResult<u32> {
        if album_ids.is_empty() {
            return Ok(0);
        }
        let fav_val: i64 = if favorite { 1 } else { 0 };
        let conn = self.lock_write()?;
        let tx = conn.unchecked_transaction()?;
        let mut updated: u32 = 0;
        {
            let mut stmt =
                tx.prepare("UPDATE local_albums SET is_favorite = ?1 WHERE id = ?2")?;
            let mut seen = std::collections::HashSet::with_capacity(album_ids.len());
            for album_id in album_ids {
                if !seen.insert(album_id.as_str()) {
                    continue;
                }
                let affected = stmt.execute(params![fav_val, album_id])?;
                updated = updated.saturating_add(affected as u32);
            }
        }
        tx.commit()?;
        Ok(updated)
    }

    pub fn set_tracks_favorite_batch(
        &self,
        track_ids: &[String],
        favorite: bool,
    ) -> AppResult<u32> {
        if track_ids.is_empty() {
            return Ok(0);
        }
        let fav_val: i64 = if favorite { 1 } else { 0 };
        let conn = self.lock_write()?;
        let tx = conn.unchecked_transaction()?;
        let mut updated: u32 = 0;
        {
            let mut stmt =
                tx.prepare("UPDATE local_tracks SET is_favorite = ?1 WHERE id = ?2")?;
            let mut seen = std::collections::HashSet::with_capacity(track_ids.len());
            for track_id in track_ids {
                if !seen.insert(track_id.as_str()) {
                    continue;
                }
                let affected = stmt.execute(params![fav_val, track_id])?;
                updated = updated.saturating_add(affected as u32);
            }
        }
        tx.commit()?;
        Ok(updated)
    }

    pub fn delete_local_albums_batch(&self, album_ids: &[String]) -> AppResult<u32> {
        if album_ids.is_empty() {
            return Ok(0);
        }
        let conn = self.lock_write()?;
        let tx = conn.unchecked_transaction()?;
        let mut deleted: u32 = 0;
        {
            let mut del_playlist_tracks = tx.prepare(
                "DELETE FROM playlist_tracks
                 WHERE track_id IN (SELECT id FROM local_tracks WHERE album_id = ?1)",
            )?;
            let mut del_track_bookmarks = tx.prepare(
                "DELETE FROM track_bookmarks
                 WHERE track_id IN (SELECT id FROM local_tracks WHERE album_id = ?1)",
            )?;
            let mut del_tracks = tx.prepare("DELETE FROM local_tracks WHERE album_id = ?1")?;
            let mut del_cover_attempts =
                tx.prepare("DELETE FROM cover_fetch_attempts WHERE album_id = ?1")?;
            let mut del_scan_dir_cache =
                tx.prepare("DELETE FROM scan_dir_cache WHERE album_id = ?1")?;
            let mut del_albums = tx.prepare("DELETE FROM local_albums WHERE id = ?1")?;
            let mut seen = std::collections::HashSet::with_capacity(album_ids.len());

            for album_id in album_ids {
                if !seen.insert(album_id.as_str()) {
                    continue;
                }
                del_playlist_tracks.execute(params![album_id])?;
                del_track_bookmarks.execute(params![album_id])?;
                del_tracks.execute(params![album_id])?;
                del_cover_attempts.execute(params![album_id])?;
                del_scan_dir_cache.execute(params![album_id])?;
                let _ = crate::audio::history::delete_album_play_stat(&tx, album_id);
                let _ = crate::audio::history::delete_track_play_stats_by_album(&tx, album_id);
                let affected = del_albums.execute(params![album_id])?;
                deleted = deleted.saturating_add(affected as u32);
            }
        }
        tx.commit()?;
        Ok(deleted)
    }

    // -------------------------------------------------------------------------
    // Playlists
    // -------------------------------------------------------------------------

    pub fn list_playlists(&self) -> AppResult<Vec<Playlist>> {
        self.with_read_conn(|conn| {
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
        })
    }

    pub fn create_playlist(&self, name: &str) -> AppResult<Playlist> {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return Err(AppError::InvalidInput("歌单名称不能为空".to_string()));
        }
        let id = Uuid::new_v4().to_string();
        let now = Utc::now().timestamp();
        let conn = self.lock_write()?;
        conn.execute(
            "INSERT INTO playlists (id, name, created_at) VALUES (?1, ?2, ?3)",
            params![id, trimmed, now],
        )?;
        Ok(Playlist {
            id,
            name: trimmed.to_string(),
            track_count: 0,
            created_at: now,
        })
    }

    pub fn delete_playlist(&self, playlist_id: &str) -> AppResult<()> {
        let conn = self.lock_write()?;
        conn.execute("DELETE FROM playlists WHERE id = ?1", params![playlist_id])?;
        Ok(())
    }

    pub fn add_to_playlist(&self, playlist_id: &str, track_id: &str) -> AppResult<()> {
        let now = Utc::now().timestamp();
        let conn = self.lock_write()?;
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
        Ok(())
    }

    pub fn remove_from_playlist(&self, playlist_id: &str, track_id: &str) -> AppResult<()> {
        let conn = self.lock_write()?;
        conn.execute(
            "DELETE FROM playlist_tracks WHERE playlist_id = ?1 AND track_id = ?2",
            params![playlist_id, track_id],
        )?;
        Ok(())
    }

    pub fn get_playlist_tracks(&self, playlist_id: &str) -> AppResult<Vec<LocalTrack>> {
        self.with_read_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT lt.id, lt.album_id, lt.disc_no, lt.track_no, lt.title, lt.artist,
                        lt.file_path, lt.cue_path, lt.start_secs, lt.end_secs, lt.duration_secs,
                        lt.format, lt.sample_rate, lt.bit_depth, lt.channels, lt.bitrate_kbps,
                        lt.is_favorite, la.cover_path, lt.composer
                 FROM local_tracks lt
                 INNER JOIN playlist_tracks pt ON pt.track_id = lt.id
                 LEFT JOIN local_albums la ON la.id = lt.album_id
                 WHERE pt.playlist_id = ?1
                 ORDER BY pt.position ASC, pt.added_at ASC",
            )?;
            let rows = stmt.query_map(params![playlist_id], Self::row_to_track)?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row?);
            }
            Ok(out)
        })
    }

    pub fn add_tracks_to_playlist_batch(
        &self,
        playlist_id: &str,
        track_ids: &[String],
    ) -> AppResult<u32> {
        let now = Utc::now().timestamp();
        let conn = self.lock_write()?;
        let tx = conn.unchecked_transaction()?;

        let playlist_exists: Option<i64> = tx
            .query_row(
                "SELECT 1 FROM playlists WHERE id = ?1",
                params![playlist_id],
                |r| r.get(0),
            )
            .optional()?;
        if playlist_exists.is_none() {
            return Err(AppError::NotFound(format!(
                "Playlist {playlist_id} not found"
            )));
        }
        if track_ids.is_empty() {
            tx.commit()?;
            return Ok(0);
        }

        let max_pos: i64 = tx.query_row(
            "SELECT COALESCE(MAX(position), 0) FROM playlist_tracks WHERE playlist_id = ?1",
            params![playlist_id],
            |r| r.get(0),
        )?;
        let mut pos = max_pos + 1;
        let mut added: u32 = 0;

        {
            let mut check_track_stmt =
                tx.prepare("SELECT 1 FROM local_tracks WHERE id = ?1")?;
            let mut insert_stmt = tx.prepare(
                "INSERT OR IGNORE INTO playlist_tracks (playlist_id, track_id, position, added_at)
                 VALUES (?1, ?2, ?3, ?4)",
            )?;

            for track_id in track_ids {
                let track_exists: Option<i64> = check_track_stmt
                    .query_row(params![track_id], |r| r.get(0))
                    .optional()?;
                if track_exists.is_none() {
                    continue;
                }
                let rows_affected =
                    insert_stmt.execute(params![playlist_id, track_id, pos, now])?;
                if rows_affected > 0 {
                    pos += 1;
                    added = added.saturating_add(rows_affected as u32);
                }
            }
        }

        tx.commit()?;
        Ok(added)
    }

    pub fn remove_tracks_from_playlist_batch(
        &self,
        playlist_id: &str,
        track_ids: &[String],
    ) -> AppResult<u32> {
        if track_ids.is_empty() {
            return Ok(0);
        }
        let conn = self.lock_write()?;
        let tx = conn.unchecked_transaction()?;
        let mut removed: u32 = 0;

        {
            let mut del_stmt = tx.prepare(
                "DELETE FROM playlist_tracks WHERE playlist_id = ?1 AND track_id = ?2",
            )?;
            for track_id in track_ids {
                let affected = del_stmt.execute(params![playlist_id, track_id])?;
                removed = removed.saturating_add(affected as u32);
            }
        }

        let mut remaining: Vec<(String, i64)> = Vec::new();
        {
            let mut sel_stmt = tx.prepare(
                "SELECT track_id, position
                 FROM playlist_tracks
                 WHERE playlist_id = ?1
                 ORDER BY position ASC, added_at ASC, rowid ASC",
            )?;
            let rows = sel_stmt.query_map(params![playlist_id], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
            })?;
            for row in rows {
                remaining.push(row?);
            }
        }

        {
            let mut upd_stmt = tx.prepare(
                "UPDATE playlist_tracks SET position = ?1 WHERE playlist_id = ?2 AND track_id = ?3",
            )?;
            for (idx, (tid, old_pos)) in remaining.iter().enumerate() {
                let new_pos = (idx + 1) as i64;
                if *old_pos != new_pos {
                    upd_stmt.execute(params![new_pos, playlist_id, tid])?;
                }
            }
        }

        tx.commit()?;
        Ok(removed)
    }

    pub fn rename_playlist(&self, playlist_id: &str, new_name: &str) -> AppResult<Playlist> {
        let trimmed = new_name.trim();
        if trimmed.is_empty() {
            return Err(AppError::InvalidInput("歌单名称不能为空".to_string()));
        }
        let conn = self.lock_write()?;
        let tx = conn.unchecked_transaction()?;
        let changed = tx.execute(
            "UPDATE playlists SET name = ?1 WHERE id = ?2",
            params![trimmed, playlist_id],
        )?;
        if changed == 0 {
            return Err(AppError::NotFound(format!(
                "Playlist {playlist_id} not found"
            )));
        }
        let playlist = tx.query_row(
            "SELECT p.id, p.name, p.created_at,
                    (SELECT COUNT(1) FROM playlist_tracks pt WHERE pt.playlist_id = p.id) AS track_count
             FROM playlists p
             WHERE p.id = ?1",
            params![playlist_id],
            |row| {
                let count: i64 = row.get(3)?;
                Ok(Playlist {
                    id: row.get(0)?,
                    name: row.get(1)?,
                    created_at: row.get(2)?,
                    track_count: count.max(0) as u32,
                })
            },
        )?;
        tx.commit()?;
        Ok(playlist)
    }

    pub fn replace_playlist_track_order(
        &self,
        playlist_id: &str,
        ordered_track_ids: &[String],
    ) -> AppResult<u32> {
        let conn = self.lock_write()?;
        let tx = conn.unchecked_transaction()?;

        let mut existing_order: Vec<String> = Vec::new();
        let mut existing_added_at: HashMap<String, i64> = HashMap::new();
        {
            let mut stmt = tx.prepare(
                "SELECT track_id, added_at
                 FROM playlist_tracks
                 WHERE playlist_id = ?1
                 ORDER BY position ASC, added_at ASC, rowid ASC",
            )?;
            let rows = stmt.query_map(params![playlist_id], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
            })?;
            for row in rows {
                let (tid, added_at) = row?;
                if existing_added_at.insert(tid.clone(), added_at).is_none() {
                    existing_order.push(tid);
                }
            }
        }

        if existing_order.is_empty() {
            tx.commit()?;
            return Ok(0);
        }

        let mut final_order: Vec<String> = Vec::with_capacity(existing_order.len());
        let mut placed = std::collections::HashSet::with_capacity(existing_order.len());

        for tid in ordered_track_ids {
            if existing_added_at.contains_key(tid.as_str()) && placed.insert(tid.clone()) {
                final_order.push(tid.clone());
            }
        }

        for tid in existing_order {
            if placed.insert(tid.clone()) {
                final_order.push(tid);
            }
        }

        let mut updated: u32 = 0;
        {
            let mut upd_stmt = tx.prepare(
                "UPDATE playlist_tracks SET position = ?1 WHERE playlist_id = ?2 AND track_id = ?3",
            )?;
            for (idx, tid) in final_order.iter().enumerate() {
                let pos = (idx + 1) as i64;
                let affected = upd_stmt.execute(params![pos, playlist_id, tid])?;
                updated = updated.saturating_add(affected as u32);
            }
        }

        tx.commit()?;
        Ok(updated)
    }

    pub fn deduplicate_playlist_tracks(&self, playlist_id: &str) -> AppResult<u32> {
        let conn = self.lock_write()?;
        let tx = conn.unchecked_transaction()?;

        let orphan_removed = tx.execute(
            "DELETE FROM playlist_tracks
             WHERE playlist_id = ?1
               AND track_id NOT IN (SELECT id FROM local_tracks)",
            params![playlist_id],
        )?;
        let mut removed: u32 = orphan_removed as u32;

        let mut survivors: Vec<(i64, i64)> = Vec::new();
        let mut dup_rowids: Vec<i64> = Vec::new();
        {
            let mut stmt = tx.prepare(
                "SELECT rowid, track_id, position
                 FROM playlist_tracks
                 WHERE playlist_id = ?1
                 ORDER BY position ASC, added_at ASC, rowid ASC",
            )?;
            let rows = stmt.query_map(params![playlist_id], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)?,
                ))
            })?;
            let mut seen_tracks = std::collections::HashSet::new();
            for row in rows {
                let (rowid, track_id, old_pos) = row?;
                if seen_tracks.insert(track_id) {
                    survivors.push((rowid, old_pos));
                } else {
                    dup_rowids.push(rowid);
                }
            }
        }

        if !dup_rowids.is_empty() {
            let mut del_dup = tx.prepare("DELETE FROM playlist_tracks WHERE rowid = ?1")?;
            for rowid in dup_rowids {
                let affected = del_dup.execute(params![rowid])?;
                removed = removed.saturating_add(affected as u32);
            }
        }

        {
            let mut upd_pos =
                tx.prepare("UPDATE playlist_tracks SET position = ?1 WHERE rowid = ?2")?;
            for (idx, (rowid, old_pos)) in survivors.iter().enumerate() {
                let new_pos = (idx + 1) as i64;
                if *old_pos != new_pos {
                    upd_pos.execute(params![new_pos, rowid])?;
                }
            }
        }

        tx.commit()?;
        Ok(removed)
    }

    pub fn delete_playlists_batch(&self, playlist_ids: &[String]) -> AppResult<u32> {
        if playlist_ids.is_empty() {
            return Ok(0);
        }
        let conn = self.lock_write()?;
        let tx = conn.unchecked_transaction()?;
        let mut deleted: u32 = 0;
        {
            let mut del_tracks =
                tx.prepare("DELETE FROM playlist_tracks WHERE playlist_id = ?1")?;
            let mut del_playlists = tx.prepare("DELETE FROM playlists WHERE id = ?1")?;
            let mut seen = std::collections::HashSet::with_capacity(playlist_ids.len());

            for playlist_id in playlist_ids {
                if !seen.insert(playlist_id.as_str()) {
                    continue;
                }
                del_tracks.execute(params![playlist_id])?;
                let affected = del_playlists.execute(params![playlist_id])?;
                deleted = deleted.saturating_add(affected as u32);
            }
        }
        tx.commit()?;
        Ok(deleted)
    }

    // -------------------------------------------------------------------------
    // Dynamic Smart Collections (`smart_playlists`)
    // -------------------------------------------------------------------------

    fn normalize_smart_playlist_sort_order(raw: Option<&str>) -> String {
        match raw
            .map(str::trim)
            .unwrap_or("recent")
            .to_ascii_lowercase()
            .as_str()
        {
            "drdesc" => "drDesc".to_string(),
            "qualitydesc" => "qualityDesc".to_string(),
            "oldestadded" => "oldestAdded".to_string(),
            "mostplayed" => "mostPlayed".to_string(),
            "title" => "title".to_string(),
            _ => "recent".to_string(),
        }
    }

    fn sanitize_smart_playlist_rules(rules: &SmartPlaylistRules) -> SmartPlaylistRules {
        let formats: Vec<String> = rules
            .formats
            .iter()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        SmartPlaylistRules {
            formats,
            min_sample_rate: rules.min_sample_rate,
            min_bit_depth: rules.min_bit_depth,
            min_dr: rules.min_dr.map(|v| v.min(24)),
            master_hires_or_dsd: rules.master_hires_or_dsd,
            composer_keyword: rules
                .composer_keyword
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string),
            label_keyword: rules
                .label_keyword
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string),
            year_from: rules.year_from.filter(|&y| y > 0),
            year_to: rules.year_to.filter(|&y| y > 0),
            favorites_only: rules.favorites_only,
            unplayed_only: rules.unplayed_only,
            unplayed_older_than_days: rules.unplayed_older_than_days,
            min_play_count: rules.min_play_count,
            played_within_days: rules.played_within_days,
            limit: rules.limit.filter(|&n| n > 0),
        }
    }

    fn row_to_smart_playlist(row: &rusqlite::Row<'_>) -> rusqlite::Result<SmartPlaylistRecord> {
        let rules_json: String = row.get(2)?;
        let sort_order_raw: String = row.get(3)?;
        let is_builtin: i64 = row.get(4)?;
        let rules: SmartPlaylistRules = serde_json::from_str(&rules_json).unwrap_or_default();
        Ok(SmartPlaylistRecord {
            id: row.get(0)?,
            name: row.get(1)?,
            rules,
            sort_order: Self::normalize_smart_playlist_sort_order(Some(&sort_order_raw)),
            is_builtin: is_builtin != 0,
            created_at: row.get(5)?,
            updated_at: row.get(6)?,
        })
    }

    fn is_album_dsd(album: &LocalAlbum) -> bool {
        if album.sample_rate >= 2_822_400 {
            return true;
        }
        let badge = album.format_badge.to_ascii_lowercase();
        badge.contains("dsd")
            || badge.contains("dsf")
            || badge.contains("dff")
            || badge.contains("sacd")
    }

    fn is_album_master_hires_or_dsd(album: &LocalAlbum) -> bool {
        (album.bit_depth >= 24 && album.sample_rate >= 96_000) || Self::is_album_dsd(album)
    }

    fn album_quality_rank(album: &LocalAlbum) -> (u8, u32, u16) {
        let dsd_tier = if Self::is_album_dsd(album) { 1u8 } else { 0u8 };
        (dsd_tier, album.sample_rate, album.bit_depth)
    }

    fn album_matches_smart_rules(
        album: &LocalAlbum,
        track_formats: Option<&[String]>,
        play_count: u32,
        last_played_at: i64,
        rules: &SmartPlaylistRules,
        now: i64,
    ) -> bool {
        let active_formats: Vec<String> = rules
            .formats
            .iter()
            .map(|s| s.trim().to_lowercase())
            .filter(|s| !s.is_empty())
            .collect();
        if !active_formats.is_empty() {
            let badge_lower = album.format_badge.to_lowercase();
            let matched_fmt = active_formats.iter().any(|needle| {
                if badge_lower.contains(needle) {
                    return true;
                }
                if needle == "dsd" && Self::is_album_dsd(album) {
                    return true;
                }
                if let Some(tfmts) = track_formats {
                    if tfmts.iter().any(|tf| {
                        let tf_lower = tf.to_lowercase();
                        tf_lower.contains(needle)
                            || (needle == "dsd"
                                && (tf_lower.contains("dsf")
                                    || tf_lower.contains("dff")
                                    || tf_lower.contains("sacd")))
                    }) {
                        return true;
                    }
                }
                false
            });
            if !matched_fmt {
                return false;
            }
        }

        if let Some(min_sr) = rules.min_sample_rate {
            if album.sample_rate < min_sr {
                return false;
            }
        }

        if let Some(min_bd) = rules.min_bit_depth {
            if album.bit_depth < min_bd {
                return false;
            }
        }

        if let Some(min_dr) = rules.min_dr {
            if album.official_dr < min_dr {
                return false;
            }
        }

        if rules.master_hires_or_dsd && !Self::is_album_master_hires_or_dsd(album) {
            return false;
        }

        if let Some(kw) = rules
            .composer_keyword
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let needle = kw.to_lowercase();
            if !album.composer.to_lowercase().contains(&needle) {
                return false;
            }
        }

        if let Some(kw) = rules
            .label_keyword
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let needle = kw.to_lowercase();
            let label_hit = album.label.to_lowercase().contains(&needle);
            let catalog_hit = album.catalog_no.to_lowercase().contains(&needle);
            if !label_hit && !catalog_hit {
                return false;
            }
        }

        if let Some(y_from) = rules.year_from.filter(|&y| y > 0) {
            if album.release_year == 0 || album.release_year < y_from {
                return false;
            }
        }

        if let Some(y_to) = rules.year_to.filter(|&y| y > 0) {
            if album.release_year == 0 || album.release_year > y_to {
                return false;
            }
        }

        if rules.favorites_only && !album.is_favorite {
            return false;
        }

        if rules.unplayed_only && play_count > 0 {
            return false;
        }

        if let Some(days) = rules.unplayed_older_than_days {
            let cutoff = now.saturating_sub(i64::from(days).saturating_mul(86_400));
            if play_count > 0 || album.added_at > cutoff {
                return false;
            }
        }

        if let Some(min_plays) = rules.min_play_count {
            if play_count < min_plays {
                return false;
            }
        }

        if let Some(days) = rules.played_within_days {
            let cutoff = now.saturating_sub(i64::from(days).saturating_mul(86_400));
            if last_played_at <= 0 || last_played_at < cutoff {
                return false;
            }
        }

        true
    }

    pub fn list_smart_playlists(&self) -> AppResult<Vec<SmartPlaylistRecord>> {
        self.with_read_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, name, rules_json, sort_order, is_builtin, created_at, updated_at
                 FROM smart_playlists
                 ORDER BY is_builtin DESC,
                          CASE id
                              WHEN 'builtin-high-dr' THEN 0
                              WHEN 'builtin-master-hires' THEN 1
                              WHEN 'builtin-unplayed-30d' THEN 2
                              WHEN 'builtin-recent-frequent' THEN 3
                              ELSE 99
                          END ASC,
                          created_at DESC,
                          name COLLATE NOCASE ASC",
            )?;
            let rows = stmt.query_map([], Self::row_to_smart_playlist)?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row?);
            }
            Ok(out)
        })
    }

    pub fn upsert_smart_playlist(
        &self,
        req: &SmartPlaylistUpsertRequest,
    ) -> AppResult<SmartPlaylistRecord> {
        let name = req.name.trim();
        if name.is_empty() {
            return Err(AppError::InvalidInput("专题名称不能为空".to_string()));
        }

        let rules = Self::sanitize_smart_playlist_rules(&req.rules);
        let sort_order = Self::normalize_smart_playlist_sort_order(req.sort_order.as_deref());
        let rules_json = serde_json::to_string(&rules)?;
        let now = Utc::now().timestamp();

        let mut conn = self.lock_write()?;
        let tx = conn.transaction()?;

        if let Some(req_id) = req.id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            if req_id.starts_with("builtin-") {
                return Err(AppError::InvalidInput("内置专题不可修改".to_string()));
            }
            let existing: Option<(i64, i64)> = tx
                .query_row(
                    "SELECT is_builtin, created_at FROM smart_playlists WHERE id = ?1",
                    params![req_id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?;

            if let Some((is_builtin, created_at)) = existing {
                if is_builtin != 0 {
                    return Err(AppError::InvalidInput("内置专题不可修改".to_string()));
                }
                tx.execute(
                    "UPDATE smart_playlists
                     SET name = ?1, rules_json = ?2, sort_order = ?3, updated_at = ?4
                     WHERE id = ?5 AND is_builtin = 0",
                    params![name, rules_json, sort_order, now, req_id],
                )?;
                tx.commit()?;
                return Ok(SmartPlaylistRecord {
                    id: req_id.to_string(),
                    name: name.to_string(),
                    rules,
                    sort_order,
                    is_builtin: false,
                    created_at,
                    updated_at: now,
                });
            }
        }

        let new_id = format!("smart-{}", Uuid::new_v4());
        tx.execute(
            "INSERT INTO smart_playlists (
                 id, name, rules_json, sort_order, is_builtin, created_at, updated_at
             ) VALUES (?1, ?2, ?3, ?4, 0, ?5, ?6)",
            params![new_id, name, rules_json, sort_order, now, now],
        )?;
        tx.commit()?;

        Ok(SmartPlaylistRecord {
            id: new_id,
            name: name.to_string(),
            rules,
            sort_order,
            is_builtin: false,
            created_at: now,
            updated_at: now,
        })
    }

    pub fn delete_smart_playlist(&self, smart_id: &str) -> AppResult<bool> {
        let id = smart_id.trim();
        if id.is_empty() {
            return Ok(false);
        }
        let conn = self.lock_write()?;
        let existing: Option<i64> = conn
            .query_row(
                "SELECT is_builtin FROM smart_playlists WHERE id = ?1",
                params![id],
                |row| row.get(0),
            )
            .optional()?;
        match existing {
            None => {
                if id.starts_with("builtin-") {
                    return Err(AppError::InvalidInput("内置专题不可删除".to_string()));
                }
                Ok(false)
            }
            Some(is_builtin) if is_builtin != 0 => {
                Err(AppError::InvalidInput("内置专题不可删除".to_string()))
            }
            Some(_) => {
                let affected = conn.execute(
                    "DELETE FROM smart_playlists WHERE id = ?1 AND is_builtin = 0",
                    params![id],
                )?;
                Ok(affected > 0)
            }
        }
    }

    pub fn evaluate_smart_playlist(&self, smart_id: &str) -> AppResult<SmartPlaylistEvaluation> {
        let id = smart_id.trim();
        if id.is_empty() {
            return Err(AppError::InvalidInput("专题 ID 不能为空".to_string()));
        }

        let now = Utc::now().timestamp();
        self.with_read_conn(|conn| {
            let playlist: SmartPlaylistRecord = conn
                .query_row(
                    "SELECT id, name, rules_json, sort_order, is_builtin, created_at, updated_at
                     FROM smart_playlists
                     WHERE id = ?1",
                    params![id],
                    Self::row_to_smart_playlist,
                )
                .optional()?
                .ok_or_else(|| AppError::NotFound(format!("未找到动态专题: {id}")))?;

            let has_format_filter = playlist.rules.formats.iter().any(|f| !f.trim().is_empty());
            let mut track_formats_by_album: HashMap<String, Vec<String>> = HashMap::new();
            if has_format_filter {
                let mut fmt_stmt = conn.prepare(
                    "SELECT DISTINCT album_id, format
                     FROM local_tracks
                     WHERE TRIM(format) != ''",
                )?;
                let rows = fmt_stmt.query_map([], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })?;
                for row in rows {
                    let (album_id, fmt) = row?;
                    track_formats_by_album.entry(album_id).or_default().push(fmt);
                }
            }

            struct CandidateAlbum {
                album: LocalAlbum,
                play_count: u32,
                last_played_at: i64,
            }

            let mut candidates: Vec<CandidateAlbum> = Vec::new();
            {
                let mut stmt = conn.prepare(
                    "SELECT la.id, la.title, la.artist, la.format_badge, la.sample_rate, la.bit_depth,
                            la.cover_path, la.cover_updated_at, la.folder_path, la.track_count,
                            la.total_duration_secs, la.is_favorite, la.added_at, la.composer,
                            la.label, la.catalog_no, la.release_year, la.official_dr,
                            COALESCE(ps.play_count, 0) AS play_count,
                            COALESCE(ps.last_played_at, 0) AS last_played_at
                     FROM local_albums la
                     LEFT JOIN local_album_play_stats ps ON ps.album_id = la.id",
                )?;
                let rows = stmt.query_map([], |row| {
                    let album = Self::row_to_album(row)?;
                    let raw_play_count: i64 = row.get(18)?;
                    let last_played_at: i64 = row.get(19)?;
                    Ok(CandidateAlbum {
                        album,
                        play_count: raw_play_count.clamp(0, i64::from(u32::MAX)) as u32,
                        last_played_at,
                    })
                })?;
                for row in rows {
                    let cand = row?;
                    let tfmts = track_formats_by_album.get(&cand.album.id).map(Vec::as_slice);
                    if Self::album_matches_smart_rules(
                        &cand.album,
                        tfmts,
                        cand.play_count,
                        cand.last_played_at,
                        &playlist.rules,
                        now,
                    ) {
                        candidates.push(cand);
                    }
                }
            }

            match playlist.sort_order.as_str() {
                "drDesc" => candidates.sort_by(|a, b| {
                    b.album
                        .official_dr
                        .cmp(&a.album.official_dr)
                        .then_with(|| {
                            Self::album_quality_rank(&b.album)
                                .cmp(&Self::album_quality_rank(&a.album))
                        })
                        .then_with(|| b.album.added_at.cmp(&a.album.added_at))
                        .then_with(|| {
                            a.album
                                .title
                                .to_lowercase()
                                .cmp(&b.album.title.to_lowercase())
                        })
                }),
                "qualityDesc" => candidates.sort_by(|a, b| {
                    Self::album_quality_rank(&b.album)
                        .cmp(&Self::album_quality_rank(&a.album))
                        .then_with(|| b.album.official_dr.cmp(&a.album.official_dr))
                        .then_with(|| b.album.added_at.cmp(&a.album.added_at))
                        .then_with(|| {
                            a.album
                                .title
                                .to_lowercase()
                                .cmp(&b.album.title.to_lowercase())
                        })
                }),
                "oldestAdded" => candidates.sort_by(|a, b| {
                    a.album
                        .added_at
                        .cmp(&b.album.added_at)
                        .then_with(|| {
                            a.album
                                .title
                                .to_lowercase()
                                .cmp(&b.album.title.to_lowercase())
                        })
                }),
                "mostPlayed" => candidates.sort_by(|a, b| {
                    b.play_count
                        .cmp(&a.play_count)
                        .then_with(|| b.last_played_at.cmp(&a.last_played_at))
                        .then_with(|| b.album.added_at.cmp(&a.album.added_at))
                        .then_with(|| {
                            a.album
                                .title
                                .to_lowercase()
                                .cmp(&b.album.title.to_lowercase())
                        })
                }),
                "title" => candidates.sort_by(|a, b| {
                    a.album
                        .title
                        .to_lowercase()
                        .cmp(&b.album.title.to_lowercase())
                        .then_with(|| {
                            a.album
                                .artist
                                .to_lowercase()
                                .cmp(&b.album.artist.to_lowercase())
                        })
                }),
                _ => candidates.sort_by(|a, b| {
                    b.album
                        .added_at
                        .cmp(&a.album.added_at)
                        .then_with(|| {
                            a.album
                                .title
                                .to_lowercase()
                                .cmp(&b.album.title.to_lowercase())
                        })
                }),
            }

            if let Some(lim) = playlist.rules.limit.filter(|&n| n > 0) {
                candidates.truncate(lim as usize);
            }

            let albums: Vec<LocalAlbum> = candidates.into_iter().map(|c| c.album).collect();
            let mut tracks: Vec<LocalTrack> = Vec::new();
            let mut total_duration_secs: f64 = 0.0;

            if !albums.is_empty() {
                let mut trk_stmt = conn.prepare(
                    "SELECT lt.id, lt.album_id, lt.disc_no, lt.track_no, lt.title, lt.artist,
                            lt.file_path, lt.cue_path, lt.start_secs, lt.end_secs, lt.duration_secs,
                            lt.format, lt.sample_rate, lt.bit_depth, lt.channels, lt.bitrate_kbps,
                            lt.is_favorite, la.cover_path, lt.composer
                     FROM local_tracks lt
                     LEFT JOIN local_albums la ON la.id = lt.album_id
                     WHERE lt.album_id = ?1
                     ORDER BY lt.disc_no ASC, lt.track_no ASC, lt.title COLLATE NOCASE ASC",
                )?;
                for album in &albums {
                    let rows = trk_stmt.query_map(params![album.id], Self::row_to_track)?;
                    let mut album_tracks_count = 0usize;
                    let mut album_tracks_dur = 0.0_f64;
                    for row in rows {
                        let track = row?;
                        if track.duration_secs.is_finite() && track.duration_secs > 0.0 {
                            album_tracks_dur += track.duration_secs;
                        }
                        tracks.push(track);
                        album_tracks_count += 1;
                    }
                    if album_tracks_count > 0 {
                        total_duration_secs += album_tracks_dur;
                    } else if album.total_duration_secs.is_finite()
                        && album.total_duration_secs > 0.0
                    {
                        total_duration_secs += album.total_duration_secs;
                    }
                }
            }

            Ok(SmartPlaylistEvaluation {
                playlist,
                album_count: albums.len() as u32,
                track_count: tracks.len() as u32,
                total_duration_secs,
                albums,
                tracks,
            })
        })
    }

    // -------------------------------------------------------------------------
    // Site Cache Meta
    // -------------------------------------------------------------------------

    pub fn set_site_cache(
        &self,
        cache_key: &str,
        payload_json: &str,
        fetched_at: i64,
        etag: Option<&str>,
    ) -> AppResult<()> {
        let conn = self.lock_write()?;
        conn.execute(
            "INSERT INTO site_cache_meta (cache_key, payload_json, fetched_at, etag)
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
        self.with_read_conn(|conn| {
            let entry = conn
                .query_row(
                    "SELECT payload_json, fetched_at, etag FROM site_cache_meta WHERE cache_key = ?1",
                    params![cache_key],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )
                .optional()?;
            Ok(entry)
        })
    }

    pub fn delete_site_cache(&self, cache_key: &str) -> AppResult<()> {
        let conn = self.lock_write()?;
        conn.execute(
            "DELETE FROM site_cache_meta WHERE cache_key = ?1",
            params![cache_key],
        )?;
        Ok(())
    }

    pub fn clear_site_cache(&self) -> AppResult<()> {
        let conn = self.lock_write()?;
        conn.execute("DELETE FROM site_cache_meta", [])?;
        Ok(())
    }

    // -------------------------------------------------------------------------
    // DAP Snapshot, DAP Track Meta & Local File Probe Caches
    // -------------------------------------------------------------------------

    pub fn load_dap_snapshot_cache(&self, device_id: &str) -> AppResult<Option<DapLibrarySnapshot>> {
        let raw: Option<String> = self.with_read_conn(|conn| {
            let val = conn
                .query_row(
                    "SELECT snapshot_json FROM dap_snapshot_cache WHERE device_id = ?1",
                    params![device_id],
                    |row| row.get(0),
                )
                .optional()?;
            Ok(val)
        })?;
        match raw {
            Some(json) => match serde_json::from_str::<DapLibrarySnapshot>(&json) {
                Ok(snapshot) => Ok(Some(snapshot)),
                Err(err) => {
                    tracing::warn!(
                        "Ignoring unreadable dap_snapshot_cache entry for {device_id}: {err}"
                    );
                    Ok(None)
                }
            },
            None => Ok(None),
        }
    }

    pub fn save_dap_snapshot_cache(
        &self,
        device_id: &str,
        snapshot: &DapLibrarySnapshot,
    ) -> AppResult<()> {
        let json = serde_json::to_string(snapshot)?;
        let now = Utc::now().timestamp();
        let conn = self.lock_write()?;
        conn.execute(
            "INSERT INTO dap_snapshot_cache (device_id, snapshot_json, updated_at)
             VALUES (?1, ?2, ?3)
             ON CONFLICT(device_id) DO UPDATE SET
                 snapshot_json = excluded.snapshot_json,
                 updated_at = excluded.updated_at",
            params![device_id, json, now],
        )?;
        Ok(())
    }

    pub fn load_dap_track_meta_map(
        &self,
        device_id: &str,
    ) -> AppResult<HashMap<String, CachedDapTrackMeta>> {
        self.with_read_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT cache_key, device_id, sample_rate, bit_depth, channels,
                        duration_secs, bitrate_kbps, cover_path
                 FROM dap_track_meta_cache
                 WHERE device_id = ?1",
            )?;
            let rows = stmt.query_map(params![device_id], |row| {
                let sr: i64 = row.get(2)?;
                let bd: i64 = row.get(3)?;
                let ch: i64 = row.get(4)?;
                let br: i64 = row.get(6)?;
                Ok(CachedDapTrackMeta {
                    cache_key: row.get(0)?,
                    device_id: row.get(1)?,
                    sample_rate: sr.max(0) as u32,
                    bit_depth: bd.max(0) as u16,
                    channels: ch.max(0) as u16,
                    duration_secs: row.get(5)?,
                    bitrate_kbps: br.max(0) as u32,
                    cover_path: row.get(7)?,
                })
            })?;
            let mut map = HashMap::new();
            for row in rows {
                let item = row?;
                map.insert(item.cache_key.clone(), item);
            }
            Ok(map)
        })
    }

    pub fn upsert_dap_track_meta_batch(&self, items: &[CachedDapTrackMeta]) -> AppResult<()> {
        if items.is_empty() {
            return Ok(());
        }
        let now = Utc::now().timestamp();
        let mut conn = self.lock_write()?;
        let tx = conn.transaction()?;
        {
            let mut stmt = tx.prepare(
                "INSERT INTO dap_track_meta_cache (
                     cache_key, device_id, sample_rate, bit_depth, channels,
                     duration_secs, bitrate_kbps, cover_path, updated_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
                 ON CONFLICT(cache_key) DO UPDATE SET
                     device_id = excluded.device_id,
                     sample_rate = excluded.sample_rate,
                     bit_depth = excluded.bit_depth,
                     channels = excluded.channels,
                     duration_secs = excluded.duration_secs,
                     bitrate_kbps = excluded.bitrate_kbps,
                     cover_path = excluded.cover_path,
                     updated_at = excluded.updated_at",
            )?;
            for item in items {
                stmt.execute(params![
                    item.cache_key,
                    item.device_id,
                    item.sample_rate as i64,
                    item.bit_depth as i64,
                    item.channels as i64,
                    item.duration_secs,
                    item.bitrate_kbps as i64,
                    item.cover_path,
                    now,
                ])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    fn sql_in_placeholders(count: usize) -> String {
        use std::fmt::Write as _;
        let mut sql = String::with_capacity(count.saturating_mul(5));
        for idx in 1..=count {
            if idx > 1 {
                sql.push_str(", ");
            }
            let _ = write!(sql, "?{idx}");
        }
        sql
    }

    fn expand_path_lookup_keys(raw: &str) -> Vec<String> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Vec::new();
        }
        let mut out = Vec::with_capacity(4);
        let mut push_unique = |cand: String| {
            if !cand.is_empty() && !out.contains(&cand) {
                out.push(cand);
            }
        };
        push_unique(trimmed.to_string());
        push_unique(Self::normalize_track_path_key(trimmed));

        let p = Path::new(trimmed);
        let resolved = std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
        let resolved_raw = resolved.to_string_lossy();
        let stripped = resolved_raw
            .strip_prefix(r"\\?\UNC\")
            .map(|rest| format!(r"\\{rest}"))
            .unwrap_or_else(|| {
                resolved_raw
                    .strip_prefix(r"\\?\")
                    .unwrap_or(&resolved_raw)
                    .to_string()
            });
        let unified = stripped.replace('\\', "/");
        push_unique(unified.trim_end_matches('/').to_lowercase());

        // Also match scanner.rs::normalize_path_key (ASCII lowercase on Windows) so paths
        // containing non-ASCII uppercase characters hit scanner-persisted keys identically.
        let mut scanner_norm = unified;
        if scanner_norm.len() > 1 && !(scanner_norm.len() == 3 && scanner_norm.ends_with(":/")) {
            while scanner_norm.ends_with('/') && scanner_norm.len() > 1 {
                scanner_norm.pop();
            }
        }
        let scanner_key = if cfg!(target_os = "windows") {
            scanner_norm.to_ascii_lowercase()
        } else {
            scanner_norm
        };
        push_unique(scanner_key);
        out
    }

    pub fn load_local_probe_cache_map(&self) -> AppResult<HashMap<String, (u64, i64, String)>> {
        self.with_read_conn(|conn| {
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
            Ok(map)
        })
    }

    pub fn load_probe_file_sizes_map(&self) -> AppResult<HashMap<String, u64>> {
        self.with_read_conn(|conn| {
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
                let (file_path, size_bytes) = row?;
                map.insert(file_path, size_bytes);
            }
            Ok(map)
        })
    }

    pub fn load_probe_file_sizes_for_paths(
        &self,
        paths: &[String],
    ) -> AppResult<HashMap<String, u64>> {
        if paths.is_empty() {
            return Ok(HashMap::new());
        }
        let mut candidate_keys: Vec<String> = Vec::with_capacity(paths.len() * 2);
        let mut candidate_to_callers: HashMap<String, Vec<usize>> =
            HashMap::with_capacity(paths.len() * 2);
        let mut path_variants: Vec<Vec<String>> = Vec::with_capacity(paths.len());

        for (idx, raw) in paths.iter().enumerate() {
            let variants = Self::expand_path_lookup_keys(raw);
            for cand in &variants {
                match candidate_to_callers.get_mut(cand) {
                    Some(callers) => {
                        if callers.last().copied() != Some(idx) {
                            callers.push(idx);
                        }
                    }
                    None => {
                        candidate_keys.push(cand.clone());
                        candidate_to_callers.insert(cand.clone(), vec![idx]);
                    }
                }
            }
            path_variants.push(variants);
        }
        if candidate_keys.is_empty() {
            return Ok(HashMap::new());
        }

        self.with_read_conn(|conn| {
            let mut map: HashMap<String, u64> = HashMap::with_capacity(paths.len() * 2);
            for chunk in candidate_keys.chunks(SQL_IN_CHUNK_SIZE) {
                let placeholders = Self::sql_in_placeholders(chunk.len());
                let sql = format!(
                    "SELECT file_path, size_bytes
                     FROM local_file_probe_cache
                     WHERE file_path IN ({placeholders})"
                );
                let mut stmt = conn.prepare(&sql)?;
                let rows = stmt.query_map(rusqlite::params_from_iter(chunk.iter()), |row| {
                    let db_path: String = row.get(0)?;
                    let size_bytes: i64 = row.get(1)?;
                    Ok((db_path, size_bytes.max(0) as u64))
                })?;
                for row in rows {
                    let (db_path, sz) = row?;
                    if let Some(caller_indices) = candidate_to_callers.get(&db_path) {
                        for &idx in caller_indices {
                            let raw = &paths[idx];
                            if !raw.is_empty() {
                                map.insert(raw.clone(), sz);
                            }
                            for variant in &path_variants[idx] {
                                map.insert(variant.clone(), sz);
                            }
                        }
                    }
                    map.insert(db_path, sz);
                }
            }
            Ok(map)
        })
    }

    pub fn load_local_probe_cache_for_paths(
        &self,
        paths: &[String],
    ) -> AppResult<HashMap<String, (u64, i64, String)>> {
        if paths.is_empty() {
            return Ok(HashMap::new());
        }
        let mut candidate_keys: Vec<String> = Vec::with_capacity(paths.len() * 2);
        let mut seen_candidates = std::collections::HashSet::with_capacity(paths.len() * 2);
        for raw in paths {
            for cand in Self::expand_path_lookup_keys(raw) {
                if seen_candidates.insert(cand.clone()) {
                    candidate_keys.push(cand);
                }
            }
        }
        if candidate_keys.is_empty() {
            return Ok(HashMap::new());
        }

        self.with_read_conn(|conn| {
            let mut map: HashMap<String, (u64, i64, String)> =
                HashMap::with_capacity(paths.len());
            for chunk in candidate_keys.chunks(SQL_IN_CHUNK_SIZE) {
                let placeholders = Self::sql_in_placeholders(chunk.len());
                let sql = format!(
                    "SELECT file_path, size_bytes, modified_at, meta_json
                     FROM local_file_probe_cache
                     WHERE file_path IN ({placeholders})"
                );
                let mut stmt = conn.prepare(&sql)?;
                let rows = stmt.query_map(rusqlite::params_from_iter(chunk.iter()), |row| {
                    let db_path: String = row.get(0)?;
                    let size_bytes: i64 = row.get(1)?;
                    let modified_at: i64 = row.get(2)?;
                    let meta_json: String = row.get(3)?;
                    Ok((db_path, (size_bytes.max(0) as u64, modified_at, meta_json)))
                })?;
                for row in rows {
                    let (db_path, entry) = row?;
                    let norm_cache_key = Self::normalize_cache_path_key(Path::new(&db_path));
                    if !norm_cache_key.is_empty() && norm_cache_key != db_path {
                        map.entry(norm_cache_key).or_insert_with(|| entry.clone());
                    }
                    let norm_track_key = Self::normalize_track_path_key(&db_path);
                    if !norm_track_key.is_empty() && norm_track_key != db_path {
                        map.entry(norm_track_key).or_insert_with(|| entry.clone());
                    }
                    map.insert(db_path, entry);
                }
            }
            Ok(map)
        })
    }

    pub fn upsert_local_probe_cache_batch(
        &self,
        entries: &[(String, u64, i64, String)],
    ) -> AppResult<()> {
        if entries.is_empty() {
            return Ok(());
        }
        let mut conn = self.lock_write()?;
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

    pub fn invalidate_probe_cache_paths(&self, paths: &[String]) -> AppResult<usize> {
        if paths.is_empty() {
            return Ok(0);
        }
        let mut keys = std::collections::HashSet::with_capacity(paths.len() * 2);
        let mut dir_keys = std::collections::HashSet::with_capacity(paths.len() * 2);
        for raw in paths {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                continue;
            }
            for key in Self::expand_path_lookup_keys(trimmed) {
                dir_keys.insert(key.clone());
                keys.insert(key);
            }
            if let Some(parent) = Path::new(trimmed).parent() {
                let parent_str = parent.to_string_lossy();
                if !parent_str.trim().is_empty() {
                    for dir_key in Self::expand_path_lookup_keys(&parent_str) {
                        dir_keys.insert(dir_key);
                    }
                }
            }
        }
        if keys.is_empty() {
            return Ok(0);
        }
        let mut conn = self.lock_write()?;
        let tx = conn.transaction()?;
        let mut removed = 0usize;
        {
            let mut stmt =
                tx.prepare("DELETE FROM local_file_probe_cache WHERE file_path = ?1")?;
            for key in &keys {
                let affected = stmt.execute(params![key])?;
                removed = removed.saturating_add(affected);
            }
        }
        if !dir_keys.is_empty() {
            let mut dir_stmt =
                tx.prepare("DELETE FROM scan_dir_cache WHERE dir_key = ?1")?;
            for dir_key in &dir_keys {
                dir_stmt.execute(params![dir_key])?;
            }
        }
        tx.commit()?;
        Ok(removed)
    }

    // -------------------------------------------------------------------------
    // Directory-Level Incremental Scan Fingerprint Cache (`scan_dir_cache`)
    // -------------------------------------------------------------------------

    pub fn load_scan_dir_cache_map(&self) -> AppResult<HashMap<String, (String, String, i64)>> {
        self.with_read_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT dir_key, album_id, fingerprint, rule_epoch
                 FROM scan_dir_cache",
            )?;
            let rows = stmt.query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    (
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, i64>(3)?,
                    ),
                ))
            })?;
            let mut map = HashMap::new();
            for row in rows {
                let (dir_key, entry) = row?;
                map.insert(dir_key, entry);
            }
            Ok(map)
        })
    }

    pub fn upsert_scan_dir_cache_batch(
        &self,
        entries: &[(String, String, String, i64)],
    ) -> AppResult<()> {
        if entries.is_empty() {
            return Ok(());
        }
        let now = Utc::now().timestamp();
        let mut conn = self.lock_write()?;
        let tx = conn.transaction()?;
        {
            let mut stmt = tx.prepare(
                "INSERT INTO scan_dir_cache (dir_key, album_id, fingerprint, rule_epoch, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(dir_key) DO UPDATE SET
                     album_id = excluded.album_id,
                     fingerprint = excluded.fingerprint,
                     rule_epoch = excluded.rule_epoch,
                     updated_at = excluded.updated_at",
            )?;
            for (dir_key, album_id, fingerprint, rule_epoch) in entries {
                let trimmed_key = dir_key.trim();
                let trimmed_album = album_id.trim();
                if trimmed_key.is_empty() || trimmed_album.is_empty() {
                    continue;
                }
                stmt.execute(params![
                    trimmed_key,
                    trimmed_album,
                    fingerprint,
                    rule_epoch,
                    now,
                ])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn delete_scan_dir_cache_by_album_ids(&self, album_ids: &[String]) -> AppResult<usize> {
        if album_ids.is_empty() {
            return Ok(0);
        }
        let mut unique_ids: Vec<&str> = Vec::with_capacity(album_ids.len());
        let mut seen = std::collections::HashSet::with_capacity(album_ids.len());
        for raw in album_ids {
            let trimmed = raw.trim();
            if !trimmed.is_empty() && seen.insert(trimmed) {
                unique_ids.push(trimmed);
            }
        }
        if unique_ids.is_empty() {
            return Ok(0);
        }
        let mut conn = self.lock_write()?;
        let tx = conn.transaction()?;
        let mut removed = 0usize;
        for chunk in unique_ids.chunks(SQL_IN_CHUNK_SIZE) {
            let placeholders = Self::sql_in_placeholders(chunk.len());
            let sql = format!("DELETE FROM scan_dir_cache WHERE album_id IN ({placeholders})");
            let affected = tx.execute(&sql, rusqlite::params_from_iter(chunk.iter().copied()))?;
            removed = removed.saturating_add(affected);
        }
        tx.commit()?;
        Ok(removed)
    }

    // -------------------------------------------------------------------------
    // Optical Disc Metadata & High-Res Cover Cache
    // -------------------------------------------------------------------------

    pub fn get_optical_disc_cache(
        &self,
        disc_id: &str,
    ) -> AppResult<Option<CachedOpticalDiscRecord>> {
        self.with_read_conn(|conn| {
            let record = conn
                .query_row(
                    "SELECT disc_id, title, artist, year, label, catalog_no, release_mbid,
                            metadata_source, tracks_json, cover_path, cover_updated_at,
                            user_edited, updated_at
                     FROM optical_disc_cache
                     WHERE disc_id = ?1",
                    params![disc_id],
                    |row| {
                        let tracks_json: String = row.get(8)?;
                        let raw_cover_path: Option<String> = row.get(9)?;
                        let raw_cover_updated_at: i64 = row.get(10)?;
                        let user_edited: i64 = row.get(11)?;

                        let tracks: Vec<CachedOpticalTrackMeta> =
                            serde_json::from_str(&tracks_json).unwrap_or_default();
                        let cover_path = raw_cover_path
                            .filter(|p| !p.trim().is_empty() && Path::new(p).is_file());
                        let cover_updated_at = if cover_path.is_some() {
                            raw_cover_updated_at
                        } else {
                            0
                        };

                        Ok(CachedOpticalDiscRecord {
                            disc_id: row.get(0)?,
                            title: row.get(1)?,
                            artist: row.get(2)?,
                            year: row.get(3)?,
                            label: row.get(4)?,
                            catalog_no: row.get(5)?,
                            release_mbid: row.get(6)?,
                            metadata_source: row.get(7)?,
                            tracks,
                            cover_path,
                            cover_updated_at,
                            user_edited: user_edited != 0,
                            updated_at: row.get(12)?,
                        })
                    },
                )
                .optional()?;
            Ok(record)
        })
    }

    pub fn upsert_optical_disc_cache(&self, record: &CachedOpticalDiscRecord) -> AppResult<()> {
        let tracks_json = serde_json::to_string(&record.tracks)?;
        let metadata_source = if record.metadata_source.trim().is_empty() {
            "toc"
        } else {
            record.metadata_source.as_str()
        };
        let updated_at = if record.updated_at > 0 {
            record.updated_at
        } else {
            Utc::now().timestamp()
        };
        let conn = self.lock_write()?;
        conn.execute(
            r#"
            INSERT INTO optical_disc_cache (
                disc_id, title, artist, year, label, catalog_no, release_mbid,
                metadata_source, tracks_json, cover_path, cover_updated_at,
                user_edited, updated_at
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)
            ON CONFLICT(disc_id) DO UPDATE SET
                title = excluded.title,
                artist = excluded.artist,
                year = excluded.year,
                label = excluded.label,
                catalog_no = excluded.catalog_no,
                release_mbid = excluded.release_mbid,
                metadata_source = excluded.metadata_source,
                tracks_json = excluded.tracks_json,
                cover_path = CASE
                    WHEN excluded.user_edited = 0 THEN COALESCE(excluded.cover_path, optical_disc_cache.cover_path)
                    ELSE excluded.cover_path
                END,
                cover_updated_at = CASE
                    WHEN excluded.user_edited = 0 AND excluded.cover_path IS NULL THEN optical_disc_cache.cover_updated_at
                    ELSE excluded.cover_updated_at
                END,
                user_edited = excluded.user_edited,
                updated_at = excluded.updated_at
            "#,
            params![
                record.disc_id,
                record.title,
                record.artist,
                record.year,
                record.label,
                record.catalog_no,
                record.release_mbid,
                metadata_source,
                tracks_json,
                record.cover_path,
                record.cover_updated_at,
                if record.user_edited { 1_i64 } else { 0_i64 },
                updated_at,
            ],
        )?;
        Ok(())
    }

    pub fn update_optical_disc_cover(
        &self,
        disc_id: &str,
        cover_path: Option<&str>,
        cover_updated_at: i64,
    ) -> AppResult<()> {
        let now = Utc::now().timestamp();
        {
            let conn = self.lock_write()?;
            conn.execute(
                r#"
                INSERT INTO optical_disc_cache (
                    disc_id, title, artist, metadata_source, tracks_json,
                    cover_path, cover_updated_at, user_edited, updated_at
                ) VALUES (?1, '', '', 'toc', '[]', ?2, ?3, 0, ?4)
                ON CONFLICT(disc_id) DO UPDATE SET
                    cover_path = excluded.cover_path,
                    cover_updated_at = excluded.cover_updated_at,
                    updated_at = excluded.updated_at
                "#,
                params![disc_id, cover_path, cover_updated_at, now],
            )?;
        }
        let _ = crate::artwork::thumb_cache::resolve_fast_or_warm_thumb_320(cover_path);
        Ok(())
    }

    pub fn delete_optical_disc_cache(&self, disc_id: &str) -> AppResult<bool> {
        let conn = self.lock_write()?;
        let affected = conn.execute(
            "DELETE FROM optical_disc_cache WHERE disc_id = ?1",
            params![disc_id],
        )?;
        Ok(affected > 0)
    }

    // -------------------------------------------------------------------------
    // Orphan Cached-Cover Hygiene (Strictly Scoped to HiResDesk Cache Dirs)
    // -------------------------------------------------------------------------

    fn normalize_cache_path_key(path: &Path) -> String {
        let resolved = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        let raw = resolved.to_string_lossy();
        let stripped = raw
            .strip_prefix(r"\\?\UNC\")
            .map(|rest| format!(r"\\{rest}"))
            .unwrap_or_else(|| raw.strip_prefix(r"\\?\").unwrap_or(&raw).to_string());
        stripped
            .replace('\\', "/")
            .trim_end_matches('/')
            .to_lowercase()
    }

    fn is_cached_cover_candidate_ext(path: &Path) -> bool {
        path.extension()
            .and_then(|e| e.to_str())
            .map(|ext| {
                matches!(
                    ext.to_ascii_lowercase().as_str(),
                    "jpg" | "jpeg" | "png" | "webp" | "bmp" | "tmp"
                )
            })
            .unwrap_or(false)
    }

    /// Safely prune unreferenced cached cover files strictly inside HiResDesk's own cache
    /// directories (`covers_dir`, `dap_covers_dir`, and optional `optical_covers_dir`).
    ///
    /// Safety redlines:
    /// - NEVER touches user album folders (`local_albums.folder_path`, `settings.extra_library_dirs`,
    ///   `settings.default_download_dir`, or `settings.dap_custom_roots`).
    /// - NEVER follows symlinks/junctions or descends into subdirectories (preserving
    ///   `dap_covers/booklets/*` extracted booklet pages).
    /// - Honors `min_age_secs` so freshly cached covers written in-flight are never raced.
    pub fn prune_orphan_cached_covers(
        &self,
        covers_dir: &Path,
        dap_covers_dir: &Path,
        optical_covers_dir: Option<&Path>,
        min_age_secs: u64,
    ) -> AppResult<usize> {
        let (referenced_keys, protected_user_roots) = self.with_read_conn(|conn| {
            let mut referenced = std::collections::HashSet::<String>::new();
            let mut protected_roots = std::collections::HashSet::<String>::new();

            // 1. Collect protected user directories & referenced local album covers
            {
                let mut stmt =
                    conn.prepare("SELECT folder_path, cover_path FROM local_albums")?;
                let rows = stmt.query_map([], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
                })?;
                for row in rows {
                    let (folder, cover_opt) = row?;
                    if !folder.trim().is_empty() {
                        protected_roots.insert(Self::normalize_cache_path_key(Path::new(&folder)));
                    }
                    if let Some(cov) = cover_opt.filter(|s| !s.trim().is_empty()) {
                        referenced.insert(Self::normalize_cache_path_key(Path::new(&cov)));
                    }
                }
            }

            // 2. Protect configured user library/download/DAP custom roots from settings
            if let Ok(Some(raw_json)) = conn
                .query_row("SELECT json FROM settings WHERE id = 1", [], |r| {
                    r.get::<_, String>(0)
                })
                .optional()
            {
                if let Ok(settings) = serde_json::from_str::<AppSettings>(&raw_json) {
                    if !settings.default_download_dir.trim().is_empty() {
                        protected_roots.insert(Self::normalize_cache_path_key(Path::new(
                            &settings.default_download_dir,
                        )));
                    }
                    for dir in &settings.extra_library_dirs {
                        if !dir.trim().is_empty() {
                            protected_roots.insert(Self::normalize_cache_path_key(Path::new(dir)));
                        }
                    }
                    for dir in &settings.dap_custom_roots {
                        if !dir.trim().is_empty() {
                            protected_roots.insert(Self::normalize_cache_path_key(Path::new(dir)));
                        }
                    }
                }
            }

            // 3. Collect referenced optical disc covers
            {
                let mut stmt = conn.prepare(
                    "SELECT cover_path FROM optical_disc_cache WHERE cover_path IS NOT NULL AND cover_path != ''",
                )?;
                let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
                for row in rows {
                    let cov = row?;
                    referenced.insert(Self::normalize_cache_path_key(Path::new(&cov)));
                }
            }

            // 4. Collect referenced DAP track metadata covers
            {
                let mut stmt = conn.prepare(
                    "SELECT cover_path FROM dap_track_meta_cache WHERE cover_path IS NOT NULL AND cover_path != ''",
                )?;
                let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
                for row in rows {
                    let cov = row?;
                    referenced.insert(Self::normalize_cache_path_key(Path::new(&cov)));
                }
            }

            // 5. Collect referenced DAP snapshot album covers
            {
                let mut stmt =
                    conn.prepare("SELECT snapshot_json FROM dap_snapshot_cache")?;
                let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
                for row in rows.flatten() {
                    if let Ok(snap) = serde_json::from_str::<DapLibrarySnapshot>(&row) {
                        for alb in snap.albums {
                            if let Some(cov) = alb.cover_path.filter(|s| !s.trim().is_empty()) {
                                referenced
                                    .insert(Self::normalize_cache_path_key(Path::new(&cov)));
                            }
                        }
                    }
                }
            }

            Ok((referenced, protected_roots))
        })?;

        let now_sys = std::time::SystemTime::now();
        let min_age = Duration::from_secs(min_age_secs);
        let mut cache_dirs: Vec<&Path> = vec![covers_dir, dap_covers_dir];
        if let Some(opt_dir) = optical_covers_dir {
            cache_dirs.push(opt_dir);
        }

        let mut pruned = 0usize;
        let mut visited_dirs = std::collections::HashSet::<String>::new();

        for cache_dir in cache_dirs {
            if cache_dir.as_os_str().is_empty() || !cache_dir.is_dir() {
                continue;
            }
            let Ok(dir_meta) = std::fs::symlink_metadata(cache_dir) else {
                continue;
            };
            if dir_meta.file_type().is_symlink() {
                continue;
            }

            let cache_dir_key = Self::normalize_cache_path_key(cache_dir);
            if cache_dir_key.is_empty() || !visited_dirs.insert(cache_dir_key.clone()) {
                continue;
            }

            // Refuse to touch any directory that matches or sits inside a user music root.
            let overlaps_user_root = protected_user_roots.iter().any(|root| {
                !root.is_empty()
                    && (cache_dir_key == *root
                        || cache_dir_key.starts_with(&format!("{root}/")))
            });
            if overlaps_user_root {
                tracing::warn!(
                    "Skipping orphan cover cleanup on {} because it overlaps a user music root",
                    cache_dir.display()
                );
                continue;
            }

            let Ok(rd) = std::fs::read_dir(cache_dir) else {
                continue;
            };
            for entry in rd.flatten() {
                let Ok(ft) = entry.file_type() else {
                    continue;
                };
                // Strictly top-level regular files only (never symlinks, never subdirectories).
                if !ft.is_file() || ft.is_symlink() {
                    continue;
                }
                let file_path = entry.path();
                if !Self::is_cached_cover_candidate_ext(&file_path) {
                    continue;
                }

                let file_key = Self::normalize_cache_path_key(&file_path);
                if !file_key.starts_with(&format!("{cache_dir_key}/")) {
                    continue;
                }
                if referenced_keys.contains(&file_key) {
                    continue;
                }

                if min_age_secs > 0 {
                    if let Ok(meta) = entry.metadata() {
                        if let Ok(modified) = meta.modified() {
                            if let Ok(age) = now_sys.duration_since(modified) {
                                if age < min_age {
                                    continue;
                                }
                            } else {
                                continue;
                            }
                        }
                    }
                }

                if std::fs::remove_file(&file_path).is_ok() {
                    pruned += 1;
                }
            }
        }

        if pruned > 0 {
            tracing::info!("Pruned {} orphan cached cover file(s)", pruned);
        }
        Ok(pruned)
    }

    // -------------------------------------------------------------------------
    // Track Reference Bookmarks (`track_bookmarks`)
    // -------------------------------------------------------------------------

    pub(crate) fn normalize_track_bookmark_position(position_secs: f64) -> Option<f64> {
        if !position_secs.is_finite() || position_secs < 0.0 {
            return None;
        }
        let rounded = (position_secs.max(0.0) * 100.0).round() / 100.0;
        Some(if rounded == 0.0 { 0.0 } else { rounded })
    }

    pub(crate) fn sanitize_track_bookmark_label(raw: &str) -> String {
        raw.trim().chars().take(64).collect()
    }

    fn row_to_track_bookmark(row: &rusqlite::Row<'_>) -> rusqlite::Result<TrackBookmark> {
        Ok(TrackBookmark {
            id: row.get(0)?,
            track_id: row.get(1)?,
            position_secs: row.get(2)?,
            label: row.get(3)?,
            created_at: row.get(4)?,
            updated_at: row.get(5)?,
        })
    }

    pub fn list_track_bookmarks(&self, track_id: &str) -> AppResult<Vec<TrackBookmark>> {
        let tid = track_id.trim();
        if tid.is_empty() {
            return Ok(Vec::new());
        }
        self.with_read_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, track_id, position_secs, label, created_at, updated_at
                 FROM track_bookmarks
                 WHERE track_id = ?1
                 ORDER BY position_secs ASC, created_at ASC",
            )?;
            let rows = stmt.query_map(params![tid], Self::row_to_track_bookmark)?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row?);
            }
            Ok(out)
        })
    }

    pub fn list_all_track_bookmarks(&self) -> AppResult<Vec<TrackBookmark>> {
        self.with_read_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, track_id, position_secs, label, created_at, updated_at
                 FROM track_bookmarks
                 ORDER BY track_id ASC, position_secs ASC, created_at ASC",
            )?;
            let rows = stmt.query_map([], Self::row_to_track_bookmark)?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row?);
            }
            Ok(out)
        })
    }

    pub fn upsert_track_bookmark(
        &self,
        req: &TrackBookmarkUpsertRequest,
    ) -> AppResult<TrackBookmark> {
        let track_id = req.track_id.trim();
        if track_id.is_empty() {
            return Err(AppError::InvalidInput("曲目 ID 不能为空".to_string()));
        }
        let Some(rounded_pos) = Self::normalize_track_bookmark_position(req.position_secs) else {
            return Err(AppError::InvalidInput("书签时间位置无效".to_string()));
        };
        let label = Self::sanitize_track_bookmark_label(req.label.as_deref().unwrap_or(""));
        let now = Utc::now().timestamp();

        let mut conn = self.lock_write()?;
        let tx = conn.transaction()?;

        if let Some(req_id) = req.id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            let existing: Option<(String, i64)> = tx
                .query_row(
                    "SELECT track_id, created_at FROM track_bookmarks WHERE id = ?1",
                    params![req_id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?;
            if let Some((existing_track_id, created_at)) = existing {
                tx.execute(
                    "UPDATE track_bookmarks
                     SET position_secs = ?1, label = ?2, updated_at = ?3
                     WHERE id = ?4",
                    params![rounded_pos, label, now, req_id],
                )?;
                tx.commit()?;
                return Ok(TrackBookmark {
                    id: req_id.to_string(),
                    track_id: existing_track_id,
                    position_secs: rounded_pos,
                    label,
                    created_at,
                    updated_at: now,
                });
            }
        }

        let nearby: Option<(String, i64)> = tx
            .query_row(
                "SELECT id, created_at
                 FROM track_bookmarks
                 WHERE track_id = ?1 AND ABS(position_secs - ?2) <= ?3
                 ORDER BY ABS(position_secs - ?2) ASC, created_at ASC
                 LIMIT 1",
                params![track_id, rounded_pos, TRACK_BOOKMARK_DEDUP_TOLERANCE_SECS],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;

        if let Some((existing_id, created_at)) = nearby {
            tx.execute(
                "UPDATE track_bookmarks
                 SET position_secs = ?1, label = ?2, updated_at = ?3
                 WHERE id = ?4",
                params![rounded_pos, label, now, existing_id],
            )?;
            tx.commit()?;
            return Ok(TrackBookmark {
                id: existing_id,
                track_id: track_id.to_string(),
                position_secs: rounded_pos,
                label,
                created_at,
                updated_at: now,
            });
        }

        let new_id = Uuid::new_v4().to_string();
        tx.execute(
            "INSERT INTO track_bookmarks (
                 id, track_id, position_secs, label, created_at, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![new_id, track_id, rounded_pos, label, now, now],
        )?;
        tx.commit()?;

        Ok(TrackBookmark {
            id: new_id,
            track_id: track_id.to_string(),
            position_secs: rounded_pos,
            label,
            created_at: now,
            updated_at: now,
        })
    }

    pub fn merge_track_bookmark_on_conn(
        conn: &Connection,
        track_id: &str,
        position_secs: f64,
        label: &str,
        updated_at: i64,
    ) -> AppResult<bool> {
        let tid = track_id.trim();
        if tid.is_empty() {
            return Ok(false);
        }
        let Some(rounded) = Self::normalize_track_bookmark_position(position_secs) else {
            return Ok(false);
        };
        let clean_label = Self::sanitize_track_bookmark_label(label);

        let existing: Option<(String, String, i64)> = conn
            .query_row(
                "SELECT id, label, updated_at
                 FROM track_bookmarks
                 WHERE track_id = ?1 AND ABS(position_secs - ?2) <= ?3
                 ORDER BY ABS(position_secs - ?2) ASC, created_at ASC
                 LIMIT 1",
                params![tid, rounded, TRACK_BOOKMARK_DEDUP_TOLERANCE_SECS],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?;

        match existing {
            None => {
                let effective_ts = if updated_at > 0 {
                    updated_at
                } else {
                    Utc::now().timestamp()
                };
                let new_id = Uuid::new_v4().to_string();
                conn.execute(
                    "INSERT INTO track_bookmarks (
                         id, track_id, position_secs, label, created_at, updated_at
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                    params![new_id, tid, rounded, clean_label, effective_ts, effective_ts],
                )?;
                Ok(true)
            }
            Some((existing_id, existing_label, existing_updated_at)) => {
                if updated_at > existing_updated_at && clean_label != existing_label {
                    conn.execute(
                        "UPDATE track_bookmarks
                         SET label = ?1, updated_at = ?2
                         WHERE id = ?3",
                        params![clean_label, updated_at, existing_id],
                    )?;
                    Ok(true)
                } else {
                    Ok(false)
                }
            }
        }
    }

    pub fn merge_track_bookmark_from_journal(
        &self,
        track_id: &str,
        position_secs: f64,
        label: &str,
        updated_at: i64,
    ) -> AppResult<bool> {
        let conn = self.lock_write()?;
        Self::merge_track_bookmark_on_conn(&conn, track_id, position_secs, label, updated_at)
    }

    pub fn delete_track_bookmark(&self, bookmark_id: &str) -> AppResult<bool> {
        let id = bookmark_id.trim();
        if id.is_empty() {
            return Ok(false);
        }
        let conn = self.lock_write()?;
        let rows = conn.execute("DELETE FROM track_bookmarks WHERE id = ?1", params![id])?;
        Ok(rows > 0)
    }

    pub fn clear_track_bookmarks(&self, track_id: &str) -> AppResult<u32> {
        let tid = track_id.trim();
        if tid.is_empty() {
            return Ok(0);
        }
        let conn = self.lock_write()?;
        let rows = conn.execute(
            "DELETE FROM track_bookmarks WHERE track_id = ?1",
            params![tid],
        )?;
        Ok(rows as u32)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secrets_are_encrypted_at_rest_in_sqlite() {
        let db = Database::new_in_memory().unwrap();
        db.set_secret("baidu_refresh_token", "super-secret-refresh-token")
            .unwrap();
        assert!(db.has_secret("baidu_refresh_token").unwrap());
        assert_eq!(
            db.get_secret("baidu_refresh_token").unwrap().as_deref(),
            Some("super-secret-refresh-token")
        );

        // Verify raw column does NOT contain plaintext
        let conn = db.lock().unwrap();
        let raw: String = conn
            .query_row(
                "SELECT value_enc FROM kv_secrets WHERE key = 'baidu_refresh_token'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(!raw.contains("super-secret-refresh-token"));
        drop(conn);

        db.delete_secret("baidu_refresh_token").unwrap();
        assert!(!db.has_secret("baidu_refresh_token").unwrap());
    }

    #[test]
    fn settings_tasks_library_and_playlists_crud() {
        let db = Database::new_in_memory().unwrap();

        // Settings
        let mut s = db.get_settings().unwrap();
        assert!(s.auto_delete_archives);
        s.wasapi_exclusive = true;
        s.max_concurrent_downloads = 3;
        db.save_settings(&s).unwrap();
        let s2 = db.get_settings().unwrap();
        assert!(s2.wasapi_exclusive);
        assert_eq!(s2.max_concurrent_downloads, 3);

        // Tasks (with encrypted passwords)
        let now = Utc::now().timestamp();
        let task = DownloadTask {
            id: "t1".to_string(),
            album_id: "alb-1".to_string(),
            album_title: "Kind of Blue".to_string(),
            artist: "Miles Davis".to_string(),
            cover_url: "https://example.com/c.jpg".to_string(),
            format_badge: "FLAC 24bit/192kHz".to_string(),
            share_url: "https://pan.baidu.com/s/1abc".to_string(),
            share_pwd: Some("a1b2".to_string()),
            unzip_password: Some("hr.cnhifi.net".to_string()),
            target_dir: r"C:\Music".to_string(),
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
            selected_fs_ids: Some(vec![1001, 1002]),
            selected_track_names: Some(vec!["So What".to_string()]),
            sync_to_dap: true,
            dap_synced: false,
            created_at: now,
            updated_at: now,
        };
        db.upsert_task(&task).unwrap();
        let loaded = db.get_task("t1").unwrap().unwrap();
        assert_eq!(loaded.share_pwd.as_deref(), Some("a1b2"));
        assert_eq!(loaded.unzip_password.as_deref(), Some("hr.cnhifi.net"));
        assert_eq!(loaded.selected_fs_ids, Some(vec![1001, 1002]));
        assert_eq!(loaded.selected_track_names, Some(vec!["So What".to_string()]));
        assert!(loaded.sync_to_dap);
        assert!(!loaded.dap_synced);
        db.mark_task_dap_synced("t1", true).unwrap();
        assert!(db.get_task("t1").unwrap().unwrap().dap_synced);

        // Ensure unzip password is not stored in plaintext in SQLite
        let raw_pwd: String = db
            .lock()
            .unwrap()
            .query_row("SELECT unzip_password_enc FROM tasks WHERE id = 't1'", [], |r| r.get(0))
            .unwrap();
        assert!(!raw_pwd.contains("hr.cnhifi.net"));

        // Album + Tracks + Playlists
        let album = LocalAlbum {
            id: "la1".to_string(),
            title: "Kind of Blue".to_string(),
            artist: "Miles Davis".to_string(),
            format_badge: "FLAC 24bit/192kHz".to_string(),
            sample_rate: 192000,
            bit_depth: 24,
            cover_path: Some(r"C:\Music\Kind of Blue\cover.jpg".to_string()),
            cover_updated_at: now,
            folder_path: r"C:\Music\Kind of Blue".to_string(),
            track_count: 1,
            total_duration_secs: 562.0,
            is_favorite: false,
            added_at: now,
            ..Default::default()
        };
        db.upsert_local_album(&album).unwrap();
        let track = LocalTrack {
            id: "tr1".to_string(),
            album_id: "la1".to_string(),
            disc_no: 1,
            track_no: 1,
            title: "So What".to_string(),
            artist: "Miles Davis".to_string(),
            file_path: r"C:\Music\Kind of Blue\01 So What.flac".to_string(),
            cue_path: None,
            start_secs: 0.0,
            end_secs: None,
            duration_secs: 562.0,
            format: "FLAC".to_string(),
            sample_rate: 192000,
            bit_depth: 24,
            channels: 2,
            bitrate_kbps: 4800,
            is_favorite: false,
            cover_path: None,
            ..Default::default()
        };
        db.replace_album_tracks("la1", &[track]).unwrap();
        assert!(db.toggle_album_favorite("la1").unwrap());
        assert!(db.toggle_track_favorite("tr1").unwrap());

        let loaded_track = db.get_local_track("tr1").unwrap().unwrap();
        assert_eq!(
            loaded_track.cover_path.as_deref(),
            Some(r"C:\Music\Kind of Blue\cover.jpg")
        );
        let fav_tracks = db.list_favorite_tracks().unwrap();
        assert_eq!(
            fav_tracks[0].cover_path.as_deref(),
            Some(r"C:\Music\Kind of Blue\cover.jpg")
        );

        let pl = db.create_playlist("深夜试音").unwrap();
        db.add_to_playlist(&pl.id, "tr1").unwrap();
        let pl_tracks = db.get_playlist_tracks(&pl.id).unwrap();
        assert_eq!(pl_tracks.len(), 1);
        assert_eq!(pl_tracks[0].title, "So What");
        assert_eq!(
            pl_tracks[0].cover_path.as_deref(),
            Some(r"C:\Music\Kind of Blue\cover.jpg")
        );

        // Site cache
        db.set_site_cache("latest", "{\"ok\":true}", now, None).unwrap();
        let (cached, ts, _) = db.get_site_cache("latest").unwrap().unwrap();
        assert_eq!(cached, "{\"ok\":true}");
        assert_eq!(ts, now);
    }

    #[test]
    fn list_all_album_folders_and_delete_local_track_transaction() {
        let db = Database::new_in_memory().unwrap();
        let now = Utc::now().timestamp();

        let album1 = LocalAlbum {
            id: "alb-1".to_string(),
            title: "Album One".to_string(),
            artist: "Artist A".to_string(),
            format_badge: "FLAC 24bit/96kHz".to_string(),
            sample_rate: 96_000,
            bit_depth: 24,
            cover_path: None,
            cover_updated_at: 0,
            folder_path: r"C:\Music\Album One".to_string(),
            track_count: 2,
            total_duration_secs: 300.0,
            is_favorite: false,
            added_at: now,
            ..Default::default()
        };
        let album2 = LocalAlbum {
            id: "alb-2".to_string(),
            title: "Album Two".to_string(),
            artist: "Artist B".to_string(),
            format_badge: "DSD64".to_string(),
            sample_rate: 2_822_400,
            bit_depth: 1,
            cover_path: None,
            cover_updated_at: 0,
            folder_path: r"C:\Music\Album Two".to_string(),
            track_count: 1,
            total_duration_secs: 180.0,
            is_favorite: false,
            added_at: now,
            ..Default::default()
        };
        db.upsert_local_album(&album1).unwrap();
        db.upsert_local_album(&album2).unwrap();

        let folders = db.list_all_album_folders().unwrap();
        assert_eq!(folders.len(), 2);
        assert!(folders.contains(&("alb-1".to_string(), r"C:\Music\Album One".to_string())));
        assert!(folders.contains(&("alb-2".to_string(), r"C:\Music\Album Two".to_string())));

        let t1 = LocalTrack {
            id: "t-1".to_string(),
            album_id: "alb-1".to_string(),
            disc_no: 1,
            track_no: 1,
            title: "Track 1".to_string(),
            artist: "Artist A".to_string(),
            file_path: r"C:\Music\Album One\01.flac".to_string(),
            cue_path: None,
            start_secs: 0.0,
            end_secs: None,
            duration_secs: 120.5,
            format: "FLAC".to_string(),
            sample_rate: 96_000,
            bit_depth: 24,
            channels: 2,
            bitrate_kbps: 3000,
            is_favorite: false,
            cover_path: None,
            ..Default::default()
        };
        let t2 = LocalTrack {
            id: "t-2".to_string(),
            album_id: "alb-1".to_string(),
            disc_no: 1,
            track_no: 2,
            title: "Track 2".to_string(),
            artist: "Artist A".to_string(),
            file_path: r"C:\Music\Album One\02.flac".to_string(),
            cue_path: None,
            start_secs: 0.0,
            end_secs: None,
            duration_secs: 179.5,
            format: "FLAC".to_string(),
            sample_rate: 96_000,
            bit_depth: 24,
            channels: 2,
            bitrate_kbps: 3000,
            is_favorite: false,
            cover_path: None,
            ..Default::default()
        };
        db.replace_album_tracks("alb-1", &[t1, t2]).unwrap();

        let pl = db.create_playlist("Test PL").unwrap();
        db.add_to_playlist(&pl.id, "t-1").unwrap();
        db.add_to_playlist(&pl.id, "t-2").unwrap();
        assert_eq!(db.get_playlist_tracks(&pl.id).unwrap().len(), 2);

        // Missing track returns Ok(None)
        assert_eq!(db.delete_local_track("nonexistent").unwrap(), None);

        // Delete first track: album remains with updated track_count & total_duration_secs; playlist cascades
        assert_eq!(
            db.delete_local_track("t-1").unwrap(),
            Some(("alb-1".to_string(), false))
        );
        let updated_alb = db.get_local_album("alb-1").unwrap().unwrap();
        assert_eq!(updated_alb.track_count, 1);
        assert!((updated_alb.total_duration_secs - 179.5).abs() < 1e-6);
        let pl_tracks = db.get_playlist_tracks(&pl.id).unwrap();
        assert_eq!(pl_tracks.len(), 1);
        assert_eq!(pl_tracks[0].id, "t-2");

        // Delete last remaining track: album itself is removed automatically
        assert_eq!(
            db.delete_local_track("t-2").unwrap(),
            Some(("alb-1".to_string(), true))
        );
        assert!(db.get_local_album("alb-1").unwrap().is_none());
        assert!(db.get_playlist_tracks(&pl.id).unwrap().is_empty());
        assert_eq!(db.list_all_album_folders().unwrap().len(), 1);
    }

    #[test]
    fn album_cover_attempts_meta_update_and_cached_site_cover_search() {
        let db = Database::new_in_memory().unwrap();
        let now = Utc::now().timestamp();

        let album = LocalAlbum {
            id: "alb-meta".to_string(),
            title: "Cerulean Verge".to_string(),
            artist: "WENDY - &#50924;&#46356;".to_string(),
            format_badge: "FLAC 24bit/96kHz".to_string(),
            sample_rate: 96_000,
            bit_depth: 24,
            cover_path: Some(r"C:\Music\Old\cover.jpg".to_string()),
            cover_updated_at: 100,
            folder_path: r"C:\Music\Old".to_string(),
            track_count: 2,
            total_duration_secs: 300.0,
            is_favorite: false,
            added_at: now,
            ..Default::default()
        };
        db.upsert_local_album(&album).unwrap();

        let tracks = vec![
            LocalTrack {
                id: "tm-1".to_string(),
                album_id: "alb-meta".to_string(),
                disc_no: 1,
                track_no: 1,
                title: "Sunkiss".to_string(),
                artist: "WENDY - &#50924;&#46356;".to_string(),
                file_path: r"C:\Music\Old\01.flac".to_string(),
                cue_path: None,
                start_secs: 0.0,
                end_secs: None,
                duration_secs: 150.0,
                format: "FLAC".to_string(),
                sample_rate: 96_000,
                bit_depth: 24,
                channels: 2,
                bitrate_kbps: 3200,
                is_favorite: false,
                cover_path: None,
                ..Default::default()
            },
            LocalTrack {
                id: "tm-2".to_string(),
                album_id: "alb-meta".to_string(),
                disc_no: 1,
                track_no: 2,
                title: "Guest Duet".to_string(),
                artist: "Special Guest".to_string(),
                file_path: r"C:\Music\Old\02.flac".to_string(),
                cue_path: Some(r"C:\Music\Old\album.cue".to_string()),
                start_secs: 0.0,
                end_secs: None,
                duration_secs: 150.0,
                format: "FLAC".to_string(),
                sample_rate: 96_000,
                bit_depth: 24,
                channels: 2,
                bitrate_kbps: 3200,
                is_favorite: false,
                cover_path: None,
                ..Default::default()
            },
        ];
        db.replace_album_tracks("alb-meta", &tracks).unwrap();

        // Update cover + attempt tracking
        db.update_local_album_cover("alb-meta", Some(r"C:\Music\Old\cover.png"), 555)
            .unwrap();
        let after_cover = db.get_local_album("alb-meta").unwrap().unwrap();
        assert_eq!(
            after_cover.cover_path.as_deref(),
            Some(r"C:\Music\Old\cover.png")
        );
        assert_eq!(after_cover.cover_updated_at, 555);

        assert!(db.get_cover_fetch_attempt("alb-meta").unwrap().is_none());
        db.record_cover_fetch_attempt("alb-meta", "not_found", Some("itunes"))
            .unwrap();
        let (ts, status) = db.get_cover_fetch_attempt("alb-meta").unwrap().unwrap();
        assert!(ts > 0);
        assert_eq!(status, "not_found");

        // Update album metadata & folder atomically
        let updated = db
            .update_local_album_meta_and_folder(
                "alb-meta",
                "Cerulean Verge",
                "WENDY - 웬디",
                Some(r"C:\Music\New"),
                Some(r"C:\Music\New\cover.png"),
                &[
                    (
                        "tm-1".to_string(),
                        r"C:\Music\New\01.flac".to_string(),
                        None,
                    ),
                    (
                        "tm-2".to_string(),
                        r"C:\Music\New\02.flac".to_string(),
                        Some(r"C:\Music\New\album.cue".to_string()),
                    ),
                ],
            )
            .unwrap();
        assert_eq!(updated.artist, "WENDY - 웬디");
        assert_eq!(updated.folder_path, r"C:\Music\New");
        assert_eq!(
            updated.cover_path.as_deref(),
            Some(r"C:\Music\New\cover.png")
        );

        let updated_tracks = db.get_album_tracks("alb-meta").unwrap();
        assert_eq!(updated_tracks[0].artist, "WENDY - 웬디");
        assert_eq!(updated_tracks[0].file_path, r"C:\Music\New\01.flac");
        assert_eq!(
            updated_tracks[0].cover_path.as_deref(),
            Some(r"C:\Music\New\cover.png")
        );
        assert_eq!(updated_tracks[1].artist, "Special Guest");
        assert_eq!(
            updated_tracks[1].cue_path.as_deref(),
            Some(r"C:\Music\New\album.cue")
        );

        // Search cached site covers from tasks + site_cache_meta
        let task = DownloadTask {
            id: "task-cover-1".to_string(),
            album_id: "site-1".to_string(),
            album_title: "Cerulean Verge [FLAC 96kHz]".to_string(),
            artist: "WENDY".to_string(),
            cover_url: "https://hr.cnhifi.net/covers/cerulean.jpg".to_string(),
            format_badge: "FLAC".to_string(),
            share_url: "https://pan.baidu.com/s/test".to_string(),
            share_pwd: None,
            unzip_password: None,
            target_dir: r"C:\Music".to_string(),
            output_dir: None,
            stage: TaskStage::Completed,
            progress: 100.0,
            speed_bytes_per_sec: 0,
            downloaded_bytes: 0,
            total_bytes: 0,
            eta_seconds: None,
            message: String::new(),
            error_detail: None,
            cloud_temp_path: None,
            local_archive_paths: vec![],
            selected_fs_ids: None,
            selected_track_names: None,
            sync_to_dap: false,
            dap_synced: false,
            created_at: now,
            updated_at: now,
        };
        db.upsert_task(&task).unwrap();
        db.set_site_cache(
            "catalog:test",
            r#"{"items":[{"title":"Cerulean Verge","artist":"WENDY","coverUrl":"https://hr.cnhifi.net/covers/cerulean.jpg"},{"title":"Cerulean Verge Deluxe","artist":"WENDY","coverUrl":"https://hr.cnhifi.net/covers/cerulean-deluxe.jpg"}]}"#,
            now,
            None,
        )
        .unwrap();

        let hits = db
            .search_cached_site_covers("WENDY", "Cerulean Verge")
            .unwrap();
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].2, "https://hr.cnhifi.net/covers/cerulean.jpg");
        assert_eq!(
            hits[1].2,
            "https://hr.cnhifi.net/covers/cerulean-deluxe.jpg"
        );
    }

    #[test]
    fn dap_snapshot_track_meta_and_local_probe_caches_crud() {
        let db = Database::new_in_memory().unwrap();

        // New audiophile AppSettings defaults & persistence
        let default_settings = db.get_settings().unwrap();
        assert!(default_settings.bit_perfect_mode);
        assert!(default_settings.audio_device_name.is_none());
        assert!(default_settings.auto_switch_usb_dac);
        assert_eq!(default_settings.dac_lock_delay_ms, 150);
        assert_eq!(default_settings.dsd_target_sample_rate, 176_400);

        let mut custom_settings = default_settings;
        custom_settings.bit_perfect_mode = false;
        custom_settings.audio_device_name = Some("USB Hi-Res DAC".to_string());
        custom_settings.auto_switch_usb_dac = false;
        custom_settings.dac_lock_delay_ms = 250;
        custom_settings.dsd_target_sample_rate = 352_800;
        db.save_settings(&custom_settings).unwrap();
        let reloaded_settings = db.get_settings().unwrap();
        assert!(!reloaded_settings.bit_perfect_mode);
        assert_eq!(
            reloaded_settings.audio_device_name.as_deref(),
            Some("USB Hi-Res DAC")
        );
        assert!(!reloaded_settings.auto_switch_usb_dac);
        assert_eq!(reloaded_settings.dac_lock_delay_ms, 250);
        assert_eq!(reloaded_settings.dsd_target_sample_rate, 352_800);

        // 1. DAP snapshot cache
        assert!(db.load_dap_snapshot_cache("dev-1").unwrap().is_none());
        let mut snap = DapLibrarySnapshot::default();
        snap.total_albums = 3;
        snap.total_tracks = 28;
        snap.total_music_bytes = 2_048_000_000;
        snap.scanned_at = 1_700_000_000;
        snap.enriching = true;
        snap.enrich_done = 2;
        snap.enrich_total = 3;
        snap.hidden_junk_count = 5;
        snap.hidden_junk_bytes = 20_480;
        snap.from_cache = true;
        db.save_dap_snapshot_cache("dev-1", &snap).unwrap();

        let loaded_snap = db.load_dap_snapshot_cache("dev-1").unwrap().unwrap();
        assert_eq!(loaded_snap.total_albums, 3);
        assert_eq!(loaded_snap.total_tracks, 28);
        assert!(loaded_snap.enriching);
        assert_eq!(loaded_snap.enrich_done, 2);
        assert_eq!(loaded_snap.enrich_total, 3);
        assert_eq!(loaded_snap.hidden_junk_count, 5);
        assert_eq!(loaded_snap.hidden_junk_bytes, 20_480);
        assert!(loaded_snap.from_cache);

        // Overwrite existing snapshot
        snap.enriching = false;
        snap.enrich_done = 3;
        db.save_dap_snapshot_cache("dev-1", &snap).unwrap();
        let updated_snap = db.load_dap_snapshot_cache("dev-1").unwrap().unwrap();
        assert!(!updated_snap.enriching);
        assert_eq!(updated_snap.enrich_done, 3);

        // 2. DAP track meta batch cache
        db.upsert_dap_track_meta_batch(&[]).unwrap();
        assert!(db.load_dap_track_meta_map("dev-1").unwrap().is_empty());

        let batch = vec![
            CachedDapTrackMeta {
                cache_key: "dev-1::s1::obj1::1000".to_string(),
                device_id: "dev-1".to_string(),
                sample_rate: 96_000,
                bit_depth: 24,
                channels: 2,
                duration_secs: 245.5,
                bitrate_kbps: 3150,
                cover_path: Some(r"C:\cache\cover1.jpg".to_string()),
            },
            CachedDapTrackMeta {
                cache_key: "dev-1::s1::obj2::2000".to_string(),
                device_id: "dev-1".to_string(),
                sample_rate: 192_000,
                bit_depth: 24,
                channels: 2,
                duration_secs: 310.0,
                bitrate_kbps: 5400,
                cover_path: None,
            },
            CachedDapTrackMeta {
                cache_key: "dev-2::s1::obj1::500".to_string(),
                device_id: "dev-2".to_string(),
                sample_rate: 44_100,
                bit_depth: 16,
                channels: 2,
                duration_secs: 180.0,
                bitrate_kbps: 920,
                cover_path: None,
            },
        ];
        db.upsert_dap_track_meta_batch(&batch).unwrap();

        let dev1_map = db.load_dap_track_meta_map("dev-1").unwrap();
        assert_eq!(dev1_map.len(), 2);
        let m1 = &dev1_map["dev-1::s1::obj1::1000"];
        assert_eq!(m1.sample_rate, 96_000);
        assert_eq!(m1.bit_depth, 24);
        assert_eq!(m1.bitrate_kbps, 3150);
        assert_eq!(m1.cover_path.as_deref(), Some(r"C:\cache\cover1.jpg"));

        // Upsert updates existing key cleanly
        db.upsert_dap_track_meta_batch(&[CachedDapTrackMeta {
            cache_key: "dev-1::s1::obj2::2000".to_string(),
            device_id: "dev-1".to_string(),
            sample_rate: 192_000,
            bit_depth: 24,
            channels: 2,
            duration_secs: 310.25,
            bitrate_kbps: 5450,
            cover_path: Some(r"C:\cache\cover2.png".to_string()),
        }])
        .unwrap();
        let dev1_map_after = db.load_dap_track_meta_map("dev-1").unwrap();
        assert_eq!(dev1_map_after.len(), 2);
        let m2 = &dev1_map_after["dev-1::s1::obj2::2000"];
        assert_eq!(m2.bitrate_kbps, 5450);
        assert_eq!(m2.cover_path.as_deref(), Some(r"C:\cache\cover2.png"));
        assert_eq!(db.load_dap_track_meta_map("dev-2").unwrap().len(), 1);

        // 3. Local file probe cache batch
        db.upsert_local_probe_cache_batch(&[]).unwrap();
        assert!(db.load_local_probe_cache_map().unwrap().is_empty());

        db.upsert_local_probe_cache_batch(&[
            (
                r"C:\Music\01.flac".to_string(),
                45_000_000,
                1_700_000_100,
                r#"{"sampleRate":96000,"bitDepth":24}"#.to_string(),
            ),
            (
                r"C:\Music\02.dsf".to_string(),
                180_000_000,
                1_700_000_200,
                r#"{"sampleRate":2822400,"bitDepth":1}"#.to_string(),
            ),
        ])
        .unwrap();

        let probe_map = db.load_local_probe_cache_map().unwrap();
        assert_eq!(probe_map.len(), 2);
        assert_eq!(
            probe_map[r"C:\Music\01.flac"],
            (
                45_000_000,
                1_700_000_100,
                r#"{"sampleRate":96000,"bitDepth":24}"#.to_string()
            )
        );

        // Update existing local probe cache entry
        db.upsert_local_probe_cache_batch(&[(
            r"C:\Music\01.flac".to_string(),
            45_100_000,
            1_700_000_999,
            r#"{"sampleRate":96000,"bitDepth":24,"bitrateKbps":3200}"#.to_string(),
        )])
        .unwrap();
        let probe_map_after = db.load_local_probe_cache_map().unwrap();
        assert_eq!(probe_map_after.len(), 2);
        assert_eq!(probe_map_after[r"C:\Music\01.flac"].0, 45_100_000);
        assert_eq!(probe_map_after[r"C:\Music\01.flac"].1, 1_700_000_999);
    }

    #[test]
    fn list_all_local_tracks_filters_by_query_and_limit() {
        let db = Database::new_in_memory().unwrap();
        let now = Utc::now().timestamp();

        let alb_a = LocalAlbum {
            id: "alb-a".to_string(),
            title: "Kind of Blue".to_string(),
            artist: "Miles Davis".to_string(),
            format_badge: "FLAC 24bit/192kHz".to_string(),
            sample_rate: 192_000,
            bit_depth: 24,
            cover_path: Some(r"C:\Music\KOB\cover.jpg".to_string()),
            cover_updated_at: now,
            folder_path: r"C:\Music\KOB".to_string(),
            track_count: 2,
            total_duration_secs: 900.0,
            is_favorite: false,
            added_at: now,
            ..Default::default()
        };
        let alb_b = LocalAlbum {
            id: "alb-b".to_string(),
            title: "Reputation".to_string(),
            artist: "Taylor Swift".to_string(),
            format_badge: "DSD64".to_string(),
            sample_rate: 2_822_400,
            bit_depth: 1,
            cover_path: None,
            cover_updated_at: 0,
            folder_path: r"C:\Music\Rep".to_string(),
            track_count: 1,
            total_duration_secs: 240.0,
            is_favorite: false,
            added_at: now,
            ..Default::default()
        };
        db.upsert_local_album(&alb_a).unwrap();
        db.upsert_local_album(&alb_b).unwrap();

        db.replace_album_tracks(
            "alb-a",
            &[
                LocalTrack {
                    id: "ta-1".to_string(),
                    album_id: "alb-a".to_string(),
                    disc_no: 1,
                    track_no: 1,
                    title: "So What".to_string(),
                    artist: "Miles Davis".to_string(),
                    file_path: r"C:\Music\KOB\01 So What.flac".to_string(),
                    cue_path: None,
                    start_secs: 0.0,
                    end_secs: None,
                    duration_secs: 562.0,
                    format: "FLAC".to_string(),
                    sample_rate: 192_000,
                    bit_depth: 24,
                    channels: 2,
                    bitrate_kbps: 4800,
                    is_favorite: false,
                    cover_path: None,
                    ..Default::default()
                },
                LocalTrack {
                    id: "ta-2".to_string(),
                    album_id: "alb-a".to_string(),
                    disc_no: 1,
                    track_no: 2,
                    title: "Blue in Green".to_string(),
                    artist: "Miles Davis".to_string(),
                    file_path: r"C:\Music\KOB\02 Blue in Green.flac".to_string(),
                    cue_path: None,
                    start_secs: 0.0,
                    end_secs: None,
                    duration_secs: 338.0,
                    format: "FLAC".to_string(),
                    sample_rate: 192_000,
                    bit_depth: 24,
                    channels: 2,
                    bitrate_kbps: 4600,
                    is_favorite: false,
                    cover_path: None,
                    ..Default::default()
                },
            ],
        )
        .unwrap();
        db.replace_album_tracks(
            "alb-b",
            &[LocalTrack {
                id: "tb-1".to_string(),
                album_id: "alb-b".to_string(),
                disc_no: 1,
                track_no: 1,
                title: "Dancing With Our Hands Tied".to_string(),
                artist: "Taylor Swift".to_string(),
                file_path: r"C:\Music\Rep\_Taylor Swift-Dancing With Our Hands Tied.dsf".to_string(),
                cue_path: None,
                start_secs: 0.0,
                end_secs: None,
                duration_secs: 240.0,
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
        .unwrap();

        let all = db.list_all_local_tracks(None, None).unwrap();
        assert_eq!(all.len(), 3);
        assert_eq!(all[0].id, "ta-1");
        assert_eq!(all[0].cover_path.as_deref(), Some(r"C:\Music\KOB\cover.jpg"));
        assert_eq!(all[1].id, "ta-2");
        assert_eq!(all[2].id, "tb-1");

        let limited = db.list_all_local_tracks(None, Some(2)).unwrap();
        assert_eq!(limited.len(), 2);

        // Search by album title
        let by_album = db.list_all_local_tracks(Some("kind of blue"), None).unwrap();
        assert_eq!(by_album.len(), 2);

        // Search by file path fragment
        let by_path = db.list_all_local_tracks(Some("hands tied.dsf"), None).unwrap();
        assert_eq!(by_path.len(), 1);
        assert_eq!(by_path[0].id, "tb-1");
    }

    #[test]
    fn v4_batch_sql_and_playlist_hygiene_operations() {
        let db = Database::new_in_memory().unwrap();
        let now = Utc::now().timestamp();

        // Empty batch guards
        assert_eq!(db.set_albums_favorite_batch(&[], true).unwrap(), 0);
        assert_eq!(db.set_tracks_favorite_batch(&[], true).unwrap(), 0);
        assert_eq!(db.delete_local_albums_batch(&[]).unwrap(), 0);
        assert_eq!(db.remove_tracks_from_playlist_batch("p0", &[]).unwrap(), 0);
        assert_eq!(db.delete_playlists_batch(&[]).unwrap(), 0);
        assert_eq!(db.set_tasks_dap_sync_batch(&[], true).unwrap(), 0);
        assert!(matches!(
            db.add_tracks_to_playlist_batch("missing-pl", &[]),
            Err(AppError::NotFound(_))
        ));

        // Seed 3 albums & 4 tracks
        for (aid, title, folder) in [
            ("b-alb-1", "Batch Album 1", r"C:\Music\B1"),
            ("b-alb-2", "Batch Album 2", r"C:\Music\B2"),
            ("b-alb-3", "Batch Album 3", r"C:\Music\B3"),
        ] {
            db.upsert_local_album(&LocalAlbum {
                id: aid.to_string(),
                title: title.to_string(),
                artist: "Artist".to_string(),
                format_badge: "FLAC 24bit/96kHz".to_string(),
                sample_rate: 96_000,
                bit_depth: 24,
                cover_path: None,
                cover_updated_at: 0,
                folder_path: folder.to_string(),
                track_count: 1,
                total_duration_secs: 200.0,
                is_favorite: false,
                added_at: now,
                ..Default::default()
            })
            .unwrap();
        }

        let make_track = |tid: &str, aid: &str, no: u32, path: &str| LocalTrack {
            id: tid.to_string(),
            album_id: aid.to_string(),
            disc_no: 1,
            track_no: no,
            title: format!("Track {tid}"),
            artist: "Artist".to_string(),
            file_path: path.to_string(),
            cue_path: None,
            start_secs: 0.0,
            end_secs: None,
            duration_secs: 200.0,
            format: "FLAC".to_string(),
            sample_rate: 96_000,
            bit_depth: 24,
            channels: 2,
            bitrate_kbps: 3000,
            is_favorite: false,
            cover_path: None,
            ..Default::default()
        };

        db.replace_album_tracks(
            "b-alb-1",
            &[
                make_track("bt-1", "b-alb-1", 1, r"C:\Music\B1\01.flac"),
                make_track("bt-2", "b-alb-1", 2, r"C:\Music\B1\02.flac"),
            ],
        )
        .unwrap();
        db.replace_album_tracks(
            "b-alb-2",
            &[make_track("bt-3", "b-alb-2", 1, r"C:\Music\B2\01.flac")],
        )
        .unwrap();
        db.replace_album_tracks(
            "b-alb-3",
            &[make_track("bt-4", "b-alb-3", 1, r"C:\Music\B3\01.flac")],
        )
        .unwrap();

        db.record_album_play("b-alb-1").unwrap();
        db.record_album_play("b-alb-2").unwrap();
        db.record_cover_fetch_attempt("b-alb-1", "not_found", Some("itunes"))
            .unwrap();

        // 1 & 2. Batch album/track favorites
        let fav_albs = db
            .set_albums_favorite_batch(
                &[
                    "b-alb-1".to_string(),
                    "b-alb-2".to_string(),
                    "b-alb-1".to_string(),
                    "ghost".to_string(),
                ],
                true,
            )
            .unwrap();
        assert_eq!(fav_albs, 2);
        assert!(db.get_local_album("b-alb-1").unwrap().unwrap().is_favorite);
        assert!(db.get_local_album("b-alb-2").unwrap().unwrap().is_favorite);
        assert!(!db.get_local_album("b-alb-3").unwrap().unwrap().is_favorite);
        assert_eq!(
            db.set_albums_favorite_batch(&["b-alb-2".to_string()], false)
                .unwrap(),
            1
        );
        assert!(!db.get_local_album("b-alb-2").unwrap().unwrap().is_favorite);

        let fav_trks = db
            .set_tracks_favorite_batch(
                &[
                    "bt-1".to_string(),
                    "bt-3".to_string(),
                    "bt-1".to_string(),
                    "ghost".to_string(),
                ],
                true,
            )
            .unwrap();
        assert_eq!(fav_trks, 2);
        assert_eq!(db.list_favorite_tracks().unwrap().len(), 2);
        assert_eq!(
            db.set_tracks_favorite_batch(&["bt-1".to_string()], false)
                .unwrap(),
            1
        );
        assert_eq!(db.list_favorite_tracks().unwrap().len(), 1);

        // 4. Single-tx batch playlist add (skips missing/DAP IDs & duplicates with contiguous pos)
        let pl1 = db.create_playlist("Batch Master").unwrap();
        let added = db
            .add_tracks_to_playlist_batch(
                &pl1.id,
                &[
                    "bt-1".to_string(),
                    "dap::dev::1".to_string(),
                    "bt-1".to_string(),
                    "bt-2".to_string(),
                    "bt-3".to_string(),
                    "bt-4".to_string(),
                ],
            )
            .unwrap();
        assert_eq!(added, 4);
        assert_eq!(
            db.add_tracks_to_playlist_batch(
                &pl1.id,
                &["bt-2".to_string(), "missing".to_string()],
            )
            .unwrap(),
            0
        );

        // 6. Rename playlist
        assert!(matches!(
            db.rename_playlist(&pl1.id, "   "),
            Err(AppError::InvalidInput(_))
        ));
        assert!(matches!(
            db.rename_playlist("missing-pl", "Valid"),
            Err(AppError::NotFound(_))
        ));
        let renamed = db.rename_playlist(&pl1.id, "  旗舰母带精选  ").unwrap();
        assert_eq!(renamed.name, "旗舰母带精选");
        assert_eq!(renamed.track_count, 4);
        assert_eq!(renamed.created_at, pl1.created_at);

        // 7. Replace playlist track order (preserves unlisted tracks at tail)
        let reordered = db
            .replace_playlist_track_order(
                &pl1.id,
                &[
                    "bt-4".to_string(),
                    "bt-2".to_string(),
                    "ghost".to_string(),
                    "bt-4".to_string(),
                ],
            )
            .unwrap();
        assert_eq!(reordered, 4);
        let ordered_ids: Vec<String> = db
            .get_playlist_tracks(&pl1.id)
            .unwrap()
            .into_iter()
            .map(|t| t.id)
            .collect();
        assert_eq!(ordered_ids, vec!["bt-4", "bt-2", "bt-1", "bt-3"]);

        // 5. Batch remove from playlist & compact positions 1..=N
        let removed = db
            .remove_tracks_from_playlist_batch(
                &pl1.id,
                &["bt-2".to_string(), "bt-3".to_string(), "ghost".to_string()],
            )
            .unwrap();
        assert_eq!(removed, 2);
        {
            let conn = db.lock().unwrap();
            let mut stmt = conn
                .prepare(
                    "SELECT track_id, position FROM playlist_tracks
                     WHERE playlist_id = ?1 ORDER BY position ASC",
                )
                .unwrap();
            let pairs: Vec<(String, i64)> = stmt
                .query_map(params![pl1.id], |r| Ok((r.get(0)?, r.get(1)?)))
                .unwrap()
                .map(|r| r.unwrap())
                .collect();
            assert_eq!(
                pairs,
                vec![("bt-4".to_string(), 1), ("bt-1".to_string(), 2)]
            );
        }

        // 8. Deduplicate / clean orphaned playlist tracks & normalize positions 1..=N
        {
            let conn = db.lock().unwrap();
            conn.execute_batch("PRAGMA foreign_keys = OFF;").unwrap();
            conn.execute(
                "UPDATE playlist_tracks SET position = 10 WHERE playlist_id = ?1 AND track_id = 'bt-4'",
                params![pl1.id],
            )
            .unwrap();
            conn.execute(
                "UPDATE playlist_tracks SET position = 25 WHERE playlist_id = ?1 AND track_id = 'bt-1'",
                params![pl1.id],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO playlist_tracks (playlist_id, track_id, position, added_at)
                 VALUES (?1, 'orphan-track', 15, 100)",
                params![pl1.id],
            )
            .unwrap();
            conn.execute_batch("PRAGMA foreign_keys = ON;").unwrap();
        }
        assert_eq!(db.deduplicate_playlist_tracks(&pl1.id).unwrap(), 1);
        {
            let conn = db.lock().unwrap();
            let mut stmt = conn
                .prepare(
                    "SELECT track_id, position FROM playlist_tracks
                     WHERE playlist_id = ?1 ORDER BY position ASC",
                )
                .unwrap();
            let pairs: Vec<(String, i64)> = stmt
                .query_map(params![pl1.id], |r| Ok((r.get(0)?, r.get(1)?)))
                .unwrap()
                .map(|r| r.unwrap())
                .collect();
            assert_eq!(
                pairs,
                vec![("bt-4".to_string(), 1), ("bt-1".to_string(), 2)]
            );
        }

        // 3. Batch delete local albums (cascades playlist_tracks, local_tracks, play_stats, cover_fetch_attempts)
        let del_albs = db
            .delete_local_albums_batch(&[
                "b-alb-1".to_string(),
                "b-alb-2".to_string(),
                "b-alb-1".to_string(),
                "ghost".to_string(),
            ])
            .unwrap();
        assert_eq!(del_albs, 2);
        assert!(db.get_local_album("b-alb-1").unwrap().is_none());
        assert!(db.get_local_album("b-alb-2").unwrap().is_none());
        assert!(db.get_local_album("b-alb-3").unwrap().is_some());
        assert!(db.get_cover_fetch_attempt("b-alb-1").unwrap().is_none());
        assert!(db.list_album_play_stats().unwrap().is_empty());
        let surviving_pl_tracks = db.get_playlist_tracks(&pl1.id).unwrap();
        assert_eq!(surviving_pl_tracks.len(), 1);
        assert_eq!(surviving_pl_tracks[0].id, "bt-4");

        // 9. Batch delete playlists
        let pl2 = db.create_playlist("Second").unwrap();
        let del_pls = db
            .delete_playlists_batch(&[pl1.id.clone(), pl2.id.clone(), "ghost".to_string()])
            .unwrap();
        assert_eq!(del_pls, 2);
        assert!(db.list_playlists().unwrap().is_empty());

        // 10. Batch update tasks sync_to_dap
        for tid in ["task-b1", "task-b2"] {
            db.upsert_task(&DownloadTask {
                id: tid.to_string(),
                album_id: "site-alb".to_string(),
                album_title: "Site Album".to_string(),
                artist: "Artist".to_string(),
                cover_url: String::new(),
                format_badge: "FLAC".to_string(),
                share_url: "https://pan.baidu.com/s/1".to_string(),
                share_pwd: None,
                unzip_password: None,
                target_dir: r"C:\Music".to_string(),
                output_dir: None,
                stage: TaskStage::Queued,
                progress: 0.0,
                speed_bytes_per_sec: 0,
                downloaded_bytes: 0,
                total_bytes: 0,
                eta_seconds: None,
                message: String::new(),
                error_detail: None,
                cloud_temp_path: None,
                local_archive_paths: vec![],
                selected_fs_ids: None,
                selected_track_names: None,
                sync_to_dap: false,
                dap_synced: false,
                created_at: 100,
                updated_at: 100,
            })
            .unwrap();
        }
        let updated_tasks = db
            .set_tasks_dap_sync_batch(
                &[
                    "task-b1".to_string(),
                    "task-b2".to_string(),
                    "task-b1".to_string(),
                    "ghost".to_string(),
                ],
                true,
            )
            .unwrap();
        assert_eq!(updated_tasks, 2);
        let tb1 = db.get_task("task-b1").unwrap().unwrap();
        assert!(tb1.sync_to_dap);
        assert!(tb1.updated_at >= 100);
        assert_eq!(
            db.set_tasks_dap_sync_batch(&["task-b2".to_string()], false)
                .unwrap(),
            1
        );
        assert!(!db.get_task("task-b2").unwrap().unwrap().sync_to_dap);
    }

    #[test]
    fn optical_disc_cache_crud_and_cover_preservation() {
        let db = Database::new_in_memory().unwrap();
        let tmp_dir = tempfile::tempdir().unwrap();
        let cover_file_a = tmp_dir.path().join("disc_001_a.jpg");
        let cover_file_b = tmp_dir.path().join("disc_001_b.png");
        std::fs::write(&cover_file_a, b"fake-jpeg-bytes").unwrap();
        std::fs::write(&cover_file_b, b"fake-png-bytes").unwrap();
        let cover_a_str = cover_file_a.to_string_lossy().into_owned();
        let cover_b_str = cover_file_b.to_string_lossy().into_owned();

        // Missing lookup & delete
        assert!(db.get_optical_disc_cache("mb-disc-001").unwrap().is_none());
        assert!(!db.delete_optical_disc_cache("mb-disc-001").unwrap());

        // Cover update before row exists inserts minimal placeholder row without error
        db.update_optical_disc_cover("mb-disc-001", Some(&cover_a_str), 1_700_100_000)
            .unwrap();
        let placeholder = db.get_optical_disc_cache("mb-disc-001").unwrap().unwrap();
        assert_eq!(placeholder.disc_id, "mb-disc-001");
        assert_eq!(placeholder.cover_path.as_deref(), Some(cover_a_str.as_str()));
        assert_eq!(placeholder.cover_updated_at, 1_700_100_000);
        assert!(!placeholder.user_edited);
        assert!(placeholder.tracks.is_empty());

        // Non-user-edited upsert with cover_path = None preserves existing cover & cover_updated_at
        let record = CachedOpticalDiscRecord {
            disc_id: "mb-disc-001".to_string(),
            title: " Goldberg Variations ".trim().to_string(),
            artist: "Glenn Gould".to_string(),
            year: Some("1981".to_string()),
            label: Some("Sony Classical".to_string()),
            catalog_no: Some("SMK 52619".to_string()),
            release_mbid: Some("11111111-2222-3333-4444-555555555555".to_string()),
            metadata_source: "musicbrainz".to_string(),
            tracks: vec![
                CachedOpticalTrackMeta {
                    track_no: 1,
                    title: "Aria".to_string(),
                    artist: "Glenn Gould".to_string(),
                    isrc: Some("USSM18100001".to_string()),
                },
                CachedOpticalTrackMeta {
                    track_no: 2,
                    title: "Variation 1 a 1 Clav.".to_string(),
                    artist: "Glenn Gould".to_string(),
                    isrc: None,
                },
            ],
            cover_path: None,
            cover_updated_at: 0,
            user_edited: false,
            updated_at: 1_700_200_000,
        };
        db.upsert_optical_disc_cache(&record).unwrap();

        let loaded = db.get_optical_disc_cache("mb-disc-001").unwrap().unwrap();
        assert_eq!(loaded.title, "Goldberg Variations");
        assert_eq!(loaded.artist, "Glenn Gould");
        assert_eq!(loaded.year.as_deref(), Some("1981"));
        assert_eq!(loaded.label.as_deref(), Some("Sony Classical"));
        assert_eq!(loaded.catalog_no.as_deref(), Some("SMK 52619"));
        assert_eq!(
            loaded.release_mbid.as_deref(),
            Some("11111111-2222-3333-4444-555555555555")
        );
        assert_eq!(loaded.metadata_source, "musicbrainz");
        assert_eq!(loaded.tracks.len(), 2);
        assert_eq!(loaded.tracks[0].isrc.as_deref(), Some("USSM18100001"));
        assert_eq!(loaded.cover_path.as_deref(), Some(cover_a_str.as_str()));
        assert_eq!(loaded.cover_updated_at, 1_700_100_000);
        assert!(!loaded.user_edited);
        assert_eq!(loaded.updated_at, 1_700_200_000);

        // If cover file disappears from disk, get_optical_disc_cache returns cover_path: None
        std::fs::remove_file(&cover_file_a).unwrap();
        let after_missing_file = db.get_optical_disc_cache("mb-disc-001").unwrap().unwrap();
        assert!(after_missing_file.cover_path.is_none());

        // Updating cover to new existing file restores cover_path
        db.update_optical_disc_cover("mb-disc-001", Some(&cover_b_str), 1_700_300_000)
            .unwrap();
        let after_cover_b = db.get_optical_disc_cache("mb-disc-001").unwrap().unwrap();
        assert_eq!(
            after_cover_b.cover_path.as_deref(),
            Some(cover_b_str.as_str())
        );
        assert_eq!(after_cover_b.cover_updated_at, 1_700_300_000);

        // User-edited upsert updates user_edited flag and fields cleanly
        let mut user_rec = after_cover_b.clone();
        user_rec.title = "Goldberg Variations (1981 Studio Recording)".to_string();
        user_rec.user_edited = true;
        user_rec.updated_at = 1_700_400_000;
        db.upsert_optical_disc_cache(&user_rec).unwrap();

        let after_user_edit = db.get_optical_disc_cache("mb-disc-001").unwrap().unwrap();
        assert!(after_user_edit.user_edited);
        assert_eq!(
            after_user_edit.title,
            "Goldberg Variations (1981 Studio Recording)"
        );
        assert_eq!(
            after_user_edit.cover_path.as_deref(),
            Some(cover_b_str.as_str())
        );

        // Delete row
        assert!(db.delete_optical_disc_cache("mb-disc-001").unwrap());
        assert!(db.get_optical_disc_cache("mb-disc-001").unwrap().is_none());
        assert!(!db.delete_optical_disc_cache("mb-disc-001").unwrap());
    }

    #[test]
    fn sqlite_wal_pragmas_indices_dpapi_migration_and_orphan_cover_hygiene() {
        let tmp = tempfile::tempdir().unwrap();
        let db_path = tmp.path().join("wal_audit.db");
        let db = Database::open(&db_path).unwrap();

        // 1. Verify WAL, synchronous=NORMAL(1), foreign_keys=ON(1), busy_timeout >= 5000ms, and indices
        {
            let conn = db.lock().unwrap();
            let journal_mode: String = conn
                .query_row("PRAGMA journal_mode;", [], |r| r.get(0))
                .unwrap();
            assert_eq!(journal_mode.to_ascii_lowercase(), "wal");

            let synchronous: i64 = conn
                .query_row("PRAGMA synchronous;", [], |r| r.get(0))
                .unwrap();
            assert_eq!(synchronous, 1, "PRAGMA synchronous must be NORMAL (1)");

            let foreign_keys: i64 = conn
                .query_row("PRAGMA foreign_keys;", [], |r| r.get(0))
                .unwrap();
            assert_eq!(foreign_keys, 1, "PRAGMA foreign_keys must be ON (1)");

            let busy_timeout: i64 = conn
                .query_row("PRAGMA busy_timeout;", [], |r| r.get(0))
                .unwrap();
            assert!(
                busy_timeout >= 5000,
                "busy_timeout must be >= 5000ms, got {busy_timeout}"
            );

            for expected_idx in [
                "idx_local_albums_fav",
                "idx_local_albums_artist_title",
                "idx_local_tracks_artist_title",
                "idx_tasks_created_at",
                "idx_tasks_stage",
                "idx_playlist_tracks_order",
                "idx_local_album_play_stats_ranking",
            ] {
                let exists: i64 = conn
                    .query_row(
                        "SELECT COUNT(1) FROM sqlite_master WHERE type = 'index' AND name = ?1",
                        params![expected_idx],
                        |r| r.get(0),
                    )
                    .unwrap();
                assert_eq!(exists, 1, "Missing expected SQLite index: {expected_idx}");
            }
        }

        // 2. Simulate cross-machine migrated DB with foreign/corrupt DPAPI secret & task password
        {
            let conn = db.lock().unwrap();
            conn.execute(
                "INSERT INTO kv_secrets (key, value_enc, updated_at) VALUES (?1, ?2, ?3)",
                params!["baidu_refresh_token", "dpapi:v1:FOREIGN_MACHINE_BLOB_AAAA", 12345],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO tasks (
                    id, album_id, album_title, artist, cover_url, format_badge,
                    share_url, share_pwd_enc, unzip_password_enc, target_dir,
                    stage, progress, created_at, updated_at
                 ) VALUES (
                    'migrated-task', 'a1', 'Album', 'Artist', '', 'FLAC',
                    'https://pan.baidu.com/s/1', 'dpapi:v1:BAD_BLOB_1', 'dpapi:v1:BAD_BLOB_2', 'C:\\Music',
                    'Paused', 0.0, 100, 100
                 )",
                [],
            )
            .unwrap();
        }

        // Must degrade gracefully to None / false and clear unreadable kv_secrets row
        assert!(!db.has_secret("baidu_refresh_token").unwrap());
        assert_eq!(db.get_secret("baidu_refresh_token").unwrap(), None);
        let remaining_corrupt: i64 = db
            .lock()
            .unwrap()
            .query_row(
                "SELECT COUNT(1) FROM kv_secrets WHERE key = 'baidu_refresh_token'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(remaining_corrupt, 0, "Unreadable migrated DPAPI secret must be pruned cleanly");

        let migrated_task = db.get_task("migrated-task").unwrap().unwrap();
        assert_eq!(migrated_task.share_pwd, None);
        assert_eq!(migrated_task.unzip_password, None);

        // 3. Orphan cached-cover cleanup strictly prunes only unreferenced cache files
        let covers_dir = tmp.path().join("covers");
        let dap_covers_dir = tmp.path().join("dap_covers");
        let booklets_dir = dap_covers_dir.join("booklets").join("hash1");
        let optical_covers_dir = tmp.path().join("optical_covers");
        let user_album_dir = tmp.path().join("UserMusic").join("Miles Davis - Kind of Blue");
        std::fs::create_dir_all(&covers_dir).unwrap();
        std::fs::create_dir_all(&booklets_dir).unwrap();
        std::fs::create_dir_all(&optical_covers_dir).unwrap();
        std::fs::create_dir_all(&user_album_dir).unwrap();

        let ref_local_cover = covers_dir.join("alb_keep.jpg");
        let orphan_local_cover = covers_dir.join("alb_orphan.jpg");
        let ref_dap_cover = dap_covers_dir.join("dap_keep.png");
        let orphan_dap_cover = dap_covers_dir.join("dap_orphan.webp");
        let booklet_page = booklets_dir.join("page01.jpg");
        let orphan_optical_cover = optical_covers_dir.join("disc_orphan.jpg");
        let user_folder_cover = user_album_dir.join("unreferenced_front.jpg");

        for p in [
            &ref_local_cover,
            &orphan_local_cover,
            &ref_dap_cover,
            &orphan_dap_cover,
            &booklet_page,
            &orphan_optical_cover,
            &user_folder_cover,
        ] {
            std::fs::write(p, b"\xFF\xD8\xFF\xE0cover_bytes").unwrap();
        }

        db.upsert_local_album(&LocalAlbum {
            id: "alb-keep".to_string(),
            title: "Kind of Blue".to_string(),
            artist: "Miles Davis".to_string(),
            format_badge: "FLAC".to_string(),
            sample_rate: 96_000,
            bit_depth: 24,
            cover_path: Some(ref_local_cover.to_string_lossy().into_owned()),
            cover_updated_at: 1,
            folder_path: user_album_dir.to_string_lossy().into_owned(),
            track_count: 1,
            total_duration_secs: 300.0,
            is_favorite: false,
            added_at: 1,
            ..Default::default()
        })
        .unwrap();

        db.upsert_dap_track_meta_batch(&[CachedDapTrackMeta {
            cache_key: "dev::1".to_string(),
            device_id: "dev".to_string(),
            sample_rate: 96_000,
            bit_depth: 24,
            channels: 2,
            duration_secs: 200.0,
            bitrate_kbps: 3000,
            cover_path: Some(ref_dap_cover.to_string_lossy().into_owned()),
        }])
        .unwrap();

        let pruned = db
            .prune_orphan_cached_covers(
                &covers_dir,
                &dap_covers_dir,
                Some(&optical_covers_dir),
                0,
            )
            .unwrap();
        assert_eq!(pruned, 3);
        assert!(ref_local_cover.is_file());
        assert!(ref_dap_cover.is_file());
        assert!(booklet_page.is_file(), "Booklet cache subdirectory must be preserved");
        assert!(user_folder_cover.is_file(), "User album folder files must NEVER be touched");
        assert!(!orphan_local_cover.exists());
        assert!(!orphan_dap_cover.exists());
        assert!(!orphan_optical_cover.exists());

        // Passing a user album folder by mistake must be refused by protected_user_roots guard
        let refused = db
            .prune_orphan_cached_covers(&user_album_dir, &user_album_dir, None, 0)
            .unwrap();
        assert_eq!(refused, 0);
        assert!(user_folder_cover.is_file());
    }

    #[test]
    fn v80_play_history_lyric_offsets_and_online_lyrics_cache_crud() {
        let db = Database::new_in_memory().unwrap();

        // Track & album play history
        db.record_album_play("alb-1").unwrap();
        db.record_track_play("trk-1", "alb-1").unwrap();
        db.record_track_play("trk-1", "alb-1").unwrap();
        db.record_track_play("dap::dev::t1", "alb-1").unwrap();

        let hist = db.get_play_history().unwrap();
        assert_eq!(hist.album_stats.len(), 1);
        assert_eq!(hist.album_stats[0].album_id, "alb-1");
        assert_eq!(hist.track_stats.len(), 1);
        assert_eq!(hist.track_stats[0].track_id, "trk-1");
        assert_eq!(hist.track_stats[0].play_count, 2);

        // Lyric offsets with [-30_000, +30_000] clamping
        assert_eq!(db.get_lyric_offset("trk-1").unwrap(), 0);
        assert_eq!(db.get_lyric_offset("   ").unwrap(), 0);
        assert_eq!(db.set_lyric_offset("trk-1", 1_500).unwrap(), 1_500);
        assert_eq!(db.get_lyric_offset("trk-1").unwrap(), 1_500);
        assert_eq!(db.set_lyric_offset("trk-1", 99_999).unwrap(), 30_000);
        assert_eq!(db.get_lyric_offset("trk-1").unwrap(), 30_000);
        assert_eq!(db.set_lyric_offset("trk-1", -88_888).unwrap(), -30_000);
        assert_eq!(db.get_lyric_offset("trk-1").unwrap(), -30_000);
        assert!(matches!(
            db.set_lyric_offset("  ", 500),
            Err(AppError::InvalidInput(_))
        ));

        // Online lyrics cache CRUD
        assert!(db.get_lyrics_cache_entry("trk-1").unwrap().is_none());
        db.set_lyrics_cache_entry("trk-1", "miss", None, 1_700_000_000)
            .unwrap();
        assert_eq!(
            db.get_lyrics_cache_entry("trk-1").unwrap(),
            Some(("miss".to_string(), None, 1_700_000_000))
        );
        db.set_lyrics_cache_entry(
            "trk-1",
            "hit",
            Some(r"C:\cache\abc.lrc"),
            1_700_000_500,
        )
        .unwrap();
        assert_eq!(
            db.get_lyrics_cache_entry("trk-1").unwrap(),
            Some((
                "hit".to_string(),
                Some(r"C:\cache\abc.lrc".to_string()),
                1_700_000_500
            ))
        );
    }

    #[test]
    fn v11_classical_schema_migration_idempotent_search_and_metadata_persistence() {
        let tmp = tempfile::tempdir().unwrap();
        let db_path = tmp.path().join("legacy_v10.db");

        // 1. Seed a legacy pre-v11.0 SQLite database WITHOUT composer/label/catalog_no/release_year columns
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
                    is_favorite INTEGER NOT NULL DEFAULT 0
                );
                INSERT INTO local_albums (
                    id, title, artist, format_badge, sample_rate, bit_depth,
                    folder_path, track_count, total_duration_secs, is_favorite, added_at
                ) VALUES (
                    'legacy-alb', 'Legacy Album', 'Legacy Artist', 'FLAC 24bit/96kHz', 96000, 24,
                    'C:\Music\Legacy', 1, 240.0, 0, 100
                );
                "#,
            )
            .unwrap();
        }

        // Opening twice proves idempotent ALTER TABLE migration & index creation
        let db1 = Database::open(&db_path).unwrap();
        drop(db1);
        let db = Database::open(&db_path).unwrap();

        {
            let conn = db.lock().unwrap();
            for idx in [
                "idx_local_albums_composer",
                "idx_local_albums_label",
                "idx_local_albums_year",
            ] {
                let exists: i64 = conn
                    .query_row(
                        "SELECT COUNT(1) FROM sqlite_master WHERE type = 'index' AND name = ?1",
                        params![idx],
                        |r| r.get(0),
                    )
                    .unwrap();
                assert_eq!(exists, 1, "missing v11.0 index {idx}");
            }
        }

        let legacy = db.get_local_album("legacy-alb").unwrap().unwrap();
        assert_eq!(legacy.composer, "");
        assert_eq!(legacy.label, "");
        assert_eq!(legacy.catalog_no, "");
        assert_eq!(legacy.release_year, 0);

        // 2. Insert classical & jazz albums with rich composer/label/catalog_no/release_year
        let now = Utc::now().timestamp();
        let mahler = LocalAlbum {
            id: "alb-mahler".to_string(),
            title: "Symphony No. 5".to_string(),
            artist: "Berliner Philharmoniker".to_string(),
            format_badge: "FLAC 24bit/96kHz".to_string(),
            sample_rate: 96_000,
            bit_depth: 24,
            folder_path: r"C:\Music\Mahler5".to_string(),
            track_count: 1,
            total_duration_secs: 700.0,
            added_at: now,
            composer: "Gustav Mahler".to_string(),
            label: "Deutsche Grammophon".to_string(),
            catalog_no: "DG 477 5569".to_string(),
            release_year: 1973,
            ..Default::default()
        };
        let koln = LocalAlbum {
            id: "alb-ecm".to_string(),
            title: "The Koln Concert".to_string(),
            artist: "Keith Jarrett".to_string(),
            format_badge: "FLAC 24bit/96kHz".to_string(),
            sample_rate: 96_000,
            bit_depth: 24,
            folder_path: r"C:\Music\Koln".to_string(),
            track_count: 1,
            total_duration_secs: 1500.0,
            added_at: now,
            composer: "Keith Jarrett".to_string(),
            label: "ECM Records".to_string(),
            catalog_no: "ECM 1064/65".to_string(),
            release_year: 1975,
            ..Default::default()
        };
        let kind_of_blue = LocalAlbum {
            id: "alb-1959".to_string(),
            title: "Kind of Blue".to_string(),
            artist: "Miles Davis".to_string(),
            format_badge: "DSD64".to_string(),
            sample_rate: 2_822_400,
            bit_depth: 1,
            folder_path: r"C:\Music\KOB".to_string(),
            track_count: 1,
            total_duration_secs: 560.0,
            added_at: now,
            composer: "Miles Davis".to_string(),
            label: "Blue Note / Columbia".to_string(),
            catalog_no: "CS 8163".to_string(),
            release_year: 1959,
            ..Default::default()
        };
        for alb in [&mahler, &koln, &kind_of_blue] {
            db.upsert_local_album(alb).unwrap();
        }
        db.replace_album_tracks(
            "alb-mahler",
            &[LocalTrack {
                id: "t-m5-1".to_string(),
                album_id: "alb-mahler".to_string(),
                disc_no: 1,
                track_no: 1,
                title: "I. Trauermarsch".to_string(),
                artist: "Berliner Philharmoniker".to_string(),
                file_path: r"C:\Music\Mahler5\01.flac".to_string(),
                duration_secs: 700.0,
                format: "FLAC".to_string(),
                sample_rate: 96_000,
                bit_depth: 24,
                channels: 2,
                composer: "Gustav Mahler".to_string(),
                ..Default::default()
            }],
        )
        .unwrap();

        // Search across composer, label, catalog_no, and release_year
        assert_eq!(db.list_local_albums(None, Some("ECM"), false).unwrap().len(), 1);
        assert_eq!(db.list_local_albums(None, Some("Blue Note"), false).unwrap().len(), 1);
        assert_eq!(db.list_local_albums(None, Some("DG"), false).unwrap().len(), 1);
        assert_eq!(db.list_local_albums(None, Some("Mahler"), false).unwrap().len(), 1);
        assert_eq!(db.list_local_albums(None, Some("1959"), false).unwrap().len(), 1);
        assert_eq!(db.list_all_local_tracks(Some("Mahler"), None).unwrap().len(), 1);
        assert_eq!(db.list_all_local_tracks(Some("DG 477"), None).unwrap().len(), 1);
        assert_eq!(db.list_all_local_tracks(Some("1973"), None).unwrap().len(), 1);

        // Optional metadata update preserves non-empty fields when None
        let updated = db
            .update_local_album_classical_fields_opt(
                "alb-mahler",
                None,
                Some("Deutsche Grammophon Originals"),
                None,
                None,
            )
            .unwrap();
        assert_eq!(updated.composer, "Gustav Mahler");
        assert_eq!(updated.label, "Deutsche Grammophon Originals");
        assert_eq!(updated.catalog_no, "DG 477 5569");
        assert_eq!(updated.release_year, 1973);

        // Backfill helper updates empty legacy album + track composer cleanly
        db.update_album_classical_metadata("legacy-alb", "J.S. Bach", "Sony Classical", "SMK 52619", 1981)
            .unwrap();
        let backfilled = db.get_local_album("legacy-alb").unwrap().unwrap();
        assert_eq!(backfilled.composer, "J.S. Bach");
        assert_eq!(backfilled.label, "Sony Classical");
        assert_eq!(backfilled.catalog_no, "SMK 52619");
        assert_eq!(backfilled.release_year, 1981);

        db.update_track_composer("t-m5-1", "Gustav Mahler (1860-1911)")
            .unwrap();
        assert_eq!(
            db.get_local_track("t-m5-1").unwrap().unwrap().composer,
            "Gustav Mahler (1860-1911)"
        );
    }

    #[test]
    fn v11_replace_album_tracks_preserves_ids_across_rename_and_swap_plus_in_place_helpers() {
        let db = Database::new_in_memory().unwrap();
        let now = Utc::now().timestamp();

        db.upsert_local_album(&LocalAlbum {
            id: "alb-norm".to_string(),
            title: "Kind of Blue".to_string(),
            artist: "Miles Davis".to_string(),
            format_badge: "FLAC 24bit/192kHz".to_string(),
            sample_rate: 192_000,
            bit_depth: 24,
            folder_path: r"C:\Music\KOB".to_string(),
            track_count: 2,
            total_duration_secs: 900.0,
            added_at: now,
            ..Default::default()
        })
        .unwrap();

        let t1 = LocalTrack {
            id: "orig-id-1".to_string(),
            album_id: "alb-norm".to_string(),
            disc_no: 1,
            track_no: 1,
            title: "So What".to_string(),
            artist: "Miles Davis".to_string(),
            file_path: r"C:\Music\KOB\01.flac".to_string(),
            duration_secs: 562.0,
            format: "FLAC".to_string(),
            sample_rate: 192_000,
            bit_depth: 24,
            channels: 2,
            composer: "Miles Davis".to_string(),
            ..Default::default()
        };
        let t2 = LocalTrack {
            id: "orig-id-2".to_string(),
            album_id: "alb-norm".to_string(),
            disc_no: 1,
            track_no: 2,
            title: "Freddie Freeloader".to_string(),
            artist: "Miles Davis".to_string(),
            file_path: r"C:\Music\KOB\02.flac".to_string(),
            duration_secs: 338.0,
            format: "FLAC".to_string(),
            sample_rate: 192_000,
            bit_depth: 24,
            channels: 2,
            ..Default::default()
        };
        db.replace_album_tracks("alb-norm", &[t1, t2]).unwrap();

        // Attach favorites, playlist entry, play stats, lyric offsets, and probe cache
        assert!(db.toggle_track_favorite("orig-id-1").unwrap());
        let pl = db.create_playlist("Jazz Canon").unwrap();
        db.add_to_playlist(&pl.id, "orig-id-1").unwrap();
        db.record_track_play("orig-id-1", "alb-norm").unwrap();
        db.record_track_play("orig-id-1", "alb-norm").unwrap();
        db.set_lyric_offset("orig-id-1", 1_250).unwrap();
        db.set_lyric_offset("zero-key", 0).unwrap();

        let offsets = db.list_all_lyric_offsets().unwrap();
        assert_eq!(offsets.len(), 1);
        assert_eq!(offsets[0].0, "orig-id-1");
        assert_eq!(offsets[0].1, 1_250);

        db.upsert_local_probe_cache_batch(&[
            (r"c:/music/kob/01.flac".to_string(), 1000, 10, "{}".to_string()),
            (r"C:\Music\KOB\02.flac".to_string(), 2000, 20, "{}".to_string()),
        ])
        .unwrap();

        // In-place file path rename + probe cache invalidation + tag update
        let updated_paths = db
            .update_tracks_file_paths_in_place(&[
                ("orig-id-1".to_string(), r"C:\Music\KOB\01 - So What.flac".to_string()),
                ("orig-id-2".to_string(), r"C:\Music\KOB\02 - Freddie Freeloader.flac".to_string()),
            ])
            .unwrap();
        assert_eq!(updated_paths, 2);

        let invalidated = db
            .invalidate_probe_cache_paths(&[
                r"C:\Music\KOB\01.flac".to_string(),
                r"C:\Music\KOB\02.flac".to_string(),
            ])
            .unwrap();
        assert_eq!(invalidated, 2);
        assert!(db.load_local_probe_cache_map().unwrap().is_empty());

        let updated_tags = db
            .update_tracks_tags_in_place(
                "alb-norm",
                &[(
                    "orig-id-2".to_string(),
                    1,
                    2,
                    "Freddie Freeloader (Master)".to_string(),
                    "Miles Davis Sextet".to_string(),
                )],
            )
            .unwrap();
        assert_eq!(updated_tags, 1);
        assert_eq!(
            db.get_local_track("orig-id-2").unwrap().unwrap().title,
            "Freddie Freeloader (Master)"
        );

        // Simulate future scanner rescan generating brand-new MD5 IDs for the renamed paths!
        let rescanned_t1 = LocalTrack {
            id: "new-md5-id-1".to_string(),
            album_id: "alb-norm".to_string(),
            disc_no: 1,
            track_no: 1,
            title: "So What".to_string(),
            artist: "Miles Davis".to_string(),
            file_path: r"C:\Music\KOB\01 - So What.flac".to_string(),
            duration_secs: 562.0,
            format: "FLAC".to_string(),
            sample_rate: 192_000,
            bit_depth: 24,
            channels: 2,
            ..Default::default()
        };
        let rescanned_t2 = LocalTrack {
            id: "new-md5-id-2".to_string(),
            album_id: "alb-norm".to_string(),
            disc_no: 1,
            track_no: 2,
            title: "Freddie Freeloader (Master)".to_string(),
            artist: "Miles Davis Sextet".to_string(),
            file_path: r"C:\Music\KOB\02 - Freddie Freeloader.flac".to_string(),
            duration_secs: 338.0,
            format: "FLAC".to_string(),
            sample_rate: 192_000,
            bit_depth: 24,
            channels: 2,
            ..Default::default()
        };
        db.replace_album_tracks("alb-norm", &[rescanned_t1, rescanned_t2])
            .unwrap();

        // Verify original track IDs, favorites, playlists, play stats, lyric offsets & composer ALL survived!
        let tracks_after = db.get_album_tracks("alb-norm").unwrap();
        assert_eq!(tracks_after.len(), 2);
        assert_eq!(tracks_after[0].id, "orig-id-1");
        assert!(tracks_after[0].is_favorite);
        assert_eq!(tracks_after[0].composer, "Miles Davis");
        assert_eq!(tracks_after[1].id, "orig-id-2");

        let pl_tracks = db.get_playlist_tracks(&pl.id).unwrap();
        assert_eq!(pl_tracks.len(), 1);
        assert_eq!(pl_tracks[0].id, "orig-id-1");

        let hist = db.get_play_history().unwrap();
        assert_eq!(hist.track_stats.len(), 1);
        assert_eq!(hist.track_stats[0].track_id, "orig-id-1");
        assert_eq!(hist.track_stats[0].play_count, 2);
        assert_eq!(db.get_lyric_offset("orig-id-1").unwrap(), 1_250);

        // Also test `with_transaction` rollback on error and commit on Ok
        let err_res: AppResult<()> = db.with_transaction(|tx| {
            tx.execute(
                "UPDATE local_albums SET label = 'SHOULD_ROLLBACK' WHERE id = 'alb-norm'",
                [],
            )?;
            Err(AppError::Internal("abort".to_string()))
        });
        assert!(err_res.is_err());
        assert_eq!(db.get_local_album("alb-norm").unwrap().unwrap().label, "");

        db.with_transaction(|tx| {
            tx.execute(
                "UPDATE local_albums SET label = 'Columbia' WHERE id = 'alb-norm'",
                [],
            )?;
            Ok(())
        })
        .unwrap();
        assert_eq!(
            db.get_local_album("alb-norm").unwrap().unwrap().label,
            "Columbia"
        );
    }

    #[test]
    fn v12_official_dr_migration_rescan_preservation_and_smart_playlists_crud_eval() {
        let tmp = tempfile::tempdir().unwrap();
        let db_path = tmp.path().join("legacy_v11.db");

        // 1. Seed a legacy v11.0 SQLite DB WITHOUT `official_dr` or `smart_playlists`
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
                    added_at INTEGER NOT NULL,
                    composer TEXT NOT NULL DEFAULT '',
                    label TEXT NOT NULL DEFAULT '',
                    catalog_no TEXT NOT NULL DEFAULT '',
                    release_year INTEGER NOT NULL DEFAULT 0
                );
                INSERT INTO local_albums (
                    id, title, artist, format_badge, sample_rate, bit_depth,
                    folder_path, track_count, total_duration_secs, is_favorite, added_at
                ) VALUES (
                    'legacy-v11', 'Legacy V11', 'Artist', 'FLAC 24bit/96kHz', 96000, 24,
                    'C:\Music\LegacyV11', 1, 300.0, 0, 1000
                );
                "#,
            )
            .unwrap();
        }

        // Open twice to prove idempotent migration, index creation, and preset seeding
        let db1 = Database::open(&db_path).unwrap();
        drop(db1);
        let db = Database::open(&db_path).unwrap();

        {
            let conn = db.lock().unwrap();
            let dr_idx_exists: i64 = conn
                .query_row(
                    "SELECT COUNT(1) FROM sqlite_master WHERE type = 'index' AND name = 'idx_local_albums_dr'",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(dr_idx_exists, 1, "missing idx_local_albums_dr");
        }

        // 2. Verify `set_album_official_dr` clamping + CRITICAL preservation across rescan upserts!
        assert_eq!(db.get_local_album("legacy-v11").unwrap().unwrap().official_dr, 0);
        assert!(db.set_album_official_dr("legacy-v11", 14).unwrap());
        assert_eq!(db.get_local_album("legacy-v11").unwrap().unwrap().official_dr, 14);
        assert_eq!(
            db.get_local_album_by_folder(r"C:\Music\LegacyV11")
                .unwrap()
                .unwrap()
                .official_dr,
            14
        );
        assert_eq!(db.list_local_albums(None, None, false).unwrap()[0].official_dr, 14);

        // Routine library rescan passes `official_dr: 0` -> MUST NOT wipe measured DR14!
        db.upsert_local_album(&LocalAlbum {
            id: "legacy-v11-new-id".to_string(),
            title: "Legacy V11 Rescanned".to_string(),
            artist: "Artist".to_string(),
            format_badge: "FLAC 24bit/96kHz".to_string(),
            sample_rate: 96_000,
            bit_depth: 24,
            folder_path: r"C:\Music\LegacyV11".to_string(),
            track_count: 2,
            total_duration_secs: 600.0,
            is_favorite: false,
            added_at: 2000,
            official_dr: 0,
            ..Default::default()
        })
        .unwrap();
        let after_rescan = db
            .get_local_album_by_folder(r"C:\Music\LegacyV11")
            .unwrap()
            .unwrap();
        assert_eq!(after_rescan.title, "Legacy V11 Rescanned");
        assert_eq!(
            after_rescan.official_dr, 14,
            "routine rescan with official_dr=0 must preserve measured DR"
        );

        // Explicit positive DR in upsert updates it, and > 24 clamps to 24
        db.upsert_local_album(&LocalAlbum {
            official_dr: 30,
            ..after_rescan.clone()
        })
        .unwrap();
        assert_eq!(
            db.get_local_album(&after_rescan.id).unwrap().unwrap().official_dr,
            24
        );
        assert!(!db.set_album_official_dr("missing-alb", 12).unwrap());
        assert!(matches!(
            db.set_album_official_dr("   ", 12),
            Err(AppError::InvalidInput(_))
        ));

        // Remove legacy row so smart playlist assertions have exact fixture counts
        db.delete_local_album(&after_rescan.id).unwrap();

        // 3. Verify all 4 built-in smart playlists are seeded in exact canonical order
        let builtins = db.list_smart_playlists().unwrap();
        assert_eq!(builtins.len(), 4);
        assert_eq!(
            builtins.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(),
            vec![
                "builtin-high-dr",
                "builtin-master-hires",
                "builtin-unplayed-30d",
                "builtin-recent-frequent",
            ]
        );
        assert_eq!(builtins[0].name, "高动态典藏 (DR12+)");
        assert_eq!(builtins[0].rules.min_dr, Some(12));
        assert_eq!(builtins[0].sort_order, "drDesc");
        assert!(builtins.iter().all(|p| p.is_builtin));

        // 4. Seed 5 diverse albums, tracks, and play stats for smart playlist evaluation
        let now = Utc::now().timestamp();
        let day = 86_400_i64;

        let albums_fixture = [
            LocalAlbum {
                id: "sp-mahler".to_string(),
                title: "Symphony No. 5".to_string(),
                artist: "Berliner Philharmoniker".to_string(),
                format_badge: "FLAC 24bit/192kHz".to_string(),
                sample_rate: 192_000,
                bit_depth: 24,
                folder_path: r"C:\Music\SP\Mahler5".to_string(),
                track_count: 2,
                total_duration_secs: 900.0,
                is_favorite: true,
                added_at: now - 45 * day,
                composer: "Gustav Mahler".to_string(),
                label: "Deutsche Grammophon".to_string(),
                catalog_no: "DG 477 5569".to_string(),
                release_year: 1973,
                official_dr: 15,
                ..Default::default()
            },
            LocalAlbum {
                id: "sp-dsd".to_string(),
                title: "The Koln Concert".to_string(),
                artist: "Keith Jarrett".to_string(),
                format_badge: "DSD64".to_string(),
                sample_rate: 2_822_400,
                bit_depth: 1,
                folder_path: r"C:\Music\SP\Koln".to_string(),
                track_count: 1,
                total_duration_secs: 1560.0,
                is_favorite: false,
                added_at: now - 5 * day,
                composer: "Keith Jarrett".to_string(),
                label: "ECM Records".to_string(),
                catalog_no: "ECM 1064/65".to_string(),
                release_year: 1975,
                official_dr: 12,
                ..Default::default()
            },
            LocalAlbum {
                id: "sp-cd".to_string(),
                title: "Kind of Blue".to_string(),
                artist: "Miles Davis".to_string(),
                format_badge: "FLAC 16bit/44.1kHz".to_string(),
                sample_rate: 44_100,
                bit_depth: 16,
                folder_path: r"C:\Music\SP\KOB".to_string(),
                track_count: 1,
                total_duration_secs: 562.0,
                is_favorite: false,
                added_at: now - 60 * day,
                composer: "Miles Davis".to_string(),
                label: "Columbia".to_string(),
                catalog_no: "CS 8163".to_string(),
                release_year: 1959,
                official_dr: 8,
                ..Default::default()
            },
            LocalAlbum {
                id: "sp-wav".to_string(),
                title: "Goldberg Variations".to_string(),
                artist: "Glenn Gould".to_string(),
                format_badge: "WAV 24bit/96kHz".to_string(),
                sample_rate: 96_000,
                bit_depth: 24,
                folder_path: r"C:\Music\SP\Goldberg".to_string(),
                track_count: 1,
                total_duration_secs: 420.0,
                is_favorite: true,
                added_at: now - 10 * day,
                composer: "Johann Sebastian Bach".to_string(),
                label: "Sony Classical".to_string(),
                catalog_no: "SMK 52619".to_string(),
                release_year: 1981,
                official_dr: 10,
                ..Default::default()
            },
            LocalAlbum {
                id: "sp-alac".to_string(),
                title: "Acoustic Sessions".to_string(),
                artist: "Indie Trio".to_string(),
                format_badge: "ALAC 16bit/44.1kHz".to_string(),
                sample_rate: 44_100,
                bit_depth: 16,
                folder_path: r"C:\Music\SP\Sessions".to_string(),
                track_count: 1,
                total_duration_secs: 240.0,
                is_favorite: false,
                added_at: now - 2 * day,
                release_year: 0,
                official_dr: 0,
                ..Default::default()
            },
        ];

        for alb in &albums_fixture {
            db.upsert_local_album(alb).unwrap();
        }

        db.replace_album_tracks(
            "sp-mahler",
            &[
                LocalTrack {
                    id: "sp-t-m1".to_string(),
                    album_id: "sp-mahler".to_string(),
                    disc_no: 1,
                    track_no: 1,
                    title: "I. Trauermarsch".to_string(),
                    artist: "Berliner Philharmoniker".to_string(),
                    file_path: r"C:\Music\SP\Mahler5\01.flac".to_string(),
                    duration_secs: 480.0,
                    format: "FLAC".to_string(),
                    sample_rate: 192_000,
                    bit_depth: 24,
                    channels: 2,
                    ..Default::default()
                },
                LocalTrack {
                    id: "sp-t-m2".to_string(),
                    album_id: "sp-mahler".to_string(),
                    disc_no: 1,
                    track_no: 2,
                    title: "II. Stürmisch bewegt".to_string(),
                    artist: "Berliner Philharmoniker".to_string(),
                    file_path: r"C:\Music\SP\Mahler5\02.flac".to_string(),
                    duration_secs: 420.0,
                    format: "FLAC".to_string(),
                    sample_rate: 192_000,
                    bit_depth: 24,
                    channels: 2,
                    ..Default::default()
                },
            ],
        )
        .unwrap();
        db.replace_album_tracks(
            "sp-dsd",
            &[LocalTrack {
                id: "sp-t-dsd".to_string(),
                album_id: "sp-dsd".to_string(),
                disc_no: 1,
                track_no: 1,
                title: "Part I".to_string(),
                artist: "Keith Jarrett".to_string(),
                file_path: r"C:\Music\SP\Koln\01.dsf".to_string(),
                duration_secs: 1560.0,
                format: "DSF".to_string(),
                sample_rate: 2_822_400,
                bit_depth: 1,
                channels: 2,
                ..Default::default()
            }],
        )
        .unwrap();
        db.replace_album_tracks(
            "sp-cd",
            &[LocalTrack {
                id: "sp-t-cd".to_string(),
                album_id: "sp-cd".to_string(),
                disc_no: 1,
                track_no: 1,
                title: "So What".to_string(),
                artist: "Miles Davis".to_string(),
                file_path: r"C:\Music\SP\KOB\01.flac".to_string(),
                duration_secs: 562.0,
                format: "FLAC".to_string(),
                sample_rate: 44_100,
                bit_depth: 16,
                channels: 2,
                ..Default::default()
            }],
        )
        .unwrap();
        db.replace_album_tracks(
            "sp-wav",
            &[LocalTrack {
                id: "sp-t-wav".to_string(),
                album_id: "sp-wav".to_string(),
                disc_no: 1,
                track_no: 1,
                title: "Aria".to_string(),
                artist: "Glenn Gould".to_string(),
                file_path: r"C:\Music\SP\Goldberg\01.wav".to_string(),
                duration_secs: 420.0,
                format: "WAV".to_string(),
                sample_rate: 96_000,
                bit_depth: 24,
                channels: 2,
                ..Default::default()
            }],
        )
        .unwrap();
        db.replace_album_tracks(
            "sp-alac",
            &[LocalTrack {
                id: "sp-t-alac".to_string(),
                album_id: "sp-alac".to_string(),
                disc_no: 1,
                track_no: 1,
                title: "Warmup".to_string(),
                artist: "Indie Trio".to_string(),
                file_path: r"C:\Music\SP\Sessions\01.m4a".to_string(),
                duration_secs: 240.0,
                format: "ALAC".to_string(),
                sample_rate: 44_100,
                bit_depth: 16,
                channels: 2,
                ..Default::default()
            }],
        )
        .unwrap();

        // Seed play stats:
        // - sp-dsd: 5 plays, 2 days ago (recent frequent!)
        // - sp-alac: 2 plays, 1 day ago (recent frequent!)
        // - sp-wav: 4 plays, 40 days ago (outside 30d window!)
        // - sp-mahler & sp-cd: 0 plays, added >30d ago (unplayed 30d!)
        db.with_transaction(|tx| {
            tx.execute(
                "INSERT INTO local_album_play_stats (album_id, play_count, last_played_at)
                 VALUES (?1, 5, ?2), (?3, 2, ?4), (?5, 4, ?6)",
                params![
                    "sp-dsd",
                    now - 2 * day,
                    "sp-alac",
                    now - day,
                    "sp-wav",
                    now - 40 * day
                ],
            )?;
            Ok(())
        })
        .unwrap();

        // Evaluate Built-in 1: High DR (DR12+, drDesc)
        let eval_dr = db.evaluate_smart_playlist("builtin-high-dr").unwrap();
        assert_eq!(eval_dr.album_count, 2);
        assert_eq!(eval_dr.track_count, 3);
        assert!((eval_dr.total_duration_secs - 2460.0).abs() < 1e-6);
        assert_eq!(
            eval_dr.albums.iter().map(|a| a.id.as_str()).collect::<Vec<_>>(),
            vec!["sp-mahler", "sp-dsd"]
        );
        assert_eq!(
            eval_dr.tracks.iter().map(|t| t.id.as_str()).collect::<Vec<_>>(),
            vec!["sp-t-m1", "sp-t-m2", "sp-t-dsd"]
        );

        // Evaluate Built-in 2: Master Hi-Res (24/96+ & DSD, qualityDesc)
        let eval_hires = db.evaluate_smart_playlist("builtin-master-hires").unwrap();
        assert_eq!(
            eval_hires
                .albums
                .iter()
                .map(|a| a.id.as_str())
                .collect::<Vec<_>>(),
            vec!["sp-dsd", "sp-mahler", "sp-wav"]
        );

        // Evaluate Built-in 3: Unplayed 30d (oldestAdded)
        let eval_unplayed = db.evaluate_smart_playlist("builtin-unplayed-30d").unwrap();
        assert_eq!(
            eval_unplayed
                .albums
                .iter()
                .map(|a| a.id.as_str())
                .collect::<Vec<_>>(),
            vec!["sp-cd", "sp-mahler"]
        );

        // Evaluate Built-in 4: Recent Frequent (mostPlayed within 30d)
        let eval_recent = db.evaluate_smart_playlist("builtin-recent-frequent").unwrap();
        assert_eq!(
            eval_recent
                .albums
                .iter()
                .map(|a| a.id.as_str())
                .collect::<Vec<_>>(),
            vec!["sp-dsd", "sp-alac"]
        );

        // 5. Built-in protection & validation guards
        assert!(matches!(
            db.upsert_smart_playlist(&SmartPlaylistUpsertRequest {
                id: None,
                name: "   ".to_string(),
                rules: SmartPlaylistRules::default(),
                sort_order: None,
            }),
            Err(AppError::InvalidInput(_))
        ));
        assert!(matches!(
            db.upsert_smart_playlist(&SmartPlaylistUpsertRequest {
                id: Some("builtin-high-dr".to_string()),
                name: "Hijack".to_string(),
                rules: SmartPlaylistRules::default(),
                sort_order: None,
            }),
            Err(AppError::InvalidInput(_))
        ));
        let del_builtin_err = db.delete_smart_playlist("builtin-high-dr").unwrap_err();
        assert!(
            del_builtin_err.to_string().contains("内置专题不可删除"),
            "unexpected builtin delete error: {del_builtin_err}"
        );

        // 6. Custom smart playlist CRUD + combined rules (composer / label / catalog / year / formats / favorites / limit)
        let custom = db
            .upsert_smart_playlist(&SmartPlaylistUpsertRequest {
                id: None,
                name: "  DG 70年代马勒典藏 ".to_string(),
                rules: SmartPlaylistRules {
                    formats: vec!["FLAC".to_string()],
                    min_sample_rate: Some(96_000),
                    min_bit_depth: Some(24),
                    min_dr: Some(12),
                    composer_keyword: Some("mahler".to_string()),
                    label_keyword: Some("dg 477".to_string()),
                    year_from: Some(1970),
                    year_to: Some(1980),
                    favorites_only: true,
                    unplayed_only: true,
                    ..Default::default()
                },
                sort_order: Some("drDesc".to_string()),
            })
            .unwrap();
        assert!(custom.id.starts_with("smart-"));
        assert_eq!(custom.name, "DG 70年代马勒典藏");
        assert!(!custom.is_builtin);

        let eval_custom = db.evaluate_smart_playlist(&custom.id).unwrap();
        assert_eq!(eval_custom.album_count, 1);
        assert_eq!(eval_custom.albums[0].id, "sp-mahler");
        assert_eq!(eval_custom.track_count, 2);

        // Update existing custom playlist in-place (matching `DSF` via track format & year range + limit)
        let updated = db
            .upsert_smart_playlist(&SmartPlaylistUpsertRequest {
                id: Some(custom.id.clone()),
                name: "70年代爵士与古典".to_string(),
                rules: SmartPlaylistRules {
                    formats: vec!["DSF".to_string(), "WAV".to_string()],
                    year_from: Some(1970),
                    year_to: Some(1985),
                    limit: Some(1),
                    ..Default::default()
                },
                sort_order: Some("title".to_string()),
            })
            .unwrap();
        assert_eq!(updated.id, custom.id);
        assert_eq!(updated.created_at, custom.created_at);
        assert_eq!(updated.sort_order, "title");

        let eval_updated = db.evaluate_smart_playlist(&updated.id).unwrap();
        assert_eq!(eval_updated.album_count, 1);
        // "Goldberg Variations" < "The Koln Concert" alphabetically, truncated by limit=1
        assert_eq!(eval_updated.albums[0].id, "sp-wav");

        // List order: 4 built-ins first, then custom playlist
        let listed = db.list_smart_playlists().unwrap();
        assert_eq!(listed.len(), 5);
        assert_eq!(listed[4].id, custom.id);

        // Delete custom smart playlist
        assert!(db.delete_smart_playlist(&custom.id).unwrap());
        assert!(!db.delete_smart_playlist(&custom.id).unwrap());
        assert!(matches!(
            db.evaluate_smart_playlist(&custom.id),
            Err(AppError::NotFound(_))
        ));
    }

    #[test]
    fn v13_track_bookmarks_crud_dedup_ordering_and_cascade_cleanup() {
        let db = Database::new_in_memory().unwrap();
        let now = Utc::now().timestamp();

        // Verify index exists & blank track_id list returns empty
        {
            let conn = db.lock().unwrap();
            let idx_exists: i64 = conn
                .query_row(
                    "SELECT COUNT(1) FROM sqlite_master WHERE type = 'index' AND name = 'idx_track_bookmarks_track'",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(idx_exists, 1);
        }
        assert!(db.list_track_bookmarks("   ").unwrap().is_empty());

        // Validation guards
        assert!(matches!(
            db.upsert_track_bookmark(&TrackBookmarkUpsertRequest {
                id: None,
                track_id: "   ".to_string(),
                position_secs: 10.0,
                label: Some("Invalid".to_string()),
            }),
            Err(AppError::InvalidInput(_))
        ));
        for bad_pos in [-0.5, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert!(matches!(
                db.upsert_track_bookmark(&TrackBookmarkUpsertRequest {
                    id: None,
                    track_id: "trk-1".to_string(),
                    position_secs: bad_pos,
                    label: None,
                }),
                Err(AppError::InvalidInput(_))
            ));
        }

        // Seed two albums & three tracks for CRUD + cascade cleanup tests
        db.upsert_local_album(&LocalAlbum {
            id: "alb-bk-1".to_string(),
            title: "Album One".to_string(),
            artist: "Artist A".to_string(),
            format_badge: "FLAC 24bit/96kHz".to_string(),
            sample_rate: 96_000,
            bit_depth: 24,
            folder_path: r"C:\Music\BK\Album1".to_string(),
            track_count: 2,
            total_duration_secs: 600.0,
            added_at: now,
            ..Default::default()
        })
        .unwrap();
        db.upsert_local_album(&LocalAlbum {
            id: "alb-bk-2".to_string(),
            title: "Album Two".to_string(),
            artist: "Artist B".to_string(),
            format_badge: "DSD64".to_string(),
            sample_rate: 2_822_400,
            bit_depth: 1,
            folder_path: r"C:\Music\BK\Album2".to_string(),
            track_count: 1,
            total_duration_secs: 400.0,
            added_at: now,
            ..Default::default()
        })
        .unwrap();
        db.replace_album_tracks(
            "alb-bk-1",
            &[
                LocalTrack {
                    id: "trk-bk-1".to_string(),
                    album_id: "alb-bk-1".to_string(),
                    disc_no: 1,
                    track_no: 1,
                    title: "Movement I".to_string(),
                    artist: "Artist A".to_string(),
                    file_path: r"C:\Music\BK\Album1\01.flac".to_string(),
                    duration_secs: 300.0,
                    format: "FLAC".to_string(),
                    sample_rate: 96_000,
                    bit_depth: 24,
                    channels: 2,
                    ..Default::default()
                },
                LocalTrack {
                    id: "trk-bk-2".to_string(),
                    album_id: "alb-bk-1".to_string(),
                    disc_no: 1,
                    track_no: 2,
                    title: "Movement II".to_string(),
                    artist: "Artist A".to_string(),
                    file_path: r"C:\Music\BK\Album1\02.flac".to_string(),
                    duration_secs: 300.0,
                    format: "FLAC".to_string(),
                    sample_rate: 96_000,
                    bit_depth: 24,
                    channels: 2,
                    ..Default::default()
                },
            ],
        )
        .unwrap();
        db.replace_album_tracks(
            "alb-bk-2",
            &[LocalTrack {
                id: "trk-bk-3".to_string(),
                album_id: "alb-bk-2".to_string(),
                disc_no: 1,
                track_no: 1,
                title: "Solo Encore".to_string(),
                artist: "Artist B".to_string(),
                file_path: r"C:\Music\BK\Album2\01.dsf".to_string(),
                duration_secs: 400.0,
                format: "DSD64".to_string(),
                sample_rate: 2_822_400,
                bit_depth: 1,
                channels: 2,
                ..Default::default()
            }],
        )
        .unwrap();

        // Insert out-of-order bookmarks, verify 0.01s rounding & safe 64-char Unicode truncation
        let long_cjk_label = format!("  {}  ", "华".repeat(80));
        let bk_late = db
            .upsert_track_bookmark(&TrackBookmarkUpsertRequest {
                id: None,
                track_id: "trk-bk-1".to_string(),
                position_secs: 134.567,
                label: Some(long_cjk_label),
            })
            .unwrap();
        assert!((bk_late.position_secs - 134.57).abs() < 1e-9);
        assert_eq!(bk_late.label.chars().count(), 64);
        assert_eq!(bk_late.label, "华".repeat(64));

        let bk_early = db
            .upsert_track_bookmark(&TrackBookmarkUpsertRequest {
                id: None,
                track_id: "trk-bk-1".to_string(),
                position_secs: 10.004,
                label: Some("  引子  ".to_string()),
            })
            .unwrap();
        assert!((bk_early.position_secs - 10.0).abs() < 1e-9);
        assert_eq!(bk_early.label, "引子");

        let bk_mid = db
            .upsert_track_bookmark(&TrackBookmarkUpsertRequest {
                id: None,
                track_id: "trk-bk-1".to_string(),
                position_secs: 60.0,
                label: Some("主题展开".to_string()),
            })
            .unwrap();

        // Verify ASC ordering by position_secs
        let ordered = db.list_track_bookmarks("trk-bk-1").unwrap();
        assert_eq!(ordered.len(), 3);
        assert_eq!(
            ordered.iter().map(|b| b.id.as_str()).collect::<Vec<_>>(),
            vec![bk_early.id.as_str(), bk_mid.id.as_str(), bk_late.id.as_str()]
        );

        // 0.15s deduplication (exact +0.15s IEEE-754 boundary updates in place rather than duplicating)
        let deduped = db
            .upsert_track_bookmark(&TrackBookmarkUpsertRequest {
                id: None,
                track_id: "trk-bk-1".to_string(),
                position_secs: 10.15,
                label: Some("引子微调".to_string()),
            })
            .unwrap();
        assert_eq!(deduped.id, bk_early.id);
        assert_eq!(deduped.created_at, bk_early.created_at);
        assert!((deduped.position_secs - 10.15).abs() < 1e-9);
        assert_eq!(deduped.label, "引子微调");
        assert_eq!(db.list_track_bookmarks("trk-bk-1").unwrap().len(), 3);

        // Explicit rename/move by id
        let renamed = db
            .upsert_track_bookmark(&TrackBookmarkUpsertRequest {
                id: Some(bk_mid.id.clone()),
                track_id: "trk-bk-1".to_string(),
                position_secs: 61.25,
                label: Some("高潮进入".to_string()),
            })
            .unwrap();
        assert_eq!(renamed.id, bk_mid.id);
        assert_eq!(renamed.created_at, bk_mid.created_at);
        assert!((renamed.position_secs - 61.25).abs() < 1e-9);
        assert_eq!(renamed.label, "高潮进入");

        // Journal merge helper: insert absent, ignore stale/same-label, apply newer different label
        assert!(db
            .merge_track_bookmark_from_journal("trk-bk-2", 42.345, "定音鼓齐奏", 1_735_000_200)
            .unwrap());
        assert!(!db
            .merge_track_bookmark_from_journal("trk-bk-2", 42.40, "旧标签", 1_735_000_100)
            .unwrap());
        assert!(!db
            .merge_track_bookmark_from_journal("trk-bk-2", 42.40, "定音鼓齐奏", 1_735_000_300)
            .unwrap());
        assert!(db
            .merge_track_bookmark_from_journal("trk-bk-2", 42.40, "定音鼓强奏", 1_735_000_400)
            .unwrap());
        let trk2_bks = db.list_track_bookmarks("trk-bk-2").unwrap();
        assert_eq!(trk2_bks.len(), 1);
        assert!((trk2_bks[0].position_secs - 42.35).abs() < 1e-9);
        assert_eq!(trk2_bks[0].label, "定音鼓强奏");
        assert_eq!(trk2_bks[0].updated_at, 1_735_000_400);

        // Bookmark on second album's track + `list_all_track_bookmarks` ordering
        let bk_t3 = db
            .upsert_track_bookmark(&TrackBookmarkUpsertRequest {
                id: None,
                track_id: "trk-bk-3".to_string(),
                position_secs: 88.8,
                label: Some("安可尾声".to_string()),
            })
            .unwrap();
        let all_bks = db.list_all_track_bookmarks().unwrap();
        assert_eq!(all_bks.len(), 5);
        assert_eq!(all_bks[0].track_id, "trk-bk-1");
        assert_eq!(all_bks[3].track_id, "trk-bk-2");
        assert_eq!(all_bks[4].track_id, "trk-bk-3");

        // Delete single bookmark
        assert!(db.delete_track_bookmark(&bk_late.id).unwrap());
        assert!(!db.delete_track_bookmark(&bk_late.id).unwrap());
        assert!(!db.delete_track_bookmark("   ").unwrap());
        assert_eq!(db.list_track_bookmarks("trk-bk-1").unwrap().len(), 2);

        // Cascade cleanup on `delete_local_track`
        let del_res = db.delete_local_track("trk-bk-1").unwrap();
        assert_eq!(del_res, Some(("alb-bk-1".to_string(), false)));
        assert!(db.list_track_bookmarks("trk-bk-1").unwrap().is_empty());
        assert_eq!(db.list_track_bookmarks("trk-bk-2").unwrap().len(), 1);

        // Cascade cleanup on `delete_local_album`
        db.delete_local_album("alb-bk-1").unwrap();
        assert!(db.list_track_bookmarks("trk-bk-2").unwrap().is_empty());
        assert_eq!(db.list_track_bookmarks("trk-bk-3").unwrap().len(), 1);
        assert_eq!(db.list_track_bookmarks("trk-bk-3").unwrap()[0].id, bk_t3.id);

        // Clear remaining bookmarks on track 3
        assert_eq!(db.clear_track_bookmarks("trk-bk-3").unwrap(), 1);
        assert_eq!(db.clear_track_bookmarks("trk-bk-3").unwrap(), 0);
        assert!(db.list_all_track_bookmarks().unwrap().is_empty());
    }

    #[test]
    fn wal_read_pool_serves_concurrent_reads_while_write_tx_active() {
        let tmp = tempfile::tempdir().unwrap();
        let db_path = tmp.path().join("v14_wal_read_pool.db");
        let db = Database::open(&db_path).unwrap();

        assert_eq!(
            db.read_pool.len(),
            READ_POOL_SIZE,
            "file-backed Database::open must initialize all {READ_POOL_SIZE} read-only pool connections"
        );

        // Verify WAL/memory-mapped pragmas on writer and query_only on read pool
        {
            let writer = db.lock().unwrap();
            let journal_mode: String = writer
                .query_row("PRAGMA journal_mode;", [], |r| r.get(0))
                .unwrap();
            assert_eq!(journal_mode.to_ascii_lowercase(), "wal");
            let temp_store: i64 = writer
                .query_row("PRAGMA temp_store;", [], |r| r.get(0))
                .unwrap();
            assert_eq!(temp_store, 2, "PRAGMA temp_store must be MEMORY (2)");
            let cache_size: i64 = writer
                .query_row("PRAGMA cache_size;", [], |r| r.get(0))
                .unwrap();
            assert_eq!(cache_size, -16000);
        }
        {
            let reader = db.read_pool[0].lock().unwrap();
            let query_only: i64 = reader
                .query_row("PRAGMA query_only;", [], |r| r.get(0))
                .unwrap();
            assert_eq!(query_only, 1, "read pool connections must enforce query_only = ON");
            let write_err = reader.execute(
                "DELETE FROM local_albums WHERE id = 'nonexistent'",
                [],
            );
            assert!(
                write_err.is_err(),
                "read-only pool connection must reject write statements"
            );
        }

        // Seed 500 albums inside a single transaction
        let now = Utc::now().timestamp();
        db.with_transaction(|tx| {
            let mut stmt = tx.prepare(
                "INSERT INTO local_albums (
                     id, title, artist, format_badge, sample_rate, bit_depth,
                     cover_path, cover_updated_at, folder_path, track_count, total_duration_secs,
                     is_favorite, added_at, composer, label, catalog_no, release_year, official_dr
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, NULL, 0, ?7, 10, 2400.0, ?8, ?9, '', '', '', ?10, ?11)",
            )?;
            for i in 0..500_i64 {
                stmt.execute(params![
                    format!("wal-alb-{i:04}"),
                    format!("WAL Album {i:04}"),
                    format!("Artist {:02}", i % 50),
                    if i % 3 == 0 {
                        "DSD64"
                    } else {
                        "FLAC 24bit/96kHz"
                    },
                    if i % 3 == 0 { 2_822_400_i64 } else { 96_000_i64 },
                    if i % 3 == 0 { 1_i64 } else { 24_i64 },
                    format!(r"C:\Music\WAL\Album_{i:04}"),
                    if i % 10 == 0 { 1_i64 } else { 0_i64 },
                    now - i,
                    1970 + (i % 55),
                    6 + (i % 12),
                ])?;
            }
            Ok(())
        })
        .unwrap();

        let gen_before_reads = db.library_generation();

        // Hold an active uncommitted BEGIN IMMEDIATE write transaction on the writer connection
        let writer_guard = db.conn.lock().unwrap();
        writer_guard.execute_batch("BEGIN IMMEDIATE;").unwrap();
        writer_guard
            .execute(
                "UPDATE local_albums SET title = 'UNCOMMITTED_WRITE_TX' WHERE id = 'wal-alb-0000'",
                [],
            )
            .unwrap();

        let barrier = Arc::new(std::sync::Barrier::new(4));
        let overall_start = std::time::Instant::now();
        let mut handles = Vec::with_capacity(4);

        for _ in 0..4 {
            let reader_db = db.clone();
            let b = Arc::clone(&barrier);
            handles.push(std::thread::spawn(move || {
                b.wait();
                let start = std::time::Instant::now();
                for _ in 0..5 {
                    let (album_count, _) = reader_db.count_library().unwrap();
                    assert_eq!(album_count, 500);
                    let albums = reader_db.list_local_albums(None, None, false).unwrap();
                    assert_eq!(albums.len(), 500);
                    assert_eq!(albums[0].id, "wal-alb-0000");
                    assert_eq!(
                        albums[0].title, "WAL Album 0000",
                        "WAL readers must observe committed snapshot isolation while BEGIN IMMEDIATE is uncommitted"
                    );
                }
                start.elapsed()
            }));
        }

        let mut thread_durations = Vec::with_capacity(4);
        for handle in handles {
            thread_durations.push(handle.join().expect("reader thread panicked"));
        }
        let overall_elapsed = overall_start.elapsed();
        let per_thread_ms: Vec<f64> = thread_durations
            .iter()
            .map(|d| (d.as_secs_f64() * 1000.0 * 100.0).round() / 100.0)
            .collect();
        eprintln!(
            "[v140-bench] wal_read_pool_serves_concurrent_reads_while_write_tx_active: 4 threads x 5 (list_local_albums + count_library) on 500 albums while BEGIN IMMEDIATE held -> wall={:.2}ms per_thread_ms={:?}",
            overall_elapsed.as_secs_f64() * 1000.0,
            per_thread_ms
        );

        assert!(
            overall_elapsed < Duration::from_secs(4),
            "concurrent WAL reads took too long ({overall_elapsed:?}); readers must not block on active write tx"
        );
        assert_eq!(
            db.library_generation(),
            gen_before_reads,
            "concurrent pure reads must not increment library_generation"
        );

        writer_guard.execute_batch("ROLLBACK;").unwrap();
        drop(writer_guard);

        let after_rollback = db.get_local_album("wal-alb-0000").unwrap().unwrap();
        assert_eq!(after_rollback.title, "WAL Album 0000");

        drop(db);
        drop(tmp);
    }

    #[test]
    fn hot_queries_use_composite_indexes_in_explain_query_plan() {
        let db = Database::new_in_memory().unwrap();
        let now = Utc::now().timestamp();

        db.upsert_local_album(&LocalAlbum {
            id: "plan-alb-1".to_string(),
            title: "Plan Album One".to_string(),
            artist: "Plan Artist".to_string(),
            format_badge: "FLAC 24bit/192kHz".to_string(),
            sample_rate: 192_000,
            bit_depth: 24,
            folder_path: r"C:\Music\Plan\One".to_string(),
            track_count: 2,
            total_duration_secs: 600.0,
            is_favorite: true,
            added_at: now,
            release_year: 1981,
            official_dr: 14,
            ..Default::default()
        })
        .unwrap();
        db.replace_album_tracks(
            "plan-alb-1",
            &[LocalTrack {
                id: "plan-trk-1".to_string(),
                album_id: "plan-alb-1".to_string(),
                disc_no: 1,
                track_no: 1,
                title: "Aria".to_string(),
                artist: "Plan Artist".to_string(),
                file_path: r"C:\Music\Plan\One\01.flac".to_string(),
                duration_secs: 300.0,
                format: "FLAC".to_string(),
                sample_rate: 192_000,
                bit_depth: 24,
                channels: 2,
                ..Default::default()
            }],
        )
        .unwrap();
        let pl = db.create_playlist("Plan Playlist").unwrap();
        db.add_to_playlist(&pl.id, "plan-trk-1").unwrap();

        let conn = db.lock().unwrap();

        for expected_idx in [
            "idx_local_albums_added_title",
            "idx_local_albums_quality",
            "idx_local_albums_dr_added",
            "idx_local_albums_year_added",
            "idx_smart_playlists_sort",
        ] {
            let exists: i64 = conn
                .query_row(
                    "SELECT COUNT(1) FROM sqlite_master WHERE type = 'index' AND name = ?1",
                    params![expected_idx],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(exists, 1, "missing expected composite index {expected_idx}");
        }

        let explain = |sql: &str| -> String {
            let mut stmt = conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
            let details: Vec<String> = stmt
                .query_map([], |row| row.get::<_, String>(3))
                .unwrap()
                .map(|r| r.unwrap())
                .collect();
            details.join(" | ")
        };

        // 1a. list_local_albums default query ordered by added_at DESC, title COLLATE NOCASE ASC
        let plan_list_albums = explain(
            "SELECT id, title, artist, format_badge, sample_rate, bit_depth,
                    cover_path, cover_updated_at, folder_path, track_count, total_duration_secs,
                    is_favorite, added_at, composer, label, catalog_no, release_year, official_dr
             FROM local_albums WHERE 1=1
             ORDER BY added_at DESC, title COLLATE NOCASE ASC",
        );
        assert!(
            plan_list_albums.contains("idx_local_albums_added"),
            "expected added_at index in list_local_albums plan, got: {plan_list_albums}"
        );
        assert!(
            !plan_list_albums.to_ascii_uppercase().contains("TEMP B-TREE"),
            "list_local_albums should avoid TEMP B-TREE sort, got: {plan_list_albums}"
        );

        // 1b. Albums ordered strictly by added_at DESC
        let plan_added_desc =
            explain("SELECT id, title, added_at FROM local_albums ORDER BY added_at DESC");
        assert!(
            plan_added_desc.contains("idx_local_albums_added"),
            "expected idx_local_albums_added in added_at DESC plan, got: {plan_added_desc}"
        );
        assert!(
            !plan_added_desc.to_ascii_uppercase().contains("TEMP B-TREE"),
            "added_at DESC query should avoid TEMP B-TREE, got: {plan_added_desc}"
        );

        // 2. Quality sort (sample_rate DESC, bit_depth DESC, added_at DESC)
        let plan_quality = explain(
            "SELECT id, title, sample_rate, bit_depth, added_at
             FROM local_albums
             ORDER BY sample_rate DESC, bit_depth DESC, added_at DESC",
        );
        assert!(
            plan_quality.contains("idx_local_albums_quality"),
            "expected idx_local_albums_quality in quality sort plan, got: {plan_quality}"
        );
        assert!(
            !plan_quality.to_ascii_uppercase().contains("TEMP B-TREE"),
            "quality sort should avoid TEMP B-TREE, got: {plan_quality}"
        );

        // 3. DR filter + sort (official_dr DESC, added_at DESC)
        let plan_dr = explain(
            "SELECT id, title, official_dr, added_at
             FROM local_albums
             WHERE official_dr >= 12
             ORDER BY official_dr DESC, added_at DESC",
        );
        assert!(
            plan_dr.contains("idx_local_albums_dr_added"),
            "expected idx_local_albums_dr_added in DR filter plan, got: {plan_dr}"
        );
        assert!(
            !plan_dr.to_ascii_uppercase().contains("TEMP B-TREE"),
            "DR filter + sort should avoid TEMP B-TREE, got: {plan_dr}"
        );

        // 4. Release year filter + sort (release_year DESC, added_at DESC)
        let plan_year = explain(
            "SELECT id, title, release_year, added_at
             FROM local_albums
             WHERE release_year >= 1980
             ORDER BY release_year DESC, added_at DESC",
        );
        assert!(
            plan_year.contains("idx_local_albums_year_added"),
            "expected idx_local_albums_year_added in year filter plan, got: {plan_year}"
        );
        assert!(
            !plan_year.to_ascii_uppercase().contains("TEMP B-TREE"),
            "year filter + sort should avoid TEMP B-TREE, got: {plan_year}"
        );

        // 5. Smart playlists sort (is_builtin DESC, updated_at DESC)
        let plan_smart = explain(
            "SELECT id, name, is_builtin, updated_at
             FROM smart_playlists
             ORDER BY is_builtin DESC, updated_at DESC",
        );
        assert!(
            plan_smart.contains("idx_smart_playlists_sort"),
            "expected idx_smart_playlists_sort in smart_playlists plan, got: {plan_smart}"
        );
        assert!(
            !plan_smart.to_ascii_uppercase().contains("TEMP B-TREE"),
            "smart_playlists sort should avoid TEMP B-TREE, got: {plan_smart}"
        );

        // 6. get_album_tracks
        let plan_album_tracks = explain(
            "SELECT lt.id, lt.album_id, lt.disc_no, lt.track_no, lt.title, lt.artist,
                    lt.file_path, lt.cue_path, lt.start_secs, lt.end_secs, lt.duration_secs,
                    lt.format, lt.sample_rate, lt.bit_depth, lt.channels, lt.bitrate_kbps,
                    lt.is_favorite, la.cover_path, lt.composer
             FROM local_tracks lt
             LEFT JOIN local_albums la ON la.id = lt.album_id
             WHERE lt.album_id = 'plan-alb-1'
             ORDER BY lt.disc_no ASC, lt.track_no ASC, lt.title COLLATE NOCASE ASC",
        );
        assert!(
            plan_album_tracks.contains("idx_local_tracks_album"),
            "expected idx_local_tracks_album in get_album_tracks plan, got: {plan_album_tracks}"
        );

        // 7. get_playlist_tracks
        let plan_playlist_tracks = explain(&format!(
            "SELECT lt.id, lt.album_id, lt.disc_no, lt.track_no, lt.title, lt.artist,
                    lt.file_path, lt.cue_path, lt.start_secs, lt.end_secs, lt.duration_secs,
                    lt.format, lt.sample_rate, lt.bit_depth, lt.channels, lt.bitrate_kbps,
                    lt.is_favorite, la.cover_path, lt.composer
             FROM local_tracks lt
             INNER JOIN playlist_tracks pt ON pt.track_id = lt.id
             LEFT JOIN local_albums la ON la.id = lt.album_id
             WHERE pt.playlist_id = '{}'
             ORDER BY pt.position ASC, pt.added_at ASC",
            pl.id
        ));
        assert!(
            plan_playlist_tracks.contains("idx_playlist_tracks_order"),
            "expected idx_playlist_tracks_order in get_playlist_tracks plan, got: {plan_playlist_tracks}"
        );
        assert!(
            !plan_playlist_tracks
                .to_ascii_uppercase()
                .contains("TEMP B-TREE"),
            "get_playlist_tracks should avoid TEMP B-TREE, got: {plan_playlist_tracks}"
        );
    }

    #[test]
    fn library_generation_increments_on_writes_and_stays_stable_on_reads() {
        let tmp = tempfile::tempdir().unwrap();
        let db_path = tmp.path().join("v14_library_gen.db");
        let db = Database::open(&db_path).unwrap();

        assert_eq!(
            db.library_generation(),
            1,
            "freshly opened Database must start at library_generation == 1"
        );
        db.checkpoint_wal();
        assert_eq!(
            db.library_generation(),
            1,
            "checkpoint_wal must not increment library_generation"
        );

        let now = Utc::now().timestamp();
        let album = LocalAlbum {
            id: "gen-alb-1".to_string(),
            title: "Generation Test Album".to_string(),
            artist: "Miles Davis".to_string(),
            format_badge: "FLAC 24bit/192kHz".to_string(),
            sample_rate: 192_000,
            bit_depth: 24,
            folder_path: r"C:\Music\GenTest".to_string(),
            track_count: 1,
            total_duration_secs: 320.0,
            added_at: now,
            official_dr: 13,
            ..Default::default()
        };
        db.upsert_local_album(&album).unwrap();
        let gen_after_upsert = db.library_generation();
        assert_eq!(gen_after_upsert, 2);

        db.replace_album_tracks(
            "gen-alb-1",
            &[LocalTrack {
                id: "gen-trk-1".to_string(),
                album_id: "gen-alb-1".to_string(),
                disc_no: 1,
                track_no: 1,
                title: "So What".to_string(),
                artist: "Miles Davis".to_string(),
                file_path: r"C:\Music\GenTest\01.flac".to_string(),
                duration_secs: 320.0,
                format: "FLAC".to_string(),
                sample_rate: 192_000,
                bit_depth: 24,
                channels: 2,
                ..Default::default()
            }],
        )
        .unwrap();
        assert_eq!(db.library_generation(), 3);

        assert!(db.toggle_album_favorite("gen-alb-1").unwrap());
        assert_eq!(db.library_generation(), 4);

        assert!(db.toggle_track_favorite("gen-trk-1").unwrap());
        assert_eq!(db.library_generation(), 5);

        // Committed with_transaction increments generation; rolled-back transaction does not
        db.with_transaction(|tx| {
            tx.execute(
                "UPDATE local_albums SET label = 'Columbia' WHERE id = 'gen-alb-1'",
                [],
            )?;
            Ok(())
        })
        .unwrap();
        assert_eq!(db.library_generation(), 6);

        let rollback_res: AppResult<()> = db.with_transaction(|tx| {
            tx.execute(
                "UPDATE local_albums SET label = 'RolledBack' WHERE id = 'gen-alb-1'",
                [],
            )?;
            Err(AppError::Internal("intentional rollback".to_string()))
        });
        assert!(rollback_res.is_err());
        assert_eq!(
            db.library_generation(),
            6,
            "rolled-back with_transaction must not increment library_generation"
        );

        assert_eq!(db.bump_library_generation(), 7);
        assert_eq!(db.library_generation(), 7);

        db.set_secret("gen_test_secret", "secret-val").unwrap();
        let stable_gen = db.library_generation();
        assert_eq!(stable_gen, 8);

        // Exhaustive pure-read pass: NONE of these may increment library_generation
        let _ = db.get_settings().unwrap();
        let _ = db.list_tasks().unwrap();
        let _ = db.get_task("missing").unwrap();
        let _ = db.list_local_albums(None, None, false).unwrap();
        let _ = db.get_local_album("gen-alb-1").unwrap();
        let _ = db.get_local_album_by_folder(r"C:\Music\GenTest").unwrap();
        let _ = db.get_album_tracks("gen-alb-1").unwrap();
        let _ = db.list_all_local_tracks(None, None).unwrap();
        let _ = db.list_favorite_tracks().unwrap();
        let _ = db.get_local_track("gen-trk-1").unwrap();
        let _ = db.count_library().unwrap();
        let _ = db.load_local_probe_cache_map().unwrap();
        let _ = db.load_probe_file_sizes_map().unwrap();
        let _ = db
            .load_probe_file_sizes_for_paths(&[r"C:\Music\GenTest\01.flac".to_string()])
            .unwrap();
        let _ = db
            .load_local_probe_cache_for_paths(&[r"C:\Music\GenTest\01.flac".to_string()])
            .unwrap();
        let _ = db.load_scan_dir_cache_map().unwrap();
        let _ = db.list_playlists().unwrap();
        let _ = db.get_playlist_tracks("missing").unwrap();
        let _ = db.list_smart_playlists().unwrap();
        let _ = db.evaluate_smart_playlist("builtin-high-dr").unwrap();
        let _ = db.list_track_bookmarks("gen-trk-1").unwrap();
        let _ = db.list_all_track_bookmarks().unwrap();
        let _ = db.get_optical_disc_cache("missing").unwrap();
        let _ = db.get_lyric_offset("gen-trk-1").unwrap();
        let _ = db.list_all_lyric_offsets().unwrap();
        let _ = db.get_lyrics_cache_entry("missing").unwrap();
        let _ = db.load_dap_snapshot_cache("dev-1").unwrap();
        let _ = db.load_dap_track_meta_map("dev-1").unwrap();
        let _ = db.get_site_cache("missing").unwrap();
        let _ = db.get_play_history().unwrap();
        let _ = db.list_album_play_stats().unwrap();
        let _ = db.get_cover_fetch_attempt("gen-alb-1").unwrap();
        let _ = db.list_all_album_folders().unwrap();
        let _ = db.search_cached_site_covers("Miles", "Generation").unwrap();
        assert_eq!(
            db.get_secret("gen_test_secret").unwrap().as_deref(),
            Some("secret-val")
        );
        assert!(db.has_secret("gen_test_secret").unwrap());
        db.checkpoint_wal();

        assert_eq!(
            db.library_generation(),
            stable_gen,
            "pure reads must NEVER increment library_generation"
        );

        db.delete_secret("gen_test_secret").unwrap();
        assert_eq!(db.library_generation(), stable_gen + 1);

        drop(db);
        drop(tmp);

        // Also verify in-memory fallback (empty read_pool) never bumps on reads and bumps on writes
        let mem_db = Database::new_in_memory().unwrap();
        assert!(mem_db.read_pool.is_empty());
        assert_eq!(mem_db.library_generation(), 1);
        let _ = mem_db.list_local_albums(None, None, false).unwrap();
        let _ = mem_db.count_library().unwrap();
        let _ = mem_db.get_settings().unwrap();
        assert_eq!(
            mem_db.library_generation(),
            1,
            "in-memory with_read_conn fallback must not increment library_generation"
        );
        mem_db.upsert_local_album(&album).unwrap();
        assert_eq!(mem_db.library_generation(), 2);
    }

    #[test]
    fn probe_file_sizes_queries_eliminate_10000_row_meta_json_allocation() {
        let tmp = tempfile::tempdir().unwrap();
        let db_path = tmp.path().join("v16_probe_diet_bench.db");
        let db = Database::open(&db_path).unwrap();

        // 1. Seed 10,000 rows into local_file_probe_cache with realistic ~1,800-byte meta_json (~18 MB total)
        const TOTAL_ROWS: usize = 10_000;
        let credits_padding = "HiResDesk-Studio-Master-24bit-192kHz-Liner-Notes-".repeat(29);
        let sample_meta_json = format!(
            r#"{{"title":"Symphony Movement","artist":"Berliner Philharmoniker","album":"Master Edition","track_no":1,"disc_no":1,"composer":"Gustav Mahler","label":"Deutsche Grammophon","catalog_no":"DG 477 5569","release_year":1973,"format":"FLAC","sample_rate":192000,"bit_depth":24,"channels":2,"duration_secs":482.75,"bitrate_kbps":5420,"has_embedded_cover":true,"classical_probed":true,"notes":"{credits_padding}"}}"#
        );
        assert!(
            sample_meta_json.len() >= 1_750 && sample_meta_json.len() <= 1_900,
            "expected ~1,800-byte meta_json, got {} bytes",
            sample_meta_json.len()
        );

        let seed_entries: Vec<(String, u64, i64, String)> = (0..TOTAL_ROWS)
            .map(|i| {
                let alb_idx = i / 12;
                let trk_idx = (i % 12) + 1;
                let norm_path = format!("c:/music/bench/album_{alb_idx:04}/track_{trk_idx:02}.flac");
                let size_bytes = 25_000_000_u64 + (i as u64) * 1_024;
                let modified_at = 1_735_000_000_i64 + (i as i64);
                (norm_path, size_bytes, modified_at, sample_meta_json.clone())
            })
            .collect();
        db.upsert_local_probe_cache_batch(&seed_entries).unwrap();

        let gen_before_reads = db.library_generation();

        // 2a. Legacy full map load (allocates all keys + all ~18 MB meta_json)
        let t_full = std::time::Instant::now();
        let full_map = db.load_local_probe_cache_map().unwrap();
        let full_ms = t_full.elapsed().as_secs_f64() * 1000.0;
        assert_eq!(full_map.len(), TOTAL_ROWS);
        let full_string_bytes: usize = full_map
            .iter()
            .map(|(k, (_, _, json))| k.len() + json.len())
            .sum();
        assert!(
            full_string_bytes >= 17_500_000,
            "expected >= 17.5 MB total string bytes from load_local_probe_cache_map, got {full_string_bytes}"
        );

        // 2b. Lightweight size-only full map load (zero meta_json allocated)
        let t_sizes = std::time::Instant::now();
        let sizes_map = db.load_probe_file_sizes_map().unwrap();
        let sizes_ms = t_sizes.elapsed().as_secs_f64() * 1000.0;
        assert_eq!(sizes_map.len(), TOTAL_ROWS);
        let sizes_key_bytes: usize = sizes_map.keys().map(String::len).sum();
        assert!(
            sizes_key_bytes * 20 < full_string_bytes,
            "size-only map ({sizes_key_bytes} B) should be >20x smaller than full probe map ({full_string_bytes} B)"
        );
        assert_eq!(
            sizes_map.get("c:/music/bench/album_0042/track_01.flac"),
            Some(&(25_000_000_u64 + 504 * 1_024))
        );

        // 2c. Targeted 12-path album size lookup (raw Windows paths -> < 2 KB total String bytes, O(1) raw + norm hits)
        assert!(db.load_probe_file_sizes_for_paths(&[]).unwrap().is_empty());
        let album_42_raw_paths: Vec<String> = (0..12)
            .map(|k| format!(r"C:\Music\Bench\Album_0042\Track_{:02}.flac", k + 1))
            .collect();
        let t_targeted = std::time::Instant::now();
        let targeted_sizes = db
            .load_probe_file_sizes_for_paths(&album_42_raw_paths)
            .unwrap();
        let targeted_ms = t_targeted.elapsed().as_secs_f64() * 1000.0;
        let targeted_string_bytes: usize = targeted_sizes.keys().map(String::len).sum();
        assert!(
            targeted_string_bytes < 2_048,
            "targeted 12-path lookup must allocate < 2 KB of String bytes, got {targeted_string_bytes}"
        );
        for (k, raw_path) in album_42_raw_paths.iter().enumerate() {
            let row_idx = 42 * 12 + k;
            let expected_size = 25_000_000_u64 + (row_idx as u64) * 1_024;
            let norm_path = format!("c:/music/bench/album_0042/track_{:02}.flac", k + 1);
            assert_eq!(
                targeted_sizes.get(raw_path),
                Some(&expected_size),
                "raw caller path {raw_path} must hit in O(1)"
            );
            assert_eq!(
                targeted_sizes.get(&norm_path),
                Some(&expected_size),
                "normalized path {norm_path} must hit in O(1)"
            );
        }

        // Verify batched >400-parameter chunking in load_probe_file_sizes_for_paths
        let chunk_test_paths: Vec<String> = (0..450)
            .map(|i| {
                format!(
                    r"C:\Music\Bench\Album_{:04}\Track_{:02}.flac",
                    i / 12,
                    (i % 12) + 1
                )
            })
            .collect();
        let chunk_sizes = db
            .load_probe_file_sizes_for_paths(&chunk_test_paths)
            .unwrap();
        for (i, raw_path) in chunk_test_paths.iter().enumerate() {
            let expected_size = 25_000_000_u64 + (i as u64) * 1_024;
            assert_eq!(chunk_sizes.get(raw_path), Some(&expected_size));
        }

        // 2d. Targeted full probe cache lookup for dirty/new directory paths only
        assert!(db.load_local_probe_cache_for_paths(&[]).unwrap().is_empty());
        let targeted_probe = db
            .load_local_probe_cache_for_paths(&album_42_raw_paths)
            .unwrap();
        assert_eq!(targeted_probe.len(), 12);
        for k in 0..12 {
            let row_idx = 42 * 12 + k;
            let norm_path = format!("c:/music/bench/album_0042/track_{:02}.flac", k + 1);
            let (sz, mtime, meta) = targeted_probe
                .get(&norm_path)
                .expect("targeted probe cache must contain normalized key");
            assert_eq!(*sz, 25_000_000_u64 + (row_idx as u64) * 1_024);
            assert_eq!(*mtime, 1_735_000_000_i64 + (row_idx as i64));
            assert_eq!(meta.len(), sample_meta_json.len());
        }

        eprintln!(
            "[v160-bench] probe_file_sizes_queries_eliminate_10000_row_meta_json_allocation: \
             rows={TOTAL_ROWS} | load_local_probe_cache_map={full_string_bytes}B ({full_ms:.2}ms) | \
             load_probe_file_sizes_map={sizes_key_bytes}B ({sizes_ms:.2}ms) | \
             load_probe_file_sizes_for_paths(12)={targeted_string_bytes}B ({targeted_ms:.2}ms)"
        );

        assert_eq!(
            db.library_generation(),
            gen_before_reads,
            "probe size/cache WAL reads must not increment library_generation"
        );

        // 3. Verify scan_dir_cache schema, round-trip, chunked delete, and automatic invalidation
        {
            let conn = db.lock().unwrap();
            let idx_exists: i64 = conn
                .query_row(
                    "SELECT COUNT(1) FROM sqlite_master WHERE type = 'index' AND name = 'idx_scan_dir_cache_album'",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(idx_exists, 1, "missing idx_scan_dir_cache_album");
        }

        let now = Utc::now().timestamp();
        for (aid, folder) in [
            ("sdc-alb-1", r"C:\Music\SDC\Alb1"),
            ("sdc-alb-2", r"C:\Music\SDC\Alb2"),
            ("sdc-alb-3", r"C:\Music\SDC\Alb3"),
        ] {
            db.upsert_local_album(&LocalAlbum {
                id: aid.to_string(),
                title: format!("Album {aid}"),
                artist: "Artist".to_string(),
                format_badge: "FLAC 24bit/96kHz".to_string(),
                sample_rate: 96_000,
                bit_depth: 24,
                folder_path: folder.to_string(),
                track_count: 2,
                total_duration_secs: 400.0,
                added_at: now,
                ..Default::default()
            })
            .unwrap();
        }
        db.replace_album_tracks(
            "sdc-alb-2",
            &[
                LocalTrack {
                    id: "sdc-t-2a".to_string(),
                    album_id: "sdc-alb-2".to_string(),
                    disc_no: 1,
                    track_no: 1,
                    title: "Track 1".to_string(),
                    artist: "Artist".to_string(),
                    file_path: r"C:\Music\SDC\Alb2\01.flac".to_string(),
                    duration_secs: 200.0,
                    format: "FLAC".to_string(),
                    sample_rate: 96_000,
                    bit_depth: 24,
                    channels: 2,
                    ..Default::default()
                },
                LocalTrack {
                    id: "sdc-t-2b".to_string(),
                    album_id: "sdc-alb-2".to_string(),
                    disc_no: 1,
                    track_no: 2,
                    title: "Track 2".to_string(),
                    artist: "Artist".to_string(),
                    file_path: r"C:\Music\SDC\Alb2\02.flac".to_string(),
                    duration_secs: 200.0,
                    format: "FLAC".to_string(),
                    sample_rate: 96_000,
                    bit_depth: 24,
                    channels: 2,
                    ..Default::default()
                },
            ],
        )
        .unwrap();

        db.upsert_scan_dir_cache_batch(&[]).unwrap();
        assert_eq!(db.delete_scan_dir_cache_by_album_ids(&[]).unwrap(), 0);
        assert!(db.load_scan_dir_cache_map().unwrap().is_empty());

        db.upsert_scan_dir_cache_batch(&[
            (
                "c:/music/sdc/alb1".to_string(),
                "sdc-alb-1".to_string(),
                "fp-alb1-v1".to_string(),
                1,
            ),
            (
                "c:/music/sdc/alb2".to_string(),
                "sdc-alb-2".to_string(),
                "fp-alb2-v1".to_string(),
                1,
            ),
            (
                "c:/music/sdc/alb3".to_string(),
                "sdc-alb-3".to_string(),
                "fp-alb3-v1".to_string(),
                1,
            ),
        ])
        .unwrap();

        let loaded_sdc = db.load_scan_dir_cache_map().unwrap();
        assert_eq!(loaded_sdc.len(), 3);
        assert_eq!(
            loaded_sdc.get("c:/music/sdc/alb1"),
            Some(&("sdc-alb-1".to_string(), "fp-alb1-v1".to_string(), 1))
        );

        // Upsert updates existing dir_key in place
        db.upsert_scan_dir_cache_batch(&[(
            "c:/music/sdc/alb1".to_string(),
            "sdc-alb-1".to_string(),
            "fp-alb1-v2".to_string(),
            2,
        )])
        .unwrap();
        assert_eq!(
            db.load_scan_dir_cache_map()
                .unwrap()
                .get("c:/music/sdc/alb1"),
            Some(&("sdc-alb-1".to_string(), "fp-alb1-v2".to_string(), 2))
        );

        // Auto-invalidation on update_local_album_cover
        db.update_local_album_cover("sdc-alb-1", Some(r"C:\Music\SDC\Alb1\cover.jpg"), now)
            .unwrap();
        let after_cover = db.load_scan_dir_cache_map().unwrap();
        assert!(!after_cover.contains_key("c:/music/sdc/alb1"));
        assert!(after_cover.contains_key("c:/music/sdc/alb2"));
        assert!(after_cover.contains_key("c:/music/sdc/alb3"));

        // Auto-invalidation on update_local_album_meta_and_folder
        db.upsert_scan_dir_cache_batch(&[(
            "c:/music/sdc/alb1".to_string(),
            "sdc-alb-1".to_string(),
            "fp-alb1-v3".to_string(),
            1,
        )])
        .unwrap();
        db.update_local_album_meta_and_folder(
            "sdc-alb-1",
            "Album 1 Renamed",
            "Artist",
            Some(r"C:\Music\SDC\Alb1Renamed"),
            None,
            &[],
        )
        .unwrap();
        assert!(!db
            .load_scan_dir_cache_map()
            .unwrap()
            .contains_key("c:/music/sdc/alb1"));

        // Auto-invalidation on delete_local_album
        db.upsert_scan_dir_cache_batch(&[(
            "c:/music/sdc/alb1renamed".to_string(),
            "sdc-alb-1".to_string(),
            "fp-alb1-v4".to_string(),
            1,
        )])
        .unwrap();
        db.delete_local_album("sdc-alb-1").unwrap();
        let after_del_alb = db.load_scan_dir_cache_map().unwrap();
        assert!(!after_del_alb.contains_key("c:/music/sdc/alb1renamed"));
        assert!(after_del_alb.contains_key("c:/music/sdc/alb2"));
        assert!(after_del_alb.contains_key("c:/music/sdc/alb3"));

        // Auto-invalidation on delete_local_track (even when sibling track remains)
        assert_eq!(
            db.delete_local_track("sdc-t-2a").unwrap(),
            Some(("sdc-alb-2".to_string(), false))
        );
        assert!(!db
            .load_scan_dir_cache_map()
            .unwrap()
            .contains_key("c:/music/sdc/alb2"));

        // Auto-invalidation on invalidate_probe_cache_paths (parent directory key)
        db.upsert_scan_dir_cache_batch(&[(
            "c:/music/sdc/alb2".to_string(),
            "sdc-alb-2".to_string(),
            "fp-alb2-v2".to_string(),
            1,
        )])
        .unwrap();
        let _ = db
            .invalidate_probe_cache_paths(&[r"C:\Music\SDC\Alb2\02.flac".to_string()])
            .unwrap();
        assert!(!db
            .load_scan_dir_cache_map()
            .unwrap()
            .contains_key("c:/music/sdc/alb2"));

        // Auto-invalidation on delete_local_albums_batch
        db.upsert_scan_dir_cache_batch(&[(
            "c:/music/sdc/alb2".to_string(),
            "sdc-alb-2".to_string(),
            "fp-alb2-v3".to_string(),
            1,
        )])
        .unwrap();
        assert_eq!(
            db.delete_local_albums_batch(&["sdc-alb-2".to_string()])
                .unwrap(),
            1
        );
        assert!(!db
            .load_scan_dir_cache_map()
            .unwrap()
            .contains_key("c:/music/sdc/alb2"));

        // Explicit delete_scan_dir_cache_by_album_ids (including >400 chunking)
        let bulk_entries: Vec<(String, String, String, i64)> = (0..450)
            .map(|i| {
                (
                    format!("c:/music/sdc/bulk_{i:04}"),
                    format!("bulk-alb-{i:04}"),
                    format!("fp-{i:04}"),
                    1,
                )
            })
            .collect();
        db.upsert_scan_dir_cache_batch(&bulk_entries).unwrap();
        let mut bulk_delete_ids: Vec<String> = (0..450)
            .map(|i| format!("bulk-alb-{i:04}"))
            .collect();
        bulk_delete_ids.push("sdc-alb-3".to_string());
        assert_eq!(
            db.delete_scan_dir_cache_by_album_ids(&bulk_delete_ids)
                .unwrap(),
            451
        );
        assert!(db.load_scan_dir_cache_map().unwrap().is_empty());

        drop(db);
        drop(tmp);
    }
}
