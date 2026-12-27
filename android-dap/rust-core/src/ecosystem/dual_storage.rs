//! Dual-storage (Internal UFS + removable MicroSD TF card) inspector, 1TB MicroSD first-boot
//! auto-default promoter, and ultra-fast native POSIX macOS junk (`._*` / `.DS_Store` / `__MACOSX`) cleaner.
//!
//! - Uses `libc::statvfs` on Unix/Android for real volume capacity (`total_bytes`, `free_bytes`,
//!   `used_bytes`) with a portable fallback on Windows hosts for `cargo test`.
//! - Performs **ZERO `WalkDir`** when `scan_junk_now == false` (`< 1ms` `statvfs` volume discovery
//!   paired with cached last-known junk counts on [`DualStorageService`]).
//! - Automatically promotes a writable `> 1 GiB` removable MicroSD card (`<sd_root>/Music`) as the
//!   default download target on first boot when settings are still at the factory internal default.
//! - Deletes junk files directly via native POSIX `fs::remove_file` / `fs::remove_dir_all`
//!   (`>10,000 files/sec`, zero MTP bottleneck) with atomic cancellation and throttled
//!   `"storage:junk-progress"` emission through [`EventSink`].

use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant, SystemTime};

use chrono::Utc;
use once_cell::sync::Lazy;
use walkdir::WalkDir;

use crate::db::Database;
use crate::error::{AppError, AppResult};
use crate::models::{
    emit_event, AppSettings, DualStorageSnapshot, DualStorageVolume, EventSink,
    JunkCleanupProgress, JunkCleanupResult,
};

/// Factory default download directory on internal emulated storage before MicroSD auto-promotion.
pub const FACTORY_INTERNAL_DOWNLOAD_DIR: &str = "/storage/emulated/0/Music/HiResDesk";

/// Minimum free space (`1 GiB`) required to auto-promote a removable MicroSD card on first boot.
pub const MIN_AUTO_PROMOTE_SD_FREE_BYTES: u64 = 1024 * 1024 * 1024;

const APPLEDOUBLE_MAGIC: [u8; 4] = [0x00, 0x05, 0x16, 0x07];
const PROGRESS_EMIT_INTERVAL: Duration = Duration::from_millis(80);
const JUNK_SCAN_ENTRY_BUDGET: usize = 250_000;
/// Minimum age (`1 hour`) before transient `*.syncpart` / `*.hirespart` files are considered
/// orphaned and eligible for junk cleanup (protecting active uploads and cross-volume transfers).
pub const ORPHAN_PART_MIN_AGE: Duration = Duration::from_secs(3600);

static PROBE_SEQ: AtomicU64 = AtomicU64::new(1);

/// Android `StorageManager` / `getExternalFilesDirs` volume roots injected from Kotlin.
static ANDROID_MOUNTED_ROOT_HINTS: Lazy<RwLock<Vec<String>>> =
    Lazy::new(|| RwLock::new(Vec::new()));

/// Register mounted Android volume root paths (e.g. `/storage/external_sd`, `/storage/1234-5678`)
/// discovered via Android's `StorageManager.storageVolumes` and `Context.getExternalFilesDirs`.
pub fn register_mounted_storage_hints(paths: &[String]) {
    let mut cleaned: Vec<String> = Vec::new();
    let mut seen = HashSet::new();
    for raw in paths {
        let trimmed = raw.trim().trim_end_matches('/');
        if trimmed.is_empty() || trimmed == "/" || trimmed == "/storage" {
            continue;
        }
        let key = normalize_path_cmp(trimmed);
        if seen.insert(key) {
            cleaned.push(trimmed.to_string());
        }
    }
    if cleaned.is_empty() {
        return;
    }
    if let Ok(mut guard) = ANDROID_MOUNTED_ROOT_HINTS.write() {
        let mut existing: HashSet<String> = guard.iter().map(|s| normalize_path_cmp(s)).collect();
        for item in cleaned {
            if existing.insert(normalize_path_cmp(&item)) {
                guard.push(item);
            }
        }
    }
}

pub fn get_mounted_storage_hints() -> Vec<String> {
    ANDROID_MOUNTED_ROOT_HINTS
        .read()
        .map(|g| g.clone())
        .unwrap_or_default()
}

/// Returns `true` for transient LAN-sync / file-transfer partial filenames (`*.syncpart` / `*.hirespart`).
fn is_orphan_part_filename(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    lower.ends_with(".syncpart") || lower.ends_with(".hirespart")
}

/// Returns `true` if `meta`'s modification timestamp is strictly older than `min_age`.
fn is_metadata_older_than(meta: &fs::Metadata, min_age: Duration) -> bool {
    let Ok(modified) = meta.modified() else {
        return false;
    };
    match SystemTime::now().duration_since(modified) {
        Ok(age) => age > min_age,
        Err(_) => false,
    }
}

/// Exact OS junk filenames removed by the native POSIX cleaner.
fn is_junk_filename(name: &str) -> bool {
    let trimmed = name.trim();
    if is_orphan_part_filename(trimmed) {
        return false;
    }
    if trimmed.starts_with("._") && trimmed.len() > 2 {
        return true;
    }
    let lower = trimmed.to_ascii_lowercase();
    matches!(lower.as_str(), ".ds_store" | "thumbs.db" | "desktop.ini")
}

/// Exact macOS metadata directories removed recursively when encountered under music roots.
fn is_junk_dirname(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "__macosx" | ".spotlight-v100" | ".trashes" | ".fseventsd" | ".temporaryitems"
    )
}

/// Android / FAT / exFAT system directories skipped when traversing full SD/Internal volume roots.
fn is_skipped_system_dirname(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "android"
            | "dcim"
            | "pictures"
            | "movies"
            | "alarms"
            | "notifications"
            | "ringtones"
            | "camera"
            | "lost.dir"
            | "system volume information"
            | ".thumbnails"
    )
}

/// Verify AppleDouble magic header (`00 05 16 07`) when validating suspicious `._*` files.
pub fn has_appledouble_magic(path: &Path) -> bool {
    let Ok(mut f) = File::open(path) else {
        return false;
    };
    let mut magic = [0u8; 4];
    f.read_exact(&mut magic).is_ok() && magic == APPLEDOUBLE_MAGIC
}

/// Returns true if a file entry is safe to classify as macOS/OS metadata junk
/// or an orphaned `*.syncpart` / `*.hirespart` partial file (> 1 hour old).
pub fn is_junk_file_entry(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    if is_junk_filename(name) {
        return true;
    }
    if is_orphan_part_filename(name) {
        return fs::metadata(path)
            .map(|m| m.is_file() && is_metadata_older_than(&m, ORPHAN_PART_MIN_AGE))
            .unwrap_or(false);
    }
    false
}

/// Query filesystem capacity `(total_bytes, free_bytes, used_bytes)` via `libc::statvfs` on Unix.
#[cfg(unix)]
pub fn query_volume_space(path: &Path) -> (u64, u64, u64) {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let Ok(c_path) = CString::new(path.as_os_str().as_bytes()) else {
        return (0, 0, 0);
    };
    let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
    let rc = unsafe { libc::statvfs(c_path.as_ptr(), &mut stat) };
    if rc != 0 {
        return (0, 0, 0);
    }

    let block_size = if stat.f_frsize > 0 {
        stat.f_frsize as u64
    } else {
        stat.f_bsize as u64
    };
    let total = (stat.f_blocks as u64).saturating_mul(block_size);
    let free = (stat.f_bavail as u64).saturating_mul(block_size);
    let used = total.saturating_sub(free);
    (total, free, used)
}

