use std::collections::{BTreeMap, HashSet};
use std::fs::{self, File};
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use encoding_rs::{GB18030, SHIFT_JIS};
use crate::SafeRegex;
use regex::Regex;
use tracing::{debug, info, warn};
use walkdir::WalkDir;

use crate::error::{AppError, AppResult};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Small 64 KiB streaming I/O buffer for 4GB RAM Android DAP safety.
const EXTRACT_IO_BUF_SIZE: usize = 64 * 1024;

/// Free-space safety margin required before extraction (`estimated_bytes * 1.15`).
pub const EXTRACT_DISK_MARGIN_NUM: u128 = 115;
pub const EXTRACT_DISK_MARGIN_DEN: u128 = 100;

/// Built-in Hi-Res archive password ring tried automatically after any user-supplied password.
pub const DEFAULT_ARCHIVE_PASSWORDS: &[&str] = &[
    "hr.cnhifi.net",
    "www.cnhifi.net",
    "cnhifi.net",
    "cnhifi",
];

/// Common localized prefixes pasted alongside archive passwords from forum posts/notes.
const PASSWORD_LABEL_PREFIXES: &[&str] = &[
    "解压密码：",
    "解压密码:",
    "解壓密碼：",
    "解壓密碼:",
    "压缩包密码：",
    "压缩包密码:",
    "压缩密码：",
    "压缩密码:",
    "密码：",
    "密码:",
    "密碼：",
    "密碼:",
    "提取码：",
    "提取码:",
    "提取碼：",
    "提取碼:",
    "password：",
    "password:",
    "passwd：",
    "passwd:",
    "pwd：",
    "pwd:",
    "pass：",
    "pass:",
];

/// Clean user-pasted archive password strings by stripping common label prefixes
/// (`"解压密码："`, `"密码:"`, `"提取码:"`, etc.), wrapping quotes/brackets, and
/// leading/trailing whitespace.
pub fn sanitize_archive_password(raw: &str) -> String {
    let mut s = raw
        .trim_matches(|c: char| c.is_whitespace() || c == '\u{3000}' || c == '\u{FEFF}')
        .to_string();

    loop {
        let mut changed = false;

        // 1. Strip known label prefixes (case-insensitive for ASCII prefixes)
        let s_lower = s.to_lowercase();
        for prefix in PASSWORD_LABEL_PREFIXES {
            if s_lower.starts_with(prefix) {
                let prefix_chars = prefix.chars().count();
                s = s
                    .chars()
                    .skip(prefix_chars)
                    .collect::<String>()
                    .trim_matches(|c: char| c.is_whitespace() || c == '\u{3000}' || c == '\u{FEFF}')
                    .to_string();
                changed = true;
                break;
            }
        }

        // 2. Strip matching outer quotes/brackets around the password
        const QUOTE_PAIRS: &[(char, char)] = &[
            ('"', '"'),
            ('\'', '\''),
            ('`', '`'),
            ('“', '”'),
            ('‘', '’'),
            ('「', '」'),
            ('『', '』'),
            ('【', '】'),
            ('[', ']'),
        ];
        if s.chars().count() >= 2 {
            let first = s.chars().next();
            let last = s.chars().last();
            if let (Some(f), Some(l)) = (first, last) {
                if QUOTE_PAIRS.contains(&(f, l)) {
                    let inner: String = s
                        .chars()
                        .skip(1)
                        .take(s.chars().count() - 2)
                        .collect();
                    s = inner
                        .trim_matches(|c: char| {
                            c.is_whitespace() || c == '\u{3000}' || c == '\u{FEFF}'
                        })
                        .to_string();
                    changed = true;
                }
            }
        }

        if !changed {
            break;
        }
    }

    s.trim_matches(|c: char| c.is_whitespace() || c == '\u{3000}' || c == '\u{FEFF}')
        .to_string()
}

/// Build the deduplicated candidate password ring tried on both outer and nested archives:
/// `[sanitized_user_pw, "hr.cnhifi.net", "www.cnhifi.net", "cnhifi.net", "cnhifi", None]`.
pub fn build_candidate_password_ring(user_password: Option<&str>) -> Vec<Option<String>> {
    build_candidate_password_ring_with_hint(None, user_password)
}

fn build_candidate_password_ring_with_hint(
    priority_hint: Option<&str>,
    user_password: Option<&str>,
) -> Vec<Option<String>> {
    let mut ring: Vec<Option<String>> = Vec::with_capacity(DEFAULT_ARCHIVE_PASSWORDS.len() + 3);
    let mut push_unique = |cand: Option<String>| {
        if !ring.contains(&cand) {
            ring.push(cand);
        }
    };

    if let Some(hint) = priority_hint.map(str::trim).filter(|s| !s.is_empty()) {
        push_unique(Some(hint.to_string()));
    }
    if let Some(raw) = user_password {
        let cleaned = sanitize_archive_password(raw);
        if !cleaned.is_empty() {
            push_unique(Some(cleaned));
        }
    }
    for &default_pw in DEFAULT_ARCHIVE_PASSWORDS {
        push_unique(Some(default_pw.to_string()));
    }
    push_unique(None);
    ring
}

/// Estimate total bytes required on disk to extract `groups`.
/// For single-volume ZIPs we inspect Central Directory uncompressed sizes; for single-volume
/// unencrypted-header 7z archives we inspect the 7z footer header uncompressed sizes; for
/// encrypted-header or multi-volume RAR/7z sets we start with volume sum (and refine via
/// `lib7zz.so l -slt` `Size` metadata prior to extraction).
pub fn estimate_archive_extracted_bytes(groups: &[ArchiveGroup]) -> u64 {
    let mut total: u64 = 0;
    for group in groups {
        let vol_sum: u64 = group
            .all_volumes
            .iter()
            .filter_map(|v| fs::metadata(v).ok().map(|m| m.len()))
            .fold(0u64, u64::saturating_add);

        let mut estimated = vol_sum;
        if group.all_volumes.len() == 1 && group.kind == ArchiveKind::Zip {
            if let Ok(file) = File::open(&group.primary_volume) {
                let reader = BufReader::with_capacity(8192, file);
                if let Ok(mut archive) = zip::ZipArchive::new(reader) {
                    let mut uncompressed = 0u64;
                    for i in 0..archive.len() {
                        if let Ok(raw) = archive.by_index_raw(i) {
                            uncompressed = uncompressed.saturating_add(raw.size());
                        }
                    }
                    estimated = estimated.max(uncompressed);
                }
            }
        } else if group.all_volumes.len() == 1 && group.kind == ArchiveKind::SevenZip {
            if let Ok(file) = File::open(&group.primary_volume) {
                if let Ok(meta) = file.metadata() {
                    if let Ok(reader) = sevenz_rust::SevenZReader::new(
                        file,
                        meta.len(),
                        sevenz_rust::Password::empty(),
                    ) {
                        let uncompressed: u64 = reader
                            .archive()
                            .files
                            .iter()
                            .filter(|e| !e.is_directory())
                            .map(|e| e.size())
                            .fold(0u64, u64::saturating_add);
                        estimated = estimated.max(uncompressed);
                    }
                }
            }
        }
        total = total.saturating_add(estimated);
    }
    total
}

/// Query free disk space available via POSIX `statvfs` (Unix/Android via `libc::statvfs`,
/// no-op `u64::MAX` fallback on Windows).
pub fn get_available_extraction_space(target_dir: &Path) -> AppResult<u64> {
    crate::pipeline::downloader::get_available_disk_space(target_dir)
}

/// Pre-flight `statvfs` free-space guard before extraction (`estimated_bytes * 1.15` margin).
pub fn check_disk_space_for_extraction(target_dir: &Path, estimated_bytes: u64) -> AppResult<()> {
    if estimated_bytes == 0 {
        return Ok(());
    }
    let available = get_available_extraction_space(target_dir)?;
    let required = ((estimated_bytes as u128) * EXTRACT_DISK_MARGIN_NUM)
        .div_ceil(EXTRACT_DISK_MARGIN_DEN);
    if (available as u128) < required {
        let required_bytes = required.min(u64::MAX as u128) as u64;
        return Err(AppError::DiskSpaceInsufficient {
            required_bytes,
            available_bytes: available,
        });
    }
    Ok(())
}

/// Supported Hi-Res and standard audio file extensions used to verify
/// that an extracted directory actually contains playable music before
/// deleting original archives.
pub const AUDIO_EXTENSIONS: &[&str] = &[
    "flac", "wav", "dsf", "dff", "ape", "alac", "m4a", "mp3", "cue", "iso", "wv", "ogg", "opus",
    "aiff", "aif",
];

/// Extensions that use ZIP containers internally and should NOT be treated
/// as disguised music archives when scanning magic bytes.
const IGNORED_ZIP_CONTAINER_EXTS: &[&str] = &["docx", "xlsx", "pptx", "epub", "odt", "jar", "apk"];

static PART_RAR_RE: SafeRegex =
    SafeRegex::new(|| Regex::new(r"(?i)^(?P<stem>.+)\.part(?P<num>\d+)\.rar$").ok());
static LEGACY_RAR_PART_RE: SafeRegex =
    SafeRegex::new(|| Regex::new(r"(?i)^(?P<stem>.+)\.r(?P<num>\d{2,3})$").ok());
static NUMBERED_SPLIT_RE: SafeRegex =
    SafeRegex::new(|| Regex::new(r"(?i)^(?P<stem>.+)\.(?P<num>\d{3})$").ok());
static ZIP_SPLIT_RE: SafeRegex =
    SafeRegex::new(|| Regex::new(r"(?i)^(?P<stem>.+)\.z(?P<num>\d{2,3})$").ok());
