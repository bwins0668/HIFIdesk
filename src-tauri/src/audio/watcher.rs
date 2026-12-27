use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter};
use tracing::debug;

use crate::audio::scanner::{is_supported_audio_file, LibraryService};
use crate::db::Database;
use crate::error::AppResult;

const WATCHER_INITIAL_DELAY_SECS: u64 = 30;
const WATCHER_POLL_INTERVAL_SECS: u64 = 45;
const WATCHER_WAKE_INTERVAL_SECS: u64 = 5;
const FNV1A_OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
const FNV1A_PRIME: u64 = 0x0000_0100_0000_01b3;

#[derive(Debug, Default)]
struct WatcherPauseInner {
    pause_depth: AtomicUsize,
    dirty: AtomicBool,
}

/// Shared pause/dirty controller that suspends background watcher filesystem polling
/// while in-app batch mutations are active and triggers an immediate post-batch re-baseline.
#[derive(Debug, Clone, Default)]
pub struct WatcherPauseController {
    inner: Arc<WatcherPauseInner>,
}

/// RAII guard returned by [`WatcherPauseController::pause`].
/// Dropping the guard marks the controller dirty and decrements the active pause depth.
#[derive(Debug)]
pub struct WatcherPauseGuard {
    inner: Arc<WatcherPauseInner>,
}

impl WatcherPauseController {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(WatcherPauseInner::default()),
        }
    }

    pub fn pause(&self) -> WatcherPauseGuard {
        self.inner.pause_depth.fetch_add(1, Ordering::AcqRel);
        WatcherPauseGuard {
            inner: Arc::clone(&self.inner),
        }
    }

    pub fn is_paused(&self) -> bool {
        self.inner.pause_depth.load(Ordering::Acquire) > 0
    }

    pub fn take_dirty(&self) -> bool {
        if !self.is_paused() {
            self.inner.dirty.swap(false, Ordering::AcqRel)
        } else {
            false
        }
    }
}

impl Drop for WatcherPauseGuard {
    fn drop(&mut self) {
        self.inner.dirty.store(true, Ordering::Release);
        let mut current = self.inner.pause_depth.load(Ordering::Acquire);
        loop {
            let next = current.saturating_sub(1);
            match self.inner.pause_depth.compare_exchange_weak(
                current,
                next,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => break,
                Err(actual) => current = actual,
            }
        }
    }
}

/// Per-root availability and indexed music usage summary for Settings storage telemetry.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LibraryRootHealth {
    pub path: String,
    pub is_default: bool,
    pub online: bool,
    pub album_count: u32,
    pub track_count: u32,
    pub total_bytes: u64,
}

fn is_ignored_subfolder_name(name: &str) -> bool {
    let trimmed = name.trim();
    if trimmed.is_empty() || trimmed.starts_with("._") {
        return true;
    }
    let lower = trimmed.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "__macosx"
            | ".trashes"
            | ".spotlight-v100"
            | ".fseventsd"
            | ".temporaryitems"
            | ".appledouble"
            | "$recycle.bin"
            | "system volume information"
    )
}