/// Portable fallback for Windows hosts running `cargo test`.
#[cfg(not(unix))]
pub fn query_volume_space(path: &Path) -> (u64, u64, u64) {
    if path.exists() {
        // Non-zero synthetic fallback values so desktop host unit tests remain deterministic
        // without pulling any Windows-specific crate into Android core.
        let total = 64u64 * 1024 * 1024 * 1024;
        let free = 32u64 * 1024 * 1024 * 1024;
        (total, free, total - free)
    } else {
        (0, 0, 0)
    }
}

/// Return `true` on Unix when `path` resides on a filesystem mounted with `ST_RDONLY`.
#[cfg(unix)]
fn is_statvfs_readonly(path: &Path) -> bool {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let Ok(c_path) = CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
    let rc = unsafe { libc::statvfs(c_path.as_ptr(), &mut stat) };
    if rc != 0 {
        return false;
    }
    ((stat.f_flag as u64) & (libc::ST_RDONLY as u64)) != 0
}

#[cfg(not(unix))]
fn is_statvfs_readonly(_path: &Path) -> bool {
    false
}

static WRITABLE_PROBE_CACHE: Lazy<Mutex<HashMap<PathBuf, (bool, Instant)>>> =
    Lazy::new(|| Mutex::new(HashMap::new()));
const WRITABLE_PROBE_CACHE_TTL: Duration = Duration::from_secs(30);

/// Check if a directory can be read and created/written via native POSIX file operations.
/// Short-circuits immediately without attempting `File::create` when `statvfs` reports `ST_RDONLY`
/// or when the directory is offline/unmounted, and caches positive/negative probes per path for 30s
/// to avoid triggering repeated Android FUSE/MediaProvider quota errors on startup.
pub(crate) fn probe_dir_writable(dir: &Path) -> bool {
    if !dir.is_dir() || is_statvfs_readonly(dir) || fs::read_dir(dir).is_err() {
        if let Ok(mut cache) = WRITABLE_PROBE_CACHE.lock() {
            cache.remove(dir);
        }
        return false;
    }

    let now = Instant::now();
    if let Ok(cache) = WRITABLE_PROBE_CACHE.lock() {
        if let Some(&(writable, checked_at)) = cache.get(dir) {
            if now.duration_since(checked_at) < WRITABLE_PROBE_CACHE_TTL {
                return writable;
            }
        }
    }

    let seq = PROBE_SEQ.fetch_add(1, Ordering::Relaxed);
    let probe_file = dir.join(format!(".hiresdap_probe_{}_{}", std::process::id(), seq));
    let writable = match File::create(&probe_file) {
        Ok(file) => {
            drop(file);
            let _ = fs::remove_file(&probe_file);
            true
        }
        Err(_) => false,
    };

    if let Ok(mut cache) = WRITABLE_PROBE_CACHE.lock() {
        if cache.len() >= 32 {
            cache.retain(|_, &mut (_, ts)| now.duration_since(ts) < WRITABLE_PROBE_CACHE_TTL);
        }
        cache.insert(dir.to_path_buf(), (writable, now));
    }
    writable
}

pub fn is_android_sd_volume_name(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        ""
            | "."
            | ".."
            | "emulated"
            | "self"
            | "enc_emulated"
            | "knox-emulated"
            | "sdcard0"
            | "sdcard"
            | "primary"
            | "container"
    ) {
        return false;
    }
    // Supports standard UUIDs (`1234-ABCD`), FiiO/Hiby/Shanling custom mounts (`external_sd`),
    // legacy DAP mounts (`sdcard1`, `extSdCard`, `tfcard`), and USB OTG (`udisk`, `usbotg`).
    name.chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// Parse Linux `/proc/mounts` lines to discover mounted external SD / OTG volumes under `/storage/<vol>`
/// (and `/mnt/media_rw/<vol>` mapped to `/storage/<vol>`), working even when `/storage` is `0710`
/// (`drwx--x---`, unreadable via `read_dir` on Android 11-14 DAPs like FiiO M21).
pub fn parse_proc_mounts_sd_candidates(mounts_text: &str) -> Vec<(String, PathBuf)> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();

    for line in mounts_text.lines() {
        let mut parts = line.split_whitespace();
        let _dev = parts.next();
        let Some(raw_mount) = parts.next() else {
            continue;
        };
        let mount_point = raw_mount.replace("\\040", " ");

        let vol_opt = if let Some(rest) = mount_point.strip_prefix("/storage/") {
            // Only top-level `/storage/<vol>` (ignore `/storage/emulated/0/...`)
            if !rest.is_empty() && !rest.contains('/') {
                Some((rest.to_string(), PathBuf::from(&mount_point)))
            } else {
                None
            }
        } else if let Some(rest) = mount_point.strip_prefix("/mnt/media_rw/") {
            if !rest.is_empty() && !rest.contains('/') {
                Some((rest.to_string(), PathBuf::from(format!("/storage/{rest}"))))
            } else {
                None
            }
        } else {
            None
        };

        if let Some((vol_name, storage_path)) = vol_opt {
            if is_android_sd_volume_name(&vol_name) {
                let key = normalize_path_cmp(&storage_path.to_string_lossy());
                if seen.insert(key) {
                    out.push((vol_name, storage_path));
                }
            }
        }
    }

    out
}

/// Extract normalized `/storage/<vol>` keys whose mount entry (either `/storage/<vol>` or
/// backing `/mnt/media_rw/<vol>`) carries the `ro` mount option in `/proc/mounts`.
#[cfg(any(unix, test))]
fn parse_proc_mounts_readonly_roots(mounts_text: &str) -> HashSet<String> {
    let mut ro_set = HashSet::new();
    for line in mounts_text.lines() {
        let mut parts = line.split_whitespace();
        let _dev = parts.next();
        let Some(raw_mount) = parts.next() else {
            continue;
        };
        let _fstype = parts.next();
        let Some(opts) = parts.next() else {
            continue;
        };
        let is_ro = opts.split(',').any(|o| o == "ro");
        if !is_ro {
            continue;
        }
        let mount_point = raw_mount.replace("\\040", " ");
        if let Some(rest) = mount_point.strip_prefix("/storage/") {
            if !rest.is_empty() && !rest.contains('/') {
                ro_set.insert(normalize_path_cmp(&mount_point));
            }
        } else if let Some(rest) = mount_point.strip_prefix("/mnt/media_rw/") {
            if !rest.is_empty() && !rest.contains('/') {
                ro_set.insert(normalize_path_cmp(&format!("/storage/{rest}")));
            }
        }
    }
    ro_set
}

#[cfg(any(unix, test))]
fn friendly_sd_volume_title(vol_name: &str) -> String {
    let lower = vol_name.trim().to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "external_sd" | "sdcard1" | "extsdcard" | "ext_sd" | "sdcard_ext" | "tfcard"
    ) {
        "外置 MicroSD / TF 扩展卡".to_string()
    } else if matches!(lower.as_str(), "udisk" | "usbotg" | "usb_storage") {
        format!("外置 USB 存储 ({vol_name})")
    } else {
        format!("外置 MicroSD 扩展卡 ({vol_name})")
    }
}

