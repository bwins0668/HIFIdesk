//! HiResDesk v6.0 — Full-Library Exact & Similar Deduplication + Audiophile Quality Wash Engine.
//!
//! Redline #0 guarantee:
//! - Strictly offline library metadata, fast 3-window file fingerprinting, Union-Find (`O(N)`)
//!   clustering, and SQLite/filesystem cleanup governance — zero EQ, zero DSP, zero signal coloration.
//! - Bulk SQLite loading (`list_local_albums`, `list_all_local_tracks`, `load_local_probe_cache_map`)
//!   with zero N+1 queries, clustering 26,000+ tracks in well under 200 ms.
//! - Version-qualifier safety guard strictly isolates `Live` / `Instrumental` / `Acoustic` /
//!   `Remix` / `Demo` / `Radio Edit` / language editions from plain Studio masters.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use md5::{Digest, Md5};
use once_cell::sync::Lazy;
use regex::Regex;
use serde::{Deserialize, Serialize};
use walkdir::WalkDir;

use crate::audio::batch_ops::{batch_delete_albums, batch_delete_tracks};
use crate::audio::mpv::AudioService;
use crate::audio::playlist_ops::{batch_add_to_playlist, deduplicate_playlist};
use crate::audio::scanner::{is_junk_directory_name, is_junk_filename, LibraryService};
use crate::db::Database;
use crate::error::{AppError, AppResult};
use crate::models::{LocalAlbum, LocalTrack};
use crate::pipeline::extractor::is_audio_file;
use crate::site::parser::decode_html_entities;

/// Tauri event name emitted during full-library deduplication scanning.
pub const DEDUP_SCAN_PROGRESS_EVENT: &str = "library:dedup-progress";

/// Minimum standalone file size (bytes) eligible for 3-window binary content fingerprinting.
pub(crate) const MIN_FINGERPRINT_FILE_BYTES: u64 = 4096;

/// Window byte length (32 KiB) sampled at head, midpoint, and tail during fast file hashing.
const FINGERPRINT_WINDOW_BYTES: usize = 32 * 1024;

/// Maximum bucket cardinality for fuzzy 2-gram candidate pairing to guarantee `< 200ms` runtime.
pub(crate) const MAX_FUZZY_BUCKET_LEN: usize = 64;

// ============================================================================
// Cancellation Token & Public IPC DTOs
// ============================================================================

/// Thread-safe cooperative cancellation token for full-library deduplication scans.
#[derive(Debug, Clone, Default)]
pub struct DedupScanCancelToken {
    cancelled: Arc<AtomicBool>,
}