static PROGRESS_PCT_RE: SafeRegex = SafeRegex::new(|| Regex::new(r"(?:^|\s)(\d{1,3})%").ok());
static DRIVE_PREFIX_RE: SafeRegex = SafeRegex::new(|| Regex::new(r"^[A-Za-z]:").ok());

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArchiveKind {
    Zip,
    Rar,
    SevenZip,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchiveGroup {
    pub primary_volume: PathBuf,
    pub all_volumes: Vec<PathBuf>,
    pub kind: ArchiveKind,
}

#[derive(Debug, Clone)]
pub struct ArchiveEntryInfo {
    pub path: String,
    pub is_dir: bool,
    pub encrypted: bool,
    pub uncompressed_size: u64,
    pub characteristics: String,
}

#[derive(Debug, Clone)]
pub struct ExtractionOptions {
    pub archive_dir: PathBuf,
    pub target_root_dir: PathBuf,
    pub folder_template: String,
    pub artist: String,
    pub album: String,
    pub format_badge: String,
    pub password: Option<String>,
    pub auto_delete_archives: bool,
    /// Android `ApplicationInfo.nativeLibraryDir` containing `lib7zz.so` (r-xp W^X safe),
    /// or optional host tool directory during desktop unit testing.
    pub native_lib_dir: Option<PathBuf>,
    /// Optional track names selected by the user; when non-empty, only matching audio tracks
    /// are kept (companion files like covers/CUE/booklets are always preserved).
    pub selected_track_names: Option<Vec<String>>,
    /// When true (e.g. partial single-track downloads), merge into existing album folder rather
    /// than creating `Album (2)` duplicates.
    pub merge_existing_output: bool,
    /// Optional cooperative cancellation flag polled during extraction (including every 80ms
    /// while `lib7zz.so` is running) so cancelling/deleting a task kills `lib7zz.so` immediately.
    pub cancel_flag: Option<Arc<AtomicBool>>,
}

#[inline]
fn is_cancelled(cancel_flag: Option<&AtomicBool>) -> bool {
    cancel_flag.is_some_and(|flag| flag.load(Ordering::Acquire))
}

#[inline]
fn is_internal_extract_temp_dir_name(name: &str) -> bool {
    name.starts_with("_hiresdesk_staging_") || name.starts_with("_hiresdesk_pwtry_")
}

/// RAII guard ensuring temporary staging / password-attempt directories are atomically removed
/// on early return, cancellation, wrong-password retry, I/O error, or panic.
struct TempDirCleanupGuard {
    path: PathBuf,
    armed: bool,
}

impl TempDirCleanupGuard {
    fn new(path: PathBuf) -> Self {
        Self { path, armed: true }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for TempDirCleanupGuard {
    fn drop(&mut self) {
        if self.armed && self.path.exists() {
            let _ = fs::remove_dir_all(&self.path);
        }
    }
}

/// Remove stale `_hiresdesk_staging_*` and `_hiresdesk_pwtry_*` directories under `dir`
/// left behind by prior crashed or killed extraction runs.
pub fn sweep_stale_extract_temp_dirs(dir: &Path) -> usize {
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    let mut removed = 0usize;
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if is_internal_extract_temp_dir_name(name) && fs::remove_dir_all(&path).is_ok() {
            info!("Swept stale extraction temp dir: {}", path.display());
            removed += 1;
        }
    }
    removed
}

#[derive(Debug, Clone)]
pub struct ExtractionResult {
    pub output_dir: PathBuf,
    pub extracted_archives: Vec<PathBuf>,
    pub deleted_archives: Vec<PathBuf>,
    pub audio_file_count: usize,
}

/// Locate the Android 10-14 W^X-safe `lib7zz.so` executable inside `native_lib_dir`,
/// falling back to standard host `7zz` / `7z` / `7z.exe` paths for unit tests.
pub fn find_7z_executable(native_lib_dir: Option<&Path>) -> AppResult<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();

    if let Some(dir) = native_lib_dir {
        candidates.push(dir.join("lib7zz.so"));
        candidates.push(dir.join("7zz"));
        candidates.push(dir.join("7zzs"));
        candidates.push(dir.join("7z"));
        candidates.push(dir.join("7z.exe"));
    }

    if let Ok(env_path) = std::env::var("HIRES_7Z_PATH") {
        let trimmed = env_path.trim();
        if !trimmed.is_empty() {
            candidates.push(PathBuf::from(trimmed));
        }
    }

    if let Ok(exe_path) = std::env::current_exe() {
        if let Some(exe_dir) = exe_path.parent() {
            candidates.push(exe_dir.join("lib7zz.so"));
            candidates.push(exe_dir.join("7zz"));
            candidates.push(exe_dir.join("7z"));
            candidates.push(exe_dir.join("7z.exe"));
        }
    }

    #[cfg(windows)]
    {
        candidates.push(PathBuf::from(r"C:\Program Files\7-Zip\7z.exe"));
        candidates.push(PathBuf::from(r"C:\Program Files (x86)\7-Zip\7z.exe"));
    }

    for candidate in candidates {
        if candidate.is_file() {
            debug!("Found 7z extractor binary at {}", candidate.display());
            return Ok(candidate);
        }
    }

    if let Ok(path_var) = std::env::var("PATH") {
        let names: &[&str] = if cfg!(windows) {
            &["7z.exe", "7zz.exe", "7z", "7zz"]
        } else {
            &["lib7zz.so", "7zz", "7zzs", "7z"]
        };
        for dir in std::env::split_paths(&path_var) {
            for name in names {
                let candidate = dir.join(name);
                if candidate.is_file() {
                    return Ok(candidate);
                }
            }
        }
    }

    Err(AppError::ExternalTool(
        "未找到 lib7zz.so（已检查 nativeLibraryDir 与系统 7z 路径）".to_string(),
    ))
}

/// Detect archive kind from file header magic bytes:
/// - ZIP: `50 4B 03 04` / `50 4B 05 06` / `50 4B 07 08`
/// - RAR (v4/v5): `52 61 72 21` (`Rar!`)
/// - 7z: `37 7A BC AF 27 1C`
pub fn detect_archive_magic(path: &Path) -> Option<ArchiveKind> {
    let mut file = File::open(path).ok()?;
    let mut header = [0u8; 8];
    let n = file.read(&mut header).ok()?;
    if n < 4 {
        return None;
    }

    if header[0..4] == [0x50, 0x4B, 0x03, 0x04]
        || header[0..4] == [0x50, 0x4B, 0x05, 0x06]
        || header[0..4] == [0x50, 0x4B, 0x07, 0x08]
    {
        return Some(ArchiveKind::Zip);
    }

    if header[0..4] == [0x52, 0x61, 0x72, 0x21] {
        return Some(ArchiveKind::Rar);
    }

    if n >= 6 && header[0..6] == [0x37, 0x7A, 0xBC, 0xAF, 0x27, 0x1C] {
        return Some(ArchiveKind::SevenZip);
    }
    if header[0..4] == [0x37, 0x7A, 0xBC, 0xAF] {
        return Some(ArchiveKind::SevenZip);
    }

    None
}

fn kind_from_extension(path: &Path) -> Option<ArchiveKind> {
    let ext = path.extension()?.to_string_lossy().to_ascii_lowercase();
    match ext.as_str() {
        "zip" => Some(ArchiveKind::Zip),
        "rar" => Some(ArchiveKind::Rar),
        "7z" => Some(ArchiveKind::SevenZip),
        _ => None,
    }
}

fn is_ignored_temp_or_doc(path: &Path) -> bool {
    let name_lower = path
        .file_name()
        .map(|s| s.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();

    if name_lower.ends_with(".part")
        || name_lower.ends_with(".meta.json")
        || name_lower.ends_with(".seg.json")
    {
        return true;
    }

    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        let ext_lower = ext.to_ascii_lowercase();
        if IGNORED_ZIP_CONTAINER_EXTS.contains(&ext_lower.as_str()) {
            return true;
        }
    }

    false
}

/// Discover and group all archives (including multi-volume sets and disguised
/// extensions detected via magic bytes) under `dir`.
pub fn discover_archive_groups(dir: &Path) -> AppResult<Vec<ArchiveGroup>> {
    if !dir.exists() {
        return Ok(Vec::new());
    }

    let mut files_by_dir: BTreeMap<PathBuf, Vec<PathBuf>> = BTreeMap::new();
    for entry in WalkDir::new(dir)
        .follow_links(false)
        .into_iter()
        .filter_entry(|e| {
            if e.depth() == 0 {
                return true;
            }
            let ft = e.file_type();
            if ft.is_symlink() {
                return false;
            }
            if ft.is_dir() {
                if let Some(name) = e.file_name().to_str() {
                    if is_internal_extract_temp_dir_name(name) {
                        return false;
                    }
                }
            }
            true
        })
        .filter_map(|e| e.ok())
    {
        if !entry.file_type().is_symlink() && entry.file_type().is_file() {
            let p = entry.path().to_path_buf();
            if is_ignored_temp_or_doc(&p) {
                continue;
            }
            if let Some(parent) = p.parent() {
                files_by_dir.entry(parent.to_path_buf()).or_default().push(p);
            }
        }
    }

    let mut groups: Vec<ArchiveGroup> = Vec::new();

    for (_parent, mut files) in files_by_dir {
        files.sort();
        let mut consumed: HashSet<PathBuf> = HashSet::new();

        // 1. Modern RAR split volumes: `<stem>.part1.rar`, `<stem>.part01.rar`, `<stem>.part001.rar`
        let mut rar_part_sets: BTreeMap<String, Vec<(u32, PathBuf)>> = BTreeMap::new();
        for f in &files {
            if let Some(fname) = f.file_name().and_then(|s| s.to_str()) {
                if let Some(caps) = PART_RAR_RE.captures(fname) {
                    let stem = caps["stem"].to_ascii_lowercase();
                    let num: u32 = caps["num"].parse().unwrap_or(u32::MAX);
                    rar_part_sets.entry(stem).or_default().push((num, f.clone()));
                }
            }
        }
        for (_stem, mut parts) in rar_part_sets {
            parts.sort_by_key(|(num, p)| (*num, p.clone()));
            let primary = parts
                .iter()
                .find(|(num, _)| *num == 1)
                .unwrap_or(&parts[0])
                .1
                .clone();
            let all_volumes: Vec<PathBuf> = parts.into_iter().map(|(_, p)| p).collect();
            for v in &all_volumes {
                consumed.insert(v.clone());
            }
            groups.push(ArchiveGroup {
                primary_volume: primary,
                all_volumes,
                kind: ArchiveKind::Rar,
            });
        }

        // 2. Numbered split volumes: `<stem>.7z.001`, `<stem>.zip.001`, `<stem>.rar.001`, `<stem>.001`
        let mut numbered_sets: BTreeMap<String, Vec<(u32, PathBuf)>> = BTreeMap::new();
        for f in &files {
            if consumed.contains(f) {
                continue;
            }
            if let Some(fname) = f.file_name().and_then(|s| s.to_str()) {
                if let Some(caps) = NUMBERED_SPLIT_RE.captures(fname) {
                    let stem = caps["stem"].to_ascii_lowercase();
                    let num: u32 = caps["num"].parse().unwrap_or(u32::MAX);
                    numbered_sets.entry(stem).or_default().push((num, f.clone()));
                }
            }
        }
        for (stem, mut parts) in numbered_sets {
            parts.sort_by_key(|(num, p)| (*num, p.clone()));
            let primary = parts
                .iter()
                .find(|(num, _)| *num == 1)
                .unwrap_or(&parts[0])
                .1
                .clone();

            let kind = if let Some(k) = detect_archive_magic(&primary) {
                Some(k)
            } else if stem.ends_with(".7z") {
                Some(ArchiveKind::SevenZip)
            } else if stem.ends_with(".zip") {
                Some(ArchiveKind::Zip)
            } else if stem.ends_with(".rar") {
                Some(ArchiveKind::Rar)
            } else {
                None
            };

            if let Some(kind) = kind {
                let all_volumes: Vec<PathBuf> = parts.into_iter().map(|(_, p)| p).collect();
                for v in &all_volumes {
                    consumed.insert(v.clone());
                }
                groups.push(ArchiveGroup {
                    primary_volume: primary,
                    all_volumes,
                    kind,
                });
            }
        }

        // 3. Split ZIP volumes: `<stem>.zip` + `<stem>.z01`, `<stem>.z02`, ...
        let mut zip_split_parts: BTreeMap<String, Vec<PathBuf>> = BTreeMap::new();
        for f in &files {
            if consumed.contains(f) {
                continue;
            }
            if let Some(fname) = f.file_name().and_then(|s| s.to_str()) {
                if let Some(caps) = ZIP_SPLIT_RE.captures(fname) {
                    let stem = caps["stem"].to_ascii_lowercase();
                    zip_split_parts.entry(stem).or_default().push(f.clone());
                }
            }
        }
        for (stem, zparts) in zip_split_parts {
            let matching_zip = files.iter().find(|f| {
                !consumed.contains(*f)
                    && f.file_name()
                        .and_then(|s| s.to_str())
                        .map(|n| n.to_ascii_lowercase() == format!("{stem}.zip"))
                        .unwrap_or(false)
            });

            if let Some(zip_file) = matching_zip.cloned() {
                let mut all_volumes = zparts;
                all_volumes.push(zip_file.clone());
                all_volumes.sort();
                for v in &all_volumes {
                    consumed.insert(v.clone());
                }
                groups.push(ArchiveGroup {
                    primary_volume: zip_file,
                    all_volumes,
                    kind: ArchiveKind::Zip,
                });
            }
        }

        // 4. Legacy RAR split volumes: `<stem>.rar` + `<stem>.r00`, `<stem>.r01`, ...
        let mut legacy_rar_parts: BTreeMap<String, Vec<PathBuf>> = BTreeMap::new();
        for f in &files {
            if consumed.contains(f) {
                continue;
            }
            if let Some(fname) = f.file_name().and_then(|s| s.to_str()) {
                if let Some(caps) = LEGACY_RAR_PART_RE.captures(fname) {
                    let stem = caps["stem"].to_ascii_lowercase();
                    legacy_rar_parts.entry(stem).or_default().push(f.clone());
                }
            }
        }
        for (stem, rparts) in legacy_rar_parts {
            let matching_rar = files.iter().find(|f| {
                !consumed.contains(*f)
                    && f.file_name()
                        .and_then(|s| s.to_str())
                        .map(|n| n.to_ascii_lowercase() == format!("{stem}.rar"))
                        .unwrap_or(false)
            });

            if let Some(rar_file) = matching_rar.cloned() {
                let mut all_volumes = rparts;
                all_volumes.push(rar_file.clone());
                all_volumes.sort();
                for v in &all_volumes {
                    consumed.insert(v.clone());
                }
                groups.push(ArchiveGroup {
                    primary_volume: rar_file,
                    all_volumes,
                    kind: ArchiveKind::Rar,
                });
            }
        }

        // 5. Standalone archives (by magic bytes OR extension)
        for f in &files {
            if consumed.contains(f) {
                continue;
            }
            let magic = detect_archive_magic(f);
            let ext_kind = kind_from_extension(f);

            if let Some(kind) = magic.or(ext_kind) {
                consumed.insert(f.clone());
                groups.push(ArchiveGroup {
                    primary_volume: f.clone(),
                    all_volumes: vec![f.clone()],
                    kind,
                });
            }
        }
    }

    groups.sort_by(|a, b| a.primary_volume.cmp(&b.primary_volume));
    Ok(groups)
}

/// Validate a single archive member path against Zip-Slip / path traversal attacks.
pub fn validate_archive_entry_path(entry_path: &str) -> Result<(), String> {
    if entry_path.is_empty() {
        return Ok(());
    }
    if entry_path.contains('\0') {
        return Err(format!("非法空字符路径: {entry_path:?}"));
    }
    if entry_path.starts_with('/') || entry_path.starts_with('\\') {
        return Err(format!("拒绝绝对或 UNC 路径（Zip-Slip 防护）: {entry_path}"));
    }
    if DRIVE_PREFIX_RE.is_match(entry_path) {
        return Err(format!("拒绝包含驱动器盘符的路径（Zip-Slip 防护）: {entry_path}"));
    }

    let mut depth: i32 = 0;
    for segment in entry_path.split(['/', '\\']) {
        if segment.is_empty() || segment == "." {
            continue;
        }
        if segment == ".." {
            return Err(format!(
                "拒绝包含上级目录穿越的路径（Zip-Slip 防护）: {entry_path}"
            ));
        }
        if DRIVE_PREFIX_RE.is_match(segment) {
            return Err(format!(
                "拒绝包含驱动器前缀的路径片段（Zip-Slip 防护）: {entry_path}"
            ));
        }
        depth += 1;
    }

    if depth < 0 {
        return Err(format!("路径层级越界（Zip-Slip 防护）: {entry_path}"));
    }

    let p = Path::new(entry_path);
    if p.is_absolute() {
        return Err(format!("拒绝绝对路径（Zip-Slip 防护）: {entry_path}"));
    }
    for comp in p.components() {
        match comp {
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(format!("拒绝危险路径组件（Zip-Slip 防护）: {entry_path}"));
            }
            _ => {}
        }
    }

    Ok(())
}

/// Join a validated relative archive path onto `base_dir` safely across `/` and `\`.
fn safe_join_archive_path(base_dir: &Path, entry_path: &str) -> AppResult<PathBuf> {
    validate_archive_entry_path(entry_path).map_err(AppError::SecurityViolation)?;
    let mut out = base_dir.to_path_buf();
    for seg in entry_path.split(['/', '\\']) {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            return Err(AppError::SecurityViolation(format!(
                "拒绝包含上级目录穿越的路径: {entry_path}"
            )));
        }
        out.push(sanitize_windows_filename(seg));
    }
    Ok(out)
}

/// Parse `lib7zz.so l -slt` / `7z l -slt` output into structured archive entry metadata.
pub fn parse_7z_slt_output(stdout: &str) -> Vec<ArchiveEntryInfo> {
    let mut entries = Vec::new();
    let mut in_entries = false;
    let mut cur_path: Option<String> = None;
    let mut cur_is_dir = false;
    let mut cur_encrypted = false;
    let mut cur_uncompressed_size: u64 = 0;
    let mut cur_characteristics = String::new();

    let flush_current = |entries: &mut Vec<ArchiveEntryInfo>,
                         cur_path: &mut Option<String>,
                         cur_is_dir: &mut bool,
                         cur_encrypted: &mut bool,
                         cur_uncompressed_size: &mut u64,
                         cur_characteristics: &mut String| {
        if let Some(path) = cur_path.take() {
            entries.push(ArchiveEntryInfo {
                path,
                is_dir: *cur_is_dir,
                encrypted: *cur_encrypted,
                uncompressed_size: *cur_uncompressed_size,
                characteristics: std::mem::take(cur_characteristics),
            });
        }
        *cur_is_dir = false;
        *cur_encrypted = false;
        *cur_uncompressed_size = 0;
    };

    for raw_line in stdout.lines() {
        let line = raw_line.trim_end_matches('\r');
        if line == "----------" {
            in_entries = true;
            continue;
        }
        if !in_entries {
            continue;
        }
        if line.trim().is_empty() {
            flush_current(
                &mut entries,
                &mut cur_path,
                &mut cur_is_dir,
                &mut cur_encrypted,
                &mut cur_uncompressed_size,
                &mut cur_characteristics,
            );
            continue;
        }
        if let Some((key, val)) = line.split_once(" = ") {
            match key {
                "Path" => cur_path = Some(val.to_string()),
                "Folder" => cur_is_dir = val == "+",
                "Size" => cur_uncompressed_size = val.trim().parse::<u64>().unwrap_or(0),
                "Encrypted" => cur_encrypted = val == "+",
                "Characteristics" => cur_characteristics = val.to_string(),
                _ => {}
            }
        }
    }

    flush_current(
        &mut entries,
        &mut cur_path,
        &mut cur_is_dir,
        &mut cur_encrypted,
        &mut cur_uncompressed_size,
        &mut cur_characteristics,
    );

    entries
}

/// Complete IBM / OEM Code Page 437 high-byte mapping (`0x80..=0xFF`), used by static
/// Linux/Android `lib7zz.so` builds lacking `/usr/lib64/gconv/CP936.so` when decoding
/// legacy DOS/Windows non-UTF-8 (GBK/CP936) ZIP entry headers.
pub const CP437_HIGH_TABLE: [char; 128] = [
    // 0x80..=0x8F
    '\u{00C7}', '\u{00FC}', '\u{00E9}', '\u{00E2}', '\u{00E4}', '\u{00E0}', '\u{00E5}', '\u{00E7}',
    '\u{00EA}', '\u{00EB}', '\u{00E8}', '\u{00EF}', '\u{00EE}', '\u{00EC}', '\u{00C4}', '\u{00C5}',
    // 0x90..=0x9F
    '\u{00C9}', '\u{00E6}', '\u{00C6}', '\u{00F4}', '\u{00F6}', '\u{00F2}', '\u{00FB}', '\u{00F9}',
    '\u{00FF}', '\u{00D6}', '\u{00DC}', '\u{00A2}', '\u{00A3}', '\u{00A5}', '\u{20A7}', '\u{0192}',
    // 0xA0..=0xAF
    '\u{00E1}', '\u{00ED}', '\u{00F3}', '\u{00FA}', '\u{00F1}', '\u{00D1}', '\u{00AA}', '\u{00BA}',
    '\u{00BF}', '\u{2310}', '\u{00AC}', '\u{00BD}', '\u{00BC}', '\u{00A1}', '\u{00AB}', '\u{00BB}',
    // 0xB0..=0xBF
    '\u{2591}', '\u{2592}', '\u{2593}', '\u{2502}', '\u{2524}', '\u{2561}', '\u{2562}', '\u{2556}',
    '\u{2555}', '\u{2563}', '\u{2551}', '\u{2557}', '\u{255D}', '\u{255C}', '\u{255B}', '\u{2510}',
    // 0xC0..=0xCF
    '\u{2514}', '\u{2534}', '\u{252C}', '\u{251C}', '\u{2500}', '\u{253C}', '\u{255E}', '\u{255F}',
    '\u{255A}', '\u{2554}', '\u{2569}', '\u{2566}', '\u{2560}', '\u{2550}', '\u{256C}', '\u{2567}',
    // 0xD0..=0xDF
    '\u{2568}', '\u{2564}', '\u{2565}', '\u{2559}', '\u{2558}', '\u{2552}', '\u{2553}', '\u{256B}',
    '\u{256A}', '\u{2518}', '\u{250C}', '\u{2588}', '\u{2584}', '\u{258C}', '\u{2590}', '\u{2580}',
    // 0xE0..=0xEF
    '\u{03B1}', '\u{00DF}', '\u{0393}', '\u{03C0}', '\u{03A3}', '\u{03C3}', '\u{00B5}', '\u{03C4}',
    '\u{03A6}', '\u{0398}', '\u{03A9}', '\u{03B4}', '\u{221E}', '\u{03C6}', '\u{03B5}', '\u{2229}',
    // 0xF0..=0xFF
    '\u{2261}', '\u{00B1}', '\u{2265}', '\u{2264}', '\u{2320}', '\u{2321}', '\u{00F7}', '\u{2248}',
    '\u{00B0}', '\u{2219}', '\u{00B7}', '\u{221A}', '\u{207F}', '\u{00B2}', '\u{25A0}', '\u{00A0}',
];