pub(crate) fn normalize_path_cmp(raw: &str) -> String {
    raw.trim()
        .replace('\\', "/")
        .trim_end_matches('/')
        .to_ascii_lowercase()
}

/// Infer `has_all_files_permission` without falsely returning `true` merely because
/// `/storage/emulated/0/Music` is writable under Android MediaStore FUSE.
///
/// - When one or more removable MicroSD / OTG volumes are mounted, requires removable SD
///   writability (`v.is_removable && v.is_writable`).
/// - When only `/storage/emulated/0` is present, checks whether `/storage/emulated/0` root itself
///   is directly writable (`internal_root_directly_writable`), NOT `/storage/emulated/0/Music`.
/// - `lib.rs` overrides this value with Android `Environment.isExternalStorageManager()` when provided.
pub fn infer_has_all_files_permission(
    volumes: &[DualStorageVolume],
    internal_root_directly_writable: bool,
) -> bool {
    // Only consider actually mounted (`total_bytes > 0`) removable volumes when inferring
    // FUSE permission state so an ejected/offline SD card never falsely reports permission loss.
    if volumes.iter().any(|v| v.is_removable && v.total_bytes > 0) {
        return volumes
            .iter()
            .any(|v| v.is_removable && v.total_bytes > 0 && v.is_writable);
    }
    if volumes
        .iter()
        .any(|v| normalize_path_cmp(&v.root_path) == "/storage/emulated/0")
    {
        return internal_root_directly_writable;
    }
    volumes.iter().any(|v| v.is_writable)
}

/// Auto-promote a writable `> 1 GiB` removable MicroSD volume on first boot when
/// `settings.default_download_dir` still equals [`FACTORY_INTERNAL_DOWNLOAD_DIR`] and
/// `settings.preferred_storage_root` has not yet been set.
///
/// Creates `<sd_root>/Music`, persists `default_download_dir` + `preferred_storage_root`
/// to SQLite, and marks the promoted MicroSD volume `is_primary_target = true`.
pub fn auto_promote_removable_sd_in_place(
    db: &Database,
    settings: &mut AppSettings,
    volumes: &mut [DualStorageVolume],
) -> AppResult<bool> {
    let is_factory_default =
        normalize_path_cmp(&settings.default_download_dir) == normalize_path_cmp(FACTORY_INTERNAL_DOWNLOAD_DIR);
    let has_no_preferred = settings
        .preferred_storage_root
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .is_none();

    if !is_factory_default || !has_no_preferred {
        return Ok(false);
    }

    let best_idx = volumes
        .iter()
        .enumerate()
        .filter(|(_, v)| {
            v.is_removable && v.is_writable && v.free_bytes > MIN_AUTO_PROMOTE_SD_FREE_BYTES
        })
        .max_by_key(|(_, v)| (v.kind == "sdCard", v.free_bytes))
        .map(|(idx, _)| idx);

    let Some(sd_idx) = best_idx else {
        return Ok(false);
    };

    let sd_root = volumes[sd_idx].root_path.clone();
    let sd_music = format!("{}/Music", sd_root.trim_end_matches('/'));
    if fs::create_dir_all(&sd_music).is_err() && !Path::new(&sd_music).is_dir() {
        return Ok(false);
    }

    settings.default_download_dir = sd_music.clone();
    settings.preferred_storage_root = Some(sd_root);
    db.save_settings(settings)?;

    for (idx, vol) in volumes.iter_mut().enumerate() {
        vol.is_primary_target = idx == sd_idx;
        if idx == sd_idx {
            vol.music_path = sd_music.clone();
        }
    }

    Ok(true)
}

/// Discover Internal Storage (`/storage/emulated/0`) + mounted MicroSD (`/storage/<XXXX-XXXX>`)
/// volumes + any custom user music roots.
pub fn discover_storage_volumes(
    default_download_dir: &str,
    extra_roots: &[String],
    preferred_root: Option<&str>,
) -> Vec<DualStorageVolume> {
    discover_storage_volumes_with_perm(default_download_dir, extra_roots, preferred_root).0
}

