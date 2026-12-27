//! HiResDesk v6.1 — Portable DAP Full-Device Exact & Similar Deduplication, Audiophile Quality
//! Wash Engine, and 6-Source Forensic Precision Cover Rematching.
//!
//! Architectural Redlines & WPD MTP Iron Law:
//! - NEVER opens `WPD IStream` over USB during deduplication scanning (`scan_dap_full_dedup`
//!   operates strictly on `DapLibrarySnapshot`, local `Filesystem` paths, or already-materialized
//!   `%LOCALAPPDATA%\HiResDesk\dap_cache` hits).
//! - NEVER holds `io_lock` during HTTP cover search or image downloads (`batch_rematch_dap_covers`
//!   runs `buffer_unordered(2)` HTTP validation completely lock-free and applies device/cache
//!   cover updates cleanly one album at a time).
//! - Zero unsafe UTF-8 `&str[..N]` byte slicing anywhere.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::Arc;

use chrono::Utc;
use futures_util::stream::{self, StreamExt};
use serde::{Deserialize, Serialize};
use tauri::Emitter;
use tracing::{debug, info, warn};

use crate::artwork::world_cover::{
    inspect_image_dimensions, is_acceptable_sleeve_dimensions, sleeve_squareness_bonus,
    AlbumForensics, BatchCoverRematchSummary, CoverRematchProgressEvent,
};
use crate::artwork::ArtworkService;
use crate::audio::full_dedup::{
    compute_artist_similarity, compute_audiophile_album_quality_score,
    compute_audiophile_track_quality_score, compute_three_window_md5, compute_tracklist_jaccard,
    fold_cjk_and_fullwidth, has_conflicting_number_tokens, is_generic_placeholder_title,
    is_specific_title_for_unknown_artist, is_unknown_artist_str, normalize_artist_profile,
    normalize_title_and_qualifier, representative_title_shingles, strip_redundant_leading_artist,
    take_char_prefix, text_similarity, ArtistProfile,
};
use crate::error::{AppError, AppResult};
use crate::models::{
    AlbumCoverUpdateResult, CachedDapTrackMeta, DapAlbum, DapDeleteRequest, DapDeviceInfo,
    DapLibrarySnapshot, DapTrack, DapTransport, LocalAlbum, LocalTrack, OnlineCoverCandidate,
};

use super::{
    dap_track_meta_cache_key, device_root_path, diff_sync,
    estimate_unprobed_track_bitrate_and_duration, fs_backend, infer_filename_metadata,
    infer_folder_metadata, is_valid_dap_cache_hit, parse_spec_hint_for_track,
    rel_path_is_equal_or_under, sort_dap_tracks, tags, DapService, DapServiceInner,
};

/// Tauri event name emitted during batch DAP precision cover re-matching.
pub const DAP_COVER_REMATCH_PROGRESS_EVENT: &str = "dap:cover-rematch-progress";

const MIN_FINGERPRINT_FILE_BYTES: u64 = 4096;
const MAX_FUZZY_BUCKET_LEN: usize = 64;
const SINGLE_REMATCH_MIN_SCORE: f32 = 0.56;
const DEFAULT_MISSING_MIN_SCORE: f32 = 0.55;
const DEFAULT_OVERWRITE_MIN_SCORE: f32 = 0.64;

fn default_true() -> bool {
    true
}