/// Reverse a single Unicode character produced by OEM CP437 decoding back into its original byte.
#[inline]
pub fn cp437_char_to_byte(ch: char) -> Option<u8> {
    let code = ch as u32;
    if code <= 0x7F {
        return Some(code as u8);
    }
    for (idx, &mapped) in CP437_HIGH_TABLE.iter().enumerate() {
        if mapped == ch {
            return Some(0x80u8 + (idx as u8));
        }
    }
    // Secondary iconv / Unicode CP437 glyph variant aliases
    match ch {
        '\u{03B2}' => Some(0xE1), // beta variant of sharp-s
        '\u{03BC}' => Some(0xE6), // Greek mu variant of micro sign
        '\u{2126}' => Some(0xEA), // Ohm sign variant of Greek Omega
        '\u{2205}' => Some(0xED), // empty-set variant of phi
        _ => None,
    }
}

#[inline]
fn is_cjk_or_east_asian_char(c: char) -> bool {
    ('\u{4E00}'..='\u{9FFF}').contains(&c)
        || ('\u{3400}'..='\u{4DBF}').contains(&c)
        || ('\u{3040}'..='\u{30FF}').contains(&c)
        || ('\u{AC00}'..='\u{D7AF}').contains(&c)
}

/// Inspect raw ZIP Central Directory headers in pure Rust to detect whether any member
/// stores non-UTF-8 (e.g. GBK / CP936) filename bytes.
pub fn zip_has_non_utf8_entries(archive_path: &Path) -> bool {
    let Ok(file) = File::open(archive_path) else {
        return false;
    };
    let reader = BufReader::with_capacity(8192, file);
    let Ok(mut archive) = zip::ZipArchive::new(reader) else {
        return false;
    };
    for i in 0..archive.len() {
        let Ok(raw) = archive.by_index_raw(i) else {
            continue;
        };
        let name_bytes = raw.name_raw();
        match std::str::from_utf8(name_bytes) {
            Err(_) => return true,
            Ok(s) if s.chars().any(|c| ('\u{0080}'..='\u{009F}').contains(&c)) => return true,
            Ok(_) => {}
        }
    }
    false
}

/// Determine whether a ZIP archive likely uses legacy GBK/CP936 filenames.
pub fn should_use_cp936_for_zip(entries: &[ArchiveEntryInfo]) -> bool {
    for entry in entries {
        let has_utf8_flag = entry
            .characteristics
            .to_ascii_uppercase()
            .contains("UTF8");
        if has_utf8_flag {
            continue;
        }

        #[cfg(target_os = "android")]
        if !entry.path.is_ascii() {
            return true;
        }

        let has_cjk = entry.path.chars().any(is_cjk_or_east_asian_char);
        let has_mojibake = entry.path.chars().any(|c| {
            c == '\u{FFFD}'
                || (!has_cjk
                    && ((c as u32) > 0x7F)
                    && (cp437_char_to_byte(c).is_some() || ('\u{0080}'..='\u{00FF}').contains(&c)))
        });
        if has_mojibake {
            return true;
        }

        if !entry.path.is_ascii() && !entry.characteristics.is_empty() && !has_cjk {
            return true;
        }
    }
    false
}

/// Detect whether extractor output/error indicates a wrong or missing archive password.
pub fn is_wrong_password_output(stdout: &str, stderr: &str) -> bool {
    let combined = format!("{}\n{}", stderr, stdout).to_ascii_lowercase();
    combined.contains("wrong password")
        || combined.contains("data error in encrypted file")
        || combined.contains("crc failed in encrypted file")
        || combined.contains("checksum error in the encrypted")
        || combined.contains("can not open encrypted archive")
        || combined.contains("cannot open encrypted archive")
        || combined.contains("enter password")
        || combined.contains("password required")
        || combined.contains("passwordrequired")
        || combined.contains("invalid password")
        || combined.contains("incorrect password")
        || combined.contains("bad password")
        || combined.contains("maybe bad password")
        || combined.contains("maybebadpassword")
}

/// Inspect archive entries with `lib7zz.so l -slt` and validate every entry path
/// against Zip-Slip traversal before extraction starts.
pub fn inspect_and_validate_archive(
    seven_z: &Path,
    archive_path: &Path,
    password: Option<&str>,
) -> AppResult<Vec<ArchiveEntryInfo>> {
    inspect_and_validate_archive_cancellable(seven_z, archive_path, password, None)
}

fn inspect_and_validate_archive_cancellable(
    seven_z: &Path,
    archive_path: &Path,
    password: Option<&str>,
    cancel_flag: Option<&AtomicBool>,
) -> AppResult<Vec<ArchiveEntryInfo>> {
    if is_cancelled(cancel_flag) {
        return Err(AppError::Cancelled);
    }

    let mut cmd = Command::new(seven_z);
    cmd.arg("l")
        .arg("-slt")
        .arg("-sccUTF-8")
        .arg(format!("-p{}", password.unwrap_or("")))
        .arg("--")
        .arg(archive_path)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);

    let mut child = cmd.spawn().map_err(|e| {
        AppError::ExternalTool(format!(
            "启动 lib7zz.so 列表检查失败 ({}): {e}",
            archive_path.display()
        ))
    })?;

    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();

    let stdout_handle = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut out) = stdout_pipe {
            let _ = out.read_to_end(&mut buf);
        }
        buf
    });
    let stderr_handle = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut err) = stderr_pipe {
            let _ = err.read_to_end(&mut buf);
        }
        buf
    });

    let status = loop {
        if is_cancelled(cancel_flag) {
            let _ = child.kill();
            let _ = child.wait();
            let _ = stdout_handle.join();
            let _ = stderr_handle.join();
            return Err(AppError::Cancelled);
        }
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) => std::thread::sleep(Duration::from_millis(80)),
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = stdout_handle.join();
                let _ = stderr_handle.join();
                return Err(AppError::ExternalTool(format!(
                    "等待 lib7zz.so 列表检查退出失败 ({}): {e}",
                    archive_path.display()
                )));
            }
        }
    };

    let stdout_bytes = stdout_handle.join().unwrap_or_default();
    let stderr_bytes = stderr_handle.join().unwrap_or_default();
    if is_cancelled(cancel_flag) {
        return Err(AppError::Cancelled);
    }

    let stdout = String::from_utf8_lossy(&stdout_bytes).to_string();
    let stderr = String::from_utf8_lossy(&stderr_bytes).to_string();

    if !status.success() {
        if is_wrong_password_output(&stdout, &stderr) {
            return Err(AppError::WrongArchivePassword(format!(
                "压缩包 {} 需要正确的解压密码",
                archive_path.display()
            )));
        }
        return Err(AppError::ExternalTool(format!(
            "lib7zz.so 检查压缩包失败 ({}): {}",
            archive_path.display(),
            stderr.trim()
        )));
    }

    let entries = parse_7z_slt_output(&stdout);

    for entry in &entries {
        if let Err(reason) = validate_archive_entry_path(&entry.path) {
            return Err(AppError::SecurityViolation(reason));
        }
    }

    Ok(entries)
}

/// Primary extractor: execute `<native_lib_dir>/lib7zz.so x -y -bsp1 -p<pwd> -o<out> <archive>`
/// with live progress parsing and 80ms cancellation polling so `lib7zz.so` is killed immediately
/// when a task is cancelled or deleted.
pub fn extract_archive_with_7z<F>(
    seven_z: &Path,
    archive_path: &Path,
    staging_dir: &Path,
    password: Option<&str>,
    use_cp936: bool,
    cancel_flag: Option<&AtomicBool>,
    mut on_progress: F,
) -> AppResult<()>
where
    F: FnMut(f64),
{
    if is_cancelled(cancel_flag) {
        return Err(AppError::Cancelled);
    }
    fs::create_dir_all(staging_dir)?;

    let run_once = |with_cp936: bool, cb: &mut F| -> AppResult<()> {
        if is_cancelled(cancel_flag) {
            return Err(AppError::Cancelled);
        }

        let mut cmd = Command::new(seven_z);
        cmd.arg("x")
            .arg("-y")
            .arg("-bsp1")
            .arg("-sccUTF-8")
            .arg(format!("-p{}", password.unwrap_or("")));

        if with_cp936 {
            cmd.arg("-mcp=936");
        }

        let mut out_arg = std::ffi::OsString::from("-o");
        out_arg.push(staging_dir.as_os_str());

        cmd.arg(out_arg)
            .arg("--")
            .arg(archive_path)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        #[cfg(windows)]
        cmd.creation_flags(CREATE_NO_WINDOW);

        let mut child = cmd.spawn().map_err(|e| {
            AppError::ExternalTool(format!(
                "启动 lib7zz.so 解压失败 ({}): {e}",
                archive_path.display()
            ))
        })?;

        let stdout_pipe = child.stdout.take();
        let stderr_pipe = child.stderr.take();

        let latest_pct = Arc::new(AtomicU64::new(u64::MAX));
        let latest_pct_clone = Arc::clone(&latest_pct);
        let stdout_buf = Arc::new(Mutex::new(String::new()));
        let stdout_clone = Arc::clone(&stdout_buf);
        let stdout_handle = std::thread::spawn(move || {
            let mut stdout_accum = String::new();
            if let Some(out) = stdout_pipe {
                let mut reader = BufReader::with_capacity(8192, out);
                let mut chunk = Vec::with_capacity(256);
                let mut byte = [0u8; 1];
                while let Ok(n) = reader.read(&mut byte) {
                    if n == 0 {
                        break;
                    }
                    let b = byte[0];
                    if b == b'\r' || b == b'\n' {
                        if !chunk.is_empty() {
                            let line = String::from_utf8_lossy(&chunk).to_string();
                            if let Some(caps) = PROGRESS_PCT_RE.captures(&line) {
                                if let Ok(pct) = caps[1].parse::<f64>() {
                                    latest_pct_clone
                                        .store(pct.clamp(0.0, 100.0).to_bits(), Ordering::Release);
                                }
                            }
                            if stdout_accum.len() < 16_384 {
                                stdout_accum.push_str(&line);
                                stdout_accum.push('\n');
                            }
                            chunk.clear();
                        }
                    } else {
                        chunk.push(b);
                    }
                }
                if !chunk.is_empty() {
                    let line = String::from_utf8_lossy(&chunk).to_string();
                    if let Some(caps) = PROGRESS_PCT_RE.captures(&line) {
                        if let Ok(pct) = caps[1].parse::<f64>() {
                            latest_pct_clone
                                .store(pct.clamp(0.0, 100.0).to_bits(), Ordering::Release);
                        }
                    }
                    if stdout_accum.len() < 16_384 {
                        stdout_accum.push_str(&line);
                    }
                }
            }
            if let Ok(mut guard) = stdout_clone.lock() {
                *guard = stdout_accum;
            }
        });

        let stderr_buf = Arc::new(Mutex::new(String::new()));
        let stderr_clone = Arc::clone(&stderr_buf);
        let stderr_handle = std::thread::spawn(move || {
            if let Some(mut err) = stderr_pipe {
                let mut text = String::new();
                let _ = err.read_to_string(&mut text);
                if let Ok(mut guard) = stderr_clone.lock() {
                    *guard = text;
                }
            }
        });

        let mut last_emitted_bits: u64 = u64::MAX;
        let status = loop {
            let cur_bits = latest_pct.load(Ordering::Acquire);
            if cur_bits != u64::MAX && cur_bits != last_emitted_bits {
                last_emitted_bits = cur_bits;
                cb(f64::from_bits(cur_bits));
            }
            if is_cancelled(cancel_flag) {
                let _ = child.kill();
                let _ = child.wait();
                let _ = stdout_handle.join();
                let _ = stderr_handle.join();
                return Err(AppError::Cancelled);
            }
            match child.try_wait() {
                Ok(Some(st)) => break st,
                Ok(None) => std::thread::sleep(Duration::from_millis(80)),
                Err(e) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = stdout_handle.join();
                    let _ = stderr_handle.join();
                    return Err(AppError::ExternalTool(format!(
                        "等待 lib7zz.so 退出失败: {e}"
                    )));
                }
            }
        };

        let _ = stdout_handle.join();
        let _ = stderr_handle.join();

        let final_bits = latest_pct.load(Ordering::Acquire);
        if final_bits != u64::MAX && final_bits != last_emitted_bits {
            cb(f64::from_bits(final_bits));
        }

        if is_cancelled(cancel_flag) {
            return Err(AppError::Cancelled);
        }

        let stdout_accum = stdout_buf.lock().map(|g| g.clone()).unwrap_or_default();
        let stderr_text = stderr_buf.lock().map(|g| g.clone()).unwrap_or_default();

        if !status.success() {
            if is_wrong_password_output(&stdout_accum, &stderr_text) {
                return Err(AppError::WrongArchivePassword(format!(
                    "压缩包 {} 解压密码错误或已加密",
                    archive_path.display()
                )));
            }
            let detail = if !stderr_text.trim().is_empty() {
                stderr_text.trim().to_string()
            } else {
                stdout_accum.trim().to_string()
            };
            return Err(AppError::ExternalTool(format!(
                "lib7zz.so 解压失败 (exit={:?}): {}",
                status.code(),
                detail
            )));
        }

        Ok(())
    };

    if use_cp936 {
        match run_once(true, &mut on_progress) {
            Ok(()) => {
                on_progress(100.0);
                return Ok(());
            }
            Err(e @ AppError::WrongArchivePassword(_)) | Err(e @ AppError::Cancelled) => {
                return Err(e);
            }
            Err(err) => {
                debug!(
                    "lib7zz.so with -mcp=936 failed ({err}), retrying without -mcp=936"
                );
            }
        }
    }

    run_once(false, &mut on_progress)?;
    on_progress(100.0);
    Ok(())
}

#[inline]
fn is_fullwidth_kana(c: char) -> bool {
    ('\u{3041}'..='\u{3096}').contains(&c)
        || ('\u{30A1}'..='\u{30FA}').contains(&c)
        || c == '\u{30FC}'
}

#[inline]
fn is_halfwidth_katakana(c: char) -> bool {
    ('\u{FF61}'..='\u{FF9F}').contains(&c)
}