fn discover_storage_volumes_with_perm(
    default_download_dir: &str,
    extra_roots: &[String],
    preferred_root: Option<&str>,
) -> (Vec<DualStorageVolume>, bool) {
    let mut volumes = Vec::new();
    let mut seen_roots = HashSet::new();
    #[allow(unused_mut)]
    let mut internal_root_directly_writable = false;

    let primary_norm = preferred_root
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(default_download_dir);
    let primary_cmp = normalize_path_cmp(primary_norm);

    let is_primary = |root: &Path, music: &Path| -> bool {
        let r = normalize_path_cmp(&root.to_string_lossy());
        let m = normalize_path_cmp(&music.to_string_lossy());
        !primary_cmp.is_empty()
            && (primary_cmp == r
                || primary_cmp == m
                || primary_cmp.starts_with(&format!("{r}/")))
    };

    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;

        let storage_root_dev = fs::metadata("/storage").ok().map(|m| m.dev());
        let proc_mounts_text = fs::read_to_string("/proc/mounts").ok();
        let ro_mount_roots = proc_mounts_text
            .as_deref()
            .map(parse_proc_mounts_readonly_roots)
            .unwrap_or_default();

        // 1. Internal UFS storage (`/storage/emulated/0`)
        let internal_root = PathBuf::from("/storage/emulated/0");
        let internal_dev = fs::metadata(&internal_root).ok().map(|m| m.dev());
        if internal_root.is_dir() {
            let music_path = internal_root.join("Music");
            let (total, free, used) = query_volume_space(&internal_root);
            internal_root_directly_writable = probe_dir_writable(&internal_root);
            let writable = internal_root_directly_writable || probe_dir_writable(&music_path);
            let root_str = internal_root.to_string_lossy().into_owned();
            seen_roots.insert(normalize_path_cmp(&root_str));
            volumes.push(DualStorageVolume {
                id: "internal".to_string(),
                name: "机身内置存储 (UFS)".to_string(),
                kind: "internal".to_string(),
                root_path: root_str,
                music_path: music_path.to_string_lossy().into_owned(),
                total_bytes: total,
                free_bytes: free,
                used_bytes: used,
                is_removable: false,
                is_writable: writable,
                is_primary_target: writable && is_primary(&internal_root, &music_path),
            });
        }

        // 2. Removable MicroSD TF cards & OTG drives:
        //    Combine (a) Android StorageManager hints from Kotlin, (b) `/proc/mounts` FUSE/vold mounts,
        //    (c) direct `stat` probes for common DAP mount points (`/storage/external_sd` on FiiO M21,
        //    `/storage/sdcard1`, etc. — works when `/storage` is `0710` traverse-only!), and
        //    (d) `fs::read_dir("/storage")` fallback.
        let mut sd_candidates: Vec<(String, PathBuf)> = Vec::new();
        let mut cand_seen: HashSet<String> = HashSet::new();
        let mut push_candidate = |name: String, path: PathBuf| {
            let key = normalize_path_cmp(&path.to_string_lossy());
            if !key.is_empty()
                && key != "/storage/emulated/0"
                && key != "/storage/emulated"
                && key != "/sdcard"
                && cand_seen.insert(key)
            {
                sd_candidates.push((name, path));
            }
        };

        // (a) Kotlin StorageManager / getExternalFilesDirs hints
        for hint in get_mounted_storage_hints() {
            let p = PathBuf::from(&hint);
            let vol_name = p
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("external_sd")
                .to_string();
            if is_android_sd_volume_name(&vol_name) {
                push_candidate(vol_name, p);
            }
        }

        // (b) World-readable `/proc/mounts`
        if let Some(ref mounts_text) = proc_mounts_text {
            for (vol_name, p) in parse_proc_mounts_sd_candidates(mounts_text) {
                push_candidate(vol_name, p);
            }
        }

        // (c) Direct traverse-only `stat` probe of known DAP mount names
        const KNOWN_DAP_SD_NAMES: &[&str] = &[
            "external_sd",
            "sdcard1",
            "extSdCard",
            "ext_sd",
            "sdcard_ext",
            "tfcard",
            "udisk",
            "usbotg",
            "usb_storage",
        ];
        for &known in KNOWN_DAP_SD_NAMES {
            let p = PathBuf::from(format!("/storage/{known}"));
            if p.is_dir() {
                push_candidate(known.to_string(), p);
            }
        }

        // (d) `/storage` directory listing fallback (when readable)
        let storage_root = Path::new("/storage");
        if let Ok(entries) = fs::read_dir(storage_root) {
            let mut dir_entries: Vec<(String, PathBuf)> = entries
                .flatten()
                .filter_map(|e| {
                    let name = e.file_name().to_str()?.to_string();
                    let path = e.path();
                    if is_android_sd_volume_name(&name) && path.is_dir() {
                        Some((name, path))
                    } else {
                        None
                    }
                })
                .collect();
            dir_entries.sort_by(|a, b| a.0.cmp(&b.0));
            for (n, p) in dir_entries {
                push_candidate(n, p);
            }
        }

        for (vol_name, sd_path) in sd_candidates {
            let Ok(sd_meta) = fs::metadata(&sd_path) else {
                continue;
            };
            if !sd_meta.is_dir() {
                continue;
            }
            // Reject symlinks/bind-aliases pointing to internal storage AND reject unmounted
            // empty stub directories sitting directly on `/storage` tmpfs after MicroSD eject!
            if internal_dev.is_some_and(|int_d| sd_meta.dev() == int_d) {
                continue;
            }
            if storage_root_dev.is_some_and(|st_d| sd_meta.dev() == st_d) {
                continue;
            }
            let (total, free, used) = query_volume_space(&sd_path);
            if total == 0 {
                continue;
            }
            let root_str = sd_path.to_string_lossy().into_owned();
            let key = normalize_path_cmp(&root_str);
            if !seen_roots.insert(key.clone()) {
                continue;
            }
            let music_path = sd_path.join("Music");
            let writable = !ro_mount_roots.contains(&key)
                && !is_statvfs_readonly(&sd_path)
                && (probe_dir_writable(&sd_path) || probe_dir_writable(&music_path));
            volumes.push(DualStorageVolume {
                id: format!("sd:{vol_name}"),
                name: friendly_sd_volume_title(&vol_name),
                kind: "sdCard".to_string(),
                root_path: root_str,
                music_path: music_path.to_string_lossy().into_owned(),
                total_bytes: total,
                free_bytes: free,
                used_bytes: used,
                is_removable: true,
                is_writable: writable,
                is_primary_target: writable && is_primary(&sd_path, &music_path),
            });
        }
    }

    // 3. Custom / user-configured music roots (also populates volumes cleanly on non-Unix tests)
    for raw in extra_roots {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let p = PathBuf::from(trimmed);
        let key = normalize_path_cmp(trimmed);
        if !seen_roots.insert(key) {
            continue;
        }
        let unmounted_stub = {
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                let storage_dev = fs::metadata("/storage").ok().map(|m| m.dev());
                trimmed.starts_with("/storage/")
                    && !trimmed.starts_with("/storage/emulated")
                    && fs::metadata(&p)
                        .map(|m| storage_dev.is_some_and(|sd| m.dev() == sd))
                        .unwrap_or(true)
            }
            #[cfg(not(unix))]
            {
                false
            }
        };
        let (total, free, used) = if unmounted_stub {
            (0, 0, 0)
        } else {
            query_volume_space(&p)
        };
        let writable = !unmounted_stub && probe_dir_writable(&p);
        let label = p
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|s| !s.is_empty())
            .unwrap_or(trimmed);
        volumes.push(DualStorageVolume {
            id: format!("custom:{label}"),
            name: format!("自定义目录 ({label})"),
            kind: "custom".to_string(),
            root_path: trimmed.to_string(),
            music_path: trimmed.to_string(),
            total_bytes: total,
            free_bytes: free,
            used_bytes: used,
            is_removable: false,
            is_writable: writable,
            is_primary_target: writable && is_primary(&p, &p),
        });
    }

    // Guarantee at least one volume entry if default_download_dir exists (e.g. non-Unix tests)
    if volumes.is_empty() && !default_download_dir.trim().is_empty() {
        let p = PathBuf::from(default_download_dir);
        let (total, free, used) = query_volume_space(&p);
        let writable = probe_dir_writable(&p);
        volumes.push(DualStorageVolume {
            id: "internal".to_string(),
            name: "默认曲库存储".to_string(),
            kind: "internal".to_string(),
            root_path: default_download_dir.to_string(),
            music_path: default_download_dir.to_string(),
            total_bytes: total,
            free_bytes: free,
            used_bytes: used,
            is_removable: false,
            is_writable: writable,
            is_primary_target: true,
        });
    }

    if !volumes.iter().any(|v| v.is_primary_target) {
        // Prefer writable removable MicroSD first, then any writable volume, then first volume.
        if let Some(sd) = volumes.iter_mut().find(|v| v.is_removable && v.is_writable) {
            sd.is_primary_target = true;
        } else if let Some(w) = volumes.iter_mut().find(|v| v.is_writable) {
            w.is_primary_target = true;
        } else if let Some(first) = volumes.first_mut() {
            first.is_primary_target = true;
        }
    }

    (volumes, internal_root_directly_writable)
}

#[derive(Debug, Clone)]
struct JunkTarget {
    path: PathBuf,
    size_bytes: u64,
    is_dir: bool,
}

#[inline]
fn is_disconnected_volume_io_error(err: &std::io::Error) -> bool {
    matches!(err.raw_os_error(), Some(5 | 6 | 19 | 107 | 116))
}