fn normalize_path_key(path: &Path) -> String {
    let raw = path.to_string_lossy();
    let stripped = raw
        .strip_prefix(r"\\?\")
        .or_else(|| raw.strip_prefix("//?/"))
        .unwrap_or(&raw);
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

fn path_matches_root_norm(album_norm: &str, root_norm: &str) -> bool {
    if root_norm.is_empty() {
        return false;
    }
    if album_norm == root_norm {
        return true;
    }
    if root_norm.ends_with('/') {
        album_norm.starts_with(root_norm)
    } else {
        album_norm
            .strip_prefix(root_norm)
            .map(|rest| rest.starts_with('/'))
            .unwrap_or(false)
    }
}

fn sum_shallow_audio_bytes(folder: &Path) -> u64 {
    if !folder.is_dir() {
        return 0;
    }
    let Ok(entries) = fs::read_dir(folder) else {
        return 0;
    };
    let mut total: u64 = 0;
    for entry in entries.flatten() {
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if !file_type.is_file() {
            continue;
        }
        let path = entry.path();
        if !is_supported_audio_file(&path) {
            continue;
        }
        if let Ok(meta) = entry.metadata() {
            total = total.saturating_add(meta.len());
        }
    }
    total
}

/// Inspect every configured music library root (`default_download_dir` + `extra_library_dirs`),
/// preserving offline/missing directories (`online: false`) and matching indexed albums by
/// normalized path prefix while summing shallow audio file bytes inside online album folders.
pub fn inspect_library_roots_health(db: &Database) -> AppResult<Vec<LibraryRootHealth>> {
    let settings = db.get_settings()?;
    let mut configured_roots: Vec<(String, String, bool)> = Vec::new();
    let mut seen_root_norms: HashSet<String> = HashSet::new();

    let default_trimmed = settings.default_download_dir.trim();
    if !default_trimmed.is_empty() {
        let norm = normalize_path_key(Path::new(default_trimmed));
        if !norm.is_empty() && seen_root_norms.insert(norm.clone()) {
            configured_roots.push((default_trimmed.to_string(), norm, true));
        }
    }

    for dir in &settings.extra_library_dirs {
        let trimmed = dir.trim();
        if trimmed.is_empty() {
            continue;
        }
        let norm = normalize_path_key(Path::new(trimmed));
        if !norm.is_empty() && seen_root_norms.insert(norm.clone()) {
            configured_roots.push((trimmed.to_string(), norm, false));
        }
    }

    let albums = db.list_local_albums(None, None, false)?;
    let prepared_albums: Vec<(String, PathBuf, u32)> = albums
        .into_iter()
        .map(|album| {
            let folder_buf = PathBuf::from(&album.folder_path);
            let norm = normalize_path_key(&folder_buf);
            (norm, folder_buf, album.track_count)
        })
        .collect();

    let mut folder_bytes_cache: HashMap<String, u64> = HashMap::new();
    let mut health_list = Vec::with_capacity(configured_roots.len());

    for (path, root_norm, is_default) in configured_roots {
        let online = Path::new(&path).is_dir();
        let mut album_count: u32 = 0;
        let mut track_count: u32 = 0;
        let mut total_bytes: u64 = 0;
        let mut counted_folders: HashSet<String> = HashSet::new();

        for (album_norm, folder_buf, tracks) in &prepared_albums {
            if path_matches_root_norm(album_norm, &root_norm) {
                album_count = album_count.saturating_add(1);
                track_count = track_count.saturating_add(*tracks);
                if online && counted_folders.insert(album_norm.clone()) {
                    let folder_bytes = *folder_bytes_cache
                        .entry(album_norm.clone())
                        .or_insert_with(|| sum_shallow_audio_bytes(folder_buf));
                    total_bytes = total_bytes.saturating_add(folder_bytes);
                }
            }
        }

        health_list.push(LibraryRootHealth {
            path,
            is_default,
            online,
            album_count,
            track_count,
            total_bytes,
        });
    }

    Ok(health_list)
}

/// Inspect immediate child directories of each existing root directory and record
/// `(subdir_path -> mtime_secs)` while skipping macOS and OS system junk folders.
/// Performs zero deep recursive traversal so idle CPU and disk I/O remain near zero.
pub fn collect_shallow_subfolders(roots: &[PathBuf]) -> HashMap<PathBuf, i64> {
    let mut subfolders = HashMap::new();
    let mut seen_roots = HashSet::new();

    for root in roots {
        if !root.is_dir() {
            continue;
        }
        if !seen_roots.insert(normalize_path_key(root)) {
            continue;
        }
        let Ok(entries) = fs::read_dir(root) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if !file_type.is_dir() {
                continue;
            }
            if let Some(name) = entry.file_name().to_str() {
                if is_ignored_subfolder_name(name) {
                    continue;
                }
            }
            let mtime_secs = entry
                .metadata()
                .ok()
                .and_then(|meta| meta.modified().ok())
                .and_then(|ts| ts.duration_since(UNIX_EPOCH).ok())
                .map(|dur| dur.as_secs() as i64)
                .unwrap_or(0);
            subfolders.insert(entry.path(), mtime_secs);
        }
    }

    subfolders
}

/// Compute a deterministic 64-bit FNV-1a fingerprint over sorted `(path, mtime)` entries
/// collected from the shallow immediate child directories of `roots`.
pub fn compute_roots_shallow_fingerprint(roots: &[PathBuf]) -> u64 {
    let mut entries: Vec<(String, i64)> = collect_shallow_subfolders(roots)
        .into_iter()
        .map(|(path, mtime)| (path.to_string_lossy().into_owned(), mtime))
        .collect();
    entries.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));

    let mut hash = FNV1A_OFFSET_BASIS;
    for (path_str, mtime) in entries {
        for &byte in path_str.as_bytes() {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(FNV1A_PRIME);
        }
        hash ^= 0xff;
        hash = hash.wrapping_mul(FNV1A_PRIME);
        for byte in mtime.to_le_bytes() {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(FNV1A_PRIME);
        }
        hash ^= 0xfe;
        hash = hash.wrapping_mul(FNV1A_PRIME);
    }
    hash
}