/// Count `(gb2312_pairs, sjis_low_lead_pairs)` in legacy East-Asian filename bytes.
/// Standard GB2312 Hanzi/symbols occupy `0xA1..=0xF7` + `0xA1..=0xFE`, whereas JIS X 0208
/// Hiragana (`0x82`), Katakana (`0x83`), symbols (`0x81`), and all 2,965 Level-1 Kanji
/// (`0x88..=0x98`) occupy lead bytes `0x81..=0x9F` with trail bytes `0x40..=0x7E` / `0x80..=0xFC`.
fn count_gb2312_vs_sjis_lead_pairs(raw_bytes: &[u8]) -> (usize, usize) {
    let mut gb2312_pairs = 0usize;
    let mut sjis_low_lead_pairs = 0usize;
    let mut i = 0usize;
    while i < raw_bytes.len() {
        let b0 = raw_bytes[i];
        if b0 < 0x80 {
            i += 1;
            continue;
        }
        if i + 1 < raw_bytes.len() {
            let b1 = raw_bytes[i + 1];
            if (0xA1..=0xF7).contains(&b0) && (0xA1..=0xFE).contains(&b1) {
                gb2312_pairs += 1;
                i += 2;
                continue;
            }
            if (0x81..=0x9F).contains(&b0)
                && ((0x40..=0x7E).contains(&b1) || (0x80..=0xFC).contains(&b1))
            {
                sjis_low_lead_pairs += 1;
                i += 2;
                continue;
            }
        }
        i += 1;
    }
    (gb2312_pairs, sjis_low_lead_pairs)
}

/// Decode legacy non-UTF-8 East-Asian filename bytes using a Shift-JIS vs GB18030 kana heuristic,
/// returning `(decoded, had_errors)`. Avoids misclassifying standard GB2312 Chinese as Shift-JIS
/// half-width katakana while decoding Japanese Hi-Res Shift-JIS archives cleanly.
fn decode_gb18030_or_shift_jis(raw_bytes: &[u8]) -> (String, bool) {
    let (gb_cow, _, gb_err) = GB18030.decode(raw_bytes);
    let (sjis_cow, _, sjis_err) = SHIFT_JIS.decode(raw_bytes);

    if gb_err && !sjis_err {
        return (sjis_cow.into_owned(), false);
    }
    if !gb_err && sjis_err {
        return (gb_cow.into_owned(), false);
    }

    if !sjis_err {
        let sjis_kana = sjis_cow.chars().filter(|&c| is_fullwidth_kana(c)).count();
        let gb_kana = gb_cow.chars().filter(|&c| is_fullwidth_kana(c)).count();
        let sjis_hw_kana = sjis_cow.chars().filter(|&c| is_halfwidth_katakana(c)).count();
        let (gb2312_pairs, sjis_low_pairs) = count_gb2312_vs_sjis_lead_pairs(raw_bytes);

        if sjis_kana > gb_kana && sjis_hw_kana == 0 {
            return (sjis_cow.into_owned(), false);
        }
        if sjis_kana >= 2
            && sjis_kana > gb_kana
            && sjis_kana > sjis_hw_kana
            && gb2312_pairs == 0
        {
            return (sjis_cow.into_owned(), false);
        }
        if sjis_low_pairs >= 2 && gb2312_pairs == 0 && sjis_hw_kana == 0 && gb_kana == 0 {
            return (sjis_cow.into_owned(), false);
        }
    }

    (gb_cow.into_owned(), gb_err)
}

fn decode_zip_entry_name(name_raw: &[u8]) -> String {
    if let Ok(utf8) = std::str::from_utf8(name_raw) {
        if !utf8.chars().any(|c| ('\u{0080}'..='\u{009F}').contains(&c)) {
            return utf8.to_string();
        }
    }
    let (decoded, _) = decode_gb18030_or_shift_jis(name_raw);
    decoded
}

/// Pure-Rust in-process `.zip` extractor fallback (`zip` crate with AES + ZipCrypto support).
/// Uses a strict 64 KiB streaming copy buffer and validates every path against Zip-Slip
/// before writing a single byte.
pub fn extract_zip_pure_rust<F>(
    archive_path: &Path,
    staging_dir: &Path,
    password: Option<&str>,
    on_progress: F,
) -> AppResult<()>
where
    F: FnMut(f64),
{
    extract_zip_pure_rust_cancellable(archive_path, staging_dir, password, None, on_progress)
}

fn extract_zip_pure_rust_cancellable<F>(
    archive_path: &Path,
    staging_dir: &Path,
    password: Option<&str>,
    cancel_flag: Option<&AtomicBool>,
    mut on_progress: F,
) -> AppResult<()>
where
    F: FnMut(f64),
{
    if is_cancelled(cancel_flag) {
        return Err(AppError::Cancelled);
    }
    fs::create_dir_all(staging_dir)?;

    let file = File::open(archive_path)?;
    let reader = BufReader::with_capacity(EXTRACT_IO_BUF_SIZE, file);
    let mut archive = zip::ZipArchive::new(reader).map_err(|e| {
        AppError::ExternalTool(format!(
            "ZIP 压缩包解析失败 ({}): {e}",
            archive_path.display()
        ))
    })?;

    let total = archive.len();
    if total == 0 {
        on_progress(100.0);
        return Ok(());
    }

    // Pass 1: Pre-validate all entry paths (Zip-Slip & symlink rejection) before extracting
    let mut decoded_names: Vec<String> = Vec::with_capacity(total);
    for i in 0..total {
        if is_cancelled(cancel_flag) {
            return Err(AppError::Cancelled);
        }
        let raw = archive.by_index_raw(i).map_err(|e| {
            AppError::ExternalTool(format!("读取 ZIP 目录项失败 (#{i}): {e}"))
        })?;
        if raw.is_symlink() {
            return Err(AppError::SecurityViolation(format!(
                "拒绝包含符号链接的 ZIP 条目（Zip-Slip 防护）: {}",
                raw.name()
            )));
        }
        let decoded = decode_zip_entry_name(raw.name_raw());
        if let Err(reason) = validate_archive_entry_path(&decoded) {
            return Err(AppError::SecurityViolation(reason));
        }
        decoded_names.push(decoded);
    }

    // Pass 2: Streaming extraction with 64 KiB buffer
    let pwd_bytes = password.filter(|s| !s.is_empty()).map(str::as_bytes);
    let mut copy_buf = vec![0u8; EXTRACT_IO_BUF_SIZE];

    for (i, entry_name) in decoded_names.iter().enumerate() {
        if is_cancelled(cancel_flag) {
            return Err(AppError::Cancelled);
        }
        let entry_res = match pwd_bytes {
            Some(p) => archive.by_index_decrypt(i, p),
            None => archive.by_index(i),
        };

        let mut entry = match entry_res {
            Ok(f) => f,
            Err(zip::result::ZipError::InvalidPassword)
            | Err(zip::result::ZipError::UnsupportedArchive(
                zip::result::ZipError::PASSWORD_REQUIRED,
            )) => {
                return Err(AppError::WrongArchivePassword(format!(
                    "ZIP 压缩包 {} 需要正确的解压密码",
                    archive_path.display()
                )));
            }
            Err(e) => {
                return Err(AppError::ExternalTool(format!(
                    "解压 ZIP 条目失败 ({entry_name}): {e}"
                )));
            }
        };

        let dest_path = safe_join_archive_path(staging_dir, entry_name)?;
        if entry.is_dir() || entry_name.ends_with('/') || entry_name.ends_with('\\') {
            fs::create_dir_all(&dest_path)?;
        } else {
            if let Some(parent) = dest_path.parent() {
                fs::create_dir_all(parent)?;
            }
            let out_file = File::create(&dest_path)?;
            let mut writer = BufWriter::with_capacity(EXTRACT_IO_BUF_SIZE, out_file);
            let is_encrypted = entry.encrypted();
            loop {
                if is_cancelled(cancel_flag) {
                    drop(writer);
                    let _ = fs::remove_file(&dest_path);
                    return Err(AppError::Cancelled);
                }
                match entry.read(&mut copy_buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        if let Err(io_err) = writer.write_all(&copy_buf[..n]) {
                            drop(writer);
                            let _ = fs::remove_file(&dest_path);
                            return Err(AppError::Io(io_err.to_string()));
                        }
                    }
                    Err(io_err) => {
                        drop(writer);
                        let _ = fs::remove_file(&dest_path);
                        let msg = io_err.to_string().to_ascii_lowercase();
                        if is_encrypted
                            && (io_err.kind() == std::io::ErrorKind::InvalidData
                                || msg.contains("crc")
                                || msg.contains("checksum")
                                || msg.contains("invalid")
                                || msg.contains("password"))
                        {
                            return Err(AppError::WrongArchivePassword(format!(
                                "ZIP 压缩包 {} 解压密码错误",
                                archive_path.display()
                            )));
                        }
                        return Err(AppError::Io(io_err.to_string()));
                    }
                }
            }
            if let Err(io_err) = writer.flush() {
                drop(writer);
                let _ = fs::remove_file(&dest_path);
                return Err(AppError::Io(io_err.to_string()));
            }
        }

        let pct = (((i + 1) as f64) / (total as f64) * 100.0).clamp(0.0, 100.0);
        on_progress(pct);
    }

    on_progress(100.0);
    Ok(())
}

fn is_sevenz_password_error(err_msg: &str, had_password: bool) -> bool {
    let lower = err_msg.to_ascii_lowercase();
    is_wrong_password_output("", &lower)
        || lower.contains("password")
        || lower.contains("aes")
        || lower.contains("decrypt")
        || (had_password
            && (lower.contains("checksum")
                || lower.contains("crc")
                || lower.contains("lzma")
                || lower.contains("corrupt")
                || lower.contains("badterminated")
                || lower.contains("nextheadercrcmismatch")))
}

fn is_sevenz_rust_enum_password_error(err: &sevenz_rust::Error, had_password: bool) -> bool {
    match err {
        sevenz_rust::Error::PasswordRequired | sevenz_rust::Error::MaybeBadPassword(_) => true,
        sevenz_rust::Error::ChecksumVerificationFailed
        | sevenz_rust::Error::NextHeaderCrcMismatch
        | sevenz_rust::Error::BadTerminatedStreamsInfo(_)
        | sevenz_rust::Error::BadTerminatedUnpackInfo
        | sevenz_rust::Error::BadTerminatedPackInfo(_)
        | sevenz_rust::Error::BadTerminatedSubStreamsInfo
        | sevenz_rust::Error::BadTerminatedheader(_)
            if had_password =>
        {
            true
        }
        other => is_sevenz_password_error(&other.to_string(), had_password),
    }
}

/// Pure-Rust in-process `.7z` extractor fallback (`sevenz-rust` with `Password::from(pwd)`).
/// Validates all archive entry paths against Zip-Slip before writing and streams with a 64 KiB buffer.
pub fn extract_7z_pure_rust<F>(
    archive_path: &Path,
    staging_dir: &Path,
    password: Option<&str>,
    on_progress: F,
) -> AppResult<()>
where
    F: FnMut(f64),
{
    extract_7z_pure_rust_cancellable(archive_path, staging_dir, password, None, on_progress)
}

fn extract_7z_pure_rust_cancellable<F>(
    archive_path: &Path,
    staging_dir: &Path,
    password: Option<&str>,
    cancel_flag: Option<&AtomicBool>,
    mut on_progress: F,
) -> AppResult<()>
where
    F: FnMut(f64),
{
    if is_cancelled(cancel_flag) {
        return Err(AppError::Cancelled);
    }
    fs::create_dir_all(staging_dir)?;

    let file = File::open(archive_path)?;
    let file_len = file.metadata()?.len();
    let clean_pwd = password.unwrap_or("");
    let had_password = !clean_pwd.is_empty();
    let sz_password = if had_password {
        sevenz_rust::Password::from(clean_pwd)
    } else {
        sevenz_rust::Password::empty()
    };

    let mut reader = sevenz_rust::SevenZReader::new(file, file_len, sz_password).map_err(|e| {
        let msg = e.to_string();
        if is_sevenz_rust_enum_password_error(&e, had_password) {
            AppError::WrongArchivePassword(format!(
                "7z 压缩包 {} 需要正确的解压密码 ({msg})",
                archive_path.display()
            ))
        } else {
            AppError::ExternalTool(format!(
                "7z 压缩包打开失败 ({}): {msg}",
                archive_path.display()
            ))
        }
    })?;

    // Pass 1: Pre-validate every entry path against Zip-Slip AND verify free disk space
    // for uncompressed entry sizes before touching disk.
    let total = reader.archive().files.len();
    let archive_has_aes_coder = reader.archive().folders.iter().any(|folder| {
        folder
            .coders
            .iter()
            .any(|c| c.decompression_method_id() == [0x06, 0xF1, 0x07, 0x01])
    });
    let mut uncompressed_total = 0u64;
    for entry in &reader.archive().files {
        if is_cancelled(cancel_flag) {
            return Err(AppError::Cancelled);
        }
        if let Err(reason) = validate_archive_entry_path(entry.name()) {
            return Err(AppError::SecurityViolation(reason));
        }
        if !entry.is_directory() {
            uncompressed_total = uncompressed_total.saturating_add(entry.size());
        }
    }
    check_disk_space_for_extraction(staging_dir, uncompressed_total)?;

    if total == 0 {
        on_progress(100.0);
        return Ok(());
    }

    // Pass 2: Streaming extraction with 64 KiB buffer
    let mut processed = 0usize;
    let mut inner_err: Option<AppError> = None;
    let mut copy_buf = vec![0u8; EXTRACT_IO_BUF_SIZE];

    let iter_res = reader.for_each_entries(|entry, content_reader| {
        if is_cancelled(cancel_flag) {
            inner_err = Some(AppError::Cancelled);
            return Ok(false);
        }
        let entry_name = entry.name();
        let dest_path = match safe_join_archive_path(staging_dir, entry_name) {
            Ok(p) => p,
            Err(e) => {
                inner_err = Some(e);
                return Ok(false);
            }
        };

        if entry.is_directory() {
            if let Err(e) = fs::create_dir_all(&dest_path) {
                inner_err = Some(AppError::Io(e.to_string()));
                return Ok(false);
            }
        } else {
            if let Some(parent) = dest_path.parent() {
                if let Err(e) = fs::create_dir_all(parent) {
                    inner_err = Some(AppError::Io(e.to_string()));
                    return Ok(false);
                }
            }
            let out_file = match File::create(&dest_path) {
                Ok(f) => f,
                Err(e) => {
                    inner_err = Some(AppError::Io(e.to_string()));
                    return Ok(false);
                }
            };
            let mut writer = BufWriter::with_capacity(EXTRACT_IO_BUF_SIZE, out_file);
            loop {
                if is_cancelled(cancel_flag) {
                    drop(writer);
                    let _ = fs::remove_file(&dest_path);
                    inner_err = Some(AppError::Cancelled);
                    return Ok(false);
                }
                match content_reader.read(&mut copy_buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        if let Err(e) = writer.write_all(&copy_buf[..n]) {
                            drop(writer);
                            let _ = fs::remove_file(&dest_path);
                            inner_err = Some(AppError::Io(e.to_string()));
                            return Ok(false);
                        }
                    }
                    Err(e) => {
                        drop(writer);
                        let _ = fs::remove_file(&dest_path);
                        let msg = e.to_string();
                        if is_sevenz_password_error(&msg, had_password && archive_has_aes_coder) {
                            inner_err = Some(AppError::WrongArchivePassword(format!(
                                "7z 压缩包 {} 解压密码错误",
                                archive_path.display()
                            )));
                        } else {
                            inner_err = Some(AppError::Io(msg));
                        }
                        return Ok(false);
                    }
                }
            }
            if let Err(e) = writer.flush() {
                drop(writer);
                let _ = fs::remove_file(&dest_path);
                inner_err = Some(AppError::Io(e.to_string()));
                return Ok(false);
            }
        }

        processed += 1;
        let pct = ((processed as f64) / (total as f64) * 100.0).clamp(0.0, 100.0);
        on_progress(pct);
        Ok(true)
    });

    if let Some(err) = inner_err {
        return Err(err);
    }

    if let Err(e) = iter_res {
        let msg = e.to_string();
        if is_sevenz_rust_enum_password_error(&e, had_password && archive_has_aes_coder) {
            return Err(AppError::WrongArchivePassword(format!(
                "7z 压缩包 {} 解压密码错误或已加密 ({msg})",
                archive_path.display()
            )));
        }
        return Err(AppError::ExternalTool(format!(
            "解压 7z 压缩包失败 ({}): {msg}",
            archive_path.display()
        )));
    }

    on_progress(100.0);
    Ok(())
}