// ============================================================================
// Public IPC DTOs
// ============================================================================

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DapDedupTrackMember {
    pub track: DapTrack,
    pub album_title: String,
    pub relative_path: String,
    pub storage_name: String,
    pub size_bytes: u64,
    pub quality_score: u64,
    pub recommended_keep: bool,
    pub has_cover: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DapDedupTrackGroup {
    pub group_key: String,
    pub display_title: String,
    pub display_artist: String,
    pub match_kind: String,
    pub similarity: f32,
    pub recoverable_bytes: u64,
    pub members: Vec<DapDedupTrackMember>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DapDedupAlbumMember {
    pub album: DapAlbum,
    pub quality_score: u64,
    pub total_bytes: u64,
    pub recommended_keep: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DapDedupAlbumGroup {
    pub group_key: String,
    pub normalized_title: String,
    pub display_title: String,
    pub artist: String,
    pub match_kind: String,
    pub similarity: f32,
    pub recoverable_bytes: u64,
    pub editions: Vec<DapDedupAlbumMember>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DapFullDedupReport {
    pub device_id: String,
    pub device_name: String,
    pub track_groups: Vec<DapDedupTrackGroup>,
    pub album_groups: Vec<DapDedupAlbumGroup>,
    pub scanned_tracks: u32,
    pub scanned_albums: u32,
    pub track_recoverable_bytes: u64,
    pub album_recoverable_bytes: u64,
    pub include_similar: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DapDedupCleanupRequest {
    pub device_id: String,
    pub target_kind: String,
    pub delete_ids: Vec<String>,
    #[serde(default)]
    pub keep_ids: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DapDedupCleanupResult {
    pub deleted_tracks: u32,
    pub deleted_albums: u32,
    pub freed_bytes: u64,
    pub message: String,
    pub snapshot: DapLibrarySnapshot,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DapBatchCoverRematchRequest {
    pub device_id: String,
    pub mode: String,
    #[serde(default)]
    pub album_ids: Option<Vec<String>>,
    #[serde(default = "default_true")]
    pub write_to_device_folder: bool,
    #[serde(default)]
    pub embed_to_tracks: bool,
    #[serde(default)]
    pub min_score: Option<f32>,
}

// ============================================================================
// Internal Clustering Structures & Union-Find
// ============================================================================

#[derive(Debug, Clone)]
struct PreparedDapTrack {
    track: DapTrack,
    album_title: String,
    has_cover: bool,
    size_bytes: u64,
    quality_score: u64,
    local_path: Option<PathBuf>,
    local_path_key: String,
    canonical_format: String,
    eff_sample_rate: u32,
    eff_bit_depth: u16,
    eff_bitrate_kbps: u32,
    artist_profile: ArtistProfile,
    norm_title: String,
    norm_title_or_stem: String,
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

struct DapRematchRunningGuard(Arc<DapServiceInner>);

impl Drop for DapRematchRunningGuard {
    fn drop(&mut self) {
        self.0.cover_rematch_running.store(false, Ordering::SeqCst);
    }
}

#[cfg(test)]
pub(crate) type MockDapBatchResolver =
    Arc<dyn Fn(&DapAlbum) -> Vec<(OnlineCoverCandidate, Vec<u8>, String)> + Send + Sync>;

pub(super) enum DapBatchProvider {
    Live,
    #[cfg(test)]
    Mock(MockDapBatchResolver),
}

// ============================================================================
// Core Implementation Methods Backing `DapService`
// ============================================================================

impl DapService {
    pub(super) fn scan_dap_full_dedup_impl(
        &self,
        device_id: Option<&str>,
        include_similar: bool,
    ) -> AppResult<DapFullDedupReport> {
        let (device, snapshot) = self.resolve_snapshot_for_dedup_or_cover(device_id)?;

        let device_albums: Vec<DapAlbum> = snapshot
            .albums
            .into_iter()
            .filter(|a| a.device_id == device.device_id)
            .collect();
        let device_tracks: Vec<DapTrack> = snapshot
            .tracks
            .into_iter()
            .filter(|t| t.device_id == device.device_id)
            .collect();

        let scanned_tracks = device_tracks.len().min(u32::MAX as usize) as u32;
        let scanned_albums = device_albums.len().min(u32::MAX as usize) as u32;

        let album_map: HashMap<String, DapAlbum> = device_albums
            .iter()
            .map(|a| (a.id.clone(), a.clone()))
            .collect();

        let fs_root_opt = if device.transport == DapTransport::Filesystem {
            device_root_path(&device).ok()
        } else {
            None
        };
        let fs_storage_id = fs_backend::fs_storage_id(&device.device_id);

        let mut prepared_tracks: Vec<PreparedDapTrack> = Vec::with_capacity(device_tracks.len());
        for mut track in device_tracks {
            let alb_opt = album_map.get(&track.album_id);
            let (rescued_artist, rescued_title) =
                rescue_dap_track_artist_and_title(&track, alb_opt);

            if track.artist.trim().is_empty() || is_unknown_artist_str(&track.artist) {
                if !rescued_artist.is_empty() {
                    track.artist = rescued_artist.clone();
                }
            }
            if track.title.trim().is_empty() || track.title.trim().starts_with('_') {
                if !rescued_title.is_empty() {
                    track.title = rescued_title.clone();
                }
            }

            // WPD MTP IRON LAW: NEVER open WPD IStream over USB!
            // - Filesystem: resolve local file path directly via `fs_backend::resolve_fs_object_path`.
            // - WpdMtp: check local `%LOCALAPPDATA%\HiResDesk\dap_cache` ONLY (`is_valid_dap_cache_hit`).
            let local_path = match device.transport {
                DapTransport::Filesystem => fs_root_opt.as_ref().and_then(|root| {
                    fs_backend::resolve_fs_object_path(root, &fs_storage_id, Some(&track.object_id))
                        .ok()
                        .map(|(p, _)| p)
                        .filter(|p| p.is_file())
                }),
                DapTransport::WpdMtp => self
                    .dap_track_cache_path(&device.device_id, &track.object_id, &track.file_name)
                    .ok()
                    .filter(|p| is_valid_dap_cache_hit(p, track.size_bytes)),
                DapTransport::LanWifi => None,
            };

            let local_path_key = local_path
                .as_ref()
                .map(|p| normalize_lexical_key(&p.to_string_lossy()))
                .unwrap_or_default();

            let size_bytes = if track.size_bytes > 0 {
                track.size_bytes
            } else if let Some(ref lp) = local_path {
                fs::metadata(lp).map(|m| m.len()).unwrap_or(0)
            } else {
                0
            };

            let (eff_sr, eff_bd, eff_br, eff_dur, quality_score) =
                compute_dap_track_effective_specs_and_score(&track, alb_opt, size_bytes);
            let canonical_format = canonical_dap_track_format(&track, eff_sr);

            let artist_source = if !rescued_artist.is_empty() {
                rescued_artist.as_str()
            } else {
                track.artist.as_str()
            };
            let title_source = if !rescued_title.is_empty() {
                rescued_title.as_str()
            } else {
                track.title.as_str()
            };

            let artist_profile = normalize_artist_profile(artist_source);
            let (raw_norm_title, mut qualifier) = normalize_title_and_qualifier(title_source);
            let norm_title =
                strip_redundant_leading_artist(&raw_norm_title, &artist_profile.full_norm);

            let (stem_norm, stem_qual) = normalize_file_stem_for_exact_bucket(&track.file_name);
            if qualifier.is_empty() && !stem_qual.is_empty() {
                qualifier = stem_qual;
            }
            let norm_title_or_stem =
                if !norm_title.is_empty() && !is_generic_placeholder_title(&norm_title) {
                    norm_title.clone()
                } else {
                    strip_redundant_leading_artist(&stem_norm, &artist_profile.full_norm)
                };

            let album_title = alb_opt
                .map(|a| a.title.clone())
                .filter(|t| !t.trim().is_empty())
                .unwrap_or_else(|| track.album_title.clone());
            let has_cover = alb_opt.is_some_and(dap_album_has_cover_on_disk);

            prepared_tracks.push(PreparedDapTrack {
                track,
                album_title,
                has_cover,
                size_bytes,
                quality_score,
                local_path,
                local_path_key,
                canonical_format,
                eff_sample_rate: eff_sr,
                eff_bit_depth: eff_bd,
                eff_bitrate_kbps: eff_br,
                artist_profile,
                norm_title,
                norm_title_or_stem,
                qualifier,
                dur_secs: clean_duration(eff_dur),
            });
        }

        let (track_groups, track_recoverable_bytes) =
            cluster_dap_tracks(&prepared_tracks, include_similar);
        let (album_groups, album_recoverable_bytes) =
            cluster_dap_albums(device_albums, &prepared_tracks, include_similar);

        Ok(DapFullDedupReport {
            device_id: device.device_id,
            device_name: device.name,
            track_groups,
            album_groups,
            scanned_tracks,
            scanned_albums,
            track_recoverable_bytes,
            album_recoverable_bytes,
            include_similar,
        })
    }

    pub(super) fn execute_dap_dedup_cleanup_impl(
        &self,
        req: DapDedupCleanupRequest,
    ) -> AppResult<DapDedupCleanupResult> {
        let kind = req.target_kind.trim().to_ascii_lowercase();
        if kind != "tracks" && kind != "albums" {
            return Err(AppError::InvalidInput(format!(
                "无效的播放器去重清理类型 '{}': 仅支持 'tracks' 或 'albums'",
                req.target_kind
            )));
        }

        let explicit_dev = if req.device_id.trim().is_empty() {
            None
        } else {
            Some(req.device_id.trim())
        };
        let (device, snapshot) = self.resolve_snapshot_for_dedup_or_cover(explicit_dev)?;
        let target_dev_id = device.device_id.clone();

        let keep_set: HashSet<String> = req
            .keep_ids
            .iter()
            .map(|s| normalize_dap_entity_id(s))
            .filter(|s| !s.is_empty())
            .collect();

        let mut delete_set: HashSet<String> = HashSet::with_capacity(req.delete_ids.len());
        for raw_del in &req.delete_ids {
            let clean = normalize_dap_entity_id(raw_del);
            if !clean.is_empty() && !keep_set.contains(&clean) {
                delete_set.insert(clean);
            }
        }

        if delete_set.is_empty() {
            return Ok(DapDedupCleanupResult {
                deleted_tracks: 0,
                deleted_albums: 0,
                freed_bytes: 0,
                message: "没有需要清理的重复项目".to_string(),
                snapshot,
            });
        }

        let tracks_before = snapshot
            .tracks
            .iter()
            .filter(|t| t.device_id == target_dev_id)
            .count() as u32;
        let albums_before = snapshot
            .albums
            .iter()
            .filter(|a| a.device_id == target_dev_id)
            .count() as u32;

        if kind == "tracks" {
            let mut protected_oids: HashSet<String> = HashSet::new();
            for tr in &snapshot.tracks {
                if tr.device_id != target_dev_id {
                    continue;
                }
                let tid = normalize_dap_entity_id(&tr.id);
                let oid = tr.object_id.trim();
                if keep_set.contains(&tid) || keep_set.contains(oid) || !tr.can_delete {
                    if !oid.is_empty() {
                        protected_oids.insert(oid.to_string());
                    }
                }
            }

            let mut object_ids: Vec<String> = Vec::new();
            let mut seen_oids: HashSet<String> = HashSet::new();
            let mut authorized_track_ids: HashSet<String> = HashSet::new();
            let mut matched_tracks: u32 = 0;

            for tr in &snapshot.tracks {
                if tr.device_id != target_dev_id || !tr.can_delete {
                    continue;
                }
                let tid = normalize_dap_entity_id(&tr.id);
                let oid = tr.object_id.trim();
                if oid.is_empty()
                    || keep_set.contains(&tid)
                    || keep_set.contains(oid)
                    || protected_oids.contains(oid)
                {
                    continue;
                }
                if delete_set.contains(&tid) || delete_set.contains(oid) {
                    matched_tracks = matched_tracks.saturating_add(1);
                    authorized_track_ids.insert(tr.id.clone());
                    if seen_oids.insert(oid.to_string()) {
                        object_ids.push(oid.to_string());
                    }
                }
            }

            if object_ids.is_empty() {
                return Ok(DapDedupCleanupResult {
                    deleted_tracks: 0,
                    deleted_albums: 0,
                    freed_bytes: 0,
                    message: "所选曲目均受保留列表或只读权限保护，未执行删除".to_string(),
                    snapshot,
                });
            }

            let del_res = self.delete_items(DapDeleteRequest {
                device_id: target_dev_id.clone(),
                object_ids,
            })?;

            let surviving_track_ids: HashSet<&str> = del_res
                .snapshot
                .tracks
                .iter()
                .filter(|t| t.device_id == target_dev_id)
                .map(|t| t.id.as_str())
                .collect();
            let removed_authorized = authorized_track_ids
                .iter()
                .filter(|id| !surviving_track_ids.contains(id.as_str()))
                .count() as u32;
            let albums_after = del_res
                .snapshot
                .albums
                .iter()
                .filter(|a| a.device_id == target_dev_id)
                .count() as u32;

            let deleted_tracks = if removed_authorized > 0 {
                removed_authorized
            } else {
                matched_tracks.min(del_res.deleted_count)
            };
            let deleted_albums = albums_before.saturating_sub(albums_after);
            let message = format!(
                "已从 {} 清理 {} 首重复/低规格曲目（释放 {:.1} MB）",
                device.name,
                deleted_tracks,
                (del_res.freed_bytes as f64) / (1024.0 * 1024.0)
            );

            Ok(DapDedupCleanupResult {
                deleted_tracks,
                deleted_albums,
                freed_bytes: del_res.freed_bytes,
                message,
                snapshot: del_res.snapshot,
            })
        } else {
            let protected_storage_roots: HashSet<String> = device
                .storages
                .iter()
                .map(|s| s.storage_id.trim().to_string())
                .collect();

            let dev_albums: Vec<&DapAlbum> = snapshot
                .albums
                .iter()
                .filter(|a| a.device_id == target_dev_id)
                .collect();

            // Determine which albums are explicitly targeted for deletion (and NOT in keep_ids).
            let mut target_delete_album_ids: HashSet<String> = HashSet::new();
            for alb in &dev_albums {
                let aid = normalize_dap_entity_id(&alb.id);
                let foid = alb.folder_object_id.trim();
                if keep_set.contains(&aid) || keep_set.contains(foid) {
                    continue;
                }
                if delete_set.contains(&aid) || delete_set.contains(foid) {
                    target_delete_album_ids.insert(alb.id.clone());
                }
            }

            // Collect folder_object_ids & relative_paths of ALL kept / surviving albums
            // (`keep_ids` + any album NOT being deleted) so a shared folder or parent folder
            // is NEVER deleted when a kept album lives inside it!
            let mut protected_folder_oids: HashSet<String> = HashSet::new();
            let mut surviving_album_dirs: Vec<(String, String)> = Vec::new();
            for alb in &dev_albums {
                let aid = normalize_dap_entity_id(&alb.id);
                let foid = alb.folder_object_id.trim();
                let is_kept =
                    keep_set.contains(&aid) || keep_set.contains(foid) || !target_delete_album_ids.contains(&alb.id);
                if is_kept {
                    if !foid.is_empty() {
                        protected_folder_oids.insert(foid.to_string());
                    }
                    let rel = alb.relative_path.trim().trim_matches('/').to_string();
                    if !rel.is_empty() {
                        surviving_album_dirs.push((alb.storage_id.clone(), rel));
                    }
                }
            }

            let mut object_ids: Vec<String> = Vec::new();
            let mut seen_oids: HashSet<String> = HashSet::new();
            let mut authorized_album_ids: HashSet<String> = HashSet::new();
            let mut matched_albums: u32 = 0;

            for alb in &dev_albums {
                if !target_delete_album_ids.contains(&alb.id) {
                    continue;
                }
                let foid = alb.folder_object_id.trim();
                if foid.is_empty()
                    || foid.eq_ignore_ascii_case("DEVICE")
                    || foid == "fs_path::"
                    || protected_storage_roots.contains(foid)
                    || protected_folder_oids.contains(foid)
                {
                    continue;
                }

                let alb_rel = alb.relative_path.trim().trim_matches('/');
                let encloses_surviving = !alb_rel.is_empty()
                    && surviving_album_dirs.iter().any(|(sid, surv_rel)| {
                        (sid.is_empty() || sid == &alb.storage_id)
                            && rel_path_is_equal_or_under(surv_rel, alb_rel)
                    });
                if encloses_surviving {
                    continue;
                }

                matched_albums = matched_albums.saturating_add(1);
                authorized_album_ids.insert(alb.id.clone());
                if seen_oids.insert(foid.to_string()) {
                    object_ids.push(foid.to_string());
                }
            }

            if object_ids.is_empty() {
                return Ok(DapDedupCleanupResult {
                    deleted_tracks: 0,
                    deleted_albums: 0,
                    freed_bytes: 0,
                    message: "所选专辑与保留专辑共享目录或受保护，已安全跳过删除".to_string(),
                    snapshot,
                });
            }

            let del_res = self.delete_items(DapDeleteRequest {
                device_id: target_dev_id.clone(),
                object_ids,
            })?;

            let tracks_after = del_res
                .snapshot
                .tracks
                .iter()
                .filter(|t| t.device_id == target_dev_id)
                .count() as u32;
            let surviving_album_ids: HashSet<&str> = del_res
                .snapshot
                .albums
                .iter()
                .filter(|a| a.device_id == target_dev_id)
                .map(|a| a.id.as_str())
                .collect();
            let removed_authorized = authorized_album_ids
                .iter()
                .filter(|id| !surviving_album_ids.contains(id.as_str()))
                .count() as u32;

            let deleted_albums = if removed_authorized > 0 {
                removed_authorized
            } else {
                matched_albums.min(del_res.deleted_count)
            };
            let deleted_tracks = tracks_before.saturating_sub(tracks_after);
            let message = format!(
                "已从 {} 清理 {} 张重复/低规格专辑（共 {} 首曲目，释放 {:.1} MB）",
                device.name,
                deleted_albums,
                deleted_tracks,
                (del_res.freed_bytes as f64) / (1024.0 * 1024.0)
            );

            Ok(DapDedupCleanupResult {
                deleted_tracks,
                deleted_albums,
                freed_bytes: del_res.freed_bytes,
                message,
                snapshot: del_res.snapshot,
            })
        }
    }

    pub(super) async fn search_dap_precision_covers_impl(
        &self,
        device_id: &str,
        album_id: Option<&str>,
        artist: &str,
        album: &str,
        custom_query: Option<&str>,
    ) -> AppResult<Vec<OnlineCoverCandidate>> {
        let artwork = self.require_artwork_service()?;

        if let Some(cq) = custom_query.map(str::trim).filter(|s| !s.is_empty()) {
            return artwork.search_online_covers(artist, album, Some(cq)).await;
        }

        let clean_album_id = album_id
            .map(normalize_dap_entity_id)
            .filter(|s| !s.is_empty());

        let forensics = if let Some(ref aid) = clean_album_id {
            let found = self
                .find_dap_album_and_tracks_async(device_id, aid)
                .await;
            if let Some((dap_album, dap_tracks)) = found {
                build_dap_album_forensics(&dap_album, &dap_tracks, artist, album)
            } else {
                AlbumForensics::from_artist_album_pair(artist, album)
            }
        } else {
            AlbumForensics::from_artist_album_pair(artist, album)
        };

        artwork.execute_forensic_cover_search(&forensics).await
    }

    pub(super) async fn rematch_dap_album_cover_impl(
        &self,
        device_id: &str,
        album_id: &str,
        write_to_device_folder: bool,
        embed_to_tracks: bool,
    ) -> AppResult<AlbumCoverUpdateResult> {
        let clean_album_id = normalize_dap_entity_id(album_id);
        if clean_album_id.is_empty() {
            return Err(AppError::InvalidInput("播放器专辑 ID 不能为空".to_string()));
        }

        let artwork = self.require_artwork_service()?;
        let (dap_album, _) = self
            .find_dap_album_and_tracks_async(device_id, &clean_album_id)
            .await
            .ok_or_else(|| {
                AppError::NotFound(format!("未找到播放器专辑: {clean_album_id}"))
            })?;

        let eff_device_id = if device_id.trim().is_empty() {
            dap_album.device_id.clone()
        } else {
            device_id.trim().to_string()
        };

        let candidates = self
            .search_dap_precision_covers_impl(
                &eff_device_id,
                Some(&clean_album_id),
                &dap_album.artist,
                &dap_album.title,
                None,
            )
            .await?;

        for cand in candidates
            .into_iter()
            .filter(|c| c.score >= SINGLE_REMATCH_MIN_SCORE)
            .take(6)
        {
            let Ok((bytes, ext)) = artwork.download_image_bytes(&cand.image_url).await else {
                continue;
            };

            let Some((w, h)) = inspect_image_dimensions(&bytes) else {
                debug!(
                    "DAP single cover rematch skipped candidate {} ({}): unreadable image header",
                    cand.id, cand.image_url
                );
                continue;
            };

            let min_dim = w.min(h);
            let ratio = (w as f32) / (h as f32);
            if min_dim < 280 || !(0.72..=1.38).contains(&ratio) {
                debug!(
                    "DAP single cover rematch rejected candidate {} ({}x{}, ratio={:.2})",
                    cand.id, w, h, ratio
                );
                continue;
            }

            let res = self
                .apply_rematched_cover_to_dap_album(
                    &eff_device_id,
                    &clean_album_id,
                    bytes,
                    &ext,
                    write_to_device_folder,
                    embed_to_tracks,
                    &cand.source,
                )
                .await?;

            info!(
                "High-precision rematched DAP cover for '{}' via {} ({}x{}, score={:.2})",
                dap_album.title, cand.source, w, h, cand.score
            );
            return Ok(res);
        }

        Err(AppError::NotFound(format!(
            "未能为播放器专辑「{}」找到满足高精度阈值与尺寸校验的在线封面",
            dap_album.title
        )))
    }

    pub(super) async fn batch_rematch_dap_covers_impl(
        &self,
        req: DapBatchCoverRematchRequest,
    ) -> AppResult<BatchCoverRematchSummary> {
        self.batch_rematch_dap_covers_with_provider(req, DapBatchProvider::Live)
            .await
    }

    pub(super) async fn batch_rematch_dap_covers_with_provider(
        &self,
        req: DapBatchCoverRematchRequest,
        provider: DapBatchProvider,
    ) -> AppResult<BatchCoverRematchSummary> {
        let mode = req.mode.trim().to_ascii_lowercase();
        if !matches!(mode.as_str(), "selected" | "missing_only" | "all_overwrite") {
            return Err(AppError::InvalidInput(format!(
                "不支持的播放器封面重匹配模式: {}",
                req.mode
            )));
        }

        if self
            .inner
            .cover_rematch_running
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return Err(AppError::InvalidInput(
                "已有播放器批量封面高精度重匹配任务正在运行".to_string(),
            ));
        }
        let _running_guard = DapRematchRunningGuard(Arc::clone(&self.inner));
        self.inner.cover_rematch_cancel.store(false, Ordering::SeqCst);
        self.inner.enrich_gen.fetch_add(1, Ordering::SeqCst);

        let live_artwork = if matches!(provider, DapBatchProvider::Live) {
            Some(self.require_artwork_service()?)
        } else {
            None
        };

        let dap_for_snap = self.clone();
        let req_dev_owned = req.device_id.trim().to_string();
        let (device, snapshot) = tokio::task::spawn_blocking(move || {
            let opt = if req_dev_owned.is_empty() {
                None
            } else {
                Some(req_dev_owned.as_str())
            };
            dap_for_snap.resolve_snapshot_for_dedup_or_cover(opt)
        })
        .await
        .map_err(|e| AppError::Internal(format!("读取播放器快照任务异常: {e}")))??;

        let target_device_id = device.device_id.clone();
        let device_albums: Vec<DapAlbum> = snapshot
            .albums
            .into_iter()
            .filter(|a| a.device_id == target_device_id)
            .collect();

        let work_albums: Vec<DapAlbum> = match mode.as_str() {
            "missing_only" => device_albums
                .into_iter()
                .filter(|alb| !dap_album_has_cover_on_disk(alb))
                .collect(),
            "selected" => {
                let ids = req.album_ids.unwrap_or_default();
                let by_id: HashMap<String, DapAlbum> = device_albums
                    .into_iter()
                    .map(|a| (normalize_dap_entity_id(&a.id), a))
                    .collect();
                let mut seen = HashSet::with_capacity(ids.len());
                let mut list = Vec::with_capacity(ids.len());
                for raw_id in ids {
                    let clean = normalize_dap_entity_id(&raw_id);
                    if !clean.is_empty() && seen.insert(clean.clone()) {
                        if let Some(alb) = by_id.get(&clean) {
                            list.push(alb.clone());
                        }
                    }
                }
                list
            }
            "all_overwrite" => device_albums,
            _ => Vec::new(),
        };

        let total = work_albums.len() as u32;
        if total == 0 {
            self.emit_dap_cover_rematch_progress(&CoverRematchProgressEvent {
                running: false,
                done: 0,
                total: 0,
                updated: 0,
                skipped: 0,
                failed: 0,
                current_album_id: String::new(),
                current_album_title: String::new(),
                current_artist: String::new(),
                matched_source: None,
                matched_score: None,
                matched_resolution: None,
                cancelled: false,
            });
            return Ok(BatchCoverRematchSummary::default());
        }

        self.emit_dap_cover_rematch_progress(&CoverRematchProgressEvent {
            running: true,
            done: 0,
            total,
            updated: 0,
            skipped: 0,
            failed: 0,
            current_album_id: work_albums[0].id.clone(),
            current_album_title: work_albums[0].title.clone(),
            current_artist: work_albums[0].artist.clone(),
            matched_source: None,
            matched_score: None,
            matched_resolution: None,
            cancelled: false,
        });

        enum FetchStageOutcome {
            Ready {
                source: String,
                score: f32,
                resolution: String,
                bytes: Vec<u8>,
                ext: String,
                has_existing_cover: bool,
            },
            Skipped,
            Failed,
            Cancelled,
        }

        let provider = Arc::new(provider);
        let explicit_min_score = req.min_score.map(|s| s.clamp(0.30, 0.99));
        let is_selected_mode = mode == "selected";
        let write_to_device_folder = req.write_to_device_folder;
        let embed_to_tracks = req.embed_to_tracks;

        // Stage 1: Concurrent 2-way HTTP search + download + image dimension validation
        // strictly WITHOUT holding `io_lock`.
        let svc_for_stream = self.clone();
        let provider_for_stream = Arc::clone(&provider);
        let artwork_for_stream = live_artwork.clone();
        let dev_id_for_stream = target_device_id.clone();

        let mut fetch_stream = stream::iter(work_albums)
            .map(move |album| {
                let svc = svc_for_stream.clone();
                let provider = Arc::clone(&provider_for_stream);
                let live_artwork = artwork_for_stream.clone();
                let dev_id = dev_id_for_stream.clone();

                async move {
                    if svc.inner.cover_rematch_cancel.load(Ordering::SeqCst) {
                        return (album, FetchStageOutcome::Cancelled);
                    }

                    let (has_existing_cover, existing_dims) =
                        inspect_existing_dap_album_cover(&album);
                    let existing_is_hi_res = matches!(
                        existing_dims,
                        Some((ew, eh)) if ew >= 1000 && eh >= 1000
                    );
                    let effective_min_score = explicit_min_score.unwrap_or(if has_existing_cover {
                        DEFAULT_OVERWRITE_MIN_SCORE
                    } else {
                        DEFAULT_MISSING_MIN_SCORE
                    });

                    let outcome = match provider.as_ref() {
                        DapBatchProvider::Live => {
                            let Some(ref artwork) = live_artwork else {
                                return (album, FetchStageOutcome::Failed);
                            };
                            match svc
                                .search_dap_precision_covers_impl(
                                    &dev_id,
                                    Some(&album.id),
                                    &album.artist,
                                    &album.title,
                                    None,
                                )
                                .await
                            {
                                Ok(candidates) => {
                                    if svc.inner.cover_rematch_cancel.load(Ordering::SeqCst) {
                                        FetchStageOutcome::Cancelled
                                    } else if candidates.is_empty() {
                                        FetchStageOutcome::Failed
                                    } else {
                                        let qualifying: Vec<OnlineCoverCandidate> = candidates
                                            .into_iter()
                                            .filter(|c| c.score >= effective_min_score)
                                            .take(5)
                                            .collect();

                                        if qualifying.is_empty() {
                                            FetchStageOutcome::Skipped
                                        } else {
                                            let mut chosen: Option<FetchStageOutcome> = None;
                                            let mut rejected_by_quality_guard = false;

                                            for cand in qualifying {
                                                if svc
                                                    .inner
                                                    .cover_rematch_cancel
                                                    .load(Ordering::SeqCst)
                                                {
                                                    break;
                                                }
                                                let Ok((bytes, ext)) =
                                                    artwork.download_image_bytes(&cand.image_url).await
                                                else {
                                                    continue;
                                                };
                                                let Some((w, h)) =
                                                    inspect_image_dimensions(&bytes)
                                                else {
                                                    rejected_by_quality_guard = true;
                                                    continue;
                                                };
                                                if !is_acceptable_sleeve_dimensions(
                                                    w,
                                                    h,
                                                    has_existing_cover,
                                                ) {
                                                    rejected_by_quality_guard = true;
                                                    continue;
                                                }
                                                if existing_is_hi_res
                                                    && !is_selected_mode
                                                    && (w < 600 || h < 600)
                                                {
                                                    rejected_by_quality_guard = true;
                                                    continue;
                                                }

                                                let adj_score = (cand.score
                                                    + sleeve_squareness_bonus(w, h))
                                                .clamp(0.0, 1.0);
                                                chosen = Some(FetchStageOutcome::Ready {
                                                    source: cand.source,
                                                    score: adj_score,
                                                    resolution: format!("{w}x{h}"),
                                                    bytes,
                                                    ext,
                                                    has_existing_cover,
                                                });
                                                break;
                                            }

                                            if let Some(ready) = chosen {
                                                ready
                                            } else if svc
                                                .inner
                                                .cover_rematch_cancel
                                                .load(Ordering::SeqCst)
                                            {
                                                FetchStageOutcome::Cancelled
                                            } else if rejected_by_quality_guard || has_existing_cover
                                            {
                                                FetchStageOutcome::Skipped
                                            } else {
                                                FetchStageOutcome::Failed
                                            }
                                        }
                                    }
                                }
                                Err(_) => FetchStageOutcome::Failed,
                            }
                        }
                        #[cfg(test)]
                        DapBatchProvider::Mock(resolver) => {
                            let mock_items = resolver(&album);
                            if mock_items.is_empty() {
                                if svc.inner.cover_rematch_cancel.load(Ordering::SeqCst) {
                                    FetchStageOutcome::Cancelled
                                } else {
                                    FetchStageOutcome::Failed
                                }
                            } else {
                                let qualifying: Vec<(OnlineCoverCandidate, Vec<u8>, String)> =
                                    mock_items
                                        .into_iter()
                                        .filter(|(c, _, _)| c.score >= effective_min_score)
                                        .take(5)
                                        .collect();

                                if qualifying.is_empty() {
                                    FetchStageOutcome::Skipped
                                } else {
                                    let mut chosen: Option<FetchStageOutcome> = None;
                                    let mut rejected_by_quality_guard = false;

                                    for (cand, bytes, ext) in qualifying {
                                        if ArtworkService::validate_image_bytes(&bytes).is_err() {
                                            continue;
                                        }
                                        let Some((w, h)) = inspect_image_dimensions(&bytes) else {
                                            rejected_by_quality_guard = true;
                                            continue;
                                        };
                                        if !is_acceptable_sleeve_dimensions(
                                            w,
                                            h,
                                            has_existing_cover,
                                        ) {
                                            rejected_by_quality_guard = true;
                                            continue;
                                        }
                                        if existing_is_hi_res
                                            && !is_selected_mode
                                            && (w < 600 || h < 600)
                                        {
                                            rejected_by_quality_guard = true;
                                            continue;
                                        }

                                        let adj_score =
                                            (cand.score + sleeve_squareness_bonus(w, h))
                                                .clamp(0.0, 1.0);
                                        chosen = Some(FetchStageOutcome::Ready {
                                            source: cand.source,
                                            score: adj_score,
                                            resolution: format!("{w}x{h}"),
                                            bytes,
                                            ext,
                                            has_existing_cover,
                                        });
                                        break;
                                    }

                                    if let Some(ready) = chosen {
                                        ready
                                    } else if rejected_by_quality_guard || has_existing_cover {
                                        FetchStageOutcome::Skipped
                                    } else {
                                        FetchStageOutcome::Failed
                                    }
                                }
                            }
                        }
                    };

                    (album, outcome)
                }
            })
            .buffer_unordered(2);

        // Stage 2: Apply cover updates strictly ONE album at a time so MTP / filesystem writes,
        // SQLite snapshot cache flushes, and progress telemetry never contend.
        let mut done: u32 = 0;
        let mut updated: u32 = 0;
        let mut skipped: u32 = 0;
        let mut failed: u32 = 0;
        let mut last_match: (Option<String>, Option<f32>, Option<String>) = (None, None, None);

        while let Some((album, stage_outcome)) = fetch_stream.next().await {
            match stage_outcome {
                FetchStageOutcome::Cancelled => break,
                FetchStageOutcome::Ready {
                    source,
                    score,
                    resolution,
                    bytes,
                    ext,
                    has_existing_cover,
                } => {
                    let apply_res = self
                        .apply_rematched_cover_to_dap_album(
                            &target_device_id,
                            &album.id,
                            bytes,
                            &ext,
                            write_to_device_folder,
                            embed_to_tracks,
                            &source,
                        )
                        .await;

                    if apply_res.is_ok() {
                        updated = updated.saturating_add(1);
                        last_match = (Some(source), Some(score), Some(resolution));
                    } else if has_existing_cover {
                        skipped = skipped.saturating_add(1);
                    } else {
                        failed = failed.saturating_add(1);
                    }
                }
                FetchStageOutcome::Skipped => {
                    skipped = skipped.saturating_add(1);
                }
                FetchStageOutcome::Failed => {
                    failed = failed.saturating_add(1);
                }
            }

            done = done.saturating_add(1);
            let cancelled_now = self.inner.cover_rematch_cancel.load(Ordering::SeqCst);

            self.emit_dap_cover_rematch_progress(&CoverRematchProgressEvent {
                running: true,
                done,
                total,
                updated,
                skipped,
                failed,
                current_album_id: album.id,
                current_album_title: album.title,
                current_artist: album.artist,
                matched_source: last_match.0.clone(),
                matched_score: last_match.1,
                matched_resolution: last_match.2.clone(),
                cancelled: cancelled_now,
            });

            if cancelled_now {
                break;
            }
        }

        let was_cancelled = self.inner.cover_rematch_cancel.load(Ordering::SeqCst);
        self.emit_dap_cover_rematch_progress(&CoverRematchProgressEvent {
            running: false,
            done,
            total,
            updated,
            skipped,
            failed,
            current_album_id: String::new(),
            current_album_title: String::new(),
            current_artist: String::new(),
            matched_source: last_match.0,
            matched_score: last_match.1,
            matched_resolution: last_match.2,
            cancelled: was_cancelled,
        });

        Ok(BatchCoverRematchSummary {
            checked_count: done,
            updated_count: updated,
            skipped_count: skipped,
            failed_count: failed,
            cancelled: was_cancelled,
        })
    }

    pub(super) fn cancel_dap_cover_rematch_impl(&self) -> bool {
        self.inner.cover_rematch_cancel.store(true, Ordering::SeqCst);
        self.inner.cover_rematch_running.load(Ordering::SeqCst)
    }

    // ========================================================================
    // Snapshot, Artwork & Cache-Only Cover Application Helpers
    // ========================================================================

    fn require_artwork_service(&self) -> AppResult<Arc<ArtworkService>> {
        self.inner
            .artwork
            .lock()
            .map_err(|_| AppError::Internal("DAP artwork lock poisoned".to_string()))?
            .clone()
            .ok_or_else(|| AppError::Internal("在线封面服务尚未初始化".to_string()))
    }

    fn resolve_snapshot_for_dedup_or_cover(
        &self,
        device_id: Option<&str>,
    ) -> AppResult<(DapDeviceInfo, DapLibrarySnapshot)> {
        let req_dev = device_id.map(str::trim).filter(|s| !s.is_empty());

        if let Ok(snap) = self.inner.snapshot.lock() {
            if let Some(ref dev) = snap.device {
                let dev_matches = req_dev.is_none_or(|id| dev.device_id == id);
                let has_data =
                    snap.scanned_at > 0 || !snap.tracks.is_empty() || !snap.albums.is_empty();
                if dev_matches && has_data {
                    return Ok((dev.clone(), snap.clone()));
                }
            }
        }

        let mut snap = match req_dev {
            Some(id) => self.scan_library(Some(id))?,
            None => self.get_snapshot()?,
        };
        if snap.device.is_none() && req_dev.is_none() {
            snap = self.scan_library(None)?;
        }

        let dev = snap.device.clone().ok_or_else(|| {
            AppError::NotFound(
                "未检测到已连接的便携播放器，请检查 USB 连接或绑定存储卡目录".to_string(),
            )
        })?;

        Ok((dev, snap))
    }

    async fn find_dap_album_and_tracks_async(
        &self,
        device_id: &str,
        clean_album_id: &str,
    ) -> Option<(DapAlbum, Vec<DapTrack>)> {
        let (in_mem, snapshot_loaded) = {
            if let Ok(snap) = self.inner.snapshot.lock() {
                let loaded =
                    snap.scanned_at > 0 || !snap.albums.is_empty() || !snap.tracks.is_empty();
                let req_dev = device_id.trim();
                let found_alb = snap
                    .albums
                    .iter()
                    .find(|a| {
                        normalize_dap_entity_id(&a.id) == clean_album_id
                            && (req_dev.is_empty() || a.device_id == req_dev)
                    })
                    .cloned();
                if let Some(alb) = found_alb {
                    let trs: Vec<DapTrack> = snap
                        .tracks
                        .iter()
                        .filter(|t| t.album_id == alb.id && t.device_id == alb.device_id)
                        .cloned()
                        .collect();
                    (Some((alb, trs)), true)
                } else {
                    let dev_matches = req_dev.is_empty()
                        || snap.device.as_ref().is_some_and(|d| d.device_id == req_dev);
                    (None, loaded && dev_matches)
                }
            } else {
                (None, false)
            }
        };

        if in_mem.is_some() || snapshot_loaded {
            return in_mem;
        }

        let dap = self.clone();
        let dev_owned = device_id.trim().to_string();
        let aid_owned = clean_album_id.to_string();
        tokio::task::spawn_blocking(move || {
            dap.find_album_and_tracks_in_snapshot_or_scan(&dev_owned, &aid_owned)
                .ok()
        })
        .await
        .ok()
        .flatten()
    }

    fn is_dap_album_storage_read_only(&self, device_id: &str, clean_album_id: &str) -> bool {
        let Ok(snap) = self.inner.snapshot.lock() else {
            return false;
        };
        let req_dev = device_id.trim();
        let Some(alb) = snap.albums.iter().find(|a| {
            normalize_dap_entity_id(&a.id) == clean_album_id
                && (req_dev.is_empty() || a.device_id == req_dev)
        }) else {
            return false;
        };
        let Some(ref dev) = snap.device else {
            return false;
        };
        if dev.device_id != alb.device_id {
            return false;
        }
        dev.storages
            .iter()
            .find(|s| s.storage_id == alb.storage_id)
            .is_some_and(|s| s.read_only)
    }

    async fn apply_rematched_cover_to_dap_album(
        &self,
        device_id: &str,
        clean_album_id: &str,
        bytes: Vec<u8>,
        ext: &str,
        write_to_device_folder: bool,
        embed_to_tracks: bool,
        source_tag: &str,
    ) -> AppResult<AlbumCoverUpdateResult> {
        if (write_to_device_folder || embed_to_tracks)
            && !self.is_dap_album_storage_read_only(device_id, clean_album_id)
        {
            let dap = self.clone();
            let dev_owned = device_id.to_string();
            let aid_owned = clean_album_id.to_string();
            let bytes_for_dev = bytes.clone();
            let ext_owned = ext.to_string();

            let dev_res = tokio::task::spawn_blocking(move || {
                dap.set_album_cover_bytes(
                    &dev_owned,
                    &aid_owned,
                    &bytes_for_dev,
                    &ext_owned,
                    embed_to_tracks,
                )
            })
            .await
            .map_err(|e| AppError::Internal(format!("写入播放器设备封面线程异常: {e}")))?;

            match dev_res {
                Ok(res) => {
                    let _ = self.inner.db.record_cover_fetch_attempt(
                        &format!("dap::{clean_album_id}"),
                        "matched",
                        Some(source_tag),
                    );
                    return Ok(res);
                }
                Err(err) => {
                    warn!(
                        "Device folder cover write failed for DAP album '{}' ({err}); falling back to cache-only cover update",
                        clean_album_id
                    );
                }
            }
        }

        let dap = self.clone();
        let dev_owned = device_id.to_string();
        let aid_owned = clean_album_id.to_string();
        let ext_owned = ext.to_string();
        let src_owned = source_tag.to_string();
        tokio::task::spawn_blocking(move || {
            dap.apply_cached_cover_to_dap_album(
                &dev_owned,
                &aid_owned,
                &bytes,
                &ext_owned,
                &src_owned,
            )
        })
        .await
        .map_err(|e| AppError::Internal(format!("缓存播放器封面线程异常: {e}")))?
    }

    /// Fast zero-USB-write cover application: persists artwork into `%LOCALAPPDATA%\HiResDesk\dap_covers`,
    /// updates in-memory `DapLibrarySnapshot`, persists `dap_snapshot_cache` + `dap_track_meta_cache`,
    /// updates any active `AudioService` playback queue items, and emits `dap:library-updated` &
    /// `library:cover-updated`.
    pub(super) fn apply_cached_cover_to_dap_album(
        &self,
        device_id: &str,
        clean_album_id: &str,
        bytes: &[u8],
        ext: &str,
        source_tag: &str,
    ) -> AppResult<AlbumCoverUpdateResult> {
        if bytes.is_empty() {
            return Err(AppError::InvalidInput("封面图片数据为空".to_string()));
        }
        let valid_ext = tags::detect_valid_image_magic(bytes).unwrap_or(ext);

        let req_dev = device_id.trim();
        let resolved_dev_id = {
            let snap = self
                .inner
                .snapshot
                .lock()
                .map_err(|_| AppError::Internal("DAP snapshot lock poisoned".to_string()))?;
            snap.albums
                .iter()
                .find(|a| {
                    normalize_dap_entity_id(&a.id) == clean_album_id
                        && (req_dev.is_empty() || a.device_id == req_dev)
                })
                .map(|a| a.device_id.clone())
                .ok_or_else(|| {
                    AppError::NotFound(format!("未找到播放器专辑: {clean_album_id}"))
                })?
        };

        let saved_path = self.save_cached_dap_cover_bytes(
            &resolved_dev_id,
            clean_album_id,
            "rematch",
            bytes,
            valid_ext,
        )?;

        let now = Utc::now().timestamp().max(1);
        let cover_thumb_path =
            crate::artwork::thumb_cache::resolve_or_generate_thumb_320_blocking(Some(&saved_path));

        let (actual_album_id, updated_at, album_tracks, updated_snapshot) = {
            let mut snap = self
                .inner
                .snapshot
                .lock()
                .map_err(|_| AppError::Internal("DAP snapshot lock poisoned".to_string()))?;
            let alb = snap
                .albums
                .iter_mut()
                .find(|a| {
                    normalize_dap_entity_id(&a.id) == clean_album_id
                        && a.device_id == resolved_dev_id
                })
                .ok_or_else(|| {
                    AppError::NotFound(format!("未找到播放器专辑: {clean_album_id}"))
                })?;

            let ts = if alb.cover_updated_at >= now {
                alb.cover_updated_at.saturating_add(1)
            } else {
                now
            };
            let actual_id = alb.id.clone();
            alb.cover_path = Some(saved_path.clone());
            alb.cover_thumb_path = cover_thumb_path.clone();
            alb.cover_updated_at = ts;

            let trs: Vec<DapTrack> = snap
                .tracks
                .iter()
                .filter(|t| t.album_id == actual_id && t.device_id == resolved_dev_id)
                .cloned()
                .collect();

            (actual_id, ts, trs, snap.clone())
        };

        let _ = self
            .inner
            .db
            .save_dap_snapshot_cache(&resolved_dev_id, &updated_snapshot);

        if !album_tracks.is_empty() {
            let meta_batch: Vec<CachedDapTrackMeta> = album_tracks
                .iter()
                .map(|tr| CachedDapTrackMeta {
                    cache_key: dap_track_meta_cache_key(
                        &tr.device_id,
                        &tr.relative_path,
                        tr.size_bytes,
                        tr.modified_at,
                    ),
                    device_id: tr.device_id.clone(),
                    sample_rate: tr.sample_rate,
                    bit_depth: tr.bit_depth,
                    channels: tr.channels,
                    duration_secs: tr.duration_secs,
                    bitrate_kbps: tr.bitrate_kbps,
                    cover_path: Some(saved_path.clone()),
                })
                .collect();
            let _ = self.inner.db.upsert_dap_track_meta_batch(&meta_batch);
        }

        let _ = self.inner.db.record_cover_fetch_attempt(
            &format!("dap::{actual_album_id}"),
            "matched",
            Some(source_tag),
        );

        self.inner.audio.update_album_cover_in_queue(
            &format!("dap::{actual_album_id}"),
            Some(saved_path.clone()),
        );

        let result = AlbumCoverUpdateResult {
            album_id: actual_album_id,
            cover_path: Some(saved_path),
            cover_thumb_path,
            cover_updated_at: updated_at,
            written_to_folder: false,
            embedded_tracks_updated: 0,
        };

        self.emit_library_updated(&updated_snapshot);
        self.emit_cover_updated(&result);

        Ok(result)
    }

    fn emit_dap_cover_rematch_progress(&self, payload: &CoverRematchProgressEvent) {
        if let Ok(guard) = self.inner.app_handle.lock() {
            if let Some(ref handle) = *guard {
                let _ = handle.emit(DAP_COVER_REMATCH_PROGRESS_EVENT, payload);
            }
        }
    }
}

// ============================================================================
// DAP Album Forensics Adapter (`DapAlbum` + `DapTrack` -> `AlbumForensics`)
// ============================================================================

/// Build full [`AlbumForensics`] for a [`DapAlbum`] and its [`DapTrack`]s:
/// - Maps `album.relative_path` (or `folder_name`) into `LocalAlbum.folder_path` so multi-disc
///   subfolder recovery (`.../Artist - Album [CATNO]/FLAC/CD1`) and catalog-number extraction
///   (`[30DH-427]`, `[UICZ-8215]`) behave identically to local library forensics.
/// - Rescues unknown track/album artists from `_Artist-Title.ext` and `Artist - Title.ext`
///   filenames before running `AlbumForensics::analyze`.
pub fn build_dap_album_forensics(
    album: &DapAlbum,
    tracks: &[DapTrack],
    caller_artist: &str,
    caller_album: &str,
) -> AlbumForensics {
    let mut sorted_tracks: Vec<DapTrack> = tracks.to_vec();
    sort_dap_tracks(&mut sorted_tracks);

    let local_tracks: Vec<LocalTrack> = sorted_tracks
        .iter()
        .map(|dt| {
            let (rescued_artist, rescued_title) =
                rescue_dap_track_artist_and_title(dt, Some(album));
            LocalTrack {
                id: dt.id.clone(),
                album_id: album.id.clone(),
                disc_no: dt.disc_no,
                track_no: dt.track_no,
                title: if !rescued_title.is_empty() {
                    rescued_title
                } else {
                    dt.title.clone()
                },
                artist: if !rescued_artist.is_empty() {
                    rescued_artist
                } else {
                    dt.artist.clone()
                },
                file_path: if !dt.relative_path.trim().is_empty() {
                    dt.relative_path.clone()
                } else {
                    dt.file_name.clone()
                },
                cue_path: None,
                start_secs: 0.0,
                end_secs: None,
                duration_secs: dt.duration_secs,
                format: dt.format.clone(),
                sample_rate: dt.sample_rate,
                bit_depth: dt.bit_depth,
                channels: dt.channels,
                bitrate_kbps: dt.bitrate_kbps,
                is_favorite: false,
                cover_path: album.cover_path.clone(),
                ..Default::default()
            }
        })
        .collect();

    let mut eff_artist = album.artist.trim().to_string();
    let trimmed_caller_artist = caller_artist.trim();
    if !trimmed_caller_artist.is_empty()
        && !is_unknown_artist_str(trimmed_caller_artist)
        && (is_unknown_artist_str(&eff_artist) || trimmed_caller_artist != eff_artist)
    {
        eff_artist = trimmed_caller_artist.to_string();
    }

    let mut eff_title = album.title.trim().to_string();
    let trimmed_caller_album = caller_album.trim();
    if !trimmed_caller_album.is_empty()
        && trimmed_caller_album != eff_title
        && !is_disc_or_format_folder_segment(trimmed_caller_album)
    {
        eff_title = trimmed_caller_album.to_string();
    }

    let folder_path = if !album.relative_path.trim().is_empty() {
        album.relative_path.trim().to_string()
    } else {
        album.folder_name.trim().to_string()
    };

    let local_album = LocalAlbum {
        id: album.id.clone(),
        title: eff_title,
        artist: eff_artist,
        format_badge: album.format_badge.clone(),
        sample_rate: album.sample_rate,
        bit_depth: album.bit_depth,
        cover_path: album.cover_path.clone(),
        cover_updated_at: album.cover_updated_at,
        folder_path,
        track_count: album.track_count,
        total_duration_secs: album.total_duration_secs,
        is_favorite: false,
        added_at: 0,
        ..Default::default()
    };

    AlbumForensics::analyze(&local_album, &local_tracks)
}

// ============================================================================
// Filename & Ancestor Folder Metadata Rescue (UTF-8 Safe)
// ============================================================================

fn rescue_dap_track_artist_and_title(
    track: &DapTrack,
    album_opt: Option<&DapAlbum>,
) -> (String, String) {
    let mut artist = track.artist.trim().to_string();
    let mut title = track.title.trim().to_string();

    let raw_file_name = if !track.file_name.trim().is_empty() {
        track.file_name.trim()
    } else {
        track
            .relative_path
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or("")
            .trim()
    };

    let file_stem = Path::new(raw_file_name)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(raw_file_name)
        .trim();

    let artist_missing = artist.is_empty() || is_unknown_artist_str(&artist);
    let title_needs_rescue = title.is_empty()
        || title.starts_with('_')
        || title == file_stem
        || is_generic_placeholder_title(&normalize_title_and_qualifier(&title).0);

    // 1. Rescue from `_Artist-Title.ext`, `01. Artist - Title.ext`, `Artist - Title.ext`, or CJK `歌手-歌名.ext`
    if artist_missing || title_needs_rescue {
        if let Some((parsed_artist, parsed_title)) = parse_safe_filename_artist_title(file_stem) {
            if artist_missing && !is_unknown_artist_str(&parsed_artist) {
                artist = parsed_artist;
            }
            if title_needs_rescue && !parsed_title.trim().is_empty() {
                title = parsed_title;
            }
        }
    }

    // 2. Rescue artist from album tag or parent folder hierarchy (`.../Artist - Album [24-96]/CD1/...`)
    if artist.is_empty() || is_unknown_artist_str(&artist) {
        if let Some(alb) = album_opt {
            if !alb.artist.trim().is_empty() && !is_unknown_artist_str(&alb.artist) {
                artist = alb.artist.trim().to_string();
            } else if let Some((folder_artist, _)) = extract_artist_album_from_dap_paths(
                &alb.folder_name,
                &alb.relative_path,
                &track.relative_path,
            ) {
                if !is_unknown_artist_str(&folder_artist) {
                    artist = folder_artist;
                }
            }
        } else if let Some((folder_artist, _)) =
            extract_artist_album_from_dap_paths("", "", &track.relative_path)
        {
            if !is_unknown_artist_str(&folder_artist) {
                artist = folder_artist;
            }
        }
    }

    // 3. Ensure clean fallback title if title was empty
    if title.is_empty() && !raw_file_name.is_empty() {
        let (_, inferred_title, _) = infer_filename_metadata(raw_file_name);
        if !inferred_title.trim().is_empty() {
            title = inferred_title;
        }
    }

    (artist, title)
}

fn parse_safe_filename_artist_title(file_stem: &str) -> Option<(String, String)> {
    let trimmed = file_stem.trim();
    if trimmed.is_empty() || trimmed.starts_with("._") {
        return None;
    }

    // Explicit `_Artist-Title` DAP convention or spaced `Artist - Title` / CJK `歌手-歌名`
    let has_leading_underscore = trimmed.starts_with('_');
    let has_spaced_dash =
        trimmed.contains(" - ") || trimmed.contains(" – ") || trimmed.contains(" — ");
    let has_non_ascii_cjk = trimmed.chars().any(is_cjk_or_kana_or_hangul);

    if has_leading_underscore || has_spaced_dash || has_non_ascii_cjk {
        let normalized_sep = trimmed.replace(['–', '—'], "-");
        if let Some((a, t)) = diff_sync::parse_leading_underscore_artist_title(&normalized_sep) {
            if !is_unknown_artist_str(&a) && !t.trim().is_empty() {
                return Some((a, t));
            }
        }
    }

    None
}

fn extract_artist_album_from_dap_paths(
    folder_name: &str,
    album_rel_path: &str,
    track_rel_path: &str,
) -> Option<(String, String)> {
    // Check immediate folder_name first if it is not a generic disc/format/root bucket
    let clean_folder = folder_name.trim();
    if !clean_folder.is_empty()
        && !is_disc_or_format_folder_segment(clean_folder)
        && !is_root_bucket_segment(clean_folder)
    {
        if let (Some(artist), album, _) = infer_folder_metadata(clean_folder) {
            if !is_unknown_artist_str(&artist) {
                return Some((artist, album));
            }
        }
        if let Some(pair) = split_cjk_hyphen_folder(clean_folder) {
            return Some(pair);
        }
    }

    // Climb directory components from deepest to shallowest across album_rel_path & track_rel_path
    for (raw_path, is_file_path) in [(album_rel_path, false), (track_rel_path, true)] {
        let mut segments: Vec<&str> = raw_path
            .split(['/', '\\'])
            .map(str::trim)
            .filter(|s| !s.is_empty() && *s != "." && *s != "..")
            .collect();
        if is_file_path && !segments.is_empty() {
            segments.pop();
        }

        for seg in segments.into_iter().rev() {
            if is_disc_or_format_folder_segment(seg) || is_root_bucket_segment(seg) {
                continue;
            }
            if let (Some(artist), album, _) = infer_folder_metadata(seg) {
                if !is_unknown_artist_str(&artist) {
                    return Some((artist, album));
                }
            }
            if let Some(pair) = split_cjk_hyphen_folder(seg) {
                return Some(pair);
            }
        }
    }

    None
}

fn split_cjk_hyphen_folder(seg: &str) -> Option<(String, String)> {
    if !seg.chars().any(is_cjk_or_kana_or_hangul) {
        return None;
    }
    let head = match seg.split_once('[') {
        Some((before, _)) if !before.trim().is_empty() => before.trim(),
        _ => seg.trim(),
    };
    let (left, right) = head.split_once('-')?;
    let a = left.trim();
    let b = right.trim();
    if a.chars().count() >= 2 && !b.is_empty() && !is_unknown_artist_str(a) {
        Some((a.to_string(), b.to_string()))
    } else {
        None
    }
}

fn is_cjk_or_kana_or_hangul(ch: char) -> bool {
    let cp = ch as u32;
    (0x2E80..=0x9FFF).contains(&cp)
        || (0x3040..=0x30FF).contains(&cp)
        || (0xAC00..=0xD7AF).contains(&cp)
        || (0xF900..=0xFAFF).contains(&cp)
}

fn is_disc_or_format_folder_segment(seg: &str) -> bool {
    let folded = fold_cjk_and_fullwidth(seg);
    let compact: String = folded
        .chars()
        .filter(|c| c.is_alphanumeric())
        .collect();
    if compact.is_empty() {
        return false;
    }
    if matches!(
        compact.as_str(),
        "flac"
            | "wav"
            | "dsd"
            | "dsd64"
            | "dsd128"
            | "dsd256"
            | "dsd512"
            | "sacd"
            | "mqa"
            | "alac"
            | "ape"
            | "aiff"
            | "hires"
            | "lossless"
            | "16bit"
            | "24bit"
            | "32bit"
            | "无损"
            | "母带"
            | "分轨"
    ) {
        return true;
    }
    for prefix in ["bonuscd", "bonusdisc", "cd", "disc", "disk", "dvd", "sacd"] {
        if let Some(rest) = compact.strip_prefix(prefix) {
            if rest.is_empty()
                || (rest.len() <= 2 && rest.chars().all(|c| c.is_ascii_digit()))
                || matches!(rest, "a" | "b" | "c" | "d" | "i" | "ii" | "iii" | "iv")
            {
                return true;
            }
        }
    }
    false
}

fn is_root_bucket_segment(seg: &str) -> bool {
    let folded = fold_cjk_and_fullwidth(seg);
    matches!(
        folded.trim(),
        "music"
            | "my music"
            | "hires"
            | "hi-res"
            | "hiresdesk"
            | "downloads"
            | "download"
            | "albums"
            | "audio"
            | "lossless"
            | "dsd"
            | "音乐"
            | "音乐库"
            | "无损音乐"
            | "无损曲库"
            | "下载"
    )
}

fn is_generic_dap_album_placeholder(norm_title: &str) -> bool {
    let folded = fold_cjk_and_fullwidth(norm_title);
    matches!(
        folded.trim(),
        ""
            | "unknown album"
            | "unknown"
            | "untitled"
            | "untitled album"
            | "default album"
            | "audio cd"
            | "cd da"
            | "music"
            | "未知专辑"
            | "未命名专辑"
            | "默认专辑"
    )
}

// ============================================================================
// Audiophile Quality Scoring & Clustering Engine for DAP Tracks & Albums
// ============================================================================

fn compute_dap_track_effective_specs_and_score(
    track: &DapTrack,
    album_opt: Option<&DapAlbum>,
    size_bytes: u64,
) -> (u32, u16, u32, f64, u64) {
    let mut sr = track.sample_rate;
    let mut bd = track.bit_depth;

    if sr == 0 && bd == 0 {
        let folder_name = album_opt.map(|a| a.folder_name.as_str()).unwrap_or("");
        if let Some((hint_sr, hint_bd)) = parse_spec_hint_for_track(
            &track.relative_path,
            folder_name,
            &track.artist,
            &track.album_title,
            &track.file_name,
        ) {
            sr = hint_sr;
            bd = hint_bd;
        } else if let Some(alb) = album_opt {
            if alb.sample_rate > 0 || alb.bit_depth > 0 {
                sr = alb.sample_rate;
                bd = alb.bit_depth;
            }
        }
    }

    let (est_sr, est_bd, est_br, est_dur) = estimate_unprobed_track_bitrate_and_duration(
        &track.format,
        size_bytes,
        sr,
        bd,
        track.channels,
        track.duration_secs,
    );
    let final_sr = if sr > 0 { sr } else { est_sr };
    let final_bd = if bd > 0 { bd } else { est_bd };
    let final_br = if track.bitrate_kbps > 0 {
        track.bitrate_kbps
    } else {
        est_br
    };
    let final_dur = if track.duration_secs > 0.0 {
        track.duration_secs
    } else {
        est_dur
    };

    let local_view = LocalTrack {
        id: track.id.clone(),
        album_id: track.album_id.clone(),
        disc_no: track.disc_no,
        track_no: track.track_no,
        title: track.title.clone(),
        artist: track.artist.clone(),
        file_path: track.file_name.clone(),
        cue_path: None,
        start_secs: 0.0,
        end_secs: None,
        duration_secs: final_dur,
        format: track.format.clone(),
        sample_rate: final_sr,
        bit_depth: final_bd,
        channels: track.channels,
        bitrate_kbps: final_br,
        is_favorite: false,
        cover_path: None,
        ..Default::default()
    };

    let score = compute_audiophile_track_quality_score(&local_view);
    (final_sr, final_bd, final_br, final_dur, score)
}

fn compute_dap_album_quality_score(album: &DapAlbum, max_track_score: u64) -> u64 {
    let local_view = LocalAlbum {
        id: album.id.clone(),
        title: album.title.clone(),
        artist: album.artist.clone(),
        format_badge: album.format_badge.clone(),
        sample_rate: album.sample_rate,
        bit_depth: album.bit_depth,
        cover_path: album.cover_path.clone(),
        cover_updated_at: album.cover_updated_at,
        folder_path: album.relative_path.clone(),
        track_count: album.track_count,
        total_duration_secs: album.total_duration_secs,
        is_favorite: false,
        added_at: 0,
        ..Default::default()
    };

    let badge_score = compute_audiophile_album_quality_score(&local_view);
    badge_score.max(max_track_score)
}

fn canonical_dap_track_format(track: &DapTrack, effective_sr: u32) -> String {
    let trimmed = track.format.trim();
    let fmt = if !trimmed.is_empty() && !trimmed.eq_ignore_ascii_case("audio") {
        trimmed.to_ascii_uppercase()
    } else {
        Path::new(&track.file_name)
            .extension()
            .and_then(|e| e.to_str())
            .map(|s| s.to_ascii_uppercase())
            .unwrap_or_default()
    };

    if effective_sr >= 2_822_400
        || fmt.contains("DSD")
        || fmt.contains("DSF")
        || fmt.contains("DFF")
        || fmt.contains("SACD")
    {
        let dsd_sr = if effective_sr >= 2_822_400 {
            effective_sr
        } else if fmt.contains("1024") {
            45_158_400
        } else if fmt.contains("512") {
            22_579_200
        } else if fmt.contains("256") {
            11_289_600
        } else if fmt.contains("128") {
            5_644_800
        } else {
            2_822_400
        };
        return format!("DSD:{dsd_sr}");
    }

    match fmt.as_str() {
        "AIF" | "AIFF" => "AIFF".to_string(),
        "WAVE" | "WAV" => "WAV".to_string(),
        "WAVPACK" | "WV" => "WV".to_string(),
        _ => fmt,
    }
}

fn is_lossy_canonical_format(fmt: &str) -> bool {
    if fmt.contains("ALAC") {
        return false;
    }
    matches!(fmt, "MP3" | "AAC" | "M4A" | "OGG" | "OPUS" | "WMA")
}

fn same_dap_track_audio_spec(a: &PreparedDapTrack, b: &PreparedDapTrack) -> bool {
    if a.canonical_format != b.canonical_format
        || a.eff_sample_rate != b.eff_sample_rate
        || a.eff_bit_depth != b.eff_bit_depth
    {
        return false;
    }
    if is_lossy_canonical_format(&a.canonical_format)
        && a.eff_bitrate_kbps > 0
        && b.eff_bitrate_kbps > 0
        && a.eff_bitrate_kbps.abs_diff(b.eff_bitrate_kbps) >= 32
    {
        return false;
    }
    true
}

fn normalize_file_stem_for_exact_bucket(file_name: &str) -> (String, String) {
    let stem = Path::new(file_name)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(file_name)
        .trim();
    if let Some((_, parsed_title)) = parse_safe_filename_artist_title(stem) {
        return normalize_title_and_qualifier(&parsed_title);
    }
    normalize_title_and_qualifier(stem)
}

fn cluster_dap_tracks(
    tracks: &[PreparedDapTrack],
    include_similar: bool,
) -> (Vec<DapDedupTrackGroup>, u64) {
    let n = tracks.len();
    if n < 2 {
        return (Vec::new(), 0);
    }

    let mut uf = DisjointSet::new(n);
    let mut spanning_edges: Vec<SpanningEdge> = Vec::new();
    let mut hash_by_root_hint: HashMap<usize, [u8; 16]> = HashMap::new();
    let mut computed_track_digests: Vec<Option<[u8; 16]>> = vec![None; n];

    // ------------------------------------------------------------------------
    // Block 1a: Local 3-Window MD5 Exact File Fingerprint (`size_bytes > 4096`)
    // Runs ONLY on local filesystem paths or already-cached `dap_cache` hits!
    // ------------------------------------------------------------------------
    let mut by_local_size: HashMap<u64, Vec<usize>> = HashMap::new();
    for (idx, item) in tracks.iter().enumerate() {
        if item.size_bytes > MIN_FINGERPRINT_FILE_BYTES && item.local_path.is_some() {
            by_local_size.entry(item.size_bytes).or_default().push(idx);
        }
    }

    let mut path_hash_cache: HashMap<String, Option<(u64, [u8; 16])>> = HashMap::new();
    for (_sz, bucket) in by_local_size {
        if bucket.len() < 2 {
            continue;
        }
        let mut by_hash: HashMap<(u64, [u8; 16]), Vec<usize>> = HashMap::new();
        for idx in bucket {
            let item = &tracks[idx];
            let Some(ref lp) = item.local_path else {
                continue;
            };
            let fp_entry = path_hash_cache
                .entry(item.local_path_key.clone())
                .or_insert_with(|| compute_three_window_md5(lp));
            if let Some((actual_len, digest)) = *fp_entry {
                computed_track_digests[idx] = Some(digest);
                by_hash.entry((actual_len, digest)).or_default().push(idx);
            }
        }

        for ((_len, digest), same_files) in by_hash {
            if same_files.len() < 2 {
                continue;
            }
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
    // Block 1b: Zero-USB WPD/MTP Exact Size + Canonical Format + Title/Stem + Qualifier
    // `(size_bytes > 4096, canonical_format, norm_title_or_stem, qualifier)` with `|dur_delta| <= 1.5s`
    // ------------------------------------------------------------------------
    let mut wpd_exact_buckets: HashMap<(u64, String, String, String), Vec<usize>> = HashMap::new();
    for (idx, item) in tracks.iter().enumerate() {
        if item.size_bytes <= MIN_FINGERPRINT_FILE_BYTES
            || item.canonical_format.is_empty()
            || item.norm_title_or_stem.is_empty()
            || is_generic_placeholder_title(&item.norm_title_or_stem)
        {
            continue;
        }
        wpd_exact_buckets
            .entry((
                item.size_bytes,
                item.canonical_format.clone(),
                item.norm_title_or_stem.clone(),
                item.qualifier.clone(),
            ))
            .or_default()
            .push(idx);
    }

    for (_key, bucket) in wpd_exact_buckets {
        if bucket.len() < 2 {
            continue;
        }
        for pos_a in 0..bucket.len() {
            let i = bucket[pos_a];
            for &j in &bucket[(pos_a + 1)..] {
                // If both tracks were locally hashed in Block 1a and have DIFFERENT byte digests,
                // do not falsely classify them as byte-exact here.
                if let (Some(da), Some(db)) =
                    (computed_track_digests[i], computed_track_digests[j])
                {
                    if da != db {
                        continue;
                    }
                }
                let ta = &tracks[i];
                let tb = &tracks[j];
                if ta.dur_secs > 0.0 && tb.dur_secs > 0.0 && (ta.dur_secs - tb.dur_secs).abs() > 1.5
                {
                    continue;
                }
                if uf.union(i, j) {
                    spanning_edges.push(SpanningEdge {
                        a: i,
                        origin: MergeOrigin::ByteExact,
                        similarity: 1.0,
                    });
                }
            }
        }
    }

    // ------------------------------------------------------------------------
    // Block 2a: Canonical `(norm_artist, norm_title, qualifier)` for `"upgrade"` / `"exact"`
    // ------------------------------------------------------------------------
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
        merge_canonical_dap_track_bucket(
            &mut bucket,
            tracks,
            3.5,
            false,
            &mut uf,
            &mut spanning_edges,
        );
    }

    // ------------------------------------------------------------------------
    // Block 2b: Unknown Artist + Specific Title (`>= 3` CJK or `>= 6` Latin) & `|dur| <= 1.5s`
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
        if !bucket.iter().any(|&i| tracks[i].artist_profile.is_unknown) {
            continue;
        }
        merge_canonical_dap_track_bucket(
            &mut bucket,
            tracks,
            1.5,
            true,
            &mut uf,
            &mut spanning_edges,
        );
    }

    // ------------------------------------------------------------------------
    // Block 3: 2-gram + Jaccard Fuzzy Similar Track Clustering (`include_similar == true`)
    // ------------------------------------------------------------------------
    if include_similar {
        let mut fuzzy_blocks: HashMap<String, Vec<usize>> = HashMap::with_capacity(n * 2);
        for (idx, item) in tracks.iter().enumerate() {
            if item.norm_title.is_empty() || is_generic_placeholder_title(&item.norm_title) {
                continue;
            }
            fuzzy_blocks
                .entry(format!("t::{}::{}", item.qualifier, item.norm_title))
                .or_default()
                .push(idx);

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
    // Assemble, Rank & Compute Recoverable Bytes for DAP Track Groups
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
    let mut track_groups: Vec<DapDedupTrackGroup> = Vec::new();
    let mut total_recoverable_objects: HashMap<(String, String), u64> = HashMap::new();

    for (root, member_indices) in components {
        if member_indices.len() < 2 {
            continue;
        }

        let mut members_with_idx: Vec<(usize, DapDedupTrackMember)> = member_indices
            .into_iter()
            .map(|idx| {
                let pt = &tracks[idx];
                (
                    idx,
                    DapDedupTrackMember {
                        track: pt.track.clone(),
                        album_title: pt.album_title.clone(),
                        relative_path: pt.track.relative_path.clone(),
                        storage_name: pt.track.storage_name.clone(),
                        size_bytes: pt.size_bytes,
                        quality_score: pt.quality_score,
                        recommended_keep: false,
                        has_cover: pt.has_cover,
                    },
                )
            })
            .collect();

        // Rank highest audiophile quality first: quality_score -> size_bytes -> has_cover -> track.id
        members_with_idx.sort_by(|(_, a), (_, b)| {
            b.quality_score
                .cmp(&a.quality_score)
                .then_with(|| b.size_bytes.cmp(&a.size_bytes))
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
            .all(|(idx, _)| same_dap_track_audio_spec(leader_pt, &tracks[*idx]));
        let max_dur_delta = max_positive_dap_duration_spread(&members_with_idx, tracks);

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

        let kept_oid_key = (
            members_with_idx[0].1.track.storage_id.clone(),
            members_with_idx[0].1.track.object_id.clone(),
        );
        let mut group_seen_oids: HashSet<(String, String)> = HashSet::new();
        let mut group_recoverable: u64 = 0;

        for (_, m) in &members_with_idx {
            if !m.recommended_keep && m.track.can_delete {
                let okey = (m.track.storage_id.clone(), m.track.object_id.clone());
                if okey != kept_oid_key && group_seen_oids.insert(okey.clone()) {
                    group_recoverable = group_recoverable.saturating_add(m.size_bytes);
                    total_recoverable_objects.insert(okey, m.size_bytes);
                }
            }
        }

        let members: Vec<DapDedupTrackMember> =
            members_with_idx.into_iter().map(|(_, m)| m).collect();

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

        let title_key = if !leader_pt.norm_title.is_empty() {
            leader_pt.norm_title.as_str()
        } else {
            leader_pt.norm_title_or_stem.as_str()
        };
        let base_key = if let Some(digest) = hash_by_root_hint.get(&root) {
            if title_key.is_empty() {
                format!("dap_hash::{}", hex::encode(digest))
            } else {
                format!(
                    "dap_track::{}::{}::{}",
                    leader_pt.artist_profile.full_norm, title_key, leader_pt.qualifier
                )
            }
        } else {
            format!(
                "dap_track::{}::{}::{}",
                leader_pt.artist_profile.full_norm, title_key, leader_pt.qualifier
            )
        };
        let group_key = disambiguate_group_key(base_key, &members[0].track.id, &mut used_group_keys);

        track_groups.push(DapDedupTrackGroup {
            group_key,
            display_title,
            display_artist,
            match_kind,
            similarity,
            recoverable_bytes: group_recoverable,
            members,
        });
    }

    track_groups.sort_by(|a, b| {
        b.recoverable_bytes
            .cmp(&a.recoverable_bytes)
            .then_with(|| b.members.len().cmp(&a.members.len()))
            .then_with(|| b.similarity.total_cmp(&a.similarity))
            .then_with(|| a.group_key.cmp(&b.group_key))
    });

    let track_recoverable_bytes: u64 = total_recoverable_objects.values().copied().sum();
    (track_groups, track_recoverable_bytes)
}

fn merge_canonical_dap_track_bucket(
    bucket: &mut [usize],
    tracks: &[PreparedDapTrack],
    max_dur_delta: f64,
    require_one_unknown_artist: bool,
    uf: &mut DisjointSet,
    spanning_edges: &mut Vec<SpanningEdge>,
) {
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

fn max_positive_dap_duration_spread(
    members: &[(usize, DapDedupTrackMember)],
    tracks: &[PreparedDapTrack],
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

fn cluster_dap_albums(
    albums: Vec<DapAlbum>,
    tracks: &[PreparedDapTrack],
    include_similar: bool,
) -> (Vec<DapDedupAlbumGroup>, u64) {
    let m = albums.len();
    if m < 2 {
        return (Vec::new(), 0);
    }

    let mut album_track_bytes: HashMap<&str, u64> = HashMap::with_capacity(m);
    let mut album_max_track_score: HashMap<&str, u64> = HashMap::with_capacity(m);
    let mut album_track_titles: HashMap<&str, HashSet<String>> = HashMap::with_capacity(m);
    let mut album_artist_votes: HashMap<&str, HashMap<String, usize>> = HashMap::with_capacity(m);

    for pt in tracks {
        let aid = pt.track.album_id.as_str();
        *album_track_bytes.entry(aid).or_insert(0) = album_track_bytes
            .get(aid)
            .copied()
            .unwrap_or(0)
            .saturating_add(pt.size_bytes);
        let prev_max = album_max_track_score.get(aid).copied().unwrap_or(0);
        if pt.quality_score > prev_max {
            album_max_track_score.insert(aid, pt.quality_score);
        }
        let tkey_base = if !pt.norm_title.is_empty() {
            pt.norm_title.as_str()
        } else {
            pt.norm_title_or_stem.as_str()
        };
        if !tkey_base.is_empty() {
            let tkey = if pt.qualifier.is_empty() {
                tkey_base.to_string()
            } else {
                format!("{tkey_base}::{}", pt.qualifier)
            };
            album_track_titles.entry(aid).or_default().insert(tkey);
        }
        if !pt.track.artist.trim().is_empty() && !is_unknown_artist_str(&pt.track.artist) {
            *album_artist_votes
                .entry(aid)
                .or_default()
                .entry(pt.track.artist.trim().to_string())
                .or_insert(0) += 1;
        }
    }

    struct PreparedDapAlbum {
        album: DapAlbum,
        artist_profile: ArtistProfile,
        norm_title: String,
        qualifier: String,
        quality_score: u64,
        total_bytes: u64,
        track_titles: HashSet<String>,
        folder_identity: (String, String),
    }

    let mut prepared_albums: Vec<PreparedDapAlbum> = Vec::with_capacity(m);
    for mut album in albums {
        if album.artist.trim().is_empty() || is_unknown_artist_str(&album.artist) {
            if let Some((folder_artist, _)) =
                extract_artist_album_from_dap_paths(&album.folder_name, &album.relative_path, "")
            {
                if !is_unknown_artist_str(&folder_artist) {
                    album.artist = folder_artist;
                }
            }
            if album.artist.trim().is_empty() || is_unknown_artist_str(&album.artist) {
                if let Some(votes) = album_artist_votes.get(album.id.as_str()) {
                    if let Some((maj_artist, _)) = votes
                        .iter()
                        .max_by(|(na, ca), (nb, cb)| ca.cmp(cb).then_with(|| nb.cmp(na)))
                    {
                        album.artist = maj_artist.clone();
                    }
                }
            }
        }

        let raw_title_candidate = if is_disc_or_format_folder_segment(&album.title) {
            extract_artist_album_from_dap_paths(&album.folder_name, &album.relative_path, "")
                .map(|(_, recovered_album)| recovered_album)
                .filter(|t| !t.trim().is_empty())
                .unwrap_or_else(|| album.title.clone())
        } else {
            album.title.clone()
        };

        let artist_profile = normalize_artist_profile(&album.artist);
        let (raw_norm_title, qualifier) = normalize_title_and_qualifier(&raw_title_candidate);
        let norm_title =
            strip_redundant_leading_artist(&raw_norm_title, &artist_profile.full_norm);

        let max_t_score = album_max_track_score.get(album.id.as_str()).copied().unwrap_or(0);
        let quality_score = compute_dap_album_quality_score(&album, max_t_score);
        let total_bytes = if album.total_bytes > 0 {
            album.total_bytes
        } else {
            album_track_bytes.get(album.id.as_str()).copied().unwrap_or(0)
        };
        let track_titles = album_track_titles
            .remove(album.id.as_str())
            .unwrap_or_default();
        let folder_identity = (
            album.storage_id.trim().to_string(),
            album.folder_object_id.trim().to_string(),
        );

        prepared_albums.push(PreparedDapAlbum {
            album,
            artist_profile,
            norm_title,
            qualifier,
            quality_score,
            total_bytes,
            track_titles,
            folder_identity,
        });
    }

    let mut uf = DisjointSet::new(m);
    let mut spanning_edges: Vec<SpanningEdge> = Vec::new();

    // Step 1: Exact `(norm_artist, norm_title, qualifier)`
    let mut exact_buckets: HashMap<(String, String, String), Vec<usize>> =
        HashMap::with_capacity(m);
    for (idx, pa) in prepared_albums.iter().enumerate() {
        if pa.norm_title.is_empty() || is_generic_dap_album_placeholder(&pa.norm_title) {
            continue;
        }
        if pa.artist_profile.is_unknown && !is_specific_title_for_unknown_artist(&pa.norm_title) {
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

    // Step 2: Similar Album Clustering (`include_similar == true`)
    if include_similar {
        let mut album_blocks: HashMap<String, Vec<usize>> = HashMap::with_capacity(m * 2);
        for (idx, pa) in prepared_albums.iter().enumerate() {
            if pa.norm_title.is_empty() || is_generic_dap_album_placeholder(&pa.norm_title) {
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

                    let artist_ok =
                        artist_sim >= 0.70 || (one_artist_unknown && track_jaccard >= 0.65);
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
    let mut album_groups: Vec<DapDedupAlbumGroup> = Vec::new();

    for (root, indices) in components {
        if indices.len() < 2 {
            continue;
        }

        let mut editions_with_idx: Vec<(usize, DapDedupAlbumMember)> = indices
            .into_iter()
            .map(|idx| {
                let pa = &prepared_albums[idx];
                (
                    idx,
                    DapDedupAlbumMember {
                        album: pa.album.clone(),
                        quality_score: pa.quality_score,
                        total_bytes: pa.total_bytes,
                        recommended_keep: false,
                    },
                )
            })
            .collect();

        editions_with_idx.sort_by(|(_, a), (_, b)| {
            let a_cov = dap_album_has_cover_on_disk(&a.album);
            let b_cov = dap_album_has_cover_on_disk(&b.album);
            b.quality_score
                .cmp(&a.quality_score)
                .then_with(|| b.total_bytes.cmp(&a.total_bytes))
                .then_with(|| b_cov.cmp(&a_cov))
                .then_with(|| b.album.track_count.cmp(&a.album.track_count))
                .then_with(|| a.album.id.cmp(&b.album.id))
        });

        if let Some((_, best)) = editions_with_idx.first_mut() {
            best.recommended_keep = true;
        }

        let leader_pa = &prepared_albums[editions_with_idx[0].0];
        let kept_folder = &leader_pa.folder_identity;

        let mut seen_non_kept_folders: HashSet<(String, String)> = HashSet::new();
        let mut recoverable_bytes: u64 = 0;
        for (orig_idx, ed) in &editions_with_idx {
            if !ed.recommended_keep {
                let fkey = &prepared_albums[*orig_idx].folder_identity;
                if fkey.1.is_empty()
                    || (fkey != kept_folder && seen_non_kept_folders.insert(fkey.clone()))
                {
                    recoverable_bytes = recoverable_bytes.saturating_add(ed.total_bytes);
                }
            }
        }

        let editions: Vec<DapDedupAlbumMember> =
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
            "dap_album::{}::{}::{}",
            leader_pa.artist_profile.full_norm, normalized_title, leader_pa.qualifier
        );
        let group_key =
            disambiguate_group_key(base_key, &editions[0].album.id, &mut used_group_keys);

        album_groups.push(DapDedupAlbumGroup {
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
    (album_groups, album_recoverable_bytes)
}

// ============================================================================
// Pure Utility Helpers
// ============================================================================

#[inline]
fn normalize_dap_entity_id(raw: &str) -> String {
    let trimmed = raw.trim();
    trimmed
        .strip_prefix("dap::")
        .unwrap_or(trimmed)
        .trim()
        .to_string()
}

#[inline]
fn clean_duration(d: f64) -> f64 {
    if d.is_finite() && d > 0.0 {
        d
    } else {
        0.0
    }
}

fn normalize_lexical_key(raw: &str) -> String {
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

fn dap_album_has_cover_on_disk(album: &DapAlbum) -> bool {
    album
        .cover_path
        .as_deref()
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(|p| Path::new(p).is_file())
        .unwrap_or(false)
}

fn inspect_existing_dap_album_cover(album: &DapAlbum) -> (bool, Option<(u32, u32)>) {
    let Some(path_str) = album
        .cover_path
        .as_deref()
        .map(str::trim)
        .filter(|p| !p.is_empty())
    else {
        return (false, None);
    };
    let path = PathBuf::from(path_str);
    if !path.is_file() {
        return (false, None);
    }
    let dims = fs::read(&path)
        .ok()
        .and_then(|bytes| inspect_image_dimensions(&bytes));
    (true, dims)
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
    use std::fs::OpenOptions;
    use std::io::Write;
    use crate::audio::scanner::LibraryService;
    use crate::audio::AudioService;
    use crate::dap::tags::{write_audio_tags, AudioTagPatch};
    use crate::db::Database;
    use crate::models::{DapStorageInfo, DapStorageKind};
    use tempfile::TempDir;

    fn write_test_flac_with_padding(
        path: &Path,
        sample_rate: u32,
        bits_per_sample: u8,
        total_samples: u64,
        payload_len: usize,
        seed: u8,
        tags: Option<AudioTagPatch>,
    ) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        // Step 1: Write minimal 42-byte STREAMINFO-only FLAC header (identical to `dap/tests.rs`)
        // so `lofty 0.22` takes its `remaining.is_empty()` fast path without indexing past EOF.
        let mut hdr = Vec::with_capacity(42);
        hdr.extend_from_slice(b"fLaC");
        hdr.push(0x80);
        hdr.extend_from_slice(&[0x00, 0x00, 34]);
        hdr.extend_from_slice(&4096u16.to_be_bytes());
        hdr.extend_from_slice(&4096u16.to_be_bytes());
        hdr.extend_from_slice(&[0u8; 6]);
        let packed: u64 = ((sample_rate as u64 & 0xF_FFFF) << 44)
            | (1u64 << 41)
            | (((bits_per_sample.saturating_sub(1) as u64) & 0x1F) << 36)
            | (total_samples & 0xF_FFFF_FFFF);
        hdr.extend_from_slice(&packed.to_be_bytes());
        hdr.extend_from_slice(&[0u8; 16]);
        fs::write(path, &hdr).unwrap();

        // Step 2: Apply VorbisComment tags (if requested) before appending audio frame payload.
        if let Some(ref patch) = tags {
            write_audio_tags(path, patch).unwrap();
        }

        // Step 3: Append FLAC frame sync + seeded payload bytes after the last metadata block
        // so total size exceeds 4096 bytes for 3-window MD5 fingerprinting.
        if payload_len > 0 {
            let mut f = OpenOptions::new().append(true).open(path).unwrap();
            let mut frame = Vec::with_capacity(2 + payload_len);
            frame.extend_from_slice(&[0xFF, 0xF8]);
            for i in 0..payload_len {
                frame.push(seed.wrapping_add((i % 251) as u8));
            }
            f.write_all(&frame).unwrap();
        }
    }

    fn write_test_dsf_file(path: &Path, sample_rate: u32, payload_len: usize, seed: u8) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        let payload: Vec<u8> = (0..payload_len)
            .map(|i| seed.wrapping_add((i % 239) as u8))
            .collect();
        let data_chunk_size: u64 = 12 + payload.len() as u64;
        let total_file_size: u64 = 28 + 52 + data_chunk_size;
        let sample_count: u64 = (sample_rate as u64) * 240;

        let mut buf = Vec::with_capacity(total_file_size as usize);
        buf.extend_from_slice(b"DSD ");
        buf.extend_from_slice(&28u64.to_le_bytes());
        buf.extend_from_slice(&total_file_size.to_le_bytes());
        buf.extend_from_slice(&0u64.to_le_bytes());

        buf.extend_from_slice(b"fmt ");
        buf.extend_from_slice(&52u64.to_le_bytes());
        buf.extend_from_slice(&1u32.to_le_bytes());
        buf.extend_from_slice(&0u32.to_le_bytes());
        buf.extend_from_slice(&2u32.to_le_bytes());
        buf.extend_from_slice(&2u32.to_le_bytes());
        buf.extend_from_slice(&sample_rate.to_le_bytes());
        buf.extend_from_slice(&1u32.to_le_bytes());
        buf.extend_from_slice(&sample_count.to_le_bytes());
        buf.extend_from_slice(&4096u32.to_le_bytes());
        buf.extend_from_slice(&0u32.to_le_bytes());

        buf.extend_from_slice(b"data");
        buf.extend_from_slice(&data_chunk_size.to_le_bytes());
        buf.extend_from_slice(&payload);
        fs::write(path, &buf).unwrap();
    }

    fn build_png_bytes(width: u32, height: u32, total_len: usize) -> Vec<u8> {
        let mut buf = Vec::with_capacity(total_len.max(1024));
        buf.extend_from_slice(&[0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A]);
        buf.extend_from_slice(&13u32.to_be_bytes());
        buf.extend_from_slice(b"IHDR");
        buf.extend_from_slice(&width.to_be_bytes());
        buf.extend_from_slice(&height.to_be_bytes());
        buf.extend_from_slice(&[8, 6, 0, 0, 0]);
        buf.resize(total_len.max(1024), 0x5A);
        buf
    }

    fn make_dap_service(tmp: &TempDir) -> (Database, DapService) {
        let db = Database::new_in_memory().unwrap();
        let mut settings = db.get_settings().unwrap();
        settings.auto_fetch_online_covers = false;
        db.save_settings(&settings).unwrap();

        let lib_covers = tmp.path().join("lib_covers");
        let dap_cache = tmp.path().join("dap_cache");
        let dap_covers = tmp.path().join("dap_covers");
        let library = LibraryService::with_covers_dir(db.clone(), lib_covers);
        let audio = Arc::new(AudioService::new(db.clone()));
        let dap =
            DapService::with_cache_and_covers_dir(db.clone(), library, audio, dap_cache, dap_covers);
        let artwork = ArtworkService::new(db.clone()).unwrap();
        dap.set_artwork_service(Arc::new(artwork));
        (db, dap)
    }

    #[allow(clippy::too_many_arguments)]
    fn synthetic_wpd_track(
        id: &str,
        album_id: &str,
        album_title: &str,
        object_id: &str,
        parent_oid: &str,
        title: &str,
        artist: &str,
        file_name: &str,
        rel_path: &str,
        format: &str,
        sr: u32,
        bd: u16,
        br: u32,
        dur: f64,
        size: u64,
    ) -> DapTrack {
        DapTrack {
            id: id.to_string(),
            device_id: "wpd::fiio-m21".to_string(),
            storage_id: "s20001".to_string(),
            storage_name: "MicroSD Card".to_string(),
            object_id: object_id.to_string(),
            parent_object_id: parent_oid.to_string(),
            album_id: album_id.to_string(),
            album_title: album_title.to_string(),
            title: title.to_string(),
            artist: artist.to_string(),
            file_name: file_name.to_string(),
            relative_path: rel_path.to_string(),
            disc_no: 1,
            track_no: 1,
            duration_secs: dur,
            size_bytes: size,
            format: format.to_string(),
            sample_rate: sr,
            bit_depth: bd,
            channels: 2,
            bitrate_kbps: br,
            modified_at: 1_735_000_000,
            can_delete: true,
        }
    }

    fn synthetic_wpd_album(
        id: &str,
        folder_oid: &str,
        title: &str,
        artist: &str,
        folder_name: &str,
        rel_path: &str,
        badge: &str,
        sr: u32,
        bd: u16,
        bytes: u64,
    ) -> DapAlbum {
        DapAlbum {
            id: id.to_string(),
            device_id: "wpd::fiio-m21".to_string(),
            storage_id: "s20001".to_string(),
            storage_name: "MicroSD Card".to_string(),
            storage_kind: DapStorageKind::SdCard,
            folder_object_id: folder_oid.to_string(),
            parent_object_id: "o_music".to_string(),
            title: title.to_string(),
            artist: artist.to_string(),
            folder_name: folder_name.to_string(),
            relative_path: rel_path.to_string(),
            format_badge: badge.to_string(),
            sample_rate: sr,
            bit_depth: bd,
            bitrate_kbps: 1411,
            track_count: 1,
            total_bytes: bytes,
            total_duration_secs: 269.0,
            cover_path: None,
            cover_thumb_path: None,
            cover_updated_at: 0,
        }
    }

    #[test]
    fn dap_fs_dedup_exact_md5_audiophile_upgrade_qualifier_isolation_and_utf8_paths() {
        let tmp = TempDir::new().unwrap();
        let tf_root = tmp.path().join("音乐库_TF");
        fs::create_dir_all(&tf_root).unwrap();

        // 1) Multi-resolution wash group across Traditional/Simplified CJK folders:
        //    DSD64 (.dsf) > 24-bit/96kHz FLAC > 16-bit/44.1kHz FLAC, plus isolated Live & Instrumental
        let dsd_dir = tf_root.join("無損曲庫").join("周杰倫 - 葉惠美 [DSD64]");
        let hires_dir = tf_root.join("音乐库").join("周杰伦 - 叶惠美 [FLAC 24-96]");
        let cd_dir = tf_root.join("音乐库").join("周杰伦 - 叶惠美 [FLAC 16-44.1]");

        let dsd_track = dsd_dir.join("_周杰倫-晴天.dsf");
        write_test_dsf_file(&dsd_track, 2_822_400, 16_384, 0x11);

        let hires_track = hires_dir.join("01 - 晴天.flac");
        write_test_flac_with_padding(
            &hires_track,
            96_000,
            24,
            96_000 * 240,
            12_288,
            0x22,
            Some(AudioTagPatch {
                title: Some("晴天".to_string()),
                artist: Some("周杰伦".to_string()),
                album: Some("叶惠美".to_string()),
                track_no: Some(1),
                disc_no: Some(1),
            }),
        );

        let cd_track = cd_dir.join("01 - 晴天.flac");
        write_test_flac_with_padding(
            &cd_track,
            44_100,
            16,
            44_100 * 240,
            8_192,
            0x33,
            Some(AudioTagPatch {
                title: Some("晴天".to_string()),
                artist: Some("周杰伦".to_string()),
                album: Some("叶惠美".to_string()),
                track_no: Some(1),
                disc_no: Some(1),
            }),
        );

        // Live & Instrumental versions MUST NOT merge with Studio master!
        let live_track = hires_dir.join("02 - 晴天 (Live).flac");
        write_test_flac_with_padding(
            &live_track,
            96_000,
            24,
            96_000 * 240,
            10_000,
            0x44,
            Some(AudioTagPatch {
                title: Some("晴天 (Live)".to_string()),
                artist: Some("周杰伦".to_string()),
                album: Some("叶惠美".to_string()),
                track_no: Some(2),
                disc_no: Some(1),
            }),
        );

        let inst_track = hires_dir.join("03 - 晴天 (伴奏).flac");
        write_test_flac_with_padding(
            &inst_track,
            96_000,
            24,
            96_000 * 240,
            9_500,
            0x55,
            Some(AudioTagPatch {
                title: Some("晴天 (伴奏)".to_string()),
                artist: Some("周杰伦".to_string()),
                album: Some("叶惠美".to_string()),
                track_no: Some(3),
                disc_no: Some(1),
            }),
        );

        // 2) Byte-exact duplicate file (identical 3-window MD5 > 4096 bytes)
        let exact_dir_a = tf_root.join("山口百恵").join("Vol. 1");
        let exact_dir_b = tf_root.join("山口百惠").join("Vol. 2");
        let exact_a = exact_dir_a.join("01 - 秋桜.flac");
        let exact_b = exact_dir_b.join("copy_秋桜.flac");
        write_test_flac_with_padding(&exact_a, 96_000, 24, 96_000 * 210, 10_240, 0x77, None);
        fs::create_dir_all(&exact_dir_b).unwrap();
        fs::copy(&exact_a, &exact_b).unwrap();

        let (_db, dap) = make_dap_service(&tmp);
        let snap = dap.bind_custom_folder(&tf_root.to_string_lossy()).unwrap();
        let dev_id = snap.device.as_ref().unwrap().device_id.clone();

        let report = dap.scan_dap_full_dedup(Some(&dev_id), true).unwrap();
        assert_eq!(report.scanned_tracks, 7);
        assert!(report.track_recoverable_bytes > 0);

        // Verify 3-way studio upgrade group (DSD64 recommended_keep = true, Live/Inst excluded)
        let qingtian_grp = report
            .track_groups
            .iter()
            .find(|g| g.display_title.contains("晴天"))
            .expect("Studio 晴天 upgrade group must exist");
        assert_eq!(qingtian_grp.members.len(), 3);
        assert_eq!(qingtian_grp.match_kind, "upgrade");
        assert!(qingtian_grp.members[0].recommended_keep);
        assert!(
            qingtian_grp.members[0]
                .track
                .file_name
                .to_ascii_lowercase()
                .ends_with(".dsf"),
            "DSD64 must rank above 24/96 and 16/44.1 FLAC"
        );
        assert!(qingtian_grp.members[1].quality_score > qingtian_grp.members[2].quality_score);

        // Verify byte-exact MD5 group
        let exact_grp = report
            .track_groups
            .iter()
            .find(|g| g.members.iter().any(|m| m.track.file_name.contains("秋桜")))
            .expect("3-window MD5 byte-exact group must exist");
        assert_eq!(exact_grp.members.len(), 2);
        assert_eq!(exact_grp.match_kind, "exact");
        assert_eq!(exact_grp.similarity, 1.0);

        // Verify Vol. 1 vs Vol. 2 albums did NOT falsely merge due to conflicting number token guard
        assert!(
            !report.album_groups.iter().any(|ag| ag
                .editions
                .iter()
                .any(|e| e.album.title.contains("Vol. 1"))
                && ag
                    .editions
                    .iter()
                    .any(|e| e.album.title.contains("Vol. 2"))),
            "Vol. 1 and Vol. 2 must never collide"
        );

        // Verify 叶惠美 3 editions merged into an upgrade album group with DSD64 kept
        let yehuimei_alg = report
            .album_groups
            .iter()
            .find(|ag| ag.editions.len() == 3)
            .expect("3 editions of 叶惠美 must cluster");
        assert_eq!(yehuimei_alg.match_kind, "upgrade");
        assert!(yehuimei_alg.editions[0].recommended_keep);
        assert!(yehuimei_alg.editions[0].album.format_badge.contains("DSD"));
    }

    #[test]
    fn dap_wpd_snapshot_dedup_zero_usb_io_filename_artist_rescue_and_fuzzy_similar() {
        let tmp = TempDir::new().unwrap();
        let (_db, dap) = make_dap_service(&tmp);

        let wpd_device = DapDeviceInfo {
            device_id: "wpd::fiio-m21".to_string(),
            name: "FiiO M21".to_string(),
            model: "FiiO M21".to_string(),
            manufacturer: "FiiO".to_string(),
            transport: DapTransport::WpdMtp,
            is_fiio_matched: true,
            connected: true,
            root_path_hint: None,
            storages: vec![DapStorageInfo {
                storage_id: "s20001".to_string(),
                name: "MicroSD Card".to_string(),
                kind: DapStorageKind::SdCard,
                file_system: "exFAT".to_string(),
                total_bytes: 512_000_000_000,
                free_bytes: 256_000_000_000,
                used_bytes: 256_000_000_000,
                read_only: false,
            }],
        };

        let albums = vec![
            synthetic_wpd_album(
                "alb_rep_dsd",
                "o_dir_1",
                "reputation [DSD64]",
                "Unknown Artist",
                "reputation [DSD64]",
                "Music/reputation [DSD64]",
                "DSD64",
                2_822_400,
                1,
                168_000_000,
            ),
            synthetic_wpd_album(
                "alb_rep_flac",
                "o_dir_2",
                "reputation (Deluxe Edition)",
                "Taylor Swift",
                "Taylor Swift - reputation",
                "Music/Taylor Swift - reputation",
                "FLAC 16bit/44.1kHz",
                44_100,
                16,
                28_000_000,
            ),
            synthetic_wpd_album(
                "alb_dup_1",
                "o_dir_3",
                "Hotel California",
                "Eagles",
                "Hotel California",
                "Music/Eagles - Hotel California",
                "FLAC 24bit/192kHz",
                192_000,
                24,
                95_000_000,
            ),
            synthetic_wpd_album(
                "alb_dup_2",
                "o_dir_4",
                "Hotel California Copy",
                "Unknown Artist",
                "Backup",
                "Backup",
                "FLAC 24bit/192kHz",
                192_000,
                24,
                95_000_000,
            ),
        ];

        let tracks = vec![
            // 1) Unknown artist tag rescued from `_Taylor Swift-Dancing With Our Hands Tied.dsf`
            synthetic_wpd_track(
                "tr_ts_dsd",
                "alb_rep_dsd",
                "reputation [DSD64]",
                "o_tr_1",
                "o_dir_1",
                "_Taylor Swift-Dancing With Our Hands Tied",
                "Unknown Artist",
                "_Taylor Swift-Dancing With Our Hands Tied.dsf",
                "Music/reputation [DSD64]/_Taylor Swift-Dancing With Our Hands Tied.dsf",
                "DSF",
                2_822_400,
                1,
                5645,
                211.4,
                168_000_000,
            ),
            // 2) Matching 16/44.1 FLAC with feat./remaster noise for fuzzy/canonical clustering
            synthetic_wpd_track(
                "tr_ts_flac",
                "alb_rep_flac",
                "reputation (Deluxe Edition)",
                "o_tr_2",
                "o_dir_2",
                "01. Dancing With Our Hands Tied (Remastered 2023)",
                "Taylor Swift",
                "01. Taylor Swift - Dancing With Our Hands Tied.flac",
                "Music/Taylor Swift - reputation/01. Taylor Swift - Dancing With Our Hands Tied.flac",
                "FLAC",
                44_100,
                16,
                950,
                211.6,
                28_000_000,
            ),
            // 3 & 4) Uncached WPD exact copies: identical size_bytes > 4096 + format + title + |dur_delta| <= 1.5s
            synthetic_wpd_track(
                "tr_hc_1",
                "alb_dup_1",
                "Hotel California",
                "o_tr_3",
                "o_dir_3",
                "Hotel California",
                "Eagles",
                "01 - Hotel California.flac",
                "Music/Eagles - Hotel California/01 - Hotel California.flac",
                "FLAC",
                192_000,
                24,
                4600,
                391.2,
                95_000_000,
            ),
            synthetic_wpd_track(
                "tr_hc_2",
                "alb_dup_2",
                "Hotel California Copy",
                "o_tr_4",
                "o_dir_4",
                "",
                "Unknown Artist",
                "01 - Hotel California.flac",
                "Backup/01 - Hotel California.flac",
                "FLAC",
                0,
                0,
                0,
                391.4,
                95_000_000,
            ),
        ];

        {
            let mut snap = dap.inner.snapshot.lock().unwrap();
            *snap = DapLibrarySnapshot {
                device: Some(wpd_device.clone()),
                available_devices: vec![wpd_device],
                total_albums: albums.len() as u32,
                total_tracks: tracks.len() as u32,
                total_music_bytes: tracks.iter().map(|t| t.size_bytes).sum(),
                albums,
                tracks,
                scanned_at: Utc::now().timestamp(),
                scanning: false,
                ..Default::default()
            };
        }

        // Zero USB WPD calls occur because snapshot is read directly!
        let report = dap
            .scan_dap_full_dedup(Some("wpd::fiio-m21"), true)
            .unwrap();
        assert_eq!(report.device_id, "wpd::fiio-m21");
        assert_eq!(report.track_groups.len(), 2);

        let ts_grp = report
            .track_groups
            .iter()
            .find(|g| g.display_artist == "Taylor Swift")
            .expect("Underscore artist rescue must merge Taylor Swift tracks");
        assert_eq!(ts_grp.match_kind, "upgrade");
        assert_eq!(ts_grp.members[0].track.id, "tr_ts_dsd");
        assert!(ts_grp.members[0].recommended_keep);
        assert_eq!(ts_grp.recoverable_bytes, 28_000_000);

        let hc_grp = report
            .track_groups
            .iter()
            .find(|g| g.display_title.contains("Hotel California"))
            .expect("Uncached WPD exact-size+format+title group must exist");
        assert_eq!(hc_grp.match_kind, "exact");
        assert_eq!(hc_grp.similarity, 1.0);
        assert_eq!(hc_grp.recoverable_bytes, 95_000_000);
    }

    #[test]
    fn dap_dedup_cleanup_protects_keep_ids_and_shared_album_folders() {
        let tmp = TempDir::new().unwrap();
        let tf_root = tmp.path().join("Cleanup_TF");
        let hires_dir = tf_root.join("Music").join("Miles Davis - Kind of Blue [24-192]");
        let lossy_dir = tf_root.join("Music").join("Miles Davis - Kind of Blue [16-44.1]");
        let isolated_dup_album_dir =
            tf_root.join("Music").join("Miles Davis - Kind of Blue [Backup]");

        let keep_file = hires_dir.join("01 - So What.flac");
        let del_file = lossy_dir.join("01 - So What.flac");
        let album_del_file = isolated_dup_album_dir.join("01 - So What.flac");

        write_test_flac_with_padding(&keep_file, 192_000, 24, 192_000 * 180, 14_000, 0x10, None);
        write_test_flac_with_padding(&del_file, 44_100, 16, 44_100 * 180, 7_000, 0x20, None);
        write_test_flac_with_padding(&album_del_file, 44_100, 16, 44_100 * 180, 7_500, 0x30, None);

        let (_db, dap) = make_dap_service(&tmp);
        let snap = dap.bind_custom_folder(&tf_root.to_string_lossy()).unwrap();
        let dev_id = snap.device.as_ref().unwrap().device_id.clone();

        let keep_track = snap
            .tracks
            .iter()
            .find(|t| t.relative_path.contains("[24-192]"))
            .unwrap()
            .clone();
        let del_track = snap
            .tracks
            .iter()
            .find(|t| t.relative_path.contains("[16-44.1]"))
            .unwrap()
            .clone();

        // 1) Track cleanup: pass BOTH keep_track.id and del_track.id in delete_ids,
        //    with keep_track.id in keep_ids -> keep_track MUST NEVER be deleted!
        let track_cleanup = dap
            .execute_dap_dedup_cleanup(DapDedupCleanupRequest {
                device_id: dev_id.clone(),
                target_kind: "tracks".to_string(),
                delete_ids: vec![keep_track.id.clone(), del_track.id.clone()],
                keep_ids: vec![keep_track.id.clone()],
            })
            .unwrap();
        assert_eq!(track_cleanup.deleted_tracks, 1);
        assert!(track_cleanup.freed_bytes > 0);
        assert!(keep_file.is_file(), "Kept master track file must survive");
        assert!(!del_file.exists(), "Deleted duplicate track file must be removed");

        // 2) Album cleanup shared-folder protection: inject a synthetic second album sharing
        //    `hires_dir`'s `folder_object_id` (with a backing track in snapshot), and try to
        //    delete it while keeping the primary album!
        let hires_album = track_cleanup
            .snapshot
            .albums
            .iter()
            .find(|a| a.relative_path.contains("[24-192]"))
            .unwrap()
            .clone();
        let backup_album = track_cleanup
            .snapshot
            .albums
            .iter()
            .find(|a| a.relative_path.contains("[Backup]"))
            .unwrap()
            .clone();

        let mut shared_shadow_album = hires_album.clone();
        shared_shadow_album.id = "alb_shared_folder_shadow".to_string();
        let mut shared_shadow_track = keep_track.clone();
        shared_shadow_track.id = "tr_shared_folder_shadow".to_string();
        shared_shadow_track.album_id = shared_shadow_album.id.clone();
        shared_shadow_track.object_id = "fs_path::Music/Miles Davis - Kind of Blue [24-192]/shadow.flac".to_string();
        {
            let mut guard = dap.inner.snapshot.lock().unwrap();
            guard.albums.push(shared_shadow_album.clone());
            guard.tracks.push(shared_shadow_track);
        }

        let album_cleanup = dap
            .execute_dap_dedup_cleanup(DapDedupCleanupRequest {
                device_id: dev_id,
                target_kind: "albums".to_string(),
                delete_ids: vec![shared_shadow_album.id, backup_album.id],
                keep_ids: vec![hires_album.id],
            })
            .unwrap();

        assert_eq!(album_cleanup.deleted_albums, 1);
        assert!(
            hires_dir.is_dir() && keep_file.is_file(),
            "Shared folder containing a kept album MUST NEVER be deleted"
        );
        assert!(
            !isolated_dup_album_dir.exists(),
            "Non-shared duplicate album folder must be deleted"
        );
    }

    #[test]
    fn build_dap_album_forensics_recovers_cd_parent_catno_and_underscore_artist() {
        let album = synthetic_wpd_album(
            "alb_momoe_cd1",
            "o_cd1",
            "CD1",
            "Unknown Artist",
            "CD1",
            "Music/山口百恵 - 伝説から神話へ [30DH-427]/FLAC/CD1",
            "FLAC 16bit/44.1kHz",
            44_100,
            16,
            320_000_000,
        );
        let tracks = vec![
            synthetic_wpd_track(
                "t1",
                "alb_momoe_cd1",
                "CD1",
                "o_t1",
                "o_cd1",
                "_山口百恵-さよならの向う側",
                "Unknown Artist",
                "_山口百恵-さよならの向う側.flac",
                "Music/山口百恵 - 伝説から神話へ [30DH-427]/FLAC/CD1/_山口百恵-さよならの向う側.flac",
                "FLAC",
                44_100,
                16,
                900,
                340.0,
                35_000_000,
            ),
            synthetic_wpd_track(
                "t2",
                "alb_momoe_cd1",
                "CD1",
                "o_t2",
                "o_cd1",
                "02 - 秋桜",
                "Unknown Artist",
                "02 - 秋桜.flac",
                "Music/山口百恵 - 伝説から神話へ [30DH-427]/FLAC/CD1/02 - 秋桜.flac",
                "FLAC",
                44_100,
                16,
                900,
                215.0,
                24_000_000,
            ),
        ];

        let forensics = build_dap_album_forensics(&album, &tracks, "", "");
        assert!(forensics.recovered_from_parent);
        assert_eq!(forensics.primary_artist, "山口百恵");
        assert_eq!(forensics.clean_album_title, "伝説から神話へ");
        assert_eq!(forensics.catalog_no.as_deref(), Some("30DH-427"));
        assert!(forensics
            .rep_track_titles
            .contains(&"さよならの向う側".to_string()));
        assert!(forensics.rep_track_titles.contains(&"秋桜".to_string()));

        // Also verify underscore filename artist rescue when folder has NO artist prefix
        let bare_album = synthetic_wpd_album(
            "alb_ts",
            "o_ts",
            "1989",
            "Unknown Artist",
            "1989",
            "Music/1989",
            "DSD64",
            2_822_400,
            1,
            150_000_000,
        );
        let bare_tracks = vec![synthetic_wpd_track(
            "t_ts",
            "alb_ts",
            "1989",
            "o_tts",
            "o_ts",
            "_Taylor Swift-Blank Space",
            "Unknown Artist",
            "_Taylor Swift-Blank Space.dsf",
            "Music/1989/_Taylor Swift-Blank Space.dsf",
            "DSF",
            2_822_400,
            1,
            5645,
            231.0,
            150_000_000,
        )];
        let f2 = build_dap_album_forensics(&bare_album, &bare_tracks, "", "");
        assert_eq!(f2.primary_artist, "Taylor Swift");
        assert_eq!(f2.clean_album_title, "1989");
        assert_eq!(f2.rep_track_titles, vec!["Blank Space".to_string()]);
    }

    #[tokio::test]
    async fn dap_batch_cover_rematch_enforces_hires_guard_cache_only_apply_and_cancel() {
        let tmp = TempDir::new().unwrap();
        let (db, dap) = make_dap_service(&tmp);

        let existing_1200_path = tmp.path().join("existing_1200.png");
        let existing_1200_bytes = build_png_bytes(1200, 1200, 2048);
        fs::write(&existing_1200_path, &existing_1200_bytes).unwrap();

        let mut alb_hires = synthetic_wpd_album(
            "alb_1",
            "o_1",
            "Kind of Blue",
            "Miles Davis",
            "Kind of Blue",
            "Music/Kind of Blue",
            "FLAC",
            96_000,
            24,
            100_000_000,
        );
        alb_hires.cover_path = Some(existing_1200_path.to_string_lossy().into_owned());

        let alb_missing = synthetic_wpd_album(
            "alb_2",
            "o_2",
            "Time Out",
            "Dave Brubeck",
            "Time Out",
            "Music/Time Out",
            "FLAC",
            96_000,
            24,
            90_000_000,
        );

        let tr_missing = synthetic_wpd_track(
            "tr_2",
            "alb_2",
            "Time Out",
            "o_tr_2",
            "o_2",
            "Take Five",
            "Dave Brubeck",
            "01 - Take Five.flac",
            "Music/Time Out/01 - Take Five.flac",
            "FLAC",
            96_000,
            24,
            2800,
            324.0,
            90_000_000,
        );

        let read_only_wpd_dev = DapDeviceInfo {
            device_id: "wpd::fiio-m21".to_string(),
            name: "FiiO M21".to_string(),
            model: "FiiO M21".to_string(),
            manufacturer: "FiiO".to_string(),
            transport: DapTransport::WpdMtp,
            is_fiio_matched: true,
            connected: true,
            root_path_hint: None,
            storages: vec![DapStorageInfo {
                storage_id: "s20001".to_string(),
                name: "MicroSD Card".to_string(),
                kind: DapStorageKind::SdCard,
                file_system: "exFAT".to_string(),
                total_bytes: 256_000_000_000,
                free_bytes: 128_000_000_000,
                used_bytes: 128_000_000_000,
                read_only: true,
            }],
        };

        {
            let mut snap = dap.inner.snapshot.lock().unwrap();
            *snap = DapLibrarySnapshot {
                device: Some(read_only_wpd_dev.clone()),
                available_devices: vec![read_only_wpd_dev],
                albums: vec![alb_hires, alb_missing],
                tracks: vec![tr_missing],
                total_albums: 2,
                total_tracks: 1,
                total_music_bytes: 190_000_000,
                scanned_at: Utc::now().timestamp(),
                ..Default::default()
            };
        }

        // 1) `all_overwrite` with read-only device storage (`write_to_device_folder: true` falls back
        //    automatically to `apply_cached_cover_to_dap_album`!) and `>= 1000x1000` downgrade guard
        let resolver: MockDapBatchResolver = Arc::new(|album: &DapAlbum| match album.id.as_str() {
            "alb_1" => vec![(
                OnlineCoverCandidate {
                    id: "dz:1".to_string(),
                    source: "deezer".to_string(),
                    title: album.title.clone(),
                    artist: album.artist.clone(),
                    image_url: "https://cdn-images.dzcdn.net/1.png".to_string(),
                    preview_url: "https://cdn-images.dzcdn.net/1s.png".to_string(),
                    width: 400,
                    height: 400,
                    score: 0.91,
                },
                build_png_bytes(400, 400, 1600),
                "png".to_string(),
            )],
            "alb_2" => vec![(
                OnlineCoverCandidate {
                    id: "it:2".to_string(),
                    source: "itunes".to_string(),
                    title: album.title.clone(),
                    artist: album.artist.clone(),
                    image_url: "https://is1-ssl.mzstatic.com/2.png".to_string(),
                    preview_url: "https://is1-ssl.mzstatic.com/2s.png".to_string(),
                    width: 1200,
                    height: 1200,
                    score: 0.95,
                },
                build_png_bytes(1200, 1200, 2048),
                "png".to_string(),
            )],
            _ => Vec::new(),
        });

        let summary = dap
            .batch_rematch_dap_covers_with_provider(
                DapBatchCoverRematchRequest {
                    device_id: "wpd::fiio-m21".to_string(),
                    mode: "all_overwrite".to_string(),
                    album_ids: None,
                    write_to_device_folder: true,
                    embed_to_tracks: false,
                    min_score: None,
                },
                DapBatchProvider::Mock(resolver),
            )
            .await
            .unwrap();

        assert_eq!(summary.checked_count, 2);
        assert_eq!(summary.updated_count, 1);
        assert_eq!(summary.skipped_count, 1);
        assert_eq!(summary.failed_count, 0);
        assert!(!summary.cancelled);

        // Verify alb_2 now has cached cover on disk AND persisted into SQLite snapshot cache
        let snap_after = dap.get_snapshot().unwrap();
        let alb2_after = snap_after.albums.iter().find(|a| a.id == "alb_2").unwrap();
        let cov2 = alb2_after.cover_path.as_deref().expect("alb_2 cover must be set");
        assert!(Path::new(cov2).is_file());

        let cached_snap = db
            .load_dap_snapshot_cache("wpd::fiio-m21")
            .unwrap()
            .expect("SQLite snapshot cache must be saved");
        assert_eq!(
            cached_snap
                .albums
                .iter()
                .find(|a| a.id == "alb_2")
                .and_then(|a| a.cover_path.as_deref()),
            Some(cov2)
        );

        // 2) Cooperative cancellation via `cancel_dap_cover_rematch()`
        {
            let mut snap = dap.inner.snapshot.lock().unwrap();
            for i in 3..=7 {
                snap.albums.push(synthetic_wpd_album(
                    &format!("alb_{i}"),
                    &format!("o_{i}"),
                    &format!("Missing Album {i}"),
                    "Artist",
                    &format!("Missing Album {i}"),
                    &format!("Music/Missing Album {i}"),
                    "FLAC",
                    44_100,
                    16,
                    50_000_000,
                ));
            }
        }

        let dap_for_cancel = dap.clone();
        let cancel_resolver: MockDapBatchResolver = Arc::new(move |album: &DapAlbum| {
            let was_running = dap_for_cancel.cancel_dap_cover_rematch();
            assert!(was_running, "cancel_dap_cover_rematch must return true while running");
            vec![(
                OnlineCoverCandidate {
                    id: format!("it:{}", album.id),
                    source: "itunes".to_string(),
                    title: album.title.clone(),
                    artist: album.artist.clone(),
                    image_url: "https://is1-ssl.mzstatic.com/c.png".to_string(),
                    preview_url: "https://is1-ssl.mzstatic.com/cs.png".to_string(),
                    width: 1000,
                    height: 1000,
                    score: 0.93,
                },
                build_png_bytes(1000, 1000, 1600),
                "png".to_string(),
            )]
        });

        let cancel_summary = dap
            .batch_rematch_dap_covers_with_provider(
                DapBatchCoverRematchRequest {
                    device_id: "wpd::fiio-m21".to_string(),
                    mode: "missing_only".to_string(),
                    album_ids: None,
                    write_to_device_folder: false,
                    embed_to_tracks: false,
                    min_score: None,
                },
                DapBatchProvider::Mock(cancel_resolver),
            )
            .await
            .unwrap();

        assert!(cancel_summary.cancelled);
        assert!(cancel_summary.checked_count <= 2);
    }
}
