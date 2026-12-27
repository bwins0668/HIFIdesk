use std::collections::{BTreeMap, HashSet};
use std::fs::{self, File};
use std::io::{BufReader, Read};
use std::path::{Component, Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex, OnceLock};
use std::time::Duration;

use encoding_rs::GB18030;
use regex::Regex;
use tracing::{debug, info, warn};
use walkdir::WalkDir;

use crate::error::{AppError, AppResult};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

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

fn part_rar_re() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)^(?P<stem>.+)\.part(?P<num>\d+)\.rar$").ok())
        .as_ref()
}

fn legacy_rar_part_re() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)^(?P<stem>.+)\.r(?P<num>\d{2,3})$").ok())
        .as_ref()
}

fn numbered_split_re() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)^(?P<stem>.+)\.(?P<num>\d{3})$").ok())
        .as_ref()
}

fn zip_split_re() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)^(?P<stem>.+)\.z(?P<num>\d{2,3})$").ok())
        .as_ref()
}

fn progress_pct_re() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?:^|\s)(\d{1,3})%").ok())
        .as_ref()
}

fn drive_prefix_re() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[A-Za-z]:").ok()).as_ref()
}

/// RAII child-process lifecycle guard for `7z.exe`.
/// Ensures that if extraction is cancelled, errors out, or unwinds, any running `7z.exe` child
/// process is immediately terminated (`kill()`) and reaped (`wait()`) so zero zombie `7z.exe`
/// processes remain holding file locks on work or staging directories.
struct SevenZipChildGuard(Option<Child>);

impl SevenZipChildGuard {
    fn new(child: Child) -> Self {
        Self(Some(child))
    }

    fn try_wait(&mut self) -> std::io::Result<Option<ExitStatus>> {
        match self.0.as_mut() {
            Some(child) => {
                let res = child.try_wait()?;
                if res.is_some() {
                    self.0 = None;
                }
                Ok(res)
            }
            None => Ok(None),
        }
    }

    fn wait(&mut self) -> std::io::Result<ExitStatus> {
        match self.0.take() {
            Some(mut child) => child.wait(),
            None => Err(std::io::Error::other("7z.exe child process already reaped")),
        }
    }

    fn kill_and_wait(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Drop for SevenZipChildGuard {
    fn drop(&mut self) {
        self.kill_and_wait();
    }
}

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
    pub resource_dir: Option<PathBuf>,
    /// Optional track names selected by the user; when non-empty, only matching audio tracks
    /// are kept (companion files like covers/CUE/booklets are always preserved).
    pub selected_track_names: Option<Vec<String>>,
    /// When true (e.g. partial single-track downloads), merge into existing album folder rather
    /// than creating `Album (2)` duplicates.
    pub merge_existing_output: bool,
}

#[derive(Debug, Clone)]
pub struct ExtractionResult {
    pub output_dir: PathBuf,
    pub extracted_archives: Vec<PathBuf>,
    pub deleted_archives: Vec<PathBuf>,
    pub audio_file_count: usize,
}

/// Locate `7z.exe` across bundled resource paths, executable directory,
/// portable runtime directory, and system 7-Zip installation fallbacks.
pub fn find_7z_executable(resource_dir: Option<&Path>) -> AppResult<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();

    if let Some(res) = resource_dir {
        candidates.push(res.join("7z.exe"));
        candidates.push(res.join("resources").join("7z.exe"));
        candidates.push(res.join("runtime").join("7z.exe"));
    }

    if let Ok(exe_path) = std::env::current_exe() {
        if let Some(exe_dir) = exe_path.parent() {
            candidates.push(exe_dir.join("7z.exe"));
            candidates.push(exe_dir.join("resources").join("7z.exe"));
            candidates.push(exe_dir.join("runtime").join("7z.exe"));

            // Support `cargo test` running from `src-tauri/target/debug/deps`
            let mut ancestor = Some(exe_dir);
            for _ in 0..5 {
                if let Some(dir) = ancestor {
                    candidates.push(dir.join("resources").join("7z.exe"));
                    candidates.push(dir.join("src-tauri").join("resources").join("7z.exe"));
                    ancestor = dir.parent();
                }
            }
        }
    }

    if let Ok(cwd) = std::env::current_dir() {
        candidates.push(cwd.join("resources").join("7z.exe"));
        candidates.push(cwd.join("src-tauri").join("resources").join("7z.exe"));
    }

    if let Ok(local_app_data) = std::env::var("LOCALAPPDATA") {
        let runtime_root = PathBuf::from(local_app_data).join("HiResDesk").join("runtime");
        candidates.push(runtime_root.join("7z.exe"));
        if let Ok(entries) = fs::read_dir(&runtime_root) {
            for entry in entries.flatten() {
                let p = entry.path().join("7z.exe");
                if p.is_file() {
                    candidates.push(p);
                }
            }
        }
    }

    // Standard Windows 7-Zip dev/system fallbacks
    candidates.push(PathBuf::from(r"C:\Program Files\7-Zip\7z.exe"));
    candidates.push(PathBuf::from(r"C:\Program Files (x86)\7-Zip\7z.exe"));

    for candidate in candidates {
        if candidate.is_file() {
            debug!("Found 7z.exe at {}", candidate.display());
            return Ok(candidate);
        }
    }

