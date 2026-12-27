//! Cross-Platform Listening Journal Bidirectional Merge (`POST /api/journal/sync` + `.hiressnap.json`).
//!
//! Security & Idempotency Guarantees:
//! - Strictly ZERO secrets: NEVER touches `kv_secrets`, BDUSS, cookies, archive passwords, or PINs.
//! - Path-independent cross-platform matching between Windows (`D:\Music\...`) and Android TF cards
//!   (`/storage/.../Music/...`) via `(album_leaf/file_name)` and normalized `(title, artist, album, track_no)`.
//! - Single atomic SQLite transaction with idempotent merge semantics:
//!   - Favorites: set union (`1` wins, never destroys local favorites).
//!   - Playlists: ordered set union (creates missing playlists, appends missing tracks in order).
//!   - Track & Album Play Stats: `MAX(play_count)`, `MAX(skip_count)`, `MAX(last_played_at)`,
//!     `MAX(total_listened_secs)` (re-merging the same bundle twice is 100% idempotent).
//!   - Lyric Offsets: latest `updated_at` timestamp wins.

use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use chrono::Utc;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::audio::scanner::extract_physical_path_from_uri_or_path;
use crate::db::{Database, JournalMergeOps};
use crate::error::{AppError, AppResult};
use crate::models::{AlbumPlayStat, LocalAlbum, LocalTrack, TrackPlayStat};

pub const JOURNAL_FORMAT_VERSION: u32 = 1;
pub const LIBRARY_JOURNAL_SYNCED_EVENT: &str = "library:journal-synced";
const MAX_JOURNAL_SNAPSHOT_BYTES: u64 = 32 * 1024 * 1024;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JournalTrackRef {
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
    pub track_no: u32,
    #[serde(default = "default_disc_one")]
    pub disc_no: u32,
}