/// Dual-engine Android W^X-safe extraction for a single `ArchiveGroup`:
/// 1. For single-volume GBK/Shift-JIS (non-UTF-8) `.zip` archives, routes DIRECTLY to
///    `extract_zip_pure_rust` BEFORE `lib7zz.so` so raw filename bytes decode natively
///    via Shift-JIS / GB18030 heuristics (avoiding Android static `lib7zz.so`'s missing `gconv/CP936.so`).
/// 2. Primary: `<native_lib_dir>/lib7zz.so` (handles `.7z`, `.rar` v4/v5 multi-volume, UTF-8 `.zip`).
/// 3. Automatic pure-Rust in-process fallback (`zip` / `sevenz-rust`) whenever `lib7zz.so` is
///    unavailable or exits non-zero on single-volume `.zip` or `.7z` archives (never masking
///    wrong-password, cancellation, or Zip-Slip security errors).
fn extract_group_dual<F>(
    seven_z: Option<&Path>,
    group: &ArchiveGroup,
    staging_dir: &Path,
    password: Option<&str>,
    cancel_flag: Option<&AtomicBool>,
    mut on_progress: F,
) -> AppResult<()>
where
    F: FnMut(f64),
{
    if is_cancelled(cancel_flag) {
        return Err(AppError::Cancelled);
    }

    let is_single_zip = group.all_volumes.len() == 1 && group.kind == ArchiveKind::Zip;
    let can_pure_rust_fallback = group.all_volumes.len() == 1
        && matches!(group.kind, ArchiveKind::Zip | ArchiveKind::SevenZip);

    // Direct fast-path for single-volume ZIPs containing raw non-UTF-8 (GBK/Shift-JIS) headers:
    // extract natively in pure Rust with Shift-JIS/GB18030 BEFORE invoking `lib7zz.so`.
    if is_single_zip && zip_has_non_utf8_entries(&group.primary_volume) {
        info!(
            "Single-volume ZIP {} has raw non-UTF-8 (GBK/Shift-JIS) entry names; routing directly to extract_zip_pure_rust",
            group.primary_volume.display()
        );
        match extract_zip_pure_rust_cancellable(
            &group.primary_volume,
            staging_dir,
            password,
            cancel_flag,
            &mut on_progress,
        ) {
            Ok(()) => return Ok(()),
            Err(e @ AppError::WrongArchivePassword(_))
            | Err(e @ AppError::SecurityViolation(_))
            | Err(e @ AppError::Cancelled) => return Err(e),
            Err(err) if seven_z.is_some() => {
                warn!(
                    "Direct pure-Rust non-UTF-8 ZIP extraction failed for {} ({err}); falling back to lib7zz.so + CP437 recovery",
                    group.primary_volume.display()
                );
                let _ = fs::remove_dir_all(staging_dir);
                fs::create_dir_all(staging_dir)?;
            }
            Err(err) => return Err(err),
        }
    }

    if let Some(bin) = seven_z {
        let primary_res = (|| -> AppResult<()> {
            let entries = inspect_and_validate_archive_cancellable(
                bin,
                &group.primary_volume,
                password,
                cancel_flag,
            )?;
            // Exact uncompressed preflight free-space check for multi-GB split `.7z.001` / `.part1.rar`
            // archives once `lib7zz.so l -slt` parses true `Size = <bytes>` headers.
            let slt_uncompressed: u64 = entries
                .iter()
                .filter(|e| !e.is_dir)
                .map(|e| e.uncompressed_size)
                .fold(0u64, u64::saturating_add);
            check_disk_space_for_extraction(staging_dir, slt_uncompressed)?;

            let use_cp936 = group.kind == ArchiveKind::Zip && should_use_cp936_for_zip(&entries);

            #[cfg(target_os = "android")]
            let route_direct_pure_rust_zip = is_single_zip
                && (use_cp936
                    || entries.iter().any(|e| {
                        !e.path.is_ascii()
                            && !e.characteristics.to_ascii_uppercase().contains("UTF8")
                    }));
            #[cfg(not(target_os = "android"))]
            let route_direct_pure_rust_zip = is_single_zip && use_cp936;

            if route_direct_pure_rust_zip {
                info!(
                    "Detected legacy non-UTF-8 single-volume ZIP {}; routing directly to extract_zip_pure_rust before lib7zz.so",
                    group.primary_volume.display()
                );
                match extract_zip_pure_rust_cancellable(
                    &group.primary_volume,
                    staging_dir,
                    password,
                    cancel_flag,
                    &mut on_progress,
                ) {
                    Ok(()) => return Ok(()),
                    Err(e @ AppError::WrongArchivePassword(_))
                    | Err(e @ AppError::SecurityViolation(_))
                    | Err(e @ AppError::Cancelled) => return Err(e),
                    Err(err) => {
                        warn!(
                            "extract_zip_pure_rust returned {err} for {}; retrying via lib7zz.so",
                            group.primary_volume.display()
                        );
                        let _ = fs::remove_dir_all(staging_dir);
                        fs::create_dir_all(staging_dir)?;
                    }
                }
            }

            if use_cp936 {
                info!(
                    "Detected legacy GBK/CP936 multi-volume/fallback ZIP, enabling -mcp=936 for {}",
                    group.primary_volume.display()
                );
            }
            extract_archive_with_7z(
                bin,
                &group.primary_volume,
                staging_dir,
                password,
                use_cp936,
                cancel_flag,
                &mut on_progress,
            )
        })();

        match primary_res {
            Ok(()) => return Ok(()),
            Err(e @ AppError::WrongArchivePassword(_))
            | Err(e @ AppError::SecurityViolation(_))
            | Err(e @ AppError::DiskSpaceInsufficient { .. })
            | Err(e @ AppError::Cancelled) => {
                return Err(e);
            }
            Err(err) if can_pure_rust_fallback => {
                warn!(
                    "lib7zz.so failed for {} ({err}); engaging automatic pure-Rust fallback",
                    group.primary_volume.display()
                );
            }
            Err(err) => return Err(err),
        }
    }

    if !can_pure_rust_fallback {
        return Err(AppError::ExternalTool(format!(
            "未找到可用的 lib7zz.so，无法解压 {}（RAR 或多卷压缩包依赖 lib7zz.so）",
            group.primary_volume.display()
        )));
    }

    match group.kind {
        ArchiveKind::Zip => {
            info!(
                "Extracting {} via in-process pure-Rust zip fallback",
                group.primary_volume.display()
            );
            extract_zip_pure_rust_cancellable(
                &group.primary_volume,
                staging_dir,
                password,
                cancel_flag,
                on_progress,
            )
        }
        ArchiveKind::SevenZip => {
            info!(
                "Extracting {} via in-process pure-Rust sevenz-rust fallback",
                group.primary_volume.display()
            );
            extract_7z_pure_rust_cancellable(
                &group.primary_volume,
                staging_dir,
                password,
                cancel_flag,
                on_progress,
            )
        }
        _ => Err(AppError::ExternalTool(format!(
            "不支持的压缩包格式: {}",
            group.primary_volume.display()
        ))),
    }
}

fn try_decode_gbk_bytes(
    raw_bytes: &[u8],
    high_byte_count: usize,
    has_adjacent_high_or_cp437_ext: bool,
) -> Option<String> {
    if high_byte_count < 2 || !has_adjacent_high_or_cp437_ext {
        return None;
    }
    let (decoded, had_errors) = decode_gb18030_or_shift_jis(raw_bytes);
    if had_errors {
        return None;
    }
    let has_cjk_or_kana = decoded.chars().any(is_cjk_or_east_asian_char);
    if !has_cjk_or_kana {
        return None;
    }
    Some(decoded)
}

/// Recover a clean UTF-8 Chinese filename from either:
/// - OEM CP437 mojibake (`U+00C7..U+25A0 -> 0x80..0xFF`, emitted by `lib7zz.so` on Android without `CP936.so`), or
/// - Legacy Latin-1 (`ISO-8859-1` `0x80..0xFF`) mojibake.
pub fn recover_mojibaked_gbk_name(name: &str) -> Option<String> {
    if name.is_ascii() || name.chars().any(is_cjk_or_east_asian_char) {
        return None;
    }

    let has_above_latin1 = name.chars().any(|c| (c as u32) > 0xFF);

    let decode_as_cp437 = || -> Option<String> {
        let mut raw_bytes = Vec::with_capacity(name.len());
        let mut high_count = 0usize;
        let mut prev_high = false;
        let mut adjacent_high = false;
        for ch in name.chars() {
            let b = cp437_char_to_byte(ch)?;
            raw_bytes.push(b);
            if b >= 0x80 {
                high_count += 1;
                if prev_high {
                    adjacent_high = true;
                }
                prev_high = true;
            } else {
                prev_high = false;
            }
        }
        try_decode_gbk_bytes(&raw_bytes, high_count, adjacent_high || has_above_latin1)
    };

    let decode_as_latin1 = || -> Option<String> {
        let mut raw_bytes = Vec::with_capacity(name.len());
        let mut high_count = 0usize;
        let mut prev_high = false;
        let mut adjacent_high = false;
        for ch in name.chars() {
            let code = ch as u32;
            if code > 0xFF {
                return None;
            }
            let b = code as u8;
            raw_bytes.push(b);
            if b >= 0x80 {
                high_count += 1;
                if prev_high {
                    adjacent_high = true;
                }
                prev_high = true;
            } else {
                prev_high = false;
            }
        }
        try_decode_gbk_bytes(&raw_bytes, high_count, adjacent_high)
    };

    // If any character exceeds U+00FF (e.g. CP437 box-drawing U+2500..U+25A0 or Greek/math glyphs),
    // the entire entry header was decoded via OEM CP437 (so characters like `Ñ` U+00D1 must map
    // back to CP437 `0xA5`, NOT Latin-1 `0xD1`!).
    if has_above_latin1 {
        decode_as_cp437()
    } else {
        decode_as_latin1().or_else(decode_as_cp437)
    }
}

/// Post-extraction safety pass: fix any CP437-garbled or Latin-1-garbled GBK filenames
/// inside `dir` (bottom-up so child renames happen before parent dir renames).
pub fn fix_garbled_gbk_filenames(dir: &Path) -> usize {
    let mut paths: Vec<PathBuf> = WalkDir::new(dir)
        .min_depth(1)
        .follow_links(false)
        .into_iter()
        .filter_map(|e| e.ok())
        .filter(|e| !e.file_type().is_symlink())
        .map(|e| e.into_path())
        .collect();

    paths.sort_by_key(|p| std::cmp::Reverse(p.components().count()));

    let mut renamed = 0usize;
    for path in paths {
        let Some(name_os) = path.file_name() else {
            continue;
        };
        let Some(name) = name_os.to_str() else {
            continue;
        };
        let Some(decoded) = recover_mojibaked_gbk_name(name) else {
            continue;
        };

        let safe_name = sanitize_windows_filename(&decoded);
        if safe_name == name {
            continue;
        }
        if let Some(parent) = path.parent() {
            let new_path = parent.join(&safe_name);
            if !new_path.exists() && fs::rename(&path, &new_path).is_ok() {
                info!("Fixed legacy GBK filename: {} -> {}", name, safe_name);
                renamed += 1;
            }
        }
    }

    renamed
}

/// Sanitize a single filename / directory segment so it is safe on Android exFAT/FAT32
/// MicroSD cards as well as Windows/POSIX filesystems.
pub fn sanitize_windows_filename(raw: &str) -> String {
    let mut cleaned = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if ch.is_control() {
            continue;
        }
        match ch {
            '<' | '>' | '"' | '/' | '\\' | '|' | '?' | '*' => cleaned.push('_'),
            ':' => cleaned.push_str(" - "),
            _ => cleaned.push(ch),
        }
    }

    let collapsed = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut trimmed = collapsed
        .trim_matches(|c: char| c == ' ' || c == '\t')
        .trim_end_matches(['.', ' '])
        .to_string();

    if trimmed.is_empty() {
        return "HiRes_Album".to_string();
    }

    let stem = trimmed.split('.').next().unwrap_or("").to_ascii_uppercase();
    let is_reserved = matches!(
        stem.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    );
    if is_reserved {
        trimmed.push('_');
    }

    const MAX_SEGMENT_CHARS: usize = 140;
    if trimmed.chars().count() > MAX_SEGMENT_CHARS {
        trimmed = trimmed
            .chars()
            .take(MAX_SEGMENT_CHARS)
            .collect::<String>()
            .trim_end_matches(['.', ' '])
            .to_string();
    }

    if trimmed.is_empty() {
        "HiRes_Album".to_string()
    } else {
        trimmed
    }
}

/// Render the user's folder naming template (e.g. `{artist} - {album} [{format}]`)
/// and sanitize every resulting path component.
pub fn render_folder_template(
    template: &str,
    artist: &str,
    album: &str,
    format_badge: &str,
) -> PathBuf {
    let tpl = if template.trim().is_empty() {
        "{artist} - {album} [{format}]"
    } else {
        template.trim()
    };

    let artist_val = artist.trim();
    let album_val = if album.trim().is_empty() {
        "Unknown Album"
    } else {
        album.trim()
    };
    let format_val = format_badge.trim();

    let mut path = PathBuf::new();
    for raw_tpl_seg in tpl.split(['/', '\\']) {
        let mut rendered = raw_tpl_seg
            .replace("{artist}", artist_val)
            .replace("{album}", album_val)
            .replace("{title}", album_val)
            .replace("{format}", format_val)
            .replace("{format_badge}", format_val);

        rendered = rendered
            .replace("[]", "")
            .replace("()", "")
            .replace("[ ]", "")
            .replace("( )", "");

        let mut seg = rendered.trim().to_string();
        while seg.starts_with('-') || seg.starts_with('–') {
            let mut chars = seg.chars();
            chars.next();
            seg = chars.as_str().trim_start().to_string();
        }
        while seg.ends_with('-') || seg.ends_with('–') {
            seg.pop();
            seg = seg.trim_end().to_string();
        }
        if seg.is_empty() {
            continue;
        }
        path.push(sanitize_windows_filename(&seg));
    }

    if path.as_os_str().is_empty() {
        path.push(sanitize_windows_filename(album_val));
    }

    path
}

/// Return true if `path` has a recognized Hi-Res or standard audio extension
/// and is NOT a macOS AppleDouble (`._*`) resource fork stub.
pub fn is_audio_file(path: &Path) -> bool {
    if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
        if name.starts_with("._") {
            return false;
        }
    }
    path.extension()
        .and_then(|e| e.to_str())
        .map(|ext| AUDIO_EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str()))
        .unwrap_or(false)
}