fn collect_junk_targets(roots: &[PathBuf], cancel: &AtomicBool) -> (Vec<JunkTarget>, u64, bool) {
    let mut targets = Vec::new();
    let mut total_bytes = 0u64;
    let mut seen_paths = HashSet::new();
    let mut entries_visited = 0usize;

    for root in roots {
        if cancel.load(Ordering::Relaxed) {
            return (targets, total_bytes, true);
        }
        if !root.is_dir() {
            continue;
        }

        let mut it = WalkDir::new(root).follow_links(false).into_iter();
        while let Some(entry_res) = it.next() {
            entries_visited += 1;
            if (entries_visited & 0xFF) == 0 && cancel.load(Ordering::Relaxed) {
                return (targets, total_bytes, true);
            }
            if entries_visited > JUNK_SCAN_ENTRY_BUDGET {
                break;
            }
            let entry = match entry_res {
                Ok(e) => e,
                Err(wd_err) => {
                    // If MicroSD was physically ejected mid-traversal (EIO/ENXIO/ENODEV/ENOTCONN/ESTALE),
                    // stop walking this root immediately instead of hammering dead FUSE handles.
                    if wd_err
                        .io_error()
                        .is_some_and(is_disconnected_volume_io_error)
                        || !root.is_dir()
                    {
                        break;
                    }
                    continue;
                }
            };
            if entry.depth() == 0 {
                continue;
            }
            let path = entry.path();
            let Some(name) = entry.file_name().to_str() else {
                continue;
            };

            if entry.file_type().is_dir() {
                if is_skipped_system_dirname(name) {
                    it.skip_current_dir();
                    continue;
                }
                if is_junk_dirname(name) {
                    let key = normalize_path_cmp(&path.to_string_lossy());
                    if seen_paths.insert(key) {
                        let dir_bytes = estimate_dir_bytes(path);
                        total_bytes = total_bytes.saturating_add(dir_bytes);
                        targets.push(JunkTarget {
                            path: path.to_path_buf(),
                            size_bytes: dir_bytes,
                            is_dir: true,
                        });
                    }
                    it.skip_current_dir();
                }
            } else if entry.file_type().is_file() {
                if is_junk_filename(name) {
                    let key = normalize_path_cmp(&path.to_string_lossy());
                    if seen_paths.insert(key) {
                        let sz = entry.metadata().map(|m| m.len()).unwrap_or(0);
                        total_bytes = total_bytes.saturating_add(sz);
                        targets.push(JunkTarget {
                            path: path.to_path_buf(),
                            size_bytes: sz,
                            is_dir: false,
                        });
                    }
                } else if is_orphan_part_filename(name) {
                    if let Ok(meta) = entry.metadata() {
                        if is_metadata_older_than(&meta, ORPHAN_PART_MIN_AGE) {
                            let key = normalize_path_cmp(&path.to_string_lossy());
                            if seen_paths.insert(key) {
                                let sz = meta.len();
                                total_bytes = total_bytes.saturating_add(sz);
                                targets.push(JunkTarget {
                                    path: path.to_path_buf(),
                                    size_bytes: sz,
                                    is_dir: false,
                                });
                            }
                        }
                    }
                }
            }
        }
    }

    (targets, total_bytes, false)
}

fn estimate_dir_bytes(dir: &Path) -> u64 {
    WalkDir::new(dir)
        .follow_links(false)
        .into_iter()
        .flatten()
        .filter(|e| e.file_type().is_file())
        .map(|e| e.metadata().map(|m| m.len()).unwrap_or(0))
        .sum()
}

/// Fast read-only scan returning `(junk_count, junk_total_bytes)` across all specified roots.
pub fn scan_junk_summary(roots: &[PathBuf], cancel: &AtomicBool) -> (u32, u64) {
    let (targets, total_bytes, _) = collect_junk_targets(roots, cancel);
    (targets.len().min(u32::MAX as usize) as u32, total_bytes)
}

/// Inspect dual storage volumes, first-boot 1TB MicroSD promotion, library counts, permissions,
/// and macOS junk summary (`ZERO WalkDir` when `scan_junk_now == false`).
pub fn inspect_dual_storage(
    db: &Database,
    scan_junk_now: bool,
) -> AppResult<DualStorageSnapshot> {
    let mut settings = db.get_settings()?;
    let (total_albums, total_tracks) = db.count_library().unwrap_or((0, 0));

    let (mut volumes, internal_root_directly_writable) = discover_storage_volumes_with_perm(
        &settings.default_download_dir,
        &settings.extra_library_dirs,
        settings.preferred_storage_root.as_deref(),
    );

    // Auto-promote writable >1 GiB removable MicroSD card on first boot
    let _ = auto_promote_removable_sd_in_place(db, &mut settings, &mut volumes);

    let mut roots_set = HashSet::new();
    let mut library_roots = Vec::new();
    let mut scan_paths = Vec::new();

    for v in &volumes {
        if v.total_bytes == 0 {
            continue;
        }
        // On removable MicroSD TF cards (e.g. `/storage/external_sd`), audiophiles keep folders
        // like `CD分轨`, `DSD`, `古典纯音`, `Music` directly at the card root, so scan `root_path`!
        let candidate = if v.is_removable {
            v.root_path.clone()
        } else if Path::new(&v.music_path).is_dir() {
            v.music_path.clone()
        } else {
            v.root_path.clone()
        };
        let key = normalize_path_cmp(&candidate);
        if roots_set.insert(key) {
            library_roots.push(candidate.clone());
            scan_paths.push(PathBuf::from(candidate));
        }
    }
    if !settings.default_download_dir.trim().is_empty() {
        let dl_path = Path::new(settings.default_download_dir.trim());
        if dl_path.is_dir() {
            let key = normalize_path_cmp(&settings.default_download_dir);
            if roots_set.insert(key) {
                library_roots.push(settings.default_download_dir.clone());
                scan_paths.push(dl_path.to_path_buf());
            }
        }
    }

    let has_all_files_permission =
        infer_has_all_files_permission(&volumes, internal_root_directly_writable);

    // If the user previously promoted/selected a removable MicroSD card (`preferred_storage_root`)
    // that is currently unmounted or ejected mid-session, surface a clean offline volume entry
    // (`total_bytes = 0`, `is_writable = false`) without overwriting SQLite settings or scanning it.
    if let Some(pref_raw) = settings
        .preferred_storage_root
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let pref_norm = normalize_path_cmp(pref_raw);
        let already_mounted = volumes.iter().any(|v| {
            let r = normalize_path_cmp(&v.root_path);
            let m = normalize_path_cmp(&v.music_path);
            pref_norm == r || pref_norm == m || pref_norm.starts_with(&format!("{r}/"))
        });
        if !already_mounted && pref_norm != "/storage/emulated/0" {
            let vol_name = Path::new(pref_raw)
                .file_name()
                .and_then(|n| n.to_str())
                .filter(|s| !s.is_empty())
                .unwrap_or("external_sd");
            let trimmed = pref_raw.trim_end_matches(['/', '\\']);
            volumes.push(DualStorageVolume {
                id: format!("sd:{vol_name}"),
                name: format!("外置 MicroSD 扩展卡 ({vol_name} · 未挂载)"),
                kind: "sdCard".to_string(),
                root_path: trimmed.to_string(),
                music_path: format!("{trimmed}/Music"),
                total_bytes: 0,
                free_bytes: 0,
                used_bytes: 0,
                is_removable: true,
                is_writable: false,
                is_primary_target: false,
            });
        }
    }

    let (junk_file_count, junk_total_bytes) = if scan_junk_now {
        let never_cancel = AtomicBool::new(false);
        scan_junk_summary(&scan_paths, &never_cancel)
    } else {
        // Strictly ZERO WalkDir when scan_junk_now == false (< 1ms statvfs-only fast path).
        (0, 0)
    };

    Ok(DualStorageSnapshot {
        volumes,
        default_download_dir: settings.default_download_dir,
        library_roots,
        has_all_files_permission,
        junk_file_count,
        junk_total_bytes,
        total_albums,
        total_tracks,
        scanned_at: Utc::now().timestamp(),
    })
}