fn load_library_roots(db: &Database) -> Vec<PathBuf> {
    let settings = db.get_settings().unwrap_or_default();
    let mut raw_roots = Vec::new();

    let default_dir = settings.default_download_dir.trim();
    if !default_dir.is_empty() {
        raw_roots.push(PathBuf::from(default_dir));
    }
    for dir in &settings.extra_library_dirs {
        let trimmed = dir.trim();
        if !trimmed.is_empty() {
            raw_roots.push(PathBuf::from(trimmed));
        }
    }

    let mut seen = HashSet::new();
    let mut roots = Vec::new();
    for root in raw_roots {
        if !root.is_dir() {
            continue;
        }
        if seen.insert(normalize_path_key(&root)) {
            roots.push(root);
        }
    }
    roots
}

fn run_watcher_tick(
    library: &LibraryService,
    db: &Database,
    prev: Option<HashMap<PathBuf, i64>>,
) -> (HashMap<PathBuf, i64>, bool) {
    let roots = load_library_roots(db);
    let current = collect_shallow_subfolders(&roots);

    let Some(prev_map) = prev else {
        debug!(
            "Local library watcher baseline captured: {} root(s), {} subfolder(s)",
            roots.len(),
            current.len()
        );
        return (current, false);
    };

    let mut changed = false;
    let mut next_snapshot = current;

    let mut added_dirs: Vec<PathBuf> = next_snapshot
        .keys()
        .filter(|dir| !prev_map.contains_key(*dir))
        .cloned()
        .collect();
    added_dirs.sort();

    let mut deferred_dirs = Vec::new();
    for dir in added_dirs {
        if library.is_scanning() {
            debug!("Local library watcher yielding to active scan");
            deferred_dirs.push(dir);
            continue;
        }
        debug!(
            "Local library watcher scanning newly added folder '{}'",
            dir.display()
        );
        let _ = library.scan_album_folder(&dir);
        changed = true;
    }
    for dir in &deferred_dirs {
        next_snapshot.remove(dir);
    }

    let deleted_dirs: Vec<(PathBuf, i64)> = prev_map
        .iter()
        .filter(|(dir, _)| !next_snapshot.contains_key(*dir) && !dir.exists())
        .map(|(dir, mtime)| (dir.clone(), *mtime))
        .collect();
    if !deleted_dirs.is_empty() {
        if library.is_scanning() {
            for (dir, mtime) in deleted_dirs {
                next_snapshot.insert(dir, mtime);
            }
        } else {
            debug!(
                "Local library watcher detected {} removed folder(s); pruning missing entries",
                deleted_dirs.len()
            );
            let _ = library.prune_missing_entries();
            changed = true;
        }
    }

    if changed && deferred_dirs.is_empty() && !library.is_scanning() {
        let refreshed_roots = load_library_roots(db);
        next_snapshot = collect_shallow_subfolders(&refreshed_roots);
    }

    (next_snapshot, changed)
}