impl DedupScanCancelToken {
    pub fn new() -> Self {
        Self {
            cancelled: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn reset(&self) {
        self.cancelled.store(false, Ordering::SeqCst);
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DedupScanProgressEvent {
    pub running: bool,
    pub stage: String,
    pub done: u32,
    pub total: u32,
    pub groups_found: u32,
    pub recoverable_bytes: u64,
    pub progress: f64,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DedupTrackMember {
    pub track: LocalTrack,
    pub album_title: String,
    pub folder_path: String,
    pub size_bytes: u64,
    pub quality_score: u64,
    pub recommended_keep: bool,
    pub shared_backing: bool,
    pub has_cover: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DedupTrackGroup {
    pub group_key: String,
    pub display_title: String,
    pub display_artist: String,
    /// `"exact"` | `"upgrade"` | `"similar"`
    pub match_kind: String,
    pub similarity: f32,
    pub recoverable_bytes: u64,
    pub members: Vec<DedupTrackMember>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DedupAlbumMember {
    pub album: LocalAlbum,
    pub quality_score: u64,
    pub total_bytes: u64,
    pub recommended_keep: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DedupAlbumGroup {
    pub group_key: String,
    pub normalized_title: String,
    pub display_title: String,
    pub artist: String,
    /// `"exact"` | `"upgrade"` | `"similar"`
    pub match_kind: String,
    pub similarity: f32,
    pub recoverable_bytes: u64,
    pub editions: Vec<DedupAlbumMember>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FullLibraryDedupReport {
    pub track_groups: Vec<DedupTrackGroup>,
    pub album_groups: Vec<DedupAlbumGroup>,
    pub scanned_tracks: u32,
    pub scanned_albums: u32,
    pub track_recoverable_bytes: u64,
    pub album_recoverable_bytes: u64,
    pub include_similar: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DedupCleanupPair {
    pub delete_id: String,
    #[serde(default)]
    pub keep_id: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DedupCleanupRequest {
    /// `"tracks"` | `"albums"`
    pub target_kind: String,
    pub items: Vec<DedupCleanupPair>,
    #[serde(default)]
    pub delete_files: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DedupCleanupResult {
    pub deleted_tracks: u32,
    pub deleted_albums: u32,
    pub files_deleted: u32,
    pub freed_bytes: u64,
    pub migrated_favorites: u32,
    pub migrated_playlist_entries: u32,
    pub shared_cue_preserved: u32,
    pub deleted_track_ids: Vec<String>,
    pub deleted_album_ids: Vec<String>,
}

// ============================================================================
// Audiophile Quality Scoring
// ============================================================================

/// Compute an audiophile resolution & codec tier score for a single [`LocalTrack`].
///
/// Tier hierarchy:
/// - DSD (`DSD512 > DSD256 > DSD128 > DSD64`): `10_000_000 + sample_rate`
/// - Lossless PCM (`FLAC`, `WAV`, `AIFF`, `AIF`, `ALAC`, `APE`, `WV`, `PCM`):
///   `5_000_000 + bit_depth * 50_000 + sample_rate + bitrate_kbps.min(20_000)`
/// - Lossy (`MP3`, `AAC`, `M4A`, `OGG`, `OPUS`, `WMA`):
///   `1_000_000 + bitrate_kbps.min(2_000) * 100`
pub fn compute_audiophile_track_quality_score(track: &LocalTrack) -> u64 {
    let fmt_upper = resolve_effective_format_upper(&track.format, &track.file_path);

    if is_dsd_format_or_rate(&fmt_upper, track.sample_rate) {
        let dsd_sr = infer_dsd_sample_rate(&fmt_upper, track.sample_rate);
        return 10_000_000_u64.saturating_add(dsd_sr as u64);
    }

    if is_lossy_format_label(&fmt_upper) {
        let br = track.bitrate_kbps.min(2_000) as u64;
        return 1_000_000_u64.saturating_add(br * 100);
    }

    if is_lossless_pcm_format_label(&fmt_upper) || track.bit_depth >= 16 {
        let bd = track.bit_depth as u64;
        let sr = track.sample_rate as u64;
        let br = track.bitrate_kbps.min(20_000) as u64;
        return 5_000_000_u64
            .saturating_add(bd.saturating_mul(50_000))
            .saturating_add(sr)
            .saturating_add(br);
    }

    let br = track.bitrate_kbps.min(2_000) as u64;
    1_000_000_u64.saturating_add(br * 100)
}

/// Compute an audiophile resolution & codec tier score for a [`LocalAlbum`].
pub fn compute_audiophile_album_quality_score(album: &LocalAlbum) -> u64 {
    let badge_upper = album.format_badge.trim().to_ascii_uppercase();

    if is_dsd_format_or_rate(&badge_upper, album.sample_rate) {
        let dsd_sr = infer_dsd_sample_rate(&badge_upper, album.sample_rate);
        return 10_000_000_u64.saturating_add(dsd_sr as u64);
    }

    if is_lossy_badge_label(&badge_upper) {
        let parsed_kbps = parse_kbps_from_badge(&badge_upper).unwrap_or(0);
        return 1_000_000_u64.saturating_add((parsed_kbps.min(2_000) as u64) * 100);
    }

    let (parsed_bd, parsed_sr) = parse_pcm_bits_and_rate(&badge_upper);
    let sr = if album.sample_rate > 0 {
        album.sample_rate
    } else {
        parsed_sr
    };
    let mut bd = if album.bit_depth > 0 {
        album.bit_depth
    } else {
        parsed_bd
    };
    if bd == 0 && sr > 0 {
        bd = if sr > 48_000 { 24 } else { 16 };
    }

    if is_lossless_badge_label(&badge_upper) || bd > 0 || sr > 0 {
        let eff_bd = if bd > 0 { bd as u64 } else { 16 };
        let eff_sr = if sr > 0 { sr as u64 } else { 44_100 };
        return 5_000_000_u64
            .saturating_add(eff_bd.saturating_mul(50_000))
            .saturating_add(eff_sr);
    }

    0
}

// ============================================================================
// Core Full-Library Deduplication & Quality Wash Scanner
// ============================================================================

/// Scan the entire local library for exact byte duplicates, multi-resolution upgrade/wash
/// candidates, and (optionally) fuzzy similar tracks and albums in `O(N)` expected time.
pub fn scan_full_library_dedup<F>(
    db: &Database,
    include_similar: bool,
    cancel: &DedupScanCancelToken,
    on_progress: F,
) -> AppResult<FullLibraryDedupReport>
where
    F: Fn(DedupScanProgressEvent),
{
    check_cancel(cancel, &on_progress, 0, 0)?;

    on_progress(DedupScanProgressEvent {
        running: true,
        stage: "loading".to_string(),
        done: 0,
        total: 0,
        groups_found: 0,
        recoverable_bytes: 0,
        progress: 5.0,
        message: "正在批量读取本地曲库索引与文件大小缓存...".to_string(),
    });

    // 4.a) Bulk SQLite reads (strictly zero N+1 SQLite queries)
    let albums = db.list_local_albums(None, None, false)?;
    let tracks = db.list_all_local_tracks(None, None)?;
    let raw_probe_cache = db.load_local_probe_cache_map().unwrap_or_default();

    let scanned_tracks = tracks.len().min(u32::MAX as usize) as u32;
    let scanned_albums = albums.len().min(u32::MAX as usize) as u32;

    check_cancel(cancel, &on_progress, 0, scanned_tracks)?;

    let mut probe_size_map: HashMap<String, u64> =
        HashMap::with_capacity(raw_probe_cache.len().saturating_mul(2));
    for (raw_path, (sz, _mtime, _json)) in raw_probe_cache {
        if sz > 0 {
            let fast_key = fast_lexical_path_key(&raw_path);
            if !fast_key.is_empty() {
                probe_size_map.insert(fast_key, sz);
            }
            probe_size_map.insert(raw_path, sz);
        }
    }

    let album_map: HashMap<&str, &LocalAlbum> =
        albums.iter().map(|a| (a.id.as_str(), a)).collect();

    // Count physical backing file sharing & total duration per physical path
    let mut backing_track_counts: HashMap<String, usize> = HashMap::with_capacity(tracks.len());
    let mut backing_total_durations: HashMap<String, f64> = HashMap::with_capacity(tracks.len());
    let track_backing_keys: Vec<String> = tracks
        .iter()
        .map(|t| {
            let key = fast_lexical_path_key(&t.file_path);
            if !key.is_empty() && !is_virtual_sacd_uri(&t.file_path) {
                *backing_track_counts.entry(key.clone()).or_insert(0) += 1;
                let dur = clean_duration(t.duration_secs);
                if dur > 0.0 {
                    *backing_total_durations.entry(key.clone()).or_insert(0.0) += dur;
                }
            }
            key
        })
        .collect();

    // Resolve physical bytes once per distinct backing file (probe_cache first -> fs::metadata fallback)
    let mut backing_physical_bytes: HashMap<String, u64> =
        HashMap::with_capacity(backing_track_counts.len());
    for (idx, track) in tracks.iter().enumerate() {
        let bkey = &track_backing_keys[idx];
        if bkey.is_empty() || is_virtual_sacd_uri(&track.file_path) {
            continue;
        }
        if backing_physical_bytes.contains_key(bkey) {
            continue;
        }
        let size = lookup_physical_file_size(&track.file_path, bkey, &probe_size_map);
        backing_physical_bytes.insert(bkey.clone(), size);
    }

    on_progress(DedupScanProgressEvent {
        running: true,
        stage: "normalizing".to_string(),
        done: 0,
        total: scanned_tracks,
        groups_found: 0,
        recoverable_bytes: 0,
        progress: 22.0,
        message: "正在标准化艺人/曲名繁简变体并提取录音版本标签...".to_string(),
    });

    // 4.b) Precompute normalized metadata, version qualifiers, quality scores, and byte slices
    let mut prepared_tracks: Vec<PreparedTrack> = Vec::with_capacity(tracks.len());
    for (idx, track) in tracks.into_iter().enumerate() {
        if idx % 2048 == 0 {
            check_cancel(cancel, &on_progress, idx as u32, scanned_tracks)?;
        }

        let bkey = track_backing_keys[idx].clone();
        let shared_count = if bkey.is_empty() {
            0
        } else {
            backing_track_counts.get(&bkey).copied().unwrap_or(0)
        };
        let is_virtual = is_virtual_sacd_uri(&track.file_path);
        let shared_backing = is_virtual || shared_count > 1;
        let phys_bytes = if is_virtual || bkey.is_empty() {
            0
        } else {
            backing_physical_bytes.get(&bkey).copied().unwrap_or(0)
        };

        let size_bytes = if !shared_backing {
            phys_bytes
        } else if phys_bytes == 0 {
            0
        } else {
            let tot_dur = backing_total_durations.get(&bkey).copied().unwrap_or(0.0);
            let tr_dur = clean_duration(track.duration_secs);
            if tot_dur > 0.0 && tr_dur > 0.0 {
                (((phys_bytes as f64) * (tr_dur / tot_dur)).round() as u64).min(phys_bytes)
            } else if shared_count > 0 {
                phys_bytes / (shared_count as u64)
            } else {
                0
            }
        };

        let album_opt = album_map.get(track.album_id.as_str()).copied();
        let album_title = album_opt.map(|a| a.title.clone()).unwrap_or_default();
        let folder_path = album_opt.map(|a| a.folder_path.clone()).unwrap_or_default();
        let has_cover = track
            .cover_path
            .as_deref()
            .is_some_and(|p| !p.trim().is_empty())
            || album_opt
                .and_then(|a| a.cover_path.as_deref())
                .is_some_and(|p| !p.trim().is_empty());

        let artist_profile = normalize_artist_profile(&track.artist);
        let (raw_norm_title, qualifier) = normalize_title_and_qualifier(&track.title);
        let norm_title =
            strip_redundant_leading_artist(&raw_norm_title, &artist_profile.full_norm);
        let quality_score = compute_audiophile_track_quality_score(&track);
        let dur_secs = clean_duration(track.duration_secs);

        prepared_tracks.push(PreparedTrack {
            track,
            album_title,
            folder_path,
            backing_key: bkey,
            physical_bytes: phys_bytes,
            size_bytes,
            quality_score,
            shared_backing,
            has_cover,
            artist_profile,
            norm_title,
            qualifier,
            dur_secs,
        });
    }

    check_cancel(cancel, &on_progress, scanned_tracks, scanned_tracks)?;

    on_progress(DedupScanProgressEvent {
        running: true,
        stage: "clustering_tracks".to_string(),
        done: scanned_tracks,
        total: scanned_tracks,
        groups_found: 0,
        recoverable_bytes: 0,
        progress: 50.0,
        message: "正在执行文件指纹与多规格音源聚类分析...".to_string(),
    });

    // 4.c & 4.d) Track Clustering (Block 1 -> Block 2 -> Block 3)
    let (track_groups, track_recoverable_bytes) = cluster_library_tracks(
        &prepared_tracks,
        &backing_track_counts,
        include_similar,
        cancel,
        &on_progress,
    )?;

    check_cancel(cancel, &on_progress, scanned_tracks, scanned_tracks)?;

    on_progress(DedupScanProgressEvent {
        running: true,
        stage: "clustering_albums".to_string(),
        done: scanned_tracks,
        total: scanned_tracks,
        groups_found: track_groups.len() as u32,
        recoverable_bytes: track_recoverable_bytes,
        progress: 82.0,
        message: "正在聚类重复与可洗版多版本专辑...".to_string(),
    });

    // 4.e) Album Clustering
    let (album_groups, album_recoverable_bytes) = cluster_library_albums(
        albums,
        &prepared_tracks,
        include_similar,
        cancel,
        &on_progress,
    )?;

    let total_groups = (track_groups.len() + album_groups.len()).min(u32::MAX as usize) as u32;
    let headline_recoverable = track_recoverable_bytes.max(album_recoverable_bytes);

    on_progress(DedupScanProgressEvent {
        running: false,
        stage: "completed".to_string(),
        done: scanned_tracks,
        total: scanned_tracks,
        groups_found: total_groups,
        recoverable_bytes: headline_recoverable,
        progress: 100.0,
        message: format!(
            "去重扫描完成：发现 {} 组曲目，{} 组多版本专辑",
            track_groups.len(),
            album_groups.len()
        ),
    });

    Ok(FullLibraryDedupReport {
        track_groups,
        album_groups,
        scanned_tracks,
        scanned_albums,
        track_recoverable_bytes,
        album_recoverable_bytes,
        include_similar,
    })
}

// ============================================================================
// Seamless Upgrade Migration & Physical/DB Cleanup Execution
// ============================================================================

/// Execute deduplication cleanup for `"tracks"` or `"albums"`, migrating favorites and playlist
/// memberships from deleted lower-spec items to their kept higher-spec master before deletion.
pub fn execute_dedup_cleanup(
    library: &LibraryService,
    db: &Database,
    audio: &AudioService,
    req: &DedupCleanupRequest,
) -> AppResult<DedupCleanupResult> {
    let kind = req.target_kind.trim().to_ascii_lowercase();
    if kind != "tracks" && kind != "albums" {
        return Err(AppError::InvalidInput(format!(
            "无效的去重清理类型 '{}': 仅支持 'tracks' 或 'albums'",
            req.target_kind
        )));
    }

    // Collect protected keep_ids (ignoring self-referential delete_id == keep_id)
    let mut protected_keep_ids: HashSet<String> = HashSet::new();
    for pair in &req.items {
        let del = pair.delete_id.trim();
        if let Some(keep) = pair
            .keep_id
            .as_deref()
            .map(str::trim)
            .filter(|k| !k.is_empty())
        {
            if keep != del {
                protected_keep_ids.insert(keep.to_string());
            }
        }
    }

    // Deduplicate delete_ids while never deleting a self-kept or protected keep_id
    let mut seen_deletes: HashSet<String> = HashSet::with_capacity(req.items.len());
    let mut cleaned_pairs: Vec<(String, Option<String>)> = Vec::with_capacity(req.items.len());
    for pair in &req.items {
        let del = pair.delete_id.trim();
        if del.is_empty() {
            continue;
        }
        let keep_opt = pair
            .keep_id
            .as_deref()
            .map(str::trim)
            .filter(|k| !k.is_empty())
            .map(str::to_string);
        if keep_opt.as_deref() == Some(del) || protected_keep_ids.contains(del) {
            continue;
        }
        let del_owned = del.to_string();
        if seen_deletes.insert(del_owned.clone()) {
            cleaned_pairs.push((del_owned, keep_opt));
        }
    }

    if cleaned_pairs.is_empty() {
        return Ok(DedupCleanupResult::default());
    }

    let has_any_keep = cleaned_pairs.iter().any(|(_, k)| k.is_some());
    let playlists = if has_any_keep {
        db.list_playlists()?
    } else {
        Vec::new()
    };
    let mut playlist_members: HashMap<String, HashSet<String>> =
        HashMap::with_capacity(playlists.len());
    for pl in &playlists {
        let pts = db.get_playlist_tracks(&pl.id)?;
        let set: HashSet<String> = pts.into_iter().map(|t| t.id).collect();
        playlist_members.insert(pl.id.clone(), set);
    }

    let mut migrated_favorites: u32 = 0;
    let mut migrated_playlist_entries: u32 = 0;
    let mut touched_playlists: HashSet<String> = HashSet::new();

    if kind == "tracks" {
        let mut newly_favorited_tracks: HashSet<String> = HashSet::new();

        for (del_id, keep_opt) in &cleaned_pairs {
            let Some(keep_id) = keep_opt.as_ref() else {
                continue;
            };
            let (Some(del_track), Some(keep_track)) =
                (db.get_local_track(del_id)?, db.get_local_track(keep_id)?)
            else {
                continue;
            };

            if del_track.is_favorite
                && !keep_track.is_favorite
                && newly_favorited_tracks.insert(keep_id.clone())
            {
                db.set_tracks_favorite_batch(std::slice::from_ref(keep_id), true)?;
                migrated_favorites = migrated_favorites.saturating_add(1);
            }

            for pl in &playlists {
                let contains_del = playlist_members
                    .get(&pl.id)
                    .is_some_and(|s| s.contains(del_id));
                let contains_keep = playlist_members
                    .get(&pl.id)
                    .is_some_and(|s| s.contains(keep_id));
                if contains_del && !contains_keep {
                    let added =
                        batch_add_to_playlist(db, &pl.id, std::slice::from_ref(keep_id))?;
                    if added > 0 {
                        playlist_members
                            .entry(pl.id.clone())
                            .or_default()
                            .insert(keep_id.clone());
                        touched_playlists.insert(pl.id.clone());
                        migrated_playlist_entries =
                            migrated_playlist_entries.saturating_add(added);
                    }
                }
            }
        }

        let delete_ids: Vec<String> = cleaned_pairs.into_iter().map(|(d, _)| d).collect();
        let summary = batch_delete_tracks(library, audio, &delete_ids, req.delete_files)?;

        for pid in touched_playlists {
            let _ = deduplicate_playlist(db, &pid);
        }

        Ok(DedupCleanupResult {
            deleted_tracks: summary.deleted_tracks,
            deleted_albums: summary.deleted_albums,
            files_deleted: summary.files_deleted,
            freed_bytes: summary.freed_bytes,
            migrated_favorites,
            migrated_playlist_entries,
            shared_cue_preserved: summary.shared_cue_preserved,
            deleted_track_ids: summary.deleted_track_ids,
            deleted_album_ids: summary.deleted_album_ids,
        })
    } else {
        let mut newly_favorited_albums: HashSet<String> = HashSet::new();
        let mut newly_favorited_tracks: HashSet<String> = HashSet::new();

        for (del_aid, keep_opt) in &cleaned_pairs {
            let Some(keep_aid) = keep_opt.as_ref() else {
                continue;
            };
            let (Some(del_album), Some(keep_album)) =
                (db.get_local_album(del_aid)?, db.get_local_album(keep_aid)?)
            else {
                continue;
            };

            if del_album.is_favorite
                && !keep_album.is_favorite
                && newly_favorited_albums.insert(keep_aid.clone())
            {
                db.set_albums_favorite_batch(std::slice::from_ref(keep_aid), true)?;
                migrated_favorites = migrated_favorites.saturating_add(1);
            }

            let del_tracks = db.get_album_tracks(del_aid)?;
            let keep_tracks = db.get_album_tracks(keep_aid)?;
            if !del_tracks.is_empty() && !keep_tracks.is_empty() {
                let keep_norm: Vec<(String, String, &LocalTrack)> = keep_tracks
                    .iter()
                    .map(|kt| {
                        let (nt, q) = normalize_title_and_qualifier(&kt.title);
                        (nt, q, kt)
                    })
                    .collect();

                for dt in &del_tracks {
                    let Some(matched_kt) = find_matching_keep_album_track(dt, &keep_norm) else {
                        continue;
                    };
                    if matched_kt.id == dt.id {
                        continue;
                    }

                    if dt.is_favorite
                        && !matched_kt.is_favorite
                        && newly_favorited_tracks.insert(matched_kt.id.clone())
                    {
                        db.set_tracks_favorite_batch(
                            std::slice::from_ref(&matched_kt.id),
                            true,
                        )?;
                        migrated_favorites = migrated_favorites.saturating_add(1);
                    }

                    for pl in &playlists {
                        let contains_del = playlist_members
                            .get(&pl.id)
                            .is_some_and(|s| s.contains(&dt.id));
                        let contains_keep = playlist_members
                            .get(&pl.id)
                            .is_some_and(|s| s.contains(&matched_kt.id));
                        if contains_del && !contains_keep {
                            let added = batch_add_to_playlist(
                                db,
                                &pl.id,
                                std::slice::from_ref(&matched_kt.id),
                            )?;
                            if added > 0 {
                                playlist_members
                                    .entry(pl.id.clone())
                                    .or_default()
                                    .insert(matched_kt.id.clone());
                                touched_playlists.insert(pl.id.clone());
                                migrated_playlist_entries =
                                    migrated_playlist_entries.saturating_add(added);
                            }
                        }
                    }
                }
            }
        }

        let delete_ids: Vec<String> = cleaned_pairs.into_iter().map(|(d, _)| d).collect();
        let summary = batch_delete_albums(library, audio, &delete_ids, req.delete_files)?;

        for pid in touched_playlists {
            let _ = deduplicate_playlist(db, &pid);
        }

        Ok(DedupCleanupResult {
            deleted_tracks: summary.deleted_tracks,
            deleted_albums: summary.deleted_albums,
            files_deleted: summary.files_deleted,
            freed_bytes: summary.freed_bytes,
            migrated_favorites,
            migrated_playlist_entries,
            shared_cue_preserved: summary.shared_cue_preserved,
            deleted_track_ids: summary.deleted_track_ids,
            deleted_album_ids: summary.deleted_album_ids,
        })
    }
}

// ============================================================================
// Internal Clustering Structures & Algorithms
// ============================================================================

#[derive(Debug, Clone)]
pub(crate) struct ArtistProfile {
    pub(crate) full_norm: String,
    pub(crate) primary_artist: String,
    pub(crate) entities: Vec<String>,
    pub(crate) is_unknown: bool,
}

#[derive(Debug, Clone)]
struct PreparedTrack {
    track: LocalTrack,
    album_title: String,
    folder_path: String,
    backing_key: String,
    physical_bytes: u64,
    size_bytes: u64,
    quality_score: u64,
    shared_backing: bool,
    has_cover: bool,
    artist_profile: ArtistProfile,
    norm_title: String,
    qualifier: String,
    dur_secs: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MergeOrigin {
    ByteExact,
    CanonicalMeta,
    Similar,
}

#[derive(Debug, Clone, Copy)]
struct SpanningEdge {
    a: usize,
    origin: MergeOrigin,
    similarity: f32,
}

struct DisjointSet {
    parent: Vec<usize>,
    rank: Vec<u8>,
}

impl DisjointSet {
    fn new(n: usize) -> Self {
        Self {
            parent: (0..n).collect(),
            rank: vec![0; n],
        }
    }

    #[inline]
    fn find(&mut self, mut x: usize) -> usize {
        while self.parent[x] != x {
            self.parent[x] = self.parent[self.parent[x]];
            x = self.parent[x];
        }
        x
    }

    #[inline]
    fn union(&mut self, a: usize, b: usize) -> bool {
        let ra = self.find(a);
        let rb = self.find(b);
        if ra == rb {
            return false;
        }
        if self.rank[ra] < self.rank[rb] {
            self.parent[ra] = rb;
        } else if self.rank[ra] > self.rank[rb] {
            self.parent[rb] = ra;
        } else {
            self.parent[rb] = ra;
            self.rank[ra] = self.rank[ra].saturating_add(1);
        }
        true
    }
}

fn check_cancel<F>(
    cancel: &DedupScanCancelToken,
    on_progress: &F,
    done: u32,
    total: u32,
) -> AppResult<()>
where
    F: Fn(DedupScanProgressEvent),
{
    if cancel.is_cancelled() {
        on_progress(DedupScanProgressEvent {
            running: false,
            stage: "cancelled".to_string(),
            done,
            total,
            groups_found: 0,
            recoverable_bytes: 0,
            progress: 0.0,
            message: "去重扫描已取消".to_string(),
        });
        return Err(AppError::Cancelled);
    }
    Ok(())
}

fn cluster_library_tracks<F>(
    tracks: &[PreparedTrack],
    backing_track_counts: &HashMap<String, usize>,
    include_similar: bool,
    cancel: &DedupScanCancelToken,
    on_progress: &F,
) -> AppResult<(Vec<DedupTrackGroup>, u64)>
where
    F: Fn(DedupScanProgressEvent),
{
    let n = tracks.len();
    if n < 2 {
        return Ok((Vec::new(), 0));
    }

    let total_u32 = n.min(u32::MAX as usize) as u32;
    let mut uf = DisjointSet::new(n);
    let mut spanning_edges: Vec<SpanningEdge> = Vec::new();
    let mut hash_by_root_hint: HashMap<usize, [u8; 16]> = HashMap::new();

    // ------------------------------------------------------------------------
    // Block 1: Fast Exact File Fingerprint (size_bytes > 4096 + 3-window MD5)
    // ------------------------------------------------------------------------
    let mut by_size: HashMap<u64, Vec<usize>> = HashMap::new();
    for (idx, item) in tracks.iter().enumerate() {
        if !item.shared_backing
            && item.size_bytes > MIN_FINGERPRINT_FILE_BYTES
            && !item.backing_key.is_empty()
        {
            by_size.entry(item.size_bytes).or_default().push(idx);
        }
    }

    let mut path_hash_cache: HashMap<String, Option<(u64, [u8; 16])>> = HashMap::new();
    for (_sz, bucket) in by_size {
        if bucket.len() < 2 {
            continue;
        }
        check_cancel(cancel, on_progress, total_u32, total_u32)?;

        let mut by_hash: HashMap<(u64, [u8; 16]), Vec<usize>> = HashMap::new();
        for idx in bucket {
            let item = &tracks[idx];
            let fp_entry = path_hash_cache
                .entry(item.backing_key.clone())
                .or_insert_with(|| compute_three_window_md5(Path::new(&item.track.file_path)));
            if let Some(sig) = *fp_entry {
                by_hash.entry(sig).or_default().push(idx);
            }
        }

        for ((_actual_len, digest), same_files) in by_hash {
            if same_files.len() < 2 {
                continue;
            }
            // Group by version qualifier so synthetic test files with conflicting Live vs Studio
            // qualifiers never collapse while untagged / differently-named copies merge 100%.
            let mut by_qual: HashMap<&str, Vec<usize>> = HashMap::new();
            for idx in same_files {
                by_qual
                    .entry(tracks[idx].qualifier.as_str())
                    .or_default()
                    .push(idx);
            }
            for (_qual, q_group) in by_qual {
                if q_group.len() < 2 {
                    continue;
                }
                let anchor = q_group[0];
                hash_by_root_hint.insert(anchor, digest);
                for &other in &q_group[1..] {
                    if uf.union(anchor, other) {
                        spanning_edges.push(SpanningEdge {
                            a: anchor,
                            origin: MergeOrigin::ByteExact,
                            similarity: 1.0,
                        });
                    }
                }
            }
        }
    }

    // ------------------------------------------------------------------------
    // Block 2a: Exact Canonical (norm_artist, norm_title, qualifier)
    // ------------------------------------------------------------------------
    check_cancel(cancel, on_progress, total_u32, total_u32)?;
    let mut exact_meta_buckets: HashMap<(String, String, String), Vec<usize>> =
        HashMap::with_capacity(n);
    for (idx, item) in tracks.iter().enumerate() {
        if item.norm_title.is_empty()
            || item.artist_profile.is_unknown
            || is_generic_placeholder_title(&item.norm_title)
        {
            continue;
        }
        exact_meta_buckets
            .entry((
                item.artist_profile.full_norm.clone(),
                item.norm_title.clone(),
                item.qualifier.clone(),
            ))
            .or_default()
            .push(idx);
    }

    for (_key, mut bucket) in exact_meta_buckets {
        if bucket.len() < 2 {
            continue;
        }
        merge_canonical_track_bucket(&mut bucket, tracks, 3.5, false, &mut uf, &mut spanning_edges);
    }

    // ------------------------------------------------------------------------
    // Block 2b: Unknown/Empty Artist + Specific Title (>= 3 CJK or >= 6 Latin) & |dur| <= 1.5s
    // ------------------------------------------------------------------------
    let mut title_only_buckets: HashMap<(String, String), Vec<usize>> = HashMap::new();
    for (idx, item) in tracks.iter().enumerate() {
        if !is_specific_title_for_unknown_artist(&item.norm_title) {
            continue;
        }
        title_only_buckets
            .entry((item.norm_title.clone(), item.qualifier.clone()))
            .or_default()
            .push(idx);
    }

    for (_key, mut bucket) in title_only_buckets {
        if bucket.len() < 2 {
            continue;
        }
        let has_unknown = bucket.iter().any(|&i| tracks[i].artist_profile.is_unknown);
        if !has_unknown {
            continue;
        }
        merge_canonical_track_bucket(&mut bucket, tracks, 1.5, true, &mut uf, &mut spanning_edges);
    }

    // ------------------------------------------------------------------------
    // Block 3: Similar Track Scan (when include_similar == true)
    // ------------------------------------------------------------------------
    if include_similar {
        check_cancel(cancel, on_progress, total_u32, total_u32)?;
        let mut fuzzy_blocks: HashMap<String, Vec<usize>> = HashMap::with_capacity(n * 2);

        for (idx, item) in tracks.iter().enumerate() {
            if item.norm_title.is_empty() || is_generic_placeholder_title(&item.norm_title) {
                continue;
            }
            // Key A: exact (norm_title, qualifier) across varying artist credits ("周杰伦" vs "周杰伦 feat. 费玉清")
            fuzzy_blocks
                .entry(format!("t::{}::{}", item.qualifier, item.norm_title))
                .or_default()
                .push(idx);

            // Key B: (primary_artist_prefix, distinctive_title_2grams, qualifier)
            if !item.artist_profile.is_unknown && !item.artist_profile.primary_artist.is_empty() {
                let artist_prefix = take_char_prefix(&item.artist_profile.primary_artist, 6);
                for gram in representative_title_shingles(&item.norm_title) {
                    fuzzy_blocks
                        .entry(format!("ag::{}::{}::{}", item.qualifier, artist_prefix, gram))
                        .or_default()
                        .push(idx);
                }
            }
        }

        let mut tested_pairs: HashSet<(usize, usize)> = HashSet::new();
        for (_bkey, indices) in fuzzy_blocks {
            if indices.len() < 2 || indices.len() > MAX_FUZZY_BUCKET_LEN {
                continue;
            }
            for pos_a in 0..indices.len() {
                let i = indices[pos_a];
                for &j in &indices[(pos_a + 1)..] {
                    let pair = if i < j { (i, j) } else { (j, i) };
                    if pair.0 == pair.1 || !tested_pairs.insert(pair) {
                        continue;
                    }
                    if uf.find(i) == uf.find(j) {
                        continue;
                    }

                    let ta = &tracks[i];
                    let tb = &tracks[j];
                    if ta.qualifier != tb.qualifier {
                        continue;
                    }
                    if has_conflicting_number_tokens(&ta.norm_title, &tb.norm_title) {
                        continue;
                    }

                    let both_durs_pos = ta.dur_secs > 0.0 && tb.dur_secs > 0.0;
                    let dur_delta = (ta.dur_secs - tb.dur_secs).abs();
                    if both_durs_pos && dur_delta > 4.0 {
                        continue;
                    }

                    let title_sim = text_similarity(&ta.norm_title, &tb.norm_title);
                    if title_sim < 0.85 {
                        continue;
                    }
                    let artist_sim =
                        compute_artist_similarity(&ta.artist_profile, &tb.artist_profile);

                    let matched = (title_sim >= 0.85 && artist_sim >= 0.70)
                        || (title_sim >= 0.92 && both_durs_pos && dur_delta <= 1.2);
                    if !matched {
                        continue;
                    }

                    let blended = if artist_sim >= 0.70 {
                        0.70 * title_sim + 0.30 * artist_sim
                    } else {
                        0.92 * title_sim
                    };
                    let sim = (((blended * 100.0).round() / 100.0).clamp(0.85, 0.97)) as f32;

                    if uf.union(i, j) {
                        spanning_edges.push(SpanningEdge {
                            a: i,
                            origin: MergeOrigin::Similar,
                            similarity: sim,
                        });
                    }
                }
            }
        }
    }

    // ------------------------------------------------------------------------
    // Assemble, Score, Rank & Compute Recoverable Bytes for Track Groups
    // ------------------------------------------------------------------------
    let mut components: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for idx in 0..n {
        let root = uf.find(idx);
        components.entry(root).or_default().push(idx);
    }

    #[derive(Default)]
    struct EdgeSummary {
        has_meta: bool,
        has_similar: bool,
        min_similar: Option<f32>,
    }

    let mut edge_summaries: HashMap<usize, EdgeSummary> = HashMap::new();
    for edge in spanning_edges {
        let root = uf.find(edge.a);
        let entry = edge_summaries.entry(root).or_default();
        match edge.origin {
            MergeOrigin::ByteExact => {}
            MergeOrigin::CanonicalMeta => {
                entry.has_meta = true;
            }
            MergeOrigin::Similar => {
                entry.has_similar = true;
                entry.min_similar = Some(
                    entry
                        .min_similar
                        .map_or(edge.similarity, |prev| prev.min(edge.similarity)),
                );
            }
        }
    }

    let mut used_group_keys: HashSet<String> = HashSet::new();
    let mut track_groups: Vec<DedupTrackGroup> = Vec::new();
    let mut non_kept_standalone_paths: HashMap<String, u64> = HashMap::new();
    let mut non_kept_shared_counts: HashMap<String, usize> = HashMap::new();
    let mut shared_physical_lookup: HashMap<String, u64> = HashMap::new();

    for (root, member_indices) in components {
        if member_indices.len() < 2 {
            continue;
        }

        let mut members_with_idx: Vec<(usize, DedupTrackMember)> = member_indices
            .into_iter()
            .map(|idx| {
                let pt = &tracks[idx];
                (
                    idx,
                    DedupTrackMember {
                        track: pt.track.clone(),
                        album_title: pt.album_title.clone(),
                        folder_path: pt.folder_path.clone(),
                        size_bytes: pt.size_bytes,
                        quality_score: pt.quality_score,
                        recommended_keep: false,
                        shared_backing: pt.shared_backing,
                        has_cover: pt.has_cover,
                    },
                )
            })
            .collect();

        // 4.d) Sort descending: quality_score -> !shared_backing -> size_bytes -> is_favorite -> has_cover -> track.id
        members_with_idx.sort_by(|(_, a), (_, b)| {
            b.quality_score
                .cmp(&a.quality_score)
                .then_with(|| (!b.shared_backing).cmp(&(!a.shared_backing)))
                .then_with(|| b.size_bytes.cmp(&a.size_bytes))
                .then_with(|| b.track.is_favorite.cmp(&a.track.is_favorite))
                .then_with(|| b.has_cover.cmp(&a.has_cover))
                .then_with(|| a.track.id.cmp(&b.track.id))
        });

        if let Some((_, best)) = members_with_idx.first_mut() {
            best.recommended_keep = true;
        }

        let leader_idx = members_with_idx[0].0;
        let leader_pt = &tracks[leader_idx];
        let summary = edge_summaries.remove(&root).unwrap_or_default();

        let all_same_spec = members_with_idx
            .iter()
            .all(|(_, m)| same_track_audio_spec(&leader_pt.track, &m.track));
        let max_dur_delta = max_positive_duration_spread(&members_with_idx, tracks);

        let (match_kind, similarity) = if summary.has_similar {
            (
                "similar".to_string(),
                summary.min_similar.unwrap_or(0.90).clamp(0.85, 0.97),
            )
        } else if !summary.has_meta {
            ("exact".to_string(), 1.0_f32)
        } else if all_same_spec {
            let sim = if max_dur_delta <= 1.5 { 1.0_f32 } else { 0.99_f32 };
            ("exact".to_string(), sim)
        } else {
            ("upgrade".to_string(), 0.98_f32)
        };

        // Track recoverable bytes at both group level & physical library level
        for (orig_idx, member) in &members_with_idx {
            if !member.recommended_keep {
                let pt = &tracks[*orig_idx];
                if !member.shared_backing {
                    if !pt.backing_key.is_empty() {
                        non_kept_standalone_paths.insert(pt.backing_key.clone(), member.size_bytes);
                    }
                } else if !pt.backing_key.is_empty() && pt.physical_bytes > 0 {
                    *non_kept_shared_counts
                        .entry(pt.backing_key.clone())
                        .or_insert(0) += 1;
                    shared_physical_lookup.insert(pt.backing_key.clone(), pt.physical_bytes);
                }
            }
        }

        let members: Vec<DedupTrackMember> =
            members_with_idx.into_iter().map(|(_, m)| m).collect();

        let group_recoverable: u64 = members
            .iter()
            .filter(|m| !m.recommended_keep && !m.shared_backing)
            .map(|m| m.size_bytes)
            .sum();

        let display_title = members
            .iter()
            .map(|m| m.track.title.trim())
            .find(|t| !t.is_empty())
            .unwrap_or("Unknown Title")
            .to_string();

        let display_artist = members
            .iter()
            .map(|m| m.track.artist.trim())
            .find(|a| !a.is_empty() && !is_unknown_artist_str(a))
            .or_else(|| members.first().map(|m| m.track.artist.trim()))
            .filter(|a| !a.is_empty())
            .unwrap_or("Unknown Artist")
            .to_string();

        let base_key = if let Some(digest) = hash_by_root_hint.get(&root) {
            if leader_pt.norm_title.is_empty() {
                format!("hash::{}", hex::encode(digest))
            } else {
                format!(
                    "track::{}::{}::{}",
                    leader_pt.artist_profile.full_norm, leader_pt.norm_title, leader_pt.qualifier
                )
            }
        } else {
            format!(
                "track::{}::{}::{}",
                leader_pt.artist_profile.full_norm, leader_pt.norm_title, leader_pt.qualifier
            )
        };
        let group_key = disambiguate_group_key(base_key, &members[0].track.id, &mut used_group_keys);

        track_groups.push(DedupTrackGroup {
            group_key,
            display_title,
            display_artist,
            match_kind,
            similarity,
            recoverable_bytes: group_recoverable,
            members,
        });
    }

    // Sort groups descending: recoverable_bytes -> members.len() -> similarity -> group_key
    track_groups.sort_by(|a, b| {
        b.recoverable_bytes
            .cmp(&a.recoverable_bytes)
            .then_with(|| b.members.len().cmp(&a.members.len()))
            .then_with(|| b.similarity.total_cmp(&a.similarity))
            .then_with(|| a.group_key.cmp(&b.group_key))
    });

    let mut track_recoverable_bytes: u64 = non_kept_standalone_paths.values().copied().sum();
    for (bkey, non_kept_cnt) in non_kept_shared_counts {
        let total_cnt = backing_track_counts.get(&bkey).copied().unwrap_or(0);
        if total_cnt > 0 && non_kept_cnt >= total_cnt {
            if let Some(&phys) = shared_physical_lookup.get(&bkey) {
                track_recoverable_bytes = track_recoverable_bytes.saturating_add(phys);
            }
        }
    }

    Ok((track_groups, track_recoverable_bytes))
}

fn merge_canonical_track_bucket(
    bucket: &mut [usize],
    tracks: &[PreparedTrack],
    max_dur_delta: f64,
    require_one_unknown_artist: bool,
    uf: &mut DisjointSet,
    spanning_edges: &mut Vec<SpanningEdge>,
) {
    // Sort by duration ascending so positive-duration items only compare within a narrow sliding window (`O(K log K)`).
    bucket.sort_by(|&a, &b| {
        tracks[a]
            .dur_secs
            .total_cmp(&tracks[b].dur_secs)
            .then_with(|| tracks[a].track.id.cmp(&tracks[b].track.id))
    });

    let mut zero_dur_indices: Vec<usize> = Vec::new();
    let mut pos_dur_indices: Vec<usize> = Vec::new();
    for &idx in bucket.iter() {
        if tracks[idx].dur_secs <= 0.0 {
            zero_dur_indices.push(idx);
        } else {
            pos_dur_indices.push(idx);
        }
    }

    // 1. Sliding window over positive-duration tracks
    for start in 0..pos_dur_indices.len() {
        let i = pos_dur_indices[start];
        let ti = &tracks[i];
        for &j in &pos_dur_indices[(start + 1)..] {
            let tj = &tracks[j];
            if tj.dur_secs - ti.dur_secs > max_dur_delta {
                break;
            }
            if require_one_unknown_artist
                && !ti.artist_profile.is_unknown
                && !tj.artist_profile.is_unknown
            {
                continue;
            }
            if uf.union(i, j) {
                spanning_edges.push(SpanningEdge {
                    a: i,
                    origin: MergeOrigin::CanonicalMeta,
                    similarity: 1.0,
                });
            }
        }
    }

    // 2. Tracks with missing/zero duration (e.g. unprobed metadata rows)
    if !zero_dur_indices.is_empty() && !require_one_unknown_artist {
        let anchor = zero_dur_indices[0];
        for &z in &zero_dur_indices[1..] {
            if uf.union(anchor, z) {
                spanning_edges.push(SpanningEdge {
                    a: anchor,
                    origin: MergeOrigin::CanonicalMeta,
                    similarity: 1.0,
                });
            }
        }
        if let Some(&first_pos) = pos_dur_indices.first() {
            if uf.union(anchor, first_pos) {
                spanning_edges.push(SpanningEdge {
                    a: anchor,
                    origin: MergeOrigin::CanonicalMeta,
                    similarity: 1.0,
                });
            }
        }
    } else if zero_dur_indices.len() >= 2 && require_one_unknown_artist {
        for pos_a in 0..zero_dur_indices.len() {
            let i = zero_dur_indices[pos_a];
            for &j in &zero_dur_indices[(pos_a + 1)..] {
                if !tracks[i].artist_profile.is_unknown && !tracks[j].artist_profile.is_unknown {
                    continue;
                }
                if uf.union(i, j) {
                    spanning_edges.push(SpanningEdge {
                        a: i,
                        origin: MergeOrigin::CanonicalMeta,
                        similarity: 1.0,
                    });
                }
            }
        }
    }
}

fn max_positive_duration_spread(
    members: &[(usize, DedupTrackMember)],
    tracks: &[PreparedTrack],
) -> f64 {
    let mut min_d = f64::INFINITY;
    let mut max_d = 0.0_f64;
    let mut count = 0usize;
    for (idx, _) in members {
        let d = tracks[*idx].dur_secs;
        if d > 0.0 {
            min_d = min_d.min(d);
            max_d = max_d.max(d);
            count += 1;
        }
    }
    if count >= 2 {
        (max_d - min_d).max(0.0)
    } else {
        0.0
    }
}

fn cluster_library_albums<F>(
    albums: Vec<LocalAlbum>,
    tracks: &[PreparedTrack],
    include_similar: bool,
    cancel: &DedupScanCancelToken,
    on_progress: &F,
) -> AppResult<(Vec<DedupAlbumGroup>, u64)>
where
    F: Fn(DedupScanProgressEvent),
{
    let m = albums.len();
    if m < 2 {
        return Ok((Vec::new(), 0));
    }

    let total_u32 = tracks.len().min(u32::MAX as usize) as u32;
    let all_folder_keys: HashMap<String, String> = albums
        .iter()
        .map(|a| (fast_lexical_path_key(&a.folder_path), a.id.clone()))
        .filter(|(k, _)| !k.is_empty())
        .collect();

    // Aggregate track backing bytes & normalized track title sets per album_id in O(T)
    let mut album_backing_files: HashMap<&str, HashMap<&str, u64>> = HashMap::with_capacity(m);
    let mut album_track_titles: HashMap<&str, HashSet<String>> = HashMap::with_capacity(m);

    for pt in tracks {
        let aid = pt.track.album_id.as_str();
        if !pt.backing_key.is_empty() && pt.physical_bytes > 0 {
            album_backing_files
                .entry(aid)
                .or_default()
                .insert(pt.backing_key.as_str(), pt.physical_bytes);
        }
        if !pt.norm_title.is_empty() {
            let key = if pt.qualifier.is_empty() {
                pt.norm_title.clone()
            } else {
                format!("{}::{}", pt.norm_title, pt.qualifier)
            };
            album_track_titles.entry(aid).or_default().insert(key);
        }
    }

    struct PreparedAlbum {
        album: LocalAlbum,
        artist_profile: ArtistProfile,
        norm_title: String,
        qualifier: String,
        quality_score: u64,
        total_bytes: u64,
        track_titles: HashSet<String>,
        folder_key: String,
    }

    let mut prepared_albums: Vec<PreparedAlbum> = Vec::with_capacity(m);
    for album in albums {
        let artist_profile = normalize_artist_profile(&album.artist);
        let (raw_norm_title, qualifier) = normalize_title_and_qualifier(&album.title);
        let norm_title =
            strip_redundant_leading_artist(&raw_norm_title, &artist_profile.full_norm);
        let quality_score = compute_audiophile_album_quality_score(&album);

        let track_sum_bytes: u64 = album_backing_files
            .get(album.id.as_str())
            .map(|files| files.values().copied().sum())
            .unwrap_or(0);
        let total_bytes = if track_sum_bytes > 0 {
            track_sum_bytes
        } else {
            measure_album_folder_audio_bytes(&album, &all_folder_keys)
        };

        let track_titles = album_track_titles
            .remove(album.id.as_str())
            .unwrap_or_default();
        let folder_key = fast_lexical_path_key(&album.folder_path);

        prepared_albums.push(PreparedAlbum {
            album,
            artist_profile,
            norm_title,
            qualifier,
            quality_score,
            total_bytes,
            track_titles,
            folder_key,
        });
    }

    let mut uf = DisjointSet::new(m);
    let mut spanning_edges: Vec<SpanningEdge> = Vec::new();

    // Step 1: Exact (norm_artist, norm_title, qualifier)
    let mut exact_buckets: HashMap<(String, String, String), Vec<usize>> =
        HashMap::with_capacity(m);
    for (idx, pa) in prepared_albums.iter().enumerate() {
        if pa.norm_title.is_empty() {
            continue;
        }
        exact_buckets
            .entry((
                pa.artist_profile.full_norm.clone(),
                pa.norm_title.clone(),
                pa.qualifier.clone(),
            ))
            .or_default()
            .push(idx);
    }

    for (_key, bucket) in exact_buckets {
        if bucket.len() < 2 {
            continue;
        }
        let anchor = bucket[0];
        for &other in &bucket[1..] {
            if uf.union(anchor, other) {
                spanning_edges.push(SpanningEdge {
                    a: anchor,
                    origin: MergeOrigin::CanonicalMeta,
                    similarity: 1.0,
                });
            }
        }
    }

    // Step 2: Similar Album Scan (when include_similar == true)
    if include_similar {
        check_cancel(cancel, on_progress, total_u32, total_u32)?;
        let mut album_blocks: HashMap<String, Vec<usize>> = HashMap::with_capacity(m * 2);
        for (idx, pa) in prepared_albums.iter().enumerate() {
            if pa.norm_title.is_empty() {
                continue;
            }
            if !pa.artist_profile.is_unknown && !pa.artist_profile.full_norm.is_empty() {
                album_blocks
                    .entry(format!("a::{}::{}", pa.qualifier, pa.artist_profile.full_norm))
                    .or_default()
                    .push(idx);
            }
            if !pa.artist_profile.is_unknown && !pa.artist_profile.primary_artist.is_empty() {
                album_blocks
                    .entry(format!(
                        "p::{}::{}",
                        pa.qualifier, pa.artist_profile.primary_artist
                    ))
                    .or_default()
                    .push(idx);
            }
            album_blocks
                .entry(format!("t::{}::{}", pa.qualifier, pa.norm_title))
                .or_default()
                .push(idx);
        }

        let mut tested: HashSet<(usize, usize)> = HashSet::new();
        for (_bkey, indices) in album_blocks {
            if indices.len() < 2 || indices.len() > MAX_FUZZY_BUCKET_LEN {
                continue;
            }
            for pos_a in 0..indices.len() {
                let i = indices[pos_a];
                for &j in &indices[(pos_a + 1)..] {
                    let pair = if i < j { (i, j) } else { (j, i) };
                    if pair.0 == pair.1 || !tested.insert(pair) {
                        continue;
                    }
                    if uf.find(i) == uf.find(j) {
                        continue;
                    }

                    let aa = &prepared_albums[i];
                    let ab = &prepared_albums[j];
                    if aa.qualifier != ab.qualifier {
                        continue;
                    }
                    if has_conflicting_number_tokens(&aa.norm_title, &ab.norm_title) {
                        continue;
                    }

                    let artist_sim =
                        compute_artist_similarity(&aa.artist_profile, &ab.artist_profile);
                    let one_artist_unknown =
                        aa.artist_profile.is_unknown || ab.artist_profile.is_unknown;
                    let title_sim = text_similarity(&aa.norm_title, &ab.norm_title);
                    let track_jaccard =
                        compute_tracklist_jaccard(&aa.track_titles, &ab.track_titles);

                    let artist_ok = artist_sim >= 0.70 || (one_artist_unknown && track_jaccard >= 0.65);
                    if !artist_ok {
                        continue;
                    }
                    if title_sim < 0.84 && track_jaccard < 0.65 {
                        continue;
                    }

                    let raw_sim = title_sim.max(track_jaccard);
                    let sim = (((raw_sim * 100.0).round() / 100.0).clamp(0.84, 0.97)) as f32;
                    if uf.union(i, j) {
                        spanning_edges.push(SpanningEdge {
                            a: i,
                            origin: MergeOrigin::Similar,
                            similarity: sim,
                        });
                    }
                }
            }
        }
    }

    let mut components: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for idx in 0..m {
        let root = uf.find(idx);
        components.entry(root).or_default().push(idx);
    }

    let mut similar_by_root: HashMap<usize, f32> = HashMap::new();
    for edge in spanning_edges {
        if edge.origin == MergeOrigin::Similar {
            let root = uf.find(edge.a);
            similar_by_root
                .entry(root)
                .and_modify(|prev| *prev = prev.min(edge.similarity))
                .or_insert(edge.similarity);
        }
    }

    let mut used_group_keys: HashSet<String> = HashSet::new();
    let mut album_groups: Vec<DedupAlbumGroup> = Vec::new();

    for (root, indices) in components {
        if indices.len() < 2 {
            continue;
        }

        let mut editions_with_idx: Vec<(usize, DedupAlbumMember)> = indices
            .into_iter()
            .map(|idx| {
                let pa = &prepared_albums[idx];
                (
                    idx,
                    DedupAlbumMember {
                        album: pa.album.clone(),
                        quality_score: pa.quality_score,
                        total_bytes: pa.total_bytes,
                        recommended_keep: false,
                    },
                )
            })
            .collect();

        // 4.e) Rank descending: (quality_score, total_bytes, is_favorite, cover_path.is_some(), added_at)
        editions_with_idx.sort_by(|(_, a), (_, b)| {
            let a_cov = a
                .album
                .cover_path
                .as_deref()
                .is_some_and(|p| !p.trim().is_empty());
            let b_cov = b
                .album
                .cover_path
                .as_deref()
                .is_some_and(|p| !p.trim().is_empty());
            b.quality_score
                .cmp(&a.quality_score)
                .then_with(|| b.total_bytes.cmp(&a.total_bytes))
                .then_with(|| b.album.is_favorite.cmp(&a.album.is_favorite))
                .then_with(|| b_cov.cmp(&a_cov))
                .then_with(|| b.album.added_at.cmp(&a.album.added_at))
                .then_with(|| a.album.id.cmp(&b.album.id))
        });

        if let Some((_, best)) = editions_with_idx.first_mut() {
            best.recommended_keep = true;
        }

        let leader_pa = &prepared_albums[editions_with_idx[0].0];
        let kept_folder_key = &leader_pa.folder_key;

        let mut seen_non_kept_folders: HashSet<String> = HashSet::new();
        let mut recoverable_bytes: u64 = 0;
        for (orig_idx, ed) in &editions_with_idx {
            if !ed.recommended_keep {
                let fkey = &prepared_albums[*orig_idx].folder_key;
                if fkey.is_empty()
                    || (fkey != kept_folder_key && seen_non_kept_folders.insert(fkey.clone()))
                {
                    recoverable_bytes = recoverable_bytes.saturating_add(ed.total_bytes);
                }
            }
        }

        let editions: Vec<DedupAlbumMember> =
            editions_with_idx.into_iter().map(|(_, e)| e).collect();

        let (match_kind, similarity) = if let Some(&sim) = similar_by_root.get(&root) {
            ("similar".to_string(), sim.clamp(0.84, 0.97))
        } else if editions
            .iter()
            .any(|e| e.quality_score != editions[0].quality_score)
        {
            ("upgrade".to_string(), 0.98_f32)
        } else {
            ("exact".to_string(), 1.0_f32)
        };

        let normalized_title = leader_pa.norm_title.clone();
        let display_title = editions[0].album.title.clone();
        let artist = editions
            .iter()
            .map(|e| e.album.artist.trim())
            .find(|a| !a.is_empty() && !is_unknown_artist_str(a))
            .unwrap_or_else(|| editions[0].album.artist.trim())
            .to_string();

        let base_key = format!(
            "album::{}::{}::{}",
            leader_pa.artist_profile.full_norm, normalized_title, leader_pa.qualifier
        );
        let group_key =
            disambiguate_group_key(base_key, &editions[0].album.id, &mut used_group_keys);

        album_groups.push(DedupAlbumGroup {
            group_key,
            normalized_title,
            display_title,
            artist,
            match_kind,
            similarity,
            recoverable_bytes,
            editions,
        });
    }

    album_groups.sort_by(|a, b| {
        b.recoverable_bytes
            .cmp(&a.recoverable_bytes)
            .then_with(|| b.editions.len().cmp(&a.editions.len()))
            .then_with(|| b.similarity.total_cmp(&a.similarity))
            .then_with(|| a.group_key.cmp(&b.group_key))
    });

    let album_recoverable_bytes: u64 = album_groups.iter().map(|g| g.recoverable_bytes).sum();
    Ok((album_groups, album_recoverable_bytes))
}

fn find_matching_keep_album_track<'a>(
    del_track: &LocalTrack,
    keep_tracks: &'a [(String, String, &'a LocalTrack)],
) -> Option<&'a LocalTrack> {
    let (del_norm, del_qual) = normalize_title_and_qualifier(&del_track.title);
    let del_dur = clean_duration(del_track.duration_secs);

    // 1. Exact (norm_title, qualifier), preferring identical (disc_no, track_no)
    if !del_norm.is_empty() {
        let mut exact_hit: Option<&LocalTrack> = None;
        for (k_norm, k_qual, kt) in keep_tracks {
            if k_norm == &del_norm && k_qual == &del_qual {
                if kt.disc_no == del_track.disc_no && kt.track_no == del_track.track_no {
                    return Some(*kt);
                }
                if exact_hit.is_none() {
                    exact_hit = Some(*kt);
                }
            }
        }
        if exact_hit.is_some() {
            return exact_hit;
        }

        // 2. High-confidence fuzzy title match with identical qualifier
        let mut best_fuzzy: Option<(f64, &LocalTrack)> = None;
        for (k_norm, k_qual, kt) in keep_tracks {
            if k_qual != &del_qual || k_norm.is_empty() {
                continue;
            }
            if has_conflicting_number_tokens(&del_norm, k_norm) {
                continue;
            }
            let sim = text_similarity(&del_norm, k_norm);
            if sim >= 0.85 {
                let replace = match best_fuzzy {
                    None => true,
                    Some((prev_sim, _)) => sim > prev_sim,
                };
                if replace {
                    best_fuzzy = Some((sim, *kt));
                }
            }
        }
        if let Some((_, kt)) = best_fuzzy {
            return Some(kt);
        }
    }

    // 3. Same (disc_no, track_no) with compatible duration & qualifier
    for (_k_norm, k_qual, kt) in keep_tracks {
        if kt.disc_no == del_track.disc_no && kt.track_no == del_track.track_no && k_qual == &del_qual
        {
            let k_dur = clean_duration(kt.duration_secs);
            if del_dur <= 0.0 || k_dur <= 0.0 || (del_dur - k_dur).abs() <= 6.0 {
                return Some(*kt);
            }
        }
    }

    None
}

// ============================================================================
// Normalization, CJK Variant Folding & Version-Qualifier Safety Guard
// ============================================================================

/// Fast `O(1)` BMP lookup table mapping Traditional Chinese & Japanese Shinjitai characters
/// to canonical Simplified Chinese codepoints (`U+0000..=U+FFFF`).
static CJK_FOLD_BMP: Lazy<Box<[u16]>> = Lazy::new(|| {
    let mut table = vec![0u16; 65536].into_boxed_slice();
    for (idx, slot) in table.iter_mut().enumerate() {
        *slot = idx as u16;
    }
    for &(from, to) in CJK_VARIANT_PAIRS {
        let f = from as u32;
        let t = to as u32;
        if f <= 0xFFFF && t <= 0xFFFF {
            table[f as usize] = t as u16;
        }
    }
    table
});

const CJK_VARIANT_PAIRS: &[(char, char)] = &[
    // Core brief requirements & high-frequency artist/title CJK Traditional + Shinjitai variants
    ('倫', '伦'),
    ('恵', '惠'),
    ('陳', '陈'),
    ('鄧', '邓'),
    ('麗', '丽'),
    ('張', '张'),
    ('國', '国'),
    ('榮', '荣'),
    ('譚', '谭'),
    ('詠', '咏'),
    ('龍', '龙'),
    ('樂', '乐'),
    ('楽', '乐'),
    ('愛', '爱'),
    ('戀', '恋'),
    ('風', '风'),
    ('夢', '梦'),
    ('語', '语'),
    ('選', '选'),
    ('輯', '辑'),
    ('島', '岛'),
    ('嶋', '岛'),
    ('桜', '樱'),
    ('櫻', '樱'),
    ('沢', '泽'),
    ('澤', '泽'),
    ('浜', '滨'),
    ('濱', '滨'),
    // Prolific Mandarin / Cantonese / Japanese audiophile artists & titles
    ('傑', '杰'),
    ('學', '学'),
    ('劉', '刘'),
    ('華', '华'),
    ('艷', '艳'),
    ('豔', '艳'),
    ('謝', '谢'),
    ('鋒', '锋'),
    ('憶', '忆'),
    ('蓮', '莲'),
    ('齊', '齐'),
    ('賢', '贤'),
    ('費', '费'),
    ('羅', '罗'),
    ('盧', '卢'),
    ('達', '达'),
    ('黃', '黄'),
    ('駒', '驹'),
    ('蘇', '苏'),
    ('綠', '绿'),
    ('孫', '孙'),
    ('靜', '静'),
    ('蕭', '萧'),
    ('騰', '腾'),
    ('亞', '亚'),
    ('軒', '轩'),
    ('楊', '杨'),
    ('鄭', '郑'),
    ('許', '许'),
    ('關', '关'),
    ('葉', '叶'),
    ('鄺', '邝'),
    ('雲', '云'),
    ('呂', '吕'),
    ('趙', '赵'),
    ('傳', '传'),
    ('伝', '传'),
    ('恆', '恒'),
    ('實', '实'),
    ('実', '实'),
    ('倉', '仓'),
    ('歩', '步'),
    ('讓', '让'),
    ('譲', '让'),
    ('徳', '德'),
    ('進', '进'),
    ('帶', '带'),
    ('帯', '带'),
    ('謙', '谦'),
    ('強', '强'),
    ('嫻', '娴'),
    ('樺', '桦'),
    ('葦', '苇'),
    ('韓', '韩'),
    ('寶', '宝'),
    ('儀', '仪'),
    ('瑪', '玛'),
    ('鵬', '鹏'),
    ('龔', '龚'),
    ('閻', '阎'),
    ('維', '维'),
    ('蔣', '蒋'),
    ('為', '为'),
    ('爲', '为'),
    ('會', '会'),
    ('場', '场'),
    ('現', '现'),
    ('粵', '粤'),
    ('臺', '台'),
    ('灣', '湾'),
    ('專', '专'),
    ('紀', '纪'),
    ('錄', '录'),
    ('録', '录'),
    ('響', '响'),
    ('發', '发'),
    ('発', '发'),
    ('髮', '发'),
    ('燒', '烧'),
    ('試', '试'),
    ('聽', '听'),
    ('聴', '听'),
    ('聲', '声'),
    ('韻', '韵'),
    ('歲', '岁'),
    ('歳', '岁'),
    ('時', '时'),
    ('間', '间'),
    ('開', '开'),
    ('門', '门'),
    ('問', '问'),
    ('聞', '闻'),
    ('見', '见'),
    ('觀', '观'),
    ('観', '观'),
    ('視', '视'),
    ('覺', '觉'),
    ('覚', '觉'),
    ('親', '亲'),
    ('歡', '欢'),
    ('歓', '欢'),
    ('傷', '伤'),
    ('難', '难'),
    ('離', '离'),
    ('遠', '远'),
    ('長', '长'),
    ('東', '东'),
    ('紅', '红'),
    ('藍', '蓝'),
    ('黒', '黑'),
    ('銀', '银'),
    ('鐵', '铁'),
    ('鋼', '钢'),
    ('協', '协'),
    ('詞', '词'),
    ('詩', '诗'),
    ('畫', '画'),
    ('書', '书'),
    ('寫', '写'),
    ('讀', '读'),
    ('說', '说'),
    ('説', '说'),
    ('話', '话'),
    ('請', '请'),
    ('誰', '谁'),
    ('識', '识'),
    ('認', '认'),
    ('記', '记'),
    ('懷', '怀'),
    ('懐', '怀'),
    ('動', '动'),
    ('靈', '灵'),
    ('霊', '灵'),
    ('體', '体'),
    ('頭', '头'),
    ('臉', '脸'),
    ('淚', '泪'),
    ('飛', '飞'),
    ('鳥', '鸟'),
    ('魚', '鱼'),
    ('馬', '马'),
    ('車', '车'),
    ('鎮', '镇'),
    ('鄉', '乡'),
    ('園', '园'),
    ('樹', '树'),
    ('霧', '雾'),
    ('電', '电'),
    ('陽', '阳'),
    ('陰', '阴'),
    ('曉', '晓'),
    ('暁', '晓'),
    ('節', '节'),
    ('運', '运'),
    ('緣', '缘'),
    ('縁', '缘'),
    ('無', '无'),
    ('虛', '虚'),
    ('對', '对'),
    ('対', '对'),
    ('錯', '错'),
    ('壞', '坏'),
    ('壊', '坏'),
    ('醜', '丑'),
    ('惡', '恶'),
    ('悪', '恶'),
    ('舊', '旧'),
    ('宮', '宫'),
    ('樓', '楼'),
    ('閣', '阁'),
    ('橋', '桥'),
    ('廟', '庙'),
    ('鐘', '钟'),
    ('簫', '箫'),
    ('箏', '筝'),
    ('團', '团'),
    ('団', '团'),
    ('隊', '队'),
    ('獨', '独'),
    ('純', '纯'),
    ('創', '创'),
    ('編', '编'),
    ('數', '数'),
    ('擬', '拟'),
    ('膠', '胶'),
    ('盤', '盘'),
    ('際', '际'),
    ('歐', '欧'),
    ('漢', '汉'),
    ('當', '当'),
    ('搖', '摇'),
    ('滾', '滚'),
    ('調', '调'),
    ('謠', '谣'),
    ('輕', '轻'),
    ('遊', '游'),
    ('戲', '戏'),
    ('戯', '戏'),
    ('兒', '儿'),
    ('禪', '禅'),
    ('來', '来'),
    ('歸', '归'),
    ('帰', '归'),
    ('還', '还'),
    ('轉', '转'),
    ('転', '转'),
    ('願', '愿'),
    ('壽', '寿'),
    ('財', '财'),
    ('貴', '贵'),
    ('貧', '贫'),
    ('窮', '穷'),
    ('鹹', '咸'),
    ('熱', '热'),
    ('溫', '温'),
    ('涼', '凉'),
    ('塵', '尘'),
    ('鑽', '钻'),
    ('鏈', '链'),
    ('環', '环'),
    ('劍', '剑'),
    ('剣', '剑'),
    ('槍', '枪'),
    ('戰', '战'),
    ('戦', '战'),
    ('爭', '争'),
    ('勝', '胜'),
    ('敗', '败'),
    ('俠', '侠'),
    ('滄', '沧'),
    ('棧', '栈'),
    ('簡', '简'),
    ('單', '单'),
    ('単', '单'),
    ('捲', '卷'),
    ('雙', '双'),
    ('殤', '殇'),
    ('楓', '枫'),
    ('後', '后'),
    ('擱', '搁'),
    ('淺', '浅'),
    ('軌', '轨'),
    ('跡', '迹'),
    ('斷', '断'),
    ('約', '约'),
    ('蘭', '兰'),
    ('煙', '烟'),
    ('顏', '颜'),
    ('偉', '伟'),
    ('氣', '气'),
    ('気', '气'),
    ('誇', '夸'),
    ('絲', '丝'),
    ('掛', '挂'),
    ('輪', '轮'),
    ('講', '讲'),
    ('闋', '阕'),
    ('償', '偿'),
    ('繼', '继'),
    ('續', '续'),
    ('過', '过'),
    ('闊', '阔'),
    ('輝', '辉'),
    ('猶', '犹'),
    ('萬', '万'),
    ('與', '与'),
    ('兩', '两'),
    ('嚴', '严'),
    ('喪', '丧'),
    ('豐', '丰'),
    ('臨', '临'),
    ('舉', '举'),
    ('義', '义'),
    ('習', '习'),
    ('買', '买'),
    ('亂', '乱'),
    ('乾', '干'),
    ('產', '产'),
    ('畝', '亩'),
    ('億', '亿'),
    ('僅', '仅'),
    ('從', '从'),
    ('們', '们'),
    ('眾', '众'),
    ('優', '优'),
    ('夥', '伙'),
    ('傘', '伞'),
    ('偽', '伪'),
    ('餘', '余'),
    ('價', '价'),
    ('側', '侧'),
    ('偵', '侦'),
    ('僑', '侨'),
    ('儂', '侬'),
    ('係', '系'),
    ('倆', '俩'),
    ('個', '个'),
    ('倖', '幸'),
    ('倣', '仿'),
    ('値', '值'),
    ('備', '备'),
    ('傢', '家'),
    ('傭', '佣'),
    ('債', '债'),
    ('傾', '倾'),
    ('僕', '仆'),
    ('僥', '侥'),
    ('儉', '俭'),
    ('儔', '俦'),
    ('儕', '侪'),
    ('儘', '尽'),
    ('儲', '储'),
    ('儷', '俪'),
    ('儺', '傩'),
    ('兌', '兑'),
    ('黨', '党'),
    ('內', '内'),
    ('冊', '册'),
    ('軍', '军'),
    ('農', '农'),
    ('塚', '冢'),
    ('沖', '冲'),
    ('決', '决'),
    ('況', '况'),
    ('凍', '冻'),
    ('淨', '净'),
    ('減', '减'),
    ('湊', '凑'),
    ('凜', '凛'),
    ('幾', '几'),
    ('鳳', '凤'),
    ('憑', '凭'),
    ('凱', '凯'),
    ('擊', '击'),
    ('鑿', '凿'),
    ('芻', '刍'),
    ('則', '则'),
    ('剛', '刚'),
    ('刪', '删'),
    ('別', '别'),
    ('剮', '剐'),
    ('劑', '剂'),
    ('剎', '刹'),
    ('剝', '剥'),
    ('劇', '剧'),
    ('剷', '铲'),
    ('劃', '划'),
    ('劊', '刽'),
    ('勸', '劝'),
    ('辦', '办'),
    ('務', '务'),
    ('勵', '励'),
    ('勁', '劲'),
    ('勞', '劳'),
    ('勢', '势'),
    ('勳', '勋'),
];

#[inline]
pub(crate) fn fold_cjk_and_fullwidth(raw: &str) -> String {
    let decoded = decode_html_entities(raw);
    let mut out = String::with_capacity(decoded.len());
    for ch in decoded.chars() {
        let mapped = match ch {
            '\u{3000}' | '\t' | '\r' | '\n' => ' ',
            '\u{FF01}'..='\u{FF5E}' => char::from_u32((ch as u32) - 0xFEE0).unwrap_or(ch),
            '【' | '〔' | '〖' => '[',
            '】' | '〕' | '〗' => ']',
            '﹙' => '(',
            '﹚' => ')',
            '《' | '〈' => '<',
            '》' | '〉' => '>',
            '“' | '”' | '〃' => '"',
            '‘' | '’' | '′' | '`' => '\'',
            '–' | '—' | '―' | '−' | '‐' | '‑' => '-',
            '·' | '・' | '•' => ' ',
            '、' => ',',
            _ => {
                let cp = ch as u32;
                if (0x2E80..=0xFAFF).contains(&cp) {
                    char::from_u32(CJK_FOLD_BMP[cp as usize] as u32).unwrap_or(ch)
                } else {
                    ch
                }
            }
        };
        if mapped.is_ascii() {
            out.push(mapped.to_ascii_lowercase());
        } else {
            for lc in mapped.to_lowercase() {
                out.push(lc);
            }
        }
    }
    out
}

static RE_LEADING_TRACK_NO: Lazy<Option<Regex>> = Lazy::new(|| {
    Regex::new(
        r"(?i)^\s*(?:(?:(?:cd|disc|disk)\s*\d{1,2}\s*[-_./\s]\s*\d{1,3}|[0-9]{1,2}\s*[-_]\s*[0-9]{2,3}|\[\s*\d{1,3}\s*\]|\(\s*\d{1,3}\s*\)|track\s*\d{1,3})\s*(?:[-_.:)\]\s]+)|[0-9]{1,3}\s*[._:]\s*|[0-9]{1,3}\s+-\s+|0[0-9]\s*-\s*|0[0-9]\s+)(.+)$",
    )
    .ok()
});

static RE_BRACKET_SEGMENT: Lazy<Option<Regex>> =
    Lazy::new(|| Regex::new(r"\(([^()]*)\)|\[([^\[\]]*)\]|\{([^{}]*)\}").ok());

static RE_FORMAT_OR_EDITION_NOISE: Lazy<Option<Regex>> = Lazy::new(|| {
    Regex::new(
        r"(?i)(?:\b(?:dsd\s*(?:1024|512|256|128|64)?|sacd|shm[-\s]?sacd|shm[-\s]?cd|xrcd(?:24|2)?|k2hd|uhqcd|hqcd|blu[-\s]?spec(?:\s*cd2?)?|mqa|flac|wav|wave|aiff|aif|alac|ape|wavpack|wv|mp3|aac|m4a|ogg|opus|wma|pcm|hi[-\s]?res|hires|lossless|remaster(?:ed)?(?:\s*\d{4})?|\d{4}\s*remaster(?:ed)?|deluxe\s+edition|expanded\s+edition|special\s+edition|anniversary\s+edition|collector'?s\s+edition|limited\s+edition|first\s+press|jp\s+press|\d{2}\s*[-/]\s*(?:44\.1|44|48|88\.2|88|96|176\.4|176|192|352\.8|352|384|705\.6|768)(?:\s*k(?:hz)?)?|(?:16|24|32)\s*[-]?\s*bit|(?:44\.1|44|48|88\.2|88|96|176\.4|176|192|352\.8|352|384|705\.6|768)\s*khz|(?:128|192|256|320)\s*k(?:bps)?)\b|(?:无损|高解析|母带版?|数字重制|数码重制|重制版|日首版|港首版|德首版|美首版|首版|日版|港版|台版|豪华版|典藏版))",
    )
    .ok()
});

static RE_TRAILING_QUALIFIER_SUFFIX: Lazy<Option<Regex>> = Lazy::new(|| {
    Regex::new(
        r"(?i)(?:(?:\s*[-/:|]\s*|\s+)(?:live(?:\s+(?:in|at|from)\b.*|\s*\d{2,4})?|in\s+concert|concert|unplugged|acoustic(?:\s+ver(?:sion)?\.?)?|instrumental|inst\.?|karaoke|off[-\s]?vocal|vocal\s+off|demo(?:\s+ver(?:sion)?\.?)?|remix|club\s+mix|radio\s+edit|japanese\s+ver(?:sion)?\.?|english\s+ver(?:sion)?\.?)|(?:\s*[-/:|]?\s*)(?:现场版|现场|演唱会版?|不插电版?|伴奏版?|纯音乐伴奏|卡拉ok版?|混音版|粤语版|粤语|国语版|国语|日语版|日文版|英语版|英文版))\s*$",
    )
    .ok()
});

static RE_ARTIST_SPLIT: Lazy<Option<Regex>> = Lazy::new(|| {
    Regex::new(
        r"(?i)(?:\s+(?:feat\.?|featuring|ft\.?|with|vs\.?|x|×|and)\s+|\s*[/&,;×]\s*)",
    )
    .ok()
});

static RE_KBPS_NUM: Lazy<Option<Regex>> =
    Lazy::new(|| Regex::new(r"(?i)(?:^|[^0-9])(\d{2,4})\s*k(?:bps)?(?:$|[^a-z0-9])").ok());

static RE_BADGE_PAIR: Lazy<Option<Regex>> = Lazy::new(|| {
    Regex::new(
        r"(?i)(?:^|[^0-9])(32|24|16)\s*(?:bit)?\s*[-_/]\s*(768|705\.6|384|352\.8|192|176\.4|96|88\.2|48|44\.1|44)",
    )
    .ok()
});

static RE_BADGE_BITS: Lazy<Option<Regex>> =
    Lazy::new(|| Regex::new(r"(?i)(?:^|[^0-9])(32|24|16)\s*[-]?\s*bit(?:$|[^a-z0-9])").ok());

static RE_BADGE_KHZ: Lazy<Option<Regex>> = Lazy::new(|| {
    Regex::new(
        r"(?i)(?:^|[^0-9.])(768|705\.6|384|352\.8|192|176\.4|96|88\.2|48|44\.1)\s*k(?:hz)?(?:$|[^a-z0-9])",
    )
    .ok()
});

fn extract_qualifiers_from_segment(seg: &str, tags: &mut BTreeMap<&'static str, ()>) {
    let s = seg.trim();
    if s.is_empty() {
        return;
    }

    if contains_word_or_phrase(s, &["live", "concert"])
        || s.contains("现场")
        || s.contains("演唱会")
        || s.contains("音乐会")
        || s.contains("武道馆")
    {
        tags.insert("live", ());
    }
    if contains_word_or_phrase(s, &["unplugged"]) || s.contains("不插电") {
        tags.insert("unplugged", ());
    }
    if contains_word_or_phrase(s, &["acoustic"]) {
        tags.insert("acoustic", ());
    }
    if contains_word_or_phrase(
        s,
        &[
            "instrumental",
            "inst",
            "karaoke",
            "off vocal",
            "off-vocal",
            "vocal off",
            "backing track",
        ],
    ) || s.contains("伴奏")
        || s.contains("卡拉ok")
        || s.contains("无人声")
    {
        tags.insert("instrumental", ());
    }
    if contains_word_or_phrase(s, &["demo"]) || s.contains("小样") {
        tags.insert("demo", ());
    }
    if contains_word_or_phrase(s, &["remix", "re-mix", "club mix", "extended mix", "bootleg"])
        || s.contains("混音")
        || s.contains("dj版")
    {
        tags.insert("remix", ());
    }
    if contains_word_or_phrase(s, &["radio edit", "radio ver", "radio version"]) {
        tags.insert("radio_edit", ());
    }
    if s.contains("粤语") || s.contains("广东话") || contains_word_or_phrase(s, &["cantonese"])
    {
        tags.insert("lang_yue", ());
    }
    if s.contains("国语") || s.contains("普通话") || contains_word_or_phrase(s, &["mandarin"])
    {
        tags.insert("lang_cmn", ());
    }
    if contains_word_or_phrase(s, &["japanese ver", "japanese version", "jp ver"])
        || s.contains("日语版")
        || s.contains("日文版")
    {
        tags.insert("lang_ja", ());
    }
    if contains_word_or_phrase(s, &["english ver", "english version", "eng ver"])
        || s.contains("英语版")
        || s.contains("英文版")
    {
        tags.insert("lang_en", ());
    }
}

fn contains_word_or_phrase(haystack: &str, phrases: &[&str]) -> bool {
    let bytes = haystack.as_bytes();
    for &phrase in phrases {
        if phrase.is_empty() {
            continue;
        }
        let mut search_from = 0usize;
        while search_from < haystack.len() && haystack.is_char_boundary(search_from) {
            let Some(tail) = haystack.get(search_from..) else {
                break;
            };
            let Some(rel) = tail.find(phrase) else {
                break;
            };
            let start = search_from + rel;
            let end = start + phrase.len();
            let left_ok =
                start == 0 || !bytes[start - 1].is_ascii_alphanumeric();
            let right_ok =
                end >= bytes.len() || !bytes[end].is_ascii_alphanumeric();
            if left_ok && right_ok {
                return true;
            }
            let step = haystack
                .get(start..)
                .and_then(|s| s.chars().next())
                .map_or(phrase.len().max(1), char::len_utf8);
            search_from = start + step;
        }
    }
    false
}

/// Normalize a track or album title into `(canonical_base_title, version_qualifier)`.
///
/// - Decodes HTML entities, folds fullwidth ASCII & CJK Traditional/Shinjitai variants.
/// - Strips leading track/disc numbers (`01.`, `1-02`, `CD1-03`).
/// - Extracts and isolates version qualifiers (`live`, `instrumental`, `acoustic`, `unplugged`,
///   `demo`, `remix`, `radio_edit`, `lang_yue`, `lang_cmn`, `lang_ja`, `lang_en`).
/// - Strips format/remaster/edition noise (`[24-96]`, `(Hi-Res)`, `[FLAC]`, `(Remastered 2023)`,
///   `SACD`, `XRCD`, `Deluxe Edition`).
pub(crate) fn normalize_title_and_qualifier(raw: &str) -> (String, String) {
    let folded = fold_cjk_and_fullwidth(raw);
    let trimmed = folded.trim();
    if trimmed.is_empty() {
        return (String::new(), String::new());
    }

    // Strip leading track numbers when remainder is non-empty
    let mut working = if let Some(caps) = RE_LEADING_TRACK_NO
        .as_ref()
        .and_then(|re| re.captures(trimmed))
    {
        let rest = caps.get(1).map(|m| m.as_str().trim()).unwrap_or("");
        if rest.is_empty() {
            trimmed.to_string()
        } else {
            rest.to_string()
        }
    } else {
        trimmed.to_string()
    };

    let mut qualifiers: BTreeMap<&'static str, ()> = BTreeMap::new();

    // Inspect and selectively strip bracketed segments `(...)` / `[...]` / `{...}`
    let mut rebuilt = String::with_capacity(working.len());
    let mut last_end = 0usize;
    let mut had_brackets = false;
    if let Some(re) = RE_BRACKET_SEGMENT.as_ref() {
        for caps in re.captures_iter(&working) {
            let Some(m) = caps.get(0) else {
                continue;
            };
            had_brackets = true;
            if let Some(before) = working.get(last_end..m.start()) {
                rebuilt.push_str(before);
            }
            let inner = caps
                .get(1)
                .or_else(|| caps.get(2))
                .or_else(|| caps.get(3))
                .map(|g| g.as_str().trim())
                .unwrap_or("");

            let before_q = qualifiers.len();
            extract_qualifiers_from_segment(inner, &mut qualifiers);
            let found_qualifier = qualifiers.len() > before_q
                || inner.eq_ignore_ascii_case("live")
                || inner.contains("伴奏")
                || inner.contains("现场");
            let is_noise = found_qualifier || is_bracket_format_or_edition_noise(inner);

            if is_noise {
                rebuilt.push(' ');
            } else {
                rebuilt.push(' ');
                rebuilt.push_str(inner);
                rebuilt.push(' ');
            }
            last_end = m.end();
        }
    }
    if had_brackets {
        if let Some(after) = working.get(last_end..) {
            rebuilt.push_str(after);
        }
        if !collapse_alnum_text(&rebuilt).is_empty() {
            working = rebuilt;
        }
    }

    // Extract & strip trailing unbracketed version qualifiers (`晴天 - Live`, `晴天 伴奏`, etc.)
    loop {
        let Some(m) = RE_TRAILING_QUALIFIER_SUFFIX
            .as_ref()
            .and_then(|re| re.find(&working))
        else {
            break;
        };
        let prefix = working.get(..m.start()).unwrap_or("").trim();
        if collapse_alnum_text(prefix).is_empty() {
            break;
        }
        extract_qualifiers_from_segment(m.as_str(), &mut qualifiers);
        working = prefix.to_string();
    }

    // Strip unbracketed audio format / remaster / edition keywords (`SACD`, `XRCD`, `Deluxe Edition`, etc.)
    let stripped_noise = match RE_FORMAT_OR_EDITION_NOISE.as_ref() {
        Some(re) => re.replace_all(&working, " "),
        None => std::borrow::Cow::Borrowed(working.as_str()),
    };
    let clean_base = collapse_alnum_text(&stripped_noise);
    let final_base = if clean_base.is_empty() {
        collapse_alnum_text(&working)
    } else {
        clean_base
    };

    let qualifier_str = qualifiers.keys().copied().collect::<Vec<_>>().join("+");
    (final_base, qualifier_str)
}

fn is_bracket_format_or_edition_noise(inner: &str) -> bool {
    let t = inner.trim();
    if t.is_empty() {
        return true;
    }
    if RE_FORMAT_OR_EDITION_NOISE
        .as_ref()
        .is_some_and(|re| re.is_match(t))
    {
        return true;
    }
    // Disc / CD markers like `(Disc 1)`, `[CD2]` are NOT noise if they distinguish Disc 1 vs Disc 2,
    // so keep `disc 1` / `cd 2` in the title to avoid merging multi-disc albums!
    // Pure year brackets like `(2023)` or `[1994]` on remasters:
    if t.len() == 4 && t.bytes().all(|b| b.is_ascii_digit()) {
        return true;
    }
    false
}

fn collapse_alnum_text(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut prev_space = true;
    for ch in input.chars() {
        if ch.is_alphanumeric() {
            out.push(ch);
            prev_space = false;
        } else if !prev_space {
            out.push(' ');
            prev_space = true;
        }
    }
    out.trim().to_string()
}

pub(crate) fn strip_redundant_leading_artist(norm_title: &str, norm_artist: &str) -> String {
    if norm_title.is_empty() || norm_artist.is_empty() {
        return norm_title.to_string();
    }
    if let Some(rest) = norm_title.strip_prefix(norm_artist) {
        let trimmed = rest.trim();
        if !trimmed.is_empty() && rest.starts_with(' ') {
            return trimmed.to_string();
        }
    }
    norm_title.to_string()
}

pub(crate) fn normalize_artist_profile(raw_artist: &str) -> ArtistProfile {
    let folded = fold_cjk_and_fullwidth(raw_artist);
    let cleaned_brackets = match RE_FORMAT_OR_EDITION_NOISE.as_ref() {
        Some(re) => re.replace_all(&folded, " "),
        None => std::borrow::Cow::Borrowed(folded.as_str()),
    };
    let mut entities: Vec<String> = Vec::new();
    if let Some(re) = RE_ARTIST_SPLIT.as_ref() {
        for part in re.split(&cleaned_brackets) {
            let norm = collapse_alnum_text(part);
            if !norm.is_empty() && !entities.contains(&norm) {
                entities.push(norm);
            }
        }
    } else {
        let norm = collapse_alnum_text(&cleaned_brackets);
        if !norm.is_empty() {
            entities.push(norm);
        }
    }

    let full_norm = collapse_alnum_text(&cleaned_brackets);
    let is_unknown = full_norm.is_empty() || is_unknown_artist_str(&full_norm);
    let primary_artist = entities
        .first()
        .cloned()
        .unwrap_or_else(|| full_norm.clone());

    ArtistProfile {
        full_norm,
        primary_artist,
        entities,
        is_unknown,
    }
}

pub(crate) fn is_unknown_artist_str(s: &str) -> bool {
    let folded = fold_cjk_and_fullwidth(s);
    let norm = collapse_alnum_text(&folded);
    matches!(
        norm.as_str(),
        ""
            | "unknown artist"
            | "unknown"
            | "未知歌手"
            | "未知艺人"
            | "未知艺术家"
            | "未知"
    )
}

pub(crate) fn is_generic_placeholder_title(norm_title: &str) -> bool {
    if norm_title.is_empty() || norm_title == "unknown" || norm_title == "unknown title" {
        return true;
    }
    if let Some(rest) = norm_title
        .strip_prefix("track")
        .or_else(|| norm_title.strip_prefix("audiotrack"))
    {
        let t = rest.trim();
        if !t.is_empty() && t.bytes().all(|b| b.is_ascii_digit()) {
            return true;
        }
    }
    false
}

pub(crate) fn is_specific_title_for_unknown_artist(norm_title: &str) -> bool {
    if is_generic_placeholder_title(norm_title) {
        return false;
    }
    let mut cjk_chars = 0usize;
    let mut latin_chars = 0usize;
    for ch in norm_title.chars() {
        if is_cjk_like_char(ch) {
            cjk_chars += 1;
        } else if ch.is_ascii_alphanumeric() || ch.is_alphabetic() {
            latin_chars += 1;
        }
    }
    cjk_chars >= 3 || latin_chars >= 6
}

#[inline]
fn is_cjk_like_char(ch: char) -> bool {
    let cp = ch as u32;
    (0x2E80..=0x9FFF).contains(&cp)
        || (0x3040..=0x30FF).contains(&cp)
        || (0xAC00..=0xD7AF).contains(&cp)
        || (0xF900..=0xFAFF).contains(&cp)
}

// ============================================================================
// Similarity Metrics (Character-2gram Dice + Token Jaccard) & Number Guards
// ============================================================================

pub(crate) fn text_similarity(a: &str, b: &str) -> f64 {
    if a == b {
        return if a.is_empty() { 0.0 } else { 1.0 };
    }
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }

    let dice = char_bigram_dice(a, b);
    let jaccard = token_and_cjk_jaccard(a, b);
    (0.65 * dice + 0.35 * jaccard).clamp(0.0, 1.0)
}

fn char_bigram_dice(a: &str, b: &str) -> f64 {
    let ca: Vec<char> = a.chars().filter(|c| !c.is_whitespace()).collect();
    let cb: Vec<char> = b.chars().filter(|c| !c.is_whitespace()).collect();
    if ca.is_empty() || cb.is_empty() {
        return 0.0;
    }
    if ca.len() == 1 || cb.len() == 1 {
        return if ca == cb { 1.0 } else { 0.0 };
    }

    let mut ga: Vec<(char, char)> = ca.windows(2).map(|w| (w[0], w[1])).collect();
    let mut gb: Vec<(char, char)> = cb.windows(2).map(|w| (w[0], w[1])).collect();
    ga.sort_unstable();
    gb.sort_unstable();

    let mut ia = 0usize;
    let mut ib = 0usize;
    let mut inter = 0usize;
    while ia < ga.len() && ib < gb.len() {
        match ga[ia].cmp(&gb[ib]) {
            std::cmp::Ordering::Equal => {
                inter += 1;
                ia += 1;
                ib += 1;
            }
            std::cmp::Ordering::Less => ia += 1,
            std::cmp::Ordering::Greater => ib += 1,
        }
    }

    (2.0 * (inter as f64)) / ((ga.len() + gb.len()) as f64)
}

fn token_and_cjk_jaccard(a: &str, b: &str) -> f64 {
    let mut ta = extract_hybrid_tokens(a);
    let mut tb = extract_hybrid_tokens(b);
    if ta.is_empty() || tb.is_empty() {
        return 0.0;
    }
    ta.sort_unstable();
    ta.dedup();
    tb.sort_unstable();
    tb.dedup();

    let mut ia = 0usize;
    let mut ib = 0usize;
    let mut inter = 0usize;
    while ia < ta.len() && ib < tb.len() {
        match ta[ia].cmp(&tb[ib]) {
            std::cmp::Ordering::Equal => {
                inter += 1;
                ia += 1;
                ib += 1;
            }
            std::cmp::Ordering::Less => ia += 1,
            std::cmp::Ordering::Greater => ib += 1,
        }
    }

    let union = ta.len() + tb.len() - inter;
    if union == 0 {
        0.0
    } else {
        (inter as f64) / (union as f64)
    }
}

fn extract_hybrid_tokens(s: &str) -> Vec<String> {
    let mut tokens: Vec<String> = Vec::new();
    for word in s.split_whitespace() {
        let chars: Vec<char> = word.chars().collect();
        let all_cjk = !chars.is_empty() && chars.iter().all(|&c| is_cjk_like_char(c));
        if all_cjk {
            if chars.len() <= 2 {
                tokens.push(word.to_string());
                for ch in chars {
                    tokens.push(ch.to_string());
                }
            } else {
                for win in chars.windows(2) {
                    let mut g = String::with_capacity(8);
                    g.push(win[0]);
                    g.push(win[1]);
                    tokens.push(g);
                }
            }
        } else {
            tokens.push(word.to_string());
        }
    }
    tokens
}

pub(crate) fn compute_artist_similarity(a: &ArtistProfile, b: &ArtistProfile) -> f64 {
    if a.is_unknown || b.is_unknown {
        return 0.0;
    }
    if a.full_norm == b.full_norm {
        return 1.0;
    }

    let mut best = text_similarity(&a.full_norm, &b.full_norm);

    // Same primary lead artist ("周杰伦" vs "周杰伦 feat. 费玉清", "Taylor Swift" vs "Taylor Swift & Ed Sheeran")
    if !a.primary_artist.is_empty() && a.primary_artist == b.primary_artist {
        best = best.max(0.88);
    }

    // Multi-artist entity overlap ("费玉清 / 周杰伦" vs "周杰伦")
    for ea in &a.entities {
        for eb in &b.entities {
            if ea == eb {
                best = best.max(0.85);
            } else {
                let esim = text_similarity(ea, eb);
                if esim >= 0.85 {
                    best = best.max(esim * 0.90);
                }
            }
        }
    }

    best.clamp(0.0, 1.0)
}

pub(crate) fn compute_tracklist_jaccard(a: &HashSet<String>, b: &HashSet<String>) -> f64 {
    if a.len() < 2 || b.len() < 2 {
        return 0.0;
    }
    let inter = a.intersection(b).count();
    let union = a.len() + b.len() - inter;
    if union == 0 {
        0.0
    } else {
        (inter as f64) / (union as f64)
    }
}

/// Prevent fuzzy merging of numbered volumes, discs, or classical movements
/// (e.g. `Op. 28 No. 1` vs `Op. 28 No. 2`, `Greatest Hits Vol. 1` vs `Vol. 2`, `CD 1` vs `CD 2`).
pub(crate) fn has_conflicting_number_tokens(a: &str, b: &str) -> bool {
    if a == b {
        return false;
    }
    let na = extract_sequence_numbers(a);
    let nb = extract_sequence_numbers(b);
    !na.is_empty() && !nb.is_empty() && na != nb
}

fn extract_sequence_numbers(s: &str) -> Vec<String> {
    let mut nums: Vec<String> = Vec::new();
    for tok in s.split_whitespace() {
        if tok.bytes().all(|b| b.is_ascii_digit()) {
            let trimmed = tok.trim_start_matches('0');
            nums.push(if trimmed.is_empty() {
                "0".to_string()
            } else {
                trimmed.to_string()
            });
            continue;
        }
        if let Some(roman_val) = parse_small_roman_token(tok) {
            nums.push(roman_val.to_string());
        }
    }
    nums
}

fn parse_small_roman_token(tok: &str) -> Option<u8> {
    match tok {
        "ii" => Some(2),
        "iii" => Some(3),
        "iv" => Some(4),
        "vi" => Some(6),
        "vii" => Some(7),
        "viii" => Some(8),
        "ix" => Some(9),
        _ => None,
    }
}

pub(crate) fn take_char_prefix(s: &str, max_chars: usize) -> String {
    s.chars()
        .filter(|c| !c.is_whitespace())
        .take(max_chars)
        .collect()
}

pub(crate) fn representative_title_shingles(norm_title: &str) -> Vec<String> {
    let compact: Vec<char> = norm_title.chars().filter(|c| !c.is_whitespace()).collect();
    if compact.is_empty() {
        return Vec::new();
    }
    if compact.len() <= 2 {
        return vec![compact.into_iter().collect()];
    }

    let mut out: Vec<String> = Vec::with_capacity(3);
    let positions = [0usize, (compact.len() - 2) / 2, compact.len() - 2];
    for pos in positions {
        let mut s = String::with_capacity(8);
        s.push(compact[pos]);
        s.push(compact[pos + 1]);
        if !out.contains(&s) {
            out.push(s);
        }
    }
    out
}

// ============================================================================
// File Fingerprinting, Format Helpers & Path Utilities
// ============================================================================

/// Fast 3-window MD5 content hash (`head 32 KiB` + `mid 32 KiB` + `tail 32 KiB` + exact byte length).
pub(crate) fn compute_three_window_md5(path: &Path) -> Option<(u64, [u8; 16])> {
    let mut f = File::open(path).ok()?;
    let file_len = f.metadata().ok()?.len();
    if file_len <= MIN_FINGERPRINT_FILE_BYTES {
        return None;
    }

    let mut hasher = Md5::new();
    hasher.update(file_len.to_le_bytes());

    let full_threshold = (FINGERPRINT_WINDOW_BYTES * 3) as u64;
    if file_len <= full_threshold {
        let mut buf = Vec::with_capacity(file_len as usize);
        f.read_to_end(&mut buf).ok()?;
        hasher.update(&buf);
    } else {
        let mut win = vec![0u8; FINGERPRINT_WINDOW_BYTES];

        // Head 32 KiB
        f.seek(SeekFrom::Start(0)).ok()?;
        f.read_exact(&mut win).ok()?;
        hasher.update(&win);

        // Middle 32 KiB
        let mid_offset = (file_len / 2).saturating_sub((FINGERPRINT_WINDOW_BYTES / 2) as u64);
        f.seek(SeekFrom::Start(mid_offset)).ok()?;
        f.read_exact(&mut win).ok()?;
        hasher.update(&win);

        // Tail 32 KiB
        let tail_offset = file_len - (FINGERPRINT_WINDOW_BYTES as u64);
        f.seek(SeekFrom::Start(tail_offset)).ok()?;
        f.read_exact(&mut win).ok()?;
        hasher.update(&win);
    }

    let raw = hasher.finalize();
    let mut digest = [0u8; 16];
    digest.copy_from_slice(&raw);
    Some((file_len, digest))
}

fn resolve_effective_format_upper(format: &str, file_path: &str) -> String {
    let trimmed = format.trim();
    if !trimmed.is_empty() && !trimmed.eq_ignore_ascii_case("audio") {
        return trimmed.to_ascii_uppercase();
    }
    Path::new(file_path)
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_uppercase())
        .unwrap_or_default()
}

fn is_dsd_format_or_rate(fmt_upper: &str, sample_rate: u32) -> bool {
    sample_rate >= 2_822_400
        || fmt_upper.contains("DSD")
        || fmt_upper.contains("DSF")
        || fmt_upper.contains("DFF")
        || fmt_upper.contains("SACD")
}

fn infer_dsd_sample_rate(fmt_upper: &str, sample_rate: u32) -> u32 {
    if sample_rate >= 2_822_400 {
        return sample_rate;
    }
    if fmt_upper.contains("1024") {
        45_158_400
    } else if fmt_upper.contains("512") {
        22_579_200
    } else if fmt_upper.contains("256") {
        11_289_600
    } else if fmt_upper.contains("128") {
        5_644_800
    } else {
        2_822_400
    }
}

fn is_lossless_pcm_format_label(fmt_upper: &str) -> bool {
    matches!(
        fmt_upper,
        "FLAC" | "WAV" | "WAVE" | "AIFF" | "AIF" | "ALAC" | "APE" | "WV" | "WAVPACK" | "PCM"
    ) || fmt_upper.contains("FLAC")
        || fmt_upper.contains("WAV")
        || fmt_upper.contains("AIFF")
        || fmt_upper.contains("ALAC")
        || fmt_upper.contains("APE")
        || fmt_upper.contains("PCM")
}

fn is_lossy_format_label(fmt_upper: &str) -> bool {
    if fmt_upper.contains("ALAC") {
        return false;
    }
    matches!(
        fmt_upper,
        "MP3" | "AAC" | "M4A" | "OGG" | "OPUS" | "WMA"
    ) || fmt_upper.contains("MP3")
        || fmt_upper.contains("AAC")
        || fmt_upper.contains("OGG")
        || fmt_upper.contains("OPUS")
        || fmt_upper.contains("WMA")
}

fn is_lossy_badge_label(badge_upper: &str) -> bool {
    if badge_upper.contains("ALAC") || badge_upper.contains("FLAC") || badge_upper.contains("WAV") {
        return false;
    }
    badge_upper.contains("MP3")
        || badge_upper.contains("AAC")
        || badge_upper.contains("M4A")
        || badge_upper.contains("OGG")
        || badge_upper.contains("OPUS")
        || badge_upper.contains("WMA")
}

fn is_lossless_badge_label(badge_upper: &str) -> bool {
    badge_upper.contains("FLAC")
        || badge_upper.contains("WAV")
        || badge_upper.contains("AIFF")
        || badge_upper.contains("AIF")
        || badge_upper.contains("ALAC")
        || badge_upper.contains("APE")
        || badge_upper.contains("WV")
        || badge_upper.contains("PCM")
        || badge_upper.contains("HI-RES")
        || badge_upper.contains("HIRES")
        || badge_upper.contains("MQA")
        || badge_upper.contains("XRCD")
        || badge_upper.contains("K2HD")
}

fn parse_kbps_from_badge(badge_upper: &str) -> Option<u32> {
    RE_KBPS_NUM
        .as_ref()
        .and_then(|re| re.captures(badge_upper))
        .and_then(|c| c.get(1))
        .and_then(|m| m.as_str().parse::<u32>().ok())
}

fn parse_pcm_bits_and_rate(badge_upper: &str) -> (u16, u32) {
    if let Some(caps) = RE_BADGE_PAIR
        .as_ref()
        .and_then(|re| re.captures(badge_upper))
    {
        let bits = caps
            .get(1)
            .and_then(|m| m.as_str().parse::<u16>().ok())
            .unwrap_or(0);
        let rate = caps
            .get(2)
            .map(|m| khz_token_to_hz(m.as_str()))
            .unwrap_or(0);
        return (bits, rate);
    }

    let bits = RE_BADGE_BITS
        .as_ref()
        .and_then(|re| re.captures(badge_upper))
        .and_then(|c| c.get(1))
        .and_then(|m| m.as_str().parse::<u16>().ok())
        .unwrap_or(0);
    let rate = RE_BADGE_KHZ
        .as_ref()
        .and_then(|re| re.captures(badge_upper))
        .and_then(|c| c.get(1))
        .map(|m| khz_token_to_hz(m.as_str()))
        .unwrap_or(0);
    (bits, rate)
}

fn khz_token_to_hz(tok: &str) -> u32 {
    match tok {
        "44" | "44.1" => 44_100,
        "48" => 48_000,
        "88.2" => 88_200,
        "96" => 96_000,
        "176.4" => 176_400,
        "192" => 192_000,
        "352.8" => 352_800,
        "384" => 384_000,
        "705.6" => 705_600,
        "768" => 768_000,
        _ => tok
            .parse::<f64>()
            .ok()
            .map(|v| (v * 1000.0).round() as u32)
            .unwrap_or(0),
    }
}

fn canonical_track_codec(track: &LocalTrack) -> String {
    let fmt = resolve_effective_format_upper(&track.format, &track.file_path);
    if is_dsd_format_or_rate(&fmt, track.sample_rate) {
        return format!("DSD:{}", infer_dsd_sample_rate(&fmt, track.sample_rate));
    }
    if fmt == "AIF" || fmt == "AIFF" {
        return "AIFF".to_string();
    }
    if fmt == "WAVE" || fmt == "WAV" {
        return "WAV".to_string();
    }
    if fmt == "WAVPACK" || fmt == "WV" {
        return "WV".to_string();
    }
    fmt
}

fn same_track_audio_spec(a: &LocalTrack, b: &LocalTrack) -> bool {
    let ca = canonical_track_codec(a);
    let cb = canonical_track_codec(b);
    if ca != cb || a.sample_rate != b.sample_rate || a.bit_depth != b.bit_depth {
        return false;
    }
    if is_lossy_format_label(&ca)
        && a.bitrate_kbps > 0
        && b.bitrate_kbps > 0
        && a.bitrate_kbps.abs_diff(b.bitrate_kbps) >= 32
    {
        return false;
    }
    true
}

#[inline]
fn clean_duration(d: f64) -> f64 {
    if d.is_finite() && d > 0.0 {
        d
    } else {
        0.0
    }
}

#[inline]
fn is_virtual_sacd_uri(raw: &str) -> bool {
    raw.trim()
        .as_bytes()
        .get(..11)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b"sacd-iso://"))
}

fn fast_lexical_path_key(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if is_virtual_sacd_uri(trimmed) {
        return trimmed.to_ascii_lowercase();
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

fn canonical_path_key(path: &Path) -> String {
    if path.as_os_str().is_empty() {
        return String::new();
    }
    let resolved = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    fast_lexical_path_key(&resolved.to_string_lossy())
}

fn lookup_physical_file_size(
    raw_file_path: &str,
    fast_key: &str,
    probe_size_map: &HashMap<String, u64>,
) -> u64 {
    if let Some(&sz) = probe_size_map.get(fast_key) {
        if sz > 0 {
            return sz;
        }
    }
    if let Some(&sz) = probe_size_map.get(raw_file_path) {
        if sz > 0 {
            return sz;
        }
    }
    let p = Path::new(raw_file_path);
    let canon_key = canonical_path_key(p);
    if !canon_key.is_empty() {
        if let Some(&sz) = probe_size_map.get(&canon_key) {
            if sz > 0 {
                return sz;
            }
        }
    }
    fs::metadata(p).map(|m| m.len()).unwrap_or(0)
}

fn measure_album_folder_audio_bytes(
    album: &LocalAlbum,
    all_folder_keys: &HashMap<String, String>,
) -> u64 {
    let album_dir = Path::new(&album.folder_path);
    if !album_dir.is_dir() {
        return 0;
    }

    let mut seen_keys: HashSet<String> = HashSet::new();
    let mut total: u64 = 0;

    for entry in WalkDir::new(album_dir)
        .max_depth(4)
        .follow_links(false)
        .into_iter()
        .filter_entry(|e| {
            if e.depth() == 0 {
                return true;
            }
            if let Some(name) = e.file_name().to_str() {
                if e.file_type().is_dir() && is_junk_directory_name(name) {
                    return false;
                }
                if e.file_type().is_file() && is_junk_filename(name) {
                    return false;
                }
            }
            if e.file_type().is_dir() {
                let sub_key = fast_lexical_path_key(&e.path().to_string_lossy());
                if let Some(owner_id) = all_folder_keys.get(&sub_key) {
                    if owner_id != &album.id {
                        return false;
                    }
                }
            }
            true
        })
        .flatten()
    {
        if entry.file_type().is_file() && is_audio_file(entry.path()) {
            let key = fast_lexical_path_key(&entry.path().to_string_lossy());
            if !key.is_empty() && seen_keys.insert(key) {
                let len = entry.metadata().map(|m| m.len()).unwrap_or(0);
                total = total.saturating_add(len);
            }
        }
    }

    total
}

fn disambiguate_group_key(
    base: String,
    fallback_id: &str,
    used: &mut HashSet<String>,
) -> String {
    if used.insert(base.clone()) {
        return base;
    }
    let with_id = format!("{base}::{fallback_id}");
    if used.insert(with_id.clone()) {
        return with_id;
    }
    let mut n = 2u32;
    loop {
        let cand = format!("{base}#{n}");
        if used.insert(cand.clone()) {
            return cand;
        }
        n = n.saturating_add(1);
    }
}

// ============================================================================
// Unit Tests
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use tempfile::TempDir;

    fn make_album(
        id: &str,
        title: &str,
        artist: &str,
        format_badge: &str,
        sample_rate: u32,
        bit_depth: u16,
        folder_path: &Path,
    ) -> LocalAlbum {
        LocalAlbum {
            id: id.to_string(),
            title: title.to_string(),
            artist: artist.to_string(),
            format_badge: format_badge.to_string(),
            sample_rate,
            bit_depth,
            cover_path: None,
            cover_updated_at: 0,
            folder_path: folder_path.to_string_lossy().into_owned(),
            track_count: 1,
            total_duration_secs: 269.0,
            is_favorite: false,
            added_at: 1_735_000_000,
            ..Default::default()
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn make_track(
        id: &str,
        album_id: &str,
        track_no: u32,
        title: &str,
        artist: &str,
        file_path: &Path,
        duration_secs: f64,
        format: &str,
        sample_rate: u32,
        bit_depth: u16,
        bitrate_kbps: u32,
    ) -> LocalTrack {
        LocalTrack {
            id: id.to_string(),
            album_id: album_id.to_string(),
            disc_no: 1,
            track_no,
            title: title.to_string(),
            artist: artist.to_string(),
            file_path: file_path.to_string_lossy().into_owned(),
            cue_path: None,
            start_secs: 0.0,
            end_secs: None,
            duration_secs,
            format: format.to_string(),
            sample_rate,
            bit_depth,
            channels: 2,
            bitrate_kbps,
            is_favorite: false,
            cover_path: None,
            ..Default::default()
        }
    }

    fn write_patterned_file(path: &Path, byte_len: usize, seed: u8) -> u64 {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        let mut buf = Vec::with_capacity(byte_len);
        let mut state: u32 = (seed as u32)
            .wrapping_mul(2_654_435_761)
            .wrapping_add(0x9E37_79B9);
        if state == 0 {
            state = 1;
        }
        for i in 0..byte_len {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            buf.push(((state & 0xFF) as u8).wrapping_add((i & 0xFF) as u8));
        }
        fs::write(path, &buf).unwrap();
        byte_len as u64
    }

    fn write_test_pcm_wav(path: &Path, sample_rate: u32, bits_per_sample: u16, frames: u32) -> u64 {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        let channels: u16 = 2;
        let bytes_per_sample = (bits_per_sample / 8) as u32;
        let block_align = channels * (bits_per_sample / 8);
        let byte_rate = sample_rate * (channels as u32) * bytes_per_sample;
        let data_size = frames * (channels as u32) * bytes_per_sample;
        let riff_size = 36 + data_size;

        let mut f = File::create(path).expect("create test wav");
        f.write_all(b"RIFF").unwrap();
        f.write_all(&riff_size.to_le_bytes()).unwrap();
        f.write_all(b"WAVE").unwrap();
        f.write_all(b"fmt ").unwrap();
        f.write_all(&16u32.to_le_bytes()).unwrap();
        f.write_all(&1u16.to_le_bytes()).unwrap();
        f.write_all(&channels.to_le_bytes()).unwrap();
        f.write_all(&sample_rate.to_le_bytes()).unwrap();
        f.write_all(&byte_rate.to_le_bytes()).unwrap();
        f.write_all(&block_align.to_le_bytes()).unwrap();
        f.write_all(&bits_per_sample.to_le_bytes()).unwrap();
        f.write_all(b"data").unwrap();
        f.write_all(&data_size.to_le_bytes()).unwrap();
        let payload: Vec<u8> = (0..data_size)
            .map(|i| ((i.wrapping_mul(31).wrapping_add(sample_rate)) & 0xFF) as u8)
            .collect();
        f.write_all(&payload).unwrap();

        (44 + data_size) as u64
    }

    #[test]
    fn byte_identical_exact_match_clusters_even_with_completely_different_filenames_and_tags() {
        let tmp = TempDir::new().unwrap();
        let db = Database::new_in_memory().unwrap();

        let dir_a = tmp.path().join("Eagles - Hell Freezes Over");
        let dir_b = tmp.path().join("UnsortedDump");
        let dir_c = tmp.path().join("DifferentContentSameSize");

        // 140 KiB (> 96 KiB) exercises all 3 windows (first 32 KiB + middle 32 KiB + last 32 KiB)
        let file_a = dir_a.join("06 - Hotel California.flac");
        let file_b = dir_b.join("mystery_recovered_99812.flac");
        let file_c = dir_c.join("unrelated_same_length.flac");

        let exact_len = write_patterned_file(&file_a, 140 * 1024, 0x3A);
        fs::create_dir_all(&dir_b).unwrap();
        fs::copy(&file_a, &file_b).unwrap();
        write_patterned_file(&file_c, 140 * 1024, 0x9F);

        db.upsert_local_album(&make_album(
            "alb-a",
            "Hell Freezes Over",
            "Eagles",
            "FLAC 24bit/96kHz",
            96_000,
            24,
            &dir_a,
        ))
        .unwrap();
        db.upsert_local_album(&make_album(
            "alb-b",
            "Recovery Folder",
            "Unknown Artist",
            "FLAC 24bit/96kHz",
            96_000,
            24,
            &dir_b,
        ))
        .unwrap();
        db.upsert_local_album(&make_album(
            "alb-c",
            "Other Album",
            "Other Artist",
            "FLAC 24bit/96kHz",
            96_000,
            24,
            &dir_c,
        ))
        .unwrap();

        db.replace_album_tracks(
            "alb-a",
            &[make_track(
                "tr-a",
                "alb-a",
                6,
                "Hotel California",
                "Eagles",
                &file_a,
                432.0,
                "FLAC",
                96_000,
                24,
                3100,
            )],
        )
        .unwrap();
        db.replace_album_tracks(
            "alb-b",
            &[make_track(
                "tr-b",
                "alb-b",
                1,
                "mystery_recovered_99812",
                "Unknown Artist",
                &file_b,
                0.0,
                "FLAC",
                96_000,
                24,
                3100,
            )],
        )
        .unwrap();
        db.replace_album_tracks(
            "alb-c",
            &[make_track(
                "tr-c",
                "alb-c",
                1,
                "Completely Different Audio",
                "Other Artist",
                &file_c,
                310.0,
                "FLAC",
                96_000,
                24,
                3100,
            )],
        )
        .unwrap();

        let cancel = DedupScanCancelToken::new();
        let report = scan_full_library_dedup(&db, false, &cancel, |_| {}).unwrap();

        assert_eq!(report.scanned_tracks, 3);
        assert_eq!(report.track_groups.len(), 1);
        let grp = &report.track_groups[0];
        assert_eq!(grp.match_kind, "exact");
        assert!((grp.similarity - 1.0).abs() < 1e-6);
        assert_eq!(grp.members.len(), 2);
        assert_eq!(grp.recoverable_bytes, exact_len);
        assert_eq!(report.track_recoverable_bytes, exact_len);
        assert!(grp.members[0].recommended_keep);
        assert!(!grp.members[1].recommended_keep);
    }

    #[test]
    fn multi_resolution_upgrade_ranking_orders_dsd64_gt_24_192_gt_16_44_gt_mp3_320() {
        let tmp = TempDir::new().unwrap();
        let db = Database::new_in_memory().unwrap();

        let dir_dsd = tmp.path().join("Miles Davis - Kind of Blue [SACD DSD64]");
        let dir_192 = tmp.path().join("Miles Davis - Kind of Blue (24-192 Remaster)");
        let dir_cd = tmp.path().join("Miles Davis - Kind of Blue [FLAC]");
        let dir_mp3 = tmp.path().join("Miles Davis - Kind of Blue [MP3 320]");

        let f_dsd = dir_dsd.join("01. So What.dsf");
        let f_192 = dir_192.join("1-01 So What [24-192].flac");
        let f_cd = dir_cd.join("CD1-01 So What.flac");
        let f_mp3 = dir_mp3.join("01 - So What.mp3");

        let sz_dsd = write_patterned_file(&f_dsd, 64_000, 1);
        let sz_192 = write_patterned_file(&f_192, 48_000, 2);
        let sz_cd = write_patterned_file(&f_cd, 24_000, 3);
        let sz_mp3 = write_patterned_file(&f_mp3, 10_000, 4);

        db.upsert_local_album(&make_album(
            "alb-mp3",
            "Kind of Blue",
            "Miles Davis",
            "MP3 320kbps",
            44_100,
            0,
            &dir_mp3,
        ))
        .unwrap();
        db.upsert_local_album(&make_album(
            "alb-cd",
            "Kind of Blue [FLAC]",
            "Miles Davis",
            "FLAC 16bit/44.1kHz",
            44_100,
            16,
            &dir_cd,
        ))
        .unwrap();
        db.upsert_local_album(&make_album(
            "alb-192",
            "Kind of Blue (Remastered 2023)",
            "Miles Davis",
            "FLAC 24bit/192kHz",
            192_000,
            24,
            &dir_192,
        ))
        .unwrap();
        db.upsert_local_album(&make_album(
            "alb-dsd",
            "Kind of Blue [SACD]",
            "Miles Davis",
            "DSD64",
            2_822_400,
            1,
            &dir_dsd,
        ))
        .unwrap();

        let tr_mp3 = make_track(
            "tr-mp3",
            "alb-mp3",
            1,
            "01 - So What",
            "Miles Davis",
            &f_mp3,
            562.5,
            "MP3",
            44_100,
            0,
            320,
        );
        let tr_cd = make_track(
            "tr-cd",
            "alb-cd",
            1,
            "CD1-01 So What [FLAC]",
            "Miles Davis",
            &f_cd,
            562.2,
            "FLAC",
            44_100,
            16,
            880,
        );
        let tr_192 = make_track(
            "tr-192",
            "alb-192",
            1,
            "1-01 So What (Hi-Res)",
            "Miles Davis",
            &f_192,
            563.0,
            "FLAC",
            192_000,
            24,
            4600,
        );
        let tr_dsd = make_track(
            "tr-dsd",
            "alb-dsd",
            1,
            "01. So What (SACD)",
            "Miles Davis",
            &f_dsd,
            562.8,
            "DSD64",
            2_822_400,
            1,
            5645,
        );

        assert!(
            compute_audiophile_track_quality_score(&tr_dsd)
                > compute_audiophile_track_quality_score(&tr_192)
        );
        assert!(
            compute_audiophile_track_quality_score(&tr_192)
                > compute_audiophile_track_quality_score(&tr_cd)
        );
        assert!(
            compute_audiophile_track_quality_score(&tr_cd)
                > compute_audiophile_track_quality_score(&tr_mp3)
        );

        db.replace_album_tracks("alb-mp3", &[tr_mp3]).unwrap();
        db.replace_album_tracks("alb-cd", &[tr_cd]).unwrap();
        db.replace_album_tracks("alb-192", &[tr_192]).unwrap();
        db.replace_album_tracks("alb-dsd", &[tr_dsd]).unwrap();

        let cancel = DedupScanCancelToken::new();
        let report = scan_full_library_dedup(&db, false, &cancel, |_| {}).unwrap();

        assert_eq!(report.track_groups.len(), 1);
        let tgrp = &report.track_groups[0];
        assert_eq!(tgrp.match_kind, "upgrade");
        assert!((tgrp.similarity - 0.98).abs() < 1e-6);
        let ordered_ids: Vec<&str> = tgrp.members.iter().map(|m| m.track.id.as_str()).collect();
        assert_eq!(ordered_ids, vec!["tr-dsd", "tr-192", "tr-cd", "tr-mp3"]);
        assert!(tgrp.members[0].recommended_keep);
        assert!(!tgrp.members[1].recommended_keep);
        assert!(!tgrp.members[2].recommended_keep);
        assert!(!tgrp.members[3].recommended_keep);
        assert_eq!(sz_dsd, 64_000);
        assert_eq!(tgrp.recoverable_bytes, sz_192 + sz_cd + sz_mp3);

        assert_eq!(report.album_groups.len(), 1);
        let agrp = &report.album_groups[0];
        assert_eq!(agrp.match_kind, "upgrade");
        assert_eq!(agrp.normalized_title, "kind of blue");
        let album_order: Vec<&str> = agrp.editions.iter().map(|e| e.album.id.as_str()).collect();
        assert_eq!(album_order, vec!["alb-dsd", "alb-192", "alb-cd", "alb-mp3"]);
        assert!(agrp.editions[0].recommended_keep);
        assert_eq!(agrp.recoverable_bytes, sz_192 + sz_cd + sz_mp3);
    }

    #[test]
    fn cjk_traditional_simplified_shinjitai_and_featuring_artist_clustering() {
        let tmp = TempDir::new().unwrap();
        let db = Database::new_in_memory().unwrap();

        let dir_jay_tw = tmp.path().join("周杰倫 - 葉惠美 [XRCD]");
        let dir_jay_cn = tmp.path().join("周杰伦 - 叶惠美 [24-96]");
        let dir_momoe_jp = tmp.path().join("山口百恵 - 秋桜 [SACD]");
        let dir_momoe_cn = tmp.path().join("山口百惠 - 秋樱 [FLAC]");
        let dir_duet_a = tmp.path().join("周杰伦 - 依然范特西");
        let dir_duet_b = tmp.path().join("周杰倫精选");

        let f_jay_tw = dir_jay_tw.join("03. 晴天.flac");
        let f_jay_cn = dir_jay_cn.join("03 - 晴天 [24-96].flac");
        let f_momoe_jp = dir_momoe_jp.join("01 秋桜.dsf");
        let f_momoe_cn = dir_momoe_cn.join("01 秋樱.flac");
        let f_duet_a = dir_duet_a.join("03 千里之外.flac");
        let f_duet_b = dir_duet_b.join("08 千里之外.flac");

        write_patterned_file(&f_jay_tw, 18_000, 11);
        write_patterned_file(&f_jay_cn, 36_000, 12);
        write_patterned_file(&f_momoe_jp, 52_000, 13);
        write_patterned_file(&f_momoe_cn, 20_000, 14);
        write_patterned_file(&f_duet_a, 30_000, 15);
        write_patterned_file(&f_duet_b, 28_000, 16);

        db.upsert_local_album(&make_album(
            "alb-jay-tw",
            "葉惠美 [XRCD]",
            "周杰倫",
            "FLAC 16bit/44.1kHz",
            44_100,
            16,
            &dir_jay_tw,
        ))
        .unwrap();
        db.upsert_local_album(&make_album(
            "alb-jay-cn",
            "叶惠美 (Hi-Res)",
            "周杰伦",
            "FLAC 24bit/96kHz",
            96_000,
            24,
            &dir_jay_cn,
        ))
        .unwrap();
        db.upsert_local_album(&make_album(
            "alb-momoe-jp",
            "ゴールデン☆ベスト 山口百恵",
            "山口百恵",
            "DSD64",
            2_822_400,
            1,
            &dir_momoe_jp,
        ))
        .unwrap();
        db.upsert_local_album(&make_album(
            "alb-momoe-cn",
            "山口百惠精选輯",
            "山口百惠",
            "FLAC 16bit/44.1kHz",
            44_100,
            16,
            &dir_momoe_cn,
        ))
        .unwrap();
        db.upsert_local_album(&make_album(
            "alb-duet-a",
            "依然范特西",
            "周杰伦",
            "FLAC 24bit/96kHz",
            96_000,
            24,
            &dir_duet_a,
        ))
        .unwrap();
        db.upsert_local_album(&make_album(
            "alb-duet-b",
            "跨時代精選輯",
            "周杰倫",
            "FLAC 16bit/44.1kHz",
            44_100,
            16,
            &dir_duet_b,
        ))
        .unwrap();

        db.replace_album_tracks(
            "alb-jay-tw",
            &[make_track(
                "t-jay-tw",
                "alb-jay-tw",
                3,
                "03. 晴天 [XRCD]",
                "周杰倫",
                &f_jay_tw,
                269.4,
                "FLAC",
                44_100,
                16,
                910,
            )],
        )
        .unwrap();
        db.replace_album_tracks(
            "alb-jay-cn",
            &[make_track(
                "t-jay-cn",
                "alb-jay-cn",
                3,
                "03 - 晴天 (24-96)",
                "周杰伦",
                &f_jay_cn,
                269.6,
                "FLAC",
                96_000,
                24,
                2950,
            )],
        )
        .unwrap();
        db.replace_album_tracks(
            "alb-momoe-jp",
            &[make_track(
                "t-momoe-jp",
                "alb-momoe-jp",
                1,
                "秋桜",
                "山口百恵",
                &f_momoe_jp,
                215.0,
                "DSD64",
                2_822_400,
                1,
                5645,
            )],
        )
        .unwrap();
        db.replace_album_tracks(
            "alb-momoe-cn",
            &[make_track(
                "t-momoe-cn",
                "alb-momoe-cn",
                1,
                "秋樱",
                "山口百惠",
                &f_momoe_cn,
                215.3,
                "FLAC",
                44_100,
                16,
                840,
            )],
        )
        .unwrap();
        db.replace_album_tracks(
            "alb-duet-a",
            &[make_track(
                "t-duet-a",
                "alb-duet-a",
                3,
                "千里之外",
                "周杰伦",
                &f_duet_a,
                256.0,
                "FLAC",
                96_000,
                24,
                2900,
            )],
        )
        .unwrap();
        db.replace_album_tracks(
            "alb-duet-b",
            &[make_track(
                "t-duet-b",
                "alb-duet-b",
                8,
                "千里之外",
                "周杰倫 feat. 費玉清",
                &f_duet_b,
                258.2,
                "FLAC",
                44_100,
                16,
                900,
            )],
        )
        .unwrap();

        let cancel = DedupScanCancelToken::new();

        // Exact/Upgrade mode (include_similar = false) already folds CJK Traditional & Shinjitai!
        let exact_report = scan_full_library_dedup(&db, false, &cancel, |_| {}).unwrap();
        assert_eq!(exact_report.track_groups.len(), 2);
        assert_eq!(exact_report.album_groups.len(), 1);
        assert_eq!(exact_report.album_groups[0].normalized_title, "叶惠美");
        assert_eq!(
            exact_report.album_groups[0].editions[0].album.id,
            "alb-jay-cn"
        );

        // Similar mode (include_similar = true) additionally clusters "周杰伦" vs "周杰倫 feat. 費玉清"
        let sim_report = scan_full_library_dedup(&db, true, &cancel, |_| {}).unwrap();
        assert_eq!(sim_report.track_groups.len(), 3);
        let duet_grp = sim_report
            .track_groups
            .iter()
            .find(|g| g.members.iter().any(|m| m.track.id == "t-duet-a"))
            .expect("featuring duet group found");
        assert_eq!(duet_grp.match_kind, "similar");
        assert!((0.85..=0.97).contains(&duet_grp.similarity));
        assert_eq!(duet_grp.members[0].track.id, "t-duet-a");
        assert!(duet_grp.members[0].recommended_keep);
    }

    #[test]
    fn live_instrumental_and_remix_qualifiers_never_cluster_with_studio_master() {
        let tmp = TempDir::new().unwrap();
        let db = Database::new_in_memory().unwrap();

        let dir = tmp.path().join("Jay Chou Collection");
        let f_studio_24 = dir.join("01 晴天 [24-96].flac");
        let f_studio_16 = dir.join("02 晴天 [16-44].flac");
        let f_live_en = dir.join("03 晴天 (Live).flac");
        let f_live_cn = dir.join("04 晴天 [2004 无与伦比演唱会 现场版].flac");
        let f_inst_cn = dir.join("05 晴天 (伴奏).flac");
        let f_inst_en = dir.join("06 晴天 (Instrumental).flac");
        let f_remix = dir.join("07 晴天 (Club Remix).flac");

        // Even if files happen to have identical byte size > 4096, conflicting qualifiers MUST isolate them!
        for (idx, p) in [
            &f_studio_24,
            &f_studio_16,
            &f_live_en,
            &f_live_cn,
            &f_inst_cn,
            &f_inst_en,
            &f_remix,
        ]
        .into_iter()
        .enumerate()
        {
            write_patterned_file(p, 16_384, (idx as u8) + 20);
        }

        db.upsert_local_album(&make_album(
            "alb-qual",
            "Jay Collection",
            "周杰伦",
            "FLAC 24bit/96kHz",
            96_000,
            24,
            &dir,
        ))
        .unwrap();

        db.replace_album_tracks(
            "alb-qual",
            &[
                make_track(
                    "q-studio-24",
                    "alb-qual",
                    1,
                    "晴天 [24-96]",
                    "周杰伦",
                    &f_studio_24,
                    269.5,
                    "FLAC",
                    96_000,
                    24,
                    2900,
                ),
                make_track(
                    "q-studio-16",
                    "alb-qual",
                    2,
                    "晴天",
                    "周杰倫",
                    &f_studio_16,
                    269.5,
                    "FLAC",
                    44_100,
                    16,
                    900,
                ),
                make_track(
                    "q-live-1",
                    "alb-qual",
                    3,
                    "晴天 (Live)",
                    "周杰伦",
                    &f_live_en,
                    270.0,
                    "FLAC",
                    48_000,
                    24,
                    2100,
                ),
                make_track(
                    "q-live-2",
                    "alb-qual",
                    4,
                    "晴天 [现场版]",
                    "周杰伦",
                    &f_live_cn,
                    270.2,
                    "FLAC",
                    44_100,
                    16,
                    950,
                ),
                make_track(
                    "q-inst-1",
                    "alb-qual",
                    5,
                    "晴天 (伴奏)",
                    "周杰伦",
                    &f_inst_cn,
                    269.5,
                    "FLAC",
                    44_100,
                    16,
                    850,
                ),
                make_track(
                    "q-inst-2",
                    "alb-qual",
                    6,
                    "晴天 (Instrumental)",
                    "周杰伦",
                    &f_inst_en,
                    269.6,
                    "FLAC",
                    48_000,
                    24,
                    2000,
                ),
                make_track(
                    "q-remix-1",
                    "alb-qual",
                    7,
                    "晴天 (Remix)",
                    "周杰伦",
                    &f_remix,
                    269.5,
                    "FLAC",
                    44_100,
                    16,
                    920,
                ),
            ],
        )
        .unwrap();

        let cancel = DedupScanCancelToken::new();
        let report = scan_full_library_dedup(&db, true, &cancel, |_| {}).unwrap();

        // Expect strictly 3 isolated groups: Studio (2), Live (2), Instrumental (2); Remix stays ungrouped!
        assert_eq!(report.track_groups.len(), 3);

        for grp in &report.track_groups {
            let ids: HashSet<&str> = grp.members.iter().map(|m| m.track.id.as_str()).collect();
            assert!(!ids.contains("q-remix-1"));
            if ids.contains("q-studio-24") {
                assert_eq!(ids, HashSet::from(["q-studio-24", "q-studio-16"]));
            } else if ids.contains("q-live-1") {
                assert_eq!(ids, HashSet::from(["q-live-1", "q-live-2"]));
            } else if ids.contains("q-inst-1") {
                assert_eq!(ids, HashSet::from(["q-inst-1", "q-inst-2"]));
            } else {
                panic!("unexpected cluster: {ids:?}");
            }
        }
    }

    #[test]
    fn cleanup_migrates_playlist_and_favorite_to_24_96_master_and_deletes_16_44_file() {
        let tmp = TempDir::new().unwrap();
        let db = Database::new_in_memory().unwrap();
        let lib = LibraryService::with_covers_dir(db.clone(), tmp.path().join("covers"));
        let audio = AudioService::new(db.clone());

        let root = tmp.path().join("LibraryRoot");
        let cd_dir = root.join("周杰倫 - 葉惠美 [16-44.1]");
        let hires_dir = root.join("周杰伦 - 叶惠美 [24-96]");

        let cd_wav = cd_dir.join("03 - 晴天.wav");
        let cd_sibling_wav = cd_dir.join("04 - 三年二班.wav");
        let hires_wav = hires_dir.join("03 - 晴天.wav");

        let cd_bytes = write_test_pcm_wav(&cd_wav, 44_100, 16, 44_100);
        write_test_pcm_wav(&cd_sibling_wav, 44_100, 16, 44_100);
        write_test_pcm_wav(&hires_wav, 96_000, 24, 96_000);

        let alb_cd = lib.scan_album_folder(&cd_dir).unwrap().remove(0);
        let alb_hires = lib.scan_album_folder(&hires_dir).unwrap().remove(0);

        let cd_tracks = lib.get_album_tracks(&alb_cd.id).unwrap();
        let hires_tracks = lib.get_album_tracks(&alb_hires.id).unwrap();
        let cd_qingtian = cd_tracks
            .iter()
            .find(|t| t.title.contains("晴天"))
            .unwrap();
        let hires_qingtian = &hires_tracks[0];

        // Favorite the lower-quality 16/44.1 track and add it to a user playlist
        db.set_tracks_favorite_batch(std::slice::from_ref(&cd_qingtian.id), true)
            .unwrap();
        let playlist = db.create_playlist("华语发烧金曲").unwrap();
        db.add_to_playlist(&playlist.id, &cd_qingtian.id).unwrap();

        assert!(!db
            .get_local_track(&hires_qingtian.id)
            .unwrap()
            .unwrap()
            .is_favorite);

        // Execute wash cleanup: delete 16/44.1 track, keep 24/96 master, delete physical file
        let cleanup_req = DedupCleanupRequest {
            target_kind: "tracks".to_string(),
            items: vec![
                DedupCleanupPair {
                    delete_id: cd_qingtian.id.clone(),
                    keep_id: Some(hires_qingtian.id.clone()),
                },
                // Self-delete guard: must NEVER delete hires_qingtian even if passed with keep_id == delete_id
                DedupCleanupPair {
                    delete_id: hires_qingtian.id.clone(),
                    keep_id: Some(hires_qingtian.id.clone()),
                },
            ],
            delete_files: true,
        };

        let result = execute_dedup_cleanup(&lib, &db, &audio, &cleanup_req).unwrap();
        assert_eq!(result.deleted_tracks, 1);
        assert_eq!(result.files_deleted, 1);
        assert_eq!(result.freed_bytes, cd_bytes);
        assert_eq!(result.migrated_favorites, 1);
        assert_eq!(result.migrated_playlist_entries, 1);
        assert_eq!(result.deleted_track_ids, vec![cd_qingtian.id.clone()]);

        // Verify disk & DB post-conditions
        assert!(
            !cd_wav.exists(),
            "lower-quality 16/44.1 file must be permanently deleted from disk"
        );
        assert!(
            hires_wav.exists(),
            "kept 24/96 master file must remain untouched on disk"
        );
        assert!(db.get_local_track(&cd_qingtian.id).unwrap().is_none());

        let upgraded_master = db
            .get_local_track(&hires_qingtian.id)
            .unwrap()
            .expect("24/96 master still exists");
        assert!(
            upgraded_master.is_favorite,
            "favorite status must seamlessly migrate to kept 24/96 master"
        );

        let pl_tracks = db.get_playlist_tracks(&playlist.id).unwrap();
        assert_eq!(pl_tracks.len(), 1);
        assert_eq!(
            pl_tracks[0].id, hires_qingtian.id,
            "playlist membership must seamlessly upgrade to kept 24/96 master"
        );
    }

    #[test]
    fn album_cleanup_migrates_album_and_track_favorites_and_playlists() {
        let tmp = TempDir::new().unwrap();
        let db = Database::new_in_memory().unwrap();
        let lib = LibraryService::with_covers_dir(db.clone(), tmp.path().join("covers"));
        let audio = AudioService::new(db.clone());

        let root = tmp.path().join("AlbumWashRoot");
        let cd_dir = root.join("鄧麗君 - 淡淡幽情 [16-44.1]");
        let hires_dir = root.join("邓丽君 - 淡淡幽情 [24-96]");

        let b1 = write_test_pcm_wav(&cd_dir.join("01 - 独上西楼.wav"), 44_100, 16, 22_050);
        write_test_pcm_wav(&hires_dir.join("01 - 独上西楼.wav"), 96_000, 24, 48_000);

        let alb_cd = lib.scan_album_folder(&cd_dir).unwrap().remove(0);
        let alb_hires = lib.scan_album_folder(&hires_dir).unwrap().remove(0);
        let cd_track = &lib.get_album_tracks(&alb_cd.id).unwrap()[0];
        let hires_track = &lib.get_album_tracks(&alb_hires.id).unwrap()[0];

        db.set_albums_favorite_batch(std::slice::from_ref(&alb_cd.id), true)
            .unwrap();
        db.set_tracks_favorite_batch(std::slice::from_ref(&cd_track.id), true)
            .unwrap();
        let pl = db.create_playlist("邓丽君典藏").unwrap();
        db.add_to_playlist(&pl.id, &cd_track.id).unwrap();

        let res = execute_dedup_cleanup(
            &lib,
            &db,
            &audio,
            &DedupCleanupRequest {
                target_kind: "albums".to_string(),
                items: vec![DedupCleanupPair {
                    delete_id: alb_cd.id.clone(),
                    keep_id: Some(alb_hires.id.clone()),
                }],
                delete_files: true,
            },
        )
        .unwrap();

        assert_eq!(res.deleted_albums, 1);
        assert_eq!(res.deleted_tracks, 1);
        assert_eq!(res.freed_bytes, b1);
        assert_eq!(res.migrated_favorites, 2); // 1 album fav + 1 track fav
        assert_eq!(res.migrated_playlist_entries, 1);
        assert!(!cd_dir.exists());
        assert!(hires_dir.exists());
        assert!(db.get_local_album(&alb_hires.id).unwrap().unwrap().is_favorite);
        assert!(db.get_local_track(&hires_track.id).unwrap().unwrap().is_favorite);
        assert_eq!(db.get_playlist_tracks(&pl.id).unwrap()[0].id, hires_track.id);
    }

    #[test]
    fn shared_backing_proportional_bytes_unknown_artist_and_cancel_token() {
        for &(from, to) in CJK_VARIANT_PAIRS {
            assert_ne!(from, to);
        }
        assert_eq!(fold_cjk_and_fullwidth("周杰倫"), "周杰伦");
        assert_eq!(fold_cjk_and_fullwidth("山口百恵"), "山口百惠");
        assert_eq!(fold_cjk_and_fullwidth("陳奕迅"), "陈奕迅");
        assert_eq!(fold_cjk_and_fullwidth("鄧麗君"), "邓丽君");
        assert_eq!(fold_cjk_and_fullwidth("張國榮"), "张国荣");
        assert_eq!(fold_cjk_and_fullwidth("譚詠麟"), "谭咏麟");
        assert_eq!(fold_cjk_and_fullwidth("坂本龍一"), "坂本龙一");

        let tmp = TempDir::new().unwrap();
        let db = Database::new_in_memory().unwrap();

        let cue_dir = tmp.path().join("CueAlbum");
        let hires_dir = tmp.path().join("StandaloneHires");
        let cue_image = cue_dir.join("CDImage.flac");
        let standalone_f1 = hires_dir.join("01 月亮代表我的心.flac");

        let cue_phys = write_patterned_file(&cue_image, 100_000, 50);
        write_patterned_file(&standalone_f1, 45_000, 51);

        db.upsert_local_album(&make_album(
            "cue-alb",
            "淡淡幽情 CUE",
            "邓丽君",
            "FLAC 16bit/44.1kHz",
            44_100,
            16,
            &cue_dir,
        ))
        .unwrap();
        db.upsert_local_album(&make_album(
            "hi-alb",
            "精选试音",
            "Unknown Artist",
            "FLAC 24bit/96kHz",
            96_000,
            24,
            &hires_dir,
        ))
        .unwrap();

        // Two tracks sharing `cue_image` (`shared_backing = true`, 200s + 300s = 500s total)
        let mut ct1 = make_track(
            "cue-t1",
            "cue-alb",
            1,
            "月亮代表我的心",
            "邓丽君",
            &cue_image,
            200.0,
            "FLAC",
            44_100,
            16,
            850,
        );
        ct1.cue_path = Some(cue_dir.join("CDImage.cue").to_string_lossy().into_owned());
        let mut ct2 = make_track(
            "cue-t2",
            "cue-alb",
            2,
            "甜蜜蜜",
            "邓丽君",
            &cue_image,
            300.0,
            "FLAC",
            44_100,
            16,
            850,
        );
        ct2.cue_path = ct1.cue_path.clone();
        db.replace_album_tracks("cue-alb", &[ct1, ct2]).unwrap();

        // Unknown Artist standalone 24/96 track with >= 3 CJK chars & duration within 1.5s
        let ht1 = make_track(
            "hi-t1",
            "hi-alb",
            1,
            "月亮代表我的心",
            "Unknown Artist",
            &standalone_f1,
            200.8,
            "FLAC",
            96_000,
            24,
            2900,
        );
        db.replace_album_tracks("hi-alb", &[ht1]).unwrap();

        let cancel = DedupScanCancelToken::new();
        let report = scan_full_library_dedup(&db, false, &cancel, |_| {}).unwrap();
        assert_eq!(report.track_groups.len(), 1);
        let grp = &report.track_groups[0];
        assert_eq!(grp.members[0].track.id, "hi-t1");
        assert!(!grp.members[0].shared_backing);
        assert!(grp.members[1].shared_backing);
        assert_eq!(grp.members[1].size_bytes, (cue_phys * 2) / 5);
        // Only 1 of 2 tracks on `cue_image` is non-kept, so physical disk recoverable bytes is 0!
        assert_eq!(grp.recoverable_bytes, 0);
        assert_eq!(report.track_recoverable_bytes, 0);

        // Pre-cancelled token returns AppError::Cancelled deterministically
        cancel.cancel();
        assert!(cancel.is_cancelled());
        let err = scan_full_library_dedup(&db, false, &cancel, |_| {}).unwrap_err();
        assert!(matches!(err, AppError::Cancelled));
        cancel.reset();
        assert!(!cancel.is_cancelled());
    }

    #[test]
    fn include_similar_flag_gates_fuzzy_track_and_tracklist_jaccard_album_matches() {
        let tmp = TempDir::new().unwrap();
        let db = Database::new_in_memory().unwrap();

        let dir_a = tmp.path().join("Taylor_Album_A");
        let dir_b = tmp.path().join("Taylor_Album_B");
        db.upsert_local_album(&make_album(
            "ts-alb-a",
            "Red Anthology",
            "Taylor Swift",
            "FLAC 24bit/96kHz",
            96_000,
            24,
            &dir_a,
        ))
        .unwrap();
        db.upsert_local_album(&make_album(
            "ts-alb-b",
            "Selected Acoustic & Duets",
            "Taylor Swift",
            "FLAC 16bit/44.1kHz",
            44_100,
            16,
            &dir_b,
        ))
        .unwrap();

        // 3 of 3 shared track titles -> tracklist Jaccard = 1.0 >= 0.65 despite different album titles;
        // Track 1 credits "Taylor Swift" vs "Taylor Swift & Ed Sheeran" (fuzzy similar only).
        let f_a1 = dir_a.join("01.flac");
        let f_a2 = dir_a.join("02.flac");
        let f_a3 = dir_a.join("03.flac");
        let f_b1 = dir_b.join("01.flac");
        let f_b2 = dir_b.join("02.flac");
        let f_b3 = dir_b.join("03.flac");
        for (idx, p) in [&f_a1, &f_a2, &f_a3, &f_b1, &f_b2, &f_b3]
            .into_iter()
            .enumerate()
        {
            write_patterned_file(p, 12_000 + idx * 500, (idx as u8) + 70);
        }

        db.replace_album_tracks(
            "ts-alb-a",
            &[
                make_track(
                    "ts-a1",
                    "ts-alb-a",
                    1,
                    "Everything Has Changed",
                    "Taylor Swift",
                    &f_a1,
                    245.0,
                    "FLAC",
                    96_000,
                    24,
                    2800,
                ),
                make_track(
                    "ts-a2",
                    "ts-alb-a",
                    2,
                    "Begin Again",
                    "Taylor Swift",
                    &f_a2,
                    239.0,
                    "FLAC",
                    96_000,
                    24,
                    2800,
                ),
                make_track(
                    "ts-a3",
                    "ts-alb-a",
                    3,
                    "State of Grace",
                    "Taylor Swift",
                    &f_a3,
                    295.0,
                    "FLAC",
                    96_000,
                    24,
                    2800,
                ),
            ],
        )
        .unwrap();

        db.replace_album_tracks(
            "ts-alb-b",
            &[
                make_track(
                    "ts-b1",
                    "ts-alb-b",
                    1,
                    "Everything Has Changed",
                    "Taylor Swift & Ed Sheeran",
                    &f_b1,
                    247.5,
                    "FLAC",
                    44_100,
                    16,
                    900,
                ),
                make_track(
                    "ts-b2",
                    "ts-alb-b",
                    2,
                    "Begin Again",
                    "Taylor Swift & Friends",
                    &f_b2,
                    241.5,
                    "FLAC",
                    44_100,
                    16,
                    900,
                ),
                make_track(
                    "ts-b3",
                    "ts-alb-b",
                    3,
                    "State of Grace",
                    "Taylor Swift & Band",
                    &f_b3,
                    297.5,
                    "FLAC",
                    44_100,
                    16,
                    900,
                ),
            ],
        )
        .unwrap();

        let cancel = DedupScanCancelToken::new();
        let strict_rep = scan_full_library_dedup(&db, false, &cancel, |_| {}).unwrap();
        assert!(!strict_rep.include_similar);
        assert!(strict_rep.track_groups.is_empty());
        assert!(strict_rep.album_groups.is_empty());

        let sim_rep = scan_full_library_dedup(&db, true, &cancel, |_| {}).unwrap();
        assert!(sim_rep.include_similar);
        assert_eq!(sim_rep.track_groups.len(), 3);
        assert!(sim_rep.track_groups.iter().all(|g| g.match_kind == "similar"));
        assert_eq!(sim_rep.album_groups.len(), 1);
        assert_eq!(sim_rep.album_groups[0].match_kind, "similar");
        assert_eq!(sim_rep.album_groups[0].editions[0].album.id, "ts-alb-a");
    }

    #[test]
    fn cleanup_rejects_invalid_kind_and_protects_keep_ids_from_accidental_deletion() {
        let tmp = TempDir::new().unwrap();
        let db = Database::new_in_memory().unwrap();
        let lib = LibraryService::with_covers_dir(db.clone(), tmp.path().join("covers"));
        let audio = AudioService::new(db.clone());

        let bad_err = execute_dedup_cleanup(
            &lib,
            &db,
            &audio,
            &DedupCleanupRequest {
                target_kind: "playlists".to_string(),
                items: Vec::new(),
                delete_files: false,
            },
        )
        .unwrap_err();
        assert!(matches!(bad_err, AppError::InvalidInput(_)));

        let empty_ok = execute_dedup_cleanup(
            &lib,
            &db,
            &audio,
            &DedupCleanupRequest {
                target_kind: "tracks".to_string(),
                items: Vec::new(),
                delete_files: false,
            },
        )
        .unwrap();
        assert_eq!(empty_ok, DedupCleanupResult::default());

        let root = tmp.path().join("GuardRoot");
        let dir = root.join("ProtectedKeep");
        let f_master = dir.join("01 - Master.wav");
        let f_dup = dir.join("02 - Dup.wav");
        write_test_pcm_wav(&f_master, 96_000, 24, 24_000);
        let dup_bytes = write_test_pcm_wav(&f_dup, 44_100, 16, 22_050);

        let alb = lib.scan_album_folder(&dir).unwrap().remove(0);
        let tracks = lib.get_album_tracks(&alb.id).unwrap();
        let master_id = tracks[0].id.clone();
        let dup_id = tracks[1].id.clone();

        // Even if caller passes master_id as a delete_id alongside referencing it as keep_id,
        // execute_dedup_cleanup MUST protect master_id and only delete dup_id!
        let res = execute_dedup_cleanup(
            &lib,
            &db,
            &audio,
            &DedupCleanupRequest {
                target_kind: "tracks".to_string(),
                items: vec![
                    DedupCleanupPair {
                        delete_id: dup_id.clone(),
                        keep_id: Some(master_id.clone()),
                    },
                    DedupCleanupPair {
                        delete_id: master_id.clone(),
                        keep_id: None,
                    },
                ],
                delete_files: true,
            },
        )
        .unwrap();

        assert_eq!(res.deleted_tracks, 1);
        assert_eq!(res.freed_bytes, dup_bytes);
        assert!(f_master.exists());
        assert!(!f_dup.exists());
        assert!(db.get_local_track(&master_id).unwrap().is_some());
        assert!(db.get_local_track(&dup_id).unwrap().is_none());
    }

    #[test]
    fn numbered_volumes_and_classical_movements_never_falsely_merge_in_similar_mode() {
        let tmp = TempDir::new().unwrap();
        let db = Database::new_in_memory().unwrap();

        let dir_v1 = tmp.path().join("Greatest Hits Vol 1");
        let dir_v2 = tmp.path().join("Greatest Hits Vol 2");
        let f_no1 = dir_v1.join("Prelude Op 28 No 1.flac");
        let f_no2 = dir_v2.join("Prelude Op 28 No 2.flac");
        write_patterned_file(&f_no1, 14_000, 91);
        write_patterned_file(&f_no2, 14_500, 92);

        db.upsert_local_album(&make_album(
            "vol-1",
            "Chopin Preludes Vol. 1",
            "Maurizio Pollini",
            "FLAC 24bit/96kHz",
            96_000,
            24,
            &dir_v1,
        ))
        .unwrap();
        db.upsert_local_album(&make_album(
            "vol-2",
            "Chopin Preludes Vol. 2",
            "Maurizio Pollini",
            "FLAC 24bit/96kHz",
            96_000,
            24,
            &dir_v2,
        ))
        .unwrap();

        db.replace_album_tracks(
            "vol-1",
            &[make_track(
                "op28-1",
                "vol-1",
                1,
                "Prelude in C Major Op. 28 No. 1",
                "Maurizio Pollini",
                &f_no1,
                45.0,
                "FLAC",
                96_000,
                24,
                2600,
            )],
        )
        .unwrap();
        db.replace_album_tracks(
            "vol-2",
            &[make_track(
                "op28-2",
                "vol-2",
                1,
                "Prelude in A Minor Op. 28 No. 2",
                "Maurizio Pollini",
                &f_no2,
                46.0,
                "FLAC",
                96_000,
                24,
                2600,
            )],
        )
        .unwrap();

        let cancel = DedupScanCancelToken::new();
        let report = scan_full_library_dedup(&db, true, &cancel, |_| {}).unwrap();
        assert!(report.track_groups.is_empty());
        assert!(report.album_groups.is_empty());
    }

    #[test]
    fn multibyte_utf8_cjk_paths_straddling_byte_11_and_sacd_uris_never_panic() {
        // Exact regression check: byte index 11 falls inside '库' (bytes 9..12) and '曲' (bytes 9..12)
        let cn_path_24 = r"E:\音乐库\周杰伦\叶惠美 [24-96]\03 - 晴天.flac";
        let cn_path_16 = r"E:\音乐库\周杰倫\葉惠美 [16-44]\03. 晴天.flac";
        let jp_path_dsd = r"D:\無損曲庫\山口百恵\百恵神話\01 秋桜.dsf";
        let jp_path_flac = r"D:\無損曲庫\山口百惠\百惠神话\01 秋樱.flac";
        let sacd_uri_jay = "sacd-iso://E:/音乐库/周杰伦 - 叶惠美.iso#track=3";
        let sacd_uri_upper = "  SACD-ISO://E:/音乐库/disc.iso#track=1  ";

        assert!(!cn_path_24.is_char_boundary(11));
        assert!(!cn_path_16.is_char_boundary(11));
        assert!(!jp_path_dsd.is_char_boundary(11));
        assert!(!jp_path_flac.is_char_boundary(11));

        assert!(!is_virtual_sacd_uri(cn_path_24));
        assert!(!is_virtual_sacd_uri(jp_path_dsd));
        assert!(is_virtual_sacd_uri(sacd_uri_jay));
        assert!(is_virtual_sacd_uri(sacd_uri_upper));

        // Non-ASCII phrases inside `contains_word_or_phrase` must advance on valid UTF-8 char boundaries
        // when boundary checks fail (e.g. adjacent ASCII alphanumerics around a 3-byte CJK char).
        assert!(!contains_word_or_phrase("a现场b c伴奏d", &["现场", "伴奏"]));
        assert!(contains_word_or_phrase("a现场b 晴天 (现场) 2004", &["伴奏", "现场"]));
        assert!(!contains_word_or_phrase(r"E:\音乐库\周杰伦\alive_instant", &["live", "inst"]));
        assert!(contains_word_or_phrase(r"E:\音乐库\周杰伦\晴天 (live)", &["live", "inst"]));

        let tmp = TempDir::new().unwrap();
        let db = Database::new_in_memory().unwrap();

        // Also include real physical files under multibyte CJK subdirectories
        let real_cjk_dir_a = tmp.path().join("音乐库").join("邓丽君 - 淡淡幽情 [24-96]");
        let real_cjk_dir_b = tmp.path().join("無損曲庫").join("鄧麗君 - 淡淡幽情 [16-44]");
        let real_file_a = real_cjk_dir_a.join("01 独上西楼.flac");
        let real_file_b = real_cjk_dir_b.join("01 獨上西樓.flac");
        write_patterned_file(&real_file_a, 42_000, 0x61);
        write_patterned_file(&real_file_b, 21_000, 0x62);

        db.upsert_local_album(&make_album(
            "utf8-jay-24",
            "叶惠美 [24-96]",
            "周杰伦",
            "FLAC 24bit/96kHz",
            96_000,
            24,
            Path::new(r"E:\音乐库\周杰伦\叶惠美 [24-96]"),
        ))
        .unwrap();
        db.upsert_local_album(&make_album(
            "utf8-jay-16",
            "葉惠美 [16-44]",
            "周杰倫",
            "FLAC 16bit/44.1kHz",
            44_100,
            16,
            Path::new(r"E:\音乐库\周杰倫\葉惠美 [16-44]"),
        ))
        .unwrap();
        db.upsert_local_album(&make_album(
            "utf8-jay-sacd",
            "叶惠美 [SACD]",
            "周杰伦",
            "DSD64",
            2_822_400,
            1,
            Path::new(r"E:\音乐库\周杰伦\叶惠美 [SACD]"),
        ))
        .unwrap();
        db.upsert_local_album(&make_album(
            "utf8-momoe-dsd",
            "百恵神話",
            "山口百恵",
            "DSD64",
            2_822_400,
            1,
            Path::new(r"D:\無損曲庫\山口百恵\百恵神話"),
        ))
        .unwrap();
        db.upsert_local_album(&make_album(
            "utf8-momoe-cd",
            "百惠神话",
            "山口百惠",
            "FLAC 16bit/44.1kHz",
            44_100,
            16,
            Path::new(r"D:\無損曲庫\山口百惠\百惠神话"),
        ))
        .unwrap();
        db.upsert_local_album(&make_album(
            "utf8-teresa-24",
            "淡淡幽情 [24-96]",
            "邓丽君",
            "FLAC 24bit/96kHz",
            96_000,
            24,
            &real_cjk_dir_a,
        ))
        .unwrap();
        db.upsert_local_album(&make_album(
            "utf8-teresa-16",
            "淡淡幽情 [16-44]",
            "鄧麗君",
            "FLAC 16bit/44.1kHz",
            44_100,
            16,
            &real_cjk_dir_b,
        ))
        .unwrap();

        db.replace_album_tracks(
            "utf8-jay-24",
            &[make_track(
                "utf8-t-jay-24",
                "utf8-jay-24",
                3,
                "03 - 晴天 [24-96]",
                "周杰伦",
                Path::new(cn_path_24),
                269.5,
                "FLAC",
                96_000,
                24,
                2950,
            )],
        )
        .unwrap();
        db.replace_album_tracks(
            "utf8-jay-16",
            &[make_track(
                "utf8-t-jay-16",
                "utf8-jay-16",
                3,
                "03. 晴天",
                "周杰倫",
                Path::new(cn_path_16),
                269.4,
                "FLAC",
                44_100,
                16,
                910,
            )],
        )
        .unwrap();
        db.replace_album_tracks(
            "utf8-jay-sacd",
            &[make_track(
                "utf8-t-jay-sacd",
                "utf8-jay-sacd",
                3,
                "03. 晴天 (SACD)",
                "周杰伦",
                Path::new("sacd-iso://E:/音乐库/disc.iso#track=1"),
                269.6,
                "DSD64",
                2_822_400,
                1,
                5645,
            )],
        )
        .unwrap();
        db.replace_album_tracks(
            "utf8-momoe-dsd",
            &[make_track(
                "utf8-t-momoe-dsd",
                "utf8-momoe-dsd",
                1,
                "01 秋桜",
                "山口百恵",
                Path::new(jp_path_dsd),
                215.0,
                "DSD64",
                2_822_400,
                1,
                5645,
            )],
        )
        .unwrap();
        db.replace_album_tracks(
            "utf8-momoe-cd",
            &[make_track(
                "utf8-t-momoe-cd",
                "utf8-momoe-cd",
                1,
                "01 秋樱",
                "山口百惠",
                Path::new(jp_path_flac),
                215.2,
                "FLAC",
                44_100,
                16,
                840,
            )],
        )
        .unwrap();
        db.replace_album_tracks(
            "utf8-teresa-24",
            &[make_track(
                "utf8-t-teresa-24",
                "utf8-teresa-24",
                1,
                "01 独上西楼",
                "邓丽君",
                &real_file_a,
                168.0,
                "FLAC",
                96_000,
                24,
                2800,
            )],
        )
        .unwrap();
        db.replace_album_tracks(
            "utf8-teresa-16",
            &[make_track(
                "utf8-t-teresa-16",
                "utf8-teresa-16",
                1,
                "01 獨上西樓",
                "鄧麗君",
                &real_file_b,
                168.2,
                "FLAC",
                44_100,
                16,
                880,
            )],
        )
        .unwrap();

        let cancel = DedupScanCancelToken::new();
        let report = scan_full_library_dedup(&db, true, &cancel, |_| {}).unwrap();

        assert_eq!(report.scanned_tracks, 7);
        assert_eq!(report.scanned_albums, 7);
        assert_eq!(report.track_groups.len(), 3);
        assert_eq!(report.album_groups.len(), 3);

        let jay_grp = report
            .track_groups
            .iter()
            .find(|g| g.members.iter().any(|m| m.track.id == "utf8-t-jay-sacd"))
            .expect("Jay Chou 3-way UTF-8 + SACD cluster found");
        assert_eq!(jay_grp.members.len(), 3);
        assert_eq!(jay_grp.members[0].track.id, "utf8-t-jay-sacd");
        assert!(jay_grp.members[0].shared_backing);
        assert!(jay_grp.members[0].recommended_keep);
    }
}