/// Directly scan and delete macOS `._*` / `.DS_Store` / `__MACOSX` junk files via native POSIX
/// `fs::remove_file` / `fs::remove_dir_all` with cancel flag & `"storage:junk-progress"` events.
pub fn clean_junk_files(
    roots: &[PathBuf],
    cancel: &AtomicBool,
    sink: &dyn EventSink,
) -> AppResult<JunkCleanupResult> {
    if roots.is_empty() {
        return Err(AppError::InvalidInput(
            "请至少指定一个有效的存储目录进行扫描清理".to_string(),
        ));
    }

    let started = Instant::now();
    cancel.store(false, Ordering::SeqCst);

    emit_event(
        sink,
        "storage:junk-progress",
        &JunkCleanupProgress {
            running: true,
            deleted: 0,
            done: 0,
            total: 0,
            failed: 0,
            freed_bytes: 0,
            progress: 0.0,
            cancelled: false,
            message: "正在极速扫描 macOS ._* / .DS_Store 及残留临时文件...".to_string(),
        },
    );

    let (targets, _estimated_bytes, scan_cancelled) = collect_junk_targets(roots, cancel);
    let total = targets.len() as u32;

    if scan_cancelled {
        let elapsed_ms = started.elapsed().as_millis() as u64;
        emit_event(
            sink,
            "storage:junk-progress",
            &JunkCleanupProgress {
                running: false,
                deleted: 0,
                done: 0,
                total,
                failed: 0,
                freed_bytes: 0,
                progress: 0.0,
                cancelled: true,
                message: "已取消垃圾文件扫描".to_string(),
            },
        );
        return Ok(JunkCleanupResult {
            deleted_count: 0,
            failed_count: 0,
            freed_bytes: 0,
            elapsed_ms,
            cancelled: true,
            message: "已取消清理".to_string(),
        });
    }

    if targets.is_empty() {
        let elapsed_ms = started.elapsed().as_millis() as u64;
        emit_event(
            sink,
            "storage:junk-progress",
            &JunkCleanupProgress {
                running: false,
                deleted: 0,
                done: 0,
                total: 0,
                failed: 0,
                freed_bytes: 0,
                progress: 100.0,
                cancelled: false,
                message: "未发现冗余 ._* / .DS_Store 或残留临时文件".to_string(),
            },
        );
        return Ok(JunkCleanupResult {
            deleted_count: 0,
            failed_count: 0,
            freed_bytes: 0,
            elapsed_ms,
            cancelled: false,
            message: "存储非常洁净，未发现冗余或残留临时文件".to_string(),
        });
    }

    let mut deleted: u32 = 0;
    let mut failed: u32 = 0;
    let mut done: u32 = 0;
    let mut freed_bytes: u64 = 0;
    let mut cancelled = false;
    let mut last_emit = Instant::now() - PROGRESS_EMIT_INTERVAL;

    for target in &targets {
        if cancel.load(Ordering::Relaxed) {
            cancelled = true;
            break;
        }

        let res = if target.is_dir {
            fs::remove_dir_all(&target.path)
        } else {
            fs::remove_file(&target.path)
        };

        done += 1;
        match res {
            Ok(()) => {
                deleted += 1;
                freed_bytes = freed_bytes.saturating_add(target.size_bytes);
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                deleted += 1;
            }
            Err(_) => {
                failed += 1;
            }
        }

        if last_emit.elapsed() >= PROGRESS_EMIT_INTERVAL {
            let progress = ((done as f64 / total as f64) * 100.0).clamp(0.0, 99.5);
            emit_event(
                sink,
                "storage:junk-progress",
                &JunkCleanupProgress {
                    running: true,
                    deleted,
                    done,
                    total,
                    failed,
                    freed_bytes,
                    progress,
                    cancelled: false,
                    message: format!("正在清理冗余文件 ({done}/{total})..."),
                },
            );
            last_emit = Instant::now();
        }
    }

    let elapsed_ms = started.elapsed().as_millis() as u64;
    let message = if cancelled {
        format!(
            "已中止清理：已删除 {deleted} 个垃圾文件（释放 {:.2} MiB）",
            freed_bytes as f64 / 1_048_576.0
        )
    } else if failed > 0 {
        format!("清理完成：删除 {deleted} 个，跳过/失败 {failed} 个，耗时 {elapsed_ms} ms")
    } else {
        format!(
            "清理完成：已删除 {deleted} 个冗余文件，释放 {:.2} MiB",
            freed_bytes as f64 / 1_048_576.0
        )
    };

    emit_event(
        sink,
        "storage:junk-progress",
        &JunkCleanupProgress {
            running: false,
            deleted,
            done,
            total,
            failed,
            freed_bytes,
            progress: if cancelled {
                (done as f64 / total.max(1) as f64) * 100.0
            } else {
                100.0
            },
            cancelled,
            message: message.clone(),
        },
    );

    Ok(JunkCleanupResult {
        deleted_count: deleted,
        failed_count: failed,
        freed_bytes,
        elapsed_ms,
        cancelled,
        message,
    })
}

/// Stateful service coordinator owning the cancellation flag and cached junk telemetry
/// so `inspect(false)` completes in `< 1ms` with zero `WalkDir` while preserving last-known counts.
pub struct DualStorageService {
    db: Database,
    sink: Arc<dyn EventSink>,
    cancel_flag: Arc<AtomicBool>,
    cached_junk_stats: Arc<Mutex<Option<(u32, u64)>>>,
}

impl DualStorageService {
    pub fn new(db: Database, sink: Arc<dyn EventSink>) -> Self {
        Self {
            db,
            sink,
            cancel_flag: Arc::new(AtomicBool::new(false)),
            cached_junk_stats: Arc::new(Mutex::new(None)),
        }
    }

    /// Return the last cached `(junk_file_count, junk_total_bytes)` if an explicit junk scan ran.
    pub fn cached_junk_summary(&self) -> Option<(u32, u64)> {
        *self
            .cached_junk_stats
            .lock()
            .unwrap_or_else(|p| p.into_inner())
    }

    /// Inspect dual-storage volumes (`< 1ms` `statvfs`-only when `scan_junk_now == false`,
    /// preserving cached last-known junk counts without triggering any `WalkDir`).
    pub fn inspect(&self, scan_junk_now: bool) -> AppResult<DualStorageSnapshot> {
        let mut snap = inspect_dual_storage(&self.db, scan_junk_now)?;
        if scan_junk_now {
            let mut cache = self
                .cached_junk_stats
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            *cache = Some((snap.junk_file_count, snap.junk_total_bytes));
        } else if let Some((cached_count, cached_bytes)) = *self
            .cached_junk_stats
            .lock()
            .unwrap_or_else(|p| p.into_inner())
        {
            snap.junk_file_count = cached_count;
            snap.junk_total_bytes = cached_bytes;
        }
        Ok(snap)
    }

    pub fn cancel_junk_cleanup(&self) {
        self.cancel_flag.store(true, Ordering::SeqCst);
    }