/// Scan `dir` recursively and collect all recognized audio files.
pub fn find_audio_files(dir: &Path) -> Vec<PathBuf> {
    WalkDir::new(dir)
        .follow_links(false)
        .into_iter()
        .filter_map(|e| e.ok())
        .filter(|e| !e.file_type().is_symlink() && e.file_type().is_file() && is_audio_file(e.path()))
        .map(|e| e.into_path())
        .collect()
}

/// Keywords identifying promotional spam `.txt`/`.html`/`.htm`/`.lnk` files bundled
/// inside Hi-Res site archives that should be cleaned automatically after extraction.
const PROMO_JUNK_KEYWORDS: &[&str] = &[
    "唯一官网",
    "cndsd",
    "cnhifi",
    "禁止搬运",
    "倒卖",
    "防失联",
    "解压密码",
];

const PROMO_TEXT_OR_LINK_EXTS: &[&str] = &["txt", "html", "htm", "lnk"];

fn is_macos_or_os_junk_name(name: &str) -> bool {
    let trimmed = name.trim();
    if trimmed.starts_with("._") {
        return true;
    }
    let lower = trimmed.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        ".ds_store" | "__macosx" | "thumbs.db" | "desktop.ini"
    )
}

/// Recursively remove promotional `.url`/`.txt` spam and macOS `._*`/`.DS_Store`/`__MACOSX` junk.
pub fn clean_promotional_junk_files(dir: &Path) -> usize {
    if !dir.is_dir() {
        return 0;
    }

    let mut dirs_to_remove: Vec<PathBuf> = Vec::new();
    let mut to_remove: Vec<PathBuf> = Vec::new();
    let mut walker = WalkDir::new(dir).follow_links(false).into_iter();
    while let Some(entry_res) = walker.next() {
        let Ok(entry) = entry_res else {
            continue;
        };
        if entry.depth() == 0 {
            continue;
        }
        let path = entry.path();
        let file_name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();

        if entry.file_type().is_dir() {
            if file_name.eq_ignore_ascii_case("__MACOSX") {
                dirs_to_remove.push(path.to_path_buf());
                walker.skip_current_dir();
            }
            continue;
        }

        if !entry.file_type().is_file() {
            continue;
        }

        if is_macos_or_os_junk_name(&file_name) {
            to_remove.push(path.to_path_buf());
            continue;
        }

        if is_audio_file(path) {
            continue;
        }
        let Some(ext) = path
            .extension()
            .and_then(|e| e.to_str())
            .map(|s| s.to_ascii_lowercase())
        else {
            continue;
        };

        if ext == "url" {
            to_remove.push(path.to_path_buf());
            continue;
        }

        if PROMO_TEXT_OR_LINK_EXTS.contains(&ext.as_str()) {
            let file_name_lower = file_name.to_lowercase();
            if PROMO_JUNK_KEYWORDS
                .iter()
                .any(|kw| file_name_lower.contains(kw))
            {
                to_remove.push(path.to_path_buf());
            }
        }
    }

    let mut removed = 0usize;
    for d in dirs_to_remove {
        if fs::remove_dir_all(&d).is_ok() {
            info!("Removed macOS junk directory: {}", d.display());
            removed += 1;
        }
    }
    for path in to_remove {
        if fs::remove_file(&path).is_ok() {
            info!("Removed junk file: {}", path.display());
            removed += 1;
        }
    }

    if removed > 0 {
        let mut subdirs: Vec<PathBuf> = WalkDir::new(dir)
            .min_depth(1)
            .follow_links(false)
            .into_iter()
            .flatten()
            .filter(|e| e.file_type().is_dir())
            .map(|e| e.into_path())
            .collect();
        subdirs.sort_by_key(|p| std::cmp::Reverse(p.components().count()));
        for sub in subdirs {
            if let Ok(mut rd) = fs::read_dir(&sub) {
                if rd.next().is_none() {
                    let _ = fs::remove_dir(&sub);
                }
            }
        }
    }

    removed
}

fn is_ignorable_flatten_entry(path: &Path) -> bool {
    if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
        if is_macos_or_os_junk_name(name) {
            return true;
        }
    }
    if path.is_file() && !is_audio_file(path) {
        if let Some(ext) = path
            .extension()
            .and_then(|e| e.to_str())
            .map(|s| s.to_ascii_lowercase())
        {
            if matches!(ext.as_str(), "url" | "txt" | "html" | "htm" | "lnk") {
                return true;
            }
        }
    }
    false
}

/// Flatten redundant single top-level wrapper directories inside `dir` (up to 3 levels deep),
/// ignoring OS junk and non-audio promo `.url`/`.txt`/`.html`/`.htm`/`.lnk` files alongside
/// a single subdirectory.
pub fn find_flattened_root(dir: &Path) -> PathBuf {
    let mut current = dir.to_path_buf();
    for _ in 0..3 {
        let entries: Vec<PathBuf> = match fs::read_dir(&current) {
            Ok(rd) => rd
                .flatten()
                .map(|e| e.path())
                .filter(|p| !is_ignorable_flatten_entry(p))
                .collect(),
            Err(_) => break,
        };
        if entries.len() == 1 && entries[0].is_dir() {
            current = entries[0].clone();
        } else {
            break;
        }
    }
    current
}

/// Stream-copy a single file in 64 KiB chunks to an atomic `.hirespart` sibling on `dst`'s
/// filesystem (e.g. slow exFAT MicroSD) with cooperative cancellation polling, renaming into
/// `dst` only after the full stream flushes cleanly.
fn copy_file_streaming_cancellable(
    src: &Path,
    dst: &Path,
    cancel_flag: Option<&AtomicBool>,
) -> AppResult<()> {
    if is_cancelled(cancel_flag) {
        return Err(AppError::Cancelled);
    }
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent)?;
    }
    let file_name = dst
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("track.bin");
    let part_path = dst.with_file_name(format!(
        ".{file_name}.{}.hirespart",
        uuid::Uuid::new_v4().simple()
    ));

    let copy_res = (|| -> AppResult<()> {
        let in_file = File::open(src)?;
        let mut reader = BufReader::with_capacity(EXTRACT_IO_BUF_SIZE, in_file);
        let out_file = File::create(&part_path)?;
        let mut writer = BufWriter::with_capacity(EXTRACT_IO_BUF_SIZE, out_file);
        let mut buf = vec![0u8; EXTRACT_IO_BUF_SIZE];

        loop {
            if is_cancelled(cancel_flag) {
                return Err(AppError::Cancelled);
            }
            let n = reader.read(&mut buf)?;
            if n == 0 {
                break;
            }
            writer.write_all(&buf[..n])?;
        }
        writer.flush()?;
        Ok(())
    })();

    if let Err(err) = copy_res {
        let _ = fs::remove_file(&part_path);
        return Err(err);
    }

    if dst.exists() {
        let _ = fs::remove_file(dst);
    }
    if let Err(err) = fs::rename(&part_path, dst) {
        let _ = fs::remove_file(&part_path);
        return Err(AppError::from(err));
    }
    Ok(())
}

fn move_dir_contents_cancellable(
    src_dir: &Path,
    dst_dir: &Path,
    cancel_flag: Option<&AtomicBool>,
) -> AppResult<()> {
    if is_cancelled(cancel_flag) {
        return Err(AppError::Cancelled);
    }
    fs::create_dir_all(dst_dir)?;

    for entry in fs::read_dir(src_dir)? {
        if is_cancelled(cancel_flag) {
            return Err(AppError::Cancelled);
        }
        let entry = entry?;
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if is_macos_or_os_junk_name(&name_str) {
            continue;
        }

        let src_path = entry.path();
        let dst_path = dst_dir.join(&name);

        if src_path.is_dir() {
            if dst_path.exists() {
                move_dir_contents_cancellable(&src_path, &dst_path, cancel_flag)?;
                let _ = fs::remove_dir_all(&src_path);
            } else if fs::rename(&src_path, &dst_path).is_err() {
                copy_dir_recursive_cancellable(&src_path, &dst_path, cancel_flag)?;
                let _ = fs::remove_dir_all(&src_path);
            }
        } else {
            if dst_path.exists() {
                let _ = fs::remove_file(&dst_path);
            }
            if fs::rename(&src_path, &dst_path).is_err() {
                copy_file_streaming_cancellable(&src_path, &dst_path, cancel_flag)?;
                let _ = fs::remove_file(&src_path);
            }
        }
    }

    Ok(())
}

fn copy_dir_recursive_cancellable(
    src: &Path,
    dst: &Path,
    cancel_flag: Option<&AtomicBool>,
) -> AppResult<()> {
    if is_cancelled(cancel_flag) {
        return Err(AppError::Cancelled);
    }
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        if is_cancelled(cancel_flag) {
            return Err(AppError::Cancelled);
        }
        let entry = entry?;
        let name = entry.file_name();
        if is_macos_or_os_junk_name(&name.to_string_lossy()) {
            continue;
        }
        let src_path = entry.path();
        let dst_path = dst.join(name);
        if src_path.is_dir() {
            copy_dir_recursive_cancellable(&src_path, &dst_path, cancel_flag)?;
        } else {
            copy_file_streaming_cancellable(&src_path, &dst_path, cancel_flag)?;
        }
    }
    Ok(())
}

const FILTERABLE_TRACK_EXTENSIONS: &[&str] = &[
    "flac", "wav", "dsf", "dff", "ape", "alac", "m4a", "mp3", "wv", "ogg", "opus", "aiff", "aif",
    "aac",
];

static LEADING_TRACK_NO_RE: SafeRegex = SafeRegex::new(|| {
    Regex::new(r"(?i)^\s*(?:(?:cd|disc)\s*\d+\s*[-_.\s]*)?(?:track\s*)?(\d{1,3})\s*[-_.、)）\s]+")
        .ok()
});

fn is_filterable_track_file(path: &Path) -> bool {
    if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
        if name.starts_with("._") {
            return false;
        }
    }
    path.extension()
        .and_then(|e| e.to_str())
        .map(|ext| FILTERABLE_TRACK_EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str()))
        .unwrap_or(false)
}

fn extract_leading_track_no(raw: &str) -> Option<u32> {
    LEADING_TRACK_NO_RE
        .captures(raw)
        .and_then(|c| c.get(1))
        .and_then(|m| m.as_str().parse::<u32>().ok())
}

fn normalize_track_match_key(raw: &str) -> String {
    let stripped = LEADING_TRACK_NO_RE.replace(raw.trim(), "");
    stripped
        .chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(|c| c.to_lowercase())
        .collect()
}

/// Filter extracted audio tracks under `dir` to keep only tracks matching `selected_track_names`.
/// Companion files (cover art, `.cue`, `.log`, `.pdf`, `.txt`, etc.) are always preserved.
pub fn filter_extracted_tracks_by_names(dir: &Path, selected_track_names: &[String]) -> usize {
    let clean_selected: Vec<String> = selected_track_names
        .iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    if clean_selected.is_empty() {
        return 0;
    }

    let track_files: Vec<PathBuf> = WalkDir::new(dir)
        .follow_links(false)
        .into_iter()
        .filter_map(|e| e.ok())
        .filter(|e| !e.file_type().is_symlink() && e.file_type().is_file() && is_filterable_track_file(e.path()))
        .map(|e| e.into_path())
        .collect();

    if track_files.is_empty() {
        return 0;
    }

    let selected_norms: Vec<(String, String, Option<u32>)> = clean_selected
        .iter()
        .map(|raw| {
            let norm = normalize_track_match_key(raw);
            let raw_compact: String = raw
                .chars()
                .filter(|c| !c.is_whitespace())
                .flat_map(|c| c.to_lowercase())
                .collect();
            let track_no = extract_leading_track_no(raw);
            (norm, raw_compact, track_no)
        })
        .collect();

    let mut matched: HashSet<PathBuf> = HashSet::new();

    for path in &track_files {
        let stem = path
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_default();
        let stem_norm = normalize_track_match_key(&stem);
        let stem_compact: String = stem
            .chars()
            .filter(|c| !c.is_whitespace())
            .flat_map(|c| c.to_lowercase())
            .collect();

        let is_hit = selected_norms.iter().any(|(sel_norm, sel_compact, _)| {
            if !sel_norm.is_empty() && !stem_norm.is_empty() {
                if stem_norm == *sel_norm {
                    return true;
                }
                if sel_norm.chars().count() >= 2 && stem_norm.contains(sel_norm.as_str()) {
                    return true;
                }
                if stem_norm.chars().count() >= 2 && sel_norm.contains(stem_norm.as_str()) {
                    return true;
                }
            }
            if sel_compact.chars().count() >= 2
                && (stem_compact.contains(sel_compact.as_str())
                    || sel_compact.contains(stem_compact.as_str()))
            {
                return true;
            }
            false
        });

        if is_hit {
            matched.insert(path.clone());
        }
    }

    if matched.is_empty() {
        let wanted_nos: HashSet<u32> = selected_norms
            .iter()
            .filter_map(|(_, _, no)| *no)
            .collect();
        if !wanted_nos.is_empty() {
            for path in &track_files {
                let stem = path
                    .file_stem()
                    .map(|s| s.to_string_lossy().to_string())
                    .unwrap_or_default();
                if let Some(no) = extract_leading_track_no(&stem) {
                    if wanted_nos.contains(&no) {
                        matched.insert(path.clone());
                    }
                }
            }
        }
    }

    if matched.is_empty() {
        warn!(
            "Selected track filter ({:?}) matched 0 files in {}; preserving all {} tracks to prevent data loss",
            clean_selected,
            dir.display(),
            track_files.len()
        );
        return 0;
    }

    let mut removed = 0usize;
    for path in &track_files {
        if !matched.contains(path) && fs::remove_file(path).is_ok() {
            removed += 1;
        }
    }

    let mut subdirs: Vec<PathBuf> = WalkDir::new(dir)
        .min_depth(1)
        .follow_links(false)
        .into_iter()
        .filter_map(|e| e.ok())
        .filter(|e| !e.file_type().is_symlink() && e.file_type().is_dir())
        .map(|e| e.into_path())
        .collect();
    subdirs.sort_by_key(|p| std::cmp::Reverse(p.components().count()));
    for d in subdirs {
        if let Ok(mut rd) = fs::read_dir(&d) {
            if rd.next().is_none() {
                let _ = fs::remove_dir(&d);
            }
        }
    }

    info!(
        "Filtered extracted album in {}: kept {} selected tracks, removed {} unselected tracks",
        dir.display(),
        matched.len(),
        removed
    );
    removed
}

fn resolve_output_dir(desired: &Path, merge_existing: bool) -> PathBuf {
    if merge_existing || !desired.exists() {
        return desired.to_path_buf();
    }
    let is_empty = fs::read_dir(desired)
        .map(|mut rd| rd.next().is_none())
        .unwrap_or(false);
    if is_empty {
        return desired.to_path_buf();
    }

    let parent = desired.parent().unwrap_or_else(|| Path::new("."));
    let base_name = desired
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "HiRes_Album".to_string());

    for idx in 2..=99 {
        let candidate = parent.join(format!("{base_name} ({idx})"));
        if !candidate.exists() {
            return candidate;
        }
    }
    desired.to_path_buf()
}