    // Fallback to PATH search
    if let Ok(path_var) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let candidate = dir.join("7z.exe");
            if candidate.is_file() {
                return Ok(candidate);
            }
        }
    }

    Err(AppError::ExternalTool(
        "未找到 7z.exe（已检查内置 resources/runtime 与系统 7-Zip 目录）".to_string(),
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
///
/// Only the primary volume of each multi-volume set is placed in
/// `ArchiveGroup.primary_volume`, while `all_volumes` contains every part so
/// cleanup deletes the whole set cleanly.
pub fn discover_archive_groups(dir: &Path) -> AppResult<Vec<ArchiveGroup>> {
    if !dir.exists() {
        return Ok(Vec::new());
    }

    // Group files per parent directory so multi-volume sets in separate subfolders don't collide.
    let mut files_by_dir: BTreeMap<PathBuf, Vec<PathBuf>> = BTreeMap::new();
    for entry in WalkDir::new(dir).into_iter().filter_map(|e| e.ok()) {
        if entry.file_type().is_file() {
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
                if let Some(caps) = part_rar_re().and_then(|re| re.captures(fname)) {
                    if let (Some(stem_m), Some(num_m)) = (caps.name("stem"), caps.name("num")) {
                        let stem = stem_m.as_str().to_ascii_lowercase();
                        let num: u32 = num_m.as_str().parse().unwrap_or(u32::MAX);
                        rar_part_sets.entry(stem).or_default().push((num, f.clone()));
                    }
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
                if let Some(caps) = numbered_split_re().and_then(|re| re.captures(fname)) {
                    if let (Some(stem_m), Some(num_m)) = (caps.name("stem"), caps.name("num")) {
                        let stem = stem_m.as_str().to_ascii_lowercase();
                        let num: u32 = num_m.as_str().parse().unwrap_or(u32::MAX);
                        numbered_sets.entry(stem).or_default().push((num, f.clone()));
                    }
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

            // Verify this numbered split is actually an archive (extension hint or magic bytes on .001)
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
                if let Some(caps) = zip_split_re().and_then(|re| re.captures(fname)) {
                    if let Some(stem_m) = caps.name("stem") {
                        let stem = stem_m.as_str().to_ascii_lowercase();
                        zip_split_parts.entry(stem).or_default().push(f.clone());
                    }
                }
            }
        }
        for (stem, mut zparts) in zip_split_parts {
            zparts.sort();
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
            } else if !zparts.is_empty() {
                // Consume orphan `.z01`..`.zNN` volumes even when `<stem>.zip` is missing so
                // `PK\x07\x08` magic bytes don't misclassify `.z01` as a standalone ZIP and
                // `validate_archive_group_completeness` flags the missing `.zip` master volume!
                for v in &zparts {
                    consumed.insert(v.clone());
                }
                groups.push(ArchiveGroup {
                    primary_volume: zparts[0].clone(),
                    all_volumes: zparts,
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
                if let Some(caps) = legacy_rar_part_re().and_then(|re| re.captures(fname)) {
                    if let Some(stem_m) = caps.name("stem") {
                        let stem = stem_m.as_str().to_ascii_lowercase();
                        legacy_rar_parts.entry(stem).or_default().push(f.clone());
                    }
                }
            }
        }
        for (stem, mut rparts) in legacy_rar_parts {
            rparts.sort();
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
            } else if !rparts.is_empty() {
                for v in &rparts {
                    consumed.insert(v.clone());
                }
                groups.push(ArchiveGroup {
                    primary_volume: rparts[0].clone(),
                    all_volumes: rparts,
                    kind: ArchiveKind::Rar,
                });
            }
        }

        // 5. Standalone archives (by extension OR magic bytes for disguised extensions)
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

/// Pre-flight completeness verification for multi-volume archive sets BEFORE starting `7z.exe`.
/// Rejects:
/// - Empty (0-byte) or missing archive volume files
/// - `.part1.rar`..`.partN.rar` missing `.part1.rar` or any intermediate `.partK.rar`
/// - `.7z.001`..`.7z.00N` / `.zip.001`..`.zip.00N` / `.001`..`.00N` missing `.001` or any `.00K`
/// - `.z01`..`.zNN` + `.zip` missing `<stem>.zip`, `.z01`, or any intermediate `.zKK`
/// - Legacy `.rar` + `.r00`..`.rNN` missing `<stem>.rar`, `.r00`, or any intermediate `.rKK`
pub fn validate_archive_group_completeness(group: &ArchiveGroup) -> AppResult<()> {
    if group.all_volumes.is_empty() {
        return Err(AppError::InvalidInput(
            "未找到可用的压缩包分卷文件".to_string(),
        ));
    }

    for vol in &group.all_volumes {
        let meta = fs::metadata(vol).map_err(|e| {
            AppError::NotFound(format!("压缩包分卷文件不存在 ({}): {e}", vol.display()))
        })?;
        if !meta.is_file() || meta.len() == 0 {
            return Err(AppError::InvalidInput(format!(
                "压缩包分卷文件为空或未下载完整（已保留已下载分卷）: {}",
                vol.display()
            )));
        }
    }

    let mut part_rar_nums: HashSet<u32> = HashSet::new();
    let mut part_rar_stem: Option<String> = None;

    let mut numbered_nums: HashSet<u32> = HashSet::new();
    let mut numbered_stem: Option<String> = None;

    let mut zip_split_nums: HashSet<u32> = HashSet::new();
    let mut zip_split_stem: Option<String> = None;
    let mut has_master_zip = false;

    let mut legacy_rar_nums: HashSet<u32> = HashSet::new();
    let mut legacy_rar_stem: Option<String> = None;
    let mut has_master_rar = false;

    for vol in &group.all_volumes {
        let Some(fname) = vol.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        if let Some(caps) = part_rar_re().and_then(|re| re.captures(fname)) {
            if let (Some(stem_m), Some(num_m)) = (caps.name("stem"), caps.name("num")) {
                if let Ok(num) = num_m.as_str().parse::<u32>() {
                    part_rar_nums.insert(num);
                    if part_rar_stem.is_none() {
                        part_rar_stem = Some(stem_m.as_str().to_string());
                    }
                }
            }
            continue;
        }
        if let Some(caps) = numbered_split_re().and_then(|re| re.captures(fname)) {
            if let (Some(stem_m), Some(num_m)) = (caps.name("stem"), caps.name("num")) {
                if let Ok(num) = num_m.as_str().parse::<u32>() {
                    numbered_nums.insert(num);
                    if numbered_stem.is_none() {
                        numbered_stem = Some(stem_m.as_str().to_string());
                    }
                }
            }
            continue;
        }
        if let Some(caps) = zip_split_re().and_then(|re| re.captures(fname)) {
            if let (Some(stem_m), Some(num_m)) = (caps.name("stem"), caps.name("num")) {
                if let Ok(num) = num_m.as_str().parse::<u32>() {
                    zip_split_nums.insert(num);
                    if zip_split_stem.is_none() {
                        zip_split_stem = Some(stem_m.as_str().to_string());
                    }
                }
            }
            continue;
        }
        if let Some(caps) = legacy_rar_part_re().and_then(|re| re.captures(fname)) {
            if let (Some(stem_m), Some(num_m)) = (caps.name("stem"), caps.name("num")) {
                if let Ok(num) = num_m.as_str().parse::<u32>() {
                    legacy_rar_nums.insert(num);
                    if legacy_rar_stem.is_none() {
                        legacy_rar_stem = Some(stem_m.as_str().to_string());
                    }
                }
            }
            continue;
        }

        let lower = fname.to_ascii_lowercase();
        if lower.ends_with(".zip") {
            has_master_zip = true;
        } else if lower.ends_with(".rar") {
            has_master_rar = true;
        }
    }

    if !part_rar_nums.is_empty() {
        let stem = part_rar_stem.unwrap_or_else(|| "archive".to_string());
        let max_num = part_rar_nums.iter().copied().max().unwrap_or(1);
        for expected in 1..=max_num {
            if !part_rar_nums.contains(&expected) {
                return Err(AppError::InvalidInput(format!(
                    "RAR 分卷压缩包缺失第 {expected} 卷 ({stem}.part{expected}.rar)，共检测到至第 {max_num} 卷（已保留原压缩包以免损坏）"
                )));
            }
        }
    }

    if !numbered_nums.is_empty() {
        let stem = numbered_stem.unwrap_or_else(|| "archive".to_string());
        let max_num = numbered_nums.iter().copied().max().unwrap_or(1);
        for expected in 1..=max_num {
            if !numbered_nums.contains(&expected) {
                return Err(AppError::InvalidInput(format!(
                    "分卷压缩包缺失分卷 {stem}.{expected:03}（检测到至 .{max_num:03}，已保留原压缩包）"
                )));
            }
        }
    }

    if !zip_split_nums.is_empty() {
        let stem = zip_split_stem.unwrap_or_else(|| "archive".to_string());
        if !has_master_zip {
            return Err(AppError::InvalidInput(format!(
                "ZIP 分卷压缩包缺失主索引卷 {stem}.zip（已保留原分卷压缩包）"
            )));
        }
        let max_num = zip_split_nums.iter().copied().max().unwrap_or(1);
        for expected in 1..=max_num {
            if !zip_split_nums.contains(&expected) {
                return Err(AppError::InvalidInput(format!(
                    "ZIP 分卷压缩包缺失分卷 {stem}.z{expected:02}（检测到至 .z{max_num:02}，已保留原压缩包）"
                )));
            }
        }
    }

    if !legacy_rar_nums.is_empty() {
        let stem = legacy_rar_stem.unwrap_or_else(|| "archive".to_string());
        if !has_master_rar {
            return Err(AppError::InvalidInput(format!(
                "RAR 分卷压缩包缺失首卷 {stem}.rar（已保留原分卷压缩包）"
            )));
        }
        let max_num = legacy_rar_nums.iter().copied().max().unwrap_or(0);
        for expected in 0..=max_num {
            if !legacy_rar_nums.contains(&expected) {
                return Err(AppError::InvalidInput(format!(
                    "RAR 分卷压缩包缺失分卷 {stem}.r{expected:02}（检测到至 .r{max_num:02}，已保留原压缩包）"
                )));
            }
        }
    }

    Ok(())
}

/// Validate a single archive member path against Zip-Slip / path traversal / Windows ADS attacks.
/// Rejects:
/// - Null bytes and control characters
/// - Leading `/` or `\` (absolute Unix / Windows UNC paths `\\server\share`)
/// - Windows drive prefixes (`C:\...`, `D:foo`) and NTFS Alternate Data Streams (`file.flac:ads`)
/// - Any `..` traversal component or Win32 trailing dots/spaces (`foo.`, `foo `, `.. `)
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
    if drive_prefix_re().is_some_and(|re| re.is_match(entry_path)) || entry_path.contains(':') {
        return Err(format!(
            "拒绝包含驱动器盘符或 NTFS 备用数据流 (ADS) 的路径（Zip-Slip 防护）: {entry_path}"
        ));
    }

    let mut depth: i32 = 0;
    for segment in entry_path.split(['/', '\\']) {
        if segment.is_empty() || segment == "." {
            continue;
        }
        if segment == ".."
            || segment.trim_end_matches(['.', ' ']) == ".."
            || segment.trim_matches(['.', ' ']).is_empty()
        {
            return Err(format!("拒绝包含上级目录穿越的路径（Zip-Slip 防护）: {entry_path}"));
        }
        if segment.ends_with('.') || segment.ends_with(' ') {
            return Err(format!(
                "拒绝包含末尾空格或句点的危险 Windows 路径片段（Zip-Slip 防护）: {entry_path}"
            ));
        }
        if drive_prefix_re().is_some_and(|re| re.is_match(segment)) || segment.contains(':') {
            return Err(format!("拒绝包含驱动器前缀或 ADS 的路径片段（Zip-Slip 防护）: {entry_path}"));
        }
        depth += 1;
    }

    if depth < 0 {
        return Err(format!("路径层级越界（Zip-Slip 防护）: {entry_path}"));
    }

    // Secondary std::path check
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

/// Parse `7z l -slt` output into structured archive entry metadata.
pub fn parse_7z_slt_output(stdout: &str) -> Vec<ArchiveEntryInfo> {
    let mut entries = Vec::new();
    let mut in_entries = false;
    let mut cur_path: Option<String> = None;
    let mut cur_is_dir = false;
    let mut cur_encrypted = false;
    let mut cur_characteristics = String::new();

    let flush_current = |entries: &mut Vec<ArchiveEntryInfo>,
                         cur_path: &mut Option<String>,
                         cur_is_dir: &mut bool,
                         cur_encrypted: &mut bool,
                         cur_characteristics: &mut String| {
        if let Some(path) = cur_path.take() {
            entries.push(ArchiveEntryInfo {
                path,
                is_dir: *cur_is_dir,
                encrypted: *cur_encrypted,
                characteristics: std::mem::take(cur_characteristics),
            });
        }
        *cur_is_dir = false;
        *cur_encrypted = false;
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
                &mut cur_characteristics,
            );
            continue;
        }
        if let Some((key, val)) = line.split_once(" = ") {
            match key {
                "Path" => cur_path = Some(val.to_string()),
                "Folder" => cur_is_dir = val == "+",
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
        &mut cur_characteristics,
    );

    entries
}

/// Determine whether a ZIP archive likely uses legacy GBK/CP936 filenames
/// (no UTF-8 flag bit or Info-ZIP Unicode Path extra field set, and non-ASCII characters present).
pub fn should_use_cp936_for_zip(entries: &[ArchiveEntryInfo]) -> bool {
    for entry in entries {
        let upper = entry.characteristics.to_ascii_uppercase();
        if upper.contains("UTF8") || upper.split_whitespace().any(|t| t == "UP") {
            continue;
        }
        if !entry.path.is_ascii() {
            return true;
        }
    }
    false
}

/// Detect whether `7z.exe` output indicates a wrong or missing archive password.
pub fn is_wrong_password_output(stdout: &str, stderr: &str) -> bool {
    let combined = format!("{}\n{}", stderr, stdout).to_ascii_lowercase();
    combined.contains("wrong password")
        || combined.contains("data error in encrypted file")
        || combined.contains("crc failed in encrypted file")
        || combined.contains("can not open encrypted archive")
        || combined.contains("enter password")
}

/// Inspect archive entries with `7z l -slt` and validate every entry path
/// against Zip-Slip traversal before extraction starts.
pub fn inspect_and_validate_archive(
    seven_z: &Path,
    archive_path: &Path,
    password: Option<&str>,
) -> AppResult<Vec<ArchiveEntryInfo>> {
    inspect_and_validate_archive_cancellable(seven_z, archive_path, password, None)
}

/// Cancellable, zombie-free `7z l -slt` archive entry inspection & Zip-Slip validation.
pub fn inspect_and_validate_archive_cancellable(
    seven_z: &Path,
    archive_path: &Path,
    password: Option<&str>,
    cancel_flag: Option<&AtomicBool>,
) -> AppResult<Vec<ArchiveEntryInfo>> {
    if cancel_flag.is_some_and(|f| f.load(Ordering::Acquire)) {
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
        AppError::ExternalTool(format!("启动 7z.exe 列表检查失败 ({}): {e}", archive_path.display()))
    })?;

    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();
    let mut child_guard = SevenZipChildGuard::new(child);

    let stdout_handle = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut out) = stdout_pipe {
            let _ = out.read_to_end(&mut buf);
        }
        String::from_utf8_lossy(&buf).into_owned()
    });
    let stderr_handle = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut err) = stderr_pipe {
            let _ = err.read_to_end(&mut buf);
        }
        String::from_utf8_lossy(&buf).into_owned()
    });

    let status = loop {
        if cancel_flag.is_some_and(|f| f.load(Ordering::Acquire)) {
            child_guard.kill_and_wait();
            let _ = stdout_handle.join();
            let _ = stderr_handle.join();
            return Err(AppError::Cancelled);
        }
        match child_guard.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(e) => {
                child_guard.kill_and_wait();
                let _ = stdout_handle.join();
                let _ = stderr_handle.join();
                return Err(AppError::ExternalTool(format!(
                    "等待 7z.exe 列表检查退出失败 ({}): {e}",
                    archive_path.display()
                )));
            }
        }
    };

    let stdout = stdout_handle.join().unwrap_or_default();
    let stderr = stderr_handle.join().unwrap_or_default();

    if !status.success() {
        if is_wrong_password_output(&stdout, &stderr) {
            return Err(AppError::WrongArchivePassword(format!(
                "压缩包 {} 需要正确的解压密码",
                archive_path.display()
            )));
        }
        return Err(AppError::ExternalTool(format!(
            "7z 检查压缩包失败 ({}): {}",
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

/// Extract a single archive (or primary volume of a multi-volume set) into `staging_dir`
/// while streaming live `-bsp1` percentage updates to `on_progress(pct: f64)`.
pub fn extract_archive_with_7z<F>(
    seven_z: &Path,
    archive_path: &Path,
    staging_dir: &Path,
    password: Option<&str>,
    use_cp936: bool,
    on_progress: F,
) -> AppResult<()>
where
    F: FnMut(f64),
{
    extract_archive_with_7z_cancellable(
        seven_z,
        archive_path,
        staging_dir,
        password,
        use_cp936,
        None,
        on_progress,
    )
}

/// Cancellable, zombie-free `7z x` archive extractor.
/// Kills and reaps (`wait()`) `7z.exe` within <= 35ms whenever `cancel_flag` is signalled or on drop.
pub fn extract_archive_with_7z_cancellable<F>(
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
    if cancel_flag.is_some_and(|f| f.load(Ordering::Acquire)) {
        return Err(AppError::Cancelled);
    }

    fs::create_dir_all(staging_dir)?;

    let mut cmd = Command::new(seven_z);
    cmd.arg("x")
        .arg("-y")
        .arg("-bsp1")
        .arg("-sccUTF-8")
        .arg(format!("-p{}", password.unwrap_or("")));

    if use_cp936 {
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
        AppError::ExternalTool(format!("启动 7z.exe 解压失败 ({}): {e}", archive_path.display()))
    })?;

    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();
    let mut child_guard = SevenZipChildGuard::new(child);

    let stderr_buf = Arc::new(Mutex::new(String::new()));
    let stderr_clone = Arc::clone(&stderr_buf);
    let stderr_handle = std::thread::spawn(move || {
        if let Some(mut err) = stderr_pipe {
            let mut raw = Vec::new();
            let _ = err.read_to_end(&mut raw);
            if let Ok(mut guard) = stderr_clone.lock() {
                *guard = String::from_utf8_lossy(&raw).into_owned();
            }
        }
    });

    let (tx, rx) = mpsc::channel::<String>();
    let stdout_handle = std::thread::spawn(move || {
        if let Some(out) = stdout_pipe {
            let mut reader = BufReader::new(out);
            let mut chunk = Vec::with_capacity(256);
            let mut byte = [0u8; 1];
            while let Ok(n) = reader.read(&mut byte) {
                if n == 0 {
                    break;
                }
                let b = byte[0];
                if b == b'\r' || b == b'\n' {
                    if !chunk.is_empty() {
                        let line = String::from_utf8_lossy(&chunk).into_owned();
                        chunk.clear();
                        if tx.send(line).is_err() {
                            break;
                        }
                    }
                } else {
                    chunk.push(b);
                }
            }
            if !chunk.is_empty() {
                let _ = tx.send(String::from_utf8_lossy(&chunk).into_owned());
            }
        }
    });

    let mut stdout_accum = String::new();
    loop {
        if cancel_flag.is_some_and(|f| f.load(Ordering::Acquire)) {
            child_guard.kill_and_wait();
            let _ = stdout_handle.join();
            let _ = stderr_handle.join();
            return Err(AppError::Cancelled);
        }

        match rx.recv_timeout(Duration::from_millis(35)) {
            Ok(line) => {
                if let Some(m) = progress_pct_re()
                    .and_then(|re| re.captures(&line))
                    .and_then(|caps| caps.get(1))
                {
                    if let Ok(pct) = m.as_str().parse::<f64>() {
                        on_progress(pct.clamp(0.0, 100.0));
                    }
                }
                if stdout_accum.len() < 16_384 {
                    stdout_accum.push_str(&line);
                    stdout_accum.push('\n');
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }

    if cancel_flag.is_some_and(|f| f.load(Ordering::Acquire)) {
        child_guard.kill_and_wait();
        let _ = stdout_handle.join();
        let _ = stderr_handle.join();
        return Err(AppError::Cancelled);
    }

    let status = child_guard
        .wait()
        .map_err(|e| AppError::ExternalTool(format!("等待 7z.exe 退出失败: {e}")))?;
    let _ = stdout_handle.join();
    let _ = stderr_handle.join();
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
            "7z 解压失败 (exit={:?}): {}",
            status.code(),
            detail
        )));
    }

    on_progress(100.0);
    Ok(())
}

/// Post-extraction safety pass: fix any legacy Latin-1-garbled GBK filenames
/// inside `dir` (bottom-up so child renames happen before parent dir renames).
pub fn fix_garbled_gbk_filenames(dir: &Path) -> usize {
    let mut paths: Vec<PathBuf> = WalkDir::new(dir)
        .min_depth(1)
        .into_iter()
        .filter_map(|e| e.ok())
        .map(|e| e.into_path())
        .collect();

    // Sort deepest paths first so renaming a directory doesn't invalidate child paths.
    paths.sort_by_key(|p| std::cmp::Reverse(p.components().count()));

    let mut renamed = 0usize;
    for path in paths {
        let Some(name_os) = path.file_name() else {
            continue;
        };
        let Some(name) = name_os.to_str() else {
            continue;
        };
        if name.is_ascii() {
            continue;
        }
        // Only attempt conversion if all chars fit into single-byte Latin-1 (0x00..=0xFF)
        // and at least two high bytes (>= 0x80) exist — classic ZIP CP936 misread as Latin-1.
        let mut raw_bytes = Vec::with_capacity(name.len());
        let mut all_latin1 = true;
        let mut high_byte_count = 0usize;
        for ch in name.chars() {
            let code = ch as u32;
            if code <= 0xFF {
                raw_bytes.push(code as u8);
                if code >= 0x80 {
                    high_byte_count += 1;
                }
            } else {
                all_latin1 = false;
                break;
            }
        }
        if !all_latin1 || high_byte_count < 2 {
            continue;
        }

        let (decoded, _, had_errors) = GB18030.decode(&raw_bytes);
        if had_errors {
            continue;
        }
        let has_cjk = decoded
            .chars()
            .any(|c| ('\u{4E00}'..='\u{9FFF}').contains(&c));
        if !has_cjk {
            continue;
        }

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

/// Sanitize a single Windows filename / directory segment:
/// - Strips control characters and replaces `<>:"/\|?*`
/// - Removes trailing spaces and dots (forbidden by Windows)
/// - Protects reserved DOS device names (`CON`, `PRN`, `AUX`, `NUL`, `COM1`..`COM9`, `LPT1`..`LPT9`)
/// - Truncates safely at UTF-8 char boundary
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

    // Collapse repeated spaces and trim leading/trailing spaces & trailing dots.
    let collapsed = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut trimmed = collapsed
        .trim_matches(|c: char| c == ' ' || c == '\t')
        .trim_end_matches(['.', ' '])
        .to_string();

    if trimmed.is_empty() {
        return "HiRes_Album".to_string();
    }

    // Check Windows reserved device names (with or without extension)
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

    // Keep folder segment <= 140 chars to prevent Windows MAX_PATH overflows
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
/// and sanitize every resulting path component for Windows.
///
/// Splits the template into path segments BEFORE substituting `{artist}`/`{album}`/`{format}`
/// so slashes inside album/artist names (e.g. `AC/DC`, `24bit/96kHz`) are sanitized as
/// filename characters rather than creating unintended subdirectories.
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

    // Support multi-segment templates such as `{artist}/{album} [{format}]`
    // while keeping slashes inside metadata values sanitized within their segment.
    let mut path = PathBuf::new();
    for raw_tpl_seg in tpl.split(['/', '\\']) {
        let mut rendered = raw_tpl_seg
            .replace("{artist}", artist_val)
            .replace("{album}", album_val)
            .replace("{title}", album_val)
            .replace("{format}", format_val)
            .replace("{format_badge}", format_val);

        // Clean empty brackets/separators when optional placeholders like {format} or {artist} are empty
        rendered = rendered
            .replace("[]", "")
            .replace("()", "")
            .replace("[ ]", "")
            .replace("( )", "");

        // Trim dangling leading/trailing dashes and surrounding whitespace left by an empty `{artist}`
        let seg = rendered
            .trim_matches(|c: char| c.is_whitespace() || matches!(c, '-' | '–'))
            .to_string();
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
        .into_iter()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_type().is_file() && is_audio_file(e.path()))
        .map(|e| e.into_path())
        .collect()
}

/// Scan `dir` recursively and collect only valid **non-empty** (`len() > 0`) audio files.
/// Source archives must NEVER be deleted unless at least one non-empty audio file is verified.
pub fn find_valid_non_empty_audio_files(dir: &Path) -> Vec<PathBuf> {
    find_audio_files(dir)
        .into_iter()
        .filter(|p| fs::metadata(p).map(|m| m.is_file() && m.len() > 0).unwrap_or(false))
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

/// Extensions that may be deleted when their filename matches `PROMO_JUNK_KEYWORDS`.
/// Audio, `.cue`, `.log`, `.m3u`, `.lrc`, and image files are NEVER in this list.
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

/// Recursively remove promotional and macOS/OS hidden junk files inside an extracted directory:
/// - macOS `__MACOSX` directories, `._*` AppleDouble sidecars, `.DS_Store`, `Thumbs.db`, `desktop.ini`
/// - Any `.url` internet shortcut file
/// - Any `.txt`, `.html`, `.htm`, or `.lnk` file whose filename contains a promotional keyword
///   (`唯一官网`, `cndsd`, `cnhifi`, `禁止搬运`, `倒卖`, `防失联`, `解压密码`)
///
/// Real audio files, `.cue`, `.log`, `.m3u`, `.lrc`, and image files are strictly preserved.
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

        // Remove macOS AppleDouble (`._*`), `.DS_Store`, `Thumbs.db`, `desktop.ini` BEFORE checking extensions.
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

    // Remove any subdirectories that became completely empty solely due to junk cleanup.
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

/// Flatten redundant single top-level wrapper directories inside `dir` (up to 3 levels deep).
/// Returns the deepest unwrapped source directory.
pub fn find_flattened_root(dir: &Path) -> PathBuf {
    let mut current = dir.to_path_buf();
    for _ in 0..3 {
        let entries: Vec<PathBuf> = match fs::read_dir(&current) {
            Ok(rd) => rd
                .flatten()
                .map(|e| e.path())
                .filter(|p| {
                    // Ignore macOS/OS junk entries like `__MACOSX`, `.DS_Store`, `._*`
                    p.file_name()
                        .and_then(|n| n.to_str())
                        .map(|s| !is_macos_or_os_junk_name(s))
                        .unwrap_or(true)
                })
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

/// Move all contents of `src_dir` into `dst_dir`, falling back to recursive copy+delete
/// when moving across drives/volumes on Windows.
fn move_dir_contents(src_dir: &Path, dst_dir: &Path) -> AppResult<()> {
    fs::create_dir_all(dst_dir)?;

    for entry in fs::read_dir(src_dir)? {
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
                move_dir_contents(&src_path, &dst_path)?;
                let _ = fs::remove_dir_all(&src_path);
            } else if fs::rename(&src_path, &dst_path).is_err() {
                copy_dir_recursive(&src_path, &dst_path)?;
                let _ = fs::remove_dir_all(&src_path);
            }
        } else {
            if dst_path.exists() {
                let _ = fs::remove_file(&dst_path);
            }
            if fs::rename(&src_path, &dst_path).is_err() {
                fs::copy(&src_path, &dst_path)?;
                let _ = fs::remove_file(&src_path);
            }
        }
    }

    Ok(())
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> AppResult<()> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let name = entry.file_name();
        if is_macos_or_os_junk_name(&name.to_string_lossy()) {
            continue;
        }
        let src_path = entry.path();
        let dst_path = dst.join(name);
        if src_path.is_dir() {
            copy_dir_recursive(&src_path, &dst_path)?;
        } else {
            fs::copy(&src_path, &dst_path)?;
        }
    }
    Ok(())
}

/// Audio extensions representing individual music track files (excluding `.cue` sheets,
/// which are companion metadata files and must be preserved when filtering tracks).
const FILTERABLE_TRACK_EXTENSIONS: &[&str] = &[
    "flac", "wav", "dsf", "dff", "ape", "alac", "m4a", "mp3", "wv", "ogg", "opus", "aiff", "aif",
    "aac",
];

fn leading_track_no_re() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)^\s*(?:(?:cd|disc)\s*\d+\s*[-_.\s]*)?(?:track\s*)?(\d{1,3})\s*[-_.、)）\s]+")
            .ok()
    })
    .as_ref()
}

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
    leading_track_no_re()
        .and_then(|re| re.captures(raw))
        .and_then(|c| c.get(1))
        .and_then(|m| m.as_str().parse::<u32>().ok())
}