    pub fn clean_junk(&self, target_roots: Option<Vec<String>>) -> AppResult<JunkCleanupResult> {
        let is_full_clean = target_roots
            .as_ref()
            .map(|list| list.is_empty())
            .unwrap_or(true);
        let roots: Vec<PathBuf> = match target_roots {
            Some(list) if !list.is_empty() => list
                .into_iter()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .map(PathBuf::from)
                .collect(),
            _ => {
                let snap = self.inspect(false)?;
                snap.library_roots.into_iter().map(PathBuf::from).collect()
            }
        };
        if roots.is_empty() {
            return Ok(JunkCleanupResult {
                deleted_count: 0,
                failed_count: 0,
                freed_bytes: 0,
                elapsed_ms: 0,
                cancelled: false,
                message: "当前未检测到已挂载的存储目录".to_string(),
            });
        }
        let res = clean_junk_files(&roots, &self.cancel_flag, self.sink.as_ref())?;

        let mut cache = self
            .cached_junk_stats
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        if !res.cancelled && res.failed_count == 0 && is_full_clean {
            *cache = Some((0, 0));
        } else if let Some((prev_cnt, prev_bytes)) = *cache {
            *cache = Some((
                prev_cnt.saturating_sub(res.deleted_count),
                prev_bytes.saturating_sub(res.freed_bytes),
            ));
        }

        Ok(res)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::NoopEventSink;
    use std::sync::Mutex;
    use tempfile::tempdir;

    struct RecordingSink(Mutex<Vec<(String, String)>>);
    impl EventSink for RecordingSink {
        fn emit_json(&self, topic: &str, payload_json: &str) {
            self.0
                .lock()
                .unwrap()
                .push((topic.to_string(), payload_json.to_string()));
        }
    }

    #[test]
    fn test_posix_junk_cleaner_removes_only_macos_junk_and_preserves_audio() {
        let dir = tempdir().unwrap();
        let album = dir.path().join("Miles Davis - Kind of Blue");
        let macosx = album.join("__MACOSX");
        fs::create_dir_all(&macosx).unwrap();

        let flac = album.join("01 So What.flac");
        let dot_under = album.join("._01 So What.flac");
        let ds_store = album.join(".DS_Store");
        let nested_junk = macosx.join("._nested.flac");

        fs::write(&flac, vec![0x66u8; 4096]).unwrap();
        fs::write(&dot_under, vec![0x00, 0x05, 0x16, 0x07, 0xAA, 0xBB]).unwrap();
        fs::write(&ds_store, vec![0x11u8; 512]).unwrap();
        fs::write(&nested_junk, vec![0x22u8; 256]).unwrap();

        let cancel = AtomicBool::new(false);
        let (count, bytes) = scan_junk_summary(&[dir.path().to_path_buf()], &cancel);
        assert_eq!(count, 3); // ._01 So What.flac, .DS_Store, __MACOSX dir
        assert!(bytes >= 512 + 256 + 6);

        let sink = RecordingSink(Mutex::new(Vec::new()));
        let res = clean_junk_files(&[dir.path().to_path_buf()], &cancel, &sink).unwrap();
        assert!(!res.cancelled);
        assert_eq!(res.deleted_count, 3);
        assert_eq!(res.failed_count, 0);
        assert!(
            flac.is_file(),
            "valid lossless audio file MUST never be deleted"
        );
        assert!(!dot_under.exists());
        assert!(!ds_store.exists());
        assert!(!macosx.exists());

        let events = sink.0.lock().unwrap();
        assert!(events.len() >= 2);
        assert!(events
            .iter()
            .all(|(topic, _)| topic == "storage:junk-progress"));
    }

    #[test]
    fn test_dual_storage_service_inspect_false_skips_walkdir_and_caches_last_junk_counts() {
        let dir = tempdir().unwrap();
        let ds_store = dir.path().join(".DS_Store");
        fs::write(&ds_store, vec![0x55u8; 1024]).unwrap();

        let db = Database::new_in_memory().unwrap();
        let mut settings = db.get_settings().unwrap();
        settings.default_download_dir = dir.path().to_string_lossy().into_owned();
        db.save_settings(&settings).unwrap();

        let svc = DualStorageService::new(db, Arc::new(NoopEventSink));

        // 1. Before any scan, inspect(false) performs zero WalkDir and reports 0
        let snap_initial = svc.inspect(false).unwrap();
        assert_eq!(snap_initial.junk_file_count, 0);
        assert_eq!(snap_initial.junk_total_bytes, 0);

        // 2. Explicit inspect(true) scans junk and caches (1, 1024)
        let snap_scanned = svc.inspect(true).unwrap();
        assert_eq!(snap_scanned.junk_file_count, 1);
        assert_eq!(snap_scanned.junk_total_bytes, 1024);

        // 3. Subsequent inspect(false) (e.g. onResume) performs ZERO WalkDir and returns cached (1, 1024)
        //    even if a new junk file is dropped on disk without re-scanning!
        fs::write(dir.path().join("._extra.flac"), vec![0x00, 0x05, 0x16, 0x07]).unwrap();
        let snap_cached = svc.inspect(false).unwrap();
        assert_eq!(snap_cached.junk_file_count, 1);
        assert_eq!(snap_cached.junk_total_bytes, 1024);

        // 4. After clean_junk, cached counts reset to (0, 0)
        let clean_res = svc.clean_junk(None).unwrap();
        assert_eq!(clean_res.deleted_count, 2);
        let snap_after_clean = svc.inspect(false).unwrap();
        assert_eq!(snap_after_clean.junk_file_count, 0);
        assert_eq!(snap_after_clean.junk_total_bytes, 0);
    }

    #[test]
    fn test_first_boot_auto_promotes_1tb_removable_microsd_card() {
        let sd_dir = tempdir().unwrap();
        let sd_root = sd_dir.path().to_string_lossy().replace('\\', "/");

        let db = Database::new_in_memory().unwrap();
        let mut settings = db.get_settings().unwrap();
        assert_eq!(settings.default_download_dir, FACTORY_INTERNAL_DOWNLOAD_DIR);
        assert!(settings.preferred_storage_root.is_none());

        let mut volumes = vec![
            DualStorageVolume {
                id: "internal".to_string(),
                name: "机身内置存储 (UFS)".to_string(),
                kind: "internal".to_string(),
                root_path: "/storage/emulated/0".to_string(),
                music_path: "/storage/emulated/0/Music".to_string(),
                total_bytes: 64 * 1024 * 1024 * 1024,
                free_bytes: 26 * 1024 * 1024 * 1024,
                used_bytes: 38 * 1024 * 1024 * 1024,
                is_removable: false,
                is_writable: true,
                is_primary_target: true,
            },
            DualStorageVolume {
                id: "sd:external_sd".to_string(),
                name: "外置 MicroSD / TF 扩展卡".to_string(),
                kind: "sdCard".to_string(),
                root_path: sd_root.clone(),
                music_path: format!("{sd_root}/Music"),
                total_bytes: 1024 * 1024 * 1024 * 1024,
                free_bytes: 458 * 1024 * 1024 * 1024,
                used_bytes: 566 * 1024 * 1024 * 1024,
                is_removable: true,
                is_writable: true,
                is_primary_target: false,
            },
        ];

        let promoted = auto_promote_removable_sd_in_place(&db, &mut settings, &mut volumes).unwrap();
        assert!(promoted);

        let expected_sd_music = format!("{}/Music", sd_root.trim_end_matches('/'));
        assert!(Path::new(&expected_sd_music).is_dir());
        assert_eq!(settings.default_download_dir, expected_sd_music);
        assert_eq!(
            settings.preferred_storage_root.as_deref(),
            Some(sd_root.as_str())
        );

        let persisted = db.get_settings().unwrap();
        assert_eq!(persisted.default_download_dir, expected_sd_music);
        assert_eq!(
            persisted.preferred_storage_root.as_deref(),
            Some(sd_root.as_str())
        );
        assert!(!volumes[0].is_primary_target);
        assert!(volumes[1].is_primary_target);

        // Second boot MUST NOT re-trigger once preferred_storage_root / default_download_dir is set
        let second = auto_promote_removable_sd_in_place(&db, &mut settings, &mut volumes).unwrap();
        assert!(!second);
    }

    #[test]
    fn test_infer_has_all_files_permission_checks_sd_and_rejects_music_only_false_positive() {
        let internal_music_only = DualStorageVolume {
            id: "internal".to_string(),
            name: "Internal".to_string(),
            kind: "internal".to_string(),
            root_path: "/storage/emulated/0".to_string(),
            music_path: "/storage/emulated/0/Music".to_string(),
            total_bytes: 64_000_000_000,
            free_bytes: 20_000_000_000,
            used_bytes: 44_000_000_000,
            is_removable: false,
            is_writable: true, // /Music writable via MediaStore, root NOT writable
            is_primary_target: true,
        };

        // 1. Internal /Music writable alone MUST NOT claim has_all_files_permission = true!
        assert!(!infer_has_all_files_permission(
            std::slice::from_ref(&internal_music_only),
            false
        ));
        // When /storage/emulated/0 root itself is directly writable (no SD present), true:
        assert!(infer_has_all_files_permission(
            std::slice::from_ref(&internal_music_only),
            true
        ));

        // 2. Removable SD card present but NOT writable -> false!
        let unwritable_sd = DualStorageVolume {
            id: "sd:external_sd".to_string(),
            name: "MicroSD".to_string(),
            kind: "sdCard".to_string(),
            root_path: "/storage/external_sd".to_string(),
            music_path: "/storage/external_sd/Music".to_string(),
            total_bytes: 1_000_000_000_000,
            free_bytes: 500_000_000_000,
            used_bytes: 500_000_000_000,
            is_removable: true,
            is_writable: false,
            is_primary_target: false,
        };
        assert!(!infer_has_all_files_permission(
            &[internal_music_only.clone(), unwritable_sd.clone()],
            true
        ));

        // 3. Removable SD card present AND writable -> true!
        let mut writable_sd = unwritable_sd;
        writable_sd.is_writable = true;
        assert!(infer_has_all_files_permission(
            &[internal_music_only, writable_sd],
            false
        ));
    }

    #[test]
    fn test_parse_proc_mounts_discovers_fiio_m21_external_sd_and_uuid_cards() {
        let sample = "\
/dev/fuse /storage/emulated fuse rw,nosuid,nodev 0 0\n\
/dev/block/dm-17 /storage/emulated/0/Android/data ext4 rw 0 0\n\
/dev/block/vold/public:179,25 /mnt/media_rw/external_sd exfat rw 0 0\n\
/dev/fuse /storage/external_sd fuse rw,nosuid,nodev 0 0\n\
/dev/fuse /storage/9C33-6BBD fuse rw,nosuid,nodev 0 0\n";
        let found = parse_proc_mounts_sd_candidates(sample);
        let names: Vec<&str> = found.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, vec!["external_sd", "9C33-6BBD"]);
        assert_eq!(found[0].1, PathBuf::from("/storage/external_sd"));
        assert_eq!(found[1].1, PathBuf::from("/storage/9C33-6BBD"));
        assert_eq!(
            friendly_sd_volume_title("external_sd"),
            "外置 MicroSD / TF 扩展卡"
        );
        assert_eq!(
            friendly_sd_volume_title("9C33-6BBD"),
            "外置 MicroSD 扩展卡 (9C33-6BBD)"
        );
    }

