//! Blazing-fast Dual-Volume (`Internal UFS <-> 1TB MicroSD`) Native POSIX File Manager Engine.
//!
//! Capabilities:
//! - `list_dir`: `< 8ms` for 500 folders via `fs::read_dir` + `DirEntry::file_type()`, hiding
//!   transient `.syncpart` / `.hirespart` files, bounding subdirectory immediate child counts
//!   at `200`, classifying Android/OS system folders, sorting music-first + `natural_str_cmp`,
//!   and blocking path traversal outside discovered storage roots.
//! - `create_dir`, `rename_entry`, `delete_entries`: strict exFAT-safe name sanitization and
//!   whole-root deletion interlocks (`/storage/external_sd`, `/storage/emulated/0`,
//!   `/storage/emulated/0/Music`, `/storage/external_sd/Music`, `/storage/<UUID>`, etc.).
//! - `transfer_entries`: prevents copying/moving a directory into itself or any descendant;
//!   performs `< 2ms` `O(1)` `fs::rename` for same-mount moves; streams across volumes with a
//!   reusable `256 KiB` heap buffer into `<dest>.hirespart` -> flush -> atomic rename -> verified
//!   byte-size check before deleting source on move, emitting throttled `80ms`
//!   `"storage:transfer-progress"` telemetry with live `speed_bytes_per_sec` and atomic cancel.
//! - `collect_playable_files_in_folder`: discovers playable audio / `.cue` / `.iso` files in
//!   natural track order (`01`, `02`, ..., `10`) for 1-tap **"直接播放此文件夹"** without waiting
//!   for a full SQLite library scan.

use std::cmp::Ordering as CmpOrdering;
use std::collections::{BTreeMap, HashSet};
use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use uuid::Uuid;
use walkdir::WalkDir;

use crate::ecosystem::dual_storage::{
    get_mounted_storage_hints, is_android_sd_volume_name, normalize_path_cmp, probe_dir_writable,
    query_volume_space,
};
use crate::error::{AppError, AppResult};
use crate::models::{emit_event, DualStorageVolume, EventSink};

/// Canonical event topic for live file copy/move throughput & progress telemetry.
pub const STORAGE_TRANSFER_PROGRESS_EVENT: &str = "storage:transfer-progress";

const TRANSFER_BUF_BYTES: usize = 256 * 1024;
const PROGRESS_THROTTLE: Duration = Duration::from_millis(80);
const SUBDIR_CHILD_COUNT_CAP: u32 = 200;
const MAX_PLAYABLE_FOLDER_DEPTH: usize = 4;
const MAX_PLAYABLE_FOLDER_FILES: usize = 2_000;