/// Try extracting `group` into `target_dir` using the candidate password ring.
/// On each `WrongArchivePassword` / `NeedPassword` failure, cleans the temporary attempt
/// directory and retries the next candidate. Returns the password that succeeded (`None` if
/// no password / unencrypted).
fn extract_group_with_password_ring<F>(
    seven_z: Option<&Path>,
    group: &ArchiveGroup,
    target_dir: &Path,
    password_ring: &[Option<String>],
    cancel_flag: Option<&AtomicBool>,
    mut on_progress: F,
) -> AppResult<Option<String>>
where
    F: FnMut(f64),
{
    let parent = target_dir.parent().unwrap_or(target_dir);
    let mut last_pwd_err: Option<AppError> = None;

    for (idx, candidate_pw) in password_ring.iter().enumerate() {
        if is_cancelled(cancel_flag) {
            return Err(AppError::Cancelled);
        }
        let attempt_dir = parent.join(format!("_hiresdesk_pwtry_{}", uuid::Uuid::new_v4().simple()));
        if let Err(e) = fs::create_dir_all(&attempt_dir) {
            return Err(AppError::Io(e.to_string()));
        }
        let _attempt_guard = TempDirCleanupGuard::new(attempt_dir.clone());

        let res = extract_group_dual(
            seven_z,
            group,
            &attempt_dir,
            candidate_pw.as_deref(),
            cancel_flag,
            &mut on_progress,
        );

        match res {
            Ok(()) => {
                if is_cancelled(cancel_flag) {
                    return Err(AppError::Cancelled);
                }
                move_dir_contents_cancellable(&attempt_dir, target_dir, cancel_flag)?;
                if idx > 0 {
                    info!(
                        "Archive {} unlocked using fallback candidate password #{}",
                        group.primary_volume.display(),
                        idx
                    );
                }
                return Ok(candidate_pw.clone());
            }
            Err(err @ AppError::WrongArchivePassword(_)) | Err(err @ AppError::NeedPassword(_)) => {
                debug!(
                    "Candidate password #{} rejected for {}; trying next candidate",
                    idx,
                    group.primary_volume.display()
                );
                last_pwd_err = Some(err);
            }
            Err(other) => {
                return Err(other);
            }
        }
    }

    Err(last_pwd_err.unwrap_or_else(|| {
        AppError::WrongArchivePassword(format!(
            "压缩包 {} 需要正确的解压密码（已自动尝试常用密码）",
            group.primary_volume.display()
        ))
    }))
}

fn delete_archive_volumes_with_metadata(volumes: &[PathBuf], deleted_log: &mut Vec<PathBuf>) {
    for vol in volumes {
        if vol.exists() && fs::remove_file(vol).is_ok() {
            deleted_log.push(vol.clone());
        }
        let meta = PathBuf::from(format!("{}.meta.json", vol.display()));
        if meta.exists() {
            let _ = fs::remove_file(meta);
        }
        let seg = PathBuf::from(format!("{}.seg.json", vol.display()));
        if seg.exists() {
            let _ = fs::remove_file(seg);
        }
    }
}