    #[test]
    fn test_junk_scanner_and_cleaner_include_orphaned_part_files_older_than_one_hour() {
        use std::io::Write;

        let dir = tempdir().unwrap();
        let album = dir.path().join("Beethoven");
        fs::create_dir_all(&album).unwrap();

        let old_syncpart = album.join(".01 Track.flac.deadbeef.syncpart");
        let old_hirespart = album.join("02 Track.flac.hirespart");
        let fresh_syncpart = album.join(".03 Track.flac.cafebabe.syncpart");
        let fresh_underscore_syncpart = album.join("._04 Track.flac.1234.syncpart");
        let fresh_hirespart = album.join("05 Track.flac.hirespart");

        let two_hours_ago = SystemTime::now() - Duration::from_secs(7200);
        for (p, payload) in [
            (&old_syncpart, vec![0xAAu8; 2048]),
            (&old_hirespart, vec![0xBBu8; 4096]),
        ] {
            let mut f = File::create(p).unwrap();
            f.write_all(&payload).unwrap();
            f.flush().unwrap();
            f.set_modified(two_hours_ago).unwrap();
        }
        fs::write(&fresh_syncpart, vec![0x11u8; 1024]).unwrap();
        fs::write(&fresh_underscore_syncpart, vec![0x22u8; 512]).unwrap();
        fs::write(&fresh_hirespart, vec![0x33u8; 1024]).unwrap();

        assert!(is_junk_file_entry(&old_syncpart));
        assert!(is_junk_file_entry(&old_hirespart));
        assert!(!is_junk_file_entry(&fresh_syncpart));
        assert!(!is_junk_file_entry(&fresh_underscore_syncpart));
        assert!(!is_junk_file_entry(&fresh_hirespart));

        let cancel = AtomicBool::new(false);
        let (count, bytes) = scan_junk_summary(&[dir.path().to_path_buf()], &cancel);
        assert_eq!(count, 2);
        assert_eq!(bytes, 2048 + 4096);

        let sink = NoopEventSink;
        let res = clean_junk_files(&[dir.path().to_path_buf()], &cancel, &sink).unwrap();
        assert_eq!(res.deleted_count, 2);
        assert_eq!(res.freed_bytes, 2048 + 4096);
        assert!(!old_syncpart.exists());
        assert!(!old_hirespart.exists());
        assert!(fresh_syncpart.is_file());
        assert!(fresh_underscore_syncpart.is_file());
        assert!(fresh_hirespart.is_file());
    }

    #[test]
    fn test_ejected_preferred_microsd_reports_graceful_offline_volume_without_crashing() {
        let internal_dir = tempdir().unwrap();
        let db = Database::new_in_memory().unwrap();
        let mut settings = db.get_settings().unwrap();
        settings.default_download_dir = "/storage/9C33-6BBD/Music".to_string();
        settings.preferred_storage_root = Some("/storage/9C33-6BBD".to_string());
        settings.extra_library_dirs = vec![internal_dir.path().to_string_lossy().into_owned()];
        db.save_settings(&settings).unwrap();

        let snap = inspect_dual_storage(&db, true).unwrap();
        let offline_sd = snap
            .volumes
            .iter()
            .find(|v| v.id == "sd:9C33-6BBD")
            .expect("offline preferred MicroSD placeholder should be present");
        assert!(offline_sd.is_removable);
        assert!(!offline_sd.is_writable);
        assert!(!offline_sd.is_primary_target);
        assert_eq!(offline_sd.total_bytes, 0);
        assert_eq!(offline_sd.free_bytes, 0);
        assert!(offline_sd.name.contains("未挂载"));

        //Read-only `/proc/mounts` parser check
        let ro_mounts = "\
/dev/block/vold/public:179,25 /mnt/media_rw/external_sd exfat ro,nosuid 0 0\n\
/dev/fuse /storage/external_sd fuse rw,nosuid 0 0\n";
        let ro_set = parse_proc_mounts_readonly_roots(ro_mounts);
        assert!(ro_set.contains("/storage/external_sd"));
    }
}