fn normalize_track_match_key(raw: &str) -> String {
    let trimmed = raw.trim();
    let stripped = match leading_track_no_re() {
        Some(re) => re.replace(trimmed, ""),
        None => std::borrow::Cow::Borrowed(trimmed),
    };
    stripped
        .chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(|c| c.to_lowercase())
        .collect()
}

/// Filter extracted audio tracks under `dir` to keep only tracks matching `selected_track_names`.
/// Companion files (cover art, `.cue`, `.log`, `.pdf`, `.txt`, etc.) are always preserved.
/// Safety fallback: if zero tracks match (e.g. completely mismatched naming), all tracks are kept.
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
        .into_iter()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_type().is_file() && is_filterable_track_file(e.path()))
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

    // Pass 1: Match by normalized title / filename stem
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

    // Pass 2: Fallback by leading track number if title matching found nothing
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

    // Clean up any subdirectories that became empty after removing unselected tracks
    let mut subdirs: Vec<PathBuf> = WalkDir::new(dir)
        .min_depth(1)
        .into_iter()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_type().is_dir())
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

/// Resolve a non-colliding output directory path if `desired` already exists and is non-empty.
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

/// Complete smart extraction workflow:
/// 1. Discovers top-level archives & multi-volume sets (plus direct audio files if unarchived).
/// 2. Validates every archive entry against Zip-Slip before extracting.
/// 3. Detects legacy CP936/GBK ZIPs and extracts via bundled `7z.exe` with live `-bsp1` progress.
/// 4. Automatically extracts 1 level of nested archives found inside staging.
/// 5. Flattens single redundant top-level folder and verifies >= 1 audio file is present.
/// 6. Moves verified album folder to the rendered & sanitized `folder_template` destination.
/// 7. Deletes original archive volumes ONLY after audio presence is verified and `auto_delete_archives` is true.
pub fn extract_and_organize<F>(
    opts: &ExtractionOptions,
    on_progress: F,
) -> AppResult<ExtractionResult>
where
    F: FnMut(f64, String),
{
    extract_and_organize_cancellable(opts, None, on_progress)
}