/// Complete smart dual-engine Android W^X-safe extraction workflow:
/// 1. Discovers top-level archives & multi-volume sets (plus direct audio files if unarchived).
/// 2. Pre-flight `statvfs` free-space check (`estimated_bytes * 1.15` margin) before extraction.
/// 3. Auto-retries candidate password ring `[user_pw_sanitized, "hr.cnhifi.net", "www.cnhifi.net",
///    "cnhifi.net", "cnhifi", None]` on BOTH outer and nested inner archives.
/// 4. Primary extraction via `<native_lib_dir>/lib7zz.so` with automatic in-process pure-Rust
///    fallback (`zip` / `sevenz-rust`).
/// 5. On nested archives, deletes the outer archive immediately once inner extraction finishes
///    cleanly to cut peak disk usage in half.
/// 6. Repairs GBK filenames, removes promotional `.url`/`.txt` & macOS junk, applies
///    `selected_track_names` filtering, and verifies >= 1 audio file exists.
pub fn extract_and_organize<F>(
    opts: &ExtractionOptions,
    mut on_progress: F,
) -> AppResult<ExtractionResult>
where
    F: FnMut(f64, String),
{
    let cancel_flag = opts.cancel_flag.as_deref();
    if is_cancelled(cancel_flag) {
        return Err(AppError::Cancelled);
    }

    // Sweep stale `_hiresdesk_staging_*` and `_hiresdesk_pwtry_*` directories left by prior runs.
    sweep_stale_extract_temp_dirs(&opts.archive_dir);

    let groups = discover_archive_groups(&opts.archive_dir)?;

    let relative_folder = render_folder_template(
        &opts.folder_template,
        &opts.artist,
        &opts.album,
        &opts.format_badge,
    );
    let desired_output_dir = opts.target_root_dir.join(relative_folder);

    // Case A: Baidu share contained loose audio files directly (no archives at all)
    if groups.is_empty() {
        let direct_audio = find_audio_files(&opts.archive_dir);
        if direct_audio.is_empty() {
            return Err(AppError::NotFound(format!(
                "下载目录中未发现压缩包或音频文件: {}",
                opts.archive_dir.display()
            )));
        }
        if is_cancelled(cancel_flag) {
            return Err(AppError::Cancelled);
        }

        // Remove promotional junk BEFORE checking single-subdir flattening.
        clean_promotional_junk_files(&opts.archive_dir);
        let flattened = find_flattened_root(&opts.archive_dir);
        if let Some(ref selected) = opts.selected_track_names {
            if !selected.is_empty() {
                filter_extracted_tracks_by_names(&flattened, selected);
            }
        }

        let output_dir = resolve_output_dir(&desired_output_dir, opts.merge_existing_output);
        move_dir_contents_cancellable(&flattened, &output_dir, cancel_flag)?;
        let audio_count = find_audio_files(&output_dir).len();
        on_progress(100.0, format!("已整理 {} 个音频文件", audio_count));

        return Ok(ExtractionResult {
            output_dir,
            extracted_archives: Vec::new(),
            deleted_archives: Vec::new(),
            audio_file_count: audio_count,
        });
    }

    // Pre-flight POSIX `statvfs` disk space guard (estimated_bytes * 1.15 margin)
    let estimated_outer_bytes = estimate_archive_extracted_bytes(&groups);
    check_disk_space_for_extraction(&opts.archive_dir, estimated_outer_bytes)?;
    if opts.target_root_dir != opts.archive_dir {
        let _ = check_disk_space_for_extraction(&opts.target_root_dir, estimated_outer_bytes)?;
    }

    // Case B: One or more archive groups -> extract via lib7zz.so with automatic pure-Rust fallback
    let seven_z = find_7z_executable(opts.native_lib_dir.as_deref()).ok();
    let staging_dir = opts
        .archive_dir
        .join(format!("_hiresdesk_staging_{}", uuid::Uuid::new_v4().simple()));
    fs::create_dir_all(&staging_dir)?;
    let mut staging_guard = TempDirCleanupGuard::new(staging_dir.clone());

    let outer_pw_ring = build_candidate_password_ring(opts.password.as_deref());
    let mut deleted_archives = Vec::new();
    let mut outer_deleted_early = false;

    let extraction_attempt = (|| -> AppResult<(Vec<PathBuf>, Vec<PathBuf>)> {
        let total_groups = groups.len().max(1) as f64;
        let mut extracted_primaries = Vec::new();
        let mut all_source_volumes = Vec::new();
        let mut last_working_pw: Option<String> = None;

        for (idx, group) in groups.iter().enumerate() {
            if is_cancelled(cancel_flag) {
                return Err(AppError::Cancelled);
            }
            let file_label = group
                .primary_volume
                .file_name()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_else(|| "archive".to_string());

            let base_pct = (idx as f64 / total_groups) * 80.0;
            let span_pct = 80.0 / total_groups;
            on_progress(base_pct, format!("正在检查压缩包安全与结构: {file_label}"));

            let ring = build_candidate_password_ring_with_hint(
                last_working_pw.as_deref(),
                opts.password.as_deref(),
            );
            let used_ring = if last_working_pw.is_some() {
                &ring
            } else {
                &outer_pw_ring
            };

            let matched_pw = extract_group_with_password_ring(
                seven_z.as_deref(),
                group,
                &staging_dir,
                used_ring,
                cancel_flag,
                |pct| {
                    let overall = base_pct + (pct / 100.0) * span_pct;
                    on_progress(overall, format!("正在解压 {file_label} ({pct:.0}%)"));
                },
            )?;
            if matched_pw.is_some() {
                last_working_pw = matched_pw;
            }

            extracted_primaries.push(group.primary_volume.clone());
            all_source_volumes.extend(group.all_volumes.iter().cloned());
        }

        if is_cancelled(cancel_flag) {
            return Err(AppError::Cancelled);
        }

        // 1-level nested archive extraction with full password ring + disk space check
        let nested_groups = discover_archive_groups(&staging_dir)?;
        if !nested_groups.is_empty() {
            let estimated_nested_bytes = estimate_archive_extracted_bytes(&nested_groups);
            check_disk_space_for_extraction(&staging_dir, estimated_nested_bytes)?;

            let nested_pw_ring = build_candidate_password_ring_with_hint(
                last_working_pw.as_deref(),
                opts.password.as_deref(),
            );

            let nested_total = nested_groups.len() as f64;
            for (n_idx, n_group) in nested_groups.iter().enumerate() {
                if is_cancelled(cancel_flag) {
                    return Err(AppError::Cancelled);
                }
                let n_label = n_group
                    .primary_volume
                    .file_name()
                    .map(|s| s.to_string_lossy().to_string())
                    .unwrap_or_else(|| "nested".to_string());

                let nested_dest = n_group
                    .primary_volume
                    .parent()
                    .unwrap_or(&staging_dir)
                    .to_path_buf();

                let base_pct = 80.0 + (n_idx as f64 / nested_total) * 15.0;
                let span_pct = 15.0 / nested_total;
                let _ = extract_group_with_password_ring(
                    seven_z.as_deref(),
                    n_group,
                    &nested_dest,
                    &nested_pw_ring,
                    cancel_flag,
                    |pct| {
                        let overall = base_pct + (pct / 100.0) * span_pct;
                        on_progress(overall, format!("正在解压嵌套压缩包 {n_label} ({pct:.0}%)"));
                    },
                )?;

                // Always delete extracted inner nested archive immediately to reclaim space
                for vol in &n_group.all_volumes {
                    let _ = fs::remove_file(vol);
                }
            }

            // Immediately delete outer archive(s) once nested inner extraction finishes cleanly
            // to cut peak disk usage in half before organizing/moving to target_root_dir!
            if opts.auto_delete_archives && !find_audio_files(&staging_dir).is_empty() {
                info!(
                    "Nested archive extraction finished cleanly; deleting {} outer archive volume(s) immediately to halve peak disk usage",
                    all_source_volumes.len()
                );
                delete_archive_volumes_with_metadata(&all_source_volumes, &mut deleted_archives);
                outer_deleted_early = true;
            }
        }

        if is_cancelled(cancel_flag) {
            return Err(AppError::Cancelled);
        }

        fix_garbled_gbk_filenames(&staging_dir);
        clean_promotional_junk_files(&staging_dir);

        Ok((extracted_primaries, all_source_volumes))
    })();

    let (extracted_archives, all_source_volumes) = extraction_attempt?;

    if is_cancelled(cancel_flag) {
        return Err(AppError::Cancelled);
    }

    // Verify audio files exist BEFORE touching remaining original archives
    let flattened_root = find_flattened_root(&staging_dir);
    if let Some(ref selected) = opts.selected_track_names {
        if !selected.is_empty() {
            on_progress(
                92.0,
                format!("正在按已选曲目筛选（{} 首）...", selected.len()),
            );
            filter_extracted_tracks_by_names(&flattened_root, selected);
        }
    }

    let audio_files = find_audio_files(&flattened_root);
    if audio_files.is_empty() {
        warn!(
            "No audio files found after extraction in {}; keeping original archives",
            staging_dir.display()
        );
        return Err(AppError::ExternalTool(
            "解压完成但未检测到任何音频文件（已保留原压缩包以免数据丢失）".to_string(),
        ));
    }

    let output_dir = resolve_output_dir(&desired_output_dir, opts.merge_existing_output);
    on_progress(96.0, "正在整理专辑输出目录".to_string());
    move_dir_contents_cancellable(&flattened_root, &output_dir, cancel_flag)?;
    let _ = fs::remove_dir_all(&staging_dir);
    staging_guard.disarm();

    let final_audio_files = find_audio_files(&output_dir);
    if final_audio_files.is_empty() {
        return Err(AppError::ExternalTool(
            "整理后输出目录未找到音频文件（已保留原压缩包）".to_string(),
        ));
    }

    // Delete original archive volumes ONLY after verifying extracted audio files exist
    if opts.auto_delete_archives && !outer_deleted_early {
        delete_archive_volumes_with_metadata(&all_source_volumes, &mut deleted_archives);
    }

    on_progress(
        100.0,
        format!("解压完成，共 {} 个音频文件", final_audio_files.len()),
    );

    Ok(ExtractionResult {
        output_dir,
        extracted_archives,
        deleted_archives,
        audio_file_count: final_audio_files.len(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn zip_slip_rejects_traversal_and_absolute_paths() {
        assert!(validate_archive_entry_path("Album/01 - Track.flac").is_ok());
        assert!(validate_archive_entry_path("../evil.flac").is_err());
        assert!(validate_archive_entry_path("Album/../../etc/passwd").is_err());
        assert!(validate_archive_entry_path("/etc/passwd").is_err());
        assert!(validate_archive_entry_path(r"C:\Windows\system32\evil.dll").is_err());
        assert!(validate_archive_entry_path("foo\0bar.flac").is_err());
    }

    #[test]
    fn clean_promotional_and_macos_junk_preserves_audio() {
        let tmp = TempDir::new().unwrap();
        let dir = tmp.path();
        fs::write(dir.join("01 - Track.flac"), b"fLaC").unwrap();
        fs::write(dir.join("._01 - Track.flac"), b"appledouble").unwrap();
        fs::write(dir.join(".DS_Store"), b"ds").unwrap();
        fs::write(dir.join("唯一官网防失联.txt"), b"spam").unwrap();
        fs::write(dir.join("cnhifi.url"), b"[InternetShortcut]").unwrap();
        fs::write(dir.join("Album Notes.txt"), b"real liner notes").unwrap();
        fs::create_dir_all(dir.join("__MACOSX")).unwrap();
        fs::write(dir.join("__MACOSX").join("junk"), b"x").unwrap();

        let removed = clean_promotional_junk_files(dir);
        assert!(removed >= 5);
        assert!(dir.join("01 - Track.flac").is_file());
        assert!(dir.join("Album Notes.txt").is_file());
        assert!(!dir.join("._01 - Track.flac").exists());
        assert!(!dir.join(".DS_Store").exists());
        assert!(!dir.join("唯一官网防失联.txt").exists());
        assert!(!dir.join("cnhifi.url").exists());
        assert!(!dir.join("__MACOSX").exists());
    }

    fn simulate_cp437_mojibake_from_gbk(chinese_utf8: &str) -> String {
        let (gbk_bytes, _, _) = GB18030.encode(chinese_utf8);
        gbk_bytes
            .iter()
            .map(|&b| {
                if b < 0x80 {
                    b as char
                } else {
                    CP437_HIGH_TABLE[(b - 0x80) as usize]
                }
            })
            .collect()
    }

    #[test]
    fn cp437_mojibaked_gbk_chinese_track_names_are_100_percent_recovered() {
        let tmp = TempDir::new().unwrap();
        let dir = tmp.path();

        let original_folder = "单依纯 - 勇敢额度 [24bit-48kHz FLAC]";
        let original_track_1 = "01 - 单依纯 - 独白.flac";
        let original_track_2 = "02 - 张学友 - 无损音频国语《吻别》.flac";

        let garbled_folder = simulate_cp437_mojibake_from_gbk(original_folder);
        let garbled_track_1 = simulate_cp437_mojibake_from_gbk(original_track_1);
        let garbled_track_2 = simulate_cp437_mojibake_from_gbk(original_track_2);

        // Sanity-check that CP437 simulation actually produced box-drawing (> 0xFF) mojibake
        assert!(garbled_track_1.chars().any(|c| (c as u32) > 0xFF));
        assert_ne!(garbled_track_1, original_track_1);

        let sub = dir.join(&garbled_folder);
        fs::create_dir_all(&sub).unwrap();
        fs::write(sub.join(&garbled_track_1), b"fLaC_1").unwrap();
        fs::write(sub.join(&garbled_track_2), b"fLaC_2").unwrap();
        // Valid UTF-8 Chinese and Western accented titles must never be altered
        fs::write(dir.join("03 - 周杰伦 - 晴天.flac"), b"fLaC_3").unwrap();
        fs::write(dir.join("04 - Café & Mötley Crüe.flac"), b"fLaC_4").unwrap();

        let renamed = fix_garbled_gbk_filenames(dir);
        assert_eq!(renamed, 3);

        let recovered_dir = dir.join(original_folder);
        assert!(recovered_dir.is_dir(), "album folder should be recovered");
        assert!(
            recovered_dir.join(original_track_1).is_file(),
            "CP437-mojibaked '01 - 单依纯 - 独白.flac' must be 100% recovered"
        );
        assert!(
            recovered_dir.join(original_track_2).is_file(),
            "CP437-mojibaked track with Greek/math high bytes (0xE0..0xFE) must be 100% recovered"
        );
        assert!(dir.join("03 - 周杰伦 - 晴天.flac").is_file());
        assert!(dir.join("04 - Café & Mötley Crüe.flac").is_file());
    }

    /// Build a minimal valid uncompressed (Stored) ZIP archive whose entry filename is stored
    /// as raw GBK bytes WITHOUT the UTF-8 general-purpose bit 11 flag (`0x0800`).
    fn build_raw_gbk_stored_zip(entry_gbk_bytes: &[u8], payload: &[u8]) -> Vec<u8> {
        // Standard IEEE 802.3 CRC-32 for ZIP
        fn crc32_ieee(data: &[u8]) -> u32 {
            let mut crc = 0xFFFF_FFFFu32;
            for &b in data {
                crc ^= b as u32;
                for _ in 0..8 {
                    crc = if (crc & 1) != 0 {
                        (crc >> 1) ^ 0xEDB8_8320
                    } else {
                        crc >> 1
                    };
                }
            }
            !crc
        }

        let crc = crc32_ieee(payload);
        let size = payload.len() as u32;
        let name_len = entry_gbk_bytes.len() as u16;

        let mut out = Vec::new();
        // Local File Header (0x04034b50)
        out.extend_from_slice(&0x0403_4B50u32.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes()); // version needed (2.0)
        out.extend_from_slice(&0u16.to_le_bytes()); // flags = 0 (NO UTF-8 bit 11!)
        out.extend_from_slice(&0u16.to_le_bytes()); // method = 0 (Stored)
        out.extend_from_slice(&0u16.to_le_bytes()); // mod time
        out.extend_from_slice(&0u16.to_le_bytes()); // mod date
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&name_len.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // extra len
        out.extend_from_slice(entry_gbk_bytes);
        out.extend_from_slice(payload);

        let cd_offset = out.len() as u32;
        // Central Directory Header (0x02014b50)
        out.extend_from_slice(&0x0201_4B50u32.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes()); // version made by (DOS/OEM = 0)
        out.extend_from_slice(&20u16.to_le_bytes()); // version needed
        out.extend_from_slice(&0u16.to_le_bytes()); // flags = 0 (NO UTF-8 bit 11!)
        out.extend_from_slice(&0u16.to_le_bytes()); // method = 0
        out.extend_from_slice(&0u16.to_le_bytes()); // mod time
        out.extend_from_slice(&0u16.to_le_bytes()); // mod date
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&name_len.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // extra len
        out.extend_from_slice(&0u16.to_le_bytes()); // comment len
        out.extend_from_slice(&0u16.to_le_bytes()); // disk number
        out.extend_from_slice(&0u16.to_le_bytes()); // internal attrs
        out.extend_from_slice(&0u32.to_le_bytes()); // external attrs
        out.extend_from_slice(&0u32.to_le_bytes()); // local header offset = 0
        out.extend_from_slice(entry_gbk_bytes);

        let cd_size = (out.len() as u32) - cd_offset;
        // End of Central Directory (0x06054b50)
        out.extend_from_slice(&0x0605_4B50u32.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&cd_size.to_le_bytes());
        out.extend_from_slice(&cd_offset.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out
    }

    #[test]
    fn single_volume_gbk_zip_routes_directly_to_pure_rust_gb18030_extractor() {
        let tmp = TempDir::new().unwrap();
        let archive_dir = tmp.path().join("dl");
        let target_dir = tmp.path().join("Music");
        fs::create_dir_all(&archive_dir).unwrap();
        fs::create_dir_all(&target_dir).unwrap();

        let (gbk_name, _, _) = GB18030.encode("单依纯 - 独白/01 - 单依纯 - 独白.flac");
        let zip_bytes = build_raw_gbk_stored_zip(&gbk_name, b"fLaC_GBK_PAYLOAD");
        let zip_path = archive_dir.join("album_gbk.zip");
        fs::write(&zip_path, zip_bytes).unwrap();

        assert!(zip_has_non_utf8_entries(&zip_path));

        let res = extract_and_organize(
            &ExtractionOptions {
                archive_dir,
                target_root_dir: target_dir,
                folder_template: "{artist} - {album}".to_string(),
                artist: "单依纯".to_string(),
                album: "独白".to_string(),
                format_badge: "FLAC".to_string(),
                password: None,
                auto_delete_archives: true,
                native_lib_dir: None,
                selected_track_names: None,
                merge_existing_output: false,
                cancel_flag: None,
            },
            |_pct, _msg| {},
        )
        .unwrap();

        assert_eq!(res.audio_file_count, 1);
        assert!(res.output_dir.join("01 - 单依纯 - 独白.flac").is_file());
    }

    #[test]
    fn sanitize_archive_password_strips_labels_quotes_and_whitespace() {
        assert_eq!(sanitize_archive_password("  解压密码：hr.cnhifi.net  \n"), "hr.cnhifi.net");
        assert_eq!(sanitize_archive_password("密码: \"cnhifi.net\""), "cnhifi.net");
        assert_eq!(sanitize_archive_password("提取码：「abcd」\r\n"), "abcd");
        assert_eq!(sanitize_archive_password("Password: 'MySecret'"), "MySecret");
        assert_eq!(sanitize_archive_password("  “hr.cnhifi.net”\u{3000}"), "hr.cnhifi.net");
        assert_eq!(sanitize_archive_password("解压密码：   "), "");

        let ring = build_candidate_password_ring(Some("解压密码：custom_pw"));
        assert_eq!(ring[0].as_deref(), Some("custom_pw"));
        assert_eq!(ring[1].as_deref(), Some("hr.cnhifi.net"));
        assert_eq!(ring[2].as_deref(), Some("www.cnhifi.net"));
        assert_eq!(ring[3].as_deref(), Some("cnhifi.net"));
        assert_eq!(ring[4].as_deref(), Some("cnhifi"));
        assert_eq!(ring[5], None);
    }

    #[test]
    fn nested_archive_deletes_outer_immediately_and_checks_disk_space() {
        let tmp = TempDir::new().unwrap();
        let archive_dir = tmp.path().join("dl");
        let target_dir = tmp.path().join("Music");
        fs::create_dir_all(&archive_dir).unwrap();
        fs::create_dir_all(&target_dir).unwrap();

        let inner_zip = build_raw_gbk_stored_zip(b"01 - Track.flac", b"fLaC_NESTED");
        let outer_zip = build_raw_gbk_stored_zip(b"inner.zip", &inner_zip);
        let outer_path = archive_dir.join("outer.zip");
        fs::write(&outer_path, outer_zip).unwrap();

        let res = extract_and_organize(
            &ExtractionOptions {
                archive_dir,
                target_root_dir: target_dir,
                folder_template: "{artist} - {album}".to_string(),
                artist: "Artist".to_string(),
                album: "NestedAlbum".to_string(),
                format_badge: "FLAC".to_string(),
                password: None,
                auto_delete_archives: true,
                native_lib_dir: None,
                selected_track_names: None,
                merge_existing_output: false,
                cancel_flag: None,
            },
            |_pct, _msg| {},
        )
        .unwrap();

        assert_eq!(res.audio_file_count, 1);
        assert!(res.output_dir.join("01 - Track.flac").is_file());
        assert!(!outer_path.exists());
        assert!(res.deleted_archives.contains(&outer_path));
    }

    #[test]
    fn shift_jis_japanese_zip_and_cp437_recovery_decode_cleanly_without_breaking_gbk() {
        let jp_path = "宇多田ヒカル - First Love/01 - 宇多田ヒカル - 君に夢中.flac";
        let (sjis_bytes, _, had_err) = SHIFT_JIS.encode(jp_path);
        assert!(!had_err);
        assert_eq!(decode_zip_entry_name(&sjis_bytes), jp_path);

        let jp_kana_only = "あいみょん - マリーゴールド.flac";
        let (sjis_kana, _, _) = SHIFT_JIS.encode(jp_kana_only);
        assert_eq!(decode_zip_entry_name(&sjis_kana), jp_kana_only);

        // Simulate CP437 mojibake of Shift-JIS Japanese track name
        let garbled_jp: String = sjis_kana
            .iter()
            .map(|&b| {
                if b < 0x80 {
                    b as char
                } else {
                    CP437_HIGH_TABLE[(b - 0x80) as usize]
                }
            })
            .collect();
        assert_eq!(
            recover_mojibaked_gbk_name(&garbled_jp).as_deref(),
            Some(jp_kana_only)
        );

        // Standard Chinese GBK must still decode via GB18030 (not half-width katakana Shift-JIS)
        let cn_path = "单依纯 - 勇敢额度/01 - 周杰伦 - 晴天.flac";
        let (gbk_bytes, _, _) = GB18030.encode(cn_path);
        assert_eq!(decode_zip_entry_name(&gbk_bytes), cn_path);

        // End-to-end single-volume Shift-JIS ZIP extraction
        let tmp = TempDir::new().unwrap();
        let archive_dir = tmp.path().join("dl");
        let target_dir = tmp.path().join("Music");
        fs::create_dir_all(&archive_dir).unwrap();
        fs::create_dir_all(&target_dir).unwrap();

        let zip_bytes = build_raw_gbk_stored_zip(&sjis_bytes, b"fLaC_JP");
        fs::write(archive_dir.join("jp_album.zip"), zip_bytes).unwrap();

        let res = extract_and_organize(
            &ExtractionOptions {
                archive_dir,
                target_root_dir: target_dir,
                folder_template: "{artist} - {album}".to_string(),
                artist: "宇多田ヒカル".to_string(),
                album: "First Love".to_string(),
                format_badge: "FLAC".to_string(),
                password: None,
                auto_delete_archives: true,
                native_lib_dir: None,
                selected_track_names: None,
                merge_existing_output: false,
                cancel_flag: None,
            },
            |_pct, _msg| {},
        )
        .unwrap();
        assert_eq!(res.audio_file_count, 1);
        assert!(res
            .output_dir
            .join("01 - 宇多田ヒカル - 君に夢中.flac")
            .is_file());
    }

    #[test]
    fn stale_temp_dirs_swept_and_skipped_and_promo_files_ignored_in_flatten() {
        let tmp = TempDir::new().unwrap();
        let dl_dir = tmp.path().join("dl");
        let target_dir = tmp.path().join("Music");
        fs::create_dir_all(&dl_dir).unwrap();
        fs::create_dir_all(&target_dir).unwrap();

        // Stale temp dirs containing stray archives must be skipped by discover_archive_groups
        let stale_staging = dl_dir.join("_hiresdesk_staging_deadbeef");
        let stale_pwtry = dl_dir.join("_hiresdesk_pwtry_deadbeef");
        fs::create_dir_all(&stale_staging).unwrap();
        fs::create_dir_all(&stale_pwtry).unwrap();
        fs::write(stale_staging.join("stray.zip"), b"PK\x03\x04").unwrap();
        fs::write(stale_pwtry.join("stray2.zip"), b"PK\x03\x04").unwrap();
        assert!(discover_archive_groups(&dl_dir).unwrap().is_empty());

        // Single-subdir flattening must ignore .url/.txt/.html promo files while preserving cover.jpg
        let sub = dl_dir.join("AlbumWrapper");
        fs::create_dir_all(&sub).unwrap();
        fs::write(sub.join("01 - Track.flac"), b"fLaC").unwrap();
        fs::write(dl_dir.join("site.url"), b"[InternetShortcut]").unwrap();
        fs::write(dl_dir.join("readme.txt"), b"promo").unwrap();
        fs::write(dl_dir.join("info.html"), b"<html></html>").unwrap();

        // Cancelled extract_and_organize aborts immediately
        let cancelled = Arc::new(AtomicBool::new(true));
        let cancel_res = extract_and_organize(
            &ExtractionOptions {
                archive_dir: dl_dir.clone(),
                target_root_dir: target_dir.clone(),
                folder_template: "{artist} - {album}".to_string(),
                artist: "Artist".to_string(),
                album: "FlatAlbum".to_string(),
                format_badge: "FLAC".to_string(),
                password: None,
                auto_delete_archives: true,
                native_lib_dir: None,
                selected_track_names: None,
                merge_existing_output: false,
                cancel_flag: Some(cancelled),
            },
            |_pct, _msg| {},
        );
        assert!(matches!(cancel_res, Err(AppError::Cancelled)));

        // Non-cancelled extraction sweeps stale temp dirs, cleans promo junk, and flattens AlbumWrapper
        let res = extract_and_organize(
            &ExtractionOptions {
                archive_dir: dl_dir.clone(),
                target_root_dir: target_dir,
                folder_template: "{artist} - {album}".to_string(),
                artist: "Artist".to_string(),
                album: "FlatAlbum".to_string(),
                format_badge: "FLAC".to_string(),
                password: None,
                auto_delete_archives: true,
                native_lib_dir: None,
                selected_track_names: None,
                merge_existing_output: false,
                cancel_flag: None,
            },
            |_pct, _msg| {},
        )
        .unwrap();
        assert!(!stale_staging.exists());
        assert!(!stale_pwtry.exists());
        assert!(res.output_dir.join("01 - Track.flac").is_file());
        assert!(!res.output_dir.join("AlbumWrapper").exists());

        // Cover art alongside a single subdir must NOT be dropped by flattening
        let cover_dir = tmp.path().join("with_cover");
        fs::create_dir_all(cover_dir.join("CD1")).unwrap();
        fs::write(cover_dir.join("cover.jpg"), b"jpg").unwrap();
        assert_eq!(find_flattened_root(&cover_dir), cover_dir);
    }

    #[test]
    fn slt_uncompressed_size_and_encrypted_header_wrong_password_classify_accurately() {
        let slt = "\
7-Zip 24.08 (arm64) : Copyright (c) 1999-2024 Igor Pavlov\n\
\n\
----------\n\
Path = Album/Disc1.iso\n\
Folder = -\n\
Size = 4724464025\n\
Encrypted = +\n\
Characteristics = UTF8\n\
\n\
Path = Album\n\
Folder = +\n\
Size = 0\n\
Encrypted = -\n";
        let entries = parse_7z_slt_output(slt);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].uncompressed_size, 4_724_464_025);
        assert!(entries[0].encrypted);
        assert!(entries[1].is_dir);

        assert!(is_wrong_password_output("", "ERROR: Cannot open encrypted archive. Wrong password?"));
        assert!(is_sevenz_rust_enum_password_error(
            &sevenz_rust::Error::PasswordRequired,
            false
        ));
        assert!(is_sevenz_rust_enum_password_error(
            &sevenz_rust::Error::BadTerminatedheader(0x7F),
            true
        ));
        assert!(!is_sevenz_rust_enum_password_error(
            &sevenz_rust::Error::BadTerminatedheader(0x7F),
            false
        ));
    }
}
