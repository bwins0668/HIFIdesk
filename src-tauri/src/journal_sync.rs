use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::Path;

use chrono::Utc;
use rusqlite::{params, OptionalExtension};
use uuid::Uuid;

use crate::db::Database;
use crate::error::{AppError, AppResult};
use crate::models::{
    CollectionJournalBundle, JournalAlbumDrEntry, JournalAlbumEntry, JournalAlbumPlayStat,
    JournalExportResult, JournalLyricOffsetEntry, JournalMergeSummary, JournalPlaylistEntry,
    JournalTrackBookmarkEntry, JournalTrackEntry, JournalTrackPlayStat, LocalAlbum, LocalTrack,
};

pub const JOURNAL_FORMAT_VERSION: u32 = 1;
pub const MAX_JOURNAL_SNAPSHOT_BYTES: u64 = 32 * 1024 * 1024;
const LYRIC_OFFSET_MIN_MS: i64 = -30_000;
const LYRIC_OFFSET_MAX_MS: i64 = 30_000;

/// Extract the last non-empty path segment across both Windows (`\`) and POSIX (`/`) separators.
fn path_last_segment(raw: &str) -> String {
    raw.split(['/', '\\'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .last()
        .unwrap_or_default()
        .to_string()
}

/// Extract the parent folder leaf (second-to-last non-empty segment) across Windows and POSIX separators.
fn path_parent_leaf(raw: &str) -> String {
    let segs: Vec<&str> = raw
        .split(['/', '\\'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if segs.len() >= 2 {
        segs[segs.len() - 2].to_string()
    } else {
        String::new()
    }
}

fn norm_text(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_space = true;
    for ch in s.trim().chars() {
        if ch.is_whitespace() {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else {
            for lc in ch.to_lowercase() {
                out.push(lc);
            }
            prev_space = false;
        }
    }
    out.trim().to_string()
}

fn norm_seg(raw: &str) -> String {
    path_last_segment(raw).to_lowercase()
}

fn norm_parent_seg(raw: &str) -> String {
    path_parent_leaf(raw).to_lowercase()
}

fn norm_path_lookup_key(raw: &str) -> String {
    let trimmed = raw.trim();
    let stripped = trimmed
        .strip_prefix(r"\\?\UNC\")
        .map(|rest| format!(r"\\{rest}"))
        .unwrap_or_else(|| trimmed.strip_prefix(r"\\?\").unwrap_or(trimmed).to_string());
    stripped
        .replace('\\', "/")
        .trim_end_matches('/')
        .to_lowercase()
}

/// Parse an incoming Collection Journal JSON payload from LAN sync or `.hiressnap.json` import.
///
/// Accepts three wire shapes:
/// - Android / v12 wrapped envelope: `{"bundle": { ... }}`
/// - Desktop wrapped envelope: `{"journal": { ... }}`
/// - Bare `CollectionJournalBundle` JSON object
///
/// Rejects empty, non-object, or malformed JSON cleanly with `AppError::Parse`.
pub fn parse_incoming_journal_bundle(bytes: &[u8]) -> AppResult<CollectionJournalBundle> {
    let slice = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    if !slice.iter().copied().any(|b| !b.is_ascii_whitespace()) {
        return Err(AppError::Parse("典藏同步数据为空".to_string()));
    }

    let value: serde_json::Value = serde_json::from_slice(slice)
        .map_err(|err| AppError::Parse(format!("典藏同步 JSON 解析失败: {err}")))?;

    let target = match value {
        serde_json::Value::Object(mut map) => {
            if map.contains_key("bundle") || map.contains_key("journal") {
                match (map.remove("bundle"), map.remove("journal")) {
                    (Some(inner), _) if !inner.is_null() => {
                        if !inner.is_object() {
                            return Err(AppError::Parse(
                                "bundle 字段必须是 JSON 对象".to_string(),
                            ));
                        }
                        inner
                    }
                    (_, Some(inner)) if !inner.is_null() => {
                        if !inner.is_object() {
                            return Err(AppError::Parse(
                                "journal 字段必须是 JSON 对象".to_string(),
                            ));
                        }
                        inner
                    }
                    _ => {
                        return Err(AppError::Parse("典藏同步载体不能为空".to_string()));
                    }
                }
            } else {
                serde_json::Value::Object(map)
            }
        }
        _ => {
            return Err(AppError::Parse(
                "典藏同步 JSON 根结构必须是对象".to_string(),
            ));
        }
    };

    serde_json::from_value::<CollectionJournalBundle>(target)
        .map_err(|err| AppError::Parse(format!("典藏同步数据结构无效: {err}")))
}

fn album_to_journal_entry(album: &LocalAlbum) -> JournalAlbumEntry {
    let leaf = path_last_segment(&album.folder_path);
    JournalAlbumEntry {
        album_leaf: leaf.clone(),
        folder_leaf: leaf.clone(),
        relative_hint: leaf,
        title: album.title.clone(),
        artist: album.artist.clone(),
        official_dr: (album.official_dr > 0).then_some(album.official_dr.min(24)),
    }
}

fn track_to_journal_entry(track: &LocalTrack, album: Option<&LocalAlbum>) -> JournalTrackEntry {
    let album_leaf = album
        .map(|a| path_last_segment(&a.folder_path))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| path_parent_leaf(&track.file_path));
    let file_name = path_last_segment(&track.file_path);
    let relative_hint = if !album_leaf.is_empty() && !file_name.is_empty() {
        format!("{album_leaf}/{file_name}")
    } else {
        file_name.clone()
    };
    JournalTrackEntry {
        album_leaf,
        file_name,
        relative_hint,
        title: track.title.clone(),
        artist: track.artist.clone(),
        album: album.map(|a| a.title.clone()).unwrap_or_default(),
        disc_no: track.disc_no,
        track_no: track.track_no,
    }
}

/// Export a path-agnostic, secret-free Collection Journal Bundle covering favorites, playlists,
/// album/track play statistics, non-zero lyric timing offsets, measured album DR scores, and
/// track reference bookmarks.
///
/// Security guarantee: NEVER reads `kv_secrets`, `tasks`, `settings`, cookies, BDUSS, OAuth tokens,
/// or pairing PINs.
pub fn export_journal_bundle(
    db: &Database,
    device_name: &str,
    device_id: &str,
) -> AppResult<CollectionJournalBundle> {
    let albums = db.list_local_albums(None, None, false)?;
    let tracks = db.list_all_local_tracks(None, None)?;

    let albums_by_id: HashMap<&str, &LocalAlbum> =
        albums.iter().map(|a| (a.id.as_str(), a)).collect();
    let tracks_by_id: HashMap<&str, &LocalTrack> =
        tracks.iter().map(|t| (t.id.as_str(), t)).collect();
    let mut tracks_by_norm_path: HashMap<String, &LocalTrack> = HashMap::with_capacity(tracks.len());
    for track in &tracks {
        let key = norm_path_lookup_key(&track.file_path);
        if !key.is_empty() {
            tracks_by_norm_path.entry(key).or_insert(track);
        }
    }

    let favorite_albums: Vec<JournalAlbumEntry> = albums
        .iter()
        .filter(|a| a.is_favorite)
        .map(album_to_journal_entry)
        .collect();

    let favorite_tracks: Vec<JournalTrackEntry> = tracks
        .iter()
        .filter(|t| t.is_favorite)
        .map(|t| track_to_journal_entry(t, albums_by_id.get(t.album_id.as_str()).copied()))
        .collect();

    let raw_playlists = db.list_playlists()?;
    let mut playlists = Vec::with_capacity(raw_playlists.len());
    for pl in raw_playlists {
        let pl_tracks = db.get_playlist_tracks(&pl.id)?;
        let entries = pl_tracks
            .iter()
            .map(|t| track_to_journal_entry(t, albums_by_id.get(t.album_id.as_str()).copied()))
            .collect();
        playlists.push(JournalPlaylistEntry {
            name: pl.name,
            created_at: pl.created_at,
            tracks: entries,
        });
    }

    let history = db.get_play_history()?;
    let mut album_play_stats = Vec::new();
    for stat in history.album_stats {
        if stat.play_count == 0 && stat.last_played_at <= 0 {
            continue;
        }
        if let Some(alb) = albums_by_id.get(stat.album_id.as_str()) {
            album_play_stats.push(JournalAlbumPlayStat {
                album: album_to_journal_entry(alb),
                play_count: stat.play_count,
                last_played_at: stat.last_played_at,
            });
        }
    }

    let mut track_play_stats = Vec::new();
    for stat in history.track_stats {
        if stat.play_count == 0 && stat.last_played_at <= 0 {
            continue;
        }
        if let Some(trk) = tracks_by_id.get(stat.track_id.as_str()) {
            track_play_stats.push(JournalTrackPlayStat {
                track: track_to_journal_entry(trk, albums_by_id.get(trk.album_id.as_str()).copied()),
                play_count: stat.play_count,
                last_played_at: stat.last_played_at,
            });
        }
    }

    let raw_offsets = db.list_all_lyric_offsets()?;
    let mut lyric_offsets = Vec::new();
    let mut seen_offset_tracks: HashSet<&str> = HashSet::new();
    for (track_key, offset_ms, updated_at) in raw_offsets {
        let clamped = offset_ms.clamp(LYRIC_OFFSET_MIN_MS, LYRIC_OFFSET_MAX_MS);
        if clamped == 0 {
            continue;
        }
        let matched = tracks_by_id
            .get(track_key.as_str())
            .copied()
            .or_else(|| tracks_by_norm_path.get(&norm_path_lookup_key(&track_key)).copied());
        if let Some(trk) = matched {
            if seen_offset_tracks.insert(trk.id.as_str()) {
                lyric_offsets.push(JournalLyricOffsetEntry {
                    track: track_to_journal_entry(
                        trk,
                        albums_by_id.get(trk.album_id.as_str()).copied(),
                    ),
                    offset_ms: clamped,
                    updated_at,
                });
            }
        }
    }

    let album_dr_scores: Vec<JournalAlbumDrEntry> = albums
        .iter()
        .filter(|a| a.official_dr > 0)
        .map(|a| JournalAlbumDrEntry {
            album: album_to_journal_entry(a),
            official_dr: a.official_dr.min(24),
        })
        .collect();

    let album_drs: Vec<JournalAlbumEntry> = albums
        .iter()
        .filter(|a| a.official_dr > 0)
        .map(album_to_journal_entry)
        .collect();

    let raw_bookmarks = db.list_all_track_bookmarks()?;
    let mut track_bookmarks = Vec::with_capacity(raw_bookmarks.len());
    for bk in raw_bookmarks {
        let Some(clean_pos) = Database::normalize_track_bookmark_position(bk.position_secs) else {
            continue;
        };
        let matched = tracks_by_id
            .get(bk.track_id.as_str())
            .copied()
            .or_else(|| {
                tracks_by_norm_path
                    .get(&norm_path_lookup_key(&bk.track_id))
                    .copied()
            });
        if let Some(trk) = matched {
            track_bookmarks.push(JournalTrackBookmarkEntry {
                track: track_to_journal_entry(
                    trk,
                    albums_by_id.get(trk.album_id.as_str()).copied(),
                ),
                position_secs: clean_pos,
                label: Database::sanitize_track_bookmark_label(&bk.label),
                updated_at: bk.updated_at,
            });
        }
    }

    Ok(CollectionJournalBundle {
        format_version: JOURNAL_FORMAT_VERSION,
        exported_at: Utc::now().timestamp(),
        device_name: device_name.trim().to_string(),
        device_id: device_id.trim().to_string(),
        favorite_albums,
        favorite_tracks,
        playlists,
        album_play_stats,
        track_play_stats,
        lyric_offsets,
        album_dr_scores,
        album_drs,
        track_bookmarks,
    })
}

struct LocalAlbumRow {
    id: String,
    title: String,
    artist: String,
    folder_path: String,
    is_favorite: bool,
    official_dr: u8,
}

struct LocalTrackRow {
    id: String,
    album_id: String,
    disc_no: u32,
    track_no: u32,
    title: String,
    artist: String,
    file_path: String,
    is_favorite: bool,
}

struct LocalLibraryMatcher {
    albums: Vec<LocalAlbumRow>,
    tracks: Vec<LocalTrackRow>,
    albums_by_leaf: HashMap<String, Vec<usize>>,
    albums_by_title_artist: HashMap<(String, String), usize>,
    tracks_by_leaf_file: HashMap<(String, String), Vec<usize>>,
    tracks_by_full_meta: HashMap<(String, String, String, u32, u32), usize>,
    tracks_by_album_trackno: HashMap<(String, String, String, u32), usize>,
    tracks_by_title_artist: HashMap<(String, String), Vec<usize>>,
    track_album_norm: Vec<String>,
}

impl LocalLibraryMatcher {
    fn load(tx: &rusqlite::Transaction<'_>) -> AppResult<Self> {
        let mut albums = Vec::new();
        {
            let mut stmt = tx.prepare(
                "SELECT id, title, artist, folder_path, is_favorite, official_dr
                 FROM local_albums
                 ORDER BY added_at DESC, id ASC",
            )?;
            let rows = stmt.query_map([], |row| {
                let fav: i64 = row.get(4)?;
                let official_dr: i64 = row.get(5)?;
                Ok(LocalAlbumRow {
                    id: row.get(0)?,
                    title: row.get(1)?,
                    artist: row.get(2)?,
                    folder_path: row.get(3)?,
                    is_favorite: fav != 0,
                    official_dr: official_dr.clamp(0, 24) as u8,
                })
            })?;
            for row in rows {
                albums.push(row?);
            }
        }

        let mut tracks = Vec::new();
        {
            let mut stmt = tx.prepare(
                "SELECT id, album_id, disc_no, track_no, title, artist, file_path, is_favorite
                 FROM local_tracks
                 ORDER BY album_id ASC, disc_no ASC, track_no ASC, id ASC",
            )?;
            let rows = stmt.query_map([], |row| {
                let disc: i64 = row.get(2)?;
                let track_no: i64 = row.get(3)?;
                let fav: i64 = row.get(7)?;
                Ok(LocalTrackRow {
                    id: row.get(0)?,
                    album_id: row.get(1)?,
                    disc_no: disc.max(1) as u32,
                    track_no: track_no.max(1) as u32,
                    title: row.get(4)?,
                    artist: row.get(5)?,
                    file_path: row.get(6)?,
                    is_favorite: fav != 0,
                })
            })?;
            for row in rows {
                tracks.push(row?);
            }
        }

        let mut album_idx_by_id: HashMap<String, usize> = HashMap::with_capacity(albums.len());
        let mut albums_by_leaf: HashMap<String, Vec<usize>> = HashMap::new();
        let mut albums_by_title_artist: HashMap<(String, String), usize> = HashMap::new();

        for (idx, alb) in albums.iter().enumerate() {
            album_idx_by_id.insert(alb.id.clone(), idx);
            let leaf = norm_seg(&alb.folder_path);
            if !leaf.is_empty() {
                albums_by_leaf.entry(leaf).or_default().push(idx);
            }
            let nt = norm_text(&alb.title);
            let na = norm_text(&alb.artist);
            if !nt.is_empty() {
                albums_by_title_artist.entry((nt, na)).or_insert(idx);
            }
        }

        let mut tracks_by_leaf_file: HashMap<(String, String), Vec<usize>> = HashMap::new();
        let mut tracks_by_full_meta: HashMap<(String, String, String, u32, u32), usize> =
            HashMap::new();
        let mut tracks_by_album_trackno: HashMap<(String, String, String, u32), usize> =
            HashMap::new();
        let mut tracks_by_title_artist: HashMap<(String, String), Vec<usize>> = HashMap::new();
        let mut track_album_norm: Vec<String> = Vec::with_capacity(tracks.len());

        for (idx, trk) in tracks.iter().enumerate() {
            let alb_opt = album_idx_by_id.get(&trk.album_id).map(|&ai| &albums[ai]);
            let alb_leaf = alb_opt
                .map(|a| norm_seg(&a.folder_path))
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| norm_parent_seg(&trk.file_path));
            let file_parent_leaf = norm_parent_seg(&trk.file_path);
            let file_leaf = norm_seg(&trk.file_path);

            if !file_leaf.is_empty() {
                if !alb_leaf.is_empty() {
                    tracks_by_leaf_file
                        .entry((alb_leaf.clone(), file_leaf.clone()))
                        .or_default()
                        .push(idx);
                }
                if !file_parent_leaf.is_empty() && file_parent_leaf != alb_leaf {
                    tracks_by_leaf_file
                        .entry((file_parent_leaf, file_leaf))
                        .or_default()
                        .push(idx);
                }
            }

            let nt = norm_text(&trk.title);
            let na = norm_text(&trk.artist);
            let nalb = alb_opt.map(|a| norm_text(&a.title)).unwrap_or_default();
            track_album_norm.push(nalb.clone());

            if !nt.is_empty() {
                tracks_by_full_meta
                    .entry((nt.clone(), na.clone(), nalb.clone(), trk.disc_no, trk.track_no))
                    .or_insert(idx);
                tracks_by_album_trackno
                    .entry((nt.clone(), na.clone(), nalb, trk.track_no))
                    .or_insert(idx);
                if !na.is_empty() {
                    tracks_by_title_artist
                        .entry((nt, na))
                        .or_default()
                        .push(idx);
                }
            }
        }

        Ok(Self {
            albums,
            tracks,
            albums_by_leaf,
            albums_by_title_artist,
            tracks_by_leaf_file,
            tracks_by_full_meta,
            tracks_by_album_trackno,
            tracks_by_title_artist,
            track_album_norm,
        })
    }

    fn match_album(&self, entry: &JournalAlbumEntry) -> Option<usize> {
        let leaf = {
            let direct = norm_seg(entry.effective_leaf());
            if !direct.is_empty() {
                direct
            } else {
                norm_seg(&entry.relative_hint)
            }
        };
        let nt = norm_text(&entry.title);
        let na = norm_text(&entry.artist);

        if !leaf.is_empty() {
            if let Some(candidates) = self.albums_by_leaf.get(&leaf) {
                if candidates.len() == 1 {
                    return Some(candidates[0]);
                }
                if !nt.is_empty() {
                    if let Some(&exact) = candidates.iter().find(|&&i| {
                        norm_text(&self.albums[i].title) == nt
                            && norm_text(&self.albums[i].artist) == na
                    }) {
                        return Some(exact);
                    }
                    if let Some(&by_title) = candidates
                        .iter()
                        .find(|&&i| norm_text(&self.albums[i].title) == nt)
                    {
                        return Some(by_title);
                    }
                }
                return candidates.first().copied();
            }
        }

        if !nt.is_empty() {
            return self.albums_by_title_artist.get(&(nt, na)).copied();
        }

        None
    }

    fn match_track(&self, entry: &JournalTrackEntry) -> Option<usize> {
        let leaf = {
            let direct = norm_seg(&entry.album_leaf);
            if !direct.is_empty() {
                direct
            } else {
                norm_parent_seg(&entry.relative_hint)
            }
        };
        let fname = {
            let direct = norm_seg(&entry.file_name);
            if !direct.is_empty() {
                direct
            } else {
                norm_seg(&entry.relative_hint)
            }
        };

        let nt = norm_text(&entry.title);
        let na = norm_text(&entry.artist);
        let nalb = norm_text(&entry.album);

        // Priority 1: normalized `(album_leaf, file_name)` suffix (disambiguating multi-track CUE images)
        if !leaf.is_empty() && !fname.is_empty() {
            if let Some(candidates) = self.tracks_by_leaf_file.get(&(leaf, fname)) {
                if candidates.len() == 1 {
                    return Some(candidates[0]);
                }
                if entry.track_no > 0 {
                    let disc = entry.disc_no.max(1);
                    if let Some(&exact) = candidates.iter().find(|&&i| {
                        self.tracks[i].disc_no == disc && self.tracks[i].track_no == entry.track_no
                    }) {
                        return Some(exact);
                    }
                    if let Some(&by_no) = candidates
                        .iter()
                        .find(|&&i| self.tracks[i].track_no == entry.track_no)
                    {
                        return Some(by_no);
                    }
                }
                if !nt.is_empty() {
                    if let Some(&by_title) = candidates
                        .iter()
                        .find(|&&i| norm_text(&self.tracks[i].title) == nt)
                    {
                        return Some(by_title);
                    }
                }
                return candidates.first().copied();
            }
        }

        // Priority 2: normalized `(title, artist, album, disc_no, track_no)`
        if !nt.is_empty() && entry.track_no > 0 {
            let disc = entry.disc_no.max(1);
            if let Some(&idx) = self.tracks_by_full_meta.get(&(
                nt.clone(),
                na.clone(),
                nalb.clone(),
                disc,
                entry.track_no,
            )) {
                return Some(idx);
            }

            // Priority 3: normalized `(title, artist, album, track_no)`
            if let Some(&idx) = self.tracks_by_album_trackno.get(&(
                nt.clone(),
                na.clone(),
                nalb.clone(),
                entry.track_no,
            )) {
                return Some(idx);
            }
        }

        // Priority 4: normalized `(title, artist)`
        if !nt.is_empty() && !na.is_empty() {
            if let Some(candidates) = self.tracks_by_title_artist.get(&(nt, na)) {
                if candidates.len() == 1 {
                    return Some(candidates[0]);
                }
                if !nalb.is_empty() {
                    if let Some(&by_alb) = candidates
                        .iter()
                        .find(|&&i| self.track_album_norm[i] == nalb)
                    {
                        return Some(by_alb);
                    }
                }
                return candidates.first().copied();
            }
        }

        None
    }
}

/// Merge an incoming `CollectionJournalBundle` into the local SQLite library inside ONE atomic
/// transaction:
/// 1. Favorites: set union (`is_favorite = 1`) for matched local albums & tracks.
/// 2. Playlists: create missing playlists by case-insensitive trimmed name; append missing tracks
///    at `max_position + 1` preserving existing order with zero duplicates.
/// 3. Play history: `MAX(play_count)` and `MAX(last_played_at)` for both album & track play stats.
/// 4. Lyric offsets: clamped `-30_000..=30_000`, updating if local has no offset or incoming
///    `updated_at >= local_updated_at`.
pub fn merge_journal_bundle(
    db: &Database,
    bundle: &CollectionJournalBundle,
) -> AppResult<JournalMergeSummary> {
    let now = Utc::now().timestamp();

    db.with_transaction(|tx| {
        let mut matcher = LocalLibraryMatcher::load(tx)?;
        let mut summary = JournalMergeSummary::default();

        // 1. Favorites (set union)
        {
            let mut fav_alb_stmt = tx.prepare(
                "UPDATE local_albums SET is_favorite = 1 WHERE id = ?1 AND is_favorite = 0",
            )?;
            for entry in &bundle.favorite_albums {
                if let Some(idx) = matcher.match_album(entry) {
                    if !matcher.albums[idx].is_favorite {
                        let affected = fav_alb_stmt.execute(params![matcher.albums[idx].id])?;
                        matcher.albums[idx].is_favorite = true;
                        if affected > 0 {
                            summary.added_favorite_albums =
                                summary.added_favorite_albums.saturating_add(1);
                        }
                    }
                }
            }

            let mut fav_trk_stmt = tx.prepare(
                "UPDATE local_tracks SET is_favorite = 1 WHERE id = ?1 AND is_favorite = 0",
            )?;
            for entry in &bundle.favorite_tracks {
                if let Some(idx) = matcher.match_track(entry) {
                    if !matcher.tracks[idx].is_favorite {
                        let affected = fav_trk_stmt.execute(params![matcher.tracks[idx].id])?;
                        matcher.tracks[idx].is_favorite = true;
                        if affected > 0 {
                            summary.added_favorite_tracks =
                                summary.added_favorite_tracks.saturating_add(1);
                        }
                    }
                }
            }
        }

        // 2. Playlists (case-insensitive trimmed name match + order-preserving deduplicated append)
        {
            let mut playlists_by_name: HashMap<String, String> = HashMap::new();
            {
                let mut stmt = tx.prepare("SELECT id, name FROM playlists ORDER BY created_at ASC")?;
                let rows = stmt.query_map([], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })?;
                for row in rows {
                    let (pid, name) = row?;
                    let key = name.trim().to_lowercase();
                    if !key.is_empty() {
                        playlists_by_name.entry(key).or_insert(pid);
                    }
                }
            }

            let mut touched_playlists: HashSet<String> = HashSet::new();
            let mut insert_pl_stmt =
                tx.prepare("INSERT INTO playlists (id, name, created_at) VALUES (?1, ?2, ?3)")?;
            let mut select_pl_tracks_stmt = tx.prepare(
                "SELECT track_id, position FROM playlist_tracks WHERE playlist_id = ?1",
            )?;
            let mut insert_pl_track_stmt = tx.prepare(
                "INSERT OR IGNORE INTO playlist_tracks (playlist_id, track_id, position, added_at)
                 VALUES (?1, ?2, ?3, ?4)",
            )?;

            for pl_entry in &bundle.playlists {
                let trimmed_name = pl_entry.name.trim();
                if trimmed_name.is_empty() {
                    continue;
                }
                let norm_name = trimmed_name.to_lowercase();

                let mut matched_track_ids: Vec<String> = Vec::new();
                let mut seen_incoming: HashSet<String> = HashSet::new();
                for trk_entry in &pl_entry.tracks {
                    if let Some(tidx) = matcher.match_track(trk_entry) {
                        let tid = matcher.tracks[tidx].id.clone();
                        if seen_incoming.insert(tid.clone()) {
                            matched_track_ids.push(tid);
                        }
                    }
                }

                let (playlist_id, created_now) =
                    if let Some(existing_id) = playlists_by_name.get(&norm_name) {
                        (existing_id.clone(), false)
                    } else {
                        let new_id = Uuid::new_v4().to_string();
                        let created_at = if pl_entry.created_at > 0 {
                            pl_entry.created_at
                        } else {
                            now
                        };
                        insert_pl_stmt.execute(params![new_id, trimmed_name, created_at])?;
                        playlists_by_name.insert(norm_name, new_id.clone());
                        (new_id, true)
                    };

                let mut existing_tracks: HashSet<String> = HashSet::new();
                let mut max_pos: i64 = 0;
                if !created_now {
                    let rows = select_pl_tracks_stmt.query_map(params![playlist_id], |row| {
                        Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
                    })?;
                    for row in rows {
                        let (tid, pos) = row?;
                        if pos > max_pos {
                            max_pos = pos;
                        }
                        existing_tracks.insert(tid);
                    }
                }

                let mut added_here: u32 = 0;
                for tid in matched_track_ids {
                    if !existing_tracks.insert(tid.clone()) {
                        continue;
                    }
                    max_pos += 1;
                    let affected =
                        insert_pl_track_stmt.execute(params![playlist_id, tid, max_pos, now])?;
                    if affected > 0 {
                        added_here = added_here.saturating_add(1);
                    }
                }

                if (created_now || added_here > 0) && touched_playlists.insert(playlist_id) {
                    summary.merged_playlists = summary.merged_playlists.saturating_add(1);
                }
                summary.merged_playlist_tracks =
                    summary.merged_playlist_tracks.saturating_add(added_here);
            }
        }

        // 3. Play History (MAX merge for both albums & tracks)
        {
            let mut select_alb_stat = tx.prepare(
                "SELECT play_count, last_played_at FROM local_album_play_stats WHERE album_id = ?1",
            )?;
            let mut upsert_alb_stat = tx.prepare(
                "INSERT INTO local_album_play_stats (album_id, play_count, last_played_at)
                 VALUES (?1, ?2, ?3)
                 ON CONFLICT(album_id) DO UPDATE SET
                     play_count = MAX(play_count, excluded.play_count),
                     last_played_at = MAX(last_played_at, excluded.last_played_at)",
            )?;

            for stat in &bundle.album_play_stats {
                if stat.play_count == 0 && stat.last_played_at <= 0 {
                    continue;
                }
                let Some(aidx) = matcher.match_album(&stat.album) else {
                    continue;
                };
                let album_id = &matcher.albums[aidx].id;
                let existing: Option<(i64, i64)> = select_alb_stat
                    .query_row(params![album_id], |r| Ok((r.get(0)?, r.get(1)?)))
                    .optional()?;
                let incoming_count = stat.play_count as i64;
                let should_count = match existing {
                    None => true,
                    Some((old_count, old_last)) => {
                        incoming_count > old_count || stat.last_played_at > old_last
                    }
                };
                upsert_alb_stat.execute(params![album_id, incoming_count, stat.last_played_at])?;
                if should_count {
                    summary.updated_album_play_stats =
                        summary.updated_album_play_stats.saturating_add(1);
                }
            }

            let mut select_trk_stat = tx.prepare(
                "SELECT play_count, last_played_at FROM local_track_play_stats WHERE track_id = ?1",
            )?;
            let mut upsert_trk_stat = tx.prepare(
                "INSERT INTO local_track_play_stats (track_id, album_id, play_count, last_played_at)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(track_id) DO UPDATE SET
                     album_id = CASE
                         WHEN excluded.album_id != '' THEN excluded.album_id
                         ELSE local_track_play_stats.album_id
                     END,
                     play_count = MAX(play_count, excluded.play_count),
                     last_played_at = MAX(last_played_at, excluded.last_played_at)",
            )?;

            for stat in &bundle.track_play_stats {
                if stat.play_count == 0 && stat.last_played_at <= 0 {
                    continue;
                }
                let Some(tidx) = matcher.match_track(&stat.track) else {
                    continue;
                };
                let track_id = &matcher.tracks[tidx].id;
                let album_id = &matcher.tracks[tidx].album_id;
                let existing: Option<(i64, i64)> = select_trk_stat
                    .query_row(params![track_id], |r| Ok((r.get(0)?, r.get(1)?)))
                    .optional()?;
                let incoming_count = stat.play_count as i64;
                let should_count = match existing {
                    None => true,
                    Some((old_count, old_last)) => {
                        incoming_count > old_count || stat.last_played_at > old_last
                    }
                };
                upsert_trk_stat.execute(params![
                    track_id,
                    album_id,
                    incoming_count,
                    stat.last_played_at
                ])?;
                if should_count {
                    summary.updated_track_play_stats =
                        summary.updated_track_play_stats.saturating_add(1);
                }
            }
        }

        // 4. Lyric Offsets (clamped -30_000..=30_000, fill missing or latest-wins by updated_at)
        {
            let mut select_offset = tx.prepare(
                "SELECT offset_ms, updated_at FROM track_lyric_offsets WHERE track_key = ?1",
            )?;
            let mut upsert_offset = tx.prepare(
                "INSERT INTO track_lyric_offsets (track_key, offset_ms, updated_at)
                 VALUES (?1, ?2, ?3)
                 ON CONFLICT(track_key) DO UPDATE SET
                     offset_ms = excluded.offset_ms,
                     updated_at = excluded.updated_at",
            )?;

            for lo in &bundle.lyric_offsets {
                let Some(tidx) = matcher.match_track(&lo.track) else {
                    continue;
                };
                let track_id = &matcher.tracks[tidx].id;
                let clamped = lo.offset_ms.clamp(LYRIC_OFFSET_MIN_MS, LYRIC_OFFSET_MAX_MS);
                let effective_ts = if lo.updated_at > 0 { lo.updated_at } else { now };

                let existing: Option<(i64, i64)> = select_offset
                    .query_row(params![track_id], |r| Ok((r.get(0)?, r.get(1)?)))
                    .optional()?;

                let should_apply = match existing {
                    None => clamped != 0,
                    Some((local_offset, local_updated)) => {
                        (local_offset == 0 && clamped != 0)
                            || (lo.updated_at >= local_updated && clamped != local_offset)
                    }
                };

                if should_apply {
                    upsert_offset.execute(params![track_id, clamped, effective_ts])?;
                    summary.updated_lyric_offsets =
                        summary.updated_lyric_offsets.saturating_add(1);
                }
            }
        }

        // 5. Measured Album DR Scores (fill unmeasured local albums where official_dr == 0)
        {
            let mut update_dr_stmt = tx.prepare(
                "UPDATE local_albums SET official_dr = ?1 WHERE id = ?2 AND official_dr = 0",
            )?;

            let mut apply_album_dr = |matcher: &mut LocalLibraryMatcher,
                                      entry: &JournalAlbumEntry,
                                      raw_dr: u8,
                                      updated_count: &mut u32|
             -> AppResult<()> {
                let dr = raw_dr.min(24);
                if dr == 0 {
                    return Ok(());
                }
                let Some(aidx) = matcher.match_album(entry) else {
                    return Ok(());
                };
                if matcher.albums[aidx].official_dr != 0 {
                    return Ok(());
                }
                let affected =
                    update_dr_stmt.execute(params![dr as i64, matcher.albums[aidx].id])?;
                matcher.albums[aidx].official_dr = dr;
                if affected > 0 {
                    *updated_count = updated_count.saturating_add(1);
                }
                Ok(())
            };

            for dr_entry in &bundle.album_dr_scores {
                let effective_dr = if dr_entry.official_dr > 0 {
                    dr_entry.official_dr
                } else {
                    dr_entry.album.official_dr.unwrap_or(0)
                };
                apply_album_dr(
                    &mut matcher,
                    &dr_entry.album,
                    effective_dr,
                    &mut summary.updated_album_dr_scores,
                )?;
            }
            for dr_entry in &bundle.album_drs {
                if let Some(dr) = dr_entry.official_dr {
                    apply_album_dr(
                        &mut matcher,
                        dr_entry,
                        dr,
                        &mut summary.updated_album_dr_scores,
                    )?;
                }
            }
            for fav_entry in &bundle.favorite_albums {
                if let Some(dr) = fav_entry.official_dr {
                    apply_album_dr(
                        &mut matcher,
                        fav_entry,
                        dr,
                        &mut summary.updated_album_dr_scores,
                    )?;
                }
            }
            for stat in &bundle.album_play_stats {
                if let Some(dr) = stat.album.official_dr {
                    apply_album_dr(
                        &mut matcher,
                        &stat.album,
                        dr,
                        &mut summary.updated_album_dr_scores,
                    )?;
                }
            }
        }

        // 6. Track Reference Bookmarks (0.15s bucket dedup + latest-wins label update)
        {
            for entry in &bundle.track_bookmarks {
                if !entry.position_secs.is_finite() || entry.position_secs < 0.0 {
                    continue;
                }
                let Some(tidx) = matcher.match_track(&entry.track) else {
                    continue;
                };
                let track_id = &matcher.tracks[tidx].id;
                if Database::merge_track_bookmark_on_conn(
                    tx,
                    track_id,
                    entry.position_secs,
                    &entry.label,
                    entry.updated_at,
                )? {
                    summary.merged_track_bookmarks =
                        summary.merged_track_bookmarks.saturating_add(1);
                }
            }
        }

        Ok(summary)
    })
}

fn atomic_replace_snapshot(tmp_path: &Path, dest_path: &Path) -> AppResult<()> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::{
            MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
        };

        let src_wide: Vec<u16> = tmp_path
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let dst_wide: Vec<u16> = dest_path
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();

        let ok = unsafe {
            MoveFileExW(
                src_wide.as_ptr(),
                dst_wide.as_ptr(),
                MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
            )
        };
        if ok == 0 {
            let err = std::io::Error::last_os_error();
            return Err(AppError::Io(format!(
                "原子写入典藏快照失败 {}: {err}",
                dest_path.display()
            )));
        }
        Ok(())
    }

    #[cfg(not(windows))]
    {
        fs::rename(tmp_path, dest_path).map_err(|e| {
            AppError::Io(format!(
                "原子写入典藏快照失败 {}: {e}",
                dest_path.display()
            ))
        })
    }
}

/// Export the local Collection Journal to a portable `.hiressnap.json` file using atomic
/// sibling `.tmp` write + flush + rename.
pub fn export_journal_snapshot_to_path(
    db: &Database,
    dest_path: &Path,
) -> AppResult<JournalExportResult> {
    if dest_path.as_os_str().is_empty() {
        return Err(AppError::InvalidInput("导出快照路径不能为空".to_string()));
    }

    let device_name = std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "HiResDesk Desktop".to_string());

    let bundle = export_journal_bundle(db, &device_name, "desktop-snapshot")?;
    let bytes = serde_json::to_vec_pretty(&bundle)?;

    let parent = dest_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;

    let tmp_path = parent.join(format!(".hires_journal_{}.tmp", Uuid::new_v4().simple()));
    let write_res: AppResult<()> = (|| {
        let mut f = File::create(&tmp_path)?;
        f.write_all(&bytes)?;
        f.sync_all()?;
        Ok(())
    })();

    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }

    if let Err(err) = atomic_replace_snapshot(&tmp_path, dest_path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }

    Ok(JournalExportResult {
        path: dest_path.to_string_lossy().into_owned(),
        bytes_written: bytes.len() as u64,
        favorite_albums: bundle.favorite_albums.len() as u32,
        favorite_tracks: bundle.favorite_tracks.len() as u32,
        playlists: bundle.playlists.len() as u32,
        play_stat_entries: (bundle.album_play_stats.len() + bundle.track_play_stats.len()) as u32,
        lyric_offsets: bundle.lyric_offsets.len() as u32,
    })
}

/// Read a bounded (`<= 32 MiB`) `.hiressnap.json` file and atomically merge it into SQLite.
pub fn import_journal_snapshot_from_path(
    db: &Database,
    src_path: &Path,
) -> AppResult<JournalMergeSummary> {
    if !src_path.is_file() {
        return Err(AppError::NotFound(format!(
            "典藏快照文件不存在: {}",
            src_path.display()
        )));
    }

    let meta = fs::metadata(src_path)?;
    if meta.len() > MAX_JOURNAL_SNAPSHOT_BYTES {
        return Err(AppError::InvalidInput(format!(
            "典藏快照文件超过 32 MiB 上限 ({} bytes)",
            meta.len()
        )));
    }

    let file = File::open(src_path)?;
    let mut raw = Vec::with_capacity(meta.len().min(MAX_JOURNAL_SNAPSHOT_BYTES) as usize);
    file.take(MAX_JOURNAL_SNAPSHOT_BYTES + 1)
        .read_to_end(&mut raw)?;
    if raw.len() as u64 > MAX_JOURNAL_SNAPSHOT_BYTES {
        return Err(AppError::InvalidInput(
            "典藏快照文件超过 32 MiB 上限".to_string(),
        ));
    }

    let bundle = parse_incoming_journal_bundle(&raw)?;
    if bundle.format_version > JOURNAL_FORMAT_VERSION {
        return Err(AppError::InvalidInput(format!(
            "不支持的典藏快照版本: v{}",
            bundle.format_version
        )));
    }

    merge_journal_bundle(db, &bundle)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{DownloadTask, TaskStage};
    use tempfile::TempDir;

    fn seed_windows_library(db: &Database) {
        let now = Utc::now().timestamp();
        db.upsert_local_album(&LocalAlbum {
            id: "win-alb-kob".to_string(),
            title: "Kind of Blue".to_string(),
            artist: "Miles Davis".to_string(),
            format_badge: "FLAC 24bit/192kHz".to_string(),
            sample_rate: 192_000,
            bit_depth: 24,
            folder_path: r"D:\HiRes\Jazz\Miles Davis - Kind of Blue".to_string(),
            track_count: 2,
            total_duration_secs: 900.0,
            is_favorite: true,
            added_at: now,
            ..Default::default()
        })
        .unwrap();

        db.upsert_local_album(&LocalAlbum {
            id: "win-alb-mahler".to_string(),
            title: "Symphony No. 5".to_string(),
            artist: "Berliner Philharmoniker".to_string(),
            format_badge: "DSD64".to_string(),
            sample_rate: 2_822_400,
            bit_depth: 1,
            folder_path: r"D:\HiRes\Classical\Karajan - Mahler 5".to_string(),
            track_count: 1,
            total_duration_secs: 720.0,
            is_favorite: false,
            added_at: now,
            composer: "Gustav Mahler".to_string(),
            label: "Deutsche Grammophon".to_string(),
            ..Default::default()
        })
        .unwrap();

        db.replace_album_tracks(
            "win-alb-kob",
            &[
                LocalTrack {
                    id: "win-trk-sowhat".to_string(),
                    album_id: "win-alb-kob".to_string(),
                    disc_no: 1,
                    track_no: 1,
                    title: "So What".to_string(),
                    artist: "Miles Davis".to_string(),
                    file_path: r"D:\HiRes\Jazz\Miles Davis - Kind of Blue\01 - So What.flac"
                        .to_string(),
                    duration_secs: 562.0,
                    format: "FLAC".to_string(),
                    sample_rate: 192_000,
                    bit_depth: 24,
                    channels: 2,
                    ..Default::default()
                },
                LocalTrack {
                    id: "win-trk-freddie".to_string(),
                    album_id: "win-alb-kob".to_string(),
                    disc_no: 1,
                    track_no: 2,
                    title: "Freddie Freeloader".to_string(),
                    artist: "Miles Davis".to_string(),
                    file_path:
                        r"D:\HiRes\Jazz\Miles Davis - Kind of Blue\02 - Freddie Freeloader.flac"
                            .to_string(),
                    duration_secs: 338.0,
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
            "win-alb-mahler",
            &[LocalTrack {
                id: "win-trk-mahler1".to_string(),
                album_id: "win-alb-mahler".to_string(),
                disc_no: 1,
                track_no: 1,
                title: "I. Trauermarsch".to_string(),
                artist: "Berliner Philharmoniker".to_string(),
                file_path: r"D:\HiRes\Classical\Karajan - Mahler 5\01 - Trauermarsch.dsf"
                    .to_string(),
                duration_secs: 720.0,
                format: "DSD64".to_string(),
                sample_rate: 2_822_400,
                bit_depth: 1,
                channels: 2,
                composer: "Gustav Mahler".to_string(),
                ..Default::default()
            }],
        )
        .unwrap();
    }

    #[test]
    fn v11_cross_platform_windows_android_journal_merge_favorites_playlists_stats_and_lyric_offsets()
    {
        let db = Database::new_in_memory().unwrap();
        seed_windows_library(&db);

        // Local Desktop initial state:
        // - `win-alb-kob` already favorited; `win-trk-sowhat` already in playlist `深夜试音`
        // - `win-alb-kob` has play_count=5 (higher than Android's 2 -> must stay 5!)
        // - `win-trk-sowhat` has play_count=2 (lower than Android's 9 -> must become 9!)
        // - `win-trk-sowhat` has lyric offset +200ms @ ts=1000
        // - `win-trk-freddie` has lyric offset -500ms @ ts=2000 (newer than Android's ts=1500 -> must stay -500ms!)
        let pl = db.create_playlist("深夜试音").unwrap();
        db.add_to_playlist(&pl.id, "win-trk-sowhat").unwrap();

        db.with_transaction(|tx| {
            tx.execute(
                "INSERT INTO local_album_play_stats (album_id, play_count, last_played_at)
                 VALUES ('win-alb-kob', 5, 1700000500)",
                [],
            )?;
            tx.execute(
                "INSERT INTO local_track_play_stats (track_id, album_id, play_count, last_played_at)
                 VALUES ('win-trk-sowhat', 'win-alb-kob', 2, 1700000100)",
                [],
            )?;
            tx.execute(
                "INSERT INTO track_lyric_offsets (track_key, offset_ms, updated_at)
                 VALUES ('win-trk-sowhat', 200, 1700001000), ('win-trk-freddie', -500, 1700002000)",
                [],
            )?;
            Ok(())
        })
        .unwrap();

        // Android DAP bundle using Android path conventions + metadata fallback (renamed filename)
        let android_kob_album = JournalAlbumEntry {
            album_leaf: "Miles Davis - Kind of Blue".to_string(),
            relative_hint: "/storage/emulated/0/Music/Miles Davis - Kind of Blue".to_string(),
            title: "Kind of Blue".to_string(),
            artist: "Miles Davis".to_string(),
            ..Default::default()
        };
        let android_mahler_album = JournalAlbumEntry {
            album_leaf: "Karajan - Mahler 5".to_string(),
            relative_hint: "/storage/SD01/Music/Karajan - Mahler 5".to_string(),
            title: "Symphony No. 5".to_string(),
            artist: "Berliner Philharmoniker".to_string(),
            ..Default::default()
        };
        let android_sowhat = JournalTrackEntry {
            album_leaf: "Miles Davis - Kind of Blue".to_string(),
            file_name: "01 - So What.flac".to_string(),
            relative_hint: "Miles Davis - Kind of Blue/01 - So What.flac".to_string(),
            title: "So What".to_string(),
            artist: "Miles Davis".to_string(),
            album: "Kind of Blue".to_string(),
            disc_no: 1,
            track_no: 1,
        };
        // Different filename on Android -> exercises metadata fallback `(title, artist, album, disc_no, track_no)`
        let android_freddie_renamed = JournalTrackEntry {
            album_leaf: "Different_Folder_On_Android".to_string(),
            file_name: "Track02_Renamed.flac".to_string(),
            relative_hint: "Different_Folder_On_Android/Track02_Renamed.flac".to_string(),
            title: "Freddie Freeloader".to_string(),
            artist: "Miles Davis".to_string(),
            album: "Kind of Blue".to_string(),
            disc_no: 1,
            track_no: 2,
        };
        let android_mahler_trk = JournalTrackEntry {
            album_leaf: "Karajan - Mahler 5".to_string(),
            file_name: "01 - Trauermarsch.dsf".to_string(),
            relative_hint: "Karajan - Mahler 5/01 - Trauermarsch.dsf".to_string(),
            title: "I. Trauermarsch".to_string(),
            artist: "Berliner Philharmoniker".to_string(),
            album: "Symphony No. 5".to_string(),
            disc_no: 1,
            track_no: 1,
        };

        let bundle = CollectionJournalBundle {
            format_version: 1,
            exported_at: 1_700_005_000,
            device_name: "FiiO M15S".to_string(),
            device_id: "android-dap-01".to_string(),
            favorite_albums: vec![android_kob_album.clone(), android_mahler_album.clone()],
            favorite_tracks: vec![android_sowhat.clone(), android_freddie_renamed.clone()],
            playlists: vec![
                JournalPlaylistEntry {
                    name: "  深夜试音 ".to_string(),
                    created_at: 1_700_000_000,
                    tracks: vec![android_sowhat.clone(), android_freddie_renamed.clone()],
                },
                JournalPlaylistEntry {
                    name: "Classical Reference".to_string(),
                    created_at: 1_700_000_200,
                    tracks: vec![android_mahler_trk.clone()],
                },
            ],
            album_play_stats: vec![
                JournalAlbumPlayStat {
                    album: android_kob_album,
                    play_count: 2, // lower than local 5, older ts -> must NOT regress!
                    last_played_at: 1_700_000_100,
                },
                JournalAlbumPlayStat {
                    album: android_mahler_album,
                    play_count: 4,
                    last_played_at: 1_700_000_800,
                },
            ],
            track_play_stats: vec![
                JournalTrackPlayStat {
                    track: android_sowhat.clone(),
                    play_count: 9,
                    last_played_at: 1_700_000_900,
                },
                JournalTrackPlayStat {
                    track: android_mahler_trk.clone(),
                    play_count: 3,
                    last_played_at: 1_700_000_800,
                },
            ],
            lyric_offsets: vec![
                JournalLyricOffsetEntry {
                    track: android_sowhat,
                    offset_ms: 45_000, // clamped to +30_000; newer ts -> must apply!
                    updated_at: 1_700_003_000,
                },
                JournalLyricOffsetEntry {
                    track: android_freddie_renamed,
                    offset_ms: 1_200, // older ts (1500 < 2000) -> must NOT overwrite!
                    updated_at: 1_700_001_500,
                },
                JournalLyricOffsetEntry {
                    track: android_mahler_trk,
                    offset_ms: -750, // local missing -> must insert!
                    updated_at: 1_700_001_000,
                },
            ],
            ..Default::default()
        };

        let summary = merge_journal_bundle(&db, &bundle).unwrap();
        assert_eq!(summary.added_favorite_albums, 1); // only mahler was newly favorited
        assert_eq!(summary.added_favorite_tracks, 2); // sowhat + freddie
        assert_eq!(summary.merged_playlists, 2); // existing 深夜试音 updated + Classical Reference created
        assert_eq!(summary.merged_playlist_tracks, 2); // freddie appended + mahler1 inserted
        assert_eq!(summary.updated_album_play_stats, 1); // mahler inserted; kob unchanged
        assert_eq!(summary.updated_track_play_stats, 2); // sowhat upgraded + mahler1 inserted
        assert_eq!(summary.updated_lyric_offsets, 2); // sowhat updated + mahler1 inserted; freddie untouched

        // Verify persisted SQLite state
        assert!(db.get_local_album("win-alb-mahler").unwrap().unwrap().is_favorite);
        assert!(db.get_local_track("win-trk-sowhat").unwrap().unwrap().is_favorite);
        assert!(db.get_local_track("win-trk-freddie").unwrap().unwrap().is_favorite);

        let pl_tracks = db.get_playlist_tracks(&pl.id).unwrap();
        assert_eq!(
            pl_tracks.iter().map(|t| t.id.as_str()).collect::<Vec<_>>(),
            vec!["win-trk-sowhat", "win-trk-freddie"]
        );

        let all_pls = db.list_playlists().unwrap();
        assert_eq!(all_pls.len(), 2);
        let classical_pl = all_pls
            .iter()
            .find(|p| p.name == "Classical Reference")
            .unwrap();
        assert_eq!(db.get_playlist_tracks(&classical_pl.id).unwrap().len(), 1);

        let hist = db.get_play_history().unwrap();
        let kob_stat = hist
            .album_stats
            .iter()
            .find(|s| s.album_id == "win-alb-kob")
            .unwrap();
        assert_eq!(kob_stat.play_count, 5);
        assert_eq!(kob_stat.last_played_at, 1_700_000_500);

        let sowhat_stat = hist
            .track_stats
            .iter()
            .find(|s| s.track_id == "win-trk-sowhat")
            .unwrap();
        assert_eq!(sowhat_stat.play_count, 9);
        assert_eq!(sowhat_stat.last_played_at, 1_700_000_900);

        assert_eq!(db.get_lyric_offset("win-trk-sowhat").unwrap(), 30_000);
        assert_eq!(db.get_lyric_offset("win-trk-freddie").unwrap(), -500);
        assert_eq!(db.get_lyric_offset("win-trk-mahler1").unwrap(), -750);

        // Idempotency check: re-merging the exact same bundle produces all-zero delta!
        let summary2 = merge_journal_bundle(&db, &bundle).unwrap();
        assert_eq!(summary2.added_favorite_albums, 0);
        assert_eq!(summary2.added_favorite_tracks, 0);
        assert_eq!(summary2.merged_playlists, 0);
        assert_eq!(summary2.merged_playlist_tracks, 0);
        assert_eq!(summary2.updated_album_play_stats, 0);
        assert_eq!(summary2.updated_track_play_stats, 0);
        assert_eq!(summary2.updated_lyric_offsets, 0);
    }

    #[test]
    fn v11_journal_export_and_snapshot_strictly_excludes_secrets_pins_and_cookies() {
        let tmp = TempDir::new().unwrap();
        let db = Database::new_in_memory().unwrap();
        seed_windows_library(&db);

        // Seed sensitive secrets & tasks into SQLite — NONE of these may EVER leak into exported JSON!
        db.set_secret("pc_lan_pin", "849201").unwrap();
        db.set_secret("site_cookie", "BDUSS=SUPER_SECRET_COOKIE_TOKEN_999").unwrap();
        db.set_secret("baidu_oauth_access_token", "OAUTH_BEARER_SECRET_XYZ")
            .unwrap();
        db.upsert_task(&DownloadTask {
            id: "secret-task".to_string(),
            album_id: "site-1".to_string(),
            album_title: "Secret Download".to_string(),
            artist: "Artist".to_string(),
            cover_url: String::new(),
            format_badge: "FLAC".to_string(),
            share_url: "https://pan.baidu.com/s/1secret".to_string(),
            share_pwd: Some("p9z8".to_string()),
            unzip_password: Some("secret-unzip-pwd-42".to_string()),
            target_dir: r"C:\Users\Alice\PrivateMusic".to_string(),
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

        assert!(db.toggle_track_favorite("win-trk-sowhat").unwrap());
        let pl = db.create_playlist("Reference Demo").unwrap();
        db.add_to_playlist(&pl.id, "win-trk-sowhat").unwrap();
        db.record_album_play("win-alb-kob").unwrap();
        db.record_track_play("win-trk-sowhat", "win-alb-kob").unwrap();
        db.set_lyric_offset("win-trk-sowhat", 650).unwrap();

        let snap_path = tmp.path().join("export.hiressnap.json");
        let export_res = export_journal_snapshot_to_path(&db, &snap_path).unwrap();
        assert!(snap_path.is_file());
        assert!(export_res.bytes_written > 0);
        assert_eq!(export_res.favorite_albums, 1);
        assert_eq!(export_res.favorite_tracks, 1);
        assert_eq!(export_res.playlists, 1);
        assert_eq!(export_res.play_stat_entries, 2);
        assert_eq!(export_res.lyric_offsets, 1);

        // Verify zero leftover `.tmp` files
        let leftovers: Vec<_> = fs::read_dir(tmp.path())
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty());

        // STRICT ZERO-SECRET ASSERTION on serialized snapshot JSON
        let raw_json = fs::read_to_string(&snap_path).unwrap();
        for forbidden in [
            "849201",
            "BDUSS",
            "SUPER_SECRET_COOKIE_TOKEN_999",
            "OAUTH_BEARER_SECRET_XYZ",
            "p9z8",
            "secret-unzip-pwd-42",
            "kv_secrets",
            "PrivateMusic",
            r"D:\HiRes",
        ] {
            assert!(
                !raw_json.contains(forbidden),
                "Exported journal snapshot leaked forbidden string: {forbidden}"
            );
        }

        // Import snapshot into a second machine's DB with completely different drive/root path
        let db2 = Database::new_in_memory().unwrap();
        let now = Utc::now().timestamp();
        db2.upsert_local_album(&LocalAlbum {
            id: "mac-alb-kob".to_string(),
            title: "Kind of Blue".to_string(),
            artist: "Miles Davis".to_string(),
            format_badge: "FLAC".to_string(),
            sample_rate: 192_000,
            bit_depth: 24,
            folder_path: "/Volumes/MusicSSD/Miles Davis - Kind of Blue".to_string(),
            track_count: 1,
            total_duration_secs: 562.0,
            is_favorite: false,
            added_at: now,
            ..Default::default()
        })
        .unwrap();
        db2.replace_album_tracks(
            "mac-alb-kob",
            &[LocalTrack {
                id: "mac-trk-sowhat".to_string(),
                album_id: "mac-alb-kob".to_string(),
                disc_no: 1,
                track_no: 1,
                title: "So What".to_string(),
                artist: "Miles Davis".to_string(),
                file_path: "/Volumes/MusicSSD/Miles Davis - Kind of Blue/01 - So What.flac"
                    .to_string(),
                duration_secs: 562.0,
                format: "FLAC".to_string(),
                sample_rate: 192_000,
                bit_depth: 24,
                channels: 2,
                ..Default::default()
            }],
        )
        .unwrap();

        let imported = import_journal_snapshot_from_path(&db2, &snap_path).unwrap();
        assert_eq!(imported.added_favorite_albums, 1);
        assert_eq!(imported.added_favorite_tracks, 1);
        assert_eq!(imported.merged_playlists, 1);
        assert_eq!(imported.merged_playlist_tracks, 1);
        assert_eq!(imported.updated_album_play_stats, 1);
        assert_eq!(imported.updated_track_play_stats, 1);
        assert_eq!(imported.updated_lyric_offsets, 1);

        assert!(db2.get_local_album("mac-alb-kob").unwrap().unwrap().is_favorite);
        assert!(db2.get_local_track("mac-trk-sowhat").unwrap().unwrap().is_favorite);
        assert_eq!(db2.get_lyric_offset("mac-trk-sowhat").unwrap(), 650);

        // Missing file & unsupported future format version errors
        assert!(matches!(
            import_journal_snapshot_from_path(&db2, &tmp.path().join("missing.json")),
            Err(AppError::NotFound(_))
        ));
        let future_path = tmp.path().join("future.hiressnap.json");
        fs::write(&future_path, r#"{"formatVersion":99,"exportedAt":1}"#).unwrap();
        assert!(matches!(
            import_journal_snapshot_from_path(&db2, &future_path),
            Err(AppError::InvalidInput(_))
        ));
    }

    #[test]
    fn v12_android_bundle_envelope_folder_leaf_dr_merge_and_dual_leaf_export() {
        let tmp = TempDir::new().unwrap();
        let db = Database::new_in_memory().unwrap();
        seed_windows_library(&db);

        // 1. Verify parser rejects empty, malformed, non-object, and invalid envelope shapes cleanly
        assert!(matches!(
            parse_incoming_journal_bundle(b""),
            Err(AppError::Parse(_))
        ));
        assert!(matches!(
            parse_incoming_journal_bundle(b"   \r\n\t "),
            Err(AppError::Parse(_))
        ));
        assert!(matches!(
            parse_incoming_journal_bundle(b"{not-json"),
            Err(AppError::Parse(_))
        ));
        assert!(matches!(
            parse_incoming_journal_bundle(b"[1, 2, 3]"),
            Err(AppError::Parse(_))
        ));
        assert!(matches!(
            parse_incoming_journal_bundle(b"{\"bundle\": \"bad\"}"),
            Err(AppError::Parse(_))
        ));
        assert!(matches!(
            parse_incoming_journal_bundle(b"{\"journal\": null}"),
            Err(AppError::Parse(_))
        ));

        // 2. Real Android v11.0 JSON fixture:
        //    - Wrapped in `{"bundle": {...}}` envelope
        //    - Uses `"folderLeaf"` ONLY (NO `"albumLeaf"`, NO `"relativeHint"`)
        //    - Omits optional arrays (`playlists`, `trackPlayStats`, `lyricOffsets`, `deviceId`)
        //    - Uses different title/artist on `albumDrScores` to PROVE Tier-1 `folderLeaf` match!
        //    - Includes `officialDr: 14` in `albumDrScores` AND `officialDr: 13` on `favoriteAlbums`
        let android_v11_fixture = r#"{
            "bundle": {
                "formatVersion": 1,
                "exportedAt": 1735000000,
                "deviceName": "FiiO M15S",
                "favoriteAlbums": [
                    {
                        "folderLeaf": "Karajan - Mahler 5",
                        "title": "Different Title On DAP",
                        "artist": "Different Artist"
                    },
                    {
                        "folderLeaf": "Miles Davis - Kind of Blue",
                        "title": "Kind of Blue",
                        "artist": "Miles Davis",
                        "officialDr": 13
                    }
                ],
                "albumPlayStats": [
                    {
                        "album": {
                            "folderLeaf": "Karajan - Mahler 5",
                            "title": "Mahler 5",
                            "artist": "BPO"
                        },
                        "playCount": 6,
                        "lastPlayedAt": 1735000100
                    }
                ],
                "albumDrScores": [
                    {
                        "album": {
                            "folderLeaf": "Karajan - Mahler 5",
                            "title": "Android Local Tag Title",
                            "artist": "Android Local Tag Artist"
                        },
                        "officialDr": 14
                    }
                ]
            }
        }"#;

        // Also test BOM + `"journal"` envelope and bare JSON parsing
        let mut bom_bytes = vec![0xEF, 0xBB, 0xBF];
        bom_bytes.extend_from_slice(android_v11_fixture.as_bytes());
        let parsed = parse_incoming_journal_bundle(&bom_bytes).unwrap();
        assert_eq!(parsed.device_name, "FiiO M15S");
        assert_eq!(parsed.favorite_albums.len(), 2);
        assert_eq!(parsed.favorite_albums[0].album_leaf, "");
        assert_eq!(parsed.favorite_albums[0].folder_leaf, "Karajan - Mahler 5");
        assert_eq!(
            parsed.favorite_albums[0].effective_leaf(),
            "Karajan - Mahler 5"
        );
        assert_eq!(parsed.album_dr_scores.len(), 1);
        assert_eq!(parsed.album_dr_scores[0].official_dr, 14);

        let journal_wrapped =
            parse_incoming_journal_bundle(br#"{"journal":{"formatVersion":1,"deviceName":"PC"}}"#)
                .unwrap();
        assert_eq!(journal_wrapped.device_name, "PC");

        let bare_parsed =
            parse_incoming_journal_bundle(br#"{"formatVersion":1,"deviceName":"Bare"}"#).unwrap();
        assert_eq!(bare_parsed.device_name, "Bare");

        // 3. Merge Android fixture into Desktop SQLite and verify Tier-1 `folderLeaf` match + DR persistence
        let summary = merge_journal_bundle(&db, &parsed).unwrap();
        assert_eq!(summary.added_favorite_albums, 1); // mahler newly favorited; kob already fav
        assert_eq!(summary.updated_album_play_stats, 1); // mahler play stats merged via folderLeaf
        assert_eq!(summary.updated_album_dr_scores, 2); // mahler=14 (albumDrScores) + kob=13 (favoriteAlbums)

        let mahler = db.get_local_album("win-alb-mahler").unwrap().unwrap();
        assert!(mahler.is_favorite);
        assert_eq!(mahler.official_dr, 14);

        let kob = db.get_local_album("win-alb-kob").unwrap().unwrap();
        assert_eq!(kob.official_dr, 13);

        // Idempotent re-merge must produce zero DR/favorite/stat updates and preserve existing DR
        let summary2 = merge_journal_bundle(&db, &parsed).unwrap();
        assert_eq!(summary2.added_favorite_albums, 0);
        assert_eq!(summary2.updated_album_play_stats, 0);
        assert_eq!(summary2.updated_album_dr_scores, 0);

        // 4. Verify `import_journal_snapshot_from_path` accepts wrapped Android `{"bundle": ...}` file
        let db_import = Database::new_in_memory().unwrap();
        seed_windows_library(&db_import);
        let android_snap = tmp.path().join("android_wrapped.hiressnap.json");
        fs::write(&android_snap, android_v11_fixture).unwrap();
        let imported = import_journal_snapshot_from_path(&db_import, &android_snap).unwrap();
        assert_eq!(imported.updated_album_dr_scores, 2);
        assert_eq!(
            db_import
                .get_local_album("win-alb-mahler")
                .unwrap()
                .unwrap()
                .official_dr,
            14
        );

        // 5. Verify Desktop export emits BOTH `albumLeaf` and `folderLeaf` + `albumDrScores`
        //    (including unfavorited & unplayed albums with measured DR!) with ZERO secrets!
        let db_exp = Database::new_in_memory().unwrap();
        seed_windows_library(&db_exp);
        db_exp.set_secret("pc_lan_pin", "739104").unwrap();
        db_exp
            .set_secret("site_cookie", "BDUSS=TOP_SECRET_V12_COOKIE")
            .unwrap();
        assert!(db_exp.set_album_official_dr("win-alb-mahler", 14).unwrap());
        assert!(db_exp.set_album_official_dr("win-alb-kob", 12).unwrap());

        let exported = export_journal_bundle(&db_exp, "HiResDesk-PC", "pc-v12").unwrap();
        assert_eq!(exported.favorite_albums.len(), 1);
        assert_eq!(
            exported.favorite_albums[0].album_leaf,
            "Miles Davis - Kind of Blue"
        );
        assert_eq!(
            exported.favorite_albums[0].folder_leaf,
            "Miles Davis - Kind of Blue"
        );
        assert_eq!(exported.favorite_albums[0].official_dr, Some(12));

        // Both measured albums exported in `album_dr_scores`, including unfavorited/unplayed mahler!
        assert_eq!(exported.album_dr_scores.len(), 2);
        let mahler_dr = exported
            .album_dr_scores
            .iter()
            .find(|e| e.album.folder_leaf == "Karajan - Mahler 5")
            .expect("unfavorited measured album must appear in album_dr_scores");
        assert_eq!(mahler_dr.album.album_leaf, "Karajan - Mahler 5");
        assert_eq!(mahler_dr.album.folder_leaf, "Karajan - Mahler 5");
        assert_eq!(mahler_dr.official_dr, 14);
        assert_eq!(mahler_dr.album.official_dr, Some(14));

        let exported_json = serde_json::to_string(&exported).unwrap();
        let exported_val: serde_json::Value = serde_json::from_str(&exported_json).unwrap();
        assert_eq!(
            exported_val["favoriteAlbums"][0]["albumLeaf"],
            "Miles Davis - Kind of Blue"
        );
        assert_eq!(
            exported_val["favoriteAlbums"][0]["folderLeaf"],
            "Miles Davis - Kind of Blue"
        );
        assert_eq!(exported_val["favoriteAlbums"][0]["officialDr"], 12);
        assert_eq!(exported_val["albumDrScores"].as_array().unwrap().len(), 2);

        for forbidden in [
            "739104",
            "BDUSS",
            "TOP_SECRET_V12_COOKIE",
            "kv_secrets",
            r"D:\HiRes",
        ] {
            assert!(
                !exported_json.contains(forbidden),
                "Exported v12 journal leaked forbidden string: {forbidden}"
            );
        }
    }

    #[test]
    fn v13_journal_sync_roundtrips_track_bookmarks_and_android_album_drs() {
        let db = Database::new_in_memory().unwrap();
        seed_windows_library(&db);

        // Seed secrets to guarantee exported journal JSON never leaks them
        db.set_secret("pc_lan_pin", "518293").unwrap();
        db.set_secret("site_cookie", "BDUSS=SECRET_V13_COOKIE_TOKEN")
            .unwrap();

        // Real Android v12 JSON payload wrapped in `"bundle"` containing `"albumDrs"` and `"trackBookmarks"`
        let android_v12_payload = r#"{
            "bundle": {
                "formatVersion": 1,
                "exportedAt": 1735500000,
                "deviceName": "FiiO M15S Android v12",
                "albumDrs": [
                    {
                        "folderLeaf": "Karajan - Mahler 5",
                        "title": "Symphony No. 5",
                        "artist": "Berliner Philharmoniker",
                        "officialDr": 14
                    }
                ],
                "trackBookmarks": [
                    {
                        "track": {
                            "albumLeaf": "Karajan - Mahler 5",
                            "fileName": "01 - Trauermarsch.dsf",
                            "title": "I. Trauermarsch",
                            "artist": "Berliner Philharmoniker",
                            "album": "Symphony No. 5",
                            "discNo": 1,
                            "trackNo": 1
                        },
                        "positionSecs": 134.5,
                        "label": "华彩乐段",
                        "updatedAt": 1735500100
                    }
                ]
            }
        }"#;

        let parsed = parse_incoming_journal_bundle(android_v12_payload.as_bytes()).unwrap();
        assert_eq!(parsed.album_drs.len(), 1);
        assert_eq!(parsed.album_drs[0].folder_leaf, "Karajan - Mahler 5");
        assert_eq!(parsed.album_drs[0].official_dr, Some(14));
        assert_eq!(parsed.track_bookmarks.len(), 1);
        assert!((parsed.track_bookmarks[0].position_secs - 134.5).abs() < 1e-9);
        assert_eq!(parsed.track_bookmarks[0].label, "华彩乐段");

        // Merge updates BOTH `local_albums.official_dr` and `track_bookmarks`
        let summary = merge_journal_bundle(&db, &parsed).unwrap();
        assert_eq!(summary.updated_album_dr_scores, 1);
        assert_eq!(summary.merged_track_bookmarks, 1);

        let mahler = db.get_local_album("win-alb-mahler").unwrap().unwrap();
        assert_eq!(mahler.official_dr, 14);

        let bookmarks = db.list_track_bookmarks("win-trk-mahler1").unwrap();
        assert_eq!(bookmarks.len(), 1);
        assert!((bookmarks[0].position_secs - 134.5).abs() < 1e-9);
        assert_eq!(bookmarks[0].label, "华彩乐段");
        assert_eq!(bookmarks[0].updated_at, 1_735_500_100);

        // Idempotent re-merge produces zero changes
        let summary_repeat = merge_journal_bundle(&db, &parsed).unwrap();
        assert_eq!(summary_repeat.updated_album_dr_scores, 0);
        assert_eq!(summary_repeat.merged_track_bookmarks, 0);

        // Stale update within 0.15s bucket is ignored; newer label update within 0.15s bucket applies
        let mut stale_bundle = parsed.clone();
        stale_bundle.track_bookmarks[0].position_secs = 134.60;
        stale_bundle.track_bookmarks[0].label = "过期标注".to_string();
        stale_bundle.track_bookmarks[0].updated_at = 1_735_500_050;
        assert_eq!(
            merge_journal_bundle(&db, &stale_bundle)
                .unwrap()
                .merged_track_bookmarks,
            0
        );

        let mut newer_bundle = parsed.clone();
        newer_bundle.track_bookmarks[0].position_secs = 134.60;
        newer_bundle.track_bookmarks[0].label = "华彩乐段".to_string();
        newer_bundle.track_bookmarks[0].updated_at = 1_735_500_200;
        // Same label does not count as a change
        assert_eq!(
            merge_journal_bundle(&db, &newer_bundle)
                .unwrap()
                .merged_track_bookmarks,
            0
        );

        newer_bundle.track_bookmarks[0].label = "华彩乐段·铜管齐奏".to_string();
        newer_bundle.track_bookmarks[0].updated_at = 1_735_500_300;
        assert_eq!(
            merge_journal_bundle(&db, &newer_bundle)
                .unwrap()
                .merged_track_bookmarks,
            1
        );
        let updated_bks = db.list_track_bookmarks("win-trk-mahler1").unwrap();
        assert_eq!(updated_bks.len(), 1);
        assert_eq!(updated_bks[0].label, "华彩乐段·铜管齐奏");
        assert_eq!(updated_bks[0].updated_at, 1_735_500_300);

        // Re-export emits BOTH `albumDrScores` & `albumDrs` AND `trackBookmarks` with zero secrets
        let exported = export_journal_bundle(&db, "HiResDesk-PC", "pc-v13").unwrap();
        assert_eq!(exported.album_dr_scores.len(), 1);
        assert_eq!(exported.album_drs.len(), 1);
        assert_eq!(exported.album_drs[0].album_leaf, "Karajan - Mahler 5");
        assert_eq!(exported.album_drs[0].folder_leaf, "Karajan - Mahler 5");
        assert_eq!(exported.album_drs[0].official_dr, Some(14));
        assert_eq!(exported.track_bookmarks.len(), 1);
        assert!((exported.track_bookmarks[0].position_secs - 134.5).abs() < 1e-9);
        assert_eq!(exported.track_bookmarks[0].label, "华彩乐段·铜管齐奏");
        assert_eq!(exported.track_bookmarks[0].updated_at, 1_735_500_300);

        let exported_json = serde_json::to_string(&exported).unwrap();
        let exported_val: serde_json::Value = serde_json::from_str(&exported_json).unwrap();
        assert_eq!(exported_val["albumDrScores"].as_array().unwrap().len(), 1);
        assert_eq!(exported_val["albumDrs"].as_array().unwrap().len(), 1);
        assert_eq!(
            exported_val["albumDrs"][0]["albumLeaf"],
            "Karajan - Mahler 5"
        );
        assert_eq!(
            exported_val["albumDrs"][0]["folderLeaf"],
            "Karajan - Mahler 5"
        );
        assert_eq!(exported_val["albumDrs"][0]["officialDr"], 14);
        assert_eq!(exported_val["trackBookmarks"].as_array().unwrap().len(), 1);
        assert_eq!(exported_val["trackBookmarks"][0]["positionSecs"], 134.5);
        assert_eq!(
            exported_val["trackBookmarks"][0]["label"],
            "华彩乐段·铜管齐奏"
        );
        assert_eq!(
            exported_val["trackBookmarks"][0]["updatedAt"],
            1_735_500_300
        );

        for forbidden in [
            "518293",
            "BDUSS",
            "SECRET_V13_COOKIE_TOKEN",
            "kv_secrets",
            r"D:\HiRes",
        ] {
            assert!(
                !exported_json.contains(forbidden),
                "Exported v13 journal leaked forbidden string: {forbidden}"
            );
        }

        // Full roundtrip into a second clean DB verifies zero double-counting across albumDrScores + albumDrs
        let db2 = Database::new_in_memory().unwrap();
        seed_windows_library(&db2);
        let reparsed = parse_incoming_journal_bundle(exported_json.as_bytes()).unwrap();
        let rt_summary = merge_journal_bundle(&db2, &reparsed).unwrap();
        assert_eq!(rt_summary.updated_album_dr_scores, 1);
        assert_eq!(rt_summary.merged_track_bookmarks, 1);
        assert_eq!(
            db2.get_local_album("win-alb-mahler")
                .unwrap()
                .unwrap()
                .official_dr,
            14
        );
        let rt_bks = db2.list_track_bookmarks("win-trk-mahler1").unwrap();
        assert_eq!(rt_bks.len(), 1);
        assert_eq!(rt_bks[0].label, "华彩乐段·铜管齐奏");
    }
}