/// Cancellable smart extraction workflow with pre-flight multi-volume completeness checks,
/// zombie-free `7z.exe` child termination, and strict non-empty audio verification before
/// deleting any source archive volume.
pub fn extract_and_organize_cancellable<F>(
    opts: &ExtractionOptions,
    cancel_flag: Option<&AtomicBool>,
    mut on_progress: F,
) -> AppResult<ExtractionResult>
where
    F: FnMut(f64, String),
{
    if cancel_flag.is_some_and(|f| f.load(Ordering::Acquire)) {
        return Err(AppError::Cancelled);
    }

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
        let direct_audio = find_valid_non_empty_audio_files(&opts.archive_dir);
        if direct_audio.is_empty() {
            return Err(AppError::NotFound(format!(
                "下载目录中未发现有效压缩包或非空音频文件: {}",
                opts.archive_dir.display()
            )));
        }

        let flattened = find_flattened_root(&opts.archive_dir);
        if let Some(ref selected) = opts.selected_track_names {
            if !selected.is_empty() {
                filter_extracted_tracks_by_names(&flattened, selected);
            }
        }

        let output_dir = resolve_output_dir(&desired_output_dir, opts.merge_existing_output);
        move_dir_contents(&flattened, &output_dir)?;
        clean_promotional_junk_files(&output_dir);
        let audio_count = find_valid_non_empty_audio_files(&output_dir).len();
        on_progress(100.0, format!("已整理 {} 个音频文件", audio_count));

        return Ok(ExtractionResult {
            output_dir,
            extracted_archives: Vec::new(),
            deleted_archives: Vec::new(),
            audio_file_count: audio_count,
        });
    }

    // Pre-flight Redline #2: Verify every multi-volume archive group is 100% contiguous and
    // non-empty BEFORE spawning `7z.exe`, preserving all downloaded volumes on any missing part!
    for group in &groups {
        validate_archive_group_completeness(group)?;
    }

    // Case B: One or more archive groups -> extract via 7z.exe into staging dir
    let seven_z = find_7z_executable(opts.resource_dir.as_deref())?;
    let staging_dir = opts
        .archive_dir
        .join(format!("_hiresdesk_staging_{}", uuid::Uuid::new_v4().simple()));
    fs::create_dir_all(&staging_dir)?;

    let extraction_attempt = (|| -> AppResult<(Vec<PathBuf>, Vec<PathBuf>)> {
        let total_groups = groups.len().max(1) as f64;
        let mut extracted_primaries = Vec::new();
        let mut all_source_volumes = Vec::new();

        for (idx, group) in groups.iter().enumerate() {
            if cancel_flag.is_some_and(|f| f.load(Ordering::Acquire)) {
                return Err(AppError::Cancelled);
            }

            let file_label = group
                .primary_volume
                .file_name()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_else(|| "archive".to_string());

            on_progress(
                (idx as f64 / total_groups) * 80.0,
                format!("正在检查压缩包安全与结构: {file_label}"),
            );

            // Step 1: Zip-Slip validation + CP936 detection
            let entries = inspect_and_validate_archive_cancellable(
                &seven_z,
                &group.primary_volume,
                opts.password.as_deref(),
                cancel_flag,
            )?;
            let use_cp936 = group.kind == ArchiveKind::Zip && should_use_cp936_for_zip(&entries);
            if use_cp936 {
                info!("Detected legacy GBK/CP936 ZIP, enabling -mcp=936 for {file_label}");
            }

            // Step 2: Extract with live progress & zombie-free cancellation
            let base_pct = (idx as f64 / total_groups) * 80.0;
            let span_pct = 80.0 / total_groups;
            extract_archive_with_7z_cancellable(
                &seven_z,
                &group.primary_volume,
                &staging_dir,
                opts.password.as_deref(),
                use_cp936,
                cancel_flag,
                |pct| {
                    let overall = base_pct + (pct / 100.0) * span_pct;
                    on_progress(overall, format!("正在解压 {file_label} ({pct:.0}%)"));
                },
            )?;

            extracted_primaries.push(group.primary_volume.clone());
            all_source_volumes.extend(group.all_volumes.iter().cloned());
        }

        // Step 3: 1-level nested archive extraction
        let nested_groups = discover_archive_groups(&staging_dir)?;
        if !nested_groups.is_empty() {
            for n_group in &nested_groups {
                validate_archive_group_completeness(n_group)?;
            }
            let nested_total = nested_groups.len() as f64;
            for (n_idx, n_group) in nested_groups.iter().enumerate() {
                if cancel_flag.is_some_and(|f| f.load(Ordering::Acquire)) {
                    return Err(AppError::Cancelled);
                }

                let n_label = n_group
                    .primary_volume
                    .file_name()
                    .map(|s| s.to_string_lossy().to_string())
                    .unwrap_or_else(|| "nested".to_string());

                let entries = inspect_and_validate_archive_cancellable(
                    &seven_z,
                    &n_group.primary_volume,
                    opts.password.as_deref(),
                    cancel_flag,
                )?;
                let use_cp936 =
                    n_group.kind == ArchiveKind::Zip && should_use_cp936_for_zip(&entries);

                let nested_dest = n_group
                    .primary_volume
                    .parent()
                    .unwrap_or(&staging_dir)
                    .to_path_buf();

                let base_pct = 80.0 + (n_idx as f64 / nested_total) * 15.0;
                let span_pct = 15.0 / nested_total;
                extract_archive_with_7z_cancellable(
                    &seven_z,
                    &n_group.primary_volume,
                    &nested_dest,
                    opts.password.as_deref(),
                    use_cp936,
                    cancel_flag,
                    |pct| {
                        let overall = base_pct + (pct / 100.0) * span_pct;
                        on_progress(overall, format!("正在解压嵌套压缩包 {n_label} ({pct:.0}%)"));
                    },
                )?;

                // Remove extracted nested archive volumes from staging
                for vol in &n_group.all_volumes {
                    let _ = fs::remove_file(vol);
                }
            }
        }

        // Step 4: Fix any remaining garbled GBK filenames & strip promotional ad junk
        fix_garbled_gbk_filenames(&staging_dir);
        clean_promotional_junk_files(&staging_dir);

        Ok((extracted_primaries, all_source_volumes))
    })();

    let (extracted_archives, all_source_volumes) = match extraction_attempt {
        Ok(v) => v,
        Err(err) => {
            // Clean up partial staging dir, NEVER delete the user's downloaded archives!
            let _ = fs::remove_dir_all(&staging_dir);
            return Err(err);
        }
    };

    if cancel_flag.is_some_and(|f| f.load(Ordering::Acquire)) {
        let _ = fs::remove_dir_all(&staging_dir);
        return Err(AppError::Cancelled);
    }

    // Step 5: Verify valid NON-EMPTY audio files exist BEFORE touching original archives
    let flattened_root = find_flattened_root(&staging_dir);
    if let Some(ref selected) = opts.selected_track_names {
        if !selected.is_empty() {
            on_progress(92.0, format!("正在按已选曲目筛选（{} 首）...", selected.len()));
            filter_extracted_tracks_by_names(&flattened_root, selected);
        }
    }

    let audio_files = find_valid_non_empty_audio_files(&flattened_root);
    if audio_files.is_empty() {
        warn!(
            "No valid non-empty audio files found after extraction in {}; keeping original archives",
            staging_dir.display()
        );
        let _ = fs::remove_dir_all(&staging_dir);
        return Err(AppError::ExternalTool(
            "解压完成但未检测到任何有效非空音频文件（已保留原压缩包以免数据丢失）".to_string(),
        ));
    }

    // Move verified album contents to destination
    let output_dir = resolve_output_dir(&desired_output_dir, opts.merge_existing_output);
    on_progress(96.0, "正在整理专辑输出目录".to_string());
    move_dir_contents(&flattened_root, &output_dir)?;
    let _ = fs::remove_dir_all(&staging_dir);

    // Re-verify final output directory has valid non-empty audio files before deleting source archives
    let final_audio_files = find_valid_non_empty_audio_files(&output_dir);
    if final_audio_files.is_empty() {
        return Err(AppError::ExternalTool(
            "整理后输出目录未找到有效非空音频文件（已保留原压缩包）".to_string(),
        ));
    }

    // Step 6: Delete original archive volumes if requested
    let mut deleted_archives = Vec::new();
    if opts.auto_delete_archives {
        for vol in &all_source_volumes {
            if vol.exists() {
                if fs::remove_file(vol).is_ok() {
                    deleted_archives.push(vol.clone());
                }
            }
            // Remove leftover checkpoint metadata if any
            let meta = PathBuf::from(format!("{}.meta.json", vol.display()));
            if meta.exists() {
                let _ = fs::remove_file(meta);
            }
        }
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