// ============================================================================
// Public camelCase DTOs (1:1 Kotlin Models.kt & JNI Contract)
// ============================================================================

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FsEntryItem {
    pub name: String,
    pub path: String,
    pub is_dir: bool,
    pub size_bytes: u64,
    pub modified_at: i64,
    pub extension: String,
    pub is_audio: bool,
    pub is_cue: bool,
    pub is_sacd_iso: bool,
    pub is_archive: bool,
    pub child_count: u32,
    #[serde(default)]
    pub is_system_dir: bool,
    #[serde(default)]
    pub has_playable_media: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FsDirListing {
    pub current_path: String,
    pub parent_path: Option<String>,
    pub volume_root: String,
    pub volume_name: String,
    pub free_bytes: u64,
    pub total_bytes: u64,
    pub writable: bool,
    pub entries: Vec<FsEntryItem>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FsTransferProgress {
    pub running: bool,
    /// `"copy"` | `"move"`
    pub operation: String,
    pub current_file: String,
    pub files_done: u32,
    pub files_total: u32,
    pub bytes_done: u64,
    pub bytes_total: u64,
    pub speed_bytes_per_sec: u64,
    /// Percentage in `0.0..=100.0`
    pub progress: f64,
    pub cancelled: bool,
    pub message: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FsTransferResult {
    /// `"copy"` | `"move"`
    pub operation: String,
    pub files_transferred: u32,
    pub bytes_transferred: u64,
    pub dest_paths: Vec<String>,
    pub affected_dirs: Vec<String>,
    pub cancelled: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FsDeleteResult {
    pub deleted_files: u32,
    pub deleted_dirs: u32,
    pub freed_bytes: u64,
    pub deleted_paths: Vec<String>,
}

// ============================================================================
// Security & Path Normalization Helpers
// ============================================================================

fn strip_verbatim_prefix(raw: &str) -> &str {
    raw.strip_prefix(r"\\?\").unwrap_or(raw)
}

/// Lexically normalize `.` and `..` components without following symlinks, rejecting relative
/// paths or any `..` traversal attempting to escape above the filesystem root.
fn normalize_lexical_absolute_path(path: &Path) -> AppResult<PathBuf> {
    let raw_str = path.to_string_lossy();
    if raw_str.trim().is_empty() || raw_str.contains('\0') {
        return Err(AppError::InvalidInput("文件路径不能为空或包含非法空字节".to_string()));
    }

    let trimmed_raw = strip_verbatim_prefix(raw_str.trim());
    let cleaned_input = Path::new(trimmed_raw);
    let is_unix_rooted = trimmed_raw.starts_with('/');
    if !cleaned_input.is_absolute() && !is_unix_rooted {
        return Err(AppError::SecurityViolation(format!(
            "文件管理器仅允许访问绝对存储路径: {}",
            path.display()
        )));
    }

    let mut out = PathBuf::new();
    let mut normal_depth = 0usize;

    for comp in cleaned_input.components() {
        match comp {
            Component::Prefix(prefix) => out.push(prefix.as_os_str()),
            Component::RootDir => out.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                if normal_depth == 0 {
                    return Err(AppError::SecurityViolation(format!(
                        "拒绝越界父目录访问: {}",
                        path.display()
                    )));
                }
                out.pop();
                normal_depth -= 1;
            }
            Component::Normal(seg) => {
                out.push(seg);
                normal_depth += 1;
            }
        }
    }

    Ok(out)
}

fn path_slash_lower(path: &Path) -> String {
    let s = strip_verbatim_prefix(&path.to_string_lossy()).replace('\\', "/");
    let trimmed = if s.len() > 1 {
        s.trim_end_matches('/')
    } else {
        s.as_str()
    };
    trimmed.to_ascii_lowercase()
}

fn is_slash_prefix(candidate_lower: &str, root_lower: &str) -> bool {
    if root_lower.is_empty() || root_lower == "/" {
        return false;
    }
    candidate_lower == root_lower
        || candidate_lower
            .strip_prefix(root_lower)
            .map(|rest| rest.starts_with('/'))
            .unwrap_or(false)
}

fn is_allowed_android_storage_prefix(path_lower: &str) -> bool {
    if is_slash_prefix(path_lower, "/storage/emulated/0")
        || is_slash_prefix(path_lower, "/sdcard")
        || is_slash_prefix(path_lower, "/storage/external_sd")
    {
        return true;
    }

    for prefix in ["/storage/", "/mnt/media_rw/", "/mnt/expand/"] {
        if let Some(rest) = path_lower.strip_prefix(prefix) {
            let vol_seg = rest.split('/').next().unwrap_or("");
            if is_android_sd_volume_name(vol_seg) {
                return true;
            }
        }
    }

    false
}

fn is_forbidden_system_target(canonical_lower: &str) -> bool {
    if canonical_lower == "/" || canonical_lower == "/storage" || canonical_lower == "/storage/emulated" {
        return true;
    }

    const FORBIDDEN_UNIX_PREFIXES: &[&str] = &[
        "/proc",
        "/sys",
        "/dev",
        "/etc",
        "/system",
        "/vendor",
        "/apex",
        "/sbin",
        "/bin",
        "/root",
        "/data/data",
        "/data/user",
        "/data/user_de",
        "/data/app",
        "/data/system",
        "/data/misc",
    ];
    for &bad in FORBIDDEN_UNIX_PREFIXES {
        if is_slash_prefix(canonical_lower, bad) {
            return true;
        }
    }

    const FORBIDDEN_WIN_PREFIXES: &[&str] = &[
        "c:/windows",
        "c:/program files",
        "c:/program files (x86)",
        "c:/programdata",
    ];
    for &bad in FORBIDDEN_WIN_PREFIXES {
        if is_slash_prefix(canonical_lower, bad) {
            return true;
        }
    }

    false
}

/// Validate that `path` resides inside an allowed storage root (`volumes`, registered Android
/// storage hints, `/storage/<vol>`, `/sdcard`, or OS temp test directories) and does not escape
/// into sensitive system or app-private directories via `..` or symlinks.
pub fn validate_allowed_storage_path(
    path: &Path,
    volumes: &[DualStorageVolume],
) -> AppResult<PathBuf> {
    let normalized = normalize_lexical_absolute_path(path)?;
    let norm_lower = path_slash_lower(&normalized);

    if is_forbidden_system_target(&norm_lower) {
        return Err(AppError::SecurityViolation(format!(
            "禁止访问系统受保护目录: {}",
            path.display()
        )));
    }

    let mut allowed_roots_lower: Vec<String> = Vec::new();
    let mut push_root = |p: &Path| {
        let lower = path_slash_lower(p);
        if !lower.is_empty() && lower != "/" && !allowed_roots_lower.contains(&lower) {
            allowed_roots_lower.push(lower);
        }
        if let Ok(canon) = fs::canonicalize(p) {
            let clower = path_slash_lower(&canon);
            if !clower.is_empty() && clower != "/" && !allowed_roots_lower.contains(&clower) {
                allowed_roots_lower.push(clower);
            }
        }
    };

    for v in volumes {
        if !v.root_path.trim().is_empty() {
            push_root(Path::new(&v.root_path));
        }
        if !v.music_path.trim().is_empty() {
            push_root(Path::new(&v.music_path));
        }
    }
    for hint in get_mounted_storage_hints() {
        push_root(Path::new(&hint));
    }
    push_root(&std::env::temp_dir());

    let mut lexically_allowed = is_allowed_android_storage_prefix(&norm_lower)
        || allowed_roots_lower
            .iter()
            .any(|root| is_slash_prefix(&norm_lower, root));

    // Verify deepest existing ancestor's canonical target does not symlink into forbidden system trees,
    // and allow OS alias paths (e.g. macOS `/var` -> `/private/var` or Windows 8.3 short temp dirs)
    // when their canonicalized target resides inside an allowed root.
    let mut probe: Option<&Path> = Some(normalized.as_path());
    while let Some(cur) = probe {
        if cur.exists() {
            if let Ok(canon) = fs::canonicalize(cur) {
                let canon_lower = path_slash_lower(&canon);
                if is_forbidden_system_target(&canon_lower) {
                    return Err(AppError::SecurityViolation(format!(
                        "拒绝通过符号链接访问受保护系统路径: {}",
                        path.display()
                    )));
                }
                let matches_allowed_canon = allowed_roots_lower
                    .iter()
                    .any(|root| is_slash_prefix(&canon_lower, root));
                if matches_allowed_canon {
                    lexically_allowed = true;
                }
                let canon_ok = is_allowed_android_storage_prefix(&canon_lower)
                    || is_slash_prefix(&canon_lower, "/data/media")
                    || is_slash_prefix(&canon_lower, "/mnt/user")
                    || is_slash_prefix(&canon_lower, "/mnt/pass_through")
                    || is_slash_prefix(&canon_lower, "/mnt/sdcard")
                    || matches_allowed_canon;
                if !canon_ok {
                    return Err(AppError::SecurityViolation(format!(
                        "目标解析路径超出允许的存储范围: {}",
                        path.display()
                    )));
                }
            }
            break;
        }
        probe = cur.parent();
    }

    if !lexically_allowed {
        return Err(AppError::SecurityViolation(format!(
            "路径不在已授权的存储卷范围内: {}",
            path.display()
        )));
    }

    Ok(normalized)
}

/// Returns `true` if `path` is a whole-volume root or top-level `Music` directory that MUST
/// NEVER be deleted or renamed as a whole (`/storage/external_sd`, `/storage/emulated/0`,
/// `/storage/emulated/0/Music`, `/storage/external_sd/Music`, `/storage/<UUID>[/Music]`, etc.).
pub fn is_protected_storage_root(path: &Path) -> bool {
    let Ok(norm) = normalize_lexical_absolute_path(path) else {
        return true;
    };
    let lower = path_slash_lower(&norm);

    if matches!(
        lower.as_str(),
        "/"
            | "/storage"
            | "/storage/emulated"
            | "/storage/emulated/0"
            | "/storage/emulated/0/music"
            | "/storage/external_sd"
            | "/storage/external_sd/music"
            | "/sdcard"
            | "/sdcard/music"
    ) {
        return true;
    }

    for prefix in ["/storage/", "/mnt/media_rw/", "/mnt/expand/"] {
        if let Some(rest) = lower.strip_prefix(prefix) {
            let parts: Vec<&str> = rest.split('/').filter(|s| !s.is_empty()).collect();
            if parts.len() == 1 && is_android_sd_volume_name(parts[0]) {
                return true;
            }
            if parts.len() == 2
                && is_android_sd_volume_name(parts[0])
                && parts[1].eq_ignore_ascii_case("music")
            {
                return true;
            }
        }
    }

    for hint in get_mounted_storage_hints() {
        let h_lower = normalize_path_cmp(&hint);
        if !h_lower.is_empty() && (lower == h_lower || lower == format!("{h_lower}/music")) {
            return true;
        }
    }

    false
}

/// Validate a single file/folder basename for `create_dir` and `rename_entry` (exFAT & POSIX safe).
fn validate_single_entry_name(raw_name: &str) -> AppResult<String> {
    let trimmed = raw_name.trim();
    if trimmed.is_empty() {
        return Err(AppError::InvalidInput("名称不能为空".to_string()));
    }
    if trimmed == "." || trimmed == ".." {
        return Err(AppError::InvalidInput(format!("非法目录名称: {trimmed}")));
    }
    if trimmed.ends_with('.') {
        return Err(AppError::InvalidInput(
            "exFAT 存储卡不支持以句点 '.' 结尾的文件或目录名".to_string(),
        ));
    }
    if trimmed.len() > 255 {
        return Err(AppError::InvalidInput("名称长度不能超过 255 个字符".to_string()));
    }
    const FORBIDDEN_CHARS: &[char] = &['/', '\\', '\0', ':', '*', '?', '"', '<', '>', '|'];
    if trimmed
        .chars()
        .any(|c| c.is_control() || FORBIDDEN_CHARS.contains(&c))
    {
        return Err(AppError::InvalidInput(
            "名称包含非法字符（禁止包含 / \\ : * ? \" < > |）".to_string(),
        ));
    }
    Ok(trimmed.to_string())
}

// ============================================================================
// File Type Classification & Natural Track Ordering
// ============================================================================

fn is_transient_hidden_temp_file(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.ends_with(".syncpart")
        || lower.ends_with(".hirespart")
        || lower.starts_with(".hiresdap_probe_")
        || lower.contains(".hiresrename_")
}

fn is_macos_resource_fork(name: &str) -> bool {
    name.starts_with("._") && name.len() > 2
}

/// Returns `true` for OS/Android metadata folders that are always system boilerplate at any depth.
fn is_always_system_dir_lower(name_lower: &str) -> bool {
    matches!(
        name_lower,
        "android"
            | "lost.dir"
            | "system volume information"
            | "$recycle.bin"
            | ".spotlight-v100"
            | ".fseventsd"
    ) || name_lower.starts_with(".trash")
}

/// Classify Android/OS system boilerplate folders so music folders sort ahead of OS noise.
fn is_android_or_os_system_dir(
    name_lower: &str,
    is_at_volume_root: bool,
    child_count: u32,
) -> bool {
    if is_always_system_dir_lower(name_lower) {
        return true;
    }
    if is_at_volume_root {
        if matches!(
            name_lower,
            "alarms"
                | "dcim"
                | "movies"
                | "notifications"
                | "pictures"
                | "podcasts"
                | "ringtones"
        ) {
            return true;
        }
        if child_count == 0
            && matches!(name_lower, "audiobooks" | "documents" | "recordings")
        {
            return true;
        }
    }
    false
}

/// Music-first sort tier:
/// 0 = non-system non-empty directories (active music/album folders)
/// 1 = non-system empty directories
/// 2 = Android/OS system directories
/// 3 = files
fn entry_sort_tier(item: &FsEntryItem) -> u8 {
    if !item.is_dir {
        3
    } else if item.is_system_dir {
        2
    } else if item.child_count > 0 {
        0
    } else {
        1
    }
}

/// Returns `true` for audio extensions displayed with audio badges in the File Manager.
pub fn is_audio_extension(ext_lower: &str) -> bool {
    matches!(
        ext_lower,
        "flac"
            | "wav"
            | "aiff"
            | "aif"
            | "dsf"
            | "dff"
            | "m4a"
            | "alac"
            | "mp3"
            | "ogg"
            | "aac"
            | "ape"
            | "wv"
            | "opus"
    )
}

/// Returns `true` for audio extensions directly decodable by the pure-Rust playback engine.
fn is_directly_playable_audio_extension(ext_lower: &str) -> bool {
    matches!(
        ext_lower,
        "flac" | "wav" | "aiff" | "aif" | "dsf" | "dff" | "m4a" | "alac" | "mp3" | "ogg"
    )
}

pub fn is_archive_extension(ext_lower: &str) -> bool {
    matches!(
        ext_lower,
        "zip" | "rar" | "7z" | "tar" | "gz" | "tgz" | "bz2" | "xz" | "z01" | "001"
    )
}

/// Allocation-free natural string comparator (`"2.flac" < "10.flac"`, `"CD1" < "CD2" < "CD10"`).
pub fn natural_str_cmp(a: &str, b: &str) -> CmpOrdering {
    let mut ia = a.chars().peekable();
    let mut ib = b.chars().peekable();

    loop {
        match (ia.peek().copied(), ib.peek().copied()) {
            (None, None) => return a.cmp(b),
            (None, Some(_)) => return CmpOrdering::Less,
            (Some(_), None) => return CmpOrdering::Greater,
            (Some(ca), Some(cb)) if ca.is_ascii_digit() && cb.is_ascii_digit() => {
                // Consume leading zeros while tracking total run length as secondary tiebreaker
                let mut zeros_a = 0usize;
                while ia.peek() == Some(&'0') {
                    ia.next();
                    zeros_a += 1;
                }
                let mut digits_a = Vec::new();
                while let Some(&d) = ia.peek() {
                    if d.is_ascii_digit() {
                        digits_a.push(d);
                        ia.next();
                    } else {
                        break;
                    }
                }

                let mut zeros_b = 0usize;
                while ib.peek() == Some(&'0') {
                    ib.next();
                    zeros_b += 1;
                }
                let mut digits_b = Vec::new();
                while let Some(&d) = ib.peek() {
                    if d.is_ascii_digit() {
                        digits_b.push(d);
                        ib.next();
                    } else {
                        break;
                    }
                }

                match digits_a.len().cmp(&digits_b.len()) {
                    CmpOrdering::Equal => {}
                    non_eq => return non_eq,
                }
                for (da, db) in digits_a.iter().zip(digits_b.iter()) {
                    match da.cmp(db) {
                        CmpOrdering::Equal => {}
                        non_eq => return non_eq,
                    }
                }
                // Equal numeric value: e.g. "01" vs "1" -> continue comparing suffix first, or fewer zeros
                if ia.peek().is_none() && ib.peek().is_none() && zeros_a != zeros_b {
                    return zeros_b.cmp(&zeros_a);
                }
            }
            (Some(ca), Some(cb)) => {
                ia.next();
                ib.next();
                let la = ca.to_lowercase();
                let lb = cb.to_lowercase();
                match la.cmp(lb) {
                    CmpOrdering::Equal => {}
                    non_eq => return non_eq,
                }
            }
        }
    }
}

fn system_time_to_unix_secs(st: SystemTime) -> i64 {
    match st.duration_since(UNIX_EPOCH) {
        Ok(d) => d.as_secs() as i64,
        Err(e) => -(e.duration().as_secs() as i64),
    }
}

/// Count immediate visible children of `dir`, strictly bounded at `cap` (`200`) so listing
/// 500 album folders completes in `< 8ms` without reading huge directories completely.
fn count_shallow_children_bounded(dir: &Path, cap: u32) -> u32 {
    let Ok(rd) = fs::read_dir(dir) else {
        return 0;
    };
    let mut count = 0u32;
    for entry in rd.flatten() {
        if let Some(name) = entry.file_name().to_str() {
            if is_transient_hidden_temp_file(name) {
                continue;
            }
        }
        count += 1;
        if count >= cap {
            break;
        }
    }
    count
}

fn is_skipped_playable_subdir(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "__macosx"
            | ".spotlight-v100"
            | ".trashes"
            | ".fseventsd"
            | ".temporaryitems"
            | "artwork"
            | "scans"
            | "scan"
            | "booklet"
            | "covers"
    )
}

/// Discover playable audio files (or single-image `.cue` / SACD `.iso` masters) inside `folder`
/// sorted in natural disc/track order (`CD1` -> `CD2`, `01` -> `02` -> `10`) for 1-tap
/// **"直接播放此文件夹"** even before SQLite indexing.
pub fn collect_playable_files_in_folder(folder: &Path) -> AppResult<Vec<PathBuf>> {
    let validated = validate_allowed_storage_path(folder, &[])?;
    if !validated.exists() {
        return Err(AppError::NotFound(format!(
            "目录不存在: {}",
            folder.display()
        )));
    }

    if validated.is_file() {
        let name = validated
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default();
        let ext = validated
            .extension()
            .and_then(|e| e.to_str())
            .map(|s| s.to_ascii_lowercase())
            .unwrap_or_default();
        if !is_macos_resource_fork(name)
            && (is_directly_playable_audio_extension(&ext) || ext == "cue" || ext == "iso")
        {
            return Ok(vec![validated]);
        }
        return Err(AppError::InvalidInput(format!(
            "该文件不是可直接播放的无损音频或镜像: {}",
            folder.display()
        )));
    }

    #[derive(Default)]
    struct DirPlayableBucket {
        rel_dir: String,
        audio_files: Vec<(String, PathBuf)>,
        cue_files: Vec<(String, PathBuf)>,
        iso_files: Vec<(String, PathBuf)>,
    }

    let mut buckets: BTreeMap<String, DirPlayableBucket> = BTreeMap::new();
    let mut total_collected = 0usize;

    let mut it = WalkDir::new(&validated)
        .follow_links(false)
        .max_depth(MAX_PLAYABLE_FOLDER_DEPTH)
        .into_iter();

    while let Some(entry_res) = it.next() {
        let Ok(entry) = entry_res else {
            continue;
        };
        let Some(name) = entry.file_name().to_str() else {
            continue;
        };

        if entry.file_type().is_dir() {
            if entry.depth() > 0 && is_skipped_playable_subdir(name) {
                it.skip_current_dir();
            }
            continue;
        }

        if !entry.file_type().is_file() {
            continue;
        }
        if is_transient_hidden_temp_file(name) || is_macos_resource_fork(name) {
            continue;
        }

        let path = entry.path();
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .map(|s| s.to_ascii_lowercase())
            .unwrap_or_default();

        let is_audio = is_directly_playable_audio_extension(&ext);
        let is_cue = ext == "cue";
        let is_iso = ext == "iso";
        if !is_audio && !is_cue && !is_iso {
            continue;
        }

        let parent = path.parent().unwrap_or(&validated);
        let rel_dir = parent
            .strip_prefix(&validated)
            .ok()
            .map(|p| p.to_string_lossy().replace('\\', "/"))
            .unwrap_or_default();

        let bucket = buckets
            .entry(rel_dir.clone())
            .or_insert_with(|| DirPlayableBucket {
                rel_dir,
                ..Default::default()
            });

        let item = (name.to_string(), path.to_path_buf());
        if is_audio {
            bucket.audio_files.push(item);
        } else if is_cue {
            bucket.cue_files.push(item);
        } else if is_iso {
            bucket.iso_files.push(item);
        }

        total_collected += 1;
        if total_collected >= MAX_PLAYABLE_FOLDER_FILES {
            break;
        }
    }

    let mut ordered_buckets: Vec<DirPlayableBucket> = buckets.into_values().collect();
    ordered_buckets.sort_by(|a, b| natural_str_cmp(&a.rel_dir, &b.rel_dir));

    let mut result = Vec::new();
    for mut b in ordered_buckets {
        b.audio_files.sort_by(|a, c| natural_str_cmp(&a.0, &c.0));
        b.cue_files.sort_by(|a, c| natural_str_cmp(&a.0, &c.0));
        b.iso_files.sort_by(|a, c| natural_str_cmp(&a.0, &c.0));

        // Whole-disc image + CUE (`1` audio file paired with `1` .cue sheet): prefer the `.cue`
        // sheet so virtual tracks expand cleanly; split-track rips (`N > cue_count` audio files)
        // return the individual lossless track files directly without duplicating via `.cue`.
        if !b.cue_files.is_empty() && b.audio_files.len() <= b.cue_files.len() {
            for (_, cue_path) in b.cue_files {
                result.push(cue_path);
            }
        } else if !b.audio_files.is_empty() {
            for (_, audio_path) in b.audio_files {
                result.push(audio_path);
            }
        } else if !b.cue_files.is_empty() {
            for (_, cue_path) in b.cue_files {
                result.push(cue_path);
            }
        }

        for (_, iso_path) in b.iso_files {
            result.push(iso_path);
        }
    }

    Ok(result)
}

// ============================================================================
// Dual-Volume POSIX FileManagerService
// ============================================================================

#[derive(Clone)]
pub struct FileManagerService {
    sink: Arc<dyn EventSink>,
    cancel_flag: Arc<AtomicBool>,
}

impl FileManagerService {
    pub fn new(sink: Arc<dyn EventSink>) -> Self {
        Self {
            sink,
            cancel_flag: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Signal atomic cancellation of any in-flight cross-volume file copy/move operation.
    pub fn cancel_transfer(&self) {
        self.cancel_flag.store(true, Ordering::SeqCst);
    }

    /// Associated helper forwarding to [`collect_playable_files_in_folder`].
    pub fn collect_playable_files_in_folder(folder: &Path) -> AppResult<Vec<PathBuf>> {
        collect_playable_files_in_folder(folder)
    }

    /// List directory entries using fast POSIX `fs::read_dir` + `DirEntry::file_type()`:
    /// - Music-first ordering: non-system non-empty directories, empty user directories,
    ///   Android/OS system directories, then files, using `natural_str_cmp` within each tier
    /// - Hides transient `.syncpart` / `.hirespart` files
    /// - Bounds immediate child count of subdirectories at `200` (`< 8ms` for 500 folders)
    /// - Rejects paths outside discovered storage roots
    pub fn list_dir(
        &self,
        path: &Path,
        volumes: &[DualStorageVolume],
    ) -> AppResult<FsDirListing> {
        let dir_path = validate_allowed_storage_path(path, volumes)?;
        if !dir_path.exists() {
            return Err(AppError::NotFound(format!(
                "目录不存在: {}",
                dir_path.display()
            )));
        }
        if !dir_path.is_dir() {
            return Err(AppError::InvalidInput(format!(
                "目标路径不是目录: {}",
                dir_path.display()
            )));
        }

        let (volume_root, volume_name, vol_writable, vol_total, vol_free) =
            resolve_enclosing_volume(&dir_path, volumes);

        let (live_total, live_free, _) = query_volume_space(&dir_path);
        let total_bytes = if live_total > 0 { live_total } else { vol_total };
        let free_bytes = if live_total > 0 { live_free } else { vol_free };

        let current_path_str = normalize_display_slashes(&dir_path);
        let vol_root_lower = normalize_path_cmp(&volume_root);
        let cur_lower = normalize_path_cmp(&current_path_str);
        let is_at_volume_root = cur_lower == vol_root_lower;

        let parent_path = if is_at_volume_root {
            None
        } else {
            dir_path.parent().and_then(|p| {
                let p_str = normalize_display_slashes(p);
                let p_lower = normalize_path_cmp(&p_str);
                if !vol_root_lower.is_empty() && is_slash_prefix(&p_lower, &vol_root_lower) {
                    Some(p_str)
                } else {
                    None
                }
            })
        };

        let read_dir = fs::read_dir(&dir_path)
            .map_err(|e| AppError::Io(format!("读取目录 '{}' 失败: {e}", dir_path.display())))?;

        let mut entries = Vec::new();
        for item_res in read_dir {
            let Ok(entry) = item_res else {
                continue;
            };
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.is_empty() || name == "." || name == ".." || is_transient_hidden_temp_file(&name)
            {
                continue;
            }

            let entry_path = entry.path();
            let Ok(ft) = entry.file_type() else {
                continue;
            };

            let (is_dir, size_bytes, modified_at) = if ft.is_symlink() {
                let Ok(target_meta) = fs::metadata(&entry_path) else {
                    // Skip dangling symlinks cleanly
                    continue;
                };
                let mtime = target_meta
                    .modified()
                    .map(system_time_to_unix_secs)
                    .unwrap_or(0);
                let d = target_meta.is_dir();
                (d, if d { 0 } else { target_meta.len() }, mtime)
            } else {
                let d = ft.is_dir();
                let (sz, mtime) = match entry.metadata() {
                    Ok(m) => (
                        if d { 0 } else { m.len() },
                        m.modified().map(system_time_to_unix_secs).unwrap_or(0),
                    ),
                    Err(_) => (0, 0),
                };
                (d, sz, mtime)
            };

            let (
                extension,
                is_audio,
                is_cue,
                is_sacd_iso,
                is_archive,
                child_count,
                is_system_dir,
                has_playable_media,
            ) = if is_dir {
                let cnt = count_shallow_children_bounded(&entry_path, SUBDIR_CHILD_COUNT_CAP);
                let name_lower = name.trim().to_ascii_lowercase();
                let sys_dir = is_android_or_os_system_dir(&name_lower, is_at_volume_root, cnt);
                let playable = cnt > 0 && !is_always_system_dir_lower(&name_lower);
                (
                    String::new(),
                    false,
                    false,
                    false,
                    false,
                    cnt,
                    sys_dir,
                    playable,
                )
            } else {
                let ext = entry_path
                    .extension()
                    .and_then(|e| e.to_str())
                    .map(|s| s.to_ascii_lowercase())
                    .unwrap_or_default();
                let resource_fork = is_macos_resource_fork(&name);
                let audio = !resource_fork && is_audio_extension(&ext);
                let cue = !resource_fork && ext == "cue";
                let sacd = !resource_fork && ext == "iso";
                let archive = !resource_fork && is_archive_extension(&ext);
                (ext, audio, cue, sacd, archive, 0, false, false)
            };

            entries.push(FsEntryItem {
                name,
                path: normalize_display_slashes(&entry_path),
                is_dir,
                size_bytes,
                modified_at,
                extension,
                is_audio,
                is_cue,
                is_sacd_iso,
                is_archive,
                child_count,
                is_system_dir,
                has_playable_media,
            });
        }

        // Music-first ordering: non-system non-empty dirs -> empty user dirs -> system dirs -> files,
        // sorted naturally (`1..10`, `CD1..CD10`, CJK folders) within each tier.
        entries.sort_by(|a, b| {
            entry_sort_tier(a)
                .cmp(&entry_sort_tier(b))
                .then_with(|| natural_str_cmp(&a.name, &b.name))
        });

        Ok(FsDirListing {
            current_path: current_path_str,
            parent_path,
            volume_root,
            volume_name,
            free_bytes,
            total_bytes,
            writable: vol_writable,
            entries,
        })
    }

    /// Create a new subdirectory inside `parent` and return its created path string.
    pub fn create_dir(&self, parent: &Path, name: &str) -> AppResult<String> {
        let parent_dir = validate_allowed_storage_path(parent, &[])?;
        if !parent_dir.exists() {
            return Err(AppError::NotFound(format!(
                "父目录不存在: {}",
                parent_dir.display()
            )));
        }
        if !parent_dir.is_dir() {
            return Err(AppError::InvalidInput(format!(
                "目标父路径不是目录: {}",
                parent_dir.display()
            )));
        }

        let clean_name = validate_single_entry_name(name)?;
        let target = parent_dir.join(&clean_name);
        if target.exists() {
            return Err(AppError::InvalidInput(format!(
                "同名目录或文件已存在: {clean_name}"
            )));
        }

        fs::create_dir(&target)
            .map_err(|e| AppError::Io(format!("创建目录 '{}' 失败: {e}", target.display())))?;

        Ok(normalize_display_slashes(&target))
    }

    /// Rename a file or directory in-place, returning `(old_path, new_path)`.
    pub fn rename_entry(&self, path: &Path, new_name: &str) -> AppResult<(String, String)> {
        let src = validate_allowed_storage_path(path, &[])?;
        if !src.exists() {
            return Err(AppError::NotFound(format!(
                "待重命名的路径不存在: {}",
                src.display()
            )));
        }
        if is_protected_storage_root(&src) {
            return Err(AppError::SecurityViolation(format!(
                "禁止重命名受保护的存储根目录: {}",
                src.display()
            )));
        }

        let clean_name = validate_single_entry_name(new_name)?;
        let parent = src
            .parent()
            .ok_or_else(|| AppError::InvalidInput("无法获取父目录".to_string()))?;
        let dest = parent.join(&clean_name);

        let old_str = normalize_display_slashes(&src);
        let new_str = normalize_display_slashes(&dest);
        if old_str == new_str {
            return Ok((old_str, new_str));
        }

        let old_name = src
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default();
        let is_case_only_rename = old_name != clean_name
            && (old_name.eq_ignore_ascii_case(&clean_name)
                || old_name.to_lowercase() == clean_name.to_lowercase());

        if !is_case_only_rename && dest.exists() {
            return Err(AppError::InvalidInput(format!(
                "目标名称已存在: {clean_name}"
            )));
        }

        if is_case_only_rename && dest.exists() {
            // Safe two-step hop for case-insensitive exFAT / FAT32 / Windows filesystems
            let hop = parent.join(format!(
                ".{clean_name}.hiresrename_{}",
                Uuid::new_v4().simple()
            ));
            fs::rename(&src, &hop)
                .map_err(|e| AppError::Io(format!("重命名失败: {e}")))?;
            if let Err(err) = fs::rename(&hop, &dest) {
                let _ = fs::rename(&hop, &src);
                return Err(AppError::Io(format!("重命名失败: {err}")));
            }
        } else {
            fs::rename(&src, &dest)
                .map_err(|e| AppError::Io(format!("重命名 '{}' 失败: {e}", src.display())))?;
        }

        Ok((old_str, new_str))
    }

    /// Permanently delete files and/or folders via native POSIX syscalls while guarding
    /// volume roots (`/storage/external_sd`, `/storage/emulated/0`, `.../Music`) from deletion.
    pub fn delete_entries(&self, paths: &[String]) -> AppResult<FsDeleteResult> {
        if paths.is_empty() {
            return Err(AppError::InvalidInput("未选择任何要删除的文件或目录".to_string()));
        }

        let mut validated_targets: Vec<PathBuf> = Vec::with_capacity(paths.len());
        let mut seen = HashSet::new();

        for raw in paths {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                continue;
            }
            let p = Path::new(trimmed);
            if is_protected_storage_root(p) {
                return Err(AppError::SecurityViolation(format!(
                    "安全拦截：禁止整盘删除受保护的存储根目录 '{}'",
                    trimmed
                )));
            }
            let clean = validate_allowed_storage_path(p, &[])?;
            if is_protected_storage_root(&clean) {
                return Err(AppError::SecurityViolation(format!(
                    "安全拦截：禁止整盘删除受保护的存储根目录 '{}'",
                    clean.display()
                )));
            }
            let key = path_slash_lower(&clean);
            if seen.insert(key) {
                validated_targets.push(clean);
            }
        }

        // Sort shorter (parent) paths first so deleting a parent directory and one of its children
        // in the same batch handles the child cleanly as already deleted.
        validated_targets.sort_by_key(|p| p.as_os_str().len());

        let mut deleted_files = 0u32;
        let mut deleted_dirs = 0u32;
        let mut freed_bytes = 0u64;
        let mut deleted_paths = Vec::new();

        for target in validated_targets {
            let meta = match fs::symlink_metadata(&target) {
                Ok(m) => m,
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
                Err(err) => {
                    return Err(AppError::Io(format!(
                        "读取待删除路径 '{}' 失败: {err}",
                        target.display()
                    )));
                }
            };

            if meta.file_type().is_dir() {
                let (files_cnt, subdirs_cnt, dir_bytes) = tally_tree_stats(&target);
                fs::remove_dir_all(&target).map_err(|e| {
                    AppError::Io(format!("删除目录 '{}' 失败: {e}", target.display()))
                })?;
                deleted_files = deleted_files.saturating_add(files_cnt);
                deleted_dirs = deleted_dirs.saturating_add(subdirs_cnt.max(1));
                freed_bytes = freed_bytes.saturating_add(dir_bytes);
                deleted_paths.push(normalize_display_slashes(&target));
            } else {
                let sz = if meta.file_type().is_file() {
                    meta.len()
                } else {
                    0
                };
                fs::remove_file(&target).map_err(|e| {
                    AppError::Io(format!("删除文件 '{}' 失败: {e}", target.display()))
                })?;
                deleted_files = deleted_files.saturating_add(1);
                freed_bytes = freed_bytes.saturating_add(sz);
                deleted_paths.push(normalize_display_slashes(&target));
            }
        }

        Ok(FsDeleteResult {
            deleted_files,
            deleted_dirs,
            freed_bytes,
            deleted_paths,
        })
    }

    /// Copy or move files and directories within or across volumes (`Internal UFS <-> 1TB MicroSD`):
    /// - Blocks copying/moving any directory into itself or its own descendant.
    /// - Tries `< 2ms` `O(1)` `fs::rename` first when `is_move == true` on the same mount.
    /// - Falls back to `256 KiB` buffered streaming into `<dest>.hirespart` -> flush -> atomic
    ///   rename -> byte-size verification before deleting source on `is_move == true`, emitting
    ///   80ms-throttled `"storage:transfer-progress"` events and honoring `cancel_transfer()`.
    pub fn transfer_entries(
        &self,
        sources: &[String],
        target_dir: &Path,
        is_move: bool,
    ) -> AppResult<FsTransferResult> {
        if sources.is_empty() {
            return Err(AppError::InvalidInput(
                "未选择任何待复制或移动的文件/目录".to_string(),
            ));
        }

        let dst_root = validate_allowed_storage_path(target_dir, &[])?;
        if dst_root.exists() && !dst_root.is_dir() {
            return Err(AppError::InvalidInput(format!(
                "目标路径不是有效目录: {}",
                dst_root.display()
            )));
        }
        fs::create_dir_all(&dst_root).map_err(|e| {
            AppError::Io(format!("创建目标目录 '{}' 失败: {e}", dst_root.display()))
        })?;

        self.cancel_flag.store(false, Ordering::SeqCst);
        let operation = if is_move { "move" } else { "copy" }.to_string();

        // 1. Validate all sources and reject self / descendant directory recursion upfront
        let mut clean_sources: Vec<(PathBuf, PathBuf)> = Vec::new();
        let mut seen_src = HashSet::new();

        for raw in sources {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                continue;
            }
            let src = validate_allowed_storage_path(Path::new(trimmed), &[])?;
            if !src.exists() {
                return Err(AppError::NotFound(format!(
                    "源路径不存在: {}",
                    src.display()
                )));
            }
            if is_move && is_protected_storage_root(&src) {
                return Err(AppError::SecurityViolation(format!(
                    "禁止移动受保护的存储根目录: {}",
                    src.display()
                )));
            }
            let key = path_slash_lower(&src);
            if !seen_src.insert(key) {
                continue;
            }

            let file_name = src.file_name().ok_or_else(|| {
                AppError::InvalidInput(format!("无法提取源名称: {}", src.display()))
            })?;
            let dest = dst_root.join(file_name);

            if paths_refer_to_same_location(&src, &dest) {
                return Err(AppError::InvalidInput(format!(
                    "源路径与目标路径相同，无需{}: {}",
                    if is_move { "移动" } else { "复制" },
                    src.display()
                )));
            }

            if src.is_dir()
                && (is_same_or_descendant_dir(&dst_root, &src)
                    || is_same_or_descendant_dir(&dest, &src))
            {
                return Err(AppError::InvalidInput(format!(
                    "不能将目录 '{}' {}到其自身或其子目录 '{}' 中",
                    src.display(),
                    if is_move { "移动" } else { "复制" },
                    dst_root.display()
                )));
            }

            clean_sources.push((src, dest));
        }

        if clean_sources.is_empty() {
            return Err(AppError::InvalidInput(
                "未包含有效的待传输路径".to_string(),
            ));
        }

        let mut files_transferred = 0u32;
        let mut bytes_transferred = 0u64;
        let mut dest_paths: Vec<String> = Vec::new();
        let mut affected_set: HashSet<String> = HashSet::new();
        let mut affected_dirs: Vec<String> = Vec::new();
        let push_affected = |dir: &Path, set: &mut HashSet<String>, list: &mut Vec<String>| {
            let s = normalize_display_slashes(dir);
            let k = normalize_path_cmp(&s);
            if !k.is_empty() && set.insert(k) {
                list.push(s);
            }
        };

        push_affected(&dst_root, &mut affected_set, &mut affected_dirs);

        // 2. Fast-path O(1) same-mount `fs::rename` for `is_move == true` when destination doesn't collide
        let mut needs_stream: Vec<(PathBuf, PathBuf)> = Vec::new();
        for (src, dest) in clean_sources {
            if self.cancel_flag.load(Ordering::Relaxed) {
                break;
            }
            if is_move && !dest.exists() && fs::rename(&src, &dest).is_ok() {
                let (cnt, bytes) = if dest.is_dir() {
                    let (f_cnt, _, b_cnt) = tally_tree_stats(&dest);
                    (f_cnt.max(1), b_cnt)
                } else {
                    let sz = fs::metadata(&dest).map(|m| m.len()).unwrap_or(0);
                    (1, sz)
                };
                files_transferred = files_transferred.saturating_add(cnt);
                bytes_transferred = bytes_transferred.saturating_add(bytes);
                dest_paths.push(normalize_display_slashes(&dest));
                if let Some(src_parent) = src.parent() {
                    push_affected(src_parent, &mut affected_set, &mut affected_dirs);
                }
            } else {
                needs_stream.push((src, dest));
            }
        }

        // If every item completed via O(1) same-mount rename, emit 100% completion and return immediately!
        if needs_stream.is_empty() {
            let cancelled = self.cancel_flag.load(Ordering::Relaxed);
            let msg = if cancelled {
                "传输已取消".to_string()
            } else {
                format!("同盘极速移动完成（共 {files_transferred} 项）")
            };
            emit_event(
                self.sink.as_ref(),
                STORAGE_TRANSFER_PROGRESS_EVENT,
                &FsTransferProgress {
                    running: false,
                    operation: operation.clone(),
                    current_file: String::new(),
                    files_done: files_transferred,
                    files_total: files_transferred,
                    bytes_done: bytes_transferred,
                    bytes_total: bytes_transferred,
                    speed_bytes_per_sec: 0,
                    progress: if cancelled { 0.0 } else { 100.0 },
                    cancelled,
                    message: msg,
                },
            );
            return Ok(FsTransferResult {
                operation,
                files_transferred,
                bytes_transferred,
                dest_paths,
                affected_dirs,
                cancelled,
            });
        }

        // 3. Build cross-volume / copy file streaming plan
        #[derive(Debug)]
        struct FileCopyJob {
            src_file: PathBuf,
            dst_file: PathBuf,
            size_bytes: u64,
            display_name: String,
        }

        #[derive(Debug)]
        struct SourceGroupPlan {
            src_top: PathBuf,
            dest_top: PathBuf,
            src_is_dir: bool,
            dirs_to_create: Vec<PathBuf>,
            src_dirs_postorder: Vec<PathBuf>,
            jobs: Vec<FileCopyJob>,
        }

        let mut group_plans: Vec<SourceGroupPlan> = Vec::new();
        let mut stream_files_total = files_transferred;
        let mut stream_bytes_remaining = 0u64;

        for (src, dest) in needs_stream {
            if src.is_dir() {
                let mut dirs_to_create = vec![dest.clone()];
                let mut src_dirs = Vec::new();
                let mut jobs = Vec::new();

                for entry in WalkDir::new(&src).follow_links(false).into_iter().flatten() {
                    let entry_path = entry.path();
                    let Ok(rel) = entry_path.strip_prefix(&src) else {
                        continue;
                    };
                    let mapped_dst = if rel.as_os_str().is_empty() {
                        dest.clone()
                    } else {
                        dest.join(rel)
                    };

                    if entry.file_type().is_dir() {
                        if !rel.as_os_str().is_empty() {
                            dirs_to_create.push(mapped_dst);
                        }
                        src_dirs.push(entry_path.to_path_buf());
                    } else if entry.file_type().is_file() {
                        let name_str = entry.file_name().to_string_lossy();
                        if is_transient_hidden_temp_file(&name_str) {
                            continue;
                        }
                        let sz = entry.metadata().map(|m| m.len()).unwrap_or(0);
                        stream_files_total = stream_files_total.saturating_add(1);
                        stream_bytes_remaining = stream_bytes_remaining.saturating_add(sz);
                        jobs.push(FileCopyJob {
                            src_file: entry_path.to_path_buf(),
                            dst_file: mapped_dst,
                            size_bytes: sz,
                            display_name: name_str.into_owned(),
                        });
                    }
                }

                // Bottom-up order (deepest child directories first) so `fs::remove_dir` removes
                // source directories ONLY if completely empty after every file is size-verified.
                src_dirs.sort_by(|a, b| b.as_os_str().len().cmp(&a.as_os_str().len()));

                group_plans.push(SourceGroupPlan {
                    src_top: src,
                    dest_top: dest,
                    src_is_dir: true,
                    dirs_to_create,
                    src_dirs_postorder: src_dirs,
                    jobs,
                });
            } else {
                let sz = fs::metadata(&src).map(|m| m.len()).unwrap_or(0);
                let disp = src
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                stream_files_total = stream_files_total.saturating_add(1);
                stream_bytes_remaining = stream_bytes_remaining.saturating_add(sz);
                group_plans.push(SourceGroupPlan {
                    src_top: src.clone(),
                    dest_top: dest.clone(),
                    src_is_dir: false,
                    dirs_to_create: Vec::new(),
                    src_dirs_postorder: Vec::new(),
                    jobs: vec![FileCopyJob {
                        src_file: src,
                        dst_file: dest,
                        size_bytes: sz,
                        display_name: disp,
                    }],
                });
            }
        }

        // Pre-flight capacity guard on target volume
        let (target_total_space, target_free_space, _) = query_volume_space(&dst_root);
        if target_total_space > 0
            && target_free_space > 0
            && stream_bytes_remaining > target_free_space
        {
            return Err(AppError::DiskSpaceInsufficient {
                required_bytes: stream_bytes_remaining,
                available_bytes: target_free_space,
            });
        }

        let bytes_total = bytes_transferred.saturating_add(stream_bytes_remaining);
        let started_at = Instant::now();
        let mut last_emit = Instant::now() - PROGRESS_THROTTLE;
        let mut speed_bytes_per_sec = 0u64;
        let mut cancelled = false;

        emit_event(
            self.sink.as_ref(),
            STORAGE_TRANSFER_PROGRESS_EVENT,
            &FsTransferProgress {
                running: true,
                operation: operation.clone(),
                current_file: String::new(),
                files_done: files_transferred,
                files_total: stream_files_total,
                bytes_done: bytes_transferred,
                bytes_total,
                speed_bytes_per_sec: 0,
                progress: compute_percent(bytes_transferred, bytes_total, files_transferred, stream_files_total),
                cancelled: false,
                message: format!(
                    "正在{}无损文件 (0/{})...",
                    if is_move { "跨卷移动" } else { "复制" },
                    stream_files_total
                ),
            },
        );

        // Reusable 256 KiB heap buffer (strictly 1 allocation for 4GB RAM discipline)
        let mut buf = vec![0u8; TRANSFER_BUF_BYTES];
        let mut streamed_bytes_since_start = 0u64;

        'groups: for plan in &group_plans {
            if self.cancel_flag.load(Ordering::Relaxed) {
                cancelled = true;
                break;
            }

            for dir in &plan.dirs_to_create {
                fs::create_dir_all(dir).map_err(|e| {
                    AppError::Io(format!("创建目标子目录 '{}' 失败: {e}", dir.display()))
                })?;
            }

            let group_completed_all_files = true;

            for job in &plan.jobs {
                if self.cancel_flag.load(Ordering::Relaxed) {
                    cancelled = true;
                    break 'groups;
                }

                if let Some(parent) = job.dst_file.parent() {
                    fs::create_dir_all(parent)?;
                }

                let part_path = make_hirespart_path(&job.dst_file);
                let mut src_f = File::open(&job.src_file).map_err(|e| {
                    AppError::Io(format!("打开源文件 '{}' 失败: {e}", job.src_file.display()))
                })?;
                let mut part_f = File::create(&part_path).map_err(|e| {
                    AppError::Io(format!(
                        "创建临时目标文件 '{}' 失败: {e}",
                        part_path.display()
                    ))
                })?;

                let mut file_written = 0u64;
                loop {
                    if self.cancel_flag.load(Ordering::Relaxed) {
                        drop(part_f);
                        let _ = fs::remove_file(&part_path);
                        cancelled = true;
                        break 'groups;
                    }

                    let n = match src_f.read(&mut buf) {
                        Ok(0) => break,
                        Ok(n) => n,
                        Err(err) => {
                            drop(part_f);
                            let _ = fs::remove_file(&part_path);
                            return Err(AppError::Io(format!(
                                "读取源文件 '{}' 中断: {err}",
                                job.src_file.display()
                            )));
                        }
                    };

                    if let Err(err) = part_f.write_all(&buf[..n]) {
                        drop(part_f);
                        let _ = fs::remove_file(&part_path);
                        return Err(AppError::Io(format!(
                            "写入目标文件 '{}' 失败: {err}",
                            job.dst_file.display()
                        )));
                    }

                    file_written = file_written.saturating_add(n as u64);
                    bytes_transferred = bytes_transferred.saturating_add(n as u64);
                    streamed_bytes_since_start =
                        streamed_bytes_since_start.saturating_add(n as u64);

                    if last_emit.elapsed() >= PROGRESS_THROTTLE {
                        let elapsed_secs = started_at.elapsed().as_secs_f64();
                        if elapsed_secs > 0.001 {
                            speed_bytes_per_sec =
                                (streamed_bytes_since_start as f64 / elapsed_secs) as u64;
                        }
                        let pct = compute_percent(
                            bytes_transferred,
                            bytes_total,
                            files_transferred,
                            stream_files_total,
                        )
                        .min(99.9);
                        emit_event(
                            self.sink.as_ref(),
                            STORAGE_TRANSFER_PROGRESS_EVENT,
                            &FsTransferProgress {
                                running: true,
                                operation: operation.clone(),
                                current_file: job.display_name.clone(),
                                files_done: files_transferred,
                                files_total: stream_files_total,
                                bytes_done: bytes_transferred,
                                bytes_total,
                                speed_bytes_per_sec,
                                progress: pct,
                                cancelled: false,
                                message: format!(
                                    "正在{} {} ({}/{})",
                                    if is_move { "移动" } else { "复制" },
                                    job.display_name,
                                    files_transferred + 1,
                                    stream_files_total
                                ),
                            },
                        );
                        last_emit = Instant::now();
                    }
                }

                if let Err(err) = part_f.flush() {
                    drop(part_f);
                    let _ = fs::remove_file(&part_path);
                    return Err(AppError::Io(format!(
                        "刷新文件缓冲 '{}' 失败: {err}",
                        part_path.display()
                    )));
                }
                let _ = part_f.sync_data();
                drop(part_f);
                drop(src_f);

                #[cfg(windows)]
                if job.dst_file.is_file() {
                    let _ = fs::remove_file(&job.dst_file);
                }

                if let Err(err) = fs::rename(&part_path, &job.dst_file) {
                    let _ = fs::remove_file(&part_path);
                    return Err(AppError::Io(format!(
                        "原子落盘 '{}' 失败: {err}",
                        job.dst_file.display()
                    )));
                }

                // Verify destination byte size matches source BEFORE deleting source on move!
                let verified_size = fs::metadata(&job.dst_file)
                    .map_err(|e| {
                        AppError::Io(format!(
                            "校验目标文件 '{}' 失败: {e}",
                            job.dst_file.display()
                        ))
                    })?
                    .len();

                if verified_size != file_written || verified_size != job.size_bytes {
                    let _ = fs::remove_file(&job.dst_file);
                    return Err(AppError::Io(format!(
                        "目标文件字节校验不一致 (期望 {} B, 实际 {} B): {}",
                        job.size_bytes,
                        verified_size,
                        job.dst_file.display()
                    )));
                }

                if is_move {
                    fs::remove_file(&job.src_file).map_err(|e| {
                        AppError::Io(format!(
                            "删除已移动源文件 '{}' 失败: {e}",
                            job.src_file.display()
                        ))
                    })?;
                }

                files_transferred = files_transferred.saturating_add(1);
            }

            if group_completed_all_files {
                if is_move && plan.src_is_dir {
                    // Remove emptied source subdirectories bottom-up using empty-only `remove_dir`
                    for empty_dir in &plan.src_dirs_postorder {
                        let _ = fs::remove_dir(empty_dir);
                    }
                }
                dest_paths.push(normalize_display_slashes(&plan.dest_top));
                if is_move {
                    if let Some(src_parent) = plan.src_top.parent() {
                        push_affected(src_parent, &mut affected_set, &mut affected_dirs);
                    }
                }
            }
        }

        let elapsed_secs = started_at.elapsed().as_secs_f64();
        if elapsed_secs > 0.001 && streamed_bytes_since_start > 0 {
            speed_bytes_per_sec = (streamed_bytes_since_start as f64 / elapsed_secs) as u64;
        }

        let final_progress = if cancelled {
            compute_percent(
                bytes_transferred,
                bytes_total,
                files_transferred,
                stream_files_total,
            )
        } else {
            100.0
        };

        let final_message = if cancelled {
            format!(
                "已取消{}：已完成 {}/{} 个文件",
                if is_move { "移动" } else { "复制" },
                files_transferred,
                stream_files_total
            )
        } else {
            format!(
                "{}完成：共 {} 个文件 ({:.2} MiB)",
                if is_move { "移动" } else { "复制" },
                files_transferred,
                bytes_transferred as f64 / 1_048_576.0
            )
        };

        emit_event(
            self.sink.as_ref(),
            STORAGE_TRANSFER_PROGRESS_EVENT,
            &FsTransferProgress {
                running: false,
                operation: operation.clone(),
                current_file: String::new(),
                files_done: files_transferred,
                files_total: stream_files_total,
                bytes_done: bytes_transferred,
                bytes_total,
                speed_bytes_per_sec,
                progress: final_progress,
                cancelled,
                message: final_message,
            },
        );

        Ok(FsTransferResult {
            operation,
            files_transferred,
            bytes_transferred,
            dest_paths,
            affected_dirs,
            cancelled,
        })
    }
}

// ============================================================================
// Internal Helpers
// ============================================================================

fn normalize_display_slashes(path: &Path) -> String {
    let raw = strip_verbatim_prefix(&path.to_string_lossy()).to_string();
    #[cfg(unix)]
    {
        if raw.len() > 1 {
            raw.trim_end_matches('/').to_string()
        } else {
            raw
        }
    }
    #[cfg(not(unix))]
    {
        raw
    }
}

fn make_hirespart_path(dst_file: &Path) -> PathBuf {
    let mut os: OsString = dst_file.as_os_str().to_os_string();
    os.push(".hirespart");
    PathBuf::from(os)
}

fn compute_percent(bytes_done: u64, bytes_total: u64, files_done: u32, files_total: u32) -> f64 {
    if bytes_total > 0 {
        ((bytes_done as f64 / bytes_total as f64) * 100.0).clamp(0.0, 100.0)
    } else if files_total > 0 {
        ((files_done as f64 / files_total as f64) * 100.0).clamp(0.0, 100.0)
    } else {
        100.0
    }
}

fn tally_tree_stats(dir: &Path) -> (u32, u32, u64) {
    let mut files = 0u32;
    let mut dirs = 0u32;
    let mut bytes = 0u64;
    for entry in WalkDir::new(dir).follow_links(false).into_iter().flatten() {
        if entry.file_type().is_dir() {
            dirs = dirs.saturating_add(1);
        } else if entry.file_type().is_file() {
            files = files.saturating_add(1);
            bytes = bytes.saturating_add(entry.metadata().map(|m| m.len()).unwrap_or(0));
        }
    }
    (files, dirs, bytes)
}

fn paths_refer_to_same_location(a: &Path, b: &Path) -> bool {
    if path_slash_lower(a) == path_slash_lower(b) {
        if cfg!(windows) || path_slash_lower(a).starts_with("/storage/") {
            return true;
        }
        if a == b {
            return true;
        }
    }
    if let (Ok(ca), Ok(cb)) = (fs::canonicalize(a), fs::canonicalize(b)) {
        return ca == cb;
    }
    false
}

/// Returns `true` if `candidate` is equal to or nested anywhere inside `ancestor_dir`.
fn is_same_or_descendant_dir(candidate: &Path, ancestor_dir: &Path) -> bool {
    let cand_lower = path_slash_lower(candidate);
    let anc_lower = path_slash_lower(ancestor_dir);
    if is_slash_prefix(&cand_lower, &anc_lower) {
        return true;
    }

    if let Ok(canon_anc) = fs::canonicalize(ancestor_dir) {
        let mut probe: Option<&Path> = Some(candidate);
        let mut suffix_segments: Vec<OsString> = Vec::new();
        while let Some(cur) = probe {
            if cur.exists() {
                if let Ok(mut resolved) = fs::canonicalize(cur) {
                    for seg in suffix_segments.iter().rev() {
                        resolved.push(seg);
                    }
                    let res_lower = path_slash_lower(&resolved);
                    let canc_lower = path_slash_lower(&canon_anc);
                    if is_slash_prefix(&res_lower, &canc_lower) {
                        return true;
                    }
                }
                break;
            }
            if let Some(name) = cur.file_name() {
                suffix_segments.push(name.to_os_string());
            }
            probe = cur.parent();
        }
    }

    false
}

fn resolve_enclosing_volume(
    dir_path: &Path,
    volumes: &[DualStorageVolume],
) -> (String, String, bool, u64, u64) {
    let dir_lower = path_slash_lower(dir_path);

    let best_vol = volumes
        .iter()
        .filter_map(|v| {
            let root_lower = normalize_path_cmp(&v.root_path);
            if !root_lower.is_empty() && is_slash_prefix(&dir_lower, &root_lower) {
                Some((root_lower.len(), v))
            } else {
                None
            }
        })
        .max_by_key(|(len, _)| *len)
        .map(|(_, v)| v);

    if let Some(v) = best_vol {
        return (
            v.root_path.clone(),
            v.name.clone(),
            v.is_writable,
            v.total_bytes,
            v.free_bytes,
        );
    }

    // Fallback inference for standard Android storage paths when `volumes` slice wasn't preloaded
    if is_slash_prefix(&dir_lower, "/storage/emulated/0") {
        let root = Path::new("/storage/emulated/0");
        let (tot, free, _) = query_volume_space(dir_path);
        return (
            "/storage/emulated/0".to_string(),
            "机身内置存储 (UFS)".to_string(),
            probe_dir_writable(dir_path) || probe_dir_writable(root),
            tot,
            free,
        );
    }
    if let Some(rest) = dir_lower.strip_prefix("/storage/") {
        let seg = rest.split('/').next().unwrap_or("");
        if is_android_sd_volume_name(seg) {
            let raw_str = normalize_display_slashes(dir_path);
            let orig_seg = raw_str
                .strip_prefix("/storage/")
                .and_then(|r| r.split('/').next())
                .unwrap_or(seg);
            let root_str = format!("/storage/{orig_seg}");
            let (tot, free, _) = query_volume_space(dir_path);
            return (
                root_str,
                format!("外置 MicroSD 扩展卡 ({orig_seg})"),
                probe_dir_writable(dir_path),
                tot,
                free,
            );
        }
    }

    let (tot, free, _) = query_volume_space(dir_path);
    let temp_root = std::env::temp_dir();
    let temp_lower = path_slash_lower(&temp_root);
    let root_str = if !temp_lower.is_empty() && is_slash_prefix(&dir_lower, &temp_lower) {
        normalize_display_slashes(&temp_root)
    } else {
        normalize_display_slashes(dir_path)
    };
    (
        root_str,
        "本地存储卷".to_string(),
        probe_dir_writable(dir_path),
        tot,
        free,
    )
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

    fn make_test_volume(root: &Path) -> DualStorageVolume {
        let root_str = normalize_display_slashes(root);
        DualStorageVolume {
            id: "sd:external_sd".to_string(),
            name: "外置 MicroSD / TF 扩展卡".to_string(),
            kind: "sdCard".to_string(),
            root_path: root_str.clone(),
            music_path: normalize_display_slashes(&root.join("Music")),
            total_bytes: 1024 * 1024 * 1024 * 1024,
            free_bytes: 512 * 1024 * 1024 * 1024,
            used_bytes: 512 * 1024 * 1024 * 1024,
            is_removable: true,
            is_writable: true,
            is_primary_target: true,
        }
    }

    #[test]
    fn test_list_dir_sorts_dirs_first_hides_syncpart_bounds_child_count_and_rejects_system_roots() {
        let dir = tempdir().unwrap();
        let vol = make_test_volume(dir.path());
        let svc = FileManagerService::new(Arc::new(NoopEventSink));

        // Create directories (unsorted cases) and >200 children inside one subdir
        let dir_zeta = dir.path().join("zeta_album");
        let dir_alpha = dir.path().join("Alpha_DSD");
        fs::create_dir_all(&dir_zeta).unwrap();
        fs::create_dir_all(&dir_alpha).unwrap();
        for i in 0..235 {
            fs::write(dir_alpha.join(format!("track_{i:03}.flac")), b"fLaC").unwrap();
        }

        // Create media files + transient temp files that MUST be hidden
        fs::write(dir.path().join("02 Song.flac"), vec![0x11; 128]).unwrap();
        fs::write(dir.path().join("01 Intro.cue"), b"REM GENRE Jazz").unwrap();
        fs::write(dir.path().join("Master.iso"), vec![0x22; 256]).unwrap();
        fs::write(dir.path().join("Bonus.7z"), vec![0x33; 64]).unwrap();
        fs::write(dir.path().join(".01 Song.flac.abc.syncpart"), b"partial").unwrap();
        fs::write(dir.path().join("02 Song.flac.hirespart"), b"partial").unwrap();

        let listing = svc
            .list_dir(dir.path(), std::slice::from_ref(&vol))
            .unwrap();
        assert!(
            listing.parent_path.is_none(),
            "parent_path MUST be None at volume root"
        );
        assert_eq!(listing.volume_name, "外置 MicroSD / TF 扩展卡");

        let names: Vec<&str> = listing.entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(
            names,
            vec![
                "Alpha_DSD",
                "zeta_album",
                "01 Intro.cue",
                "02 Song.flac",
                "Bonus.7z",
                "Master.iso",
            ]
        );

        // Verify bounded child_count (235 children capped at 200)
        assert!(listing.entries[0].is_dir);
        assert_eq!(listing.entries[0].child_count, 200);
        assert!(listing.entries[2].is_cue);
        assert!(listing.entries[3].is_audio);
        assert_eq!(listing.entries[3].size_bytes, 128);
        assert!(listing.entries[4].is_archive);
        assert!(listing.entries[5].is_sacd_iso);

        // Subdirectory listing MUST expose parent_path back to volume root
        let sub_listing = svc
            .list_dir(&dir_zeta, std::slice::from_ref(&vol))
            .unwrap();
        assert_eq!(
            sub_listing.parent_path.as_deref(),
            Some(listing.current_path.as_str())
        );

        // System root traversal MUST be rejected
        assert!(svc.list_dir(Path::new("/etc"), std::slice::from_ref(&vol)).is_err());
        assert!(svc.list_dir(Path::new("/proc"), std::slice::from_ref(&vol)).is_err());
        assert!(svc
            .list_dir(
                Path::new("/data/data/net.cnhifi.hiresdap"),
                std::slice::from_ref(&vol)
            )
            .is_err());
        assert!(svc
            .list_dir(
                Path::new("/storage/external_sd/../../etc"),
                std::slice::from_ref(&vol)
            )
            .is_err());
    }

    #[test]
    fn test_protected_volume_roots_block_whole_root_deletion() {
        let svc = FileManagerService::new(Arc::new(NoopEventSink));
        for protected in [
            "/storage/external_sd",
            "/storage/emulated/0",
            "/storage/emulated/0/Music",
            "/storage/external_sd/Music",
            "/storage/9C33-6BBD",
            "/storage/9C33-6BBD/Music",
            "/sdcard",
            "/",
        ] {
            assert!(
                is_protected_storage_root(Path::new(protected)),
                "{protected} MUST be protected"
            );
            let res = svc.delete_entries(&[protected.to_string()]);
            assert!(
                matches!(res, Err(AppError::SecurityViolation(_))),
                "delete_entries MUST reject protected root {protected}"
            );
        }

        // Normal album subdirectories inside /Music MUST NOT be flagged as protected roots
        assert!(!is_protected_storage_root(Path::new(
            "/storage/external_sd/Music/Miles Davis"
        )));
        assert!(!is_protected_storage_root(Path::new(
            "/storage/external_sd/CD分轨/谭咏麟"
        )));
        assert!(!is_protected_storage_root(Path::new(
            "/storage/emulated/0/Music/HiResDesk/Album1"
        )));
    }

    #[test]
    fn test_create_rename_delete_and_transfer_copy_move_and_cycle_guard() {
        let dir = tempdir().unwrap();
        let sink = Arc::new(RecordingSink(Mutex::new(Vec::new())));
        let svc = FileManagerService::new(sink.clone());

        // 1. create_dir + rename_entry
        let created_str = svc.create_dir(dir.path(), "古典母带").unwrap();
        let created_path = PathBuf::from(&created_str);
        assert!(created_path.is_dir());

        let (old_p, new_p) = svc.rename_entry(&created_path, "古典纯音_DSD").unwrap();
        assert_eq!(old_p, created_str);
        let renamed_dir = PathBuf::from(&new_p);
        assert!(renamed_dir.is_dir());

        // Populate album with multi-chunk lossless payload (> 512 KiB to exercise 256 KiB streaming)
        let album_src = renamed_dir.join("Karajan - Beethoven 9");
        fs::create_dir_all(&album_src).unwrap();
        let payload_1 = vec![0xA5u8; 600 * 1024];
        let payload_2 = vec![0x5Au8; 300 * 1024];
        fs::write(album_src.join("01 Allegro.flac"), &payload_1).unwrap();
        fs::write(album_src.join("02 Molto vivace.flac"), &payload_2).unwrap();

        // 2. Cycle guard: copying or moving a directory into itself or its own child MUST fail!
        let nested_child = album_src.join("CD1");
        fs::create_dir_all(&nested_child).unwrap();
        assert!(svc
            .transfer_entries(
                &[album_src.to_string_lossy().into_owned()],
                &album_src,
                false
            )
            .is_err());
        assert!(svc
            .transfer_entries(
                &[album_src.to_string_lossy().into_owned()],
                &nested_child,
                true
            )
            .is_err());

        // 3. Copy (`is_move == false`) exercises 256 KiB `.hirespart` streaming + progress events
        let target_sd = dir.path().join("Target_TF_Card");
        fs::create_dir_all(&target_sd).unwrap();
        let copy_res = svc
            .transfer_entries(
                &[album_src.to_string_lossy().into_owned()],
                &target_sd,
                false,
            )
            .unwrap();
        assert_eq!(copy_res.operation, "copy");
        assert!(!copy_res.cancelled);
        assert_eq!(copy_res.files_transferred, 2);
        assert_eq!(
            copy_res.bytes_transferred,
            (payload_1.len() + payload_2.len()) as u64
        );
        let copied_album = target_sd.join("Karajan - Beethoven 9");
        assert_eq!(
            fs::read(copied_album.join("01 Allegro.flac")).unwrap(),
            payload_1
        );
        assert!(album_src.is_dir(), "copy MUST keep original source intact");

        // Verify `"storage:transfer-progress"` events were emitted with 0..=100 progress
        {
            let evts = sink.0.lock().unwrap();
            assert!(evts
                .iter()
                .any(|(topic, _)| topic == STORAGE_TRANSFER_PROGRESS_EVENT));
            let last_json = &evts.last().unwrap().1;
            let last_prog: FsTransferProgress = serde_json::from_str(last_json).unwrap();
            assert!(!last_prog.running);
            assert_eq!(last_prog.progress, 100.0);
        }

        // 4. Move (`is_move == true`)
        let move_target = dir.path().join("Moved_Archive");
        fs::create_dir_all(&move_target).unwrap();
        let move_res = svc
            .transfer_entries(
                &[album_src.to_string_lossy().into_owned()],
                &move_target,
                true,
            )
            .unwrap();
        assert_eq!(move_res.operation, "move");
        assert_eq!(move_res.files_transferred, 2);
        assert!(!album_src.exists(), "source MUST be removed after verified move");
        assert!(move_target
            .join("Karajan - Beethoven 9")
            .join("02 Molto vivace.flac")
            .is_file());

        // 5. delete_entries
        let del_res = svc
            .delete_entries(&[copied_album.to_string_lossy().into_owned()])
            .unwrap();
        assert_eq!(del_res.deleted_files, 2);
        assert!(del_res.deleted_dirs >= 1);
        assert_eq!(
            del_res.freed_bytes,
            (payload_1.len() + payload_2.len()) as u64
        );
        assert!(!copied_album.exists());
    }

    #[test]
    fn test_collect_playable_files_in_folder_natural_track_order_and_cue_dedup() {
        let dir = tempdir().unwrap();
        let box_set = dir.path().join("BoxSet");
        let cd2 = box_set.join("CD2");
        let cd1 = box_set.join("CD1");
        let cd10 = box_set.join("CD10");
        fs::create_dir_all(&cd1).unwrap();
        fs::create_dir_all(&cd2).unwrap();
        fs::create_dir_all(&cd10).unwrap();

        // Split tracks out of ASCII order ("10" vs "2" vs "1") + companion .cue + macOS `._` junk
        fs::write(cd1.join("10 Finale.flac"), b"fLaC").unwrap();
        fs::write(cd1.join("2 Adagio.flac"), b"fLaC").unwrap();
        fs::write(cd1.join("1 Overture.flac"), b"fLaC").unwrap();
        fs::write(cd1.join("CD1.cue"), b"FILE").unwrap();
        fs::write(cd1.join("._1 Overture.flac"), b"junk").unwrap();

        // Single whole-disc image + CUE in CD2 -> should return CD2.cue (not raw whole-disc wav)
        fs::write(cd2.join("CDImage.wav"), b"RIFF").unwrap();
        fs::write(cd2.join("CDImage.cue"), b"FILE \"CDImage.wav\" WAVE").unwrap();

        // SACD ISO in CD10
        fs::write(cd10.join("Disc10.iso"), b"SACDMTOC").unwrap();

        let playable = collect_playable_files_in_folder(&box_set).unwrap();
        let rels: Vec<String> = playable
            .iter()
            .map(|p| {
                p.strip_prefix(&box_set)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/")
            })
            .collect();

        assert_eq!(
            rels,
            vec![
                "CD1/1 Overture.flac",
                "CD1/2 Adagio.flac",
                "CD1/10 Finale.flac",
                "CD2/CDImage.cue",
                "CD10/Disc10.iso",
            ]
        );
    }

    #[test]
    fn test_list_dir_classifies_system_dirs_and_sorts_music_first_naturally() {
        let dir = tempdir().unwrap();
        let vol = make_test_volume(dir.path());
        let svc = FileManagerService::new(Arc::new(NoopEventSink));

        // Active music folders (including numbered & CJK)
        for name in ["CD10", "CD2", "CD1", "第10辑", "第2辑", "第1辑", "Recordings"] {
            let p = dir.path().join(name);
            fs::create_dir_all(&p).unwrap();
            fs::write(p.join("01.flac"), b"fLaC").unwrap();
        }
        // Empty user directory
        fs::create_dir_all(dir.path().join("AAA_EmptyAlbum")).unwrap();
        // Android / OS boilerplate folders at volume root
        for name in [
            "Android",
            "LOST.DIR",
            "System Volume Information",
            "$RECYCLE.BIN",
            ".Trash-1000",
            ".Spotlight-V100",
            ".fseventsd",
            "DCIM",
            "Alarms",
            "Audiobooks",
            "Documents",
        ] {
            let p = dir.path().join(name);
            fs::create_dir_all(&p).unwrap();
        }
        // Populate Android and DCIM to verify has_playable_media rules
        fs::write(dir.path().join("Android").join("data.bin"), b"sys").unwrap();
        fs::write(dir.path().join("DCIM").join("photo.jpg"), b"img").unwrap();

        // Numbered tracks at root
        fs::write(dir.path().join("10 Finale.flac"), b"fLaC").unwrap();
        fs::write(dir.path().join("2 Adagio.flac"), b"fLaC").unwrap();
        fs::write(dir.path().join("1 Overture.flac"), b"fLaC").unwrap();

        let listing = svc
            .list_dir(dir.path(), std::slice::from_ref(&vol))
            .unwrap();
        let names: Vec<&str> = listing.entries.iter().map(|e| e.name.as_str()).collect();

        // Non-system non-empty music dirs come first in natural order (including non-empty Recordings)
        assert_eq!(
            &names[0..7],
            &["CD1", "CD2", "CD10", "Recordings", "第1辑", "第2辑", "第10辑"]
        );
        // Empty non-system user dir comes ahead of OS system dirs
        assert_eq!(names[7], "AAA_EmptyAlbum");
        // Files come last in natural numeric order
        assert_eq!(
            &names[names.len() - 3..],
            &["1 Overture.flac", "2 Adagio.flac", "10 Finale.flac"]
        );

        let find = |n: &str| listing.entries.iter().find(|e| e.name == n).unwrap();
        assert!(!find("CD1").is_system_dir);
        assert!(find("CD1").has_playable_media);
        assert!(!find("Recordings").is_system_dir);
        assert!(find("Recordings").has_playable_media);
        assert!(!find("AAA_EmptyAlbum").is_system_dir);
        assert!(!find("AAA_EmptyAlbum").has_playable_media);

        assert!(find("Android").is_system_dir);
        assert!(!find("Android").has_playable_media);
        assert!(find("LOST.DIR").is_system_dir);
        assert!(!find("LOST.DIR").has_playable_media);
        assert!(find("System Volume Information").is_system_dir);
        assert!(find("$RECYCLE.BIN").is_system_dir);
        assert!(find(".Trash-1000").is_system_dir);
        assert!(find(".Spotlight-V100").is_system_dir);
        assert!(find(".fseventsd").is_system_dir);
        assert!(find("DCIM").is_system_dir);
        assert!(find("DCIM").has_playable_media);
        assert!(find("Alarms").is_system_dir);
        assert!(find("Audiobooks").is_system_dir);
        assert!(find("Documents").is_system_dir);

        // Verify camelCase JSON wire contract (`isSystemDir`, `hasPlayableMedia`)
        let json_val = serde_json::to_value(find("Android")).unwrap();
        assert_eq!(json_val["isSystemDir"], serde_json::json!(true));
        assert_eq!(json_val["hasPlayableMedia"], serde_json::json!(false));

        // Nested subfolder named `Pictures` inside an album is NOT treated as root system boilerplate
        let nested_pics = dir.path().join("CD1").join("Pictures");
        fs::create_dir_all(&nested_pics).unwrap();
        let sub = svc
            .list_dir(&dir.path().join("CD1"), std::slice::from_ref(&vol))
            .unwrap();
        let nested_entry = sub.entries.iter().find(|e| e.name == "Pictures").unwrap();
        assert!(!nested_entry.is_system_dir);
    }
}