/// Spawn a lightweight background watcher that detects newly added or deleted
/// album folders under configured local music roots and incrementally updates the library.
pub fn spawn_library_watcher(library: LibraryService, db: Database, app_handle: AppHandle) {
    spawn_library_watcher_with_controller(
        library,
        db,
        app_handle,
        WatcherPauseController::new(),
    );
}

/// Spawn the background library watcher bound to an explicit [`WatcherPauseController`]
/// so batch mutations can pause polling mid-flight and trigger immediate re-baselining on drop.
pub fn spawn_library_watcher_with_controller(
    library: LibraryService,
    db: Database,
    app_handle: AppHandle,
    controller: WatcherPauseController,
) {
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(Duration::from_secs(WATCHER_INITIAL_DELAY_SECS)).await;

        let mut prev_snapshot: Option<HashMap<PathBuf, i64>> = None;
        let mut elapsed_since_last_poll: u64 = WATCHER_POLL_INTERVAL_SECS;

        loop {
            if controller.is_paused() {
                debug!("Local library watcher paused by active guard; skipping filesystem poll");
            } else if library.is_scanning() {
                debug!("Local library watcher skipping tick while library scan is running");
            } else if controller.take_dirty()
                || elapsed_since_last_poll >= WATCHER_POLL_INTERVAL_SECS
            {
                elapsed_since_last_poll = 0;
                let lib_for_tick = library.clone();
                let db_for_tick = db.clone();
                let prev = prev_snapshot.take();

                match tokio::task::spawn_blocking(move || {
                    run_watcher_tick(&lib_for_tick, &db_for_tick, prev)
                })
                .await
                {
                    Ok((next_snapshot, changed)) => {
                        prev_snapshot = Some(next_snapshot);
                        if changed {
                            debug!("Local library watcher emitting library:auto-refreshed");
                            let _ = app_handle.emit("library:auto-refreshed", ());
                        }
                    }
                    Err(err) => {
                        debug!("Local library watcher blocking task failed: {err}");
                    }
                }
            }

            tokio::time::sleep(Duration::from_secs(WATCHER_WAKE_INTERVAL_SECS)).await;
            elapsed_since_last_poll =
                elapsed_since_last_poll.saturating_add(WATCHER_WAKE_INTERVAL_SECS);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::AppSettings;
    use tempfile::tempdir;

    fn write_minimal_dsf(path: &Path) {
        let sample_rate: u32 = 2_822_400;
        let channels: u32 = 2;
        let sample_count: u64 = u64::from(sample_rate) * 10;
        let total_file_size: u64 = 28 + 52 + 12;

        let mut buf = Vec::with_capacity(92);
        buf.extend_from_slice(b"DSD ");
        buf.extend_from_slice(&28u64.to_le_bytes());
        buf.extend_from_slice(&total_file_size.to_le_bytes());
        buf.extend_from_slice(&0u64.to_le_bytes());

        buf.extend_from_slice(b"fmt ");
        buf.extend_from_slice(&52u64.to_le_bytes());
        buf.extend_from_slice(&1u32.to_le_bytes());
        buf.extend_from_slice(&0u32.to_le_bytes());
        buf.extend_from_slice(&2u32.to_le_bytes());
        buf.extend_from_slice(&channels.to_le_bytes());
        buf.extend_from_slice(&sample_rate.to_le_bytes());
        buf.extend_from_slice(&1u32.to_le_bytes());
        buf.extend_from_slice(&sample_count.to_le_bytes());
        buf.extend_from_slice(&4096u32.to_le_bytes());
        buf.extend_from_slice(&0u32.to_le_bytes());

        buf.extend_from_slice(b"data");
        buf.extend_from_slice(&12u64.to_le_bytes());

        fs::write(path, &buf).expect("write minimal dsf");
    }

    #[test]
    fn collect_shallow_subfolders_skips_junk_and_does_not_recurse() {
        let tmp = tempdir().expect("create tempdir");
        let root = tmp.path().to_path_buf();

        let album_a = root.join("Album A");
        let nested_disc = album_a.join("Disc 1");
        let album_b = root.join("Album B");
        fs::create_dir_all(&nested_disc).expect("create nested album dir");
        fs::create_dir_all(&album_b).expect("create album b");
        fs::write(root.join("loose.flac"), b"dummy").expect("create loose file");

        for junk in [
            "__MACOSX",
            ".Trashes",
            "$RECYCLE.BIN",
            ".Spotlight-V100",
            ".fseventsd",
            ".TemporaryItems",
            "._hidden_fork",
            "System Volume Information",
        ] {
            fs::create_dir_all(root.join(junk)).expect("create junk dir");
        }

        let roots = vec![root.clone(), root.clone(), root.join("does_not_exist")];
        let found = collect_shallow_subfolders(&roots);

        assert_eq!(found.len(), 2);
        assert!(found.contains_key(&album_a));
        assert!(found.contains_key(&album_b));
        assert!(!found.contains_key(&nested_disc));
    }

    #[test]
    fn compute_roots_shallow_fingerprint_is_deterministic_and_sensitive() {
        let tmp_a = tempdir().expect("tempdir a");
        let tmp_b = tempdir().expect("tempdir b");
        let root_a = tmp_a.path().to_path_buf();
        let root_b = tmp_b.path().to_path_buf();

        fs::create_dir_all(root_a.join("Album One")).expect("create album one");
        fs::create_dir_all(root_b.join("Album Two")).expect("create album two");

        let fp1 = compute_roots_shallow_fingerprint(&[root_a.clone(), root_b.clone()]);
        let fp2 = compute_roots_shallow_fingerprint(&[root_b.clone(), root_a.clone()]);
        assert_eq!(fp1, fp2);

        // Junk folders must not affect fingerprint.
        fs::create_dir_all(root_a.join("__MACOSX")).expect("create junk dir");
        let fp_after_junk = compute_roots_shallow_fingerprint(&[root_a.clone(), root_b.clone()]);
        assert_eq!(fp1, fp_after_junk);

        // Adding a real album folder must change fingerprint.
        let album_three = root_a.join("Album Three");
        fs::create_dir_all(&album_three).expect("create album three");
        let fp_added = compute_roots_shallow_fingerprint(&[root_a.clone(), root_b.clone()]);
        assert_ne!(fp1, fp_added);

        // Removing the added folder restores the original fingerprint.
        fs::remove_dir_all(&album_three).expect("remove album three");
        let fp_restored = compute_roots_shallow_fingerprint(&[root_a, root_b]);
        assert_eq!(fp1, fp_restored);
    }

    #[test]
    fn watcher_tick_baselines_then_scans_added_and_prunes_deleted() {
        let tmp = tempdir().expect("create tempdir");
        let root = tmp.path().join("music");
        let covers = tmp.path().join("covers");
        fs::create_dir_all(&root).expect("create music root");

        let album1 = root.join("Baseline Album");
        fs::create_dir_all(&album1).expect("create baseline album");

        let db = Database::new_in_memory().expect("in-memory db");
        let mut settings = AppSettings::default();
        settings.default_download_dir = root.to_string_lossy().into_owned();
        settings.extra_library_dirs.clear();
        db.save_settings(&settings).expect("save settings");

        let library = LibraryService::with_covers_dir(db.clone(), covers);

        // First tick only captures baseline without scanning.
        let (snap1, changed1) = run_watcher_tick(&library, &db, None);
        assert!(!changed1);
        assert_eq!(snap1.len(), 1);
        assert!(db
            .list_local_albums(None, None, false)
            .expect("list albums")
            .is_empty());

        // Second tick with no filesystem changes reports unchanged.
        let (snap2, changed2) = run_watcher_tick(&library, &db, Some(snap1));
        assert!(!changed2);
        assert_eq!(snap2.len(), 1);

        // Adding a new album folder triggers incremental scan.
        let album2 = root.join("Artist - New DSD Album");
        fs::create_dir_all(&album2).expect("create album2");
        write_minimal_dsf(&album2.join("01 Track One.dsf"));

        let (snap3, changed3) = run_watcher_tick(&library, &db, Some(snap2));
        assert!(changed3);
        assert_eq!(snap3.len(), 2);
        let albums = db
            .list_local_albums(None, None, false)
            .expect("list albums after add");
        assert_eq!(albums.len(), 1);

        // Deleting the album folder triggers pruning of missing entries.
        fs::remove_dir_all(&album2).expect("remove album2");
        let (snap4, changed4) = run_watcher_tick(&library, &db, Some(snap3));
        assert!(changed4);
        assert_eq!(snap4.len(), 1);
        let albums_after_prune = db
            .list_local_albums(None, None, false)
            .expect("list albums after prune");
        assert!(albums_after_prune.is_empty());
    }

    #[test]
    fn watcher_pause_controller_nested_raii_guard_and_dirty_rebaseline() {
        let controller = WatcherPauseController::new();
        assert!(!controller.is_paused());
        assert!(!controller.take_dirty());

        let guard1 = controller.pause();
        assert!(controller.is_paused());
        assert!(!controller.take_dirty());

        {
            let _guard2 = controller.pause();
            assert!(controller.is_paused());
            drop(guard1);
            // Still paused until the outermost/last active guard drops.
            assert!(controller.is_paused());
            assert!(!controller.take_dirty());
        }

        assert!(!controller.is_paused());
        assert!(controller.take_dirty());
        assert!(!controller.take_dirty());

        // Simulate post-batch dirty re-baseline ensuring no double-fire on next 45s poll.
        let tmp = tempdir().expect("create tempdir");
        let root = tmp.path().join("music");
        let covers = tmp.path().join("covers");
        fs::create_dir_all(&root).expect("create root");

        let album_dir = root.join("Batch Album");
        fs::create_dir_all(&album_dir).expect("create batch album");
        write_minimal_dsf(&album_dir.join("01.dsf"));

        let db = Database::new_in_memory().expect("in-memory db");
        let mut settings = AppSettings::default();
        settings.default_download_dir = root.to_string_lossy().into_owned();
        settings.extra_library_dirs.clear();
        db.save_settings(&settings).expect("save settings");

        let library = LibraryService::with_covers_dir(db.clone(), covers);
        let _ = library.scan_album_folder(&album_dir);
        let (baseline, _) = run_watcher_tick(&library, &db, None);
        assert_eq!(baseline.len(), 1);

        {
            let _batch_guard = controller.pause();
            assert!(controller.is_paused());
            fs::remove_dir_all(&album_dir).expect("remove batch album dir");
        }

        assert!(controller.take_dirty());
        let (rebaselined, dirty_changed) = run_watcher_tick(&library, &db, Some(baseline));
        assert!(dirty_changed);
        assert!(rebaselined.is_empty());

        // Subsequent 45s scheduled tick must not double-fire.
        let (_, next_45s_changed) = run_watcher_tick(&library, &db, Some(rebaselined));
        assert!(!next_45s_changed);
    }

    #[test]
    fn inspect_library_roots_health_tracks_online_offline_and_shallow_bytes() {
        let tmp = tempdir().expect("create tempdir");
        let default_root = tmp.path().join("music");
        let sibling_unconfigured = tmp.path().join("music_other");
        let extra_online = tmp.path().join("hi_res_vault");
        let extra_offline = tmp.path().join("removable_drive");
        let covers = tmp.path().join("covers");

        fs::create_dir_all(&default_root).expect("create default_root");
        fs::create_dir_all(&sibling_unconfigured).expect("create sibling_unconfigured");
        fs::create_dir_all(&extra_online).expect("create extra_online");
        fs::create_dir_all(&extra_offline).expect("create extra_offline");

        let default_album = default_root.join("Default DSD Album");
        fs::create_dir_all(&default_album).expect("create default album dir");
        write_minimal_dsf(&default_album.join("01.dsf"));
        write_minimal_dsf(&default_album.join("02.dsf"));
        fs::write(default_album.join("cover.jpg"), vec![0xFFu8; 1024]).expect("write cover");

        let sibling_album = sibling_unconfigured.join("Sibling Album");
        fs::create_dir_all(&sibling_album).expect("create sibling album");
        write_minimal_dsf(&sibling_album.join("01.dsf"));

        let extra_album = extra_online.join("Vault DSD Album");
        fs::create_dir_all(&extra_album).expect("create extra album");
        write_minimal_dsf(&extra_album.join("01.dsf"));

        let offline_album = extra_offline.join("Unplugged DSD Album");
        fs::create_dir_all(&offline_album).expect("create offline album");
        write_minimal_dsf(&offline_album.join("01.dsf"));

        let db = Database::new_in_memory().expect("in-memory db");
        let mut settings = AppSettings::default();
        settings.default_download_dir = default_root.to_string_lossy().into_owned();
        settings.extra_library_dirs = vec![
            extra_online.to_string_lossy().into_owned(),
            extra_offline.to_string_lossy().into_owned(),
            // Duplicate of default root with trailing slash must be deduplicated cleanly.
            format!("{}/", default_root.to_string_lossy()),
        ];
        db.save_settings(&settings).expect("save settings");

        let library = LibraryService::with_covers_dir(db.clone(), covers);
        let _ = library.scan_album_folder(&default_album);
        // Place an unindexed nested subfolder audio file after scan to verify shallow-only byte summation.
        fs::create_dir_all(default_album.join("NestedSub")).expect("create nested subdir");
        write_minimal_dsf(&default_album.join("NestedSub").join("ignored_deep.dsf"));
        let _ = library.scan_album_folder(&sibling_album);
        let _ = library.scan_album_folder(&extra_album);
        let _ = library.scan_album_folder(&offline_album);

        // Simulate external drive disconnection after indexing.
        fs::remove_dir_all(&extra_offline).expect("unplug extra_offline");

        let health = inspect_library_roots_health(&db).expect("inspect roots health");
        assert_eq!(health.len(), 3);

        assert!(health[0].is_default);
        assert!(health[0].online);
        assert_eq!(health[0].album_count, 1);
        assert_eq!(health[0].track_count, 2);
        assert_eq!(health[0].total_bytes, 92 * 2);

        assert!(!health[1].is_default);
        assert!(health[1].online);
        assert_eq!(health[1].album_count, 1);
        assert_eq!(health[1].track_count, 1);
        assert_eq!(health[1].total_bytes, 92);

        assert!(!health[2].is_default);
        assert!(!health[2].online);
        assert_eq!(health[2].album_count, 1);
        assert_eq!(health[2].track_count, 1);
        assert_eq!(health[2].total_bytes, 0);

        let json = serde_json::to_value(&health[0]).expect("serialize LibraryRootHealth");
        assert_eq!(json["isDefault"], serde_json::Value::Bool(true));
        assert_eq!(json["online"], serde_json::Value::Bool(true));
        assert_eq!(json["albumCount"], serde_json::json!(1));
        assert_eq!(json["trackCount"], serde_json::json!(2));
        assert_eq!(json["totalBytes"], serde_json::json!(184));
    }
}