const fn default_disc_one() -> u32 {
    1
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JournalAlbumRef {
    #[serde(
        rename = "albumLeaf",
        alias = "folderLeaf",
        alias = "folder_leaf",
        alias = "album_leaf",
        default
    )]
    pub folder_leaf: String,
    #[serde(default)]
    pub relative_hint: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub artist: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub official_dr: Option<u8>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JournalPlaylistEntry {
    pub name: String,
    #[serde(default)]
    pub created_at: i64,
    #[serde(default)]
    pub tracks: Vec<JournalTrackRef>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JournalTrackStatEntry {
    pub track: JournalTrackRef,
    #[serde(default)]
    pub play_count: u32,
    #[serde(default)]
    pub skip_count: u32,
    #[serde(default)]
    pub last_played_at: i64,
    #[serde(default)]
    pub total_listened_secs: f64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JournalAlbumStatEntry {
    pub album: JournalAlbumRef,
    #[serde(default)]
    pub play_count: u32,
    #[serde(default)]
    pub last_played_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub official_dr: Option<u8>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JournalLyricOffsetEntry {
    pub track: JournalTrackRef,
    #[serde(default)]
    pub offset_ms: i64,
    #[serde(default)]
    pub updated_at: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JournalTrackBookmarkEntry {
    pub track: JournalTrackRef,
    #[serde(default)]
    pub position_secs: f64,
    #[serde(default, alias = "position_ms", skip_serializing_if = "Option::is_none")]
    pub position_ms: Option<u64>,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub created_at: i64,
    #[serde(default)]
    pub updated_at: i64,
}

/// Zero-secret cross-platform listening journal snapshot exchanged over `POST /api/journal/sync`
/// or saved offline as `.hiressnap.json`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListeningJournalBundle {
    pub format_version: u32,
    pub exported_at: i64,
    #[serde(default)]
    pub device_name: String,
    #[serde(default)]
    pub device_id: String,
    #[serde(default)]
    pub favorite_tracks: Vec<JournalTrackRef>,
    #[serde(default)]
    pub favorite_albums: Vec<JournalAlbumRef>,
    #[serde(default)]
    pub playlists: Vec<JournalPlaylistEntry>,
    #[serde(default)]
    pub track_play_stats: Vec<JournalTrackStatEntry>,
    #[serde(default)]
    pub album_play_stats: Vec<JournalAlbumStatEntry>,
    #[serde(default)]
    pub lyric_offsets: Vec<JournalLyricOffsetEntry>,
    #[serde(default)]
    pub album_drs: Vec<JournalAlbumRef>,
    #[serde(default, alias = "bookmarks")]
    pub track_bookmarks: Vec<JournalTrackBookmarkEntry>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JournalMergeSummary {
    pub merged_favorites: usize,
    pub merged_favorite_tracks: usize,
    pub merged_favorite_albums: usize,
    pub merged_playlists: usize,
    pub merged_playlist_tracks: usize,
    pub merged_play_stats: usize,
    pub merged_album_stats: usize,
    pub merged_lyric_offsets: usize,
    #[serde(default)]
    pub merged_album_drs: usize,
    #[serde(default)]
    pub merged_bookmarks: usize,
    pub unmatched_count: usize,
}

fn norm_token(raw: &str) -> String {
    raw.trim()
        .chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

fn path_leaf_and_parent(raw_path: &str) -> (String, String) {
    let phys = extract_physical_path_from_uri_or_path(raw_path);
    let fname = phys
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .trim()
        .to_string();
    let parent_leaf = phys
        .parent()
        .and_then(|p| p.file_name())
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .trim()
        .to_string();
    (parent_leaf, fname)
}

fn album_to_ref(alb: &LocalAlbum, official_dr: Option<u8>) -> JournalAlbumRef {
    let folder_leaf = Path::new(&alb.folder_path)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(&alb.title)
        .trim()
        .to_string();
    JournalAlbumRef {
        folder_leaf: folder_leaf.clone(),
        relative_hint: folder_leaf,
        title: alb.title.clone(),
        artist: alb.artist.clone(),
        official_dr: official_dr.filter(|&d| d > 0),
    }
}

fn track_to_ref(tr: &LocalTrack, album_title: &str) -> JournalTrackRef {
    let (album_leaf, file_name) = path_leaf_and_parent(&tr.file_path);
    let relative_hint = if !album_leaf.is_empty() && !file_name.is_empty() {
        format!("{album_leaf}/{file_name}")
    } else {
        file_name.clone()
    };
    JournalTrackRef {
        album_leaf,
        file_name,
        relative_hint,
        title: tr.title.clone(),
        artist: tr.artist.clone(),
        album: album_title.to_string(),
        track_no: tr.track_no,
        disc_no: tr.disc_no.max(1),
    }
}

/// Export a zero-secret [`ListeningJournalBundle`] from local SQLite.
pub fn export_listening_journal(
    db: &Database,
    device_name: &str,
) -> AppResult<ListeningJournalBundle> {
    let albums = db.list_local_albums(None, None, false)?;
    let dr_by_album = db.list_album_official_drs().unwrap_or_default();
    let mut album_by_id: HashMap<String, LocalAlbum> = HashMap::with_capacity(albums.len());
    let mut track_by_id: HashMap<String, LocalTrack> = HashMap::new();
    let mut track_by_file_lower: HashMap<String, LocalTrack> = HashMap::new();
    let mut track_by_key_lower: HashMap<String, LocalTrack> = HashMap::new();

    for alb in albums {
        if let Ok(tracks) = db.get_album_tracks(&alb.id) {
            for tr in tracks {
                let norm_file = tr.file_path.replace('\\', "/").to_ascii_lowercase();
                track_by_key_lower
                    .entry(tr.id.to_ascii_lowercase())
                    .or_insert_with(|| tr.clone());
                track_by_file_lower
                    .entry(norm_file)
                    .or_insert_with(|| tr.clone());
                track_by_id.insert(tr.id.clone(), tr);
            }
        }
        album_by_id.insert(alb.id.clone(), alb);
    }

    let favorite_albums: Vec<JournalAlbumRef> = album_by_id
        .values()
        .filter(|a| a.is_favorite)
        .map(|a| album_to_ref(a, dr_by_album.get(&a.id).copied()))
        .collect();

    let album_drs: Vec<JournalAlbumRef> = album_by_id
        .values()
        .filter_map(|a| {
            let dr = dr_by_album.get(&a.id).copied().filter(|&d| d > 0)?;
            Some(album_to_ref(a, Some(dr)))
        })
        .collect();

    let favorite_tracks: Vec<JournalTrackRef> = db
        .list_favorite_tracks()?
        .iter()
        .map(|tr| {
            let alb_t = album_by_id
                .get(&tr.album_id)
                .map(|a| a.title.as_str())
                .unwrap_or("");
            track_to_ref(tr, alb_t)
        })
        .collect();

    let mut playlists = Vec::new();
    for pl in db.list_playlists()? {
        let tracks = db.get_playlist_tracks(&pl.id).unwrap_or_default();
        let refs = tracks
            .iter()
            .map(|tr| {
                let alb_t = album_by_id
                    .get(&tr.album_id)
                    .map(|a| a.title.as_str())
                    .unwrap_or("");
                track_to_ref(tr, alb_t)
            })
            .collect();
        playlists.push(JournalPlaylistEntry {
            name: pl.name,
            created_at: pl.created_at,
            tracks: refs,
        });
    }

    let track_play_stats: Vec<JournalTrackStatEntry> = db
        .export_all_track_play_stats()
        .unwrap_or_default()
        .into_iter()
        .map(|st| {
            let tref = track_by_key_lower
                .get(&st.track_key.to_ascii_lowercase())
                .or_else(|| {
                    track_by_file_lower.get(&st.file_path.replace('\\', "/").to_ascii_lowercase())
                })
                .map(|tr| {
                    let alb_t = album_by_id
                        .get(&tr.album_id)
                        .map(|a| a.title.as_str())
                        .unwrap_or(&st.album_title);
                    track_to_ref(tr, alb_t)
                })
                .unwrap_or_else(|| {
                    let (album_leaf, file_name) = path_leaf_and_parent(&st.file_path);
                    JournalTrackRef {
                        album_leaf,
                        file_name,
                        relative_hint: String::new(),
                        title: st.title.clone(),
                        artist: st.artist.clone(),
                        album: st.album_title.clone(),
                        track_no: 0,
                        disc_no: 1,
                    }
                });
            JournalTrackStatEntry {
                track: tref,
                play_count: st.play_count,
                skip_count: st.skip_count,
                last_played_at: st.last_played_at,
                total_listened_secs: st.total_listened_secs,
            }
        })
        .collect();

    let album_play_stats: Vec<JournalAlbumStatEntry> = db
        .list_album_play_stats()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|st| {
            let alb = album_by_id.get(&st.album_id)?;
            let dr = dr_by_album.get(&alb.id).copied().filter(|&d| d > 0);
            Some(JournalAlbumStatEntry {
                album: album_to_ref(alb, dr),
                play_count: st.play_count,
                last_played_at: st.last_played_at,
                official_dr: dr,
            })
        })
        .collect();

    let lyric_offsets: Vec<JournalLyricOffsetEntry> = db
        .export_all_track_lyric_offsets()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|(key, offset_ms, updated_at)| {
            if offset_ms == 0 {
                return None;
            }
            let tr = track_by_id
                .get(&key)
                .or_else(|| track_by_key_lower.get(&key.to_ascii_lowercase()))
                .or_else(|| track_by_file_lower.get(&key.replace('\\', "/").to_ascii_lowercase()))?;
            let alb_t = album_by_id
                .get(&tr.album_id)
                .map(|a| a.title.as_str())
                .unwrap_or("");
            Some(JournalLyricOffsetEntry {
                track: track_to_ref(tr, alb_t),
                offset_ms,
                updated_at,
            })
        })
        .collect();

    let track_bookmarks: Vec<JournalTrackBookmarkEntry> = db
        .list_all_track_bookmarks()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|bm| {
            let tr = track_by_id
                .get(&bm.track_id)
                .or_else(|| track_by_key_lower.get(&bm.track_id.to_ascii_lowercase()))?;
            let alb_t = album_by_id
                .get(&tr.album_id)
                .map(|a| a.title.as_str())
                .unwrap_or("");
            Some(JournalTrackBookmarkEntry {
                track: track_to_ref(tr, alb_t),
                position_secs: bm.position_secs,
                position_ms: Some((bm.position_secs * 1000.0).round().max(0.0) as u64),
                label: bm.label,
                created_at: bm.created_at,
                updated_at: bm.updated_at,
            })
        })
        .collect();

    Ok(ListeningJournalBundle {
        format_version: JOURNAL_FORMAT_VERSION,
        exported_at: Utc::now().timestamp(),
        device_name: device_name.trim().to_string(),
        device_id: String::new(),
        favorite_tracks,
        favorite_albums,
        playlists,
        track_play_stats,
        album_play_stats,
        lyric_offsets,
        album_drs,
        track_bookmarks,
    })
}

struct LocalJournalMatcher {
    album_by_leaf: HashMap<String, String>,
    album_by_meta: HashMap<(String, String), String>,
    album_titles: HashMap<String, String>,
    track_by_leaf_file: HashMap<(String, String), LocalTrack>,
    track_by_full_meta: HashMap<(String, String, String, u32), LocalTrack>,
    track_by_taa: HashMap<(String, String, String), LocalTrack>,
    track_by_ta: HashMap<(String, String), LocalTrack>,
}

impl LocalJournalMatcher {
    fn build(db: &Database) -> AppResult<Self> {
        let albums = db.list_local_albums(None, None, false)?;
        let mut album_by_leaf = HashMap::with_capacity(albums.len());
        let mut album_by_meta = HashMap::with_capacity(albums.len());
        let mut album_titles = HashMap::with_capacity(albums.len());
        let mut track_by_leaf_file = HashMap::new();
        let mut track_by_full_meta = HashMap::new();
        let mut track_by_taa = HashMap::new();
        let mut track_by_ta = HashMap::new();

        for alb in albums {
            album_titles.insert(alb.id.clone(), alb.title.clone());
            let aref = album_to_ref(&alb, None);
            let leaf_k = aref.folder_leaf.to_ascii_lowercase();
            if !leaf_k.is_empty() {
                album_by_leaf.entry(leaf_k).or_insert_with(|| alb.id.clone());
            }
            let tn = norm_token(&alb.title);
            let an = norm_token(&alb.artist);
            if !tn.is_empty() {
                album_by_meta
                    .entry((tn, an))
                    .or_insert_with(|| alb.id.clone());
            }

            if let Ok(tracks) = db.get_album_tracks(&alb.id) {
                for tr in tracks {
                    let (p_leaf, fname) = path_leaf_and_parent(&tr.file_path);
                    if !p_leaf.is_empty() && !fname.is_empty() {
                        track_by_leaf_file
                            .entry((p_leaf.to_ascii_lowercase(), fname.to_ascii_lowercase()))
                            .or_insert_with(|| tr.clone());
                    }
                    let t_norm = norm_token(&tr.title);
                    let a_norm = norm_token(&tr.artist);
                    let al_norm = norm_token(&alb.title);
                    if !t_norm.is_empty() {
                        track_by_full_meta
                            .entry((t_norm.clone(), a_norm.clone(), al_norm.clone(), tr.track_no))
                            .or_insert_with(|| tr.clone());
                        track_by_taa
                            .entry((t_norm.clone(), a_norm.clone(), al_norm))
                            .or_insert_with(|| tr.clone());
                        track_by_ta
                            .entry((t_norm, a_norm))
                            .or_insert_with(|| tr);
                    }
                }
            }
        }

        Ok(Self {
            album_by_leaf,
            album_by_meta,
            album_titles,
            track_by_leaf_file,
            track_by_full_meta,
            track_by_taa,
            track_by_ta,
        })
    }

    fn resolve_album_id(&self, r: &JournalAlbumRef) -> Option<String> {
        let leaf_k = r.folder_leaf.trim().to_ascii_lowercase();
        if !leaf_k.is_empty() {
            if let Some(id) = self.album_by_leaf.get(&leaf_k) {
                return Some(id.clone());
            }
        }
        let tn = norm_token(&r.title);
        if !tn.is_empty() {
            let an = norm_token(&r.artist);
            if let Some(id) = self.album_by_meta.get(&(tn, an)) {
                return Some(id.clone());
            }
        }
        None
    }

    fn resolve_track(&self, r: &JournalTrackRef) -> Option<&LocalTrack> {
        let leaf = r.album_leaf.trim().to_ascii_lowercase();
        let fname = r.file_name.trim().to_ascii_lowercase();
        if !leaf.is_empty() && !fname.is_empty() {
            if let Some(tr) = self.track_by_leaf_file.get(&(leaf, fname)) {
                return Some(tr);
            }
        }
        let tn = norm_token(&r.title);
        if !tn.is_empty() {
            let an = norm_token(&r.artist);
            let aln = norm_token(&r.album);
            if r.track_no > 0 {
                if let Some(tr) = self
                    .track_by_full_meta
                    .get(&(tn.clone(), an.clone(), aln.clone(), r.track_no))
                {
                    return Some(tr);
                }
            }
            if !aln.is_empty() {
                if let Some(tr) = self
                    .track_by_taa
                    .get(&(tn.clone(), an.clone(), aln))
                {
                    return Some(tr);
                }
            }
            if let Some(tr) = self.track_by_ta.get(&(tn, an)) {
                return Some(tr);
            }
        }
        None
    }
}

/// Merge an incoming cross-platform [`ListeningJournalBundle`] into local SQLite inside a
/// single atomic transaction (union favorites & playlists, `MAX` play counts & timestamps).
pub fn merge_listening_journal(
    db: &Database,
    incoming: &ListeningJournalBundle,
) -> AppResult<JournalMergeSummary> {
    if incoming.format_version == 0 || incoming.format_version > JOURNAL_FORMAT_VERSION {
        return Err(AppError::InvalidInput(format!(
            "不支持的典藏日志快照版本: v{}",
            incoming.format_version
        )));
    }

    let matcher = LocalJournalMatcher::build(db)?;
    let mut unmatched_count = 0usize;

    let mut fav_track_ids: Vec<String> = Vec::new();
    let mut seen_fav_t = HashSet::new();
    for tref in &incoming.favorite_tracks {
        if let Some(tr) = matcher.resolve_track(tref) {
            if seen_fav_t.insert(tr.id.clone()) {
                fav_track_ids.push(tr.id.clone());
            }
        } else {
            unmatched_count += 1;
        }
    }

    let mut fav_album_ids: Vec<String> = Vec::new();
    let mut seen_fav_a = HashSet::new();
    let mut album_dr_map: HashMap<String, u8> = HashMap::new();
    for aref in &incoming.favorite_albums {
        if let Some(aid) = matcher.resolve_album_id(aref) {
            if let Some(dr) = aref.official_dr.filter(|&d| d > 0) {
                album_dr_map.insert(aid.clone(), dr.clamp(1, 30));
            }
            if seen_fav_a.insert(aid.clone()) {
                fav_album_ids.push(aid);
            }
        } else {
            unmatched_count += 1;
        }
    }

    for aref in &incoming.album_drs {
        if let Some(dr) = aref.official_dr.filter(|&d| d > 0) {
            if let Some(aid) = matcher.resolve_album_id(aref) {
                album_dr_map.insert(aid, dr.clamp(1, 30));
            }
        }
    }

    let mut playlist_merges: Vec<(String, Vec<String>)> = Vec::new();
    for pl in &incoming.playlists {
        let name = pl.name.trim();
        if name.is_empty() {
            continue;
        }
        let mut tids = Vec::new();
        let mut seen = HashSet::new();
        for tref in &pl.tracks {
            if let Some(tr) = matcher.resolve_track(tref) {
                if seen.insert(tr.id.clone()) {
                    tids.push(tr.id.clone());
                }
            } else {
                unmatched_count += 1;
            }
        }
        playlist_merges.push((name.to_string(), tids));
    }

    let mut track_stats_to_merge: Vec<TrackPlayStat> = Vec::new();
    for entry in &incoming.track_play_stats {
        if let Some(tr) = matcher.resolve_track(&entry.track) {
            let tkey = tr.id.clone();
            let alb_t = matcher
                .album_titles
                .get(&tr.album_id)
                .cloned()
                .unwrap_or_else(|| entry.track.album.clone());
            track_stats_to_merge.push(TrackPlayStat {
                track_key: tkey,
                file_path: tr.file_path.clone(),
                cue_path: tr.cue_path.clone(),
                title: tr.title.clone(),
                artist: tr.artist.clone(),
                album_title: alb_t,
                play_count: entry.play_count,
                skip_count: entry.skip_count,
                last_played_at: entry.last_played_at,
                total_listened_secs: entry.total_listened_secs.max(0.0),
            });
        } else {
            unmatched_count += 1;
        }
    }

    let mut album_stats_to_merge: Vec<AlbumPlayStat> = Vec::new();
    for entry in &incoming.album_play_stats {
        if let Some(aid) = matcher.resolve_album_id(&entry.album) {
            if let Some(dr) = entry.official_dr.or(entry.album.official_dr).filter(|&d| d > 0) {
                album_dr_map.insert(aid.clone(), dr.clamp(1, 30));
            }
            album_stats_to_merge.push(AlbumPlayStat {
                album_id: aid,
                play_count: entry.play_count,
                last_played_at: entry.last_played_at,
            });
        } else {
            unmatched_count += 1;
        }
    }

    let mut lyric_offsets_to_merge: Vec<(String, i64, i64)> = Vec::new();
    for entry in &incoming.lyric_offsets {
        if entry.offset_ms == 0 {
            continue;
        }
        if let Some(tr) = matcher.resolve_track(&entry.track) {
            lyric_offsets_to_merge.push((
                tr.id.clone(),
                entry.offset_ms.clamp(-30_000, 30_000),
                entry.updated_at,
            ));
        } else {
            unmatched_count += 1;
        }
    }

    let mut bookmarks_to_merge: Vec<(String, f64, String, i64, i64)> = Vec::new();
    for entry in &incoming.track_bookmarks {
        let pos_secs = if entry.position_secs.is_finite() && entry.position_secs > 0.0 {
            entry.position_secs
        } else if let Some(ms) = entry.position_ms {
            (ms as f64) / 1000.0
        } else {
            entry.position_secs.max(0.0)
        };
        if !pos_secs.is_finite() || pos_secs < 0.0 {
            continue;
        }
        if let Some(tr) = matcher.resolve_track(&entry.track) {
            bookmarks_to_merge.push((
                tr.id.clone(),
                pos_secs,
                entry.label.trim().to_string(),
                entry.created_at,
                entry.updated_at,
            ));
        } else {
            unmatched_count += 1;
        }
    }

    let ops = JournalMergeOps {
        favorite_track_ids: fav_track_ids,
        favorite_album_ids: fav_album_ids,
        playlists: playlist_merges,
        track_play_stats: track_stats_to_merge,
        album_play_stats: album_stats_to_merge,
        lyric_offsets: lyric_offsets_to_merge,
        album_official_drs: album_dr_map.into_iter().collect(),
        track_bookmarks: bookmarks_to_merge,
    };

    let mut summary = db
        .apply_listening_journal_merge_tx(&ops)
        .map_err(AppError::Database)?;
    summary.unmatched_count = unmatched_count;
    Ok(summary)
}

/// Atomically export a `.hiressnap.json` zero-secret listening journal snapshot to `dest_path`.
pub fn export_journal_snapshot_to_path(
    db: &Database,
    device_name: &str,
    dest_path: &Path,
) -> AppResult<u64> {
    if dest_path.as_os_str().is_empty() || dest_path.is_dir() {
        return Err(AppError::InvalidInput("典藏快照目标路径无效".to_string()));
    }
    let bundle = export_listening_journal(db, device_name)?;
    let bytes = serde_json::to_vec_pretty(&bundle)?;

    let parent_opt = dest_path.parent().filter(|p| !p.as_os_str().is_empty());
    if let Some(parent) = parent_opt {
        fs::create_dir_all(parent)?;
    }
    let fname = dest_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("journal.hiressnap.json");
    let tmp_name = format!(".{fname}.{}.tmp", Uuid::new_v4().simple());
    let tmp_path = match parent_opt {
        Some(p) => p.join(tmp_name),
        None => PathBuf::from(tmp_name),
    };

    let write_res = (|| -> std::io::Result<()> {
        let mut f = File::create(&tmp_path)?;
        f.write_all(&bytes)?;
        f.sync_all()?;
        Ok(())
    })();
    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(err.into());
    }
    if let Err(err) = fs::rename(&tmp_path, dest_path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(err.into());
    }
    Ok(bytes.len() as u64)
}

/// Import and idempotently merge an offline `.hiressnap.json` listening journal snapshot.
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
        return Err(AppError::InvalidInput("典藏快照文件超过 32 MiB 限制".to_string()));
    }
    let mut raw = Vec::with_capacity(meta.len() as usize);
    File::open(src_path)?.read_to_end(&mut raw)?;
    let bundle: ListeningJournalBundle = serde_json::from_slice(&raw)
        .map_err(|e| AppError::Parse(format!("解析 .hiressnap.json 快照失败: {e}")))?;
    merge_listening_journal(db, &bundle)
}
